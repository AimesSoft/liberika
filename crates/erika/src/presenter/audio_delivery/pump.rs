//! All device operations and clock capture live on the same owner.
//! The delivery thread and synchronous fallback share this state machine.

use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, TryRecvError};

use super::{Command, Gate, Settings, Snapshot};
use crate::audio::{AudioClockSnapshot, AudioOutputBackend};
use crate::core::{
    AudioDeliveryStatus, AudioOutputEvent, Player, PlayerAudioFrame, PlayerState,
    pcm_audio_frame_playback_duration,
};
use crate::presenter::{AUDIO_PUMP_DURATION_LIMIT, AUDIO_PUMP_TIME_BUDGET, AUDIO_START_BUFFER};
use crate::trace;

#[derive(Default)]
pub(in crate::presenter) struct ClockReport {
    previous: Option<AudioClockSnapshot>,
    sent_at: Option<Instant>,
}

impl ClockReport {
    fn due(&self, now: Instant) -> bool {
        // Tiny packets can arrive much faster than the output callback.
        // Coalesce producer bursts, but keep the first report of each epoch.
        self.sent_at
            .is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_millis(10))
    }

    pub(in crate::presenter) fn changed(&mut self, next: AudioClockSnapshot) -> bool {
        let Some(media_time) = next.media_time else {
            return false;
        };
        let changed = self.previous.is_none_or(|previous| {
            next.read_frames > previous.read_frames
                || next.underflow_frames > previous.underflow_frames
                || next.queued_frames != previous.queued_frames
                || Some(media_time) > previous.media_time
        });
        if changed {
            self.previous = Some(next);
        }
        changed
    }
}

pub(super) struct Pump {
    pub output: Box<dyn AudioOutputBackend>,
    pub current: Snapshot,
    settings: Settings,
    last_clock: ClockReport,
    rate_deadline: Option<Instant>,
    input_closed: bool,
    tail: Tail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tail {
    Receiving,
    // The tempo processor has been flushed once. The ring may still be full.
    Buffered,
    // Wall time counts only while the platform consumes submitted samples.
    Device(Instant),
    Paused(Duration),
}

impl Tail {
    fn pause(&mut self, now: Instant) {
        if let Self::Device(end) = *self {
            *self = Self::Paused(end.saturating_duration_since(now));
        }
    }

    fn drained(&mut self, now: Instant, latency: impl FnOnce() -> Duration) -> bool {
        let remaining = match *self {
            Self::Device(end) => return now >= end,
            Self::Paused(remaining) => remaining,
            // Measure once. The device can keep queuing silence indefinitely.
            Self::Buffered => latency().min(crate::core::AUDIO_OUTPUT_BACKPRESSURE_TIMEOUT),
            Self::Receiving => return false,
        };
        *self = Self::Device(now + remaining);
        remaining.is_zero()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Wait {
    // Sleep until the producer supplies PCM or clock feedback is due.
    Input,
    // The device has enough PCM. Leave decoded frames in their bounded
    // channel, even if it is already readable.
    Device,
    // A time or duration budget expired. Check commands before continuing.
    More,
    // The decoder reached natural EOF and the device consumed all PCM.
    Finished,
}

impl Pump {
    pub fn new(mut output: Box<dyn AudioOutputBackend>, settings: Settings) -> Self {
        output.set_volume(settings.volume);
        output.set_playback_rate(settings.rate);
        Self {
            output,
            settings,
            current: Snapshot::default(),
            last_clock: ClockReport::default(),
            rate_deadline: None,
            input_closed: false,
            tail: Tail::Receiving,
        }
    }

    pub fn control(&mut self, player: &Player, command: Command) -> Duration {
        if command.parks() {
            self.rate_deadline = None;
        }
        let mut latency = Duration::ZERO;
        match command {
            Command::Pause => {
                self.tail.pause(Instant::now());
                if let Err(error) = self.output.pause() {
                    self.failure("pause", error);
                }
                self.current.started = false;
                self.last_clock = ClockReport::default();
            }
            Command::Reset => {
                player.invalidate_audio_clock();
                if let Err(error) = self.output.stop() {
                    self.failure("reset", error);
                }
                self.current.started = false;
                self.current.configured = false;
                self.tail = Tail::Receiving;
                self.last_clock = ClockReport::default();
            }
            Command::Volume(volume) => {
                self.settings.volume = volume;
                self.output.set_volume(volume);
            }
            Command::TakeRate => {
                self.rate_deadline = None;
                return Duration::ZERO;
            }
            Command::Rate { rate, transition } => {
                self.current.rate_committed = false;
                self.rate_deadline = None;
                player.invalidate_audio_clock();
                self.settings.rate = rate;
                self.settings.transition = transition;
                self.output.set_playback_rate(rate);
                self.last_clock = ClockReport::default();
                if transition {
                    latency = self.output.queued_output_duration();
                }
            }
            Command::Park => {}
        }
        self.sample(player, false);
        if matches!(
            command,
            Command::Rate {
                transition: true,
                ..
            }
        ) && self.current.started
        {
            self.rate_deadline =
                crate::presenter::audio_transition_bridge(self.current.clock, latency)
                    .map(|bridge| Instant::now() + bridge);
        }
        latency
    }

    pub fn cycle(
        &mut self,
        player: &Player,
        input: &Receiver<PlayerAudioFrame>,
        gate: Gate,
        status: AudioDeliveryStatus,
        publish: impl FnOnce(Snapshot),
    ) -> Wait {
        // The device is already consuming new PCM at the requested rate.
        // Once the old queue has played out, advance the decoder clock even
        // if a blocked renderer has stopped delivering display ticks.
        if self.rate_deadline.is_some_and(|at| Instant::now() >= at)
            && player.try_set_playback_rate(self.settings.rate)
        {
            self.rate_deadline = None;
            self.settings.transition = false;
            self.current.rate_committed = true;
            player.invalidate_audio_clock();
            self.last_clock = ClockReport::default();
        }
        let wait = self.deliver(player, input, gate, status.finishing);
        // Consumers can close the device as soon as they see Ended. Publish
        // the final counters before allowing the playback thread to do so.
        publish(self.current);
        if status.finishing {
            player.report_audio_drain(
                status,
                self.current.clock.map_or(0, |s| s.read_frames),
                wait == Wait::Finished,
                Instant::now(),
            );
        }
        wait
    }

    fn deliver(
        &mut self,
        player: &Player,
        input: &Receiver<PlayerAudioFrame>,
        gate: Gate,
        at_end: bool,
    ) -> Wait {
        // A status read can recover the device. Publish a callback-side
        // disconnect before that transition becomes invisible.
        self.report_runtime(player);
        let started = Instant::now();
        let mut duration = Duration::ZERO;
        let wait = loop {
            if duration >= AUDIO_PUMP_DURATION_LIMIT || started.elapsed() >= AUDIO_PUMP_TIME_BUDGET
            {
                break Wait::More;
            }
            if !self.output.can_accept_audio_frame() || self.input_closed {
                break Wait::Device;
            }
            match input.try_recv() {
                Ok(frame) => {
                    if frame.generation != gate.generation
                        || frame.generation != player.playback_generation()
                    {
                        continue;
                    }
                    let elapsed =
                        pcm_audio_frame_playback_duration(&frame.frame, self.settings.rate);
                    duration = duration.saturating_add(elapsed);
                    self.push(player, frame);
                }
                Err(TryRecvError::Empty) => break Wait::Input,
                Err(TryRecvError::Disconnected) => {
                    self.input_closed = true;
                    break Wait::Device;
                }
            }
        };
        // Natural EOF can precede consumption of the last channel blocks.
        // A user pause/stop/seek must never flush or play the old tail.
        let final_block = at_end && input.is_empty();
        if final_block
            && self.tail == Tail::Receiving
            && self.current.configured
            && self.output.can_accept_audio_frame()
        {
            if let Err(error) = self.output.finish_input() {
                self.failure("finish", error);
            }
            self.tail = Tail::Buffered;
        }
        if !self.current.started
            && self.ready_to_start(final_block)
            && (gate.video_ready || final_block)
            && player.state() == PlayerState::Playing
        {
            match self.output.start() {
                Ok(()) => {
                    self.current.started = true;
                    self.last_clock = ClockReport::default();
                }
                Err(error) => self.failure("start", error),
            }
        }
        self.sample(player, self.current.started && !self.settings.transition);
        if final_block && !self.current.configured {
            return Wait::Finished;
        }
        if final_block
            && self.current.clock.is_none_or(|c| c.queued_frames == 0)
            && self
                .tail
                .drained(Instant::now(), || self.output.queued_output_duration())
        {
            // Keep the last media counters in the snapshot even on platforms
            // where stop destroys the native queue. Prevent callbacks from
            // running silence forever if a host leaves an ended file open.
            if let Err(error) = self.output.stop() {
                self.failure("stop at EOF", error);
            }
            self.current.state = self.output.state();
            self.current.started = false;
            self.current.configured = false;
            self.last_clock = ClockReport::default();
            return Wait::Finished;
        }
        wait
    }

    fn ready_to_start(&self, final_block: bool) -> bool {
        if final_block && matches!(self.tail, Tail::Paused(left) if !left.is_zero()) {
            return true;
        }
        self.output.clock_snapshot().is_some_and(|s| {
            s.queued_frames > 0
                && (final_block
                    || s.queued_frames >= self.settings.capacity_frames
                    || s.queued_duration
                        .is_some_and(|queued| queued >= AUDIO_START_BUFFER)
                    // A fractional frame rate can round the backend's full
                    // threshold just below AUDIO_START_BUFFER.
                    || !self.output.can_accept_audio_frame())
        })
    }

    fn push(&mut self, player: &Player, frame: PlayerAudioFrame) {
        self.tail = Tail::Receiving;
        if !self.current.configured {
            player.invalidate_audio_clock();
            if let Err(error) = self.output.configure(frame.frame.format) {
                self.failure("configure", error);
                return;
            }
            self.current.configured = true;
            self.last_clock = ClockReport::default();
        }
        match self.output.push(frame.frame) {
            Ok(_) => self.current.pushed += 1,
            Err(error) => self.failure("push", error),
        }
    }

    fn failure(&mut self, operation: &str, error: crate::audio::AudioError) {
        self.current.failures += 1;
        trace::diagnostic_at(
            trace::LogLevel::Warn,
            format!("Erika presenter audio {operation} failed: {error}"),
        );
    }

    fn sample(&mut self, player: &Player, observe: bool) {
        self.current.state = self.output.state();
        self.current.ring = self.output.stats();
        self.report_runtime(player);
        let now = Instant::now();
        if !observe || !self.last_clock.due(now) {
            self.current.clock = self.output.clock_snapshot();
            self.report_runtime(player);
            return;
        }
        let observation = player.capture_audio_clock(|| self.output.clock_snapshot());
        self.current.clock = observation.as_ref().map(|o| o.snapshot());
        // A recovery inside clock_snapshot invalidates the context captured
        // just before the read. Use the next cycle as a clean baseline.
        if self.report_runtime(player) {
            return;
        }
        let Some(observation) = observation else {
            return;
        };
        let snapshot = observation.snapshot();
        if !self.last_clock.changed(snapshot) {
            return;
        }
        if trace::enabled() {
            trace::log(format!(
                "[erika-clock-trace] stage=presenter_audio_snapshot media={} queued={} queued_frames={} read={} written={} underflow={}",
                trace::duration_label(snapshot.media_time),
                trace::duration_label(snapshot.queued_duration),
                snapshot.queued_frames,
                snapshot.read_frames,
                snapshot.written_frames,
                snapshot.underflow_frames,
            ));
        }
        self.last_clock.sent_at = Some(now);
        let _ = player.update_audio_clock_observation(observation);
    }

    fn report_runtime(&mut self, player: &Player) -> bool {
        let stats = self.output.runtime_stats();
        if stats.transition_sequence == self.current.runtime.transition_sequence {
            return false;
        }
        player.invalidate_audio_clock();
        self.last_clock = ClockReport::default();
        self.current.runtime = stats;
        let event = AudioOutputEvent { stats };
        trace::diagnostic(event.structured_message());
        player.report_audio_output_event(event);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_latency_is_measured_once_and_paused_time_does_not_count() {
        let now = Instant::now();
        let ms = Duration::from_millis;
        let mut tail = Tail::Buffered;
        assert!(!tail.drained(now, || ms(80)));
        assert!(!tail.drained(now + ms(20), || unreachable!()));
        tail.pause(now + ms(30));
        let resume = now + Duration::from_secs(30);
        assert!(!tail.drained(resume, || unreachable!()));
        assert!(!tail.drained(resume + ms(49), || unreachable!()));
        assert!(tail.drained(resume + ms(50), || unreachable!()));
    }
}
