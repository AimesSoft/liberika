use super::{
    AutoOutput, Failure, OutputColorSpace, Reason, Selection, Verification,
    metadata::MetadataState, negotiate, verify,
};
use crate::core::{PlayerError, Result};
use crate::renderer::wgpu::{
    AndroidNativeWindow, AttachedSurface, OutputHeadroomState, OutputMode, WgpuRenderer,
    try_device_operation,
};

// Root Cargo patches do not propagate to downstream path/git consumers.
// With an unpatched wgpu-hal the inherent method is absent and this trait
// keeps Auto safely in SDR. A generic 10-bit format is never proof of PQ.
#[allow(dead_code)]
trait NoHdr10Extension {
    fn enable_android_hdr10(&self) -> bool {
        false
    }
}
impl NoHdr10Extension for wgpu::hal::vulkan::Surface {}

pub(in crate::renderer::wgpu) fn enable_hdr10(surface: &wgpu::Surface<'_>) -> bool {
    // SAFETY: the fresh surface is unconfigured, owned exclusively by the
    // renderer and only borrowed for the duration of this call.
    unsafe { surface.as_hal::<wgpu::hal::vulkan::Api>() }
        .is_some_and(|hal| hal.enable_android_hdr10())
}

/// Per-window negotiation and verification state. The native window must
/// remain alive until wgpu has released the surface and its swapchain.
pub(in crate::renderer::wgpu) struct AndroidSurface {
    pub window: AndroidNativeWindow,
    pub auto: Option<AutoOutput>,
    pub sdr_format: wgpu::TextureFormat,
    pub backend: wgpu::Backend,
    pub formats: Vec<wgpu::TextureFormat>,
    pub requested_mode: OutputMode,
    pub headroom: OutputHeadroomState,
    pub configured: bool,
    pub metadata: MetadataState,
}

pub(in crate::renderer::wgpu) fn configure(
    device: &wgpu::Device,
    attached: &mut AttachedSurface,
    operation: &'static str,
) -> Result<bool> {
    let requested = Selection {
        format: attached.config.format,
        sdr_format: attached.android.sdr_format,
        output: attached.output,
        fallback_reason: attached.fallback_reason,
    };
    configure_output(device, attached, requested, operation)
}

fn configure_output(
    device: &wgpu::Device,
    attached: &mut AttachedSurface,
    requested: Selection,
    operation: &'static str,
) -> Result<bool> {
    // Keep the previous public selection until both WSI and ANativeWindow
    // agree. If even SDR fails, block acquisition until a configure succeeds.
    attached.android.configured = false;
    let (selected, verification, failure) = negotiate(requested, |format, color| {
        let mut config = attached.config.clone();
        config.format = format;
        try_device_operation(device, || attached.surface.configure(device, &config)).map_err(
            |error| Failure {
                reason: Reason::SurfaceConfigureFailed,
                detail: error.to_string(),
            },
        )?;
        let window = &attached.android.window;
        verify(
            color,
            || window.data_space(),
            |value| window.set_data_space(value),
        )
    })
    .map_err(|failure| {
        PlayerError::Renderer(format!(
            "Android surface configuration failed ({operation}): {}",
            failure.detail
        ))
    })?;

    if let Some(failure) = &failure
        && let Some(auto) = &mut attached.android.auto
    {
        auto.reject(failure.reason);
    }
    attached.config.format = selected.format;
    attached.output = selected.output;
    attached.native_data_space = verification.data_space(selected.output.color_space);
    attached.fallback_reason = selected.fallback_reason;
    attached.data_space_failure = failure
        .as_ref()
        .is_some_and(|f| f.reason != Reason::SurfaceConfigureFailed);
    attached.android.metadata = Default::default();
    attached.android.configured = true;
    trace_output(
        attached,
        operation,
        requested,
        Some(verification),
        failure.as_ref(),
    );
    Ok(failure.is_some())
}

fn trace_output(
    attached: &AttachedSurface,
    operation: &'static str,
    requested: Selection,
    verification: Option<Verification>,
    failure: Option<&Failure>,
) {
    let surface = &attached.android;
    let host = attached.handle.output_capabilities;
    let reason = attached.fallback_reason;
    let encoding = match attached.output.color_space {
        OutputColorSpace::Srgb => "sdr_srgb",
        OutputColorSpace::ExtendedSrgbLinear => "android_extended_linear_scrgb",
        OutputColorSpace::Bt2020Pq => "hdr10_pq",
    };
    crate::trace::diagnostic(serde_json::json!({
        "event": "video_output_mode", "renderer": "wgpu", "operation": operation,
        "stage": if reason == Reason::None { "surface_active" } else { "surface_fallback" },
        "requestedMode": format!("{:?}", surface.requested_mode),
        "activeEncoding": encoding,
        "backend": format!("{:?}", surface.backend),
        "requestedColorSpace": requested.output.color_space.label(),
        "colorSpace": attached.output.color_space.label(),
        "surfaceFormat": format!("{:?}", attached.config.format),
        "surfaceFormatClass": attached.output.surface_format.label(),
        "requestedHeadroom": surface.requested_mode.headroom(),
        "surfaceDesiredHeadroom": host.desired_headroom,
        "reportedHeadroom": surface.headroom.headroom,
        "reportedHeadroomKnown": surface.headroom.known,
        "effectiveContentHeadroom": attached.output.target.edr_headroom,
        "surfaceExtendedLinearCapable": host.extended_linear && surface.auto.is_none(),
        "surfaceHdr10Capable": host.extended_linear && surface.auto.is_some(),
        "surfaceDirectComposition": host.direct_composition,
        "availableFormats": surface.formats.iter().map(|format| format!("{format:?}")).collect::<Vec<_>>(),
        "dataSpaceBefore": verification.and_then(|v| v.before),
        "dataSpaceAfter": verification.and_then(|v| v.after),
        "dataSpaceCorrected": verification.is_some_and(Verification::corrected),
        "fallback": reason != Reason::None,
        "reasonCode": reason as i32, "reason": reason.label(),
        "detail": failure.map(|f| f.detail.as_str()),
    }).to_string());
}

impl WgpuRenderer {
    pub(in crate::renderer::wgpu) fn update_android_output_for_source(
        &mut self,
        hdr: bool,
    ) -> Result<()> {
        let Some(attached) = self.surface.as_mut() else {
            return Ok(());
        };
        let Some(auto) = attached.android.auto else {
            return Ok(());
        };
        let requested = auto.select(hdr);
        if !attached.android.configured
            || attached.config.format != requested.format
            || attached.output != requested.output
        {
            configure_output(&self.device, attached, requested, "source_changed")?;
        } else if attached.fallback_reason != requested.fallback_reason {
            // Source changed on an SDR-only display. Publish the new reason
            // without tearing down a working swapchain or counting the previous
            // dataspace verification failure again.
            attached.fallback_reason = requested.fallback_reason;
            attached.data_space_failure = false;
            trace_output(attached, "source_changed", requested, None, None);
        } else {
            return Ok(());
        }
        let state = attached.output_state();
        self.observe_attached_output(state, true);
        Ok(())
    }

    pub(in crate::renderer::wgpu) fn fallback_android_composition(
        &mut self,
        error: &PlayerError,
    ) -> Result<()> {
        let Some(plan) = self.surface.as_mut().and_then(|s| s.android.auto.as_mut()) else {
            return Err(PlayerError::Renderer(error.to_string()));
        };
        plan.reject(Reason::SurfaceConfigureFailed);
        crate::trace::diagnostic(serde_json::json!({
            "event": "video_output_mode", "renderer": "wgpu", "stage": "linear_composition_failed",
            "reason": error.to_string(), "fallback": "sdr",
        }).to_string());
        self.update_android_output_for_source(true)
    }
}
