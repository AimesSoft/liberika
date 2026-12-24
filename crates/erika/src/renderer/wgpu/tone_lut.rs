//! A renderer-local 65³ table of nonlinear RGB → tone-mapped IPT.
//! Compute and fragment stages share the production video shader. Stopping
//! before gamut mapping keeps the asynchronously generated perceptual LUT
//! independent, and preserves the sharp edges of the final gamut clip.

use crate::TransferFunction;
use crate::renderer::pipeline::{ToneMapOperator, tone_map_code, transfer_code};

use super::{PresentationViewport, VideoPipeline, VideoUniforms, create_video_pipeline};

const EDGE: u32 = 65;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
const SHADER: &str = concat!(
    include_str!("../wgpu_video.wgsl"),
    "\n",
    include_str!("tone_lut.wgsl")
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Policy {
    Off,
    Auto,
    On,
}

impl Policy {
    fn from_option(value: Option<&str>) -> Self {
        match value {
            Some("0" | "off" | "false") => Self::Off,
            Some("1" | "on" | "true") => Self::On,
            _ => Self::Auto,
        }
    }

    fn applies(self, u: &VideoUniforms, rect: PresentationViewport) -> bool {
        // Amortize the 274,625 compute invocations even if dynamic metadata
        // changes every frame. Letterbox pixels do not run the video shader.
        self != Self::Off
            && (self == Self::On || rect.width * rect.height >= 2560.0 * 1440.0)
            && u.tone_maps_to_sdr()
            && (u.source_transfer == transfer_code(TransferFunction::Pq)
                || u.source_transfer == transfer_code(TransferFunction::Hlg))
    }
}

/// Only inputs to signal_to_nits() and mapped_ipt(). Range expansion, the
/// YCbCr matrix, SR and RPU polynomial reshaping run before this transform.
#[derive(Debug, PartialEq)]
struct Transform {
    transfer: u32,
    operator: u32,
    source_peak: f32,
    target_peak: f32,
    source_white: f32,
    target_black: f32,
    param: f32,
    scene_avg: Option<f32>,
    coeffs: [f32; 4],
    hlg_luma: Option<[f32; 4]>,
    rgb_to_lms: [[f32; 4]; 3],
    dovi_lms: Option<[[f32; 4]; 3]>,
}

impl Transform {
    fn new(u: &VideoUniforms) -> Self {
        let reshaped = u.dovi.flags[0] != 0.0 && matches!(u.input_mode & 255, 0 | 2 | 4);
        Self {
            transfer: u.source_transfer,
            operator: u.tone_map,
            source_peak: u.nits[0],
            target_peak: u.nits[1],
            source_white: u.nits[2],
            target_black: u.tone_map_extra[2],
            param: u.tone_map_extra[0],
            // ST 2094-10 already folds the average into its CPU coefficients.
            scene_avg: (u.tone_map == tone_map_code(ToneMapOperator::Spline))
                .then_some(u.tone_map_extra[1]),
            coeffs: u.tone_map_coeffs,
            hlg_luma: (u.source_transfer == transfer_code(TransferFunction::Hlg))
                .then_some(u.luma_coefficients),
            rgb_to_lms: std::array::from_fn(|i| u.ipt_matrix_rows[i]),
            dovi_lms: reshaped.then_some(u.dovi.lms_matrix),
        }
    }
}

pub(super) struct ToneLut {
    policy: Policy,
    table: Option<Table>,
    #[cfg(test)]
    dispatches: u64,
}

struct Table {
    compute: wgpu::ComputePipeline,
    write: wgpu::BindGroup,
    draw: wgpu::RenderPipeline,
    read: wgpu::BindGroup,
    key: Option<Transform>,
}

impl Table {
    fn new(device: &wgpu::Device, pipeline: &VideoPipeline) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("erika-color-table"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let compute = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("erika-bake-color"),
            layout: None,
            module: &shader,
            entry_point: Some("bake_color"),
            compilation_options: Default::default(),
            cache: None,
        });
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("erika-color-table"),
            size: wgpu::Extent3d {
                width: EDGE,
                height: EDGE,
                depth_or_array_layers: EDGE,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: FORMAT,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let write = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("erika-bake-color"),
            layout: &compute.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: pipeline.uniforms.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
            ],
        });
        // No FLOAT32_FILTERABLE dependency. Four textureLoad operations
        // implement tetrahedral interpolation even on mobile GPUs.
        let read_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("erika-sample-color"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D3,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let read = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("erika-sample-color"),
            layout: &read_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("erika-color-table-draw"),
            bind_group_layouts: &[Some(&pipeline.bind_group_layout), Some(&read_layout)],
            immediate_size: 0,
        });
        let draw = create_video_pipeline(
            device,
            &shader,
            pipeline.format,
            Some(&layout),
            "erika_lut_video_fragment",
        );
        Self {
            compute,
            write,
            draw,
            read,
            key: None,
        }
    }
}

impl ToneLut {
    pub(super) fn new(
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        backend: wgpu::Backend,
        hardware: bool,
    ) -> Self {
        let limits = device.limits();
        let supported = !matches!(backend, wgpu::Backend::Gl | wgpu::Backend::Noop)
            && hardware
            && limits.max_texture_dimension_3d >= EDGE
            && limits.max_bind_groups >= 2
            && limits.max_sampled_textures_per_shader_stage >= 4
            && limits.max_storage_textures_per_shader_stage >= 1
            && limits.max_compute_invocations_per_workgroup >= 64
            && limits.max_compute_workgroup_size_x >= 4
            && limits.max_compute_workgroup_size_y >= 4
            && limits.max_compute_workgroup_size_z >= 4
            && limits.max_compute_workgroups_per_dimension >= EDGE.div_ceil(4)
            && adapter
                .get_downlevel_capabilities()
                .flags
                .contains(wgpu::DownlevelFlags::COMPUTE_SHADERS)
            && adapter
                .get_texture_format_features(FORMAT)
                .allowed_usages
                .contains(
                    wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
                );
        let value = std::env::var("ERIKA_WGPU_TONEMAP_LUT").ok();
        let policy = if supported {
            Policy::from_option(value.as_deref().or(option_env!("ERIKA_WGPU_TONEMAP_LUT")))
        } else {
            Policy::Off
        };
        Self {
            policy,
            table: None,
            #[cfg(test)]
            dispatches: 0,
        }
    }

    pub(super) fn texture_bytes(&self) -> u64 {
        if self.table.is_some() {
            u64::from(EDGE).pow(3) * 16
        } else {
            0
        }
    }

    pub(super) fn clear(&mut self) {
        self.table = None;
    }

    pub(super) fn encode(
        &mut self,
        device: &wgpu::Device,
        pipeline: &VideoPipeline,
        encoder: &mut wgpu::CommandEncoder,
        u: &VideoUniforms,
        rect: PresentationViewport,
    ) -> Option<(wgpu::RenderPipeline, wgpu::BindGroup)> {
        if !self.policy.applies(u, rect) {
            if !u.tone_maps_to_sdr() {
                self.clear();
            }
            return None;
        }
        if self.table.is_none() {
            let table = match super::try_device_operation(device, || Table::new(device, pipeline)) {
                Ok(table) => table,
                Err(error) => {
                    // Avoid a failed allocation or shader compile on every frame.
                    self.policy = Policy::Off;
                    crate::trace::diagnostic(
                        serde_json::json!({
                            "event": "video_tonemap_lut", "renderer": "wgpu",
                            "stage": "fallback", "reason": error.to_string(),
                        })
                        .to_string(),
                    );
                    return None;
                }
            };
            self.table = Some(table);
            crate::trace::diagnostic(
                serde_json::json!({
                    "event": "video_tonemap_lut", "renderer": "wgpu",
                    "stage": "active", "edge": EDGE, "bytes": EDGE.pow(3) * 16,
                })
                .to_string(),
            );
        }
        let table = self.table.as_mut()?;
        let key = Transform::new(u);
        if table.key.as_ref() != Some(&key) {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("erika-bake-color"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&table.compute);
            pass.set_bind_group(0, &table.write, &[]);
            let groups = EDGE.div_ceil(4);
            pass.dispatch_workgroups(groups, groups, groups);
            table.key = Some(key);
            #[cfg(test)]
            {
                self.dispatches += 1;
            }
        }
        Some((table.draw.clone(), table.read.clone()))
    }
}

#[cfg(test)]
mod tests;
