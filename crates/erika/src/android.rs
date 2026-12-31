use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::OnceLock;

pub(crate) mod mediacodec;

/// An owned reference to an Android `ANativeWindow`.
///
/// Flutter/Java owns the original window. The renderer keeps its own reference so
/// a surface callback can hand control back to the UI thread without invalidating
/// a live Vulkan surface.
pub(crate) struct AndroidNativeWindow {
    raw: NonNull<c_void>,
}

impl AndroidNativeWindow {
    /// Acquires one native reference to `raw`.
    ///
    /// The caller must ensure `raw` points to a live `ANativeWindow` when this
    /// function is called.
    pub(crate) unsafe fn acquire(raw: NonNull<c_void>) -> Self {
        unsafe { ANativeWindow_acquire(raw.as_ptr()) };
        Self { raw }
    }

    pub(crate) fn as_non_null(&self) -> NonNull<c_void> {
        self.raw
    }

    // Resolve the API 28 symbols dynamically. API 26/27 devices can still
    // load the library and render the SDR fallback.
    pub(crate) fn data_space(&self) -> Result<i32, String> {
        let api = native_window_data_space_api()?;
        // SAFETY: the window reference is held for the lifetime of self.
        Ok(unsafe { (api.get)(self.raw.as_ptr()) })
    }

    pub(crate) fn set_data_space(&self, value: i32) -> Result<(), String> {
        let api = native_window_data_space_api()?;
        // SAFETY: the window reference is held for the lifetime of self.
        let result = unsafe { (api.set)(self.raw.as_ptr(), value) };
        if result == 0 {
            Ok(())
        } else {
            Err(format!(
                "ANativeWindow_setBuffersDataSpace(0x{value:08x}) failed with {result}"
            ))
        }
    }
}

/// `android_smpte2086_metadata` (`system/graphics.h`): mastering display
/// primaries (CIE xy), white point and luminance range.
#[repr(C)]
pub(crate) struct Smpte2086Metadata {
    pub(crate) display_primary_red: [f32; 2],
    pub(crate) display_primary_green: [f32; 2],
    pub(crate) display_primary_blue: [f32; 2],
    pub(crate) white_point: [f32; 2],
    pub(crate) max_luminance: f32,
    pub(crate) min_luminance: f32,
}

/// `android_cta861_3_metadata`: content light level metadata.
#[repr(C)]
pub(crate) struct Cta8613Metadata {
    pub(crate) max_content_light_level: f32,
    pub(crate) max_frame_average_light_level: f32,
}

/// Prefix of Android's `struct ANativeWindow` (`system/window.h`), which the
/// NDK does not expose. `android_native_base_t` is followed by the legacy
/// fields and hooks up to `perform`.
#[repr(C)]
struct NativeWindowBase {
    magic: i32,
    version: i32,
    reserved: [*mut c_void; 4],
    inc_ref: usize,
    dec_ref: usize,
}

#[repr(C)]
struct NativeWindowPrefix {
    common: NativeWindowBase,
    flags: u32,
    min_swap_interval: i32,
    max_swap_interval: i32,
    xdpi: f32,
    ydpi: f32,
    oem: [isize; 4],
    set_swap_interval: usize,
    dequeue_buffer_deprecated: usize,
    lock_buffer_deprecated: usize,
    queue_buffer_deprecated: usize,
    query: usize,
    perform: usize,
}

const ANDROID_NATIVE_WINDOW_MAGIC: i32 = 0x5f77_6e64;
const NATIVE_WINDOW_SET_BUFFERS_SMPTE2086_METADATA: i32 = 32;
const NATIVE_WINDOW_SET_BUFFERS_CTA861_3_METADATA: i32 = 33;

impl AndroidNativeWindow {
    /// Publishes static HDR10 metadata on the window without
    /// `VK_EXT_hdr_metadata`.
    ///
    /// The Android Vulkan loader only advertises `VK_EXT_hdr_metadata` when
    /// the `has_HDR_display` board config is true, and rejects device creation
    /// that requests an unadvertised extension. Displays can still report
    /// HDR10 capabilities through the composer while that config is unset, so
    /// use the same hooks the loader's `vkSetHdrMetadataEXT` implementation
    /// calls: `ANativeWindow::perform` with
    /// `NATIVE_WINDOW_SET_BUFFERS_SMPTE2086_METADATA` / `_CTA861_3_METADATA`.
    ///
    /// The legacy `ANativeWindow` layout and the operation codes are a stable
    /// platform ABI; the magic value guards against an unexpected layout.
    pub(crate) fn set_hdr_metadata(
        &self,
        smpte: &Smpte2086Metadata,
        cta: &Cta8613Metadata,
    ) -> Result<(), String> {
        // SAFETY: self.raw holds a live ANativeWindow reference for the
        // duration of this call; the prefix layout matches Android's
        // struct ANativeWindow (verified by the magic check below).
        let prefix = unsafe { &*(self.raw.as_ptr() as *const NativeWindowPrefix) };
        if prefix.common.magic != ANDROID_NATIVE_WINDOW_MAGIC {
            return Err(format!(
                "ANativeWindow magic mismatch: 0x{:08x} (version {})",
                prefix.common.magic, prefix.common.version
            ));
        }
        if prefix.perform == 0 {
            return Err("ANativeWindow perform hook is null".to_string());
        }
        // SAFETY: perform points at Surface::hook_perform for a real
        // ANativeWindow; the varargs follow the system/window.h wrappers.
        let perform: unsafe extern "C" fn(*mut c_void, i32, ...) -> i32 =
            unsafe { std::mem::transmute(prefix.perform) };
        let result = unsafe {
            perform(
                self.raw.as_ptr(),
                NATIVE_WINDOW_SET_BUFFERS_SMPTE2086_METADATA,
                smpte as *const Smpte2086Metadata,
            )
        };
        if result != 0 {
            return Err(format!(
                "ANativeWindow perform(SMPTE2086_METADATA) failed with {result}"
            ));
        }
        let result = unsafe {
            perform(
                self.raw.as_ptr(),
                NATIVE_WINDOW_SET_BUFFERS_CTA861_3_METADATA,
                cta as *const Cta8613Metadata,
            )
        };
        if result != 0 {
            return Err(format!(
                "ANativeWindow perform(CTA861_3_METADATA) failed with {result}"
            ));
        }
        Ok(())
    }
}

type SetBuffersDataSpace = unsafe extern "C" fn(*mut c_void, i32) -> i32;
type GetBuffersDataSpace = unsafe extern "C" fn(*mut c_void) -> i32;

struct NativeWindowDataSpaceApi {
    _library: *mut c_void,
    set: SetBuffersDataSpace,
    get: GetBuffersDataSpace,
}

unsafe impl Send for NativeWindowDataSpaceApi {}
unsafe impl Sync for NativeWindowDataSpaceApi {}

static NATIVE_WINDOW_DATA_SPACE_API: OnceLock<Result<NativeWindowDataSpaceApi, String>> =
    OnceLock::new();

fn native_window_data_space_api() -> Result<&'static NativeWindowDataSpaceApi, String> {
    match NATIVE_WINDOW_DATA_SPACE_API.get_or_init(load_native_window_data_space_api) {
        Ok(api) => Ok(api),
        Err(error) => Err(error.clone()),
    }
}

fn load_native_window_data_space_api() -> Result<NativeWindowDataSpaceApi, String> {
    let library =
        unsafe { libc::dlopen(c"libandroid.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if library.is_null() {
        return Err(
            "native_window_dataspace_api_unavailable: dlopen(libandroid.so) failed".to_string(),
        );
    }

    let set = unsafe { libc::dlsym(library, c"ANativeWindow_setBuffersDataSpace".as_ptr()) };
    let get = unsafe { libc::dlsym(library, c"ANativeWindow_getBuffersDataSpace".as_ptr()) };
    if set.is_null() || get.is_null() {
        // Keep the handle open for process lifetime. Android's loader owns the
        // actual library mapping and another thread may have resolved one symbol.
        return Err(
            "native_window_dataspace_api_unavailable: API 28 ANativeWindow dataspace symbols are missing"
                .to_string(),
        );
    }

    Ok(NativeWindowDataSpaceApi {
        _library: library,
        set: unsafe { std::mem::transmute::<*mut c_void, SetBuffersDataSpace>(set) },
        get: unsafe { std::mem::transmute::<*mut c_void, GetBuffersDataSpace>(get) },
    })
}

impl Clone for AndroidNativeWindow {
    fn clone(&self) -> Self {
        // SAFETY: `self` owns a live reference for the duration of this call.
        unsafe { Self::acquire(self.raw) }
    }
}

impl Drop for AndroidNativeWindow {
    fn drop(&mut self) {
        unsafe { ANativeWindow_release(self.raw.as_ptr()) };
    }
}

#[link(name = "android")]
unsafe extern "C" {
    fn ANativeWindow_acquire(window: *mut c_void);
    fn ANativeWindow_release(window: *mut c_void);
}

pub mod aaudio {
    use std::ffi::{CStr, c_char, c_void};
    use std::ptr::{self, NonNull};
    use std::sync::Arc;

    use thiserror::Error;

    use crate::audio::callback::{CallbackOutput, CallbackState, DeviceStream};
    use crate::audio::{
        AudioClockSnapshot, AudioOutputBackend, AudioOutputRuntimeStats, AudioOutputState,
        AudioPushResult, AudioRingBufferConfig, AudioRingBufferStats, device_buffer,
    };
    use crate::ffmpeg::{PcmAudioFrame, PcmFormat};

    type AAudioResult = i32;
    type AAudioFormat = i32;
    type AAudioDataCallbackResult = i32;

    const AAUDIO_OK: AAudioResult = 0;
    const AAUDIO_ERROR_DISCONNECTED: AAudioResult = -899;
    const AAUDIO_DIRECTION_OUTPUT: i32 = 0;
    const AAUDIO_FORMAT_PCM_FLOAT: AAudioFormat = 2;
    const AAUDIO_SHARING_MODE_SHARED: i32 = 1;
    const AAUDIO_PERFORMANCE_MODE_LOW_LATENCY: i32 = 12;
    const AAUDIO_CALLBACK_RESULT_CONTINUE: AAudioDataCallbackResult = 0;
    const AAUDIO_CALLBACK_RESULT_STOP: AAudioDataCallbackResult = 1;

    #[repr(C)]
    struct AAudioStreamBuilder {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct AAudioStream {
        _private: [u8; 0],
    }

    type AAudioStreamDataCallback = unsafe extern "C" fn(
        stream: *mut AAudioStream,
        user_data: *mut c_void,
        audio_data: *mut c_void,
        num_frames: i32,
    ) -> AAudioDataCallbackResult;

    type AAudioStreamErrorCallback = unsafe extern "C" fn(
        stream: *mut AAudioStream,
        user_data: *mut c_void,
        error: AAudioResult,
    );

    #[link(name = "aaudio")]
    unsafe extern "C" {
        fn AAudio_createStreamBuilder(builder: *mut *mut AAudioStreamBuilder) -> AAudioResult;
        fn AAudioStreamBuilder_delete(builder: *mut AAudioStreamBuilder) -> AAudioResult;
        fn AAudioStreamBuilder_setDirection(builder: *mut AAudioStreamBuilder, direction: i32);
        fn AAudioStreamBuilder_setFormat(builder: *mut AAudioStreamBuilder, format: AAudioFormat);
        fn AAudioStreamBuilder_setSampleRate(builder: *mut AAudioStreamBuilder, sample_rate: i32);
        fn AAudioStreamBuilder_setChannelCount(builder: *mut AAudioStreamBuilder, channels: i32);
        fn AAudioStreamBuilder_setSharingMode(builder: *mut AAudioStreamBuilder, sharing_mode: i32);
        fn AAudioStreamBuilder_setPerformanceMode(
            builder: *mut AAudioStreamBuilder,
            performance_mode: i32,
        );
        fn AAudioStreamBuilder_setDataCallback(
            builder: *mut AAudioStreamBuilder,
            callback: Option<AAudioStreamDataCallback>,
            user_data: *mut c_void,
        );
        fn AAudioStreamBuilder_setErrorCallback(
            builder: *mut AAudioStreamBuilder,
            callback: Option<AAudioStreamErrorCallback>,
            user_data: *mut c_void,
        );
        fn AAudioStreamBuilder_openStream(
            builder: *mut AAudioStreamBuilder,
            stream: *mut *mut AAudioStream,
        ) -> AAudioResult;
        fn AAudioStream_requestStart(stream: *mut AAudioStream) -> AAudioResult;
        fn AAudioStream_requestPause(stream: *mut AAudioStream) -> AAudioResult;
        fn AAudioStream_requestStop(stream: *mut AAudioStream) -> AAudioResult;
        fn AAudioStream_close(stream: *mut AAudioStream) -> AAudioResult;
        fn AAudioStream_getFormat(stream: *mut AAudioStream) -> AAudioFormat;
        fn AAudioStream_getSampleRate(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getChannelCount(stream: *mut AAudioStream) -> i32;
        fn AAudioStream_getFramesWritten(stream: *mut AAudioStream) -> i64;
        fn AAudioStream_getFramesRead(stream: *mut AAudioStream) -> i64;
        fn AAudio_convertResultToText(result: AAudioResult) -> *const c_char;
    }

    #[derive(Debug, Error)]
    pub enum AAudioOutputError {
        #[error("audio error: {0}")]
        Audio(#[from] crate::audio::AudioError),
        #[error("AAudio output is not configured")]
        NotConfigured,
        #[error("AAudio output lock was poisoned")]
        LockPoisoned,
        #[error("unsupported AAudio PCM format: {sample_rate} Hz, {channels} channels")]
        InvalidFormat { sample_rate: u32, channels: u32 },
        #[error("invalid AAudio ring capacity: {capacity_frames} frames x {channels} channels")]
        InvalidRingCapacity {
            capacity_frames: usize,
            channels: usize,
        },
        #[error("AAudio {operation} failed with {result} ({message})")]
        AAudio {
            operation: &'static str,
            result: AAudioResult,
            message: String,
        },
        #[error(
            "AAudio opened {actual_sample_rate} Hz/{actual_channels} ch instead of {requested_sample_rate} Hz/{requested_channels} ch"
        )]
        FormatNegotiation {
            requested_sample_rate: u32,
            requested_channels: u32,
            actual_sample_rate: i32,
            actual_channels: i32,
        },
    }

    pub type Result<T> = std::result::Result<T, AAudioOutputError>;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct AAudioOutputConfig {
        pub ring_buffer: AudioRingBufferConfig,
    }

    struct StreamBuilder(NonNull<AAudioStreamBuilder>);

    impl Drop for StreamBuilder {
        fn drop(&mut self) {
            unsafe {
                let _ = AAudioStreamBuilder_delete(self.0.as_ptr());
            }
        }
    }

    struct StreamHandle {
        raw: NonNull<AAudioStream>,
        _callback: Arc<CallbackState>,
    }

    // AAudio permits stream control from application threads other than its
    // realtime callback. The pointer remains owned until `AAudioStream_close`.
    unsafe impl Send for StreamHandle {}

    impl DeviceStream for StreamHandle {
        type Error = AAudioOutputError;

        const NOT_CONFIGURED: Self::Error = Self::Error::NotConfigured;
        const LOCK_POISONED: Self::Error = Self::Error::LockPoisoned;
        const RECOVERY_EVENT: &'static str = "aaudio_recovery";

        fn invalid_format(format: PcmFormat) -> Self::Error {
            Self::Error::InvalidFormat {
                sample_rate: format.sample_rate,
                channels: format.channels,
            }
        }

        fn invalid_capacity(capacity_frames: usize, channels: usize) -> Self::Error {
            Self::Error::InvalidRingCapacity {
                capacity_frames,
                channels,
            }
        }

        fn result_text(result: i32) -> String {
            result_text(result)
        }

        fn error_code(error: &AAudioOutputError) -> Option<AAudioResult> {
            match error {
                AAudioOutputError::AAudio { result, .. } => Some(*result),
                _ => None,
            }
        }

        fn is_disconnected(error: &AAudioOutputError) -> bool {
            matches!(
                error,
                AAudioOutputError::AAudio {
                    result: AAUDIO_ERROR_DISCONNECTED,
                    ..
                }
            )
        }

        fn request_start(&self) -> Result<()> {
            check_result(
                unsafe { AAudioStream_requestStart(self.raw.as_ptr()) },
                "requestStart",
            )
        }

        fn request_pause(&self) -> Result<()> {
            check_result(
                unsafe { AAudioStream_requestPause(self.raw.as_ptr()) },
                "requestPause",
            )
        }

        fn output_position(&self) -> Option<(i64, i64)> {
            // The control lock keeps the stream alive throughout both queries.
            let read = unsafe { AAudioStream_getFramesRead(self.raw.as_ptr()) };
            let written = unsafe { AAudioStream_getFramesWritten(self.raw.as_ptr()) };
            Some((written, read))
        }

        fn request_stop(&self) -> Result<()> {
            check_result(
                unsafe { AAudioStream_requestStop(self.raw.as_ptr()) },
                "requestStop",
            )
        }
        fn open(format: PcmFormat, callback: Arc<CallbackState>) -> Result<StreamHandle> {
            let mut raw_builder = ptr::null_mut();
            check_result(
                unsafe { AAudio_createStreamBuilder(&mut raw_builder) },
                "createStreamBuilder",
            )?;
            let builder =
                StreamBuilder(NonNull::new(raw_builder).ok_or(AAudioOutputError::NotConfigured)?);
            let user_data = Arc::as_ptr(&callback).cast_mut().cast::<c_void>();
            unsafe {
                AAudioStreamBuilder_setDirection(builder.0.as_ptr(), AAUDIO_DIRECTION_OUTPUT);
                AAudioStreamBuilder_setFormat(builder.0.as_ptr(), AAUDIO_FORMAT_PCM_FLOAT);
                AAudioStreamBuilder_setSampleRate(builder.0.as_ptr(), format.sample_rate as i32);
                AAudioStreamBuilder_setChannelCount(builder.0.as_ptr(), format.channels as i32);
                AAudioStreamBuilder_setSharingMode(builder.0.as_ptr(), AAUDIO_SHARING_MODE_SHARED);
                AAudioStreamBuilder_setPerformanceMode(
                    builder.0.as_ptr(),
                    AAUDIO_PERFORMANCE_MODE_LOW_LATENCY,
                );
                AAudioStreamBuilder_setDataCallback(
                    builder.0.as_ptr(),
                    Some(audio_data_callback),
                    user_data,
                );
                AAudioStreamBuilder_setErrorCallback(
                    builder.0.as_ptr(),
                    Some(audio_error_callback),
                    user_data,
                );
            }

            let mut raw_stream = ptr::null_mut();
            check_result(
                unsafe { AAudioStreamBuilder_openStream(builder.0.as_ptr(), &mut raw_stream) },
                "openStream",
            )?;
            let stream = StreamHandle {
                raw: NonNull::new(raw_stream).ok_or(AAudioOutputError::NotConfigured)?,
                _callback: callback,
            };
            let actual_format = unsafe { AAudioStream_getFormat(stream.raw.as_ptr()) };
            let actual_sample_rate = unsafe { AAudioStream_getSampleRate(stream.raw.as_ptr()) };
            let actual_channels = unsafe { AAudioStream_getChannelCount(stream.raw.as_ptr()) };
            if actual_format != AAUDIO_FORMAT_PCM_FLOAT
                || actual_sample_rate != format.sample_rate as i32
                || actual_channels != format.channels as i32
            {
                return Err(AAudioOutputError::FormatNegotiation {
                    requested_sample_rate: format.sample_rate,
                    requested_channels: format.channels,
                    actual_sample_rate,
                    actual_channels,
                });
            }
            Ok(stream)
        }
    }

    impl Drop for StreamHandle {
        fn drop(&mut self) {
            unsafe {
                let _ = AAudioStream_close(self.raw.as_ptr());
            }
        }
    }

    pub struct AAudioOutput {
        output: CallbackOutput<StreamHandle>,
    }

    impl AAudioOutput {
        pub fn new(config: AAudioOutputConfig) -> Self {
            Self {
                output: CallbackOutput::new(config.ring_buffer),
            }
        }

        pub fn configure(&self, format: PcmFormat) -> Result<()> {
            self.output.configure(format)
        }

        pub fn start(&self) -> Result<()> {
            self.output.start()
        }

        pub fn pause(&self) -> Result<()> {
            self.output.pause()
        }

        pub fn stop(&self) -> Result<()> {
            self.output.stop()
        }

        pub fn set_volume(&self, volume: f32) {
            self.output.set_volume(volume)
        }

        pub fn volume(&self) -> f32 {
            self.output.volume()
        }

        pub fn set_playback_rate(&self, rate: f64) {
            self.output.set_playback_rate(rate)
        }

        pub fn can_accept_audio_frame(&self) -> bool {
            self.output.can_accept_audio_frame()
        }

        pub fn push(&self, frame: PcmAudioFrame) -> Result<AudioPushResult> {
            self.output.push(frame)
        }

        pub fn state(&self) -> AudioOutputState {
            self.output.state()
        }

        pub fn stats(&self) -> Result<AudioRingBufferStats> {
            self.output.stats()
        }

        pub fn runtime_stats(&self) -> AudioOutputRuntimeStats {
            self.output.runtime_stats()
        }

        pub fn clock_snapshot(&self) -> Result<AudioClockSnapshot> {
            self.output.clock_snapshot()
        }
    }

    impl Default for AAudioOutput {
        fn default() -> Self {
            Self::new(AAudioOutputConfig::default())
        }
    }

    impl AudioOutputBackend for AAudioOutput {
        fn configure(&mut self, format: PcmFormat) -> crate::audio::Result<()> {
            AAudioOutput::configure(self, format)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn start(&mut self) -> crate::audio::Result<()> {
            AAudioOutput::start(self)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn pause(&mut self) -> crate::audio::Result<()> {
            AAudioOutput::pause(self)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn stop(&mut self) -> crate::audio::Result<()> {
            AAudioOutput::stop(self)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn set_volume(&mut self, volume: f32) {
            AAudioOutput::set_volume(self, volume);
        }

        fn volume(&self) -> f32 {
            AAudioOutput::volume(self)
        }

        fn set_playback_rate(&mut self, rate: f64) {
            AAudioOutput::set_playback_rate(self, rate);
        }

        fn can_accept_audio_frame(&self) -> bool {
            AAudioOutput::can_accept_audio_frame(self)
        }

        fn queued_output_duration(&self) -> std::time::Duration {
            self.output.queued_output_duration()
        }

        fn finish_input(&mut self) -> crate::audio::Result<()> {
            self.output
                .finish_input()
                .map_err(|e| crate::audio::AudioError::Backend(e.to_string()))
        }

        fn push(&mut self, frame: PcmAudioFrame) -> crate::audio::Result<AudioPushResult> {
            AAudioOutput::push(self, frame)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn state(&self) -> AudioOutputState {
            AAudioOutput::state(self)
        }

        fn stats(&self) -> AudioRingBufferStats {
            AAudioOutput::stats(self).unwrap_or_default()
        }

        fn clock_snapshot(&self) -> Option<AudioClockSnapshot> {
            AAudioOutput::clock_snapshot(self).ok()
        }

        fn runtime_stats(&self) -> AudioOutputRuntimeStats {
            AAudioOutput::runtime_stats(self)
        }
    }

    unsafe extern "C" fn audio_data_callback(
        _stream: *mut AAudioStream,
        user_data: *mut c_void,
        audio_data: *mut c_void,
        num_frames: i32,
    ) -> AAudioDataCallbackResult {
        if user_data.is_null() || audio_data.is_null() || num_frames <= 0 {
            return AAUDIO_CALLBACK_RESULT_STOP;
        }
        let state = unsafe { &*user_data.cast::<CallbackState>() };
        let Some(sample_count) = (num_frames as usize).checked_mul(state.ring.channels()) else {
            return AAUDIO_CALLBACK_RESULT_STOP;
        };
        if sample_count > isize::MAX as usize / std::mem::size_of::<f32>() {
            return AAUDIO_CALLBACK_RESULT_STOP;
        }
        // SAFETY: the stream exclusively lends the requested F32 output
        // block to this callback until it returns.
        let output = unsafe { device_buffer(audio_data.cast::<f32>(), sample_count) };
        state.ring.read_interleaved(output);
        AAUDIO_CALLBACK_RESULT_CONTINUE
    }

    unsafe extern "C" fn audio_error_callback(
        _stream: *mut AAudioStream,
        user_data: *mut c_void,
        error: AAudioResult,
    ) {
        if user_data.is_null() {
            return;
        }
        let state = unsafe { &*user_data.cast::<CallbackState>() };
        // AAudio requires close/rebuild outside the callback. This path remains
        // realtime-safe: it only publishes the error and recovery transition.
        state.disconnected(error);
    }

    fn check_result(result: AAudioResult, operation: &'static str) -> Result<()> {
        if result == AAUDIO_OK {
            return Ok(());
        }
        Err(AAudioOutputError::AAudio {
            operation,
            result,
            message: result_text(result),
        })
    }

    fn result_text(result: AAudioResult) -> String {
        let text = unsafe { AAudio_convertResultToText(result) };
        if text.is_null() {
            return "unknown error".to_string();
        }
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    #[ignore = "requires an Android device or emulator with an AAudio output route"]
    fn silent_callback_consumes_frames_across_pause_and_reconfigure() {
        use std::time::{Duration, Instant};

        let output = AAudioOutput::default();
        let format = PcmFormat::f32_interleaved(48_000, 2);
        let enqueue = |millis: u64| {
            let pushed = output
                .push(PcmAudioFrame {
                    format,
                    pts: Some(Duration::from_millis(millis)),
                    frames: 4800,
                    samples: vec![0.0; 9600],
                })
                .unwrap();
            assert_eq!(pushed.accepted_frames, 4800);
            assert_eq!(pushed.dropped_frames, 0);
        };
        let drain = |millis: u64| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let clock = output.clock_snapshot().unwrap();
                if clock.queued_frames == 0 {
                    assert_eq!(clock.media_time, Some(Duration::from_millis(millis)));
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "AAudio failed to drain: {clock:?}, {:?}",
                    output.runtime_stats()
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        output.configure(format).unwrap();
        enqueue(1000);
        assert_eq!(output.stats().unwrap().queued_frames, 4800);
        output.start().unwrap();
        drain(1100);
        output.pause().unwrap();
        assert_eq!(output.state(), AudioOutputState::Paused);
        // The platform transition to Paused is asynchronous. Allow pending
        // callbacks to finish before placing the next silent block.
        std::thread::sleep(Duration::from_millis(100));
        enqueue(2400);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(output.stats().unwrap().queued_frames, 4800);
        output.start().unwrap();
        drain(2500);
        assert_eq!(output.stats().unwrap().read_frames, 9600);
        output.pause().unwrap();
        output.stop().unwrap();
        output.configure(format).unwrap();
        enqueue(5000);
        output.start().unwrap();
        drain(5100);
        output.stop().unwrap();
        assert_eq!(output.state(), AudioOutputState::Stopped);
    }
}
