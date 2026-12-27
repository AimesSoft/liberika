//! Exercise the real PulseAudio protocol against a disposable null sink.
//! Run via scripts/check_linux.sh so the server has its own runtime directory.

#![cfg(all(target_os = "linux", not(target_env = "ohos")))]

use erika::{
    audio::{AudioOutputBackend, AudioOutputState, AudioRecoveryState, AudioRingBufferConfig},
    ffmpeg::{PcmAudioFrame, PcmFormat},
    linux::PulseAudioOutput,
};
use std::{
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

struct Server(Child);

impl Server {
    fn start() -> Self {
        let root = std::env::var("ERIKA_TEST_PULSE_DIR").expect("run via scripts/check_linux.sh");
        assert_eq!(
            std::env::var("PULSE_SERVER").unwrap(),
            format!("unix:{root}/pulse/native")
        );
        assert_eq!(
            std::env::var("PULSE_RUNTIME_PATH").unwrap(),
            format!("{root}/pulse")
        );
        let mut server = Self(
            Command::new("pulseaudio")
                .args([
                    "--daemonize=no",
                    "--exit-idle-time=-1",
                    "--use-pid-file=no",
                    "-n",
                    "-L",
                    "module-native-protocol-unix",
                    "-L",
                    "module-null-sink sink_name=erika_restart",
                ])
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        wait("private server start", || {
            assert!(server.0.try_wait().unwrap().is_none());
            Command::new("pactl")
                .arg("info")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        });
        server
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // Only touch the child we spawned. Never send control requests to an
        // existing desktop server, even if the environment is misconfigured.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(6);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        sleep(Duration::from_millis(10));
    }
}

fn silence(format: PcmFormat, frames: usize) -> PcmAudioFrame {
    PcmAudioFrame {
        format,
        pts: Some(Duration::from_secs(3)),
        frames,
        samples: vec![0.0; frames * format.channels as usize],
    }
}

#[test]
#[ignore = "starts and restarts an isolated PulseAudio null sink"]
fn pulse_recovers_playing_and_paused_queues() {
    let server = Server::start();
    let format = PcmFormat::f32_interleaved(48_000, 2);
    let mut output = PulseAudioOutput::new(AudioRingBufferConfig::default());
    output.configure(format).unwrap();
    output.set_volume(0.25);
    output.push(silence(format, 144_000)).unwrap();
    output.start().unwrap();
    wait("initial consumption", || output.stats().read_frames > 0);
    drop(server);
    wait("device loss", || {
        output.runtime_stats().recovery_state != AudioRecoveryState::Stable
    });
    let stopped = output.stats();
    assert!(!output.can_accept_audio_frame());
    wait("first retry while offline", || {
        output.runtime_stats().recovery_attempts > 0
    });
    assert_eq!(output.stats().read_frames, stopped.read_frames);
    let server = Server::start();
    // No push or transport operation drives the retry. A full queue must not
    // make recovery depend on a producer that is waiting for space.
    wait("resumed playback", || {
        output.stats().read_frames > stopped.read_frames
    });
    let stats = output.runtime_stats();
    assert_eq!(stats.recovery_state, AudioRecoveryState::Stable);
    assert_eq!(stats.recovery_count, 1);
    assert_eq!(stats.recovery_failures, 0);
    assert_eq!(output.stats().dropped_frames, 0);
    assert_eq!(output.volume(), 0.25);
    assert_eq!(output.state(), AudioOutputState::Playing);

    output.pause().unwrap();
    let paused = output.stats().read_frames;
    drop(server);
    wait("second loss", || {
        output.runtime_stats().recovery_state != AudioRecoveryState::Stable
    });
    let server = Server::start();
    wait("reconnected while paused", || {
        output.runtime_stats().recovery_count == 2
    });
    sleep(Duration::from_millis(100));
    assert_eq!(output.stats().read_frames, paused);
    assert_eq!(output.state(), AudioOutputState::Paused);
    output.start().unwrap();
    wait("manual resume", || output.stats().read_frames > paused);
    drop(server);
    wait("third loss", || {
        output.runtime_stats().recovery_state != AudioRecoveryState::Stable
    });
    output.stop().unwrap();
    assert_eq!(output.stats().queued_frames, 0);
    let _server = Server::start();
    wait("reconnected while stopped", || {
        output.runtime_stats().recovery_count == 3
    });
    assert_eq!(output.state(), AudioOutputState::Stopped);
    output.push(silence(format, 24_000)).unwrap();
    sleep(Duration::from_millis(100));
    assert_eq!(output.stats().queued_frames, 24_000);
    output.start().unwrap();
    wait("start after stop", || output.stats().queued_frames < 24_000);
}

#[test]
#[ignore = "requires a private PulseAudio runtime"]
fn pulse_retries_are_bounded_and_explicit_configuration_recovers() {
    let server = Server::start();
    let mut output = PulseAudioOutput::new(AudioRingBufferConfig::default());
    let format = PcmFormat::f32_interleaved(48_000, 2);
    output.configure(format).unwrap();
    output.push(silence(format, 96_000)).unwrap();
    drop(server);
    let deadline = Instant::now() + Duration::from_secs(12);
    while output.runtime_stats().recovery_state != AudioRecoveryState::Failed {
        assert!(Instant::now() < deadline, "retry policy did not terminate");
        sleep(Duration::from_millis(20));
    }
    let stats = output.runtime_stats();
    assert_eq!(stats.recovery_attempts, 5);
    assert_eq!(stats.recovery_failures, 1);
    assert_eq!(stats.recovery_count, 0);
    assert_ne!(stats.last_error_code, 0);
    assert!(
        output.can_accept_audio_frame(),
        "terminal error cannot hide behind a full queue"
    );
    assert!(output.push(silence(format, 1)).is_err());
    assert!(output.start().is_err());

    let _server = Server::start();
    output.configure(format).unwrap();
    assert_eq!(
        output.runtime_stats().recovery_state,
        AudioRecoveryState::Stable
    );
    assert_eq!(output.stats().queued_frames, 0);
    output.push(silence(format, 24_000)).unwrap();
    output.start().unwrap();
    wait("new stream", || output.stats().queued_frames < 24_000);
}

#[test]
#[ignore = "requires a private PulseAudio runtime"]
fn pulse_reconfiguration_cancels_a_retry_and_disposes_old_callbacks() {
    let server = Server::start();
    let mut output = PulseAudioOutput::new(AudioRingBufferConfig::default());
    let format = PcmFormat::f32_interleaved(48_000, 2);
    output.configure(format).unwrap();
    output.push(silence(format, 24_000)).unwrap();
    output.start().unwrap();
    drop(server);
    wait("device loss", || {
        output.runtime_stats().recovery_state != AudioRecoveryState::Stable
    });
    output.pause().unwrap();
    output.stop().unwrap();
    output.push(silence(format, 12_000)).unwrap();
    output.start().unwrap();
    let server = Server::start();
    let mono = PcmFormat::f32_interleaved(44_100, 1);
    output.configure(mono).unwrap();
    output.push(silence(mono, 22_050)).unwrap();
    let configured = output.runtime_stats();
    sleep(Duration::from_millis(500));
    assert_eq!(output.stats().queued_frames, 22_050);
    assert_eq!(output.runtime_stats(), configured);
    assert_eq!(output.state(), AudioOutputState::Stopped);
    output.start().unwrap();
    wait("new mono stream", || output.stats().queued_frames < 22_050);
    drop(server);
    wait("second device loss", || {
        output.runtime_stats().recovery_state != AudioRecoveryState::Stable
    });
    let start = Instant::now();
    drop(output);
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
#[ignore = "requires a private PulseAudio runtime"]
fn pulse_initial_open_times_out_and_a_reconnecting_handshake_can_be_cancelled() {
    use std::os::unix::net::UnixListener;

    let server = Server::start();
    let mut output = PulseAudioOutput::new(AudioRingBufferConfig::default());
    let format = PcmFormat::f32_interleaved(48_000, 2);
    output.configure(format).unwrap();
    drop(server);
    // Replace only the socket created by this test's own process. Accept
    // connections without speaking the protocol to simulate a hung daemon.
    let path = std::path::PathBuf::from(std::env::var_os("ERIKA_TEST_PULSE_DIR").unwrap())
        .join("pulse/native");
    if path.exists() {
        std::fs::remove_file(&path).unwrap();
    }
    let listener = UnixListener::bind(&path).unwrap();
    wait("in-progress reconnect", || {
        output.runtime_stats().recovery_state == AudioRecoveryState::Recovering
    });
    let now = Instant::now();
    drop(output);
    assert!(now.elapsed() < Duration::from_secs(1));

    let mut output = PulseAudioOutput::new(AudioRingBufferConfig::default());
    let now = Instant::now();
    assert!(output.configure(format).is_err());
    assert!(now.elapsed() < Duration::from_secs(8));
    assert_eq!(output.runtime_stats().recovery_attempts, 0);
    assert!(output.start().is_err());
    assert!(output.push(silence(format, 1)).is_err());
    drop(listener);
    std::fs::remove_file(path).unwrap();
}
