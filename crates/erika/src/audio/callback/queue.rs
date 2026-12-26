//! Keep timestamps on the producer. The device callback only advances the
//! read cursor, including when the producer has to evict old PCM.

use std::sync::Arc;
use std::time::Duration;

use super::CallbackState;
use crate::audio::{
    AudioClockSnapshot, AudioError, AudioPushResult, AudioRingBufferConfig, AudioTempoStage,
    RecoverySignals, Result, spsc::PcmSpscRing, timeline::AudioTimeline,
};
use crate::ffmpeg::{PcmAudioFrame, PcmFormat};

pub(super) struct Queue {
    pub format: PcmFormat,
    pub callback: Arc<CallbackState>,
    drop_oldest: bool,
    processor: AudioTempoStage,
    pending_boundary_fade: bool,
    timeline: AudioTimeline,
    cursor: u64,
}

impl Queue {
    pub fn new(
        config: AudioRingBufferConfig,
        format: PcmFormat,
        signals: Arc<RecoverySignals>,
    ) -> Option<Self> {
        let ring = PcmSpscRing::new(config.capacity_frames, format.channels as usize)?;
        Some(Self {
            format,
            callback: Arc::new(CallbackState { ring, signals }),
            drop_oldest: config.drop_oldest_on_overflow,
            processor: AudioTempoStage::default(),
            pending_boundary_fade: false,
            timeline: AudioTimeline::default(),
            cursor: 0,
        })
    }

    pub fn set_playback_rate(&mut self, rate: f64) {
        // Already buffered segments retain the rate used to prepare them.
        // Already published samples are owned by the callback. Only fade in
        // the first nonempty new-rate block, including a short final flush.
        self.pending_boundary_fade |= self.processor.set_playback_rate(rate);
    }

    pub fn push(&mut self, frame: PcmAudioFrame) -> Result<AudioPushResult> {
        if frame.format != self.format {
            return Err(AudioError::FormatChanged {
                expected: self.format,
                actual: frame.format,
            });
        }
        let prepared = self.processor.process(frame);
        Ok(self.enqueue(prepared))
    }

    pub fn finish_input(&mut self) {
        if let Some(tail) = self.processor.finish() {
            self.enqueue(tail);
        }
    }

    fn enqueue(&mut self, mut frame: crate::audio::PreparedAudioFrame) -> AudioPushResult {
        let channels = self.format.channels as usize;
        let count = frame.samples.len() / channels;
        if count == 0 {
            return AudioPushResult {
                accepted_frames: 0,
                dropped_frames: 0,
            };
        }
        if self.pending_boundary_fade {
            self.pending_boundary_fade = false;
            let fade = crate::audio::duration_to_frames(
                self.format.sample_rate,
                crate::audio::RATE_CHANGE_CROSSFADE_DURATION,
            );
            crate::audio::apply_cosine_fade_in(&mut frame.samples, channels, count.min(fade));
        }
        let pushed = self
            .callback
            .ring
            .push_interleaved(&frame.samples, self.drop_oldest);
        self.timeline.push(
            frame
                .position
                .map(|p| p.advanced(pushed.input_offset_frames)),
            pushed.accepted_frames,
        );
        // Publication can race the callback. Append the corresponding time
        // span before pruning, even if it has already been played in full.
        self.consume_to(self.callback.ring.read_position());
        pushed.into()
    }

    fn consume_to(&mut self, read: u64) {
        // Between two producer updates the ring can have consumed at most
        // the previous contents plus the current accepted block.
        let frames = read.saturating_sub(self.cursor) as usize;
        self.timeline.consume(frames);
        self.cursor = read;
    }

    pub fn clock_snapshot(&mut self) -> AudioClockSnapshot {
        // A single cursor sample keeps the PTS and queue length consistent
        // even when a callback crosses a timestamp discontinuity.
        let (read, stats) = self.callback.ring.snapshot();
        self.consume_to(read);
        let rate = self.format.sample_rate;
        AudioClockSnapshot {
            media_time: self.timeline.media_time(rate),
            queued_duration: (rate != 0)
                .then(|| Duration::from_secs_f64(stats.queued_frames as f64 / f64::from(rate))),
            queued_frames: stats.queued_frames,
            read_frames: stats.read_frames,
            written_frames: stats.written_frames,
            underflow_frames: stats.underflow_frames,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "mobile PCM ingress including decoder-owned Vec and media clock"]
    fn bench_callback_ingress() {
        use super::*;
        use crate::ffmpeg::PcmAudioFrame;
        use std::{hint::black_box, time::Instant};
        for (channels, frames, iterations) in [
            (2, 128, 24000),
            (2, 480, 16000),
            (8, 480, 8000),
            (6, 1024, 4000),
        ] {
            let format = PcmFormat::f32_interleaved(48000, channels as u32);
            let mut queue = Queue::new(
                AudioRingBufferConfig {
                    capacity_frames: 12_000,
                    drop_oldest_on_overflow: true,
                },
                format,
                Arc::new(RecoverySignals::default()),
            )
            .unwrap();
            let mut output = vec![0.0; frames * channels];
            let start = Instant::now();
            for i in 0..iterations {
                let frame = black_box(PcmAudioFrame {
                    format,
                    pts: Some(Duration::from_millis(i)),
                    frames,
                    samples: vec![0.0; frames * channels],
                });
                let pushed = queue.push(frame).unwrap();
                assert_eq!(pushed.accepted_frames, frames);
                black_box(queue.clock_snapshot().media_time);
                assert_eq!(queue.callback.ring.read_interleaved(&mut output), frames);
                black_box(&output);
            }
            let elapsed = start.elapsed();
            let stats = queue.callback.ring.stats();
            assert_eq!(stats.underflow_frames, 0);
            eprintln!(
                "callback channels={channels} frames={frames} overflow=false samples={} ns={:.1}",
                stats.read_frames * channels as u64,
                elapsed.as_secs_f64() * 1e9 / iterations as f64
            );
        }
    }
}
