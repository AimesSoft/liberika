//! Append-only shelves for the two textures in a prepared comment window.
//!
//! The atlas itself owns the published image. A subsequent append can reuse
//! both pixel buffers when the previous window is gone. If a renderer still
//! holds a snapshot, only the first write to that image copies the pixels.

use super::{
    ColorBitmap, DanmakuAtlasUpdate, DanmakuColorAtlas, DanmakuGlyphAtlas, GlyphCacheKey,
    PackedGlyph, RasterizedGlyph, Rotation, SOLID_ATLAS_BLOCK,
};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

pub(super) const GLYPH_ATLAS_WIDTH: u32 = 2048;
const COLOR_ATLAS_WIDTH: u32 = 1024;
const INITIAL_HEIGHT: u32 = 256;
const COLOR_ATLAS_MAX_HEIGHT: u32 = 4096;
/// Keep a picture's edge from filtering into its neighbor.
const COLOR_ATLAS_GAP: u32 = 2;
const GLYPH_CACHE_SOFT_LIMIT: usize = 4096;
const GLYPH_ATLAS_SOFT_HEIGHT: u32 = 8192;
const GLYPH_ATLAS_MAX_HEIGHT: u32 = 16384;

fn next_version() -> u64 {
    // Renderers use versions across font changes, recycled windows and engines.
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The placement and both texture coordinates become visible together. A
/// concurrent miss may rasterize the same glyph twice, but only one result is
/// packed. The temporary masks and decoded emoji are dropped after the copy.
#[derive(Debug)]
pub(super) struct GlyphCache {
    entries: HashMap<GlyphCacheKey, CachedGlyph>,
    masks: PersistentGlyphAtlas,
    pictures: PersistentColorAtlas,
}

#[derive(Debug, Clone)]
pub(super) enum CachedGlyph {
    Blank(f32),
    Image(Arc<GlyphImage>),
}

impl CachedGlyph {
    pub(super) fn advance(&self) -> f32 {
        match self {
            Self::Blank(advance) => *advance,
            Self::Image(image) => image.advance,
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct GlyphImage {
    pub(super) key: GlyphCacheKey,
    pub(super) advance: f32,
    pub(super) offset_x: f32,
    pub(super) offset_y: f32,
    pub(super) mask: PackedGlyph,
    pub(super) color: Option<Picture>,
}

/// Only geometry is needed after the source pixels have been copied.
#[derive(Debug, PartialEq)]
pub(super) struct Picture {
    pub(super) inset: f32,
    pub(super) em_width: f32,
    pub(super) em_height: f32,
    pub(super) packed: Option<PackedGlyph>,
}

impl GlyphCache {
    pub(super) fn new() -> Self {
        Self {
            entries: HashMap::new(),
            masks: PersistentGlyphAtlas::new(),
            pictures: PersistentColorAtlas::new(),
        }
    }

    pub(super) fn needs_recycling(&self) -> bool {
        self.entries.len() >= GLYPH_CACHE_SOFT_LIMIT
            || self.masks.needs_recycling()
            || self.pictures.needs_recycling()
    }

    pub(super) fn snapshot(&mut self) -> super::presentation::Atlases {
        super::presentation::Atlases {
            masks: self.masks.snapshot(),
            pictures: self.pictures.snapshot(),
        }
    }

    pub(super) fn get(&self, key: GlyphCacheKey) -> Option<CachedGlyph> {
        self.entries.get(&key).cloned()
    }

    pub(super) fn insert(&mut self, glyph: &RasterizedGlyph) -> CachedGlyph {
        let key = glyph.key;
        self.entries
            .entry(key)
            .or_insert_with(|| {
                let Some(mask) = self.masks.pack(glyph) else {
                    return CachedGlyph::Blank(glyph.advance);
                };
                let color = glyph.color.as_ref().map(|bitmap| Picture {
                    inset: key.raster_pad() as f32 / key.raster_scale(),
                    em_width: bitmap.em_width,
                    em_height: bitmap.em_height,
                    packed: self
                        .pictures
                        .pack((key.font_id, key.ch, key.rotation), bitmap),
                });
                CachedGlyph::Image(Arc::new(GlyphImage {
                    key,
                    mask,
                    color,
                    advance: glyph.advance,
                    offset_x: glyph.offset_x,
                    offset_y: glyph.offset_y,
                }))
            })
            .clone()
    }
}

#[derive(Debug, Default)]
struct Shelf {
    x: u32,
    y: u32,
    row_height: u32,
    overflowed: bool,
}

impl Shelf {
    /// Commit to a new row only once the rectangle is known to fit. A single
    /// oversized bitmap can never benefit from recycling the whole atlas.
    fn reserve(
        &mut self,
        width: u32,
        height: u32,
        stride: u32,
        limit: u32,
        gap: u32,
    ) -> Option<PackedGlyph> {
        if width == 0 || height == 0 || width > stride - gap || height > limit {
            return None;
        }
        let wrap = self.x + width + gap > stride;
        let (x, y) = if wrap {
            (0, self.y + self.row_height + gap)
        } else {
            (self.x, self.y)
        };
        if y + height > limit {
            self.overflowed = true;
            return None;
        }
        self.x = x + width + gap;
        self.y = y;
        self.row_height = if wrap {
            height
        } else {
            self.row_height.max(height)
        };
        Some(PackedGlyph {
            x,
            y,
            width,
            height,
        })
    }
}

#[derive(Debug)]
struct PersistentColorAtlas {
    shelf: Shelf,
    image: Arc<DanmakuColorAtlas>,
    packed: HashMap<(u32, char, Rotation), PackedGlyph>,
}

pub(super) fn picture_fits(width: u32, height: u32) -> bool {
    (1..=COLOR_ATLAS_WIDTH - COLOR_ATLAS_GAP).contains(&width)
        && (1..=COLOR_ATLAS_MAX_HEIGHT).contains(&height)
}

pub(super) fn valid_picture(bitmap: &ColorBitmap) -> bool {
    picture_fits(bitmap.width, bitmap.height)
        && bitmap.rgba.len() >= (bitmap.width * bitmap.height * 4) as usize
}

impl PersistentColorAtlas {
    fn new() -> Self {
        Self {
            shelf: Shelf::default(),
            image: Arc::new(DanmakuColorAtlas {
                width: COLOR_ATLAS_WIDTH,
                height: 0,
                rgba: Vec::new(),
                version: 0,
            }),
            packed: HashMap::new(),
        }
    }

    fn needs_recycling(&self) -> bool {
        self.shelf.overflowed
    }

    fn pack(&mut self, key: (u32, char, Rotation), bitmap: &ColorBitmap) -> Option<PackedGlyph> {
        if let Some(packed) = self.packed.get(&key) {
            return Some(*packed);
        }
        if !valid_picture(bitmap) {
            return None;
        }
        let row_bytes = bitmap.width as usize * 4;
        let packed = self.shelf.reserve(
            bitmap.width,
            bitmap.height,
            COLOR_ATLAS_WIDTH,
            COLOR_ATLAS_MAX_HEIGHT,
            COLOR_ATLAS_GAP,
        )?;
        let image = Arc::make_mut(&mut self.image);
        let bottom = packed.y + packed.height;
        if bottom > image.height {
            image.height = bottom.next_power_of_two().max(INITIAL_HEIGHT);
            image
                .rgba
                .resize((image.width * image.height * 4) as usize, 0);
        }
        for row in 0..packed.height as usize {
            let source = row * row_bytes;
            let target = ((packed.y as usize + row) * image.width as usize + packed.x as usize) * 4;
            image.rgba[target..target + row_bytes]
                .copy_from_slice(&bitmap.rgba[source..source + row_bytes]);
        }
        self.packed.insert(key, packed);
        image.version = next_version();
        Some(packed)
    }

    fn snapshot(&self) -> Option<Arc<DanmakuColorAtlas>> {
        (!self.packed.is_empty()).then(|| Arc::clone(&self.image))
    }
}

#[derive(Debug)]
struct PersistentGlyphAtlas {
    shelf: Shelf,
    image: Arc<DanmakuGlyphAtlas>,
    dirty_bounds: Option<[u32; 4]>,
}

impl PersistentGlyphAtlas {
    fn new() -> Self {
        Self {
            shelf: Shelf {
                x: SOLID_ATLAS_BLOCK,
                row_height: SOLID_ATLAS_BLOCK,
                ..Shelf::default()
            },
            image: Arc::new(DanmakuGlyphAtlas {
                width: GLYPH_ATLAS_WIDTH,
                height: 0,
                stride: GLYPH_ATLAS_WIDTH as usize,
                fill_alpha: Vec::new(),
                outline_alpha: Vec::new(),
                version: 0,
                update: None,
            }),
            dirty_bounds: None,
        }
    }

    fn needs_recycling(&self) -> bool {
        self.image.height >= GLYPH_ATLAS_SOFT_HEIGHT
    }

    fn pack(&mut self, glyph: &RasterizedGlyph) -> Option<PackedGlyph> {
        if !glyph.has_bitmap() {
            return None;
        }
        let packed = self.shelf.reserve(
            glyph.width,
            glyph.height,
            GLYPH_ATLAS_WIDTH,
            GLYPH_ATLAS_MAX_HEIGHT,
            0,
        )?;
        let image = Arc::make_mut(&mut self.image);
        let right = packed.x + packed.width;
        let bottom = packed.y + packed.height;
        if bottom > image.height {
            Self::grow(image, bottom);
        }
        for row in 0..packed.height as usize {
            let src = row * glyph.stride;
            let dst = (packed.y as usize + row) * image.stride + packed.x as usize;
            let len = packed.width as usize;
            image.fill_alpha[dst..dst + len].copy_from_slice(&glyph.fill_alpha[src..src + len]);
            image.outline_alpha[dst..dst + len]
                .copy_from_slice(&glyph.outline_alpha[src..src + len]);
        }
        self.dirty_bounds = Some(match self.dirty_bounds {
            Some([left, top, old_right, old_bottom]) => [
                left.min(packed.x),
                top.min(packed.y),
                old_right.max(right),
                old_bottom.max(bottom),
            ],
            None => [packed.x, packed.y, right, bottom],
        });
        Some(packed)
    }

    fn grow(image: &mut DanmakuGlyphAtlas, bottom: u32) {
        let first = image.height == 0;
        image.height = bottom.next_power_of_two().max(INITIAL_HEIGHT);
        let len = image.stride * image.height as usize;
        for mask in [&mut image.fill_alpha, &mut image.outline_alpha] {
            mask.resize(len, 0);
            if first {
                for row in 0..SOLID_ATLAS_BLOCK as usize {
                    let start = row * image.stride;
                    mask[start..start + SOLID_ATLAS_BLOCK as usize].fill(255);
                }
            }
        }
    }

    fn snapshot(&mut self) -> Option<Arc<DanmakuGlyphAtlas>> {
        if self.image.height == 0 {
            return None;
        }
        if let Some([x, y, right, bottom]) = self.dirty_bounds.take() {
            let image = Arc::make_mut(&mut self.image);
            image.update = (image.version != 0).then_some(DanmakuAtlasUpdate {
                from_version: image.version,
                x,
                y,
                width: right - x,
                height: bottom - y,
            });
            image.version = next_version();
        }
        Some(Arc::clone(&self.image))
    }
}

#[cfg(test)]
mod tests {
    use super::super::DanmakuTextRasterizer;
    use super::*;

    fn square() -> ColorBitmap {
        ColorBitmap {
            width: 2,
            height: 2,
            rgba: vec![200; 16],
            left: 0.0,
            em_width: 1.0,
            em_height: 1.0,
            advance: 1.0,
        }
    }

    #[test]
    fn full_color_shelf_recycles_at_the_window_boundary_without_mutating_a_frame() {
        let mut rasterizer = DanmakuTextRasterizer::default();
        let first = square();
        let mut second = square();
        second.rgba.fill(71);
        let old = {
            let mut cache = rasterizer.glyph_cache.lock().unwrap();
            let atlas = &mut cache.pictures;
            let origin = atlas.pack((0, 'a', Rotation::default()), &first).unwrap();
            let old = atlas.snapshot().unwrap();
            atlas.shelf.x = COLOR_ATLAS_WIDTH;
            atlas.shelf.y = COLOR_ATLAS_MAX_HEIGHT - first.height;
            assert!(atlas.pack((1, 'b', Rotation::default()), &second).is_none());
            assert!(atlas.needs_recycling());
            assert_eq!(
                atlas.pack((0, 'a', Rotation::default()), &first),
                Some(origin)
            );
            assert!(Arc::ptr_eq(&old, &atlas.snapshot().unwrap()));
            old
        };
        let old_text_cache = Arc::clone(&rasterizer.text_layout_cache);
        rasterizer.recycle_caches_if_needed();
        assert!(!Arc::ptr_eq(&old_text_cache, &rasterizer.text_layout_cache));
        let mut cache = rasterizer.glyph_cache.lock().unwrap();
        let atlas = &mut cache.pictures;
        assert!(!atlas.needs_recycling());
        assert_eq!(
            atlas
                .pack((1, 'b', Rotation::default()), &second)
                .unwrap()
                .x,
            0
        );
        let next = atlas.snapshot().unwrap();
        assert_eq!(old.rgba[0], 200);
        assert_eq!(next.rgba[0], 71);
        assert_ne!(old.version, next.version);
    }

    #[test]
    fn unusable_pictures_do_not_poison_the_next_shelf() {
        let mut atlas = PersistentColorAtlas::new();
        let mut bmp = square();
        bmp.rgba.truncate(2);
        assert!(atlas.pack((1, 'a', Rotation::default()), &bmp).is_none());
        bmp.width = u32::MAX;
        assert!(atlas.pack((1, 'a', Rotation::default()), &bmp).is_none());
        let wide = ColorBitmap {
            width: COLOR_ATLAS_WIDTH,
            height: 1,
            rgba: vec![10; COLOR_ATLAS_WIDTH as usize * 4],
            ..square()
        };
        assert!(atlas.pack((1, 'a', Rotation::default()), &wide).is_none());
        assert!(atlas.snapshot().is_none());
        assert!(!atlas.needs_recycling());
        let packed = atlas
            .pack((1, 'b', Rotation::default()), &square())
            .unwrap();
        assert_eq!((packed.x, packed.y), (0, 0));
    }

    #[test]
    fn mask_snapshots_share_pixels_until_a_live_reader_needs_isolation() {
        let mut atlas = PersistentGlyphAtlas::new();
        assert!(atlas.image.fill_alpha.is_empty());
        assert!(atlas.image.outline_alpha.is_empty());
        let mut glyph = RasterizedGlyph {
            key: GlyphCacheKey::new(1, 'x', 40.0, 2.0, false),
            width: 2,
            height: 1,
            stride: 2,
            fill_alpha: vec![11, 7],
            outline_alpha: vec![32, 4],
            offset_x: 0.0,
            offset_y: 0.0,
            advance: 40.0,
            color: None,
        };
        atlas.pack(&glyph).unwrap();
        let old = atlas.snapshot().unwrap();
        assert!(old.update.is_none());
        assert!(Arc::ptr_eq(&atlas.image, &old));
        assert!(Arc::ptr_eq(&old, &atlas.snapshot().unwrap()));
        glyph.key.ch = 'y';
        let second = atlas.pack(&glyph).unwrap();
        glyph.key.ch = 'z';
        atlas.pack(&glyph).unwrap();
        let updated = atlas.snapshot().unwrap();
        assert_ne!(old.version, updated.version);
        assert_eq!(old.fill_alpha[second.x as usize], 0);
        assert_eq!(updated.fill_alpha[second.x as usize], 11);
        assert_eq!(
            updated.update,
            Some(DanmakuAtlasUpdate {
                from_version: old.version,
                x: second.x,
                y: 0,
                width: 4,
                height: 1,
            })
        );
        let fill = updated.fill_alpha.as_ptr();
        let outline = updated.outline_alpha.as_ptr();
        let version = updated.version;
        drop(updated);
        glyph.key.ch = 'w';
        atlas.pack(&glyph).unwrap();
        let reused = atlas.snapshot().unwrap();
        assert_eq!(reused.fill_alpha.as_ptr(), fill);
        assert_eq!(reused.outline_alpha.as_ptr(), outline);
        assert_eq!(reused.update.as_ref().unwrap().from_version, version);
        assert_eq!(reused.update.as_ref().unwrap().width, 2);
    }

    #[test]
    fn a_failed_writer_can_be_replaced_without_losing_an_in_flight_atlas() {
        let mut rasterizer = DanmakuTextRasterizer::default();
        let key = GlyphCacheKey::new(0, 'x', 30.0, 2.0, true);
        let face = rasterizer.resolve_font(key.ch);
        let _ = rasterizer.cached_glyph_by_key(key, face.as_ref());
        let old = rasterizer.snapshot_atlases().masks.unwrap();
        let atlas = Arc::clone(&rasterizer.glyph_cache);
        let failed = std::thread::spawn(move || {
            let _guard = atlas.lock().unwrap();
            panic!("end a background task while writing an atlas")
        });
        assert!(failed.join().is_err());
        assert!(Arc::ptr_eq(
            &old,
            &rasterizer.snapshot_atlases().masks.unwrap()
        ));
        rasterizer.recycle_caches_if_needed();
        assert!(rasterizer.snapshot_atlases().masks.is_none());
        assert!(!rasterizer.glyph_cache.is_poisoned());
        let _ = rasterizer.cached_glyph_by_key(key, face.as_ref());
        let fresh = rasterizer.snapshot_atlases().masks.unwrap();
        assert_ne!(old.version, fresh.version);
        assert_eq!(old.fill_alpha, fresh.fill_alpha);
    }

    #[test]
    #[ignore = "measure appending to shared and released glyph snapshots"]
    fn bench_danmaku_atlas_snapshots() {
        use std::{hint::black_box, time::Instant};
        let mut glyph = RasterizedGlyph {
            key: GlyphCacheKey::new(1, 'x', 40.0, 2.0, true),
            width: 80,
            height: 80,
            stride: 80,
            fill_alpha: vec![11; 80 * 80],
            outline_alpha: vec![61; 80 * 80],
            offset_x: 0.0,
            offset_y: 0.0,
            advance: 40.0,
            color: None,
        };
        let picture = ColorBitmap {
            width: 72,
            height: 72,
            rgba: vec![123; 72 * 72 * 4],
            left: 0.0,
            em_width: 1.0,
            em_height: 1.0,
            advance: 1.0,
        };
        for pinned in [true, false] {
            let mut masks = PersistentGlyphAtlas::new();
            let mut pictures = PersistentColorAtlas::new();
            let mut previous = None;
            let begin = Instant::now();
            for index in 0..640_u32 {
                glyph.key.font_id = index;
                masks.pack(&glyph).unwrap();
                if index % 8 == 0 {
                    pictures
                        .pack((index, 'x', Rotation::default()), &picture)
                        .unwrap();
                }
                if index % 16 == 15 {
                    let pair = (masks.snapshot().unwrap(), pictures.snapshot().unwrap());
                    black_box(&previous);
                    black_box(&pair);
                    previous = pinned.then_some(pair);
                }
            }
            let elapsed = begin.elapsed();
            let mask = masks.snapshot().unwrap();
            let color = pictures.snapshot().unwrap();
            let sum = |v: &[u8]| v.iter().map(|x| u64::from(*x)).sum::<u64>();
            let checksum = sum(&mask.fill_alpha) + sum(&mask.outline_alpha) + sum(&color.rgba);
            let bytes = mask.fill_alpha.len() * 2 + color.rgba.len();
            assert_eq!(
                checksum,
                640 * 80 * 80 * 72 + 32 * 255 + 80 * 72 * 72 * 4 * 123
            );
            eprintln!(
                "atlas pinned={pinned} checksum={checksum} size={bytes} us={:.1}",
                elapsed.as_secs_f64() * 1e6
            );
        }
    }

    #[test]
    fn raster_cache_rollover_preserves_existing_prepared_frames() {
        let mut rasterizer = DanmakuTextRasterizer::default();
        let key = GlyphCacheKey::new(0, '字', 30.0, 2.0, true);
        let face = rasterizer.resolve_font(key.ch);
        let _ = rasterizer.cached_glyph_by_key(key, face.as_ref());
        let old = rasterizer.clone();
        let old_atlas = old.snapshot_atlases().masks.unwrap();
        // Trigger the soft budget without allocating a large test texture.
        {
            let mut atlas = rasterizer.glyph_cache.lock().unwrap();
            let packed = atlas.entries[&key].clone();
            for font_id in 1..=GLYPH_CACHE_SOFT_LIMIT as u32 {
                atlas
                    .entries
                    .insert(GlyphCacheKey { font_id, ..key }, packed.clone());
            }
        }
        rasterizer.recycle_caches_if_needed();
        assert!(Arc::ptr_eq(
            &old_atlas,
            &old.snapshot_atlases().masks.unwrap()
        ));
        assert!(rasterizer.glyph_cache.lock().unwrap().entries.is_empty());
        let _ = rasterizer.cached_glyph_by_key(key, face.as_ref());
        let new_atlas = rasterizer.snapshot_atlases().masks.unwrap();
        assert_ne!(old_atlas.version, new_atlas.version);
        assert_eq!(old_atlas.fill_alpha, new_atlas.fill_alpha);
        assert_eq!(old_atlas.outline_alpha, new_atlas.outline_alpha);
    }
}
