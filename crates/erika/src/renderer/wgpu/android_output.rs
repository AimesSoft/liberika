//! Android SurfaceView output negotiation. An HDR-capable panel, a native
//! composition path, a matching Vulkan format/color space pair and a verified
//! ANativeWindow dataspace are independent requirements.

use super::{
    OutputColorSpace, OutputDescription, OutputFallbackReason as Reason, SurfaceOutputCapabilities,
    WgpuSurfaceOutputSelection as Selection,
};

#[cfg(target_os = "android")]
mod native;
#[cfg(target_os = "android")]
pub(super) use native::{AndroidSurface, configure, enable_hdr10};
mod metadata;

// android/data_space.h. These values are distinct from Vulkan color spaces.
const SRGB: i32 = 0x0881_0000;
const SCRGB_LINEAR: i32 = 0x1841_0000;
const BT2020_PQ: i32 = 0x09c6_0000;

#[derive(Debug, Clone, Copy)]
pub(super) struct AutoOutput {
    sdr: wgpu::TextureFormat,
    unavailable: Reason,
}

impl AutoOutput {
    pub(super) fn eligible(
        host: SurfaceOutputCapabilities,
        backend: wgpu::Backend,
        opaque: bool,
    ) -> Reason {
        if host.fallback_reason != Reason::None {
            host.fallback_reason
        } else if !host.extended_linear {
            // The existing ABI eligibility bit refers to the requested
            // signal. In Auto, Kotlin specifically checks HDR_TYPE_HDR10.
            Reason::DisplayHdrUnsupported
        } else if !host.direct_composition {
            Reason::HybridCompositionRequired
        } else if !opaque {
            Reason::Hdr10OpaqueSurfaceRequired
        } else if backend != wgpu::Backend::Vulkan {
            Reason::WgpuBackendNotVulkan
        } else {
            Reason::None
        }
    }

    pub(super) fn new(
        eligibility: Reason,
        hdr10_wsi: bool,
        formats: &[wgpu::TextureFormat],
    ) -> Option<Self> {
        // When opted in, the patched Vulkan HAL reserves RGB10A2 for
        // ST2084. It cannot also serve as the fallback SDR format.
        let sdr = super::preferred_sdr_surface_format(formats)
            .filter(|format| !hdr10_wsi || *format != wgpu::TextureFormat::Rgb10a2Unorm)?;
        let unavailable = if eligibility != Reason::None {
            eligibility
        } else if !hdr10_wsi || !formats.contains(&wgpu::TextureFormat::Rgb10a2Unorm) {
            Reason::Hdr10SurfaceFormatUnavailable
        } else {
            Reason::None
        };
        Some(Self { sdr, unavailable })
    }

    pub(super) fn select(self, source_hdr: bool) -> Selection {
        let pq = source_hdr && self.unavailable == Reason::None;
        Selection {
            format: if pq {
                wgpu::TextureFormat::Rgb10a2Unorm
            } else {
                self.sdr
            },
            sdr_format: self.sdr,
            output: if pq {
                OutputDescription::hdr10()
            } else {
                OutputDescription::sdr()
            },
            fallback_reason: if source_hdr {
                self.unavailable
            } else {
                Reason::None
            },
        }
    }

    /// A failed configure or readback is sticky until the window is
    /// reattached. Retrying a broken swapchain every frame stalls playback.
    fn reject(&mut self, reason: Reason) {
        self.unavailable = reason;
    }
}

#[derive(Debug)]
struct Failure {
    reason: Reason,
    detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Verification {
    before: Option<i32>,
    after: Option<i32>,
}

impl Verification {
    fn data_space(self, color: OutputColorSpace) -> i32 {
        // Keep the public SDR sentinel on devices that report a dataspace too.
        if color == OutputColorSpace::Srgb {
            -1
        } else {
            self.after.unwrap_or(-1)
        }
    }

    fn corrected(self) -> bool {
        self.before != self.after
    }
}

fn verify(
    color: OutputColorSpace,
    get: impl Fn() -> Result<i32, String>,
    set: impl Fn(i32) -> Result<(), String>,
) -> Result<Verification, Failure> {
    let (expected, reason) = match color {
        OutputColorSpace::Bt2020Pq => (BT2020_PQ, Reason::Bt2020PqDataSpaceVerificationFailed),
        OutputColorSpace::ExtendedSrgbLinear => {
            (SCRGB_LINEAR, Reason::ScrgbDataSpaceVerificationFailed)
        }
        OutputColorSpace::Srgb => (SRGB, Reason::SurfaceConfigureFailed),
    };
    let before = match get() {
        // Leave normal SDR surfaces alone. Reset only an explicit, stale HDR
        // tag left behind by WSI after HDR -> SDR or a failed promotion.
        Ok(value @ (BT2020_PQ | SCRGB_LINEAR)) if color == OutputColorSpace::Srgb => Some(value),
        value if color == OutputColorSpace::Srgb => {
            let before = value.ok();
            return Ok(Verification {
                before,
                after: before,
            });
        }
        Ok(value) => Some(value),
        Err(detail) => {
            return Err(Failure {
                reason: Reason::NativeWindowDataSpaceApiUnavailable,
                detail,
            });
        }
    };
    if before == Some(expected) {
        return Ok(Verification {
            before,
            after: before,
        });
    }
    set(expected).map_err(|detail| Failure { reason, detail })?;
    let after = get().map_err(|detail| Failure { reason, detail })?;
    if after != expected {
        return Err(Failure {
            reason,
            detail: format!(
                "ANativeWindow dataspace mismatch (expected 0x{expected:08x}, read 0x{after:08x})"
            ),
        });
    }
    Ok(Verification {
        before,
        after: Some(after),
    })
}

/// Configure and verify the requested pair as one operation. Never advertise
/// a fallback until the SDR swapchain has itself been configured successfully.
fn negotiate(
    requested: Selection,
    mut configure: impl FnMut(wgpu::TextureFormat, OutputColorSpace) -> Result<Verification, Failure>,
) -> Result<(Selection, Verification, Option<Failure>), Failure> {
    match configure(requested.format, requested.output.color_space) {
        Ok(verification) => Ok((requested, verification, None)),
        Err(failure) if requested.output.color_space != OutputColorSpace::Srgb => {
            let sdr = Selection {
                format: requested.sdr_format,
                sdr_format: requested.sdr_format,
                output: OutputDescription::sdr(),
                fallback_reason: failure.reason,
            };
            let verification =
                configure(sdr.format, sdr.output.color_space).map_err(|fallback| Failure {
                    reason: fallback.reason,
                    detail: format!(
                        "{}; SDR fallback failed: {}",
                        failure.detail, fallback.detail
                    ),
                })?;
            Ok((sdr, verification, Some(failure)))
        }
        Err(failure) => Err(failure),
    }
}

#[cfg(test)]
mod tests;
