//! PCM scheduling and feedback from the audio output.
//!
//! A native device needs enough input to start and a time stretcher can keep
//! some PCM internally. Do not move the displayed playhead just to feed them.
//! Use the rate-adjusted lead even when the caller consumes raw PCM.

use super::*;
use crate::audio::AUDIO_OUTPUT_QUEUE_HIGH_WATER;

/// Lost devices, missing timestamps and streams with a late first audio packet
/// must not park a wall clock indefinitely.
const START_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Default, Clone, Copy)]
pub(super) enum AudioStartup {
    #[default]
    Direct,
    Prefill,
    Waiting(Instant),
    Started,
}

impl AudioStartup {
    fn waiting(self) -> bool {
        matches!(self, Self::Waiting(_))
    }

    fn lead(self, configured: Duration, rate: f64) -> Duration {
        let buffered = match self {
            Self::Direct => return configured,
            Self::Started => AUDIO_OUTPUT_QUEUE_HIGH_WATER,
            // Leave one bounded producer burst for stretcher warm-up.
            Self::Prefill | Self::Waiting(_) => {
                AUDIO_OUTPUT_QUEUE_HIGH_WATER.saturating_add(crate::audio::AUDIO_PREFILL_BURST)
            }
        };
        configured.max(scale_duration(buffered, rate))
    }
}

impl VideoPlaybackEngine {
    pub(crate) fn update_audio_startup(&mut self, managed: bool, now: Instant) {
        let playing = self.state == PlaybackRunState::Playing && !self.buffering;
        let device = managed && self.has_audio_output();
        let audio_only = !self.has_video_output();
        if let AudioStartup::Waiting(since) = self.audio_startup {
            let expired = now.saturating_duration_since(since) >= START_TIMEOUT;
            if device && playing && audio_only && !expired {
                // A folded pause/play pair may have restarted the clock.
                if self.clock.is_running() {
                    self.clock.pause(now);
                }
                return;
            }
            if playing && !self.waiting_for_first_frame {
                self.clock.play(now);
            }
            self.audio_startup = if expired {
                AudioStartup::Started
            } else {
                AudioStartup::Prefill
            };
        }
        if !device {
            self.audio_startup = AudioStartup::Direct;
            return;
        }
        if matches!(self.audio_startup, AudioStartup::Direct) {
            self.audio_startup = AudioStartup::Prefill;
        }
        // A video seek has a separate first-frame gate. Once an audio clock
        // is established, a foreground/background switch must not re-arm it.
        if matches!(self.audio_startup, AudioStartup::Prefill) && playing && audio_only {
            self.clock.pause(now);
            self.audio_startup = AudioStartup::Waiting(now);
        }
    }

    pub fn sync_to_audio_clock(&mut self, snapshot: AudioClockSnapshot) -> Option<ClockCorrection> {
        self.sync_to_audio_clock_with_now(snapshot, Instant::now)
    }

    #[cfg(test)]
    pub(super) fn sync_to_audio_clock_at(
        &mut self,
        snapshot: AudioClockSnapshot,
        now: Instant,
    ) -> Option<ClockCorrection> {
        self.sync_to_audio_clock_with_now(snapshot, || now)
    }

    fn sync_to_audio_clock_with_now(
        &mut self,
        snapshot: AudioClockSnapshot,
        now: impl FnOnce() -> Instant,
    ) -> Option<ClockCorrection> {
        let now = now();
        self.discipline_audio_observation(snapshot, now, now)
    }

    pub(crate) fn sync_to_audio_clock_observed(
        &mut self,
        snapshot: AudioClockSnapshot,
        captured_at: Instant,
        output_epoch: u64,
    ) -> Option<ClockCorrection> {
        if self.audio_clock_output_epoch != Some(output_epoch) {
            self.last_audio_clock_sample = None;
            self.audio_clock_output_epoch = Some(output_epoch);
        }
        self.discipline_audio_observation(snapshot, captured_at, Instant::now())
    }

    pub(super) fn reset_audio_clock_tracking(&mut self, floor: Duration) {
        self.last_audio_clock_sample = None;
        self.audio_clock_output_epoch = None;
        self.audio_clock_floor = floor;
        self.audio_startup = AudioStartup::Direct;
    }

    pub(super) fn discipline_audio_observation(
        &mut self,
        snapshot: AudioClockSnapshot,
        captured_at: Instant,
        now: Instant,
    ) -> Option<ClockCorrection> {
        if self.state != PlaybackRunState::Playing
            || self.buffering
            || (!self.clock.is_running() && !self.audio_startup.waiting())
        {
            return None;
        }
        let elapsed = now.checked_duration_since(captured_at)?;
        // AudioRingBuffer keeps media-time segments rate-aware, including the
        // SoundTouch output ratio. Once a rate transition is committed by the
        // presenter, the audio clock is therefore valid at every playback
        // rate and must remain available to correct the video clock.
        let media_time = snapshot.media_time?;
        if media_time < self.audio_clock_floor
            || self
                .last_audio_clock_sample
                .is_some_and(|(_, last_at)| captured_at <= last_at)
        {
            trace::log(format!(
                "[erika-clock-trace] stage=output_audio_clock_skip reason=before_floor_or_out_of_order media={} floor={}",
                trace::duration_label(Some(media_time)),
                trace::duration_label(Some(self.audio_clock_floor)),
            ));
            return None;
        }
        // Prime each output epoch before trusting it. Read counters can survive
        // a clear, so a nonzero first counter alone does not prove playback.
        // Silence callbacks advance underflow, but not the media timeline.
        let Some((previous, last_captured_at)) = self.last_audio_clock_sample.as_mut() else {
            self.last_audio_clock_sample = Some((snapshot, captured_at));
            return None;
        };
        // Preserve capture ordering even when this observation cannot establish
        // progress. Only the timestamp watermark advances on rejection.
        *last_captured_at = captured_at;
        if snapshot.read_frames <= previous.read_frames
            || previous
                .media_time
                .is_none_or(|previous| media_time <= previous)
        {
            return None;
        }
        // Rejected observations must not lower the progress baseline. A counter
        // or timeline reset establishes a new baseline through the output epoch.
        *previous = snapshot;
        // Account for delivery latency only within PCM known to be queued at
        // capture. Never extrapolate silence past the last media sample.
        let queued_elapsed = elapsed.min(snapshot.queued_duration.unwrap_or_default());
        let reference =
            media_time.saturating_add(scale_duration(queued_elapsed, self.clock.rate()));
        let mut sync = self.timing.audio_sync;
        if self.audio_startup.waiting() {
            self.clock.play(now);
            // This first advancing observation establishes the origin. A
            // large callback block is elapsed media, not steady-state drift.
            sync.deadband = Duration::ZERO;
            sync.snap_threshold = Duration::ZERO;
        }
        if !matches!(self.audio_startup, AudioStartup::Direct) {
            self.audio_startup = AudioStartup::Started;
        }
        let before = self.clock.media_time_at(now);
        let correction = self
            .clock
            .discipline_to(reference, now, PlaybackClockSource::Audio, sync);
        let after = self.clock.media_time_at(now);
        self.timing_counters.record_clock_correction(&correction);
        trace_clock_correction(
            "output_audio_clock",
            before,
            reference,
            after,
            correction,
            Some(snapshot),
        );
        Some(correction)
    }

    pub fn next_audio_frame(&mut self) -> Result<Option<PcmAudioFrame>> {
        self.session.next_audio_frame()
    }

    pub fn tick_audio(&mut self) -> Result<Option<TimedAudioFrame>> {
        self.tick_audio_with_now(Instant::now)
    }

    #[cfg(test)]
    pub(super) fn tick_audio_at(&mut self, now: Instant) -> Result<Option<TimedAudioFrame>> {
        self.tick_audio_with_now(|| now)
    }

    fn tick_audio_with_now(
        &mut self,
        now: impl FnOnce() -> Instant,
    ) -> Result<Option<TimedAudioFrame>> {
        if self.state != PlaybackRunState::Playing {
            return Ok(None);
        }
        self.ensure_pending_audio()?;
        self.take_due_audio(now)
    }

    pub fn tick_audio_bounded(
        &mut self,
        max_packets: usize,
        max_decode_duration: Duration,
    ) -> Result<Option<TimedAudioFrame>> {
        if self.state != PlaybackRunState::Playing {
            return Ok(None);
        }
        self.ensure_pending_audio_bounded(max_packets, max_decode_duration)?;
        self.take_due_audio(Instant::now)
    }

    fn take_due_audio(&mut self, now: impl FnOnce() -> Instant) -> Result<Option<TimedAudioFrame>> {
        let Some(frame) = self.pending_audio.as_ref() else {
            return Ok(None);
        };

        let pts = frame.pts;
        let now = now();
        let media_time = self.clock.media_time_at(now);
        let lead = self
            .audio_startup
            .lead(self.effective_audio_lead_time(), self.clock.rate());
        if pts.is_some_and(|pts| pts > media_time.saturating_add(lead)) {
            if self.buffering || self.session.buffering_audio_recovery_suspended {
                self.session.suspend_buffering_audio_recovery(
                    "future_audio_frame",
                    format!(
                        "next audio frame at {:.3}s is ahead of the {:.3}s playback clock lead window",
                        pts.map_or(0.0, |value| value.as_secs_f64()),
                        media_time.as_secs_f64(),
                    ),
                );
            }
            return Ok(None);
        }

        let frame = self.pending_audio.take().expect("pending audio exists");
        self.session.resume_buffering_audio_recovery();
        let late_by = pts.and_then(|pts| media_time.checked_sub(pts));
        Ok(Some(TimedAudioFrame {
            frame,
            pts,
            media_time,
            late_by,
        }))
    }

    pub(crate) fn restore_pending_audio_frame(&mut self, frame: PcmAudioFrame) {
        debug_assert!(self.pending_audio.is_none());
        self.pending_audio = Some(frame);
    }

    /// Records PCM only after a successful handoff to the audio consumer.
    pub(crate) fn record_audio_output_end(&mut self, end: Option<Duration>) {
        self.last_audio_output_end = end;
    }

    pub(super) fn observe_audio_eof_stall(&mut self, pending_frames: usize) -> Result<()> {
        let now = Instant::now();
        if self.audio_eof_stall_started_at.is_none()
            || pending_frames < self.audio_eof_stall_pending_frames
        {
            self.audio_eof_stall_started_at = Some(now);
        }
        self.audio_eof_stall_pending_frames = pending_frames;
        if !self.audio_eof_stall_logged {
            self.audio_eof_stall_logged = true;
            trace::diagnostic(
                serde_json::json!({
                    "event": "playback_audio_eof",
                    "stage": "pending_output",
                    "pendingAudioFrames": pending_frames,
                    "timeoutSeconds": AUDIO_EOF_OUTPUT_STALL_TIMEOUT.as_secs_f64(),
                    "retryOwner": "playback_audio_pump",
                })
                .to_string(),
            );
        }
        let stalled_for = now.saturating_duration_since(
            self.audio_eof_stall_started_at
                .expect("audio EOF stall timestamp initialized"),
        );
        if stalled_for < AUDIO_EOF_OUTPUT_STALL_TIMEOUT {
            return Ok(());
        }

        let reason = format!(
            "{} decoded audio frame(s) remained blocked for {:.3}s after video and decoder EOF",
            pending_frames,
            stalled_for.as_secs_f64(),
        );
        trace::diagnostic(
            serde_json::json!({
                "event": "playback_audio_eof",
                "stage": "output_timeout",
                "pendingAudioFrames": pending_frames,
                "stalledSeconds": stalled_for.as_secs_f64(),
                "reason": reason.as_str(),
            })
            .to_string(),
        );
        Err(PlaybackError::AudioOutputStall { reason })
    }

    pub(super) fn reset_audio_eof_stall_state(&mut self) {
        self.audio_eof_stall_started_at = None;
        self.audio_eof_stall_pending_frames = 0;
        self.audio_eof_stall_logged = false;
    }

    fn ensure_pending_audio(&mut self) -> Result<()> {
        if self.pending_audio.is_some() || self.eof {
            return Ok(());
        }
        while let Some(mut frame) = self.session.next_audio_frame()? {
            if keep_audio_frame_after_seek_floor(&mut self.audio_seek_floor, &mut frame) {
                self.pending_audio = Some(frame);
                break;
            }
        }
        Ok(())
    }

    fn ensure_pending_audio_bounded(
        &mut self,
        max_packets: usize,
        max_decode_duration: Duration,
    ) -> Result<()> {
        if self.pending_audio.is_some() || self.eof {
            return Ok(());
        }
        let audio_seek_floor = &mut self.audio_seek_floor;
        let demand = if self.buffering {
            PlaybackPumpDemand::BufferingAudio
        } else {
            PlaybackPumpDemand::Audio
        };
        self.pending_audio = self.session.next_audio_frame_bounded_where(
            max_packets,
            max_decode_duration,
            demand,
            |frame| keep_audio_frame_after_seek_floor(audio_seek_floor, frame),
        )?;
        Ok(())
    }
}
