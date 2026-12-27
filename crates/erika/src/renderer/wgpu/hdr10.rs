//! Linear-light composition for HDR10. Plain video renders straight to the
//! swapchain. Only overlays or post-processing need a full-size FP16 scene.

use super::{VideoPipeline, color_pass, create_video_pipeline, try_device_operation};

pub(super) const LINEAR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

pub(super) struct Scene {
    pub view: wgpu::TextureView,
    pub video: wgpu::RenderPipeline,
    encode: wgpu::RenderPipeline,
    binding: wgpu::BindGroup,
}

impl Scene {
    pub(super) fn prepare(
        cached: &mut Option<Self>,
        device: &wgpu::Device,
        pipeline: &VideoPipeline,
        width: u32,
        height: u32,
    ) -> Result<(), wgpu::Error> {
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        if cached
            .as_ref()
            .is_some_and(|s| s.view.texture().size() == size)
        {
            return Ok(());
        }
        // Release the old 4K allocation before trying a new extent.
        *cached = None;
        let (view, video, encode) = try_device_operation(device, || {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("erika-hdr10-linear-scene"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: LINEAR,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = texture.create_view(&Default::default());
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("erika-hdr10-linear-layout"),
                bind_group_layouts: &[Some(&pipeline.bind_group_layout)],
                immediate_size: 0,
            });
            let video = create_video_pipeline(
                device,
                &pipeline.shader,
                LINEAR,
                Some(&layout),
                "erika_video_fragment",
            );
            let encode = create_video_pipeline(
                device,
                &pipeline.shader,
                pipeline.format,
                None,
                "erika_hdr10_encode_fragment",
            );
            (view, video, encode)
        })?;
        // Fetching a layout from an invalid pipeline can panic. Only query
        // the encoder after its creation has passed all device error scopes.
        let binding = try_device_operation(device, || {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("erika-hdr10-encode"),
                layout: &encode.get_bind_group_layout(0),
                entries: &[wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view),
                }],
            })
        })?;
        *cached = Some(Self {
            view,
            video,
            encode,
            binding,
        });
        Ok(())
    }

    pub(super) fn encode(&self, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView) {
        let mut pass = color_pass(
            encoder,
            "erika-hdr10-encode",
            target,
            wgpu::LoadOp::Clear(wgpu::Color::BLACK),
        );
        pass.set_pipeline(&self.encode);
        pass.set_bind_group(0, &self.binding, &[]);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests;
