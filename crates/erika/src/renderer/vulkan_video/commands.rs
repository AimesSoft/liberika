//! Descriptor allocation, queue ownership transfers and native draw commands.
use super::*;
impl VulkanVideoInterop {
    pub(super) unsafe fn allocate_and_write_descriptor_set(
        &self,
        descriptor_set_layout: vk::DescriptorSetLayout,
        imported_view: vk::ImageView,
        external_format: u64,
    ) -> Result<(vk::DescriptorPool, vk::DescriptorSet), String> {
        let limit = self.descriptor_budget_limit.max(1);
        let mut budget = self
            .descriptor_budget_hint
            .load(Ordering::Acquire)
            .clamp(1, limit);

        loop {
            let descriptor_pool = unsafe { create_descriptor_pool(&self.device, budget) }.map_err(
                |error| {
                    format!(
                        "stage=create_native_buffer_descriptor_pool reason=vulkan_error code={error:?} budget={budget} limit={limit} source={} externalFormat={external_format}",
                        self.descriptor_budget_source
                    )
                },
            )?;
            match unsafe {
                allocate_descriptor_set(&self.device, descriptor_pool, descriptor_set_layout)
            } {
                Ok(descriptor_set) => {
                    unsafe {
                        write_descriptor_set(&self.device, descriptor_set, imported_view);
                    }
                    let previous = self
                        .descriptor_budget_hint
                        .fetch_max(budget, Ordering::AcqRel);
                    if budget > previous {
                        crate::trace::diagnostic(
                            serde_json::json!({
                                "event": platform::DESCRIPTOR_EVENT,
                                "stage": "active",
                                "budget": budget,
                                "previousBudget": previous,
                                "limit": limit,
                                "source": self.descriptor_budget_source,
                                "externalFormat": external_format,
                            })
                            .to_string(),
                        );
                    }
                    return Ok((descriptor_pool, descriptor_set));
                }
                Err(vk::Result::ERROR_OUT_OF_POOL_MEMORY) if budget < limit => {
                    unsafe {
                        self.device.destroy_descriptor_pool(descriptor_pool, None);
                    }
                    let next = next_descriptor_budget(budget, limit);
                    crate::trace::diagnostic(
                        serde_json::json!({
                            "event": platform::DESCRIPTOR_EVENT,
                            "stage": "retry",
                            "failedBudget": budget,
                            "nextBudget": next,
                            "limit": limit,
                            "source": self.descriptor_budget_source,
                            "externalFormat": external_format,
                            "reason": "VK_ERROR_OUT_OF_POOL_MEMORY",
                        })
                        .to_string(),
                    );
                    budget = next;
                }
                Err(error) => {
                    unsafe {
                        self.device.destroy_descriptor_pool(descriptor_pool, None);
                    }
                    return Err(format!(
                        "stage=allocate_native_buffer_descriptor_set reason=vulkan_error code={error:?} budget={budget} limit={limit} source={} externalFormat={external_format}",
                        self.descriptor_budget_source
                    ));
                }
            }
        }
    }
}
pub(super) fn next_descriptor_budget(current: u32, limit: u32) -> u32 {
    current.saturating_mul(2).min(limit).max(1)
}

unsafe fn create_descriptor_pool(
    device: &ash::Device,
    descriptor_count: u32,
) -> Result<vk::DescriptorPool, vk::Result> {
    let pool_sizes = [vk::DescriptorPoolSize::default()
        .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
        .descriptor_count(descriptor_count)];
    let create_info = vk::DescriptorPoolCreateInfo::default()
        .max_sets(1)
        .pool_sizes(&pool_sizes);
    unsafe { device.create_descriptor_pool(&create_info, None) }
}

unsafe fn allocate_descriptor_set(
    device: &ash::Device,
    descriptor_pool: vk::DescriptorPool,
    descriptor_set_layout: vk::DescriptorSetLayout,
) -> Result<vk::DescriptorSet, vk::Result> {
    let layouts = [descriptor_set_layout];
    let allocate_info = vk::DescriptorSetAllocateInfo::default()
        .descriptor_pool(descriptor_pool)
        .set_layouts(&layouts);
    let descriptor_set = unsafe { device.allocate_descriptor_sets(&allocate_info) }?
        .into_iter()
        .next()
        .ok_or(vk::Result::ERROR_UNKNOWN)?;
    Ok(descriptor_set)
}

unsafe fn write_descriptor_set(
    device: &ash::Device,
    descriptor_set: vk::DescriptorSet,
    imported_view: vk::ImageView,
) {
    let image_info = [vk::DescriptorImageInfo::default()
        .image_view(imported_view)
        .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
    let writes = [vk::WriteDescriptorSet::default()
        .dst_set(descriptor_set)
        .dst_binding(0)
        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
        .image_info(&image_info)];
    unsafe { device.update_descriptor_sets(&writes, &[]) };
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn record_conversion_commands(
    device: &ash::Device,
    command_buffer: vk::CommandBuffer,
    queue_family_index: u32,
    imported_image: vk::Image,
    render_pass: vk::RenderPass,
    framebuffer: vk::Framebuffer,
    pipeline: vk::Pipeline,
    pipeline_layout: vk::PipelineLayout,
    descriptor_set: vk::DescriptorSet,
    width: u32,
    height: u32,
    crop_transform: [f32; 4],
) {
    let subresource_range = vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    };
    let acquire = [vk::ImageMemoryBarrier::default()
        .src_access_mask(vk::AccessFlags::empty())
        .dst_access_mask(vk::AccessFlags::SHADER_READ)
        .old_layout(vk::ImageLayout::GENERAL)
        .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
        .src_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
        .dst_queue_family_index(queue_family_index)
        .image(imported_image)
        .subresource_range(subresource_range)];
    unsafe {
        device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &acquire,
        );
    }

    let begin_info = vk::RenderPassBeginInfo::default()
        .render_pass(render_pass)
        .framebuffer(framebuffer)
        .render_area(vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent: vk::Extent2D { width, height },
        });
    unsafe {
        device.cmd_begin_render_pass(command_buffer, &begin_info, vk::SubpassContents::INLINE);
        device.cmd_set_viewport(
            command_buffer,
            0,
            &[vk::Viewport {
                x: 0.0,
                y: 0.0,
                width: width as f32,
                height: height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            }],
        );
        device.cmd_set_scissor(
            command_buffer,
            0,
            &[vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent: vk::Extent2D { width, height },
            }],
        );
        device.cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::GRAPHICS, pipeline);
        device.cmd_bind_descriptor_sets(
            command_buffer,
            vk::PipelineBindPoint::GRAPHICS,
            pipeline_layout,
            0,
            &[descriptor_set],
            &[],
        );
        let push_constants = std::slice::from_raw_parts(
            crop_transform.as_ptr().cast::<u8>(),
            mem::size_of_val(&crop_transform),
        );
        device.cmd_push_constants(
            command_buffer,
            pipeline_layout,
            vk::ShaderStageFlags::FRAGMENT,
            0,
            push_constants,
        );
        device.cmd_draw(command_buffer, 3, 1, 0, 0);
        device.cmd_end_render_pass(command_buffer);
    }

    let release = [vk::ImageMemoryBarrier::default()
        .src_access_mask(vk::AccessFlags::SHADER_READ)
        .dst_access_mask(vk::AccessFlags::empty())
        .old_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
        .new_layout(vk::ImageLayout::GENERAL)
        .src_queue_family_index(queue_family_index)
        .dst_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
        .image(imported_image)
        .subresource_range(subresource_range)];
    unsafe {
        device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::PipelineStageFlags::BOTTOM_OF_PIPE,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &release,
        );
    }
}
