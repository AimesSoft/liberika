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

pub(super) struct ToneMapCache {
    pub key: Option<VideoKey>,
    pub view: wgpu::TextureView,
    // MAIN post-processing already provides a clean video texture and samples
    // it directly. Other paths need a private image and a 1:1 draw.
    pub blit: Option<(wgpu::RenderPipeline, wgpu::BindGroup)>,
}

impl ToneMapCache {
    pub fn prepare(
        slot: &mut Option<Self>,
        device: &wgpu::Device,
        pipeline: &VideoPipeline,
        width: u32,
        height: u32,
        main_source: Option<&wgpu::TextureView>,
    ) {
        if let Some(source) = main_source {
            if slot.as_ref().is_none_or(|cache| cache.view != *source) {
                *slot = Some(Self {
                    key: None,
                    view: source.clone(),
                    blit: None,
                });
            }
            return;
        }

        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        if slot.as_ref().is_some_and(|cache| {
            let texture = cache.view.texture();
            cache.blit.is_some() && texture.size() == size && texture.format() == pipeline.format
        }) {
            return;
        }

        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("erika-wgpu-tone-mapped-video"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: pipeline.format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let blit = pipeline.blit.get_or_init(|| {
            super::create_video_pipeline(
                device,
                &pipeline.shader,
                pipeline.format,
                None,
                "erika_cached_video_fragment",
            )
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("erika-wgpu-cached-video"),
            layout: &blit.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&view),
            }],
        });
        *slot = Some(Self {
            key: None,
            view,
            blit: Some((blit.clone(), bind_group)),
        });
    }
}

#[cfg(test)]
mod tests;
