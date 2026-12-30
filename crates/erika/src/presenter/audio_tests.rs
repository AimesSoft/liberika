use super::*;
use crate::core::PlayerState;
use crate::ffmpeg::{PcmAudioFrame, PcmFormat};
use crate::playback::PlaybackClock;

fn silent_blocks(presenter: &mut PresenterRuntime, count: usize) {
    let generation = presenter.player.playback_generation();
    let (tx, rx) = crossbeam_channel::bounded(count);
    presenter.audio_frames = rx;
    presenter
        .player
        .set_playback_snapshot_for_test(PlaybackSnapshot {
            clock: PlaybackClock::running_at(Duration::ZERO, Instant::now()),
            generation,
            state: PlayerState::Playing,
        });
    for i in 0..count {
        tx.send(PlayerAudioFrame {
            frame: PcmAudioFrame {
                format: PcmFormat::f32_interleaved(48_000, 2),
                pts: Some(Duration::from_millis(i as u64 * 10)),
                frames: 480,
                samples: vec![0.0; 960],
            },
            generation,
        })
        .unwrap();
    }
}

/// The test supplies already decoded silence. No display ticks or measurements
/// touch the presenter while the backend consumes the next 700 ms.
#[test]
#[ignore = "requires an active native audio output route"]
fn silent_device_survives_a_blocked_renderer() {
    let mut p = PresenterRuntime::new(PresenterConfig::default()).unwrap();
    silent_blocks(&mut p, 240);
    let deadline = Instant::now() + Duration::from_secs(5);
    let before = loop {
        p.pump_audio();
        let snapshot = p.runtime_snapshot();
        if snapshot.audio_output_read_frames >= 960 && snapshot.audio_output_queued_frames >= 9_600
        {
            break snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "audio output did not start, failures={}",
            p.stats().audio_failures
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    let stall = Instant::now();
    std::thread::sleep(Duration::from_millis(700));
    let after = p.runtime_snapshot();
    let read = after.audio_output_read_frames - before.audio_output_read_frames;
    let underflow = after.audio_output_underflow_frames - before.audio_output_underflow_frames;
    eprintln!(
        "display blocked={:?} initial={} consumed={} underflow={} remaining={}",
        stall.elapsed(),
        before.audio_output_queued_frames,
        read,
        underflow,
        after.audio_output_queued_frames
    );
    assert!(
        read > 24_000,
        "device did not read beyond its initial prefill"
    );
    assert_eq!(underflow, 0);
    assert!(after.audio_output_queued_frames > 0);
    p.reset_audio_output();
}

/// Use a real demuxer and playback worker. Only the display sink is simulated.
#[derive(Default)]
struct VideoSink {
    current: bool,
    hold: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
impl RendererBackend for VideoSink {
    fn attach_surface(&mut self, _: PlatformSurface) -> Result<()> {
        Ok(())
    }
    fn detach_surface(&mut self) -> Result<()> {
        Ok(())
    }
    fn resize_surface(&mut self, _: SurfaceMetrics) -> Result<()> {
        Ok(())
    }
    fn render_test_frame(&mut self, _: f64) -> Result<()> {
        Ok(())
    }
    fn upload_player_frame(&mut self, _: &PlayerVideoFrame) -> Result<()> {
        self.current = true;
        Ok(())
    }
    fn clear_current_frame(&mut self) -> Result<()> {
        self.current = false;
        Ok(())
    }
    fn render_current_frame(&mut self, _: RenderFrameContext<'_>) -> Result<bool> {
        Ok(self.current && !self.hold.load(std::sync::atomic::Ordering::Relaxed))
    }
}

fn wait_for_playback(
    p: &mut PresenterRuntime,
    done: impl Fn(&PresenterRuntimeSnapshot) -> bool,
) -> PresenterRuntimeSnapshot {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        p.render_tick(0.0).unwrap();
        let snapshot = p.runtime_snapshot();
        if done(&snapshot) {
            return snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "playback stalled at {:?}, state={:?} stats={:?} read={} queued={} underflow={}",
            snapshot.media_time,
            p.player.state(),
            snapshot.stats,
            snapshot.audio_output_read_frames,
            snapshot.audio_output_queued_frames,
            snapshot.audio_output_underflow_frames
        );
        std::thread::sleep(Duration::from_millis(8));
    }
}

#[test]
#[ignore = "requires an active native audio output route"]
fn muted_rate_change_survives_a_blocked_renderer() {
    let mut p = PresenterRuntime::new(PresenterConfig::default()).unwrap();
    p.renderer = Box::<VideoSink>::default();
    p.set_muted(true);
    let file = crate::test_manifest_dir().join("testdata/playback/playback-fixture.mkv");
    p.open(MediaRequest::new(file.to_string_lossy())).unwrap();
    p.play().unwrap();
    let before = wait_for_playback(&mut p, |s| {
        s.audio_output_read_frames >= 4_800 && s.audio_output_queued_frames >= 9_600
    });
    p.set_playback_rate(2.0).unwrap();
    // No presenter ticks while the old-rate queue drains.
    std::thread::sleep(Duration::from_millis(1600));
    let after = p.runtime_snapshot();
    assert_eq!(p.player.playback_snapshot().clock.rate(), 2.0);
    assert!(after.audio_output_read_frames - before.audio_output_read_frames > 65_000);
    assert_eq!(
        after.audio_output_underflow_frames,
        before.audio_output_underflow_frames
    );
    p.render_tick(0.0).unwrap();
    assert!(p.pending_playback_rate.is_none());
    assert_eq!(p.playback_rate, 2.0);
    p.close().unwrap();
}

#[test]
#[ignore = "requires an active native audio output route"]
fn muted_file_survives_blocked_render_and_track_changes() {
    let mut p = PresenterRuntime::new(PresenterConfig::default()).unwrap();
    p.renderer = Box::<VideoSink>::default();
    p.set_muted(true);
    let file = crate::test_manifest_dir().join("testdata/playback/playback-fixture.mkv");
    p.open(MediaRequest::new(file.to_string_lossy())).unwrap();
    p.play().unwrap();
    let before = wait_for_playback(&mut p, |s| {
        s.audio_output_read_frames >= 4_800 && s.audio_output_queued_frames >= 9_600
    });
    let started = Instant::now();
    std::thread::sleep(Duration::from_millis(700));
    let after = p.runtime_snapshot();
    let read = after.audio_output_read_frames - before.audio_output_read_frames;
    let underflow = after.audio_output_underflow_frames - before.audio_output_underflow_frames;
    eprintln!(
        "file blocked={:?} initial={} consumed={} underflow={} remaining={} video_pending={} audio_pending={} player={:?}",
        started.elapsed(),
        before.audio_output_queued_frames,
        read,
        underflow,
        after.audio_output_queued_frames,
        p.video_frames.len(),
        p.audio_frames.len(),
        p.player.state()
    );
    assert!(read > 24_000);
    assert_eq!(underflow, 0);
    p.pause().unwrap();
    assert!(!p.audio.snapshot().started);
    p.seek(Duration::from_secs(3)).unwrap();
    let other = p
        .tracks()
        .into_iter()
        .find(|t| {
            t.kind == crate::core::TrackKind::Audio && Some(t.id) != p.track_selection().audio
        })
        .unwrap()
        .id;
    p.select_audio_track(Some(other)).unwrap();
    p.play().unwrap();
    wait_for_playback(&mut p, |s| {
        s.audio_output_read_frames >= 2_400 && s.media_time >= Duration::from_secs(3)
    });
    assert_eq!(p.track_selection().audio, Some(other));
    p.set_playback_rate(1.5).unwrap();
    p.seek(Duration::from_secs(1)).unwrap();
    wait_for_playback(&mut p, |s| {
        s.audio_output_read_frames >= 2_400
            && s.media_time >= Duration::from_secs(1)
            && s.media_time < Duration::from_secs(3)
    });
    assert!(p.pending_playback_rate.is_none());
    assert_eq!(p.stats().audio_failures, 0);
    p.stop().unwrap();
    p.close().unwrap();
}

#[test]
#[ignore = "requires an active native audio output route"]
fn muted_seek_to_short_tail_reaches_the_device() {
    let mut counts = vec![];
    for rate in [1.0, 2.0] {
        let mut p = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        p.renderer = Box::<VideoSink>::default();
        p.set_muted(true);
        let file = crate::test_manifest_dir().join("testdata/playback/playback-fixture.mkv");
        p.open(MediaRequest::new(file.to_string_lossy())).unwrap();
        p.seek(Duration::from_millis(7820)).unwrap();
        p.set_playback_rate(rate).unwrap();
        p.play().unwrap();
        let start = Instant::now();
        let deadline = start + Duration::from_secs(5);
        let mut started = None;
        let mut first_read = None;
        loop {
            p.render_tick(0.0).unwrap();
            let snapshot = p.runtime_snapshot();
            if p.audio.snapshot().started {
                started.get_or_insert_with(|| start.elapsed());
            }
            if snapshot.audio_output_read_frames > 0 {
                first_read.get_or_insert_with(|| start.elapsed());
            }
            if p.player.is_stopped_at_end() {
                let snapshot = p.runtime_snapshot();
                assert!(first_read.is_some() || snapshot.audio_output_read_frames > 0);
                assert_eq!(snapshot.audio_output_queued_frames, 0);
                assert!(p.audio_frames.is_empty());
                assert!(!p.audio.snapshot().started);
                assert_eq!(
                    p.audio.snapshot().state,
                    crate::audio::AudioOutputState::Stopped
                );
                eprintln!(
                    "short-tail start={started:?} first_read={first_read:?} elapsed={:?}",
                    start.elapsed()
                );
                counts.push(snapshot.audio_output_read_frames);
                eprintln!(
                    "short-tail rate={rate} written={} read={} queued={} pending={} media={:?} pushed={} failures={}",
                    snapshot.audio_output_written_frames,
                    snapshot.audio_output_read_frames,
                    snapshot.audio_output_queued_frames,
                    p.audio_frames.len(),
                    snapshot.media_time,
                    snapshot.stats.pushed_audio_frames,
                    snapshot.stats.audio_failures
                );
                break;
            }
            assert!(
                Instant::now() < deadline,
                "tail failed to end, started={started:?}, first_read={first_read:?}, state={:?}, read={}, queued={}",
                p.player.state(),
                snapshot.audio_output_read_frames,
                snapshot.audio_output_queued_frames
            );
            std::thread::sleep(Duration::from_millis(8));
        }
        p.close().unwrap();
    }
    assert!(counts[0].abs_diff(8640) <= 48, "{counts:?}");
    assert!(counts[1].abs_diff(4320) <= 48, "{counts:?}");
}

#[test]
#[ignore = "requires an active native audio output route"]
fn muted_audio_starts_without_a_video_frame() {
    let mut results = vec![];
    for (file, background) in [
        ("testdata/software/mp3-attached-pic.mp3", false),
        ("testdata/playback/playback-fixture.mkv", true),
    ] {
        let mut p = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        p.renderer = Box::<VideoSink>::default();
        p.set_muted(true);
        p.open(MediaRequest::new(
            crate::test_manifest_dir().join(file).to_string_lossy(),
        ))
        .unwrap();
        if !background {
            assert!(p.track_selection().video.is_none());
        }
        p.play().unwrap();
        let start = Instant::now();
        let mut before_read = Duration::ZERO;
        loop {
            if background {
                p.audio_only_tick().unwrap();
            } else {
                p.render_tick(0.0).unwrap();
            }
            let s = p.runtime_snapshot();
            if s.audio_output_read_frames == 0 {
                before_read = before_read.max(s.media_time);
            }
            if s.audio_output_read_frames >= 19_200 || start.elapsed() > Duration::from_secs(5) {
                eprintln!(
                    "without-video file={file} before_read={before_read:?} elapsed={:?} playing={} written={} queued={} read={} media={:?} pending={} failures={}",
                    start.elapsed(),
                    s.playing,
                    s.audio_output_written_frames,
                    s.audio_output_queued_frames,
                    s.audio_output_read_frames,
                    s.media_time,
                    p.audio_frames.len(),
                    s.stats.audio_failures
                );
                assert_eq!(s.stats.rendered_video_frames, 0);
                results.push(
                    s.playing
                        && before_read < Duration::from_millis(100)
                        && s.audio_output_read_frames >= 19_200
                        && s.media_time >= Duration::from_millis(270)
                        && s.media_time < Duration::from_millis(800)
                        && s.stats.audio_failures == 0,
                );
                break;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        if background {
            p.pause().unwrap();
            p.seek(Duration::from_secs(2)).unwrap();
            p.play().unwrap();
            let deadline = Instant::now() + Duration::from_secs(6);
            loop {
                p.audio_only_tick().unwrap();
                let s = p.runtime_snapshot();
                if s.playing
                    && s.media_time >= Duration::from_millis(2150)
                    && p.audio.snapshot().started
                {
                    assert_eq!(s.stats.rendered_video_frames, 0);
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "background seek stalled at {:?}",
                    s.media_time
                );
                std::thread::sleep(Duration::from_millis(8));
            }
            let before = p.media_time();
            p.resume_video_decode_now();
            let s = wait_for_playback(&mut p, |s| s.stats.rendered_video_frames > 0);
            assert!(s.media_time + Duration::from_millis(30) >= before);
            assert!(s.media_time < before + Duration::from_secs(2));
            assert!(s.playing && p.audio.snapshot().started);
            eprintln!(
                "background resume before={before:?} first_video={:?}",
                s.media_time
            );
        } else {
            let ended = wait_for_playback(&mut p, |s| !s.playing);
            assert!(p.player.is_stopped_at_end());
            assert_eq!(ended.audio_output_queued_frames, 0);
            assert_eq!(
                ended.audio_output_written_frames,
                ended.audio_output_read_frames
            );
            assert!(!p.audio.snapshot().started);
            p.play().unwrap();
            let replay = wait_for_playback(&mut p, |s| {
                s.generation > ended.generation
                    && s.playing
                    && s.media_time > Duration::from_millis(100)
            });
            assert!(replay.media_time < Duration::from_millis(600));
            assert!(p.audio.snapshot().started);
            eprintln!(
                "audio replay generation={} media={:?}",
                replay.generation, replay.media_time
            );
        }
        assert_eq!(p.stats().audio_failures, 0);
        p.close().unwrap();
    }
    assert_eq!(results, [true, true]);
}

#[test]
fn first_presentation_gate_does_not_leak_across_open() {
    use crate::audio::BufferedAudioOutput;
    use std::sync::atomic::Ordering;

    let mut p = PresenterRuntime::new(PresenterConfig::default()).unwrap();
    let sink = VideoSink::default();
    let hold = sink.hold.clone();
    p.renderer = Box::new(sink);
    p.audio
        .install(Box::new(BufferedAudioOutput::new(Default::default())));
    let file = crate::test_manifest_dir().join("testdata/playback/playback-fixture.mkv");
    p.open(MediaRequest::new(file.to_string_lossy())).unwrap();
    p.play().unwrap();
    wait_for_playback(&mut p, |s| s.stats.rendered_video_frames > 0);
    let shown = p.stats().rendered_video_frames;
    let uploaded = p.stats().decoded_video_frames;
    hold.store(true, Ordering::Relaxed);
    p.open(MediaRequest::new(file.to_string_lossy())).unwrap();
    p.play().unwrap();
    let before = wait_for_playback(&mut p, |s| {
        s.stats.decoded_video_frames > uploaded && s.audio_output_queued_frames >= 12_000
    });
    assert_eq!(before.stats.rendered_video_frames, shown);
    assert!(!p.audio.snapshot().started);
    hold.store(false, Ordering::Relaxed);
    p.render_tick(0.0).unwrap();
    assert_eq!(p.stats().rendered_video_frames, shown + 1);
    assert!(
        p.audio.snapshot().started,
        "release on the first successful draw"
    );
    p.close().unwrap();
}
