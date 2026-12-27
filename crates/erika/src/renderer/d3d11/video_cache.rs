//! Reuse the SDR picture before subtitles and danmaku. Surface recreation
//! drops this cache, and each upload owns immutable color and geometry data.
use super::*;

#[derive(PartialEq)]
pub(super) struct Key {
    pub token: u64,
    pub lut_ready: bool,
    pub upscaler: Option<(LumaUpscalerMode, LumaUpscalerBackendStatus)>,
}

enum Plane {
    // MAIN never receives overlays. Retain its view to detect replacement.
    Main(ID3D11RenderTargetView),
    Copy {
        texture: ID3D11Texture2D,
        bytes: u64,
    },
    Unavailable,
}

#[derive(Default)]
pub(super) struct ToneMapCache {
    reuse: crate::renderer::video_cache::FrameReuse,
    key: Option<Key>,
    plane: Option<Plane>,
}

impl ToneMapCache {
    pub fn allocated_bytes(&self) -> u64 {
        match self.plane {
            Some(Plane::Copy { bytes, .. }) => bytes,
            _ => 0,
        }
    }

    fn prepare(
        &mut self,
        device: &ID3D11Device,
        main: Option<&ID3D11RenderTargetView>,
        size: (u32, u32),
    ) {
        if let Some(view) = main {
            if !matches!(&self.plane, Some(Plane::Main(old)) if old == view) {
                self.key = None;
                self.plane = Some(Plane::Main(view.clone()));
            }
        } else if matches!(self.plane, None | Some(Plane::Main(_))) {
            self.key = None;
            let (width, height) = size;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: SDR_SWAPCHAIN_FORMAT,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                ..Default::default()
            };
            let mut texture = None;
            // Only CopyResource accesses this texture. On allocation failure,
            // keep drawing directly until the next surface recreation.
            let created = unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) };
            self.plane = Some(match (created, texture) {
                (Ok(()), Some(texture)) => Plane::Copy {
                    texture,
                    bytes: u64::from(width) * u64::from(height) * 4,
                },
                _ => Plane::Unavailable,
            });
        }
    }

    /// Return true if this draw reused the previous picture.
    pub fn draw(
        &mut self,
        state: &D3d11DeviceState,
        target: &ID3D11RenderTargetView,
        main: bool,
        size: (u32, u32),
        key: Key,
        draw_video: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        if !self.reuse.prefer_private_plane(key.token) && !main {
            self.key = None;
            if !matches!(self.plane, Some(Plane::Unavailable)) {
                self.plane = None;
            }
            draw_video()?;
            return Ok(false);
        }
        self.prepare(&state.device, main.then_some(target), size);
        let hit = self.key.as_ref() == Some(&key);
        if !hit {
            self.key = None;
            draw_video()?;
        }
        if let Some(Plane::Copy { texture, .. }) = &self.plane {
            // Never hold a swapchain buffer across ResizeBuffers.
            let output = unsafe { target.GetResource() }
                .map_err(|err| d3d_error("ID3D11RenderTargetView::GetResource", err))?;
            unsafe {
                state.context.OMSetRenderTargets(None, None);
                if hit {
                    state.context.CopyResource(&output, texture);
                } else {
                    state.context.CopyResource(texture, &output);
                }
            }
        } else if matches!(self.plane, Some(Plane::Unavailable)) {
            return Ok(false);
        }
        self.key = Some(key);
        Ok(hit)
    }
}
