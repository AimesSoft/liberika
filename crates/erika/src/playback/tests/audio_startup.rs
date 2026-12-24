use super::*;

fn audio_only() -> VideoPlaybackEngine {
    let file = crate::test_manifest_dir().join("testdata/software/mp3-attached-pic.mp3");
    let engine = VideoPlaybackEngine::open(
        &MediaRequest::new(file.to_string_lossy()),
        PlaybackSessionConfig::default(),
    )
    .expect("open MP3 with a cover image");
    assert!(!engine.has_video_output());
    engine
}

#[test]
fn attached_picture_never_requires_a_first_video_frame_or_video_resume_seek() {
    let mut engine = audio_only();
    let start = Instant::now();
    engine.play_at(start);
    assert!(engine.clock.is_running());
    assert!(!engine.is_waiting_for_first_frame());
    engine.set_video_decode_suspended(true).unwrap();
    let _ = next_fixture_audio_at(&mut engine, start);
    engine.set_video_decode_suspended(false).unwrap();
    assert!(!engine.is_waiting_for_first_frame());
    engine.seek_at(Duration::from_millis(450), start).unwrap();
    assert_eq!(
        engine.media_time_at(start + Duration::from_millis(50)),
        Duration::from_millis(500)
    );
    engine.pause_at(start + Duration::from_millis(50));
    engine.seek_at(Duration::ZERO, start).unwrap();
    assert!(!engine.has_pending_paused_seek_frame());
    assert!(!engine.clock.is_running());
}

#[test]
fn audio_only_prefills_at_double_speed_with_a_parked_device_clock() {
    let mut engine = audio_only();
    let start = Instant::now();
    engine.set_playback_rate_at(2.0, start);
    engine.play_at(start);
    engine.update_audio_startup(true, start);
    assert!(!engine.clock.is_running());
    assert!(!engine.is_waiting_for_first_frame());
    let mut prefilled = Duration::ZERO;
    // A temporary None can also mean the demux thread has not supplied
    // another packet yet. Wait for the scheduler to retain a future frame.
    while engine.pending_audio.is_none() {
        assert!(start.elapsed() < FIXTURE_WAIT_TIMEOUT);
        if let Some(frame) = engine.tick_audio_at(start).unwrap() {
            prefilled += Duration::from_secs_f64(
                frame.frame.frames as f64 / f64::from(frame.frame.format.sample_rate) / 2.0,
            );
        } else {
            thread::yield_now();
        }
    }
    assert!(
        prefilled >= crate::audio::AUDIO_OUTPUT_QUEUE_HIGH_WATER,
        "{prefilled:?}"
    );
    assert!(prefilled < Duration::from_millis(500));
    let mut ring = clock_test_ring();
    clock_test_push(&mut ring, 0, 500);
    engine.sync_to_audio_clock_at(ring.clock_snapshot(), start);
    let late = start + Duration::from_secs(2);
    engine.update_audio_startup(true, late);
    assert_eq!(engine.media_time_at(late), Duration::ZERO);
    assert!(
        engine
            .sync_to_audio_clock_at(ring.clock_snapshot(), late)
            .is_none()
    );
    assert!(!engine.clock.is_running());
    clock_test_consume(&mut ring, 200);
    let read = late + Duration::from_millis(100);
    assert!(
        engine
            .sync_to_audio_clock_at(ring.clock_snapshot(), read)
            .is_some()
    );
    assert!(engine.clock.is_running());
    assert_eq!(engine.clock.source(), PlaybackClockSource::Audio);
    assert_eq!(
        engine.media_time_at(read + Duration::from_millis(100)),
        Duration::from_millis(400)
    );
    clock_test_consume(&mut ring, 70);
    let next = engine
        .sync_to_audio_clock_at(ring.clock_snapshot(), read + Duration::from_millis(20))
        .unwrap();
    assert!(!next.snapped);
    assert_eq!(
        next.applied,
        engine.timing_config().audio_sync.max_correction_per_frame
    );
}

#[test]
fn missing_audio_clock_cannot_park_playback_forever_or_rearm_on_every_tick() {
    let mut engine = audio_only();
    let start = Instant::now();
    engine.play_at(start);
    engine.update_audio_startup(true, start);
    let late = start + Duration::from_secs(4);
    engine.update_audio_startup(true, late);
    assert!(engine.clock.is_running());
    engine.update_audio_startup(true, late + Duration::from_millis(50));
    assert_eq!(
        engine.media_time_at(late + Duration::from_millis(50)),
        Duration::from_millis(50)
    );
    engine.seek_at(Duration::ZERO, late).unwrap();
    engine.update_audio_startup(true, late);
    assert!(!engine.clock.is_running());
    engine.update_audio_startup(false, late);
    assert!(engine.clock.is_running());
}

#[test]
fn suspended_video_parks_for_the_device_only_while_playing() {
    let mut engine = playback_fixture_engine();
    let now = Instant::now();
    engine.play_at(now);
    engine.set_video_decode_suspended(true).unwrap();
    assert!(!engine.is_waiting_for_first_frame());
    assert!(engine.clock.is_running());
    let start = Instant::now();
    engine.update_audio_startup(true, start);
    assert!(!engine.clock.is_running());
    engine.pause_at(start);
    engine.update_audio_startup(true, start);
    engine.seek_at(Duration::from_secs(2), start).unwrap();
    assert!(!engine.has_pending_paused_seek_frame());
    let resume = start + Duration::from_secs(8);
    engine.play_at(resume);
    engine.update_audio_startup(true, resume);
    assert!(!engine.is_waiting_for_first_frame());
    assert!(!engine.clock.is_running());
    assert_eq!(
        engine.media_time_at(resume + Duration::from_secs(1)),
        Duration::from_secs(2)
    );
}
