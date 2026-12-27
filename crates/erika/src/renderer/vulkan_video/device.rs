//! Vulkan instance, adapter and external-memory device negotiation.
use super::*;
use std::collections::HashSet;
use wgpu::hal::Instance as _;
#[derive(Debug, Clone, Copy)]
struct YcbcrDescriptorBudgetPolicy {
    limit: u32,
    source: &'static str,
}

pub(in crate::renderer) fn vulkan_instance_flags(
    mut flags: wgpu::InstanceFlags,
) -> wgpu::InstanceFlags {
    // `wgpu::Instance::from_hal` currently reconstructs the wgpu-core
    // instance with `InstanceFlags::default()`, so DISCARD_HAL_LABELS from the
    // HAL descriptor does not reach wgpu-core. If VK_EXT_debug_utils remains
    // enabled, those regenerated labels still call into the vendor object's
    // naming hook. Android Emulator's ranchu driver dereferences a null object
    // there during device creation. Even plain Vulkan adapter creation
    // can hang with debug utils enabled and no labels. Keep validation and
    // indirect validation independent from the object naming extension.
    flags.remove(wgpu::InstanceFlags::DEBUG);
    flags.insert(wgpu::InstanceFlags::DISCARD_HAL_LABELS);
    flags
}

pub(crate) fn create_device() -> Result<DeviceContext, String> {
    let requested_instance_flags = wgpu::InstanceFlags::from_build_config().with_env();
    let instance_flags = vulkan_instance_flags(requested_instance_flags);
    if requested_instance_flags.contains(wgpu::InstanceFlags::DEBUG) {
        crate::trace::diagnostic(
            serde_json::json!({
                "event": platform::DEVICE_EVENT,
                "stage": "debug_utils_disabled",
                "backendCandidate": platform::BACKEND,
                "validationEnabled": instance_flags.intersects(
                    wgpu::InstanceFlags::VALIDATION
                        | wgpu::InstanceFlags::GPU_BASED_VALIDATION
                ),
                "indirectValidationEnabled": instance_flags
                    .contains(wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL),
                "objectLabelsEnabled": false,
                "reason": "wgpu_from_hal_does_not_preserve_discard_hal_labels",
                "action": "disable_vk_ext_debug_utils_keep_validation",
            })
            .to_string(),
        );
    }
    let hal_descriptor = wgpu::hal::InstanceDescriptor {
        name: platform::DEVICE_NAME,
        flags: instance_flags,
        memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
        backend_options: wgpu::BackendOptions::default(),
        telemetry: None,
        display: None,
    };
    let hal_instance = unsafe {
        wgpu::hal::vulkan::Instance::init_with_callback(
            &hal_descriptor,
            Some(Box::new(|args| {
                let api_version = args
                    .entry
                    .try_enumerate_instance_version()
                    .ok()
                    .flatten()
                    .unwrap_or(vk::API_VERSION_1_0);
                if api_version >= vk::API_VERSION_1_1 {
                    return;
                }
                let available = args
                    .entry
                    .enumerate_instance_extension_properties(None)
                    .unwrap_or_default();
                for required in [
                    ash::khr::get_physical_device_properties2::NAME,
                    ash::khr::external_memory_capabilities::NAME,
                ] {
                    if available
                        .iter()
                        .any(|extension| extension.extension_name_as_c_str().ok() == Some(required))
                        && !args.extensions.contains(&required)
                    {
                        args.extensions.push(required);
                    }
                }
            })),
        )
    }
    .map_err(|error| format!("custom Vulkan instance creation failed: {error}"))?;

    let instance_api_version = hal_instance.shared_instance().instance_api_version();
    if instance_api_version < vk::API_VERSION_1_1 {
        for required in [
            ash::khr::get_physical_device_properties2::NAME,
            ash::khr::external_memory_capabilities::NAME,
        ] {
            if !hal_instance
                .shared_instance()
                .extensions()
                .contains(&required)
            {
                return Err(format!(
                    "Vulkan 1.0 adapter lacks required instance extension {}",
                    required.to_string_lossy()
                ));
            }
        }
    }

    let mut exposed = unsafe { hal_instance.enumerate_adapters(None) };
    if exposed.is_empty() {
        return Err("custom Vulkan instance found no adapters".to_string());
    }
    exposed.sort_by_key(|adapter| adapter_rank(adapter.info.device_type));
    let exposed = exposed.remove(0);

    let instance = unsafe { wgpu::Instance::from_hal::<wgpu::hal::vulkan::Api>(hal_instance) };
    let adapter = unsafe { instance.create_adapter_from_hal::<wgpu::hal::vulkan::Api>(exposed) };
    let adapter_limits = adapter.limits();
    let supports_16bit_norm = adapter
        .features()
        .contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM);
    #[cfg(target_os = "android")]
    let rgb10a2_features = adapter.get_texture_format_features(wgpu::TextureFormat::Rgb10a2Unorm);
    #[cfg(target_os = "android")]
    let supports_rgb10a2_intermediate = rgb10a2_features
        .allowed_usages
        .contains(wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING)
        && rgb10a2_features
            .flags
            .contains(wgpu::TextureFormatFeatureFlags::FILTERABLE);
    let required_features = if supports_16bit_norm {
        wgpu::Features::TEXTURE_FORMAT_16BIT_NORM
    } else {
        wgpu::Features::empty()
    };
    let required_limits = wgpu::Limits::downlevel_defaults()
        .using_resolution(adapter_limits.clone())
        .using_alignment(adapter_limits);
    let memory_hints = wgpu::MemoryHints::default();

    let hal_adapter = unsafe {
        adapter
            .as_hal::<wgpu::hal::vulkan::Api>()
            .ok_or_else(|| "wgpu Vulkan adapter handle is unavailable".to_string())?
    };
    let physical_device = hal_adapter.raw_physical_device();
    let shared_instance = hal_adapter.shared_instance();
    let raw_instance = shared_instance.raw_instance();
    let physical_properties =
        unsafe { raw_instance.get_physical_device_properties(physical_device) };
    let physical_api_version = physical_properties.api_version;
    let available_extensions =
        unsafe { raw_instance.enumerate_device_extension_properties(physical_device) }
            .map_err(|error| format!("Vulkan device extension enumeration failed: {error:?}"))?;
    let available_extension_names = available_extensions
        .iter()
        .filter_map(|extension| extension.extension_name_as_c_str().ok())
        .collect::<HashSet<_>>();
    let required_extensions = required_device_extensions(physical_api_version);
    let missing_extensions = required_extensions
        .iter()
        .copied()
        .filter(|extension| !available_extension_names.contains(extension))
        .map(|extension| extension.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    if !missing_extensions.is_empty() {
        return Err(format!(
            "Vulkan adapter lacks native buffer extensions: {}",
            missing_extensions.join(", ")
        ));
    }
    if !sampler_ycbcr_conversion_supported(shared_instance, physical_device, physical_api_version) {
        return Err("Vulkan samplerYcbcrConversion feature is unavailable".to_string());
    }
    let descriptor_budget_policy = ycbcr_descriptor_budget_policy(
        shared_instance,
        physical_device,
        &physical_properties,
        &available_extension_names,
    );
    crate::trace::diagnostic(
        serde_json::json!({
            "event": platform::DESCRIPTOR_EVENT,
            "stage": "configured",
            "limit": descriptor_budget_policy.limit,
            "source": descriptor_budget_policy.source,
            "maxPerStageDescriptorSamplers": physical_properties.limits.max_per_stage_descriptor_samplers,
            "maxPerStageDescriptorSampledImages": physical_properties.limits.max_per_stage_descriptor_sampled_images,
            "maxDescriptorSetSamplers": physical_properties.limits.max_descriptor_set_samplers,
            "maxDescriptorSetSampledImages": physical_properties.limits.max_descriptor_set_sampled_images,
        })
        .to_string(),
    );

    let mut enable_ycbcr =
        vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default().sampler_ycbcr_conversion(true);
    let callback_extensions = required_extensions.clone();
    let hal_open_device = unsafe {
        hal_adapter.open_with_callback(
            required_features,
            &required_limits,
            &memory_hints,
            Some(Box::new(|args| {
                for extension in callback_extensions {
                    if !args.extensions.contains(&extension) {
                        args.extensions.push(extension);
                    }
                }
                enable_ycbcr.p_next = args.create_info.p_next.cast_mut();
                args.create_info.p_next = std::ptr::from_ref(&enable_ycbcr).cast();
            })),
        )
    }
    .map_err(|error| format!("custom Vulkan device creation failed: {error:?}"))?;
    drop(hal_adapter);

    let descriptor = wgpu::DeviceDescriptor {
        label: Some("erika-wgpu-device"),
        required_features,
        required_limits,
        memory_hints,
        experimental_features: wgpu::ExperimentalFeatures::default(),
        trace: wgpu::Trace::Off,
    };
    let (device, queue) = unsafe {
        adapter.create_device_from_hal::<wgpu::hal::vulkan::Api>(hal_open_device, &descriptor)
    }
    .map_err(|error| format!("wgpu wrapping custom Vulkan device failed: {error}"))?;

    let interop = unsafe {
        let hal_device = device
            .as_hal::<wgpu::hal::vulkan::Api>()
            .ok_or_else(|| "wgpu Vulkan device handle is unavailable".to_string())?;
        let raw_instance = hal_device.shared_instance().raw_instance().clone();
        let raw_device = hal_device.raw_device().clone();
        VulkanVideoInterop {
            external_memory: platform::load(&raw_instance, &raw_device)?,
            instance: raw_instance,
            device: raw_device,
            physical_device: hal_device.raw_physical_device(),
            queue_family_index: hal_device.queue_family_index(),
            #[cfg(target_os = "android")]
            supports_rgb10a2_intermediate,
            conversion_cache: Mutex::new(HashMap::new()),
            pending_conversions: Arc::new(AtomicUsize::new(0)),
            descriptor_budget_limit: descriptor_budget_policy.limit,
            descriptor_budget_source: descriptor_budget_policy.source,
            descriptor_budget_hint: AtomicU32::new(1),
        }
    };

    Ok(DeviceContext {
        instance,
        adapter,
        device,
        queue,
        supports_16bit_norm,
        interop,
    })
}

fn adapter_rank(device_type: wgpu::DeviceType) -> u8 {
    match device_type {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Other => 3,
        wgpu::DeviceType::Cpu => 4,
    }
}

fn required_device_extensions(api_version: u32) -> Vec<&'static CStr> {
    let mut extensions = platform::EXTENSIONS.to_vec();
    extensions.push(ash::ext::queue_family_foreign::NAME);
    if api_version < vk::API_VERSION_1_1 {
        extensions.extend([
            ash::khr::maintenance1::NAME,
            ash::khr::bind_memory2::NAME,
            ash::khr::get_memory_requirements2::NAME,
            ash::khr::sampler_ycbcr_conversion::NAME,
            ash::khr::external_memory::NAME,
            ash::khr::dedicated_allocation::NAME,
        ]);
    }
    extensions
}

fn sampler_ycbcr_conversion_supported(
    instance: &wgpu::hal::vulkan::InstanceShared,
    physical_device: vk::PhysicalDevice,
    api_version: u32,
) -> bool {
    let mut ycbcr = vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default();
    let mut features = vk::PhysicalDeviceFeatures2::default().push_next(&mut ycbcr);
    unsafe {
        if instance.instance_api_version() >= vk::API_VERSION_1_1
            && api_version >= vk::API_VERSION_1_1
        {
            instance
                .raw_instance()
                .get_physical_device_features2(physical_device, &mut features);
        } else {
            let loader = ash::khr::get_physical_device_properties2::Instance::new(
                instance.entry(),
                instance.raw_instance(),
            );
            loader.get_physical_device_features2(physical_device, &mut features);
        }
    }
    ycbcr.sampler_ycbcr_conversion == vk::TRUE
}

fn ycbcr_descriptor_budget_policy(
    instance: &wgpu::hal::vulkan::InstanceShared,
    physical_device: vk::PhysicalDevice,
    physical_properties: &vk::PhysicalDeviceProperties,
    available_extension_names: &HashSet<&CStr>,
) -> YcbcrDescriptorBudgetPolicy {
    // wgpu-hal 29 creates its Vulkan instance with API 1.3 at most. Its
    // `instance_api_version()` reports the loader version, not the negotiated
    // VkApplicationInfo version, so a 1.4 loader must not be treated as enabling
    // maintenance6 core structures on this instance. Query the KHR property only
    // when the physical device explicitly enumerates the extension; once wgpu
    // negotiates Vulkan 1.4 this gate can grow a genuine core branch.
    let maintenance6_source = if available_extension_names.contains(ash::khr::maintenance6::NAME) {
        Some("VK_KHR_maintenance6")
    } else {
        None
    };

    if let Some(source) = maintenance6_source {
        let mut maintenance6 = vk::PhysicalDeviceMaintenance6PropertiesKHR::default();
        let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut maintenance6);
        unsafe {
            if instance.instance_api_version() >= vk::API_VERSION_1_1 {
                instance
                    .raw_instance()
                    .get_physical_device_properties2(physical_device, &mut properties);
            } else {
                let loader = ash::khr::get_physical_device_properties2::Instance::new(
                    instance.entry(),
                    instance.raw_instance(),
                );
                loader.get_physical_device_properties2(physical_device, &mut properties);
            }
        }
        if maintenance6.max_combined_image_sampler_descriptor_count > 0 {
            return YcbcrDescriptorBudgetPolicy {
                limit: maintenance6.max_combined_image_sampler_descriptor_count,
                source,
            };
        }
        crate::trace::diagnostic(
            serde_json::json!({
                "event": platform::DESCRIPTOR_EVENT,
                "stage": "maintenance6_invalid",
                "source": source,
                "reportedLimit": maintenance6.max_combined_image_sampler_descriptor_count,
                "action": "fall_back_to_descriptor_layout_limits",
            })
            .to_string(),
        );
    }

    let limits = physical_properties.limits;
    let limit = [
        limits.max_per_stage_descriptor_samplers,
        limits.max_per_stage_descriptor_sampled_images,
        limits.max_descriptor_set_samplers,
        limits.max_descriptor_set_sampled_images,
    ]
    .into_iter()
    .min()
    .unwrap_or(1)
    .max(1);
    YcbcrDescriptorBudgetPolicy {
        limit,
        source: "descriptor layout limits",
    }
}
