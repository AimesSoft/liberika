use super::*;
use crate::core::SurfaceMetrics;
use crate::ffmpeg::Frame;
use std::time::{Duration, Instant};

fn sdr() -> VideoUniforms {
    VideoUniforms::from_pipeline(&VideoRenderPipeline::sdr_default(), false, false)
}

#[test]
fn direct_sdr_requires_equivalent_color_and_sampling() {
    let u = sdr();
    assert!(can_use_direct_sdr(&u));
    assert!(can_use_direct_sdr(&u.rgb_texture_input()));
    for different in [
        u.scene_linear_output(),
        u.packed_alpha_right(true),
        u.with_p010_representation(true),
        u.p010_byte_planes(true),
        u.packed_d2s_luma_input(),
        u.packed_d2s_rgb_detail_input(),
        VideoUniforms { edr_output: 1, ..u },
        VideoUniforms {
            source_transfer: 3,
            ..u
        },
        VideoUniforms {
            source_transfer: 4,
            ..u
        },
        VideoUniforms {
            target_transfer: 3,
            ..u
        },
        VideoUniforms { tone_map: 1, ..u },
        VideoUniforms {
            gamut_lut_enabled: 1,
            ..u
        },
        VideoUniforms {
            _gamut_primaries: 1 << 8,
            ..u
        },
    ] {
        assert!(!can_use_direct_sdr(&different));
    }
    let mut dolby = u;
    dolby.dovi.flags[0] = 1.0;
    assert!(!can_use_direct_sdr(&dolby));
    let mut black = u;
    black.tone_map_extra[2] = 0.1;
    assert!(!can_use_direct_sdr(&black));
    let mut white = u;
    white.nits[3] *= 2.0;
    assert!(!can_use_direct_sdr(&white));
}

/// Temporarily simulate an adapter that couldn't compile the optional
/// fragment. This exercises the unchanged full shader with identical inputs.
fn switch(renderer: &mut WgpuRenderer, alternative: &mut Option<wgpu::RenderPipeline>) {
    let slot = renderer
        .video_pipeline
        .as_mut()
        .unwrap()
        .direct_sdr
        .get_mut()
        .unwrap();
    std::mem::swap(slot, alternative);
}

#[test]
fn direct_sdr_matches_complete_shader_for_planar_and_rgb_sources() {
    let mut renderer = WgpuRenderer::new().unwrap();
    let (width, height) = (129, 65);
    let bytes = |n: u32| (0..n).map(|i| (i * 113 + i / 19) as u8).collect::<Vec<_>>();
    let y = bytes(width * height);
    let uv = bytes(width.div_ceil(2) * height.div_ceil(2) * 2);
    let rgba = bytes(width * height * 4);
    let mut worst = 0;
    for (source_transfer, target_transfer) in [(1, 1), (2, 1), (1, 2), (2, 2)] {
        for source in ["limited", "full", "rgb"] {
            let u = VideoUniforms {
                source_transfer,
                target_transfer,
                full_range: u32::from(source == "full"),
                ..sdr()
            };
            if source == "rgb" {
                let texture = renderer.create_plane_texture(
                    "direct-sdr-rgb",
                    width,
                    height,
                    wgpu::TextureFormat::Rgba8Unorm,
                    &rgba,
                    width * 4,
                );
                renderer
                    .upload_converted_rgb_texture(texture, width, height, u, None)
                    .unwrap();
            } else {
                renderer.upload_nv12(width, height, &y, &uv, u).unwrap();
            }
            let draw = |r: &mut WgpuRenderer| {
                r.render_current_offscreen_sized(157, 87, None, None)
                    .unwrap()
                    .unwrap()
            };
            let direct = draw(&mut renderer);
            let mut alternative = None;
            switch(&mut renderer, &mut alternative);
            assert!(alternative.is_some(), "SDR variant did not compile");
            let full = draw(&mut renderer);
            switch(&mut renderer, &mut alternative);
            assert_eq!(direct.rgba.len(), full.rgba.len());
            let max = direct
                .rgba
                .iter()
                .zip(&full.rgba)
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap();
            assert!(
                max <= 1,
                "{source} {source_transfer} -> {target_transfer} max={max}"
            );
            worst = worst.max(max);
        }
    }
    eprintln!("SDR max channel error {worst}/255");
}

#[test]
#[ignore = "full-resolution decoded NV12 upload, SDR draw, readback and caller copy"]
fn bench_sdr_delivery() {
    let mut renderer = WgpuRenderer::new().unwrap();
    for (w, h) in [(1920, 1080), (3840, 2160)] {
        let input = super::super::plane_tests::video(Frame::test_420_frame(
            erika_ffmpeg_sys::AVPixelFormat_AV_PIX_FMT_NV12,
            w,
            h,
        ));
        let (w, h) = (w as u32, h as u32);
        let mut pixels = vec![std::mem::MaybeUninit::uninit(); w as usize * h as usize * 4];
        renderer.flutter_metrics = Some(SurfaceMetrics::new(w, h, 1.0));
        let mut deliver = |renderer: &mut WgpuRenderer| {
            let start = Instant::now();
            renderer.upload_player_frame(&input).unwrap();
            let context = RenderFrameContext::new(Duration::ZERO, 1);
            assert!(renderer.render_with_subtitles(context, None).unwrap());
            assert_eq!(
                renderer.copy_flutter_frame(&mut pixels).unwrap(),
                Some((w, h))
            );
            std::hint::black_box(&pixels);
            start.elapsed()
        };
        deliver(&mut renderer);
        let mut alternative = None;
        switch(&mut renderer, &mut alternative);
        assert!(alternative.is_some());
        deliver(&mut renderer);
        let mut timings = [Vec::new(), Vec::new()];
        // Alternate which variant goes first to mitigate drift.
        for i in 0..28 {
            for index in [i % 2, 1 - i % 2] {
                if (index == 0) != alternative.is_some() {
                    switch(&mut renderer, &mut alternative);
                }
                let elapsed = deliver(&mut renderer);
                if i >= 4 {
                    timings[index].push(elapsed);
                }
            }
        }
        if alternative.is_some() {
            switch(&mut renderer, &mut alternative);
        }
        for (path, mut samples) in ["complete", "direct"].into_iter().zip(timings) {
            samples.sort_unstable();
            eprintln!(
                "delivery {w}x{h} {path} median {:?} p95 {:?}",
                samples[12], samples[22]
            );
        }
    }
}
