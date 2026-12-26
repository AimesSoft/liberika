//! Disjoint strips let the fragment shader composite a whole comment before
//! applying its opacity, without a render target or draw call per comment.
use crate::danmaku::DanmakuGlyphInstance;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[cfg_attr(feature = "wgpu", derive(bytemuck::Pod, bytemuck::Zeroable))]
pub(crate) struct DanmakuBatchInstance {
    pub rect: [f32; 4],
    pub glyph_start: u32,
    pub glyph_count: u32,
    pub opacity: f32,
    reserved: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[cfg_attr(feature = "wgpu", derive(bytemuck::Pod, bytemuck::Zeroable))]
pub(crate) struct DanmakuBatchGlyph {
    pub rect: [f32; 4],
    pub tex_rect: [f32; 4],
    pub color: [f32; 4],
    pub outline: [f32; 4],
    pub shadow: [f32; 4],
    pub shadow_offset: [f32; 4],
}

#[derive(Default)]
pub(crate) struct DanmakuBatch {
    pub instances: Vec<DanmakuBatchInstance>,
    pub glyphs: Vec<DanmakuBatchGlyph>,
}

/// Reuse work space across all comments in the draw, including the fallback
/// sweep for mixed-direction text, combining marks and the viewer's border.
#[derive(Default)]
struct StripScratch {
    bounds: Vec<[f32; 4]>,
    events: Vec<(f32, usize, bool)>,
    active: Vec<usize>,
}

impl DanmakuBatch {
    pub fn new(items: &[DanmakuGlyphInstance]) -> Self {
        let mut batch = Self {
            instances: Vec::with_capacity(items.len() * 2),
            glyphs: Vec::with_capacity(items.len()),
        };
        let mut scratch = StripScratch::default();
        for comment in items.chunk_by(|a, b| a.item_id == b.item_id) {
            batch.append_comment(comment, &mut scratch);
        }
        batch
    }

    /// Prepare the final upload once per draw. The C-layout record already
    /// consists of six RGBA32Float texels. Balance rows so padding is less
    /// than one glyph per row instead of almost an entire device-width row.
    #[cfg(any(target_os = "windows", feature = "wgpu", test))]
    pub fn glyph_texture(
        &mut self,
        max_dimension: u32,
    ) -> Option<(u32, u32, &[DanmakuBatchGlyph])> {
        const TEXELS: u32 = 6;
        const _: () =
            assert!(size_of::<DanmakuBatchGlyph>() == TEXELS as usize * size_of::<[f32; 4]>());
        if self.glyphs.is_empty() || max_dimension < TEXELS {
            return None;
        }
        let count = u32::try_from(self.glyphs.len()).ok()?;
        let height = count.div_ceil(max_dimension / TEXELS);
        if height > max_dimension {
            return None;
        }
        let row = count.div_ceil(height);
        let width = row.checked_mul(TEXELS)?;
        let padded = usize::try_from(width.checked_mul(height)? / TEXELS).ok()?;
        self.glyphs
            .try_reserve_exact(padded - self.glyphs.len())
            .ok()?;
        self.glyphs.resize(padded, DanmakuBatchGlyph::default());
        Some((width, height, &self.glyphs))
    }

    fn append_comment(&mut self, items: &[DanmakuGlyphInstance], scratch: &mut StripScratch) {
        // The planner gives all glyphs of a comment the same fill/outline
        // alpha, with a relative shadow strength. Factor the shared opacity
        // out once. Taking the maximum also supports caller-supplied plans
        // whose glyphs have different intrinsic alpha values.
        let opacity = items
            .iter()
            .fold(0.0_f32, |a, item| {
                a.max(item.color_rgba[3])
                    .max(item.outline_rgba[3])
                    .max(item.shadow_rgba[3])
            })
            .clamp(0.0, 1.0);
        if opacity <= 0.0 {
            return;
        }
        // The endpoints are a cheap hint for choosing the sweep direction,
        // not an ordering guarantee. Either axis handles arbitrary positions.
        // A vertical run swept across X would test every glyph at every pixel.
        let first = items[0].rect;
        let last = items[items.len() - 1].rect;
        let vertical = (last[1] - first[1]).abs() > (last[0] - first[0]).abs();
        let start = self.instances.len();
        let base = self.glyphs.len();
        let normalize = |mut color: [f32; 4]| {
            color[3] = (color[3] / opacity).clamp(0.0, 1.0);
            color
        };
        let bounds = &mut scratch.bounds;
        bounds.clear();
        bounds.reserve(items.len());
        let mut ordered = true;
        let mut prev_left = f32::NEG_INFINITY;
        let mut prev_right = f32::NEG_INFINITY;
        for item in items {
            self.glyphs.push(DanmakuBatchGlyph {
                rect: item.rect,
                tex_rect: item.tex_rect,
                color: normalize(item.color_rgba),
                outline: normalize(item.outline_rgba),
                shadow: normalize(item.shadow_rgba),
                shadow_offset: [item.shadow_offset[0], item.shadow_offset[1], 0.0, 0.0],
            });
            let [x, y, w, h] = item.rect;
            let [dx, dy] = if item.shadow_rgba[3] > 0.0 {
                item.shadow_offset
            } else {
                [0.0; 2]
            };
            let b = [
                x + dx.min(0.0),
                y + dy.min(0.0),
                x + w + dx.max(0.0),
                y + h + dy.max(0.0),
            ];
            let b = if vertical { transpose(b) } else { b };
            ordered &= b[0] >= prev_left && b[2] >= prev_right && valid_bounds(b);
            prev_left = b[0];
            prev_right = b[2];
            bounds.push(b);
        }
        if ordered {
            self.ordered_strips(bounds, base, opacity);
        } else {
            self.general_strips(scratch, base, opacity);
        }
        if vertical {
            for strip in &mut self.instances[start..] {
                strip.rect = transpose(strip.rect);
            }
        }
    }

    /// Both edge sequences are already ordered for most text. Merge them
    /// directly. The active glyphs then form a contiguous range [first, end).
    fn ordered_strips(&mut self, bounds: &[[f32; 4]], base: usize, opacity: f32) {
        let mut first = 0;
        let mut end = 0;
        let mut left = bounds[0][0];
        while first < bounds.len() {
            if first == end {
                left = bounds[first][0];
            }
            while end < bounds.len() && bounds[end][0] <= left {
                end += 1;
            }
            while first < end && bounds[first][2] <= left {
                first += 1;
            }
            if first == end {
                continue;
            }
            let mut right = bounds[first][2];
            if let Some(next) = bounds.get(end) {
                right = right.min(next[0]);
            }
            let mut top = bounds[first][1];
            let mut bottom = bounds[first][3];
            for b in &bounds[first + 1..end] {
                top = top.min(b[1]);
                bottom = bottom.max(b[3]);
            }
            self.instances.push(DanmakuBatchInstance {
                rect: [left, top, right - left, bottom - top],
                glyph_start: (base + first) as u32,
                glyph_count: (end - first) as u32,
                opacity,
                reserved: 0,
            });
            left = right;
        }
    }

    fn general_strips(&mut self, scratch: &mut StripScratch, base: usize, opacity: f32) {
        let StripScratch {
            bounds,
            events,
            active,
        } = scratch;
        events.clear();
        active.clear();
        for (index, &b) in bounds.iter().enumerate() {
            if valid_bounds(b) {
                events.push((b[0], index, true));
                events.push((b[2], index, false));
            }
        }
        events.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let mut cursor = 0;
        while cursor < events.len() {
            let left = events[cursor].0;
            while cursor < events.len() && events[cursor].0 == left {
                let (_, index, enters) = events[cursor];
                if enters {
                    active.push(index);
                } else if let Some(at) = active.iter().position(|&i| i == index) {
                    active.swap_remove(at);
                }
                cursor += 1;
            }
            if active.is_empty() || cursor == events.len() {
                continue;
            }
            let right = events[cursor].0;
            let mut first = active[0];
            let mut last = first;
            let mut top = bounds[first][1];
            let mut bottom = bounds[first][3];
            for &index in &active[1..] {
                first = first.min(index);
                last = last.max(index);
                top = top.min(bounds[index][1]);
                bottom = bottom.max(bounds[index][3]);
            }
            self.instances.push(DanmakuBatchInstance {
                rect: [left, top, right - left, bottom - top],
                glyph_start: (base + first) as u32,
                glyph_count: (last - first + 1) as u32,
                opacity,
                reserved: 0,
            });
        }
    }
}

fn transpose([x, y, a, b]: [f32; 4]) -> [f32; 4] {
    [y, x, b, a]
}

fn valid_bounds(b: [f32; 4]) -> bool {
    b[2] > b[0] && b[3] > b[1] && b.iter().all(|v| v.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glyph(item_id: u64, x: f32) -> DanmakuGlyphInstance {
        DanmakuGlyphInstance {
            item_id,
            rect: [x, 2.0, 10.0, 10.0],
            tex_rect: [0.0, 0.0, 1.0, 1.0],
            color_rgba: [1.0, 1.0, 1.0, 0.5],
            outline_rgba: [0.0, 0.0, 0.0, 0.5],
            shadow_rgba: [0.0, 0.0, 0.0, 0.275],
            shadow_offset: [-2.0, 3.0],
        }
    }

    #[test]
    #[ignore = "CPU cost of building disjoint strips and GPU glyph data"]
    fn bench_danmaku_batching() {
        use std::{hint::black_box, time::Instant};

        for (name, count, grouped, texture) in [
            ("metal", 240, true, false),
            ("texture", 240, true, true),
            ("small", 16, true, true),
            ("irregular", 240, false, true),
        ] {
            let mut rows = Vec::new();
            for id in 0..count {
                let left = (id * 137 % 3600) as f32;
                for i in 0..14 {
                    let offset = if grouped { i } else { (5 * i + 3) % 14 };
                    let mut mask = glyph(id, left + offset as f32 * 9.125);
                    mask.rect[1] = (id * 17 % 2100) as f32 + (i % 3) as f32;
                    rows.push(mask);
                }
            }
            let mut samples = Vec::new();
            let mut bytes = 0;
            for frame in 0..320 {
                for row in &mut rows {
                    row.rect[0] -= 0.25;
                }
                let start = Instant::now();
                let mut batch = DanmakuBatch::new(black_box(&rows));
                bytes = std::mem::size_of_val(batch.instances.as_slice());
                if texture {
                    let (width, height, texels) = batch.glyph_texture(16384).unwrap();
                    black_box(&texels);
                    bytes += (width * height) as usize * 16;
                } else {
                    bytes += std::mem::size_of_val(batch.glyphs.as_slice());
                }
                black_box(&batch);
                let elapsed = start.elapsed();
                if frame >= 20 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!(
                "batch {name} median {:?} p95 {:?}, {} glyphs {bytes} bytes",
                samples[150],
                samples[285],
                rows.len()
            );
        }
    }

    #[test]
    fn ordered_edges_match_the_general_sweep_exactly() {
        // Generate increasing edge pairs, including equal starts, equal ends,
        // completely coincident boxes, shared boundaries, gaps and overlap.
        for mut code in 0..4096 {
            let mut scratch = StripScratch::default();
            let mut x = -8.0_f32;
            let mut right = -7.0_f32;
            for index in 0..6 {
                x += [0.0, 0.25, 1.0, 9.0][code & 3];
                right = (x + 1.0).max(right + [0.0, 1.0, 4.0, 6.0][(code >> 2) & 3]);
                code >>= 2;
                let y = ((index * 7) % 5) as f32;
                scratch.bounds.push([x, y, right, y + 5.5]);
            }
            let mut sorted = DanmakuBatch::default();
            let mut reference = DanmakuBatch::default();
            sorted.ordered_strips(&scratch.bounds, 3, 0.625);
            reference.general_strips(&mut scratch, 3, 0.625);
            assert_eq!(
                sorted.instances, reference.instances,
                "{:?}",
                scratch.bounds
            );
        }
    }

    #[test]
    fn rotated_text_queries_local_ranges_along_its_baseline() {
        for dx in [0.0, -1.25, 2.5] {
            for dy in [-8.0, 8.0] {
                let mut items: Vec<_> = (0..128)
                    .map(|i| {
                        let mut item = glyph(12, 2.0 + i as f32 * dx);
                        item.rect[1] = 50.0 + i as f32 * dy;
                        item.rect[3] = 11.0;
                        item
                    })
                    .collect();
                items.insert(52, items[50].clone());
                let rotated = DanmakuBatch::new(&items);
                assert!(rotated.instances.iter().all(|s| s.glyph_count <= 5));

                for item in &mut items {
                    item.rect.swap(0, 1);
                    item.rect.swap(2, 3);
                    item.shadow_offset.swap(0, 1);
                }
                let mut reference = DanmakuBatch::new(&items);
                for strip in &mut reference.instances {
                    strip.rect.swap(0, 1);
                    strip.rect.swap(2, 3);
                }
                assert_eq!(rotated.instances, reference.instances);
            }
        }
    }

    #[test]
    fn irregular_or_invalid_edges_do_not_drop_valid_neighbors() {
        let mut invalid = glyph(7, f32::NAN);
        let mut disabled_shadow = glyph(7, 2.0);
        disabled_shadow.shadow_rgba[3] = 0.0;
        disabled_shadow.shadow_offset = [f32::NAN; 2];
        let rows = [
            glyph(7, 15.0),
            invalid.clone(),
            disabled_shadow,
            glyph(7, 4.0),
        ];
        let mut reference = StripScratch {
            bounds: vec![
                [13.0, 2.0, 25.0, 15.0],
                [f32::NAN; 4],
                [2.0, 2.0, 12.0, 12.0],
                [2.0, 2.0, 14.0, 15.0],
            ],
            ..Default::default()
        };
        let mut expected = DanmakuBatch::default();
        expected.general_strips(&mut reference, 0, 0.5);
        assert_eq!(DanmakuBatch::new(&rows).instances, expected.instances);
        invalid.rect[0] = f32::INFINITY;
        assert!(DanmakuBatch::new(&[invalid]).instances.is_empty());
    }

    #[test]
    fn balanced_rows_preserve_addressing_and_only_pad_the_last_record_range() {
        for max in [6_u32, 7, 13, 48, 256, 8192, 16384] {
            let limit = max / 6;
            for count in [1, limit, limit + 1, 2 * limit - 1, 3 * limit + 1] {
                let rows: Vec<_> = (0..count).map(|i| glyph(u64::from(i), i as f32)).collect();
                let mut batch = DanmakuBatch::new(&rows);
                let (width, height, records) = batch.glyph_texture(max).unwrap();
                assert!(width <= max && height <= max && width % 6 == 0);
                assert_eq!(height, count.div_ceil(limit));
                assert_eq!(records.len() * 6, (width * height) as usize);
                assert!(records.len() - (count as usize) < height as usize);
                for (index, glyph) in records[..count as usize].iter().enumerate() {
                    assert_eq!(glyph.rect[0], index as f32);
                }
                assert!(
                    records[count as usize..]
                        .iter()
                        .all(|g| *g == DanmakuBatchGlyph::default())
                );
            }
        }
    }

    #[test]
    fn strips_cover_effects_once_and_keep_comment_order() {
        let batch = DanmakuBatch::new(&[glyph(1, 4.0), glyph(1, 10.0), glyph(2, 4.0)]);
        assert_eq!(batch.glyphs.len(), 3);
        for (index, group) in [(0..2, &batch.instances[..3]), (2..3, &batch.instances[3..])] {
            for x in 0..44 {
                let px = x as f32 * 0.5 + 0.25;
                let covered = group
                    .iter()
                    .filter(|s| px >= s.rect[0] && px < s.rect[0] + s.rect[2])
                    .count();
                let right = if index.start == 0 { 20.0 } else { 14.0 };
                assert_eq!(covered, usize::from(px >= 2.0 && px < right));
            }
            for strip in group {
                assert!(index.contains(&(strip.glyph_start as usize)));
                assert!(strip.glyph_start as usize + strip.glyph_count as usize <= index.end);
                assert_eq!(strip.opacity, 0.5);
                assert_eq!(strip.rect[1], 2.0);
                assert_eq!(strip.rect[3], 13.0);
            }
        }
        assert_eq!(batch.glyphs[0].color[3], 1.0);
        assert_eq!(batch.glyphs[0].outline[3], 1.0);
        assert!((batch.glyphs[0].shadow[3] - 0.55).abs() < 1e-6);
    }

    #[test]
    fn glyph_texture_preserves_fields_across_rows_and_checks_limits() {
        let mut batch = DanmakuBatch::new(&[glyph(1, 1.0), glyph(1, 2.0), glyph(2, 3.0)]);
        let expected = batch.glyphs.clone();
        let (width, height, records) = batch.glyph_texture(13).unwrap();
        assert_eq!((width, height, records.len()), (12, 2, 4));
        assert_eq!(&records[..3], expected);
        assert_eq!(records[3], DanmakuBatchGlyph::default());
        assert!(batch.glyph_texture(5).is_none());
        assert!(DanmakuBatch::default().glyph_texture(64).is_none());
        let mut crowded =
            DanmakuBatch::new(&(0..7).map(|i| glyph(i, i as f32)).collect::<Vec<_>>());
        assert!(crowded.glyph_texture(6).is_none());
    }

    #[test]
    fn invisible_comments_are_empty_and_intrinsic_alpha_is_preserved() {
        let mut a = glyph(1, 1.0);
        a.color_rgba[3] = 0.0;
        a.outline_rgba[3] = 0.0;
        a.shadow_rgba[3] = 0.0;
        let empty = DanmakuBatch::new(&[a]);
        assert!(empty.instances.is_empty());
        assert!(empty.glyphs.is_empty());
        let mut a = glyph(2, 1.0);
        a.color_rgba[3] = 0.25;
        let batch = DanmakuBatch::new(&[a]);
        assert_eq!(batch.glyphs[0].color[3], 0.5);
        assert!(batch.instances.iter().all(|s| s.opacity == 0.5));
    }

    #[test]
    fn gpu_structs_follow_shared_alignment() {
        assert_eq!(std::mem::size_of::<DanmakuBatchInstance>(), 32);
        assert_eq!(std::mem::offset_of!(DanmakuBatchInstance, glyph_start), 16);
        assert_eq!(std::mem::size_of::<DanmakuBatchGlyph>(), 96);
        assert_eq!(std::mem::offset_of!(DanmakuBatchGlyph, shadow_offset), 80);
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use crate::danmaku::{
        DanmakuFrameStats, DanmakuGlyphAtlas, DanmakuGlyphInstance, DanmakuRenderPlan,
        DanmakuViewport,
    };
    use std::{sync::Arc, time::Duration};
    pub fn plan(scale: usize, opacity: f32, color: [f32; 3]) -> DanmakuRenderPlan {
        let size = 8 * scale;
        let mut fill = vec![0; size * size];
        let mut outline = fill.clone();
        for y in 0..size {
            for x in 0..size {
                let (x0, y0) = (x / scale, y / scale);
                if (1..7).contains(&x0) && (1..7).contains(&y0) {
                    outline[y * size + x] = 255;
                }
                if (2..6).contains(&x0) && (2..6).contains(&y0) {
                    fill[y * size + x] = 128;
                }
                if (3..5).contains(&x0) && (3..5).contains(&y0) {
                    fill[y * size + x] = 255;
                }
            }
        }
        let stroke = if color == [0.0; 3] { 1.0 } else { 0.0 };
        DanmakuRenderPlan {
            media_time: Duration::ZERO,
            generation: 1,
            viewport: DanmakuViewport::new(32, 24),
            atlas: Some(Arc::new(DanmakuGlyphAtlas {
                width: size as u32,
                height: size as u32,
                stride: size,
                fill_alpha: fill,
                outline_alpha: outline,
                version: scale as u64,
                update: None,
            })),
            items: vec![DanmakuGlyphInstance {
                item_id: 1,
                rect: [4.0, 4.0, 8.0, 8.0],
                tex_rect: [0.0, 0.0, 1.0, 1.0],
                color_rgba: [color[0], color[1], color[2], opacity],
                outline_rgba: [stroke, stroke, stroke, opacity],
                shadow_rgba: [0.0, 0.0, 0.0, opacity * 0.55],
                shadow_offset: [1.0, 1.0],
            }],
            color_atlas: None,
            color_glyphs: Vec::new(),
            frame_stats: DanmakuFrameStats::default(),
        }
    }

    fn near(actual: [f32; 4], rgb: [f32; 3]) {
        for i in 0..3 {
            assert!(
                (actual[i] - rgb[i]).abs() <= 2.0 / 255.0,
                "actual={actual:?}, expected={rgb:?}"
            );
        }
        assert!((actual[3] - 1.0).abs() < 0.001);
    }

    pub fn check_opacity(mut render: impl FnMut(&DanmakuRenderPlan, [f32; 4]) -> Vec<[f32; 4]>) {
        for scale in [1, 2] {
            for opacity in [0.0, 0.25, 0.5, 0.8, 1.0] {
                for background in [0.0, 0.5, 1.0] {
                    for color in [[1.0; 3], [0.0; 3], [1.0, 0.0, 0.0]] {
                        let plan = plan(scale, opacity, color);
                        let pixels = render(&plan, [background, background, background, 1.0]);
                        let expected = color.map(|c| c * opacity + background * (1.0 - opacity));
                        near(pixels[7 * 32 + 7], expected);
                        let stroke = plan.items[0].outline_rgba[0];
                        near(
                            pixels[7 * 32 + 5],
                            [stroke * opacity + background * (1.0 - opacity); 3],
                        );
                        let f = 128.0 / 255.0;
                        near(
                            pixels[7 * 32 + 6],
                            color.map(|c| {
                                (c * f + stroke * (1.0 - f)) * opacity
                                    + background * (1.0 - opacity)
                            }),
                        );
                        near(
                            pixels[11 * 32 + 11],
                            [background * (1.0 - 0.55 * opacity); 3],
                        );
                        near(pixels[0], [background; 3]);
                    }
                }
            }
        }
    }
    pub fn check_boundaries(mut render: impl FnMut(&DanmakuRenderPlan, [f32; 4]) -> Vec<[f32; 4]>) {
        let mut p = plan(2, 0.5, [1.0; 3]);
        let atlas = Arc::make_mut(p.atlas.as_mut().unwrap());
        atlas.fill_alpha.fill(255);
        atlas.outline_alpha.fill(255);
        atlas.version = 99;
        p.items.push(p.items[0].clone());
        for axis in [0, 1] {
            for shift in [0.0, 0.125, 0.25, 0.5, 0.75, 0.875] {
                p.items[0].rect[1 - axis] = 4.0;
                p.items[1].rect[1 - axis] = 4.0;
                p.items[0].rect[axis] = 4.0 + shift;
                p.items[1].rect[axis] = 9.0 + shift;
                let pixels = render(&p, [0.0, 0.0, 0.0, 1.0]);
                for pos in 5..17 {
                    let index = if axis == 0 {
                        7 * 32 + pos
                    } else {
                        pos * 32 + 7
                    };
                    near(pixels[index], [0.5; 3]);
                }
            }
        }
    }
    pub fn check_overlap(mut render: impl FnMut(&DanmakuRenderPlan, [f32; 4]) -> Vec<[f32; 4]>) {
        let mut p = plan(2, 0.5, [1.0; 3]);
        p.items.push(p.items[0].clone());
        let pixels = render(&p, [0.0, 0.0, 0.0, 1.0]);
        near(pixels[7 * 32 + 7], [0.5; 3]);
        // Neighboring glyph's black outline must not pollute this glyph's fill.
        p.items[1].rect[0] = 7.0;
        let pixels = render(&p, [0.0, 0.0, 0.0, 1.0]);
        near(pixels[7 * 32 + 8], [0.5; 3]);
        // A different comment really is a separate translucent layer.
        p.items[1].rect[0] = 4.0;
        p.items[1].item_id = 2;
        p.items[1].color_rgba = [1.0, 0.0, 0.0, 0.5];
        let pixels = render(&p, [0.0, 0.0, 0.0, 1.0]);
        near(pixels[7 * 32 + 7], [0.75, 0.25, 0.25]);
        // Negative shadow offsets must stay inside the strip's coverage.
        p.items.truncate(1);
        p.items[0].shadow_offset = [-3.0, -2.0];
        let pixels = render(&p, [1.0; 4]);
        near(pixels[3 * 32 + 2], [1.0 - 0.5 * 0.55; 3]);
    }
    pub fn check_target_alpha(
        mut render: impl FnMut(&DanmakuRenderPlan, [f32; 4]) -> Vec<[f32; 4]>,
    ) {
        for alpha in [0.0, 0.5, 1.0] {
            let p = plan(1, 0.5, [1.0; 3]);
            let pixels = render(&p, [0.0, 0.0, 0.0, alpha]);
            let pixel = pixels[7 * 32 + 7];
            for c in &pixel[..3] {
                assert!((*c - 0.5).abs() <= 2.0 / 255.0, "{pixel:?}");
            }
            assert!(
                (pixel[3] - (0.5 + alpha * 0.5)).abs() <= 2.0 / 255.0,
                "{pixel:?}"
            );
        }
    }
}
