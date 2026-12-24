//! Offscreen drawing and synchronous readback. A Flutter surface reuses a
//! single target and mapped buffer. Independent captures never consume or
//! overwrite a Flutter frame that the host has not yet taken.
use super::*;
use crate::core::RendererFrameCapture;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Layout {
    width: u32,
    height: u32,
    pitch: u32,
    buffer_size: u64,
}

impl Layout {
    fn checked(width: u32, height: u32, limits: &wgpu::Limits) -> Result<Self> {
        let invalid =
            || PlayerError::Renderer(format!("invalid RGBA readback size {width}x{height}"));
        let max = limits.max_texture_dimension_2d;
        if width == 0 || height == 0 || width > max || height > max {
            return Err(invalid());
        }
        let pitch = width
            .checked_mul(4)
            .and_then(|n| n.checked_next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT))
            .ok_or_else(invalid)?;
        let buffer_size = u64::from(pitch) * u64::from(height);
        if buffer_size > limits.max_buffer_size || buffer_size > isize::MAX as u64 {
            return Err(invalid());
        }
        Ok(Self {
            width,
            height,
            pitch,
            buffer_size,
        })
    }
}

pub(super) struct Target {
    layout: Layout,
    view: wgpu::TextureView,
    buffer: wgpu::Buffer,
    // A successful submission is mapped before the render tick returns.
    // The next consumer or a superseding render releases the mapping.
    pending: bool,
}

impl Target {
    fn new(device: &wgpu::Device, width: u32, height: u32, previous: Option<Self>) -> Result<Self> {
        let layout = Layout::checked(width, height, &device.limits())?;
        if let Some(mut target) = previous
            && target.layout == layout
        {
            target.discard();
            return Ok(target);
        }
        try_device_operation(device, || {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("erika-wgpu-offscreen"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: OFFSCREEN_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            Self::from_texture(device, layout, &texture)
        })
        .map_err(|error| PlayerError::Renderer(format!("wgpu readback allocation failed: {error}")))
    }

    fn from_texture(device: &wgpu::Device, layout: Layout, texture: &wgpu::Texture) -> Self {
        debug_assert_eq!(texture.format().block_copy_size(None), Some(4));
        let view = texture.create_view(&Default::default());
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("erika-wgpu-readback"),
            size: layout.buffer_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Self {
            layout,
            view,
            buffer,
            pending: false,
        }
    }

    pub(super) fn tracked_bytes(&self) -> u64 {
        resources::texture_bytes(self.view.texture()) + self.layout.buffer_size
    }

    fn submit(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        mut encoder: wgpu::CommandEncoder,
    ) -> Result<()> {
        let texture = self.view.texture();
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &self.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.layout.pitch),
                    rows_per_image: Some(self.layout.height),
                },
            },
            texture.size(),
        );
        queue.submit([encoder.finish()]);

        let (sender, receiver) = std::sync::mpsc::channel();
        self.buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = sender.send(result);
            });
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|error| PlayerError::Renderer(format!("wgpu device poll failed: {error}")))?;
        receiver
            .recv()
            .map_err(|_| PlayerError::Renderer("wgpu readback channel dropped".into()))?
            .map_err(|error| PlayerError::Renderer(format!("wgpu buffer map failed: {error}")))?;
        self.pending = true;
        Ok(())
    }

    fn discard(&mut self) {
        if self.pending {
            self.buffer.unmap();
            self.pending = false;
        }
    }

    fn consume<T>(&mut self, copy: impl FnOnce(Layout, &[u8]) -> T) -> Option<T> {
        if !self.pending {
            return None;
        }
        let result = copy(self.layout, &self.buffer.slice(..).get_mapped_range());
        self.discard();
        Some(result)
    }

    pub(super) fn copy_to(
        &mut self,
        dst: &mut [std::mem::MaybeUninit<u8>],
    ) -> Result<Option<(u32, u32)>> {
        self.consume(|layout, pixels| {
            crate::core::copy_flutter_pixels(
                layout.width,
                layout.height,
                layout.pitch as usize,
                pixels,
                dst,
            )
        })
        .transpose()
    }

    pub(super) fn take(&mut self) -> Option<RendererFrameCapture> {
        self.consume(|layout, pixels| {
            let Layout {
                width,
                height,
                pitch,
                ..
            } = layout;
            let visible = width as usize * 4;
            let rgba = if visible == pitch as usize {
                pixels.to_vec()
            } else {
                let mut rgba = Vec::with_capacity(visible * height as usize);
                for row in pixels.chunks_exact(pitch as usize) {
                    rgba.extend_from_slice(&row[..visible]);
                }
                rgba
            };
            RendererFrameCapture {
                width,
                height,
                rgba,
            }
        })
    }

    fn into_readback(mut self) -> Result<WgpuOffscreenReadback> {
        let RendererFrameCapture {
            width,
            height,
            rgba,
        } = self
            .take()
            .ok_or_else(|| PlayerError::Renderer("missing offscreen readback".into()))?;
        Ok(WgpuOffscreenReadback {
            width,
            height,
            rgba,
        })
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        self.discard();
    }
}

impl WgpuRenderer {
    /// Read the packed RGB10A2 target used by the HDR output tests.
    #[cfg(test)]
    pub(super) fn read_packed_output(&self, texture: &wgpu::Texture) -> Result<Vec<u8>> {
        let layout = Layout::checked(texture.width(), texture.height(), &self.device.limits())?;
        let mut target = Target::from_texture(&self.device, layout, texture);
        let encoder = self.device.create_command_encoder(&Default::default());
        target.submit(&self.device, &self.queue, encoder)?;
        Ok(target.into_readback()?.rgba)
    }

    /// Clear a windowless RGBA8 texture and return its visible pixels.
    pub fn clear_offscreen(
        &mut self,
        width: u32,
        height: u32,
        color: WgpuClearColor,
    ) -> Result<WgpuOffscreenReadback> {
        let mut target = Target::new(&self.device, width, height, None)?;
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("erika-wgpu-offscreen-encoder"),
            });
        drop(color_pass(
            &mut encoder,
            "erika-wgpu-offscreen-clear",
            &target.view,
            wgpu::LoadOp::Clear(color.to_wgpu()),
        ));
        target.submit(&self.device, &self.queue, encoder)?;
        self.stats.offscreen_frames += 1;
        target.into_readback()
    }

    pub(super) fn render_current_offscreen_sized(
        &mut self,
        width: u32,
        height: u32,
        overlay: Option<&OverlayFrame>,
        danmaku: Option<&DanmakuRenderPlan>,
    ) -> Result<Option<WgpuOffscreenReadback>> {
        self.render_readback(
            width,
            height,
            overlay.map(subtitles::Input::borrowed),
            danmaku,
            None,
        )?
        .map(Target::into_readback)
        .transpose()
    }

    pub(super) fn render_readback(
        &mut self,
        width: u32,
        height: u32,
        overlay: Option<subtitles::Input<'_>>,
        danmaku: Option<&DanmakuRenderPlan>,
        reuse: Option<Target>,
    ) -> Result<Option<Target>> {
        if self.current_video.is_none() {
            return Ok(None);
        }
        let mut target = Target::new(&self.device, width, height, reuse)?;
        self.ensure_video_pipeline(OFFSCREEN_FORMAT)?;
        if overlay.is_some_and(|input| overlay_has_planes(input.frame))
            || danmaku.is_some_and(|plan| !plan.is_empty())
        {
            self.ensure_overlay_pipeline(OFFSCREEN_FORMAT)?;
        }
        let (encoder, danmaku_draws) = self.encode_current_video(
            &target.view,
            width,
            height,
            overlay,
            danmaku,
            OutputDescription::sdr(),
        )?;
        target.submit(&self.device, &self.queue, encoder)?;
        self.stats.rendered_frames += 1;
        self.stats.offscreen_frames += 1;
        if danmaku_draws > 0 {
            self.stats.danmaku_passes += 1;
            self.stats.danmaku_items += danmaku_draws as u64;
        }
        Ok(Some(target))
    }
}

#[cfg(test)]
mod tests;
