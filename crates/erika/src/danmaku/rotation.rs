//! A mode 7 angle is constant throughout the comment's lifetime. Transform
//! outline curves and pen positions before packing the atlas. Every renderer
//! then consumes ordinary axis-aligned mask and picture quads, even on seek.

use super::{ColorBitmap, atlas};
use ab_glyph::{
    Font, FontArc, Glyph, Outline, OutlineCurve, OutlinedGlyph, Point, PxScaleFactor, Rect,
    ScaleFont, point,
};
use std::sync::Arc;

/// Hundredths of a degree, normalized so full turns share the ordinary
/// glyphs. Fits alongside an 8-bit outline radius and raster scale.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Rotation(u16);

impl Rotation {
    pub(super) fn new(radians: f32) -> Self {
        let degrees = f64::from(radians).to_degrees().rem_euclid(360.0);
        Self((degrees * 100.0).round() as u16 % 36_000)
    }

    pub(super) fn axes(self) -> Axes {
        // Exact right angles avoid halos and an extra row from ceil().
        let (sin, cos) = match self.0 {
            0 => (0.0, 1.0),
            9000 => (1.0, 0.0),
            18000 => (0.0, -1.0),
            27000 => (-1.0, 0.0),
            angle => (angle as f32 / 100.0).to_radians().sin_cos(),
        };
        Axes { sin, cos }
    }

    pub(super) fn outline(self, font: &FontArc, glyph: Glyph) -> Option<OutlinedGlyph> {
        if self.0 == 0 {
            return font.outline_glyph(glyph);
        }
        let outline = font.outline(glyph.id)?;
        let scale = font.as_scaled(glyph.scale).scale_factor();
        Some(OutlinedGlyph::new(
            glyph,
            self.axes().transform(outline),
            scale,
        ))
    }

    pub(super) fn placeholder(
        self,
        glyph: Glyph,
        width: f32,
        ascent: f32,
        height: f32,
        scale: f32,
    ) -> OutlinedGlyph {
        let a = point(0.0, ascent);
        let b = point(width, ascent);
        let c = point(width, ascent - height);
        let d = point(0.0, ascent - height);
        let outline = Outline {
            bounds: Rect { min: a, max: c },
            curves: vec![
                OutlineCurve::Line(a, b),
                OutlineCurve::Line(b, c),
                OutlineCurve::Line(c, d),
                OutlineCurve::Line(d, a),
            ],
        };
        OutlinedGlyph::new(
            glyph,
            self.axes().transform(outline),
            PxScaleFactor {
                horizontal: scale,
                vertical: scale,
            },
        )
    }

    /// Return the rotated premultiplied picture and its top relative to the
    /// line's center. The picture, outline mask and shadow share this origin.
    pub(super) fn picture(self, bitmap: Arc<ColorBitmap>) -> Option<(Arc<ColorBitmap>, f32)> {
        if !atlas::valid_picture(&bitmap)
            || ![bitmap.em_width, bitmap.em_height]
                .into_iter()
                .all(|v| v.is_finite() && v > 0.0)
            || !bitmap.left.is_finite()
        {
            return None;
        }
        if self.0 == 0 {
            let top = -bitmap.em_height * 0.5;
            return Some((bitmap, top));
        }
        let axes = self.axes();
        let [cx, cy] = axes.apply(bitmap.left + bitmap.em_width * 0.5, 0.0);
        let [em_width, em_height] = axes.size(bitmap.em_width, bitmap.em_height);
        let [w, h] = axes.size(bitmap.width as f32, bitmap.height as f32);
        let width = w.ceil() as u32;
        let height = h.ceil() as u32;
        if !atlas::picture_fits(width, height) {
            return None;
        }
        let mut rgba = vec![0u8; (width * height * 4) as usize];
        let sx = bitmap.width as f32 / bitmap.em_width;
        let sy = bitmap.height as f32 / bitmap.em_height;
        let inverse = Axes {
            sin: -axes.sin,
            ..axes
        };
        for (i, dst) in rgba.chunks_exact_mut(4).enumerate() {
            let dx = i as u32 % width;
            let dy = i as u32 / width;
            let x = (dx as f32 + 0.5) - width as f32 * 0.5;
            let y = (dy as f32 + 0.5) - height as f32 * 0.5;
            let [u, v] = inverse.apply(x * em_width / width as f32, y * em_height / height as f32);
            bilinear(
                &bitmap,
                u * sx + (bitmap.width - 1) as f32 * 0.5,
                v * sy + (bitmap.height - 1) as f32 * 0.5,
                dst,
            );
        }
        let rotated = ColorBitmap {
            width,
            height,
            rgba,
            em_width,
            em_height,
            left: cx - em_width * 0.5,
            advance: bitmap.advance,
        };
        Some((Arc::new(rotated), cy - em_height * 0.5))
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Axes {
    sin: f32,
    cos: f32,
}

impl Axes {
    /// Clockwise in display space (+Y down), about the comment's origin.
    pub(super) fn apply(self, x: f32, y: f32) -> [f32; 2] {
        [x * self.cos - y * self.sin, x * self.sin + y * self.cos]
    }

    fn size(self, width: f32, height: f32) -> [f32; 2] {
        [
            width * self.cos.abs() + height * self.sin.abs(),
            width * self.sin.abs() + height * self.cos.abs(),
        ]
    }

    pub(super) fn bounds(self, width: f32, height: f32) -> [f32; 4] {
        let [cx, cy] = self.apply(width * 0.5, height * 0.5);
        let [w, h] = self.size(width, height);
        [cx - w * 0.5, cy - h * 0.5, w, h]
    }

    fn transform(self, mut outline: Outline) -> Outline {
        // Raw font outlines use +Y up. Include all control points in the
        // conservative bounding box so rotated Béziers cannot be cropped.
        let mut min = point(f32::INFINITY, f32::NEG_INFINITY);
        let mut max = point(f32::NEG_INFINITY, f32::INFINITY);
        let mut transform = |p: &mut Point| {
            let [x, y] = self.apply(p.x, -p.y);
            *p = point(x, -y);
            min.x = min.x.min(p.x);
            min.y = min.y.max(p.y);
            max.x = max.x.max(p.x);
            max.y = max.y.min(p.y);
        };
        for curve in &mut outline.curves {
            match curve {
                OutlineCurve::Line(a, b) => {
                    transform(a);
                    transform(b);
                }
                OutlineCurve::Quad(a, b, c) => {
                    transform(a);
                    transform(b);
                    transform(c);
                }
                OutlineCurve::Cubic(a, b, c, d) => {
                    transform(a);
                    transform(b);
                    transform(c);
                    transform(d);
                }
            }
        }
        outline.bounds = Rect { min, max };
        outline
    }
}

fn bilinear(src: &ColorBitmap, x: f32, y: f32, dst: &mut [u8]) {
    let left = x.floor() as i32;
    let top = y.floor() as i32;
    let fx = x - left as f32;
    let fy = y - top as f32;
    let mut pixel = [0.0; 4];
    for (i, wx) in [(left, 1.0 - fx), (left.saturating_add(1), fx)] {
        if i < 0 || i >= src.width as i32 {
            continue;
        }
        for (j, wy) in [(top, 1.0 - fy), (top.saturating_add(1), fy)] {
            if j < 0 || j >= src.height as i32 {
                continue;
            }
            let at = ((j as u32 * src.width + i as u32) * 4) as usize;
            for (k, v) in pixel.iter_mut().enumerate() {
                *v += src.rgba[at + k] as f32 * (wx * wy);
            }
        }
    }
    for (dst, value) in dst.iter_mut().zip(pixel) {
        *dst = value.round() as u8;
    }
}

#[cfg(test)]
mod tests;
