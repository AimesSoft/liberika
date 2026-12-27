//! Cache decoded text independently of bitmap planes and the playback clock.
//! ASS packets carrying their own track header are handled by CachedAssTrackRenderer.
use std::time::Duration;

use crate::overlay::OverlayViewport;
use crate::subtitle::{
    DecodedSubtitleFrame, LibassRenderConfig, LibassSubtitleRenderer, Result, SubtitleAssStyle,
    SubtitleBitmapSet, SubtitleError, SubtitleRenderOutput, SubtitleRenderRequest,
    SubtitleRenderer, SubtitleTextSegment, decoded_subtitle_frames_to_ass_script_with_style,
};

#[derive(Debug)]
struct TextCue {
    start: Option<Duration>,
    end: Option<Duration>,
    text: Vec<SubtitleTextSegment>,
}

impl TextCue {
    fn matches(&self, frame: &DecodedSubtitleFrame) -> bool {
        self.start == frame.start && self.end == frame.end && self.text == frame.text
    }
}

#[derive(Debug, Default)]
pub(super) struct CachedLibassTextRenderer {
    renderer: Option<LibassSubtitleRenderer>,
    style: Option<SubtitleAssStyle>,
    cues: Vec<TextCue>,
    plain: bool,
    refresh_at: Option<Duration>,
}

impl CachedLibassTextRenderer {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    #[cfg(test)]
    pub(super) fn is_initialized(&self) -> bool {
        self.renderer.is_some()
    }

    fn update_events(
        &mut self,
        pts: Duration,
        frames: &[&DecodedSubtitleFrame],
        style: &SubtitleAssStyle,
    ) -> Result<()> {
        let same_style = self.style.as_ref() == Some(style);
        if same_style
            && self.refresh_at.is_none_or(|end| pts < end)
            && self.cues.len() == frames.len()
            && self
                .cues
                .iter()
                .zip(frames)
                .all(|(cue, frame)| cue.matches(frame))
        {
            return Ok(());
        }

        let plain = frames.iter().all(|frame| !frame.has_ass_chunks());
        if plain {
            let mut renderer = match self.renderer.take() {
                Some(renderer) if self.plain && same_style => renderer,
                _ => LibassSubtitleRenderer::from_plain_text_style(style)?,
            };
            renderer.replace_plain_text(frames)?;
            self.renderer = Some(renderer);
            self.refresh_at = None;
        } else {
            // Headerless ASS can include full Dialogue lines with overrides
            // and their own timestamps. Preserve the existing script parser.
            let fallback_end = pts.saturating_add(Duration::from_secs(24 * 60 * 60));
            let script = decoded_subtitle_frames_to_ass_script_with_style(
                frames.iter().copied(),
                fallback_end,
                style,
            );
            self.renderer = script
                .map(|script| {
                    LibassSubtitleRenderer::from_ass_script_with_style_and_fonts(
                        script,
                        LibassRenderConfig::default(),
                        &style.style,
                        style.memory_fonts.clone(),
                    )
                })
                .transpose()?;
            // ASS rounds timestamps to centiseconds. Refresh before an open
            // cue reaches its synthetic end, even during a multi-day stream.
            self.refresh_at = frames
                .iter()
                .any(|frame| frame.end.is_none())
                .then(|| fallback_end.saturating_sub(Duration::from_secs(1)));
        }
        self.plain = plain;
        if !same_style {
            self.style = Some(style.clone());
        }
        self.cues.clear();
        self.cues.extend(frames.iter().map(|frame| TextCue {
            start: frame.start,
            end: frame.end,
            text: frame.text.clone(),
        }));
        Ok(())
    }

    pub(super) fn render(
        &mut self,
        pts: Duration,
        viewport: OverlayViewport,
        frames: &[&DecodedSubtitleFrame],
        style: &SubtitleAssStyle,
    ) -> Result<Option<SubtitleBitmapSet>> {
        if let Err(error) = self.update_events(pts, frames, style) {
            // A failed packet can leave only part of the current set loaded.
            self.clear();
            return Err(error);
        }
        let Some(renderer) = self.renderer.as_mut() else {
            return Ok(None);
        };
        renderer.set_override_font_scale(style.font_scale);
        renderer.set_play_res_height(style.play_res_height);
        renderer.set_style(&style.style);
        match renderer.render(SubtitleRenderRequest::new(
            pts,
            viewport.width,
            viewport.height,
        ))? {
            SubtitleRenderOutput::Alpha(bitmaps) => Ok(Some(bitmaps)),
            SubtitleRenderOutput::Rgba(_) => Err(SubtitleError::Libass(
                "libass renderer returned RGBA output".to_string(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subtitle::{SubtitleStyleConfig, SubtitleTextFormat};

    const SIZE: OverlayViewport = OverlayViewport {
        width: 960,
        height: 540,
    };

    fn cue(start: u64, end: Option<u64>, text: &str) -> DecodedSubtitleFrame {
        let mut frame = DecodedSubtitleFrame::new(
            2,
            Some(Duration::from_millis(start)),
            end.map(Duration::from_millis),
        );
        frame.push_text(SubtitleTextSegment::new(
            SubtitleTextFormat::PlainText,
            text,
        ));
        frame
    }

    fn render(
        cache: &mut CachedLibassTextRenderer,
        millis: u64,
        frames: &[&DecodedSubtitleFrame],
        style: &SubtitleAssStyle,
    ) -> SubtitleBitmapSet {
        cache
            .render(Duration::from_millis(millis), SIZE, frames, style)
            .unwrap()
            .expect("expected alpha output")
    }

    fn compare_script(
        cache: &mut CachedLibassTextRenderer,
        frames: &[&DecodedSubtitleFrame],
        style: &SubtitleAssStyle,
    ) {
        let pts = Duration::from_millis(1000);
        let script = decoded_subtitle_frames_to_ass_script_with_style(
            frames.iter().copied(),
            Duration::from_secs(30),
            style,
        )
        .unwrap();
        let mut reference = LibassSubtitleRenderer::from_ass_script_with_style_and_fonts(
            script,
            LibassRenderConfig::default(),
            &style.style,
            style.memory_fonts.clone(),
        )
        .unwrap();
        reference.set_override_font_scale(style.font_scale);
        reference.set_play_res_height(style.play_res_height);
        let SubtitleRenderOutput::Alpha(expected) = reference
            .render(SubtitleRenderRequest::new(pts, SIZE.width, SIZE.height))
            .unwrap()
        else {
            panic!("expected alpha output")
        };
        let actual = render(cache, 1000, frames, style);
        assert!(!expected.parts.is_empty());
        assert!(
            actual.parts == expected.parts,
            "packet and script rendered differently"
        );
    }

    #[test]
    fn open_text_survives_clock_updates_and_rewind_without_reloading_fonts() {
        let mut cache = CachedLibassTextRenderer::default();
        let line = cue(0, None, "An open subtitle");
        let style = SubtitleAssStyle::default();
        let first = render(&mut cache, 10, &[&line], &style);
        assert!(first.changed && !first.parts.is_empty());
        for now in [27, 55, 1_000, 86_400_050, 120] {
            let next = render(&mut cache, now, &[&line], &style);
            assert!(!next.changed, "unchanged line was invalidated at {now} ms");
            assert_eq!(next.pts, Duration::from_millis(now));
            assert!(next.parts == first.parts);
        }
        let updated = SubtitleAssStyle {
            memory_font_revision: 1,
            ..style
        };
        assert!(render(&mut cache, 200, &[&line], &updated).changed);
        cache.clear();
        assert!(render(&mut cache, 220, &[&line], &updated).changed);
    }

    #[test]
    fn plain_packets_match_script_pixels_across_replacements_and_overlap() {
        let mut cache = CachedLibassTextRenderer::default();
        let mut first = cue(0, Some(5_000), "One, two\nthree {4} \\ five.");
        first.push_text(SubtitleTextSegment::new(
            SubtitleTextFormat::PlainText,
            "同じ字幕",
        ));
        let next = cue(200, None, "New line");
        let replacement = cue(200, None, "Replacement");
        let mut style = SubtitleAssStyle::default();
        compare_script(&mut cache, &[&first], &style);
        compare_script(&mut cache, &[&first, &next], &style);
        compare_script(&mut cache, &[&next], &style);
        compare_script(&mut cache, &[&replacement], &style);
        style.style = SubtitleStyleConfig {
            bold: true,
            outline_width: 3.0,
            ..style.style
        };
        style.font_scale = 1.2;
        style.play_res_height = 720;
        compare_script(&mut cache, &[&replacement], &style);
    }

    #[test]
    fn headerless_dialogue_still_animates_between_plain_text_cues() {
        let mut cache = CachedLibassTextRenderer::default();
        let mut frame = cue(0, None, "plain");
        let style = SubtitleAssStyle::default();
        compare_script(&mut cache, &[&frame], &style);
        frame.text[0] = SubtitleTextSegment::new(
            SubtitleTextFormat::Ass,
            r"Dialogue: 0,0:00:00.00,0:00:04.00,Default,,0,0,0,,{\move(300,300,1100,300)}Moving",
        );
        let a = render(&mut cache, 300, &[&frame], &style);
        let b = render(&mut cache, 2700, &[&frame], &style);
        assert!(!a.parts.is_empty() && !b.parts.is_empty());
        assert_ne!(a.parts[0].placement.x, b.parts[0].placement.x);
        assert!(b.changed);
        let plain = cue(0, None, "Back to plain");
        compare_script(&mut cache, &[&plain], &style);
    }
}
