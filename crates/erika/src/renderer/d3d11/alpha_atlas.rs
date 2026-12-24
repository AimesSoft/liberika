//! D3D11 mask ownership and cache budget. Atlas layout is shared with wgpu.
use crate::overlay::OverlayFrame;
use crate::renderer::alpha_atlas::Tile;
pub(super) use crate::renderer::alpha_atlas::{Page, layout};
use crate::subtitle::{SubtitleAlphaBitmap, SubtitleBitmapPlane};
use std::sync::Arc;

// Bounds retained CPU keys/layouts, R8 texture payload, and retained upload
// scratch. Large subtitles still render in full.
const CACHE_BUDGET: usize = 32 * 1024 * 1024;

struct BitmapKey {
    width: u32,
    height: u32,
    stride: usize,
    alpha: Box<[u8]>,
}

enum AlphaStorage {
    Owned(Box<[BitmapKey]>),
    // Alpha-only frames keep the presenter's allocation alive; mixed RGBA
    // overlays always use the owned mask snapshot instead.
    Shared(Arc<OverlayFrame>),
}

pub(super) struct AlphaSnapshot {
    storage: AlphaStorage,
}

impl AlphaSnapshot {
    pub fn new(bitmaps: &[SubtitleAlphaBitmap]) -> Arc<Self> {
        Arc::new(Self {
            storage: AlphaStorage::Owned(
                bitmaps
                    .iter()
                    .map(|bitmap| BitmapKey {
                        width: bitmap.placement.width,
                        height: bitmap.placement.height,
                        stride: bitmap.stride,
                        alpha: bitmap.alpha.clone().into_boxed_slice(),
                    })
                    .collect(),
            ),
        })
    }

    pub fn matches(&self, bitmaps: &[SubtitleAlphaBitmap]) -> bool {
        match &self.storage {
            AlphaStorage::Owned(keys) => {
                keys.len() == bitmaps.len()
                    && keys.iter().zip(bitmaps).all(|(key, bitmap)| {
                        key.width == bitmap.placement.width
                            && key.height == bitmap.placement.height
                            && key.stride == bitmap.stride
                            && key.alpha.as_ref() == bitmap.alpha.as_slice()
                    })
            }
            AlphaStorage::Shared(owner) => {
                owner.subtitle_alpha_planes.len() == bitmaps.len()
                    && owner
                        .subtitle_alpha_planes
                        .iter()
                        .zip(bitmaps)
                        .all(|(key, bitmap)| {
                            key.placement.width == bitmap.placement.width
                                && key.placement.height == bitmap.placement.height
                                && key.stride == bitmap.stride
                                && key.alpha == bitmap.alpha
                        })
            }
        }
    }

    #[cfg(test)]
    pub fn alpha(&self, index: usize) -> &[u8] {
        match &self.storage {
            AlphaStorage::Owned(keys) => &keys[index].alpha,
            AlphaStorage::Shared(owner) => &owner.subtitle_alpha_planes[index].alpha,
        }
    }

    fn shared_retained_bytes(frame: &OverlayFrame) -> Option<usize> {
        // Charge the complete owner even while the presenter also retains it,
        // including spare capacities and both Arc allocations.
        let mut bytes = (4 * std::mem::size_of::<usize>())
            .checked_add(std::mem::size_of::<Self>())?
            .checked_add(std::mem::size_of::<OverlayFrame>())?
            .checked_add(
                frame
                    .subtitle_planes
                    .capacity()
                    .checked_mul(std::mem::size_of::<SubtitleBitmapPlane>())?,
            )?
            .checked_add(
                frame
                    .subtitle_alpha_planes
                    .capacity()
                    .checked_mul(std::mem::size_of::<SubtitleAlphaBitmap>())?,
            )?;
        for bitmap in &frame.subtitle_alpha_planes {
            bytes = bytes.checked_add(bitmap.alpha.capacity())?;
        }
        Some(bytes)
    }

    fn retained_bytes(bitmaps: &[SubtitleAlphaBitmap]) -> Option<usize> {
        // Arc's strong/weak counters plus the snapshot and exact boxed slices.
        let mut bytes = (2 * std::mem::size_of::<usize>())
            .checked_add(std::mem::size_of::<Self>())?
            .checked_add(
                bitmaps
                    .len()
                    .checked_mul(std::mem::size_of::<BitmapKey>())?,
            )?;
        for bitmap in bitmaps {
            bytes = bytes.checked_add(bitmap.alpha.len())?;
        }
        Some(bytes)
    }
}

pub(super) struct ContentKey {
    limit: u32,
    pub snapshot: Arc<AlphaSnapshot>,
}

impl ContentKey {
    fn with_budget(
        bitmaps: &[SubtitleAlphaBitmap],
        limit: u32,
        pages: &[Page],
        budget: usize,
    ) -> Option<(Self, usize)> {
        Self::snapshot_with_budget(
            limit,
            pages,
            budget,
            AlphaSnapshot::retained_bytes(bitmaps)?,
            || AlphaSnapshot::new(bitmaps),
        )
    }

    /// Returns the selected key and the remaining cache budget for upload scratch.
    pub fn new_for_overlay(
        frame: &OverlayFrame,
        owner: Option<&Arc<OverlayFrame>>,
        limit: u32,
        pages: &[Page],
    ) -> Option<(Self, usize)> {
        owner
            .and_then(|owner| Self::shared_with_budget(frame, owner, limit, pages, CACHE_BUDGET))
            .or_else(|| Self::with_budget(&frame.subtitle_alpha_planes, limit, pages, CACHE_BUDGET))
    }

    fn shared_with_budget(
        frame: &OverlayFrame,
        owner: &Arc<OverlayFrame>,
        limit: u32,
        pages: &[Page],
        budget: usize,
    ) -> Option<(Self, usize)> {
        if !std::ptr::eq(frame, owner.as_ref()) || !frame.subtitle_planes.is_empty() {
            return None;
        }
        Self::snapshot_with_budget(
            limit,
            pages,
            budget,
            AlphaSnapshot::shared_retained_bytes(frame)?,
            || {
                Arc::new(AlphaSnapshot {
                    storage: AlphaStorage::Shared(owner.clone()),
                })
            },
        )
    }

    fn snapshot_with_budget(
        limit: u32,
        pages: &[Page],
        budget: usize,
        snapshot_bytes: usize,
        snapshot: impl FnOnce() -> Arc<AlphaSnapshot>,
    ) -> Option<(Self, usize)> {
        let mut bytes = std::mem::size_of::<Self>()
            .checked_add(std::mem::size_of::<Box<[Page]>>())?
            .checked_add(snapshot_bytes)?;
        // Cached pages are an exact boxed slice; tiles retain their actual Vec
        // capacity. Charge the immutable snapshot fully even while shared.
        for page in pages {
            bytes = bytes
                .checked_add(std::mem::size_of::<Page>() + 2 * std::mem::size_of::<usize>())?
                .checked_add(
                    page.tiles
                        .capacity()
                        .checked_mul(std::mem::size_of::<Tile>())?,
                )?
                .checked_add((page.width as usize).checked_mul(page.height as usize)?)?;
        }
        let remaining_bytes = budget.checked_sub(bytes)?;
        Some((
            Self {
                limit,
                snapshot: snapshot(),
            },
            remaining_bytes,
        ))
    }

    pub fn matches(&self, bitmaps: &[SubtitleAlphaBitmap], limit: u32) -> bool {
        self.limit == limit && self.snapshot.matches(bitmaps)
    }
}
