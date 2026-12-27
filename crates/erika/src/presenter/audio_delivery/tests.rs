use super::*;
use crate::{
    audio::{self, AudioOutputBackend, AudioPushResult, BufferedAudioOutput},
    core::{PlayerConfig, PlayerState},
    ffmpeg::{PcmAudioFrame, PcmFormat},
};
use crossbeam_channel::{Sender, bounded, unbounded};
use std::thread::{self, ThreadId};

const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq)]
enum Event {
    Open(ThreadId),
    Configure,
    Push(Duration),
    Start,
    Drop(ThreadId),
}

/// The only thread allowed to touch the probe is the one that built it.
/// Configure can be held at a barrier while the display reads counters.
struct Probe {
    output: BufferedAudioOutput,
    notify: Sender<Event>,
    resume: Receiver<()>,
    owner: ThreadId,
}

impl Drop for Probe {
    fn drop(&mut self) {
        let _ = self.notify.send(Event::Drop(thread::current().id()));
    }
}

impl AudioOutputBackend for Probe {
    fn configure(&mut self, format: PcmFormat) -> audio::Result<()> {
        assert_eq!(thread::current().id(), self.owner);
        self.notify.send(Event::Configure).unwrap();
        self.resume.recv_timeout(TIMEOUT).unwrap();
        self.output.configure(format)
    }
    fn start(&mut self) -> audio::Result<()> {
        self.notify.send(Event::Start).unwrap();
        self.output.start()
    }
    fn pause(&mut self) -> audio::Result<()> {
        self.output.pause()
    }
    fn stop(&mut self) -> audio::Result<()> {
        self.output.stop()
    }
    fn set_volume(&mut self, volume: f32) {
        self.output.set_volume(volume);
    }
    fn volume(&self) -> f32 {
        self.output.volume()
    }
    fn can_accept_audio_frame(&self) -> bool {
        self.output.stats().queued_frames == 0
    }
    fn push(&mut self, frame: PcmAudioFrame) -> audio::Result<AudioPushResult> {
        assert_eq!(thread::current().id(), self.owner);
        self.notify.send(Event::Push(frame.pts.unwrap())).unwrap();
        self.output.push(frame)
    }
    fn state(&self) -> AudioOutputState {
        self.output.state()
    }
    fn stats(&self) -> AudioRingBufferStats {
        self.output.stats()
    }
    fn clock_snapshot(&self) -> Option<AudioClockSnapshot> {
        Some(self.output.clock_snapshot())
    }
}

fn frame(generation: u64, millis: u64) -> PlayerAudioFrame {
    PlayerAudioFrame {
        frame: PcmAudioFrame {
            format: PcmFormat::f32_interleaved(48_000, 2),
            pts: Some(Duration::from_millis(millis)),
            frames: 480,
            samples: vec![0.; 960],
        },
        generation,
    }
}

fn set_state(player: &Player, generation: u64, state: PlayerState) {
    let mut snapshot = player.playback_snapshot();
    snapshot.generation = generation;
    snapshot.state = state;
    player.set_playback_snapshot_for_test(snapshot);
}

#[test]
fn idle_and_paused_outputs_leave_the_pcm_channel_alone() {
    let player = Player::new(PlayerConfig::default());
    let mut delivery = AudioDelivery::new(PresenterAudioConfig::default());
    let (tx, rx) = bounded(1);
    set_state(&player, 1, PlayerState::Playing);
    delivery.pump(&player, &rx, true, None);
    assert!(matches!(delivery.driver, Driver::Idle));
    set_state(&player, 1, PlayerState::Paused);
    tx.send(frame(1, 0)).unwrap();
    delivery.pump(&player, &rx, true, None);
    assert!(matches!(delivery.driver, Driver::Idle));
    delivery.install(Box::new(BufferedAudioOutput::new(Default::default())));
    delivery.pump(&player, &rx, true, None);
    assert_eq!(rx.len(), 1);
    assert_eq!(delivery.snapshot().pushed, 0);
}

#[test]
fn single_owner_stays_responsive_and_control_acks_protect_the_next_generation() {
    let player = Player::new(PlayerConfig::default());
    set_state(&player, 7, PlayerState::Playing);
    let (tx, rx) = bounded(8);
    let (notify, events) = unbounded();
    let (permit, resume) = bounded(1);
    let next = || events.recv_timeout(TIMEOUT).unwrap();
    let mut config = PresenterAudioConfig::default();
    config.ring_buffer.capacity_frames = 480;
    let mut delivery = AudioDelivery::new(config);
    let gate = Gate {
        generation: 7,
        sequence: 0,
        video_ready: true,
    };
    tx.send(frame(6, 0)).unwrap();
    tx.send(frame(7, 10)).unwrap();
    tx.send(frame(7, 20)).unwrap();
    delivery.driver = Driver::Worker(
        Worker::spawn(&player, &rx, gate, delivery.settings, move || {
            let owner = thread::current().id();
            notify.send(Event::Open(owner)).unwrap();
            Box::new(Probe {
                owner,
                output: BufferedAudioOutput::new(config.ring_buffer),
                notify,
                resume,
            })
        })
        .unwrap(),
    );
    let Event::Open(owner) = next() else {
        panic!("device did not open")
    };
    assert_ne!(owner, thread::current().id());
    assert_eq!(next(), Event::Configure);
    // These calls would deadlock against a mutex held during device setup.
    for _ in 0..32 {
        delivery.pump(&player, &rx, true, None);
        assert!(!delivery.snapshot().configured);
    }
    permit.send(()).unwrap();
    assert_eq!(next(), Event::Push(Duration::from_millis(10)));
    assert_eq!(next(), Event::Start);
    delivery.pause(&player);
    let paused = delivery.snapshot();
    assert!(!paused.started);
    assert_eq!(paused.state, AudioOutputState::Paused);
    assert_eq!(paused.ring.queued_frames, 480);
    assert_eq!(rx.len(), 1);
    delivery.reset(&player);
    assert!(!delivery.snapshot().configured);
    assert_eq!(delivery.snapshot().ring.queued_frames, 0);
    set_state(&player, 8, PlayerState::Playing);
    tx.send(frame(8, 1000)).unwrap();
    delivery.set_volume(&player, 0.5);
    assert_eq!(rx.len(), 2);
    delivery.pump(&player, &rx, true, None);
    assert_eq!(next(), Event::Configure);
    permit.send(()).unwrap();
    assert_eq!(next(), Event::Push(Duration::from_secs(1)));
    assert_eq!(next(), Event::Start);
    delivery.park(&player);
    assert!(rx.is_empty());
    assert_eq!(delivery.snapshot().pushed, 2);
    drop(delivery);
    assert_eq!(next(), Event::Drop(owner));
}
