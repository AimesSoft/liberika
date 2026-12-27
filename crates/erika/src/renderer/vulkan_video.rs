//! Vulkan video import shared by Android and OpenHarmony. Only external
//! memory, descriptor validation and platform ABI declarations live in
//! the platform modules. Imported images never enter the reusable RGB cache.
mod commands;
mod device;
mod pipeline;
#[cfg(target_os = "android")]
#[path = "android_vulkan.rs"]
mod platform;
#[cfg(target_env = "ohos")]
#[path = "ohos_vulkan.rs"]
mod platform;
mod target;

use crate::renderer::pipeline::{ColorRange, MatrixCoefficients};
use ash::vk;
use ash::vk::Handle as _;
use commands::record_conversion_commands;
pub(crate) use device::create_device;
#[cfg(target_os = "android")]
pub(super) use device::vulkan_instance_flags;
use pipeline::{ConversionCacheKey, ConversionPipeline, create_ycbcr_image_view};
use std::any::Any;
use std::collections::HashMap;
use std::ffi::CStr;
use std::fmt;
use std::mem;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
pub(crate) use target::ConversionTarget;
const MAX_PENDING_CONVERSIONS: usize = 3;

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub(crate) enum IntermediateFormat {
    #[cfg(any(target_os = "android", test))]
    Rgb10a2Unorm,
    Rgba16Float,
}

impl IntermediateFormat {
    fn wgpu(self) -> wgpu::TextureFormat {
        match self {
            #[cfg(any(target_os = "android", test))]
            Self::Rgb10a2Unorm => wgpu::TextureFormat::Rgb10a2Unorm,
            Self::Rgba16Float => wgpu::TextureFormat::Rgba16Float,
        }
    }

    fn vk(self) -> vk::Format {
        match self {
            #[cfg(any(target_os = "android", test))]
            Self::Rgb10a2Unorm => vk::Format::A2B10G10R10_UNORM_PACK32,
            Self::Rgba16Float => vk::Format::R16G16B16A16_SFLOAT,
        }
    }

    pub(crate) fn diagnostic_name(self) -> &'static str {
        match self {
            #[cfg(any(target_os = "android", test))]
            Self::Rgb10a2Unorm => "rgb10a2unorm",
            Self::Rgba16Float => "rgba16float",
        }
    }

    pub(crate) fn bytes_per_pixel(self) -> u32 {
        match self {
            #[cfg(any(target_os = "android", test))]
            Self::Rgb10a2Unorm => 4,
            Self::Rgba16Float => 8,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConversionError {
    Backpressure { pending: usize, max: usize },
    Interop(String),
}

impl fmt::Display for ConversionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backpressure { pending, max } => write!(
                formatter,
                "stage=reserve_native_buffer_conversion reason=retirement_capacity_exhausted pending={pending} max={max}"
            ),
            Self::Interop(message) => formatter.write_str(message),
        }
    }
}

impl From<String> for ConversionError {
    fn from(message: String) -> Self {
        Self::Interop(message)
    }
}

/// Pixel crop in the allocation's coordinate system. `right` and `bottom` are exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BufferCrop {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

/// Decoded native buffer with its acquire fence already signalled. The
/// owner is retained until the GPU has released foreign queue ownership.
pub(crate) struct FrameDescription {
    pub native_buffer: NonNull<platform::NativeBuffer>,
    #[cfg(target_env = "ohos")]
    pub usage: u64,
    pub buffer_width: u32,
    pub buffer_height: u32,
    pub crop: BufferCrop,
    /// Size of the intermediate RGB texture. This may be smaller than the decoded crop when the
    /// presentation surface is smaller than the video.
    pub output_width: u32,
    pub output_height: u32,
    pub color_range: ColorRange,
    pub matrix_coefficients: MatrixCoefficients,
    pub output_format: IntermediateFormat,
    pub owner: Arc<dyn Any + Send + Sync>,
}

/// Owns every native object referenced by the recorded conversion commands.
///
/// Retained by the submission callback until both command buffers have finished.
struct PendingConversion {
    device: ash::Device,
    imported_image: vk::Image,
    imported_memory: vk::DeviceMemory,
    imported_view: vk::ImageView,
    descriptor_pool: vk::DescriptorPool,
    retirement_counter: Arc<AtomicUsize>,
    _output: Arc<ConversionTarget>,
    owner: Option<Arc<dyn Any + Send + Sync>>,
}

impl PendingConversion {
    fn new(
        interop: &VulkanVideoInterop,
        owner: Arc<dyn Any + Send + Sync>,
        output: Arc<ConversionTarget>,
        reservation: PendingConversionReservation,
    ) -> Self {
        Self {
            device: interop.device.clone(),
            imported_image: vk::Image::null(),
            imported_memory: vk::DeviceMemory::null(),
            imported_view: vk::ImageView::null(),
            descriptor_pool: vk::DescriptorPool::null(),
            retirement_counter: reservation.commit(),
            _output: output,
            owner: Some(owner),
        }
    }
}

struct PendingConversionReservation {
    counter: Arc<AtomicUsize>,
    active: bool,
}

impl PendingConversionReservation {
    fn commit(mut self) -> Arc<AtomicUsize> {
        self.active = false;
        Arc::clone(&self.counter)
    }
}

impl Drop for PendingConversionReservation {
    fn drop(&mut self) {
        if self.active {
            self.counter.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for PendingConversion {
    fn drop(&mut self) {
        unsafe {
            if !self.descriptor_pool.is_null() {
                self.device
                    .destroy_descriptor_pool(self.descriptor_pool, None);
            }
            if !self.imported_view.is_null() {
                self.device.destroy_image_view(self.imported_view, None);
            }
            if !self.imported_image.is_null() {
                self.device.destroy_image(self.imported_image, None);
            }
            if !self.imported_memory.is_null() {
                self.device.free_memory(self.imported_memory, None);
            }
        }
        drop(self.owner.take());
        self.retirement_counter.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(crate) struct DeviceContext {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub supports_16bit_norm: bool,
    pub interop: VulkanVideoInterop,
}

pub(crate) struct VulkanVideoInterop {
    instance: ash::Instance,
    device: ash::Device,
    physical_device: vk::PhysicalDevice,
    queue_family_index: u32,
    external_memory: platform::ExternalMemory,
    #[cfg(target_os = "android")]
    supports_rgb10a2_intermediate: bool,
    conversion_cache: Mutex<HashMap<ConversionCacheKey, Arc<ConversionPipeline>>>,
    pending_conversions: Arc<AtomicUsize>,
    descriptor_budget_limit: u32,
    descriptor_budget_source: &'static str,
    descriptor_budget_hint: AtomicU32,
}

impl VulkanVideoInterop {
    #[cfg(target_os = "android")]
    pub(crate) fn supports_rgb10a2_intermediate(&self) -> bool {
        self.supports_rgb10a2_intermediate
    }

    /// Imports and converts one decoded native buffer into an ordinary wgpu RGB texture.
    ///
    /// The first submission initializes a private texture. Later uploads transition it
    /// back to a color target on the same queue. The native Vulkan conversion is recorded through
    /// `conversion_encoder::as_hal_mut`. wgpu deliberately forbids mixing its encoding API and the
    /// raw encoding API on one command encoder, so we submit the two finished command
    /// buffers in that order. The native pass leaves the output in `COLOR_ATTACHMENT_OPTIMAL`,
    /// matching wgpu's tracked state, so later wgpu sampling transitions are both valid and
    /// visibility-complete.
    ///
    /// # Safety
    ///
    /// `frame.native_buffer` must point to a live native buffer whose acquire fence has already
    /// signalled and its owner must keep it valid. The device, queue and previous
    /// output must belong to this renderer, with all earlier reads already submitted.
    pub(crate) unsafe fn convert_native_buffer(
        &self,
        wgpu_device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: FrameDescription,
        previous: Option<&Arc<ConversionTarget>>,
    ) -> Result<Arc<ConversionTarget>, ConversionError> {
        self.validate_wgpu_device(wgpu_device)?;
        let (visible_width, visible_height, mut output_width, mut output_height) =
            validate_frame_description(&frame)?;
        // Native wgpu callbacks are driven by device polling. Service completed
        // submissions before enforcing the bounded native buffer retirement queue so a
        // completed conversion never leaves the zero-copy path permanently full.
        wgpu_device.poll(wgpu::PollType::Poll).map_err(|error| {
            ConversionError::Interop(format!(
                "stage=poll_native_buffer_retirements reason={error}"
            ))
        })?;
        let reservation = self.reserve_pending_conversion()?;

        let FrameDescription {
            native_buffer,
            buffer_width,
            buffer_height,
            crop,
            color_range,
            matrix_coefficients,
            output_format,
            owner,
            ..
        } = frame;

        let properties = unsafe { self.query_buffer_properties(native_buffer)? };
        validate_buffer_format(&properties)?;
        let conversion = conversion_parameters(&properties, color_range, matrix_coefficients)?;
        // Minifying with nearest sampling is visibly worse than the existing full-resolution
        // conversion. Only apply the surface-sized optimization when the imported YCbCr format
        // advertises linear filtering.
        if conversion.chroma_filter != vk::Filter::LINEAR {
            output_width = visible_width;
            output_height = visible_height;
        }
        let max_dimension = wgpu_device.limits().max_texture_dimension_2d;
        if output_width > max_dimension || output_height > max_dimension {
            return Err(ConversionError::Interop(format!(
                "stage=validate_native_buffer_frame reason=output_extent_exceeds_device_limit output={output_width}x{output_height} max={max_dimension}"
            )));
        }
        let cached =
            unsafe { self.cached_conversion(wgpu_device, &properties, conversion, output_format)? };
        let mut state_encoder =
            wgpu_device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("erika-vulkan-video-state"),
            });
        let output = ConversionTarget::acquire(
            wgpu_device,
            &mut state_encoder,
            previous,
            &cached,
            wgpu::Extent3d {
                width: output_width,
                height: output_height,
                depth_or_array_layers: 1,
            },
            output_format.wgpu(),
        )?;
        let mut pending = PendingConversion::new(self, owner, Arc::clone(&output), reservation);

        pending.imported_image = unsafe {
            self.create_imported_image(
                buffer_width,
                buffer_height,
                properties.import_format(),
                properties.external_format,
            )?
        };
        pending.imported_memory = unsafe {
            self.allocate_imported_memory(
                pending.imported_image,
                native_buffer,
                properties.allocation_size,
                properties.memory_type_bits,
            )?
        };
        unsafe {
            self.device
                .bind_image_memory(pending.imported_image, pending.imported_memory, 0)
                .map_err(|error| vk_stage_error("bind_imported_native_buffer_memory", error))?;
        }

        pending.imported_view = unsafe {
            create_ycbcr_image_view(
                &self.device,
                pending.imported_image,
                properties.import_format(),
                cached.ycbcr_conversion,
            )?
        };

        let (descriptor_pool, descriptor_set) = unsafe {
            self.allocate_and_write_descriptor_set(
                cached.descriptor_set_layout,
                pending.imported_view,
                properties.external_format,
            )?
        };
        pending.descriptor_pool = descriptor_pool;

        let crop_transform = [
            crop.left as f32 / buffer_width as f32,
            crop.top as f32 / buffer_height as f32,
            visible_width as f32 / buffer_width as f32,
            visible_height as f32 / buffer_height as f32,
        ];
        let mut conversion_encoder =
            wgpu_device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("erika-vulkan-video-conversion"),
            });
        let record_result = unsafe {
            conversion_encoder.as_hal_mut::<wgpu::hal::vulkan::Api, _, _>(|hal_encoder| {
                let hal_encoder = hal_encoder.ok_or_else(|| {
                    "stage=record_native_buffer_conversion reason=not_vulkan".to_string()
                })?;
                let command_buffer = hal_encoder.raw_handle();
                if command_buffer.is_null() {
                    return Err(
                        "stage=record_native_buffer_conversion reason=no_active_command_buffer"
                            .to_string(),
                    );
                }
                record_conversion_commands(
                    &self.device,
                    command_buffer,
                    self.queue_family_index,
                    pending.imported_image,
                    cached.render_pass,
                    output.framebuffer,
                    cached.pipeline,
                    cached.pipeline_layout,
                    descriptor_set,
                    output_width,
                    output_height,
                    crop_transform,
                );
                Ok(())
            })
        };
        record_result?;

        queue.submit([state_encoder.finish(), conversion_encoder.finish()]);
        queue.on_submitted_work_done(move || drop(pending));
        Ok(output)
    }

    fn validate_wgpu_device(&self, device: &wgpu::Device) -> Result<(), String> {
        let hal_device = unsafe { device.as_hal::<wgpu::hal::vulkan::Api>() }
            .ok_or_else(|| "stage=validate_vulkan_video_device reason=not_vulkan".to_string())?;
        if hal_device.raw_device().handle() != self.device.handle()
            || hal_device.raw_physical_device() != self.physical_device
            || hal_device.queue_family_index() != self.queue_family_index
        {
            return Err(
                "stage=validate_vulkan_video_device reason=interop_device_mismatch".to_string(),
            );
        }
        Ok(())
    }

    fn reserve_pending_conversion(&self) -> Result<PendingConversionReservation, ConversionError> {
        let mut current = self.pending_conversions.load(Ordering::Acquire);
        loop {
            if current >= MAX_PENDING_CONVERSIONS {
                return Err(ConversionError::Backpressure {
                    pending: current,
                    max: MAX_PENDING_CONVERSIONS,
                });
            }
            match self.pending_conversions.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Ok(PendingConversionReservation {
                        counter: Arc::clone(&self.pending_conversions),
                        active: true,
                    });
                }
                Err(observed) => current = observed,
            }
        }
    }
}
#[derive(Clone, Copy)]
struct BufferProperties {
    allocation_size: vk::DeviceSize,
    memory_type_bits: u32,
    format: vk::Format,
    external_format: u64,
    format_features: vk::FormatFeatureFlags,
    components: vk::ComponentMapping,
    suggested_model: vk::SamplerYcbcrModelConversion,
    suggested_range: vk::SamplerYcbcrRange,
    suggested_x_chroma_offset: vk::ChromaLocation,
    suggested_y_chroma_offset: vk::ChromaLocation,
}

impl BufferProperties {
    fn import_format(&self) -> vk::Format {
        if self.external_format != 0 {
            vk::Format::UNDEFINED
        } else {
            self.format
        }
    }
}

#[derive(Clone, Copy)]
struct ConversionParameters {
    model: vk::SamplerYcbcrModelConversion,
    range: vk::SamplerYcbcrRange,
    chroma_filter: vk::Filter,
}

fn validate_frame_description(frame: &FrameDescription) -> Result<(u32, u32, u32, u32), String> {
    if frame.buffer_width == 0 || frame.buffer_height == 0 {
        return Err(format!(
            "stage=validate_native_buffer_frame reason=zero_buffer_extent width={} height={}",
            frame.buffer_width, frame.buffer_height
        ));
    }
    platform::validate_buffer(frame)?;
    let crop = frame.crop;
    if crop.left >= crop.right
        || crop.top >= crop.bottom
        || crop.right > frame.buffer_width
        || crop.bottom > frame.buffer_height
    {
        return Err(format!(
            "stage=validate_native_buffer_frame reason=invalid_crop crop={},{},{},{} buffer={}x{}",
            crop.left, crop.top, crop.right, crop.bottom, frame.buffer_width, frame.buffer_height
        ));
    }
    let visible_width = crop.right - crop.left;
    let visible_height = crop.bottom - crop.top;
    if frame.output_width == 0 || frame.output_height == 0 {
        return Err(format!(
            "stage=validate_native_buffer_frame reason=zero_output_extent width={} height={}",
            frame.output_width, frame.output_height
        ));
    }
    if frame.output_width > visible_width || frame.output_height > visible_height {
        return Err(format!(
            "stage=validate_native_buffer_frame reason=output_extent_upscales_source output={}x{} visible={}x{}",
            frame.output_width, frame.output_height, visible_width, visible_height
        ));
    }
    Ok((
        visible_width,
        visible_height,
        frame.output_width,
        frame.output_height,
    ))
}

fn validate_buffer_format(properties: &BufferProperties) -> Result<(), String> {
    if properties.allocation_size == 0 {
        return Err("stage=validate_buffer_format reason=zero_allocation_size".to_string());
    }
    if properties.memory_type_bits == 0 {
        return Err("stage=validate_buffer_format reason=no_memory_types".to_string());
    }
    platform::validate_format(properties)?;
    if !properties
        .format_features
        .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE)
    {
        return Err(format!(
            "stage=validate_buffer_format reason=not_sampleable features=0x{:x}",
            properties.format_features.as_raw()
        ));
    }
    validate_chroma_location(
        "x",
        properties.suggested_x_chroma_offset,
        properties.format_features,
    )?;
    validate_chroma_location(
        "y",
        properties.suggested_y_chroma_offset,
        properties.format_features,
    )?;
    Ok(())
}

fn validate_chroma_location(
    axis: &str,
    location: vk::ChromaLocation,
    features: vk::FormatFeatureFlags,
) -> Result<(), String> {
    let supported = if location == vk::ChromaLocation::COSITED_EVEN {
        features.contains(vk::FormatFeatureFlags::COSITED_CHROMA_SAMPLES)
    } else if location == vk::ChromaLocation::MIDPOINT {
        features.contains(vk::FormatFeatureFlags::MIDPOINT_CHROMA_SAMPLES)
    } else {
        false
    };
    if supported {
        Ok(())
    } else {
        Err(format!(
            "stage=validate_buffer_format reason=unsupported_chroma_offset axis={axis} location={} features=0x{:x}",
            location.as_raw(),
            features.as_raw()
        ))
    }
}

fn conversion_parameters(
    properties: &BufferProperties,
    color_range: ColorRange,
    matrix_coefficients: MatrixCoefficients,
) -> Result<ConversionParameters, String> {
    let model = match matrix_coefficients {
        MatrixCoefficients::Unspecified => properties.suggested_model,
        MatrixCoefficients::Identity => vk::SamplerYcbcrModelConversion::RGB_IDENTITY,
        MatrixCoefficients::Bt601 => vk::SamplerYcbcrModelConversion::YCBCR_601,
        MatrixCoefficients::Bt709 => vk::SamplerYcbcrModelConversion::YCBCR_709,
        MatrixCoefficients::Bt2020NonConstantLuminance => {
            vk::SamplerYcbcrModelConversion::YCBCR_2020
        }
    };
    if ![
        vk::SamplerYcbcrModelConversion::RGB_IDENTITY,
        vk::SamplerYcbcrModelConversion::YCBCR_IDENTITY,
        vk::SamplerYcbcrModelConversion::YCBCR_601,
        vk::SamplerYcbcrModelConversion::YCBCR_709,
        vk::SamplerYcbcrModelConversion::YCBCR_2020,
    ]
    .contains(&model)
    {
        return Err(format!(
            "stage=select_native_buffer_ycbcr_conversion reason=unsupported_model model={}",
            model.as_raw()
        ));
    }
    let range = match color_range {
        ColorRange::Unspecified => properties.suggested_range,
        ColorRange::Limited => vk::SamplerYcbcrRange::ITU_NARROW,
        ColorRange::Full => vk::SamplerYcbcrRange::ITU_FULL,
    };
    if range != vk::SamplerYcbcrRange::ITU_NARROW && range != vk::SamplerYcbcrRange::ITU_FULL {
        return Err(format!(
            "stage=select_native_buffer_ycbcr_conversion reason=unsupported_range range={}",
            range.as_raw()
        ));
    }
    let chroma_filter = if properties
        .format_features
        .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_YCBCR_CONVERSION_LINEAR_FILTER)
    {
        vk::Filter::LINEAR
    } else {
        vk::Filter::NEAREST
    };
    Ok(ConversionParameters {
        model,
        range,
        chroma_filter,
    })
}

fn choose_memory_type(
    properties: vk::PhysicalDeviceMemoryProperties,
    memory_type_bits: u32,
) -> Result<u32, String> {
    let count = properties.memory_type_count.min(32);
    let device_local = (0..count).find(|index| {
        memory_type_bits & (1 << index) != 0
            && properties.memory_types[*index as usize]
                .property_flags
                .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
    });
    device_local
        .or_else(|| (0..count).find(|index| memory_type_bits & (1 << index) != 0))
        .ok_or_else(|| {
            format!(
                "stage=select_native_buffer_memory_type reason=no_compatible_type bits=0x{memory_type_bits:x} count={count}"
            )
        })
}

fn vk_stage_error(stage: &str, error: vk::Result) -> String {
    format!("stage={stage} reason=vulkan_error code={error:?}")
}

#[cfg(test)]
mod tests {
    use super::{
        IntermediateFormat, commands::next_descriptor_budget, device::vulkan_instance_flags,
    };

    #[test]
    fn intermediate_formats_match_wgpu_vulkan_layouts() {
        assert_eq!(
            IntermediateFormat::Rgb10a2Unorm.wgpu(),
            wgpu::TextureFormat::Rgb10a2Unorm
        );
        assert_eq!(
            IntermediateFormat::Rgb10a2Unorm.vk(),
            ash::vk::Format::A2B10G10R10_UNORM_PACK32
        );
        assert_eq!(IntermediateFormat::Rgb10a2Unorm.bytes_per_pixel(), 4);
        assert_eq!(IntermediateFormat::Rgba16Float.bytes_per_pixel(), 8);
    }

    #[test]
    fn custom_vulkan_instance_disables_debug_utils_but_keeps_validation() {
        let requested = wgpu::InstanceFlags::DEBUG
            | wgpu::InstanceFlags::VALIDATION
            | wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL
            | wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER;

        let actual = vulkan_instance_flags(requested);

        assert!(!actual.contains(wgpu::InstanceFlags::DEBUG));
        assert!(actual.contains(wgpu::InstanceFlags::DISCARD_HAL_LABELS));
        assert!(actual.contains(wgpu::InstanceFlags::VALIDATION));
        assert!(actual.contains(wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL));
        assert!(actual.contains(wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER));
    }

    #[test]
    fn descriptor_budget_growth_is_bounded_and_reaches_non_power_of_two_limit() {
        assert_eq!(next_descriptor_budget(1, 7), 2);
        assert_eq!(next_descriptor_budget(2, 7), 4);
        assert_eq!(next_descriptor_budget(4, 7), 7);
        assert_eq!(next_descriptor_budget(7, 7), 7);
    }
}
