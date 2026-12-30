//! Native liberika danmaku pipeline.
//!
//! The DFM-style track retainer and filters are adapted from the MIT-licensed
//! NipaPlay-Reload DFM+ Rust implementation:
//! Copyright (c) 2025 MCDFsteve.

mod atlas;
mod dfm;
pub mod dfm_core;
mod layout;
pub use layout::DfmLayoutEngine;
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) use layout::DfmLayoutSettings;
mod mode7;
pub use mode7::DanmakuMotion;
#[cfg(test)]
use mode7::{
    MODE7_HISTORICAL_CUTOFF_DATE, parse_mode7_alpha, sanitize_mode7_special,
    scale_special_to_viewport,
};
use mode7::{MODE7_MAX_DURATION_SECONDS, MODE7_MIN_DURATION_SECONDS};
mod outline;
mod presentation;
mod rotation;
pub(crate) use presentation::DanmakuPresentation;
use rotation::Rotation;
mod timeline;
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) use timeline::DanmakuLayoutSource;
pub use timeline::{
    DanmakuSession, DanmakuTimeline, DanmakuTrack, DanmakuTrackInfo, DanmakuTrackSource,
    parse_bilibili_xml,
};
mod typography;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use ab_glyph::{
    CodepointIdIter, Font, FontArc, FontRef, FontVec, Glyph, GlyphId, GlyphSvg, Outline, ScaleFont,
    v2,
};
use thiserror::Error;

use crate::color_glyph::{self, ColorBitmap};
use crate::font::SubtitleFontAttachment;
use crate::system_font::PREFERRED_FAMILIES;
use crate::text::TextShaper;
use atlas::{CachedGlyph, GlyphCache, GlyphImage};
use outline::{raster_radius, resolve_width_px};
use typography::{
    DEFAULT_CONFIG_FONT_SIZE, DEFAULT_NATIVE_FONT_SIZE, DEFAULT_SOURCE_FONT_SIZE,
    effective_config_font_size, effective_font_size, px_scale_for_em,
};

/// Source font size of a viewer-sent comment: the size a comment file gives an
/// ordinary comment, so it renders at the configured size.
pub(crate) const LIVE_SOURCE_FONT_SIZE: f32 = DEFAULT_SOURCE_FONT_SIZE;

const DEFAULT_STATIC_DURATION: Duration = Duration::from_millis(3800);
const DEFAULT_GENERATION: u64 = 1;
/// What an emoji is measured at in a browser, before the browser draws it.
#[cfg(target_arch = "wasm32")]
const BROWSER_EMOJI_ADVANCE: f32 = 1.25;
// Supersample glyphs, never the video surface. Large glyphs already have
// enough samples; cap their extra raster cost and recycle caches between
// planning windows so a long session cannot accumulate every size forever.
const MAX_SUPERSAMPLED_FONT_SIZE: f32 = 128.0;
// Leave room for bearings, wide characters and outline padding. Extremely
// large glyphs retain their logical advance and are scaled at composition.
const MAX_RASTER_EM: f32 = atlas::GLYPH_ATLAS_WIDTH as f32 * 0.5;
const TEXT_CACHE_SOFT_LIMIT: usize = 2048;
const SCROLL_DURATION_REFERENCE_LOGICAL_WIDTH: f32 = 1280.0;
const SCROLL_DURATION_MIN_WIDTH_SCALE: f32 = 0.9;
const SCROLL_DURATION_MAX_WIDTH_SCALE: f32 = 1.3;
const MAX_CUSTOM_DANMAKU_FONT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_RESIDENT_FALLBACK_FACES: usize = 8;
pub const DANMAKU_DEBUG_BUCKETS: usize = 16;
// An opaque square at the glyph atlas origin. Quads sampling its middle draw
// flat lines through the glyph pipeline every renderer already implements,
// so drawing the border of the viewer's own comments needs no new shaders.
const SOLID_ATLAS_BLOCK: u32 = 4;
// The border around the viewer's own comments, in logical pixels: a line
// 1.5 wide, 2 outside the text box.
const SELF_BORDER_WIDTH: f32 = 1.5;
const SELF_BORDER_PADDING: f32 = 2.0;

/// The colors [`DanmakuLayoutConfig::random_colors`] picks from: the colorful
/// entries of the common sending palette, without black, white and grey.
pub const DANMAKU_RANDOM_COLORS: [DanmakuColor; 11] = [
    DanmakuColor::rgb_u8(0xfe, 0x05, 0x02),
    DanmakuColor::rgb_u8(0xff, 0x71, 0x06),
    DanmakuColor::rgb_u8(0xff, 0xaa, 0x01),
    DanmakuColor::rgb_u8(0xff, 0xd3, 0x01),
    DanmakuColor::rgb_u8(0xff, 0xff, 0x00),
    DanmakuColor::rgb_u8(0xa0, 0xee, 0x02),
    DanmakuColor::rgb_u8(0x04, 0xcd, 0x00),
    DanmakuColor::rgb_u8(0x01, 0x98, 0x99),
    DanmakuColor::rgb_u8(0x42, 0x66, 0xbe),
    DanmakuColor::rgb_u8(0x89, 0xd5, 0xff),
    DanmakuColor::rgb_u8(0xcc, 0x01, 0x73),
];

#[derive(Debug, Error)]
pub enum DanmakuError {
    #[error("invalid danmaku field: {0}")]
    InvalidField(String),
    #[error("missing danmaku text")]
    MissingText,
    #[error("danmaku parse error: {0}")]
    Parse(String),
    #[error("danmaku io error: {0}")]
    Io(String),
}

pub type Result<T> = std::result::Result<T, DanmakuError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DanmakuMode {
    Scroll,
    ScrollReverse,
    Top,
    Bottom,
    Special,
}

impl DanmakuMode {
    pub fn from_bilibili_mode(value: u32) -> Self {
        match value {
            6 => Self::ScrollReverse,
            5 => Self::Top,
            4 => Self::Bottom,
            7 => Self::Special,
            _ => Self::Scroll,
        }
    }

    fn from_text(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "top" | "fix_top" | "fixed_top" | "5" => Self::Top,
            "bottom" | "fix_bottom" | "fixed_bottom" | "4" => Self::Bottom,
            "reverse" | "scroll_reverse" | "left" | "l2r" | "6" => Self::ScrollReverse,
            "special" | "7" => Self::Special,
            _ => Self::Scroll,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DanmakuColor {
    pub red: f32,
    pub green: f32,
    pub blue: f32,
    pub alpha: f32,
}

impl DanmakuColor {
    pub const WHITE: Self = Self::rgb_u8(255, 255, 255);

    pub const fn rgb_u8(red: u8, green: u8, blue: u8) -> Self {
        Self {
            red: red as f32 / 255.0,
            green: green as f32 / 255.0,
            blue: blue as f32 / 255.0,
            alpha: 1.0,
        }
    }

    pub fn rgba(self, opacity: f32) -> [f32; 4] {
        [
            self.red.clamp(0.0, 1.0),
            self.green.clamp(0.0, 1.0),
            self.blue.clamp(0.0, 1.0),
            (self.alpha * opacity).clamp(0.0, 1.0),
        ]
    }

    fn outline_rgba(self, opacity: f32) -> [f32; 4] {
        // Only near-black text needs a white stroke. A luminance/contrast
        // threshold wrongly turns saturated red and blue into white-outlined
        // text; the source color (not its opacity) decides this policy.
        let brightest = self.red.max(self.green).max(self.blue);
        let stroke = if brightest <= 64.0 / 255.0 { 1.0 } else { 0.0 };
        [stroke, stroke, stroke, self.rgba(opacity)[3]]
    }
}

/// Animation data carried by a Bilibili mode 7 ("advanced") comment.
///
/// A mode 7 comment's `<d>` payload is a JSON array describing a linear move
/// from `(x1, y1)` to `(x2, y2)`, with an alpha ramp over `duration_seconds`.
/// Timed moves and polylines are available through [`DanmakuTimeline::special_motion`].
/// Coordinates stay in the source player's
/// pixel space until the layout scales them to the current viewport.
#[derive(Debug, Clone, PartialEq)]
pub struct DanmakuSpecial {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    pub alpha_from: f32,
    pub alpha_to: f32,
    pub duration_seconds: f64,
    /// Z rotation in radians, converted from the degrees in the source JSON.
    /// Positive values turn clockwise around the comment origin on screen.
    pub z_rotate: f32,
    /// Unix seconds from the XML `date` field. Selects the historical player
    /// base size used when the layout scales the coordinates.
    pub source_date: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DanmakuItem {
    pub id: u64,
    pub pts: Duration,
    pub text: String,
    pub mode: DanmakuMode,
    pub font_size: f32,
    pub color: DanmakuColor,
    pub opacity: f32,
    /// The viewer sent this comment; it is drawn inside a thin white border.
    /// JSON timelines set it with `is_me` / `isMe`.
    pub is_self: bool,
    /// Mode 7 animation data; `None` for every other comment. A `Special`
    /// comment without this payload has nothing to draw and stays filtered.
    pub special: Option<DanmakuSpecial>,
}

impl DanmakuItem {
    fn normalized(mut self, fallback_id: u64) -> Result<Self> {
        if self.text.trim().is_empty() {
            return Err(DanmakuError::MissingText);
        }
        if self.id == 0 {
            self.id = fallback_id;
        }
        self.font_size = sanitize_f32(self.font_size, DEFAULT_SOURCE_FONT_SIZE).max(1.0);
        self.opacity = sanitize_f32(self.opacity, 1.0).clamp(0.0, 1.0);
        Ok(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DanmakuViewport {
    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,
}

impl DanmakuViewport {
    pub fn new(width: u32, height: u32) -> Self {
        Self::with_scale(width, height, 1.0)
    }

    pub fn with_scale(width: u32, height: u32, scale_factor: f32) -> Self {
        let scale_factor = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        Self {
            width: width.max(1),
            height: height.max(1),
            scale_factor,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DanmakuLayoutConfig {
    pub font_size: f32,
    /// Rasterize glyphs at twice their display resolution without changing layout.
    /// Enabled by default. Glyphs above 128 px use native sampling up to
    /// the atlas budget. Larger glyphs keep their logical display size.
    pub supersampling: bool,
    pub opacity: f32,
    pub display_area: f32,
    pub scroll_duration_seconds: f32,
    pub scroll_speed_factor: f32,
    pub track_gap_ratio: f32,
    pub outline_width: f32,
    pub shadow_offset: [f32; 2],
    pub shadow_style: DanmakuShadowStyle,
    pub custom_font_family: String,
    pub custom_font_file_path: String,
    #[doc(hidden)]
    pub custom_font_face_index: u32,
    pub merge_duplicates: bool,
    pub allow_stacking: bool,
    pub allow_scroll_overwrite: bool,
    pub max_quantity: Option<u32>,
    pub max_lines_per_mode: Option<u32>,
    pub block_top: bool,
    pub block_bottom: bool,
    pub block_scroll: bool,
    pub block_words: Vec<String>,
    pub enabled: bool,
    /// Paint every comment in a color picked from [`DANMAKU_RANDOM_COLORS`]
    /// by its time, mode and text instead of its own color. The same comment
    /// keeps its color; changing this only repaints.
    pub random_colors: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DanmakuShadowStyle {
    None,
    Soft,
    Medium,
    #[default]
    Strong,
}

impl DanmakuShadowStyle {
    pub fn from_code(value: i32) -> Self {
        match value {
            0 => Self::None,
            1 => Self::Soft,
            2 => Self::Medium,
            3 => Self::Strong,
            _ => Self::Strong,
        }
    }

    pub fn code(self) -> i32 {
        match self {
            Self::None => 0,
            Self::Soft => 1,
            Self::Medium => 2,
            Self::Strong => 3,
        }
    }
}

impl Default for DanmakuLayoutConfig {
    fn default() -> Self {
        Self {
            font_size: DEFAULT_CONFIG_FONT_SIZE,
            supersampling: true,
            opacity: 1.0,
            display_area: 1.0,
            scroll_duration_seconds: 10.0,
            scroll_speed_factor: 1.0,
            track_gap_ratio: 0.15,
            outline_width: 1.0,
            shadow_offset: [1.0, 1.0],
            shadow_style: DanmakuShadowStyle::Strong,
            custom_font_family: String::new(),
            custom_font_file_path: String::new(),
            custom_font_face_index: 0,
            merge_duplicates: false,
            allow_stacking: false,
            allow_scroll_overwrite: false,
            max_quantity: None,
            max_lines_per_mode: None,
            block_top: false,
            block_bottom: false,
            block_scroll: false,
            block_words: Vec::new(),
            enabled: true,
            random_colors: false,
        }
    }
}

impl DanmakuLayoutConfig {
    pub(crate) fn sanitized(&self) -> Self {
        let mut config = self.clone();
        config.font_size = sanitize_f32(config.font_size, DEFAULT_CONFIG_FONT_SIZE).max(1.0);
        config.opacity = sanitize_f32(config.opacity, 1.0).clamp(0.0, 1.0);
        config.display_area = sanitize_f32(config.display_area, 1.0).clamp(0.1, 1.0);
        config.scroll_duration_seconds =
            sanitize_f32(config.scroll_duration_seconds, 10.0).clamp(1.0, 60.0);
        config.scroll_speed_factor = sanitize_f32(config.scroll_speed_factor, 1.0).clamp(0.2, 4.0);
        config.track_gap_ratio = sanitize_f32(config.track_gap_ratio, 0.15).clamp(0.0, 2.0);
        config.outline_width = sanitize_f32(config.outline_width, 1.0).clamp(0.0, 4.0);
        config.shadow_offset = [
            sanitize_f32(config.shadow_offset[0], 1.0),
            sanitize_f32(config.shadow_offset[1], 1.0),
        ];
        config.custom_font_family = config.custom_font_family.trim().to_string();
        config.custom_font_file_path = config.custom_font_file_path.trim().to_string();
        config
    }

    /// Clears the fields that only affect painting, so two configs that differ
    /// solely in those fields compare equal.
    ///
    /// Written as a subtractive normalization rather than a list of
    /// layout-affecting fields on purpose: a field added later is treated as
    /// layout-affecting until it is explicitly listed here. That costs a
    /// needless relayout at worst, whereas forgetting to extend an additive
    /// list would silently drop the setting ("changing it does nothing").
    fn without_paint_only_fields(&self) -> Self {
        let mut config = self.clone();
        config.opacity = 0.0;
        config.shadow_offset = [0.0, 0.0];
        config.shadow_style = DanmakuShadowStyle::default();
        config.enabled = false;
        config.random_colors = false;
        config
    }

    fn same_font_source(&self, other: &Self) -> bool {
        self.custom_font_family == other.custom_font_family
            && self.custom_font_file_path == other.custom_font_file_path
            && self.custom_font_face_index == other.custom_font_face_index
            && self.supersampling == other.supersampling
    }

    fn layout_equivalent(&self, other: &Self) -> bool {
        self.without_paint_only_fields() == other.without_paint_only_fields()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DanmakuConfigChange {
    Unchanged,
    PaintOnly,
    Layout,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedDanmakuItem {
    pub id: u64,
    pub time: Duration,
    pub text: Arc<str>,
    pub mode: DanmakuMode,
    pub color: DanmakuColor,
    pub opacity: f32,
    pub font_size: f32,
    pub width: f32,
    pub height: f32,
    pub y: f32,
    pub track_index: usize,
    pub scroll_speed: f32,
    pub duration: Duration,
    pub duplicate_count: u32,
    pub is_self: bool,
    text_layout: Arc<PreparedTextLayout>,
    random_color: DanmakuColor,
}

impl PreparedDanmakuItem {
    /// The comment's color from [`DANMAKU_RANDOM_COLORS`]: an FNV-1a hash of
    /// its time, mode and text, so the same comment always gets the same one.
    fn random_color(time: Duration, mode: DanmakuMode, text: &str, alpha: f32) -> DanmakuColor {
        let millis = time.as_millis().min(u128::from(u64::MAX)) as u64;
        let mode = mode_to_dfm_type_code(mode) as u8;
        let mut hash = 0x811c_9dc5_u32;
        for byte in millis
            .to_le_bytes()
            .into_iter()
            .chain([mode])
            .chain(text.bytes())
        {
            hash ^= u32::from(byte);
            hash = hash.wrapping_mul(0x0100_0193);
        }
        DanmakuColor {
            alpha,
            ..DANMAKU_RANDOM_COLORS[hash as usize % DANMAKU_RANDOM_COLORS.len()]
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DfmPreparedLayout {
    // Keep both completed atlases with their placements. Preparing the next
    // window may append glyphs, resize an atlas or recycle the rasterizer.
    atlases: presentation::Atlases,
    viewport: DanmakuViewport,
    config: DanmakuLayoutConfig,
    stats: DanmakuPreparedStats,
    // The engine, worker result and paint previews share immutable geometry.
    dfm_layout: Arc<dfm::PreparedLayout>,
    items: Arc<[PreparedDanmakuItem]>,
}

impl DfmPreparedLayout {
    pub fn items(&self) -> &[PreparedDanmakuItem] {
        &self.items
    }

    pub fn stats(&self) -> DanmakuPreparedStats {
        self.stats
    }

    pub(crate) fn render_plan_scaled(
        &self,
        layout: &DanmakuFrameLayout,
        scale: f32,
    ) -> DanmakuRenderPlan {
        self.atlases.render(layout, scale)
    }

    pub(crate) fn font_size(&self) -> f32 {
        self.config.font_size
    }

    pub(crate) fn apply_paint_config(&mut self, config: &DanmakuLayoutConfig) {
        let config = config.sanitized();
        // A layout replacement is prepared asynchronously. Its previous
        // geometry can remain on screen as a moving fallback in the meantime,
        // so paint-only fields must also be applicable across layout revisions.
        self.config.opacity = config.opacity;
        self.config.shadow_offset = config.shadow_offset;
        self.config.shadow_style = config.shadow_style;
        self.config.enabled = config.enabled;
        self.config.random_colors = config.random_colors;
    }

    pub fn frame_layout(&self, media_time: Duration, generation: u64) -> DanmakuFrameLayout {
        if !self.config.enabled {
            return DanmakuFrameLayout::empty(media_time, generation, self.viewport);
        }
        let current = media_time.as_secs_f64();
        let mut items = Vec::with_capacity(dfm::frame_candidate_count(&self.dfm_layout, current));
        dfm::for_each_frame_item(&self.dfm_layout, media_time, |frame_item| {
            items.push(self.place(&frame_item));
        });
        DanmakuFrameLayout {
            media_time,
            generation,
            viewport: self.viewport,
            prepared_stats: self.stats,
            items,
        }
    }

    fn place(&self, frame_item: &dfm::FrameItem) -> DanmakuPlacedItem {
        // The DFM window and its text placements are built in the same order.
        let item = &self.items[frame_item.item_index];
        DanmakuPlacedItem {
            item_id: item.id,
            text: Arc::clone(&item.text),
            mode: item.mode,
            track_index: frame_item.track_index.max(0) as usize,
            x: frame_item.x as f32,
            y: frame_item.y as f32,
            width: item.width,
            height: item.height,
            font_size: item.font_size,
            color: if self.config.random_colors {
                item.random_color
            } else {
                item.color
            },
            // Mode 7 carries a per-frame alpha ramp; other items stay at 1.
            opacity: item.opacity * self.config.opacity * frame_item.alpha,
            outline_width: resolve_width_px(item.font_size, self.config.outline_width),
            shadow_offset: scale_offset(self.config.shadow_offset, self.viewport.scale_factor),
            shadow_alpha: shadow_style_alpha(self.config.shadow_style),
            duplicate_count: item.duplicate_count,
            is_self: item.is_self,
            text_layout: Arc::clone(&item.text_layout),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DanmakuFrameLayout {
    pub media_time: Duration,
    pub generation: u64,
    pub viewport: DanmakuViewport,
    pub prepared_stats: DanmakuPreparedStats,
    pub items: Vec<DanmakuPlacedItem>,
}

impl DanmakuFrameLayout {
    pub fn empty(media_time: Duration, generation: u64, viewport: DanmakuViewport) -> Self {
        Self {
            media_time,
            generation,
            viewport,
            prepared_stats: DanmakuPreparedStats::default(),
            items: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DanmakuPlacedItem {
    pub item_id: u64,
    pub text: Arc<str>,
    pub mode: DanmakuMode,
    pub track_index: usize,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub font_size: f32,
    pub color: DanmakuColor,
    pub opacity: f32,
    pub outline_width: f32,
    pub shadow_offset: [f32; 2],
    pub shadow_alpha: f32,
    pub duplicate_count: u32,
    /// Sent by the viewer: the render plan borders it.
    pub is_self: bool,
    text_layout: Arc<PreparedTextLayout>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DanmakuRenderPlan {
    pub media_time: Duration,
    pub generation: u64,
    pub viewport: DanmakuViewport,
    pub atlas: Option<Arc<DanmakuGlyphAtlas>>,
    pub items: Vec<DanmakuGlyphInstance>,
    pub color_atlas: Option<Arc<DanmakuColorAtlas>>,
    pub color_glyphs: Vec<DanmakuColorGlyph>,
    pub frame_stats: DanmakuFrameStats,
}

impl DanmakuRenderPlan {
    /// Keep a prepared layout visible during an animated surface resize.
    /// Render backends all receive geometry in the current surface's pixels.
    pub(crate) fn retarget(&mut self, viewport: DanmakuViewport) {
        if self.viewport == viewport {
            return;
        }
        let sx = viewport.width as f32 / self.viewport.width.max(1) as f32;
        let sy = viewport.height as f32 / self.viewport.height.max(1) as f32;
        for item in &mut self.items {
            item.rect[0] *= sx;
            item.rect[1] *= sy;
            item.rect[2] *= sx;
            item.rect[3] *= sy;
            item.shadow_offset[0] *= sx;
            item.shadow_offset[1] *= sy;
        }
        for glyph in &mut self.color_glyphs {
            glyph.rect[0] *= sx;
            glyph.rect[1] *= sy;
            glyph.rect[2] *= sx;
            glyph.rect[3] *= sy;
        }
        self.viewport = viewport;
    }

    pub fn empty(media_time: Duration, generation: u64, viewport: DanmakuViewport) -> Self {
        Self {
            media_time,
            generation,
            viewport,
            atlas: None,
            items: Vec::new(),
            color_atlas: None,
            color_glyphs: Vec::new(),
            frame_stats: DanmakuFrameStats::default(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.color_glyphs.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DanmakuFrameStats {
    pub prepared: DanmakuPreparedStats,
    pub placed_items: usize,
    pub scroll_items: usize,
    pub top_items: usize,
    pub bottom_items: usize,
    pub special_items: usize,
    pub scroll_rows: usize,
    pub scroll_track_min: usize,
    pub scroll_track_max: usize,
    pub scroll_min_y: f32,
    pub scroll_max_y: f32,
    pub scroll_bucket_count: usize,
    pub scroll_buckets: [DanmakuDebugBucket; DANMAKU_DEBUG_BUCKETS],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DanmakuDebugBucket {
    pub key: i32,
    pub count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DanmakuPreparedStats {
    pub source_items: usize,
    pub supported_items: usize,
    pub prepared_items: usize,
    pub filtered_items: usize,
    pub prepared_scroll_items: usize,
    pub prepared_top_items: usize,
    pub prepared_bottom_items: usize,
    pub prepared_special_items: usize,
    pub prepared_scroll_rows: usize,
    pub prepared_scroll_min_y: f32,
    pub prepared_scroll_max_y: f32,
    pub expected_scroll_tracks: usize,
    pub dfm_track_count: usize,
    pub display_area_height: f32,
    pub scroll_area_height: f32,
    pub track_height: f32,
    pub scroll_bucket_count: usize,
    pub scroll_buckets: [DanmakuDebugBucket; DANMAKU_DEBUG_BUCKETS],
}

impl DanmakuFrameStats {
    fn from_layout(layout: &DanmakuFrameLayout) -> Self {
        Self::from_rows(
            layout.prepared_stats,
            layout
                .items
                .iter()
                .map(|item| (item.mode, item.track_index, item.y, item.height)),
        )
    }

    fn from_rows(
        prepared: DanmakuPreparedStats,
        rows: impl Iterator<Item = (DanmakuMode, usize, f32, f32)>,
    ) -> Self {
        let mut stats = Self {
            prepared,
            ..Self::default()
        };
        let mut scroll_track_min = usize::MAX;
        let mut scroll_track_max = 0usize;
        let mut bucket_counts = BTreeMap::<i32, u32>::new();
        let mut scroll_min_y = f32::MAX;
        let mut scroll_max_y = f32::MIN;
        for (mode, track_index, y, height) in rows {
            stats.placed_items += 1;
            match mode {
                DanmakuMode::Scroll | DanmakuMode::ScrollReverse => {
                    stats.scroll_items += 1;
                    let row_key = y.round() as i32;
                    *bucket_counts.entry(row_key).or_default() += 1;
                    scroll_track_min = scroll_track_min.min(track_index);
                    scroll_track_max = scroll_track_max.max(track_index);
                    scroll_min_y = scroll_min_y.min(y);
                    scroll_max_y = scroll_max_y.max(y + height);
                }
                DanmakuMode::Top => stats.top_items += 1,
                DanmakuMode::Bottom => stats.bottom_items += 1,
                DanmakuMode::Special => stats.special_items += 1,
            }
        }
        stats.scroll_rows = bucket_counts.len();
        if stats.scroll_items > 0 {
            stats.scroll_track_min = scroll_track_min;
            stats.scroll_track_max = scroll_track_max;
            stats.scroll_min_y = scroll_min_y;
            stats.scroll_max_y = scroll_max_y;
        }
        stats.scroll_bucket_count = fill_debug_buckets(&bucket_counts, &mut stats.scroll_buckets);
        stats
    }
}

impl DanmakuPreparedStats {
    fn from_items(
        source_items: usize,
        supported_items: usize,
        prepared: &[PreparedDanmakuItem],
        viewport: DanmakuViewport,
        config: &DanmakuLayoutConfig,
        dfm_track_count: usize,
    ) -> Self {
        let mut stats = Self {
            source_items,
            supported_items,
            prepared_items: prepared.len(),
            filtered_items: supported_items.saturating_sub(prepared.len()),
            dfm_track_count,
            display_area_height: viewport.height as f32 * config.display_area.clamp(0.1, 1.0),
            scroll_area_height: viewport.height as f32 * config.display_area.clamp(0.1, 1.0),
            ..Self::default()
        };
        let mut bucket_counts = BTreeMap::<i32, u32>::new();
        let mut scroll_min_y = f32::MAX;
        let mut scroll_max_y = f32::MIN;
        let mut first_scroll_height = 0.0f32;
        for item in prepared {
            match item.mode {
                DanmakuMode::Scroll | DanmakuMode::ScrollReverse => {
                    stats.prepared_scroll_items += 1;
                    let row_key = item.y.round() as i32;
                    *bucket_counts.entry(row_key).or_default() += 1;
                    scroll_min_y = scroll_min_y.min(item.y);
                    scroll_max_y = scroll_max_y.max(item.y + item.height);
                    if first_scroll_height <= 0.0 {
                        first_scroll_height = item.height;
                    }
                }
                DanmakuMode::Top => stats.prepared_top_items += 1,
                DanmakuMode::Bottom => stats.prepared_bottom_items += 1,
                DanmakuMode::Special => stats.prepared_special_items += 1,
            }
        }
        stats.prepared_scroll_rows = bucket_counts.len();
        if stats.prepared_scroll_items > 0 {
            stats.prepared_scroll_min_y = scroll_min_y;
            stats.prepared_scroll_max_y = scroll_max_y;
        }
        let track_height =
            (first_scroll_height + first_scroll_height * config.track_gap_ratio).max(1.0);
        stats.track_height = track_height;
        stats.expected_scroll_tracks =
            (stats.scroll_area_height / track_height).floor().max(1.0) as usize;
        stats.scroll_bucket_count = fill_debug_buckets(&bucket_counts, &mut stats.scroll_buckets);
        stats
    }
}

fn fill_debug_buckets(
    source: &BTreeMap<i32, u32>,
    target: &mut [DanmakuDebugBucket; DANMAKU_DEBUG_BUCKETS],
) -> usize {
    for bucket in target.iter_mut() {
        *bucket = DanmakuDebugBucket::default();
    }
    for (slot, (&key, &count)) in target.iter_mut().zip(source.iter()) {
        *slot = DanmakuDebugBucket { key, count };
    }
    source.len()
}

#[derive(Debug, Clone, PartialEq)]
pub struct DanmakuGlyphInstance {
    pub item_id: u64,
    pub rect: [f32; 4],
    pub tex_rect: [f32; 4],
    pub color_rgba: [f32; 4],
    pub outline_rgba: [f32; 4],
    pub shadow_rgba: [f32; 4],
    pub shadow_offset: [f32; 2],
}

/// An emoji in a comment: a picture with its own colors, which the comment's
/// color does not touch.
#[derive(Debug, Clone, PartialEq)]
pub struct DanmakuColorGlyph {
    pub rect: [f32; 4],
    pub tex_rect: [f32; 4],
    pub opacity: f32,
}

/// The pictures of the emoji shown so far, as premultiplied RGBA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DanmakuColorAtlas {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DanmakuAtlasUpdate {
    pub from_version: u64,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DanmakuGlyphAtlas {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub fill_alpha: Vec<u8>,
    pub outline_alpha: Vec<u8>,
    pub version: u64,
    pub update: Option<DanmakuAtlasUpdate>,
}

impl DanmakuGlyphAtlas {
    pub fn is_valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.stride >= self.width as usize
            && self.fill_alpha.len() >= self.required_len()
            && self.outline_alpha.len() >= self.required_len()
    }

    pub fn required_len(&self) -> usize {
        self.stride.saturating_mul(self.height as usize)
    }

    pub fn incremental_update_from(
        &self,
        version: u64,
        width: u32,
        height: u32,
        stride: usize,
    ) -> Option<&DanmakuAtlasUpdate> {
        let update = self.update.as_ref()?;
        (update.from_version == version
            && self.width == width
            && self.height == height
            && self.stride == stride
            && update.width > 0
            && update.height > 0
            && update.x.saturating_add(update.width) <= self.width
            && update.y.saturating_add(update.height) <= self.height)
            .then_some(update)
    }
}

#[derive(Debug, Clone, PartialEq)]
struct PreparedTextLayout {
    metrics: TextMeasure,
    // Only masks produce an instance. Spaces still advance the pen.
    glyphs: Box<[PreparedGlyphPlacement]>,
    rotation: Rotation,
}

// Keep just two coordinates per glyph. Resolving both while shaping also
// accounts for blank lines and rotation without revisiting the source text.
#[derive(Debug, Clone, PartialEq)]
struct PreparedGlyphPlacement {
    glyph: Arc<GlyphImage>,
    mask_x: f32,
    origin_y: f32,
}

#[derive(Debug, Clone)]
struct DanmakuFontFace {
    id: u32,
    font: Arc<FontArc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DanmakuFontSelection {
    pub generation: u64,
    pub fonts: Arc<[SubtitleFontAttachment]>,
}

impl DanmakuFontSelection {
    pub fn new(generation: u64, fonts: impl Into<Arc<[SubtitleFontAttachment]>>) -> Self {
        Self {
            generation,
            fonts: fonts.into(),
        }
    }
}

impl DanmakuFontFace {
    fn new(id: u32, font: FontArc) -> Self {
        Self {
            id,
            font: Arc::new(font),
        }
    }

    fn glyph_id(&self, ch: char) -> GlyphId {
        color_glyph::glyph_id(&self.font, ch)
    }

    fn has_glyph(&self, ch: char) -> bool {
        ch.is_whitespace() || self.glyph_id(ch).0 != 0
    }
}

// Keep the existing CJK, generic, then database order. Preferring a color
// emoji face can hide symbols an outline-capable generic font could paint.

#[derive(Debug)]
struct SystemFontFallback {
    /// The system's fonts wait until a character needs them: reading them all
    /// takes long on a phone, and the fallback face covers nearly everything.
    unread: bool,
    db: fontdb::Database,
    faces: Vec<fontdb::ID>,
    /// The faces with pictures, tried first for emoji.
    emoji_faces: Vec<fontdb::ID>,
    emoji_cache: HashMap<char, Option<u32>>,
    loaded: HashMap<fontdb::ID, Option<DanmakuFontFace>>,
    // GlyphCacheKey and kerning bake DanmakuFontFace::id in, so a face evicted
    // from the resident set must reuse its id when reloaded.
    face_ids: HashMap<fontdb::ID, u32>,
    resident: VecDeque<u32>,
    resident_cap: usize,
    char_cache: HashMap<char, Option<u32>>,
    next_font_id: u32,
}

impl SystemFontFallback {
    fn new(next_font_id: u32) -> Self {
        Self {
            unread: true,
            ..Self::with_database(fontdb::Database::new(), next_font_id)
        }
    }

    fn with_database(db: fontdb::Database, next_font_id: u32) -> Self {
        let faces = Self::faces_in_order(&db);
        let emoji_faces = Self::emoji_faces(&db);
        Self {
            unread: false,
            db,
            faces,
            emoji_faces,
            emoji_cache: HashMap::new(),
            loaded: HashMap::new(),
            face_ids: HashMap::new(),
            resident: VecDeque::new(),
            resident_cap: MAX_RESIDENT_FALLBACK_FACES,
            char_cache: HashMap::new(),
            next_font_id,
        }
    }

    fn faces_in_order(db: &fontdb::Database) -> Vec<fontdb::ID> {
        let mut faces = Vec::new();
        for family in PREFERRED_FAMILIES {
            let query = fontdb::Query {
                families: &[fontdb::Family::Name(family)],
                weight: fontdb::Weight::NORMAL,
                stretch: fontdb::Stretch::Normal,
                style: fontdb::Style::Normal,
            };
            if let Some(id) = db.query(&query) {
                push_unique_face(&mut faces, id);
            }
        }
        for family in [fontdb::Family::SansSerif, fontdb::Family::Serif] {
            let query = fontdb::Query {
                families: &[family],
                weight: fontdb::Weight::NORMAL,
                stretch: fontdb::Stretch::Normal,
                style: fontdb::Style::Normal,
            };
            if let Some(id) = db.query(&query) {
                push_unique_face(&mut faces, id);
            }
        }
        let face_infos = db.faces().map(|face| face.id).collect::<Vec<_>>();
        for id in face_infos {
            push_unique_face(&mut faces, id);
        }
        faces
    }

    fn read_system_fonts(&mut self) {
        if std::mem::take(&mut self.unread) {
            self.db = crate::system_font::database().clone();
            self.faces = Self::faces_in_order(&self.db);
            self.emoji_faces = Self::emoji_faces(&self.db);
        }
    }

    fn emoji_faces(db: &fontdb::Database) -> Vec<fontdb::ID> {
        db.faces()
            .filter(|face| {
                face.families
                    .iter()
                    .any(|(family, _)| family.to_lowercase().contains("emoji"))
            })
            .map(|face| face.id)
            .collect()
    }

    /// The face with a picture of `ch`. Other faces may cover it too, down to a
    /// system's last-resort box, so these go first.
    fn resolve_emoji(&mut self, ch: char) -> Option<DanmakuFontFace> {
        self.read_system_fonts();
        match self.emoji_cache.get(&ch).copied() {
            Some(None) => return None,
            Some(Some(font_id)) => {
                if let Some(face) = self.loaded_font_by_id(font_id) {
                    self.touch_resident(font_id);
                    return Some(face);
                }
            }
            None => {}
        }
        let faces = self.emoji_faces.clone();
        let first = color_glyph::first_char(ch);
        // A sequence wants the face that joins it, as a flag font does; another
        // that only knows its parts is what remains.
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut parts: Option<DanmakuFontFace> = None;
        for id in faces {
            if !self.face_covers(id, first) {
                continue;
            }
            let Some(face) = self.load_face(id) else {
                continue;
            };
            #[cfg(not(target_arch = "wasm32"))]
            if color_glyph::is_sequence(ch) && !color_glyph::draws_as_one(&face.font, ch) {
                parts.get_or_insert(face);
                continue;
            }
            self.emoji_cache.insert(ch, Some(face.id));
            return Some(face);
        }
        let face = parts.take();
        self.emoji_cache
            .insert(ch, face.as_ref().map(|face| face.id));
        face
    }

    fn resolve(&mut self, ch: char) -> Option<DanmakuFontFace> {
        self.read_system_fonts();
        if let Some(cached) = self.char_cache.get(&ch).copied() {
            let font_id = cached?;
            if let Some(face) = self.loaded_font_by_id(font_id) {
                self.touch_resident(font_id);
                return Some(face);
            }
            // The cached face was evicted; resolve from scratch so the same
            // face (and id) becomes resident again.
        }
        let faces = self.faces.clone();
        for face_id in faces {
            if !self.face_covers(face_id, ch) {
                continue;
            }
            let Some(face) = self.load_face(face_id) else {
                continue;
            };
            if face.has_glyph(ch) {
                self.char_cache.insert(ch, Some(face.id));
                return Some(face);
            }
        }
        self.char_cache.insert(ch, None);
        None
    }

    // Borrowed cmap lookup over fontdb's memory-mapped face data: faces that
    // do not cover `ch` are skipped without copying the font file. The
    // whitespace shortcut mirrors DanmakuFontFace::has_glyph.
    fn face_covers(&self, id: fontdb::ID, ch: char) -> bool {
        ch.is_whitespace()
            || self
                .db
                .with_face_data(id, |data, face_index| {
                    FontRef::try_from_slice_and_index(data, face_index)
                        .map(|face| face.glyph_id(ch).0 != 0)
                        .unwrap_or(false)
                })
                .unwrap_or(false)
    }

    fn loaded_font_by_id(&self, font_id: u32) -> Option<DanmakuFontFace> {
        self.loaded
            .values()
            .filter_map(|face| face.as_ref())
            .find(|face| face.id == font_id)
            .cloned()
    }

    fn face_font(&self, id: fontdb::ID) -> Option<FontArc> {
        // Apple's emoji run past 130 MB, far too much to copy.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some((fontdb::Source::File(path), face_index)) = self.db.face_source(id)
            && let Some(font) = map_font_file(&path, face_index)
        {
            return Some(font);
        }
        self.db
            .with_face_data(id, |data, face_index| {
                FontVec::try_from_vec_and_index(data.to_vec(), face_index)
                    .map(FontArc::new)
                    .ok()
            })
            .flatten()
    }

    fn load_face(&mut self, id: fontdb::ID) -> Option<DanmakuFontFace> {
        if let Some(face) = self.loaded.get(&id).cloned() {
            if let Some(face) = &face {
                self.touch_resident(face.id);
            }
            return face;
        }
        let font = self.face_font(id);
        let face = font.map(|font| {
            let local_id = self.stable_face_id(id);
            DanmakuFontFace::new(local_id, font)
        });
        // A zero cap disables caching entirely: the face is handed out without
        // ever entering the resident set, so the loaded/resident invariant
        // (every cached face is resident) still holds.
        if self.resident_cap > 0 {
            if let Some(face) = &face {
                self.evict_over_cap();
                self.resident.push_back(face.id);
            }
            self.loaded.insert(id, face.clone());
        }
        face
    }

    fn stable_face_id(&mut self, id: fontdb::ID) -> u32 {
        if let Some(local_id) = self.face_ids.get(&id) {
            return *local_id;
        }
        let local_id = self.next_font_id;
        self.next_font_id = self.next_font_id.saturating_add(1);
        self.face_ids.insert(id, local_id);
        local_id
    }

    fn evict_over_cap(&mut self) {
        while self.resident.len() >= self.resident_cap {
            let Some(evicted_id) = self.resident.pop_front() else {
                return;
            };
            let evicted_key = self
                .loaded
                .iter()
                .find(|(_, face)| face.as_ref().is_some_and(|f| f.id == evicted_id))
                .map(|(key, _)| *key);
            if let Some(key) = evicted_key {
                self.loaded.remove(&key);
            }
        }
    }

    fn touch_resident(&mut self, font_id: u32) {
        if let Some(index) = self.resident.iter().position(|id| *id == font_id) {
            self.resident.remove(index);
            self.resident.push_back(font_id);
        }
    }
}

fn push_unique_face(faces: &mut Vec<fontdb::ID>, id: fontdb::ID) {
    if !faces.contains(&id) {
        faces.push(id);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TextLayoutCacheKey {
    text: Arc<str>,
    font_size_milli: u32,
    outline_radius: u8,
    rotation: Rotation,
}

impl TextLayoutCacheKey {
    fn new(text: Arc<str>, font_size: f32, outline_width: f32) -> Self {
        Self {
            text,
            font_size_milli: (sanitize_f32(font_size, DEFAULT_NATIVE_FONT_SIZE).max(1.0) * 1000.0)
                .round() as u32,
            outline_radius: raster_radius(outline_width),
            rotation: Rotation::default(),
        }
    }

    fn font_size(&self) -> f32 {
        self.font_size_milli as f32 / 1000.0
    }

    fn outline_width(&self) -> f32 {
        f32::from(self.outline_radius)
    }
}

#[derive(Debug, Clone)]
pub struct DanmakuTextRasterizer {
    shaper: TextShaper,
    supersampling: bool,
    // The planner and capture path share the first lookup, including a missing face.
    primary_font: Arc<OnceLock<Option<DanmakuFontFace>>>,
    selected_fonts: Arc<[DanmakuFontFace]>,
    selected_before_primary: bool,
    fallback_fonts: Arc<Mutex<SystemFontFallback>>,
    glyph_cache: Arc<Mutex<GlyphCache>>,
    text_layout_cache: Arc<Mutex<HashMap<TextLayoutCacheKey, Arc<PreparedTextLayout>>>>,
}

// A failed background task must not panic a concurrent capture or render.
// The next preparation replaces any poisoned cache and its dependent atlases.
fn cache_guard<T>(cache: &Mutex<T>) -> MutexGuard<'_, T> {
    cache.lock().unwrap_or_else(|err| err.into_inner())
}

impl Default for DanmakuTextRasterizer {
    fn default() -> Self {
        Self::new(TextShaper::default())
    }
}

impl DanmakuTextRasterizer {
    pub fn new(shaper: TextShaper) -> Self {
        Self {
            shaper,
            supersampling: true,
            primary_font: Arc::new(OnceLock::new()),
            selected_fonts: Arc::from([]),
            selected_before_primary: false,
            fallback_fonts: Arc::new(Mutex::new(SystemFontFallback::new(1))),
            glyph_cache: Arc::new(Mutex::new(GlyphCache::new())),
            text_layout_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn for_config(config: &DanmakuLayoutConfig) -> Self {
        Self::for_config_and_selection(config, &DanmakuFontSelection::default())
    }

    pub fn for_config_and_selection(
        config: &DanmakuLayoutConfig,
        selection: &DanmakuFontSelection,
    ) -> Self {
        let shaper = TextShaper::default();
        let selected_before_primary =
            config.custom_font_family.is_empty() && config.custom_font_file_path.is_empty();
        // Resolve explicit choices at configuration time as before. Finding a
        // default face can scan every installed font on desktop systems.
        let primary_font = if selected_before_primary {
            OnceLock::new()
        } else {
            OnceLock::from(
                load_configured_font(
                    &config.custom_font_family,
                    &config.custom_font_file_path,
                    config.custom_font_face_index,
                )
                .map(|font| DanmakuFontFace::new(0, font)),
            )
        };
        // Reserve ID zero even before we know whether a primary face exists.
        let selected_fonts = load_selected_fonts(&selection.fonts, 1);
        let next_font_id = 1u32.saturating_add(selected_fonts.len() as u32);
        Self {
            shaper,
            supersampling: config.supersampling,
            primary_font: Arc::new(primary_font),
            selected_fonts: Arc::from(selected_fonts),
            selected_before_primary,
            fallback_fonts: Arc::new(Mutex::new(SystemFontFallback::new(next_font_id))),
            glyph_cache: Arc::new(Mutex::new(GlyphCache::new())),
            text_layout_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn primary_font(&self) -> Option<&DanmakuFontFace> {
        self.primary_font
            .get_or_init(|| load_default_font().map(|font| DanmakuFontFace::new(0, font)))
            .as_ref()
    }

    pub fn measure(&self, text: &str, font_size: f32) -> TextMeasure {
        if !text.contains('\n') {
            return self.measure_line(text, font_size);
        }
        let mut metrics = TextMeasure {
            width: 1.0,
            height: 1.0,
            ascent: 0.0,
            descent: 0.0,
        };
        let mut lines = 0;
        for line in text.split('\n') {
            lines += 1;
            if line.is_empty() {
                continue;
            }
            let row = self.measure_line(line, font_size);
            metrics.width = metrics.width.max(row.width);
            metrics.ascent = metrics.ascent.max(row.ascent);
            metrics.descent = metrics.descent.max(row.descent);
            metrics.height = metrics.height.max(row.height);
        }
        // One baseline grid also aligns rows that use different fallback
        // fonts, for example an emoji above a CJK line.
        metrics.height = metrics
            .height
            .max(metrics.ascent + metrics.descent)
            .max(font_size * 1.2)
            * lines as f32;
        metrics
    }

    fn measure_line(&self, text: &str, font_size: f32) -> TextMeasure {
        if !text.is_empty() && self.primary_font().is_none() {
            let metrics = self.shaper.measure(text, font_size);
            return TextMeasure {
                width: metrics.width.max(1.0),
                height: metrics.height.max(1.0),
                ascent: metrics.ascent,
                descent: metrics.descent,
            };
        }
        self.measure_with_fallback(text, font_size)
    }

    fn recycle_caches_if_needed(&mut self) {
        let restart_fonts = self.fallback_fonts.is_poisoned();
        if restart_fonts {
            let next_id = 1u32.saturating_add(self.selected_fonts.len() as u32);
            self.fallback_fonts = Arc::new(Mutex::new(SystemFontFallback::new(next_id)));
        }
        let over_budget = restart_fonts
            || self.glyph_cache.is_poisoned()
            || self.text_layout_cache.is_poisoned()
            || cache_guard(&self.glyph_cache).needs_recycling()
            || cache_guard(&self.text_layout_cache).len() >= TEXT_CACHE_SOFT_LIMIT;
        if over_budget {
            // Completed windows retain immutable snapshots. Start the next
            // window with fresh placements and both of their matching atlases.
            self.glyph_cache = Arc::new(Mutex::new(GlyphCache::new()));
            self.text_layout_cache = Arc::new(Mutex::new(HashMap::new()));
        }
    }

    fn measure_with_fallback(&self, text: &str, font_size: f32) -> TextMeasure {
        let mut width = 0.0f32;
        let mut max_ascent = 0.0f32;
        let mut max_descent = 0.0f32;
        let mut max_line_gap = 0.0f32;
        let mut previous: Option<(u32, GlyphId)> = None;
        for ch in color_glyph::layout_chars(text) {
            if color_glyph::is_emoji_modifier(ch) {
                continue;
            }
            #[cfg(target_arch = "wasm32")]
            if color_glyph::is_emoji(ch) {
                width += font_size * BROWSER_EMOJI_ADVANCE;
                if let Some(primary) = self.primary_font() {
                    let line = primary
                        .font
                        .as_scaled(px_scale_for_em(primary.font.as_ref(), font_size));
                    max_ascent = max_ascent.max(line.ascent());
                    max_descent = max_descent.max(line.descent().abs());
                    max_line_gap = max_line_gap.max(line.line_gap());
                }
                previous = None;
                continue;
            }
            let Some(face) = self.resolve_font(ch) else {
                let metrics = self.shaper.measure(&ch.to_string(), font_size);
                width += metrics.width.max(font_size * 0.5);
                max_ascent = max_ascent.max(metrics.ascent);
                max_descent = max_descent.max(metrics.descent);
                previous = None;
                continue;
            };
            let scale = px_scale_for_em(face.font.as_ref(), font_size);
            let scaled = face.font.as_scaled(scale);
            let glyph_id = color_glyph::glyph_id(&face.font, ch);
            if let Some((previous_font_id, previous_glyph_id)) = previous {
                if previous_font_id == face.id {
                    width += scaled.kern(previous_glyph_id, glyph_id);
                }
            }
            width += scaled.h_advance(glyph_id).max(0.0);
            // A comment of emoji alone keeps the height of a line of text.
            let line_face = self
                .primary_font()
                .filter(|_| color_glyph::is_emoji(ch))
                .unwrap_or(&face);
            let line = line_face
                .font
                .as_scaled(px_scale_for_em(line_face.font.as_ref(), font_size));
            max_ascent = max_ascent.max(line.ascent());
            max_descent = max_descent.max(line.descent().abs());
            max_line_gap = max_line_gap.max(line.line_gap());
            previous = Some((face.id, glyph_id));
        }
        let ascent = max_ascent.max(font_size * 0.8);
        let descent = max_descent.max(font_size * 0.2);
        let height = (ascent + descent + max_line_gap).max(font_size * 1.2);
        TextMeasure {
            width: width.max(1.0),
            height,
            ascent,
            descent,
        }
    }

    fn measure_for_layout(
        &self,
        text: &Arc<str>,
        font_size: f32,
        outline_width: f32,
    ) -> TextMeasure {
        let key = TextLayoutCacheKey::new(Arc::clone(text), font_size, outline_width);
        let cached = cache_guard(&self.text_layout_cache)
            .get(&key)
            .map(|layout| layout.metrics);
        cached.unwrap_or_else(|| self.measure(text, font_size))
    }

    fn prepare_text_layout_with_metrics(
        &self,
        text: Arc<str>,
        font_size: f32,
        outline_width: f32,
        metrics: TextMeasure,
        rotation: Rotation,
    ) -> Arc<PreparedTextLayout> {
        let mut key = TextLayoutCacheKey::new(text, font_size, outline_width);
        key.rotation = rotation;
        if let Some(layout) = cache_guard(&self.text_layout_cache).get(&key).cloned() {
            return layout;
        }
        let layout = Arc::new(self.build_text_layout(&key, metrics));
        cache_guard(&self.text_layout_cache).insert(key, Arc::clone(&layout));
        layout
    }

    fn build_text_layout(
        &self,
        key: &TextLayoutCacheKey,
        metrics: TextMeasure,
    ) -> PreparedTextLayout {
        let font_size = key.font_size();
        let outline_width = key.outline_width();
        let mut glyphs = Vec::new();
        let axes = key.rotation.axes();
        let mut line = 0usize;
        let mut baseline = metrics.ascent;
        let mut picture_center = (metrics.ascent + metrics.descent) * 0.5;
        let mut spacing = 0.0;
        let mut pen_x = 0.0f32;
        let mut previous: Option<(u32, GlyphId)> = None;
        for ch in color_glyph::layout_chars(&key.text) {
            if ch == '\n' {
                previous = None;
                pen_x = 0.0;
                if line == 0 {
                    spacing = metrics.height / key.text.split('\n').count() as f32;
                }
                line += 1;
                let dy = line as f32 * spacing;
                baseline = metrics.ascent + dy;
                picture_center = (metrics.ascent + metrics.descent) * 0.5 + dy;
                continue;
            }
            if color_glyph::is_emoji_modifier(ch) {
                continue;
            }
            let face = self.resolve_font(ch);
            let glyph_id = face.as_ref().map(|face| face.glyph_id(ch));
            if let (Some(face), Some((previous_font_id, previous_glyph_id)), Some(current)) =
                (face.as_ref(), previous, glyph_id)
            {
                if previous_font_id == face.id {
                    pen_x += face
                        .font
                        .as_scaled(px_scale_for_em(face.font.as_ref(), font_size))
                        .kern(previous_glyph_id, current);
                }
            }
            let mut glyph_key = GlyphCacheKey::new(
                face.as_ref().map(|face| face.id).unwrap_or(u32::MAX),
                ch,
                font_size,
                outline_width,
                self.supersampling,
            );
            glyph_key.rotation = key.rotation;
            let glyph = self.cached_glyph_by_key(glyph_key, face.as_ref());
            let advance = glyph.advance();
            if let CachedGlyph::Image(glyph) = glyph {
                let origin_y = if glyph.color.is_some() {
                    picture_center
                } else {
                    baseline
                };
                let [x, y] = axes.apply(pen_x, origin_y);
                glyphs.push(PreparedGlyphPlacement {
                    mask_x: x + glyph.offset_x,
                    origin_y: y,
                    glyph,
                });
            }
            pen_x += advance;
            previous = face
                .as_ref()
                .and_then(|face| glyph_id.map(|glyph_id| (face.id, glyph_id)));
        }
        PreparedTextLayout {
            metrics,
            glyphs: glyphs.into_boxed_slice(),
            rotation: key.rotation,
        }
    }

    fn resolve_font(&self, ch: char) -> Option<DanmakuFontFace> {
        if self.selected_before_primary {
            if let Some(font) = self.selected_fonts.iter().find(|font| font.has_glyph(ch)) {
                return Some(font.clone());
            }
        }
        if color_glyph::is_emoji(ch)
            && let Some(face) = cache_guard(&self.fallback_fonts).resolve_emoji(ch)
        {
            return Some(face);
        }
        if let Some(font) = self.primary_font() {
            if font.has_glyph(ch) {
                return Some(font.clone());
            }
        }
        if !self.selected_before_primary {
            if let Some(font) = self.selected_fonts.iter().find(|font| font.has_glyph(ch)) {
                return Some(font.clone());
            }
        }
        cache_guard(&self.fallback_fonts).resolve(ch)
    }

    pub fn render_plan(&self, layout: &DanmakuFrameLayout) -> DanmakuRenderPlan {
        if layout.items.is_empty() {
            return DanmakuRenderPlan::empty(layout.media_time, layout.generation, layout.viewport);
        }
        self.snapshot_atlases().render(layout, 1.0)
    }

    fn snapshot_atlases(&self) -> presentation::Atlases {
        cache_guard(&self.glyph_cache).snapshot()
    }

    fn cached_glyph_by_key(
        &self,
        key: GlyphCacheKey,
        face: Option<&DanmakuFontFace>,
    ) -> CachedGlyph {
        if let Some(glyph) = cache_guard(&self.glyph_cache).get(key) {
            return glyph;
        }
        // A font resolver or the browser may be called. Never hold the
        // shared cache lock across that work.
        let glyph = self.rasterize_glyph(key, face);
        cache_guard(&self.glyph_cache).insert(&glyph)
    }

    fn rasterize_glyph(
        &self,
        key: GlyphCacheKey,
        face: Option<&DanmakuFontFace>,
    ) -> RasterizedGlyph {
        #[cfg(target_arch = "wasm32")]
        if color_glyph::is_emoji(key.ch)
            && let Some(bitmap) = color_glyph::render_in_browser(key.ch)
        {
            return RasterizedGlyph::picture(key, bitmap);
        }
        if let Some(font) = face {
            return rasterize_font_glyph(&font.font, key);
        }
        rasterize_fallback_glyph(&self.shaper, key)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphCacheKey {
    font_id: u32,
    ch: char,
    font_size_milli: u32,
    outline_radius: u8,
    rotation: Rotation,
    raster_scale: u8,
}

impl GlyphCacheKey {
    fn new(
        font_id: u32,
        ch: char,
        font_size: f32,
        outline_width: f32,
        supersampling: bool,
    ) -> Self {
        Self {
            font_id,
            ch,
            font_size_milli: (sanitize_f32(font_size, DEFAULT_NATIVE_FONT_SIZE).max(1.0) * 1000.0)
                .round() as u32,
            outline_radius: raster_radius(outline_width),
            rotation: Rotation::default(),
            raster_scale: if supersampling && font_size <= MAX_SUPERSAMPLED_FONT_SIZE {
                2
            } else {
                1
            },
        }
    }

    fn font_size(self) -> f32 {
        self.font_size_milli as f32 / 1000.0
    }

    fn raster_scale(self) -> f32 {
        if self.font_size_milli > (MAX_RASTER_EM * 1000.0) as u32 {
            MAX_RASTER_EM / self.font_size()
        } else {
            f32::from(self.raster_scale)
        }
    }

    fn raster_pad(self) -> i32 {
        self.raster_outline_radius() + 2 * i32::from(self.raster_scale)
    }

    fn raster_outline_radius(self) -> i32 {
        (f32::from(self.outline_radius) * self.raster_scale()).round() as i32
    }
}

#[derive(Debug, Clone, PartialEq)]
struct RasterizedGlyph {
    key: GlyphCacheKey,
    width: u32,
    height: u32,
    stride: usize,
    fill_alpha: Vec<u8>,
    outline_alpha: Vec<u8>,
    offset_x: f32,
    offset_y: f32,
    advance: f32,
    /// An emoji's picture, which replaces the masks.
    color: Option<Arc<ColorBitmap>>,
}

// Validate physical dimensions before allocating either mask. A face may
// have bounds much wider than its em (for example a multi-glyph ligature).
fn raster_dimensions(width: f32, height: f32, pad: u32) -> Option<(u32, u32)> {
    let side = |value: f32| {
        if !value.is_finite() || value < 0.0 {
            return None;
        }
        let padded = (value.ceil().max(1.0) as u32).checked_add(2 * pad)?;
        (padded <= atlas::GLYPH_ATLAS_WIDTH).then_some(padded)
    };
    Some((side(width)?, side(height)?))
}

impl RasterizedGlyph {
    /// An emoji. Its shape goes in the outline mask, so it gets the outline and
    /// shadow of the text around it from the same pass; the picture covers the
    /// inside, and no fill is drawn.
    fn picture(key: GlyphCacheKey, bitmap: Arc<ColorBitmap>) -> Self {
        let font_size = key.font_size();
        let raster_scale = key.raster_scale();
        let radius = key.raster_outline_radius();
        let pad = key.raster_pad();
        let advance = bitmap.advance * font_size;
        let Some((bitmap, top)) = key.rotation.picture(bitmap) else {
            return Self::empty(key, advance);
        };
        let Some((width, height)) = raster_dimensions(
            bitmap.em_width * font_size * raster_scale,
            bitmap.em_height * font_size * raster_scale,
            pad as u32,
        ) else {
            return Self::empty(key, advance);
        };
        let drawn_width = width as i32 - pad * 2;
        let drawn_height = height as i32 - pad * 2;
        let stride = width as usize;
        let mut shape = vec![0u8; stride * height as usize];
        for y in 0..drawn_height {
            let source_y = (y as u32 * bitmap.height / drawn_height as u32).min(bitmap.height - 1);
            for x in 0..drawn_width {
                let source_x = (x as u32 * bitmap.width / drawn_width as u32).min(bitmap.width - 1);
                let alpha = (source_y * bitmap.width + source_x) as usize * 4 + 3;
                shape[(y + pad) as usize * stride + (x + pad) as usize] = bitmap.rgba[alpha];
            }
        }
        let outline_alpha = dilate_alpha(&shape, width, height, stride, radius);
        Self {
            key,
            width,
            height,
            stride,
            fill_alpha: vec![0; shape.len()],
            outline_alpha,
            offset_x: bitmap.left * font_size - pad as f32 / raster_scale,
            offset_y: top * font_size - pad as f32 / raster_scale,
            advance,
            color: Some(bitmap),
        }
    }

    fn empty(key: GlyphCacheKey, advance: f32) -> Self {
        Self {
            key,
            width: 0,
            height: 0,
            stride: 0,
            fill_alpha: Vec::new(),
            outline_alpha: Vec::new(),
            offset_x: 0.0,
            offset_y: 0.0,
            advance,
            color: None,
        }
    }

    fn has_bitmap(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.stride >= self.width as usize
            && self.fill_alpha.len() >= self.required_len()
            && self.outline_alpha.len() >= self.required_len()
    }

    fn required_len(&self) -> usize {
        self.stride.saturating_mul(self.height as usize)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct PackedGlyph {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextMeasure {
    pub width: f32,
    pub height: f32,
    pub ascent: f32,
    pub descent: f32,
}

impl DanmakuColor {
    fn from_decimal(value: u32) -> Self {
        Self::rgb_u8(
            ((value >> 16) & 0xff) as u8,
            ((value >> 8) & 0xff) as u8,
            (value & 0xff) as u8,
        )
    }

    fn from_argb(value: u32) -> Self {
        Self {
            red: ((value >> 16) & 0xff) as f32 / 255.0,
            green: ((value >> 8) & 0xff) as f32 / 255.0,
            blue: (value & 0xff) as f32 / 255.0,
            alpha: ((value >> 24) & 0xff) as f32 / 255.0,
        }
    }
}

fn mode_to_dfm_type_code(mode: DanmakuMode) -> i32 {
    match mode {
        DanmakuMode::Scroll => 1,
        DanmakuMode::ScrollReverse => 6,
        DanmakuMode::Top => 5,
        DanmakuMode::Bottom => 4,
        DanmakuMode::Special => 7,
    }
}

fn dfm_type_code_to_mode(type_code: i32) -> DanmakuMode {
    DanmakuMode::from_bilibili_mode(type_code.max(0) as u32)
}

fn color_to_argb(color: DanmakuColor) -> i32 {
    let alpha = color.alpha.clamp(0.0, 1.0).mul_add(255.0, 0.0).round() as u32;
    let red = (color.red.clamp(0.0, 1.0) * 255.0).round() as u32;
    let green = (color.green.clamp(0.0, 1.0) * 255.0).round() as u32;
    let blue = (color.blue.clamp(0.0, 1.0) * 255.0).round() as u32;
    ((alpha << 24) | (red << 16) | (green << 8) | blue) as i32
}

/// Preserve negative-time clamping while rejecting unrepresentable durations.
pub(crate) fn item_duration(seconds: f64) -> Option<Duration> {
    if !seconds.is_finite() {
        return None;
    }
    Duration::try_from_secs_f64(seconds.max(0.0)).ok()
}

pub(crate) fn scroll_duration_for_viewport(
    config: &DanmakuLayoutConfig,
    viewport: DanmakuViewport,
) -> Duration {
    let duration_seconds = sanitize_f32(config.scroll_duration_seconds, 10.0).max(1.0);
    let speed_factor = sanitize_f32(config.scroll_speed_factor, 1.0).max(0.001);
    let logical_width = viewport.width as f32 / viewport.scale_factor.max(0.001);
    let width_scale = (logical_width / SCROLL_DURATION_REFERENCE_LOGICAL_WIDTH).clamp(
        SCROLL_DURATION_MIN_WIDTH_SCALE,
        SCROLL_DURATION_MAX_WIDTH_SCALE,
    );
    let millis = duration_seconds * width_scale * 1000.0 / speed_factor;
    Duration::from_millis(millis.max(1.0).round() as u64)
}

fn scale_offset(offset: [f32; 2], scale_factor: f32) -> [f32; 2] {
    let scale_factor = sanitize_f32(scale_factor, 1.0).max(0.001);
    [offset[0] * scale_factor, offset[1] * scale_factor]
}

fn shadow_style_alpha(style: DanmakuShadowStyle) -> f32 {
    match style {
        DanmakuShadowStyle::None => 0.0,
        DanmakuShadowStyle::Soft => 0.34,
        DanmakuShadowStyle::Medium => 0.44,
        DanmakuShadowStyle::Strong => 0.55,
    }
}

fn sanitize_f32(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

fn load_configured_font(family: &str, file_path: &str, face_index: u32) -> Option<FontArc> {
    let file_path = file_path.trim();
    if !file_path.is_empty() {
        match load_font_from_path(Path::new(file_path), face_index) {
            Ok(font) => return Some(font),
            Err(error) => {
                crate::trace::diagnostic(
                    serde_json::json!({
                        "event": "danmaku_custom_font",
                        "stage": "rejected",
                        "path": file_path,
                        "faceIndex": face_index,
                        "bytes": error.bytes,
                        "maxBytes": MAX_CUSTOM_DANMAKU_FONT_BYTES,
                        "reason": error.reason,
                        "detail": error.detail,
                        "fallback": if family.trim().is_empty() { "default" } else { "family_then_default" },
                    })
                    .to_string(),
                );
            }
        }
    }

    let family = family.trim();
    if !family.is_empty() {
        if let Some(font) = load_font_family(family) {
            return Some(font);
        }
    }

    load_default_font()
}

fn load_selected_fonts(
    attachments: &[SubtitleFontAttachment],
    first_font_id: u32,
) -> Vec<DanmakuFontFace> {
    let mut fonts = Vec::new();
    for attachment in attachments {
        let mut database = fontdb::Database::new();
        database.load_font_source(fontdb::Source::Binary(Arc::new(attachment.data.clone())));
        let face_indices = database.faces().map(|face| face.index).collect::<Vec<_>>();
        for face_index in face_indices {
            if let Some(font) = load_shared_font_data(attachment.data.clone(), face_index) {
                let id = first_font_id.saturating_add(fonts.len() as u32);
                fonts.push(DanmakuFontFace::new(id, font));
            }
        }
    }
    fonts
}

#[derive(Debug, PartialEq, Eq)]
struct CustomDanmakuFontError {
    reason: &'static str,
    detail: String,
    bytes: u64,
}

fn load_font_from_path(
    path: &Path,
    face_index: u32,
) -> std::result::Result<FontArc, CustomDanmakuFontError> {
    let metadata = fs::metadata(path).map_err(|error| CustomDanmakuFontError {
        reason: "metadata_failed",
        detail: error.to_string(),
        bytes: 0,
    })?;
    let bytes = metadata.len();
    if !metadata.is_file() {
        return Err(CustomDanmakuFontError {
            reason: "not_regular_file",
            detail: "custom font path is not a regular file".to_string(),
            bytes,
        });
    }
    if bytes > MAX_CUSTOM_DANMAKU_FONT_BYTES {
        return Err(CustomDanmakuFontError {
            reason: "file_too_large",
            detail: format!(
                "custom font exceeds {} byte limit",
                MAX_CUSTOM_DANMAKU_FONT_BYTES
            ),
            bytes,
        });
    }

    let file = File::open(path).map_err(|error| CustomDanmakuFontError {
        reason: "read_failed",
        detail: error.to_string(),
        bytes,
    })?;
    let mut data = Vec::with_capacity(usize::try_from(bytes).unwrap_or(0));
    file.take(MAX_CUSTOM_DANMAKU_FONT_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|error| CustomDanmakuFontError {
            reason: "read_failed",
            detail: error.to_string(),
            bytes,
        })?;
    if data.len() as u64 > MAX_CUSTOM_DANMAKU_FONT_BYTES {
        return Err(CustomDanmakuFontError {
            reason: "file_too_large",
            detail: format!(
                "custom font exceeds {} byte limit",
                MAX_CUSTOM_DANMAKU_FONT_BYTES
            ),
            bytes: data.len() as u64,
        });
    }
    if let Some(font) = load_font_data(data.clone(), face_index) {
        return Ok(font);
    }

    let mut db = fontdb::Database::new();
    db.load_font_data(data);
    db.faces()
        .find(|face| face.index == face_index)
        .and_then(|face| load_fontdb_face(&db, face.id))
        .ok_or_else(|| CustomDanmakuFontError {
            reason: "invalid_font",
            detail: format!("font contains no loadable face at index {face_index}"),
            bytes,
        })
}

fn load_font_family(family: &str) -> Option<FontArc> {
    let db = crate::system_font::database();
    let query = fontdb::Query {
        families: &[fontdb::Family::Name(family)],
        weight: fontdb::Weight::NORMAL,
        stretch: fontdb::Stretch::Normal,
        style: fontdb::Style::Normal,
    };
    db.query(&query).and_then(|id| load_fontdb_face(db, id))
}

fn load_fontdb_face(db: &fontdb::Database, id: fontdb::ID) -> Option<FontArc> {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some((fontdb::Source::File(path), index)) = db.face_source(id) {
        return map_font_file(&path, index);
    }
    db.with_face_data(id, |data, face_index| {
        load_font_data(data.to_vec(), face_index)
    })
    .flatten()
}

fn load_font_data(data: Vec<u8>, face_index: u32) -> Option<FontArc> {
    FontVec::try_from_vec_and_index(data, face_index)
        .map(FontArc::new)
        .ok()
}

/// System fonts run to tens of megabytes, so they stay mapped from their file.
#[cfg(not(target_arch = "wasm32"))]
fn map_font_file(path: &Path, face_index: u32) -> Option<FontArc> {
    let file = std::fs::File::open(path).ok()?;
    // SAFETY: system font files do not change while the system runs.
    let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    SharedFont::try_new(Arc::new(map), face_index).map(FontArc::new)
}

type FontBytes = Arc<dyn AsRef<[u8]> + Send + Sync>;

#[derive(Clone)]
struct SharedFont {
    // This field must be dropped before `data`, because its internal references
    // point into the memory kept alive by `data`.
    font: FontRef<'static>,
    data: FontBytes,
}

impl SharedFont {
    fn try_new(data: FontBytes, face_index: u32) -> Option<Self> {
        let bytes = (*data).as_ref();
        // SAFETY: `bytes` points into the memory owned by `data`, which does not
        // move. The Arc is stored in the same value and is declared after
        // `font`, so it remains alive until all references held by FontRef have
        // been dropped.
        let bytes = unsafe { std::slice::from_raw_parts(bytes.as_ptr(), bytes.len()) };
        let font = FontRef::try_from_slice_and_index(bytes, face_index).ok()?;
        Some(Self { font, data })
    }
}

impl Font for SharedFont {
    fn units_per_em(&self) -> Option<f32> {
        self.font.units_per_em()
    }

    fn ascent_unscaled(&self) -> f32 {
        self.font.ascent_unscaled()
    }

    fn descent_unscaled(&self) -> f32 {
        self.font.descent_unscaled()
    }

    fn line_gap_unscaled(&self) -> f32 {
        self.font.line_gap_unscaled()
    }

    fn italic_angle(&self) -> f32 {
        self.font.italic_angle()
    }

    fn glyph_id(&self, c: char) -> GlyphId {
        self.font.glyph_id(c)
    }

    fn h_advance_unscaled(&self, id: GlyphId) -> f32 {
        self.font.h_advance_unscaled(id)
    }

    fn h_side_bearing_unscaled(&self, id: GlyphId) -> f32 {
        self.font.h_side_bearing_unscaled(id)
    }

    fn v_advance_unscaled(&self, id: GlyphId) -> f32 {
        self.font.v_advance_unscaled(id)
    }

    fn v_side_bearing_unscaled(&self, id: GlyphId) -> f32 {
        self.font.v_side_bearing_unscaled(id)
    }

    fn kern_unscaled(&self, first: GlyphId, second: GlyphId) -> f32 {
        self.font.kern_unscaled(first, second)
    }

    fn outline(&self, id: GlyphId) -> Option<Outline> {
        self.font.outline(id)
    }

    fn glyph_count(&self) -> usize {
        self.font.glyph_count()
    }

    fn codepoint_ids(&self) -> CodepointIdIter<'_> {
        self.font.codepoint_ids()
    }

    fn glyph_raster_image2(&self, id: GlyphId, pixel_size: u16) -> Option<v2::GlyphImage<'_>> {
        self.font.glyph_raster_image2(id, pixel_size)
    }

    fn glyph_svg_image(&self, id: GlyphId) -> Option<GlyphSvg<'_>> {
        self.font.glyph_svg_image(id)
    }

    fn font_data(&self) -> &[u8] {
        (*self.data).as_ref()
    }
}

fn load_shared_font_data(data: Arc<[u8]>, face_index: u32) -> Option<FontArc> {
    SharedFont::try_new(Arc::new(data), face_index).map(FontArc::new)
}

/// A face given to the player, then the system's, then the one built in.
pub(crate) fn load_default_font() -> Option<FontArc> {
    #[cfg(not(target_arch = "wasm32"))]
    if !cfg!(test)
        && !crate::font::has_given_fallback_font()
        && let Some(font) = crate::system_font::fallback()
        && let Some(font) = map_font_file(&font.path, font.index)
    {
        return Some(font);
    }
    let font = crate::font::fallback_font()?;
    load_shared_font_data(font.data, font.index)
}

fn rasterize_font_glyph(font: &FontArc, key: GlyphCacheKey) -> RasterizedGlyph {
    #[cfg(not(target_arch = "wasm32"))]
    if color_glyph::is_emoji(key.ch)
        && let Some(bitmap) = color_glyph::render(font, color_glyph::glyph_id(font, key.ch))
    {
        return RasterizedGlyph::picture(key, bitmap);
    }
    let font_size = key.font_size();
    // Advance/kerning stay in display pixels. Only the outline raster has
    // more samples; its bearings and quad dimensions are mapped back once.
    let raster_scale = key.raster_scale();
    let scaled = font.as_scaled(px_scale_for_em(font, font_size));
    let glyph_id = scaled.glyph_id(key.ch);
    let advance = scaled.h_advance(glyph_id).max(0.0);
    if key.ch.is_whitespace() {
        return RasterizedGlyph::empty(key, advance.max(font_size * 0.35));
    }
    let glyph = Glyph {
        id: glyph_id,
        scale: px_scale_for_em(font, font_size * raster_scale),
        position: ab_glyph::point(0.0, 0.0),
    };
    let Some(outlined) = key.rotation.outline(font, glyph) else {
        return RasterizedGlyph::empty(key, advance.max(font_size * 0.5));
    };
    rasterize_outline(key, advance, outlined)
}

fn rasterize_outline(
    key: GlyphCacheKey,
    advance: f32,
    outlined: ab_glyph::OutlinedGlyph,
) -> RasterizedGlyph {
    let raster_scale = key.raster_scale();
    let bounds = outlined.px_bounds();
    let radius = key.raster_outline_radius();
    let pad = key.raster_pad();
    let Some((width, height)) = raster_dimensions(bounds.width(), bounds.height(), pad as u32)
    else {
        return RasterizedGlyph::empty(key, advance);
    };
    let stride = width as usize;
    let mut fill_alpha = vec![0u8; stride * height as usize];
    outlined.draw(|x, y, coverage| {
        let px = x as i32 + pad;
        let py = y as i32 + pad;
        if px < 0 || py < 0 || px >= width as i32 || py >= height as i32 {
            return;
        }
        let index = py as usize * stride + px as usize;
        let value = (coverage.clamp(0.0, 1.0) * 255.0).round() as u8;
        fill_alpha[index] = fill_alpha[index].max(value);
    });
    let outline_alpha = if key.outline_radius > 0 {
        dilate_alpha(&fill_alpha, width, height, stride, radius)
    } else {
        fill_alpha.clone()
    };
    RasterizedGlyph {
        key,
        width,
        height,
        stride,
        fill_alpha,
        outline_alpha,
        offset_x: (bounds.min.x.floor() - pad as f32) / raster_scale,
        offset_y: (bounds.min.y.floor() - pad as f32) / raster_scale,
        advance,
        color: None,
    }
}

fn rasterize_fallback_glyph(shaper: &TextShaper, key: GlyphCacheKey) -> RasterizedGlyph {
    let font_size = key.font_size();
    if key.ch.is_whitespace() {
        return RasterizedGlyph::empty(key, font_size * 0.35);
    }
    let text = key.ch.to_string();
    let metrics = shaper.measure(&text, font_size);
    let raster_scale = key.raster_scale();
    if key.rotation != Rotation::default() {
        let glyph = GlyphId(0).with_scale(font_size * raster_scale);
        let placeholder = key.rotation.placeholder(
            glyph,
            metrics.width,
            metrics.ascent,
            metrics.height,
            raster_scale,
        );
        return rasterize_outline(key, metrics.width.max(font_size * 0.5), placeholder);
    }
    let radius = key.raster_outline_radius();
    let pad = key.raster_pad() as u32;
    let Some((width, height)) = raster_dimensions(
        metrics.width * raster_scale,
        metrics.height * raster_scale,
        pad,
    ) else {
        return RasterizedGlyph::empty(key, metrics.width.max(font_size * 0.5));
    };
    let stride = width as usize;
    let mut fill_alpha = vec![0u8; stride * height as usize];
    for y in pad..height.saturating_sub(pad) {
        for x in pad..width.saturating_sub(pad) {
            let border = x == pad
                || y == pad
                || x + 1 == width.saturating_sub(pad)
                || y + 1 == height.saturating_sub(pad);
            fill_alpha[y as usize * stride + x as usize] = if border { 180 } else { 230 };
        }
    }
    let outline_alpha = if key.outline_radius > 0 {
        dilate_alpha(&fill_alpha, width, height, stride, radius)
    } else {
        fill_alpha.clone()
    };
    RasterizedGlyph {
        key,
        width,
        height,
        stride,
        fill_alpha,
        outline_alpha,
        offset_x: -(pad as f32) / raster_scale,
        offset_y: -metrics.ascent - pad as f32 / raster_scale,
        advance: metrics.width.max(font_size * 0.5),
        color: None,
    }
}

fn dilate_alpha(input: &[u8], width: u32, height: u32, stride: usize, radius: i32) -> Vec<u8> {
    if radius <= 0 {
        return input.to_vec();
    }
    // A circular stroke avoids the square corners of a box dilation. Sliding
    // row maxima keep the supersampled outline O(radius * pixels), rather
    // than scanning a full square for every output pixel.
    let mut output = vec![0; input.len()];
    let mut queue = VecDeque::<usize>::new();
    for oy in -radius..=radius {
        let span = ((radius * radius - oy * oy) as f32).sqrt().floor() as usize;
        for y in 0..height as i32 {
            let source_y = y + oy;
            if source_y < 0 || source_y >= height as i32 {
                continue;
            }
            let row = &input[source_y as usize * stride..][..width as usize];
            queue.clear();
            let mut next = 0;
            for x in 0..width as usize {
                let right = (x + span + 1).min(width as usize);
                while next < right {
                    while queue.back().is_some_and(|&i| row[i] <= row[next]) {
                        queue.pop_back();
                    }
                    queue.push_back(next);
                    next += 1;
                }
                let left = x.saturating_sub(span);
                while queue.front().is_some_and(|&i| i < left) {
                    queue.pop_front();
                }
                let index = y as usize * stride + x;
                output[index] =
                    output[index].max(row[*queue.front().expect("nonempty row window")]);
            }
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NIPAPLAY_FALLBACK_FONT;
    use std::collections::BTreeSet;

    #[test]
    fn danmaku_colors_keep_opaque_fills_and_contrasting_outlines() {
        let colors = [
            (DanmakuColor::WHITE, [0.0, 0.0, 0.0, 1.0]),
            (DanmakuColor::rgb_u8(0, 0, 0), [1.0, 1.0, 1.0, 1.0]),
            (DanmakuColor::rgb_u8(32, 32, 32), [1.0, 1.0, 1.0, 1.0]),
            (DanmakuColor::rgb_u8(0, 0, 255), [0.0, 0.0, 0.0, 1.0]),
            (DanmakuColor::rgb_u8(204, 0, 0), [0.0, 0.0, 0.0, 1.0]),
            (DanmakuColor::rgb_u8(128, 0, 0), [0.0, 0.0, 0.0, 1.0]),
            (DanmakuColor::rgb_u8(255, 255, 0), [0.0, 0.0, 0.0, 1.0]),
            (DanmakuColor::rgb_u8(255, 0, 0), [0.0, 0.0, 0.0, 1.0]),
        ];
        for (color, outline) in colors {
            let timeline = DanmakuTimeline::new(vec![DanmakuItem {
                color,
                ..item(0.0, "彩色弹幕", DanmakuMode::Top)
            }])
            .unwrap();
            for supersampling in [false, true] {
                let mut engine = DfmLayoutEngine::new(
                    timeline.clone(),
                    DanmakuLayoutConfig {
                        supersampling,
                        ..DanmakuLayoutConfig::default()
                    },
                );
                let plan =
                    engine.render_plan(Duration::from_secs(1), DanmakuViewport::new(640, 360), 1);
                assert!(!plan.items.is_empty());
                for glyph in &plan.items {
                    assert_eq!(glyph.color_rgba, color.rgba(1.0));
                    assert_eq!(glyph.outline_rgba, outline);
                }
                let mut config = engine.config().clone();
                config.opacity = 0.5;
                assert_eq!(engine.apply_config(config), DanmakuConfigChange::PaintOnly);
                let translucent = engine.render_plan(Duration::from_secs(1), plan.viewport, 1);
                for glyph in &translucent.items {
                    assert_eq!(glyph.color_rgba, color.rgba(0.5));
                    assert_eq!(&glyph.outline_rgba[..3], &outline[..3]);
                    assert_eq!(glyph.outline_rgba[3], 0.5);
                }
            }
        }
        let transparent_black = DanmakuColor {
            alpha: 0.5,
            ..DanmakuColor::rgb_u8(0, 0, 0)
        };
        assert_eq!(transparent_black.outline_rgba(0.5), [1.0, 1.0, 1.0, 0.25]);
    }

    #[test]
    fn retained_font_preview_keeps_its_atlas_while_new_masks_are_packed() {
        let viewport = DanmakuViewport::new(640, 360);
        let mut engine = DfmLayoutEngine::new(
            DanmakuTimeline::new(vec![item(0.0, "彩色弹幕", DanmakuMode::Top)]).unwrap(),
            DanmakuLayoutConfig::default(),
        );
        let prepared = engine.prepare(viewport, 1);
        let frame = prepared.frame_layout(Duration::from_secs(1), 1);
        let before = prepared.render_plan_scaled(&frame, 1.0);
        let mut config = engine.config().clone();
        config.font_size *= 1.5;
        engine.set_config(config);
        let replacement = engine.prepare(viewport, 1);
        assert_ne!(
            replacement.atlases.masks.as_ref().unwrap().version,
            before.atlas.as_ref().unwrap().version
        );
        let preview = prepared.render_plan_scaled(&frame, 1.5);
        assert!(Arc::ptr_eq(
            preview.atlas.as_ref().unwrap(),
            before.atlas.as_ref().unwrap()
        ));
        assert_eq!(preview.items[0].tex_rect, before.items[0].tex_rect);
        assert_eq!(preview.items[0].rect[2], before.items[0].rect[2] * 1.5);
    }

    #[test]
    fn source_opacity_is_not_squared_by_dfm_color_round_trip() {
        let timeline = DanmakuTimeline::new(vec![DanmakuItem {
            color: DanmakuColor {
                alpha: 0.5,
                ..DanmakuColor::WHITE
            },
            opacity: 0.5,
            ..item(0.0, "透明度", DanmakuMode::Top)
        }])
        .unwrap();
        let mut engine = DfmLayoutEngine::new(
            timeline,
            DanmakuLayoutConfig {
                opacity: 0.8,
                ..DanmakuLayoutConfig::default()
            },
        );
        let plan = engine.render_plan(Duration::from_secs(1), DanmakuViewport::new(640, 360), 1);
        assert!(!plan.items.is_empty());
        for glyph in &plan.items {
            // The color and DFM opacity each have one 8-bit quantization.
            assert!((glyph.color_rgba[3] - 0.5 * 0.5 * 0.8).abs() < 0.002);
            assert!((glyph.outline_rgba[3] - glyph.color_rgba[3]).abs() < 1e-6);
        }
    }

    #[test]
    fn supersampling_preserves_layout_motion_and_display_size() {
        let timeline = DanmakuTimeline::new(vec![
            item(0.0, "清晰弹幕 Aa", DanmakuMode::Scroll),
            item(0.0, "顶部字幕", DanmakuMode::Top),
            item(0.0, "底部字幕", DanmakuMode::Bottom),
        ])
        .unwrap();
        for density in [1.0, 1.7725, 2.0] {
            let viewport = DanmakuViewport::with_scale(1920, 1080, density);
            let mut native = DfmLayoutEngine::new(
                timeline.clone(),
                DanmakuLayoutConfig {
                    supersampling: false,
                    ..DanmakuLayoutConfig::default()
                },
            );
            let mut high = DfmLayoutEngine::new(timeline.clone(), DanmakuLayoutConfig::default());
            for time in [0.5, 1.5] {
                let time = Duration::from_secs_f64(time);
                let a = native.frame_layout(time, viewport, 1);
                let b = high.frame_layout(time, viewport, 1);
                assert_eq!(a.items.len(), b.items.len());
                assert!(!a.items.is_empty());
                for (a, b) in a.items.iter().zip(&b.items) {
                    assert_eq!((a.x, a.y), (b.x, b.y));
                    assert_eq!(a.text_layout.metrics, b.text_layout.metrics);
                    for (a, b) in a.text_layout.glyphs.iter().zip(&b.text_layout.glyphs) {
                        assert_close(a.mask_x - a.glyph.offset_x, b.mask_x - b.glyph.offset_x);
                        assert_eq!(a.glyph.advance, b.glyph.advance);
                        assert_eq!(b.glyph.key.raster_scale, 2);
                        assert!(
                            (a.glyph.mask.width as f32 - b.glyph.mask.width as f32 / 2.0).abs()
                                <= 1.0
                        );
                        assert!((a.glyph.offset_x - b.glyph.offset_x).abs() <= 0.5);
                        assert!((a.glyph.offset_y - b.glyph.offset_y).abs() <= 0.5);
                    }
                }
                let plan = high.rasterizer.render_plan(&b);
                let atlas = plan.atlas.as_ref().unwrap();
                for glyph in &plan.items {
                    assert_close(glyph.tex_rect[2] * atlas.width as f32, glyph.rect[2] * 2.0);
                    assert_close(glyph.tex_rect[3] * atlas.height as f32, glyph.rect[3] * 2.0);
                }
            }
        }
    }

    #[test]
    fn extreme_zoom_preserves_logical_metrics_with_bounded_masks() {
        let key = GlyphCacheKey::new(0, 'X', 16384.0, 2.0, true);
        assert_eq!(key.font_size() * key.raster_scale(), MAX_RASTER_EM);
        let shaper = TextShaper::default();
        let glyph = rasterize_fallback_glyph(&shaper, key);
        assert_eq!(
            glyph.advance,
            shaper
                .measure("X", key.font_size())
                .width
                .max(key.font_size() * 0.5)
        );
        assert!(
            glyph.width <= atlas::GLYPH_ATLAS_WIDTH && glyph.height <= atlas::GLYPH_ATLAS_WIDTH
        );
        assert!(glyph.has_bitmap());
        let emoji = Arc::new(ColorBitmap {
            width: 1,
            height: 1,
            rgba: vec![255; 4],
            left: 0.0,
            em_width: 1.0,
            em_height: 1.0,
            advance: 1.2,
        });
        let picture = RasterizedGlyph::picture(key, Arc::clone(&emoji));
        assert_eq!(picture.advance, key.font_size() * 1.2);
        assert_eq!(
            (picture.width - 4) as f32 / key.raster_scale(),
            key.font_size()
        );
        let broken = RasterizedGlyph::picture(
            key,
            Arc::new(ColorBitmap {
                width: 0,
                ..(*emoji).clone()
            }),
        );
        assert!(!broken.has_bitmap());
        assert_eq!(broken.advance, picture.advance);
        for oversized in [
            f32::INFINITY,
            f32::NAN,
            f32::MAX,
            -1.0,
            atlas::GLYPH_ATLAS_WIDTH as f32,
        ] {
            assert!(raster_dimensions(oversized, 8.0, 2).is_none());
            assert!(raster_dimensions(8.0, oversized, 2).is_none());
        }
    }

    #[test]
    fn supersampling_toggle_rebuilds_atlas_and_large_fonts_limit_raster_cost() {
        let timeline = DanmakuTimeline::new(vec![item(0.0, "字体", DanmakuMode::Top)]).unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let first = engine.render_plan(Duration::from_secs(1), DanmakuViewport::new(640, 360), 1);
        let mut config = engine.config().clone();
        config.supersampling = false;
        assert_eq!(engine.apply_config(config), DanmakuConfigChange::Layout);
        let second = engine.render_plan(Duration::from_secs(1), DanmakuViewport::new(640, 360), 2);
        assert_ne!(first.atlas.unwrap().version, second.atlas.unwrap().version);
        assert_eq!(
            GlyphCacheKey::new(0, '字', 129.0, 2.0, true).raster_scale,
            1
        );
    }

    #[test]
    #[ignore = "cold CJK masks and new comments reusing the same glyphs"]
    fn bench_danmaku_line_cache() {
        use std::time::Instant;
        let rasterizer = DanmakuTextRasterizer::default();
        let mut chars = (0x4e00..0x9fa6)
            .filter_map(char::from_u32)
            .filter(|&ch| {
                rasterizer
                    .primary_font()
                    .is_some_and(|face| face.has_glyph(ch))
            })
            .take(1536)
            .collect::<Vec<_>>();
        assert_eq!(chars.len(), 1536);
        let mut total = 0;
        let start = Instant::now();
        let mut cold = Duration::ZERO;
        for pass in 0..16 {
            for row in chars.chunks_exact(16) {
                let text: Arc<str> = row.iter().collect::<String>().into();
                let metrics = rasterizer.measure_for_layout(&text, 34.0, 2.0);
                let layout = rasterizer.prepare_text_layout_with_metrics(
                    text,
                    34.0,
                    2.0,
                    metrics,
                    Rotation::default(),
                );
                total += layout.glyphs.len();
            }
            if pass == 0 {
                cold = start.elapsed();
            }
            chars.rotate_left(1);
        }
        let warm = start.elapsed() - cold;
        let atlas = rasterizer.snapshot_atlases().masks.unwrap();
        let sum = |v: &[u8]| v.iter().map(|&x| u64::from(x)).sum::<u64>();
        let checksum = sum(&atlas.fill_alpha) + sum(&atlas.outline_alpha);
        assert_eq!(total, 1536 * 16);
        eprintln!(
            "glyphs={total} checksum={checksum} size={} cold_us={:.1} warm_us={:.1}",
            atlas.required_len() * 2,
            cold.as_secs_f64() * 1e6,
            warm.as_secs_f64() * 1e6
        );
        std::hint::black_box(&rasterizer);
    }

    #[test]
    fn round_outline_matches_disk_reference_with_padded_rows() {
        let (width, height, stride) = (13, 9, 16);
        let mut input = vec![0; stride * height as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                input[y * stride + x] = ((x * 37 + y * 19) % 256) as u8;
            }
        }
        for radius in [1, 2, 4, 16] {
            let actual = dilate_alpha(&input, width, height, stride, radius);
            for y in 0..height as i32 {
                for x in 0..width as i32 {
                    let mut expected = 0;
                    for dy in -radius..=radius {
                        for dx in -radius..=radius {
                            if dx * dx + dy * dy <= radius * radius
                                && (0..width as i32).contains(&(x + dx))
                                && (0..height as i32).contains(&(y + dy))
                            {
                                expected = expected
                                    .max(input[(y + dy) as usize * stride + (x + dx) as usize]);
                            }
                        }
                    }
                    assert_eq!(actual[y as usize * stride + x as usize], expected);
                }
            }
        }
        let mut dot = vec![0; 49];
        dot[24] = 255;
        let outline = dilate_alpha(&dot, 7, 7, 7, 2);
        assert_eq!(outline[24 + 2], 255);
        assert_eq!(outline[24 + 2 + 14], 0, "stroke corners must be round");
    }
    fn test_ttc() -> Vec<u8> {
        let source = NIPAPLAY_FALLBACK_FONT;
        let face_count = 2u32;
        let header_len = 12 + face_count as usize * 4;
        let first_offset = (header_len + 3) & !3;
        let second_offset = (first_offset + source.len() + 3) & !3;
        let mut collection = vec![0; second_offset + source.len()];
        collection[0..4].copy_from_slice(b"ttcf");
        collection[4..8].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        collection[8..12].copy_from_slice(&face_count.to_be_bytes());
        collection[12..16].copy_from_slice(&(first_offset as u32).to_be_bytes());
        collection[16..20].copy_from_slice(&(second_offset as u32).to_be_bytes());

        for (face_index, face_offset) in [first_offset, second_offset].into_iter().enumerate() {
            collection[face_offset..face_offset + source.len()].copy_from_slice(source);
            let table_count = u16::from_be_bytes([source[4], source[5]]) as usize;
            for table_index in 0..table_count {
                let record = 12 + table_index * 16;
                let source_offset =
                    u32::from_be_bytes(source[record + 8..record + 12].try_into().unwrap())
                        as usize;
                let collection_record = face_offset + record + 8;
                collection[collection_record..collection_record + 4]
                    .copy_from_slice(&((face_offset + source_offset) as u32).to_be_bytes());
                if face_index == 1 && &source[record..record + 4] == b"head" {
                    collection[face_offset + source_offset + 18..face_offset + source_offset + 20]
                        .copy_from_slice(&512u16.to_be_bytes());
                }
            }
        }
        collection
    }

    #[test]
    fn live_comments_keep_media_time_and_respect_a_disabled_track() {
        let mut session = DanmakuSession::new();
        session.replace_default_track(
            DanmakuTimeline::new(vec![item(1.0, "imported", DanmakuMode::Scroll)]).unwrap(),
            "file",
            DanmakuTrackSource::Json,
        );
        // The imported file starts 10 s late; a viewer sends at 5 s.
        session.set_global_offset(10_000_000);
        let live = session
            .push_live_item(item(5.0, "sent", DanmakuMode::Scroll))
            .unwrap();
        let shown = |session: &mut DanmakuSession, text: &str| {
            session
                .active_timeline()
                .items()
                .iter()
                .find(|item| item.text == text)
                .map(|item| item.pts)
        };
        assert_eq!(
            shown(&mut session, "imported"),
            Some(Duration::from_secs(11))
        );
        assert_eq!(shown(&mut session, "sent"), Some(Duration::from_secs(5)));

        // Changing the global offset later still leaves live comments in place.
        session.set_global_offset(-500_000);
        assert_eq!(shown(&mut session, "sent"), Some(Duration::from_secs(5)));
        // An offset on the live track itself still applies.
        assert!(session.set_track_offset(live, 1_000_000));
        assert_eq!(shown(&mut session, "sent"), Some(Duration::from_secs(6)));

        // Sending again keeps a track the user turned off hidden.
        assert!(session.set_track_enabled(live, false));
        assert_eq!(
            session
                .push_live_item(item(7.0, "later", DanmakuMode::Top))
                .unwrap(),
            live
        );
        assert_eq!(shown(&mut session, "sent"), None);
        assert_eq!(shown(&mut session, "later"), None);
        assert!(session.set_track_enabled(live, true));
        assert_eq!(shown(&mut session, "later"), Some(Duration::from_secs(8)));
    }

    pub(super) fn item(time: f64, text: &str, mode: DanmakuMode) -> DanmakuItem {
        DanmakuItem {
            id: 0,
            pts: Duration::from_secs_f64(time),
            text: text.to_string(),
            mode,
            font_size: 24.0,
            color: DanmakuColor::WHITE,
            opacity: 1.0,
            is_self: false,
            special: None,
        }
    }

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 0.001,
            "expected {actual} to be close to {expected}"
        );
    }

    fn selected_font(data: Vec<u8>) -> SubtitleFontAttachment {
        SubtitleFontAttachment::new("selected", None, Vec::new(), Arc::<[u8]>::from(data))
    }

    #[test]
    fn parses_json_long_and_short_fields() {
        let input = r##"{
            "comments": [
                {"time": 1.0, "content": "hello", "type": "scroll", "color": "#ff0000"},
                {"t": 2.0, "c": "top", "y": "top", "r": "rgb(0,255,0)"}
            ]
        }"##;
        let timeline = DanmakuTimeline::from_json(input).unwrap();

        assert_eq!(timeline.len(), 2);
        assert_eq!(timeline.items()[0].mode, DanmakuMode::Scroll);
        assert_eq!(timeline.items()[1].mode, DanmakuMode::Top);
        assert_eq!(timeline.items()[0].color.red, 1.0);
        assert_eq!(timeline.items()[1].color.green, 1.0);
    }

    #[test]
    fn parses_nipaplay_camel_case_item_fields() {
        let input = r#"[{"t":1,"c":"phone","y":"scroll","r":16777215,"fontSize":30,"isMe":true}]"#;
        let timeline = DanmakuTimeline::from_json(input).unwrap();

        assert_eq!(timeline.items()[0].font_size, 30.0);
        assert!(timeline.items()[0].is_self);
    }

    #[test]
    fn parses_json_ids_without_floating_point_rounding() {
        let input = r#"[
            {"id":9007199254740993,"time":1,"content":"first"},
            {"id":"18446744073709551615","time":2,"content":"second"}
        ]"#;
        let timeline = DanmakuTimeline::from_json(input).unwrap();

        assert_eq!(timeline.items()[0].id, 9_007_199_254_740_993);
        assert_eq!(timeline.items()[1].id, u64::MAX);
    }

    #[test]
    fn skips_finite_timestamps_that_cannot_fit_in_a_duration() {
        let xml = r#"<i><d p="1e100,1,25,16777215,0,0,0,0">broken</d><d p="2.0,1,25,16777215,0,0,0,1">good</d></i>"#;
        let timeline = DanmakuTimeline::from_bilibili_xml(xml).unwrap();
        assert_eq!(timeline.len(), 1);
        assert_eq!(timeline.items()[0].text, "good");
        let json =
            r#"{"comments":[{"time":"1e100","content":"broken"},{"time":2.0,"content":"good"}]}"#;
        let timeline = DanmakuTimeline::from_json(json).unwrap();
        assert_eq!(timeline.len(), 1);
        assert_eq!(timeline.items()[0].text, "good");
    }

    #[test]
    fn skips_items_with_non_finite_timestamps_instead_of_panicking() {
        // "1e400" parses as f64 infinity, which Duration::from_secs_f64
        // panics on; such an item must be skipped, not take the load down.
        let xml = r#"<i><d p="1e400,1,25,16777215,0,0,0,0">broken</d><d p="2.0,1,25,16777215,0,0,0,1">good</d></i>"#;
        let timeline = DanmakuTimeline::from_bilibili_xml(xml).unwrap();
        assert_eq!(timeline.len(), 1);
        assert_eq!(timeline.items()[0].text, "good");

        let json = r#"{"comments":[
            {"time":"1e400","content":"broken"},
            {"time":2.0,"content":"good"}
        ]}"#;
        let timeline = DanmakuTimeline::from_json(json).unwrap();
        assert_eq!(timeline.len(), 1);
        assert_eq!(timeline.items()[0].text, "good");
    }

    #[test]
    fn mounted_tracks_reindex_only_new_comments_and_keep_source_ids() {
        let mut first = item(2.0, "first", DanmakuMode::Scroll);
        first.id = u64::MAX;
        let mut second = item(1.0, "second", DanmakuMode::Scroll);
        second.id = u64::MAX;
        let source = DanmakuTimeline::new(vec![first, second]).unwrap();
        let mut mounted = DanmakuTimeline::default();
        mounted.append_layout_track(source.clone());
        mounted.append_layout_track(source.window(Duration::from_secs(1), Duration::from_secs(1)));
        assert_eq!(source.items()[0].id, u64::MAX);
        assert_eq!(source.items()[1].id, u64::MAX);
        assert_eq!(
            mounted
                .items()
                .iter()
                .map(|item| item.id)
                .collect::<Vec<_>>(),
            [1, 3, 2]
        );
    }

    #[test]
    fn session_allocates_layout_ids_independently_of_source_ids() {
        let mut first = item(1.0, "first", DanmakuMode::Scroll);
        first.id = u64::MAX;
        let mut second = item(2.0, "second", DanmakuMode::Scroll);
        second.id = u64::MAX;
        let timeline = DanmakuTimeline::new(vec![first, second]).unwrap();
        let mut session = DanmakuSession::from_timeline(timeline);

        let ids = session
            .active_timeline()
            .items()
            .iter()
            .map(|item| item.id)
            .collect::<Vec<_>>();
        assert_eq!(ids, vec![1, 2]);
    }

    #[test]
    fn parses_json_lines_and_xml() {
        let jsonl = r#"{"t":1,"c":"a","y":"bottom","r":16777215}
{"t":2,"c":"b","y":"scroll"}"#;
        let timeline = DanmakuTimeline::from_json_lines(jsonl).unwrap();
        assert_eq!(timeline.items()[0].mode, DanmakuMode::Bottom);

        let xml = r#"<i><d p="1.0,1,25,16777215,0,0,0,42">滚动&amp;测试</d><d p="2.0,5,25,16711680,0,0,0,0">顶部</d></i>"#;
        let timeline = DanmakuTimeline::from_bilibili_xml(xml).unwrap();
        assert_eq!(timeline.len(), 2);
        assert_eq!(timeline.items()[0].text, "滚动&测试");
        assert_eq!(timeline.items()[1].mode, DanmakuMode::Top);
    }

    #[test]
    fn dfm_layout_avoids_same_time_scroll_collision() {
        let timeline = DanmakuTimeline::new(vec![
            item(1.0, "wide comment", DanmakuMode::Scroll),
            item(1.0, "another comment", DanmakuMode::Scroll),
        ])
        .unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let prepared = engine.prepare(DanmakuViewport::new(640, 360), 7);

        assert_eq!(prepared.items().len(), 2);
        assert_ne!(prepared.items()[0].y, prepared.items()[1].y);
    }

    #[test]
    fn default_scroll_layout_uses_full_display_area_when_configured() {
        let timeline = DanmakuTimeline::new(
            (0..18)
                .map(|index| item(1.0, &format!("line {index}"), DanmakuMode::Scroll))
                .collect(),
        )
        .unwrap();
        let config = DanmakuLayoutConfig {
            track_gap_ratio: 0.0,
            merge_duplicates: false,
            allow_scroll_overwrite: false,
            ..DanmakuLayoutConfig::default()
        };
        let mut engine = DfmLayoutEngine::new(timeline, config);
        let prepared = engine.prepare(DanmakuViewport::new(640, 360), 7);
        let max_y = prepared
            .items()
            .iter()
            .map(|item| item.y)
            .fold(0.0, f32::max);

        assert!(
            max_y > 270.0,
            "display_area=1.0 should allow scroll rows into the lower viewport, got max y {max_y}"
        );
        assert!(
            max_y < 360.0,
            "scroll rows should still stay inside the viewport, got max y {max_y}"
        );
    }

    #[test]
    fn dense_default_layout_keeps_using_the_full_display_area() {
        let timeline = DanmakuTimeline::new(
            (0..960)
                .map(|index| {
                    let mut entry = item(
                        index as f64 / 80.0,
                        &format!("dense default {index}"),
                        DanmakuMode::Scroll,
                    );
                    entry.id = index + 1;
                    entry
                })
                .collect(),
        )
        .unwrap();
        let config = DanmakuLayoutConfig {
            merge_duplicates: false,
            display_area: 1.0,
            ..DanmakuLayoutConfig::default()
        };
        let mut engine = DfmLayoutEngine::new(timeline, config);
        let viewport = DanmakuViewport::new(640, 360);
        let prepared = engine.prepare(viewport, 7);
        let frame = prepared.frame_layout(Duration::from_secs_f64(10.0), 7);
        let max_y = frame
            .items
            .iter()
            .filter(|item| item.mode == DanmakuMode::Scroll)
            .map(|item| item.y)
            .fold(0.0, f32::max);

        assert!(
            max_y > viewport.height as f32 * 0.75,
            "dense default layout must keep using the full display area; max y={max_y}"
        );
    }

    #[test]
    fn frame_layout_uses_generation_and_media_time() {
        let timeline = DanmakuTimeline::new(vec![item(1.0, "sync", DanmakuMode::Scroll)]).unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let viewport = DanmakuViewport::new(640, 360);
        let layout = engine.frame_layout(Duration::from_secs_f64(1.5), viewport, 10);
        let stale = engine.frame_layout(Duration::from_secs_f64(1.5), viewport, 11);

        assert_eq!(layout.generation, 10);
        assert_eq!(layout.items.len(), 1);
        assert_eq!(stale.generation, 11);
    }

    #[test]
    fn generation_change_reuses_prepared_layout() {
        let timeline = DanmakuTimeline::new(vec![item(1.0, "seek", DanmakuMode::Scroll)]).unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let viewport = DanmakuViewport::new(640, 360);

        let first = engine.prepare(viewport, 1);
        let first_text = Arc::clone(&first.items()[0].text);
        let first_text_layout = Arc::clone(&first.items()[0].text_layout);
        let layout = engine.frame_layout(Duration::from_secs_f64(1.5), viewport, 2);
        let prepared = engine.prepared.as_ref().expect("prepared layout exists");

        assert_eq!(layout.generation, 2);
        assert!(Arc::ptr_eq(&first.dfm_layout, &prepared.dfm_layout));
        assert!(Arc::ptr_eq(&first.items, &prepared.items));
        assert!(Arc::ptr_eq(&prepared.items()[0].text, &first_text));
        assert!(Arc::ptr_eq(
            &prepared.items()[0].text_layout,
            &first_text_layout
        ));
    }

    #[test]
    fn sliding_timeline_window_preserves_tracks_for_overlapping_items() {
        let timeline = DanmakuTimeline::new(
            (0..80)
                .map(|index| {
                    let mut entry = item(
                        index as f64 * 0.25,
                        &format!("scroll {index}"),
                        DanmakuMode::Scroll,
                    );
                    entry.id = index + 1;
                    entry
                })
                .collect(),
        )
        .unwrap();
        let config = DanmakuLayoutConfig {
            allow_stacking: true,
            merge_duplicates: false,
            ..DanmakuLayoutConfig::default()
        };
        let viewport = DanmakuViewport::new(640, 360);
        let first_window = timeline.window(Duration::ZERO, Duration::from_secs(12));
        let second_window = timeline.window(Duration::from_secs(4), Duration::from_secs(16));
        let mut engine = DfmLayoutEngine::new(first_window, config);

        let first = engine.prepare(viewport, 1);
        let first_tracks = first
            .items()
            .iter()
            .map(|item| (item.id, item.track_index))
            .collect::<HashMap<_, _>>();
        engine.sync_timeline(&second_window);
        let second = engine.prepare(viewport, 1);

        let overlap = second
            .items()
            .iter()
            .filter_map(|item| {
                first_tracks
                    .get(&item.id)
                    .map(|track| (*track, item.track_index))
            })
            .collect::<Vec<_>>();
        assert!(!overlap.is_empty());
        assert!(overlap.iter().all(|(before, after)| before == after));
        assert_eq!(engine.stable_tracks.len(), second.items().len());
        assert!(
            engine
                .stable_tracks
                .keys()
                .all(|item_id| second.items().iter().any(|item| item.id == *item_id))
        );
    }

    #[test]
    fn sliding_timeline_window_does_not_revive_rejected_items() {
        let mut entries = vec![
            item(0.0, "occupy", DanmakuMode::Scroll),
            item(0.0, "occupy", DanmakuMode::Scroll),
            item(
                1.0,
                "this rejected danmaku is deliberately very wide",
                DanmakuMode::Scroll,
            ),
            item(4.0, "already visible", DanmakuMode::Scroll),
        ];
        for (index, entry) in entries.iter_mut().enumerate() {
            entry.id = index as u64 + 1;
        }
        let timeline = DanmakuTimeline::new(entries).unwrap();
        let config = DanmakuLayoutConfig {
            track_gap_ratio: 0.0,
            merge_duplicates: false,
            ..DanmakuLayoutConfig::default()
        };
        let viewport = DanmakuViewport::new(320, 58);
        let first_window = timeline.window(Duration::ZERO, Duration::from_secs(8));
        let second_window = timeline.window(Duration::from_secs(1), Duration::from_secs(9));
        let mut engine = DfmLayoutEngine::new(first_window, config);

        let first = engine.prepare(viewport, 1);
        assert!(!first.items().iter().any(|item| item.id == 3));
        let original_track = first
            .items()
            .iter()
            .find(|item| item.id == 4)
            .expect("later item is placed after the first pair expires")
            .track_index;

        engine.sync_timeline(&second_window);
        let second = engine.prepare(viewport, 1);

        assert!(!second.items().iter().any(|item| item.id == 3));
        assert_eq!(
            second
                .items()
                .iter()
                .find(|item| item.id == 4)
                .expect("visible item remains prepared")
                .track_index,
            original_track
        );
    }

    #[test]
    fn render_plan_contains_glyph_atlas() {
        let timeline = DanmakuTimeline::new(vec![item(0.0, "GPU", DanmakuMode::Top)]).unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let plan = engine.render_plan(
            Duration::from_millis(500),
            DanmakuViewport::new(640, 360),
            3,
        );

        assert_eq!(plan.generation, 3);
        assert!(!plan.items.is_empty());
        let atlas = plan.atlas.as_ref().expect("glyph atlas exists");
        assert!(atlas.is_valid());
        assert!(plan.items.iter().all(|item| item.tex_rect[2] > 0.0));
    }

    #[test]
    fn render_plan_reuses_glyph_atlas_snapshot_for_stable_glyph_set() {
        let timeline = DanmakuTimeline::new(vec![item(0.0, "GPU", DanmakuMode::Scroll)]).unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let viewport = DanmakuViewport::new(640, 360);

        let first = engine.render_plan(Duration::from_millis(500), viewport, 3);
        let first_atlas = first.atlas.as_ref().expect("glyph atlas exists").clone();
        let first_x = first.items[0].rect[0];
        let second = engine.render_plan(Duration::from_millis(600), viewport, 4);
        let second_atlas = second.atlas.as_ref().expect("glyph atlas exists");

        assert_eq!(second.generation, 4);
        assert_ne!(first_x, second.items[0].rect[0]);
        assert_eq!(first_atlas.version, second_atlas.version);
        assert!(Arc::ptr_eq(&first_atlas, second_atlas));
    }

    #[test]
    fn glyph_atlas_snapshot_describes_only_the_new_dirty_region() {
        let first_timeline = DanmakuTimeline::new(vec![item(0.0, "A", DanmakuMode::Top)]).unwrap();
        let mut engine = DfmLayoutEngine::new(first_timeline, DanmakuLayoutConfig::default());
        let viewport = DanmakuViewport::new(640, 360);
        let first = engine.render_plan(Duration::from_millis(500), viewport, 1);
        let first_atlas = first.atlas.as_ref().expect("first glyph atlas exists");
        assert!(first_atlas.update.is_none());

        engine.set_timeline(DanmakuTimeline::new(vec![item(0.0, "AB", DanmakuMode::Top)]).unwrap());
        let second = engine.render_plan(Duration::from_millis(500), viewport, 2);
        let second_atlas = second.atlas.as_ref().expect("second glyph atlas exists");
        let update = second_atlas
            .update
            .as_ref()
            .expect("new glyph produces an incremental update");

        assert_eq!(update.from_version, first_atlas.version);
        assert!(update.width > 0 && update.height > 0);
        assert!(update.width < second_atlas.width);
        assert!(
            second_atlas
                .incremental_update_from(
                    first_atlas.version,
                    first_atlas.width,
                    first_atlas.height,
                    first_atlas.stride,
                )
                .is_some()
        );
    }

    #[test]
    fn own_comments_are_framed_by_solid_bars_around_their_text() {
        let mut own = item(0.0, "我的弹幕", DanmakuMode::Top);
        own.is_self = true;
        own.color = DanmakuColor::rgb_u8(0xfe, 0x05, 0x02);
        let timeline =
            DanmakuTimeline::new(vec![own, item(0.0, "别人的", DanmakuMode::Bottom)]).unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let viewport = DanmakuViewport::with_scale(1280, 720, 2.0);
        let at = Duration::from_millis(500);
        let plan = engine.render_plan(at, viewport, 1);
        let atlas = plan.atlas.as_ref().expect("glyph atlas exists");
        let layout = engine.frame_layout(at, viewport, 1);
        let own = layout.items.iter().find(|item| item.is_self).unwrap();
        let other = layout.items.iter().find(|item| !item.is_self).unwrap();
        let on_block = |glyph: &DanmakuGlyphInstance| {
            glyph.tex_rect[0] * (atlas.width as f32) < SOLID_ATLAS_BLOCK as f32
                && glyph.tex_rect[1] * (atlas.height as f32) < SOLID_ATLAS_BLOCK as f32
        };
        let bars: Vec<_> = plan.items.iter().filter(|glyph| on_block(glyph)).collect();

        // Four bars for the viewer's comment, none for anyone else's, and no
        // glyph of the text shares the solid block.
        assert_eq!(bars.len(), 4, "{:?}", plan.items);
        assert!(bars.iter().all(|bar| bar.item_id == own.item_id));
        assert!(
            plan.items
                .iter()
                .any(|glyph| glyph.item_id == other.item_id)
        );
        for y in 0..SOLID_ATLAS_BLOCK as usize {
            for x in 0..SOLID_ATLAS_BLOCK as usize {
                assert_eq!(atlas.fill_alpha[y * atlas.stride + x], u8::MAX);
                assert_eq!(atlas.outline_alpha[y * atlas.stride + x], u8::MAX);
            }
        }
        for bar in &bars {
            // The middle of the opaque block, whatever the filtering.
            let [u, v, w, h] = bar.tex_rect;
            assert_close(u * atlas.width as f32, 1.0);
            assert_close(v * atlas.height as f32, 1.0);
            assert_close((u + w) * atlas.width as f32, 3.0);
            assert_close((v + h) * atlas.height as f32, 3.0);
            assert_eq!(bar.color_rgba, [1.0, 1.0, 1.0, own.opacity]);
            assert_eq!(bar.outline_rgba[3], 0.0);
            assert!(bar.shadow_rgba[3] > 0.0);
        }
        // A 1.5-point line is 3 device pixels at 2x, framing the text box
        // 2 points (4 pixels) out.
        let [top, bottom, left, right] = [bars[0].rect, bars[1].rect, bars[2].rect, bars[3].rect];
        assert_close(top[3], 3.0);
        assert_close(left[2], 3.0);
        assert_close(top[0], own.x - 4.0 - 1.5);
        assert_close(top[2], own.width + 2.0 * (4.0 + 1.5));
        assert!(top[1] <= own.y - 4.0 && top[1].fract() == 0.0);
        assert!(bottom[1] + bottom[3] >= own.y + own.height + 4.0);
        assert_close(right[0] + right[2], top[0] + top[2]);
        // The bars do not overlap, so blending never doubles a corner.
        assert_close(left[1], top[1] + top[3]);
        assert_close(left[1] + left[3], bottom[1]);
    }

    #[test]
    fn random_colors_repaint_stably_without_a_new_layout() {
        let comments = ["第一条", "第二条", "第三条", "第四条", "第五条", "第六条"];
        let timeline = DanmakuTimeline::new(
            comments
                .iter()
                .enumerate()
                .map(|(n, text)| item(n as f64 * 0.01, text, DanmakuMode::Scroll))
                .collect(),
        )
        .unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let viewport = DanmakuViewport::new(1280, 720);
        let at = Duration::from_millis(500);
        let plain = engine.frame_layout(at, viewport, 1);
        assert_eq!(plain.items.len(), comments.len());
        assert!(
            plain
                .items
                .iter()
                .all(|item| item.color == DanmakuColor::WHITE)
        );

        let config = DanmakuLayoutConfig {
            random_colors: true,
            ..DanmakuLayoutConfig::default()
        };
        assert_eq!(engine.apply_config(config), DanmakuConfigChange::PaintOnly);
        let colored = engine.frame_layout(at, viewport, 2);
        let again = engine.frame_layout(at, viewport, 3);
        assert_eq!(colored.items.len(), comments.len());
        for (item, same) in colored.items.iter().zip(&again.items) {
            assert!(
                DANMAKU_RANDOM_COLORS.contains(&item.color),
                "{:?}",
                item.color
            );
            assert_eq!(item.color, same.color);
        }
        let distinct = colored
            .items
            .iter()
            .map(|item| color_to_argb(item.color))
            .collect::<BTreeSet<_>>();
        assert!(distinct.len() > 1, "{distinct:?}");

        assert_eq!(
            engine.apply_config(DanmakuLayoutConfig::default()),
            DanmakuConfigChange::PaintOnly
        );
        let restored = engine.frame_layout(at, viewport, 4);
        assert!(
            restored
                .items
                .iter()
                .all(|item| item.color == DanmakuColor::WHITE)
        );
    }

    #[test]
    fn layout_equivalence_only_ignores_the_declared_paint_only_fields() {
        let base = DanmakuLayoutConfig::default();

        let mut paint_only = base.clone();
        paint_only.opacity = 0.25;
        paint_only.shadow_offset = [4.0, 4.0];
        paint_only.shadow_style = DanmakuShadowStyle::None;
        paint_only.enabled = !base.enabled;
        paint_only.random_colors = !base.random_colors;
        assert!(base.layout_equivalent(&paint_only));

        // Anything outside that set must force a relayout; the normalization
        // is subtractive so a field added later is layout-affecting by default.
        let mut layout = base.clone();
        layout.font_size += 1.0;
        assert!(!base.layout_equivalent(&layout));

        let mut blocked = base.clone();
        blocked.block_words = vec!["blocked".to_string()];
        assert!(!base.layout_equivalent(&blocked));
    }

    #[test]
    fn paint_only_config_change_reuses_prepared_layout() {
        let timeline = DanmakuTimeline::new(vec![item(0.0, "paint", DanmakuMode::Top)]).unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let viewport = DanmakuViewport::new(640, 360);
        let first = engine.prepare(viewport, 1);
        let first_text_layout = Arc::clone(&first.items()[0].text_layout);

        let mut config = engine.config().clone();
        config.opacity = 0.4;
        config.shadow_style = DanmakuShadowStyle::None;
        assert_eq!(engine.apply_config(config), DanmakuConfigChange::PaintOnly);

        let prepared = engine.prepared.as_ref().expect("prepared layout retained");
        assert!(Arc::ptr_eq(
            &prepared.items()[0].text_layout,
            &first_text_layout
        ));
        let frame = prepared.frame_layout(Duration::from_millis(500), 2);
        assert_close(frame.items[0].opacity, 0.4);
        assert_close(frame.items[0].shadow_alpha, 0.0);
    }

    #[test]
    fn font_size_change_preserves_stable_track_preferences() {
        let timeline = DanmakuTimeline::new(vec![
            item(0.0, "first", DanmakuMode::Top),
            item(0.1, "second", DanmakuMode::Top),
            item(0.2, "third", DanmakuMode::Top),
        ])
        .unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let viewport = DanmakuViewport::new(1280, 720);
        let first = engine.prepare(viewport, 1);
        let first_tracks = first
            .items()
            .iter()
            .map(|item| (item.id, item.track_index))
            .collect::<HashMap<_, _>>();

        let mut config = engine.config().clone();
        config.font_size += 2.0;
        assert_eq!(engine.apply_config(config), DanmakuConfigChange::Layout);
        assert_eq!(engine.stable_tracks, first_tracks);

        let second = engine.prepare(viewport, 2);
        for item in second.items() {
            assert_eq!(
                Some(&item.track_index),
                first_tracks.get(&item.id),
                "overlapping item {} changed logical track",
                item.id
            );
        }
    }

    #[test]
    fn disabling_is_immediate_but_re_enabling_invalidates_empty_layouts() {
        let timeline = DanmakuTimeline::new(vec![item(0.0, "toggle", DanmakuMode::Top)]).unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let viewport = DanmakuViewport::new(640, 360);

        let enabled = engine.prepare(viewport, 1);
        assert!(!enabled.items().is_empty());

        let mut config = engine.config().clone();
        config.enabled = false;
        assert_eq!(
            engine.apply_config(config.clone()),
            DanmakuConfigChange::PaintOnly
        );
        let hidden_frame = engine
            .prepared
            .as_ref()
            .expect("disabling retains the prepared geometry")
            .frame_layout(Duration::from_millis(500), 2);
        assert!(hidden_frame.items.is_empty());

        // A later planner window prepared while disabled is intentionally
        // empty, which is the state that must not survive re-enabling.
        assert!(engine.prepare(viewport, 2).items().is_empty());

        config.enabled = true;
        assert_eq!(engine.apply_config(config), DanmakuConfigChange::Layout);
        assert!(
            engine.prepared.is_none(),
            "the disabled empty layout must not be reused after enabling danmaku"
        );
        assert!(!engine.prepare(viewport, 3).items().is_empty());
    }

    #[test]
    fn scroll_duration_uses_logical_width_and_retina_scale() {
        let config = DanmakuLayoutConfig::default();
        let narrow = scroll_duration_for_viewport(&config, DanmakuViewport::new(640, 360));
        let reference = scroll_duration_for_viewport(&config, DanmakuViewport::new(1280, 720));
        let wide = scroll_duration_for_viewport(&config, DanmakuViewport::new(1920, 1080));
        let retina_reference =
            scroll_duration_for_viewport(&config, DanmakuViewport::with_scale(2560, 1440, 2.0));

        assert_eq!(narrow, Duration::from_secs(9));
        assert_eq!(reference, Duration::from_secs(10));
        assert_eq!(wide, Duration::from_secs(13));
        assert_eq!(retina_reference, reference);
    }

    #[test]
    fn default_font_waits_for_text_and_is_shared_with_the_planner() {
        let mut engine =
            DfmLayoutEngine::new(DanmakuTimeline::default(), DanmakuLayoutConfig::default());
        let viewport = DanmakuViewport::new(640, 360);
        assert!(engine.prepare(viewport, 1).items().is_empty());
        let mut planner = engine.detached();
        planner.rasterizer.measure("", 24.0);
        assert!(engine.rasterizer.primary_font.get().is_none());
        assert!(planner.rasterizer.primary_font.get().is_none());

        planner.set_timeline(
            DanmakuTimeline::new(vec![item(0.0, "hello", DanmakuMode::Top)]).unwrap(),
        );
        assert_eq!(planner.prepare(viewport, 2).items().len(), 1);
        assert!(matches!(
            engine.rasterizer.primary_font.get(),
            Some(Some(_))
        ));
    }

    #[test]
    fn selected_memory_fonts_fallback_in_selection_order() {
        let first = selected_font(NIPAPLAY_FALLBACK_FONT.to_vec());
        let second = selected_font(test_ttc());
        let selection = DanmakuFontSelection::new(1, Arc::from(vec![first, second]));
        let rasterizer = DanmakuTextRasterizer::for_config_and_selection(
            &DanmakuLayoutConfig::default(),
            &selection,
        );

        let resolved = rasterizer
            .resolve_font('A')
            .expect("selected font resolves");

        assert_eq!(resolved.id, 1);
    }

    #[test]
    fn font_selection_generation_atomically_invalidates_rasterizer_caches() {
        let timeline = DanmakuTimeline::new(vec![item(0.0, "cache", DanmakuMode::Top)]).unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let viewport = DanmakuViewport::new(640, 360);
        let first = engine.render_plan(Duration::from_millis(500), viewport, 1);
        let first_atlas = first.atlas.expect("first atlas exists");
        let selection = DanmakuFontSelection::new(
            2,
            Arc::from(vec![selected_font(NIPAPLAY_FALLBACK_FONT.to_vec())]),
        );

        assert!(engine.set_font_selection(selection.clone()));
        assert!(!engine.set_font_selection(selection));
        assert!(engine.prepared.is_none());
        let second = engine.render_plan(Duration::from_millis(500), viewport, 2);
        let second_atlas = second.atlas.expect("second atlas exists");

        assert!(!Arc::ptr_eq(&first_atlas, &second_atlas));
    }

    #[test]
    fn layout_font_size_uses_nipaplay_logical_units_across_resize() {
        let timeline = DanmakuTimeline::new(vec![DanmakuItem {
            font_size: DEFAULT_SOURCE_FONT_SIZE,
            ..item(0.0, "scale", DanmakuMode::Scroll)
        }])
        .unwrap();
        let config = DanmakuLayoutConfig {
            font_size: 32.0,
            ..DanmakuLayoutConfig::default()
        };
        let mut engine = DfmLayoutEngine::new(timeline, config);

        let small = engine.prepare(DanmakuViewport::new(640, 360), 1);
        let large = engine.prepare(DanmakuViewport::new(1920, 1080), 2);
        let expected = 32.0;

        assert_close(small.items()[0].font_size, expected);
        assert_close(large.items()[0].font_size, expected);
        assert!(large.items()[0].scroll_speed > small.items()[0].scroll_speed);
    }

    #[test]
    fn layout_font_size_uses_surface_scale_for_physical_pixels() {
        let timeline = DanmakuTimeline::new(vec![DanmakuItem {
            font_size: DEFAULT_SOURCE_FONT_SIZE,
            ..item(0.0, "scale", DanmakuMode::Top)
        }])
        .unwrap();
        let config = DanmakuLayoutConfig {
            font_size: 32.0,
            ..DanmakuLayoutConfig::default()
        };
        let mut engine = DfmLayoutEngine::new(timeline, config);

        let one_x = engine.prepare(DanmakuViewport::with_scale(800, 450, 1.0), 1);
        let two_x = engine.prepare(DanmakuViewport::with_scale(1600, 900, 2.0), 2);
        let expected = 32.0;

        assert_close(one_x.items()[0].font_size, expected);
        assert_close(two_x.items()[0].font_size, expected * 2.0);
    }

    #[test]
    fn nipaplay_phone_font_size_uses_fractional_android_density() {
        let timeline = DanmakuTimeline::new(vec![DanmakuItem {
            font_size: DEFAULT_SOURCE_FONT_SIZE,
            ..item(0.0, "android density", DanmakuMode::Top)
        }])
        .unwrap();
        let config = DanmakuLayoutConfig {
            font_size: 20.0,
            ..DanmakuLayoutConfig::default()
        };
        let mut engine = DfmLayoutEngine::new(timeline, config);

        let prepared = engine.prepare(DanmakuViewport::with_scale(1080, 2400, 2.625), 1);

        assert_close(prepared.items()[0].font_size, 52.5);
    }

    #[test]
    fn source_font_size_is_relative_to_configured_reference_size() {
        let timeline = DanmakuTimeline::new(vec![DanmakuItem {
            font_size: 50.0,
            ..item(0.0, "large", DanmakuMode::Top)
        }])
        .unwrap();
        let config = DanmakuLayoutConfig {
            font_size: 30.0,
            ..DanmakuLayoutConfig::default()
        };
        let mut engine = DfmLayoutEngine::new(timeline, config);
        let prepared = engine.prepare(DanmakuViewport::new(1920, 1080), 1);

        assert_close(prepared.items()[0].font_size, 60.0);
    }

    #[test]
    fn render_plan_keeps_fill_and_outline_masks_separate() {
        let timeline = DanmakuTimeline::new(vec![item(0.0, "Outline", DanmakuMode::Top)]).unwrap();
        let config = DanmakuLayoutConfig {
            outline_width: 2.0,
            ..DanmakuLayoutConfig::default()
        };
        let mut engine = DfmLayoutEngine::new(timeline, config);
        let plan = engine.render_plan(
            Duration::from_millis(500),
            DanmakuViewport::new(640, 360),
            3,
        );
        let atlas = plan.atlas.as_ref().expect("glyph atlas exists");
        let fill_sum = atlas.fill_alpha.iter().map(|&v| u64::from(v)).sum::<u64>();
        let outline_sum = atlas
            .outline_alpha
            .iter()
            .map(|&v| u64::from(v))
            .sum::<u64>();

        assert!(outline_sum > fill_sum);
        assert_ne!(atlas.fill_alpha, atlas.outline_alpha);
    }

    #[test]
    fn keyword_filter_blocks_items() {
        let timeline = DanmakuTimeline::new(vec![
            item(0.0, "visible", DanmakuMode::Scroll),
            item(0.1, "blocked bad", DanmakuMode::Scroll),
        ])
        .unwrap();
        let config = DanmakuLayoutConfig {
            block_words: vec!["bad".to_string()],
            ..DanmakuLayoutConfig::default()
        };
        let mut engine = DfmLayoutEngine::new(timeline, config);
        let prepared = engine.prepare(DanmakuViewport::new(640, 360), 1);

        assert_eq!(prepared.items().len(), 1);
        assert_eq!(prepared.items()[0].text.as_ref(), "visible");
    }

    #[test]
    fn duplicate_merge_matches_dfm_prepare_scope() {
        let timeline = DanmakuTimeline::new(vec![
            item(0.0, "same", DanmakuMode::Top),
            item(0.1, "same", DanmakuMode::Top),
            item(11.0, "same", DanmakuMode::Top),
        ])
        .unwrap();
        let config = DanmakuLayoutConfig {
            merge_duplicates: true,
            ..DanmakuLayoutConfig::default()
        };
        let mut engine = DfmLayoutEngine::new(timeline, config);
        let prepared = engine.prepare(DanmakuViewport::new(640, 360), 1);

        assert_eq!(prepared.items().len(), 1);
        assert_eq!(prepared.items()[0].duplicate_count, 3);
        assert_eq!(prepared.items()[0].text.as_ref(), "same x3");
    }

    #[test]
    fn merged_suffix_has_the_same_center_and_scroll_speed_as_literal_text() {
        let viewport = DanmakuViewport::with_scale(1280, 720, 1.5);
        for mode in [
            DanmakuMode::Top,
            DanmakuMode::Scroll,
            DanmakuMode::ScrollReverse,
        ] {
            let prepare = |texts: &[&str]| {
                let timeline =
                    DanmakuTimeline::new(texts.iter().map(|text| item(0.0, text, mode)).collect())
                        .unwrap();
                let config = DanmakuLayoutConfig {
                    merge_duplicates: true,
                    ..Default::default()
                };
                let mut engine = DfmLayoutEngine::new(timeline, config);
                engine.prepare(viewport, 1)
            };
            let merged = prepare(&["same", "same", "same"]);
            let literal = prepare(&["same x3"]);
            let frame = |layout: &DfmPreparedLayout| layout.frame_layout(Duration::from_secs(2), 1);
            assert_eq!(merged.items()[0].width, literal.items()[0].width);
            assert_eq!(
                merged.items()[0].scroll_speed,
                literal.items()[0].scroll_speed
            );
            assert_eq!(frame(&merged).items[0].x, frame(&literal).items[0].x);
        }
    }

    #[test]
    fn parser_skips_bad_individual_items() {
        let input = r#"{"comments":[
            {"time":1,"content":"ok"},
            {"time":2,"content":""},
            {"bad":"shape"},
            {"time":3,"content":"still ok"}
        ]}"#;
        let timeline = DanmakuTimeline::from_json(input).unwrap();

        assert_eq!(timeline.len(), 2);
        assert_eq!(timeline.items()[0].text, "ok");
        assert_eq!(timeline.items()[1].text, "still ok");
    }

    #[test]
    fn dfm_overwrite_marks_displaced_scroll_items_filtered() {
        let mut first = item(0.0, "first wide", DanmakuMode::Scroll);
        first.font_size = 24.0;
        let mut second = item(0.0, "second wide", DanmakuMode::Scroll);
        second.font_size = 24.0;
        let timeline = DanmakuTimeline::new(vec![first, second]).unwrap();
        let config = DanmakuLayoutConfig {
            display_area: 0.1,
            track_gap_ratio: 0.0,
            allow_scroll_overwrite: true,
            merge_duplicates: false,
            ..DanmakuLayoutConfig::default()
        };
        let mut engine = DfmLayoutEngine::new(timeline, config);
        let prepared = engine.prepare(DanmakuViewport::new(320, 24), 1);

        assert_eq!(prepared.items().len(), 1);
        assert_eq!(prepared.items()[0].text.as_ref(), "second wide");
    }

    #[test]
    fn max_lines_caps_each_danmaku_mode_tracks() {
        let timeline = DanmakuTimeline::new(vec![
            item(0.0, "a", DanmakuMode::Top),
            item(0.0, "b", DanmakuMode::Top),
            item(0.0, "c", DanmakuMode::Bottom),
            item(0.0, "d", DanmakuMode::Bottom),
        ])
        .unwrap();
        let config = DanmakuLayoutConfig {
            max_lines_per_mode: Some(1),
            merge_duplicates: false,
            ..DanmakuLayoutConfig::default()
        };
        let mut engine = DfmLayoutEngine::new(timeline, config);
        let prepared = engine.prepare(DanmakuViewport::new(640, 360), 1);

        let top_count = prepared
            .items()
            .iter()
            .filter(|item| item.mode == DanmakuMode::Top)
            .count();
        let bottom_count = prepared
            .items()
            .iter()
            .filter(|item| item.mode == DanmakuMode::Bottom)
            .count();

        assert!(!prepared.items().is_empty());
        assert!(top_count <= 1);
        assert!(bottom_count <= 1);
        assert!(prepared.items().iter().all(|item| item.track_index == 0));
    }

    #[test]
    fn regex_filter_blocks_matching_items() {
        let timeline = DanmakuTimeline::new(vec![
            item(0.0, "visible", DanmakuMode::Scroll),
            item(0.1, "episode 123 spoiler", DanmakuMode::Scroll),
        ])
        .unwrap();
        let config = DanmakuLayoutConfig {
            block_words: vec!["spoiler/[0-9]+ spoiler/".to_string()],
            merge_duplicates: false,
            ..DanmakuLayoutConfig::default()
        };
        let mut engine = DfmLayoutEngine::new(timeline, config);
        let prepared = engine.prepare(DanmakuViewport::new(640, 360), 1);

        assert_eq!(prepared.items().len(), 1);
        assert_eq!(prepared.items()[0].text.as_ref(), "visible");
    }

    #[test]
    fn json_special_danmaku_is_filtered_from_layout() {
        let input = r#"{"comments":[{"time":1,"content":"path","type":"special"}]}"#;
        let timeline = DanmakuTimeline::from_json(input).unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let prepared = engine.prepare(DanmakuViewport::new(640, 360), 1);

        assert_eq!(prepared.items().len(), 0);
    }

    fn mode7_special() -> DanmakuSpecial {
        DanmakuSpecial {
            x1: 100.0,
            y1: 100.0,
            x2: 200.0,
            y2: 50.0,
            alpha_from: 0.1,
            alpha_to: 1.0,
            duration_seconds: 4.5,
            z_rotate: 0.0,
            source_date: 1_291_190_667,
        }
    }

    #[test]
    fn presentation_matches_fresh_layout_during_motion_paint_resize_and_replacement() {
        let mut own = item(0.1, "  R everse #1", DanmakuMode::ScrollReverse);
        own.is_self = true;
        own.id = 7;
        let mut forward = item(0.15, "normal", DanmakuMode::Scroll);
        forward.id = own.id;
        let mut special = item(2.0, "Animation", DanmakuMode::Special);
        special.special = Some(mode7_special());
        let mut top = item(0.3, "Top", DanmakuMode::Top);
        top.is_self = true;
        let timeline = DanmakuTimeline::new(vec![
            top,
            own,
            forward,
            item(0.5, "Bottom", DanmakuMode::Bottom),
            item(1.0, "New", DanmakuMode::Scroll),
            special,
        ])
        .unwrap();
        let viewport = DanmakuViewport::with_scale(1920, 1080, 1.25);
        let mut config = DanmakuLayoutConfig {
            allow_stacking: true,
            random_colors: true,
            ..Default::default()
        };
        let mut engine = DfmLayoutEngine::new(timeline, config.clone());
        let mut source = Arc::new(engine.prepare(viewport, 1));
        let mut cache = DanmakuPresentation::default();
        let check = |cache: &mut DanmakuPresentation,
                     source: &Arc<DfmPreparedLayout>,
                     time,
                     generation,
                     size,
                     target| {
            let at = Duration::from_millis(time);
            let frame = source.frame_layout(at, generation);
            let mut reference = source.render_plan_scaled(&frame, size / source.font_size());
            reference.retarget(target);
            let actual = cache.refresh(source, at, generation, size, Some(target));
            assert_eq!(actual, &reference, "at {time}ms, generation {generation}");
        };
        for t in [
            0, 100, 112, 150, 251, 525, 525, 541, 991, 1000, 1100, 1999, 2000, 2001, 3764, 6400,
            6500, 6501, 6666, 9999, 15500, 20400, 591, 520,
        ] {
            check(&mut cache, &source, t, 1, config.font_size, viewport);
        }
        assert!(cache.plan.as_ref().unwrap().frame_stats.scroll_items >= 2);
        let allocation = cache.plan.as_ref().unwrap().items.as_ptr();
        for t in [520, 526, 873, 547] {
            check(&mut cache, &source, t, 1, config.font_size, viewport);
            assert_eq!(allocation, cache.plan.as_ref().unwrap().items.as_ptr());
        }
        // Each edit must invalidate even with an identical clock and generation.
        for opacity in [0.3, 0.0, 1.0] {
            config.opacity = opacity;
            config.random_colors = !config.random_colors;
            Arc::make_mut(&mut source).apply_paint_config(&config);
            for t in [547, 548, 547] {
                check(&mut cache, &source, t, 1, config.font_size, viewport);
            }
        }
        let preview = config.font_size * 1.37;
        for target in [viewport, DanmakuViewport::new(1013, 773), viewport] {
            cache.retarget(target);
            for t in [547, 563, 547] {
                check(&mut cache, &source, t, 1, preview, target);
            }
        }
        check(&mut cache, &source, 547, 2, preview, viewport);
        engine.set_timeline(
            DanmakuTimeline::new(vec![item(0.0, "Replacement", DanmakuMode::Scroll)]).unwrap(),
        );
        source = Arc::new(engine.prepare(viewport, 2));
        check(&mut cache, &source, 547, 2, preview, viewport);
        assert_eq!(cache.plan.as_ref().unwrap().frame_stats.scroll_items, 1);
    }

    #[test]
    fn retained_color_glyphs_use_the_completed_window_during_background_updates() {
        let viewport = DanmakuViewport::new(1920, 1080);
        let timeline = DanmakuTimeline::new(vec![
            item(0.0, "A*", DanmakuMode::Top),
            item(0.1, " *\n *", DanmakuMode::Scroll),
        ])
        .unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let seed = engine.prepare(viewport, 1);
        let glyph = seed.items()[0]
            .text_layout
            .glyphs
            .iter()
            .find(|p| p.glyph.key.ch == '*')
            .unwrap();
        let key = glyph.glyph.key;
        // A deterministic picture makes this independent of platform emoji fonts.
        let bitmap = Arc::new(ColorBitmap {
            width: 1,
            height: 1,
            rgba: vec![200, 60, 150, 255],
            left: -0.125,
            em_width: 0.9,
            em_height: 0.8,
            advance: 1.0,
        });
        let picture = RasterizedGlyph::picture(key, bitmap.clone());
        {
            let mut cache = engine.rasterizer.glyph_cache.lock().unwrap();
            *cache = GlyphCache::new();
            cache.insert(&picture);
        }
        engine.rasterizer.text_layout_cache.lock().unwrap().clear();
        let prepared = Arc::new(engine.prepare(viewport, 1));
        assert!(seed.atlases.pictures.is_none());
        let frozen = prepared.atlases.pictures.as_ref().unwrap();
        engine
            .rasterizer
            .glyph_cache
            .lock()
            .unwrap()
            .insert(&RasterizedGlyph::picture(
                GlyphCacheKey {
                    font_id: 42,
                    ch: '#',
                    ..key
                },
                bitmap,
            ));
        let replacement = engine.prepare(viewport, 1);
        assert_ne!(
            frozen.version,
            replacement.atlases.pictures.as_ref().unwrap().version
        );
        let mut cache = DanmakuPresentation::default();
        for time in [300, 300, 477, 332, 3974, 4013] {
            let at = Duration::from_millis(time);
            let size = prepared.font_size() * 1.3;
            let actual = cache.refresh(&prepared, at, 1, size, None);
            let frame = prepared.frame_layout(at, 1);
            let reference = prepared.render_plan_scaled(&frame, size / prepared.font_size());
            assert_eq!(actual, &reference);
            assert!(Arc::ptr_eq(actual.color_atlas.as_ref().unwrap(), frozen));
            assert!(actual.color_glyphs.len() >= 2);
            let n = actual.color_glyphs.len();
            let upper = actual.color_glyphs[n - 2].rect;
            let lower = actual.color_glyphs[n - 1].rect;
            assert_close(upper[0], lower[0]);
            assert!(lower[1] > upper[1] + upper[3]);
        }
    }

    #[test]
    fn layout_window_recovers_long_animations_and_fixed_items_without_reviving_scroll() {
        let mut timeline = DanmakuTimeline::new(vec![
            item(2.0, "old", DanmakuMode::Scroll),
            item(47.0, "fixed", DanmakuMode::Top),
            item(48.0, "reverse", DanmakuMode::ScrollReverse),
            item(48.0, "forward", DanmakuMode::Scroll),
            item(50.0, "new", DanmakuMode::Bottom),
        ])
        .unwrap();
        let mut long = item(0.0, "long", DanmakuMode::Special);
        long.special = Some(DanmakuSpecial {
            duration_seconds: 60.0,
            ..mode7_special()
        });
        timeline.push(long).unwrap();
        let mut expired = item(1.0, "expired", DanmakuMode::Special);
        expired.special = Some(mode7_special());
        timeline.push(expired).unwrap();
        timeline
            .push(item(0.5, "inserted before expired", DanmakuMode::Top))
            .unwrap();
        let config = DanmakuLayoutConfig {
            scroll_duration_seconds: 1.0,
            scroll_speed_factor: 4.0,
            ..Default::default()
        };
        let viewport = DanmakuViewport::new(1280, 720);
        let start = Duration::from_secs(50);
        let window = timeline.layout_window(start, Duration::from_secs(58), &config, viewport);
        assert_eq!(
            window
                .items()
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            ["long", "fixed", "reverse", "forward", "new"]
        );
        let mut engine = DfmLayoutEngine::new(window, config.clone());
        let frame = engine.frame_layout(start, viewport, 1);
        assert_eq!(
            frame
                .items
                .iter()
                .map(|i| i.text.as_ref())
                .collect::<Vec<_>>(),
            ["long", "fixed", "new"]
        );
        let ended = timeline.layout_window(
            Duration::from_secs(60),
            Duration::from_secs(62),
            &config,
            viewport,
        );
        assert!(ended.is_empty());
        let view = timeline.window(Duration::from_secs(1), Duration::MAX);
        let partial = view.layout_window(start, Duration::from_secs(58), &config, viewport);
        assert!(
            partial
                .items()
                .iter()
                .all(|i| i.mode != DanmakuMode::Special)
        );
    }

    #[test]
    fn mode7_xml_parses_new_old_and_plain_text_payloads() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?><i>
<d p="1.5,7,25,16777215,1291190667,0,x,1">["50","245","0.1-1.00","4.50","达成","0","0","350","0","1000","500","0","","Microsoft YaHei"]</d>
<d p="2.0,7,25,16777215,1291190667,0,x,2">["50","245","0.1-1.00","4.50","旧格式","350","0"]</d>
<d p="3.0,7,25,16777215,1291190667,0,x,3">["50","245","1-1","2.0","原地/n换行"]</d>
<d p="4.0,7,25,16777215,1291190667,0,x,4">纯文本/n退化</d>
<d p="5.0,8,25,16777215,1291190667,0,x,5">代码弹幕</d>
<d p="6.0,9,25,16777215,1291190667,0,x,6">BAS 弹幕</d>
<d p="7.0,7,25,16777215,1291190667,0,x,7">["坏","JSON"]</d>
<d p="8.0,1,25,16777215,1291190667,0,x,8">普通滚动</d>
</i>"#;
        let items = parse_bilibili_xml(xml).unwrap();
        assert_eq!(items.len(), 5);

        assert_eq!(items[0].mode, DanmakuMode::Special);
        assert_eq!(items[0].text, "达成");
        let special = items[0].special.as_ref().expect("new mode7 payload");
        assert_eq!(special.x1, 50.0);
        assert_eq!(special.y1, 245.0);
        assert_eq!(special.x2, 350.0);
        assert_eq!(special.y2, 0.0);
        assert_close(special.alpha_from, 0.1);
        assert_close(special.alpha_to, 1.0);
        assert_eq!(special.duration_seconds, 4.5);
        assert_eq!(special.source_date, 1_291_190_667);
        assert_close(special.z_rotate, 0.0);

        // Seven-element (old) payload: x2/y2 sit at indices 5/6.
        assert_eq!(items[1].mode, DanmakuMode::Special);
        assert_eq!(items[1].text, "旧格式");
        let old = items[1].special.as_ref().expect("old mode7 payload");
        assert_eq!(old.x2, 350.0);
        assert_eq!(old.y2, 0.0);

        // Five-element payload does not move; `/n` preserves the line break.
        assert_eq!(items[2].text, "原地\n换行");
        let still = items[2].special.as_ref().expect("still mode7 payload");
        assert_eq!(still.x2, still.x1);
        assert_eq!(still.y2, still.y1);

        // Plain-text mode 7 degrades to a fixed top comment; 8/9 and broken
        // JSON payloads are dropped.
        assert_eq!(items[3].mode, DanmakuMode::Top);
        assert!(items[3].special.is_none());
        assert_eq!(items[3].text, "纯文本\n退化");
        assert_eq!(items[4].mode, DanmakuMode::Scroll);
        assert_eq!(items[4].text, "普通滚动");
    }

    #[test]
    fn mode7_preserves_escaped_breaks_and_keeps_ordinary_urls_unchanged() {
        let xml = r#"<i>
<d p="0,7,25,16777215">[10,20,"1",5,"A/nB\nC\\nD\r\nE\\r\\nF\rG"]</d>
<d p="1,1,25,16777215">example.org/news</d>
<d p="2,7,25,16777215">[0,0,"1",2,"/n\\n"]</d>
</i>"#;
        let items = parse_bilibili_xml(xml).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].text, "A\nB\nC\nD\nE\nF\nG");
        assert_eq!(items[1].text, "example.org/news");
        for alpha in [serde_json::json!("0.75"), serde_json::json!(0.75)] {
            assert_eq!(parse_mode7_alpha(&alpha), Some((0.75, 0.75)));
        }
        assert!(parse_mode7_alpha(&serde_json::json!("NaN")).is_none());
    }

    #[test]
    fn mode7_lines_share_a_left_edge_preserve_blank_rows_and_scale_together() {
        let xml = r#"<i><d p="0,7,25,16777215,1291190667,0,x,1">[50,40,"1-1",5,"VA/n/nV",0,0,350,180]</d></i>"#;
        let timeline = DanmakuTimeline::from_bilibili_xml(xml).unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let prepared = engine.prepare(DanmakuViewport::new(545, 388), 1);
        let text = &prepared.items()[0].text_layout;
        assert_close(
            text.glyphs[2].origin_y - text.glyphs[0].origin_y,
            2.0 * text.metrics.height / 3.0,
        );
        assert_eq!(text.glyphs.len(), 3);
        let width = engine
            .rasterizer
            .measure("VA", prepared.items()[0].font_size)
            .width;
        assert_close(text.metrics.width, width);
        assert_close(text.glyphs[2].mask_x, text.glyphs[2].glyph.offset_x);
        for at in [100, 2250, 4500, 100] {
            let frame = prepared.frame_layout(Duration::from_millis(at), 1);
            for scale in [1.0, 1.5] {
                let plan = prepared.render_plan_scaled(&frame, scale);
                assert_eq!(plan.items.len(), 3);
                let first = plan.items[0].rect;
                let third = plan.items[2].rect;
                assert_close(first[0], third[0]);
                assert_close(third[1] - first[1], 2.0 * text.metrics.height / 3.0 * scale);
            }
        }
    }

    #[test]
    fn mode7_coordinates_follow_historical_player_base_or_normalized_space() {
        // Date before 2013-11-10: 545x388 is the source space, so the old
        // viewport reproduces the source coordinates exactly.
        let old = scale_special_to_viewport(&mode7_special(), 545, 388);
        assert!((old.x1 - 100.0).abs() < 1e-6);
        assert!((old.y1 - 100.0).abs() < 1e-6);
        let doubled = scale_special_to_viewport(&mode7_special(), 1090, 776);
        assert!((doubled.x1 - 200.0).abs() < 1e-6);
        assert!((doubled.y1 - 200.0).abs() < 1e-6);

        // Newer comments use the 862x568 base.
        let newer = DanmakuSpecial {
            source_date: MODE7_HISTORICAL_CUTOFF_DATE + 1,
            ..mode7_special()
        };
        let scaled = scale_special_to_viewport(&newer, 862, 568);
        assert!((scaled.x1 - 100.0).abs() < 1e-6);
        assert!((scaled.y2 - 50.0).abs() < 1e-6);

        // Fractional coordinates are viewport ratios, not tiny pixels.
        let normalized = DanmakuSpecial {
            x1: 0.25,
            y1: 0.5,
            x2: 0.75,
            y2: 0.5,
            ..mode7_special()
        };
        let mapped = scale_special_to_viewport(&normalized, 800, 600);
        assert!((mapped.x1 - 200.0).abs() < 1e-6);
        assert!((mapped.y1 - 300.0).abs() < 1e-6);
        assert!((mapped.x2 - 600.0).abs() < 1e-6);
    }

    #[test]
    fn mode7_frame_interpolates_position_alpha_and_lifetime() {
        let xml = r#"<i><d p="0.0,7,25,16777215,1291190667,0,x,1">["50","245","0.1-1.00","4.50","达成","0","0","350","0"]</d></i>"#;
        let timeline = DanmakuTimeline::from_bilibili_xml(xml).unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        // 545x388 is the old base, so source coordinates map 1:1.
        let viewport = DanmakuViewport::new(545, 388);
        let prepared = engine.prepare(viewport, 1);
        assert_eq!(prepared.items().len(), 1);
        assert_eq!(prepared.items()[0].mode, DanmakuMode::Special);
        assert_eq!(prepared.stats().prepared_special_items, 1);

        let frame_at = |seconds| prepared.frame_layout(Duration::from_secs_f64(seconds), 1);
        let start = frame_at(0.0);
        assert_eq!(start.items.len(), 1);
        assert_eq!(DanmakuFrameStats::from_layout(&start).special_items, 1);
        assert_close(start.items[0].x, 50.0);
        assert_close(start.items[0].y, 245.0);
        assert_close(start.items[0].opacity, 0.1);

        let middle = frame_at(2.25);
        assert_eq!(middle.items.len(), 1);
        assert_close(middle.items[0].x, 200.0);
        assert_close(middle.items[0].y, 122.5);
        assert_close(middle.items[0].opacity, 0.55);

        // The animation uses [start, end), so its last frame is already gone.
        assert!(frame_at(4.5).items.is_empty());
        assert!(frame_at(5.0).items.is_empty());
    }

    #[test]
    fn mode7_render_plan_applies_the_frame_alpha_to_glyphs() {
        let xml = r#"<i><d p="0.0,7,25,16777215,1291190667,0,x,1">["50","245","0-1","5.0","渐变","0","0","50","245"]</d></i>"#;
        let timeline = DanmakuTimeline::from_bilibili_xml(xml).unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let plan = engine.render_plan(
            Duration::from_secs_f64(2.5),
            DanmakuViewport::new(545, 388),
            1,
        );
        assert!(!plan.items.is_empty());
        for glyph in &plan.items {
            assert!(
                (glyph.color_rgba[3] - 0.5).abs() < 0.02,
                "glyph alpha {} should follow the mode7 ramp",
                glyph.color_rgba[3]
            );
        }
    }

    #[test]
    fn mode7_duration_longer_than_scroll_stays_in_the_frame_window() {
        let xml = r#"<i><d p="0.0,7,25,16777215,1291190667,0,x,1">["10","10","1-1","12","长弹幕","10","10"]</d></i>"#;
        let timeline = DanmakuTimeline::from_bilibili_xml(xml).unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let viewport = DanmakuViewport::new(545, 388);
        let prepared = engine.prepare(viewport, 1);
        let frame = prepared.frame_layout(Duration::from_secs(10), 1);
        assert_eq!(frame.items.len(), 1);
        assert_eq!(frame.items[0].mode, DanmakuMode::Special);
    }

    #[test]
    fn mode7_parser_rejects_non_finite_values_and_caps_duration() {
        let xml = r#"<i>
<d p="1.0,7,25,16777215,1291190667,0,x,1">["10","20","0.1-1","inf","无限时长","0","0","100","200"]</d>
<d p="2.0,7,25,16777215,1291190667,0,x,2">["NaN","20","0.1-1","4","NaN 坐标","0","0","100","200"]</d>
<d p="3.0,7,25,16777215,1291190667,0,x,3">["10","20","NaN-1","4","坏 alpha","0","0","100","200"]</d>
<d p="4.0,7,25,16777215,1291190667,0,x,4">["10","20","0.1-1","999999","超长时长","0","0","100","200"]</d>
<d p="5.0,7,25,16777215,1291190667,0,x,5">["10","20","0.1-1","4.5","正常","0","0","100","200"]</d>
</i>"#;
        let items = parse_bilibili_xml(xml).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].text, "超长时长");
        assert_eq!(
            items[0].special.as_ref().unwrap().duration_seconds,
            MODE7_MAX_DURATION_SECONDS
        );
        assert_eq!(items[1].text, "正常");
        assert_eq!(items[1].special.as_ref().unwrap().duration_seconds, 4.5);
    }

    #[test]
    fn mode7_sanitizer_rejects_non_finite_and_caps_duration() {
        assert!(
            sanitize_mode7_special(DanmakuSpecial {
                duration_seconds: f64::INFINITY,
                ..mode7_special()
            })
            .is_none()
        );
        assert!(
            sanitize_mode7_special(DanmakuSpecial {
                x1: f64::NAN,
                ..mode7_special()
            })
            .is_none()
        );
        assert!(
            sanitize_mode7_special(DanmakuSpecial {
                alpha_from: f32::NAN,
                ..mode7_special()
            })
            .is_none()
        );
        assert_eq!(
            sanitize_mode7_special(DanmakuSpecial {
                duration_seconds: 1e9,
                ..mode7_special()
            })
            .unwrap()
            .duration_seconds,
            MODE7_MAX_DURATION_SECONDS
        );
        assert_eq!(
            sanitize_mode7_special(DanmakuSpecial {
                duration_seconds: 0.0,
                ..mode7_special()
            })
            .unwrap()
            .duration_seconds,
            MODE7_MIN_DURATION_SECONDS
        );
    }

    #[test]
    fn mode7_layout_caps_the_shared_frame_window() {
        // Hand-built payloads bypass the parser, so the layout must sanitize
        // them too before they reach DFM+.
        let item = DanmakuItem {
            id: 1,
            pts: Duration::from_secs(0),
            text: "外部构造".to_string(),
            mode: DanmakuMode::Special,
            font_size: 25.0,
            color: DanmakuColor::WHITE,
            opacity: 1.0,
            is_self: false,
            special: Some(DanmakuSpecial {
                duration_seconds: 1e9,
                ..mode7_special()
            }),
        };
        let timeline = DanmakuTimeline::new(vec![item.clone()]).unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let prepared = engine.prepare(DanmakuViewport::new(545, 388), 1);
        assert_eq!(prepared.items().len(), 1);
        assert_eq!(
            prepared.dfm_layout.items[0].duration_seconds,
            MODE7_MAX_DURATION_SECONDS
        );
        assert_eq!(
            prepared.dfm_layout.max_duration_seconds,
            MODE7_MAX_DURATION_SECONDS
        );
        assert_eq!(
            prepared
                .frame_layout(Duration::from_secs(59), 1)
                .items
                .len(),
            1
        );
        assert!(
            prepared
                .frame_layout(Duration::from_secs(61), 1)
                .items
                .is_empty()
        );

        let broken = DanmakuItem {
            id: 2,
            special: Some(DanmakuSpecial {
                x1: f64::NAN,
                ..mode7_special()
            }),
            ..item
        };
        let timeline = DanmakuTimeline::new(vec![broken]).unwrap();
        let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        assert!(
            engine
                .prepare(DanmakuViewport::new(545, 388), 1)
                .items()
                .is_empty()
        );
    }

    #[test]
    fn json_mode7_payload_becomes_a_special_comment() {
        let input = r#"{"comments":[{"time":1,"content":"[\"10\",\"20\",\"1-1\",\"3\",\"JSON高级\",\"100\",\"20\"]","type":"7","date":1291190667}]}"#;
        let timeline = DanmakuTimeline::from_json(input).unwrap();
        assert_eq!(timeline.items().len(), 1);
        let item = &timeline.items()[0];
        assert_eq!(item.mode, DanmakuMode::Special);
        assert_eq!(item.text, "JSON高级");
        let special = item.special.as_ref().expect("json mode7 payload");
        assert_eq!(special.x2, 100.0);
        assert_eq!(special.source_date, 1_291_190_667);
    }

    #[test]
    fn mode7_duplicate_merge_keeps_distinct_animation_paths() {
        let xml = r#"<i>
<d p="0.0,7,25,16777215,1291190667,0,x,1">["10","10","1-1","3","同文本","100","10"]</d>
<d p="0.5,7,25,16777215,1291190667,0,x,2">["10","50","1-1","3","同文本","100","50"]</d>
</i>"#;
        let timeline = DanmakuTimeline::from_bilibili_xml(xml).unwrap();
        let config = DanmakuLayoutConfig {
            merge_duplicates: true,
            ..DanmakuLayoutConfig::default()
        };
        let mut engine = DfmLayoutEngine::new(timeline, config);
        let prepared = engine.prepare(DanmakuViewport::new(545, 388), 1);
        assert_eq!(prepared.items().len(), 2);
        assert_eq!(prepared.stats().prepared_special_items, 2);
        let frame = prepared.frame_layout(Duration::from_secs_f64(1.0), 1);
        assert_eq!(frame.items.len(), 2);
        assert_eq!(DanmakuFrameStats::from_layout(&frame).special_items, 2);
    }

    #[test]
    fn custom_font_rejects_oversized_file_from_metadata() {
        let path = std::env::temp_dir().join(format!(
            "erika_danmaku_oversized_font_{}.ttf",
            std::process::id()
        ));
        let file = File::create(&path).unwrap();
        file.set_len(MAX_CUSTOM_DANMAKU_FONT_BYTES + 1).unwrap();

        let error = load_font_from_path(&path, 0).unwrap_err();

        assert_eq!(error.reason, "file_too_large");
        assert_eq!(error.bytes, MAX_CUSTOM_DANMAKU_FONT_BYTES + 1);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn custom_font_rejects_non_regular_file_from_metadata() {
        let error = load_font_from_path(std::env::temp_dir().as_path(), 0).unwrap_err();

        assert_eq!(error.reason, "not_regular_file");
    }

    #[test]
    fn custom_font_reports_invalid_font_structure() {
        let path = std::env::temp_dir().join(format!(
            "erika_danmaku_invalid_font_{}.ttf",
            std::process::id()
        ));
        std::fs::write(&path, b"not a font").unwrap();

        let error = load_font_from_path(&path, 0).unwrap_err();

        assert_eq!(error.reason, "invalid_font");
        assert_eq!(error.bytes, 10);
        assert!(!error.detail.is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn invalid_custom_font_keeps_default_fallback() {
        let path = std::env::temp_dir().join(format!(
            "erika_danmaku_fallback_font_{}.ttf",
            std::process::id()
        ));
        std::fs::write(&path, b"not a font").unwrap();

        let font = load_configured_font("", path.to_str().unwrap(), 0);

        assert!(font.is_some());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn custom_font_path_uses_configured_collection_face_index() {
        let path = std::env::temp_dir().join(format!(
            "erika_danmaku_collection_font_{}.ttc",
            std::process::id()
        ));
        std::fs::write(&path, test_ttc()).unwrap();

        let first = load_font_from_path(&path, 0).unwrap();
        let second = load_font_from_path(&path, 1).unwrap();

        assert_ne!(first.units_per_em(), second.units_per_em());
        assert_eq!(second.units_per_em(), Some(512.0));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn fontdb_face_loader_uses_queried_collection_face_index() {
        let mut db = fontdb::Database::new();
        db.load_font_data(test_ttc());
        let second_id = db.faces().find(|face| face.index == 1).unwrap().id;

        let second = load_fontdb_face(&db, second_id).unwrap();

        assert_eq!(second.units_per_em(), Some(512.0));
    }

    #[test]
    fn selected_collection_faces_share_the_attachment_allocation() {
        let attachment = selected_font(test_ttc());
        let fonts = load_selected_fonts(std::slice::from_ref(&attachment), 1);

        assert_eq!(fonts.len(), 2);
        assert_eq!(fonts[0].font.font_data().as_ptr(), attachment.data.as_ptr());
        assert_eq!(fonts[1].font.font_data().as_ptr(), attachment.data.as_ptr());
    }

    #[test]
    fn fallback_miss_loads_no_faces() {
        let mut db = fontdb::Database::new();
        db.load_font_data(test_ttc());
        db.load_font_data(NIPAPLAY_FALLBACK_FONT.to_vec());
        let mut fallback = SystemFontFallback::with_database(db, 1);

        assert!(fallback.resolve('\u{1F389}').is_none());

        assert!(
            fallback.loaded.is_empty(),
            "a character no face covers must not load any font file"
        );
    }

    #[test]
    fn fallback_hit_loads_only_covering_face() {
        let mut db = fontdb::Database::new();
        db.load_font_data(test_ttc());
        let mut fallback = SystemFontFallback::with_database(db, 1);

        let face = fallback.resolve('A').unwrap();

        assert!(face.has_glyph('A'));
        let loaded = fallback
            .loaded
            .values()
            .filter_map(|face| face.as_ref())
            .count();
        assert_eq!(loaded, 1);
    }

    #[test]
    fn fallback_lru_evicts_least_recently_used_face() {
        let mut db = fontdb::Database::new();
        db.load_font_data(test_ttc());
        db.load_font_data(NIPAPLAY_FALLBACK_FONT.to_vec());
        let mut fallback = SystemFontFallback::with_database(db, 1);
        fallback.resident_cap = 2;
        let (a, b, c) = (fallback.faces[0], fallback.faces[1], fallback.faces[2]);

        fallback.load_face(a).unwrap();
        fallback.load_face(b).unwrap();
        fallback.load_face(a).unwrap(); // touch: a becomes most recently used
        fallback.load_face(c).unwrap(); // evicts b, not a

        assert!(!fallback.loaded.contains_key(&b));
        assert!(fallback.loaded.get(&a).unwrap().is_some());
        assert!(fallback.loaded.get(&c).unwrap().is_some());
    }

    #[test]
    fn fallback_evicted_face_reuses_its_stable_id() {
        let mut db = fontdb::Database::new();
        db.load_font_data(test_ttc());
        let mut fallback = SystemFontFallback::with_database(db, 1);
        fallback.resident_cap = 1;
        let (a, b) = (fallback.faces[0], fallback.faces[1]);

        let first = fallback.load_face(a).unwrap();
        let second = fallback.load_face(b).unwrap();
        assert_ne!(first.id, second.id);

        let reloaded = fallback.load_face(a).unwrap();

        assert_eq!(
            reloaded.id, first.id,
            "a reloaded face must reuse its id because glyph caches key on it"
        );
    }

    #[test]
    fn fallback_resolve_recovers_after_eviction() {
        let mut db = fontdb::Database::new();
        db.load_font_data(test_ttc());
        let mut fallback = SystemFontFallback::with_database(db, 1);
        fallback.resident_cap = 1;

        let first = fallback.resolve('A').unwrap();
        fallback.load_face(fallback.faces[1]).unwrap(); // evicts the resolved face

        let again = fallback.resolve('A').unwrap();

        assert_eq!(again.id, first.id);
    }

    #[test]
    fn fallback_keeps_visible_generic_glyphs_ahead_of_emoji_fonts() {
        // Keep cmap coverage and metrics, but remove the outlines. This models
        // a color font the outline rasterizer cannot paint, without depending
        // on any platform's installed fonts.
        let mut blank_data = NIPAPLAY_FALLBACK_FONT.to_vec();
        let table_count = u16::from_be_bytes(blank_data[4..6].try_into().unwrap()) as usize;
        let record = (0..table_count)
            .map(|index| 12 + index * 16)
            .find(|&record| &blank_data[record..record + 4] == b"glyf")
            .unwrap();
        let offset =
            u32::from_be_bytes(blank_data[record + 8..record + 12].try_into().unwrap()) as usize;
        let length =
            u32::from_be_bytes(blank_data[record + 12..record + 16].try_into().unwrap()) as usize;
        blank_data[offset..offset + length].fill(0);

        let mut template_db = fontdb::Database::new();
        template_db.load_font_data(NIPAPLAY_FALLBACK_FONT.to_vec());
        let template = template_db.faces().next().unwrap().clone();
        for family in ["Apple Color Emoji", "Segoe UI Emoji", "Noto Color Emoji"] {
            let mut db = fontdb::Database::new();
            let mut emoji = template.clone();
            emoji.id = fontdb::ID::dummy();
            emoji.families = vec![(family.into(), fontdb::Language::English_UnitedStates)];
            emoji.source = fontdb::Source::Binary(Arc::new(blank_data.clone()));
            // Put the blank face first in database order too: the generic
            // fallback must retain its existing priority over it.
            let emoji_id = db.push_face_info(emoji);
            let mut generic = template.clone();
            generic.id = fontdb::ID::dummy();
            generic.families = vec![(
                "Regression Sans".into(),
                fontdb::Language::English_UnitedStates,
            )];
            db.push_face_info(generic);
            db.set_sans_serif_family("Regression Sans");
            db.set_serif_family("Regression Sans");
            let mut fallback = SystemFontFallback::with_database(db, 1);

            assert!(fallback.face_covers(emoji_id, 'A'));
            let blank = fallback.load_face(emoji_id).unwrap();
            let key = |face: &DanmakuFontFace| GlyphCacheKey::new(face.id, 'A', 32.0, 1.0, false);
            assert!(
                rasterize_font_glyph(blank.font.as_ref(), key(&blank))
                    .fill_alpha
                    .iter()
                    .all(|&pixel| pixel == 0),
                "the competing emoji fixture must be invisible"
            );

            let selected = fallback.resolve('A').unwrap();
            assert!(
                rasterize_font_glyph(selected.font.as_ref(), key(&selected))
                    .fill_alpha
                    .iter()
                    .any(|&pixel| pixel > 0),
                "{family} must not hide a visible generic fallback glyph"
            );
        }
    }

    #[test]
    fn fallback_cap_zero_disables_caching() {
        let mut db = fontdb::Database::new();
        db.load_font_data(test_ttc());
        let mut fallback = SystemFontFallback::with_database(db, 1);
        fallback.resident_cap = 0;

        let first = fallback.resolve('A').unwrap();
        let again = fallback.resolve('A').unwrap();

        assert_eq!(again.id, first.id);
        assert!(fallback.loaded.is_empty());
        assert!(fallback.resident.is_empty());
    }
}
