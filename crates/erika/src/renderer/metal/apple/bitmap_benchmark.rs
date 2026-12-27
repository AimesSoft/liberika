//! Real offscreen Metal submission with a completed BGRA Flutter target.
use super::*;
use crate::overlay::OverlayFrame;
use crate::renderer::metal::ImportedVideoFrame;
use crate::subtitle::SubtitleBitmapPlane;

#[test]
#[ignore = "requires a Metal device and a quiet GPU"]
fn bench_bitmap_subtitle_metal() {
    let mut renderer = MetalRendererImpl::new(MetalRendererConfig::default()).unwrap();
    renderer.attach_flutter_texture(SurfaceMetrics::new(1920, 1080, 1.0));
    let descriptor = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            MTLPixelFormat::BGRA8Unorm,
            1920,
            1080,
            false,
        )
    };
    descriptor.setStorageMode(MTLStorageMode::Shared);
    descriptor.setUsage(MTLTextureUsage::RenderTarget);
    renderer.flutter_texture = Some(
        renderer
            .device
            .newTextureWithDescriptor(&descriptor)
            .unwrap(),
    );
    let upload = renderer
        .upload_planar_video_frame(
            &PlanarFrame {
                format: PlanarPixelFormat::Nv12,
                width: 1920,
                height: 1080,
                luma: vec![96; 1920 * 1080],
                chroma: vec![128; 1920 * 540],
            },
            true,
        )
        .unwrap();
    let video = ImportedVideoFrame {
        info: upload.info,
        source_color: SourceColorState::new(ColorPrimaries::Bt709, TransferFunction::Bt1886),
        inner: Some(upload.textures),
    };
    let mut overlay = OverlayFrame {
        pts: Duration::ZERO,
        viewport: OverlayViewport::new(1920, 1080),
        subtitle_planes: vec![SubtitleBitmapPlane::new(
            0,
            790,
            1920,
            224,
            [240, 180, 45, 200].repeat(1920 * 224),
        )],
        subtitle_alpha_planes: vec![],
        subtitle_changed: true,
    };
    for scenario in ["video", "static", "moving", "redrawn"] {
        let mut samples = Vec::new();
        for i in 0..100 {
            let plane = &mut overlay.subtitle_planes[0];
            if scenario == "moving" {
                plane.y = 790 + i % 64;
            }
            if scenario == "redrawn" {
                plane.rgba[0] ^= 255;
            }
            let start = Instant::now();
            objc2::rc::autoreleasepool(|_| {
                renderer
                    .render_video_frame_with_context(
                        VideoRenderFrame::new(&video),
                        (scenario != "video").then(|| OverlayRenderFrame::new(&overlay)),
                        None,
                    )
                    .unwrap();
            });
            if i >= 10 {
                samples.push(start.elapsed());
            }
        }
        samples.sort_unstable();
        let resources = renderer.resource_stats();
        eprintln!(
            "bitmap {scenario} median {:?} p95 {:?} texture={} tracked={}",
            samples[45],
            samples[85],
            resources.overlay_atlas_bytes,
            resources.renderer_tracked_bytes,
        );
    }
}
