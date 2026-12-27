pub mod avcodec;
#[cfg(feature = "wgpu")]
pub mod gles;
pub mod pixel_layout;

pub mod ohaudio {
    use std::ffi::c_void;
    use std::ptr::{self, NonNull};
    use std::sync::Arc;

    use thiserror::Error;

    use crate::audio::callback::{CallbackOutput, CallbackState, DeviceStream};
    use crate::audio::{
        AudioClockSnapshot, AudioOutputBackend, AudioOutputRuntimeStats, AudioOutputState,
        AudioPushResult, AudioRingBufferConfig, AudioRingBufferStats, device_buffer,
    };
    use crate::ffmpeg::{PcmAudioFrame, PcmFormat};

    type OHAudioResult = i32;
    type OHAudioFormat = i32;
    type OHAudioDataCallbackResult = i32;

    const OHAUDIO_SUCCESS: OHAudioResult = 0;
    const OHAUDIO_ERROR_ILLEGAL_STATE: OHAudioResult = 2;
    const OHAUDIO_ERROR_SYSTEM: OHAudioResult = 3;
    const OHAUDIO_STREAM_TYPE_RENDERER: i32 = 1;
    const OHAUDIO_SAMPLE_F32LE: OHAudioFormat = 4;
    const OHAUDIO_ENCODING_RAW: i32 = 0;
    const OHAUDIO_LATENCY_NORMAL: i32 = 0;
    const OHAUDIO_USAGE_MUSIC: i32 = 1;
    const OHAUDIO_CALLBACK_RESULT_INVALID: OHAudioDataCallbackResult = -1;
    const OHAUDIO_CALLBACK_RESULT_VALID: OHAudioDataCallbackResult = 0;

    #[repr(C)]
    struct OHAudioStreamBuilder {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct OHAudioRenderer {
        _private: [u8; 0],
    }

    type OHAudioStreamDataCallback = unsafe extern "C" fn(
        renderer: *mut OHAudioRenderer,
        user_data: *mut c_void,
        audio_data: *mut c_void,
        audio_data_size: i32,
    ) -> OHAudioDataCallbackResult;

    type OHAudioStreamEventCallback = unsafe extern "C" fn(
        renderer: *mut OHAudioRenderer,
        user_data: *mut c_void,
        event: i32,
    ) -> i32;

    type OHAudioInterruptCallback = unsafe extern "C" fn(
        renderer: *mut OHAudioRenderer,
        user_data: *mut c_void,
        force_type: i32,
        hint: i32,
    ) -> i32;

    type OHAudioStreamErrorCallback = unsafe extern "C" fn(
        renderer: *mut OHAudioRenderer,
        user_data: *mut c_void,
        error: OHAudioResult,
    ) -> i32;

    #[repr(C)]
    struct OHAudioRendererCallbacks {
        on_write_data: Option<OHAudioStreamDataCallback>,
        on_stream_event: Option<OHAudioStreamEventCallback>,
        on_interrupt_event: Option<OHAudioInterruptCallback>,
        on_error: Option<OHAudioStreamErrorCallback>,
    }

    #[link(name = "ohaudio")]
    unsafe extern "C" {
        fn OH_AudioStreamBuilder_Create(
            builder: *mut *mut OHAudioStreamBuilder,
            stream_type: i32,
        ) -> OHAudioResult;
        fn OH_AudioStreamBuilder_Destroy(builder: *mut OHAudioStreamBuilder) -> OHAudioResult;
        fn OH_AudioStreamBuilder_SetSamplingRate(
            builder: *mut OHAudioStreamBuilder,
            sample_rate: i32,
        ) -> OHAudioResult;
        fn OH_AudioStreamBuilder_SetChannelCount(
            builder: *mut OHAudioStreamBuilder,
            channels: i32,
        ) -> OHAudioResult;
        fn OH_AudioStreamBuilder_SetSampleFormat(
            builder: *mut OHAudioStreamBuilder,
            format: OHAudioFormat,
        ) -> OHAudioResult;
        fn OH_AudioStreamBuilder_SetEncodingType(
            builder: *mut OHAudioStreamBuilder,
            encoding_type: i32,
        ) -> OHAudioResult;
        fn OH_AudioStreamBuilder_SetLatencyMode(
            builder: *mut OHAudioStreamBuilder,
            latency_mode: i32,
        ) -> OHAudioResult;
        fn OH_AudioStreamBuilder_SetRendererInfo(
            builder: *mut OHAudioStreamBuilder,
            usage: i32,
        ) -> OHAudioResult;
        fn OH_AudioStreamBuilder_SetRendererCallback(
            builder: *mut OHAudioStreamBuilder,
            callbacks: OHAudioRendererCallbacks,
            user_data: *mut c_void,
        ) -> OHAudioResult;
        fn OH_AudioStreamBuilder_GenerateRenderer(
            builder: *mut OHAudioStreamBuilder,
            renderer: *mut *mut OHAudioRenderer,
        ) -> OHAudioResult;
        fn OH_AudioRenderer_Start(renderer: *mut OHAudioRenderer) -> OHAudioResult;
        fn OH_AudioRenderer_Pause(renderer: *mut OHAudioRenderer) -> OHAudioResult;
        fn OH_AudioRenderer_Stop(renderer: *mut OHAudioRenderer) -> OHAudioResult;
        fn OH_AudioRenderer_Release(renderer: *mut OHAudioRenderer) -> OHAudioResult;
        fn OH_AudioRenderer_GetSampleFormat(
            renderer: *mut OHAudioRenderer,
            format: *mut OHAudioFormat,
        ) -> OHAudioResult;
        fn OH_AudioRenderer_GetSamplingRate(
            renderer: *mut OHAudioRenderer,
            sample_rate: *mut i32,
        ) -> OHAudioResult;
        fn OH_AudioRenderer_GetFramesWritten(
            renderer: *mut OHAudioRenderer,
            frames: *mut i64,
        ) -> OHAudioResult;
        fn OH_AudioRenderer_GetTimestamp(
            renderer: *mut OHAudioRenderer,
            clock_id: libc::clockid_t,
            position: *mut i64,
            timestamp: *mut i64,
        ) -> OHAudioResult;
        fn OH_AudioRenderer_GetChannelCount(
            renderer: *mut OHAudioRenderer,
            channels: *mut i32,
        ) -> OHAudioResult;
    }

    #[derive(Debug, Error)]
    pub enum OHAudioOutputError {
        #[error("audio error: {0}")]
        Audio(#[from] crate::audio::AudioError),
        #[error("OHAudio output is not configured")]
        NotConfigured,
        #[error("OHAudio output lock was poisoned")]
        LockPoisoned,
        #[error("unsupported OHAudio PCM format: {sample_rate} Hz, {channels} channels")]
        InvalidFormat { sample_rate: u32, channels: u32 },
        #[error("invalid OHAudio ring capacity: {capacity_frames} frames x {channels} channels")]
        InvalidRingCapacity {
            capacity_frames: usize,
            channels: usize,
        },
        #[error("OHAudio {operation} failed with {result} ({message})")]
        OHAudio {
            operation: &'static str,
            result: OHAudioResult,
            message: String,
        },
        #[error(
            "OHAudio opened {actual_sample_rate} Hz/{actual_channels} ch instead of {requested_sample_rate} Hz/{requested_channels} ch"
        )]
        FormatNegotiation {
            requested_sample_rate: u32,
            requested_channels: u32,
            actual_sample_rate: i32,
            actual_channels: i32,
        },
    }

    pub type Result<T> = std::result::Result<T, OHAudioOutputError>;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct OHAudioOutputConfig {
        pub ring_buffer: AudioRingBufferConfig,
    }

    struct StreamBuilder(NonNull<OHAudioStreamBuilder>);

    impl Drop for StreamBuilder {
        fn drop(&mut self) {
            unsafe {
                let _ = OH_AudioStreamBuilder_Destroy(self.0.as_ptr());
            }
        }
    }

    struct StreamHandle {
        raw: NonNull<OHAudioRenderer>,
        _callback: Arc<CallbackState>,
    }

    // OHAudio permits renderer control outside its realtime callback. The
    // pointer remains owned until `OH_AudioRenderer_Release`.
    unsafe impl Send for StreamHandle {}

    impl DeviceStream for StreamHandle {
        type Error = OHAudioOutputError;

        const NOT_CONFIGURED: Self::Error = Self::Error::NotConfigured;
        const LOCK_POISONED: Self::Error = Self::Error::LockPoisoned;
        const RECOVERY_EVENT: &'static str = "ohaudio_recovery";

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

        fn error_code(error: &OHAudioOutputError) -> Option<OHAudioResult> {
            match error {
                OHAudioOutputError::OHAudio { result, .. } => Some(*result),
                _ => None,
            }
        }

        fn is_disconnected(error: &OHAudioOutputError) -> bool {
            matches!(
                error,
                OHAudioOutputError::OHAudio {
                    result: OHAUDIO_ERROR_ILLEGAL_STATE | OHAUDIO_ERROR_SYSTEM,
                    ..
                }
            )
        }

        fn request_start(&self) -> Result<()> {
            check_result(
                unsafe { OH_AudioRenderer_Start(self.raw.as_ptr()) },
                "requestStart",
            )
        }

        fn request_pause(&self) -> Result<()> {
            check_result(
                unsafe { OH_AudioRenderer_Pause(self.raw.as_ptr()) },
                "requestPause",
            )
        }

        fn output_position(&self) -> Option<(i64, i64)> {
            let (mut presented, mut stamp, mut written) = (0, 0, 0);
            // Both positions refer to this stream. These API 10 queries can
            // return an illegal-state error during pause or route changes.
            let ok = unsafe {
                OH_AudioRenderer_GetTimestamp(
                    self.raw.as_ptr(),
                    libc::CLOCK_MONOTONIC,
                    &mut presented,
                    &mut stamp,
                ) == OHAUDIO_SUCCESS
                    && OH_AudioRenderer_GetFramesWritten(self.raw.as_ptr(), &mut written)
                        == OHAUDIO_SUCCESS
            };
            ok.then_some((written, presented))
        }

        fn request_stop(&self) -> Result<()> {
            check_result(
                unsafe { OH_AudioRenderer_Stop(self.raw.as_ptr()) },
                "requestStop",
            )
        }
        fn open(format: PcmFormat, callback: Arc<CallbackState>) -> Result<StreamHandle> {
            let mut raw_builder = ptr::null_mut();
            check_result(
                unsafe {
                    OH_AudioStreamBuilder_Create(&mut raw_builder, OHAUDIO_STREAM_TYPE_RENDERER)
                },
                "createStreamBuilder",
            )?;
            let builder =
                StreamBuilder(NonNull::new(raw_builder).ok_or(OHAudioOutputError::NotConfigured)?);
            let user_data = Arc::as_ptr(&callback).cast_mut().cast::<c_void>();
            check_result(
                unsafe {
                    OH_AudioStreamBuilder_SetSamplingRate(
                        builder.0.as_ptr(),
                        format.sample_rate as i32,
                    )
                },
                "setSamplingRate",
            )?;
            check_result(
                unsafe {
                    OH_AudioStreamBuilder_SetChannelCount(
                        builder.0.as_ptr(),
                        format.channels as i32,
                    )
                },
                "setChannelCount",
            )?;
            check_result(
                unsafe {
                    OH_AudioStreamBuilder_SetSampleFormat(builder.0.as_ptr(), OHAUDIO_SAMPLE_F32LE)
                },
                "setSampleFormat",
            )?;
            check_result(
                unsafe {
                    OH_AudioStreamBuilder_SetEncodingType(builder.0.as_ptr(), OHAUDIO_ENCODING_RAW)
                },
                "setEncodingType",
            )?;
            check_result(
                unsafe {
                    OH_AudioStreamBuilder_SetLatencyMode(builder.0.as_ptr(), OHAUDIO_LATENCY_NORMAL)
                },
                "setLatencyMode",
            )?;
            check_result(
                unsafe {
                    OH_AudioStreamBuilder_SetRendererInfo(builder.0.as_ptr(), OHAUDIO_USAGE_MUSIC)
                },
                "setRendererInfo",
            )?;
            check_result(
                unsafe {
                    OH_AudioStreamBuilder_SetRendererCallback(
                        builder.0.as_ptr(),
                        OHAudioRendererCallbacks {
                            on_write_data: Some(audio_data_callback),
                            on_stream_event: Some(audio_stream_event_callback),
                            on_interrupt_event: Some(audio_interrupt_callback),
                            on_error: Some(audio_error_callback),
                        },
                        user_data,
                    )
                },
                "setRendererCallback",
            )?;

            let mut raw_stream = ptr::null_mut();
            check_result(
                unsafe {
                    OH_AudioStreamBuilder_GenerateRenderer(builder.0.as_ptr(), &mut raw_stream)
                },
                "generateRenderer",
            )?;
            let stream = StreamHandle {
                raw: NonNull::new(raw_stream).ok_or(OHAudioOutputError::NotConfigured)?,
                _callback: callback,
            };
            let mut actual_format = -1;
            let mut actual_sample_rate = 0;
            let mut actual_channels = 0;
            check_result(
                unsafe {
                    OH_AudioRenderer_GetSampleFormat(stream.raw.as_ptr(), &mut actual_format)
                },
                "getSampleFormat",
            )?;
            check_result(
                unsafe {
                    OH_AudioRenderer_GetSamplingRate(stream.raw.as_ptr(), &mut actual_sample_rate)
                },
                "getSamplingRate",
            )?;
            check_result(
                unsafe {
                    OH_AudioRenderer_GetChannelCount(stream.raw.as_ptr(), &mut actual_channels)
                },
                "getChannelCount",
            )?;
            if actual_format != OHAUDIO_SAMPLE_F32LE
                || actual_sample_rate != format.sample_rate as i32
                || actual_channels != format.channels as i32
            {
                return Err(OHAudioOutputError::FormatNegotiation {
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
                let _ = OH_AudioRenderer_Release(self.raw.as_ptr());
            }
        }
    }

    pub struct OHAudioOutput {
        output: CallbackOutput<StreamHandle>,
    }

    impl OHAudioOutput {
        pub fn new(config: OHAudioOutputConfig) -> Self {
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

    impl Default for OHAudioOutput {
        fn default() -> Self {
            Self::new(OHAudioOutputConfig::default())
        }
    }

    impl AudioOutputBackend for OHAudioOutput {
        fn configure(&mut self, format: PcmFormat) -> crate::audio::Result<()> {
            OHAudioOutput::configure(self, format)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn start(&mut self) -> crate::audio::Result<()> {
            OHAudioOutput::start(self)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn pause(&mut self) -> crate::audio::Result<()> {
            OHAudioOutput::pause(self)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn stop(&mut self) -> crate::audio::Result<()> {
            OHAudioOutput::stop(self)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn set_volume(&mut self, volume: f32) {
            OHAudioOutput::set_volume(self, volume);
        }

        fn volume(&self) -> f32 {
            OHAudioOutput::volume(self)
        }

        fn set_playback_rate(&mut self, rate: f64) {
            OHAudioOutput::set_playback_rate(self, rate);
        }

        fn can_accept_audio_frame(&self) -> bool {
            OHAudioOutput::can_accept_audio_frame(self)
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
            OHAudioOutput::push(self, frame)
                .map_err(|error| crate::audio::AudioError::Backend(error.to_string()))
        }

        fn state(&self) -> AudioOutputState {
            OHAudioOutput::state(self)
        }

        fn stats(&self) -> AudioRingBufferStats {
            OHAudioOutput::stats(self).unwrap_or_default()
        }

        fn clock_snapshot(&self) -> Option<AudioClockSnapshot> {
            OHAudioOutput::clock_snapshot(self).ok()
        }

        fn runtime_stats(&self) -> AudioOutputRuntimeStats {
            OHAudioOutput::runtime_stats(self)
        }
    }

    unsafe extern "C" fn audio_data_callback(
        _renderer: *mut OHAudioRenderer,
        user_data: *mut c_void,
        audio_data: *mut c_void,
        audio_data_size: i32,
    ) -> OHAudioDataCallbackResult {
        if user_data.is_null() || audio_data.is_null() || audio_data_size <= 0 {
            return OHAUDIO_CALLBACK_RESULT_INVALID;
        }
        let state = unsafe { &*user_data.cast::<CallbackState>() };
        let sample_count = audio_data_size as usize / std::mem::size_of::<f32>();
        if !(audio_data_size as usize).is_multiple_of(std::mem::size_of::<f32>())
            || !sample_count.is_multiple_of(state.ring.channels())
        {
            return OHAUDIO_CALLBACK_RESULT_INVALID;
        }
        // SAFETY: the stream exclusively lends the requested F32 output
        // block to this callback until it returns.
        let output = unsafe { device_buffer(audio_data.cast::<f32>(), sample_count) };
        state.ring.read_interleaved(output);
        OHAUDIO_CALLBACK_RESULT_VALID
    }

    unsafe extern "C" fn audio_stream_event_callback(
        _renderer: *mut OHAudioRenderer,
        _user_data: *mut c_void,
        _event: i32,
    ) -> i32 {
        OHAUDIO_SUCCESS
    }

    unsafe extern "C" fn audio_interrupt_callback(
        _renderer: *mut OHAudioRenderer,
        _user_data: *mut c_void,
        _force_type: i32,
        _hint: i32,
    ) -> i32 {
        OHAUDIO_SUCCESS
    }

    unsafe extern "C" fn audio_error_callback(
        _renderer: *mut OHAudioRenderer,
        user_data: *mut c_void,
        error: OHAudioResult,
    ) -> i32 {
        if user_data.is_null() {
            return OHAUDIO_SUCCESS;
        }
        let state = unsafe { &*user_data.cast::<CallbackState>() };
        // OHAudio requires close/rebuild outside the callback. This path remains
        // realtime-safe: it only publishes the error and recovery transition.
        state.disconnected(error);
        OHAUDIO_SUCCESS
    }

    fn check_result(result: OHAudioResult, operation: &'static str) -> Result<()> {
        if result == OHAUDIO_SUCCESS {
            return Ok(());
        }
        Err(OHAudioOutputError::OHAudio {
            operation,
            result,
            message: result_text(result),
        })
    }

    fn result_text(result: OHAudioResult) -> String {
        match result {
            OHAUDIO_SUCCESS => "success",
            1 => "invalid parameter",
            OHAUDIO_ERROR_ILLEGAL_STATE => "illegal state",
            OHAUDIO_ERROR_SYSTEM => "system error",
            4 => "unsupported format",
            _ => "unknown error",
        }
        .to_string()
    }
}
