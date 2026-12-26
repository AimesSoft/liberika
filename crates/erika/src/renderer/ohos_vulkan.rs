//! OpenHarmony OH_NativeBuffer extensions and image import.
use super::*;
use std::ffi::c_void;

pub(super) type NativeBuffer = c_void;
pub(super) const DEVICE_EVENT: &str = "ohos_vulkan";
pub(super) const BACKEND: &str = "vulkan-ohb";
pub(super) const DEVICE_NAME: &str = "erika-ohos-vulkan";
pub(super) const DESCRIPTOR_EVENT: &str = "ohos_ohb_descriptor_budget";
pub(super) const VERTEX_SHADER: &[u8] = include_bytes!("ohos_native_buffer.vert.spv");
pub(super) const FRAGMENT_SHADER: &[u8] = include_bytes!("ohos_native_buffer.frag.spv");
pub(super) const EXTENSIONS: &[&CStr] = &[
    OHOS_NATIVE_BUFFER_EXTENSION_NAME,
    OHOS_EXTERNAL_MEMORY_EXTENSION_NAME,
];
const NATIVE_BUFFER_USAGE_HW_TEXTURE: u64 = 1 << 9;
const OHOS_NATIVE_BUFFER_HANDLE_TYPE: vk::ExternalMemoryHandleTypeFlags =
    vk::ExternalMemoryHandleTypeFlags::from_raw(0x0000_2000);
const OHOS_EXTERNAL_MEMORY_EXTENSION_NAME: &CStr = c"VK_OHOS_external_memory";
const OHOS_NATIVE_BUFFER_EXTENSION_NAME: &CStr = c"VK_OHOS_native_buffer";

#[repr(C)]
struct VkNativeBufferPropertiesOhos {
    s_type: vk::StructureType,
    p_next: *mut c_void,
    allocation_size: vk::DeviceSize,
    memory_type_bits: u32,
}

#[repr(C)]
struct VkNativeBufferFormatPropertiesOhos {
    s_type: vk::StructureType,
    p_next: *mut c_void,
    format: vk::Format,
    external_format: u64,
    format_features: vk::FormatFeatureFlags,
    sampler_ycbcr_conversion_components: vk::ComponentMapping,
    suggested_ycbcr_model: vk::SamplerYcbcrModelConversion,
    suggested_ycbcr_range: vk::SamplerYcbcrRange,
    suggested_x_chroma_offset: vk::ChromaLocation,
    suggested_y_chroma_offset: vk::ChromaLocation,
}

#[repr(C)]
struct VkImportNativeBufferInfoOhos {
    s_type: vk::StructureType,
    p_next: *const c_void,
    buffer: *mut c_void,
}

#[repr(C)]
struct VkExternalFormatOhos {
    s_type: vk::StructureType,
    p_next: *mut c_void,
    external_format: u64,
}

type GetNativeBufferPropertiesOhos = unsafe extern "system" fn(
    vk::Device,
    *const c_void,
    *mut VkNativeBufferPropertiesOhos,
) -> vk::Result;

pub(super) struct ExternalMemory {
    get_native_buffer_properties: GetNativeBufferPropertiesOhos,
}

impl ExternalMemory {
    unsafe fn load(instance: &ash::Instance, device: vk::Device) -> Result<Self, String> {
        let address = unsafe {
            instance.get_device_proc_addr(device, c"vkGetNativeBufferPropertiesOHOS".as_ptr())
        }
        .ok_or_else(|| {
            "VK_OHOS_external_memory did not expose vkGetNativeBufferPropertiesOHOS".to_string()
        })?;
        Ok(Self {
            get_native_buffer_properties: unsafe {
                mem::transmute::<unsafe extern "system" fn(), GetNativeBufferPropertiesOhos>(
                    address,
                )
            },
        })
    }
}

pub(super) unsafe fn load(
    instance: &ash::Instance,
    device: &ash::Device,
) -> Result<ExternalMemory, String> {
    unsafe { ExternalMemory::load(instance, device.handle()) }
}

pub(super) fn validate_buffer(frame: &FrameDescription) -> Result<(), String> {
    if frame.usage & NATIVE_BUFFER_USAGE_HW_TEXTURE == 0 {
        return Err(format!(
            "stage=validate_ohb_frame reason=missing_gpu_sampled_usage usage=0x{:x}",
            frame.usage
        ));
    }
    Ok(())
}

pub(super) fn validate_format(properties: &BufferProperties) -> Result<(), String> {
    if properties.external_format == 0 && properties.format == vk::Format::UNDEFINED {
        return Err(format!(
            "stage=validate_ohb_format reason=missing_external_format vkFormat={}",
            properties.format.as_raw()
        ));
    }
    Ok(())
}

impl VulkanVideoInterop {
    pub(super) unsafe fn query_buffer_properties(
        &self,
        native_buffer: NonNull<c_void>,
    ) -> Result<BufferProperties, String> {
        let mut format = VkNativeBufferFormatPropertiesOhos {
            s_type: vk::StructureType::from_raw(1_000_452_002),
            p_next: std::ptr::null_mut(),
            format: vk::Format::UNDEFINED,
            external_format: 0,
            format_features: vk::FormatFeatureFlags::empty(),
            sampler_ycbcr_conversion_components: vk::ComponentMapping::default(),
            suggested_ycbcr_model: vk::SamplerYcbcrModelConversion::RGB_IDENTITY,
            suggested_ycbcr_range: vk::SamplerYcbcrRange::ITU_NARROW,
            suggested_x_chroma_offset: vk::ChromaLocation::COSITED_EVEN,
            suggested_y_chroma_offset: vk::ChromaLocation::COSITED_EVEN,
        };
        let mut properties = VkNativeBufferPropertiesOhos {
            s_type: vk::StructureType::from_raw(1_000_452_001),
            p_next: std::ptr::from_mut(&mut format).cast(),
            allocation_size: 0,
            memory_type_bits: 0,
        };
        let result = unsafe {
            (self.external_memory.get_native_buffer_properties)(
                self.device.handle(),
                native_buffer.as_ptr().cast_const(),
                &mut properties,
            )
        };
        if result != vk::Result::SUCCESS {
            return Err(vk_stage_error("query_buffer_properties", result));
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
        let mut external = VkExternalFormatOhos {
            s_type: vk::StructureType::from_raw(1_000_452_005),
            p_next: std::ptr::null_mut(),
            external_format,
        };
        let mut external_memory = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(OHOS_NATIVE_BUFFER_HANDLE_TYPE);
        if external_format != 0 {
            external_memory.p_next = std::ptr::from_mut(&mut external).cast();
        }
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
            .initial_layout(vk::ImageLayout::UNDEFINED);
        create_info.p_next = std::ptr::from_mut(&mut external_memory).cast();
        unsafe { self.device.create_image(&create_info, None) }
            .map_err(|error| vk_stage_error("create_imported_ohb_image", error))
    }

    pub(super) unsafe fn allocate_imported_memory(
        &self,
        image: vk::Image,
        native_buffer: NonNull<c_void>,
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
        let mut import = VkImportNativeBufferInfoOhos {
            s_type: vk::StructureType::from_raw(1_000_452_003),
            p_next: std::ptr::null(),
            buffer: native_buffer.as_ptr(),
        };
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
        dedicated.p_next = std::ptr::from_mut(&mut import).cast();
        let mut allocate_info = vk::MemoryAllocateInfo::default()
            .allocation_size(allocation_size)
            .memory_type_index(memory_type_index);
        allocate_info.p_next = std::ptr::from_mut(&mut dedicated).cast();
        unsafe { self.device.allocate_memory(&allocate_info, None) }
            .map_err(|error| vk_stage_error("allocate_imported_ohb_memory", error))
    }

    pub(super) unsafe fn create_ycbcr_conversion(
        &self,
        properties: &BufferProperties,
        parameters: ConversionParameters,
        via_khr: bool,
    ) -> Result<vk::SamplerYcbcrConversion, String> {
        let mut external = VkExternalFormatOhos {
            s_type: vk::StructureType::from_raw(1_000_452_005),
            p_next: std::ptr::null_mut(),
            external_format: properties.external_format,
        };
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
            create_info.p_next = std::ptr::from_mut(&mut external).cast();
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
        .map_err(|error| vk_stage_error("create_ohb_ycbcr_conversion", error))
    }
}
