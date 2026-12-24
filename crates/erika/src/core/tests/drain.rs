use super::*;
use crate::core::audio_drain::wait_for_output;

fn playing() -> Player {
    let player = Player::new(PlayerConfig::default());
    let mut inner = player.inner.lock().unwrap();
    inner.playback_generation = 1;
    inner.state = PlayerState::Playing;
    drop(inner);
    player
}

#[test]
fn only_a_successful_handoff_to_the_presenter_requires_a_drain() {
    let player = playing();
    let now = Instant::now();
    let direct = player.subscribe_audio_frames();
    assert!(emit_audio_frame_from_worker(
        &player.inner,
        test_audio_frame(1)
    ));
    assert!(!wait_for_output(&player.inner, 1, now));
    let _ = direct.recv().unwrap();
    let presenter = player.subscribe_presenter_audio_frames();
    assert!(!wait_for_output(&player.inner, 1, now));
    assert!(emit_audio_frame_from_worker(
        &player.inner,
        test_audio_frame(1)
    ));
    assert!(wait_for_output(&player.inner, 1, now));
    assert!(player.audio_delivery_status().finishing);
    assert!(!wait_for_output(&player.inner, 2, now));

    let _other = player.subscribe_audio_frames();
    assert!(!wait_for_output(&player.inner, 1, now));
    drop(presenter);
    drop(player.subscribe_presenter_audio_frames());
    assert!(!emit_audio_frame_from_worker(
        &player.inner,
        test_audio_frame(1)
    ));
    assert!(!wait_for_output(&player.inner, 1, now));
}

#[test]
fn progress_extends_the_deadline_but_repeated_reports_do_not() {
    let player = playing();
    let _frames = player.subscribe_presenter_audio_frames();
    let now = Instant::now();
    let timeout = AUDIO_OUTPUT_BACKPRESSURE_TIMEOUT;
    assert!(emit_audio_frame_from_worker(
        &player.inner,
        test_audio_frame(1)
    ));
    assert!(wait_for_output(&player.inner, 1, now));
    let status = player.audio_delivery_status();
    player.report_audio_drain(status, 128, false, now + timeout / 2);
    assert!(wait_for_output(&player.inner, 1, now + timeout));
    player.report_audio_drain(status, 128, false, now + timeout);
    assert!(!wait_for_output(
        &player.inner,
        1,
        now + timeout + timeout / 2
    ));
    assert!(!player.audio_delivery_status().finishing);
    assert!(!wait_for_output(&player.inner, 1, now + timeout * 2));
}

#[test]
fn stale_drain_ack_cannot_complete_a_resume_or_a_seek() {
    let player = playing();
    let _frames = player.subscribe_presenter_audio_frames();
    let now = Instant::now();
    assert!(emit_audio_frame_from_worker(
        &player.inner,
        test_audio_frame(1)
    ));
    assert!(wait_for_output(&player.inner, 1, now));
    let initial = player.audio_delivery_status();

    {
        let mut inner = player.inner.lock().unwrap();
        inner.playback_command_sequence += 1;
        inner.state = PlayerState::Paused;
    }
    assert!(!player.audio_delivery_status().finishing);
    let later = now + AUDIO_OUTPUT_BACKPRESSURE_TIMEOUT * 2;
    assert!(wait_for_output(&player.inner, 1, later));
    {
        let mut inner = player.inner.lock().unwrap();
        inner.playback_command_sequence += 1;
        inner.state = PlayerState::Playing;
    }
    assert!(wait_for_output(&player.inner, 1, later));
    let resumed = player.audio_delivery_status();
    player.report_audio_drain(initial, 0, true, later);
    assert!(wait_for_output(&player.inner, 1, later));

    player.inner.lock().unwrap().playback_generation = 2;
    assert!(emit_audio_frame_from_worker(
        &player.inner,
        test_audio_frame(2)
    ));
    assert!(wait_for_output(&player.inner, 2, later));
    player.report_audio_drain(resumed, 0, true, later);
    assert!(wait_for_output(&player.inner, 2, later));
    player.report_audio_drain(player.audio_delivery_status(), 0, true, later);
    assert!(!wait_for_output(&player.inner, 2, later));
}
