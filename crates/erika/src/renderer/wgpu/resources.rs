//! Estimates for renderer-owned allocations. wgpu does not expose driver heap
//! usage, row alignment or an exact swapchain image count. Count the visible
//! texel payload of single-sample, uncompressed, one-mip images, once each.
use super::{UploadedVideoTextures, WgpuRenderer};
use crate::core::RendererResourceStats;

pub(super) fn texture_bytes(texture: &wgpu::Texture) -> u64 {
    u64::from(texture.width())
        .saturating_mul(u64::from(texture.height()))
        .saturating_mul(u64::from(texture.depth_or_array_layers()))
        .saturating_mul(u64::from(
            texture.format().block_copy_size(None).unwrap_or(0),
        ))
}

impl WgpuRenderer {
    pub(super) fn tracked_resources(&self) -> RendererResourceStats {
        let (drawable_count, drawable_estimated_bytes) =
            self.surface.as_ref().map_or((0, 0), |s| {
                let count = s.config.desired_maximum_frame_latency.saturating_add(1);
                let bytes = u64::from(s.config.width)
                    .saturating_mul(u64::from(s.config.height))
                    .saturating_mul(u64::from(
                        s.config.format.block_copy_size(None).unwrap_or(0),
                    ))
                    .saturating_mul(u64::from(count));
                (count, bytes)
            });

        // CPU uploads rotate through three pairs. The current image usually
        // aliases one of them. Imported textures are independent of the pool.
        let mut video_frame_bytes = self.planar_upload_pool.iter().fold(0u64, |bytes, (y, uv)| {
            bytes
                .saturating_add(texture_bytes(y.texture()))
                .saturating_add(texture_bytes(uv.texture()))
        });
        if let Some(frame) = &self.current_video {
            match &frame.textures {
                UploadedVideoTextures::Planar { luma, chroma } => {
                    if !self
                        .planar_upload_pool
                        .iter()
                        .any(|(y, uv)| y == luma && uv == chroma)
                    {
                        video_frame_bytes +=
                            texture_bytes(luma.texture()) + texture_bytes(chroma.texture());
                    }
                }
                #[cfg(any(test, target_os = "android", target_env = "ohos"))]
                UploadedVideoTextures::Rgb { view, .. } => {
                    video_frame_bytes += texture_bytes(view.texture())
                }
            }
        }
        let post = self.post_process.source_view();
        if let Some(plane) = &self.tone_map_cache.plane
            && post.is_none_or(|source| source.texture() != plane.view.texture())
        {
            video_frame_bytes += texture_bytes(plane.view.texture());
        }
        if let Some(scene) = &self.hdr10_scene {
            video_frame_bytes += texture_bytes(scene.view.texture());
        }
        video_frame_bytes += self.tone_lut.texture_bytes();
        if let Some(view) = self.gamut_lut.ready() {
            video_frame_bytes += texture_bytes(view.texture());
        }
        let upscaler_bytes = self.upscaler.scratch_bytes()
            + post.map_or(0, |source| texture_bytes(source.texture()));
        let overlay_atlas_bytes = self.subtitles.texture_bytes();
        let (danmaku_atlas_bytes, danmaku_vertex_buffer_bytes) = self.danmaku_resource_bytes();
        let renderer_tracked_bytes = drawable_estimated_bytes
            .saturating_add(video_frame_bytes)
            .saturating_add(self.flutter_frame.as_ref().map_or(0, |f| f.tracked_bytes()))
            .saturating_add(self.software_scaler.buffer_bytes())
            .saturating_add(self.upload_staging.bytes())
            .saturating_add(self.upload_scratch.luma.capacity() as u64)
            .saturating_add(self.upload_scratch.chroma.capacity() as u64)
            .saturating_add(self.subtitles.tracked_bytes())
            .saturating_add(danmaku_atlas_bytes)
            .saturating_add(danmaku_vertex_buffer_bytes)
            .saturating_add(upscaler_bytes);
        RendererResourceStats {
            drawable_count,
            drawable_estimated_bytes,
            video_frame_bytes,
            overlay_atlas_bytes,
            danmaku_atlas_bytes,
            danmaku_vertex_buffer_bytes,
            upscaler_bytes,
            renderer_tracked_bytes,
            output_mode_switches: self.output_mode_switches,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    #[test]
    fn upload_ring_does_not_count_the_current_pair_twice() {
        let mut renderer = WgpuRenderer::new().unwrap();
        let uniforms =
            VideoUniforms::from_pipeline(&VideoRenderPipeline::sdr_default(), false, false);
        for n in 1..=6 {
            renderer
                .upload_nv12(8, 4, &[16; 32], &[128; 16], uniforms)
                .unwrap();
            let stats = renderer.resource_stats();
            assert_eq!(stats.video_frame_bytes, 48 * n.min(3));
            assert_eq!(stats.renderer_tracked_bytes, stats.video_frame_bytes);
        }
        renderer
            .upload_nv12(16, 8, &[16; 128], &[128; 64], uniforms)
            .unwrap();
        assert_eq!(renderer.resource_stats().video_frame_bytes, 192);
        renderer.clear_current_frame().unwrap();
        assert_eq!(renderer.resource_stats().video_frame_bytes, 0);
    }

    #[test]
    fn verified_signals_drive_status_and_only_transitions_increment_counters() {
        let mut renderer = WgpuRenderer::new().unwrap();
        let pq = AttachedOutputState {
            output: OutputDescription::hdr10(),
            fallback_reason: OutputFallbackReason::None,
            data_space_failure: false,
            native_data_space: 0x09c6_0000,
        };
        for _ in 0..2 {
            renderer.observe_attached_output(pq, true);
            assert_eq!(
                renderer.output_status().active_encoding,
                ActiveOutputEncoding::Hdr10Pq
            );
            assert!(renderer.runtime_stats().hdr10_output_active);
            assert!(!renderer.output_status().extended_linear_active);
            assert_eq!(renderer.output_status().native_data_space, 0x09c6_0000);
            assert_eq!(renderer.resource_stats().output_mode_switches, 1);
        }
        let fallback = AttachedOutputState {
            output: OutputDescription::sdr(),
            fallback_reason: OutputFallbackReason::Bt2020PqDataSpaceVerificationFailed,
            data_space_failure: true,
            native_data_space: -1,
        };
        renderer.observe_attached_output(fallback, true);
        renderer.observe_attached_output(fallback, false);
        assert!(!renderer.runtime_stats().hdr10_output_active);
        assert_eq!(renderer.output_status().fallback_count, 1);
        assert_eq!(renderer.output_status().data_space_failures, 1);
        assert_eq!(renderer.resource_stats().output_mode_switches, 2);
    }
}
