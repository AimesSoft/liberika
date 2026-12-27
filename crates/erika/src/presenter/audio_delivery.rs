//! Presenter-side audio control. Frame delivery runs independently of
//! rendering once the first decoded PCM block becomes available.

use std::time::Duration;

use crossbeam_channel::Receiver;

use super::{PresenterAudioConfig, PresenterStats, build_audio_output};
use crate::{
    audio::{AudioClockSnapshot, AudioOutputRuntimeStats, AudioOutputState, AudioRingBufferStats},
    core::{Player, PlayerAudioFrame},
    trace,
};

mod pump;
#[cfg(test)]
mod tests;
mod worker;
use pump::Pump;
use worker::Worker;

#[derive(Debug, Clone, Copy)]
pub(super) struct Snapshot {
    pub configured: bool,
    pub started: bool,
    pub state: AudioOutputState,
    pub runtime: AudioOutputRuntimeStats,
    pub ring: AudioRingBufferStats,
    pub clock: Option<AudioClockSnapshot>,
    pub pushed: u64,
    pub failures: u64,
    pub rate_committed: bool,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            configured: false,
            started: false,
            state: AudioOutputState::Stopped,
            runtime: Default::default(),
            ring: Default::default(),
            clock: None,
            pushed: 0,
            failures: 0,
            rate_committed: false,
        }
    }
}

impl Snapshot {
    pub fn combine(self, mut stats: PresenterStats) -> PresenterStats {
        stats.pushed_audio_frames += self.pushed;
        stats.audio_failures += self.failures;
        stats
    }
}

#[derive(Clone, Copy)]
struct Settings {
    capacity_frames: usize,
    volume: f32,
    rate: f64,
    transition: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Gate {
    generation: u64,
    sequence: u64,
    video_ready: bool,
}

#[derive(Clone, Copy)]
enum Command {
    Park,
    Pause,
    Reset,
    Volume(f32),
    Rate { rate: f64, transition: bool },
    TakeRate,
}
impl Command {
    fn parks(self) -> bool {
        matches!(self, Self::Park | Self::Pause | Self::Reset)
    }
}

enum Driver {
    Idle,
    Worker(Worker),
    // A thread creation failure must not disable audio playback.
    Local(Box<Pump>),
}

pub(super) struct AudioDelivery {
    config: PresenterAudioConfig,
    driver: Driver,
    settings: Settings,
}

impl AudioDelivery {
    pub fn new(config: PresenterAudioConfig) -> Self {
        Self {
            config,
            driver: Driver::Idle,
            settings: Settings {
                capacity_frames: config.ring_buffer.capacity_frames,
                volume: 1.0,
                rate: 1.0,
                transition: false,
            },
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        match &self.driver {
            Driver::Idle => Snapshot::default(),
            Driver::Worker(w) => w.snapshot(),
            Driver::Local(p) => p.current,
        }
    }

    pub fn pump(
        &mut self,
        player: &Player,
        frames: &Receiver<PlayerAudioFrame>,
        audio_only: bool,
        displayed_generation: Option<u64>,
    ) {
        if matches!(self.driver, Driver::Idle) && frames.is_empty() {
            return;
        }
        let status = player.audio_delivery_status();
        if !status.playing {
            return;
        }
        let gate = Gate {
            generation: status.generation,
            sequence: status.sequence,
            video_ready: audio_only
                || !status.video_selected
                || displayed_generation == Some(status.generation),
        };

        if let Driver::Worker(w) = &mut self.driver {
            if !w.finished() {
                w.wake(gate);
                return;
            }
            self.fallback(player);
        }
        if matches!(self.driver, Driver::Idle) {
            let config = self.config;
            match Worker::spawn(player, frames, gate, self.settings, move || {
                build_audio_output(config)
            }) {
                Ok(worker) => self.driver = Driver::Worker(worker),
                Err(error) => {
                    trace::diagnostic_at(
                        trace::LogLevel::Warn,
                        format!("Erika could not start the audio output thread: {error}"),
                    );
                    self.fallback(player);
                }
            }
        }
        if let Driver::Local(p) = &mut self.driver {
            p.cycle(player, frames, gate, status, |_| {});
        }
    }

    fn fallback(&mut self, player: &Player) {
        let previous = self.snapshot();
        self.driver = Driver::Idle;
        player.invalidate_audio_clock();
        let mut pump = Pump::new(build_audio_output(self.config), self.settings);
        pump.current.pushed = previous.pushed;
        pump.current.failures = previous.failures + 1;
        self.driver = Driver::Local(Box::new(pump));
    }

    fn control(&mut self, player: &Player, command: Command) -> (Snapshot, Duration) {
        if let Driver::Worker(w) = &mut self.driver {
            if let Some(reply) = w.control(command) {
                return reply;
            }
            self.fallback(player);
        }
        if let Driver::Local(p) = &mut self.driver {
            let latency = p.control(player, command);
            return (p.current, latency);
        }
        if matches!(command, Command::Reset | Command::Rate { .. }) {
            player.invalidate_audio_clock();
        }
        (Snapshot::default(), Duration::ZERO)
    }

    pub fn shutdown(&mut self, stats: PresenterStats) -> PresenterStats {
        let merged = self.snapshot().combine(stats);
        self.driver = Driver::Idle;
        merged
    }

    pub fn park(&mut self, player: &Player) {
        self.control(player, Command::Park);
    }

    pub fn pause(&mut self, player: &Player) {
        self.control(player, Command::Pause);
    }

    pub fn reset(&mut self, player: &Player) {
        self.control(player, Command::Reset);
    }

    pub fn set_volume(&mut self, player: &Player, volume: f32) {
        self.settings.volume = volume;
        self.control(player, Command::Volume(volume));
    }

    pub fn volume(&self) -> f32 {
        self.settings.volume
    }

    /// Serialize a foreground commit or cancellation with the output owner's
    /// deadline. Once acknowledged, only the caller can send an unsent rate.
    pub fn take_rate(&mut self, player: &Player) -> bool {
        let (state, _) = self.control(player, Command::TakeRate);
        if state.rate_committed {
            self.settings.transition = false;
        }
        state.rate_committed
    }

    /// Capture queue and device latency on the output owner alongside the rate change.
    pub fn rate(
        &mut self,
        player: &Player,
        rate: f64,
        transition: bool,
    ) -> (Option<AudioClockSnapshot>, Duration) {
        self.settings.rate = rate;
        self.settings.transition = transition;
        let (state, latency) = self.control(player, Command::Rate { rate, transition });
        (state.clock, latency)
    }

    #[cfg(test)]
    pub fn install(&mut self, output: Box<dyn crate::audio::AudioOutputBackend>) {
        self.driver = Driver::Local(Box::new(Pump::new(output, self.settings)));
    }

    #[cfg(test)]
    pub fn local(&mut self) -> &mut dyn crate::audio::AudioOutputBackend {
        let Driver::Local(p) = &mut self.driver else {
            panic!("missing test audio backend")
        };
        &mut *p.output
    }
}

#[cfg(test)]
pub(super) use pump::ClockReport;
