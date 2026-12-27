//! Palette-indexed FFmpeg rectangles to straight-alpha subtitle planes.

use super::{FfmpegError, Result, sys};
use crate::subtitle::SubtitleBitmapPlane;
use std::slice;

/// One complete 8K canvas, shared by all rectangles in a display set.
pub(super) const MAX_PIXELS: usize = 8192 * 4608;

fn invalid(rect: &sys::AVSubtitleRect) -> FfmpegError {
    FfmpegError::InvalidSubtitleBitmap {
        width: rect.w,
        height: rect.h,
        stride: rect.linesize[0],
        colors: rect.nb_colors,
    }
}

/// FFmpeg supplies at least `nb_colors` native-endian ARGB entries and `h`
/// rows with `w` readable bytes. Neither row padding nor palette alignment is
/// required. Missing entries are transparent even with a short DVD palette.
///
/// # Safety
/// The non-null data pointers of a well-sized rectangle must point to live
/// codec storage covering the declared rows and colors for this call.
pub(super) unsafe fn expand(
    rect: &sys::AVSubtitleRect,
    remaining: usize,
) -> Result<Option<SubtitleBitmapPlane>> {
    if rect.w <= 0 || rect.h <= 0 {
        return Ok(None);
    }
    if rect.data[0].is_null()
        || rect.data[1].is_null()
        || rect.linesize[0] < rect.w
        || !(1..=sys::AVPALETTE_COUNT as i32).contains(&rect.nb_colors)
    {
        return Err(invalid(rect));
    }
    let width = rect.w as usize;
    let height = rect.h as usize;
    let stride = rect.linesize[0] as usize;
    let pixels = width
        .checked_mul(height)
        .filter(|&n| n <= remaining && n <= MAX_PIXELS)
        .ok_or_else(|| invalid(rect))?;
    if (height - 1) > (isize::MAX as usize - width) / stride {
        return Err(invalid(rect));
    }

    // Convert once per palette entry. Reading bytes also handles unaligned
    // palettes supplied by an external decoder.
    let mut palette = [[0u8; 4]; 256];
    let bytes = unsafe { slice::from_raw_parts(rect.data[1], rect.nb_colors as usize * 4) };
    for (dst, &src) in palette.iter_mut().zip(bytes.as_chunks::<4>().0) {
        let [a, r, g, b] = u32::from_ne_bytes(src).to_be_bytes();
        *dst = [r, g, b, a];
    }

    let mut rgba = Vec::<[u8; 4]>::new();
    rgba.try_reserve_exact(pixels).map_err(|_| invalid(rect))?;
    for y in 0..height {
        let row = unsafe { slice::from_raw_parts(rect.data[0].add(y * stride), width) };
        rgba.extend(row.iter().map(|&index| palette[usize::from(index)]));
    }

    Ok(Some(SubtitleBitmapPlane::new(
        rect.x,
        rect.y,
        rect.w as u32,
        rect.h as u32,
        rgba.into_flattened(),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    #[test]
    fn unaligned_short_palettes_and_padded_rows_match_straight_rgba() {
        let words = (0u32..256)
            .map(|i| i.wrapping_mul(0x9e37_79b9).wrapping_add(0x00ff_00ff))
            .collect::<Vec<_>>();
        // Force a byte-aligned address regardless of the allocator.
        let mut data = vec![0u8; words.len() * 4 + 1];
        let offset = usize::from(data.as_ptr().align_offset(4) == 0);
        let palette = &mut data[offset..][..words.len() * 4];
        for (dst, word) in palette.chunks_exact_mut(4).zip(&words) {
            dst.copy_from_slice(&word.to_ne_bytes());
        }
        for width in [1, 3, 4, 15, 16, 31, 32, 257] {
            for padding in [0, 1, 17] {
                let height = 3;
                let stride = width + padding;
                // No padding after the final visible byte.
                let indices = (0..stride * height - padding)
                    .map(|i| (i * 73) as u8)
                    .collect::<Vec<_>>();
                for colors in [1, 4, 17, 255, 256] {
                    let rect = sys::AVSubtitleRect {
                        x: -3,
                        y: 5,
                        w: width,
                        h: height,
                        nb_colors: colors,
                        linesize: [stride, 0, 0, 0],
                        data: [
                            indices.as_ptr().cast_mut(),
                            palette.as_mut_ptr(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                        ],
                        ..Default::default()
                    };
                    let pixels = (width * height) as usize;
                    let plane = unsafe { expand(&rect, pixels) }.unwrap().unwrap();
                    assert_eq!((plane.x, plane.y), (-3, 5));
                    assert_eq!(plane.rgba.len(), pixels * 4);
                    for (i, pixel) in plane.rgba.chunks_exact(4).enumerate() {
                        let src = i / width as usize * stride as usize + i % width as usize;
                        let n = indices[src] as usize;
                        let c = if n < colors as usize { words[n] } else { 0 };
                        assert_eq!(
                            pixel,
                            [(c >> 16) as u8, (c >> 8) as u8, c as u8, (c >> 24) as u8]
                        );
                    }
                    assert!(unsafe { expand(&rect, pixels - 1) }.is_err());
                }
            }
        }
    }

    #[test]
    fn impossible_display_sets_are_rejected_before_pointer_arithmetic() {
        let mut index = 0u8;
        let mut color = [1; 4];
        let mut rect = sys::AVSubtitleRect {
            w: i32::MAX,
            h: i32::MAX,
            linesize: [i32::MAX, 0, 0, 0],
            nb_colors: 1,
            data: [
                &mut index,
                color.as_mut_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
            ],
            ..Default::default()
        };
        assert!(unsafe { expand(&rect, MAX_PIXELS) }.is_err());
        rect.w = 1;
        rect.h = 1;
        rect.nb_colors = 257;
        assert!(unsafe { expand(&rect, MAX_PIXELS) }.is_err());
        rect.nb_colors = 1;
        assert!(unsafe { expand(&rect, 0) }.is_err());
        assert_eq!(unsafe { expand(&rect, 1) }.unwrap().unwrap().rgba, color);
        rect.h = 0;
        assert!(unsafe { expand(&rect, 0) }.unwrap().is_none());
    }
}
