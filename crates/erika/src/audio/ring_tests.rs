//! Compare a wrapped PCM queue to a frame-at-a-time reference.

use super::*;

#[derive(Default)]
struct Reference {
    frames: VecDeque<(Duration, Duration, Vec<f32>)>,
    last: Option<Duration>,
    stats: AudioRingBufferStats,
    fade_in: bool,
}

impl Reference {
    fn write(&mut self, frame: &PcmAudioFrame, config: AudioRingBufferConfig) -> AudioPushResult {
        let channels = frame.format.channels as usize;
        let count = frame.samples.len() / channels;
        let start = frame.pts.unwrap();
        let pts =
            |i| start + Duration::from_secs_f64(i as f64 / f64::from(frame.format.sample_rate));
        let fade_frames = if self.fade_in && count != 0 {
            self.fade_in = false;
            count.min(duration_to_frames(
                frame.format.sample_rate,
                UNDERFLOW_FADE_IN_DURATION,
            ))
        } else {
            0
        };
        let mut accepted_frames = 0;
        let mut dropped_frames = 0;
        for (i, samples) in frame.samples.chunks_exact(channels).enumerate() {
            if self.frames.len() == config.capacity_frames {
                dropped_frames += 1;
                if !config.drop_oldest_on_overflow || config.capacity_frames == 0 {
                    continue;
                }
                self.frames.pop_front();
            }
            let mut values = samples.to_vec();
            if i < fade_frames {
                for v in &mut values {
                    *v *= cosine_fade_weight(i, fade_frames);
                }
            }
            self.frames.push_back((pts(i), pts(i + 1), values));
            accepted_frames += 1;
        }
        // Input frames displaced by later frames of this same packet are
        // skipped before enqueue, so never count them as accepted.
        accepted_frames = accepted_frames.min(config.capacity_frames);
        assert!(accepted_frames <= count);
        self.stats.written_frames += accepted_frames as u64;
        self.stats.dropped_frames += dropped_frames as u64;
        AudioPushResult {
            accepted_frames,
            dropped_frames,
        }
    }

    fn read(&mut self, output: &mut [f32], channels: usize) -> AudioReadResult {
        let mut frames = 0;
        let mut underflow_frames = 0;
        output.fill(0.0);
        for chunk in output.chunks_exact_mut(channels) {
            if let Some((_, end, samples)) = self.frames.pop_front() {
                chunk.copy_from_slice(&samples);
                self.last = Some(end);
                frames += 1;
            } else {
                self.fade_in = true;
                underflow_frames += 1;
            }
        }
        self.stats.read_frames += frames as u64;
        self.stats.underflow_frames += underflow_frames as u64;
        AudioReadResult {
            frames,
            samples: frames * channels,
            underflow_frames,
        }
    }
}

#[test]
fn bulk_reads_and_overflow_match_individual_frames_in_wrapped_queues() {
    for channels in [1, 2, 6, 8] {
        let format = PcmFormat::f32_interleaved(44100, channels as u32);
        for capacity_frames in [0, 1, 7, 31, 128] {
            for drop_oldest_on_overflow in [false, true] {
                let config = AudioRingBufferConfig {
                    capacity_frames,
                    drop_oldest_on_overflow,
                };
                let mut ring = AudioRingBuffer::with_format(config, format).unwrap();
                let mut reference = Reference::default();
                let mut seed = 7_u32;
                for n in 0..320 {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    let frames = (seed as usize >> 8) % 47;
                    let len = frames * channels + (n % channels);
                    if n % 73 == 72 {
                        reference.last = None;
                        reference.fade_in = false;
                        reference.frames.clear();
                        ring.clear();
                    } else if seed >> 30 < 2 {
                        let frame = PcmAudioFrame {
                            format,
                            pts: Some(Duration::from_millis(n as u64 * 13)),
                            frames,
                            // Unique markers expose channel swaps, partial tails and
                            // wrong deque split points without requiring a device.
                            samples: (0..len).map(|i| (n * 1000 + i + 1) as f32).collect(),
                        };
                        let expected = reference.write(&frame, config);
                        assert_eq!(ring.push_frame(frame).unwrap(), expected);
                    } else {
                        let mut actual = vec![-1.0; len];
                        let mut expected = vec![-2.0; len];
                        assert_eq!(
                            ring.read_interleaved(&mut actual).unwrap(),
                            reference.read(&mut expected, channels)
                        );
                        assert_eq!(actual, expected);
                    }
                    reference.stats.queued_frames = reference.frames.len();
                    reference.stats.queued_samples = reference.frames.len() * channels;
                    assert_eq!(ring.stats(), reference.stats);
                    let pts = reference.frames.front().map(|f| f.0).or(reference.last);
                    assert_eq!(ring.clock_snapshot().media_time, pts);
                }
            }
        }
    }
}

#[test]
fn final_block_preserves_the_clock_with_a_partially_consumed_rate_segment() {
    let format = PcmFormat::f32_interleaved(48_000, 2);
    for rate in [0.5, 1.25, 2.0, 4.0] {
        let mut ring = AudioRingBuffer::new(AudioRingBufferConfig::default());
        ring.set_playback_rate(rate);
        let make = |frames| PcmAudioFrame {
            format,
            pts: Some(Duration::from_secs(7)),
            frames,
            samples: vec![0.0; 2 * frames],
        };
        ring.push_frame(make(8_640)).unwrap();
        let read = ring.read_interleaved(&mut [0.0; 960]).unwrap().frames;
        ring.finish_input();
        ring.finish_input();
        assert_eq!(
            ring.queued_frames() + read,
            (8_640.0 / rate).round() as usize
        );
        ring.read_interleaved(&mut vec![0.0; ring.queued_frames() * 2])
            .unwrap();
        assert_eq!(
            ring.clock_snapshot().media_time,
            Some(Duration::from_millis(7180))
        );
        ring.push_frame(make(80)).unwrap();
        ring.clear();
        ring.finish_input();
        assert_eq!(ring.queued_frames(), 0);
    }
}
