use super::*;

#[test]
fn gamut_lut_key_tracks_only_static_pipeline_state() {
    // Regression guard for the placeholder-LUT black frames: the cache may
    // only be reused when the key equals the current frame's key, so the
    // key must change for anything that changes the LUT (target black and
    // peak, source/target primaries) and must not change for per-frame
    // content brightness.
    use crate::TransferFunction;
    use crate::renderer::pipeline::{TargetColorState, VideoUniforms};
    let quantize_luma_pq = |n| (super::super::pq_code_for_lut(n) * 65535.0) as u32;
    let for_pipeline = |p: &VideoRenderPipeline| {
        let params = GamutLutParams::for_pipeline(p);
        assert_eq!(
            params,
            GamutLutParams::for_uniforms(&VideoUniforms::from_pipeline(p, false, false))
        );
        Key::new(params, Packing::Float16)
    };
    use crate::renderer::pipeline::{SourceColorState, ToneMapConfig, VideoRenderPipeline};

    let source = |peak_nits: f32| {
        SourceColorState::new(ColorPrimaries::Bt2020, TransferFunction::Pq)
            .nominal_peak_nits(peak_nits)
    };
    let sdr_target = TargetColorState::sdr_tone_map_target(ColorPrimaries::Bt709);
    let key = |source: SourceColorState, target: TargetColorState| {
        for_pipeline(&VideoRenderPipeline::new(source, target))
    };

    let base = key(source(1000.0), sdr_target);
    // Dolby Vision L1 / measured brightness move `nominal_peak_nits` every
    // frame; the LUT must not be regenerated for them.
    assert_eq!(
        base,
        key(source(4000.0), sdr_target),
        "a per-frame source peak must not invalidate the LUT"
    );
    // A different target peak (EDR headroom) changes the LUT's I axis.
    let edr_target = TargetColorState {
        primaries: ColorPrimaries::Bt709,
        transfer: TransferFunction::Srgb,
        peak_nits: 400.0,
        reference_white_nits: 100.0,
        edr_headroom: 4.0,
    };
    assert_ne!(
        base,
        key(source(1000.0), edr_target),
        "a stale cache key must never match the current frame"
    );
    // So does the target black (`contrast_ratio`): 1000:1 vs 10000:1 on the
    // same 203-nit target must not reuse the LUT.
    let contrast_source = SourceColorState::new(ColorPrimaries::Bt2020, TransferFunction::Pq);
    let target_black = |contrast_ratio: f32| VideoRenderPipeline {
        tone_map: ToneMapConfig {
            contrast_ratio,
            ..ToneMapConfig::default()
        },
        ..VideoRenderPipeline::new(contrast_source, sdr_target)
    };
    assert_ne!(
        for_pipeline(&target_black(0.0)),
        for_pipeline(&target_black(10_000.0)),
        "a different target black changes the LUT's I axis"
    );
    // Primaries on either side change the mapping.
    assert_ne!(
        base,
        key(
            source(1000.0),
            TargetColorState::sdr_tone_map_target(ColorPrimaries::DisplayP3)
        )
    );
    assert_ne!(
        base,
        key(
            SourceColorState::new(ColorPrimaries::DisplayP3, TransferFunction::Pq),
            sdr_target
        )
    );
    // The luma quantization is monotonic and stable, and keeps sub-1-nit
    // target blacks distinguishable.
    assert_eq!(quantize_luma_pq(203.0), quantize_luma_pq(203.0));
    assert!(quantize_luma_pq(203.0) < quantize_luma_pq(400.0));
    assert!(quantize_luma_pq(0.1) < quantize_luma_pq(0.203));
    assert_eq!(quantize_luma_pq(10_000.0), 65535);
    assert_eq!(quantize_luma_pq(-1.0), 0);
}

fn parameters() -> GamutLutParams {
    GamutLutParams {
        source: ColorPrimaries::Bt2020,
        target: ColorPrimaries::Bt709,
        min_luma: 0.0625,
        max_luma: 0.63,
    }
}

#[test]
fn renderer_jobs_share_bytes_but_upload_device_local_resources() {
    let params = parameters();
    let key = Key::new(params, Packing::Float16);
    let queue = Queue::shared();
    let first = queue.request(params, key).unwrap();
    let second = queue.request(params, key).unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    let mut a = TextureCache {
        pending: Some(first),
        ..Default::default()
    };
    let mut b = TextureCache {
        pending: Some(second),
        ..Default::default()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while a.is_pending() {
        assert!(std::time::Instant::now() < deadline);
        let view = a
            .get_or_upload(Some(params), Packing::Float16, |bytes| {
                assert_eq!(bytes.len(), LUT_SIZE_I * LUT_SIZE_C * LUT_SIZE_H * 8);
                Ok(42)
            })
            .unwrap();
        if view.is_some() {
            assert_eq!(view, Some(42));
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(!a.is_pending());
    assert!(b.is_pending());
    assert_eq!(
        b.get_or_upload(Some(params), Packing::Float16, |_| Ok(99))
            .unwrap(),
        Some(99)
    );
    assert_eq!(
        a.get_or_upload(Some(params), Packing::Float16, |_| panic!(
            "duplicate upload"
        ))
        .unwrap(),
        Some(42)
    );
    assert_eq!(
        b.get_or_upload(None, Packing::Float16, |_| unreachable!())
            .unwrap(),
        None
    );
}

#[test]
fn pending_replacement_never_exposes_an_unrelated_texture() {
    let params = parameters();
    let mut cache = TextureCache {
        ready: Some((Key::new(params, Packing::Float16), 1)),
        ..Default::default()
    };
    let replacement = Arc::new(Request {
        params,
        key: Key::new(params, Packing::Unorm16),
        bytes: OnceLock::new(),
    });
    cache.pending = Some(replacement.clone());
    assert_eq!(
        cache
            .get_or_upload(Some(params), Packing::Unorm16, |_| unreachable!())
            .unwrap(),
        None
    );
    assert!(cache.is_pending());
    assert_eq!(
        cache
            .get_or_upload(Some(params), Packing::Float16, |_| unreachable!())
            .unwrap(),
        Some(1)
    );
    assert!(!cache.is_pending());
    assert_eq!(Arc::strong_count(&replacement), 1);
    cache.pending = Some(replacement);
    cache
        .get_or_upload(None, Packing::Unorm16, |_| unreachable!())
        .unwrap();
    assert!(!cache.is_pending());
}

#[test]
fn generation_cancels_on_slice_boundaries_and_discards_partial_bytes() {
    let slices = std::cell::Cell::new(0);
    let bytes = Packing::Float16.generate(parameters(), || {
        slices.set(slices.get() + 1);
        slices.get() > 2
    });
    assert!(bytes.is_none());
    assert_eq!(slices.get(), 3);
    assert_eq!(Packing::Unorm16.pack(-0.1), 0);
    assert_eq!(Packing::Unorm16.pack(0.5), 32768);
    assert_eq!(Packing::Unorm16.pack(1.2), 65535);
}

#[test]
fn streamed_bytes_match_the_reference_upload() {
    let params = parameters();
    let bytes = Packing::Float16.generate(params, || false).unwrap();
    let lut = crate::renderer::gamut::GamutLut::generate(params);
    assert!(bytes == crate::renderer::gamut::pack_rgba16f(&lut.texels, 1.0));
}

#[cfg(feature = "wgpu")]
#[test]
fn upload_failure_does_not_retry_every_tick_or_cancel_other_consumers() {
    let params = parameters();
    let key = Key::new(params, Packing::Float16);
    let queue = Queue::shared();
    let demand = queue.request(params, key).unwrap();
    let mut cache = TextureCache::<u8> {
        pending: Some(demand.clone()),
        ..Default::default()
    };
    cache.reject_pending();
    assert_eq!(cache.failed, Some(key));
    for _ in 0..3 {
        assert_eq!(
            cache
                .get_or_upload(Some(params), Packing::Float16, |_| unreachable!())
                .unwrap(),
            None
        );
        assert!(!cache.is_pending());
    }
    assert!(Arc::ptr_eq(&demand, &queue.request(params, key).unwrap()));
}

#[test]
fn last_texture_cache_retires_its_worker_even_when_the_table_is_cancelled() {
    // Use a private scheduler so concurrent renderer tests can keep sharing
    // their own service without affecting the lifetime being checked here.
    let queue = Arc::new(Queue::new());
    let jobs = queue.jobs.clone();
    let mut params = parameters();
    params.max_luma = 0.732;
    let mut renderer = TextureCache::<u8> {
        queue: Some(queue.clone()),
        ..Default::default()
    };
    renderer
        .get_or_upload(Some(params), Packing::Float16, |_| Ok(42))
        .unwrap();
    let other = TextureCache::<u8> {
        queue: Some(queue.clone()),
        ..Default::default()
    };
    let observer = Arc::downgrade(&queue);
    drop(queue);
    drop(renderer);
    assert!(observer.upgrade().is_some());
    drop(other);
    assert!(observer.upgrade().is_none());
    assert_eq!(Arc::strong_count(&jobs), 1);
}
