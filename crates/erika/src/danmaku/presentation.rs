//! Build display geometry from a completed, immutable pair of glyph atlases.
use std::{ops::Range, sync::Weak};

use super::*;

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Atlases {
    pub(super) masks: Option<Arc<DanmakuGlyphAtlas>>,
    pub(super) pictures: Option<Arc<DanmakuColorAtlas>>,
}

impl Atlases {
    /// Font-size previews scale the glyphs without changing their texture coordinates.
    pub(super) fn render(&self, layout: &DanmakuFrameLayout, scale: f32) -> DanmakuRenderPlan {
        let mut plan =
            DanmakuRenderPlan::empty(layout.media_time, layout.generation, layout.viewport);
        if layout.items.is_empty() || self.masks.is_none() {
            return plan;
        }
        plan.frame_stats = DanmakuFrameStats::from_layout(layout);
        plan.atlas = self.masks.clone();
        plan.color_atlas = self.pictures.clone();
        plan.items.reserve(
            layout
                .items
                .iter()
                .map(|item| item.text_layout.glyphs.len() + if item.is_self { 4 } else { 0 })
                .sum(),
        );
        for item in &layout.items {
            plan.append_comment(item, scale);
        }
        plan
    }
}

impl DanmakuRenderPlan {
    fn append_comment(&mut self, item: &DanmakuPlacedItem, scale: f32) {
        let color = item.color.rgba(item.opacity);
        if color[3] <= 0.0 {
            return;
        }
        let Some(atlas) = &self.atlas else {
            return;
        };
        self.items.extend(item_masks(
            item,
            color,
            atlas,
            scale,
            self.viewport.scale_factor,
        ));
        if let Some(atlas) = &self.color_atlas {
            self.color_glyphs
                .extend(item_pictures(item, color[3], atlas, scale));
        }
    }
}

fn item_masks(
    item: &DanmakuPlacedItem,
    color: [f32; 4],
    atlas: &DanmakuGlyphAtlas,
    scale: f32,
    scale_factor: f32,
) -> impl Iterator<Item = DanmakuGlyphInstance> {
    let atlas_w = atlas.width.max(1) as f32;
    let atlas_h = atlas.height.max(1) as f32;
    let border = item
        .is_self
        .then(|| self_border(item, scale, scale_factor, atlas_w, atlas_h));
    let [x, y] = scaled_origin(item, scale);
    let outline = item.color.outline_rgba(item.opacity);
    let glyphs = item.text_layout.glyphs.iter().map(move |placement| {
        let glyph = &placement.glyph;
        let packed = glyph.mask;
        DanmakuGlyphInstance {
            item_id: item.item_id,
            rect: [
                x + placement.mask_x * scale,
                // Preserve the baseline-first rounding of ordinary labels.
                // Changing the order can select adjacent atlas texels.
                y + placement.origin_y * scale + glyph.offset_y * scale,
                packed.width as f32 / glyph.key.raster_scale() * scale,
                packed.height as f32 / glyph.key.raster_scale() * scale,
            ],
            tex_rect: [
                packed.x as f32 / atlas_w,
                packed.y as f32 / atlas_h,
                packed.width as f32 / atlas_w,
                packed.height as f32 / atlas_h,
            ],
            color_rgba: color,
            outline_rgba: outline,
            shadow_rgba: [0.0, 0.0, 0.0, (color[3] * item.shadow_alpha).min(1.0)],
            shadow_offset: item.shadow_offset,
        }
    });
    border.into_iter().flatten().chain(glyphs)
}

fn item_pictures(
    item: &DanmakuPlacedItem,
    opacity: f32,
    atlas: &DanmakuColorAtlas,
    scale: f32,
) -> impl Iterator<Item = DanmakuColorGlyph> {
    let [x, y] = scaled_origin(item, scale);
    let (atlas_w, atlas_h) = (atlas.width.max(1) as f32, atlas.height.max(1) as f32);
    item.text_layout.glyphs.iter().filter_map(move |placement| {
        let bitmap = placement.glyph.color.as_ref()?;
        let packed = bitmap.packed?;
        let em = placement.glyph.key.font_size() * scale;
        Some(DanmakuColorGlyph {
            rect: [
                x + (placement.mask_x + bitmap.inset) * scale,
                y + placement.origin_y * scale + (placement.glyph.offset_y + bitmap.inset) * scale,
                bitmap.em_width * em,
                bitmap.em_height * em,
            ],
            tex_rect: [
                packed.x as f32 / atlas_w,
                packed.y as f32 / atlas_h,
                packed.width as f32 / atlas_w,
                packed.height as f32 / atlas_h,
            ],
            opacity,
        })
    })
}

/// Where a comment's text box starts while a font-size preview scales it:
/// static comments keep their center (top) or bottom edge.
fn scaled_origin(item: &DanmakuPlacedItem, scale: f32) -> [f32; 2] {
    let x = match item.mode {
        DanmakuMode::Top | DanmakuMode::Bottom => item.x + item.width * (1.0 - scale) * 0.5,
        _ => item.x,
    };
    let y = if item.mode == DanmakuMode::Bottom {
        item.y + item.height * (1.0 - scale)
    } else {
        item.y
    };
    [x, y]
}

fn border_rects([x, y]: [f32; 2], width: f32, height: f32, scale_factor: f32) -> [[f32; 4]; 4] {
    let scale_factor = sanitize_f32(scale_factor, 1.0).max(0.1);
    let line = (SELF_BORDER_WIDTH * scale_factor).round().max(1.0);
    let outset = SELF_BORDER_PADDING * scale_factor + line * 0.5;
    let left = x - outset;
    let top = (y - outset).round();
    let width = width + outset * 2.0;
    let height = ((y + height + outset).round() - top).max(line * 2.0);
    [
        [left, top, width, line],
        [left, top + height - line, width, line],
        [left, top + line, line, height - line * 2.0],
        [left + width - line, top + line, line, height - line * 2.0],
    ]
}

/// Frame the viewer's own comment with four non-overlapping bars that sample
/// the atlas's solid block, so every renderer draws them as it draws glyphs:
/// white at the comment's opacity, with the text's shadow and no outline.
/// The line is a whole number of device pixels, and its rows sit on the
/// pixel grid, so it stays crisp while the comment scrolls.
fn self_border(
    item: &DanmakuPlacedItem,
    scale: f32,
    scale_factor: f32,
    atlas_w: f32,
    atlas_h: f32,
) -> [DanmakuGlyphInstance; 4] {
    let color = DanmakuColor::WHITE.rgba(item.opacity);
    let shadow = [0.0, 0.0, 0.0, (color[3] * item.shadow_alpha).min(1.0)];
    let tex_rect = [
        1.0 / atlas_w,
        1.0 / atlas_h,
        (SOLID_ATLAS_BLOCK - 2) as f32 / atlas_w,
        (SOLID_ATLAS_BLOCK - 2) as f32 / atlas_h,
    ];
    let [x, y] = scaled_origin(item, scale);
    let [dx, dy, width, height] = item
        .text_layout
        .rotation
        .axes()
        .bounds(item.width * scale, item.height * scale);
    border_rects([x + dx, y + dy], width, height, scale_factor).map(|rect| DanmakuGlyphInstance {
        item_id: item.item_id,
        rect,
        tex_rect,
        color_rgba: color,
        outline_rgba: [0.0; 4],
        shadow_rgba: shadow,
        shadow_offset: item.shadow_offset,
    })
}

/// One run in drawing order, including zero-length runs for transparent
/// comments. Identify it by its index in this window, as source IDs can repeat.
struct VisibleRun {
    index: usize,
    masks: Range<usize>,
    pictures: Range<usize>,
}

impl VisibleRun {
    /// The same prepared row at the same preview scale has the same number
    /// and order of glyphs until its alpha crosses zero. Replace this run
    /// in place and leave later scrolling and fixed comments intact.
    fn update_animation(
        &self,
        plan: &mut DanmakuRenderPlan,
        item: &DanmakuPlacedItem,
        scale: f32,
    ) -> bool {
        let color = item.color.rgba(item.opacity);
        if color[3] <= 0.0 {
            return self.masks.is_empty();
        }
        if self.masks.is_empty() {
            return !item.is_self && item.text_layout.glyphs.is_empty();
        }
        let Some(atlas) = &plan.atlas else {
            return false;
        };
        let masks = item_masks(item, color, atlas, scale, plan.viewport.scale_factor);
        for (dst, mask) in plan.items[self.masks.clone()].iter_mut().zip(masks) {
            *dst = mask;
        }
        if !self.pictures.is_empty()
            && let Some(atlas) = &plan.color_atlas
        {
            let pictures = item_pictures(item, color[3], atlas, scale);
            for (dst, picture) in plan.color_glyphs[self.pictures.clone()]
                .iter_mut()
                .zip(pictures)
            {
                *dst = picture;
            }
        }
        true
    }

    fn update_x(
        &self,
        plan: &mut DanmakuRenderPlan,
        item: &PreparedDanmakuItem,
        x: f32,
        scale: f32,
    ) {
        if !matches!(item.mode, DanmakuMode::Scroll | DanmakuMode::ScrollReverse)
            || self.masks.is_empty()
        {
            return;
        }
        let mut glyphs = &mut plan.items[self.masks.clone()];
        if item.is_self {
            let (bars, text) = glyphs.split_at_mut(4);
            let rects = border_rects(
                [x, item.y],
                item.width * scale,
                item.height * scale,
                plan.viewport.scale_factor,
            );
            for (bar, rect) in bars.iter_mut().zip(rects) {
                bar.rect = rect;
            }
            glyphs = text;
        }
        // Derive absolute positions every tick. Adding deltas would accumulate
        // rounding errors and make a backward seek land on different pixels.
        let placements = &item.text_layout.glyphs;
        debug_assert_eq!(glyphs.len(), placements.len());
        for (glyph, placement) in glyphs.iter_mut().zip(placements) {
            glyph.rect[0] = x + placement.mask_x * scale;
        }
        if !self.pictures.is_empty() {
            let positions = placements.iter().filter_map(|placement| {
                let bitmap = placement.glyph.color.as_ref()?;
                bitmap.packed?;
                Some(x + (placement.mask_x + bitmap.inset) * scale)
            });
            for (picture, left) in plan.color_glyphs[self.pictures.clone()]
                .iter_mut()
                .zip(positions)
            {
                picture.rect[0] = left;
            }
        }
    }
}

/// A frame belongs to one immutable window and preview scale. A weak handle
/// neither pins the old window nor allows pointer reuse. Paint edits through
/// Arc::make_mut detach it even when no other reader remains.
#[derive(Default)]
pub(crate) struct DanmakuPresentation {
    pub(crate) plan: Option<DanmakuRenderPlan>,
    source: Weak<DfmPreparedLayout>,
    scale: f32,
    visible: Vec<VisibleRun>,
}

impl DanmakuPresentation {
    #[cfg(any(not(target_arch = "wasm32"), test))]
    pub(crate) fn retarget(&mut self, viewport: DanmakuViewport) {
        if let Some(plan) = self.plan.as_mut()
            && plan.viewport != viewport
        {
            plan.retarget(viewport);
            self.source = Weak::new();
        }
    }

    pub(crate) fn refresh(
        &mut self,
        prepared: &Arc<DfmPreparedLayout>,
        media_time: Duration,
        generation: u64,
        font_size: f32,
        viewport: Option<DanmakuViewport>,
    ) -> &DanmakuRenderPlan {
        let scale = font_size / prepared.font_size();
        let viewport = viewport.unwrap_or(prepared.viewport);
        let reusable = self.source.as_ptr() == Arc::as_ptr(prepared)
            && self.scale == scale
            && self
                .plan
                .as_ref()
                .is_some_and(|plan| plan.generation == generation && plan.viewport == viewport);
        let plan = self.plan.get_or_insert_with(|| {
            DanmakuRenderPlan::empty(media_time, generation, prepared.viewport)
        });
        if reusable && plan.media_time == media_time {
            return plan;
        }
        if !reusable || viewport != prepared.viewport {
            self.source = Arc::downgrade(prepared);
            self.scale = scale;
            self.visible.clear();
            plan.items.clear();
            plan.color_glyphs.clear();
            plan.atlas = None;
            plan.color_atlas = None;
            plan.frame_stats = DanmakuFrameStats::default();
        }
        plan.media_time = media_time;
        plan.generation = generation;
        plan.viewport = prepared.viewport;
        if prepared.config.enabled && prepared.atlases.masks.is_some() {
            update_visible(plan, &mut self.visible, prepared, scale);
        }
        plan.retarget(viewport);
        plan
    }
}

/// Reuse the common prefix. Scrolling comments only need new X positions.
/// Rebuild the suffix on membership changes, including transitions between
/// a transparent animation and a visible one.
fn update_visible(
    plan: &mut DanmakuRenderPlan,
    visible: &mut Vec<VisibleRun>,
    prepared: &DfmPreparedLayout,
    scale: f32,
) {
    let mut count = 0;
    let mut changed = false;
    dfm::for_each_frame_item(&prepared.dfm_layout, plan.media_time, |frame| {
        let item = &prepared.items[frame.item_index];
        if let Some(run) = visible.get(count)
            && run.index == frame.item_index
        {
            if item.mode != DanmakuMode::Special {
                run.update_x(plan, item, frame.x as f32, scale);
                count += 1;
                return;
            }
            if run.update_animation(plan, &prepared.place(&frame), scale) {
                count += 1;
                return;
            }
        }
        if !changed {
            truncate(plan, visible, count);
            changed = true;
        }
        if plan.atlas.is_none() {
            plan.atlas = prepared.atlases.masks.clone();
            plan.color_atlas = prepared.atlases.pictures.clone();
        }
        let mask_start = plan.items.len();
        let picture_start = plan.color_glyphs.len();
        plan.append_comment(&prepared.place(&frame), scale);
        visible.push(VisibleRun {
            index: frame.item_index,
            masks: mask_start..plan.items.len(),
            pictures: picture_start..plan.color_glyphs.len(),
        });
        count += 1;
    });
    if count < visible.len() {
        truncate(plan, visible, count);
        changed = true;
    }
    if !changed {
        return;
    }
    if visible.is_empty() {
        plan.atlas = None;
        plan.color_atlas = None;
        plan.frame_stats = DanmakuFrameStats::default();
    } else {
        plan.frame_stats = DanmakuFrameStats::from_rows(
            prepared.stats,
            visible.iter().map(|run| {
                let item = &prepared.items[run.index];
                (item.mode, item.track_index, item.y, item.height)
            }),
        );
    }
}

fn truncate(plan: &mut DanmakuRenderPlan, visible: &mut Vec<VisibleRun>, count: usize) {
    if let Some(next) = visible.get(count) {
        plan.items.truncate(next.masks.start);
        plan.color_glyphs.truncate(next.pictures.start);
        visible.truncate(count);
    }
}
