//! A queue-ordered, renderer-private intermediate RGB image.
use super::*;
/// Private RGB image, never an imported decoder alias or a swapchain image.
/// The presenter and all in-flight conversions keep a strong reference. The
/// cached pipeline owns the render pass and keeps the Vulkan device alive.
pub(crate) struct ConversionTarget {
    pub view: wgpu::TextureView,
    pub(super) framebuffer: vk::Framebuffer,
    pipeline: Arc<ConversionPipeline>,
}

impl ConversionTarget {
    pub(super) fn acquire(
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        previous: Option<&Arc<Self>>,
        pipeline: &Arc<ConversionPipeline>,
        size: wgpu::Extent3d,
        format: wgpu::TextureFormat,
    ) -> Result<Arc<Self>, String> {
        if let Some(target) = previous
            && Arc::ptr_eq(&target.pipeline, pipeline)
            && target.view.texture().size() == size
            && target.view.texture().format() == format
        {
            // Only the previous uploaded frame is eligible. Its reads have
            // already been submitted to this queue. Transition back from
            // sampling without clearing the initialized image on every frame.
            encoder.transition_resources(
                std::iter::empty(),
                std::iter::once(wgpu::TextureTransition {
                    texture: target.view.texture(),
                    selector: None,
                    state: wgpu::TextureUses::COLOR_TARGET,
                }),
            );
            return Ok(Arc::clone(target));
        }

        let view = crate::renderer::wgpu::try_device_operation(device, || {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("erika-vulkan-video-rgb"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            texture.create_view(&Default::default())
        })
        .map_err(|e| format!("stage=create_native_buffer_output reason={e}"))?;
        // SAFETY: wgpu owns the image view. We only borrow its raw handle,
        // destroy the framebuffer first, and never destroy the image manually.
        let framebuffer = unsafe {
            let hal = view.as_hal::<wgpu::hal::vulkan::Api>().ok_or_else(|| {
                "stage=access_native_buffer_output_view reason=not_vulkan".to_string()
            })?;
            create_output_framebuffer(
                &pipeline.device,
                pipeline.render_pass,
                hal.raw_handle(),
                size.width,
                size.height,
            )?
        };
        let target = Arc::new(Self {
            view,
            framebuffer,
            pipeline: Arc::clone(pipeline),
        });
        establish_wgpu_output_state(encoder, &target.view);
        Ok(target)
    }
}

impl Drop for ConversionTarget {
    fn drop(&mut self) {
        // SAFETY: the final conversion's completion callback has released
        // its reference (or command recording failed before submission).
        unsafe {
            self.pipeline
                .device
                .destroy_framebuffer(self.framebuffer, None)
        };
    }
}

fn establish_wgpu_output_state(encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView) {
    let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("erika-vulkan-video-output-state"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                // Keep this store even though the following native Vulkan pass overwrites the
                // texture. Discard produced black frames on the tested Adreno 830 because the raw
                // conversion pass sits outside wgpu's resource tracking.
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
}

unsafe fn create_output_framebuffer(
    device: &ash::Device,
    render_pass: vk::RenderPass,
    output_view: vk::ImageView,
    width: u32,
    height: u32,
) -> Result<vk::Framebuffer, String> {
    let attachments = [output_view];
    let create_info = vk::FramebufferCreateInfo::default()
        .render_pass(render_pass)
        .attachments(&attachments)
        .width(width)
        .height(height)
        .layers(1);
    unsafe { device.create_framebuffer(&create_info, None) }
        .map_err(|error| vk_stage_error("create_native_buffer_output_framebuffer", error))
}
