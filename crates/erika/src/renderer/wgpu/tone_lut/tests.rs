use super::super::*;
use super::{Policy, Transform};
use crate::TransferFunction;
use crate::renderer::gamut::pack_rgba16f;
use crate::renderer::pipeline::{ToneMapOperator, tone_map_code};
use std::time::{Duration, Instant};

fn hdr_uniforms(transfer: TransferFunction, peak: f32) -> VideoUniforms {
    let source = SourceColorState::new(ColorPrimaries::Bt2020, transfer).nominal_peak_nits(peak);
    let pipeline = VideoRenderPipeline::new(
        source,
        OutputDescription::sdr().tone_map_target_for(&source),
    );
    VideoUniforms::from_pipeline(&pipeline, false, false).rgb_texture_input()
}

fn upload(
    renderer: &mut WgpuRenderer,
    width: u32,
    height: u32,
    samples: &[[f32; 3]],
    uniforms: VideoUniforms,
) {
    let texture = renderer.create_plane_texture(
        "hdr-rgb",
        width,
        height,
        wgpu::TextureFormat::Rgba16Float,
        &pack_rgba16f(samples, 1.),
        width * 8,
    );
    renderer
        .upload_converted_rgb_texture(texture, width, height, uniforms, None)
        .unwrap();
}

// Run with --release --features wgpu --lib bench_hdr_4k -- --ignored --nocapture.
// Time new frames, including the cached-plane blit, without staging a 32 MiB
// readback or counting the asynchronous gamut calculation and shader warm-up.
#[test]
#[ignore = "4K GPU performance measurement"]
fn bench_hdr_4k() {
    let mut renderer = WgpuRenderer::new().unwrap();
    assert_ne!(
        renderer.tone_lut.policy,
        Policy::Off,
        "use a compute-capable hardware adapter"
    );
    let (width, height) = (3840, 2160);
    let uniforms = hdr_uniforms(TransferFunction::Pq, 1000.);
    renderer.wait_for_gamut_lut(&uniforms);
    let samples: Vec<_> = (0..width * height)
        .map(|i| {
            let x = (i % width) as f32 / width as f32;
            let y = (i / width) as f32 / height as f32;
            [x * 0.75, y * 0.75, (1. - x) * y * 0.75]
        })
        .collect();
    upload(&mut renderer, width, height, &samples, uniforms);
    drop(samples);
    renderer.ensure_video_pipeline(OFFSCREEN_FORMAT).unwrap();
    let target = renderer.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("4k-frame"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    eprintln!("adapter {:?}", renderer.adapter_info());
    const WARM_UP: usize = 4;
    const BATCHES: usize = 24;
    const FRAMES: usize = 10;
    for dynamic in [false, true] {
        let initial = renderer.tone_lut.dispatches;
        let mut times = [vec![], vec![]];
        for i in 0..(BATCHES + WARM_UP) {
            for j in 0..2 {
                let enabled = (j + i) % 2;
                renderer.tone_lut.policy = if enabled == 0 {
                    super::Policy::Off
                } else {
                    super::Policy::On
                };
                let start = Instant::now();
                for k in 0..FRAMES {
                    let token = renderer.next_upload_serial();
                    let frame = renderer.current_video.as_mut().unwrap();
                    frame.frame_token = token;
                    frame.uniforms.nits[0] = if dynamic {
                        750. + 10. * k as f32
                    } else {
                        1000.
                    };
                    renderer
                        .draw_current_video(
                            &view,
                            width,
                            height,
                            None,
                            None,
                            OutputDescription::sdr(),
                        )
                        .unwrap();
                }
                renderer
                    .device
                    .poll(wgpu::PollType::Wait {
                        submission_index: None,
                        timeout: Some(Duration::from_secs(5)),
                    })
                    .unwrap();
                if i >= WARM_UP {
                    times[enabled].push(start.elapsed().as_secs_f64() * 1000. / FRAMES as f64);
                }
            }
        }
        assert_eq!(
            renderer.tone_lut.dispatches - initial,
            if dynamic {
                ((BATCHES + WARM_UP) * FRAMES) as u64
            } else {
                1
            }
        );
        for (enabled, mut samples) in times.into_iter().enumerate() {
            samples.sort_by(f64::total_cmp);
            eprintln!(
                "4K PQ→SDR dynamic={dynamic}, lut={enabled} median {:.3} ms, p95 {:.3} ms",
                (samples[BATCHES / 2 - 1] + samples[BATCHES / 2]) * 0.5,
                samples[(BATCHES * 95).div_ceil(100) - 1]
            );
        }
    }
    assert_eq!(
        renderer.stats.tonemap_passes,
        ((BATCHES + WARM_UP) * FRAMES * 4) as u64
    );
    assert_eq!(renderer.stats.tonemap_cache_hits, 0);
}

#[test]
fn policy_limits_baking_to_large_hdr_to_sdr_draws() {
    let mut u = hdr_uniforms(TransferFunction::Pq, 1000.);
    let large = PresentationViewport {
        x: 0.,
        y: 0.,
        width: 3840.,
        height: 2160.,
    };
    let small = PresentationViewport {
        width: 1920.,
        height: 1080.,
        ..large
    };
    assert!(Policy::Auto.applies(&u, large));
    assert!(!Policy::Auto.applies(&u, small));
    assert!(!Policy::Off.applies(&u, large));
    assert!(Policy::On.applies(&u, small));
    assert_eq!(Policy::from_option(None), Policy::Auto);
    assert_eq!(Policy::from_option(Some("1")), Policy::On);
    assert_eq!(Policy::from_option(Some("off")), Policy::Off);
    assert!(!Policy::On.applies(&u.scene_linear_output(), large));
    u.edr_output = 1;
    assert!(!Policy::On.applies(&u, large));
    u.edr_output = 0;
    u.target_transfer = 3;
    assert!(!Policy::On.applies(&u, large));
    let sdr = VideoUniforms::from_pipeline(&VideoRenderPipeline::sdr_default(), false, false);
    assert!(!Policy::On.applies(&sdr, large));
}

#[test]
fn key_tracks_shader_inputs_without_frame_or_gamut_churn() {
    let mut u = hdr_uniforms(TransferFunction::Pq, 1000.);
    u.tone_map = tone_map_code(ToneMapOperator::Bt2390);
    let base = Transform::new(&u);
    u.is_p010 = 1;
    u.full_range = 1;
    u.gamut_lut_enabled = 0;
    u.tone_map_extra[1] = 234.;
    u.ipt_matrix_rows[6][1] += 0.1;
    u.luma_coefficients[1] += 0.01;
    u.input_mode = 0;
    assert_eq!(base, Transform::new(&u));
    for change in 0..5 {
        let mut other = u;
        match change {
            0 => other.nits[0] += 1.,
            1 => other.nits[1] += 1.,
            2 => other.ipt_matrix_rows[1][0] += 0.01,
            3 => other.tone_map_extra[0] += 0.5,
            _ => other.tone_map_extra[2] += 0.01,
        }
        assert_ne!(base, Transform::new(&other));
    }
    u.tone_map = tone_map_code(ToneMapOperator::Spline);
    let spline = Transform::new(&u);
    u.tone_map_extra[1] += 1.;
    assert_ne!(spline, Transform::new(&u));
    u.tone_map = tone_map_code(ToneMapOperator::St209410);
    let st = Transform::new(&u);
    u.tone_map_coeffs[1] += 0.1;
    assert_ne!(st, Transform::new(&u));
    u.dovi.flags[0] = 1.;
    let reshaped = Transform::new(&u);
    u.dovi.pivots[0][0] += 0.1;
    assert_eq!(reshaped, Transform::new(&u));
    u.dovi.lms_matrix[0][1] += 0.1;
    assert_ne!(reshaped, Transform::new(&u));
    let mut hlg = hdr_uniforms(TransferFunction::Hlg, 1000.);
    let hlg_key = Transform::new(&hlg);
    hlg.luma_coefficients[1] += 0.1;
    assert_ne!(hlg_key, Transform::new(&hlg));
}

#[test]
fn bake_and_sample_shader_validates_without_an_adapter() {
    let module = wgpu::naga::front::wgsl::parse_str(super::SHADER).unwrap();
    wgpu::naga::valid::Validator::new(
        wgpu::naga::valid::ValidationFlags::all(),
        wgpu::naga::valid::Capabilities::empty(),
    )
    .validate(&module)
    .unwrap();
}

#[test]
fn dynamic_metadata_rebakes_once_and_clear_releases_table() {
    let mut renderer = WgpuRenderer::new().unwrap();
    if renderer.tone_lut.policy == Policy::Off {
        return;
    }
    renderer.tone_lut.policy = Policy::On;
    let mut u = hdr_uniforms(TransferFunction::Pq, 1000.);
    u.gamut_lut_enabled = 0;
    let mut draw = |u| {
        upload(&mut renderer, 4, 4, &[[0.64; 3]; 16], u);
        let image = renderer.render_current_offscreen(None).unwrap().unwrap();
        let repeated = renderer.render_current_offscreen(None).unwrap().unwrap();
        assert_eq!(image.rgba, repeated.rgba);
        (image.pixel(0, 0), renderer.tone_lut.dispatches)
    };
    let (first, count) = draw(u);
    assert_eq!(count, 1);
    assert_eq!(draw(u), (first, 1));
    u.nits[0] = 4000.;
    let (changed, count) = draw(u);
    assert_ne!(first, changed);
    assert_eq!(count, 2);
    assert_eq!(renderer.stats.tonemap_cache_hits, 3);
    renderer.clear_current_frame().unwrap();
    assert!(renderer.tone_lut.table.is_none());
}

// Compare the final clamped 8-bit output, including the existing gamut sampler.
fn comparison(actual: &[u8], expected: &[u8], gray: bool) {
    assert_eq!(actual.len(), expected.len());
    let mut hist = [0usize; 256];
    for (i, (a, b)) in actual.iter().zip(expected).enumerate() {
        if i % 4 == 3 {
            assert_eq!(a, b);
            continue;
        }
        hist[usize::from(a.abs_diff(*b))] += 1;
    }
    let count = hist.iter().sum::<usize>();
    assert!(count > 0);
    let mean = hist.iter().enumerate().map(|(i, n)| i * n).sum::<usize>() as f64 / count as f64;
    let percentile = |p| {
        let mut seen = 0;
        hist.iter()
            .position(|&n| {
                seen += n;
                seen * 1000 >= count * p
            })
            .unwrap()
    };
    let p99 = percentile(990);
    let max = percentile(1000);
    eprintln!(
        "gray {gray} mean {mean:.3} p99 {p99} p999 {} max {max}",
        percentile(999)
    );
    assert!(mean < 0.25 && p99 <= 4, "mean={mean}, p99={p99}");
    // Highly saturated samples near the gamut boundary are sensitive to
    // FP16 sampling and gamma encoding of the nearly clipped channel.
    assert!(max <= if gray { 3 } else { 24 }, "max={max}");
}

#[test]
fn color_accuracy() {
    let mut renderer = WgpuRenderer::new().unwrap();
    if renderer.tone_lut.policy == Policy::Off {
        return;
    }
    // All 10-bit neutral codes plus reproducible points throughout the cube.
    let mut samples: Vec<_> = (0..1024).map(|x| [x as f32 / 1023.; 3]).collect();
    let mut state = 0xabcdecafu32;
    let mut next = || {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        (state >> 22) as f32 / 1023.
    };
    samples.extend((0..1024 * 256).map(|_| [next(), next(), next()]));
    renderer.wait_for_gamut_lut(&hdr_uniforms(TransferFunction::Pq, 1000.));
    for transfer in [TransferFunction::Pq, TransferFunction::Hlg] {
        for op in [
            ToneMapOperator::Bt2390,
            ToneMapOperator::Spline,
            ToneMapOperator::St209410,
            ToneMapOperator::Reinhard,
            ToneMapOperator::Mobius,
            ToneMapOperator::Bt2446a,
        ] {
            let peak = if op == ToneMapOperator::Spline {
                4000.
            } else {
                1000.
            };
            let source =
                SourceColorState::new(ColorPrimaries::Bt2020, transfer).nominal_peak_nits(peak);
            let mut pipeline = VideoRenderPipeline::new(
                source,
                OutputDescription::sdr().tone_map_target_for(&source),
            );
            pipeline.tone_map.operator = op;
            for gamut in [true, false] {
                let mut u =
                    VideoUniforms::from_pipeline(&pipeline, false, false).rgb_texture_input();
                u.gamut_lut_enabled = u32::from(gamut);
                let mut render = |policy| {
                    renderer.tone_lut.policy = policy;
                    upload(&mut renderer, 1024, 257, &samples, u);
                    renderer
                        .render_current_offscreen(None)
                        .unwrap()
                        .unwrap()
                        .rgba
                };
                let exact = render(Policy::Off);
                let lut = render(Policy::On);
                assert!(renderer.tone_lut.table.is_some());
                eprintln!("{transfer:?} {op:?} {peak} gamut {gamut}");
                comparison(&lut[..4096], &exact[..4096], true);
                comparison(&lut[4096..], &exact[4096..], false);
            }
        }
    }
}

#[test]
fn p010_and_packed_alpha_keep_signal_sampling_outside_the_table() {
    let mut renderer = WgpuRenderer::new().unwrap();
    if renderer.tone_lut.policy == Policy::Off {
        return;
    }
    let native = renderer.supports_16bit_norm;
    let codes = |v: &[u16]| {
        v.iter()
            .flat_map(|v| (v << 6).to_le_bytes())
            .collect::<Vec<_>>()
    };
    let frame = PlanarFrame {
        width: 8,
        height: 4,
        format: PlanarPixelFormat::P010,
        luma: codes(&[64, 192, 468, 765, 64, 320, 675, 940].repeat(4)),
        chroma: codes(&[492, 549, 504, 519, 512, 512, 512, 512].repeat(2)),
    };
    renderer.video_alpha_mode = VideoAlphaMode::PackedAlphaRight;
    let mut u = hdr_uniforms(TransferFunction::Pq, 1000.);
    u.is_p010 = 1;
    u.input_mode = 0;
    u.gamut_lut_enabled = 0;
    let u = u.packed_alpha_right(true);
    for use_16bit in [false, true] {
        if use_16bit && !native {
            continue;
        }
        renderer.supports_16bit_norm = use_16bit;
        let mut draw = |policy| {
            renderer.tone_lut.policy = policy;
            renderer.upload_planar(frame.clone(), u).unwrap();
            renderer
                .render_current_offscreen_sized(12, 12, None, None)
                .unwrap()
                .unwrap()
        };
        let direct = draw(Policy::Off);
        let baked = draw(Policy::On);
        assert_eq!(baked.pixel(0, 0)[3], 0);
        assert_eq!(baked.pixel(11, 0)[3], 255);
        assert!((50..100).contains(&baked.pixel(4, 0)[3]));
        comparison(&baked.rgba, &direct.rgba, false);
    }
    assert_eq!(renderer.tone_lut.dispatches, 1);
}

#[test]
fn out_of_domain_highlights_and_negative_inputs_match_direct_shader() {
    let mut renderer = WgpuRenderer::new().unwrap();
    if renderer.tone_lut.policy == Policy::Off {
        return;
    }
    let mut u = hdr_uniforms(TransferFunction::Pq, 1000.);
    u.gamut_lut_enabled = 0;
    let samples = [
        [1.04, 0.91, 0.81],
        [0.85, 1.07, 0.46],
        [0.80, 0.5, 1.12],
        [-0.25, 0.5, 0.75],
    ];
    let mut draw = |policy| {
        renderer.tone_lut.policy = policy;
        upload(&mut renderer, 4, 1, &samples, u);
        renderer
            .render_current_offscreen(None)
            .unwrap()
            .unwrap()
            .rgba
    };
    let exact = draw(Policy::Off);
    let lut = draw(Policy::On);
    assert_eq!(renderer.tone_lut.dispatches, 1);
    for (x, y) in exact.iter().zip(lut) {
        assert!(x.abs_diff(y) <= 1);
    }
}
