//! Last-draw RGBA textures for Metal and D3D11. An immutable snapshot is
//! necessary even for the same allocation: HUD and subtitle clients can
//! mutate their buffers between calls. Canvas and position affect only draws.
use crate::core::{PlayerError, Result};
use crate::subtitle::SubtitleBitmapPlane;
use smallvec::SmallVec;

const MAX_BYTES: u64 = 32 * 1024 * 1024;
const MAX_PLANES: usize = 64;
const RETRY_AFTER: u8 = 6;

enum Slot<T> {
    Cached(Entry<T>),
    Bypass(u8),
}

struct Entry<T> {
    width: u32,
    height: u32,
    pixels: Box<[u8]>,
    texture: T,
    texture_bytes: u64,
    reused: bool,
}

pub(super) struct BitmapCache<T> {
    entries: SmallVec<[Slot<T>; 2]>,
}

impl<T> Default for BitmapCache<T> {
    fn default() -> Self {
        Self {
            entries: SmallVec::new(),
        }
    }
}

type Draws<'a, T> = SmallVec<[(&'a SubtitleBitmapPlane, T); 2]>;

impl<T: Clone> BitmapCache<T> {
    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    fn snapshots(&self) -> impl Iterator<Item = &Entry<T>> {
        self.entries.iter().filter_map(|slot| match slot {
            Slot::Cached(entry) => Some(entry),
            Slot::Bypass(_) => None,
        })
    }

    pub(super) fn texture_bytes(&self) -> u64 {
        self.snapshots().map(|e| e.texture_bytes).sum()
    }

    pub(super) fn tracked_bytes(&self) -> u64 {
        self.snapshots()
            .map(|e| e.texture_bytes + e.pixels.len() as u64)
            .sum()
    }

    #[cfg(any(test, target_os = "windows"))]
    pub(super) fn prepare<'a>(
        &mut self,
        planes: &'a [SubtitleBitmapPlane],
        upload: impl FnMut(&SubtitleBitmapPlane) -> Result<(T, u64)>,
    ) -> Result<Draws<'a, T>> {
        self.prepare_with_update(planes, |_, _| false, upload)
    }

    /// Only update storage whose last GPU use has completed. Backends that
    /// cannot establish this cheaply just decline and get a new texture.
    pub(super) fn prepare_with_update<'a>(
        &mut self,
        planes: &'a [SubtitleBitmapPlane],
        mut update: impl FnMut(&T, &SubtitleBitmapPlane) -> bool,
        mut upload: impl FnMut(&SubtitleBitmapPlane) -> Result<(T, u64)>,
    ) -> Result<Draws<'a, T>> {
        let mut previous = std::mem::take(&mut self.entries).into_iter();
        let mut remaining = MAX_BYTES;
        let mut draws = SmallVec::new();
        for plane in planes.iter().filter(|p| p.width != 0 && p.height != 0) {
            if plane.rgba_byte_len() != Some(plane.rgba.len()) {
                return Err(PlayerError::Renderer(format!(
                    "invalid {}x{} RGBA subtitle plane with {} bytes",
                    plane.width,
                    plane.height,
                    plane.rgba.len()
                )));
            }
            let slot = previous.next();
            let mut delay = 0;
            let mut hit = None;
            match slot {
                Some(Slot::Cached(mut entry))
                    if (entry.width, entry.height) == (plane.width, plane.height) =>
                {
                    if entry.pixels.as_ref() == plane.rgba.as_slice() {
                        entry.reused = true;
                        hit = Some(entry);
                    } else if update(&entry.texture, plane) {
                        entry.pixels.copy_from_slice(&plane.rgba);
                        entry.reused = false;
                        hit = Some(entry);
                    } else if !entry.reused {
                        // Consecutive replacements pay twice for each upload
                        // (GPU and snapshot). Probe again after a few frames.
                        // A stable plane beside an animated one stays cached.
                        delay = RETRY_AFTER;
                    }
                }
                Some(Slot::Bypass(n)) => delay = n.saturating_sub(1),
                _ => {}
            }
            let (texture, texture_bytes) = match &hit {
                Some(entry) => (entry.texture.clone(), entry.texture_bytes),
                None => upload(plane)?,
            };
            if draws.len() < MAX_PLANES {
                let bytes = (plane.rgba.len() as u64).saturating_add(texture_bytes);
                if bytes <= remaining && delay == 0 {
                    remaining -= bytes;
                    self.entries.push(Slot::Cached(hit.unwrap_or_else(|| Entry {
                        width: plane.width,
                        height: plane.height,
                        pixels: plane.rgba.as_slice().into(),
                        texture: texture.clone(),
                        texture_bytes,
                        reused: false,
                    })));
                } else {
                    self.entries.push(Slot::Bypass(delay));
                }
            }
            draws.push((plane, texture));
        }
        Ok(draws)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_pixels_independently_of_geometry_and_releases_on_clear() {
        let mut cache = BitmapCache::default();
        let mut planes = [
            SubtitleBitmapPlane::new(2, 3, 2, 1, vec![255; 8]),
            SubtitleBitmapPlane::new(5, 6, 1, 1, vec![64; 4]),
        ];
        let mut id = 0;
        let mut upload = |plane: &SubtitleBitmapPlane| {
            id += 1;
            Ok((id, plane.rgba.len() as u64 + 32))
        };
        let ids = |draws: Draws<'_, i32>| draws.iter().map(|(_, t)| *t).collect::<Vec<_>>();
        assert_eq!(ids(cache.prepare(&planes, &mut upload).unwrap()), [1, 2]);
        planes[0].x -= 10;
        planes[0].canvas_height = 1080;
        assert_eq!(ids(cache.prepare(&planes, &mut upload).unwrap()), [1, 2]);
        assert_eq!(cache.texture_bytes(), 76);
        assert_eq!(cache.tracked_bytes(), 88);
        planes[1].rgba[3] ^= 1;
        assert_eq!(ids(cache.prepare(&planes, &mut upload).unwrap()), [1, 3]);
        planes[0].width = 1;
        planes[0].height = 2;
        assert_eq!(ids(cache.prepare(&planes, &mut upload).unwrap()), [4, 3]);
        cache.clear();
        assert_eq!(cache.tracked_bytes(), 0);
        assert_eq!(ids(cache.prepare(&planes, &mut upload).unwrap()), [5, 6]);
        cache.prepare(&[], &mut upload).unwrap();
        assert_eq!(cache.texture_bytes(), 0);
    }

    #[test]
    fn animation_bypasses_snapshots_per_plane_and_recovers_once_stable() {
        let mut cache = BitmapCache::default();
        let mut planes = vec![SubtitleBitmapPlane::new(0, 0, 1, 1, vec![1; 4]); 2];
        let mut id = 0;
        let mut upload = |_: &SubtitleBitmapPlane| {
            id += 1;
            Ok((id, 4))
        };
        cache.prepare(&planes, &mut upload).unwrap();
        for value in 2..(RETRY_AFTER + 2) {
            planes[1].rgba[0] = value;
            let draws = cache.prepare(&planes, &mut upload).unwrap();
            assert_eq!(draws[0].1, 1);
            assert_eq!(draws[1].1, i32::from(value) + 1);
            assert_eq!(cache.texture_bytes(), 4);
        }
        let probe = cache.prepare(&planes, &mut upload).unwrap()[1].1;
        assert_eq!(cache.texture_bytes(), 8);
        let reused = cache.prepare(&planes, |_| unreachable!()).unwrap();
        assert_eq!(reused[1].1, probe);
    }

    #[test]
    fn bounds_snapshots_without_dropping_planes_or_reusing_failed_uploads() {
        let mut cache = BitmapCache::default();
        let mut planes = vec![SubtitleBitmapPlane::new(0, 0, 1, 1, vec![0; 4]); MAX_PLANES + 2];
        let draws = cache.prepare(&planes, |_| Ok(((), MAX_BYTES / 2))).unwrap();
        assert_eq!(draws.len(), planes.len());
        drop(draws);
        assert_eq!(cache.tracked_bytes(), MAX_BYTES / 2 + 4);
        let draws = cache.prepare(&planes, |_| Ok(((), 4))).unwrap();
        assert_eq!(draws.len(), planes.len());
        drop(draws);
        assert_eq!(cache.entries.len(), MAX_PLANES);
        planes[0].rgba[0] = 1;
        assert!(
            cache
                .prepare(&planes, |_| Err(PlayerError::Renderer("failed".into())))
                .is_err()
        );
        assert_eq!(cache.texture_bytes(), 0);
        planes[0].width = u32::MAX;
        planes[0].height = u32::MAX;
        assert!(cache.prepare(&planes, |_| unreachable!()).is_err());
    }
}
