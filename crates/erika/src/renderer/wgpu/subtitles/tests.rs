use super::*;
use crate::core::{RenderFrameContext, RendererBackend};
use crate::overlay::OverlayViewport;
use crate::renderer::pipeline::{VideoRenderPipeline, VideoUniforms};
use crate::subtitle::SubtitleBitmapPlacement;
use std::time::Duration;

fn fixture() -> (WgpuRenderer, OverlayFrame) {
    let mut renderer = WgpuRenderer::new().unwrap();
    let uniforms = VideoUniforms::from_pipeline(&VideoRenderPipeline::sdr_default(), false, false);
    renderer
        .upload_nv12(8, 4, &[16; 32], &[128; 16], uniforms)
        .unwrap();
    let mask = |x, color| {
        SubtitleAlphaBitmap::new(
            SubtitleBitmapPlacement::new(x, 1, 2, 2),
            3,
            color,
            vec![255, 255, 0, 255, 255],
        )
    };
    let frame = OverlayFrame {
        pts: Duration::ZERO,
        viewport: OverlayViewport::new(8, 4),
        subtitle_planes: vec![SubtitleBitmapPlane::new(
            0,
            0,
            2,
            2,
            [0, 0, 255, 255].repeat(4),
        )],
        subtitle_alpha_planes: vec![mask(1, 0xff00_0000), mask(2, 0x00ff_0000)],
        subtitle_changed: false,
    };
    (renderer, frame)
}

#[test]
fn reuses_unchanged_pixels_and_updates_animation_without_reuploading_masks() {
    let (mut renderer, mut frame) = fixture();
    let first = renderer
        .render_current_offscreen(Some(&frame))
        .unwrap()
        .unwrap();
    assert_eq!(first.pixel(0, 0), [0, 0, 255, 255]);
    assert_eq!(first.pixel(1, 1), [255, 0, 0, 255]);
    assert_eq!(first.pixel(2, 1), [0, 255, 0, 255]);
    assert_eq!(renderer.subtitles.cache.as_ref().unwrap().draws.len(), 2);
    let stats = renderer.runtime_stats();
    assert_eq!(stats.overlay_alpha_atlas_uploads, 1);
    let resources = renderer.resource_stats();
    assert_eq!(resources.overlay_atlas_bytes, 16 + 8 * 4);
    assert!(
        resources.renderer_tracked_bytes
            > resources.video_frame_bytes + resources.overlay_atlas_bytes
    );
    for i in 1..5 {
        frame.pts = Duration::from_millis(i * 16);
        frame.subtitle_changed = i % 2 == 0;
        let next = renderer
            .render_current_offscreen(Some(&frame))
            .unwrap()
            .unwrap();
        assert_eq!(next.rgba, first.rgba);
    }
    frame.subtitle_planes[0].x = 5;
    frame.subtitle_alpha_planes[0].placement.x = 6;
    frame.subtitle_alpha_planes[1].color_rgba = 0xffff_0000;
    let moved = renderer
        .render_current_offscreen(Some(&frame))
        .unwrap()
        .unwrap();
    assert_eq!(moved.pixel(0, 0), [0, 0, 0, 255]);
    assert_eq!(moved.pixel(5, 0), [0, 0, 255, 255]);
    assert_eq!(moved.pixel(6, 1), [255, 0, 0, 255]);
    assert_eq!(moved.pixel(2, 1), [255, 255, 0, 255]);
    assert_eq!(renderer.runtime_stats().overlay_alpha_atlas_reuses, 5);
    assert_eq!(renderer.runtime_stats().overlay_alpha_atlas_uploads, 1);
    frame.subtitle_changed = false;
    frame.subtitle_alpha_planes[0].alpha[0] = 0;
    let changed = renderer
        .render_current_offscreen(Some(&frame))
        .unwrap()
        .unwrap();
    assert_eq!(changed.pixel(6, 1), [0, 0, 255, 255]);
    assert_eq!(renderer.runtime_stats().overlay_alpha_atlas_uploads, 2);
    frame.subtitle_planes[0].rgba[..4].copy_from_slice(&[255, 0, 255, 255]);
    assert_eq!(
        renderer
            .render_current_offscreen(Some(&frame))
            .unwrap()
            .unwrap()
            .pixel(5, 0),
        [255, 0, 255, 255]
    );
    renderer.render_current_offscreen(None).unwrap();
    assert!(renderer.subtitles.cache.is_none());
}

#[test]
fn shares_only_the_actual_immutable_owner_and_releases_it_on_clear() {
    let (mut renderer, frame) = fixture();
    let owner = Arc::new(frame.clone());
    let wrong = Arc::new(frame);
    renderer
        .ensure_overlay_pipeline(super::super::OFFSCREEN_FORMAT)
        .unwrap();
    renderer
        .prepare_overlay_draws(
            Some(Input {
                frame: &owner,
                owner: Some(&wrong),
            }),
            OutputDescription::sdr(),
        )
        .unwrap();
    assert_eq!(Arc::strong_count(&wrong), 1);
    assert_eq!(Arc::strong_count(&owner), 1);
    renderer.subtitles.clear();
    renderer
        .prepare_overlay_draws(
            Some(Input {
                frame: &owner,
                owner: Some(&owner),
            }),
            OutputDescription::sdr(),
        )
        .unwrap();
    assert_eq!(Arc::strong_count(&owner), 2);
    assert!(renderer.prefers_shared_overlay());
    let context = RenderFrameContext::new(Duration::ZERO, 1).overlay(Some(&owner));
    let capture = renderer
        .capture_current_frame(context, 8, 4)
        .unwrap()
        .unwrap();
    assert_eq!(capture.rgba[2], 255);
    assert_eq!(renderer.runtime_stats().overlay_alpha_atlas_reuses, 1);
    renderer.clear_current_frame().unwrap();
    assert_eq!(Arc::strong_count(&owner), 1);
    assert!(renderer.subtitles.cache.is_none());
}

#[test]
fn invalid_or_over_budget_inputs_cannot_reuse_previous_content() {
    let (mut renderer, mut frame) = fixture();
    assert_eq!(retained_bytes(&frame, &[], CACHE_BUDGET, 0, 0), None);
    assert_eq!(retained_bytes(&frame, &[], usize::MAX, 0, 0), None);
    renderer.render_current_offscreen(Some(&frame)).unwrap();
    frame.subtitle_alpha_planes[0].stride = usize::MAX;
    assert!(renderer.render_current_offscreen(Some(&frame)).is_err());
    assert!(renderer.subtitles.cache.is_none());
    frame.subtitle_alpha_planes.clear();
    frame.subtitle_planes[0].width = u32::MAX;
    frame.subtitle_planes[0].height = u32::MAX;
    assert!(renderer.render_current_offscreen(Some(&frame)).is_err());
    assert!(renderer.subtitles.cache.is_none());
}
