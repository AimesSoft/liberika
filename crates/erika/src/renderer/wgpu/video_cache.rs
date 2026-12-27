//! One renderer-local, pre-overlay SDR image. Never retain a swapchain view.

use super::{OutputDescription, PresentationViewport, VideoPipeline};

/// An upload token fixes the source (including dynamic HDR metadata). The
/// remaining inputs can change without a new upload, even while paused.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct VideoKey {
    pub frame_token: u64,
    pub output: OutputDescription,
    pub viewport: PresentationViewport,
    pub input_mode: u32,
    pub lut_ready: bool,
}

#[derive(Default)]
pub(super) struct ToneMapCache {
    reuse: crate::renderer::video_cache::FrameReuse,
    pub plane: Option<VideoPlane>,
    // Do not retry a failed allocation every vsync on a memory-limited GPU.
    failed: Option<(wgpu::Extent3d, wgpu::TextureFormat)>,
}

pub(super) struct VideoPlane {
    pub key: Option<VideoKey>,
    pub view: wgpu::TextureView,
    // MAIN post-processing already provides a clean video texture and samples
    // it directly. Other paths need a private image and a 1:1 draw.
    pub blit: Option<(wgpu::RenderPipeline, wgpu::BindGroup)>,
}

impl ToneMapCache {
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        pipeline: &VideoPipeline,
        frame_token: u64,
        width: u32,
        height: u32,
        main_source: Option<&wgpu::TextureView>,
    ) {
        let private = self.reuse.prefer_private_plane(frame_token);
        if let Some(source) = main_source {
            if self
                .plane
                .as_ref()
                .is_none_or(|cache| cache.view != *source)
            {
                self.plane = Some(VideoPlane {
                    key: None,
                    view: source.clone(),
                    blit: None,
                });
            }
            return;
        }

        if !private {
            self.plane = None;
            return;
        }
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        if self.plane.as_ref().is_some_and(|cache| {
            let texture = cache.view.texture();
            cache.blit.is_some() && texture.size() == size && texture.format() == pipeline.format
        }) {
            return;
        }

        self.plane = None;
        if self.failed == Some((size, pipeline.format)) {
            return;
        }
        match Self::allocate(device, pipeline, size) {
            Ok(plane) => {
                self.failed = None;
                self.plane = Some(plane);
            }
            Err(error) => {
                self.failed = Some((size, pipeline.format));
                crate::trace::diagnostic(
                    serde_json::json!({
                        "event": "video_tonemap_cache",
                        "renderer": "wgpu",
                        "stage": "allocation_failed",
                        "width": width, "height": height,
                        "reason": error.to_string(),
                        "fallback": "direct_draw",
                    })
                    .to_string(),
                );
            }
        }
    }

    fn allocate(
        device: &wgpu::Device,
        pipeline: &VideoPipeline,
        size: wgpu::Extent3d,
    ) -> Result<VideoPlane, wgpu::Error> {
        let texture = super::try_device_operation(device, || {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some("erika-wgpu-tone-mapped-video"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: pipeline.format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
        })?;
        // Do not retain an invalid pipeline or query its bind group layout.
        let blit = if let Some(blit) = pipeline.blit.get() {
            blit
        } else {
            let created = super::try_device_operation(device, || {
                super::create_video_pipeline(
                    device,
                    &pipeline.shader,
                    pipeline.format,
                    None,
                    "erika_cached_video_fragment",
                )
            })?;
            pipeline.blit.get_or_init(|| created)
        };
        super::try_device_operation(device, || {
            let view = texture.create_view(&Default::default());
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("erika-wgpu-cached-video"),
                layout: &blit.get_bind_group_layout(0),
                entries: &[wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view),
                }],
            });
            VideoPlane {
                key: None,
                view,
                blit: Some((blit.clone(), bind_group)),
            }
        })
    }
}

#[cfg(test)]
mod tests;
