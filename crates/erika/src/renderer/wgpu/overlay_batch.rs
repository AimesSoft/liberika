//! One instanced draw per texture, in painter order. The same vertex format is
//! used by RGBA subtitles, ASS tiles and color danmaku glyphs.
use super::{OverlayPipeline, OverlayUniforms, PlayerError, Result};
use wgpu::util::DeviceExt;

#[derive(Clone)]
pub(super) struct OverlayDraw {
    binding: wgpu::BindGroup,
    instances: wgpu::Buffer,
    pub(super) count: u32,
}

impl OverlayDraw {
    pub(super) fn layout() -> wgpu::VertexBufferLayout<'static> {
        const ATTRIBUTES: [wgpu::VertexAttribute; 5] = wgpu::vertex_attr_array![
            0 => Float32x4, 1 => Float32x4, 2 => Float32x2, 3 => Uint32x2, 4 => Float32x4
        ];
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<OverlayUniforms>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &ATTRIBUTES,
        }
    }

    pub(super) fn new(
        device: &wgpu::Device,
        pipeline: &OverlayPipeline,
        texture: &wgpu::Texture,
        instances: &[OverlayUniforms],
    ) -> Result<Self> {
        let bytes = bytemuck::cast_slice(instances);
        if instances.is_empty()
            || instances.len() > u32::MAX as usize
            || bytes.len() as u64 > device.limits().max_buffer_size
        {
            return Err(PlayerError::Renderer(
                "invalid overlay instance buffer size".into(),
            ));
        }
        let view = texture.create_view(&Default::default());
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("erika-wgpu-overlay-binding"),
            layout: &pipeline.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&pipeline.sampler),
                },
            ],
        });
        let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("erika-wgpu-overlay-instances"),
            contents: bytes,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        });
        Ok(Self {
            binding,
            instances: buffer,
            count: instances.len() as u32,
        })
    }

    pub(super) fn capacity(&self) -> u64 {
        self.instances.size()
    }

    pub(super) fn update(&mut self, queue: &wgpu::Queue, instances: &[OverlayUniforms]) {
        let bytes = bytemuck::cast_slice(instances);
        debug_assert!(bytes.len() as u64 <= self.capacity());
        queue.write_buffer(&self.instances, 0, bytes);
        self.count = instances.len() as u32;
    }

    pub(super) fn encode(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_bind_group(0, &self.binding, &[]);
        pass.set_vertex_buffer(0, self.instances.slice(..));
        pass.draw(0..4, 0..self.count);
    }
}
