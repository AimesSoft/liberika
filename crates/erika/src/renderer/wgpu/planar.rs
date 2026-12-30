//! Software video uploads and the rotating GPU texture pool.
use super::*;
use crate::ffmpeg::{Frame, PlanarView};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlanarUploadPath {
    Native,
    GpuP010Bytes,
}

pub(super) struct PreparedPlanarUpload<'a> {
    pub(super) frame: PlanarView<'a>,
    pub(super) uniforms: VideoUniforms,
    pub(super) path: PlanarUploadPath,
}

pub(super) fn prepare_planar_upload(
    frame: PlanarView<'_>,
    mut uniforms: VideoUniforms,
    supports_16bit_norm: bool,
) -> PreparedPlanarUpload<'_> {
    let path = if frame.format == PlanarPixelFormat::P010 && !supports_16bit_norm {
        PlanarUploadPath::GpuP010Bytes
    } else {
        PlanarUploadPath::Native
    };
    uniforms = uniforms
        .with_p010_representation(frame.format == PlanarPixelFormat::P010)
        .p010_byte_planes(path == PlanarUploadPath::GpuP010Bytes);
    PreparedPlanarUpload {
        frame,
        uniforms,
        path,
    }
}

fn invalid_layout() -> PlayerError {
    PlayerError::Renderer("planar upload dimensions overflow".into())
}

impl WgpuRenderer {
    /// Software planes and the mapped buffer share a lifetime. Native
    /// imports hold their own resources and never sample from this pool.
    pub(super) fn release_software_uploads(&mut self) {
        self.software_scaler.clear();
        self.planar_upload_pool.clear();
        self.upload_staging = Default::default();
        self.upload_scratch = PlanarFrame::empty();
    }

    /// Upload tightly packed NV12 planes as the current video frame. `luma` is
    /// `width * height` bytes; `chroma` is the interleaved Cb/Cr plane at half
    /// resolution (`ceil(width / 2) * ceil(height / 2) * 2` bytes).
    pub fn upload_nv12(
        &mut self,
        width: u32,
        height: u32,
        luma: &[u8],
        chroma: &[u8],
        uniforms: VideoUniforms,
    ) -> Result<()> {
        self.upload_view(
            PlanarView {
                format: PlanarPixelFormat::Nv12,
                width,
                height,
                luma,
                chroma,
            },
            uniforms,
            None,
        )?;
        self.upload_scratch = PlanarFrame::empty();
        self.software_scaler.clear();
        #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
        {
            self.linux_frame = Some((
                PlanarFrame {
                    format: PlanarPixelFormat::Nv12,
                    width,
                    height,
                    luma: luma.to_vec(),
                    chroma: chroma.to_vec(),
                },
                uniforms,
                None,
            ));
            self.linux_decoded_frame = None;
        }
        Ok(())
    }

    /// Upload a repacked planar frame (8-bit NV12 or 10-bit P010) as the current
    /// video frame. When the adapter lacks `TEXTURE_FORMAT_16BIT_NORM`, P010 is
    /// uploaded unchanged as byte pairs and reconstructed by the GPU. This
    /// preserves all 10 bits without a per-pixel CPU conversion.
    pub fn upload_planar(&mut self, frame: PlanarFrame, uniforms: VideoUniforms) -> Result<()> {
        self.upload_planar_with_context(frame, uniforms, None)
    }

    pub(super) fn upload_planar_with_context(
        &mut self,
        frame: PlanarFrame,
        uniforms: VideoUniforms,
        source_color: Option<SourceColorState>,
    ) -> Result<()> {
        self.upload_view((&frame).into(), uniforms, source_color)?;
        self.upload_scratch = PlanarFrame::empty();
        self.software_scaler.clear();
        #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
        {
            self.linux_frame = Some((frame, uniforms, source_color));
            self.linux_decoded_frame = None;
        }
        Ok(())
    }

    fn upload_view(
        &mut self,
        frame: PlanarView<'_>,
        uniforms: VideoUniforms,
        source_color: Option<SourceColorState>,
    ) -> Result<()> {
        self.validate_plane_extent(frame.width, frame.height)?;
        let prepared = prepare_planar_upload(frame, uniforms, self.supports_16bit_norm);
        if prepared.path == PlanarUploadPath::GpuP010Bytes && !self.p010_byte_planes_reported {
            self.p010_byte_planes_reported = true;
            crate::trace::diagnostic(
                serde_json::json!({
                    "event": "video_frame_import",
                    "stage": "gpu_p010_byte_planes",
                    "renderer": "wgpu",
                    "width": prepared.frame.width,
                    "height": prepared.frame.height,
                    "sourcePixelFormat": "P010",
                    "uploadPixelFormat": "P010_LE_BYTES",
                    "sourceBitDepth": 10,
                    "uploadBitDepth": 10,
                    "adapterSupports16BitNorm": self.supports_16bit_norm,
                    "colorPipelinePreserved": true,
                    "hdrDescriptionPreserved": true,
                    "fullRange": prepared.uniforms.full_range != 0,
                    "sourceTransferCode": prepared.uniforms.source_transfer,
                    "sourcePeakNits": prepared.uniforms.nits[0],
                    "toneMapCode": prepared.uniforms.tone_map,
                    "reason": "adapter lacks TEXTURE_FORMAT_16BIT_NORM; sample unchanged P010 bytes through RG8/RGBA8 textures and reconstruct 16-bit UNORM on the GPU",
                })
                .to_string(),
            );
        }
        let frame = prepared.frame;
        let uniforms = prepared.uniforms;
        let width = frame.width;
        let height = frame.height;
        let (luma_format, chroma_format, bytes_per_sample) = match frame.format {
            PlanarPixelFormat::Nv12 => (
                wgpu::TextureFormat::R8Unorm,
                wgpu::TextureFormat::Rg8Unorm,
                1u32,
            ),
            PlanarPixelFormat::P010 if uniforms.has_p010_byte_planes() => (
                wgpu::TextureFormat::Rg8Unorm,
                wgpu::TextureFormat::Rgba8Unorm,
                2u32,
            ),
            PlanarPixelFormat::P010 => (
                wgpu::TextureFormat::R16Unorm,
                wgpu::TextureFormat::Rg16Unorm,
                2u32,
            ),
        };
        let chroma_width = width.div_ceil(2);
        let chroma_height = height.div_ceil(2);
        let layout = |samples: u32, rows: u32| -> Result<(u32, usize)> {
            let pitch = samples
                .checked_mul(bytes_per_sample)
                .ok_or_else(invalid_layout)?;
            let bytes = (pitch as usize)
                .checked_mul(rows as usize)
                .ok_or_else(invalid_layout)?;
            Ok((pitch, bytes))
        };
        let (y_pitch, expected_luma) = layout(width, height)?;
        let (uv_pitch, expected_chroma) = layout(
            chroma_width.checked_mul(2).ok_or_else(invalid_layout)?,
            chroma_height,
        )?;
        if frame.luma.len() != expected_luma {
            return Err(PlayerError::Renderer(format!(
                "{:?} luma plane is {} bytes, expected {expected_luma}",
                frame.format,
                frame.luma.len()
            )));
        }
        if frame.chroma.len() != expected_chroma {
            return Err(PlayerError::Renderer(format!(
                "{:?} chroma plane is {} bytes, expected {expected_chroma}",
                frame.format,
                frame.chroma.len()
            )));
        }

        // The pool contains CPU upload storage only, never decoder aliases.
        // Rotate three slots to avoid serializing upload with the last draw.
        if self
            .planar_upload_pool
            .front()
            .is_some_and(|(luma, chroma)| {
                let (luma, chroma) = (luma.texture(), chroma.texture());
                luma.width() != width
                    || luma.height() != height
                    || luma.format() != luma_format
                    || chroma.width() != chroma_width
                    || chroma.height() != chroma_height
                    || chroma.format() != chroma_format
            })
        {
            self.release_software_uploads();
        }
        let reusable = if self.planar_upload_pool.len() == 3 {
            self.planar_upload_pool.pop_front()
        } else {
            None
        };
        let (luma, chroma) = if let Some((luma, chroma)) = reusable {
            // Queue ordering still protects reuse if the GPU falls behind.
            if !self.reuse_upload_buffer
                || !self.upload_staging.upload(
                    &self.device,
                    &self.queue,
                    staging::Plane {
                        texture: luma.texture(),
                        bytes: frame.luma,
                        pitch: y_pitch,
                    },
                    staging::Plane {
                        texture: chroma.texture(),
                        bytes: frame.chroma,
                        pitch: uv_pitch,
                    },
                )
            {
                self.write_plane_texture(luma.texture(), frame.luma, y_pitch);
                self.write_plane_texture(chroma.texture(), frame.chroma, uv_pitch);
            }
            (luma, chroma)
        } else {
            try_device_operation(&self.device, || {
                let luma_texture = self.create_plane_texture(
                    "erika-wgpu-luma",
                    width,
                    height,
                    luma_format,
                    frame.luma,
                    y_pitch,
                );
                let chroma_texture = self.create_plane_texture(
                    "erika-wgpu-chroma",
                    chroma_width,
                    chroma_height,
                    chroma_format,
                    frame.chroma,
                    uv_pitch,
                );
                (
                    luma_texture.create_view(&Default::default()),
                    chroma_texture.create_view(&Default::default()),
                )
            })
            .map_err(|error| {
                PlayerError::Renderer(format!("wgpu planar texture allocation failed: {error}"))
            })?
        };
        self.planar_upload_pool
            .push_back((luma.clone(), chroma.clone()));
        let frame_token = self.next_upload_serial();
        self.current_video = Some(UploadedVideoFrame {
            textures: UploadedVideoTextures::Planar { luma, chroma },
            width,
            height,
            uniforms,
            source_color,
            frame_token,
            #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
            _linux_direct: None,
        });
        self.current_video_visible = true;
        Ok(())
    }

    fn validate_plane_extent(&self, width: u32, height: u32) -> Result<()> {
        let max = self.device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > max || height > max {
            return Err(PlayerError::Renderer(format!(
                "invalid planar frame dimensions {width}x{height}, texture limit {max}",
            )));
        }
        Ok(())
    }

    /// Upload borrowed planes synchronously. Keep only the packing storage
    /// after staging or queue writes have copied the visible bytes.
    pub(super) fn upload_software_video(
        &mut self,
        frame: &PlayerVideoFrame,
        downloaded: Option<&Frame>,
        hardware_frame: bool,
    ) -> Result<()> {
        let input = downloaded.or_else(|| frame.frame.decoded_frame());
        let unsupported = || {
            PlayerError::Renderer(if hardware_frame {
                "wgpu: hardware video frames require zero-copy native interop; use software decode or a native hardware renderer".into()
            } else {
                "wgpu: unsupported software frame or invalid plane layout".into()
            })
        };
        let input = input.ok_or_else(unsupported)?;
        self.validate_plane_extent(input.width(), input.height())?;
        let mut scratch = std::mem::replace(&mut self.upload_scratch, PlanarFrame::empty());
        let mut scaler = std::mem::take(&mut self.software_scaler);
        let view = scaler
            .prepare(input)
            .and_then(|converted| converted.upload_planes(&mut scratch))
            .ok_or_else(unsupported)?;
        #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
        let retained = retain_player_video_frame(frame, downloaded)?;
        let uniforms = self.video_uniforms_for_frame(frame, view.format == PlanarPixelFormat::P010);
        self.upload_view(view, uniforms, Some(source_color_for_player_frame(frame)))?;
        self.software_scaler = scaler;
        self.upload_scratch = scratch;
        #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
        {
            self.linux_frame = None;
            self.linux_decoded_frame = Some(retained);
        }
        match frame.decode_backend {
            DecoderBackend::Software => self.stats.software_video_frames += 1,
            DecoderBackend::VideoToolbox
            | DecoderBackend::D3d11va
            | DecoderBackend::Cuda
            | DecoderBackend::Vaapi
            | DecoderBackend::MediaCodec
            | DecoderBackend::AvCodec => {
                self.stats.hardware_video_frames += 1;
                self.stats.cpu_video_frame_fallbacks += 1;
                if !self.cpu_video_frame_fallback_reported {
                    self.cpu_video_frame_fallback_reported = true;
                    crate::trace::diagnostic(
                            serde_json::json!({
                                "event": "video_frame_import",
                                "stage": "cpu_upload_fallback",
                                "decodeBackend": frame.decode_backend.as_str(),
                                "pixelFormat": frame.frame.pixel_format(),
                                "lineSizes": frame.frame.line_sizes(),
                                "fallbackCount": self.stats.cpu_video_frame_fallbacks,
                                "reason": "hardware decoder produced CPU-readable planes; wgpu uploaded those planes because native zero-copy interop was unavailable",
                            })
                            .to_string(),
                        );
                }
            }
        }
        Ok(())
    }
}
