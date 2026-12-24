//! Browser comment windows, paint updates and renderer transfers.
use super::set;
use crate::danmaku::{
    DanmakuColor, DanmakuFontSelection, DanmakuItem, DanmakuLayoutConfig, DanmakuMode,
    DanmakuPresentation, DanmakuRenderPlan, DanmakuTimeline, DanmakuViewport, DfmLayoutEngine,
    DfmPreparedLayout,
};
use crate::font::SubtitleFontAttachment;
use js_sys::{Float32Array, Object, Uint8Array};
use std::{sync::Arc, time::Duration};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
pub struct WebDanmaku {
    timeline: DanmakuTimeline,
    engine: DfmLayoutEngine,
    prepared: Option<(Arc<DfmPreparedLayout>, DanmakuPresentation)>,
    config: DanmakuLayoutConfig,
    window: f64,
    viewport: Option<DanmakuViewport>,
    pending_size_at: Option<f64>,
    snapshots: FrameOutput,
    uploads: FrameOutput,
    size_deadline: Option<f64>,
    fonts: Vec<SubtitleFontAttachment>,
    font_generation: u64,
}

#[wasm_bindgen]
impl WebDanmaku {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Self {
        let config = DanmakuLayoutConfig::default();
        Self {
            timeline: DanmakuTimeline::default(),
            engine: DfmLayoutEngine::new(DanmakuTimeline::default(), config.clone()),
            config,
            prepared: None,
            window: -100.0,
            viewport: None,
            pending_size_at: None,
            snapshots: FrameOutput::default(),
            uploads: FrameOutput::default(),
            size_deadline: None,
            fonts: Vec::new(),
            font_generation: 0,
        }
    }
    pub fn load(&mut self, text: &str) -> Result<usize, JsValue> {
        let track =
            DanmakuTimeline::parse_auto(text).map_err(|e| JsValue::from_str(&e.to_string()))?;
        self.clear();
        self.timeline.append_layout_track(track);
        Ok(self.timeline.len())
    }
    /// Append a track without dropping the already mounted comments.
    pub fn append(&mut self, text: &str) -> Result<usize, JsValue> {
        let track =
            DanmakuTimeline::parse_auto(text).map_err(|e| JsValue::from_str(&e.to_string()))?;
        let count = track.len();
        if count > 0 {
            self.engine.release_window();
            self.prepared = None;
            self.timeline.append_layout_track(track);
        }
        Ok(count)
    }
    /// Show the viewer's own comment, bordered, in `color` (`0xRRGGBB`;
    /// white when omitted).
    pub fn send(&mut self, text: &str, seconds: f64, color: Option<u32>) -> Result<(), JsValue> {
        let Some(pts) = crate::danmaku::item_duration(seconds) else {
            return Ok(());
        };
        if text.trim().is_empty() {
            return Ok(());
        }
        let color = color.map_or(DanmakuColor::WHITE, |rgb| {
            DanmakuColor::rgb_u8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
        });
        self.engine.release_window();
        self.prepared = None;
        self.timeline
            .push(DanmakuItem {
                id: self.timeline.len() as u64 + 1,
                pts,
                text: text.into(),
                mode: DanmakuMode::Scroll,
                font_size: crate::danmaku::LIVE_SOURCE_FONT_SIZE,
                color,
                opacity: 1.0,
                is_self: true,
                special: None,
            })
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }
    pub fn add_font(&mut self, name: &str, data: &[u8]) -> Result<(), JsValue> {
        if data.len() > crate::font::MAX_MEMORY_SUBTITLE_FONT_BYTES {
            return Err("Font exceeds 32 MiB".into());
        }
        if self.fonts.iter().map(|f| f.data.len()).sum::<usize>() + data.len()
            > crate::font::MAX_MEMORY_SUBTITLE_FONT_TOTAL_BYTES
        {
            return Err("Fonts exceed 128 MiB".into());
        }
        self.fonts.push(SubtitleFontAttachment::new(
            name,
            None,
            Vec::new(),
            Arc::<[u8]>::from(data),
        ));
        self.font_generation += 1;
        self.engine.set_font_selection(DanmakuFontSelection::new(
            self.font_generation,
            self.fonts.clone(),
        ));
        self.prepared = None;
        Ok(())
    }
    pub fn configure(&mut self, json: &str, now_ms: f64) -> Result<(), JsValue> {
        let v: serde_json::Value =
            serde_json::from_str(json).map_err(|e| JsValue::from_str(&e.to_string()))?;
        let old = self.config.clone();
        for (key, slot) in [
            ("fontSize", &mut self.config.font_size),
            ("opacity", &mut self.config.opacity),
            ("area", &mut self.config.display_area),
            ("duration", &mut self.config.scroll_duration_seconds),
            ("speed", &mut self.config.scroll_speed_factor),
        ] {
            if let Some(n) = v.get(key).and_then(|n| n.as_f64()) {
                if n.is_finite() {
                    *slot = n as f32;
                }
            }
        }
        for (key, slot) in [
            ("enabled", &mut self.config.enabled),
            ("supersampling", &mut self.config.supersampling),
            ("blockTop", &mut self.config.block_top),
            ("blockBottom", &mut self.config.block_bottom),
            ("blockScroll", &mut self.config.block_scroll),
            ("mergeDuplicates", &mut self.config.merge_duplicates),
            ("randomColors", &mut self.config.random_colors),
        ] {
            if let Some(b) = v.get(key).and_then(|b| b.as_bool()) {
                *slot = b;
            }
        }
        if let Some(words) = v.get("blockWords").and_then(|value| value.as_array()) {
            self.config.block_words = words
                .iter()
                .filter_map(|entry| entry.as_str().map(str::to_owned))
                .collect();
        }
        self.config.font_size = self.config.font_size.clamp(1.0, 256.0);
        self.config.opacity = self.config.opacity.clamp(0.0, 1.0);
        self.config.scroll_duration_seconds = self.config.scroll_duration_seconds.clamp(1.0, 120.0);
        self.config.scroll_speed_factor = self.config.scroll_speed_factor.clamp(0.1, 10.0);
        if old == self.config {
            return Ok(());
        }
        if old.font_size != self.config.font_size {
            let deadline = *self.size_deadline.get_or_insert(now_ms + 500.0);
            self.pending_size_at = Some((now_ms + 120.0).min(deadline));
        }
        let mut paint = old.clone();
        paint.font_size = self.config.font_size;
        paint.opacity = self.config.opacity;
        paint.enabled = self.config.enabled;
        paint.random_colors = self.config.random_colors;
        if paint != self.config || (!old.enabled && self.config.enabled) {
            self.prepared = None;
            self.pending_size_at = None;
        }
        if let Some((layout, _)) = &mut self.prepared {
            Arc::make_mut(layout).apply_paint_config(&self.config);
        }
        Ok(())
    }
    pub fn clear(&mut self) {
        self.timeline = DanmakuTimeline::default();
        self.snapshots = FrameOutput::default();
        self.uploads = FrameOutput::default();
        self.reset();
    }
    pub fn reset(&mut self) {
        self.prepared = None;
        self.engine.clear_timeline();
    }
    /// Standalone snapshot. Geometry stays valid after subsequent calls.
    pub fn frame(
        &mut self,
        seconds: f64,
        width: u32,
        height: u32,
        scale: f32,
        now_ms: f64,
    ) -> Result<JsValue, JsValue> {
        self.output(seconds, width, height, scale, now_ms, false)
    }

    /// Synchronous renderer upload. Consume all geometry before calling this
    /// method again. Never transfer these arrays to a different worker.
    #[wasm_bindgen(js_name = frameForRenderer)]
    pub fn frame_for_renderer(
        &mut self,
        seconds: f64,
        width: u32,
        height: u32,
        scale: f32,
        now_ms: f64,
    ) -> Result<JsValue, JsValue> {
        self.output(seconds, width, height, scale, now_ms, true)
    }
}

impl WebDanmaku {
    fn output(
        &mut self,
        seconds: f64,
        width: u32,
        height: u32,
        scale: f32,
        now_ms: f64,
        reuse: bool,
    ) -> Result<JsValue, JsValue> {
        if !seconds.is_finite() || seconds < 0.0 {
            return Err("Invalid media time".into());
        }
        let media_time = Duration::try_from_secs_f64(seconds)
            .map_err(|_| JsValue::from_str("Media time exceeds supported range"))?;
        let viewport = DanmakuViewport::with_scale(width.min(8192), height.min(8192), scale);
        let size_due = self
            .pending_size_at
            .is_some_and(|deadline| now_ms >= deadline);
        if self.prepared.is_none()
            || self.viewport != Some(viewport)
            || size_due
            || seconds < self.window
            || seconds > self.window + 5.0
        {
            self.engine.set_config(self.config.clone());
            let end = media_time.saturating_add(Duration::from_secs(20));
            let window =
                self.timeline
                    .layout_window(media_time, end, self.engine.config(), viewport);
            self.engine.sync_timeline(&window);
            self.prepared = None;
            self.prepared = Some((
                Arc::new(self.engine.prepare(viewport, 1)),
                DanmakuPresentation::default(),
            ));
            self.window = seconds;
            self.viewport = Some(viewport);
            self.pending_size_at = None;
            self.size_deadline = None;
        }
        let (prepared, presentation) = self
            .prepared
            .as_mut()
            .ok_or_else(|| JsValue::from_str("No prepared layout"))?;
        let plan = presentation.refresh(
            prepared,
            media_time,
            1,
            self.config.font_size,
            Some(viewport),
        );
        let output = if reuse {
            &mut self.uploads
        } else {
            &mut self.snapshots
        };
        output.frame(plan, reuse)
    }
}

/// Renderer uploads are consumed synchronously by WebGPU or WebGL. Keep their
/// backing stores in JavaScript so a later Wasm allocation or memory growth
/// cannot detach an outstanding view. The regular frame API returns new arrays.
#[derive(Default)]
struct GeometryBuffer {
    values: Vec<f32>,
    storage: Option<Float32Array>,
    current: Option<Float32Array>,
}

impl GeometryBuffer {
    fn reset(&mut self, capacity: usize) -> &mut Vec<f32> {
        self.values.clear();
        self.values.reserve(capacity);
        &mut self.values
    }

    fn array(&mut self, reuse: bool) -> Float32Array {
        if !reuse {
            return Float32Array::from(self.values.as_slice());
        }
        let length = self.values.len() as u32;
        let storage = self
            .storage
            .get_or_insert_with(|| Float32Array::new_with_length(length.next_power_of_two()));
        if storage.length() < length {
            *storage = Float32Array::new_with_length(length.next_power_of_two());
            self.current = None;
        }
        let view = self
            .current
            .get_or_insert_with(|| storage.subarray(0, length));
        if view.length() != length {
            *view = storage.subarray(0, length);
        }
        if length > 0 {
            view.copy_from(&self.values);
        }
        view.clone()
    }
}

#[derive(Default)]
struct FrameOutput {
    glyphs: GeometryBuffer,
    groups: GeometryBuffer,
    pictures: GeometryBuffer,
    atlas_version: u64,
    atlas_size: (u32, u32, usize),
    picture_version: u64,
}

impl FrameOutput {
    fn frame(&mut self, plan: &DanmakuRenderPlan, reuse: bool) -> Result<JsValue, JsValue> {
        let result = Object::new();
        let glyphs = self.glyphs.reset(plan.items.len() * 8);
        let groups = self.groups.reset(0);
        // A viewer's white border and colored text are separate paint groups.
        for run in plan.items.chunk_by(|a, b| {
            a.item_id == b.item_id
                && a.color_rgba == b.color_rgba
                && a.outline_rgba == b.outline_rgba
                && a.shadow_rgba == b.shadow_rgba
                && a.shadow_offset == b.shadow_offset
        }) {
            let first = &run[0];
            groups.extend_from_slice(&[(glyphs.len() / 8) as f32, run.len() as f32]);
            groups.extend_from_slice(&first.color_rgba);
            groups.extend_from_slice(&first.outline_rgba);
            groups.extend_from_slice(&first.shadow_rgba);
            groups.extend_from_slice(&first.shadow_offset);
            for item in run {
                glyphs.extend_from_slice(&item.rect);
                glyphs.extend_from_slice(&item.tex_rect);
            }
        }
        let pictures = self.pictures.reset(plan.color_glyphs.len() * 9);
        for glyph in &plan.color_glyphs {
            pictures.extend_from_slice(&glyph.rect);
            pictures.extend_from_slice(&glyph.tex_rect);
            pictures.push(glyph.opacity);
        }
        set(&result, "glyphs", self.glyphs.array(reuse).into())?;
        set(&result, "groups", self.groups.array(reuse).into())?;
        set(&result, "pictures", self.pictures.array(reuse).into())?;
        if let Some(atlas) = &plan.color_atlas
            && atlas.version != self.picture_version
        {
            set(&result, "pictureWidth", atlas.width.into())?;
            set(&result, "pictureHeight", atlas.height.into())?;
            set(
                &result,
                "pictureAtlas",
                Uint8Array::from(atlas.rgba.as_slice()).into(),
            )?;
            self.picture_version = atlas.version;
        }
        if let Some(atlas) = &plan.atlas {
            if atlas.version != self.atlas_version {
                if let Some(update) = atlas.incremental_update_from(
                    self.atlas_version,
                    self.atlas_size.0,
                    self.atlas_size.1,
                    self.atlas_size.2,
                ) {
                    set(&result, "x", update.x.into())?;
                    set(&result, "y", update.y.into())?;
                    set(&result, "width", update.width.into())?;
                    set(&result, "height", update.height.into())?;
                    let mut region =
                        Vec::with_capacity(update.width as usize * update.height as usize);
                    for (name, data) in [
                        ("fill", &atlas.fill_alpha),
                        ("outline", &atlas.outline_alpha),
                    ] {
                        region.clear();
                        for y in update.y..update.y + update.height {
                            let start = y as usize * atlas.stride + update.x as usize;
                            region.extend_from_slice(&data[start..start + update.width as usize]);
                        }
                        set(&result, name, Uint8Array::from(region.as_slice()).into())?;
                    }
                } else {
                    set(&result, "width", atlas.width.into())?;
                    set(&result, "height", atlas.height.into())?;
                    set(
                        &result,
                        "fill",
                        Uint8Array::from(atlas.fill_alpha.as_slice()).into(),
                    )?;
                    set(
                        &result,
                        "outline",
                        Uint8Array::from(atlas.outline_alpha.as_slice()).into(),
                    )?;
                }
                self.atlas_size = (atlas.width, atlas.height, atlas.stride);
                self.atlas_version = atlas.version;
            }
        }
        Ok(result.into())
    }
}
impl Default for WebDanmaku {
    fn default() -> Self {
        Self::new()
    }
}
