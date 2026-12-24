use super::*;
use crate::overlay::OverlayViewport;
use crate::subtitle::{SubtitleAlphaBitmap, SubtitleBitmapPlacement};
use std::time::{Duration, Instant};

/// Isolates repeated subtitle composition. It includes the 1080p GPU video
/// draw and completion, but no decode, readback or display synchronization.
#[test]
#[ignore = "manual GPU benchmark, run in release mode"]
fn bench_subtitle_composition() {
    const WIDTH: u32 = 1920;
    const HEIGHT: u32 = 1080;
    const FRAMES: u32 = 12;
    let mut renderer = WgpuRenderer::new().unwrap();
    let uniforms = VideoUniforms::from_pipeline(&VideoRenderPipeline::sdr_default(), false, false);
    renderer
        .upload_nv12(16, 9, &[16; 144], &[128; 80], uniforms)
        .unwrap();
    renderer.ensure_video_pipeline(OFFSCREEN_FORMAT).unwrap();
    renderer.ensure_overlay_pipeline(OFFSCREEN_FORMAT).unwrap();
    let target = renderer.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("subtitle-composition-bench"),
        size: wgpu::Extent3d {
            width: WIDTH,
            height: HEIGHT,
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
    let mut overlay = OverlayFrame {
        pts: Duration::ZERO,
        viewport: OverlayViewport::new(WIDTH, HEIGHT),
        subtitle_planes: Vec::new(),
        subtitle_alpha_planes: (0..24)
            .map(|i| {
                SubtitleAlphaBitmap::new(
                    SubtitleBitmapPlacement::new(200 + (i % 3) * 500, 670 + (i / 3) * 44, 490, 50),
                    496,
                    0xffff_ff00,
                    vec![128; 496 * 50],
                )
            })
            .collect(),
        subtitle_changed: false,
    };
    for mode in ["video", "static", "moving", "redrawn"] {
        let mut elapsed = Vec::new();
        for batch in 0..28 {
            let start = Instant::now();
            for i in 0..FRAMES {
                overlay.pts += Duration::from_millis(16);
                if mode == "moving" {
                    overlay.subtitle_alpha_planes[0].placement.x = 200 + i as i32;
                } else if mode == "redrawn" {
                    overlay.subtitle_alpha_planes[0].alpha[0] = i as u8;
                }
                renderer
                    .draw_current_video(
                        &view,
                        WIDTH,
                        HEIGHT,
                        (mode != "video").then_some(subtitles::Input::borrowed(&overlay)),
                        None,
                        OutputDescription::sdr(),
                    )
                    .unwrap();
            }
            renderer
                .device
                .poll(wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: Some(Duration::from_secs(10)),
                })
                .unwrap();
            if batch >= 4 {
                elapsed.push(start.elapsed().as_secs_f64() * 1000. / FRAMES as f64);
            }
        }
        elapsed.sort_by(f64::total_cmp);
        eprintln!(
            "subtitle {mode} median {:.3} ms/frame",
            (elapsed[11] + elapsed[12]) * 0.5
        );
    }
}
