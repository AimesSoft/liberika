//! Reuse at most one host-visible upload buffer. Never wait on the GPU for
//! it. Queue writes still handle small frames, transient sizes and backlogs.
use super::try_device_operation;
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

const READY: u8 = 0;
const PENDING: u8 = 1;
const FAILED: u8 = 2;
const MAX_BYTES: usize = 32 * 1024 * 1024;

#[derive(Default)]
pub(super) enum Staging {
    #[default]
    Empty,
    Allocated {
        buffer: wgpu::Buffer,
        state: Arc<AtomicU8>,
    },
    Disabled,
}

pub(super) struct Plane<'a> {
    pub(super) texture: &'a wgpu::Texture,
    pub(super) bytes: &'a [u8],
    pub(super) pitch: u32,
}

impl Plane<'_> {
    fn layout(&self) -> Option<(u32, usize)> {
        let pitch = self
            .pitch
            .checked_next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)?;
        Some((
            pitch,
            (pitch as usize).checked_mul(self.texture.height() as usize)?,
        ))
    }
}

impl Staging {
    pub(super) fn bytes(&self) -> u64 {
        match self {
            Self::Allocated { buffer, .. } => buffer.size(),
            _ => 0,
        }
    }

    pub(super) fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        y: Plane<'_>,
        uv: Plane<'_>,
    ) -> bool {
        let (Some((y_pitch, y_size)), Some((uv_pitch, uv_size))) = (y.layout(), uv.layout()) else {
            return false;
        };
        let len = y_size.saturating_add(uv_size);
        if !(1024 * 1024..=MAX_BYTES).contains(&len) {
            return false;
        }
        if matches!(self, Self::Empty) {
            if len as u64 > device.limits().max_buffer_size {
                return false;
            }
            let buffer = try_device_operation(device, || {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("erika-wgpu-planar-staging"),
                    size: len as u64,
                    usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: true,
                })
            });
            let Ok(buffer) = buffer else {
                *self = Self::Disabled;
                return false;
            };
            *self = Self::Allocated {
                buffer,
                state: Arc::new(AtomicU8::new(READY)),
            };
        }
        let Self::Allocated { buffer, state } = self else {
            return false;
        };
        if state.load(Ordering::Acquire) == PENDING {
            let _ = device.poll(wgpu::PollType::Poll);
        }
        match state.load(Ordering::Acquire) {
            READY if buffer.size() == len as u64 => {}
            FAILED => {
                *self = Self::Disabled;
                return false;
            }
            _ => return false,
        }
        let planes = [(y, y_pitch, 0), (uv, uv_pitch, y_size)];
        {
            let mut mapped = buffer.slice(..).get_mapped_range_mut();
            for (plane, pitch, offset) in &planes {
                let start = *offset;
                if *pitch == plane.pitch {
                    mapped
                        .slice(start..start + plane.bytes.len())
                        .copy_from_slice(plane.bytes);
                } else {
                    for (row, src) in plane.bytes.chunks_exact(plane.pitch as usize).enumerate() {
                        let start = start + row * *pitch as usize;
                        mapped.slice(start..start + src.len()).copy_from_slice(src);
                    }
                }
            }
        }
        buffer.unmap();
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("erika-wgpu-planar-upload"),
        });
        for (plane, pitch, offset) in planes {
            encoder.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo {
                    buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: offset as u64,
                        bytes_per_row: Some(pitch),
                        rows_per_image: Some(plane.texture.height()),
                    },
                },
                plane.texture.as_image_copy(),
                plane.texture.size(),
            );
        }
        state.store(PENDING, Ordering::Release);
        let completed = Arc::clone(state);
        encoder.map_buffer_on_submit(buffer, wgpu::MapMode::Write, .., move |result| {
            completed.store(
                if result.is_ok() { READY } else { FAILED },
                Ordering::Release,
            );
        });
        queue.submit([encoder.finish()]);
        true
    }
}
