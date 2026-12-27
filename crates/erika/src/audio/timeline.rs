//! Map queued output frames to media time independently of callback size.
//! Keep offsets in whole output frames. Rounding a new timestamp at every
//! read accumulates error, especially when old frames are skipped one by one.

use std::{collections::VecDeque, time::Duration};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Position {
    origin: Duration,
    output_frames: u64,
    media_frames_per_output_frame: f64,
}

impl Position {
    pub(super) fn new(origin: Duration, playback_rate: f64) -> Self {
        Self {
            origin,
            output_frames: 0,
            media_frames_per_output_frame: playback_rate,
        }
    }

    pub(super) fn advanced(mut self, frames: usize) -> Self {
        self.output_frames = self.output_frames.saturating_add(frames as u64);
        self
    }

    fn time(self, sample_rate: u32) -> Duration {
        if sample_rate == 0 || self.output_frames == 0 {
            return self.origin;
        }
        let elapsed =
            self.output_frames as f64 * self.media_frames_per_output_frame / f64::from(sample_rate);
        self.origin
            .saturating_add(Duration::try_from_secs_f64(elapsed).unwrap_or(Duration::MAX))
    }
}

#[derive(Debug)]
struct Segment {
    position: Option<Position>,
    frames: usize,
}

#[derive(Debug, Default)]
pub(super) struct AudioTimeline {
    segments: VecDeque<Segment>,
    last_position: Option<Position>,
}

impl AudioTimeline {
    pub(super) fn clear(&mut self) {
        self.segments.clear();
        self.last_position = None;
    }

    pub(super) fn media_time(&self, sample_rate: u32) -> Option<Duration> {
        self.segments
            .front()
            .and_then(|s| s.position)
            .or(self.last_position)
            .map(|position| position.time(sample_rate))
    }

    pub(super) fn push(&mut self, position: Option<Position>, frames: usize) {
        if frames == 0 {
            return;
        }
        // Successive SoundTouch blocks can refer to the same point of
        // origin. Preserve exact discontinuities between decoder timestamps.
        if let Some(last) = self.segments.back_mut()
            && last.position.map(|p| p.advanced(last.frames)) == position
        {
            last.frames += frames;
        } else {
            self.segments.push_back(Segment { position, frames });
        }
    }

    pub(super) fn consume(&mut self, mut frames: usize) {
        while frames > 0 {
            let Some(front) = self.segments.front_mut() else {
                debug_assert_eq!(frames, 0, "PCM and timestamp queues disagree");
                break;
            };
            let consumed = frames.min(front.frames);
            if let Some(position) = &mut front.position {
                *position = position.advanced(consumed);
                self.last_position = Some(*position);
            }
            front.frames -= consumed;
            frames -= consumed;
            if front.frames == 0 {
                self.segments.pop_front();
            }
        }
    }

    pub(super) fn truncate(&mut self, mut frames: usize) {
        let mut keep = 0;
        for segment in &mut self.segments {
            if frames == 0 {
                break;
            }
            segment.frames = segment.frames.min(frames);
            frames -= segment.frames;
            keep += 1;
        }
        self.segments.truncate(keep);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trim_preserves_the_partially_consumed_origin_and_a_later_discontinuity() {
        let mut timeline = AudioTimeline::default();
        let pos = Position::new(Duration::from_secs(3), 1.75);
        timeline.push(Some(pos), 101);
        timeline.push(Some(pos.advanced(101)), 399);
        assert_eq!(timeline.segments.len(), 1);
        timeline.push(None, 32);
        timeline.push(Some(Position::new(Duration::from_secs(87), 1.0)), 10);
        timeline.consume(7);
        timeline.truncate(529);
        assert_eq!(timeline.segments.back().unwrap().frames, 4);
        timeline.consume(493);
        assert_eq!(
            timeline.media_time(44_100),
            Some(Duration::from_secs(3) + Duration::from_secs_f64(875.0 / 44100.0))
        );
        timeline.consume(32);
        assert_eq!(timeline.media_time(44_100), Some(Duration::from_secs(87)));
        timeline.consume(4);
        assert_eq!(
            timeline.media_time(44_100),
            Some(Duration::from_secs(87) + Duration::from_secs_f64(4.0 / 44100.0))
        );
        timeline.clear();
        assert_eq!(timeline.media_time(44_100), None);
    }

    #[test]
    fn large_positions_saturate_and_zero_rate_preserves_the_origin() {
        let start = Duration::MAX - Duration::from_millis(1);
        let pos = Position::new(start, 16.0).advanced(48000);
        assert_eq!(pos.time(48_000), Duration::MAX);
        assert_eq!(pos.time(0), start);
    }
}
