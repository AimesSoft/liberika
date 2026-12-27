#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayHdrCapabilities {
    pub supports_edr: bool,
    pub maximum_potential_edr_headroom: f64,
}

impl Default for DisplayHdrCapabilities {
    fn default() -> Self {
        Self {
            supports_edr: false,
            maximum_potential_edr_headroom: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppleDecodeBackend {
    VideoToolbox,
    Software,
}

#[cfg(any(target_os = "ios", target_os = "tvos"))]
pub mod iosaudio {
    use std::ffi::c_void;
    use std::ptr::{self, NonNull};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    };
    use std::time::Duration;

    use thiserror::Error;

    use crate::audio::{
        AudioClockSnapshot, AudioOutputBackend, AudioOutputState, AudioPushResult, AudioRingBuffer,
        AudioRingBufferConfig, AudioRingBufferStats, AudioTempoStage, apply_volume_ramp,
        normalize_volume,
    };
    use crate::ffmpeg::{PcmAudioFrame, PcmFormat, PcmSampleFormat};

    type OSStatus = i32;
    type UInt32 = u32;
    type Float64 = f64;
    type Boolean = u8;
    type AudioQueueRef = *mut c_void;
    type AudioQueueBufferRef = *mut AudioQueueBuffer;
    type CFRunLoopRef = *const c_void;
    type CFStringRef = *const c_void;

    const NO_ERR: OSStatus = 0;
    const BUFFER_COUNT: usize = 3;
    const BUFFER_MILLIS: u32 = 20;
    const K_AUDIO_FORMAT_LINEAR_PCM: UInt32 = 0x6c70_636d;
    const K_AUDIO_FORMAT_FLAG_IS_FLOAT: UInt32 = 1 << 0;
    const K_AUDIO_FORMAT_FLAG_IS_PACKED: UInt32 = 1 << 3;

    #[repr(C)]
    struct AudioStreamBasicDescription {
        sample_rate: Float64,
        format_id: UInt32,
        format_flags: UInt32,
        bytes_per_packet: UInt32,
        frames_per_packet: UInt32,
        bytes_per_frame: UInt32,
        channels_per_frame: UInt32,
        bits_per_channel: UInt32,
        reserved: UInt32,
    }

    #[repr(C)]
    struct AudioQueueBuffer {
        audio_data_bytes_capacity: UInt32,
        audio_data: *mut c_void,
        audio_data_byte_size: UInt32,
        user_data: *mut c_void,
        packet_description_capacity: UInt32,
        packet_descriptions: *mut c_void,
        packet_description_count: UInt32,
    }

    type AudioQueueOutputCallback = unsafe extern "C" fn(
        user_data: *mut c_void,
        queue: AudioQueueRef,
        buffer: AudioQueueBufferRef,
    );

    #[link(name = "AudioToolbox", kind = "framework")]
    unsafe extern "C" {
        fn AudioQueueNewOutput(
            format: *const AudioStreamBasicDescription,
            callback: AudioQueueOutputCallback,
            user_data: *mut c_void,
            run_loop: CFRunLoopRef,
            run_loop_mode: CFStringRef,
            flags: UInt32,
            out_queue: *mut AudioQueueRef,
        ) -> OSStatus;
        fn AudioQueueAllocateBuffer(
            queue: AudioQueueRef,
            buffer_byte_size: UInt32,
            out_buffer: *mut AudioQueueBufferRef,
        ) -> OSStatus;
        fn AudioQueueEnqueueBuffer(
            queue: AudioQueueRef,
            buffer: AudioQueueBufferRef,
            packet_description_count: UInt32,
            packet_descriptions: *const c_void,
        ) -> OSStatus;
        fn AudioQueueStart(queue: AudioQueueRef, start_time: *const c_void) -> OSStatus;
        fn AudioQueuePause(queue: AudioQueueRef) -> OSStatus;
        fn AudioQueueDispose(queue: AudioQueueRef, immediate: Boolean) -> OSStatus;
    }

    #[derive(Debug, Error)]
    pub enum IosAudioQueueOutputError {
        #[error("audio error: {0}")]
        Audio(#[from] crate::audio::AudioError),
        #[error("AudioQueue {operation} failed with OSStatus {status}")]
        AudioQueue {
            operation: &'static str,
            status: OSStatus,
        },
        #[error("AudioQueue output buffer is not configured")]
        NotConfigured,
        #[error("AudioQueue output lock was poisoned")]
        LockPoisoned,
    }

    pub type Result<T> = std::result::Result<T, IosAudioQueueOutputError>;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct IosAudioQueueOutputConfig {
        pub ring_buffer: AudioRingBufferConfig,
    }

    impl Default for IosAudioQueueOutputConfig {
        fn default() -> Self {
            Self {
                ring_buffer: AudioRingBufferConfig {
                    capacity_frames: 192_000,
                    drop_oldest_on_overflow: true,
                },
            }
        }
    }

    struct CallbackState {
        buffer: Arc<Mutex<AudioRingBuffer>>,
        volume: Arc<AtomicU32>,
        // Gain the previous callback ended on; only the serialized AudioQueue
        // callback reads and writes it, so Relaxed ordering suffices.
        last_applied_volume: AtomicU32,
        // AudioQueue keeps these buffers in flight after the ring has handed
        // them to the platform. The presenter includes their duration in a
        // playback-rate transition bridge.
        in_flight_buffers: AtomicU32,
        buffer_duration: Duration,
        channels: usize,
    }

    pub struct IosAudioQueueOutput {
        state: AudioOutputState,
        format: Option<PcmFormat>,
        queue: Option<AudioQueueRef>,
        buffers: Vec<AudioQueueBufferRef>,
        callback_state: Option<NonNull<CallbackState>>,
        buffer: Arc<Mutex<AudioRingBuffer>>,
        tempo: AudioTempoStage,
        volume: Arc<AtomicU32>,
    }

    impl IosAudioQueueOutput {
        pub fn new(config: IosAudioQueueOutputConfig) -> Self {
            Self {
                state: AudioOutputState::Stopped,
                format: None,
                queue: None,
                buffers: Vec::new(),
                callback_state: None,
                buffer: Arc::new(Mutex::new(AudioRingBuffer::new(config.ring_buffer))),
                tempo: AudioTempoStage::new(),
                volume: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            }
        }

        pub fn configure(&mut self, format: PcmFormat) -> Result<()> {
            self.dispose_queue(true)?;
            self.tempo.reset();
            configure_buffer(&self.buffer, format)?;
            let description = audio_stream_description(format);
            let buffer_frames = audio_queue_buffer_frames(format);
            let state = Box::new(CallbackState {
                buffer: Arc::clone(&self.buffer),
                volume: Arc::clone(&self.volume),
                last_applied_volume: AtomicU32::new(self.volume.load(Ordering::Relaxed)),
                in_flight_buffers: AtomicU32::new(0),
                buffer_duration: Duration::from_secs_f64(
                    buffer_frames as f64 / format.sample_rate.max(1) as f64,
                ),
                channels: format.channels.max(1) as usize,
            });
            let state = NonNull::new(Box::into_raw(state)).expect("Box::into_raw is non-null");
            let mut queue: AudioQueueRef = ptr::null_mut();
            check_status(
                unsafe {
                    AudioQueueNewOutput(
                        &description,
                        audio_queue_output_callback,
                        state.as_ptr().cast(),
                        ptr::null(),
                        ptr::null(),
                        0,
                        &mut queue,
                    )
                },
                "AudioQueueNewOutput",
            )?;
            if queue.is_null() {
                unsafe { drop(Box::from_raw(state.as_ptr())) };
                return Err(IosAudioQueueOutputError::NotConfigured);
            }

            let buffer_byte_size = audio_queue_buffer_size(format);
            let mut buffers = Vec::with_capacity(BUFFER_COUNT);
            for _ in 0..BUFFER_COUNT {
                let mut audio_buffer: AudioQueueBufferRef = ptr::null_mut();
                if let Err(error) = check_status(
                    unsafe { AudioQueueAllocateBuffer(queue, buffer_byte_size, &mut audio_buffer) },
                    "AudioQueueAllocateBuffer",
                ) {
                    unsafe {
                        let _ = AudioQueueDispose(queue, true as Boolean);
                        drop(Box::from_raw(state.as_ptr()));
                    }
                    return Err(error);
                }
                buffers.push(audio_buffer);
            }

            self.queue = Some(queue);
            self.buffers = buffers;
            self.callback_state = Some(state);
            self.format = Some(format);
            self.state = AudioOutputState::Stopped;
            Ok(())
        }

        pub fn set_volume(&mut self, volume: f32) {
            self.volume
                .store(normalize_volume(volume).to_bits(), Ordering::Relaxed);
        }

        pub fn volume(&self) -> f32 {
            f32::from_bits(self.volume.load(Ordering::Relaxed))
        }

        pub fn start(&mut self) -> Result<()> {
            let queue = self.queue.ok_or(IosAudioQueueOutputError::NotConfigured)?;
            if self.state != AudioOutputState::Paused {
                let state = self
                    .callback_state
                    .ok_or(IosAudioQueueOutputError::NotConfigured)?;
                for &buffer in &self.buffers {
                    // SAFETY: the callback state stays alive until dispose_queue.
                    fill_audio_queue_buffer(queue, buffer, unsafe { state.as_ref() })?;
                }
            }
            check_status(
                unsafe { AudioQueueStart(queue, ptr::null()) },
                "AudioQueueStart",
            )?;
            self.state = AudioOutputState::Playing;
            Ok(())
        }

        pub fn pause(&mut self) -> Result<()> {
            if let Some(queue) = self.queue {
                check_status(unsafe { AudioQueuePause(queue) }, "AudioQueuePause")?;
            }
            self.state = AudioOutputState::Paused;
            Ok(())
        }

        pub fn stop(&mut self) -> Result<()> {
            self.dispose_queue(true)?;
            self.tempo.reset();
            clear_buffer(&self.buffer)?;
            self.format = None;
            self.state = AudioOutputState::Stopped;
            Ok(())
        }

        pub fn set_playback_rate(&mut self, rate: f64) {
            self.tempo.set_playback_rate(rate);
            if let Ok(mut buffer) = self.buffer.lock() {
                buffer.set_playback_rate(rate);
            }
        }

        pub fn can_accept_audio_frame(&self) -> bool {
            self.buffer.lock().is_ok_and(|ring| ring.can_accept_frame())
        }

        pub fn push(&mut self, frame: PcmAudioFrame) -> Result<AudioPushResult> {
            let prepared = self.tempo.process(frame);
            let mut buffer = self
                .buffer
                .lock()
                .map_err(|_| IosAudioQueueOutputError::LockPoisoned)?;
            Ok(buffer.push_prepared_frame(prepared)?)
        }

        pub fn state(&self) -> AudioOutputState {
            self.state
        }

        pub fn stats(&self) -> Result<AudioRingBufferStats> {
            let buffer = self
                .buffer
                .lock()
                .map_err(|_| IosAudioQueueOutputError::LockPoisoned)?;
            Ok(buffer.stats())
        }

        pub fn clock_snapshot(&self) -> Result<AudioClockSnapshot> {
            let buffer = self
                .buffer
                .lock()
                .map_err(|_| IosAudioQueueOutputError::LockPoisoned)?;
            Ok(buffer.clock_snapshot())
        }

        pub fn queued_output_duration(&self) -> Duration {
            let in_flight = self
                .callback_state
                .map(|state| unsafe {
                    let state = state.as_ref();
                    state
                        .buffer_duration
                        .saturating_mul(state.in_flight_buffers.load(Ordering::Acquire))
                })
                .unwrap_or(Duration::ZERO);
            in_flight
        }

        fn dispose_queue(&mut self, immediate: bool) -> Result<()> {
            if let Some(queue) = self.queue.take() {
                let status = unsafe { AudioQueueDispose(queue, immediate as Boolean) };
                self.buffers.clear();
                if let Some(state) = self.callback_state.take() {
                    unsafe { drop(Box::from_raw(state.as_ptr())) };
                }
                check_status(status, "AudioQueueDispose")?;
            }
            Ok(())
        }
    }

    impl Default for IosAudioQueueOutput {
        fn default() -> Self {
            Self::new(IosAudioQueueOutputConfig::default())
        }
    }

    impl Drop for IosAudioQueueOutput {
        fn drop(&mut self) {
            let _ = self.dispose_queue(true);
        }
    }

    impl AudioOutputBackend for IosAudioQueueOutput {
        fn configure(&mut self, format: PcmFormat) -> crate::audio::Result<()> {
            IosAudioQueueOutput::configure(self, format)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn start(&mut self) -> crate::audio::Result<()> {
            IosAudioQueueOutput::start(self)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn pause(&mut self) -> crate::audio::Result<()> {
            IosAudioQueueOutput::pause(self)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn stop(&mut self) -> crate::audio::Result<()> {
            IosAudioQueueOutput::stop(self)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn set_volume(&mut self, volume: f32) {
            IosAudioQueueOutput::set_volume(self, volume);
        }

        fn volume(&self) -> f32 {
            IosAudioQueueOutput::volume(self)
        }

        fn set_playback_rate(&mut self, rate: f64) {
            IosAudioQueueOutput::set_playback_rate(self, rate);
        }

        fn can_accept_audio_frame(&self) -> bool {
            IosAudioQueueOutput::can_accept_audio_frame(self)
        }

        fn finish_input(&mut self) -> crate::audio::Result<()> {
            if let Some(tail) = self.tempo.finish() {
                self.buffer
                    .lock()
                    .map_err(|_| {
                        crate::audio::AudioError::Backend("audio ring lock poisoned".into())
                    })?
                    .push_prepared_frame(tail)?;
            }
            Ok(())
        }

        fn push(&mut self, frame: PcmAudioFrame) -> crate::audio::Result<AudioPushResult> {
            IosAudioQueueOutput::push(self, frame)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn state(&self) -> AudioOutputState {
            self.state()
        }

        fn stats(&self) -> AudioRingBufferStats {
            self.stats().unwrap_or_default()
        }

        fn clock_snapshot(&self) -> Option<AudioClockSnapshot> {
            self.clock_snapshot().ok()
        }

        fn queued_output_duration(&self) -> Duration {
            IosAudioQueueOutput::queued_output_duration(self)
        }
    }

    unsafe extern "C" fn audio_queue_output_callback(
        user_data: *mut c_void,
        queue: AudioQueueRef,
        audio_buffer: AudioQueueBufferRef,
    ) {
        if user_data.is_null() || queue.is_null() || audio_buffer.is_null() {
            return;
        }
        let state = unsafe { &*(user_data as *const CallbackState) };
        let _ =
            state
                .in_flight_buffers
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                    count.checked_sub(1)
                });
        let _ = fill_audio_queue_buffer(queue, audio_buffer, state);
    }

    fn fill_audio_queue_buffer(
        queue: AudioQueueRef,
        audio_buffer: AudioQueueBufferRef,
        state: &CallbackState,
    ) -> Result<()> {
        if queue.is_null() || audio_buffer.is_null() {
            return Err(IosAudioQueueOutputError::NotConfigured);
        }
        let buffer = unsafe { &mut *audio_buffer };
        let sample_count = (buffer.audio_data_bytes_capacity as usize) / std::mem::size_of::<f32>();
        if buffer.audio_data.is_null() || sample_count == 0 {
            buffer.audio_data_byte_size = 0;
            return Ok(());
        }
        // SAFETY: AudioQueue lends this buffer exclusively for filling
        // until it is re-enqueued below. A failed read leaves silence.
        let samples =
            unsafe { crate::audio::device_buffer(buffer.audio_data.cast::<f32>(), sample_count) };
        let audible_frames = state
            .buffer
            .lock()
            .ok()
            .and_then(|mut ring| ring.read_interleaved(samples).ok())
            .map_or(0, |read| read.frames);
        // Ramp from the gain the previous buffer ended on so an atomic volume
        // step never lands as an audible discontinuity (zipper noise). Only the
        // frames the ring actually supplied advance the ramp.
        let from = f32::from_bits(state.last_applied_volume.load(Ordering::Relaxed));
        let to = f32::from_bits(state.volume.load(Ordering::Relaxed));
        let reached = apply_volume_ramp(samples, state.channels, from, to, audible_frames);
        state
            .last_applied_volume
            .store(reached.to_bits(), Ordering::Relaxed);
        buffer.audio_data_byte_size = std::mem::size_of_val(samples) as u32;
        state.in_flight_buffers.fetch_add(1, Ordering::AcqRel);
        let result = check_status(
            unsafe { AudioQueueEnqueueBuffer(queue, audio_buffer, 0, ptr::null()) },
            "AudioQueueEnqueueBuffer",
        );
        if result.is_err() {
            let _ = state.in_flight_buffers.fetch_update(
                Ordering::AcqRel,
                Ordering::Acquire,
                |count| count.checked_sub(1),
            );
        }
        result
    }

    fn audio_stream_description(format: PcmFormat) -> AudioStreamBasicDescription {
        match format.sample_format {
            PcmSampleFormat::F32Interleaved => {
                let channels = format.channels.max(1);
                let bytes_per_frame = channels * std::mem::size_of::<f32>() as u32;
                AudioStreamBasicDescription {
                    sample_rate: format.sample_rate.max(1) as f64,
                    format_id: K_AUDIO_FORMAT_LINEAR_PCM,
                    format_flags: K_AUDIO_FORMAT_FLAG_IS_FLOAT | K_AUDIO_FORMAT_FLAG_IS_PACKED,
                    bytes_per_packet: bytes_per_frame,
                    frames_per_packet: 1,
                    bytes_per_frame,
                    channels_per_frame: channels,
                    bits_per_channel: 32,
                    reserved: 0,
                }
            }
        }
    }

    fn audio_queue_buffer_frames(format: PcmFormat) -> usize {
        ((format.sample_rate.max(1) as u64 * BUFFER_MILLIS as u64) / 1_000).clamp(256, 4_096)
            as usize
    }

    fn audio_queue_buffer_size(format: PcmFormat) -> UInt32 {
        let channels = format.channels.max(1) as usize;
        let frames = audio_queue_buffer_frames(format);
        (frames * channels * std::mem::size_of::<f32>()).min(UInt32::MAX as usize) as UInt32
    }

    fn configure_buffer(buffer: &Arc<Mutex<AudioRingBuffer>>, format: PcmFormat) -> Result<()> {
        let mut buffer = buffer
            .lock()
            .map_err(|_| IosAudioQueueOutputError::LockPoisoned)?;
        Ok(buffer.configure(format)?)
    }

    fn clear_buffer(buffer: &Arc<Mutex<AudioRingBuffer>>) -> Result<()> {
        let mut buffer = buffer
            .lock()
            .map_err(|_| IosAudioQueueOutputError::LockPoisoned)?;
        buffer.clear();
        Ok(())
    }

    fn check_status(status: OSStatus, operation: &'static str) -> Result<()> {
        if status == NO_ERR {
            Ok(())
        } else {
            Err(IosAudioQueueOutputError::AudioQueue { operation, status })
        }
    }
}

#[cfg(target_os = "macos")]
pub mod coreaudio {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
    };

    use coreaudio::audio_unit::audio_format::{AudioTimeStampFlags, LinearPcmFlags};
    use coreaudio::audio_unit::render_callback::{self, data};
    use coreaudio::audio_unit::{AudioUnit, Element, IOType, SampleFormat, Scope, StreamFormat};
    use std::time::Duration;
    use thiserror::Error;

    use crate::audio::{
        AudioClockSnapshot, AudioOutputBackend, AudioOutputState, AudioPushResult, AudioReadResult,
        AudioRingBuffer, AudioRingBufferConfig, AudioRingBufferStats, AudioTempoStage,
        apply_volume_ramp, normalize_volume,
    };
    use crate::ffmpeg::{PcmAudioFrame, PcmFormat, PcmSampleFormat};

    #[derive(Debug, Error)]
    pub enum CoreAudioOutputError {
        #[error("audio error: {0}")]
        Audio(#[from] crate::audio::AudioError),
        #[error("CoreAudio error: {0:?}")]
        CoreAudio(#[from] coreaudio::Error),
        #[error("CoreAudio output buffer is not configured")]
        NotConfigured,
        #[error("CoreAudio output lock was poisoned")]
        LockPoisoned,
    }

    pub type Result<T> = std::result::Result<T, CoreAudioOutputError>;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct CoreAudioOutputConfig {
        pub ring_buffer: AudioRingBufferConfig,
    }

    impl Default for CoreAudioOutputConfig {
        fn default() -> Self {
            Self {
                ring_buffer: AudioRingBufferConfig {
                    capacity_frames: 192_000,
                    drop_oldest_on_overflow: true,
                },
            }
        }
    }

    #[link(name = "CoreAudio", kind = "framework")]
    unsafe extern "C" {
        fn AudioGetCurrentHostTime() -> u64;
        fn AudioConvertHostTimeToNanos(ticks: u64) -> u64;
    }

    /// CoreAudio supplies the host time of the first sample to render.
    /// Remember only the end of real PCM so subsequent underflow callbacks
    /// cannot postpone EOF. HostTime.h marks both conversions realtime-safe.
    #[derive(Default)]
    struct RenderDeadline(AtomicU64);

    impl RenderDeadline {
        fn submit(&self, start_ns: u64, frames: usize, rate: u32) {
            if frames == 0 || rate == 0 {
                return;
            }
            let span = (frames as u64).saturating_mul(1_000_000_000) / u64::from(rate);
            self.0
                .store(start_ns.saturating_add(span), Ordering::Release);
        }

        fn remaining(&self, now_ns: u64) -> Duration {
            let nanos = self.0.load(Ordering::Acquire).saturating_sub(now_ns);
            if nanos > 1_000_000_000 {
                return Duration::ZERO;
            }
            Duration::from_nanos(nanos)
        }
    }

    pub struct CoreAudioOutput {
        state: AudioOutputState,
        audio_unit: Option<AudioUnit>,
        buffer: Arc<Mutex<AudioRingBuffer>>,
        tempo: AudioTempoStage,
        volume: Arc<AtomicU32>,
        deadline: Arc<RenderDeadline>,
    }

    impl CoreAudioOutput {
        pub fn new(config: CoreAudioOutputConfig) -> Self {
            Self {
                state: AudioOutputState::Stopped,
                audio_unit: None,
                buffer: Arc::new(Mutex::new(AudioRingBuffer::new(config.ring_buffer))),
                tempo: AudioTempoStage::new(),
                volume: Arc::new(AtomicU32::new(1.0f32.to_bits())),
                deadline: Arc::default(),
            }
        }

        pub fn configure(&mut self, format: PcmFormat) -> Result<()> {
            self.tempo.reset();
            configure_buffer(&self.buffer, format)?;
            let mut audio_unit = AudioUnit::new_uninitialized(IOType::DefaultOutput)?;
            audio_unit.set_stream_format(
                coreaudio_stream_format(format),
                Scope::Input,
                Element::Output,
            )?;
            let deadline = Arc::default();
            install_render_callback(
                &mut audio_unit,
                Arc::clone(&self.buffer),
                Arc::clone(&self.volume),
                format,
                Arc::clone(&deadline),
            )?;
            audio_unit.initialize()?;
            self.audio_unit = Some(audio_unit);
            self.deadline = deadline;
            Ok(())
        }

        pub fn set_volume(&mut self, volume: f32) {
            self.volume
                .store(normalize_volume(volume).to_bits(), Ordering::Relaxed);
        }

        pub fn volume(&self) -> f32 {
            f32::from_bits(self.volume.load(Ordering::Relaxed))
        }

        pub fn start(&mut self) -> Result<()> {
            let Some(audio_unit) = &mut self.audio_unit else {
                return Err(CoreAudioOutputError::NotConfigured);
            };
            audio_unit.start()?;
            self.state = AudioOutputState::Playing;
            Ok(())
        }

        pub fn pause(&mut self) -> Result<()> {
            if let Some(audio_unit) = &mut self.audio_unit {
                audio_unit.stop()?;
            }
            self.state = AudioOutputState::Paused;
            Ok(())
        }

        pub fn stop(&mut self) -> Result<()> {
            if let Some(audio_unit) = &mut self.audio_unit {
                audio_unit.stop()?;
            }
            self.tempo.reset();
            clear_buffer(&self.buffer)?;
            self.state = AudioOutputState::Stopped;
            Ok(())
        }

        pub fn set_playback_rate(&mut self, rate: f64) {
            self.tempo.set_playback_rate(rate);
            if let Ok(mut buffer) = self.buffer.lock() {
                buffer.set_playback_rate(rate);
            }
        }

        pub fn can_accept_audio_frame(&self) -> bool {
            self.buffer.lock().is_ok_and(|ring| ring.can_accept_frame())
        }

        pub fn push(&mut self, frame: PcmAudioFrame) -> Result<AudioPushResult> {
            let prepared = self.tempo.process(frame);
            let mut buffer = self
                .buffer
                .lock()
                .map_err(|_| CoreAudioOutputError::LockPoisoned)?;
            Ok(buffer.push_prepared_frame(prepared)?)
        }

        pub fn read_for_test(&mut self, output: &mut [f32]) -> Result<AudioReadResult> {
            let mut buffer = self
                .buffer
                .lock()
                .map_err(|_| CoreAudioOutputError::LockPoisoned)?;
            Ok(buffer.read_interleaved(output)?)
        }

        pub fn state(&self) -> AudioOutputState {
            self.state
        }

        pub fn stats(&self) -> Result<AudioRingBufferStats> {
            let buffer = self
                .buffer
                .lock()
                .map_err(|_| CoreAudioOutputError::LockPoisoned)?;
            Ok(buffer.stats())
        }

        pub fn clock_snapshot(&self) -> Result<AudioClockSnapshot> {
            let buffer = self
                .buffer
                .lock()
                .map_err(|_| CoreAudioOutputError::LockPoisoned)?;
            Ok(buffer.clock_snapshot())
        }
    }

    impl Default for CoreAudioOutput {
        fn default() -> Self {
            Self::new(CoreAudioOutputConfig::default())
        }
    }

    impl AudioOutputBackend for CoreAudioOutput {
        fn configure(&mut self, format: PcmFormat) -> crate::audio::Result<()> {
            CoreAudioOutput::configure(self, format)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn start(&mut self) -> crate::audio::Result<()> {
            CoreAudioOutput::start(self)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn pause(&mut self) -> crate::audio::Result<()> {
            CoreAudioOutput::pause(self)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn stop(&mut self) -> crate::audio::Result<()> {
            CoreAudioOutput::stop(self)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn set_volume(&mut self, volume: f32) {
            CoreAudioOutput::set_volume(self, volume);
        }

        fn volume(&self) -> f32 {
            CoreAudioOutput::volume(self)
        }

        fn set_playback_rate(&mut self, rate: f64) {
            CoreAudioOutput::set_playback_rate(self, rate);
        }

        fn can_accept_audio_frame(&self) -> bool {
            CoreAudioOutput::can_accept_audio_frame(self)
        }

        fn finish_input(&mut self) -> crate::audio::Result<()> {
            if let Some(tail) = self.tempo.finish() {
                self.buffer
                    .lock()
                    .map_err(|_| {
                        crate::audio::AudioError::Backend("audio ring lock poisoned".into())
                    })?
                    .push_prepared_frame(tail)?;
            }
            Ok(())
        }

        fn push(&mut self, frame: PcmAudioFrame) -> crate::audio::Result<AudioPushResult> {
            CoreAudioOutput::push(self, frame)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn state(&self) -> AudioOutputState {
            self.state
        }

        fn stats(&self) -> AudioRingBufferStats {
            self.stats().unwrap_or_default()
        }

        fn clock_snapshot(&self) -> Option<AudioClockSnapshot> {
            self.clock_snapshot().ok()
        }

        fn queued_output_duration(&self) -> Duration {
            if self.state != AudioOutputState::Playing {
                return Duration::ZERO;
            }
            let now = unsafe { AudioConvertHostTimeToNanos(AudioGetCurrentHostTime()) };
            self.deadline.remaining(now)
        }
    }

    fn coreaudio_stream_format(format: PcmFormat) -> StreamFormat {
        match format.sample_format {
            PcmSampleFormat::F32Interleaved => StreamFormat {
                sample_rate: format.sample_rate as f64,
                sample_format: SampleFormat::F32,
                flags: LinearPcmFlags::IS_FLOAT | LinearPcmFlags::IS_PACKED,
                channels: format.channels,
            },
        }
    }

    fn install_render_callback(
        audio_unit: &mut AudioUnit,
        buffer: Arc<Mutex<AudioRingBuffer>>,
        volume: Arc<AtomicU32>,
        format: PcmFormat,
        deadline: Arc<RenderDeadline>,
    ) -> Result<()> {
        let channels = format.channels.max(1) as usize;
        type Args = render_callback::Args<data::Interleaved<f32>>;
        // Owned by the render callback closure; CoreAudio serializes calls, so
        // the gain the previous callback ended on needs no synchronization.
        let mut last_applied_volume = f32::from_bits(volume.load(Ordering::Relaxed));
        audio_unit.set_render_callback(move |mut args: Args| {
            let host_time =
                if args.time_stamp.mFlags.0 & AudioTimeStampFlags::HOST_TIME_VALID.bits() != 0 {
                    args.time_stamp.mHostTime
                } else {
                    unsafe { AudioGetCurrentHostTime() }
                };
            let start_ns = unsafe { AudioConvertHostTimeToNanos(host_time) };
            let flags = render_output_buffer(
                &buffer,
                args.data.buffer,
                channels,
                f32::from_bits(volume.load(Ordering::Relaxed)),
                &mut last_applied_volume,
                |frames| deadline.submit(start_ns, frames, format.sample_rate),
            )?;
            args.flags
                .remove(render_callback::ActionFlags::OUTPUT_IS_SILENCE);
            args.flags.insert(flags);
            Ok(())
        })?;
        Ok(())
    }

    fn render_output_buffer(
        buffer: &Mutex<AudioRingBuffer>,
        output: &mut [f32],
        channels: usize,
        target_volume: f32,
        last_applied_volume: &mut f32,
        submitted: impl FnOnce(usize),
    ) -> std::result::Result<render_callback::ActionFlags, ()> {
        let mut ring = buffer.lock().map_err(|_| ())?;
        let read_result = ring.read_interleaved(output).map_err(|_| ())?;
        // Publish before the output owner can observe an empty ring.
        submitted(read_result.frames);
        drop(ring);
        // Only frames supplied by the ring advance the volume ramp.
        *last_applied_volume = apply_volume_ramp(
            output,
            channels,
            *last_applied_volume,
            target_volume,
            read_result.frames,
        );
        // CoreAudio's silence hint describes the entire buffer. A partial
        // underflow still contains valid PCM followed by zero padding; marking
        // it silent lets the mixer discard samples already consumed by the
        // media clock, turning a short underrun into a larger audible gap.
        Ok(if read_result.frames == 0 {
            render_callback::ActionFlags::OUTPUT_IS_SILENCE
        } else {
            render_callback::ActionFlags::empty()
        })
    }

    fn configure_buffer(buffer: &Arc<Mutex<AudioRingBuffer>>, format: PcmFormat) -> Result<()> {
        let mut buffer = buffer
            .lock()
            .map_err(|_| CoreAudioOutputError::LockPoisoned)?;
        Ok(buffer.configure(format)?)
    }

    fn clear_buffer(buffer: &Arc<Mutex<AudioRingBuffer>>) -> Result<()> {
        let mut buffer = buffer
            .lock()
            .map_err(|_| CoreAudioOutputError::LockPoisoned)?;
        buffer.clear();
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::audio::apply_volume;

        #[test]
        fn only_media_frames_extend_the_host_deadline() {
            let end = RenderDeadline::default();
            end.submit(10_000_000, 480, 48_000);
            assert_eq!(end.remaining(5_000_000), Duration::from_millis(15));
            end.submit(20_000_000, 0, 48_000);
            assert_eq!(end.remaining(15_000_000), Duration::from_millis(5));
            assert!(end.remaining(25_000_000).is_zero());
            end.submit(u64::MAX, 1, 48_000);
            assert!(end.remaining(0).is_zero());
        }

        #[test]
        fn callback_preserves_partial_audio_and_recovers_after_underflow() {
            let format = PcmFormat::f32_interleaved(48_000, 2);
            let mut ring = AudioRingBuffer::new(AudioRingBufferConfig::default());
            ring.configure(format).unwrap();
            let frame = PcmAudioFrame {
                format,
                pts: Some(std::time::Duration::ZERO),
                frames: 2,
                samples: vec![0.8, -0.8, 0.4, -0.4],
            };
            ring.push_frame(frame.clone()).unwrap();
            let ring = Mutex::new(ring);
            let mut output = [9.0; 8];
            let mut gain = 1.0;
            let flags =
                render_output_buffer(&ring, &mut output, 2, 1.0, &mut gain, |_| {}).unwrap();
            assert_eq!(output, [0.8, -0.8, 0.4, -0.4, 0.0, 0.0, 0.0, 0.0]);
            assert!(
                !flags.contains(render_callback::ActionFlags::OUTPUT_IS_SILENCE),
                "CoreAudio must process the valid prefix of a partially filled buffer"
            );
            assert_eq!(ring.lock().unwrap().stats().read_frames, 2);
            assert_eq!(ring.lock().unwrap().stats().underflow_frames, 2);

            let flags =
                render_output_buffer(&ring, &mut output, 2, 0.5, &mut gain, |_| {}).unwrap();
            assert_eq!(output, [0.0; 8]);
            assert!(flags.contains(render_callback::ActionFlags::OUTPUT_IS_SILENCE));
            assert_eq!(gain, 1.0, "silence must not consume the gain ramp");

            ring.lock().unwrap().push_frame(frame).unwrap();
            let flags =
                render_output_buffer(&ring, &mut output[..4], 2, 0.5, &mut gain, |_| {}).unwrap();
            assert!(!flags.contains(render_callback::ActionFlags::OUTPUT_IS_SILENCE));
            // Underflow recovery fades in over the 2-frame segment (cosine weights 0.25, 0.75)
            // before the volume ramp (0.75, 0.5) applies: [0.8*0.25*0.75, ..., 0.4*0.75*0.5, ...].
            let expected = [0.15f32, -0.15, 0.15, -0.15];
            for (actual, expected) in output[..4].iter().zip(expected) {
                assert!(
                    (actual - expected).abs() < 1e-6,
                    "expected {expected}, got {actual} in {:?}",
                    &output[..4]
                );
            }
            assert_eq!(gain, 0.5);
        }

        #[test]
        fn volume_is_clamped_and_applied_to_pcm_samples() {
            let mut output = CoreAudioOutput::default();

            assert_eq!(output.volume(), 1.0);
            output.set_volume(0.25);
            assert_eq!(output.volume(), 0.25);
            output.set_volume(-1.0);
            assert_eq!(output.volume(), 0.0);
            output.set_volume(f32::NAN);
            assert_eq!(output.volume(), 1.0);

            let mut samples = [1.0, -0.5, 0.25, 0.0];
            apply_volume(&mut samples, 0.5);
            assert_eq!(samples, [0.5, -0.25, 0.125, 0.0]);
        }

        #[test]
        fn coreaudio_output_enforces_queue_high_water_backpressure() {
            let mut output = CoreAudioOutput::default();
            assert!(output.can_accept_audio_frame());

            let format = PcmFormat::f32_interleaved(48_000, 2);
            output
                .push(PcmAudioFrame {
                    format,
                    pts: Some(std::time::Duration::ZERO),
                    frames: 11_999,
                    samples: vec![0.0; 11_999 * 2],
                })
                .unwrap();
            assert!(output.can_accept_audio_frame());

            output
                .push(PcmAudioFrame {
                    format,
                    pts: Some(std::time::Duration::from_millis(250)),
                    frames: 1,
                    samples: vec![0.0; 2],
                })
                .unwrap();
            assert!(!output.can_accept_audio_frame());

            let mut drain = [0.0f32; 2];
            output.read_for_test(&mut drain).unwrap();
            assert!(output.can_accept_audio_frame());
        }
    }
}
