//! Frame-luminance statistics feeding the tone map's scene-adaptive pivot.
//!
//! mpv/libplacebo measure per-frame average/peak brightness on the GPU
//! (`--hdr-compute-peak`) and feed it to the tone-map curve, which is what
//! makes HDR10 (static-metadata-only) content behave like Dolby Vision's
//! per-frame L1. This module computes the same signals on the CPU for
//! software-decoded frames, sampling a sparse grid of rows/columns so a 4K
//! frame costs well under a millisecond, then smooths them with the same
//! IIR filter libplacebo uses (τ = smoothing_period).
//!
//! A PQ source already contains perceptual codes. The sampler uses only
//! the visible luma plane, with the decoded frame's range and bit packing.
//! Chroma subsampling has no effect on this measurement. Convert the smoothed
//! result to nits once per frame, after averaging in the encoded domain.

/// How many rows/columns of the frame are sampled (stride = dim / SAMPLES).
const SAMPLES: usize = 48;
/// libplacebo `pl_peak_detect_default_params.smoothing_period` (frames).
const SMOOTHING_PERIOD: f32 = 20.0;

const PQ_M1: f32 = 2610.0 / 4096.0 * 1.0 / 4.0;
const PQ_M2: f32 = 2523.0 / 4096.0 * 128.0;
const PQ_C1: f32 = 3424.0 / 4096.0;
const PQ_C2: f32 = 2413.0 / 4096.0 * 32.0;
const PQ_C3: f32 = 2392.0 / 4096.0 * 32.0;

/// One frame's measured luminance in PQ code (12-bit-ish precision).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameLumaStats {
    /// Mean luma in PQ code over the sampled grid.
    pub avg_pq: f32,
    /// Maximum sampled luma in PQ code.
    pub max_pq: f32,
}

/// Stateful IIR smoothing of the per-frame signals, mirroring libplacebo's
/// `update_peak_buf`: `state += coeff * (measured - state)` with
/// `coeff = 1 - exp(-1/smoothing_period)`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LumaSmoother {
    pub avg_pq: f32,
    pub max_pq: f32,
    /// 0 until the first frame is pushed.
    initialized: bool,
}

impl LumaSmoother {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold a frame's measurements into the running estimate and return the
    /// smoothed (avg, max) in PQ code.
    pub fn push(&mut self, measured: FrameLumaStats) -> (f32, f32) {
        let coeff = 1.0 - (-1.0 / SMOOTHING_PERIOD).exp();
        if !self.initialized {
            self.avg_pq = measured.avg_pq;
            self.max_pq = measured.max_pq;
            self.initialized = true;
        } else {
            self.avg_pq += coeff * (measured.avg_pq - self.avg_pq);
            self.max_pq += coeff * (measured.max_pq - self.max_pq);
        }
        (self.avg_pq, self.max_pq)
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Measure a strided, PQ-encoded luma plane on a sparse grid. The integer
/// codes are clamped to the legal range before summing. This gives the same
/// perceptual average as normalizing each code independently and avoids a
/// PQ EOTF/OETF round trip at every point.
pub fn measure_luma_plane_view(
    view: &crate::ffmpeg::LumaPlaneView<'_>,
    full_range: bool,
) -> Option<FrameLumaStats> {
    let w = view.width() as usize;
    let h = view.height() as usize;
    if w == 0 || h == 0 {
        return None;
    }
    let (black, span) = match (view.is_10bit(), full_range) {
        (true, true) => (0, 1023),
        (true, false) => (64, 876),
        (false, true) => (0, 255),
        (false, false) => (16, 219),
    };
    let x_step = (w / SAMPLES).max(1);
    let y_step = (h / SAMPLES).max(1);
    // Each axis contributes at most 2 * SAMPLES - 1 points, even on
    // frames just below 96 pixels. Their 10-bit sum fits in u32.
    let count = w.div_ceil(x_step) * h.div_ceil(y_step);
    let mut sum = 0u32;
    let mut peak = 0u16;
    let mut observe = |raw: u16| {
        let code = raw.saturating_sub(black).min(span);
        sum += u32::from(code);
        peak = peak.max(code);
    };
    for y in (0..h).step_by(y_step) {
        let row = view.row(y)?;
        if view.is_10bit() {
            for bytes in row.chunks_exact(2).step_by(x_step) {
                let raw = u16::from_le_bytes([bytes[0], bytes[1]]);
                observe(view.sample_layout().decode_10bit(raw)?);
            }
        } else {
            for &byte in row.iter().step_by(x_step) {
                observe(u16::from(byte));
            }
        }
    }
    Some(FrameLumaStats {
        avg_pq: sum as f32 / (count as f32 * f32::from(span)),
        max_pq: f32::from(peak) / f32::from(span),
    })
}

fn pq_eotf(code: f32) -> f32 {
    let p = code.clamp(0.0, 1.0).powf(1.0 / PQ_M2);
    let num = (p - PQ_C1).max(0.0);
    let den = (PQ_C2 - PQ_C3 * p).max(1e-9);
    (num / den).powf(1.0 / PQ_M1)
}

/// Convert a PQ code back to nits (for diagnostics and for feeding the
/// `tone_map_extra.y` scene-average slot, which expects nits).
pub fn pq_code_to_nits(code: f32) -> f32 {
    10000.0 * pq_eotf(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ffmpeg::LumaPlaneView;

    fn view(luma: &[u8], w: u32, h: u32, is_10bit: bool) -> LumaPlaneView<'_> {
        LumaPlaneView::from_packed(luma, w, h, is_10bit).unwrap()
    }

    #[test]
    fn nv12_black_frame_measures_near_zero() {
        let (w, h) = (1920_u32, 1080_u32);
        let luma = vec![0_u8; (w * h) as usize];
        let stats = measure_luma_plane_view(&view(&luma, w, h, false), true).unwrap();
        assert!(pq_code_to_nits(stats.avg_pq) < 0.5, "avg {}", stats.avg_pq);
        assert!(pq_code_to_nits(stats.max_pq) < 0.5, "max {}", stats.max_pq);
    }

    #[test]
    fn nv12_full_white_measures_ten_k_nits() {
        let (w, h) = (1920_u32, 1080_u32);
        let luma = vec![255_u8; (w * h) as usize];
        let stats = measure_luma_plane_view(&view(&luma, w, h, false), true).unwrap();
        assert!((pq_code_to_nits(stats.avg_pq) - 10000.0).abs() < 20.0);
        assert!((pq_code_to_nits(stats.max_pq) - 10000.0).abs() < 20.0);
    }

    #[test]
    fn p010_white_measures_ten_k_nits() {
        let (w, h) = (1920_u32, 1080_u32);
        let mut luma = Vec::with_capacity((w * h * 2) as usize);
        for _ in 0..(w * h) as usize {
            luma.extend_from_slice(&(1023_u16 << 6).to_le_bytes());
        }
        let stats = measure_luma_plane_view(&view(&luma, w, h, true), true).unwrap();
        assert!((pq_code_to_nits(stats.avg_pq) - 10000.0).abs() < 20.0);
    }

    #[test]
    fn yuv420p10le_white_measures_ten_k_nits() {
        // Software Main10 packs the 10-bit code in bits [9:0], not P010's
        // [15:6]. Measuring a full-range white plane as P010 would yield
        // sample 15 and a near-black scene average.
        let (w, h) = (1920_u32, 1080_u32);
        let mut luma = Vec::with_capacity((w * h * 2) as usize);
        for _ in 0..(w * h) as usize {
            luma.extend_from_slice(&1023_u16.to_le_bytes());
        }
        let packed = LumaPlaneView::from_packed_with_layout(
            &luma,
            w,
            h,
            crate::ffmpeg::LumaSampleLayout::Packed10,
        )
        .unwrap();
        let stats = measure_luma_plane_view(&packed, true).unwrap();
        assert!(
            (pq_code_to_nits(stats.avg_pq) - 10000.0).abs() < 20.0,
            "avg {}",
            stats.avg_pq
        );
    }

    #[test]
    fn yuv420p10le_limited_white_hits_ten_k_nits() {
        // Limited-range white (940) must expand to the code peak, not be
        // crushed by a mistaken >> 6.
        let (w, h) = (64_u32, 64_u32);
        let mut luma = Vec::with_capacity((w * h * 2) as usize);
        for _ in 0..(w * h) as usize {
            luma.extend_from_slice(&940_u16.to_le_bytes());
        }
        let packed = LumaPlaneView::from_packed_with_layout(
            &luma,
            w,
            h,
            crate::ffmpeg::LumaSampleLayout::Packed10,
        )
        .unwrap();
        let stats = measure_luma_plane_view(&packed, false).unwrap();
        assert!(
            (pq_code_to_nits(stats.avg_pq) - 10000.0).abs() < 20.0,
            "avg {}",
            stats.avg_pq
        );
    }

    #[test]
    fn strided_rows_measure_like_packed_rows() {
        // A stride larger than the visible row (decoder alignment padding)
        // must not change the measurement.
        let (w, h) = (64_u32, 48_u32);
        let row_bytes = w as usize;
        let stride = row_bytes + 64;
        let mut padded = vec![255_u8; stride * h as usize]; // padding bright
        for y in 0..h as usize {
            for x in 0..row_bytes {
                padded[y * stride + x] = 16;
            }
        }
        let strided_view = LumaPlaneView::from_strided(&padded, stride, w, h, false);
        // Same visible samples, tightly packed.
        let packed: Vec<u8> = (0..h as usize)
            .flat_map(|y| padded[y * stride..y * stride + row_bytes].to_vec())
            .collect();
        let strided = measure_luma_plane_view(&strided_view, true).unwrap();
        let packed_stats = measure_luma_plane_view(&view(&packed, w, h, false), true).unwrap();
        assert!((strided.avg_pq - packed_stats.avg_pq).abs() < 1e-6);
        assert!((strided.max_pq - packed_stats.max_pq).abs() < 1e-6);
        assert!(
            pq_code_to_nits(strided.max_pq) < 100.0,
            "padding leaked: {}",
            pq_code_to_nits(strided.max_pq)
        );
    }

    #[test]
    fn bright_highlights_raise_the_peak_but_not_the_mean() {
        let (w, h) = (1920_u32, 1080_u32);
        // Mostly dim (16/255) with a small bright region (255).
        let mut luma = vec![16_u8; (w * h) as usize];
        for y in (h / 4)..(h / 2) {
            for x in (w / 4)..(w / 2) {
                luma[(y * w + x) as usize] = 255;
            }
        }
        let stats = measure_luma_plane_view(&view(&luma, w, h, false), true).unwrap();
        let avg = pq_code_to_nits(stats.avg_pq);
        let max = pq_code_to_nits(stats.max_pq);
        assert!(avg < 100.0, "avg {avg}");
        assert!(max > 9000.0, "max {max}");
    }

    #[test]
    fn limited_range_black_and_white_hit_the_code_ends() {
        // HDR10 streams are normally limited (TV) range: 64 is the 10-bit PQ
        // black code and 940 is the 10 000-nit code, so measuring them as full
        // range would lift black and compress highlights.
        let (w, h) = (1920_u32, 1080_u32);
        let mut black = Vec::with_capacity((w * h * 2) as usize);
        for _ in 0..(w * h) as usize {
            black.extend_from_slice(&(64_u16 << 6).to_le_bytes());
        }
        let stats = measure_luma_plane_view(&view(&black, w, h, true), false).unwrap();
        assert!(
            pq_code_to_nits(stats.avg_pq) < 0.5,
            "avg {} -> {} nits",
            stats.avg_pq,
            pq_code_to_nits(stats.avg_pq)
        );

        let mut white = Vec::with_capacity((w * h * 2) as usize);
        for _ in 0..(w * h) as usize {
            white.extend_from_slice(&(940_u16 << 6).to_le_bytes());
        }
        let stats = measure_luma_plane_view(&view(&white, w, h, true), false).unwrap();
        assert!(
            (pq_code_to_nits(stats.max_pq) - 10000.0).abs() < 20.0,
            "limited-range white should reach 10 k nits: {}",
            pq_code_to_nits(stats.max_pq)
        );
    }

    #[test]
    fn limited_range_mid_gray_matches_the_shader_expansion() {
        // 10-bit limited-range 512 expands to (512 - 64) / 876, the same
        // normalization `expand_ycbcr_range` applies in the video shaders.
        let (w, h) = (16_u32, 16_u32);
        let mut luma = Vec::with_capacity((w * h * 2) as usize);
        for _ in 0..(w * h) as usize {
            luma.extend_from_slice(&(512_u16 << 6).to_le_bytes());
        }
        let stats = measure_luma_plane_view(&view(&luma, w, h, true), false).unwrap();
        let expected = (512.0 - 64.0) / 876.0;
        assert_eq!(stats.avg_pq, expected);
        // The full-range reading is visibly different, so the range matters.
        let full = measure_luma_plane_view(&view(&luma, w, h, true), true).unwrap();
        assert!((full.avg_pq - stats.avg_pq).abs() > 1e-3);
    }

    #[test]
    fn every_legal_and_out_of_range_code_is_clamped_before_averaging() {
        use crate::ffmpeg::LumaSampleLayout::{P010, Packed10, U8};
        for (layout, max, black, white) in [
            (U8, 255u16, 16, 235),
            (Packed10, 1023, 64, 940),
            (P010, 1023, 64, 940),
        ] {
            for code in 0..=max {
                let mut bytes = Vec::new();
                for value in [0, code, max] {
                    match layout {
                        U8 => bytes.push(value as u8),
                        Packed10 => bytes.extend_from_slice(&(value | 0xfc00).to_le_bytes()),
                        P010 => bytes.extend_from_slice(&((value << 6) | 63).to_le_bytes()),
                    }
                }
                for (full, lo, hi) in [(false, black, white), (true, 0, max)] {
                    let view =
                        LumaPlaneView::from_packed_with_layout(&bytes, 3, 1, layout).unwrap();
                    let stats = measure_luma_plane_view(&view, full).unwrap();
                    let normalized = (code as f64 - lo as f64) / (hi - lo) as f64;
                    let expected = (1.0 + normalized.clamp(0.0, 1.0)) / 3.0;
                    assert_eq!(stats.avg_pq, expected as f32);
                    assert_eq!(stats.max_pq, 1.0);
                }
            }
        }
    }

    #[test]
    fn hevc_422_scene_statistics_follow_the_two_decoded_ramps() {
        for (i, frame) in crate::ffmpeg::Frame::test_hevc_422()
            .into_iter()
            .enumerate()
        {
            let plane = frame.luma_plane_view().unwrap();
            assert_eq!(
                plane.sample_layout(),
                crate::ffmpeg::LumaSampleLayout::Packed10
            );
            let measured = measure_luma_plane_view(&plane, false).unwrap();
            // The 64x48 fixture samples every pixel. Its gradient above
            // limited black is x + 4*y + 256*frame_index.
            let offset = 256.0 * i as f32;
            assert_eq!(measured.avg_pq, (31.5 + 4.0 * 23.5 + offset) / 876.0);
            assert_eq!(measured.max_pq, (63.0 + 4.0 * 47.0 + offset) / 876.0);
        }
    }

    #[test]
    fn smoother_converges_and_tracks_step() {
        let mut smoother = LumaSmoother::new();
        let dim = FrameLumaStats {
            avg_pq: 0.2,
            max_pq: 0.5,
        };
        // First sample initializes directly.
        let (avg, max) = smoother.push(dim);
        assert_eq!(avg, 0.2);
        assert_eq!(max, 0.5);
        // A sustained new level converges asymptotically (τ=20).
        let bright = FrameLumaStats {
            avg_pq: 0.6,
            max_pq: 0.9,
        };
        let mut last = 0.0_f32;
        for _ in 0..300 {
            let (avg, _) = smoother.push(bright);
            last = avg;
        }
        assert!((last - 0.6).abs() < 0.01, "converged avg {last}");
        // A single bright frame only nudges the estimate a little.
        let mut s2 = LumaSmoother::new();
        s2.push(dim);
        s2.push(bright);
        let (avg, max) = (s2.avg_pq, s2.max_pq);
        assert!(avg < 0.25 && avg > 0.2, "avg {avg}");
        assert!(max < 0.55 && max > 0.5, "max {max}");
    }

    #[test]
    fn reset_clears_state() {
        let mut smoother = LumaSmoother::new();
        smoother.push(FrameLumaStats {
            avg_pq: 0.8,
            max_pq: 0.9,
        });
        smoother.reset();
        assert_eq!(smoother, LumaSmoother::default());
    }
}

#[test]
#[ignore = "scene-luminance sampling on a software-decoded 4K PQ frame"]
fn bench_luma_sampling() {
    use crate::ffmpeg::Frame;
    use std::hint::black_box;
    use std::time::Instant;
    for (name, format) in Frame::TEST_420_FORMATS {
        let input = Frame::test_420_frame(format, 3840, 2160);
        let view = input.luma_plane_view().unwrap();
        let mut timings = Vec::new();
        for batch in 0..48 {
            let start = Instant::now();
            for _ in 0..100 {
                black_box(measure_luma_plane_view(black_box(&view), black_box(false)).unwrap());
            }
            if batch >= 8 {
                timings.push(start.elapsed() / 100);
            }
        }
        timings.sort_unstable();
        eprintln!("luma {name} median {:?} p95 {:?}", timings[20], timings[38]);
    }
}
