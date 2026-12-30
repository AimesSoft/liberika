use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use super::{AudioPushResult, AudioRingBufferStats, apply_volume_ramp, normalize_volume};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PcmSpscPushResult {
    pub input_offset_frames: usize,
    pub accepted_frames: usize,
    pub dropped_frames: usize,
}

/// A bounded single-producer/single-consumer interleaved PCM ring.
///
/// One control thread publishes (or clears) whole blocks. One audio callback
/// copies at most two spans per read. Only the producer may evict unread
/// frames, and always from the front. The consumer commits a copy by
/// advancing the same monotonic read cursor and discards any prefix revoked
/// during the copy. Atomic samples allow a racing overwrite without a data
/// race, a lock, a retry loop or per-frame version tags.
///
/// Samples are stored at source gain. Volume is applied on the consumer side
/// as a per-callback linear ramp from the last applied gain to the current
/// target, so a control-thread volume step neither rewrites queued slots nor
/// produces an audible discontinuity (zipper noise).
pub(crate) struct PcmSpscRing {
    capacity_frames: usize,
    channels: usize,
    samples: Box<[AtomicU32]>,
    read_position: AtomicU64,
    write_position: AtomicU64,
    written_frames: AtomicU64,
    read_frames: AtomicU64,
    dropped_frames: AtomicU64,
    underflow_frames: AtomicU64,
    target_volume: AtomicU32,
    // Only the single consumer reads and writes this between its callbacks.
    last_applied_volume: AtomicU32,
}

// The Android and HarmonyOS audio paths call all of it; tests build it on
// every platform.
#[cfg_attr(not(any(target_os = "android", target_env = "ohos")), allow(dead_code))]
impl PcmSpscRing {
    pub(crate) fn new(capacity_frames: usize, channels: usize) -> Option<Self> {
        if capacity_frames == 0 || channels == 0 {
            return None;
        }
        let sample_capacity = capacity_frames.checked_mul(channels)?;
        let mut samples = Vec::new();
        samples.try_reserve_exact(sample_capacity).ok()?;
        samples.resize_with(sample_capacity, || AtomicU32::new(0.0f32.to_bits()));
        Some(Self {
            capacity_frames,
            channels,
            samples: samples.into_boxed_slice(),
            read_position: AtomicU64::new(0),
            write_position: AtomicU64::new(0),
            written_frames: AtomicU64::new(0),
            read_frames: AtomicU64::new(0),
            dropped_frames: AtomicU64::new(0),
            underflow_frames: AtomicU64::new(0),
            target_volume: AtomicU32::new(1.0f32.to_bits()),
            last_applied_volume: AtomicU32::new(1.0f32.to_bits()),
        })
    }

    pub(crate) fn channels(&self) -> usize {
        self.channels
    }

    pub(crate) fn read_position(&self) -> u64 {
        self.read_position.load(Ordering::Acquire)
    }

    fn spans(&self, position: u64, frames: usize) -> (&[AtomicU32], &[AtomicU32]) {
        debug_assert!(frames <= self.capacity_frames);
        // Reduce before narrowing. At 48 kHz a u32 frame index wraps in <25 h.
        let start = (position % self.capacity_frames as u64) as usize * self.channels;
        let length = frames * self.channels;
        let first = length.min(self.samples.len() - start);
        (
            &self.samples[start..start + first],
            &self.samples[..length - first],
        )
    }

    pub(crate) fn push_interleaved(
        &self,
        input: &[f32],
        drop_oldest_on_overflow: bool,
    ) -> PcmSpscPushResult {
        let original_frames = input.len() / self.channels;
        let mut input_offset_frames = 0usize;
        let mut candidate_frames = original_frames;
        if candidate_frames > self.capacity_frames {
            if drop_oldest_on_overflow {
                input_offset_frames = candidate_frames - self.capacity_frames;
            }
            candidate_frames = self.capacity_frames;
        }

        let write = self.write_position.load(Ordering::Relaxed);
        let mut dropped_queued_frames = 0usize;
        let accepted_frames = if drop_oldest_on_overflow {
            let minimum_read = write
                .saturating_add(candidate_frames as u64)
                .saturating_sub(self.capacity_frames as u64);
            let previous_read = self.read_position.fetch_max(minimum_read, Ordering::AcqRel);
            dropped_queued_frames = minimum_read.saturating_sub(previous_read) as usize;
            candidate_frames
        } else {
            let read = self.read_position.load(Ordering::Acquire).min(write);
            let queued = write.saturating_sub(read).min(self.capacity_frames as u64) as usize;
            candidate_frames.min(self.capacity_frames.saturating_sub(queued))
        };

        let (front, back) = self.spans(write, accepted_frames);
        let input = &input[input_offset_frames * self.channels..];
        // A slot is only reused after the read cursor has passed it. Publish
        // that fact before any replacement sample, including after clear().
        // Paired with the acquire fence following the consumer's loads.
        fence(Ordering::Release);
        for (slot, sample) in front.iter().zip(input) {
            slot.store(sample.to_bits(), Ordering::Relaxed);
        }
        for (slot, sample) in back.iter().zip(&input[front.len()..]) {
            slot.store(sample.to_bits(), Ordering::Relaxed);
        }
        self.write_position.store(
            write.saturating_add(accepted_frames as u64),
            Ordering::Release,
        );

        let dropped_frames = original_frames
            .saturating_sub(accepted_frames)
            .saturating_add(dropped_queued_frames);
        self.written_frames
            .fetch_add(accepted_frames as u64, Ordering::Relaxed);
        self.dropped_frames
            .fetch_add(dropped_frames as u64, Ordering::Relaxed);

        PcmSpscPushResult {
            input_offset_frames,
            accepted_frames,
            dropped_frames,
        }
    }

    pub(crate) fn read_interleaved(&self, output: &mut [f32]) -> usize {
        let requested_frames = output.len() / self.channels;
        // Acquire the complete block before loading its samples.
        let write = self.write_position.load(Ordering::Acquire);
        let read = self.read_position.load(Ordering::Acquire);
        let available = write.saturating_sub(read).min(self.capacity_frames as u64) as usize;
        let frames = requested_frames.min(available);
        let valid_frames = if frames == 0 {
            0
        } else {
            let (front, back) = self.spans(read, frames);
            for (sample, slot) in output.iter_mut().zip(front) {
                *sample = f32::from_bits(slot.load(Ordering::Relaxed));
            }
            for (sample, slot) in output[front.len()..].iter_mut().zip(back) {
                *sample = f32::from_bits(slot.load(Ordering::Relaxed));
            }

            // If any load saw a replacement sample, fence-to-fence
            // synchronization makes its producer's read-cursor advance
            // happen before this fetch_max. The previous cursor tells us
            // exactly which whole frames to discard, across both spans.
            fence(Ordering::Acquire);
            let prior = self
                .read_position
                .fetch_max(read.saturating_add(frames as u64), Ordering::AcqRel);
            let revoked = prior.saturating_sub(read).min(frames as u64) as usize;
            if revoked != 0 {
                output.copy_within(revoked * self.channels..frames * self.channels, 0);
            }
            frames - revoked
        };
        output[valid_frames * self.channels..].fill(0.0);

        // Ramp from the previous callback's gain to the current target so a
        // control-thread volume step never lands as an audible discontinuity.
        let from = f32::from_bits(self.last_applied_volume.load(Ordering::Relaxed));
        let to = f32::from_bits(self.target_volume.load(Ordering::Relaxed));
        // Only the leading `valid_frames` carry ring data; the rest of the
        // buffer was zero-filled above and must not consume ramp progress.
        let reached = apply_volume_ramp(output, self.channels, from, to, valid_frames);
        self.last_applied_volume
            .store(reached.to_bits(), Ordering::Relaxed);

        let underflow_frames = requested_frames.saturating_sub(valid_frames);
        self.read_frames
            .fetch_add(valid_frames as u64, Ordering::Relaxed);
        self.underflow_frames
            .fetch_add(underflow_frames as u64, Ordering::Relaxed);
        valid_frames
    }

    pub(crate) fn clear(&self) {
        let write = self.write_position.load(Ordering::Acquire);
        self.read_position.fetch_max(write, Ordering::AcqRel);
    }

    /// Publishes a new gain target for the consumer-side ramp. Queued samples
    /// are left untouched; the next `read_interleaved` ramps toward the target
    /// without disturbing slots the realtime reader may be copying.
    pub(crate) fn set_volume(&self, volume: f32) {
        self.target_volume
            .store(normalize_volume(volume).to_bits(), Ordering::Relaxed);
    }

    /// Sets the gain target and the ramp origin together, so the next read
    /// applies `volume` as a constant instead of ramping toward it from the
    /// previous gain. Only call while the consumer is not running (for example
    /// when seeding a freshly created ring before the stream starts).
    pub(crate) fn snap_volume(&self, volume: f32) {
        let bits = normalize_volume(volume).to_bits();
        self.target_volume.store(bits, Ordering::Relaxed);
        self.last_applied_volume.store(bits, Ordering::Relaxed);
    }

    pub(crate) fn stats(&self) -> AudioRingBufferStats {
        self.snapshot().1
    }

    pub(super) fn snapshot(&self) -> (u64, AudioRingBufferStats) {
        let write = self.write_position.load(Ordering::Acquire);
        let read = self.read_position.load(Ordering::Acquire).min(write);
        let queued_frames = write.saturating_sub(read).min(self.capacity_frames as u64) as usize;
        (
            read,
            AudioRingBufferStats {
                queued_frames,
                queued_samples: queued_frames.saturating_mul(self.channels),
                written_frames: self.written_frames.load(Ordering::Relaxed),
                read_frames: self.read_frames.load(Ordering::Relaxed),
                dropped_frames: self.dropped_frames.load(Ordering::Relaxed),
                underflow_frames: self.underflow_frames.load(Ordering::Relaxed),
            },
        )
    }
}

impl From<PcmSpscPushResult> for AudioPushResult {
    fn from(value: PcmSpscPushResult) -> Self {
        Self {
            accepted_frames: value.accepted_frames,
            dropped_frames: value.dropped_frames,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;

    use super::*;

    #[test]
    fn oversized_and_partial_blocks_apply_one_policy_to_complete_frames() {
        let ring = PcmSpscRing::new(3, 2).unwrap();
        ring.push_interleaved(&[1.0, -1.0, 2.0, -2.0], true);
        let pushed =
            ring.push_interleaved(&[3.0, -3.0, 4.0, -4.0, 5.0, -5.0, 6.0, -6.0, 99.0], true);
        assert_eq!(pushed.input_offset_frames, 1);
        assert_eq!(pushed.dropped_frames, 3);
        let mut output = [9.0; 5];
        assert_eq!(ring.read_interleaved(&mut output), 2);
        assert_eq!(output, [4.0, -4.0, 5.0, -5.0, 0.0]);
        let pushed = ring.push_interleaved(&[7.0, -7.0, 8.0, -8.0, 9.0, -9.0, 10.0, -10.0], false);
        assert_eq!(pushed.input_offset_frames, 0);
        assert_eq!(pushed.accepted_frames, 2);
        assert_eq!(pushed.dropped_frames, 2);
        let mut output = [9.0; 8];
        assert_eq!(ring.read_interleaved(&mut output), 3);
        assert_eq!(output, [6.0, -6.0, 7.0, -7.0, 8.0, -8.0, 0.0, 0.0]);
    }

    #[test]
    fn positions_crossing_u32_and_the_end_of_the_ring_keep_their_order() {
        let ring = PcmSpscRing::new(5, 1).unwrap();
        let start = u64::from(u32::MAX) - 1;
        ring.write_position.store(start, Ordering::Release);
        ring.read_position.store(start, Ordering::Release);
        ring.push_interleaved(&[1.0, 2.0], true);
        ring.push_interleaved(&[3.0, 4.0, 5.0], true);
        let mut output = [0.0; 5];
        assert_eq!(ring.read_interleaved(&mut output), 5);
        assert_eq!(output, [1.0, 2.0, 3.0, 4.0, 5.0]);
        assert_eq!(ring.read_position(), start + 5);
        assert!(PcmSpscRing::new(usize::MAX, 1).is_none());
        assert!(PcmSpscRing::new(usize::MAX / 2, 4).is_none());
    }

    #[test]
    fn concurrent_batch_overwrites_keep_whole_fresh_frames_and_account_each_once() {
        const FRAMES: usize = 100_000;
        const CHANNELS: usize = 6;
        let ring = PcmSpscRing::new(41, CHANNELS).unwrap();
        thread::scope(|scope| {
            let writer = scope.spawn(|| {
                let mut block = [0.0; CHANNELS * 17];
                for begin in (0..FRAMES).step_by(17) {
                    let n = (FRAMES - begin).min(17) * CHANNELS;
                    for (offset, sample) in block[..n].iter_mut().enumerate() {
                        *sample = (begin * CHANNELS + offset + 1) as f32;
                    }
                    ring.push_interleaved(&block[..n], true);
                }
            });
            let mut prev = 0;
            let mut dst = [0.0; CHANNELS * 13 + 2];
            while !writer.is_finished() || ring.stats().queued_frames > 0 {
                let read = ring.read_interleaved(&mut dst);
                let (audible, tail) = dst.split_at(read * CHANNELS);
                assert!(tail.iter().all(|v| *v == 0.0));
                for frame in audible.chunks_exact(CHANNELS) {
                    let position = frame[0] as usize;
                    assert!(position > prev);
                    assert_eq!(position % CHANNELS, 1);
                    for (channel, &sample) in frame.iter().enumerate() {
                        assert_eq!(sample, (position + channel) as f32);
                    }
                    prev = position;
                }
                thread::yield_now();
            }
        });
        let stats = ring.stats();
        assert_eq!(stats.queued_frames, 0);
        assert_eq!(stats.read_frames + stats.dropped_frames, FRAMES as u64);
    }

    #[test]
    #[ignore = "measure preallocated mobile PCM callbacks and producer overflow"]
    fn bench_mobile_spsc_callbacks() {
        use std::{hint::black_box, time::Instant};
        for (channels, frames, overflow, iterations) in [
            (2, 128, false, 24_000),
            (2, 480, false, 16_000),
            (8, 480, false, 8_000),
            (2, 1024, true, 2_000),
            (6, 4800, true, 600),
        ] {
            let capacity = 12_000;
            let ring = PcmSpscRing::new(capacity, channels).unwrap();
            let warm = if overflow { capacity } else { frames + 17 };
            ring.push_interleaved(&vec![0.0; warm * channels], true);
            let src = vec![0.0; frames * channels];
            let mut dst = vec![0.0; src.len()];
            let start = Instant::now();
            for _ in 0..iterations {
                let written = ring.push_interleaved(black_box(&src), true);
                assert_eq!(written.accepted_frames, frames);
                if !overflow {
                    assert_eq!(ring.read_interleaved(&mut dst), frames);
                    black_box(&dst);
                }
            }
            let elapsed = start.elapsed();
            let stats = ring.stats();
            assert_eq!(stats.underflow_frames, 0);
            let total = stats.read_frames + stats.dropped_frames;
            assert_eq!(total, (frames * iterations) as u64);
            eprintln!(
                "spsc channels={channels} frames={frames} overflow={overflow} samples={} ns={:.1}",
                total * channels as u64,
                elapsed.as_secs_f64() * 1e9 / iterations as f64
            );
        }
    }

    #[test]
    fn ring_reads_interleaved_frames_and_zero_fills_underflow() {
        let ring = PcmSpscRing::new(4, 2).unwrap();
        // Seed both ramp endpoints so this test asserts steady-state
        // amplitudes rather than the transition slope.
        ring.snap_volume(0.5);
        let pushed = ring.push_interleaved(&[0.1, 0.2, 0.3, 0.4], true);
        let mut output = [1.0; 6];

        let read = ring.read_interleaved(&mut output);

        assert_eq!(pushed.accepted_frames, 2);
        assert_eq!(read, 2);
        assert_eq!(output, [0.05, 0.1, 0.15, 0.2, 0.0, 0.0]);
        assert_eq!(ring.stats().underflow_frames, 1);
    }

    #[test]
    fn ring_drops_oldest_complete_frames_on_overflow() {
        let ring = PcmSpscRing::new(2, 2).unwrap();
        ring.push_interleaved(&[1.0, 10.0, 2.0, 20.0], true);
        let pushed = ring.push_interleaved(&[3.0, 30.0], true);
        let mut output = [0.0; 4];

        ring.read_interleaved(&mut output);

        assert_eq!(pushed.dropped_frames, 1);
        assert_eq!(output, [2.0, 20.0, 3.0, 30.0]);
        assert_eq!(ring.stats().dropped_frames, 1);
    }

    #[test]
    fn concurrent_frames_are_never_torn_between_channels() {
        const FRAMES: u32 = 20_000;
        let ring = Arc::new(PcmSpscRing::new(64, 2).unwrap());
        let producer_ring = Arc::clone(&ring);
        let producer = thread::spawn(move || {
            for value in 1..=FRAMES {
                let sample = value as f32;
                producer_ring.push_interleaved(&[sample, -sample], true);
            }
        });

        let mut output = [0.0f32; 32];
        while !producer.is_finished() || ring.stats().queued_frames > 0 {
            ring.read_interleaved(&mut output);
            for pair in output.chunks_exact(2) {
                assert!(
                    pair == [0.0, 0.0] || pair[0] == -pair[1],
                    "torn stereo frame: {pair:?}"
                );
            }
            thread::yield_now();
        }
        producer.join().unwrap();
    }

    #[test]
    fn set_volume_leaves_queued_samples_untouched() {
        let ring = PcmSpscRing::new(2, 2).unwrap();
        ring.push_interleaved(&[1.0, -1.0, 0.5, -0.5], true);
        let cursor_before = (ring.read_position(), ring.stats());
        let samples_before: Vec<u32> = ring
            .samples
            .iter()
            .map(|sample| sample.load(Ordering::Relaxed))
            .collect();

        ring.set_volume(0.25);

        let cursor_after = (ring.read_position(), ring.stats());
        let samples_after: Vec<u32> = ring
            .samples
            .iter()
            .map(|sample| sample.load(Ordering::Relaxed))
            .collect();
        assert_eq!(cursor_before, cursor_after);
        assert_eq!(samples_before, samples_after);
        assert_eq!(
            f32::from_bits(ring.target_volume.load(Ordering::Relaxed)),
            0.25
        );
    }

    #[test]
    fn volume_step_ramps_across_the_next_read_and_then_holds() {
        let ring = PcmSpscRing::new(8, 1).unwrap();
        ring.push_interleaved(&[1.0; 8], true);

        ring.set_volume(0.5);
        let mut output = [0.0; 4];
        ring.read_interleaved(&mut output);

        // The first callback after the step ramps monotonically down to the
        // target instead of applying it as a discontinuity.
        assert_eq!(output, [0.875, 0.75, 0.625, 0.5]);

        // Subsequent callbacks apply the settled gain as a constant.
        ring.read_interleaved(&mut output);
        assert_eq!(output, [0.5, 0.5, 0.5, 0.5]);
    }
}
