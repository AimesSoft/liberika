use super::*;
use crate::ffmpeg::Frame;
use crate::renderer::VideoFramePayload;
use std::time::{Duration, Instant};

pub(super) fn video(frame: Frame) -> PlayerVideoFrame {
    PlayerVideoFrame {
        frame: VideoFramePayload::Decoded(frame),
        decode_backend: DecoderBackend::Software,
        pts: Some(Duration::ZERO),
        media_time: Duration::ZERO,
        late_by: None,
        generation: 1,
        scene_avg_nits: None,
    }
}

#[test]
#[ignore = "4K software uploads on a real GPU"]
fn bench_software_upload() {
    let mut renderer = WgpuRenderer::new().unwrap();
    for (name, format) in Frame::TEST_420_FORMATS {
        measure_upload(
            &mut renderer,
            name,
            video(Frame::test_420_frame(format, 3840, 2160)),
        );
    }
}

#[test]
#[ignore = "4K swscale conversion and upload on a real GPU"]
fn bench_software_conversion() {
    let mut renderer = WgpuRenderer::new().unwrap();
    for (name, format) in Frame::TEST_CONVERSION_FORMATS {
        measure_upload(
            &mut renderer,
            name,
            video(Frame::test_conversion_frame(format, 3840, 2160)),
        );
    }
}

fn measure_upload(renderer: &mut WgpuRenderer, name: &str, input: PlayerVideoFrame) {
    let mut samples = Vec::new();
    let mut total = Vec::new();
    for i in 0..48 {
        let start = Instant::now();
        renderer.upload_player_frame(&input).unwrap();
        let cpu = start.elapsed();
        renderer.queue.submit([]);
        renderer
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        if i >= 8 {
            samples.push(cpu);
            total.push(start.elapsed());
        }
    }
    samples.sort_unstable();
    total.sort_unstable();
    eprintln!(
        "plane {name} CPU median {:?} p95 {:?}; completed median {:?} p95 {:?}",
        samples[20], samples[38], total[20], total[38]
    );
}

#[test]
fn uploaded_planes_survive_decoder_release_and_match_an_owned_upload() {
    let mut renderer = WgpuRenderer::new().unwrap();
    for (name, format) in Frame::TEST_420_FORMATS {
        for (width, height) in [(128, 66), (65, 39)] {
            let frame = Frame::test_420_frame(format, width, height);
            let expected = frame.to_planar_frame().unwrap();
            let input = video(frame);
            renderer.upload_player_frame(&input).unwrap();
            drop(input);

            let actual = renderer.render_current_offscreen(None).unwrap().unwrap();
            let current = renderer.current_video.as_ref().unwrap();
            renderer
                .upload_planar_with_context(expected, current.uniforms, current.source_color)
                .unwrap();
            let reference = renderer.render_current_offscreen(None).unwrap().unwrap();
            assert_eq!(actual, reference, "{name}: {width}x{height}");
        }
    }
    let input = video(Frame::test_420_frame(Frame::TEST_420_FORMATS[3].1, 65, 39));
    renderer.upload_player_frame(&input).unwrap();
    assert!(renderer.upload_scratch.chroma.capacity() > 0);
    RendererBackend::clear_current_frame(&mut renderer).unwrap();
    assert_eq!(renderer.upload_scratch.luma.capacity(), 0);
    assert_eq!(renderer.upload_scratch.chroma.capacity(), 0);
    assert!(renderer.render_current_offscreen(None).unwrap().is_none());
}

#[test]
#[cfg(all(target_os = "linux", not(target_env = "ohos")))]
fn switching_linux_devices_replays_retained_software_frame() {
    let mut renderer = WgpuRenderer::new().unwrap();
    let input = video(Frame::test_420_frame(Frame::TEST_420_FORMATS[0].1, 128, 66));
    renderer.upload_player_frame(&input).unwrap();
    drop(input);
    let original = renderer.render_current_offscreen(None).unwrap().unwrap();
    assert!(renderer.linux_frame.is_none());
    let mut replacement = renderer.for_linux_display(None).unwrap();
    assert_eq!(
        replacement.render_current_offscreen(None).unwrap().unwrap(),
        original
    );
    RendererBackend::clear_current_frame(&mut replacement).unwrap();
    assert!(replacement.linux_decoded_frame.is_none());
}

#[test]
#[ignore = "GPU draw, synchronous readback and Flutter pixel delivery"]
fn bench_flutter_readback() {
    use crate::core::SurfaceMetrics;
    let mut renderer = WgpuRenderer::new().unwrap();
    let uniforms = VideoUniforms::from_pipeline(&VideoRenderPipeline::sdr_default(), false, false);
    renderer
        .upload_nv12(16, 9, &[127; 144], &[128; 80], uniforms)
        .unwrap();
    for (w, h) in [(1920, 1080), (3840, 2160)] {
        renderer.flutter_metrics = Some(SurfaceMetrics::new(w, h, 1.0));
        let mut samples = Vec::new();
        let mut total = Vec::new();
        let mut dst = vec![std::mem::MaybeUninit::new(0u8); w as usize * h as usize * 4];
        for i in 0..48 {
            let start = Instant::now();
            assert!(
                renderer
                    .render_with_subtitles(RenderFrameContext::new(Duration::ZERO, 1), None)
                    .unwrap()
            );
            let render = start.elapsed();
            assert_eq!(renderer.copy_flutter_frame(&mut dst).unwrap(), Some((w, h)));
            std::hint::black_box(&dst);
            if i >= 8 {
                samples.push(render);
                total.push(start.elapsed());
            }
        }
        samples.sort_unstable();
        total.sort_unstable();
        eprintln!(
            "readback {w}x{h} render median {:?} p95 {:?}; delivered median {:?} p95 {:?}",
            samples[20], samples[38], total[20], total[38]
        );
    }
}

#[test]
fn reused_staging_handles_padded_rows_late_consumption_and_resolution_changes() {
    let mut renderer = WgpuRenderer::new().unwrap();
    // Cover the staging path even when CI has a CPU adapter.
    renderer.reuse_upload_buffer = true;
    let read = |r: &mut WgpuRenderer| {
        r.render_current_offscreen_sized(73, 47, None, None)
            .unwrap()
            .unwrap()
    };
    for (_, format) in [Frame::TEST_420_FORMATS[0], Frame::TEST_420_FORMATS[2]] {
        let input = Frame::test_420_frame(format, 1025, 565)
            .to_planar_frame()
            .unwrap();
        let uniforms =
            VideoUniforms::from_pipeline(&VideoRenderPipeline::sdr_default(), false, false);
        let mut inverted = input.clone();
        for value in &mut inverted.luma {
            *value ^= 0xff;
        }
        let mut expected = Vec::new();
        for image in [&input, &inverted] {
            renderer.upload_planar(image.clone(), uniforms).unwrap();
            expected.push(read(&mut renderer));
        }
        assert_ne!(expected[0], expected[1]);
        for i in 0..12 {
            let next = if i % 2 == 0 { &input } else { &inverted };
            renderer.upload_planar(next.clone(), uniforms).unwrap();
            if i < 5 || i == 11 {
                assert_eq!(read(&mut renderer), expected[i % 2]);
            }
        }
        let bytes = renderer.upload_staging.bytes();
        assert!(bytes > 0 && bytes <= 32 * 1024 * 1024);
        assert!(renderer.resource_stats().renderer_tracked_bytes >= bytes);
        if input.format == PlanarPixelFormat::P010 {
            let texture = renderer.create_plane_texture(
                "import",
                1,
                1,
                wgpu::TextureFormat::Rgba8Unorm,
                &[255; 4],
                4,
            );
            renderer
                .upload_converted_rgb_texture(texture, 1, 1, uniforms, None)
                .unwrap();
            assert_eq!(renderer.upload_staging.bytes(), 0);
            assert!(renderer.planar_upload_pool.is_empty());
        }
        renderer
            .upload_nv12(3, 1, &[16; 3], &[128; 4], uniforms)
            .unwrap();
        assert_eq!(renderer.upload_staging.bytes(), 0);
        assert_eq!(renderer.planar_upload_pool.len(), 1);
    }
}

/// Alternate batched video draws with and without the optional reusable
/// buffer. Per-frame waits would hide the effects of GPU queue contention.
#[test]
#[ignore = "full-resolution uploads with multiple GPU submissions in flight"]
fn bench_streaming_upload() {
    const FRAMES: u32 = 10;
    let mut renderer = WgpuRenderer::new().unwrap();
    renderer.ensure_video_pipeline(OFFSCREEN_FORMAT).unwrap();
    for (w, h) in [(1920, 1080), (3840, 2160)] {
        let target = renderer.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("erika-wgpu-streaming-benchmark"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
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
        for (name, format) in [Frame::TEST_420_FORMATS[0], Frame::TEST_420_FORMATS[2]] {
            let input = video(Frame::test_420_frame(format, w as i32, h as i32));
            let mut timings = [Vec::new(), Vec::new()];
            // This upload clears the rotating pool on a format change.
            renderer.upload_player_frame(&input).unwrap();
            for batch in 0..24 {
                for index in [batch % 2, 1 - batch % 2] {
                    renderer.reuse_upload_buffer = index == 1;
                    let start = Instant::now();
                    for _ in 0..FRAMES {
                        renderer.upload_player_frame(&input).unwrap();
                        renderer
                            .draw_current_video(&view, w, h, None, None, OutputDescription::sdr())
                            .unwrap();
                    }
                    renderer
                        .device
                        .poll(wgpu::PollType::wait_indefinitely())
                        .unwrap();
                    if batch >= 4 {
                        timings[index].push(start.elapsed() / FRAMES);
                    }
                }
            }
            for (mode, mut samples) in ["queue", "reuse"].into_iter().zip(timings) {
                samples.sort_unstable();
                eprintln!(
                    "stream {w}x{h} {name} {mode} median {:?} p95 {:?}",
                    samples[10], samples[18]
                );
            }
        }
    }
}

#[test]
fn hevc_422_renders_a_new_pq_ramp_after_reusing_the_scaler() {
    let mut renderer = WgpuRenderer::new().unwrap();
    let mut previous = None;
    for frame in Frame::test_hevc_422() {
        renderer.upload_player_frame(&video(frame)).unwrap();
        let active = renderer.current_video.as_ref().unwrap();
        assert_eq!(active.uniforms.is_p010, 1);
        assert!(renderer.software_scaler.buffer_bytes() >= 64 * 48 * 3);
        let capture = renderer.render_current_offscreen(None).unwrap().unwrap();
        assert_eq!((capture.width, capture.height), (64, 48));
        assert!(capture.pixel(63, 47)[0] > capture.pixel(0, 0)[0]);
        let mid = capture.pixel(32, 24)[0];
        if let Some(first) = previous {
            assert!(mid > first);
        }
        previous = Some(mid);
    }
    RendererBackend::clear_current_frame(&mut renderer).unwrap();
    assert_eq!(renderer.software_scaler.buffer_bytes(), 0);
}
