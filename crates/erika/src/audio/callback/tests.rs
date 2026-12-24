use std::{cell::RefCell, mem::MaybeUninit, thread};

use super::*;
use crate::audio::device_buffer;

#[derive(Default)]
struct Script {
    events: Vec<&'static str>,
    position: Option<(i64, i64)>,
    fail_open: bool,
    fail_start: bool,
    disconnect_on_start: bool,
    disconnect_on_close: bool,
}

thread_local! {
    // The control thread is local to each test. The callback can run on a
    // separate thread, using only its ring and atomics.
    static SCRIPT: RefCell<Script> = RefCell::default();
}

struct Stream(Arc<CallbackState>);

impl DeviceStream for Stream {
    type Error = AudioError;
    const NOT_CONFIGURED: AudioError = AudioError::FormatNotConfigured;
    const LOCK_POISONED: AudioError = AudioError::Backend(String::new());
    const RECOVERY_EVENT: &'static str = "test_callback_recovery";

    fn invalid_format(_: PcmFormat) -> AudioError {
        AudioError::InvalidChannelCount
    }
    fn invalid_capacity(_: usize, _: usize) -> AudioError {
        AudioError::Backend("capacity".into())
    }
    fn error_code(_: &AudioError) -> Option<i32> {
        Some(7)
    }
    fn is_disconnected(_: &AudioError) -> bool {
        true
    }
    fn result_text(code: i32) -> String {
        code.to_string()
    }

    fn open(_: PcmFormat, callback: Arc<CallbackState>) -> Result<Self, AudioError> {
        SCRIPT.with_borrow_mut(|script| {
            script.events.push("open");
            if script.fail_open {
                return Err(AudioError::Backend("open".into()));
            }
            Ok(Self(callback))
        })
    }

    fn request_start(&self) -> Result<(), AudioError> {
        SCRIPT.with_borrow_mut(|script| {
            script.events.push("start");
            if script.disconnect_on_start {
                self.0.disconnected(23);
            }
            if script.fail_start {
                return Err(AudioError::Backend("start".into()));
            }
            Ok(())
        })
    }

    fn request_pause(&self) -> Result<(), AudioError> {
        SCRIPT.with_borrow_mut(|s| s.events.push("pause"));
        Ok(())
    }

    fn output_position(&self) -> Option<(i64, i64)> {
        SCRIPT.with_borrow(|s| s.position)
    }

    fn request_stop(&self) -> Result<(), AudioError> {
        SCRIPT.with_borrow_mut(|s| s.events.push("stop"));
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        SCRIPT.with_borrow_mut(|script| {
            script.events.push("close");
            if script.disconnect_on_close {
                self.0.disconnected(42);
            }
        });
    }
}

type Output = CallbackOutput<Stream>;

fn format() -> PcmFormat {
    PcmFormat::f32_interleaved(48_000, 2)
}

fn frame(pts: u64, frames: usize) -> PcmAudioFrame {
    PcmAudioFrame {
        format: format(),
        frames,
        pts: Some(Duration::from_secs(pts)),
        samples: vec![0.0; frames * 2],
    }
}

fn output(capacity_frames: usize) -> Output {
    SCRIPT.with_borrow_mut(|s| *s = Script::default());
    CallbackOutput::new(AudioRingBufferConfig {
        capacity_frames,
        drop_oldest_on_overflow: true,
    })
}

fn callback(output: &Output) -> Arc<CallbackState> {
    Arc::clone(&output.lock().unwrap().stream.as_ref().unwrap().0)
}

#[test]
fn device_buffer_is_initialized_and_a_failed_configuration_leaves_the_queue_intact() {
    let mut buffer = [MaybeUninit::<f32>::uninit(); 8];
    // SAFETY: this stack allocation is exclusively owned, aligned, and has 8 slots.
    let silence = unsafe { device_buffer(buffer.as_mut_ptr().cast(), buffer.len()) };
    assert_eq!(silence, [0.0; 8]);
    assert!(output(0).configure(format()).is_err());
    let out = output(4);
    assert!(out.start().is_err());
    assert_eq!(out.state(), AudioOutputState::Stopped);
    out.configure(format()).unwrap();
    out.push(frame(2, 3)).unwrap();
    let wrong = PcmFormat::f32_interleaved(0, 2);
    assert!(out.configure(wrong).is_err());
    let bad = PcmAudioFrame {
        format: wrong,
        ..frame(1, 2)
    };
    assert!(matches!(
        out.push(bad),
        Err(AudioError::FormatChanged { .. })
    ));
    assert_eq!(out.clock_snapshot().unwrap().queued_frames, 3);
    assert_eq!(
        out.runtime_stats().recovery_state,
        AudioRecoveryState::Stable
    );
}

#[test]
fn stop_while_paused_discards_old_pcm_and_reconfiguration_seeds_volume() {
    let out = output(16);
    out.configure(format()).unwrap();
    out.start().unwrap();
    out.push(frame(4, 10)).unwrap();
    let old = callback(&out);
    out.pause().unwrap();
    out.set_volume(0.25);
    out.stop().unwrap();
    assert_eq!(old.ring.stats().queued_frames, 0);
    assert_eq!(out.clock_snapshot().unwrap(), AudioClockSnapshot::default());
    assert_eq!(out.volume(), 0.25);
    out.configure(format()).unwrap();
    let new = callback(&out);
    assert!(!Arc::ptr_eq(&new, &old));
    assert_eq!(new.ring.channels(), 2);
    out.push(PcmAudioFrame {
        samples: vec![1.0, -1.0],
        ..frame(7, 1)
    })
    .unwrap();
    let mut samples = [9.0; 4];
    assert_eq!(new.ring.read_interleaved(&mut samples), 1);
    assert_eq!(samples, [0.25, -0.25, 0.0, 0.0]);
    SCRIPT.with_borrow(|s| assert_eq!(s.events, ["open", "start", "pause", "close", "open"]));
}

#[test]
fn close_callback_cannot_undo_a_new_recovery_but_a_fresh_disconnect_can() {
    let out = output(48_000);
    out.configure(format()).unwrap();
    out.start().unwrap();
    out.push(frame(42, 24_000)).unwrap();
    assert!(!out.can_accept_audio_frame());
    let initial = callback(&out);
    initial.disconnected(13);
    SCRIPT.with_borrow_mut(|s| {
        s.disconnect_on_close = true;
        s.disconnect_on_start = true;
    });
    assert_eq!(out.stats().unwrap().queued_frames, 24_000);
    let status = out.runtime_stats();
    assert_eq!(status.recovery_state, AudioRecoveryState::Disconnected);
    assert_eq!(status.last_error_code, 23);
    assert_eq!(status.recovery_count, 0);
    SCRIPT.with_borrow_mut(|s| s.disconnect_on_start = false);
    assert_eq!(
        out.clock_snapshot().unwrap().media_time,
        Some(Duration::from_secs(42))
    );
    let status = out.runtime_stats();
    assert_eq!(status.recovery_state, AudioRecoveryState::Stable);
    assert_eq!(status.recovery_attempts, 2);
    assert_eq!(status.recovery_count, 1);
    assert!(Arc::ptr_eq(&initial, &callback(&out)));
    out.stop().unwrap();
    assert_eq!(out.runtime_stats().last_error_code, 0);
    SCRIPT.with_borrow(|s| {
        assert_eq!(
            s.events,
            [
                "open", "start", "close", "open", "start", "close", "open", "start", "stop",
                "close"
            ]
        )
    });
}

#[test]
fn failed_reopen_and_start_retry_off_the_callback_without_consuming_pcm() {
    let out = output(8);
    out.configure(format()).unwrap();
    out.start().unwrap();
    out.push(frame(1, 8)).unwrap();
    let initial = callback(&out);
    initial.disconnected(9);
    SCRIPT.with_borrow_mut(|s| s.fail_open = true);
    assert!(out.stats().is_err());
    assert_eq!(
        out.runtime_stats().recovery_state,
        AudioRecoveryState::Failed
    );
    // Use a future deadline here so scheduler stalls cannot change the test.
    out.lock().unwrap().next_recovery_at = Some(Instant::now() + Duration::from_secs(60));
    assert_eq!(out.stats().unwrap().queued_frames, 8);
    assert_eq!(out.runtime_stats().recovery_attempts, 1);
    SCRIPT.with_borrow_mut(|s| {
        s.fail_open = false;
        s.fail_start = true;
        s.disconnect_on_close = true;
    });
    out.lock().unwrap().next_recovery_at = None;
    assert!(out.clock_snapshot().is_err());
    let status = out.runtime_stats();
    assert_eq!(status.recovery_state, AudioRecoveryState::Failed);
    assert_eq!(status.recovery_failures, 2);
    assert_eq!(status.last_error_code, 7);
    SCRIPT.with_borrow_mut(|s| s.fail_start = false);
    out.lock().unwrap().next_recovery_at = None;
    assert_eq!(out.clock_snapshot().unwrap().queued_frames, 8);
    assert_eq!(out.runtime_stats().recovery_count, 1);
    let mut samples = [1.0; 16];
    assert_eq!(initial.ring.read_interleaved(&mut samples), 8);
    assert_eq!(samples, [0.0; 16]);
}

#[test]
fn queue_pts_cover_input_truncation_partial_reads_and_rate_changes() {
    let out = output(480);
    out.configure(format()).unwrap();
    out.push(frame(1, 240)).unwrap();
    let pushed = out.push(frame(2, 960)).unwrap();
    assert_eq!(
        pushed,
        AudioPushResult {
            accepted_frames: 480,
            dropped_frames: 720
        }
    );
    let clock = out.clock_snapshot().unwrap();
    assert_eq!(clock.media_time, Some(Duration::from_millis(2010)));
    assert_eq!(clock.queued_duration, Some(Duration::from_millis(10)));
    assert_eq!(out.stats().unwrap().dropped_frames, 720);
    out.set_playback_rate(2.0);
    let cb = callback(&out);
    cb.ring.read_interleaved(&mut [0.0; 480]);
    assert_eq!(
        out.clock_snapshot().unwrap().media_time,
        Some(Duration::from_millis(2015))
    );
    cb.ring.read_interleaved(&mut [0.0; 480]);
    assert_eq!(
        out.clock_snapshot().unwrap().media_time,
        Some(Duration::from_millis(2020))
    );
    let result = out.push(frame(7, 9600)).unwrap();
    assert_eq!(result.accepted_frames, 480);
    let first = out.clock_snapshot().unwrap().media_time.unwrap();
    cb.ring.read_interleaved(&mut [0.0; 480]);
    let second = out.clock_snapshot().unwrap().media_time.unwrap();
    assert_eq!(second - first, Duration::from_millis(10));
}

#[test]
fn discontinuous_pts_and_queued_count_share_one_cursor_during_callbacks() {
    const COUNT: usize = 4096;
    let out = output(COUNT);
    out.configure(format()).unwrap();
    for i in 1..=COUNT {
        out.push(frame(i as u64, 1)).unwrap();
    }
    let cb = callback(&out);
    thread::scope(|scope| {
        let reader = scope.spawn(|| {
            for _ in 0..COUNT {
                assert_eq!(cb.ring.read_interleaved(&mut [0.0; 2]), 1);
                thread::yield_now();
            }
        });
        while !reader.is_finished() {
            let snapshot = out.clock_snapshot().unwrap();
            if snapshot.queued_frames > 0 {
                let expected = (COUNT - snapshot.queued_frames + 1) as u64;
                assert_eq!(snapshot.media_time, Some(Duration::from_secs(expected)));
            }
        }
    });
    let clock = out.clock_snapshot().unwrap();
    assert_eq!(clock.queued_frames, 0);
    assert_eq!(
        clock.media_time,
        Some(Duration::from_secs(COUNT as u64) + Duration::from_secs_f64(1.0 / 48_000.0))
    );
}

#[test]
fn natural_end_drains_the_tempo_processor_once_and_stop_discards_the_tail() {
    for rate in [0.5, 1.25, 2.0, 4.0] {
        let out = output(24_000);
        out.configure(format()).unwrap();
        out.set_playback_rate(rate);
        out.push(frame(1, 8_640)).unwrap();
        let expected = (8640.0 / rate).round() as usize;
        assert!(out.stats().unwrap().queued_frames < expected);
        out.finish_input().unwrap();
        out.finish_input().unwrap();
        let snapshot = out.clock_snapshot().unwrap();
        assert_eq!(snapshot.queued_frames, expected, "rate={rate}");
        assert_eq!(snapshot.media_time, Some(Duration::from_secs(1)));
        let cb = callback(&out);
        assert_eq!(
            cb.ring.read_interleaved(&mut vec![1.0; 2 * expected]),
            expected
        );
        assert_eq!(
            out.clock_snapshot().unwrap().media_time,
            Some(Duration::from_millis(1180))
        );
        out.push(frame(2, 80)).unwrap();
        out.stop().unwrap();
        out.configure(format()).unwrap();
        out.finish_input().unwrap();
        assert_eq!(out.stats().unwrap().queued_frames, 0);
    }
}

#[test]
fn device_latency_ignores_failed_or_discontinuous_platform_positions() {
    let output = output(480);
    assert!(output.queued_output_duration().is_zero());
    output.configure(format()).unwrap();
    output.start().unwrap();
    for (position, ms) in [
        (None, 0),
        (Some((960, 480)), 10),
        (Some((i64::MAX, i64::MAX - 1440)), 30),
        (Some((480, 960)), 0),
        (Some((0, -1)), 0),
        (Some((i64::MAX, i64::MIN)), 0),
        (Some((i64::MAX, 1)), 0),
    ] {
        SCRIPT.with_borrow_mut(|s| s.position = position);
        assert_eq!(output.queued_output_duration(), Duration::from_millis(ms));
    }
}
