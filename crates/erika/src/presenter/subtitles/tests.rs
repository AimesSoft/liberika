use super::*;
use crate::presenter::tests::subtitle_frame;
#[cfg(all(feature = "libass", any(target_os = "macos", feature = "wgpu")))]
use crate::presenter::{DanmakuViewport, PlatformSurface, tests::CaptureCompositionProbe};
#[cfg(any(target_os = "macos", feature = "wgpu"))]
use crate::presenter::{PlaybackSnapshot, PresenterConfig, SurfaceMetrics};
#[cfg(any(target_os = "macos", feature = "wgpu"))]
use crate::subtitle::SubtitleBitmapPlane;
#[cfg(feature = "libass")]
use crate::subtitle::SubtitleFontAttachment;
use crate::subtitle::{SubtitleTextFormat, SubtitleTextSegment};

fn text_subtitle_frame(
    track_id: i64,
    start: Duration,
    end: Option<Duration>,
    text: &str,
) -> PlayerSubtitleFrame {
    let mut frame = DecodedSubtitleFrame::new(track_id, Some(start), end);
    frame.push_text(SubtitleTextSegment::new(
        SubtitleTextFormat::PlainText,
        text,
    ));
    PlayerSubtitleFrame {
        frame,
        pts: Some(start),
        media_time: start,
        late_by: None,
        generation: 1,
    }
}

#[cfg(feature = "libass")]
fn ass_subtitle_frame(
    track_id: i64,
    generation: u64,
    start: Duration,
    end: Duration,
    read_order: u64,
    resources: Arc<AssTrackResources>,
) -> PlayerSubtitleFrame {
    let mut frame = DecodedSubtitleFrame::new(track_id, Some(start), Some(end));
    frame.push_text(SubtitleTextSegment::new(
        SubtitleTextFormat::Ass,
        format!("{read_order},0,Default,,0,0,0,,{{\\pos(100,80)\\fad(50,50)}}streamed"),
    ));
    frame.ass_track = Some(resources);
    PlayerSubtitleFrame {
        frame,
        pts: Some(start),
        media_time: start,
        late_by: None,
        generation,
    }
}

#[cfg(feature = "libass")]
fn ass_test_header() -> String {
    r#"[Script Info]
ScriptType: v4.00+
PlayResX: 640
PlayResY: 360

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,Arial,32,&H00FFFFFF,&H000000FF,&H80000000,&H80000000,0,0,0,0,100,100,0,0,1,2,0,2,20,20,24,1

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
"#
        .to_string()
}

fn empty_overlay() -> OverlayFrame {
    OverlayFrame {
        pts: Duration::ZERO,
        viewport: OverlayViewport::new(640, 360),
        subtitle_planes: Vec::new(),
        subtitle_alpha_planes: Vec::new(),
        subtitle_changed: false,
    }
}

#[test]
fn subtitle_active_window_respects_start_end_and_empty_frames() {
    let active = subtitle_frame(Duration::from_secs(1), Some(Duration::from_secs(3)));

    assert!(!subtitle_is_active(&active, Duration::from_millis(999)));
    assert!(subtitle_is_active(&active, Duration::from_secs(1)));
    assert!(subtitle_is_active(&active, Duration::from_millis(2999)));
    assert!(!subtitle_is_active(&active, Duration::from_secs(3)));

    let empty = PlayerSubtitleFrame {
        frame: DecodedSubtitleFrame::new(2, Some(Duration::ZERO), None),
        pts: Some(Duration::ZERO),
        media_time: Duration::ZERO,
        late_by: None,
        generation: 1,
    };
    assert!(!subtitle_is_active(&empty, Duration::ZERO));
}

#[test]
fn subtitle_state_keeps_overlapping_bitmap_frames() {
    let mut state = SubtitleFrameState::default();
    state.push(subtitle_frame(
        Duration::from_secs(1),
        Some(Duration::from_secs(4)),
    ));
    state.push(subtitle_frame(
        Duration::from_secs(2),
        Some(Duration::from_secs(5)),
    ));
    let mut overlay = empty_overlay();

    state.append_to_overlay(
        Duration::from_secs(3),
        &mut overlay,
        &SubtitleAssStyle::default(),
    );

    assert_eq!(overlay.subtitle_planes.len(), 2);
    assert!(overlay.subtitle_changed);
}

#[test]
fn subtitle_supersampling_keeps_bitmap_pixels_and_supplies_missing_canvas() {
    let mut state = SubtitleFrameState::default();
    state.push(subtitle_frame(Duration::ZERO, Some(Duration::from_secs(3))));
    let mut overlay = empty_overlay();
    overlay.viewport = OverlayViewport::new(1280, 720);
    let style = SubtitleAssStyle {
        play_res_width: 640,
        play_res_height: 360,
        ..SubtitleAssStyle::default()
    };
    state.append_to_overlay(Duration::from_secs(1), &mut overlay, &style);
    let plane = &overlay.subtitle_planes[0];
    assert_eq!(plane.rgba.len(), 4);
    assert_eq!(plane.scaled_rect(1280, 720), (0, 0, 2, 2));
}

#[test]
fn subtitle_state_says_what_the_text_cues_say_now() {
    let mut state = SubtitleFrameState::default();
    state.push(text_subtitle_frame(
        3,
        Duration::from_secs(1),
        Some(Duration::from_secs(3)),
        "  first line  ",
    ));
    let mut ass = DecodedSubtitleFrame::new(
        4,
        Some(Duration::from_secs(2)),
        Some(Duration::from_secs(4)),
    );
    ass.push_text(SubtitleTextSegment::new(
        SubtitleTextFormat::Ass,
        "7,0,Default,,0,0,0,,{\\pos(100,80)}second\\Nline",
    ));
    state.push(PlayerSubtitleFrame {
        frame: ass,
        pts: Some(Duration::from_secs(2)),
        media_time: Duration::from_secs(2),
        late_by: None,
        generation: 1,
    });

    let words = |at: u64| -> Vec<String> {
        state
            .spoken_at(Duration::from_millis(at))
            .into_iter()
            .map(|cue| cue.text)
            .collect()
    };
    assert_eq!(words(500), Vec::<String>::new());
    assert_eq!(words(1500), vec!["first line".to_string()]);
    assert_eq!(
        words(2500),
        vec!["first line".to_string(), "second\nline".to_string()]
    );
    assert_eq!(words(3500), vec!["second\nline".to_string()]);
}

#[test]
fn subtitle_delay_keeps_a_cue_until_it_has_shown() {
    let mut state = SubtitleFrameState {
        lead: Duration::from_secs(2),
        ..SubtitleFrameState::default()
    };
    state.push(text_subtitle_frame(
        3,
        Duration::from_secs(1),
        Some(Duration::from_secs(2)),
        "early",
    ));
    // The next cue arrives at 2.5 s; with subtitles 2 s late the first
    // still has to show until 4 s on the media's clock.
    state.push(text_subtitle_frame(
        3,
        Duration::from_millis(2500),
        Some(Duration::from_secs(4)),
        "late",
    ));
    assert_eq!(state.spoken.len(), 2);
    assert_eq!(state.frames.len(), 2);
    // At 3.5 s the timeline is at 1.5 s: the first cue.
    let at = Duration::from_millis(3500).saturating_sub(state.lead);
    assert_eq!(
        state
            .spoken_at(at)
            .into_iter()
            .map(|cue| cue.text)
            .collect::<Vec<_>>(),
        vec!["early".to_string()]
    );
}

#[test]
fn subtitle_state_expires_old_frames_and_empty_frame_clears_track() {
    let mut state = SubtitleFrameState::default();
    state.push(subtitle_frame(
        Duration::from_secs(1),
        Some(Duration::from_secs(2)),
    ));
    state.push(subtitle_frame(
        Duration::from_secs(3),
        Some(Duration::from_secs(5)),
    ));
    let mut overlay = empty_overlay();

    state.append_to_overlay(
        Duration::from_secs(4),
        &mut overlay,
        &SubtitleAssStyle::default(),
    );

    assert_eq!(overlay.subtitle_planes.len(), 1);

    state.push(PlayerSubtitleFrame {
        frame: DecodedSubtitleFrame::new(2, Some(Duration::from_secs(4)), None),
        pts: Some(Duration::from_secs(4)),
        media_time: Duration::from_secs(4),
        late_by: None,
        generation: 1,
    });
    let mut overlay = empty_overlay();
    state.append_to_overlay(
        Duration::from_millis(4500),
        &mut overlay,
        &SubtitleAssStyle::default(),
    );

    assert!(overlay.subtitle_planes.is_empty());
}

#[test]
fn subtitle_state_clear_removes_open_ended_bitmap_frames() {
    let mut state = SubtitleFrameState::default();
    state.push(subtitle_frame(Duration::from_secs(1), None));
    let mut overlay = empty_overlay();

    state.append_to_overlay(
        Duration::from_secs(2),
        &mut overlay,
        &SubtitleAssStyle::default(),
    );
    assert_eq!(overlay.subtitle_planes.len(), 1);

    state.clear();
    let mut overlay = empty_overlay();
    state.append_to_overlay(
        Duration::from_secs(3),
        &mut overlay,
        &SubtitleAssStyle::default(),
    );

    assert!(overlay.subtitle_planes.is_empty());
}

#[test]
fn subtitle_state_renders_text_frames_into_overlay() {
    let mut state = SubtitleFrameState::default();
    state.push(text_subtitle_frame(
        7,
        Duration::from_secs(1),
        Some(Duration::from_secs(3)),
        "hello",
    ));
    let mut overlay = empty_overlay();

    state.append_to_overlay(
        Duration::from_secs(2),
        &mut overlay,
        &SubtitleAssStyle::default(),
    );

    #[cfg(feature = "libass")]
    assert!(!overlay.subtitle_alpha_planes.is_empty());
    #[cfg(not(feature = "libass"))]
    assert!(!overlay.subtitle_planes.is_empty());
    assert!(overlay.subtitle_changed);
}

#[cfg(any(target_os = "macos", feature = "wgpu"))]
#[test]
#[ignore = "CPU cost of a decoded bitmap on successive presentation ticks"]
fn bench_bitmap_subtitle_presenter() {
    use crate::{core::PlayerState, playback::PlaybackClock};
    let mut p = PresenterRuntime::new(PresenterConfig::default()).unwrap();
    p.current_surface_metrics = Some(SurfaceMetrics::new(1920, 1080, 1.0));
    let mut frame = subtitle_frame(Duration::ZERO, None);
    frame.frame.bitmap.planes[0] =
        SubtitleBitmapPlane::new(0, 790, 1920, 224, [240, 180, 45, 200].repeat(1920 * 224));
    p.subtitles.push(frame);
    let mut samples = Vec::new();
    for i in 0..100 {
        let pts = Duration::from_millis(16 * i);
        let snapshot = PlaybackSnapshot {
            clock: PlaybackClock::paused_at(pts),
            generation: 1,
            state: PlayerState::Paused,
        };
        let started = Instant::now();
        p.stage_video_overlay(pts, 1, 1920, 1080);
        p.apply_playback_snapshot(&snapshot, None);
        if i >= 10 {
            samples.push(started.elapsed());
        }
        let overlay = std::hint::black_box(p.current_overlay.as_ref().unwrap());
        assert_eq!(overlay.pts, pts);
        assert_eq!(overlay.subtitle_planes[0].rgba.len(), 1920 * 224 * 4);
    }
    samples.sort_unstable();
    eprintln!(
        "bitmap presenter median {:?} p95 {:?}",
        samples[45], samples[85]
    );
}

/// CPU subtitle path only. Run with --release --ignored --nocapture.
#[cfg(feature = "libass")]
#[test]
#[ignore = "subtitle CPU timing, requires libass fonts"]
fn bench_subtitle_raster() {
    let style = SubtitleAssStyle::default();
    let text = "The same line stays visible while the video clock advances.";
    for scenario in ["fixed", "open", "streamed"] {
        let mut state = SubtitleFrameState::default();
        let end = Duration::from_secs(30);
        state.push(if scenario == "streamed" {
            ass_subtitle_frame(
                2,
                1,
                Duration::ZERO,
                end,
                1,
                Arc::new(AssTrackResources::new(
                    2,
                    Arc::<[u8]>::from(ass_test_header().as_bytes()),
                    Arc::<[SubtitleFontAttachment]>::from([]),
                )),
            )
        } else {
            text_subtitle_frame(
                2,
                Duration::ZERO,
                (scenario == "fixed").then_some(end),
                text,
            )
        });
        let mut timings = Vec::new();
        let mut changed = 0;
        for tick in 0..128 {
            let mut overlay = empty_overlay();
            overlay.viewport = OverlayViewport::new(3840, 2160);
            let time = Duration::from_millis(1000 + tick * 16);
            let started = Instant::now();
            state.append_to_overlay(time, &mut overlay, &style);
            if tick >= 8 {
                timings.push(started.elapsed());
                changed += usize::from(overlay.subtitle_changed);
            }
            assert!(
                !std::hint::black_box(overlay)
                    .subtitle_alpha_planes
                    .is_empty()
            );
        }
        timings.sort_unstable();
        eprintln!(
            "subtitle {scenario}: median={:?} p95={:?} changed={changed}/120",
            timings[60], timings[114],
        );
    }
}

#[cfg(feature = "libass")]
#[test]
fn supersampling_preserves_text_and_ass_size_with_and_without_user_overrides() {
    for ass in [false, true] {
        for override_mask in [0, crate::subtitle::SUBTITLE_OVERRIDE_ALL] {
            let mut state = SubtitleFrameState::default();
            state.push(if ass {
                ass_subtitle_frame(
                    2,
                    1,
                    Duration::ZERO,
                    Duration::from_secs(2),
                    1,
                    Arc::new(AssTrackResources::new(
                        2,
                        Arc::<[u8]>::from(ass_test_header().as_bytes()),
                        Arc::<[SubtitleFontAttachment]>::from([]),
                    )),
                )
            } else {
                text_subtitle_frame(
                    2,
                    Duration::ZERO,
                    Some(Duration::from_secs(2)),
                    "Sharper subtitles",
                )
            });
            let style = SubtitleAssStyle {
                play_res_width: 640,
                play_res_height: 360,
                font_scale: 1.25,
                style: SubtitleStyleConfig {
                    override_mask,
                    ..SubtitleStyleConfig::default()
                },
                ..SubtitleAssStyle::default()
            };
            let mut normal = empty_overlay();
            state.append_to_overlay(Duration::from_millis(500), &mut normal, &style);
            let mut high = empty_overlay();
            high.viewport = OverlayViewport::new(1280, 720);
            state.append_to_overlay(Duration::from_millis(500), &mut high, &style);
            let bounds = |overlay: &OverlayFrame| {
                let parts = &overlay.subtitle_alpha_planes;
                assert!(!parts.is_empty());
                // libass pads bitmaps for SIMD alignment. Compare visible
                // coverage, not that transparent allocation padding.
                let mut bounds = [
                    f64::INFINITY,
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                ];
                for part in parts {
                    for y in 0..part.placement.height as usize {
                        for x in 0..part.placement.width as usize {
                            if part.alpha[y * part.stride + x] < 8 {
                                continue;
                            }
                            let x = part.placement.x as f64 + x as f64;
                            let y = part.placement.y as f64 + y as f64;
                            bounds[0] = bounds[0].min(x);
                            bounds[1] = bounds[1].min(y);
                            bounds[2] = bounds[2].max(x + 1.0);
                            bounds[3] = bounds[3].max(y + 1.0);
                        }
                    }
                }
                bounds
            };
            for (normal, high) in bounds(&normal).into_iter().zip(bounds(&high)) {
                assert!(
                    (normal - high / 2.0).abs() <= 3.0,
                    "ass={ass} override={override_mask}: normal={normal}, high={high}"
                );
            }
            // Returning to native resolution must invalidate libass's atlas.
            let mut restored = empty_overlay();
            state.append_to_overlay(Duration::from_millis(500), &mut restored, &style);
            assert!(restored.subtitle_changed);
            assert_eq!(bounds(&restored), bounds(&normal));
        }
    }
}

#[cfg(all(feature = "libass", any(target_os = "macos", feature = "wgpu")))]
#[test]
fn headless_subtitles_render_only_at_capture_size() {
    use crate::core::PlayerState;
    use crate::playback::PlaybackClock;

    let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
    presenter.current_media_time = Duration::from_millis(500);
    presenter.export_danmaku_viewport = Some(DanmakuViewport::new(640, 360));
    let resources = Arc::new(AssTrackResources::new(
        2,
        Arc::<[u8]>::from(ass_test_header().as_bytes()),
        Arc::from([]),
    ));
    presenter.subtitles.push(ass_subtitle_frame(
        2,
        1,
        Duration::ZERO,
        Duration::from_secs(3),
        0,
        resources,
    ));
    let first = presenter.capture_overlay(640, 360);
    assert!(!first.subtitle_alpha_planes.is_empty());

    for millis in [600, 700, 800] {
        let pts = Duration::from_millis(millis);
        presenter.stage_video_overlay(pts, 1, 1920, 1080);
        presenter.apply_playback_snapshot(
            &PlaybackSnapshot {
                clock: PlaybackClock::paused_at(pts),
                generation: 1,
                state: PlayerState::Paused,
            },
            None,
        );
        presenter.refresh_current_overlay();
        assert!(presenter.current_overlay.is_none());
        assert_eq!(presenter.stats.overlay_frames, 0);
        assert_eq!(
            presenter.subtitle_resolution.source,
            Some(OverlayViewport::new(1920, 1080))
        );
        assert_eq!(
            presenter.current_danmaku_viewport,
            presenter.export_danmaku_viewport
        );
        let capture = presenter.capture_overlay(640, 360);
        assert!(!capture.subtitle_alpha_planes.is_empty());
        assert!(
            !capture.subtitle_changed,
            "playback must not invalidate the export's libass canvas"
        );
    }
}

#[cfg(all(feature = "libass", any(target_os = "macos", feature = "wgpu")))]
#[test]
fn subtitle_overlay_follows_surface_attachment_while_paused() {
    use crate::core::{FlutterTextureHandle, FlutterTextureKind};

    let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
    presenter.renderer = Box::<CaptureCompositionProbe>::default();
    presenter.current_media_time = Duration::from_secs(1);
    presenter.subtitles.push(text_subtitle_frame(
        2,
        Duration::from_millis(500),
        Some(Duration::from_secs(3)),
        "Paused subtitle",
    ));
    presenter.stage_video_overlay(Duration::from_secs(1), 1, 640, 360);
    presenter.set_subtitle_scale(1.25);
    assert!(presenter.current_overlay.is_none());
    assert!(!presenter.subtitles.text_renderer.is_initialized());

    let surface = PlatformSurface::FlutterTexture(FlutterTextureHandle::new(
        FlutterTextureKind::Unknown,
        1,
        640,
        360,
        1.0,
    ));
    presenter.attach_surface(surface).unwrap();
    let overlay = presenter.current_overlay.as_ref().unwrap();
    assert_eq!(overlay.pts, Duration::from_secs(1));
    assert!(!overlay.subtitle_alpha_planes.is_empty());
    presenter.resize_surface(1280, 720, 2.0).unwrap();
    assert!(
        !presenter
            .current_overlay
            .as_ref()
            .unwrap()
            .subtitle_alpha_planes
            .is_empty()
    );

    presenter.detach_surface().unwrap();
    assert!(presenter.current_overlay.is_none());
    presenter.set_subtitle_delay(2_000_000);
    assert!(presenter.current_overlay.is_none());
    assert!(
        presenter
            .capture_overlay(320, 180)
            .subtitle_alpha_planes
            .is_empty()
    );
    presenter.set_subtitle_delay(0);
    assert!(
        !presenter
            .capture_overlay(320, 180)
            .subtitle_alpha_planes
            .is_empty()
    );
    presenter.attach_surface(surface).unwrap();
    assert!(
        !presenter
            .current_overlay
            .as_ref()
            .unwrap()
            .subtitle_alpha_planes
            .is_empty()
    );
}

#[cfg(any(target_os = "macos", feature = "wgpu"))]
#[test]
fn bitmap_reuse_observes_delay_overlap_expiry_rewind_and_replacement() {
    use crate::{core::PlayerState, playback::PlaybackClock};

    let mut p = PresenterRuntime::new(PresenterConfig::default()).unwrap();
    p.current_surface_metrics = Some(SurfaceMetrics::new(640, 360, 1.0));
    p.set_subtitle_delay(100_000);
    let generation = p.player.playback_generation();
    let (sender, receiver) = crossbeam_channel::unbounded();
    p.subtitle_frames = receiver;
    let send = |start, end: Option<u64>, red| {
        let mut cue = subtitle_frame(Duration::from_millis(start), end.map(Duration::from_millis));
        cue.generation = generation;
        cue.frame.bitmap.planes[0].rgba[0] = red;
        sender.send(cue).unwrap();
    };
    let tick = |p: &mut PresenterRuntime, millis, expected: &[u8]| {
        p.pump_subtitles();
        let pts = Duration::from_millis(millis);
        p.stage_video_overlay(pts, generation, 640, 360);
        p.apply_playback_snapshot(
            &PlaybackSnapshot {
                generation,
                clock: PlaybackClock::paused_at(pts),
                state: PlayerState::Paused,
            },
            None,
        );
        let overlay = p.current_overlay.as_ref().unwrap();
        assert_eq!(overlay.pts, pts);
        let colors = overlay
            .subtitle_planes
            .iter()
            .map(|plane| plane.rgba[0])
            .collect::<Vec<_>>();
        assert_eq!(colors, expected);
    };
    send(100, Some(750), 120);
    send(500, Some(1300), 180);
    tick(&mut p, 250, &[120]);
    let pixels = p.current_overlay.as_ref().unwrap().subtitle_planes[0]
        .rgba
        .as_ptr();
    tick(&mut p, 300, &[120]);
    assert!(!p.current_overlay.as_ref().unwrap().subtitle_changed);
    assert_eq!(
        p.current_overlay.as_ref().unwrap().subtitle_planes[0]
            .rgba
            .as_ptr(),
        pixels
    );
    tick(&mut p, 199, &[]);
    tick(&mut p, 200, &[120]);
    tick(&mut p, 599, &[120]);
    tick(&mut p, 600, &[120, 180]);
    tick(&mut p, 850, &[180]);
    tick(&mut p, 1400, &[]);
    send(1301, None, 200);
    tick(&mut p, 1450, &[200]);
    send(1301, None, 50);
    tick(&mut p, 1450, &[50]);
    p.set_subtitle_delay(200_000);
    tick(&mut p, 1450, &[]);
    tick(&mut p, 1501, &[50]);
}

#[cfg(any(target_os = "macos", feature = "wgpu"))]
#[test]
fn subtitle_events_are_drawn_once_at_the_sampled_clock_even_while_paused() {
    use crate::core::PlayerState;
    use crate::playback::PlaybackClock;

    let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
    presenter.current_surface_metrics = Some(SurfaceMetrics::new(640, 360, 1.0));
    let generation = presenter.player.playback_generation();
    let now = Duration::from_secs(1);
    let snapshot = PlaybackSnapshot {
        generation,
        clock: PlaybackClock::paused_at(now),
        state: PlayerState::Paused,
    };
    let (sender, receiver) = crossbeam_channel::unbounded();
    presenter.subtitle_frames = receiver;
    let mut cue = text_subtitle_frame(
        7,
        Duration::ZERO,
        Some(Duration::from_millis(1100)),
        "Current",
    );
    cue.generation = generation;
    sender.send(cue).unwrap();
    presenter.pump_subtitles();

    // Neither queued upload may discard a cue the viewer still sees.
    presenter.stage_video_overlay(Duration::from_millis(1200), generation, 320, 180);
    presenter.stage_video_overlay(Duration::from_millis(1300), generation, 640, 360);
    assert!(presenter.current_overlay.is_none());
    assert_eq!(presenter.stats.overlay_frames, 0);
    presenter.apply_playback_snapshot(&snapshot, None);
    let visible = presenter.current_overlay.as_ref().unwrap();
    assert_eq!(visible.pts, now);
    assert!(!visible.is_empty());
    assert_eq!(presenter.stats.overlay_frames, 1);
    presenter.apply_playback_snapshot(&snapshot, None);
    assert_eq!(presenter.stats.overlay_frames, 1);

    // A clear event and then a replacement can arrive at the same PTS.
    for text in ["", "Next"] {
        let mut cue = text_subtitle_frame(7, now, None, text);
        cue.generation = generation;
        sender.send(cue).unwrap();
        presenter.pump_subtitles();
        presenter.apply_playback_snapshot(&snapshot, None);
        let visible = presenter.current_overlay.as_ref().unwrap();
        assert_eq!(visible.pts, now);
        assert_eq!(visible.is_empty(), text.is_empty());
    }
    assert_eq!(presenter.stats.overlay_frames, 2);
}

#[cfg(all(feature = "libass", any(target_os = "macos", feature = "wgpu")))]
#[test]
fn output_subtitles_refresh_while_paused_and_restore_picture_coordinates() {
    let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
    presenter.current_media_time = Duration::from_secs(1);
    presenter.current_surface_metrics = Some(SurfaceMetrics::new(640, 640, 2.0));
    presenter.subtitles.push(text_subtitle_frame(
        2,
        Duration::ZERO,
        Some(Duration::from_secs(10)),
        "Letterbox",
    ));
    presenter.stage_video_overlay(presenter.current_media_time, 1, 640, 360);
    presenter.refresh_current_overlay();
    let playback_viewport = |presenter: &PresenterRuntime| {
        let frame = presenter.current_overlay.as_ref().unwrap();
        assert!(!frame.subtitle_alpha_planes.is_empty());
        frame.viewport
    };
    assert_eq!(
        playback_viewport(&presenter),
        OverlayViewport::new(1280, 720)
    );
    presenter
        .set_subtitle_layout(SubtitleLayout::Output)
        .unwrap();
    assert_eq!(
        playback_viewport(&presenter),
        OverlayViewport::new(1280, 1280)
    );
    // A surface isn't needed for the resize callback in this probe.
    presenter.renderer = Box::<CaptureCompositionProbe>::default();
    presenter.resize_surface(540, 960, 3.0).unwrap();
    assert_eq!(
        playback_viewport(&presenter),
        OverlayViewport::new(1080, 1920)
    );
    assert_eq!(
        presenter.capture_overlay(320, 180).viewport,
        OverlayViewport::new(320, 180)
    );
    assert_eq!(
        playback_viewport(&presenter),
        OverlayViewport::new(1080, 1920)
    );
    presenter
        .set_subtitle_layout(SubtitleLayout::Picture)
        .unwrap();
    assert_eq!(
        playback_viewport(&presenter),
        OverlayViewport::new(1280, 720)
    );
    // A custom backend without output support must leave the active
    // presenter layout and overlay untouched.
    assert!(
        presenter
            .set_subtitle_layout(SubtitleLayout::Output)
            .is_err()
    );
    assert_eq!(presenter.subtitle_layout(), SubtitleLayout::Picture);
    assert_eq!(
        playback_viewport(&presenter),
        OverlayViewport::new(1280, 720)
    );
}

#[cfg(all(feature = "libass", any(target_os = "macos", feature = "wgpu")))]
#[test]
fn subtitle_quality_toggles_refresh_paused_frames_without_accumulating_scale() {
    let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
    presenter.current_surface_metrics = Some(SurfaceMetrics::new(640, 360, 1.0));
    presenter.current_media_time = Duration::from_secs(1);
    presenter.subtitles.push(text_subtitle_frame(
        2,
        Duration::ZERO,
        Some(Duration::from_secs(3)),
        "Paused subtitle",
    ));
    presenter.stage_video_overlay(Duration::from_secs(1), 1, 640, 360);
    presenter.refresh_current_overlay();
    assert_eq!(
        presenter.current_overlay.as_ref().unwrap().viewport,
        OverlayViewport::new(1280, 720)
    );
    presenter.set_subtitle_supersampling(false);
    assert_eq!(
        presenter.current_overlay.as_ref().unwrap().viewport,
        OverlayViewport::new(640, 360)
    );
    presenter.set_subtitle_supersampling(true);
    for _ in 0..3 {
        presenter.refresh_current_overlay();
        assert_eq!(
            presenter.current_overlay.as_ref().unwrap().viewport,
            OverlayViewport::new(1280, 720)
        );
    }
    presenter.set_subtitle_supersampling(false);
    assert_eq!(
        presenter.current_overlay.as_ref().unwrap().viewport,
        OverlayViewport::new(640, 360)
    );
    assert!(
        !presenter
            .current_overlay
            .as_ref()
            .unwrap()
            .subtitle_alpha_planes
            .is_empty()
    );
}

#[cfg(feature = "libass")]
#[test]
fn subtitle_state_streams_ass_into_alpha_planes_and_clears_track() {
    let header = ass_test_header();
    let resources = Arc::new(AssTrackResources::new(
        2,
        Arc::<[u8]>::from(header.as_bytes()),
        Arc::<[crate::subtitle::SubtitleFontAttachment]>::from([]),
    ));
    let mut state = SubtitleFrameState::default();
    state.push(ass_subtitle_frame(
        2,
        3,
        Duration::ZERO,
        Duration::from_secs(2),
        7,
        resources,
    ));
    assert!(state.frames.is_empty());

    let mut overlay = empty_overlay();
    state.append_to_overlay(
        Duration::from_millis(500),
        &mut overlay,
        &SubtitleAssStyle::default(),
    );
    assert!(overlay.subtitle_planes.is_empty());
    assert!(!overlay.subtitle_alpha_planes.is_empty());
    assert!(overlay.subtitle_changed);

    state.push(PlayerSubtitleFrame {
        frame: DecodedSubtitleFrame::new(2, Some(Duration::from_secs(1)), None),
        pts: Some(Duration::from_secs(1)),
        media_time: Duration::from_secs(1),
        late_by: None,
        generation: 4,
    });
    let mut cleared = empty_overlay();
    state.append_to_overlay(
        Duration::from_millis(750),
        &mut cleared,
        &SubtitleAssStyle::default(),
    );
    assert!(cleared.subtitle_alpha_planes.is_empty());
    assert!(state.ass_renderer.renderer.is_none());
}

#[cfg(feature = "libass")]
#[test]
fn subtitle_state_rebuilds_ass_track_on_generation_change() {
    let header = ass_test_header();
    let resources = Arc::new(AssTrackResources::new(
        2,
        Arc::<[u8]>::from(header.as_bytes()),
        Arc::<[crate::subtitle::SubtitleFontAttachment]>::from([]),
    ));
    let mut state = SubtitleFrameState::default();
    state.push(ass_subtitle_frame(
        2,
        1,
        Duration::ZERO,
        Duration::from_secs(2),
        1,
        resources.clone(),
    ));
    state.push(ass_subtitle_frame(
        2,
        2,
        Duration::from_secs(10),
        Duration::from_secs(12),
        1,
        resources,
    ));

    assert_eq!(state.ass_renderer.generation, 2);
    let mut overlay = empty_overlay();
    state.append_to_overlay(
        Duration::from_millis(500),
        &mut overlay,
        &SubtitleAssStyle::default(),
    );
    assert!(overlay.subtitle_alpha_planes.is_empty());
}

#[cfg(feature = "libass")]
#[test]
fn subtitle_state_resets_memory_font_revision_on_clear() {
    let header = ass_test_header();
    let resources = Arc::new(AssTrackResources::new(
        2,
        Arc::<[u8]>::from(header.as_bytes()),
        Arc::<[crate::subtitle::SubtitleFontAttachment]>::from([]),
    ));
    let mut state = SubtitleFrameState::default();

    // Simulate memory fonts having been installed at revision 5.
    state.ass_renderer.memory_font_revision = 5;

    // Push an ASS frame with a different track_id to trigger clear() via
    // process_frame when the track_id doesn't match.
    state.push(ass_subtitle_frame(
        3,
        1,
        Duration::ZERO,
        Duration::from_secs(2),
        1,
        resources,
    ));

    // Regression: clear() must reset memory_font_revision so that the
    // next render() call detects the mismatch and rebuilds the renderer
    // with the current memory-font snapshot.
    assert_eq!(
        state.ass_renderer.memory_font_revision, 0,
        "memory_font_revision should be reset to 0 after clear()"
    );

    // When render() is called with a non-zero revision, it should
    // trigger a rebuild with memory fonts and update the field.
    let mut overlay = empty_overlay();
    let style = SubtitleAssStyle {
        memory_font_revision: 5,
        ..Default::default()
    };
    state.append_to_overlay(Duration::from_millis(500), &mut overlay, &style);

    assert_eq!(
        state.ass_renderer.memory_font_revision, 5,
        "memory_font_revision should be updated after render() rebuilds with memory fonts"
    );
}

#[cfg(feature = "wgpu")]
#[test]
fn registering_an_unselected_memory_font_does_not_invalidate_renderers() {
    let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
    let danmaku_generation = presenter.danmaku_font_selection().generation;
    let subtitle_revision = presenter
        .subtitle_ass_style(OverlayViewport::new(640, 360))
        .memory_font_revision;

    let id = presenter
        .register_subtitle_font_bytes(crate::NIPAPLAY_FALLBACK_FONT)
        .unwrap();

    assert!(id > 0);
    assert_eq!(presenter.subtitle_memory_font_status().generation, 1);
    assert_eq!(
        presenter.danmaku_font_selection().generation,
        danmaku_generation
    );
    assert_eq!(
        presenter
            .subtitle_ass_style(OverlayViewport::new(640, 360))
            .memory_font_revision,
        subtitle_revision
    );

    presenter.select_subtitle_memory_fonts(&[id]).unwrap();
    let selected = presenter.subtitle_ass_style(OverlayViewport::new(640, 360));
    let resized = presenter.subtitle_ass_style(OverlayViewport::new(1280, 720));
    assert_eq!(selected.memory_fonts.len(), 1);
    assert!(Arc::ptr_eq(&selected.memory_fonts, &resized.memory_fonts));
    assert!(Arc::ptr_eq(
        &selected.memory_fonts,
        &presenter.danmaku_font_selection().fonts
    ));
    presenter.clear_subtitle_memory_fonts();
    let cleared = presenter.subtitle_ass_style(OverlayViewport::new(640, 360));
    assert!(cleared.memory_fonts.is_empty());
    assert_ne!(cleared.memory_font_revision, selected.memory_font_revision);
    assert_eq!(selected.memory_fonts.len(), 1);
}
