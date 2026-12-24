//! Optional tuning shares the network compiler. Display ticks compare only
//! the input profile. Adapter queries, cache access and trials stay off the
//! render thread, and no job borrows an external video image.

use super::{
    Cancellation, Config, DeviceProfile, Input, InputKind, Key, LumaRange, LumaUpscalerMode,
    Network, Options, Status, WgpuSr,
};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex, mpsc},
    time::{Duration, Instant},
};

pub(super) type TuneResult = (Config, Arc<Network>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Profile {
    format: wgpu::TextureFormat,
    range: LumaRange,
    source: [u32; 2],
    target: [u32; 2],
}

impl Profile {
    fn new(key: Key) -> Self {
        let format = match key.kind {
            InputKind::NonlinearRgb => wgpu::TextureFormat::Rgba8Unorm,
            InputKind::PlanarLuma if key.luma[1] > 0.0 => wgpu::TextureFormat::Rg8Unorm,
            InputKind::PlanarLuma if key.format == wgpu::TextureFormat::R16Unorm => key.format,
            InputKind::PlanarLuma => wgpu::TextureFormat::R8Unorm,
        };
        let bucket = |n: u32| n.div_ceil(512);
        Self {
            format,
            range: key.range,
            source: [key.width, key.height].map(bucket),
            target: key.target.map(bucket),
        }
    }
}

#[derive(PartialEq, Eq, Hash)]
struct CacheKey {
    adapter: wgpu::AdapterInfo,
    features: wgpu::Features,
    limits: wgpu::Limits,
    model: u64,
    profile: Profile,
    config: Config,
}

// A cached choice can only adjust the kernel. In particular, never import
// another renderer's resource budget or shader validation settings.
static TUNED: LazyLock<Mutex<HashMap<CacheKey, Options>>> = LazyLock::new(Mutex::default);

impl WgpuSr {
    pub(super) fn start_tuning(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        network: &Arc<Network>,
        key: Key,
    ) {
        let profile = Profile::new(key);
        if self.tune_key == Some(profile) {
            return;
        }
        let task = Tuner {
            adapter: self.adapter.clone(),
            device: device.clone(),
            queue: queue.clone(),
            mode: self.mode,
            network: network.clone(),
            config: self.base_config,
            key,
        };
        self.tune_key = Some(profile);
        self.tuning = self
            .compiler
            .submit(move |cancel| task.run(profile, cancel))
            .ok();
    }
}

struct Tuner {
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    mode: LumaUpscalerMode,
    network: Arc<Network>,
    config: Config,
    key: Key,
}

impl Tuner {
    fn run(self, profile: Profile, cancel: &Cancellation) -> Option<TuneResult> {
        let cache_key = CacheKey {
            adapter: self.adapter.get_info(),
            features: self.device.features(),
            limits: self.device.limits(),
            model: self.network.fingerprint,
            profile,
            config: self.config,
        };
        let cached = TUNED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&cache_key)
            .copied();
        let base = Config {
            kernel: self.network.options,
            device_profile: DeviceProfile::Portable,
            ..self.config
        };
        if let Some(kernel) = cached {
            let config = Config { kernel, ..base };
            return self.compile(config, cancel).map(|n| (config, n));
        }
        // Finish compiling before measuring. A failed optional kernel does
        // not remove the working configuration from consideration.
        let mut built = Vec::new();
        for kernel in candidates(base.kernel, &self.network) {
            if cancel.cancelled() {
                return None;
            }
            let config = Config { kernel, ..base };
            if let Some(network) = self.compile(config, cancel) {
                built.push((config, network));
            }
        }
        let _lock = BenchmarkLock::acquire(
            std::env::var_os("ERIKA_WGPU_SR_TUNE_LOCK").map(PathBuf::from),
            cancel,
        )?;
        let view = self.sample(profile, cancel)?;
        let mut timestamps = Timestamps::new(&self.device);
        let mut best = None;
        let mut best_ms = f64::INFINITY;
        for (config, network) in built {
            if cancel.cancelled() {
                return None;
            }
            match self.measure(config, &network, &view, timestamps.as_ref(), cancel) {
                Some(ms) if ms < best_ms => {
                    best_ms = ms;
                    best = Some((config, network));
                }
                Some(_) => {}
                None if cancel.cancelled() => return None,
                // A failed map or timeout may leave a readback in flight.
                None => timestamps = Timestamps::new(&self.device),
            }
        }
        let (config, network) = best?;
        if cancel.cancelled() {
            return None;
        }
        let mut cache = TUNED.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= 64 {
            cache.clear();
        }
        cache.insert(cache_key, config.kernel);
        Some((config, network))
    }

    fn compile(&self, config: Config, cancel: &Cancellation) -> Option<Arc<Network>> {
        if config.kernel == self.network.options {
            return Some(self.network.clone());
        }
        Network::build(
            &self.device,
            self.network.model.clone(),
            config,
            cancel,
            Some(self.network.fingerprint),
        )
        .ok()
        .map(Arc::new)
    }

    fn sample(&self, profile: Profile, cancel: &Cancellation) -> Option<wgpu::TextureView> {
        let format = profile.format;
        let width = self.key.width;
        let height = self.key.height;
        let bpp = format.block_copy_size(None)?;
        let stride = width.checked_mul(bpp)?;
        let nbytes = usize::try_from(u64::from(stride) * u64::from(height)).ok()?;
        if nbytes > 128 << 20 || cancel.cancelled() {
            return None;
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(nbytes).ok()?;
        bytes.resize(nbytes, 0u8);
        for (i, row) in bytes.chunks_exact_mut(stride as usize).enumerate() {
            if cancel.cancelled() {
                return None;
            }
            for (j, pixel) in row.chunks_exact_mut(bpp as usize).enumerate() {
                let index = i * width as usize + j;
                pixel.fill((index ^ i.wrapping_mul(37)) as u8);
                if bpp == 4 {
                    pixel[3] = 255;
                }
            }
        }
        let source = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("SR tuning input"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        self.queue.write_texture(
            source.as_image_copy(),
            &bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: Some(height),
            },
            source.size(),
        );
        Some(source.create_view(&Default::default()))
    }

    fn measure(
        &self,
        mut config: Config,
        network: &Arc<Network>,
        view: &wgpu::TextureView,
        timestamps: Option<&Timestamps>,
        cancel: &Cancellation,
    ) -> Option<f64> {
        config.autotune = false;
        let mut sr = WgpuSr::new_with_config(&self.adapter, &self.device, config);
        sr.mode = self.mode;
        sr.status = Status::Scalar;
        sr.network = Some(network.clone());
        sr.timestamps = timestamps.map(|t| t.queries.clone());
        let key = self.key;
        let input = match key.kind {
            InputKind::NonlinearRgb => Input::NonlinearRgb {
                view,
                luma_coefficients: key.luma,
            },
            InputKind::PlanarLuma => Input::PlanarLuma {
                view,
                p010_le_bytes: key.luma[1] > 0.0,
            },
        };
        let mut times = [0.0; 3];
        for frame in 0..=times.len() {
            if cancel.cancelled() {
                return None;
            }
            let mut encoder = self.device.create_command_encoder(&Default::default());
            let start = Instant::now();
            let out = sr
                .encode(
                    &self.device,
                    &self.queue,
                    &mut encoder,
                    input,
                    key.width,
                    key.height,
                    key.target,
                    key.range,
                    None,
                )
                .ok()??;
            if let Some(t) = timestamps {
                encoder.resolve_query_set(&t.queries, 0..2, &t.resolve, 0);
                encoder.copy_buffer_to_buffer(&t.resolve, 0, &t.read, 0, 16);
            }
            if cancel.cancelled() {
                return None;
            }
            let submission = self.queue.submit([encoder.finish()]);
            sr.commit_encoded_output(&out).ok()?;
            let ms = if let Some(t) = timestamps {
                t.elapsed_ms(&self.device, &self.queue, submission, cancel)?
            } else {
                wait_for_submission(&self.device, submission, cancel)?;
                start.elapsed().as_secs_f64() * 1e3
            };
            if frame > 0 {
                times[frame - 1] = ms;
            }
        }
        times.sort_by(f64::total_cmp);
        Some(times[1])
    }
}

// The trial queue can share a device with presentation. Wait only for this
// trial, with regular cancellation checks even if the GPU stops progressing.
fn wait_for_submission(
    device: &wgpu::Device,
    submission: wgpu::SubmissionIndex,
    cancel: &Cancellation,
) -> Option<()> {
    let start = Instant::now();
    while !cancel.cancelled() && start.elapsed() < Duration::from_secs(5) {
        match device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission.clone()),
            timeout: Some(Duration::from_millis(50)),
        }) {
            Ok(_) => return Some(()),
            Err(wgpu::PollError::Timeout) => continue,
            Err(_) => return None,
        }
    }
    None
}

struct Timestamps {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    read: wgpu::Buffer,
}

impl Timestamps {
    fn new(device: &wgpu::Device) -> Option<Self> {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        Some(Self {
            queries: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("SR tune timestamps"),
                ty: wgpu::QueryType::Timestamp,
                count: 2,
            }),
            resolve: device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: 256,
                usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            }),
            read: device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: 16,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }),
        })
    }

    fn elapsed_ms(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        submission: wgpu::SubmissionIndex,
        cancel: &Cancellation,
    ) -> Option<f64> {
        let (tx, rx) = mpsc::channel();
        self.read
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |r| {
                let _ = tx.send(r);
            });
        wait_for_submission(device, submission, cancel)?;
        rx.recv_timeout(Duration::from_millis(100)).ok()?.ok()?;
        let timestamps = {
            let bytes = self.read.slice(..).get_mapped_range();
            bytes.first_chunk::<16>().copied()
        };
        self.read.unmap();
        let bytes = timestamps?;
        let t0 = u64::from_le_bytes(*bytes.first_chunk()?);
        let t1 = u64::from_le_bytes(*bytes.last_chunk()?);
        Some(t1.saturating_sub(t0) as f64 * f64::from(queue.get_timestamp_period()) / 1e6)
    }
}

// Used only to serialize external benchmark runs when explicitly requested.
struct BenchmarkLock(Option<PathBuf>);

impl BenchmarkLock {
    fn acquire(path: Option<PathBuf>, cancel: &Cancellation) -> Option<Self> {
        if let Some(p) = &path {
            let deadline = Instant::now() + Duration::from_secs(120);
            while !cancel.cancelled() {
                match std::fs::create_dir(p) {
                    Ok(()) => return Some(Self(path)),
                    Err(e)
                        if e.kind() == std::io::ErrorKind::AlreadyExists
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => return None,
                }
            }
            return None;
        }
        Some(Self(None))
    }
}

impl Drop for BenchmarkLock {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_dir(path);
        }
    }
}

fn candidates(base: Options, network: &Network) -> Vec<Options> {
    let mut choices = vec![base];
    let mut add = |option| {
        if !choices.contains(&option) {
            choices.push(option);
        }
    };
    let Some(model) = network.model.as_ref() else {
        add(Options {
            fsr_group: [8, 8],
            ..base
        });
        return choices;
    };
    add(Options {
        output_block: 16,
        unroll: !base.unroll,
        register_blocking: false,
        pixels: if base.register_blocking {
            1
        } else {
            base.pixels
        },
        ..base
    });
    add(Options {
        half: !base.half,
        half_products: !base.half_products,
        fusion: false,
        ..base
    });
    add(Options {
        fusion_max_channels: 8,
        fusion_depth: 2,
        group: [16, 8],
        ..base
    });
    add(Options {
        weights_half: !base.weights_half,
        ..base
    });
    if model.tensors.iter().all(|&c| c <= 4) {
        add(Options {
            fusion: false,
            pixels: 2,
            register_blocking: true,
            ..base
        });
    }
    if base.cooperative {
        add(Options {
            cooperative: false,
            ..base
        });
    }
    choices
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tuning_profile_distinguishes_storage_and_range_but_reuses_nearby_sizes() {
        let mut key = Key {
            width: 1920,
            height: 1080,
            target: [3840, 2160],
            token: Some(1),
            range: LumaRange::Limited,
            kind: InputKind::PlanarLuma,
            format: wgpu::TextureFormat::R8Unorm,
            luma: [1.0, 0.0, 0.0],
        };
        let luma = Profile::new(key);
        key.token = Some(2);
        key.target = [3839, 2159];
        assert_eq!(Profile::new(key), luma);
        key.range = LumaRange::Full;
        assert_ne!(Profile::new(key), luma);
        key.range = LumaRange::Limited;
        key.format = wgpu::TextureFormat::R16Unorm;
        let native = Profile::new(key);
        assert_ne!(native, luma);
        key.format = wgpu::TextureFormat::Rg8Unorm;
        key.luma = [1.0 / 257.0, 256.0 / 257.0, 0.0];
        let packed = Profile::new(key);
        assert_ne!(packed, native);
        assert_ne!(packed, luma);
        key.kind = InputKind::NonlinearRgb;
        assert_eq!(Profile::new(key).format, wgpu::TextureFormat::Rgba8Unorm);
    }

    #[test]
    fn cancelling_a_waiting_tuner_preserves_the_existing_lock() {
        use crate::renderer::build_worker::BuildWorker;
        let dir = std::env::temp_dir().join(format!("erika-tuner-{}", std::process::id()));
        let cancel = Cancellation::default();
        let owner = BenchmarkLock::acquire(Some(dir.clone()), &cancel).unwrap();
        let mut worker = BuildWorker::new("test-sr-tune");
        let (started, active) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        let path = dir.clone();
        let _job = worker
            .submit(move |cancel| {
                started.send(()).unwrap();
                let lock = BenchmarkLock::acquire(Some(path), cancel);
                done.send(lock.is_none() && cancel.cancelled()).unwrap();
            })
            .unwrap();
        active.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(worker);
        assert_eq!(finished.try_recv(), Ok(true));
        assert!(dir.is_dir());
        drop(owner);
        assert!(!dir.exists());
    }
}
