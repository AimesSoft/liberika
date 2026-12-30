use super::super::*;
use crate::TransferFunction;
use crate::danmaku::{DanmakuGlyphInstance, DanmakuViewport};
use std::time::Duration;

fn upload_rgb(renderer: &mut WgpuRenderer, primaries: ColorPrimaries, level: u8) {
    // Match the nonlinear RGB input produced by Android hardware import.
    let source = SourceColorState::new(primaries, TransferFunction::Pq);
    let pipeline = VideoRenderPipeline::new(
        source,
        OutputDescription::sdr().tone_map_target_for(&source),
    );
    let uniforms = VideoUniforms::from_pipeline(&pipeline, false, false);
    let texture = renderer.create_plane_texture(
        "hdr-rgb",
        8,
        4,
        OFFSCREEN_FORMAT,
        &[level, level, level, 255].repeat(32),
        32,
    );
    renderer
        .upload_converted_rgb_texture(texture, 8, 4, uniforms, Some(source))
        .unwrap();
}

#[test]
fn repeated_ticks_keep_danmaku_live_and_reuse_one_image() {
    let mut renderer = WgpuRenderer::new().unwrap();
    let mut plan = DanmakuRenderPlan::empty(Duration::ZERO, 1, DanmakuViewport::new(8, 8));
    plan.atlas = Some(std::sync::Arc::new(DanmakuGlyphAtlas {
        width: 1,
        height: 1,
        stride: 1,
        fill_alpha: vec![255],
        outline_alpha: vec![0],
        version: 1,
        update: None,
    }));
    plan.items.push(DanmakuGlyphInstance {
        item_id: 1,
        rect: [0.0, 0.0, 1.0, 1.0],
        tex_rect: [0.0, 0.0, 1.0, 1.0],
        color_rgba: [0.0, 1.0, 0.0, 1.0],
        outline_rgba: [0.0; 4],
        shadow_rgba: [0.0; 4],
        shadow_offset: [0.0; 2],
    });
    let mut last_frame = None;
    let mut storage = None;
    for tick in 0..60 {
        let frame = tick * 24 / 60;
        if last_frame != Some(frame) {
            // Matching primaries keep the asynchronous LUT out of this count.
            upload_rgb(
                &mut renderer,
                ColorPrimaries::Bt709,
                if frame % 2 == 0 { 0 } else { 150 },
            );
            last_frame = Some(frame);
        }
        let x = tick % 8;
        plan.items[0].rect[0] = x as f32;
        let image = renderer
            .render_current_offscreen_sized(8, 8, None, Some(&plan))
            .unwrap()
            .unwrap();
        assert_eq!(image.pixel(x, 0), [0, 255, 0, 255]);
        assert_eq!(image.pixel((x + 7) % 8, 0), [0, 0, 0, 255]);
        assert_eq!(image.pixel(4, 3)[0] > 50, frame % 2 != 0);
        let view = &renderer.tone_map_cache.plane.as_ref().unwrap().view;
        assert_eq!(storage.get_or_insert_with(|| view.clone()), view);
    }
    let stats = renderer.runtime_stats();
    assert_eq!(stats.rendered_frames, 60);
    assert_eq!(stats.danmaku_passes, 60);
    assert_eq!(stats.tonemap_passes, 24);
    assert_eq!(stats.tonemap_cache_hits, 36);
    renderer.clear_current_frame().unwrap();
    assert!(renderer.tone_map_cache.plane.is_none());
}

#[test]
fn post_processing_and_subtitles_follow_each_tick_on_cache_hits() {
    let mut renderer = WgpuRenderer::new().unwrap();
    upload_rgb(&mut renderer, ColorPrimaries::Bt709, 0);
    let overlay = OverlayFrame {
        pts: Duration::ZERO,
        viewport: crate::overlay::OverlayViewport::new(8, 4),
        subtitle_planes: vec![crate::subtitle::SubtitleBitmapPlane::new(
            1,
            1,
            2,
            2,
            [255, 0, 0, 255].repeat(4),
        )],
        subtitle_alpha_planes: Vec::new(),
        subtitle_changed: true,
    };
    for stage in ["MAIN", "OUTPUT"] {
        let source = format!(
            "//!HOOK {stage}\n//!BIND HOOKED\nvec4 hook() {{
            vec4 c = HOOKED_tex(HOOKED_pos);
            return vec4(0.0, c.r, float(frame % 2), 1.0);
        }}"
        );
        let shader = PostProcessShader::parse_str("pulse", &source).unwrap();
        renderer.set_post_process_shader(Some(std::sync::Arc::new(shader)));
        let first = renderer
            .render_current_offscreen(Some(&overlay))
            .unwrap()
            .unwrap();
        let second = renderer.render_current_offscreen(None).unwrap().unwrap();
        let expected = if stage == "MAIN" {
            [255, 0, 0, 255]
        } else {
            [0, 255, 0, 255]
        };
        assert_eq!(first.pixel(1, 1), expected);
        assert_eq!(first.pixel(6, 1), [0, 0, 0, 255]);
        assert_eq!(second.pixel(1, 1), [0, 0, 255, 255]);
    }
    assert_eq!(renderer.stats.tonemap_passes, 2);
    assert_eq!(renderer.stats.tonemap_cache_hits, 2);
}

#[test]
fn lut_completion_resize_and_sdr_do_not_reuse_stale_pixels() {
    let mut renderer = WgpuRenderer::new().unwrap();
    upload_rgb(&mut renderer, ColorPrimaries::Bt2020, 100);
    // Force the initial draw without a gamut texture even if another test
    // or player already populated the shared CPU cache.
    let video = renderer.current_video.as_mut().unwrap();
    let source = video.source_color.take();
    let uniforms = video.uniforms;
    video.uniforms.gamut_lut_enabled = 0;
    renderer.render_current_offscreen(None).unwrap().unwrap();
    let video = renderer.current_video.as_mut().unwrap();
    video.source_color = source;
    video.uniforms = uniforms;
    renderer.wait_for_gamut_lut(&uniforms);
    renderer.render_current_offscreen(None).unwrap().unwrap();
    assert_eq!(renderer.stats.tonemap_passes, 2);
    let sized = renderer
        .render_current_offscreen_sized(6, 9, None, None)
        .unwrap()
        .unwrap();
    assert_eq!(sized.pixel(0, 0), [0, 0, 0, 255]);
    assert_eq!(renderer.stats.tonemap_passes, 3);
    renderer
        .render_current_offscreen_sized(6, 9, None, None)
        .unwrap()
        .unwrap();
    assert_eq!(renderer.stats.tonemap_cache_hits, 1);
    let sdr = VideoUniforms::from_pipeline(&VideoRenderPipeline::sdr_default(), false, false);
    renderer
        .upload_nv12(4, 4, &[235; 16], &[128; 8], sdr)
        .unwrap();
    for _ in 0..2 {
        let image = renderer.render_current_offscreen(None).unwrap().unwrap();
        assert!(image.pixel(0, 0)[0] > 200);
        assert!(renderer.tone_map_cache.plane.is_none());
    }
    assert_eq!(renderer.stats.tonemap_passes, 3);
    assert_eq!(renderer.stats.tonemap_cache_hits, 1);
}

#[test]
fn unavailable_cache_draws_directly_and_retries_at_another_size() {
    let mut renderer = WgpuRenderer::new().unwrap();
    upload_rgb(&mut renderer, ColorPrimaries::Bt709, 130);
    // Simulate a failed allocation without exhausting the machine's GPU memory.
    renderer.tone_map_cache.failed = Some((
        wgpu::Extent3d {
            width: 8,
            height: 4,
            depth_or_array_layers: 1,
        },
        OFFSCREEN_FORMAT,
    ));
    let direct = renderer.render_current_offscreen(None).unwrap().unwrap();
    assert!(direct.pixel(0, 0)[0] > 50);
    renderer.render_current_offscreen(None).unwrap().unwrap();
    assert!(renderer.tone_map_cache.plane.is_none());
    assert_eq!(renderer.stats.tonemap_passes, 2);
    renderer
        .render_current_offscreen_sized(7, 4, None, None)
        .unwrap()
        .unwrap();
    assert!(renderer.tone_map_cache.plane.is_some());
    let cached = renderer.render_current_offscreen(None).unwrap().unwrap();
    assert_eq!(cached.rgba, direct.rgba);
    assert_eq!(
        renderer
            .render_current_offscreen(None)
            .unwrap()
            .unwrap()
            .rgba,
        direct.rgba
    );
    assert_eq!(renderer.stats.tonemap_cache_hits, 1);
}

#[test]
fn switching_upscaling_rebuilds_the_same_upload() {
    let mut renderer = WgpuRenderer::new().unwrap();
    // A completed tuning job replaces the SR pool and legitimately forces
    // another tone-map pass. Keep the kernel fixed while testing mode changes.
    let mut config = renderer.upscaler.selected_config();
    config.autotune = false;
    renderer.upscaler = WgpuArtCnn::new_with_config(&renderer.adapter, &renderer.device, config);
    upload_rgb(&mut renderer, ColorPrimaries::Bt709, 100);
    for (index, mode) in [
        LumaUpscalerMode::Off,
        LumaUpscalerMode::Fsr1,
        LumaUpscalerMode::Off,
    ]
    .into_iter()
    .enumerate()
    {
        renderer.set_luma_upscaler(mode);
        renderer.upscaler.wait_ready().unwrap();
        for _ in 0..2 {
            renderer
                .render_current_offscreen_sized(16, 8, None, None)
                .unwrap()
                .unwrap();
        }
        assert_eq!(renderer.stats.tonemap_passes, index as u64 + 1);
        assert_eq!(renderer.stats.tonemap_cache_hits, index as u64 + 1);
    }
    assert_eq!(renderer.upscaler.stats().upscaled_frames, 1);
}

#[test]
fn full_rate_video_releases_the_private_plane_and_a_pause_recovers_it() {
    let mut renderer = WgpuRenderer::new().unwrap();
    let mut previous = None;
    for tick in 0..40 {
        upload_rgb(
            &mut renderer,
            ColorPrimaries::Bt709,
            if tick % 2 == 0 { 0 } else { 150 },
        );
        let image = renderer.render_current_offscreen(None).unwrap().unwrap();
        assert_eq!(image.pixel(0, 0)[0] > 50, tick % 2 != 0);
        assert_eq!(renderer.tone_map_cache.plane.is_some(), tick < 14);
        previous = Some(image);
    }
    let reference = previous.unwrap();
    for repeat in 0..6 {
        let image = renderer.render_current_offscreen(None).unwrap().unwrap();
        assert_eq!(reference, image);
        assert_eq!(renderer.tone_map_cache.plane.is_some(), repeat >= 1);
    }
    assert_eq!(renderer.stats.tonemap_passes, 42);
    assert_eq!(renderer.stats.tonemap_cache_hits, 4);
}

#[test]
fn rejected_cache_texture_leaves_the_same_pipeline_ready_for_playback() {
    let mut renderer = WgpuRenderer::new().unwrap();
    renderer.ensure_video_pipeline(OFFSCREEN_FORMAT).unwrap();
    let pipeline = renderer.video_pipeline.as_ref().unwrap();
    let width = renderer.device.limits().max_texture_dimension_2d + 1;
    renderer
        .tone_map_cache
        .prepare(&renderer.device, pipeline, 1, width, 4, None);
    assert!(renderer.tone_map_cache.plane.is_none());
    assert!(renderer.tone_map_cache.failed.is_some());
    assert!(pipeline.blit.get().is_none());
    upload_rgb(&mut renderer, ColorPrimaries::Bt709, 150);
    let image = renderer.render_current_offscreen(None).unwrap().unwrap();
    assert!(image.pixel(0, 0)[0] > 50);
    assert!(renderer.tone_map_cache.failed.is_none());
}
