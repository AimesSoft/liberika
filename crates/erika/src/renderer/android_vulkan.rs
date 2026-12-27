//! Android AHardwareBuffer extensions and image import.
use super::*;
use std::ffi::c_void;

pub(super) type NativeBuffer = vk::AHardwareBuffer;
pub(super) type ExternalMemory = ash::android::external_memory_android_hardware_buffer::Device;
pub(super) const DEVICE_EVENT: &str = "android_vulkan";
pub(super) const BACKEND: &str = "vulkan-ahb";
pub(super) const DEVICE_NAME: &str = "erika-android-vulkan";
pub(super) const DESCRIPTOR_EVENT: &str = "android_ahb_descriptor_budget";
pub(super) const VERTEX_SHADER: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/android_ahb.vert.spv"));
pub(super) const FRAGMENT_SHADER: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/android_ahb.frag.spv"));
pub(super) const EXTENSIONS: &[&CStr] =
    &[ash::android::external_memory_android_hardware_buffer::NAME];
const ANDROID_HARDWARE_BUFFER_USAGE_GPU_SAMPLED_IMAGE: u64 = 1 << 8;
const ANDROID_HARDWARE_BUFFER_USAGE_PROTECTED_CONTENT: u64 = 1 << 14;

pub(super) fn load(
    instance: &ash::Instance,
    device: &ash::Device,
) -> Result<ExternalMemory, String> {
    Ok(ExternalMemory::new(instance, device))
}

pub(super) fn validate_buffer(frame: &FrameDescription) -> Result<(), String> {
    let descriptor =
        crate::android::mediacodec::describe_hardware_buffer(frame.native_buffer.cast::<c_void>());
    if descriptor.width != frame.buffer_width || descriptor.height != frame.buffer_height {
        return Err(format!(
            "stage=validate_ahb_frame reason=descriptor_extent_mismatch expected={}x{} actual={}x{}",
            frame.buffer_width, frame.buffer_height, descriptor.width, descriptor.height
        ));
    }
    if descriptor.layers != 1 {
        return Err(format!(
            "stage=validate_ahb_frame reason=unsupported_layer_count layers={}",
            descriptor.layers
        ));
    }
    if descriptor.usage & ANDROID_HARDWARE_BUFFER_USAGE_PROTECTED_CONTENT != 0 {
        return Err("stage=validate_ahb_frame reason=protected_content_not_supported".to_string());
    }
    if descriptor.usage & ANDROID_HARDWARE_BUFFER_USAGE_GPU_SAMPLED_IMAGE == 0 {
        return Err(format!(
            "stage=validate_ahb_frame reason=missing_gpu_sampled_usage usage=0x{:x}",
            descriptor.usage
        ));
    }
    Ok(())
}

pub(super) fn validate_format(properties: &BufferProperties) -> Result<(), String> {
    if properties.external_format == 0 {
        return Err(format!(
            "stage=validate_ahb_format reason=missing_external_format vkFormat={}",
            properties.format.as_raw()
        ));
    }
    Ok(())
}

impl VulkanVideoInterop {
    pub(super) unsafe fn query_buffer_properties(
        &self,
        hardware_buffer: NonNull<vk::AHardwareBuffer>,
    ) -> Result<BufferProperties, String> {
        let mut format = vk::AndroidHardwareBufferFormatPropertiesANDROID::default();
        let mut properties =
            vk::AndroidHardwareBufferPropertiesANDROID::default().push_next(&mut format);
        unsafe {
            self.external_memory
                .get_android_hardware_buffer_properties(
                    hardware_buffer.as_ptr().cast_const(),
                    &mut properties,
                )
                .map_err(|error| vk_stage_error("query_buffer_properties", error))?;
        }
        let allocation_size = properties.allocation_size;
        let memory_type_bits = properties.memory_type_bits;
        Ok(BufferProperties {
            allocation_size,
            memory_type_bits,
            format: format.format,
            external_format: format.external_format,
            format_features: format.format_features,
            components: format.sampler_ycbcr_conversion_components,
            suggested_model: format.suggested_ycbcr_model,
            suggested_range: format.suggested_ycbcr_range,
            suggested_x_chroma_offset: format.suggested_x_chroma_offset,
            suggested_y_chroma_offset: format.suggested_y_chroma_offset,
        })
    }

    pub(super) unsafe fn create_imported_image(
        &self,
        width: u32,
        height: u32,
        format: vk::Format,
        external_format: u64,
    ) -> Result<vk::Image, String> {
        let mut external_memory = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::ANDROID_HARDWARE_BUFFER_ANDROID);
        let mut external = vk::ExternalFormatANDROID::default().external_format(external_format);
        let mut create_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(vk::ImageUsageFlags::SAMPLED)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut external_memory);
        if external_format != 0 {
            create_info = create_info.push_next(&mut external);
        }
        unsafe { self.device.create_image(&create_info, None) }
            .map_err(|error| vk_stage_error("create_imported_ahb_image", error))
    }

    pub(super) unsafe fn allocate_imported_memory(
        &self,
        image: vk::Image,
        hardware_buffer: NonNull<vk::AHardwareBuffer>,
        allocation_size: vk::DeviceSize,
        memory_type_bits: u32,
    ) -> Result<vk::DeviceMemory, String> {
        let memory_type_index = choose_memory_type(
            unsafe {
                self.instance
                    .get_physical_device_memory_properties(self.physical_device)
            },
            memory_type_bits,
        )?;
        let mut import =
            vk::ImportAndroidHardwareBufferInfoANDROID::default().buffer(hardware_buffer.as_ptr());
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
        let allocate_info = vk::MemoryAllocateInfo::default()
            .allocation_size(allocation_size)
            .memory_type_index(memory_type_index)
            .push_next(&mut dedicated)
            .push_next(&mut import);
        unsafe { self.device.allocate_memory(&allocate_info, None) }
            .map_err(|error| vk_stage_error("allocate_imported_ahb_memory", error))
    }

    pub(super) unsafe fn create_ycbcr_conversion(
        &self,
        properties: &BufferProperties,
        parameters: ConversionParameters,
        via_khr: bool,
    ) -> Result<vk::SamplerYcbcrConversion, String> {
        let mut external =
            vk::ExternalFormatANDROID::default().external_format(properties.external_format);
        let mut create_info = vk::SamplerYcbcrConversionCreateInfo::default()
            .format(properties.import_format())
            .ycbcr_model(parameters.model)
            .ycbcr_range(parameters.range)
            .components(properties.components)
            .x_chroma_offset(properties.suggested_x_chroma_offset)
            .y_chroma_offset(properties.suggested_y_chroma_offset)
            .chroma_filter(parameters.chroma_filter)
            .force_explicit_reconstruction(false);
        if properties.external_format != 0 {
            create_info = create_info.push_next(&mut external);
        }
        if via_khr {
            unsafe {
                ash::khr::sampler_ycbcr_conversion::Device::new(&self.instance, &self.device)
                    .create_sampler_ycbcr_conversion(&create_info, None)
            }
        } else {
            unsafe {
                self.device
                    .create_sampler_ycbcr_conversion(&create_info, None)
            }
        }
        .map_err(|error| vk_stage_error("create_ahb_ycbcr_conversion", error))
    }
}
