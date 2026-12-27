//! A single bounded cache per renderer. Pixel identity and draw parameters
//! are independent: moving or recoloring a libass mask only updates vertices.
//! Neither timestamps nor the decoder's changed flag establish identity.
use super::{
    OutputDescription, OverlayDraw, OverlayFrame, OverlayUniforms, PlayerError, Result,
    WgpuRenderer,
};
use crate::renderer::alpha_atlas::{self, Page};
use crate::subtitle::{SubtitleAlphaBitmap, SubtitleBitmapPlane};
use std::mem::size_of;
use std::sync::Arc;

const CACHE_BUDGET: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(super) struct Input<'a> {
    pub frame: &'a OverlayFrame,
    pub owner: Option<&'a Arc<OverlayFrame>>,
}

impl<'a> Input<'a> {
    pub fn borrowed(frame: &'a OverlayFrame) -> Self {
        Self { frame, owner: None }
    }
}

#[derive(Default)]
pub(super) struct Subtitles {
    cache: Option<Cached>,
    pub uploads: u64,
    pub reuses: u64,
}

struct Cached {
    pixels: Arc<OverlayFrame>,
    pages: Box<[Page]>,
    draws: Arc<[OverlayDraw]>,
    vertices: Box<[OverlayUniforms]>,
    texture_bytes: u64,
    tracked_bytes: u64,
}

impl Subtitles {
    pub(super) fn clear(&mut self) {
        self.cache = None;
    }

    pub(super) fn texture_bytes(&self) -> u64 {
        self.cache.as_ref().map_or(0, |c| c.texture_bytes)
    }

    pub(super) fn tracked_bytes(&self) -> u64 {
        self.cache.as_ref().map_or(0, |c| c.tracked_bytes)
    }
}

fn same_pixels(a: &OverlayFrame, b: &OverlayFrame) -> bool {
    std::ptr::eq(a, b)
        || (a.subtitle_planes.len() == b.subtitle_planes.len()
            && a.subtitle_alpha_planes.len() == b.subtitle_alpha_planes.len()
            && a.subtitle_planes
                .iter()
                .zip(&b.subtitle_planes)
                .all(|(a, b)| a.width == b.width && a.height == b.height && a.rgba == b.rgba)
            && a.subtitle_alpha_planes
                .iter()
                .zip(&b.subtitle_alpha_planes)
                .all(|(a, b)| {
                    a.placement.width == b.placement.width
                        && a.placement.height == b.placement.height
                        && a.stride == b.stride
                        && a.alpha == b.alpha
                }))
}

fn rgba_planes(frame: &OverlayFrame) -> impl Iterator<Item = &SubtitleBitmapPlane> {
    frame
        .subtitle_planes
        .iter()
        .filter(|p| p.width != 0 && p.height != 0)
}

fn rgba_vertex(
    frame: &OverlayFrame,
    plane: &SubtitleBitmapPlane,
    output: OutputDescription,
) -> OverlayUniforms {
    let (w, h) = (frame.viewport.width, frame.viewport.height);
    let (x, y, width, height) = plane.scaled_rect(w, h);
    OverlayUniforms::rgba_plane(x, y, width, height, w, h).for_output(output)
}

fn mask_vertices<'a>(
    frame: &'a OverlayFrame,
    page: &'a Page,
    output: OutputDescription,
) -> impl Iterator<Item = OverlayUniforms> + 'a {
    page.tiles.iter().map(move |tile| {
        let bitmap = &frame.subtitle_alpha_planes[tile.bitmap];
        let mut vertex = OverlayUniforms::alpha_atlas(
            bitmap.color_rgba,
            bitmap.placement.x,
            bitmap.placement.y,
            tile.width,
            tile.height,
            tile.atlas_x,
            page.width,
            page.height,
            frame.viewport.width,
            frame.viewport.height,
        )
        .for_output(output);
        vertex.rect[0] += tile.x as f32;
        vertex.rect[1] += tile.y as f32;
        vertex.tex_rect[1] = 1.0 / page.height as f32;
        vertex
    })
}

impl Cached {
    fn refresh(&mut self, queue: &wgpu::Queue, frame: &OverlayFrame, output: OutputDescription) {
        let mut first = 0;
        let mut index = 0;
        // Only dirty batches need a GPU write. Comparing uniforms also catches
        // viewport and output encoding changes on a repeated video frame.
        for plane in rgba_planes(frame) {
            let vertex = rgba_vertex(frame, plane, output);
            if self.vertices[first] != vertex {
                self.vertices[first] = vertex;
                Arc::make_mut(&mut self.draws)[index]
                    .update(queue, &self.vertices[first..first + 1]);
            }
            index += 1;
            first += 1;
        }
        for page in &self.pages {
            let end = first + page.tiles.len();
            let vertices = &mut self.vertices[first..end];
            let mut dirty = false;
            for (old, new) in vertices.iter_mut().zip(mask_vertices(frame, page, output)) {
                if *old != new {
                    *old = new;
                    dirty = true;
                }
            }
            if dirty {
                Arc::make_mut(&mut self.draws)[index].update(queue, vertices);
            }
            index += 1;
            first = end;
        }
    }
}

// Charge the complete CPU owner (even when shared), layout, CPU and GPU
// instances, and raw texture payload. An oversize batch still renders once.
fn retained_bytes(
    frame: &OverlayFrame,
    pages: &[Page],
    textures: usize,
    draws: usize,
    vertices: usize,
) -> Option<usize> {
    let mut bytes = size_of::<Cached>()
        .checked_add(size_of::<OverlayFrame>())?
        .checked_add(4 * size_of::<usize>())?
        .checked_add(textures)?
        .checked_add(draws.checked_mul(size_of::<OverlayDraw>())?)?
        .checked_add(vertices.checked_mul(2 * size_of::<OverlayUniforms>())?)?
        .checked_add(
            frame
                .subtitle_planes
                .capacity()
                .checked_mul(size_of::<SubtitleBitmapPlane>())?,
        )?
        .checked_add(
            frame
                .subtitle_alpha_planes
                .capacity()
                .checked_mul(size_of::<SubtitleAlphaBitmap>())?,
        )?;
    for page in pages {
        bytes = bytes.checked_add(size_of::<Page>())?.checked_add(
            page.tiles
                .capacity()
                .checked_mul(size_of::<alpha_atlas::Tile>())?,
        )?;
    }
    for p in &frame.subtitle_planes {
        bytes = bytes.checked_add(p.rgba.capacity())?;
    }
    for p in &frame.subtitle_alpha_planes {
        bytes = bytes.checked_add(p.alpha.capacity())?;
    }
    (bytes <= CACHE_BUDGET).then_some(bytes)
}

impl WgpuRenderer {
    pub(super) fn prepare_overlay_draws(
        &mut self,
        input: Option<Input<'_>>,
        output: OutputDescription,
    ) -> Result<Option<Arc<[OverlayDraw]>>> {
        let Some(input) = input.filter(|input| !input.frame.is_empty()) else {
            self.subtitles.clear();
            return Ok(None);
        };
        let frame = input.frame;
        if let Some(cache) = &mut self.subtitles.cache
            && same_pixels(&cache.pixels, frame)
        {
            cache.refresh(&self.queue, frame, output);
            self.subtitles.reuses += cache.pages.len() as u64;
            return Ok(Some(cache.draws.clone()));
        }
        self.subtitles.clear();
        let pipeline = self
            .overlay_pipeline
            .as_ref()
            .ok_or_else(|| PlayerError::Renderer("overlay pipeline not initialized".into()))?;
        let limit = self.device.limits().max_texture_dimension_2d;
        let pages = alpha_atlas::layout(&frame.subtitle_alpha_planes, limit)?;
        let mut vertices = Vec::new();
        let mut draws = Vec::new();
        let mut texture_bytes = 0usize;
        for plane in rgba_planes(frame) {
            if plane.rgba_byte_len() != Some(plane.rgba.len())
                || plane.width > limit
                || plane.height > limit
            {
                return Err(PlayerError::Renderer(format!(
                    "invalid overlay subtitle plane: {} bytes for {}x{} RGBA, device limit {limit}",
                    plane.rgba.len(),
                    plane.width,
                    plane.height
                )));
            }
            let texture = self.create_plane_texture(
                "erika-wgpu-overlay-plane",
                plane.width,
                plane.height,
                wgpu::TextureFormat::Rgba8Unorm,
                &plane.rgba,
                plane.width * 4,
            );
            let vertex = rgba_vertex(frame, plane, output);
            vertices.push(vertex);
            draws.push(OverlayDraw::new(
                &self.device,
                pipeline,
                &texture,
                &[vertex],
            )?);
            texture_bytes = texture_bytes.saturating_add(plane.rgba.len());
        }
        let mut pixels = Vec::new();
        for page in &pages {
            page.write_pixels(&frame.subtitle_alpha_planes, &mut pixels)?;
            let texture = self.create_plane_texture(
                "erika-wgpu-overlay-atlas",
                page.width,
                page.height,
                wgpu::TextureFormat::R8Unorm,
                &pixels,
                page.width,
            );
            let first = vertices.len();
            vertices.extend(mask_vertices(frame, page, output));
            draws.push(OverlayDraw::new(
                &self.device,
                pipeline,
                &texture,
                &vertices[first..],
            )?);
            texture_bytes = texture_bytes.saturating_add(pixels.len());
        }
        if draws.is_empty() {
            return Ok(None);
        }
        self.subtitles.uploads += pages.len() as u64;
        let draws: Arc<[_]> = draws.into();
        if let Some(bytes) =
            retained_bytes(frame, &pages, texture_bytes, draws.len(), vertices.len())
        {
            let pixels = input
                .owner
                .filter(|owner| std::ptr::eq(owner.as_ref(), frame))
                .cloned()
                .unwrap_or_else(|| Arc::new(frame.clone()));
            self.subtitles.cache = Some(Cached {
                pixels,
                pages: pages.into_boxed_slice(),
                draws: draws.clone(),
                vertices: vertices.into_boxed_slice(),
                texture_bytes: texture_bytes as u64,
                tracked_bytes: bytes as u64,
            });
        }
        Ok(Some(draws))
    }
}

#[cfg(test)]
mod tests;
