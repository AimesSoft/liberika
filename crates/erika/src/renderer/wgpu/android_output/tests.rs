use super::*;
use std::cell::Cell;
use wgpu::TextureFormat::{Rgb10a2Unorm, Rgba8Unorm};

const FORMATS: &[wgpu::TextureFormat] = &[Rgb10a2Unorm, Rgba8Unorm];

#[test]
fn automatic_output_requires_all_host_and_wsi_gates() {
    let mut host = SurfaceOutputCapabilities::default();
    let vulkan = wgpu::Backend::Vulkan;
    assert_eq!(
        AutoOutput::eligible(host, vulkan, true),
        Reason::DisplayHdrUnsupported
    );
    host.extended_linear = true;
    assert_eq!(
        AutoOutput::eligible(host, vulkan, true),
        Reason::HybridCompositionRequired
    );
    host.direct_composition = true;
    assert_eq!(
        AutoOutput::eligible(host, vulkan, false),
        Reason::Hdr10OpaqueSurfaceRequired
    );
    assert_eq!(
        AutoOutput::eligible(host, wgpu::Backend::Gl, true),
        Reason::WgpuBackendNotVulkan
    );
    let valid = AutoOutput::eligible(host, vulkan, true);
    assert_eq!(valid, Reason::None);
    host.fallback_reason = Reason::NativeWindowDataSpaceApiUnavailable;
    assert_eq!(
        AutoOutput::eligible(host, vulkan, true),
        host.fallback_reason
    );
    for (wsi, formats) in [(false, FORMATS), (true, &[Rgba8Unorm][..])] {
        let plan = AutoOutput::new(valid, wsi, formats).unwrap();
        assert_eq!(
            plan.select(true).fallback_reason,
            Reason::Hdr10SurfaceFormatUnavailable
        );
        assert_eq!(plan.select(true).format, Rgba8Unorm);
        assert_eq!(plan.select(false).fallback_reason, Reason::None);
    }
    assert!(AutoOutput::new(valid, true, &[Rgb10a2Unorm]).is_none());
}

#[test]
fn switch_sources_and_keep_failed_promotions_in_sdr_until_reattach() {
    let mut plan = AutoOutput::new(Reason::None, true, FORMATS).unwrap();
    assert_eq!(plan.select(false).output, OutputDescription::sdr());
    assert_eq!(plan.select(true).output, OutputDescription::hdr10());
    assert_eq!(plan.select(true).format, Rgb10a2Unorm);
    assert_eq!(plan.select(false).format, Rgba8Unorm);
    let mut formats = vec![];
    let (selected, _, error) = negotiate(plan.select(true), |format, color| {
        formats.push(format);
        verify(color, || Ok(SRGB), |_| Ok(()))
    })
    .unwrap();
    assert_eq!(formats, [Rgb10a2Unorm, Rgba8Unorm]);
    assert!(error.unwrap().detail.contains("mismatch"));
    assert_eq!(selected.output, OutputDescription::sdr());
    assert_eq!(
        selected.fallback_reason,
        Reason::Bt2020PqDataSpaceVerificationFailed
    );
    plan.reject(selected.fallback_reason);
    assert_eq!(plan.select(true).format, Rgba8Unorm);
    assert_eq!(plan.select(false).fallback_reason, Reason::None);
    assert_eq!(
        plan.select(true).fallback_reason,
        Reason::Bt2020PqDataSpaceVerificationFailed
    );
}

#[test]
fn configure_error_needs_a_working_sdr_swapchain() {
    let plan = AutoOutput::new(Reason::None, true, FORMATS).unwrap();
    let fail = || Failure {
        reason: Reason::SurfaceConfigureFailed,
        detail: "swapchain".into(),
    };
    let (selected, _, _) = negotiate(plan.select(true), |_, color| {
        if color == OutputColorSpace::Srgb {
            verify(color, || Ok(SRGB), |_| unreachable!())
        } else {
            Err(fail())
        }
    })
    .unwrap();
    assert_eq!(selected.fallback_reason, Reason::SurfaceConfigureFailed);
    let failure = negotiate(plan.select(true), |_, _| Err(fail())).unwrap_err();
    assert!(failure.detail.contains("SDR fallback failed"));
}

#[test]
fn recheck_and_correct_native_window_after_each_configuration() {
    let current = Cell::new(SRGB);
    let get = || Ok(current.get());
    let set = |value| {
        current.set(value);
        Ok(())
    };
    for (color, expected) in [
        (OutputColorSpace::Bt2020Pq, 163971072),
        (OutputColorSpace::ExtendedSrgbLinear, 406913024),
    ] {
        let repaired = verify(color, get, set).unwrap();
        assert!(repaired.corrected());
        assert_eq!(repaired.before, Some(SRGB));
        assert_eq!(repaired.data_space(color), expected);
        let intact = verify(color, get, |_| unreachable!()).unwrap();
        assert!(!intact.corrected());
        assert_eq!(intact.data_space(color), expected);
        let sdr = verify(OutputColorSpace::Srgb, get, set).unwrap();
        assert!(sdr.corrected());
        assert_eq!(sdr.data_space(OutputColorSpace::Srgb), -1);
        assert_eq!(current.get(), 142671872);
        assert_eq!(
            verify(color, || Err("missing".into()), set)
                .unwrap_err()
                .reason,
            Reason::NativeWindowDataSpaceApiUnavailable
        );
    }
    assert_eq!(
        verify(OutputColorSpace::Srgb, || Err("API 26".into()), set)
            .unwrap()
            .after,
        None
    );
    assert_eq!(
        verify(OutputColorSpace::ExtendedSrgbLinear, get, |_| Err(
            "rejected".into()
        ))
        .unwrap_err()
        .reason,
        Reason::ScrgbDataSpaceVerificationFailed
    );
}
