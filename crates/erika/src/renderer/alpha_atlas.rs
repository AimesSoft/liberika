//! Ordered, bounded subtitle atlas pages. A one-pixel border preserves linear
//! filtering even when a single libass bitmap must span multiple textures.
use crate::core::{PlayerError, Result};
use crate::subtitle::SubtitleAlphaBitmap;

#[derive(Debug)]
pub(super) struct Tile {
    pub bitmap: usize,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub atlas_x: u32,
}

#[derive(Debug, Default)]
pub(super) struct Page {
    pub width: u32,
    pub height: u32,
    pub tiles: Vec<Tile>,
}

fn invalid() -> PlayerError {
    PlayerError::Renderer("invalid subtitle alpha bitmap dimensions/stride/length".into())
}

pub(super) fn layout(bitmaps: &[SubtitleAlphaBitmap], limit: u32) -> Result<Vec<Page>> {
    let tile_limit = limit
        .checked_sub(2)
        .filter(|n| *n > 0)
        .ok_or_else(invalid)?;
    let mut pages = Vec::new();
    let mut page = Page::default();
    for (bitmap, image) in bitmaps.iter().enumerate() {
        let (width, height) = (image.placement.width, image.placement.height);
        if width == 0 || height == 0 {
            continue;
        }
        let required = image
            .stride
            .checked_mul((height - 1) as usize)
            .and_then(|n| n.checked_add(width as usize))
            .ok_or_else(invalid)?;
        if image.stride < width as usize || image.alpha.len() < required {
            return Err(invalid());
        }
        let mut y = 0;
        while y < height {
            let h = (height - y).min(tile_limit);
            let mut x = 0;
            while x < width {
                let w = (width - x).min(tile_limit);
                let padded = w + 2; // bounded by limit
                if page.width > limit - padded {
                    pages.push(std::mem::take(&mut page));
                }
                page.tiles.push(Tile {
                    bitmap,
                    x,
                    y,
                    width: w,
                    height: h,
                    atlas_x: page.width + 1,
                });
                page.width += padded;
                page.height = page.height.max(h + 2);
                x += w;
            }
            y += h;
        }
    }
    if !page.tiles.is_empty() {
        pages.push(page);
    }
    Ok(pages)
}

impl Page {
    pub fn pixel_len(&self) -> Result<usize> {
        (self.width as usize)
            .checked_mul(self.height as usize)
            .ok_or_else(invalid)
    }

    pub fn write_pixels(
        &self,
        bitmaps: &[SubtitleAlphaBitmap],
        pixels: &mut Vec<u8>,
    ) -> Result<()> {
        let len = self.pixel_len()?;
        // Reset every byte, including unused rows below shorter tiles, before
        // filling this page. The buffer may contain pixels from an earlier page.
        pixels.clear();
        pixels.resize(len, 0);
        for tile in &self.tiles {
            let image = &bitmaps[tile.bitmap];
            for row in 0..tile.height + 2 {
                let src_y = tile
                    .y
                    .saturating_add(row)
                    .saturating_sub(1)
                    .min(image.placement.height - 1);
                let dst = row as usize * self.width as usize + (tile.atlas_x - 1) as usize;
                let src_row = src_y as usize * image.stride;
                let src = src_row + tile.x as usize;
                let width = tile.width as usize;
                pixels[dst + 1..dst + 1 + width].copy_from_slice(&image.alpha[src..src + width]);
                pixels[dst] = image.alpha[src_row + tile.x.saturating_sub(1) as usize];
                let right = (tile.x + tile.width).min(image.placement.width - 1);
                pixels[dst + width + 1] = image.alpha[src_row + right as usize];
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subtitle::SubtitleBitmapPlacement;

    fn image(width: u32, height: u32, stride: usize) -> SubtitleAlphaBitmap {
        SubtitleAlphaBitmap::new(
            SubtitleBitmapPlacement::new(0, 0, width, height),
            stride,
            0xff00_0000,
            (0..stride * height as usize).map(|n| n as u8).collect(),
        )
    }

    #[test]
    fn tiles_oversized_masks_in_both_directions_and_preserves_painter_order() {
        let masks = [image(0, 0, 0), image(9, 6, 11), image(1, 1, 1)];
        let pages = layout(&masks, 6).unwrap();
        let mut pixels = Vec::new();
        let mut seen = [0; 54];
        let mut order = Vec::new();
        for page in pages {
            assert!(page.width <= 6 && page.height <= 6);
            page.write_pixels(&masks, &mut pixels).unwrap();
            for tile in &page.tiles {
                order.push(tile.bitmap);
                let mask = &masks[tile.bitmap];
                // Neighbors at internal seams, replicated edge texels at the
                // outside. Check every gutter including the four corners.
                for row in 0..tile.height + 2 {
                    for col in 0..tile.width + 2 {
                        let x = (tile.x + col)
                            .saturating_sub(1)
                            .min(mask.placement.width - 1);
                        let y = (tile.y + row)
                            .saturating_sub(1)
                            .min(mask.placement.height - 1);
                        let index = (row * page.width + tile.atlas_x - 1 + col) as usize;
                        assert_eq!(
                            pixels[index],
                            mask.alpha[y as usize * mask.stride + x as usize]
                        );
                        if tile.bitmap == 1
                            && (1..=tile.height).contains(&row)
                            && (1..=tile.width).contains(&col)
                        {
                            seen[(y * 9 + x) as usize] += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(seen, [1; 54]);
        assert_eq!(order, [1, 1, 1, 1, 1, 1, 2]);
    }

    #[test]
    fn validates_stride_and_last_visible_row_before_packing() {
        let mut mask = image(3, 2, 6);
        mask.alpha.truncate(9);
        assert!(layout(&[mask.clone()], 5).is_ok());
        mask.alpha.pop();
        assert!(layout(&[mask.clone()], 5).is_err());
        mask.stride = usize::MAX;
        assert!(layout(&[mask.clone()], 5).is_err());
        mask.stride = 2;
        assert!(layout(&[mask], 5).is_err());
        assert!(layout(&[], 2).is_err());
        assert!(layout(&[], 3).unwrap().is_empty());
    }
}
