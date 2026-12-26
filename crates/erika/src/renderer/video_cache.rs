//! Admission policy for the optional pre-overlay, tone-mapped SDR image.
//! A private plane costs a full-resolution copy even on a miss. The clean
//! MAIN post-processing input, when present, is already free to reuse.

#[derive(Default)]
pub(super) struct FrameReuse {
    last: Option<u64>,
    new_frames: u16,
}

impl FrameReuse {
    /// Start with caching enabled to handle film cadence from the first
    /// frame. Bypass the private plane if fewer than two of the last 16
    /// presentations reused an upload. A single late tick cannot cause
    /// repeated reallocation during 60 fps playback on a 60 Hz screen.
    pub(super) fn prefer_private_plane(&mut self, token: u64) -> bool {
        let new = self.last.replace(token) != Some(token);
        self.new_frames = (self.new_frames << 1) | u16::from(new);
        self.new_frames.count_zeros() >= 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn film_and_half_rate_video_keep_the_first_frame_cached() {
        for rate in [24, 25, 30, 50] {
            let mut reuse = FrameReuse::default();
            for tick in 0..600 {
                assert!(reuse.prefer_private_plane(tick * rate / 60));
            }
        }
    }

    #[test]
    fn isolated_repeat_does_not_allocate_but_a_pause_restores_reuse() {
        let mut reuse = FrameReuse::default();
        for token in 0..100 {
            assert_eq!(reuse.prefer_private_plane(token), token < 14);
            if token == 30 || token == 75 {
                assert!(!reuse.prefer_private_plane(token));
            }
        }
        assert!(!reuse.prefer_private_plane(99));
        assert!(reuse.prefer_private_plane(99));
        for _ in 0..64 {
            assert!(reuse.prefer_private_plane(99));
        }
        for token in 100..120 {
            assert_eq!(reuse.prefer_private_plane(token), token < 114);
        }
    }
}
