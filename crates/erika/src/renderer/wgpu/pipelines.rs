//! Build format-dependent pipelines transactionally. Keep the last working
//! pipelines and their caches if a new surface format fails validation.
//! Error scopes are only needed on a format change, never on a cache hit.

use super::*;

fn can_use_direct_sdr(u: &VideoUniforms) -> bool {
    // The usual SDR decode and encode powers cancel when the transfer
    // functions agree. Their ratio covers Bt1886 <-> sRGB in this pipeline.
    // Any other transform must retain the complete video shader.
    matches!(u.input_mode, 0 | 1)
        && u.is_p010 == 0
        && u.dovi.flags[0] == 0.0
        && matches!(u.source_transfer, 1 | 2)
        && matches!(u.target_transfer, 1 | 2)
        && u.edr_output == 0
        && u.scene_linear == 0
        && u.tone_map == 0
        && u.tone_map_extra[2] == 0.0
        && u.gamut_lut_enabled == 0
        && (u._gamut_primaries >> 8) == (u._gamut_primaries & 255)
        && u.nits[2] == u.nits[3]
        && (1.0..=10_000.0).contains(&u.nits[2])
}

impl VideoPipeline {
    pub(super) fn direct_sdr(
        &self,
        device: &wgpu::Device,
        u: &VideoUniforms,
    ) -> Option<&wgpu::RenderPipeline> {
        if !can_use_direct_sdr(u) {
            return None;
        }
        self.direct_sdr
            .get_or_init(|| {
                try_device_operation(device, || {
                    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                        label: Some("erika-wgpu-sdr-layout"),
                        bind_group_layouts: &[Some(&self.bind_group_layout)],
                        immediate_size: 0,
                    });
                    create_video_pipeline(
                        device,
                        &self.shader,
                        self.format,
                        Some(&layout),
                        "erika_direct_sdr_fragment",
                    )
                })
                .ok()
            })
            .as_ref()
    }
}

impl WgpuRenderer {
    pub(super) fn ensure_video_pipeline(&mut self, format: wgpu::TextureFormat) -> Result<()> {
        // The render pipeline's color target format must match the render pass
        // attachment, so rebuild if the target format changed (offscreen Rgba8Unorm
        // vs the surface's format).
        if self
            .video_pipeline
            .as_ref()
            .is_some_and(|video| video.format == format)
        {
            return Ok(());
        }
        let video = try_device_operation(&self.device, || self.build_video_pipeline(format))
            .map_err(|e| PlayerError::Renderer(format!("video pipeline for {format:?}: {e}")))?;
        self.tone_lut.clear();
        self.hdr10_scene = None;
        self.video_pipeline = Some(video);
        Ok(())
    }

    fn build_video_pipeline(&self, format: wgpu::TextureFormat) -> VideoPipeline {
        let shader = self
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("erika-wgpu-video-shader"),
                source: wgpu::ShaderSource::Wgsl(include_str!("../wgpu_video.wgsl").into()),
            });
        let texture_entry = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let bind_group_layout =
            self.device
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("erika-wgpu-video-bgl"),
                    entries: &[
                        wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Buffer {
                                ty: wgpu::BufferBindingType::Uniform,
                                has_dynamic_offset: false,
                                min_binding_size: None,
                            },
                            count: None,
                        },
                        texture_entry(1),
                        texture_entry(2),
                        wgpu::BindGroupLayoutEntry {
                            binding: 3,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 4,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                                view_dimension: wgpu::TextureViewDimension::D3,
                                multisampled: false,
                            },
                            count: None,
                        },
                    ],
                });
        let layout = self
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("erika-wgpu-video-layout"),
                bind_group_layouts: &[Some(&bind_group_layout)],
                immediate_size: 0,
            });
        let pipeline = create_video_pipeline(
            &self.device,
            &shader,
            format,
            Some(&layout),
            "erika_video_fragment",
        );
        let sampler = self.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("erika-wgpu-video-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        VideoPipeline {
            shader,
            uniforms: self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("erika-wgpu-video-uniforms"),
                size: std::mem::size_of::<VideoUniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            blit: std::sync::OnceLock::new(),
            direct_sdr: std::sync::OnceLock::new(),
            pipeline,
            bind_group_layout,
            sampler,
            format,
        }
    }

    pub(super) fn ensure_overlay_pipeline(&mut self, format: wgpu::TextureFormat) -> Result<()> {
        if self
            .overlay_pipeline
            .as_ref()
            .is_some_and(|overlay| overlay.format == format)
        {
            return Ok(());
        }
        let (overlay, danmaku) = try_device_operation(&self.device, || {
            (
                self.build_overlay_pipeline(format),
                self.build_danmaku_pipeline(format),
            )
        })
        .map_err(|e| PlayerError::Renderer(format!("overlay pipelines for {format:?}: {e}")))?;
        // Bind groups compiled for the previous layout must be rebuilt together.
        self.subtitles.clear();
        self.danmaku_picture_cache = None;
        self.overlay_pipeline = Some(overlay);
        self.danmaku_pipeline = Some(danmaku);
        Ok(())
    }

    fn build_overlay_pipeline(&self, format: wgpu::TextureFormat) -> OverlayPipeline {
        let shader = self
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("erika-wgpu-overlay-shader"),
                source: wgpu::ShaderSource::Wgsl(
                    concat!(
                        include_str!("ui_color.wgsl"),
                        "\n",
                        include_str!("../wgpu_overlay.wgsl")
                    )
                    .into(),
                ),
            });
        let bind_group_layout =
            self.device
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("erika-wgpu-overlay-bgl"),
                    entries: &[
                        wgpu::BindGroupLayoutEntry {
                            binding: 1,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                                view_dimension: wgpu::TextureViewDimension::D2,
                                multisampled: false,
                            },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 2,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                            count: None,
                        },
                    ],
                });
        let layout = self
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("erika-wgpu-overlay-layout"),
                bind_group_layouts: &[Some(&bind_group_layout)],
                immediate_size: 0,
            });
        let pipeline = self
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("erika-wgpu-overlay-pipeline"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("erika_overlay_vertex"),
                    buffers: &[OverlayDraw::layout()],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("erika_overlay_fragment"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        // Straight-alpha blending, matching the Metal overlay pipeline.
                        blend: Some(wgpu::BlendState {
                            color: wgpu::BlendComponent {
                                src_factor: wgpu::BlendFactor::SrcAlpha,
                                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                                operation: wgpu::BlendOperation::Add,
                            },
                            alpha: wgpu::BlendComponent {
                                src_factor: wgpu::BlendFactor::One,
                                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                                operation: wgpu::BlendOperation::Add,
                            },
                        }),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                multiview_mask: None,
                cache: None,
            });
        let sampler = self.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("erika-wgpu-overlay-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        OverlayPipeline {
            pipeline,
            bind_group_layout,
            sampler,
            format,
        }
    }
}

#[cfg(test)]
mod tests;
