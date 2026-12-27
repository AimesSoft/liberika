//! Shared rate conversion. At normal speed the original decoder allocation
//! passes straight through. No output queue or device mutex is needed here.

use soundtouch::{Setting, SoundTouch};

use super::timeline::Position;
use crate::ffmpeg::{PcmAudioFrame, PcmFormat};

const SOUNDTOUCH_USE_QUICKSEEK: i32 = 0;
const SOUNDTOUCH_SEQUENCE_MS: i32 = 0;
const SOUNDTOUCH_SEEK_WINDOW_MS: i32 = 0;
const SOUNDTOUCH_OVERLAP_MS: i32 = 8;
const SOUNDTOUCH_MIN_SAMPLE_RATE: u32 = 8_000;
const SOUNDTOUCH_MAX_SAMPLE_RATE: u32 = 192_000;
const SOUNDTOUCH_MAX_CHANNELS: u32 = 16;

#[derive(Debug)]
pub(crate) struct PreparedAudioFrame {
    pub(super) format: PcmFormat,
    pub(super) samples: Vec<f32>,
    pub(super) original_pts: Option<std::time::Duration>,
    pub(super) position: Option<Position>,
}

#[derive(Debug)]
pub(crate) struct AudioTempoStage {
    playback_rate: f64,
    tempo_processor: Option<AudioTempoProcessor>,
}

impl Default for AudioTempoStage {
    fn default() -> Self {
        Self {
            playback_rate: 1.0,
            tempo_processor: None,
        }
    }
}

impl AudioTempoStage {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn reset(&mut self) {
        self.tempo_processor = None;
    }

    pub(crate) fn set_playback_rate(&mut self, rate: f64) -> bool {
        let rate = normalize_playback_rate(rate);
        if (self.playback_rate - rate).abs() <= 0.001 {
            return false;
        }
        self.playback_rate = rate;
        self.reset();
        true
    }

    pub(crate) fn process(&mut self, frame: PcmAudioFrame) -> PreparedAudioFrame {
        let format = frame.format;
        let original_pts = frame.pts;
        let (samples, position) = self.prepare(frame);
        PreparedAudioFrame {
            format,
            samples,
            original_pts,
            position,
        }
    }

    fn prepare(&mut self, frame: PcmAudioFrame) -> (Vec<f32>, Option<Position>) {
        // Never reinterpret interleaved samples at a different channel count.
        if frame.format.channels == 0 || frame.format.channels > SOUNDTOUCH_MAX_CHANNELS {
            self.reset();
            return (frame.samples, frame.pts.map(|pts| Position::new(pts, 1.0)));
        }
        if (self.playback_rate - 1.0).abs() <= 0.001 {
            self.tempo_processor = None;
            return (frame.samples, frame.pts.map(|pts| Position::new(pts, 1.0)));
        }
        let format = frame.format;
        let processor = self
            .tempo_processor
            .get_or_insert_with(|| AudioTempoProcessor::new(format, self.playback_rate));
        if !processor.matches(format, self.playback_rate) {
            *processor = AudioTempoProcessor::new(format, self.playback_rate);
        }
        processor.process(frame)
    }

    /// Drain exactly once at natural EOF. Seek, stop and a new playback rate
    /// discard the old processor instead of emitting its delayed samples.
    pub(crate) fn finish(&mut self) -> Option<PreparedAudioFrame> {
        let mut tempo = self.tempo_processor.take()?;
        let expected = (tempo.input_frames as f64 / tempo.playback_rate).round() as u64;
        let pending = expected.saturating_sub(tempo.output_frames);
        if pending == 0 {
            return None;
        }
        tempo.processor.flush();
        let mut tail = Vec::new();
        tempo.receive_available_into(&mut tail);
        // SoundTouch can pad a final block with silence. Do not extend the
        // media or its clock beyond the decoded length.
        let count = usize::try_from(pending)
            .unwrap_or(usize::MAX)
            .saturating_mul(tempo.format.channels as usize);
        tail.truncate(count);
        Some(PreparedAudioFrame {
            format: tempo.format,
            samples: tail,
            original_pts: None,
            position: tempo.position,
        })
    }
}

#[derive(Debug)]
struct AudioTempoProcessor {
    format: PcmFormat,
    playback_rate: f64,
    processor: SoundTouch,
    position: Option<Position>,
    input_frames: u64,
    output_frames: u64,
    scratch: Vec<f32>,
}

impl AudioTempoProcessor {
    fn new(format: PcmFormat, playback_rate: f64) -> Self {
        let playback_rate = normalize_playback_rate(playback_rate);
        let mut processor = SoundTouch::new();
        processor
            .set_sample_rate(
                format
                    .sample_rate
                    .clamp(SOUNDTOUCH_MIN_SAMPLE_RATE, SOUNDTOUCH_MAX_SAMPLE_RATE),
            )
            .set_channels(format.channels.clamp(1, SOUNDTOUCH_MAX_CHANNELS))
            .set_tempo(playback_rate)
            .set_setting(Setting::UseQuickseek, SOUNDTOUCH_USE_QUICKSEEK)
            .set_setting(Setting::SequenceMs, SOUNDTOUCH_SEQUENCE_MS)
            .set_setting(Setting::SeekwindowMs, SOUNDTOUCH_SEEK_WINDOW_MS)
            .set_setting(Setting::OverlapMs, SOUNDTOUCH_OVERLAP_MS);
        Self {
            format,
            playback_rate,
            processor,
            position: None,
            input_frames: 0,
            output_frames: 0,
            scratch: Vec::new(),
        }
    }

    fn matches(&self, format: PcmFormat, playback_rate: f64) -> bool {
        self.format == format
            && (self.playback_rate - normalize_playback_rate(playback_rate)).abs() < 0.001
    }

    fn process(&mut self, mut frame: PcmAudioFrame) -> (Vec<f32>, Option<Position>) {
        let channels = self.format.channels.max(1) as usize;
        let input_frames = frame.samples.len() / channels;
        if input_frames == 0 {
            return (Vec::new(), None);
        }
        if self.position.is_none() {
            self.position = frame.pts.map(|pts| Position::new(pts, self.playback_rate));
        }
        self.processor.put_samples(&frame.samples, input_frames);
        self.input_frames = self.input_frames.saturating_add(input_frames as u64);
        // Reuse the decoder-owned allocation for the transformed output and
        // keep the SoundTouch scratch buffer on the producer.
        frame.samples.clear();
        self.receive_available_into(&mut frame.samples);
        let start = self.position;
        let output_frames = frame.samples.len() / channels;
        self.output_frames = self.output_frames.saturating_add(output_frames as u64);
        self.position = start.map(|p| p.advanced(output_frames));
        (frame.samples, start)
    }

    fn receive_available_into(&mut self, output: &mut Vec<f32>) {
        const OUTPUT_FRAMES: usize = 4096;
        let channels = self.format.channels.max(1) as usize;
        self.scratch.resize(OUTPUT_FRAMES * channels, 0.0);
        loop {
            let frames = self
                .processor
                .receive_samples(&mut self.scratch, OUTPUT_FRAMES);
            if frames == 0 {
                break;
            }
            let block = &mut self.scratch[..frames * channels];
            sanitize_pcm_samples(block);
            output.extend_from_slice(block);
            if frames < OUTPUT_FRAMES {
                break;
            }
        }
    }
}

pub(super) fn normalize_playback_rate(rate: f64) -> f64 {
    if rate.is_finite() && rate > 0.0 {
        rate.clamp(0.25, 16.0)
    } else {
        1.0
    }
}

fn sanitize_pcm_samples(samples: &mut [f32]) {
    for sample in samples {
        if sample.is_finite() {
            *sample = sample.clamp(-1.0, 1.0);
        } else {
            *sample = 0.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn tempo_processor_uses_high_quality_settings_and_clamps_sample_rate() {
        let processor = AudioTempoProcessor::new(PcmFormat::f32_interleaved(48_000, 2), 2.0);
        assert_eq!(processor.processor.get_setting(Setting::UseQuickseek), 0);
        assert_eq!(processor.processor.get_setting(Setting::SequenceMs), 0);
        assert_eq!(processor.processor.get_setting(Setting::SeekwindowMs), 0);
        assert_eq!(processor.processor.get_setting(Setting::OverlapMs), 8);

        // Sample rates outside SoundTouch's [8 kHz, 192 kHz] range must be
        // clamped rather than throwing across FFI.
        for sample_rate in [4_000, 384_000] {
            let format = PcmFormat::f32_interleaved(sample_rate, 2);
            let mut stage = AudioTempoStage::new();
            stage.set_playback_rate(1.5);
            let mut total_samples = 0usize;
            for idx in 0..32 {
                let prepared = stage.process(PcmAudioFrame {
                    format,
                    pts: Some(Duration::from_millis(idx * 20)),
                    frames: 1024,
                    samples: vec![0.25; 1024 * 2],
                });
                assert!(
                    prepared
                        .samples
                        .iter()
                        .all(|sample| sample.is_finite() && (-1.0..=1.0).contains(sample))
                );
                total_samples += prepared.samples.len();
            }
            assert!(total_samples > 0);
        }
    }

    #[test]
    fn tempo_output_sanitizer_clamps_overshoot_and_zeroes_non_finite() {
        let mut samples = [
            -1.5,
            -1.0,
            -0.25,
            0.0,
            0.5,
            1.0,
            1.75,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
        ];
        sanitize_pcm_samples(&mut samples);
        assert_eq!(
            samples,
            [-1.0, -1.0, -0.25, 0.0, 0.5, 1.0, 1.0, 0.0, 0.0, 0.0]
        );
    }
}
