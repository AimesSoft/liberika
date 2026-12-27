//! Keep only the tone-mapped video plane. MAIN already owns a clean source,
//! whereas OUTPUT and the drawable also receive subtitles and danmaku.
use super::*;

type Texture = Retained<ProtocolObject<dyn MTLTexture>>;
type Pipeline = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;

#[derive(PartialEq)]
pub(super) struct Key {
    pub token: u64,
    pub uniforms: VideoUniforms,
    pub upscaler: Option<(LumaUpscalerMode, crate::core::LumaUpscalerBackendStatus)>,
}

#[derive(Default)]
pub(super) struct ToneMapCache {
    reuse: crate::renderer::video_cache::FrameReuse,
    pub key: Option<Key>,
    main: Option<Texture>,
    pub private: Option<(Texture, Pipeline)>,
    failed_size: Option<(usize, usize)>,
}

impl ToneMapCache {
    pub fn allocated_bytes(&self) -> u64 {
        self.private
            .as_ref()
            .map_or(0, |(tex, _)| tex.allocatedSize() as u64)
    }
}

impl MetalRendererImpl {
    pub(in crate::renderer::metal) fn clear_video_cache(&mut self) {
        self.tone_map_cache = ToneMapCache::default();
    }

    pub(super) fn prepare_video_cache(&mut self, target: &Texture, main: bool, token: u64) -> bool {
        let cache = &mut self.tone_map_cache;
        let private = cache.reuse.prefer_private_plane(token);
        if main {
            if !cache
                .main
                .as_ref()
                .is_some_and(|old| std::ptr::eq(&**old, &**target))
            {
                cache.main = Some(target.clone());
                cache.private = None;
                cache.key = None;
            }
            return true;
        }
        cache.main = None;
        if !private {
            cache.private = None;
            cache.key = None;
            return false;
        }
        let size = (target.width(), target.height());
        if cache.failed_size == Some(size) {
            return false;
        }
        if let Some((tex, _)) = &cache.private
            && (tex.width(), tex.height()) == size
        {
            return true;
        }
        let pipeline = cache.private.take().map(|(_, pipeline)| pipeline);
        cache.key = None;
        // A cache allocation failure must leave the ordinary draw path usable.
        self.tone_map_cache.failed_size = Some(size);
        let desc = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::BGRA8Unorm,
                size.0,
                size.1,
                false,
            )
        };
        desc.setStorageMode(MTLStorageMode::Private);
        desc.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
        let Some(texture) = self.device.newTextureWithDescriptor(&desc) else {
            return false;
        };
        let pipeline = match pipeline {
            Some(existing) => existing,
            None => {
                match self.build_video_pipeline(COPY_SHADER, MetalDrawablePixelFormat::Bgra8Unorm) {
                    Ok(pipeline) => pipeline,
                    Err(err) => {
                        trace::log(format!(
                            "[erika-render-trace] Metal video cache unavailable: {err}"
                        ));
                        return false;
                    }
                }
            }
        };
        self.tone_map_cache.private = Some((texture, pipeline));
        self.tone_map_cache.failed_size = None;
        true
    }
}

// A framebuffer-only CAMetalDrawable does not support blits. An unfiltered
// fullscreen triangle also lets overlays share the same render encoder.
const COPY_SHADER: &str = r#"
#include <metal_stdlib>
using namespace metal;
vertex float4 erika_video_vertex(uint id [[vertex_id]]) {
    float2 unit = float2(id & 1u, (id >> 1u) & 1u);
    return float4(unit * 4.0 - 1.0, 0.0, 1.0);
}
fragment float4 erika_video_fragment(float4 pos [[position]],
                                     texture2d<float, access::read> plane [[texture(0)]]) {
    return plane.read(uint2(pos.xy));
}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::OverlayFrame;
    use crate::renderer::metal::ImportedVideoFrame;

    #[test]
    fn cached_video_keeps_subtitles_out_of_the_next_tick() {
        if MTLCreateSystemDefaultDevice().is_none() {
            return;
        }
        let mut renderer = MetalRendererImpl::new(MetalRendererConfig::default()).unwrap();
        renderer.attach_flutter_texture(SurfaceMetrics::new(8, 4, 1.0));
        let descriptor = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::BGRA8Unorm,
                8,
                4,
                false,
            )
        };
        descriptor.setStorageMode(MTLStorageMode::Shared);
        descriptor.setUsage(MTLTextureUsage::RenderTarget);
        let target = renderer
            .device
            .newTextureWithDescriptor(&descriptor)
            .unwrap();
        renderer.flutter_texture = Some(target.clone());
        let pixel = || {
            let mut bgra = [0u8; 4];
            unsafe {
                target.getBytes_bytesPerRow_fromRegion_mipmapLevel(
                    NonNull::new(bgra.as_mut_ptr().cast()).unwrap(),
                    4,
                    MTLRegion {
                        origin: MTLOrigin { x: 1, y: 1, z: 0 },
                        size: MTLSize {
                            width: 1,
                            height: 1,
                            depth: 1,
                        },
                    },
                    0,
                );
            }
            bgra
        };
        let upload = renderer
            .upload_planar_video_frame(
                &PlanarFrame {
                    format: PlanarPixelFormat::Nv12,
                    width: 8,
                    height: 4,
                    luma: vec![0; 32],
                    chroma: vec![128; 16],
                },
                true,
            )
            .unwrap();
        let frame = ImportedVideoFrame {
            info: upload.info,
            source_color: SourceColorState::new(ColorPrimaries::Bt709, TransferFunction::Pq),
            inner: Some(upload.textures),
        };
        let overlay = OverlayFrame {
            pts: Duration::ZERO,
            viewport: OverlayViewport::new(8, 4),
            subtitle_planes: vec![crate::subtitle::SubtitleBitmapPlane::new(
                1,
                1,
                2,
                2,
                [255, 0, 0, 255].repeat(4),
            )],
            subtitle_alpha_planes: vec![],
            subtitle_changed: true,
        };
        for stage in ["", "MAIN", "OUTPUT"] {
            if !stage.is_empty() {
                let source = format!(
                    "//!HOOK {stage}\n//!BIND HOOKED\nvec4 hook() {{
                    return vec4(0.0, HOOKED_tex(HOOKED_pos).r, float(frame % 2), 1.0);
                }}"
                );
                let shader = PostProcessShader::parse_str("pulse", &source).unwrap();
                renderer.set_post_process_shader(Some(std::sync::Arc::new(shader)));
            }
            let video = || VideoRenderFrame::new(&frame).frame_token(1);
            renderer
                .render_video_frame_with_overlay(video(), OverlayRenderFrame::new(&overlay))
                .unwrap();
            assert_eq!(
                pixel(),
                if stage == "OUTPUT" {
                    [0, 255, 0, 255]
                } else {
                    [0, 0, 255, 255]
                }
            );
            renderer.render_video_frame(video()).unwrap();
            assert_eq!(
                pixel(),
                if stage.is_empty() {
                    [0, 0, 0, 255]
                } else {
                    [255, 0, 0, 255]
                }
            );
        }
        assert_eq!(renderer.stats.tonemap_passes, 3);
        assert_eq!(renderer.stats.tonemap_cache_hits, 3);
        renderer
            .render_video_frame(VideoRenderFrame::new(&frame).frame_token(2))
            .unwrap();
        assert_eq!(renderer.stats.tonemap_passes, 4);
    }
}
