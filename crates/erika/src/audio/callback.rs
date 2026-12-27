//! Device control shared by AAudio and OHAudio. The device callback owns
//! only a bounded PCM queue and atomic signals. Stream (re)opening, decoding
//! timestamps and SoundTouch stay on the control side.

use std::fmt::Display;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::{
    AudioClockSnapshot, AudioError, AudioOutputRuntimeStats, AudioOutputState, AudioPushResult,
    AudioRecoveryState, AudioRingBufferConfig, AudioRingBufferStats, RecoverySignals,
    audio_output_queue_has_capacity, normalize_volume, spsc::PcmSpscRing,
    tempo::normalize_playback_rate,
};
use crate::ffmpeg::{PcmAudioFrame, PcmFormat, PcmSampleFormat};
use crate::trace;

mod queue;
use queue::Queue;

const STOPPED: u8 = 0;
const PLAYING: u8 = 1;
const PAUSED: u8 = 2;
const RETRY_DELAY: Duration = Duration::from_millis(250);

pub(crate) struct CallbackState {
    pub(crate) ring: PcmSpscRing,
    signals: Arc<RecoverySignals>,
}

impl CallbackState {
    pub(crate) fn disconnected(&self, error: i32) {
        self.signals.set_disconnected_from_callback(error);
    }
}

/// The platform owns native handles and keeps the callback alive through
/// close. Drop must finish closing the old stream before opening its successor.
pub(crate) trait DeviceStream: Sized + Send {
    type Error: Display + From<AudioError>;

    const NOT_CONFIGURED: Self::Error;
    const LOCK_POISONED: Self::Error;
    const RECOVERY_EVENT: &'static str;

    fn invalid_format(format: PcmFormat) -> Self::Error;
    fn invalid_capacity(capacity_frames: usize, channels: usize) -> Self::Error;
    fn error_code(error: &Self::Error) -> Option<i32>;
    fn is_disconnected(error: &Self::Error) -> bool;
    fn result_text(result: i32) -> String;

    fn open(format: PcmFormat, callback: Arc<CallbackState>) -> Result<Self, Self::Error>;
    fn request_start(&self) -> Result<(), Self::Error>;
    fn request_pause(&self) -> Result<(), Self::Error>;
    fn request_stop(&self) -> Result<(), Self::Error>;
    /// Frames accepted by the platform and frames already presented.
    fn output_position(&self) -> Option<(i64, i64)>;
}

struct Control<S> {
    stream: Option<S>,
    queue: Option<Queue>,
    playback_rate: f64,
    next_recovery_at: Option<Instant>,
}

pub(crate) struct CallbackOutput<S: DeviceStream> {
    config: AudioRingBufferConfig,
    control: Mutex<Control<S>>,
    signals: Arc<RecoverySignals>,
    state: AtomicU8,
    volume: AtomicU32,
}

impl<S: DeviceStream> CallbackOutput<S> {
    pub(crate) fn new(config: AudioRingBufferConfig) -> Self {
        Self {
            config,
            control: Mutex::new(Control {
                stream: None,
                queue: None,
                playback_rate: 1.0,
                next_recovery_at: None,
            }),
            signals: Arc::new(RecoverySignals::default()),
            state: AtomicU8::new(STOPPED),
            volume: AtomicU32::new(1.0f32.to_bits()),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, Control<S>>, S::Error> {
        self.control.lock().map_err(|_| S::LOCK_POISONED)
    }

    pub(crate) fn configure(&self, format: PcmFormat) -> Result<(), S::Error> {
        match format.sample_format {
            PcmSampleFormat::F32Interleaved => {}
        }
        if format.sample_rate == 0
            || format.sample_rate > i32::MAX as u32
            || format.channels == 0
            || format.channels > i32::MAX as u32
        {
            return Err(S::invalid_format(format));
        }
        let mut queue =
            Queue::new(self.config, format, Arc::clone(&self.signals)).ok_or_else(|| {
                S::invalid_capacity(self.config.capacity_frames, format.channels as usize)
            })?;
        let mut control = self.lock()?;
        self.state.store(STOPPED, Ordering::Release);
        drop(control.stream.take());
        queue.set_playback_rate(control.playback_rate);
        queue.callback.ring.snap_volume(self.volume());
        let callback = Arc::clone(&queue.callback);
        control.queue = Some(queue);
        control.next_recovery_at = None;
        self.signals.reset();
        match S::open(format, callback) {
            Ok(stream) => {
                control.stream = Some(stream);
                Ok(())
            }
            Err(error) => {
                let stats = self
                    .signals
                    .recovery_failed(S::error_code(&error).unwrap_or_default());
                Self::trace_recovery("configure_failed", stats, Some(&error.to_string()));
                Err(error)
            }
        }
    }

    pub(crate) fn start(&self) -> Result<(), S::Error> {
        let mut control = self.lock()?;
        let previous = self.state.swap(PLAYING, Ordering::AcqRel);
        let result = self.recover(&mut control).and_then(|handled| {
            if handled {
                return Ok(());
            }
            let stream = control.stream.as_ref().ok_or(S::NOT_CONFIGURED)?;
            stream
                .request_start()
                .inspect_err(|error| self.disconnected("start_disconnected", error))
        });
        if result.is_err() {
            self.state.store(previous, Ordering::Release);
        }
        result
    }

    pub(crate) fn pause(&self) -> Result<(), S::Error> {
        let control = self.lock()?;
        if self.state.load(Ordering::Acquire) == PLAYING
            && let Some(stream) = &control.stream
            && let Err(error) = stream.request_pause()
        {
            self.disconnected("pause_disconnected", &error);
            if !S::is_disconnected(&error) {
                return Err(error);
            }
        }
        self.state.store(PAUSED, Ordering::Release);
        Ok(())
    }

    pub(crate) fn stop(&self) -> Result<(), S::Error> {
        let mut control = self.lock()?;
        let was_playing = self.state.swap(STOPPED, Ordering::AcqRel) == PLAYING;
        // Some backends reject requestStop on a paused stream. Closing it
        // already releases the resources and finishes outstanding callbacks.
        let result = control.stream.take().map_or(Ok(()), |stream| {
            if was_playing
                && let Err(error) = stream.request_stop()
                && !S::is_disconnected(&error)
            {
                return Err(error);
            }
            Ok(())
        });
        if let Some(queue) = control.queue.take() {
            queue.callback.ring.clear();
        }
        control.next_recovery_at = None;
        self.signals.reset();
        result
    }

    pub(crate) fn set_volume(&self, volume: f32) {
        let volume = normalize_volume(volume);
        self.volume.store(volume.to_bits(), Ordering::Relaxed);
        if let Ok(control) = self.lock()
            && let Some(queue) = &control.queue
        {
            queue.callback.ring.set_volume(self.volume());
        }
    }

    pub(crate) fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }

    pub(crate) fn set_playback_rate(&self, rate: f64) {
        if let Ok(mut control) = self.lock() {
            control.playback_rate = normalize_playback_rate(rate);
            if let Some(queue) = &mut control.queue {
                queue.set_playback_rate(rate);
            }
        }
    }

    pub(crate) fn queued_output_duration(&self) -> Duration {
        let Ok(control) = self.lock() else {
            return Duration::ZERO;
        };
        let Some(queue) = &control.queue else {
            return Duration::ZERO;
        };
        let Some((submitted, presented)) = control.stream.as_ref().and_then(S::output_position)
        else {
            return Duration::ZERO;
        };
        // Route changes can reset one counter before the other. Neither
        // negative positions nor multi-second jumps represent this buffer.
        let rate = i64::from(queue.format.sample_rate);
        let pending = submitted.saturating_sub(presented);
        if presented < 0 || pending <= 0 || pending > rate {
            return Duration::ZERO;
        }
        Duration::from_secs_f64(pending as f64 / rate as f64)
    }

    pub(crate) fn can_accept_audio_frame(&self) -> bool {
        let Ok(control) = self.lock() else {
            return true;
        };
        control.queue.as_ref().is_none_or(|queue| {
            let queued = queue.callback.ring.stats().queued_frames;
            queued < self.config.capacity_frames
                && audio_output_queue_has_capacity(queued, queue.format.sample_rate)
        })
    }

    pub(crate) fn push(&self, frame: PcmAudioFrame) -> Result<AudioPushResult, S::Error> {
        let mut control = self.lock()?;
        self.recover(&mut control)?;
        let queue = control.queue.as_mut().ok_or(S::NOT_CONFIGURED)?;
        Ok(queue.push(frame)?)
    }

    pub(crate) fn finish_input(&self) -> Result<(), S::Error> {
        let mut control = self.lock()?;
        control
            .queue
            .as_mut()
            .ok_or(S::NOT_CONFIGURED)?
            .finish_input();
        Ok(())
    }

    pub(crate) fn state(&self) -> AudioOutputState {
        match self.state.load(Ordering::Acquire) {
            PLAYING => AudioOutputState::Playing,
            PAUSED => AudioOutputState::Paused,
            _ => AudioOutputState::Stopped,
        }
    }

    pub(crate) fn stats(&self) -> Result<AudioRingBufferStats, S::Error> {
        let mut control = self.lock()?;
        self.recover(&mut control)?;
        Ok(control
            .queue
            .as_ref()
            .map_or_else(AudioRingBufferStats::default, |queue| {
                queue.callback.ring.stats()
            }))
    }

    pub(crate) fn runtime_stats(&self) -> AudioOutputRuntimeStats {
        self.signals.snapshot()
    }

    pub(crate) fn clock_snapshot(&self) -> Result<AudioClockSnapshot, S::Error> {
        let mut control = self.lock()?;
        self.recover(&mut control)?;
        Ok(control
            .queue
            .as_mut()
            .map_or_else(AudioClockSnapshot::default, Queue::clock_snapshot))
    }

    fn disconnected(&self, stage: &'static str, error: &S::Error) {
        if let Some(code) = S::error_code(error) {
            let stats = self.signals.mark_disconnected(code);
            Self::trace_recovery(stage, stats, Some(&error.to_string()));
        }
    }

    /// True means the start request was handled here, including a retry
    /// already scheduled for a failed stream.
    fn recover(&self, control: &mut Control<S>) -> Result<bool, S::Error> {
        let status = self.signals.snapshot().recovery_state;
        if self.state.load(Ordering::Acquire) != PLAYING || status == AudioRecoveryState::Stable {
            return Ok(false);
        }
        if status == AudioRecoveryState::Failed
            && control
                .next_recovery_at
                .is_some_and(|at| Instant::now() < at)
        {
            return Ok(true);
        }
        let queue = control.queue.as_ref().ok_or(S::NOT_CONFIGURED)?;
        // The old stream may deliver a final callback during close. Begin the
        // new attempt only after it returns. Keep the PCM and its timeline.
        drop(control.stream.take());
        let stats = self.signals.begin_recovery();
        Self::trace_recovery(
            "recovery_started",
            stats,
            Some(&S::result_text(stats.last_error_code)),
        );
        let start = S::open(queue.format, Arc::clone(&queue.callback))
            .map_err(|e| ("recovery_open_failed", e))
            .and_then(|stream| {
                stream
                    .request_start()
                    .map_err(|e| ("recovery_start_failed", e))?;
                Ok(stream)
            });
        match start {
            Ok(stream) => control.stream = Some(stream),
            Err((stage, error)) => {
                let code = S::error_code(&error)
                    .unwrap_or_else(|| self.signals.snapshot().last_error_code);
                let stats = self.signals.recovery_failed(code);
                control.next_recovery_at = Some(Instant::now() + RETRY_DELAY);
                Self::trace_recovery(stage, stats, Some(&error.to_string()));
                return Err(error);
            }
        }
        control.next_recovery_at = None;
        // A new disconnect can land while the stream starts. Keep it visible
        // to the next tick rather than overwriting it with a success.
        match self.signals.recovery_succeeded() {
            Some(stats) => Self::trace_recovery("recovered", stats, None),
            None => Self::trace_recovery("recovery_redisconnected", self.signals.snapshot(), None),
        }
        Ok(true)
    }

    fn trace_recovery(stage: &'static str, stats: AudioOutputRuntimeStats, reason: Option<&str>) {
        trace::diagnostic(
            serde_json::json!({
                "event": S::RECOVERY_EVENT,
                "stage": stage,
                "state": stats.recovery_state.as_str(),
                "lastErrorCode": stats.last_error_code,
                "recoveryAttempts": stats.recovery_attempts,
                "recoveryCount": stats.recovery_count,
                "recoveryFailures": stats.recovery_failures,
                "transitionSequence": stats.transition_sequence,
                "reason": reason,
            })
            .to_string(),
        );
    }
}

impl<S: DeviceStream> Drop for CallbackOutput<S> {
    fn drop(&mut self) {
        if let Ok(control) = self.control.get_mut()
            && let Some(stream) = control.stream.take()
            && *self.state.get_mut() == PLAYING
        {
            let _ = stream.request_stop();
        }
    }
}

#[cfg(test)]
mod tests;
