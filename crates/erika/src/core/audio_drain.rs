//! The decoder, the bounded PCM channel and the native device reach EOF at
//! different times. Only the presenter owns a device and can acknowledge that
//! final handoff. Never block the playback thread waiting for it.

use super::{
    AUDIO_OUTPUT_BACKPRESSURE_TIMEOUT, Instant, Mutex, Player, PlayerInner, PlayerState, trace,
};

#[derive(Default)]
pub(super) struct AudioDrain {
    sent: Option<u64>,
    pending: Option<Pending>,
}

struct Pending {
    sequence: u64,
    last_progress: Instant,
    read_frames: u64,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct AudioDeliveryStatus {
    pub generation: u64,
    pub sequence: u64,
    pub playing: bool,
    pub finishing: bool,
    pub video_selected: bool,
}

impl AudioDrain {
    pub(super) fn sent(&mut self, generation: u64) {
        self.sent = Some(generation);
        self.pending = None;
    }

    pub(super) fn waiting(&self, generation: u64, sequence: u64) -> bool {
        self.sent == Some(generation)
            && self
                .pending
                .as_ref()
                .is_some_and(|p| p.sequence == sequence)
    }
}

/// Called only when there are no more packets, decoder frames or pending
/// sends. New play intents (including resume after pause) get a fresh deadline.
pub(super) fn wait_for_output(inner: &Mutex<PlayerInner>, generation: u64, now: Instant) -> bool {
    let mut inner = inner.lock().expect("player mutex poisoned");
    let sequence = inner.playback_command_sequence;
    let playing = inner.state == PlayerState::Playing && inner.playback_generation == generation;
    let Some(drain) = inner
        .audio_drain
        .as_mut()
        .filter(|d| d.sent == Some(generation))
    else {
        return false;
    };
    if !playing {
        // A command is in flight. Let the worker execute it before deciding EOF.
        return true;
    }
    if !drain.waiting(generation, sequence) {
        drain.pending = Some(Pending {
            sequence,
            last_progress: now,
            read_frames: 0,
        });
        return true;
    }
    let pending = drain.pending.as_ref().expect("active drain");
    if now.saturating_duration_since(pending.last_progress) < AUDIO_OUTPUT_BACKPRESSURE_TIMEOUT {
        return true;
    }
    *drain = AudioDrain::default();
    drop(inner);
    trace::diagnostic_at(
        trace::LogLevel::Warn,
        format!("Erika audio output stopped making progress at EOF, generation={generation}"),
    );
    false
}

impl Player {
    pub(crate) fn audio_delivery_status(&self) -> AudioDeliveryStatus {
        let inner = self.inner.lock().expect("player mutex poisoned");
        let generation = inner.playback_generation;
        let sequence = inner.playback_command_sequence;
        let playing = inner.state == PlayerState::Playing;
        AudioDeliveryStatus {
            generation,
            sequence,
            playing,
            finishing: playing
                && inner
                    .audio_drain
                    .as_ref()
                    .is_some_and(|d| d.waiting(generation, sequence)),
            video_selected: inner.track_selection.video.is_some(),
        }
    }

    pub(crate) fn report_audio_drain(
        &self,
        status: AudioDeliveryStatus,
        read_frames: u64,
        finished: bool,
        now: Instant,
    ) {
        let mut inner = self.inner.lock().expect("player mutex poisoned");
        if inner.playback_generation != status.generation
            || inner.playback_command_sequence != status.sequence
            || inner.state != PlayerState::Playing
        {
            return;
        }
        let Some(drain) = inner
            .audio_drain
            .as_mut()
            .filter(|d| d.waiting(status.generation, status.sequence))
        else {
            return;
        };
        if finished {
            *drain = AudioDrain::default();
        } else if let Some(pending) = &mut drain.pending
            && pending.read_frames != read_frames
        {
            pending.last_progress = now;
            pending.read_frames = read_frames;
        }
    }
}
