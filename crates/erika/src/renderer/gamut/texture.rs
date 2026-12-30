//! Shared preprocessing for Metal, wgpu and D3D11. Only the packed CPU
//! bytes cross devices. Each renderer owns its own texture and upload.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use super::{
    ColorPrimaries, GamutLutParams, LUT_SIZE_C, LUT_SIZE_H, LUT_SIZE_I, f32_to_f16, generate_texels,
};
use crate::core::Result;
use crate::renderer::build_worker::{BuildWorker, Cancellation};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Packing {
    Float16,
    #[cfg(any(feature = "wgpu", test))]
    Unorm16,
}

impl Packing {
    fn pack(self, value: f32) -> u16 {
        match self {
            Self::Float16 => f32_to_f16(value),
            #[cfg(any(feature = "wgpu", test))]
            Self::Unorm16 => (value * 65535.0).round() as u16,
        }
    }

    fn generate(self, params: GamutLutParams, cancelled: impl Fn() -> bool) -> Option<Vec<u8>> {
        let mut bytes = Vec::with_capacity(LUT_SIZE_I * LUT_SIZE_C * LUT_SIZE_H * 8);
        let alpha = self.pack(1.0).to_le_bytes();
        let complete = generate_texels(params, cancelled, |texel| {
            for channel in texel {
                bytes.extend_from_slice(&self.pack(channel).to_le_bytes());
            }
            bytes.extend_from_slice(&alpha);
        });
        complete.then_some(bytes)
    }
}

/// The intensity axis uses *target* black and peak in PQ. Quantizing the
/// endpoints preserves sub-nit SDR blacks and ignores headroom jitter.
/// Source brightness (including Dolby Vision L1) does not affect this LUT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Key {
    source: ColorPrimaries,
    target: ColorPrimaries,
    black: u16,
    peak: u16,
    packing: Packing,
}

impl Key {
    fn new(params: GamutLutParams, packing: Packing) -> Self {
        Self {
            source: params.source,
            target: params.target,
            black: (params.min_luma * 65535.0) as u16,
            peak: (params.max_luma * 65535.0) as u16,
            packing,
        }
    }
}

struct Request {
    params: GamutLutParams,
    key: Key,
    bytes: OnceLock<Vec<u8>>,
}

// Devices share packed CPU texels. Retain the last 3 MiB table across
// device recovery, while letting the final renderer retire the worker.
static LAST: Mutex<Option<Arc<Request>>> = Mutex::new(None);
static SHARED: Mutex<Weak<Queue>> = Mutex::new(Weak::new());

#[derive(Default)]
struct Jobs {
    active: Option<Weak<Request>>,
    pending: VecDeque<Weak<Request>>,
}

struct Queue {
    worker: Mutex<BuildWorker>,
    jobs: Arc<Mutex<Jobs>>,
}

impl Queue {
    fn new() -> Self {
        Self {
            worker: Mutex::new(BuildWorker::new("erika-gamut-upload")),
            jobs: Arc::default(),
        }
    }

    fn shared() -> Arc<Self> {
        let mut weak = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        weak.upgrade().unwrap_or_else(|| {
            let queue = Arc::new(Self::new());
            *weak = Arc::downgrade(&queue);
            queue
        })
    }

    fn request(&self, params: GamutLutParams, key: Key) -> std::io::Result<Arc<Request>> {
        let mut queue = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(last) = &*LAST.lock().unwrap_or_else(|e| e.into_inner())
            && last.key == key
        {
            return Ok(Arc::clone(last));
        }
        queue.pending.retain(|r| r.strong_count() > 0);
        if let Some(job) = queue
            .active
            .iter()
            .chain(&queue.pending)
            .filter_map(Weak::upgrade)
            .find(|job| job.key == key)
        {
            return Ok(job);
        }
        let job = Arc::new(Request {
            params,
            key,
            bytes: OnceLock::new(),
        });
        if queue.active.is_some() {
            queue.pending.push_back(Arc::downgrade(&job));
        } else {
            let first = Arc::downgrade(&job);
            let jobs = self.jobs.clone();
            self.worker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .submit(move |cancel| Self::run(&jobs, first, cancel))?;
            queue.active = Some(Arc::downgrade(&job));
        }
        Ok(job)
    }

    fn run(jobs: &Mutex<Jobs>, mut current: Weak<Request>, cancel: &Cancellation) {
        while !cancel.cancelled() {
            // Keep no strong reference during computation. When the last
            // renderer drops its request, this Weak cannot be revived.
            let spec = current.upgrade().map(|job| (job.params, job.key.packing));
            let bytes = spec.and_then(|(params, packing)| {
                packing.generate(params, || current.strong_count() == 0 || cancel.cancelled())
            });
            let mut queue = jobs.lock().unwrap_or_else(|e| e.into_inner());
            if let (Some(job), Some(bytes)) = (current.upgrade(), bytes) {
                let _ = job.bytes.set(bytes);
                *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(job);
            }
            queue.active = queue.pending.pop_front();
            let Some(next) = &queue.active else {
                return;
            };
            current = next.clone();
        }
    }
}

pub(crate) struct TextureCache<T> {
    ready: Option<(Key, T)>,
    pending: Option<Arc<Request>>,
    failed: Option<Key>,
    queue: Option<Arc<Queue>>,
}

impl<T> Default for TextureCache<T> {
    fn default() -> Self {
        Self {
            ready: None,
            pending: None,
            failed: None,
            queue: None,
        }
    }
}

impl<T: Clone> TextureCache<T> {
    #[cfg(any(feature = "wgpu", target_vendor = "apple"))]
    pub(crate) fn ready(&self) -> Option<&T> {
        self.ready.as_ref().map(|(_, texture)| texture)
    }

    pub(crate) fn cancel_pending(&mut self) {
        self.pending = None;
    }

    #[cfg(feature = "wgpu")]
    pub(crate) fn reject_pending(&mut self) {
        self.failed = self.pending.take().map(|request| request.key);
    }

    #[cfg(any(target_os = "windows", test))]
    pub(crate) fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Poll without blocking the render thread. A ready texture is valid
    /// only for its exact key, even while its replacement is pending.
    pub(crate) fn get_or_upload(
        &mut self,
        params: Option<GamutLutParams>,
        packing: Packing,
        upload: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<Option<T>> {
        let Some(params) = params else {
            self.cancel_pending();
            return Ok(None);
        };
        let key = Key::new(params, packing);
        if let Some((cached, resource)) = &self.ready
            && *cached == key
        {
            self.pending = None;
            return Ok(Some(resource.clone()));
        }
        if self.pending.as_ref().is_none_or(|job| job.key != key) {
            self.pending = None;
            if self.failed == Some(key) {
                return Ok(None);
            }
            match self
                .queue
                .get_or_insert_with(Queue::shared)
                .request(params, key)
            {
                Ok(job) => self.pending = Some(job),
                Err(error) => {
                    self.failed = Some(key);
                    super::log_worker_failure(&error);
                    return Ok(None);
                }
            }
        }
        // The common pending/hit paths do not acquire the global lock.
        let Some(bytes) = self.pending.as_ref().and_then(|job| job.bytes.get()) else {
            return Ok(None);
        };
        let resource = upload(bytes)?;
        self.ready = Some((key, resource.clone()));
        self.pending = None;
        self.failed = None;
        Ok(Some(resource))
    }
}

#[cfg(test)]
mod tests;
