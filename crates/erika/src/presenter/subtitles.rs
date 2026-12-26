//! Subtitle handoff, timing and rasterization. Video uploads stage the
//! source size. A display tick renders at one clock sample, while captures
//! always use their own viewport and never borrow surface-sized masks.
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{PresenterRuntime, SubtitleTextNow, duration_label};
use crate::core::{PlayerSubtitleFrame, SubtitleLayout};
use crate::overlay::{OverlayFrame, OverlayViewport};
#[cfg(feature = "libass")]
use crate::subtitle::{
    AssTrackResources, LibassRenderConfig, LibassSubtitleRenderer, SubtitleBitmapSet,
    SubtitleError, SubtitleRenderOutput, SubtitleRenderRequest, SubtitleRenderer,
    SubtitleStyleConfig,
};
use crate::subtitle::{
    DecodedSubtitleFrame, SubtitleAssStyle, SubtitleRendererCore, SubtitleViewport,
    decoded_subtitle_frames_to_timeline,
};
use crate::trace;

#[cfg(feature = "libass")]
mod text;
#[cfg(feature = "libass")]
use text::CachedLibassTextRenderer;
#[cfg(test)]
mod tests;

// Only renderers that use immutable ownership pay for an Arc allocation.
// Public overlay/context APIs keep their borrowed Vec-based representation.
#[derive(Debug)]
pub(super) enum CurrentOverlay {
    Owned(OverlayFrame),
    /// Decoded picture subtitles need no new pixels until a cue begins or ends.
    Bitmaps {
        frame: OverlayFrame,
        until: Duration,
    },
    Shared(Arc<OverlayFrame>),
}

impl CurrentOverlay {
    fn new(frame: OverlayFrame, share: bool) -> Self {
        if share && frame.subtitle_planes.is_empty() && !frame.subtitle_alpha_planes.is_empty() {
            Self::Shared(Arc::new(frame))
        } else {
            Self::Owned(frame)
        }
    }

    fn advance_bitmaps(&mut self, pts: Duration, subtitle_time: Duration) -> bool {
        if let Self::Bitmaps { frame, until } = self
            && frame.pts <= pts
            && subtitle_time < *until
        {
            frame.pts = pts;
            frame.subtitle_changed = false;
            return true;
        }
        false
    }

    pub(super) fn shared_owner(&self) -> Option<&Arc<OverlayFrame>> {
        match self {
            Self::Shared(owner) => Some(owner),
            Self::Owned(_) | Self::Bitmaps { .. } => None,
        }
    }
}

impl std::ops::Deref for CurrentOverlay {
    type Target = OverlayFrame;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Owned(frame) | Self::Bitmaps { frame, .. } => frame,
            Self::Shared(owner) => owner,
        }
    }
}

impl PresenterRuntime {
    pub(super) fn pump_subtitles(&mut self) {
        loop {
            match self.subtitle_frames.try_recv() {
                Ok(frame) => {
                    if frame.generation != self.player.playback_generation() {
                        continue;
                    }
                    if subtitle_diag_enabled() {
                        eprintln!(
                            "[erika-subtitle-diag] stage=pump_subtitle gen={} track={} start={} end={} text_segments={} bitmap_planes={} empty={}",
                            frame.generation,
                            frame.frame.track_id,
                            duration_label(frame.frame.start),
                            duration_label(frame.frame.end),
                            frame.frame.text.len(),
                            frame.frame.bitmap.planes.len(),
                            frame.frame.is_empty(),
                        );
                    }
                    self.stats.decoded_subtitle_frames += 1;
                    self.subtitles.push(frame);
                    self.current_overlay = None;
                }
                Err(crossbeam_channel::TryRecvError::Empty) => break,
                Err(crossbeam_channel::TryRecvError::Disconnected) => break,
            }
        }
    }

    pub(super) fn stage_subtitle_viewport(&mut self, source: OverlayViewport) {
        // A pump can upload several frames, and a video PTS can run ahead
        // of the presentation clock. Rasterizing here would both waste work
        // and expire cues still visible at the final clock sample.
        if self.subtitle_resolution.source != Some(source) {
            self.current_overlay = None;
            self.subtitle_resolution.source = Some(source);
        }
        self.overlay_input_pending = true;
    }

    /// Advance cues even while paused when new packets or dimensions arrive.
    /// Headless hosts wait until a capture supplies the output dimensions.
    pub(super) fn sync_playback_overlay(&mut self, time_changed: bool) {
        let inputs_changed =
            std::mem::take(&mut self.overlay_input_pending) || self.current_overlay.is_none();
        if !(time_changed || inputs_changed) || self.current_surface_metrics.is_none() {
            return;
        }
        let Some(source) = self.subtitle_resolution.source else {
            return;
        };
        let pts = self.current_media_time;
        let subtitle_time = self.subtitle_time(pts);
        let reused = self
            .current_overlay
            .as_mut()
            .is_some_and(|overlay| overlay.advance_bitmaps(pts, subtitle_time));
        if !reused {
            self.current_overlay = None;
            let overlay = self.render_playback_overlay(pts, source);
            self.current_overlay = Some(self.retain_overlay(overlay));
        }
        if let Some(overlay) = self.current_overlay.as_deref() {
            if inputs_changed && !overlay.is_empty() {
                self.stats.overlay_frames += 1;
            }
            if subtitle_diag_enabled() {
                eprintln!(
                    "[erika-subtitle-diag] stage=clock_overlay player={} gen={} overlay_viewport={}x{} overlay={}",
                    duration_label(Some(pts)),
                    self.current_generation,
                    overlay.viewport.width,
                    overlay.viewport.height,
                    overlay_debug_summary(overlay),
                );
            }
        }
    }

    pub(super) fn refresh_current_overlay(&mut self) {
        if self.current_surface_metrics.is_none() {
            self.current_overlay = None;
            return;
        }
        let Some(source) = self.subtitle_resolution.source else {
            return;
        };
        let overlay = self.render_playback_overlay(self.current_media_time, source);
        self.current_overlay = Some(self.retain_overlay(overlay));
    }

    fn retain_overlay(&self, overlay: OverlayFrame) -> CurrentOverlay {
        if !overlay.subtitle_planes.is_empty()
            && overlay.subtitle_alpha_planes.is_empty()
            && !self.overlay.has_subtitles()
            && let Some(until) = self
                .subtitles
                .bitmap_deadline(self.subtitle_time(overlay.pts))
        {
            return CurrentOverlay::Bitmaps {
                frame: overlay,
                until,
            };
        }
        CurrentOverlay::new(overlay, self.renderer.prefers_shared_overlay())
    }

    fn render_playback_overlay(&mut self, pts: Duration, source: OverlayViewport) -> OverlayFrame {
        // Keep the decoded size in subtitle_resolution.source so switching
        // back to picture layout never inherits the surface aspect ratio.
        let source = match (self.subtitle_layout, self.current_surface_metrics) {
            (SubtitleLayout::Output, Some(metrics)) => {
                let (width, height) = metrics.physical_size();
                OverlayViewport::new(width, height)
            }
            _ => source,
        };
        let viewport = self.subtitle_resolution.viewport(source);
        let started = Instant::now();
        let mut overlay = self.overlay.render(pts, viewport);
        // Only the raster canvas is supersampled. User font sizes remain
        // relative to the selected, unscaled subtitle coordinate space.
        let subtitle_style = self.subtitle_ass_style(source);
        let subtitle_time = self.subtitle_time(pts);
        self.subtitles
            .append_to_overlay(subtitle_time, &mut overlay, &subtitle_style);
        if viewport != source
            && !overlay.subtitle_alpha_planes.is_empty()
            && self.subtitle_resolution.record(started.elapsed())
        {
            trace::diagnostic(
                serde_json::json!({
                    "event": "subtitle_resolution",
                    "stage": "budget_fallback",
                    "width": source.width,
                    "height": source.height,
                })
                .to_string(),
            );
        }
        overlay
    }

    fn subtitle_ass_style(&self, viewport: OverlayViewport) -> SubtitleAssStyle {
        SubtitleAssStyle {
            font_scale: self.subtitle_font_scale,
            play_res_width: viewport.width,
            play_res_height: viewport.height,
            style: self.subtitle_style.clone(),
            memory_fonts: self.subtitle_memory_fonts.selected.clone(),
            memory_font_revision: self.subtitle_memory_fonts.selection_generation,
        }
    }

    pub(super) fn capture_overlay(&mut self, width: u32, height: u32) -> OverlayFrame {
        let capture_overlay_viewport = OverlayViewport::new(width, height);
        let mut capture_overlay = self
            .overlay
            .render(self.current_media_time, capture_overlay_viewport);
        let subtitle_style = self.subtitle_ass_style(capture_overlay.viewport);
        let subtitle_time = self.subtitle_time(self.current_media_time);
        self.subtitles
            .append_to_overlay(subtitle_time, &mut capture_overlay, &subtitle_style);
        capture_overlay
    }
}

fn subtitle_is_active(frame: &PlayerSubtitleFrame, pts: Duration) -> bool {
    if frame.frame.is_empty() {
        return false;
    }
    if subtitle_start(frame).is_some_and(|start| pts < start) {
        return false;
    }
    if frame.frame.end.is_some_and(|end| pts >= end) {
        return false;
    }
    true
}

fn subtitle_start(frame: &PlayerSubtitleFrame) -> Option<Duration> {
    frame.frame.start.or(frame.pts)
}

#[derive(Debug, Default)]
pub(super) struct SubtitleFrameState {
    frames: Vec<PlayerSubtitleFrame>,
    /// The words of the text frames still current (ASS dialogue included,
    /// which the libass track takes out of [frames]).
    spoken: Vec<SubtitleTextNow>,
    /// A positive subtitle delay: frames are kept that much past their end.
    pub(super) lead: Duration,
    #[cfg(feature = "libass")]
    ass_renderer: CachedAssTrackRenderer,
    #[cfg(feature = "libass")]
    text_renderer: CachedLibassTextRenderer,
}

impl SubtitleFrameState {
    pub(super) fn clear(&mut self) {
        self.frames.clear();
        self.spoken.clear();
        #[cfg(feature = "libass")]
        {
            self.ass_renderer.clear();
            self.text_renderer.clear();
        }
    }

    pub(super) fn push(&mut self, frame: PlayerSubtitleFrame) {
        #[cfg(feature = "libass")]
        let mut frame = frame;
        let start = subtitle_start(&frame).unwrap_or(frame.media_time);
        self.retain_at(start.saturating_sub(self.lead));
        self.remember_words(&frame, start);
        if frame.frame.is_empty() {
            #[cfg(feature = "libass")]
            {
                self.ass_renderer.clear_track(frame.frame.track_id);
                self.text_renderer.clear();
            }
            self.frames
                .retain(|current| current.frame.track_id != frame.frame.track_id);
            return;
        }

        #[cfg(feature = "libass")]
        match self
            .ass_renderer
            .process_frame(&frame.frame, frame.generation)
        {
            Ok(true) => frame
                .frame
                .text
                .retain(|segment| segment.format != crate::subtitle::SubtitleTextFormat::Ass),
            Ok(false) => {}
            Err(error) => crate::trace::diagnostic(
                serde_json::json!({
                    "event": "subtitle_ass_track",
                    "stage": "chunk_rejected",
                    "trackId": frame.frame.track_id,
                    "generation": frame.generation,
                    "reason": error.to_string(),
                })
                .to_string(),
            ),
        }

        if frame.frame.is_empty() {
            return;
        }
        if frame.frame.end.is_none() {
            self.frames
                .retain(|current| current.frame.track_id != frame.frame.track_id);
        }
        self.frames.push(frame);
        self.frames
            .sort_by_key(|frame| subtitle_start(frame).unwrap_or(frame.media_time));
    }

    fn retain_at(&mut self, pts: Duration) {
        self.frames
            .retain(|frame| !frame.frame.is_empty() && frame.frame.end.is_none_or(|end| pts < end));
        self.spoken
            .retain(|cue| cue.end.is_none_or(|end| pts < end));
    }

    /// Keeps what [frame] says for `subtitleText`; an empty frame or an
    /// open-ended one ends what its track said before.
    fn remember_words(&mut self, frame: &PlayerSubtitleFrame, start: Duration) {
        let track_id = frame.frame.track_id;
        if frame.frame.is_empty() || frame.frame.end.is_none() {
            self.spoken.retain(|cue| cue.track_id != track_id);
        }
        let text = frame
            .frame
            .text
            .iter()
            .map(|segment| segment.display_text())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if text.is_empty() {
            return;
        }
        self.spoken.push(SubtitleTextNow {
            track_id,
            start,
            end: frame.frame.end,
            text,
        });
        self.spoken.sort_by_key(|cue| cue.start);
        // Bounded: a track that never ends its cues cannot grow this.
        if self.spoken.len() > 64 {
            let excess = self.spoken.len() - 64;
            self.spoken.drain(..excess);
        }
    }

    pub(super) fn spoken_at(&self, pts: Duration) -> Vec<SubtitleTextNow> {
        self.spoken
            .iter()
            .filter(|cue| cue.start <= pts && cue.end.is_none_or(|end| pts < end))
            .cloned()
            .collect()
    }

    /// Valid only while the decoded queue is unchanged. Incoming events
    /// invalidate the current overlay in pump_subtitles, and a delay, layout
    /// or surface change rasterizes a fresh overlay. ASS can animate between
    /// events, including when it produced no images at the previous tick.
    fn bitmap_deadline(&self, pts: Duration) -> Option<Duration> {
        #[cfg(feature = "libass")]
        if self.ass_renderer.renderer.is_some() {
            return None;
        }
        let mut until = Duration::MAX;
        for frame in &self.frames {
            if frame.frame.has_text() {
                return None;
            }
            if let Some(start) = subtitle_start(frame).filter(|start| *start > pts) {
                until = until.min(start);
            }
            if let Some(end) = frame.frame.end {
                until = until.min(end);
            }
        }
        Some(until)
    }

    fn append_to_overlay(
        &mut self,
        pts: Duration,
        overlay: &mut OverlayFrame,
        style: &SubtitleAssStyle,
    ) {
        self.retain_at(pts);
        let mut subtitle_changed = false;

        #[cfg(feature = "libass")]
        match self.ass_renderer.render(pts, overlay.viewport, style) {
            Ok(Some(bitmaps)) => {
                subtitle_changed |= bitmaps.changed;
                overlay.subtitle_alpha_planes.extend(bitmaps.parts);
            }
            Ok(None) => {}
            Err(error) => crate::trace::diagnostic(
                serde_json::json!({
                    "event": "subtitle_ass_track",
                    "stage": "render_failed",
                    "reason": error.to_string(),
                })
                .to_string(),
            ),
        }

        // The common case is one or two active lines. Borrow them so a
        // mixed text/bitmap frame never duplicates its images just for text.
        let mut text_frames = smallvec::SmallVec::<[&DecodedSubtitleFrame; 2]>::new();
        for frame in self
            .frames
            .iter()
            .filter(|frame| subtitle_is_active(frame, pts))
        {
            if frame.frame.has_text() {
                text_frames.push(&frame.frame);
            }
            if !frame.frame.bitmap.planes.is_empty() {
                overlay
                    .subtitle_planes
                    .extend(frame.frame.bitmap.planes.iter().cloned().map(|plane| {
                        if plane.canvas_width == 0 || plane.canvas_height == 0 {
                            plane.with_canvas(style.play_res_width, style.play_res_height)
                        } else {
                            plane
                        }
                    }));
                subtitle_changed = true;
            }
        }

        if !text_frames.is_empty() {
            #[cfg(feature = "libass")]
            match self
                .text_renderer
                .render(pts, overlay.viewport, &text_frames, style)
            {
                Ok(Some(bitmaps)) => {
                    subtitle_changed |= bitmaps.changed;
                    overlay.subtitle_alpha_planes.extend(bitmaps.parts);
                }
                Ok(None) => {}
                Err(error) => {
                    crate::trace::diagnostic(
                        serde_json::json!({
                            "event": "subtitle_text",
                            "stage": "render_failed",
                            "reason": error.to_string(),
                        })
                        .to_string(),
                    );
                    append_text_subtitles_debug(pts, overlay, &text_frames);
                    subtitle_changed = true;
                }
            }
            #[cfg(not(feature = "libass"))]
            {
                append_text_subtitles_debug(pts, overlay, &text_frames);
                subtitle_changed = true;
            }
        }

        overlay.subtitle_changed |= subtitle_changed;
    }
}

#[cfg(feature = "libass")]
#[derive(Debug, Default)]
struct CachedAssTrackRenderer {
    generation: u64,
    track_id: Option<i64>,
    resources: Option<Arc<AssTrackResources>>,
    renderer: Option<LibassSubtitleRenderer>,
    style: SubtitleStyleConfig,
    memory_font_revision: u64,
}

#[cfg(feature = "libass")]
impl CachedAssTrackRenderer {
    fn clear(&mut self) {
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.flush_events();
        }
        self.generation = 0;
        self.track_id = None;
        self.resources = None;
        self.renderer = None;
        self.memory_font_revision = 0;
    }

    fn clear_track(&mut self, track_id: i64) {
        if self.track_id == Some(track_id) {
            self.clear();
        }
    }

    fn process_frame(
        &mut self,
        frame: &DecodedSubtitleFrame,
        generation: u64,
    ) -> crate::subtitle::Result<bool> {
        if !frame.has_ass_chunks() {
            return Ok(false);
        }
        let resources = frame.ass_track.as_ref().ok_or_else(|| {
            SubtitleError::Libass("decoded ASS event has no track resources".to_string())
        })?;
        let resources_changed = self
            .resources
            .as_ref()
            .is_none_or(|current| !Arc::ptr_eq(current, resources));
        if self.generation != generation
            || self.track_id != Some(frame.track_id)
            || resources_changed
        {
            self.clear();
            self.renderer = Some(LibassSubtitleRenderer::from_ass_track_with_style(
                frame.track_id,
                resources,
                LibassRenderConfig::default(),
                &self.style,
            )?);
            self.generation = generation;
            self.track_id = Some(frame.track_id);
            self.resources = Some(resources.clone());
        }

        let renderer = self.renderer.as_mut().ok_or_else(|| {
            SubtitleError::Libass("ASS track renderer is unavailable".to_string())
        })?;
        let start = frame.start.unwrap_or(Duration::ZERO);
        for segment in frame
            .text
            .iter()
            .filter(|segment| segment.format == crate::subtitle::SubtitleTextFormat::Ass)
        {
            renderer.process_chunk(&segment.text, start, frame.end)?;
        }
        Ok(true)
    }

    fn render(
        &mut self,
        pts: Duration,
        viewport: OverlayViewport,
        style: &SubtitleAssStyle,
    ) -> crate::subtitle::Result<Option<SubtitleBitmapSet>> {
        if self.memory_font_revision != style.memory_font_revision {
            if let (Some(track_id), Some(resources)) = (self.track_id, self.resources.as_ref()) {
                let mut renderer = LibassSubtitleRenderer::from_ass_track_with_style_and_fonts(
                    track_id,
                    resources,
                    LibassRenderConfig::default(),
                    &style.style,
                    style.memory_fonts.clone(),
                )?;
                if let Some(current) = self.renderer.as_mut() {
                    current.transfer_chunks_to(&mut renderer)?;
                }
                self.renderer = Some(renderer);
            }
            self.memory_font_revision = style.memory_font_revision;
        }
        if self.style != style.style {
            self.style = style.style.clone();
        }
        let Some(renderer) = self.renderer.as_mut() else {
            return Ok(None);
        };
        renderer.set_play_res_height(style.play_res_height);
        renderer.set_style(&style.style);
        renderer.set_font_scale(style.font_scale);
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

fn append_text_subtitles_debug(
    pts: Duration,
    overlay: &mut OverlayFrame,
    frames: &[&DecodedSubtitleFrame],
) {
    let fallback_end = pts.saturating_add(Duration::from_secs(24 * 60 * 60));
    let timeline = decoded_subtitle_frames_to_timeline(frames.iter().copied(), fallback_end);
    let frame = SubtitleRendererCore::new_debug(timeline)
        .render(
            pts,
            SubtitleViewport::new(overlay.viewport.width, overlay.viewport.height),
        )
        .frame;
    overlay.subtitle_planes.extend(frame.planes);
}

fn subtitle_diag_enabled() -> bool {
    trace::env_flag("ERIKA_SUBTITLE_DIAG")
}

fn overlay_debug_summary(overlay: &OverlayFrame) -> String {
    let first_plane = overlay
        .subtitle_planes
        .first()
        .map(|plane| {
            let max_alpha = plane
                .rgba
                .chunks_exact(4)
                .map(|pixel| pixel[3])
                .max()
                .unwrap_or(0);
            format!(
                "first_rgba=x:{} y:{} w:{} h:{} max_a:{} bytes:{}",
                plane.x,
                plane.y,
                plane.width,
                plane.height,
                max_alpha,
                plane.rgba.len(),
            )
        })
        .unwrap_or_else(|| "first_rgba=none".to_string());
    let first_alpha = overlay
        .subtitle_alpha_planes
        .first()
        .map(|plane| {
            let max_alpha = plane.alpha.iter().copied().max().unwrap_or(0);
            format!(
                "first_alpha=x:{} y:{} w:{} h:{} max_a:{} bytes:{}",
                plane.placement.x,
                plane.placement.y,
                plane.placement.width,
                plane.placement.height,
                max_alpha,
                plane.alpha.len(),
            )
        })
        .unwrap_or_else(|| "first_alpha=none".to_string());
    format!(
        "viewport={}x{} rgba_planes={} alpha_planes={} changed={} {} {}",
        overlay.viewport.width,
        overlay.viewport.height,
        overlay.subtitle_planes.len(),
        overlay.subtitle_alpha_planes.len(),
        overlay.subtitle_changed,
        first_plane,
        first_alpha,
    )
}
