//! Static mastering/display metadata for VK_EXT_hdr_metadata. Values are
//! absolute nits and CIE xy coordinates, without DXGI's integer scaling.

use crate::core::ColorPrimaries;
use crate::renderer::pipeline::{Chromaticity, SourceColorState, primaries_coordinates};

#[derive(Debug, Clone, Copy, PartialEq)]
struct StaticMetadata {
    primaries: [Chromaticity; 3],
    white: Chromaticity,
    max_nits: f32,
    min_nits: f32,
    max_cll: f32,
    max_fall: f32,
}

impl StaticMetadata {
    fn new(source: SourceColorState) -> Self {
        let bt2020 = primaries_coordinates(ColorPrimaries::Bt2020);
        let mastering = source.hdr_metadata.and_then(|m| m.mastering_display);
        let light = source.hdr_metadata.and_then(|m| m.content_light);
        let valid = |c: &Chromaticity| c.x >= 0.0 && c.y > 0.0 && c.x + c.y <= 1.0001;
        let primaries = mastering
            .and_then(|m| m.display_primaries)
            .filter(|p| p.iter().all(valid))
            .unwrap_or([bt2020.red, bt2020.green, bt2020.blue]);
        let white = mastering
            .and_then(|m| m.white_point)
            .filter(valid)
            .unwrap_or(bt2020.white);
        // Nominal scene peak may vary with every Dolby Vision L1 block.
        // Do not turn this into dynamic mastering metadata.
        let max_nits = mastering
            .and_then(|m| m.max_luminance_nits)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(1000.0)
            .min(10_000.0);
        let min_nits = mastering
            .and_then(|m| m.min_luminance_nits)
            .filter(|v| v.is_finite() && *v >= 0.0 && *v <= max_nits)
            .unwrap_or(0.0);
        let max_cll = light
            .and_then(|l| l.max_content_light_level_nits())
            .unwrap_or(0.0)
            .min(10_000.0);
        let max_fall = light
            .and_then(|l| l.max_frame_average_light_level_nits())
            .unwrap_or(0.0)
            .min(10_000.0);
        Self {
            primaries,
            white,
            max_nits,
            min_nits,
            max_cll,
            max_fall,
        }
    }
}

#[derive(Default)]
pub(in crate::renderer::wgpu) struct MetadataState {
    last: Option<StaticMetadata>,
    unavailable: bool,
}

impl MetadataState {
    /// A missing optional extension is a capability, not a failed present.
    /// Query it just once per swapchain, and resend on content changes.
    fn update(
        &mut self,
        source: SourceColorState,
        send: impl FnOnce(StaticMetadata) -> Option<bool>,
    ) -> Option<bool> {
        if self.unavailable {
            return None;
        }
        let metadata = StaticMetadata::new(source);
        if self.last == Some(metadata) {
            return None;
        }
        let result = send(metadata);
        self.last = Some(metadata);
        self.unavailable = result.is_none();
        result
    }

    #[cfg(target_os = "android")]
    pub(in crate::renderer::wgpu) fn publish(
        &mut self,
        device: &wgpu::Device,
        surface: &wgpu::Surface<'_>,
        window: &crate::android::AndroidNativeWindow,
        source: SourceColorState,
    ) -> Option<bool> {
        use ash::vk;
        self.update(source, |m| {
            // The Android Vulkan loader only exposes VK_EXT_hdr_metadata when
            // the has_HDR_display board config is true, and rejects device
            // creation that requests an unadvertised extension. HDR-capable
            // displays can leave that config unset, so fall back to the
            // window's own metadata hooks instead of giving up.
            let vulkan_device = unsafe { device.as_hal::<wgpu::hal::vulkan::Api>() };
            let has_extension = vulkan_device.as_ref().is_some_and(|device| {
                device
                    .enabled_device_extensions()
                    .contains(&ash::ext::hdr_metadata::NAME)
            });
            if let Some(device) = vulkan_device
                && has_extension
                && let Some(surface) = unsafe { surface.as_hal::<wgpu::hal::vulkan::Api>() }
                && let Some(swapchain) = surface.raw_native_swapchain()
            {
                let ext = ash::ext::hdr_metadata::Device::new(
                    device.shared_instance().raw_instance(),
                    device.raw_device(),
                );
                let xy = |c: Chromaticity| vk::XYColorEXT { x: c.x, y: c.y };
                let data = vk::HdrMetadataEXT {
                    display_primary_red: xy(m.primaries[0]),
                    display_primary_green: xy(m.primaries[1]),
                    display_primary_blue: xy(m.primaries[2]),
                    white_point: xy(m.white),
                    max_luminance: m.max_nits,
                    min_luminance: m.min_nits,
                    max_content_light_level: m.max_cll,
                    max_frame_average_light_level: m.max_fall,
                    ..Default::default()
                };
                // SAFETY: enabled extension, live native swapchain on this
                // device, and one initialized record for one swapchain.
                unsafe { ext.set_hdr_metadata(&[swapchain], &[data]) };
                return Some(true);
            }
            let smpte = crate::android::Smpte2086Metadata {
                display_primary_red: [m.primaries[0].x, m.primaries[0].y],
                display_primary_green: [m.primaries[1].x, m.primaries[1].y],
                display_primary_blue: [m.primaries[2].x, m.primaries[2].y],
                white_point: [m.white.x, m.white.y],
                max_luminance: m.max_nits,
                min_luminance: m.min_nits,
            };
            let cta = crate::android::Cta8613Metadata {
                max_content_light_level: m.max_cll,
                max_frame_average_light_level: m.max_fall,
            };
            match window.set_hdr_metadata(&smpte, &cta) {
                Ok(()) => Some(true),
                Err(error) => {
                    crate::trace::diagnostic(
                        serde_json::json!({
                            "event": "video_output_mode",
                            "stage": "hdr10_metadata_unavailable",
                            "reason": error,
                        })
                        .to_string(),
                    );
                    Some(false)
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TransferFunction;
    use crate::renderer::pipeline::{ContentLightMetadata, HdrMetadata, MasteringDisplayMetadata};

    #[test]
    fn metadata_changes_are_scoped_to_the_swapchain_and_ignore_dynamic_peaks() {
        let mut source = SourceColorState::new(ColorPrimaries::Bt2020, TransferFunction::Pq);
        let mut state = MetadataState::default();
        assert_eq!(state.update(source, |_| Some(true)), Some(true));
        source.nominal_peak_nits = 1800.0;
        assert_eq!(state.update(source, |_| unreachable!()), None);
        source.hdr_metadata = Some(HdrMetadata::new(
            Some(MasteringDisplayMetadata {
                display_primaries: None,
                white_point: Some(Chromaticity::new(f32::NAN, 0.1)),
                min_luminance_nits: Some(0.001),
                max_luminance_nits: Some(4000.0),
            }),
            Some(ContentLightMetadata {
                max_content_light_level_nits: 2500,
                max_frame_average_light_level_nits: 430,
            }),
        ));
        assert_eq!(
            state.update(source, |m| {
                assert_eq!(m.max_nits, 4000.0);
                assert_eq!(m.min_nits, 0.001);
                assert_eq!(m.max_cll, 2500.0);
                assert_eq!(m.max_fall, 430.0);
                assert_eq!(m.white, primaries_coordinates(ColorPrimaries::Bt2020).white);
                Some(true)
            }),
            Some(true)
        );
        let mut resized = MetadataState::default();
        assert_eq!(resized.update(source, |_| None), None);
        source.hdr_metadata = None;
        assert_eq!(resized.update(source, |_| unreachable!()), None);
    }
}
