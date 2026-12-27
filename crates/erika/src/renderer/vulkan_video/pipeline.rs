//! Immutable YCbCr conversion resources, keyed by the complete sampler
//! configuration, the external format and the RGB destination format.
use super::*;
use std::io::Cursor;
#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub(super) struct ConversionCacheKey {
    format: i32,
    external_format: u64,
    component_r: i32,
    component_g: i32,
    component_b: i32,
    component_a: i32,
    model: i32,
    range: i32,
    x_chroma_offset: i32,
    y_chroma_offset: i32,
    chroma_filter: i32,
    output_format: i32,
}

impl ConversionCacheKey {
    fn new(
        properties: &BufferProperties,
        parameters: ConversionParameters,
        output_format: IntermediateFormat,
    ) -> Self {
        Self {
            format: properties.import_format().as_raw(),
            external_format: properties.external_format,
            component_r: properties.components.r.as_raw(),
            component_g: properties.components.g.as_raw(),
            component_b: properties.components.b.as_raw(),
            component_a: properties.components.a.as_raw(),
            model: parameters.model.as_raw(),
            range: parameters.range.as_raw(),
            x_chroma_offset: properties.suggested_x_chroma_offset.as_raw(),
            y_chroma_offset: properties.suggested_y_chroma_offset.as_raw(),
            chroma_filter: parameters.chroma_filter.as_raw(),
            output_format: output_format.vk().as_raw(),
        }
    }
}

pub(super) struct ConversionPipeline {
    instance: ash::Instance,
    pub(super) device: ash::Device,
    ycbcr_via_khr: bool,
    pub(super) ycbcr_conversion: vk::SamplerYcbcrConversion,
    sampler: vk::Sampler,
    pub(super) descriptor_set_layout: vk::DescriptorSetLayout,
    pub(super) pipeline_layout: vk::PipelineLayout,
    pub(super) render_pass: vk::RenderPass,
    vertex_shader: vk::ShaderModule,
    fragment_shader: vk::ShaderModule,
    pub(super) pipeline: vk::Pipeline,
    _device_guard: wgpu::Device,
}

impl ConversionPipeline {
    fn empty(
        interop: &VulkanVideoInterop,
        device_guard: &wgpu::Device,
        ycbcr_via_khr: bool,
    ) -> Self {
        Self {
            instance: interop.instance.clone(),
            device: interop.device.clone(),
            ycbcr_via_khr,
            ycbcr_conversion: vk::SamplerYcbcrConversion::null(),
            sampler: vk::Sampler::null(),
            descriptor_set_layout: vk::DescriptorSetLayout::null(),
            pipeline_layout: vk::PipelineLayout::null(),
            render_pass: vk::RenderPass::null(),
            vertex_shader: vk::ShaderModule::null(),
            fragment_shader: vk::ShaderModule::null(),
            pipeline: vk::Pipeline::null(),
            _device_guard: device_guard.clone(),
        }
    }
}

impl Drop for ConversionPipeline {
    fn drop(&mut self) {
        unsafe {
            if !self.pipeline.is_null() {
                self.device.destroy_pipeline(self.pipeline, None);
            }
            if !self.pipeline_layout.is_null() {
                self.device
                    .destroy_pipeline_layout(self.pipeline_layout, None);
            }
            if !self.descriptor_set_layout.is_null() {
                self.device
                    .destroy_descriptor_set_layout(self.descriptor_set_layout, None);
            }
            if !self.render_pass.is_null() {
                self.device.destroy_render_pass(self.render_pass, None);
            }
            if !self.vertex_shader.is_null() {
                self.device.destroy_shader_module(self.vertex_shader, None);
            }
            if !self.fragment_shader.is_null() {
                self.device
                    .destroy_shader_module(self.fragment_shader, None);
            }
            if !self.sampler.is_null() {
                self.device.destroy_sampler(self.sampler, None);
            }
            if !self.ycbcr_conversion.is_null() {
                if self.ycbcr_via_khr {
                    ash::khr::sampler_ycbcr_conversion::Device::new(&self.instance, &self.device)
                        .destroy_sampler_ycbcr_conversion(self.ycbcr_conversion, None);
                } else {
                    self.device
                        .destroy_sampler_ycbcr_conversion(self.ycbcr_conversion, None);
                }
            }
        }
    }
}

impl VulkanVideoInterop {
    pub(super) unsafe fn cached_conversion(
        &self,
        wgpu_device: &wgpu::Device,
        properties: &BufferProperties,
        parameters: ConversionParameters,
        output_format: IntermediateFormat,
    ) -> Result<Arc<ConversionPipeline>, String> {
        let key = ConversionCacheKey::new(properties, parameters, output_format);
        let mut cache = self.conversion_cache.lock().map_err(|_| {
            "stage=lock_native_buffer_conversion_cache reason=mutex_poisoned".to_string()
        })?;
        if let Some(cached) = cache.get(&key) {
            return Ok(Arc::clone(cached));
        }

        let api_version = unsafe {
            self.instance
                .get_physical_device_properties(self.physical_device)
                .api_version
        };
        let mut cached =
            ConversionPipeline::empty(self, wgpu_device, api_version < vk::API_VERSION_1_1);
        cached.ycbcr_conversion =
            unsafe { self.create_ycbcr_conversion(properties, parameters, cached.ycbcr_via_khr)? };
        cached.sampler = unsafe {
            create_ycbcr_sampler(
                &self.device,
                cached.ycbcr_conversion,
                parameters.chroma_filter,
            )?
        };
        cached.descriptor_set_layout =
            unsafe { create_descriptor_set_layout(&self.device, cached.sampler)? };
        cached.pipeline_layout =
            unsafe { create_pipeline_layout(&self.device, cached.descriptor_set_layout)? };
        cached.render_pass =
            unsafe { create_output_render_pass(&self.device, output_format.vk())? };
        cached.vertex_shader = unsafe {
            create_shader_module(
                &self.device,
                platform::VERTEX_SHADER,
                "create_native_buffer_vertex_shader",
            )?
        };
        cached.fragment_shader = unsafe {
            create_shader_module(
                &self.device,
                platform::FRAGMENT_SHADER,
                "create_native_buffer_fragment_shader",
            )?
        };
        cached.pipeline = unsafe {
            create_conversion_pipeline(
                &self.device,
                cached.render_pass,
                cached.pipeline_layout,
                cached.vertex_shader,
                cached.fragment_shader,
            )?
        };

        let cached = Arc::new(cached);
        cache.insert(key, Arc::clone(&cached));
        Ok(cached)
    }
}
unsafe fn create_ycbcr_sampler(
    device: &ash::Device,
    conversion: vk::SamplerYcbcrConversion,
    filter: vk::Filter,
) -> Result<vk::Sampler, String> {
    let mut conversion_info = vk::SamplerYcbcrConversionInfo::default().conversion(conversion);
    let create_info = vk::SamplerCreateInfo::default()
        .mag_filter(filter)
        .min_filter(filter)
        .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .mip_lod_bias(0.0)
        .anisotropy_enable(false)
        .compare_enable(false)
        .min_lod(0.0)
        .max_lod(0.0)
        .border_color(vk::BorderColor::FLOAT_TRANSPARENT_BLACK)
        .unnormalized_coordinates(false)
        .push_next(&mut conversion_info);
    unsafe { device.create_sampler(&create_info, None) }
        .map_err(|error| vk_stage_error("create_native_buffer_ycbcr_sampler", error))
}

pub(super) unsafe fn create_ycbcr_image_view(
    device: &ash::Device,
    image: vk::Image,
    format: vk::Format,
    conversion: vk::SamplerYcbcrConversion,
) -> Result<vk::ImageView, String> {
    let mut conversion_info = vk::SamplerYcbcrConversionInfo::default().conversion(conversion);
    let create_info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(format)
        .components(vk::ComponentMapping::default())
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        })
        .push_next(&mut conversion_info);
    unsafe { device.create_image_view(&create_info, None) }
        .map_err(|error| vk_stage_error("create_imported_native_buffer_view", error))
}

unsafe fn create_descriptor_set_layout(
    device: &ash::Device,
    immutable_sampler: vk::Sampler,
) -> Result<vk::DescriptorSetLayout, String> {
    let immutable_samplers = [immutable_sampler];
    let bindings = [vk::DescriptorSetLayoutBinding::default()
        .binding(0)
        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
        .descriptor_count(1)
        .stage_flags(vk::ShaderStageFlags::FRAGMENT)
        .immutable_samplers(&immutable_samplers)];
    let create_info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
    unsafe { device.create_descriptor_set_layout(&create_info, None) }
        .map_err(|error| vk_stage_error("create_native_buffer_descriptor_set_layout", error))
}

unsafe fn create_pipeline_layout(
    device: &ash::Device,
    descriptor_set_layout: vk::DescriptorSetLayout,
) -> Result<vk::PipelineLayout, String> {
    let layouts = [descriptor_set_layout];
    let push_constants = [vk::PushConstantRange::default()
        .stage_flags(vk::ShaderStageFlags::FRAGMENT)
        .offset(0)
        .size((mem::size_of::<[f32; 4]>()) as u32)];
    let create_info = vk::PipelineLayoutCreateInfo::default()
        .set_layouts(&layouts)
        .push_constant_ranges(&push_constants);
    unsafe { device.create_pipeline_layout(&create_info, None) }
        .map_err(|error| vk_stage_error("create_native_buffer_pipeline_layout", error))
}

unsafe fn create_output_render_pass(
    device: &ash::Device,
    output_format: vk::Format,
) -> Result<vk::RenderPass, String> {
    let attachments = [vk::AttachmentDescription::default()
        .format(output_format)
        .samples(vk::SampleCountFlags::TYPE_1)
        .load_op(vk::AttachmentLoadOp::DONT_CARE)
        .store_op(vk::AttachmentStoreOp::STORE)
        .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
        .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
        .initial_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        .final_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)];
    let color_attachments = [vk::AttachmentReference::default()
        .attachment(0)
        .layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)];
    let subpasses = [vk::SubpassDescription::default()
        .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
        .color_attachments(&color_attachments)];
    let dependencies = [vk::SubpassDependency::default()
        .src_subpass(vk::SUBPASS_EXTERNAL)
        .dst_subpass(0)
        .src_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
        .dst_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
        .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
        .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
        .dependency_flags(vk::DependencyFlags::BY_REGION)];
    let create_info = vk::RenderPassCreateInfo::default()
        .attachments(&attachments)
        .subpasses(&subpasses)
        .dependencies(&dependencies);
    unsafe { device.create_render_pass(&create_info, None) }
        .map_err(|error| vk_stage_error("create_native_buffer_output_render_pass", error))
}

unsafe fn create_shader_module(
    device: &ash::Device,
    bytes: &[u8],
    stage: &str,
) -> Result<vk::ShaderModule, String> {
    let words = ash::util::read_spv(&mut Cursor::new(bytes))
        .map_err(|error| format!("stage={stage} reason=invalid_spirv message={error}"))?;
    let create_info = vk::ShaderModuleCreateInfo::default().code(&words);
    unsafe { device.create_shader_module(&create_info, None) }
        .map_err(|error| vk_stage_error(stage, error))
}

unsafe fn create_conversion_pipeline(
    device: &ash::Device,
    render_pass: vk::RenderPass,
    pipeline_layout: vk::PipelineLayout,
    vertex_shader: vk::ShaderModule,
    fragment_shader: vk::ShaderModule,
) -> Result<vk::Pipeline, String> {
    let main = c"main";
    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(vertex_shader)
            .name(main),
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::FRAGMENT)
            .module(fragment_shader)
            .name(main),
    ];
    let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
    let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
        .topology(vk::PrimitiveTopology::TRIANGLE_LIST)
        .primitive_restart_enable(false);
    let viewport = vk::PipelineViewportStateCreateInfo::default()
        .viewport_count(1)
        .scissor_count(1);
    let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
        .depth_clamp_enable(false)
        .rasterizer_discard_enable(false)
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::NONE)
        .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
        .depth_bias_enable(false)
        .line_width(1.0);
    let multisample = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(vk::SampleCountFlags::TYPE_1)
        .sample_shading_enable(false);
    let color_attachments = [vk::PipelineColorBlendAttachmentState::default()
        .blend_enable(false)
        .color_write_mask(
            vk::ColorComponentFlags::R
                | vk::ColorComponentFlags::G
                | vk::ColorComponentFlags::B
                | vk::ColorComponentFlags::A,
        )];
    let color_blend =
        vk::PipelineColorBlendStateCreateInfo::default().attachments(&color_attachments);
    let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);
    let create_info = [vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&vertex_input)
        .input_assembly_state(&input_assembly)
        .viewport_state(&viewport)
        .rasterization_state(&rasterization)
        .multisample_state(&multisample)
        .color_blend_state(&color_blend)
        .dynamic_state(&dynamic)
        .layout(pipeline_layout)
        .render_pass(render_pass)
        .subpass(0)];
    match unsafe { device.create_graphics_pipelines(vk::PipelineCache::null(), &create_info, None) }
    {
        Ok(mut pipelines) => Ok(pipelines.remove(0)),
        Err((pipelines, error)) => {
            for pipeline in pipelines {
                unsafe { device.destroy_pipeline(pipeline, None) };
            }
            Err(vk_stage_error(
                "create_native_buffer_conversion_pipeline",
                error,
            ))
        }
    }
}
