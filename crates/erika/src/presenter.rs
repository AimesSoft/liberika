use std::{
    collections::{HashMap, HashSet},
    env,
    fs::OpenOptions,
    io::Write,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use crossbeam_channel::Receiver;

#[cfg(target_os = "android")]
use crate::android::aaudio::{AAudioOutput, AAudioOutputConfig};
#[cfg(target_os = "macos")]
use crate::apple::coreaudio::{CoreAudioOutput, CoreAudioOutputConfig};
#[cfg(any(target_os = "ios", target_os = "tvos"))]
use crate::apple::iosaudio::{IosAudioQueueOutput, IosAudioQueueOutputConfig};
#[cfg(not(any(
    target_os = "android",
    target_os = "macos",
    any(target_os = "ios", target_os = "tvos"),
    target_os = "windows",
    target_os = "linux",
    target_env = "ohos"
)))]
use crate::audio::BufferedAudioOutput;
use crate::audio::{
    AudioClockSnapshot, AudioOutputBackend, AudioOutputRuntimeStats, AudioRingBufferConfig,
};
use crate::core::{
    MediaRequest, PlatformSurface, PlaybackSnapshot, Player, PlayerAudioFrame, PlayerConfig,
    PlayerSubtitleFrame, PlayerVideoFrame, RenderFrameContext, RendererBackend,
    RendererBackendPreference, RendererRuntimeStats, SubtitleLayout, SurfaceMetrics, TrackInfo,
    TrackSelection, VideoDecoderEvent, VideoFrameImportFailure,
};
use crate::danmaku::{
    DANMAKU_DEBUG_BUCKETS, DanmakuColor, DanmakuConfigChange, DanmakuDebugBucket,
    DanmakuFontSelection, DanmakuFrameLayout, DanmakuItem, DanmakuLayoutConfig, DanmakuMode,
    DanmakuPreparedStats, DanmakuPresentation, DanmakuRenderPlan, DanmakuSession, DanmakuTimeline,
    DanmakuTrackInfo, DanmakuTrackSource, DanmakuViewport, DfmLayoutEngine, DfmPreparedLayout,
};
use crate::debug_hud::{DebugHud, DebugHudSnapshot};
use crate::ffmpeg::DecoderBackend;
#[cfg(all(target_os = "linux", not(target_env = "ohos")))]
use crate::linux::PulseAudioOutput;
use crate::luma_stats::LumaSmoother;
#[cfg(target_env = "ohos")]
use crate::ohos::ohaudio::{OHAudioOutput, OHAudioOutputConfig};
use crate::overlay::{OverlayFrame, OverlayTimeline, OverlayViewport};
#[cfg(any(target_os = "windows", target_os = "android"))]
use crate::playback::VideoDecodePreference;
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "tvos"))]
use crate::renderer::metal::MetalRenderer;
use crate::renderer::metal::MetalRendererConfig;
use crate::subtitle::{
    MAX_MEMORY_SUBTITLE_FONT_BYTES, MAX_MEMORY_SUBTITLE_FONT_TOTAL_BYTES, SubtitleFontAttachment,
    SubtitleStyleConfig, SubtitleTrackConfig,
};
use crate::trace;
#[cfg(target_os = "windows")]
use crate::windows::wasapi::{WasapiAudioOutput, WasapiAudioOutputConfig};
use crate::{PlayerError, Result};

const AUDIO_START_BUFFER: Duration = crate::audio::AUDIO_OUTPUT_QUEUE_HIGH_WATER;
// Bound each delivery pass by decoded PCM playback duration rather than raw
// frame count so short-frame codecs (such as 40-sample TrueHD) match the burst
// headroom of 1024-sample AAC (~341 ms for 16 frames) and can refill the start
// buffer, SoundTouch warmup, or buffering recovery in one tick while keeping
// CPU time bounded to AUDIO_PUMP_TIME_BUDGET.
const AUDIO_PUMP_DURATION_LIMIT: Duration = Duration::from_millis(350);
const AUDIO_PUMP_TIME_BUDGET: Duration = Duration::from_millis(4);
const PLAYBACK_RATE_EPSILON: f64 = 0.001;
const VIDEO_PUMP_FRAME_LIMIT: usize = 8;
const VIDEO_PUMP_TIME_BUDGET: Duration = Duration::from_millis(4);
// A foreground resume that keeps failing must not retry once per display
// frame: every attempt crosses the playback worker channel and can block the
// render queue on the frame-output barrier timeout.
const MAX_VIDEO_DECODE_RESUME_ATTEMPTS: u32 = 5;
const DANMAKU_PLAN_REQUEST_QUANTUM: Duration = Duration::from_millis(250);
const DANMAKU_PREPARE_REFRESH_MARGIN: Duration = Duration::from_secs(4);
// Geometry previews are immediate. Rasterize the final value after idle,
// with a bounded wait so a long drag still refreshes its timeline window.
const DANMAKU_FONT_SIZE_SETTLE: Duration = Duration::from_millis(120);
const DANMAKU_FONT_SIZE_MAX_WAIT: Duration = Duration::from_millis(500);
const DANMAKU_RESIZE_SETTLE: Duration = Duration::from_millis(100);
const DANMAKU_MOTION_TRACE_INTERVAL: Duration = Duration::from_millis(500);
const DANMAKU_MOTION_BACKSTEP_EPSILON: f32 = 0.5;
const DEFAULT_SUBTITLE_FONT_SCALE: f64 = 1.0;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubtitleMemoryFontStatus {
    pub registered_count: usize,
    pub registered_bytes: usize,
    pub selected_count: usize,
    pub generation: u64,
    pub selected_ids: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleMemoryFontFace {
    pub index: u32,
    pub families: Vec<String>,
    pub post_script_name: String,
    pub weight: u16,
    pub italic: bool,
    pub monospaced: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleMemoryFontInfo {
    pub id: u64,
    pub byte_len: usize,
    pub faces: Vec<SubtitleMemoryFontFace>,
}

#[derive(Debug, Clone)]
struct SubtitleMemoryFontEntry {
    attachment: SubtitleFontAttachment,
    faces: Vec<SubtitleMemoryFontFace>,
}

#[derive(Debug, Default)]
struct SubtitleMemoryFonts {
    next_id: u64,
    registered: HashMap<u64, SubtitleMemoryFontEntry>,
    selected_ids: Vec<u64>,
    selected: Arc<[SubtitleFontAttachment]>,
    generation: u64,
    selection_generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransitionFramePolicy {
    Clear,
    PreserveRendererSnapshot,
    PreserveTrackSwitchFrame,
}

#[derive(Debug, Clone)]
pub struct PresenterConfig {
    pub player: PlayerConfig,
    pub audio: PresenterAudioConfig,
    pub renderer: MetalRendererConfig,
    pub overlay: OverlayTimeline,
    pub danmaku: Option<DanmakuTimeline>,
    pub danmaku_config: DanmakuLayoutConfig,
    pub render_test_pattern_when_idle: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresenterAudioConfig {
    pub ring_buffer: AudioRingBufferConfig,
}

impl Default for PresenterAudioConfig {
    fn default() -> Self {
        #[cfg(target_os = "macos")]
        {
            let config = CoreAudioOutputConfig::default();
            Self {
                ring_buffer: config.ring_buffer,
            }
        }
        #[cfg(any(target_os = "ios", target_os = "tvos"))]
        {
            let config = IosAudioQueueOutputConfig::default();
            Self {
                ring_buffer: config.ring_buffer,
            }
        }
        #[cfg(target_os = "windows")]
        {
            let config = WasapiAudioOutputConfig::default();
            Self {
                ring_buffer: config.ring_buffer,
            }
        }
        #[cfg(target_os = "android")]
        {
            let config = AAudioOutputConfig::default();
            Self {
                ring_buffer: config.ring_buffer,
            }
        }
        #[cfg(target_env = "ohos")]
        {
            let config = OHAudioOutputConfig::default();
            Self {
                ring_buffer: config.ring_buffer,
            }
        }
        #[cfg(not(any(
            target_os = "android",
            target_os = "macos",
            any(target_os = "ios", target_os = "tvos"),
            target_os = "windows",
            target_env = "ohos"
        )))]
        {
            Self {
                ring_buffer: AudioRingBufferConfig {
                    capacity_frames: 192_000,
                    drop_oldest_on_overflow: true,
                },
            }
        }
    }
}

impl Default for PresenterConfig {
    fn default() -> Self {
        Self {
            player: PlayerConfig::default(),
            audio: PresenterAudioConfig::default(),
            renderer: MetalRendererConfig::default(),
            overlay: OverlayTimeline::default(),
            danmaku: None,
            danmaku_config: DanmakuLayoutConfig::default(),
            render_test_pattern_when_idle: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PresenterStats {
    pub decoded_video_frames: u64,
    pub rendered_video_frames: u64,
    pub rendered_test_frames: u64,
    pub pushed_audio_frames: u64,
    pub decoded_subtitle_frames: u64,
    /// Non-empty playback overlays prepared after a video or subtitle update.
    /// Multiple uploads consumed by a single clock sample count once.
    pub overlay_frames: u64,
    pub danmaku_frames: u64,
    pub danmaku_items: u64,
    pub import_failures: u64,
    pub video_frame_backpressure_drops: u64,
    pub render_failures: u64,
    pub audio_failures: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PresenterRuntimeSnapshot {
    pub stats: PresenterStats,
    pub renderer: RendererRuntimeStats,
    pub resources: crate::core::RendererResourceStats,
    pub output: crate::renderer::output::OutputRuntimeStatus,
    pub audio_output_queued_duration: Option<Duration>,
    pub audio_output_queued_frames: usize,
    pub audio_output_read_frames: u64,
    pub audio_output_written_frames: u64,
    pub audio_output_underflow_frames: u64,
    pub audio_output_runtime_stats: AudioOutputRuntimeStats,
    pub media_time: Duration,
    pub generation: u64,
    pub playing: bool,
    pub current_danmaku_items: usize,
    pub current_danmaku_atlas_version: u64,
    pub current_danmaku_atlas_bytes: usize,
    pub current_danmaku_viewport_width: u32,
    pub current_danmaku_viewport_height: u32,
    pub current_danmaku_placed_items: usize,
    pub current_danmaku_scroll_items: usize,
    pub current_danmaku_top_items: usize,
    pub current_danmaku_bottom_items: usize,
    pub current_danmaku_scroll_rows: usize,
    pub current_danmaku_scroll_track_min: usize,
    pub current_danmaku_scroll_track_max: usize,
    pub current_danmaku_scroll_min_y: f32,
    pub current_danmaku_scroll_max_y: f32,
    pub current_danmaku_scroll_bucket_count: usize,
    pub current_danmaku_scroll_buckets: [DanmakuDebugBucket; DANMAKU_DEBUG_BUCKETS],
    pub current_danmaku_prepared: DanmakuPreparedStats,
    pub last_tick_duration: Duration,
    pub last_pump_duration: Duration,
    pub last_audio_pump_duration: Duration,
    pub last_subtitle_pump_duration: Duration,
    pub last_video_pump_duration: Duration,
    pub last_clock_sync_duration: Duration,
    pub last_danmaku_plan_duration: Duration,
    pub last_render_duration: Duration,
    pub last_render_current_duration: Duration,
    pub last_render_test_duration: Duration,
}

mod audio_delivery;
use audio_delivery::AudioDelivery;
mod danmaku_planner;
use danmaku_planner::{
    AsyncDanmakuPlanResult, AsyncDanmakuPlanner, DanmakuPlanKey, danmaku_plan_window,
};
mod subtitle_resolution;
use subtitle_resolution::SubtitleResolution;
mod subtitles;
use subtitles::{CurrentOverlay, SubtitleFrameState};

pub struct PresenterRuntime {
    player: Player,
    renderer: Box<dyn RendererBackend>,
    video_frames: Receiver<PlayerVideoFrame>,
    audio_frames: Receiver<PlayerAudioFrame>,
    subtitle_frames: Receiver<PlayerSubtitleFrame>,
    player_events: Receiver<crate::core::PlayerEvent>,
    audio: AudioDelivery,
    playback_rate: f64,
    pending_playback_rate: Option<PendingPlaybackRate>,
    audio_only_tick_active: bool,
    resume_pending: bool,
    video_decode_resume_attempts: u32,
    latest_video_decoder: Option<VideoDecoderEvent>,
    current_overlay: Option<CurrentOverlay>,
    overlay_input_pending: bool,
    debug_hud: DebugHud,
    danmaku_presentation: DanmakuPresentation,
    /// Display and texture export only. Captures have their own opt-in flag.
    danmaku_composited: bool,
    current_danmaku_prepared: Option<CurrentDanmakuPrepared>,
    capture_danmaku: Option<CaptureDanmakuState>,
    /// Danmaku viewport of the latest native texture export, used for
    /// planning when no display surface is attached.
    export_danmaku_viewport: Option<DanmakuViewport>,
    danmaku_plan_replacement_pending: bool,
    danmaku_resize_settle_at: Option<Instant>,
    danmaku_font_size_update: Option<DanmakuFontSizeUpdate>,
    rejected_video_import_route: Option<RejectedVideoImportRoute>,
    /// Rolling scene-average luminance (HDR10 without DoVi L1), injected
    /// into each software frame's `scene_avg_nits` to drive the tone-map
    /// pivot like Dolby Vision L1 would.
    scene_luma_smoother: LumaSmoother,
    last_scene_luma_generation: u64,
    current_media_time: Duration,
    current_generation: u64,
    current_surface_metrics: Option<SurfaceMetrics>,
    current_danmaku_viewport: Option<DanmakuViewport>,
    subtitle_font_scale: f64,
    /// Microseconds subtitles show later than their timestamps (earlier when
    /// negative).
    subtitle_delay_micros: i64,
    volume: f32,
    muted: bool,
    subtitle_resolution: SubtitleResolution,
    subtitle_style: SubtitleStyleConfig,
    subtitle_layout: SubtitleLayout,
    subtitle_memory_fonts: SubtitleMemoryFonts,
    subtitles: SubtitleFrameState,
    overlay: OverlayTimeline,
    render_test_pattern_when_idle: bool,
    danmaku_session: DanmakuSession,
    danmaku: DfmLayoutEngine,
    danmaku_planner: AsyncDanmakuPlanner,
    danmaku_generation: u64,
    danmaku_trace: DanmakuTimeTrace,
    stats: PresenterStats,
    last_tick_duration: Duration,
    last_pump_duration: Duration,
    last_audio_pump_duration: Duration,
    last_subtitle_pump_duration: Duration,
    last_video_pump_duration: Duration,
    last_clock_sync_duration: Duration,
    last_danmaku_plan_duration: Duration,
    last_render_duration: Duration,
    last_render_current_duration: Duration,
    last_render_test_duration: Duration,
    presentation: crate::diagnostics::PresentationStats,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RejectedVideoImportRoute {
    backend: DecoderBackend,
    mediacodec_surface: bool,
    generation: u64,
}

impl RejectedVideoImportRoute {
    fn new(backend: DecoderBackend, mediacodec_surface: bool, generation: u64) -> Self {
        Self {
            backend,
            mediacodec_surface: backend == DecoderBackend::MediaCodec && mediacodec_surface,
            generation,
        }
    }
}

fn should_reject_video_import(
    rejected: Option<RejectedVideoImportRoute>,
    candidate: RejectedVideoImportRoute,
) -> bool {
    rejected == Some(candidate)
}

/// Measure the scene-average luminance of an HDR10 (PQ, no Dolby Vision L1)
/// software-decoded frame and fold it into `smoother`, returning the smoothed
/// average in nits. Hardware frames (no CPU plane) and non-HDR10 sources keep
/// the previous estimate (`None` when nothing is known yet). The luma plane is
/// sampled in place with its native stride — no frame repack happens here.
fn measure_frame_scene_avg(frame: &PlayerVideoFrame, smoother: &mut LumaSmoother) -> Option<f32> {
    use crate::core::TransferFunction;
    use crate::luma_stats::{measure_luma_plane_view, pq_code_to_nits};
    use crate::renderer::pipeline::ColorRange;
    // Hardware payloads have no CPU plane to sample.
    let decoded = frame.frame.decoded_frame()?;
    // Only PQ (HDR10) sources. When the RPU already carries L1 brightness,
    // prefer that over measuring the base layer.
    if decoded.transfer_function() != TransferFunction::Pq {
        return None;
    }
    if decoded.dovi_metadata().and_then(|dovi| dovi.l1).is_some() {
        return None;
    }
    let full_range = matches!(decoded.color_range(), ColorRange::Full);
    let plane = decoded.luma_plane_view()?;
    let measured = measure_luma_plane_view(&plane, full_range)?;
    let (avg_pq, _max_pq) = smoother.push(measured);
    let nits = pq_code_to_nits(avg_pq);
    (nits.is_finite() && nits > 0.0).then_some(nits)
}

fn should_report_video_frame_backpressure(drop_count: u64) -> bool {
    drop_count == 1 || drop_count.is_power_of_two()
}

#[derive(Debug, Clone, Copy)]
struct PendingPlaybackRate {
    rate: f64,
    commit_at: Instant,
}

#[derive(Debug, Clone)]
struct CurrentDanmakuPrepared {
    key: DanmakuPlanKey,
    // Paint edits only copy the window when another reader holds a snapshot.
    prepared: Arc<DfmPreparedLayout>,
    window_start: Duration,
    window_end: Duration,
}

struct CaptureDanmakuState {
    engine: DfmLayoutEngine,
    viewport: Option<DanmakuViewport>,
    window_start: Duration,
    window_end: Duration,
}

#[derive(Debug, Clone, Copy)]
struct DanmakuFontSizeUpdate {
    settle_at: Instant,
    deadline: Instant,
}

impl DanmakuFontSizeUpdate {
    fn retarget(pending: &mut Option<Self>, now: Instant) {
        let deadline = pending.map_or(now + DANMAKU_FONT_SIZE_MAX_WAIT, |p| p.deadline);
        *pending = Some(Self {
            settle_at: now + DANMAKU_FONT_SIZE_SETTLE,
            deadline,
        });
    }

    fn ready(self, now: Instant) -> bool {
        now >= self.settle_at || now >= self.deadline
    }
}

#[derive(Debug, Clone)]
struct DanmakuTimeTrace {
    enabled: bool,
    log_path: Option<PathBuf>,
    samples: u64,
    last_event_time: Option<Duration>,
    last_event_generation: u64,
    last_player_time: Option<Duration>,
    last_player_generation: u64,
    last_video_time: Option<Duration>,
    last_video_generation: u64,
    last_plan_time: Option<Duration>,
    last_plan_generation: u64,
    last_motion_log_at: Option<Instant>,
    motion_samples: HashMap<u64, DanmakuMotionSample>,
    motion_backsteps: u64,
    last_motion_atlas_version: u64,
    last_motion_prepared_key: Option<DanmakuPlanKey>,
    last_motion_viewport: Option<DanmakuViewport>,
    last_motion_had_plan: bool,
    surface_resize_calls: u64,
    surface_resize_redundant: u64,
    last_surface_resize_log_at: Option<Instant>,
}

#[derive(Debug, Clone, Copy)]
struct DanmakuMotionSample {
    x: f32,
    plan_time: Duration,
    generation: u64,
    mode: DanmakuMode,
    viewport: DanmakuViewport,
}

impl DanmakuTimeTrace {
    fn from_env() -> Self {
        let env_value = env::var("ERIKA_DANMAKU_TRACE").ok();
        let enabled = trace::env_flag("ERIKA_DANMAKU_TRACE");
        let log_path = enabled.then(|| {
            env::var_os("ERIKA_DANMAKU_TRACE_FILE")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp/erika_danmaku_trace.log"))
        });
        if let Some(path) = &log_path {
            let _ = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(path)
                .and_then(|mut file| {
                    writeln!(
                        file,
                        "erika danmaku trace start pid={} debug_assertions={} env={}",
                        std::process::id(),
                        cfg!(debug_assertions),
                        env_value.as_deref().unwrap_or("<unset>"),
                    )
                });
        }
        Self {
            enabled,
            log_path,
            samples: 0,
            last_event_time: None,
            last_event_generation: 0,
            last_player_time: None,
            last_player_generation: 0,
            last_video_time: None,
            last_video_generation: 0,
            last_plan_time: None,
            last_plan_generation: 0,
            last_motion_log_at: None,
            motion_samples: HashMap::new(),
            motion_backsteps: 0,
            last_motion_atlas_version: 0,
            last_motion_prepared_key: None,
            last_motion_viewport: None,
            last_motion_had_plan: false,
            surface_resize_calls: 0,
            surface_resize_redundant: 0,
            last_surface_resize_log_at: None,
        }
    }

    fn write_line(&self, line: &str) {
        eprintln!("{line}");
        if let Some(path) = &self.log_path {
            let _ = OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .and_then(|mut file| writeln!(file, "{line}"));
        }
    }
}

/// Keep the clock epoch as well as the sample instant: audio pumping can
/// re-anchor the live clock after this instant, which cannot be extrapolated
/// backwards by PlaybackClock. Commands still take precedence over this sample.
struct RenderTickClockSample {
    snapshot: PlaybackSnapshot,
    sampled_at: Instant,
}

impl RenderTickClockSample {
    fn after_pump(mut self, latest: PlaybackSnapshot) -> Self {
        if self.snapshot.generation != latest.generation
            || self.snapshot.state != latest.state
            || self.snapshot.clock.rate() != latest.clock.rate()
        {
            self.snapshot = latest;
        }
        self
    }
}

impl PresenterRuntime {
    pub fn new(mut config: PresenterConfig) -> Result<Self> {
        let renderer_preference = config.player.renderer;
        let renderer = build_renderer(renderer_preference, config.renderer)?;
        let supports_mediacodec_surface = renderer.supports_mediacodec_surface_frames();
        #[cfg(target_env = "ohos")]
        let ohos_avcodec_surface = renderer.ohos_avcodec_surface();
        resolve_presenter_player_config(
            &mut config.player,
            renderer_preference,
            supports_mediacodec_surface,
        );
        #[cfg(target_env = "ohos")]
        let player = Player::new_with_ohos_avcodec_surface(config.player, ohos_avcodec_surface);
        #[cfg(not(target_env = "ohos"))]
        let player = Player::new(config.player);
        let video_frames = player.subscribe_video_frames();
        let audio_frames = player.subscribe_presenter_audio_frames();
        let subtitle_frames = player.subscribe_subtitle_frames();
        let player_events = player.subscribe();
        let danmaku_session = config
            .danmaku
            .map(DanmakuSession::from_timeline)
            .unwrap_or_default();
        let danmaku = DfmLayoutEngine::new(DanmakuTimeline::default(), config.danmaku_config);
        let danmaku_planner = AsyncDanmakuPlanner::new(&danmaku, danmaku_session.layout_source());
        Ok(Self {
            player,
            renderer,
            video_frames,
            audio_frames,
            subtitle_frames,
            player_events,
            audio: AudioDelivery::new(config.audio),
            playback_rate: 1.0,
            pending_playback_rate: None,
            audio_only_tick_active: false,
            resume_pending: false,
            video_decode_resume_attempts: 0,
            latest_video_decoder: None,
            current_overlay: None,
            overlay_input_pending: false,
            debug_hud: DebugHud::new(),
            danmaku_presentation: DanmakuPresentation::default(),
            danmaku_composited: true,
            current_danmaku_prepared: None,
            capture_danmaku: None,
            export_danmaku_viewport: None,
            danmaku_plan_replacement_pending: false,
            danmaku_resize_settle_at: None,
            danmaku_font_size_update: None,
            rejected_video_import_route: None,
            scene_luma_smoother: LumaSmoother::new(),
            last_scene_luma_generation: 0,
            current_media_time: Duration::ZERO,
            current_generation: 1,
            current_surface_metrics: None,
            current_danmaku_viewport: None,
            subtitle_font_scale: DEFAULT_SUBTITLE_FONT_SCALE,
            subtitle_delay_micros: 0,
            volume: 1.0,
            muted: false,
            subtitle_resolution: SubtitleResolution::default(),
            subtitle_style: SubtitleStyleConfig::default(),
            subtitle_layout: SubtitleLayout::default(),
            subtitle_memory_fonts: SubtitleMemoryFonts::default(),
            subtitles: SubtitleFrameState::default(),
            overlay: config.overlay,
            render_test_pattern_when_idle: config.render_test_pattern_when_idle,
            danmaku_session,
            danmaku,
            danmaku_planner,
            danmaku_generation: 1,
            danmaku_trace: DanmakuTimeTrace::from_env(),
            stats: PresenterStats::default(),
            last_tick_duration: Duration::ZERO,
            last_pump_duration: Duration::ZERO,
            last_audio_pump_duration: Duration::ZERO,
            last_subtitle_pump_duration: Duration::ZERO,
            last_video_pump_duration: Duration::ZERO,
            last_clock_sync_duration: Duration::ZERO,
            last_danmaku_plan_duration: Duration::ZERO,
            last_render_duration: Duration::ZERO,
            last_render_current_duration: Duration::ZERO,
            last_render_test_duration: Duration::ZERO,
            presentation: Default::default(),
        })
    }

    pub fn player(&self) -> &Player {
        &self.player
    }

    pub fn attach_surface(&mut self, surface: PlatformSurface) -> Result<()> {
        let metrics = surface.metrics();
        self.renderer.attach_surface(surface)?;
        if let Err(error) = self.player.attach_surface(surface) {
            let _ = self.renderer.detach_surface();
            return Err(error);
        }
        self.current_surface_metrics = Some(metrics);
        self.refresh_current_overlay();
        self.clear_current_danmaku_state();
        Ok(())
    }

    pub fn detach_surface(&mut self) -> Result<()> {
        self.current_surface_metrics = None;
        self.current_overlay = None;
        self.clear_current_danmaku_state();
        self.player.detach_surface()?;
        self.renderer.detach_surface()
    }

    /// Borrowed COM identity of a DirectComposition swap chain. No `AddRef`.
    ///
    /// Compare this pointer across frames. Only call
    /// [`Self::composition_swapchain_iunknown`] when transferring a reference
    /// into `IDCompositionVisual::SetContent`.
    pub fn composition_swapchain_ptr(&self) -> Option<*mut std::ffi::c_void> {
        self.renderer.composition_swapchain_ptr()
    }

    /// AddRef'd `IUnknown` for a DirectComposition `SetContent` swap chain.
    ///
    /// The caller owns the reference and must `Release` it (for example by
    /// wrapping it in a host `DcompContent`).
    pub fn composition_swapchain_iunknown(&self) -> Option<*mut std::ffi::c_void> {
        self.renderer.composition_swapchain_iunknown()
    }

    /// AddRef'd `IUnknown` for the renderer-owned Windows Flutter texture.
    /// The caller owns the returned reference.
    pub fn windows_flutter_texture_iunknown(&self) -> Option<*mut std::ffi::c_void> {
        self.renderer.windows_flutter_texture_iunknown()
    }

    /// Enables or disables GPU snapshot copies for alpha-blended composition
    /// surfaces (used on Windows while a video view has `0 < Opacity < 1`).
    pub fn set_composition_blended(&mut self, enabled: bool) {
        self.renderer.set_composition_blended(enabled);
    }

    /// Borrowed `ID3D11Texture2D` pointer and monotonic generation of the
    /// latest blended composition snapshot. No `AddRef`.
    pub fn composition_blended_texture(&self) -> Option<(*mut std::ffi::c_void, u64)> {
        self.renderer.composition_blended_texture()
    }

    pub fn resize_surface(&mut self, width: u32, height: u32, scale: f64) -> Result<()> {
        let metrics = SurfaceMetrics::new(width, height, scale);
        let previous_metrics = self.current_surface_metrics;
        let redundant = previous_metrics == Some(metrics);
        self.danmaku_trace.surface_resize_calls =
            self.danmaku_trace.surface_resize_calls.saturating_add(1);
        if redundant {
            self.danmaku_trace.surface_resize_redundant = self
                .danmaku_trace
                .surface_resize_redundant
                .saturating_add(1);
        }
        self.renderer.resize_surface(metrics)?;
        self.current_surface_metrics = Some(metrics);
        if self.subtitle_layout == SubtitleLayout::Output
            && previous_metrics.map(SurfaceMetrics::physical_size) != Some(metrics.physical_size())
        {
            self.refresh_current_overlay();
        }
        let next_viewport = surface_metrics_to_viewport(metrics);
        let requires_relayout = self.move_danmaku_viewport(next_viewport);
        if self.danmaku_trace.enabled {
            let now = Instant::now();
            let periodic_sample_due = self
                .danmaku_trace
                .last_surface_resize_log_at
                .is_none_or(|last| last.elapsed() >= DANMAKU_MOTION_TRACE_INTERVAL);
            if !redundant || requires_relayout || periodic_sample_due {
                let line = format!(
                    "[erika-danmaku-surface] previous={} next={} viewport={} calls={} redundant={} flags=same:{} relayout:{}",
                    previous_metrics
                        .map(surface_metrics_label)
                        .unwrap_or_else(|| "-".to_string()),
                    surface_metrics_label(metrics),
                    viewport_label(next_viewport),
                    self.danmaku_trace.surface_resize_calls,
                    self.danmaku_trace.surface_resize_redundant,
                    redundant,
                    requires_relayout,
                );
                self.danmaku_trace.write_line(&line);
                self.danmaku_trace.last_surface_resize_log_at = Some(now);
            }
        }
        Ok(())
    }

    /// Moves danmaku to a new output viewport and returns whether the layout
    /// has to be prepared again.
    fn move_danmaku_viewport(&mut self, next_viewport: DanmakuViewport) -> bool {
        let requires_relayout = self
            .current_danmaku_viewport
            .is_none_or(|current| danmaku_viewport_requires_relayout(current, next_viewport));
        if requires_relayout {
            // The menu animates this surface every display tick. Clearing the
            // prepared layout here blanks comments until the async worker can
            // catch up. Keep it moving, remap to the new surface, and prepare
            // only after the animation settles (also when playback is paused).
            self.danmaku_planner.invalidate_requests();
            self.danmaku_plan_replacement_pending =
                self.current_danmaku_prepared.is_some() || self.danmaku_presentation.plan.is_some();
            self.danmaku_resize_settle_at = self
                .danmaku_plan_replacement_pending
                .then(|| Instant::now() + DANMAKU_RESIZE_SETTLE);
        }
        self.current_danmaku_viewport = Some(next_viewport);
        self.danmaku_presentation.retarget(next_viewport);
        self.request_current_danmaku_plan_for_current_time();
        requires_relayout
    }

    pub fn open(&mut self, media: MediaRequest) -> Result<()> {
        self.open_with_cold_open_cancellation(media, None)
    }

    pub fn open_with_cold_open_cancellation(
        &mut self,
        media: MediaRequest,
        cancellation: Option<crate::source::ClaimedColdOpenCancellation>,
    ) -> Result<()> {
        self.subtitle_resolution.reset_budget();
        self.quiesce_frame_output("open")?;
        self.reset_video_decode_resume_state();
        self.reset_audio_output_with_committed_rate();
        self.clear_playback_visual_state(Duration::ZERO, TransitionFramePolicy::Clear);
        self.drain_pending_player_frames();
        self.current_generation = self.current_generation.saturating_add(1).max(1);
        self.latest_video_decoder = None;
        self.presentation.reset();
        let result = self
            .player
            .open_with_cold_open_cancellation(media, cancellation);
        let rate_result = if result.is_ok() && !playback_rate_matches(self.playback_rate, 1.0) {
            self.player.set_playback_rate(self.playback_rate)
        } else {
            Ok(())
        };
        // Player::open joins the previous producer before returning, so this
        // second drain deterministically removes anything it emitted between
        // the first drain and shutdown. The new engine is still paused.
        self.drain_pending_player_frames();
        result.and(rate_result)
    }

    pub fn play(&mut self) -> Result<()> {
        if self.player.is_stopped_at_end() {
            self.cancel_pending_video_decode_resume();
            self.reset_audio_output_with_committed_rate();
            self.drain_pending_player_frames();
            self.bump_danmaku_generation();
            self.clear_playback_visual_state(Duration::ZERO, TransitionFramePolicy::Clear);
        }
        self.player.play()
    }

    pub fn pause(&mut self) -> Result<()> {
        let result = self.player.pause();
        self.take_scheduled_rate();
        if self.pending_playback_rate.is_some() {
            // A pending transition is measured against wall time while the
            // output is running. Pausing that output would otherwise leave the
            // old-rate bridge queued but allow the stale deadline to commit on
            // the next play. Flush the bridge and commit the requested rate
            // while the clock is parked.
            self.reset_audio_output();
            let rate_result = self.commit_pending_playback_rate_now();
            return result.and(rate_result);
        }
        self.audio.pause(&self.player);
        result
    }

    pub fn is_playing(&self) -> bool {
        self.player.state() == crate::core::PlayerState::Playing
    }

    pub fn media_time(&self) -> Duration {
        self.player.current_media_time()
    }

    pub fn duration(&self) -> Option<Duration> {
        self.player.duration()
    }

    pub fn stop(&mut self) -> Result<()> {
        let quiesced = self.quiesce_frame_output("stop")?;
        let result = self.player.stop();
        self.cancel_pending_video_decode_resume();
        self.reset_audio_output_with_committed_rate();
        self.bump_danmaku_generation();
        self.clear_playback_visual_state(Duration::ZERO, TransitionFramePolicy::Clear);
        let transition = self.finish_frame_output_transition("stop", quiesced, true);
        result.and(transition)
    }

    pub fn close(&mut self) -> Result<()> {
        self.quiesce_frame_output("close")?;
        self.reset_video_decode_resume_state();
        self.reset_audio_output_with_committed_rate();
        self.bump_danmaku_generation();
        self.clear_playback_visual_state(Duration::ZERO, TransitionFramePolicy::Clear);
        self.drain_pending_player_frames();
        self.latest_video_decoder = None;
        self.stats = self.audio.shutdown(self.stats);
        let result = self.player.close();
        // Shutdown is joined at this point; no producer can refill a receiver.
        self.drain_pending_player_frames();
        result
    }

    pub fn seek(&mut self, position: Duration) -> Result<()> {
        let quiesced = self.quiesce_frame_output("seek")?;
        let result = self.player.seek(position);
        let rate_result = self.commit_pending_playback_rate_now();
        self.reset_audio_output();
        self.bump_danmaku_generation();
        self.clear_playback_visual_state(position, TransitionFramePolicy::PreserveRendererSnapshot);
        let transition = self.finish_frame_output_transition("seek", quiesced, true);
        result.and(rate_result).and(transition)
    }

    pub fn set_playback_rate(&mut self, rate: f64) -> Result<()> {
        let next_rate = normalize_playback_rate(rate);
        if playback_rate_request_is_idempotent(
            self.playback_rate,
            self.pending_playback_rate,
            next_rate,
        ) {
            return Ok(());
        }
        self.take_scheduled_rate();
        let (snapshot, latency) = self.audio.rate(&self.player, next_rate, true);
        let bridge = audio_transition_bridge(snapshot, latency);
        if self.is_playing()
            && let Some(bridge) = bridge
        {
            self.pending_playback_rate = Some(PendingPlaybackRate {
                rate: next_rate,
                commit_at: Instant::now() + bridge,
            });
            return Ok(());
        }

        // A paused output keeps its queued PCM. Discard it before committing a
        // new rate so a later resume cannot play old-rate samples while the
        // player clock is already running at the new rate.
        if !self.is_playing() && bridge.is_some() {
            self.reset_audio_output();
        }
        if let Err(error) = self.player.set_playback_rate(next_rate) {
            self.audio.rate(&self.player, self.playback_rate, false);
            return Err(error);
        }
        self.playback_rate = next_rate;
        self.pending_playback_rate = None;
        self.audio.rate(&self.player, next_rate, false);
        Ok(())
    }

    /// The volume the host chose. While muted it is kept, and applied on
    /// unmute.
    pub fn set_volume(&mut self, volume: f64) {
        self.volume = crate::audio::normalize_volume(volume as f32);
        self.apply_volume();
    }

    /// The volume the host chose, muted or not.
    pub fn volume(&self) -> f64 {
        self.volume as f64
    }

    /// Silences the output without losing the volume.
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.apply_volume();
    }

    pub fn muted(&self) -> bool {
        self.muted
    }

    fn apply_volume(&mut self) {
        self.audio
            .set_volume(&self.player, if self.muted { 0.0 } else { self.volume });
    }

    pub fn set_debug_hud_enabled(&mut self, enabled: bool) {
        self.debug_hud.set_enabled(enabled);
    }

    pub fn debug_hud_enabled(&self) -> bool {
        self.debug_hud.enabled()
    }

    /// Switch subtitle placement without seeking or changing the video fit.
    /// A paused frame is re-rasterized for the new coordinate space.
    pub fn set_subtitle_layout(&mut self, layout: SubtitleLayout) -> Result<()> {
        if self.subtitle_layout != layout {
            self.renderer.set_subtitle_layout(layout)?;
            self.subtitle_layout = layout;
            self.subtitle_resolution.reset_budget();
            self.refresh_current_overlay();
        }
        Ok(())
    }

    pub fn subtitle_layout(&self) -> SubtitleLayout {
        self.subtitle_layout
    }

    pub fn set_subtitle_scale(&mut self, scale: f64) {
        let scale = normalize_subtitle_font_scale(scale);
        if (self.subtitle_font_scale - scale).abs() < 0.001 {
            return;
        }
        self.subtitle_font_scale = scale;
        self.refresh_current_overlay();
    }

    /// Shows subtitles later (positive) or earlier (negative) than their
    /// timestamps, embedded and external alike. Frames stay kept that much
    /// past their end, so a later subtitle is not dropped before it shows.
    pub fn set_subtitle_delay(&mut self, delay_micros: i64) {
        let delay_micros =
            delay_micros.clamp(-MAX_SUBTITLE_DELAY_MICROS, MAX_SUBTITLE_DELAY_MICROS);
        if self.subtitle_delay_micros == delay_micros {
            return;
        }
        self.subtitle_delay_micros = delay_micros;
        self.subtitles.lead = Duration::from_micros(delay_micros.max(0) as u64);
        self.refresh_current_overlay();
    }

    pub fn subtitle_delay_micros(&self) -> i64 {
        self.subtitle_delay_micros
    }

    /// The subtitle timeline's time at media time [pts]: the delay taken out.
    fn subtitle_time(&self, pts: Duration) -> Duration {
        let delay = self.subtitle_delay_micros;
        if delay >= 0 {
            pts.saturating_sub(Duration::from_micros(delay as u64))
        } else {
            pts.saturating_add(Duration::from_micros(delay.unsigned_abs()))
        }
    }

    /// What the subtitles say at the current media time, the delay applied:
    /// each text cue showing, in start order (bitmap subtitles have no text).
    pub fn subtitle_text_now(&self) -> Vec<SubtitleTextNow> {
        self.subtitles
            .spoken_at(self.subtitle_time(self.current_media_time))
    }

    /// Rasterize text subtitles at 2x precision without resizing the video or
    /// the displayed text. Enabled by default. Sustained subtitle CPU cost
    /// falls back to native resolution; large canvases also stay at native resolution.
    pub fn set_subtitle_supersampling(&mut self, enabled: bool) {
        self.subtitle_resolution.set_enabled(enabled);
        self.refresh_current_overlay();
    }

    /// Sets the fallback subtitle font. An empty family or path clears that
    /// half of the selection and restores the platform default.
    pub fn set_subtitle_font(&mut self, family: String, file_path: String) {
        let style = SubtitleStyleConfig {
            font_family: family,
            font_file_path: file_path,
            ..self.subtitle_style.clone()
        }
        .normalized();
        self.apply_subtitle_style(style);
    }

    pub fn set_subtitle_style(&mut self, style: SubtitleStyleConfig) {
        self.apply_subtitle_style(style);
    }

    pub fn subtitle_style(&self) -> &SubtitleStyleConfig {
        &self.subtitle_style
    }

    pub fn register_subtitle_font_bytes(&mut self, data: &[u8]) -> Result<u64> {
        if data.is_empty() || data.len() > MAX_MEMORY_SUBTITLE_FONT_BYTES {
            return Err(PlayerError::Playback(
                "subtitle memory font size is invalid".to_string(),
            ));
        }
        let registered_bytes = self
            .subtitle_memory_fonts
            .registered
            .values()
            .try_fold(0usize, |total, font| {
                total.checked_add(font.attachment.byte_len())
            });
        if registered_bytes
            .and_then(|total| total.checked_add(data.len()))
            .is_none_or(|total| total > MAX_MEMORY_SUBTITLE_FONT_TOTAL_BYTES)
        {
            return Err(PlayerError::Playback(
                "subtitle memory font total byte limit exceeded".to_string(),
            ));
        }
        let mut database = fontdb::Database::new();
        database.load_font_data(data.to_vec());
        let faces = database
            .faces()
            .map(|face| SubtitleMemoryFontFace {
                index: face.index,
                families: face
                    .families
                    .iter()
                    .map(|(family, _)| family.clone())
                    .collect(),
                post_script_name: face.post_script_name.clone(),
                weight: face.weight.0,
                italic: face.style == fontdb::Style::Italic,
                monospaced: face.monospaced,
            })
            .collect::<Vec<_>>();
        let mut families = faces
            .iter()
            .flat_map(|face| face.families.iter().cloned())
            .collect::<Vec<_>>();
        families.sort();
        families.dedup();
        if families.is_empty() {
            return Err(PlayerError::Playback(
                "subtitle memory font contains no faces".to_string(),
            ));
        }
        self.subtitle_memory_fonts.next_id = self.subtitle_memory_fonts.next_id.saturating_add(1);
        let id = self.subtitle_memory_fonts.next_id.max(1);
        self.subtitle_memory_fonts.registered.insert(
            id,
            SubtitleMemoryFontEntry {
                attachment: SubtitleFontAttachment::new(
                    format!("memory-subtitle-font-{id}"),
                    None,
                    families,
                    Arc::<[u8]>::from(data),
                ),
                faces,
            },
        );
        self.bump_subtitle_memory_font_registry_generation();
        Ok(id)
    }

    pub fn select_subtitle_memory_fonts(&mut self, ids: &[u64]) -> Result<()> {
        let mut seen = HashSet::with_capacity(ids.len());
        if ids.iter().any(|id| {
            *id == 0 || !self.subtitle_memory_fonts.registered.contains_key(id) || !seen.insert(*id)
        }) {
            return Err(PlayerError::Playback(
                "subtitle memory font selection contains an invalid id".to_string(),
            ));
        }
        if self.subtitle_memory_fonts.selected_ids == ids {
            return Ok(());
        }
        self.subtitle_memory_fonts.selected_ids.clear();
        self.subtitle_memory_fonts
            .selected_ids
            .extend_from_slice(ids);
        self.bump_subtitle_memory_font_selection_generation();
        Ok(())
    }

    pub fn clear_subtitle_memory_fonts(&mut self) {
        if self.subtitle_memory_fonts.registered.is_empty() {
            return;
        }
        self.subtitle_memory_fonts.registered.clear();
        self.subtitle_memory_fonts.selected_ids.clear();
        self.bump_subtitle_memory_font_selection_generation();
    }

    pub fn subtitle_memory_font_status(&self) -> SubtitleMemoryFontStatus {
        SubtitleMemoryFontStatus {
            registered_count: self.subtitle_memory_fonts.registered.len(),
            registered_bytes: self
                .subtitle_memory_fonts
                .registered
                .values()
                .map(|font| font.attachment.byte_len())
                .sum(),
            selected_count: self.subtitle_memory_fonts.selected_ids.len(),
            generation: self.subtitle_memory_fonts.generation,
            selected_ids: self.subtitle_memory_fonts.selected_ids.clone(),
        }
    }

    pub fn subtitle_memory_font_info(&self, id: u64) -> Option<SubtitleMemoryFontInfo> {
        let font = self.subtitle_memory_fonts.registered.get(&id)?;
        Some(SubtitleMemoryFontInfo {
            id,
            byte_len: font.attachment.byte_len(),
            faces: font.faces.clone(),
        })
    }

    fn bump_subtitle_memory_font_registry_generation(&mut self) {
        self.subtitle_memory_fonts.generation =
            self.subtitle_memory_fonts.generation.saturating_add(1);
    }

    fn bump_subtitle_memory_font_selection_generation(&mut self) {
        self.bump_subtitle_memory_font_registry_generation();
        self.subtitle_memory_fonts.selection_generation = self
            .subtitle_memory_fonts
            .selection_generation
            .saturating_add(1);
        let fonts = &mut self.subtitle_memory_fonts;
        fonts.selected = fonts
            .selected_ids
            .iter()
            .filter_map(|id| {
                fonts
                    .registered
                    .get(id)
                    .map(|entry| entry.attachment.clone())
            })
            .collect();
        let selection = self.danmaku_font_selection();
        if self.danmaku.set_font_selection(selection) {
            self.danmaku_planner.set_config(&self.danmaku);
        }
        self.clear_current_danmaku_state();
        self.bump_danmaku_generation();
        self.refresh_current_overlay();
    }

    fn danmaku_font_selection(&self) -> DanmakuFontSelection {
        DanmakuFontSelection::new(
            self.subtitle_memory_fonts.selection_generation,
            self.subtitle_memory_fonts.selected.clone(),
        )
    }

    fn apply_subtitle_style(&mut self, style: SubtitleStyleConfig) {
        let style = style.normalized();
        if self.subtitle_style == style {
            return;
        }
        self.subtitle_style = style;
        self.refresh_current_overlay();
    }

    pub fn set_danmaku_timeline(&mut self, timeline: DanmakuTimeline) {
        self.danmaku_session.replace_default_track(
            timeline,
            "default",
            DanmakuTrackSource::Unknown,
        );
        self.sync_danmaku_engine_timeline();
    }

    pub fn add_danmaku_track(
        &mut self,
        timeline: DanmakuTimeline,
        name: impl Into<String>,
        source: DanmakuTrackSource,
        offset_micros: i64,
    ) -> u64 {
        let track_id =
            self.danmaku_session
                .add_track_with_offset(timeline, name, source, offset_micros);
        self.sync_danmaku_engine_timeline();
        track_id
    }

    /// Inserts a viewer-sent live comment into the manual danmaku track,
    /// bordered to mark it as the viewer's own comment. `color_rgb` is
    /// `0xRRGGBB` (white when `None`); `position` defaults to the current
    /// playback time.
    pub fn send_danmaku(
        &mut self,
        text: impl Into<String>,
        color_rgb: Option<u32>,
        mode: DanmakuMode,
        position: Option<Duration>,
    ) -> Result<u64> {
        let text = text.into();
        if text.trim().is_empty() {
            return Err(PlayerError::Playback(
                "danmaku text must not be empty".to_string(),
            ));
        }
        let color = color_rgb.map_or(DanmakuColor::WHITE, |rgb| {
            DanmakuColor::rgb_u8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
        });
        let pts = position.unwrap_or(self.current_media_time);
        let item = DanmakuItem {
            id: 0,
            pts,
            text,
            mode,
            // A source size, scaled by the configured size like every other
            // comment; the configured size itself would be applied twice.
            font_size: crate::danmaku::LIVE_SOURCE_FONT_SIZE,
            color,
            opacity: 1.0,
            is_self: true,
            special: None,
        };
        let track_id = self
            .danmaku_session
            .push_live_item(item)
            .map_err(|error| PlayerError::Playback(error.to_string()))?;
        self.sync_danmaku_engine_timeline();
        Ok(track_id)
    }

    pub fn remove_danmaku_track(&mut self, track_id: u64) -> bool {
        let removed = self.danmaku_session.remove_track(track_id);
        if removed {
            self.sync_danmaku_engine_timeline();
        }
        removed
    }

    pub fn set_danmaku_track_enabled(&mut self, track_id: u64, enabled: bool) -> bool {
        let version = self.danmaku_session.version();
        let updated = self.danmaku_session.set_track_enabled(track_id, enabled);
        if self.danmaku_session.version() != version {
            self.sync_danmaku_engine_timeline();
        }
        updated
    }

    pub fn set_danmaku_track_offset(&mut self, track_id: u64, offset_micros: i64) -> bool {
        let version = self.danmaku_session.version();
        let updated = self
            .danmaku_session
            .set_track_offset(track_id, offset_micros);
        if self.danmaku_session.version() != version {
            self.sync_danmaku_engine_timeline();
        }
        updated
    }

    pub fn set_danmaku_global_offset(&mut self, offset_micros: i64) {
        if self.danmaku_session.global_offset() == offset_micros {
            return;
        }
        self.danmaku_session.set_global_offset(offset_micros);
        self.sync_danmaku_engine_timeline();
    }

    pub fn danmaku_tracks(&self) -> Vec<DanmakuTrackInfo> {
        self.danmaku_session.track_infos()
    }

    pub fn clear_danmaku(&mut self) {
        self.danmaku_session.clear();
        self.danmaku.clear_timeline();
        self.danmaku_planner.clear_timeline();
        self.clear_current_danmaku_state();
        self.bump_danmaku_generation();
    }

    /// Enables or disables danmaku planning and display. To keep planning
    /// while drawing on the host, use [`Self::set_danmaku_composited`].
    pub fn set_danmaku_enabled(&mut self, enabled: bool) {
        let mut config = self.danmaku.config().clone();
        config.enabled = enabled;
        self.set_danmaku_config(config);
    }

    pub fn set_danmaku_font(&mut self, family: impl Into<String>, file_path: impl Into<String>) {
        let mut config = self.danmaku.config().clone();
        config.custom_font_family = family.into();
        config.custom_font_file_path = file_path.into();
        self.set_danmaku_config(config);
    }

    pub fn set_danmaku_config(&mut self, config: DanmakuLayoutConfig) {
        let config = config.sanitized();
        let mut previous_with_size = self.danmaku.config().clone();
        previous_with_size.font_size = config.font_size;
        let size_only = previous_with_size == config && self.current_danmaku_prepared.is_some();
        match self.danmaku.apply_config(config.clone()) {
            DanmakuConfigChange::Unchanged => {}
            DanmakuConfigChange::PaintOnly => {
                // Apply paint on the display thread, including to incoming
                // plans. A pending font-size preview stays out of the worker.
                if let Some(prepared) = &mut self.current_danmaku_prepared {
                    Arc::make_mut(&mut prepared.prepared).apply_paint_config(self.danmaku.config());
                }
                if self.danmaku.config().enabled {
                    self.refresh_current_danmaku_plan_from_prepared();
                } else {
                    // A layout that was already being prepared may still
                    // complete after this call. Stop requesting more work and
                    // make every subsequent refresh keep the surface empty.
                    self.danmaku_planner.invalidate_requests();
                    self.danmaku_presentation = DanmakuPresentation::default();
                    self.danmaku_plan_replacement_pending = false;
                }
            }
            DanmakuConfigChange::Layout => {
                if size_only {
                    // Size-only results remain usable while dragging: scale them
                    // to the latest desired size. Keeping this generation also
                    // prevents continuous input from starving a long-running plan.
                    DanmakuFontSizeUpdate::retarget(
                        &mut self.danmaku_font_size_update,
                        Instant::now(),
                    );
                    self.refresh_current_danmaku_plan_from_prepared();
                    self.request_current_danmaku_plan_for_current_time();
                    return;
                }
                if let Some(prepared) = &mut self.current_danmaku_prepared {
                    Arc::make_mut(&mut prepared.prepared).apply_paint_config(&config);
                }
                self.danmaku_font_size_update = None;
                self.danmaku_planner.set_config(&self.danmaku);
                self.bump_danmaku_generation_for_config_change();
                self.refresh_current_danmaku_plan_from_prepared();
                // A paused player may not produce another video frame. Keep the
                // existing surface viewport and enqueue the replacement plan now so
                // display ticks can redraw the retained frame with the new settings.
                self.request_current_danmaku_plan_for_current_time();
            }
        }
    }

    pub fn danmaku_config(&self) -> Option<&DanmakuLayoutConfig> {
        Some(self.danmaku.config())
    }

    /// Whether the presenter includes danmaku in display and texture export frames.
    pub fn danmaku_composited(&self) -> bool {
        self.danmaku_composited
    }

    /// Enables presenter composition (the default). Set this to `false` when
    /// the host draws danmaku. Keep ticking or exporting to advance planning.
    /// Explicit [`Self::capture_frame_rgba_with_danmaku`] requests still include
    /// enabled danmaku. [`Self::set_danmaku_enabled`] controls planning itself.
    pub fn set_danmaku_composited(&mut self, composited: bool) {
        self.danmaku_composited = composited;
    }

    fn active_danmaku_window(&self) -> Option<&CurrentDanmakuPrepared> {
        self.current_danmaku_prepared.as_ref().filter(|window| {
            self.danmaku.config().enabled && self.danmaku_prepared_time_is_current(window)
        })
    }

    /// Shares the current layout window and generation with a host drawing on
    /// another thread. Returns `None` while disabled or awaiting a valid window.
    ///
    /// Call [`DfmPreparedLayout::frame_layout`] with the sampled media time and
    /// returned generation. Refresh this pair after ticks and config changes.
    /// Old snapshots are immutable, even across seeks or paint-only changes.
    pub fn danmaku_prepared(&self) -> Option<(Arc<DfmPreparedLayout>, u64)> {
        let current = self.active_danmaku_window()?;
        Some((Arc::clone(&current.prepared), current.key.generation))
    }

    /// Queries placements in the prepared viewport, including letterbox bars.
    /// Returns `None` without an active window and an empty layout for a time
    /// outside its bounds. This does not advance playback or prepare a window.
    pub fn danmaku_frame_layout(&self, media_time: Duration) -> Option<DanmakuFrameLayout> {
        let window = self.active_danmaku_window()?;
        let key = window.key;
        if media_time < window.window_start || media_time > window.window_end {
            return Some(DanmakuFrameLayout::empty(
                media_time,
                key.generation,
                key.viewport,
            ));
        }
        Some(window.prepared.frame_layout(media_time, key.generation))
    }

    /// Switches the neural luma upscaler at runtime. Backends without an
    /// upscaler implementation ignore the request.
    pub fn set_luma_upscaler(&mut self, mode: crate::renderer::pipeline::LumaUpscalerMode) {
        self.renderer.set_luma_upscaler(mode);
    }

    /// Reports the upscaler modes and shader capabilities supported by the
    /// active renderer and GPU device.
    pub fn supported_upscalers(&self) -> crate::renderer::pipeline::UpscalerCapabilities {
        self.renderer.supported_upscalers()
    }

    /// Diagnostics detail for the active luma upscaler: `(inactive_or_degraded_reason, engine_label)`.
    pub fn upscaler_status_detail(&self) -> (Option<String>, Option<&'static str>) {
        self.renderer.upscaler_status_detail()
    }

    /// Snapshot of renderer runtime counters including active upscaler backend
    /// status and GPU duration.
    pub fn renderer_runtime_stats(&self) -> crate::core::RendererRuntimeStats {
        self.renderer.runtime_stats()
    }

    /// Parses `bytes` (an Erika `.esr` network or an mpv hook shader such as
    /// FSRCNNX) and installs it for `LumaUpscalerMode::Custom`.
    pub fn load_custom_upscaler_model(&mut self, name: &str, bytes: &[u8]) -> Result<()> {
        let model = crate::renderer::sr::catalog::load_custom(name, bytes)?;
        let optimized = crate::renderer::sr::fold::optimize(&model);
        self.renderer
            .set_custom_upscaler_model(Some(std::sync::Arc::new(optimized)));
        Ok(())
    }

    pub fn clear_custom_upscaler_model(&mut self) {
        self.renderer.set_custom_upscaler_model(None);
    }

    /// Parses `bytes` (mpv `//!HOOK MAIN` GLSL or WGSL) and installs it as the
    /// active RGB post-processing filter applied to the video picture before
    /// subtitle and danmaku overlays.
    pub fn load_post_process_shader(&mut self, name: &str, bytes: &[u8]) -> Result<()> {
        let shader = crate::renderer::post_process::PostProcessShader::parse(name, bytes)?;
        self.renderer
            .set_post_process_shader(Some(std::sync::Arc::new(shader)));
        Ok(())
    }

    /// Disables the active RGB post-processing filter.
    pub fn clear_post_process_shader(&mut self) {
        self.renderer.set_post_process_shader(None);
    }

    /// Runtime status of the active RGB post-processing filter.
    pub fn post_process_status(&self) -> crate::renderer::post_process::PostProcessRuntimeInfo {
        self.renderer.post_process_status()
    }

    pub fn set_output_headroom(&mut self, headroom: f32, known: bool) {
        self.renderer.set_output_headroom(headroom, known);
    }

    pub fn add_external_subtitle(&self, uri: impl Into<String>) -> Result<SubtitleTrackConfig> {
        self.player.add_external_subtitle(uri)
    }

    pub fn remove_subtitle_track(&self, track_id: i64) -> Result<()> {
        self.player.remove_subtitle_track(track_id)
    }

    pub fn select_audio_track(&mut self, track_id: Option<i64>) -> Result<()> {
        let quiesced = self.quiesce_frame_output("select_audio_track")?;
        let result = self.player.select_audio_track(track_id);
        let rate_result = self.commit_pending_playback_rate_now();
        self.reset_audio_output();
        self.bump_danmaku_generation();
        self.clear_playback_visual_state(
            self.current_media_time,
            TransitionFramePolicy::PreserveTrackSwitchFrame,
        );
        let transition = self.finish_frame_output_transition("select_audio_track", quiesced, true);
        result.and(rate_result).and(transition)
    }

    pub fn select_subtitle_track(&mut self, track_id: Option<i64>) -> Result<()> {
        if !self.player.tracks().is_empty() && self.player.track_selection().subtitle == track_id {
            return Ok(());
        }
        if track_id.is_none() && !self.player.has_open_media() {
            // Nothing is open, so no subtitle is shown: nothing to quiesce.
            return self.player.select_subtitle_track(None);
        }
        let quiesced = self.quiesce_frame_output("select_subtitle_track")?;
        let result = self.player.select_subtitle_track(track_id);
        let rate_result = self.commit_pending_playback_rate_now();
        self.reset_audio_output();
        self.bump_danmaku_generation();
        self.clear_playback_visual_state(
            self.current_media_time,
            TransitionFramePolicy::PreserveTrackSwitchFrame,
        );
        let transition =
            // Selecting a track can emit its current cue while output is
            // quiesced. Keep that cue; stale audio/subtitle generations are
            // filtered by their normal pumps after the barrier.
            self.finish_frame_output_transition("select_subtitle_track", quiesced, false);
        result.and(rate_result).and(transition)
    }

    pub fn tracks(&self) -> Vec<TrackInfo> {
        self.player.tracks()
    }

    pub fn track_selection(&self) -> TrackSelection {
        self.player.track_selection()
    }

    /// Render with a clock sample captured before pumping audio/video. Hosts
    /// with a display target should prefer `render_tick_at` to account for
    /// callback/queue latency and the time until the frame is displayed.
    pub fn render_tick(&mut self, time_seconds: f64) -> Result<PresenterStats> {
        self.render_tick_with_presentation_time(time_seconds, None)
    }

    /// Render using the display's target instant, independent of queue/pump
    /// latency. This only samples the shared playback clock; it never advances
    /// or re-anchors that clock, including while paused or after a seek.
    pub fn render_tick_at(
        &mut self,
        time_seconds: f64,
        presentation_time: Instant,
    ) -> Result<PresenterStats> {
        self.render_tick_with_presentation_time(time_seconds, Some(presentation_time))
    }

    fn render_tick_with_presentation_time(
        &mut self,
        time_seconds: f64,
        presentation_time: Option<Instant>,
    ) -> Result<PresenterStats> {
        let tick_started = Instant::now();
        let untimed_sample = presentation_time.is_none().then(|| {
            let snapshot = self.player.playback_snapshot();
            RenderTickClockSample {
                snapshot,
                sampled_at: Instant::now(),
            }
        });
        if self.audio_only_tick_active {
            if self.resume_pending {
                self.try_resume_video_decode();
            } else if self.video_decode_resume_attempts < MAX_VIDEO_DECODE_RESUME_ATTEMPTS {
                // Returning to the foreground can race the layer's first
                // drawable. Arm the resume on this tick and let a later tick
                // perform the decoder seek/flush after the surface is ready.
                self.discard_pending_video_frames();
                self.resume_pending = true;
                trace::diagnostic(
                    serde_json::json!({
                        "event": "player_video_decode",
                        "stage": "resume_pending",
                        "reason": "foreground_render_tick",
                    })
                    .to_string(),
                );
            }
            // Once the attempt budget is spent the resume stays disarmed until
            // the next background tick opens a new foreground window, so a
            // wedged worker cannot be re-probed on every display frame.
        } else {
            self.resume_pending = false;
            self.video_decode_resume_attempts = 0;
        }
        let frame_time = presentation_time.unwrap_or_else(|| {
            untimed_sample
                .as_ref()
                .expect("untimed tick sample")
                .sampled_at
        });
        self.presentation.on_tick(frame_time);
        self.commit_pending_playback_rate()?;
        let pump_started = Instant::now();
        self.pump_frame_inputs(Some(frame_time), untimed_sample);

        let plan_started = Instant::now();
        self.refresh_stale_danmaku_plan();
        self.trace_current_danmaku_motion(time_seconds);
        self.last_danmaku_plan_duration = plan_started.elapsed();
        self.last_pump_duration = pump_started.elapsed();
        let plan_time = self
            .danmaku_presentation
            .plan
            .as_ref()
            .map(|plan| plan.media_time);
        let plan_generation = self
            .danmaku_presentation
            .plan
            .as_ref()
            .map(|plan| plan.generation);
        let plan_items = self
            .danmaku_presentation
            .plan
            .as_ref()
            .map_or(0, |plan| plan.items.len());
        self.trace_danmaku_time(
            "render_context",
            self.current_media_time,
            self.current_generation,
            Some(self.player.current_media_time()),
            None,
            plan_time,
            plan_generation,
            plan_items,
        );

        let hud_overlay = if self.debug_hud.enabled() {
            let hud_snapshot = self.debug_hud_snapshot();
            let hud_viewport = self
                .current_overlay
                .as_ref()
                .map(|overlay| overlay.viewport)
                .or_else(|| {
                    self.current_surface_metrics.map(|metrics| {
                        OverlayViewport::new(
                            metrics.physical_extent.width,
                            metrics.physical_extent.height,
                        )
                    })
                });
            let hud_plane = hud_viewport.and_then(|viewport| {
                self.debug_hud
                    .update(
                        Instant::now(),
                        viewport.width,
                        viewport.height,
                        hud_snapshot,
                    )
                    .cloned()
            });
            hud_plane.map(|plane| {
                let viewport = hud_viewport.expect("HUD requires a viewport");
                let mut overlay =
                    self.current_overlay
                        .as_deref()
                        .cloned()
                        .unwrap_or_else(|| OverlayFrame {
                            pts: self.current_media_time,
                            viewport,
                            subtitle_planes: Vec::new(),
                            subtitle_alpha_planes: Vec::new(),
                            subtitle_changed: false,
                        });
                overlay.subtitle_planes.push(plane);
                overlay
            })
        } else {
            None
        };
        let render_overlay = hud_overlay.as_ref().or(self.current_overlay.as_deref());
        let overlay_owner = if hud_overlay.is_none() {
            self.current_overlay
                .as_ref()
                .and_then(CurrentOverlay::shared_owner)
        } else {
            None
        };
        let danmaku = self
            .danmaku_presentation
            .plan
            .as_ref()
            .filter(|_| self.danmaku_composited);
        let context = RenderFrameContext::new(self.current_media_time, self.current_generation)
            .overlay(render_overlay)
            .danmaku(danmaku)
            .output_size(
                self.current_surface_metrics
                    .map_or(0, |metrics| metrics.physical_extent.width),
                self.current_surface_metrics
                    .map_or(0, |metrics| metrics.physical_extent.height),
            );
        if self.resume_pending && !self.surface_is_ready() {
            self.last_render_duration = Duration::ZERO;
            self.last_render_current_duration = Duration::ZERO;
            self.last_render_test_duration = Duration::ZERO;
            self.last_tick_duration = tick_started.elapsed();
            return Ok(self.stats());
        }
        let render_started = Instant::now();
        let render_result = if let Some(owner) = overlay_owner {
            self.renderer.render_current_frame_shared(context, owner)
        } else {
            self.renderer.render_current_frame(context)
        };
        self.last_render_current_duration = render_started.elapsed();
        self.last_render_duration = self.last_render_current_duration;
        self.last_render_test_duration = Duration::ZERO;
        match render_result {
            Ok(true) => {
                self.record_video_presentation(frame_time);
            }
            Ok(false) => {
                if self.render_test_pattern_when_idle {
                    let render_started = Instant::now();
                    self.renderer.render_test_frame(time_seconds)?;
                    self.last_render_test_duration = render_started.elapsed();
                    self.last_render_duration = self.last_render_test_duration;
                    self.stats.rendered_test_frames += 1;
                }
            }
            Err(error) => {
                self.stats.render_failures += 1;
                return Err(error);
            }
        }

        self.last_tick_duration = tick_started.elapsed();
        if trace::enabled() {
            let renderer = self.renderer.runtime_stats();
            let audio = self.audio.snapshot();
            trace::log(format!(
                "[erika-presenter-trace] stage=render_tick media={} player={} gen={} playing={} tick_ms={:.3} pump_ms={:.3} audio_ms={:.3} subtitle_ms={:.3} video_ms={:.3} clock_ms={:.3} plan_ms={:.3} render_ms={:.3} render_current_ms={:.3} render_test_ms={:.3} stats_video={} stats_audio={} stats_subtitle={} stats_overlay={} renderer_rendered={} renderer_offscreen={} renderer_gpu_ms={:.3} audio_queued={} audio_queued_ms={} audio_underflow={} output={}x{} danmaku_items={}",
                duration_label(Some(self.current_media_time)),
                duration_label(Some(self.player.current_media_time())),
                self.current_generation,
                self.is_playing(),
                self.last_tick_duration.as_secs_f64() * 1000.0,
                self.last_pump_duration.as_secs_f64() * 1000.0,
                self.last_audio_pump_duration.as_secs_f64() * 1000.0,
                self.last_subtitle_pump_duration.as_secs_f64() * 1000.0,
                self.last_video_pump_duration.as_secs_f64() * 1000.0,
                self.last_clock_sync_duration.as_secs_f64() * 1000.0,
                self.last_danmaku_plan_duration.as_secs_f64() * 1000.0,
                self.last_render_duration.as_secs_f64() * 1000.0,
                self.last_render_current_duration.as_secs_f64() * 1000.0,
                self.last_render_test_duration.as_secs_f64() * 1000.0,
                self.stats.decoded_video_frames,
                audio.combine(self.stats).pushed_audio_frames,
                self.stats.decoded_subtitle_frames,
                self.stats.overlay_frames,
                renderer.rendered_frames,
                renderer.offscreen_frames,
                renderer.last_gpu_duration.as_secs_f64() * 1000.0,
                audio
                    .clock
                    .map(|snapshot| snapshot.queued_frames)
                    .unwrap_or(0),
                audio
                    .clock
                    .and_then(|snapshot| snapshot.queued_duration)
                    .map(|duration| duration.as_secs_f64() * 1000.0)
                    .unwrap_or(0.0),
                audio
                    .clock
                    .map(|snapshot| snapshot.underflow_frames)
                    .unwrap_or(0),
                self.current_surface_metrics
                    .map_or(0, |metrics| metrics.physical_extent.width),
                self.current_surface_metrics
                    .map_or(0, |metrics| metrics.physical_extent.height),
                self.danmaku_presentation
                    .plan
                    .as_ref()
                    .map_or(0, |plan| plan.items.len()),
            ));
        }
        Ok(self.stats())
    }

    /// Pumps subtitles, video and audio, then applies one clock sample. Plain
    /// render ticks retain their pre-pump clock epoch; captures can sample now.
    fn pump_frame_inputs(
        &mut self,
        presentation_time: Option<Instant>,
        untimed_sample: Option<RenderTickClockSample>,
    ) {
        self.refresh_video_decoder_status();

        let subtitle_started = Instant::now();
        self.pump_subtitles();
        self.last_subtitle_pump_duration = subtitle_started.elapsed();

        let video_started = Instant::now();
        self.pump_video();
        self.last_video_pump_duration = video_started.elapsed();

        let audio_started = Instant::now();
        self.pump_audio();
        self.last_audio_pump_duration = audio_started.elapsed();

        let sync_started = Instant::now();
        let latest = self.player.playback_snapshot();
        let sample = match untimed_sample {
            Some(sample) => sample.after_pump(latest),
            None => RenderTickClockSample {
                snapshot: latest,
                sampled_at: presentation_time.unwrap_or_else(Instant::now),
            },
        };
        self.apply_playback_snapshot(&sample.snapshot, Some(sample.sampled_at));
        self.last_clock_sync_duration = sync_started.elapsed();
    }

    /// Drive background playback and suspend video decode. Continue ticking
    /// through play, seek and rate transitions. The native output owner
    /// services PCM and clock feedback while the display is unavailable.
    pub fn audio_only_tick(&mut self) -> Result<PresenterStats> {
        let tick_started = Instant::now();
        self.commit_pending_playback_rate()?;
        // A background tick starts a new foreground-resume window. If a
        // previous foreground attempt failed, do not carry its pending flag or
        // its spent attempt budget into the next foreground frame.
        self.resume_pending = false;
        self.video_decode_resume_attempts = 0;
        if !self.audio_only_tick_active {
            self.player.set_video_decode_suspended(true)?;
            self.discard_pending_video_frames();
            self.audio_only_tick_active = true;
        }
        let pump_started = Instant::now();
        self.last_subtitle_pump_duration = Duration::ZERO;
        self.last_video_pump_duration = Duration::ZERO;
        let audio_started = Instant::now();
        self.pump_audio();
        self.last_audio_pump_duration = audio_started.elapsed();
        let sync_started = Instant::now();
        self.sync_media_time_from_player();
        self.last_clock_sync_duration = sync_started.elapsed();
        self.last_danmaku_plan_duration = Duration::ZERO;
        self.last_render_duration = Duration::ZERO;
        self.last_render_current_duration = Duration::ZERO;
        self.last_render_test_duration = Duration::ZERO;
        self.last_pump_duration = pump_started.elapsed();
        self.last_tick_duration = tick_started.elapsed();
        Ok(self.stats())
    }

    fn discard_pending_video_frames(&self) {
        while self.video_frames.try_recv().is_ok() {}
    }

    /// Clears the resume bookkeeping across a boundary that replaces or
    /// retires the playback engine.
    ///
    /// `open` builds a fresh engine and `close` retires the worker, and a new
    /// engine starts with video decode running, so the presenter owes it no
    /// resume.
    fn reset_video_decode_resume_state(&mut self) {
        self.audio_only_tick_active = false;
        self.resume_pending = false;
        self.video_decode_resume_attempts = 0;
    }

    /// Drops an in-flight resume attempt without forgetting that the worker
    /// still has video decode suspended.
    ///
    /// `stop` and a stopped-at-end replay reuse the current engine, and
    /// neither clears its `video_decode_suspended` flag. Clearing
    /// `audio_only_tick_active` here would desynchronize the presenter from
    /// the worker: no later foreground tick would owe a resume, so playback
    /// would stay audio-only with a frozen frame until the app is backgrounded
    /// again. Resetting the budget lets the next foreground window retry from
    /// scratch.
    fn cancel_pending_video_decode_resume(&mut self) {
        self.resume_pending = false;
        self.video_decode_resume_attempts = 0;
    }

    fn surface_is_ready(&self) -> bool {
        let Some(metrics) = self.current_surface_metrics else {
            return false;
        };
        let renderer = self.renderer.runtime_stats();
        metrics.physical_extent.width > 0
            && metrics.physical_extent.height > 0
            && renderer.attached
            && renderer.surface_width > 0
            && renderer.surface_height > 0
    }

    fn try_resume_video_decode(&mut self) {
        if !self.surface_is_ready() {
            return;
        }
        self.resume_video_decode_now();
    }

    fn resume_video_decode_now(&mut self) {
        self.discard_pending_video_frames();
        match self.player.set_video_decode_suspended(false) {
            Ok(_) => {
                self.audio_only_tick_active = false;
                self.resume_pending = false;
                self.video_decode_resume_attempts = 0;
                trace::diagnostic(
                    serde_json::json!({
                        "event": "player_video_decode",
                        "stage": "resumed_at_keyframe",
                    })
                    .to_string(),
                );
            }
            Err(error) => self.note_video_decode_resume_failure(&error.to_string()),
        }
    }

    /// Accounts for one failed foreground resume and decides whether the next
    /// display tick may try again.
    ///
    /// A worker timeout or transient lifecycle race must not turn the render
    /// loop into a terminal C ABI error, so the attempt is retried instead of
    /// propagated. The budget bounds that retry: a disconnected or hung
    /// playback worker never recovers, and probing it on every display frame
    /// would send one IPC command and one seek/flush per frame while each
    /// attempt can stall the render queue for the frame-output barrier
    /// timeout.
    fn note_video_decode_resume_failure(&mut self, reason: &str) {
        self.video_decode_resume_attempts = self.video_decode_resume_attempts.saturating_add(1);
        let exhausted = self.video_decode_resume_attempts >= MAX_VIDEO_DECODE_RESUME_ATTEMPTS;
        if exhausted {
            // Leave the decoder suspended and keep rendering the last frame
            // with audio; a later background/foreground cycle reopens the
            // window with a fresh budget.
            self.resume_pending = false;
        }
        trace::diagnostic(
            serde_json::json!({
                "event": "player_video_decode",
                "stage": if exhausted {
                    "resume_abandoned"
                } else {
                    "resume_retry_pending"
                },
                "reason": reason,
                "attempt": self.video_decode_resume_attempts,
                "maxAttempts": MAX_VIDEO_DECODE_RESUME_ATTEMPTS,
            })
            .to_string(),
        );
    }

    fn debug_hud_snapshot(&self) -> DebugHudSnapshot {
        let selection = self.player.track_selection();
        let tracks = self.player.tracks();
        let selected = selection
            .video
            .and_then(|selected| tracks.iter().find(|track| track.id == selected));
        let selected_audio = selection
            .audio
            .and_then(|selected| tracks.iter().find(|track| track.id == selected));
        let renderer = self.renderer.runtime_stats();
        let audio = self.audio.snapshot();
        let clock = audio.clock;
        let output = self.renderer.output_status();
        let audio_runtime = audio.runtime;
        let surface = self.current_surface_metrics;
        let decoder = self.latest_video_decoder.as_ref();
        DebugHudSnapshot {
            codec: selected.as_ref().and_then(|track| track.codec.clone()),
            width: selected.as_ref().map_or(0, |track| track.width),
            height: selected.as_ref().map_or(0, |track| track.height),
            bit_rate: selected.as_ref().and_then(|track| track.bit_rate),
            nominal_fps: selected
                .as_ref()
                .and_then(|track| track.frame_rate.as_ref())
                .map(|rate| rate.frames_per_second()),
            pixel_format: selected
                .as_ref()
                .and_then(|track| track.pixel_format.clone()),
            profile: selected.as_ref().and_then(|track| track.profile.clone()),
            decoder_requested_backend: decoder
                .map(|event| event.requested_backend.as_str().to_string()),
            decoder_previous_backend: decoder
                .and_then(|event| event.previous_backend)
                .map(|backend| backend.as_str().to_string()),
            decoder_active_backend: decoder.map(|event| event.active_backend.as_str().to_string()),
            decoder_codec: decoder.and_then(|event| event.codec.clone()),
            decoder_pixel_format: decoder.and_then(|event| event.pixel_format.clone()),
            decoder_line_sizes: decoder.and_then(|event| event.line_sizes),
            decoder_fallback_count: decoder.map_or(0, |event| event.fallback_count),
            decoder_stage: decoder.map(|event| event.stage.clone()),
            decoder_reason: decoder.and_then(|event| event.reason.clone()),
            player_state: format!("{:?}", self.player.state()).to_lowercase(),
            media_time: self.current_media_time,
            duration: self.player.duration(),
            playback_rate: self.playback_rate,
            surface_width: surface.map_or(0, |metrics| metrics.physical_extent.width),
            surface_height: surface.map_or(0, |metrics| metrics.physical_extent.height),
            decoded_video_frames: self.stats.decoded_video_frames,
            rendered_video_frames: self.stats.rendered_video_frames,
            dropped_video_frames: self.stats.video_frame_backpressure_drops,
            hardware_video_frames: renderer.hardware_video_frames,
            software_video_frames: renderer.software_video_frames,
            zero_copy_video_frames: renderer.zero_copy_video_frames,
            direct_zero_copy_video_frames: renderer.direct_zero_copy_video_frames,
            shared_handle_video_frames: renderer.shared_handle_video_frames,
            cpu_video_frame_fallbacks: renderer.cpu_video_frame_fallbacks,
            import_failures: self.stats.import_failures,
            render_failures: self.stats.render_failures,
            render_duration: self.last_render_duration,
            gpu_duration: renderer.last_gpu_duration,
            audio_queued_frames: clock.map_or(0, |snapshot| snapshot.queued_frames),
            audio_queued_duration: clock.and_then(|snapshot| snapshot.queued_duration),
            audio_underflow_frames: clock.map_or(0, |snapshot| snapshot.underflow_frames),
            audio_codec: selected_audio
                .as_ref()
                .and_then(|track| track.codec.clone()),
            audio_sample_rate: selected_audio.as_ref().map_or(0, |track| track.sample_rate),
            audio_channels: selected_audio.as_ref().map_or(0, |track| track.channels),
            audio_recovery_state: audio_runtime.recovery_state.as_str().to_string(),
            hdr_output_active: renderer.hdr10_output_active,
            output_encoding: output.active_encoding.label().to_string(),
            output_format: output.surface_format.label().to_string(),
            output_headroom: output.active_headroom,
            output_fallback: output.fallback_reason.label().to_string(),
            danmaku_items: self
                .danmaku_presentation
                .plan
                .as_ref()
                .map_or(0, |plan| plan.items.len()),
            gpu_adapter: self.renderer.gpu_adapter_label(),
            upscaler_mode: renderer.upscaler_mode.label(),
            upscaler_backend: self
                .renderer
                .upscaler_status_detail()
                .1
                .map(str::to_string)
                .unwrap_or_else(|| format!("{:?}", renderer.upscaler_backend).to_lowercase()),
            upscaled_frames: renderer.upscaled_frames,
            upscaler_fallbacks: renderer.upscaler_fallbacks,
        }
    }

    fn refresh_video_decoder_status(&mut self) {
        while let Ok(event) = self.player_events.try_recv() {
            if let crate::core::PlayerEvent::VideoDecoderChanged(event) = event {
                self.latest_video_decoder = Some(event);
            }
        }
    }

    /// Captures video and subtitles as tightly packed SDR RGBA8 pixels.
    ///
    /// Danmaku and the debug HUD are excluded. Returns `None` until a video
    /// frame is available; no display surface is required.
    pub fn capture_frame_rgba(&mut self, width: u32, height: u32) -> Result<Option<Vec<u8>>> {
        self.capture_frame_rgba_impl(width, height, false)
    }

    /// Captures video, subtitles and enabled danmaku as SDR RGBA8 pixels.
    ///
    /// Danmaku uses the current playback time and the requested pixel viewport
    /// (scale factor 1), independently of any display surface or render ticks.
    /// Layout is prepared synchronously in cached timeline windows. The debug
    /// HUD is excluded. Capture does not start the audio device or drive
    /// playback transitions. Use render or audio-only ticks for those.
    /// See [`Self::capture_frame_rgba`] for pixel layout and return semantics.
    pub fn capture_frame_rgba_with_danmaku(
        &mut self,
        width: u32,
        height: u32,
    ) -> Result<Option<Vec<u8>>> {
        self.capture_frame_rgba_impl(width, height, true)
    }

    fn capture_frame_rgba_impl(
        &mut self,
        width: u32,
        height: u32,
        include_danmaku: bool,
    ) -> Result<Option<Vec<u8>>> {
        if width == 0 || height == 0 {
            return Err(PlayerError::Renderer(
                "capture size must be non-zero".to_string(),
            ));
        }

        self.pump_subtitles();
        self.pump_video();
        self.sync_media_time_from_player();

        // Capture is a real render target with its own pixel viewport. Reusing
        // the surface-sized overlay here would scale a stale subtitle atlas, so
        // rebuild the regular subtitle overlay for the requested target.
        let capture_overlay = self.capture_overlay(width, height);
        // Use the capture engine's cached layout, not the surface's async plan:
        // a headless host may never render a tick, and capture dimensions can
        // differ from the surface. This leaves on-screen preparation untouched.
        let capture_danmaku = if include_danmaku {
            self.capture_danmaku_plan(DanmakuViewport::new(width, height))
        } else {
            None
        };

        let context = RenderFrameContext::new(self.current_media_time, self.current_generation)
            .overlay(Some(&capture_overlay))
            .danmaku(capture_danmaku.as_ref())
            .output_size(width, height);
        self.renderer
            .capture_current_frame(context, width, height)
            .map(|capture| capture.map(|capture| capture.rgba))
    }

    /// Lays out danmaku for an RGBA capture synchronously, so the first
    /// capture already contains its comments. Placement history survives
    /// layout-setting changes and sub-2px size changes, as on screen; timeline,
    /// font, seek and track changes drop the whole state.
    fn capture_danmaku_plan(&mut self, viewport: DanmakuViewport) -> Option<DanmakuRenderPlan> {
        if !self.danmaku.config().enabled {
            return None;
        }
        let media_time = self.current_media_time;
        let generation = self.current_generation;
        let capture = self
            .capture_danmaku
            .get_or_insert_with(|| CaptureDanmakuState {
                engine: self.danmaku.detached(),
                viewport: None,
                window_start: Duration::ZERO,
                window_end: Duration::ZERO,
            });
        let config_change = if capture.engine.config() == self.danmaku.config() {
            DanmakuConfigChange::Unchanged
        } else {
            capture.engine.sync_settings(self.danmaku.settings())
        };
        let needs_prepare = config_change == DanmakuConfigChange::Layout
            || capture
                .viewport
                .is_none_or(|prepared| danmaku_viewport_requires_relayout(prepared, viewport))
            || media_time < capture.window_start
            || capture.window_end.saturating_sub(media_time) <= DANMAKU_PREPARE_REFRESH_MARGIN;
        if needs_prepare {
            let (window, window_start, window_end) = danmaku_plan_window(
                &self.danmaku_session.layout_source(),
                media_time,
                self.danmaku.config(),
                viewport,
            );
            capture.engine.sync_timeline(&window);
            capture.engine.prepare(viewport, generation);
            capture.viewport = Some(viewport);
            capture.window_start = window_start;
            capture.window_end = window_end;
        }
        let prepared_viewport = capture.viewport?;
        let mut plan = capture
            .engine
            .render_plan(media_time, prepared_viewport, generation);
        plan.retarget(viewport);
        Some(plan)
    }

    /// Exports video and subtitles into a native GPU texture. Enabled danmaku
    /// are included when [`Self::danmaku_composited`] is true.
    ///
    /// No surface or pixel readback is involved. Returns `None` before the
    /// first video frame. Select `WgpuFallback`; currently implemented for
    /// Linux Vulkan OPAQUE_FD and Apple Metal. Native handles and synchronization
    /// rules are documented on [`crate::ExternalTextureFrame`].
    ///
    /// Call once per host frame instead of `render_tick`: each call pumps
    /// subtitles, video and audio. `content_scale` is the host's physical
    /// pixels per logical point, as for `resize_surface`. Danmaku uses the same
    /// background planner as on-screen playback, so after a seek, track or size
    /// change comments can appear a few frames later. Without an attached
    /// surface, danmaku is planned for the export size.
    pub fn export_frame_texture(
        &mut self,
        width: u32,
        height: u32,
        content_scale: f64,
    ) -> Result<Option<crate::core::ExternalTextureFrame>> {
        // Before any playback work: an export that cannot be rendered must
        // not pump media or move the danmaku viewport.
        self.renderer.validate_export_texture_size(width, height)?;
        if self.audio_only_tick_active {
            // An export target is a foreground video sink even without a
            // window surface, so resume at once, with the same attempt budget
            // as foreground display ticks.
            if self.video_decode_resume_attempts < MAX_VIDEO_DECODE_RESUME_ATTEMPTS {
                self.resume_video_decode_now();
            }
        } else {
            self.resume_pending = false;
            self.video_decode_resume_attempts = 0;
        }
        let tick_started = Instant::now();
        self.presentation.on_tick(tick_started);
        self.commit_pending_playback_rate()?;
        // Set before pumping, so a new video frame already plans for it.
        let viewport =
            surface_metrics_to_viewport(SurfaceMetrics::new(width, height, content_scale));
        self.export_danmaku_viewport = Some(viewport);
        let pump_started = Instant::now();
        self.pump_frame_inputs(None, None);

        let plan_started = Instant::now();
        if self.current_surface_metrics.is_none() && self.current_danmaku_viewport != Some(viewport)
        {
            // Paused playback produces no new frame; move the layout here.
            self.move_danmaku_viewport(viewport);
        }
        self.refresh_stale_danmaku_plan();
        self.last_danmaku_plan_duration = plan_started.elapsed();
        self.last_pump_duration = pump_started.elapsed();

        let overlay = self.capture_overlay(width, height);
        let retargeted;
        let danmaku = match self
            .danmaku_presentation
            .plan
            .as_ref()
            .filter(|_| self.danmaku_composited)
        {
            Some(plan) if plan.viewport != viewport => {
                let mut plan = plan.clone();
                plan.retarget(viewport);
                retargeted = plan;
                Some(&retargeted)
            }
            plan => plan,
        };
        let context = RenderFrameContext::new(self.current_media_time, self.current_generation)
            .overlay(Some(&overlay))
            .danmaku(danmaku)
            .output_size(width, height);
        let render_started = Instant::now();
        let result = self
            .renderer
            .export_current_frame_texture(context, width, height);
        self.last_render_current_duration = render_started.elapsed();
        self.last_render_duration = self.last_render_current_duration;
        self.last_render_test_duration = Duration::ZERO;
        self.last_tick_duration = tick_started.elapsed();
        let frame = result.inspect_err(|_| self.stats.render_failures += 1)?;
        if frame.is_some() {
            self.record_video_presentation(Instant::now());
        }
        Ok(frame)
    }

    /// The same composite as [`Self::export_frame_texture`], delivered as a
    /// linear dma-buf (Linux).
    ///
    /// The host imports the descriptor with its own graphics API (GTK's
    /// `GdkDmabufTexture`, EGL, a compositor) instead of importing a Vulkan
    /// image into a second device: nothing to duplicate, no device to match.
    /// Call once per host frame instead of `render_tick`, as
    /// `export_frame_texture`; it drives subtitles, video and audio alike.
    ///
    /// ```no_run
    /// # use erika::presenter::PresenterRuntime;
    /// # fn tick(presenter: &mut PresenterRuntime) -> Result<(), Box<dyn std::error::Error>> {
    /// if let Some(frame) = presenter.export_frame_dmabuf(1280, 720, 1.0)? {
    ///     // fourcc = ABGR8888, modifier = 0, one plane, frame.stride() apart.
    ///     let fd = frame.into_fd();
    ///     # let _ = fd;
    /// }
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    pub fn export_frame_dmabuf(
        &mut self,
        width: u32,
        height: u32,
        content_scale: f64,
    ) -> Result<Option<crate::core::DmabufFrame>> {
        // As `export_frame_texture`: validate before doing playback work.
        self.renderer.validate_export_texture_size(width, height)?;
        if self.audio_only_tick_active {
            if self.video_decode_resume_attempts < MAX_VIDEO_DECODE_RESUME_ATTEMPTS {
                self.resume_video_decode_now();
            }
        } else {
            self.resume_pending = false;
            self.video_decode_resume_attempts = 0;
        }
        let tick_started = Instant::now();
        self.presentation.on_tick(tick_started);
        self.commit_pending_playback_rate()?;
        let viewport =
            surface_metrics_to_viewport(SurfaceMetrics::new(width, height, content_scale));
        self.export_danmaku_viewport = Some(viewport);
        let pump_started = Instant::now();
        self.pump_frame_inputs(None, None);

        let plan_started = Instant::now();
        if self.current_surface_metrics.is_none() && self.current_danmaku_viewport != Some(viewport)
        {
            self.move_danmaku_viewport(viewport);
        }
        self.refresh_stale_danmaku_plan();
        self.last_danmaku_plan_duration = plan_started.elapsed();
        self.last_pump_duration = pump_started.elapsed();

        let overlay = self.capture_overlay(width, height);
        let retargeted;
        let danmaku = match self
            .danmaku_presentation
            .plan
            .as_ref()
            .filter(|_| self.danmaku_composited)
        {
            Some(plan) if plan.viewport != viewport => {
                let mut plan = plan.clone();
                plan.retarget(viewport);
                retargeted = plan;
                Some(&retargeted)
            }
            plan => plan,
        };
        let context = RenderFrameContext::new(self.current_media_time, self.current_generation)
            .overlay(Some(&overlay))
            .danmaku(danmaku)
            .output_size(width, height);
        let render_started = Instant::now();
        let result = self
            .renderer
            .export_current_frame_dmabuf(context, width, height);
        self.last_render_current_duration = render_started.elapsed();
        self.last_render_duration = self.last_render_current_duration;
        self.last_render_test_duration = Duration::ZERO;
        self.last_tick_duration = tick_started.elapsed();
        let frame = result.inspect_err(|_| self.stats.render_failures += 1)?;
        if frame.is_some() {
            self.record_video_presentation(Instant::now());
        }
        Ok(frame)
    }

    pub fn take_flutter_frame(&mut self) -> Option<crate::core::RendererFrameCapture> {
        self.renderer.take_flutter_frame()
    }

    /// Consume the pending Flutter frame into caller-owned RGBA storage.
    pub fn copy_flutter_frame(
        &mut self,
        destination: &mut [std::mem::MaybeUninit<u8>],
    ) -> Result<Option<(u32, u32)>> {
        self.renderer.copy_flutter_frame(destination)
    }

    /// Selects the external Flutter texture written by the next render tick.
    ///
    /// The platform plugin owns the texture and keeps it alive for the entire
    /// call. The renderer retains the native object until another buffer is
    /// selected or the surface is detached.
    pub fn set_flutter_texture_buffer(
        &mut self,
        raw_texture: u64,
        width: u32,
        height: u32,
    ) -> Result<()> {
        if raw_texture == 0 || width == 0 || height == 0 {
            return Err(PlayerError::Renderer(
                "Flutter texture buffer and dimensions must be non-zero".to_string(),
            ));
        }
        self.renderer
            .set_flutter_texture_buffer(raw_texture, width, height)
    }

    pub fn stats(&self) -> PresenterStats {
        self.audio.snapshot().combine(self.stats)
    }

    pub fn runtime_snapshot(&self) -> PresenterRuntimeSnapshot {
        let renderer = self.renderer.runtime_stats();
        let resources = self.renderer.resource_stats();
        let output = self.renderer.output_status();
        let (current_danmaku_items, current_danmaku_atlas_version, current_danmaku_atlas_bytes) =
            self.danmaku_presentation
                .plan
                .as_ref()
                .map_or((0, 0, 0), |plan| {
                    let atlas = plan.atlas.as_ref();
                    (
                        plan.items.len(),
                        atlas.map_or(0, |atlas| atlas.version),
                        atlas.map_or(0, |atlas| atlas.required_len().saturating_mul(2)),
                    )
                });
        let frame_stats = self
            .danmaku_presentation
            .plan
            .as_ref()
            .map_or(Default::default(), |plan| plan.frame_stats);
        let audio = self.audio.snapshot();
        let audio_snapshot = audio.clock;
        PresenterRuntimeSnapshot {
            stats: audio.combine(self.stats),
            renderer,
            resources,
            output,
            audio_output_queued_duration: audio_snapshot
                .and_then(|snapshot| snapshot.queued_duration),
            audio_output_queued_frames: audio_snapshot.map_or(0, |snapshot| snapshot.queued_frames),
            audio_output_read_frames: audio_snapshot.map_or(0, |snapshot| snapshot.read_frames),
            audio_output_written_frames: audio_snapshot
                .map_or(0, |snapshot| snapshot.written_frames),
            audio_output_underflow_frames: audio_snapshot
                .map_or(0, |snapshot| snapshot.underflow_frames),
            audio_output_runtime_stats: audio.runtime,
            media_time: self.current_media_time,
            generation: self.current_generation,
            playing: self.is_playing(),
            current_danmaku_items,
            current_danmaku_atlas_version,
            current_danmaku_atlas_bytes,
            current_danmaku_viewport_width: self
                .current_danmaku_viewport
                .map_or(0, |viewport| viewport.width),
            current_danmaku_viewport_height: self
                .current_danmaku_viewport
                .map_or(0, |viewport| viewport.height),
            current_danmaku_placed_items: frame_stats.placed_items,
            current_danmaku_scroll_items: frame_stats.scroll_items,
            current_danmaku_top_items: frame_stats.top_items,
            current_danmaku_bottom_items: frame_stats.bottom_items,
            current_danmaku_scroll_rows: frame_stats.scroll_rows,
            current_danmaku_scroll_track_min: frame_stats.scroll_track_min,
            current_danmaku_scroll_track_max: frame_stats.scroll_track_max,
            current_danmaku_scroll_min_y: frame_stats.scroll_min_y,
            current_danmaku_scroll_max_y: frame_stats.scroll_max_y,
            current_danmaku_scroll_bucket_count: frame_stats.scroll_bucket_count,
            current_danmaku_scroll_buckets: frame_stats.scroll_buckets,
            current_danmaku_prepared: frame_stats.prepared,
            last_tick_duration: self.last_tick_duration,
            last_pump_duration: self.last_pump_duration,
            last_audio_pump_duration: self.last_audio_pump_duration,
            last_subtitle_pump_duration: self.last_subtitle_pump_duration,
            last_video_pump_duration: self.last_video_pump_duration,
            last_clock_sync_duration: self.last_clock_sync_duration,
            last_danmaku_plan_duration: self.last_danmaku_plan_duration,
            last_render_duration: self.last_render_duration,
            last_render_current_duration: self.last_render_current_duration,
            last_render_test_duration: self.last_render_test_duration,
        }
    }

    /// One-call diagnostics document for hosts and agents, schema
    /// [`crate::diagnostics::DIAGNOSTICS_SCHEMA`].
    ///
    /// It reads presenter fields, renderer/audio counters and the player's
    /// lock-free timing counters; it never decodes, renders or waits on the
    /// playback worker. Unknown values are `null`.
    pub fn diagnostics_snapshot(&mut self) -> serde_json::Value {
        use crate::diagnostics as diag;
        use serde_json::json;

        self.refresh_video_decoder_status();
        let now = Instant::now();
        let snapshot = self.runtime_snapshot();
        let renderer = &snapshot.renderer;
        let tracks = self.player.tracks();
        let selection = self.player.track_selection();
        let find_track =
            |id: Option<i64>| id.and_then(|id| tracks.iter().find(|track| track.id == id));
        let video_track = find_track(selection.video).map(|track| {
            json!({
                "trackId": track.id,
                "codec": track.codec,
                "profile": track.profile,
                "level": track.level,
                "width": track.width,
                "height": track.height,
                "pixelFormat": track.pixel_format,
                "frameRate": track.frame_rate.as_ref().map(|rate| rate.frames_per_second()),
                "bitRate": track.bit_rate,
                "dolbyVisionProfile": track.dolby_vision_profile,
            })
        });
        let audio_track = find_track(selection.audio).map(|track| {
            json!({
                "trackId": track.id,
                "codec": track.codec,
                "profile": track.profile,
                "sampleRate": track.sample_rate,
                "channels": track.channels,
                "sampleFormat": track.sample_format,
                "bitRate": track.bit_rate,
            })
        });
        let container = {
            let container = self.player.container();
            (container.format.is_some() || container.bit_rate.is_some())
                .then(|| json!({ "format": container.format, "bitRate": container.bit_rate }))
        };
        let subtitle_track = find_track(selection.subtitle).map(|track| {
            json!({ "trackId": track.id, "codec": track.codec, "language": track.language })
        });
        let timing = self.player.timing_counters();
        let audio = self.audio.snapshot();
        let audio_ring = audio.ring;
        let audio_runtime = snapshot.audio_output_runtime_stats;
        let queues = timing.queues_json();
        let channel = |queued: usize, capacity: Option<usize>| json!({ "queued": queued, "capacity": capacity });
        let surface = self.current_surface_metrics;
        json!({
            "schema": diag::DIAGNOSTICS_SCHEMA,
            "capturedAtUnixMs": diag::unix_ms_now(),
            "playback": {
                "state": format!("{:?}", self.player.state()).to_lowercase(),
                "playing": snapshot.playing,
                "mediaTimeSeconds": snapshot.media_time.as_secs_f64(),
                "durationSeconds": self.player.duration().map(|duration| duration.as_secs_f64()),
                "playbackRate": self.playback_rate,
                "generation": snapshot.generation,
                "audioOnly": self.audio_only_tick_active,
                "buffering": timing.buffering_json(),
            },
            "media": {
                "container": container,
                "video": video_track,
                "audio": audio_track,
                "subtitle": subtitle_track,
            },
            "decoder": diag::decoder_json(self.latest_video_decoder.as_ref()),
            "video": {
                "decodedFrames": snapshot.stats.decoded_video_frames,
                "renderedFrames": snapshot.stats.rendered_video_frames,
                "hardwareFrames": renderer.hardware_video_frames,
                "softwareFrames": renderer.software_video_frames,
                "zeroCopyFrames": renderer.zero_copy_video_frames,
                "directZeroCopyFrames": renderer.direct_zero_copy_video_frames,
                "sharedHandleFrames": renderer.shared_handle_video_frames,
                "cpuFallbackFrames": renderer.cpu_video_frame_fallbacks,
                "importFailures": snapshot.stats.import_failures,
                "renderFailures": snapshot.stats.render_failures,
                "backpressureDrops": snapshot.stats.video_frame_backpressure_drops,
                "rejectedImportRoute": self.rejected_video_import_route.map(|route| json!({
                    "backend": route.backend.as_str(),
                    "mediaCodecSurface": route.mediacodec_surface,
                    "generation": route.generation,
                })),
            },
            "presenter": {
                "surfaceAttached": renderer.attached,
                "surfaceWidth": surface.map(|metrics| metrics.physical_extent.width),
                "surfaceHeight": surface.map(|metrics| metrics.physical_extent.height),
                "lastTickMs": diag::duration_ms_value(snapshot.last_tick_duration),
                "lastPumpMs": diag::duration_ms_value(snapshot.last_pump_duration),
                "lastAudioPumpMs": diag::duration_ms_value(snapshot.last_audio_pump_duration),
                "lastSubtitlePumpMs": diag::duration_ms_value(snapshot.last_subtitle_pump_duration),
                "lastVideoPumpMs": diag::duration_ms_value(snapshot.last_video_pump_duration),
                "lastClockSyncMs": diag::duration_ms_value(snapshot.last_clock_sync_duration),
                "lastDanmakuPlanMs": diag::duration_ms_value(snapshot.last_danmaku_plan_duration),
                "lastRenderMs": diag::duration_ms_value(snapshot.last_render_duration),
                "lastGpuMs": diag::duration_ms_value(renderer.last_gpu_duration),
                "gpuAdapter": self.renderer.gpu_adapter_label(),
                "renderedTestFrames": snapshot.stats.rendered_test_frames,
                "overlayFrames": snapshot.stats.overlay_frames,
                "decodedSubtitleFrames": snapshot.stats.decoded_subtitle_frames,
                "danmakuFrames": snapshot.stats.danmaku_frames,
                "danmakuItems": snapshot.stats.danmaku_items,
                "currentDanmakuItems": snapshot.current_danmaku_items,
            },
            "output": diag::output_json(&snapshot.output),
            "hdr": diag::hdr_json(renderer),
            "resources": diag::resources_json(&snapshot.resources, snapshot.current_danmaku_atlas_bytes),
            "upscaler": diag::upscaler_json(renderer, self.renderer.upscaler_status_detail()),
            "audio": {
                "outputState": format!("{:?}", audio.state).to_lowercase(),
                "configured": audio.configured,
                "started": audio.started,
                "volume": self.audio.volume(),
                "pushedFrames": snapshot.stats.pushed_audio_frames,
                "failures": snapshot.stats.audio_failures,
                "queuedFrames": snapshot.audio_output_queued_frames,
                "queuedMs": diag::optional_duration_ms(snapshot.audio_output_queued_duration),
                "readFrames": snapshot.audio_output_read_frames,
                "writtenFrames": snapshot.audio_output_written_frames,
                "underflowFrames": snapshot.audio_output_underflow_frames,
                "ringDroppedFrames": audio_ring.dropped_frames,
                "recovery": {
                    "state": audio_runtime.recovery_state.as_str(),
                    "lastErrorCode": audio_runtime.last_error_code,
                    "attempts": audio_runtime.recovery_attempts,
                    "count": audio_runtime.recovery_count,
                    "failures": audio_runtime.recovery_failures,
                },
            },
            "buffers": {
                "playback": queues,
                "presenterVideoFrames": channel(self.video_frames.len(), self.video_frames.capacity()),
                "presenterAudioFrames": channel(self.audio_frames.len(), self.audio_frames.capacity()),
                "presenterSubtitleFrames": channel(self.subtitle_frames.len(), self.subtitle_frames.capacity()),
                "audioOutputQueuedMs": diag::optional_duration_ms(snapshot.audio_output_queued_duration),
            },
            "timing": {
                "scheduler": timing.scheduler_json(),
                "presentation": self.presentation.to_json(now),
                "clock": timing.clock_json(),
            },
        })
    }

    fn pump_video(&mut self) {
        let started = Instant::now();
        let mut pumped = 0usize;
        loop {
            if pumped >= VIDEO_PUMP_FRAME_LIMIT || started.elapsed() >= VIDEO_PUMP_TIME_BUDGET {
                break;
            }
            match self.video_frames.try_recv() {
                Ok(mut frame) => {
                    if frame.generation != self.player.playback_generation() {
                        continue;
                    }
                    if frame.generation != self.last_scene_luma_generation {
                        // New playback: start the smoothing state fresh so a
                        // seek cannot carry the old scene's brightness over.
                        self.scene_luma_smoother.reset();
                        self.last_scene_luma_generation = frame.generation;
                    }
                    if let Some(scene_avg) =
                        measure_frame_scene_avg(&frame, &mut self.scene_luma_smoother)
                    {
                        frame.scene_avg_nits = Some(scene_avg);
                    }
                    #[cfg(target_os = "android")]
                    let mediacodec_surface = frame.frame.is_mediacodec();
                    #[cfg(not(target_os = "android"))]
                    let mediacodec_surface = false;
                    let import_route = RejectedVideoImportRoute::new(
                        frame.decode_backend,
                        mediacodec_surface,
                        frame.generation,
                    );
                    if should_reject_video_import(self.rejected_video_import_route, import_route) {
                        continue;
                    }
                    self.stats.decoded_video_frames += 1;
                    match self.renderer.upload_player_frame(&frame) {
                        Ok(()) => {
                            if self.rejected_video_import_route.is_some() {
                                self.rejected_video_import_route = None;
                            }
                            let pts = frame.pts.unwrap_or(frame.media_time);
                            self.presentation.on_upload(pts, frame.generation);
                            self.current_media_time = pts;
                            self.current_generation =
                                generation_after_upload(self.current_generation, frame.generation);
                            self.stage_video_overlay(
                                pts,
                                self.current_generation,
                                frame.frame.width() as usize,
                                frame.frame.height() as usize,
                            );
                            let plan_time = self
                                .danmaku_presentation
                                .plan
                                .as_ref()
                                .map(|plan| plan.media_time);
                            let plan_generation = self
                                .danmaku_presentation
                                .plan
                                .as_ref()
                                .map(|plan| plan.generation);
                            let plan_items = self
                                .danmaku_presentation
                                .plan
                                .as_ref()
                                .map_or(0, |plan| plan.items.len());
                            self.trace_danmaku_time(
                                "video_frame",
                                pts,
                                self.current_generation,
                                None,
                                Some(pts),
                                plan_time,
                                plan_generation,
                                plan_items,
                            );
                            pumped += 1;
                        }
                        Err(PlayerError::RendererBackpressure(reason)) => {
                            self.stats.video_frame_backpressure_drops =
                                self.stats.video_frame_backpressure_drops.saturating_add(1);
                            let drop_count = self.stats.video_frame_backpressure_drops;
                            if should_report_video_frame_backpressure(drop_count) {
                                trace::diagnostic(
                                    serde_json::json!({
                                        "event": "video_frame_backpressure",
                                        "stage": "renderer_upload_drop",
                                        "backend": frame.decode_backend.as_str(),
                                        "mediaCodecMode": if import_route.mediacodec_surface {
                                            Some("surface_ahardwarebuffer")
                                        } else if frame.decode_backend == DecoderBackend::MediaCodec {
                                            Some("bytebuffer_cpu_upload")
                                        } else {
                                            None
                                        },
                                        "generation": frame.generation,
                                        "dropCount": drop_count,
                                        "action": "drop_current_frame_keep_decoder_and_render_previous",
                                        "reason": reason.as_str(),
                                    })
                                    .to_string(),
                                );
                            }
                            // Capacity pressure is expected under a temporarily
                            // saturated GPU. Keep the decoder route active, do not
                            // advance media time to a frame that was not uploaded,
                            // and leave queued frames for the next tick.
                            break;
                        }
                        Err(error) => {
                            self.stats.import_failures += 1;
                            let failure = VideoFrameImportFailure {
                                decode_backend: frame.decode_backend,
                                mediacodec_surface: import_route.mediacodec_surface,
                                codec: self.selected_video_codec(),
                                pixel_format: frame.frame.pixel_format(),
                                line_sizes: frame.frame.line_sizes(),
                                width: frame.frame.width(),
                                height: frame.frame.height(),
                                generation: frame.generation,
                                reason: error.to_string(),
                            };
                            trace::diagnostic(failure.structured_message());
                            self.rejected_video_import_route = Some(import_route);
                            // The decoder transition must not race a local
                            // frame, queued frames, or the Android recovery
                            // renderer's retained current payload.
                            drop(frame);
                            let quiesced = match self.quiesce_frame_output("video_import_failure") {
                                Ok(quiesced) => quiesced,
                                Err(error) => {
                                    trace::diagnostic(
                                        serde_json::json!({
                                            "event": "video_frame_import_feedback_failed",
                                            "backend": import_route.backend.as_str(),
                                            "stage": "quiesce",
                                            "reason": error.to_string(),
                                        })
                                        .to_string(),
                                    );
                                    break;
                                }
                            };
                            self.release_current_video_frame();
                            self.drain_pending_video_frames();
                            if let Err(report_error) =
                                self.player.report_video_frame_import_failure(failure)
                            {
                                trace::diagnostic(
                                    serde_json::json!({
                                        "event": "video_frame_import_feedback_failed",
                                        "backend": import_route.backend.as_str(),
                                        "reason": report_error.to_string(),
                                    })
                                    .to_string(),
                                );
                            }
                            if let Err(error) = self.finish_frame_output_transition(
                                "video_import_failure",
                                quiesced,
                                false,
                            ) {
                                trace::diagnostic(
                                    serde_json::json!({
                                        "event": "video_frame_import_feedback_failed",
                                        "backend": import_route.backend.as_str(),
                                        "stage": "transition_finish",
                                        "reason": error.to_string(),
                                    })
                                    .to_string(),
                                );
                            }
                            break;
                        }
                    }
                }
                Err(crossbeam_channel::TryRecvError::Empty) => break,
                Err(crossbeam_channel::TryRecvError::Disconnected) => break,
            }
        }
    }

    fn selected_video_codec(&self) -> Option<String> {
        let selected = self.player.track_selection().video?;
        self.player
            .tracks()
            .into_iter()
            .find(|track| track.id == selected)
            .and_then(|track| track.codec)
    }

    fn stage_video_overlay(&mut self, pts: Duration, generation: u64, width: usize, height: usize) {
        let viewport = DanmakuViewport::new(
            width.min(u32::MAX as usize) as u32,
            height.min(u32::MAX as usize) as u32,
        );
        let source = OverlayViewport::new(viewport.width, viewport.height);
        self.stage_subtitle_viewport(source);
        let generation = generation.max(self.danmaku_generation).max(1);
        let candidate_viewport = self
            .current_surface_metrics
            .map(surface_metrics_to_viewport)
            .or(self.export_danmaku_viewport)
            .unwrap_or(viewport);
        let danmaku_viewport = self
            .current_danmaku_viewport
            .filter(|current| !danmaku_viewport_requires_relayout(*current, candidate_viewport))
            .unwrap_or(candidate_viewport);
        self.current_danmaku_viewport = Some(danmaku_viewport);
        self.request_current_danmaku_plan(pts, danmaku_viewport, generation);
    }

    fn record_current_danmaku_stats(&mut self) {
        if let Some(plan) = &self.danmaku_presentation.plan
            && !plan.is_empty()
        {
            self.stats.danmaku_frames += 1;
            self.stats.danmaku_items += plan.items.len() as u64;
        }
    }

    fn refresh_stale_danmaku_plan(&mut self) {
        self.apply_ready_danmaku_plans();
        self.refresh_current_danmaku_plan_from_prepared();
        self.request_current_danmaku_plan_for_current_time();
    }

    fn apply_ready_danmaku_plans(&mut self) {
        if let Some(mut result) = self.danmaku_planner.try_recv() {
            let accepted = self.danmaku_plan_result_is_current(&result);
            let prepared_items = result.prepared.items().len();
            if accepted {
                result.prepared.apply_paint_config(self.danmaku.config());
                self.danmaku_plan_replacement_pending =
                    result.prepared.font_size() != self.danmaku.config().font_size;
                self.danmaku_resize_settle_at = None;
                self.current_danmaku_prepared = Some(CurrentDanmakuPrepared {
                    key: result.key,
                    prepared: Arc::new(result.prepared),
                    window_start: result.window_start,
                    window_end: result.window_end,
                });
                self.last_danmaku_plan_duration = result.elapsed;
            }
            if self.danmaku_trace.enabled {
                self.trace_danmaku_time(
                    if accepted {
                        "prepared_async_ready"
                    } else {
                        "prepared_async_stale"
                    },
                    self.current_media_time,
                    self.current_generation,
                    None,
                    None,
                    Some(result.key.media_time),
                    Some(result.key.generation),
                    prepared_items,
                );
            }
        }
    }

    fn refresh_current_danmaku_plan_from_prepared(&mut self) {
        if !self.danmaku.config().enabled {
            self.danmaku_presentation = DanmakuPresentation::default();
            self.danmaku_plan_replacement_pending = false;
            return;
        }
        let Some(prepared) = &self.current_danmaku_prepared else {
            if !self.danmaku_plan_replacement_pending {
                self.danmaku_presentation = DanmakuPresentation::default();
            }
            return;
        };
        if !self.danmaku_prepared_time_is_current(prepared) {
            self.danmaku_presentation = DanmakuPresentation::default();
            return;
        }
        self.danmaku_presentation.refresh(
            &prepared.prepared,
            self.current_media_time,
            self.current_generation,
            self.danmaku.config().font_size,
            self.current_danmaku_viewport,
        );
        self.record_current_danmaku_stats();
    }

    fn request_current_danmaku_plan_for_current_time(&mut self) {
        let Some(viewport) = self.current_danmaku_viewport else {
            return;
        };
        self.request_current_danmaku_plan(
            self.current_media_time,
            viewport,
            self.current_generation,
        );
    }

    fn request_current_danmaku_plan(
        &mut self,
        media_time: Duration,
        viewport: DanmakuViewport,
        generation: u64,
    ) {
        if !self.danmaku.config().enabled {
            return;
        }
        if self
            .danmaku_resize_settle_at
            .is_some_and(|until| Instant::now() < until)
        {
            return;
        }
        let size_waiting = self
            .danmaku_font_size_update
            .is_some_and(|pending| !pending.ready(Instant::now()));
        if self.danmaku_font_size_update.is_some() && !size_waiting {
            self.danmaku_font_size_update = None;
            self.danmaku_planner.set_config(&self.danmaku);
            self.danmaku_plan_replacement_pending = true;
        }
        if (!self.danmaku_plan_replacement_pending || size_waiting)
            && self
                .current_danmaku_prepared
                .as_ref()
                .is_some_and(|prepared| {
                    self.danmaku_prepared_covers_current_time(prepared)
                        && prepared.window_end.saturating_sub(media_time)
                            > DANMAKU_PREPARE_REFRESH_MARGIN
                })
        {
            return;
        }
        let key = DanmakuPlanKey {
            media_time: quantize_duration(media_time, DANMAKU_PLAN_REQUEST_QUANTUM),
            viewport,
            generation: generation.max(self.danmaku_generation).max(1),
        };
        self.danmaku_planner.request_plan(key);
    }

    fn danmaku_plan_result_is_current(&self, result: &AsyncDanmakuPlanResult) -> bool {
        let key = result.key;
        self.danmaku.config().enabled
            && key.generation == self.current_generation
            && Some(key.viewport) == self.current_danmaku_viewport
            && result.window_start <= self.current_media_time
            && self.current_media_time <= result.window_end
    }

    fn danmaku_prepared_covers_current_time(&self, prepared: &CurrentDanmakuPrepared) -> bool {
        self.current_danmaku_viewport.is_some_and(|viewport| {
            !danmaku_viewport_requires_relayout(prepared.key.viewport, viewport)
        }) && self.danmaku_prepared_time_is_current(prepared)
    }

    fn danmaku_prepared_time_is_current(&self, prepared: &CurrentDanmakuPrepared) -> bool {
        prepared.key.generation == self.current_generation
            && prepared.window_start <= self.current_media_time
            && self.current_media_time <= prepared.window_end
    }

    fn sync_media_time_from_player(&mut self) -> PlaybackSnapshot {
        self.sync_media_time_from_player_at(None)
    }

    fn sync_media_time_from_player_at(
        &mut self,
        presentation_time: Option<Instant>,
    ) -> PlaybackSnapshot {
        // One lock for time + generation + state. Danmaku, subtitles and the
        // render context all derive from this single sample, so a frame can
        // never mix a stale media time with a newer play state.
        let snapshot = self.player.playback_snapshot();
        self.apply_playback_snapshot(&snapshot, presentation_time);
        snapshot
    }

    fn apply_playback_snapshot(
        &mut self,
        snapshot: &PlaybackSnapshot,
        presentation_time: Option<Instant>,
    ) {
        let player_time = snapshot.media_time_at(presentation_time.unwrap_or_else(Instant::now));
        self.current_generation = self
            .current_generation
            .max(snapshot.generation)
            .max(self.danmaku_generation)
            .max(1);
        let time_changed = player_time != self.current_media_time;
        self.current_media_time = player_time;
        self.sync_playback_overlay(time_changed);
        self.trace_danmaku_time(
            "player_clock",
            player_time,
            self.current_generation,
            Some(player_time),
            None,
            None,
            None,
            0,
        );
    }

    fn trace_danmaku_time(
        &mut self,
        stage: &'static str,
        media_time: Duration,
        generation: u64,
        player_time: Option<Duration>,
        video_time: Option<Duration>,
        plan_time: Option<Duration>,
        plan_generation: Option<u64>,
        plan_items: usize,
    ) {
        if !self.danmaku_trace.enabled {
            return;
        }
        let trace = &mut self.danmaku_trace;
        let event_rollback = trace.last_event_time.is_some_and(|last| {
            trace.last_event_generation == generation && duration_regressed(media_time, last)
        });
        let player_rollback = player_time.is_some_and(|time| {
            trace.last_player_generation == generation
                && trace
                    .last_player_time
                    .is_some_and(|last| duration_regressed(time, last))
        });
        let video_rollback = video_time.is_some_and(|time| {
            trace.last_video_generation == generation
                && trace
                    .last_video_time
                    .is_some_and(|last| duration_regressed(time, last))
        });
        let resolved_plan_generation = plan_generation.unwrap_or(generation);
        let plan_rollback = plan_time.is_some_and(|time| {
            trace.last_plan_generation == resolved_plan_generation
                && trace
                    .last_plan_time
                    .is_some_and(|last| duration_regressed(time, last))
        });
        let generation_changed =
            trace.last_event_generation != 0 && trace.last_event_generation != generation;
        let plan_mismatch = plan_time.is_some_and(|time| {
            time != media_time || plan_generation.is_some_and(|plan_gen| plan_gen != generation)
        });

        if trace.samples < 16
            || event_rollback
            || player_rollback
            || video_rollback
            || plan_rollback
            || generation_changed
            || plan_mismatch
        {
            let line = format!(
                "[erika-danmaku-trace] stage={stage} media={} gen={} player={} video={} plan={} plan_gen={} items={} last_event={} last_event_gen={} flags=event_back:{} player_back:{} video_back:{} plan_back:{} gen_change:{} plan_mismatch:{}",
                duration_label(Some(media_time)),
                generation,
                duration_label(player_time),
                duration_label(video_time),
                duration_label(plan_time),
                plan_generation
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                plan_items,
                duration_label(trace.last_event_time),
                trace.last_event_generation,
                event_rollback,
                player_rollback,
                video_rollback,
                plan_rollback,
                generation_changed,
                plan_mismatch,
            );
            eprintln!("{line}");
            if let Some(path) = &trace.log_path {
                let _ = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .and_then(|mut file| writeln!(file, "{line}"));
            }
            trace.samples = trace.samples.saturating_add(1);
        }

        trace.last_event_time = Some(media_time);
        trace.last_event_generation = generation;
        if let Some(time) = player_time {
            trace.last_player_time = Some(time);
            trace.last_player_generation = generation;
        }
        if let Some(time) = video_time {
            trace.last_video_time = Some(time);
            trace.last_video_generation = generation;
        }
        if let Some(time) = plan_time {
            trace.last_plan_time = Some(time);
            trace.last_plan_generation = resolved_plan_generation;
        }
    }

    fn trace_current_danmaku_motion(&mut self, host_time_seconds: f64) {
        if !self.danmaku_trace.enabled {
            return;
        }

        let now = Instant::now();
        let periodic_sample_due = self
            .danmaku_trace
            .last_motion_log_at
            .is_none_or(|last| last.elapsed() >= DANMAKU_MOTION_TRACE_INTERVAL);
        let authoritative_time = self.current_media_time;
        let player_time = self.player.current_media_time();
        let prepared_key = self
            .current_danmaku_prepared
            .as_ref()
            .map(|prepared| prepared.key);
        let prepared_window = self
            .current_danmaku_prepared
            .as_ref()
            .map(|prepared| (prepared.window_start, prepared.window_end));

        let Some(plan) = self.danmaku_presentation.plan.as_ref() else {
            let plan_disappeared = self.danmaku_trace.last_motion_had_plan;
            if periodic_sample_due || plan_disappeared {
                let line = format!(
                    "[erika-danmaku-motion] event={} host={host_time_seconds:.6} authoritative={} player={} gen={} playing={} plan=- pending={} prepared_key={} prepared_window={} viewport={} flags=plan_disappeared:{}",
                    if plan_disappeared {
                        "plan_missing"
                    } else {
                        "sample"
                    },
                    duration_label(Some(authoritative_time)),
                    duration_label(Some(player_time)),
                    self.current_generation,
                    self.is_playing(),
                    self.danmaku_plan_replacement_pending,
                    prepared_key
                        .map(|key| format!(
                            "{:.3}/{}",
                            key.media_time.as_secs_f64(),
                            key.generation
                        ))
                        .unwrap_or_else(|| "-".to_string()),
                    prepared_window
                        .map(|(start, end)| {
                            format!("{:.3}..{:.3}", start.as_secs_f64(), end.as_secs_f64())
                        })
                        .unwrap_or_else(|| "-".to_string()),
                    self.current_danmaku_viewport
                        .map(viewport_label)
                        .unwrap_or_else(|| "-".to_string()),
                    plan_disappeared,
                );
                self.danmaku_trace.write_line(&line);
                self.danmaku_trace.last_motion_log_at = Some(now);
            }
            self.danmaku_trace.last_motion_had_plan = false;
            return;
        };

        let plan_time = plan.media_time;
        let plan_generation = plan.generation;
        let viewport = plan.viewport;
        let atlas_version = plan.atlas.as_ref().map_or(0, |atlas| atlas.version);
        let glyph_count = plan.items.len();
        let mode_by_id = self
            .current_danmaku_prepared
            .as_ref()
            .map(|prepared| {
                prepared
                    .prepared
                    .items()
                    .iter()
                    .map(|item| (item.id, item.mode))
                    .collect::<HashMap<_, _>>()
            })
            .unwrap_or_default();
        let mut positions = HashMap::new();
        for glyph in &plan.items {
            positions.entry(glyph.item_id).or_insert(glyph.rect[0]);
        }

        let mut backstep_count = 0usize;
        let mut worst_backstep: Option<(u64, DanmakuMode, f32, f32, f32)> = None;
        let mut selected: Option<(u64, DanmakuMode, f32, Option<f32>)> = None;
        for (&item_id, &x) in &positions {
            let Some(&mode) = mode_by_id.get(&item_id) else {
                continue;
            };
            let previous = self.danmaku_trace.motion_samples.get(&item_id);
            if selected.is_none() || previous.is_some() {
                selected = Some((item_id, mode, x, previous.map(|sample| sample.x)));
            }
            let Some(previous) = previous else {
                continue;
            };
            if previous.generation != plan_generation
                || previous.viewport != viewport
                || previous.mode != mode
                || plan_time < previous.plan_time
            {
                continue;
            }
            let opposite_delta = danmaku_motion_backstep(mode, previous.x, x);
            if opposite_delta > DANMAKU_MOTION_BACKSTEP_EPSILON {
                backstep_count += 1;
                if worst_backstep
                    .as_ref()
                    .is_none_or(|(_, _, _, _, worst)| opposite_delta > *worst)
                {
                    worst_backstep = Some((item_id, mode, previous.x, x, opposite_delta));
                }
            }
        }

        let plan_appeared = !self.danmaku_trace.last_motion_had_plan;
        let viewport_changed = self.danmaku_trace.last_motion_viewport != Some(viewport);
        let prepared_changed = self.danmaku_trace.last_motion_prepared_key != prepared_key;
        let atlas_changed = self.danmaku_trace.last_motion_atlas_version != atlas_version;
        if backstep_count > 0 {
            self.danmaku_trace.motion_backsteps = self
                .danmaku_trace
                .motion_backsteps
                .saturating_add(backstep_count as u64);
        }

        if periodic_sample_due
            || plan_appeared
            || viewport_changed
            || prepared_changed
            || atlas_changed
            || backstep_count > 0
        {
            let plan_drift_ms =
                (plan_time.as_secs_f64() - authoritative_time.as_secs_f64()) * 1000.0;
            let selected_label = selected
                .map(|(item_id, mode, x, previous_x)| {
                    format!(
                        "{item_id}/{mode:?}/x:{x:.3}/prev:{}/dx:{}",
                        previous_x
                            .map(|value| format!("{value:.3}"))
                            .unwrap_or_else(|| "-".to_string()),
                        previous_x
                            .map(|value| format!("{:.3}", x - value))
                            .unwrap_or_else(|| "-".to_string()),
                    )
                })
                .unwrap_or_else(|| "-".to_string());
            let worst_label = worst_backstep
                .map(|(item_id, mode, previous_x, x, delta)| {
                    format!("{item_id}/{mode:?}/prev:{previous_x:.3}/x:{x:.3}/back:{delta:.3}")
                })
                .unwrap_or_else(|| "-".to_string());
            let line = format!(
                "[erika-danmaku-motion] event={} host={host_time_seconds:.6} authoritative={} player={} plan={} plan_drift_ms={plan_drift_ms:.3} gen={}/{} playing={} viewport={} prepared_key={} prepared_window={} atlas={} glyphs={} unique_items={} selected={} cpu_backsteps={} cpu_backsteps_total={} worst={} flags=plan_appeared:{} viewport_changed:{} prepared_changed:{} atlas_changed:{} pending:{}",
                if backstep_count > 0 {
                    "cpu_backstep"
                } else {
                    "sample"
                },
                duration_label(Some(authoritative_time)),
                duration_label(Some(player_time)),
                duration_label(Some(plan_time)),
                self.current_generation,
                plan_generation,
                self.is_playing(),
                viewport_label(viewport),
                prepared_key
                    .map(|key| format!("{:.3}/{}", key.media_time.as_secs_f64(), key.generation))
                    .unwrap_or_else(|| "-".to_string()),
                prepared_window
                    .map(|(start, end)| {
                        format!("{:.3}..{:.3}", start.as_secs_f64(), end.as_secs_f64())
                    })
                    .unwrap_or_else(|| "-".to_string()),
                atlas_version,
                glyph_count,
                positions.len(),
                selected_label,
                backstep_count,
                self.danmaku_trace.motion_backsteps,
                worst_label,
                plan_appeared,
                viewport_changed,
                prepared_changed,
                atlas_changed,
                self.danmaku_plan_replacement_pending,
            );
            self.danmaku_trace.write_line(&line);
            self.danmaku_trace.last_motion_log_at = Some(now);
        }

        self.danmaku_trace.motion_samples = positions
            .into_iter()
            .filter_map(|(item_id, x)| {
                mode_by_id.get(&item_id).copied().map(|mode| {
                    (
                        item_id,
                        DanmakuMotionSample {
                            x,
                            plan_time,
                            generation: plan_generation,
                            mode,
                            viewport,
                        },
                    )
                })
            })
            .collect();
        self.danmaku_trace.last_motion_atlas_version = atlas_version;
        self.danmaku_trace.last_motion_prepared_key = prepared_key;
        self.danmaku_trace.last_motion_viewport = Some(viewport);
        self.danmaku_trace.last_motion_had_plan = true;
    }

    fn bump_danmaku_generation(&mut self) {
        bump_generation(&mut self.current_generation, &mut self.danmaku_generation);
        self.danmaku_planner.invalidate_requests();
        self.invalidate_current_danmaku_plan();
    }

    // Layout edits do not change the video timeline. A backend can keep an
    // already displayed image until the replacement layout has visible content.
    fn advance_danmaku_layout_generation(&mut self) {
        #[cfg(target_os = "windows")]
        let previous = self.current_generation;
        bump_generation(&mut self.current_generation, &mut self.danmaku_generation);
        #[cfg(target_os = "windows")]
        if self.danmaku_presentation.plan.is_none() {
            self.renderer
                .advance_empty_danmaku_scene(previous, self.current_generation);
        }
    }

    fn bump_danmaku_generation_for_config_change(&mut self) {
        self.advance_danmaku_layout_generation();
        self.danmaku_planner.invalidate_requests();

        // Style/layout preparation runs on the async planner. Keep the last
        // complete geometry moving until its replacement is ready so a stream
        // of slider updates cannot freeze, flash, or restart current comments.
        // Retagging both the prepared layout and its current render plan lets
        // renderers accept this short-lived fallback for the new generation.
        self.danmaku_plan_replacement_pending = retain_danmaku_state_for_config_change(
            &mut self.danmaku_presentation.plan,
            &mut self.current_danmaku_prepared,
            self.danmaku.config().enabled,
            self.current_generation,
        );
    }

    fn invalidate_current_danmaku_plan(&mut self) {
        if self.danmaku_font_size_update.take().is_some() {
            self.danmaku_planner.set_config(&self.danmaku);
        }
        self.danmaku_presentation = DanmakuPresentation::default();
        self.current_danmaku_prepared = None;
        self.danmaku_plan_replacement_pending = false;
        self.danmaku_resize_settle_at = None;
    }

    fn clear_current_danmaku_state(&mut self) {
        self.invalidate_current_danmaku_plan();
        self.capture_danmaku = None;
        self.current_danmaku_viewport = None;
    }

    fn clear_playback_visual_state(
        &mut self,
        media_time: Duration,
        frame_policy: TransitionFramePolicy,
    ) {
        self.rejected_video_import_route = None;
        self.current_overlay = None;
        self.overlay_input_pending = false;
        self.subtitle_resolution.source = None;
        self.subtitles.clear();
        self.clear_current_danmaku_state();
        self.current_media_time = media_time;
        match frame_policy {
            TransitionFramePolicy::Clear => self.release_current_video_frame(),
            TransitionFramePolicy::PreserveRendererSnapshot => {
                self.preserve_current_video_frame_for_transition()
            }
            TransitionFramePolicy::PreserveTrackSwitchFrame => {
                self.preserve_current_video_frame_for_track_transition()
            }
        }
    }

    fn release_current_video_frame(&mut self) {
        if let Err(error) = self.renderer.clear_current_frame() {
            self.stats.render_failures += 1;
            trace::diagnostic_at(
                trace::LogLevel::Warn,
                format!("Erika presenter renderer clear failed: {error}"),
            );
        }
    }

    fn preserve_current_video_frame_for_transition(&mut self) {
        if let Err(error) = self.renderer.preserve_current_frame_for_transition() {
            self.stats.render_failures += 1;
            trace::diagnostic(
                serde_json::json!({
                    "event": "frame_transition_snapshot",
                    "stage": "preserve_failed",
                    "reason": error.to_string(),
                    "action": "clear_current_frame",
                })
                .to_string(),
            );
            self.release_current_video_frame();
        }
    }

    fn preserve_current_video_frame_for_track_transition(&mut self) {
        if let Err(error) = self.renderer.preserve_current_frame_for_track_transition() {
            self.stats.render_failures += 1;
            trace::diagnostic(
                serde_json::json!({
                    "event": "frame_transition_snapshot",
                    "stage": "track_transition_preserve_failed",
                    "reason": error.to_string(),
                    "action": "clear_current_frame",
                })
                .to_string(),
            );
            self.release_current_video_frame();
        }
    }

    fn quiesce_frame_output(&mut self, operation: &'static str) -> Result<bool> {
        let started = Instant::now();
        trace::diagnostic(
            serde_json::json!({
                "event": "player_frame_output_transition",
                "stage": "quiesce_request",
                "operation": operation,
            })
            .to_string(),
        );
        match self.player.set_frame_output_quiesced(true) {
            Ok(active) => {
                // No decoder or output consumer may race the channel drains
                // during seek, reopen, close, or track replacement.
                self.audio.park(&self.player);
                trace::diagnostic(
                    serde_json::json!({
                        "event": "player_frame_output_transition",
                        "stage": "quiesce_acknowledged",
                        "operation": operation,
                        "active": active,
                        "elapsedMs": started.elapsed().as_millis(),
                    })
                    .to_string(),
                );
                Ok(active)
            }
            Err(error) => {
                trace::diagnostic(
                    serde_json::json!({
                        "event": "player_frame_output_transition",
                        "stage": "quiesce_failed",
                        "operation": operation,
                        "elapsedMs": started.elapsed().as_millis(),
                        "reason": error.to_string(),
                    })
                    .to_string(),
                );
                Err(error)
            }
        }
    }

    fn finish_frame_output_transition(
        &mut self,
        operation: &'static str,
        active: bool,
        drain_all_streams: bool,
    ) -> Result<()> {
        if !active {
            if drain_all_streams {
                self.drain_pending_player_frames();
            } else {
                self.drain_pending_video_frames();
            }
            return Ok(());
        }
        // A second quiesce command is a FIFO barrier behind the transition
        // command. Its ACK proves decoder replacement finished while output
        // remained disabled, so both drains are race-free.
        let barrier_started = Instant::now();
        trace::diagnostic(
            serde_json::json!({
                "event": "player_frame_output_transition",
                "stage": "transition_barrier_request",
                "operation": operation,
            })
            .to_string(),
        );
        let barrier_error = match self.player.set_frame_output_quiesced(true) {
            Ok(_) => {
                trace::diagnostic(
                    serde_json::json!({
                        "event": "player_frame_output_transition",
                        "stage": "transition_barrier_acknowledged",
                        "operation": operation,
                        "elapsedMs": barrier_started.elapsed().as_millis(),
                    })
                    .to_string(),
                );
                if drain_all_streams {
                    self.drain_pending_player_frames();
                } else {
                    self.drain_pending_video_frames();
                }
                None
            }
            Err(error) => {
                trace::diagnostic(
                    serde_json::json!({
                        "event": "player_frame_output_transition",
                        "stage": "transition_barrier_failed",
                        "operation": operation,
                        "elapsedMs": barrier_started.elapsed().as_millis(),
                        "reason": error.to_string(),
                    })
                    .to_string(),
                );
                Some(error)
            }
        };

        let resume_started = Instant::now();
        trace::diagnostic(
            serde_json::json!({
                "event": "player_frame_output_transition",
                "stage": "resume_request",
                "operation": operation,
            })
            .to_string(),
        );
        let resume_result = self.player.set_frame_output_quiesced(false);
        match &resume_result {
            Ok(_) => {
                trace::diagnostic(
                    serde_json::json!({
                        "event": "player_frame_output_transition",
                        "stage": "resume_acknowledged",
                        "operation": operation,
                        "elapsedMs": resume_started.elapsed().as_millis(),
                    })
                    .to_string(),
                );
                // If the first barrier timed out but resume was acknowledged,
                // FIFO ordering still proves the transition completed before
                // output resumed, so the pending receivers are now safe to drain.
                if barrier_error.is_some() {
                    if drain_all_streams {
                        self.drain_pending_player_frames();
                    } else {
                        self.drain_pending_video_frames();
                    }
                }
            }
            Err(error) => {
                trace::diagnostic(
                    serde_json::json!({
                        "event": "player_frame_output_transition",
                        "stage": "resume_failed",
                        "operation": operation,
                        "elapsedMs": resume_started.elapsed().as_millis(),
                        "reason": error.to_string(),
                    })
                    .to_string(),
                );
            }
        }

        match (barrier_error, resume_result) {
            (None, result) => result.map(|_| ()),
            (Some(barrier_error), Ok(_)) => Err(barrier_error),
            (Some(barrier_error), Err(resume_error)) => Err(PlayerError::Playback(format!(
                "frame output transition barrier failed: {barrier_error}; resume failed: {resume_error}",
            ))),
        }
    }

    fn sync_danmaku_engine_timeline(&mut self) {
        self.danmaku_planner
            .set_timeline(self.danmaku_session.layout_source());
        self.invalidate_current_danmaku_plan();
        self.advance_danmaku_layout_generation();
        // The planner forgets placement history for a new timeline; so does capture.
        self.capture_danmaku = None;
    }

    fn record_video_presentation(&mut self, at: Instant) {
        self.stats.rendered_video_frames += 1;
        let previous = self.presentation.displayed_generation();
        self.presentation
            .on_render(at, true, self.is_playing(), self.playback_rate);
        if self.presentation.displayed_generation() != previous {
            // Release the first-frame gate immediately, including texture and
            // DMA-BUF exports. The host may not schedule another tick soon.
            self.pump_audio();
        }
    }

    fn pump_audio(&mut self) {
        self.audio.pump(
            &self.player,
            &self.audio_frames,
            self.audio_only_tick_active,
            self.presentation.displayed_generation(),
        );
    }

    fn reset_audio_output(&mut self) {
        self.audio.reset(&self.player);
    }

    fn take_scheduled_rate(&mut self) {
        if let Some(pending) = self.pending_playback_rate
            && self.audio.take_rate(&self.player)
        {
            self.playback_rate = pending.rate;
            self.pending_playback_rate = None;
        }
    }

    fn reset_audio_output_with_committed_rate(&mut self) {
        self.take_scheduled_rate();
        self.pending_playback_rate = None;
        self.reset_audio_output();
        self.audio.rate(&self.player, self.playback_rate, false);
    }

    fn commit_pending_playback_rate(&mut self) -> Result<()> {
        let Some(pending) = self.pending_playback_rate else {
            return Ok(());
        };
        if !self.is_playing() || Instant::now() < pending.commit_at {
            return Ok(());
        }
        self.commit_pending_playback_rate_now()
    }

    fn commit_pending_playback_rate_now(&mut self) -> Result<()> {
        self.take_scheduled_rate();
        let Some(rate) = self.pending_playback_rate.map(|pending| pending.rate) else {
            return Ok(());
        };
        if let Err(error) = self.player.set_playback_rate(rate) {
            self.reset_audio_output_with_committed_rate();
            return Err(error);
        }
        self.playback_rate = rate;
        self.pending_playback_rate = None;
        self.audio.rate(&self.player, rate, false);
        Ok(())
    }

    fn drain_pending_player_frames(&mut self) {
        self.drain_pending_video_frames();
        while self.audio_frames.try_recv().is_ok() {}
        while self.subtitle_frames.try_recv().is_ok() {}
    }

    fn drain_pending_video_frames(&mut self) {
        while self.video_frames.try_recv().is_ok() {}
    }
}

fn normalize_playback_rate(rate: f64) -> f64 {
    if rate.is_finite() && rate > 0.0 {
        rate
    } else {
        1.0
    }
}

fn playback_rate_matches(lhs: f64, rhs: f64) -> bool {
    (lhs - rhs).abs() <= PLAYBACK_RATE_EPSILON
}

fn playback_rate_request_is_idempotent(
    current_rate: f64,
    pending: Option<PendingPlaybackRate>,
    next_rate: f64,
) -> bool {
    pending.is_some_and(|pending| playback_rate_matches(pending.rate, next_rate))
        || (pending.is_none() && playback_rate_matches(current_rate, next_rate))
}

fn audio_transition_bridge(
    snapshot: Option<AudioClockSnapshot>,
    queued_output_duration: Duration,
) -> Option<Duration> {
    snapshot
        .and_then(|snapshot| snapshot.queued_duration)
        .map(|duration| duration.saturating_add(queued_output_duration))
        .filter(|duration| !duration.is_zero())
}

#[cfg(test)]
fn refresh_danmaku_plan(
    current_plan: &mut Option<DanmakuRenderPlan>,
    viewport: Option<DanmakuViewport>,
    engine: &mut DfmLayoutEngine,
    media_time: Duration,
    generation: u64,
) {
    let Some(viewport) = viewport else {
        return;
    };
    *current_plan = Some(engine.render_plan(media_time, viewport, generation));
}

fn surface_metrics_to_viewport(metrics: SurfaceMetrics) -> DanmakuViewport {
    let (pixel_width, pixel_height) = metrics.physical_size();
    DanmakuViewport::with_scale(pixel_width, pixel_height, metrics.content_scale as f32)
}

fn surface_metrics_label(metrics: SurfaceMetrics) -> String {
    format!(
        "{}x{}@{:.4}",
        metrics.physical_extent.width, metrics.physical_extent.height, metrics.content_scale
    )
}

fn viewport_label(viewport: DanmakuViewport) -> String {
    format!(
        "{}x{}@{:.4}",
        viewport.width, viewport.height, viewport.scale_factor
    )
}

fn danmaku_motion_backstep(mode: DanmakuMode, previous_x: f32, next_x: f32) -> f32 {
    match mode {
        DanmakuMode::Scroll => next_x - previous_x,
        DanmakuMode::ScrollReverse => previous_x - next_x,
        DanmakuMode::Top | DanmakuMode::Bottom | DanmakuMode::Special => 0.0,
    }
}

fn danmaku_viewport_requires_relayout(current: DanmakuViewport, next: DanmakuViewport) -> bool {
    let current_logical_width = current.width as f32 / current.scale_factor;
    let current_logical_height = current.height as f32 / current.scale_factor;
    let next_logical_width = next.width as f32 / next.scale_factor;
    let next_logical_height = next.height as f32 / next.scale_factor;

    current.width.abs_diff(next.width) >= 2
        || current.height.abs_diff(next.height) >= 2
        || (current_logical_width - next_logical_width).abs() >= 2.0
        || (current_logical_height - next_logical_height).abs() >= 2.0
        || (current.scale_factor - next.scale_factor).abs() >= 0.01
}

fn normalize_subtitle_font_scale(scale: f64) -> f64 {
    if scale.is_finite() {
        scale.clamp(0.25, 4.0)
    } else {
        DEFAULT_SUBTITLE_FONT_SCALE
    }
}

/// The presenter generation after uploading a decoded frame. Danmaku edits can
/// advance the presenter while decoded frames still belong to the same playback
/// generation, so an upload may raise the generation but never lower it: going
/// back would reject a layout already prepared for the newer generation.
fn generation_after_upload(current_generation: u64, frame_generation: u64) -> u64 {
    current_generation.max(frame_generation)
}

fn bump_generation(current_generation: &mut u64, danmaku_generation: &mut u64) {
    *danmaku_generation = danmaku_generation.saturating_add(1).max(1);
    *current_generation = current_generation
        .saturating_add(1)
        .max(*danmaku_generation);
}

fn retain_danmaku_state_for_config_change(
    current: &mut Option<DanmakuRenderPlan>,
    prepared: &mut Option<CurrentDanmakuPrepared>,
    enabled: bool,
    generation: u64,
) -> bool {
    if !enabled {
        *current = None;
        *prepared = None;
        return false;
    }
    if let Some(plan) = current.as_mut() {
        plan.generation = generation;
    }
    if let Some(prepared) = prepared.as_mut() {
        prepared.key.generation = generation;
    }
    current.is_some() || prepared.is_some()
}

fn duration_regressed(next: Duration, previous: Duration) -> bool {
    previous
        .checked_sub(next)
        .is_some_and(|delta| delta > Duration::from_millis(5))
}

fn quantize_duration(value: Duration, quantum: Duration) -> Duration {
    if quantum.is_zero() {
        return value;
    }
    let quantum_micros = quantum.as_micros();
    let quantized = (value.as_micros() / quantum_micros) * quantum_micros;
    Duration::from_micros(quantized.min(u128::from(u64::MAX)) as u64)
}

fn duration_label(value: Option<Duration>) -> String {
    value
        .map(|duration| format!("{:.3}", duration.as_secs_f64()))
        .unwrap_or_else(|| "-".to_string())
}

impl Drop for PresenterRuntime {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

fn build_renderer(
    preference: RendererBackendPreference,
    _metal_config: MetalRendererConfig,
) -> Result<Box<dyn RendererBackend>> {
    match preference {
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "tvos"))]
        RendererBackendPreference::PlatformNative | RendererBackendPreference::Auto => {
            Ok(Box::new(MetalRenderer::with_config(_metal_config)?))
        }
        #[cfg(target_os = "windows")]
        RendererBackendPreference::PlatformNative | RendererBackendPreference::Auto => {
            Ok(Box::new(
                crate::renderer::d3d11::D3d11Renderer::with_config(_metal_config)?,
            ))
        }
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "tvos",
            target_os = "windows"
        )))]
        RendererBackendPreference::PlatformNative | RendererBackendPreference::Auto => {
            build_wgpu_renderer(_metal_config)
        }
        RendererBackendPreference::WgpuFallback => build_wgpu_renderer(_metal_config),
        RendererBackendPreference::FlutterTexture => Err(PlayerError::Renderer(
            "Flutter texture backend is not supported by the presenter runtime".to_string(),
        )),
    }
}

#[cfg(target_os = "windows")]
fn resolve_presenter_player_config(
    player: &mut PlayerConfig,
    renderer_preference: RendererBackendPreference,
    _supports_mediacodec_surface: bool,
) {
    if matches!(renderer_preference, RendererBackendPreference::WgpuFallback)
        && player.playback.video_decode == VideoDecodePreference::D3d11va
    {
        player.playback.video_decode = VideoDecodePreference::Software;
    }
}

#[cfg(target_os = "android")]
fn resolve_presenter_player_config(
    player: &mut PlayerConfig,
    _renderer_preference: RendererBackendPreference,
    supports_mediacodec_surface: bool,
) {
    if player.playback.video_decode == VideoDecodePreference::MediaCodec
        && !supports_mediacodec_surface
    {
        player.playback.video_decode = VideoDecodePreference::MediaCodecByteBuffer;
        trace::diagnostic(
            serde_json::json!({
                "event": "android_mediacodec_fallback",
                "stage": "renderer_capability_to_bytebuffer",
                "fromMode": "surface_ahardwarebuffer",
                "toMode": "bytebuffer_cpu_upload",
                "surfaceZeroCopyDisabled": true,
                "configurationFallback": true,
                "fallbackCount": 1,
                "reason": "active renderer does not expose Vulkan AHardwareBuffer import capability",
            })
            .to_string(),
        );
    }
}

#[cfg(not(any(target_os = "windows", target_os = "android")))]
fn resolve_presenter_player_config(
    _player: &mut PlayerConfig,
    _renderer_preference: RendererBackendPreference,
    _supports_mediacodec_surface: bool,
) {
}

fn build_audio_output(config: PresenterAudioConfig) -> Box<dyn AudioOutputBackend> {
    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    {
        Box::new(PulseAudioOutput::new(config.ring_buffer))
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(CoreAudioOutput::new(CoreAudioOutputConfig {
            ring_buffer: config.ring_buffer,
        }))
    }
    #[cfg(any(target_os = "ios", target_os = "tvos"))]
    {
        Box::new(IosAudioQueueOutput::new(IosAudioQueueOutputConfig {
            ring_buffer: config.ring_buffer,
        }))
    }
    #[cfg(target_os = "windows")]
    {
        Box::new(WasapiAudioOutput::new(WasapiAudioOutputConfig {
            ring_buffer: config.ring_buffer,
        }))
    }

    #[cfg(target_os = "android")]
    {
        Box::new(AAudioOutput::new(AAudioOutputConfig {
            ring_buffer: config.ring_buffer,
        }))
    }
    #[cfg(target_env = "ohos")]
    {
        Box::new(OHAudioOutput::new(OHAudioOutputConfig {
            ring_buffer: config.ring_buffer,
        }))
    }
    #[cfg(not(any(
        target_os = "android",
        target_os = "macos",
        any(target_os = "ios", target_os = "tvos"),
        target_os = "windows",
        target_os = "linux",
        target_env = "ohos"
    )))]
    {
        Box::new(BufferedAudioOutput::new(config.ring_buffer))
    }
}

#[cfg(feature = "wgpu")]
fn build_wgpu_renderer(config: MetalRendererConfig) -> Result<Box<dyn RendererBackend>> {
    #[cfg(target_os = "android")]
    let mut renderer =
        crate::renderer::wgpu::AndroidRecoveringWgpuRenderer::new_with_config(config)?;
    #[cfg(not(target_os = "android"))]
    let mut renderer = crate::renderer::wgpu::WgpuRenderer::new_with_config(config)?;
    renderer.set_luma_upscaler(config.luma_upscaler);
    #[cfg(not(target_os = "android"))]
    if config.output_mode.is_edr() {
        trace::diagnostic(
            serde_json::json!({
                "event": "video_output_mode",
                "stage": "configuration_fallback",
                "renderer": "wgpu",
                "requested": "apple_edr",
                "active": "sdr",
                "reason": "Apple EDR is unavailable on the active wgpu platform surface",
            })
            .to_string(),
        );
    }
    Ok(Box::new(renderer))
}

#[cfg(not(feature = "wgpu"))]
fn build_wgpu_renderer(_config: MetalRendererConfig) -> Result<Box<dyn RendererBackend>> {
    Err(PlayerError::Renderer(
        "wgpu renderer backend requires the `wgpu` cargo feature".to_string(),
    ))
}

/// Longest subtitle delay either way: ten minutes.
const MAX_SUBTITLE_DELAY_MICROS: i64 = 600_000_000;

/// A subtitle cue's words, as `subtitleText` reports what is said now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleTextNow {
    pub track_id: i64,
    pub start: Duration,
    pub end: Option<Duration>,
    pub text: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Mutex, thread};

    #[test]
    fn sent_danmaku_uses_the_source_size_of_an_ordinary_comment() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        presenter
            .send_danmaku(
                "sent",
                None,
                DanmakuMode::Scroll,
                Some(Duration::from_secs(1)),
            )
            .unwrap();
        let sent = presenter
            .danmaku_session
            .active_timeline()
            .items()
            .iter()
            .find(|item| item.text == "sent")
            .cloned()
            .unwrap();
        // The configured size scales this source size; it is not the source size.
        assert_eq!(sent.font_size, crate::danmaku::LIVE_SOURCE_FONT_SIZE);
        assert!(sent.is_self);
    }

    #[test]
    fn untimed_clock_sample_survives_pump_reanchors() {
        use crate::core::PlayerState;
        use crate::playback::{PlaybackClock, PlaybackClockSource};
        let origin = Instant::now();
        for delay_ms in [1, 9, 30] {
            let snapshot = PlaybackSnapshot {
                clock: PlaybackClock::running_at(Duration::from_secs(10), origin),
                generation: 2,
                state: PlayerState::Playing,
            };
            let target = origin + Duration::from_millis(16);
            let mut latest = snapshot.clone();
            latest.clock.sync_to(
                Duration::from_secs(10) + Duration::from_millis(16 + delay_ms),
                target + Duration::from_millis(delay_ms),
                PlaybackClockSource::Wall,
            );
            let sample = RenderTickClockSample {
                snapshot,
                sampled_at: target,
            }
            .after_pump(latest);
            assert_eq!(
                sample.snapshot.media_time_at(sample.sampled_at),
                Duration::from_millis(10016)
            );
        }
    }

    #[test]
    fn untimed_clock_sample_observes_commands_during_pump() {
        use crate::core::PlayerState;
        use crate::playback::PlaybackClock;
        let origin = Instant::now();
        let initial = PlaybackSnapshot {
            clock: PlaybackClock::running_at(Duration::from_secs(10), origin),
            generation: 2,
            state: PlayerState::Playing,
        };
        let mut paused = initial.clone();
        paused.clock.pause(origin + Duration::from_millis(9));
        paused.state = PlayerState::Paused;
        let mut sought = initial.clone();
        sought.generation += 1;
        sought
            .clock
            .seek(Duration::from_secs(20), origin + Duration::from_millis(9));
        let mut rated = initial.clone();
        rated.clock.set_rate(2.0, origin + Duration::from_millis(9));
        for latest in [paused, sought, rated] {
            let sample = RenderTickClockSample {
                snapshot: initial.clone(),
                sampled_at: origin,
            }
            .after_pump(latest.clone());
            assert_eq!(sample.snapshot, latest);
        }
    }

    struct ClockReanchoringAudioProbe {
        output: crate::audio::BufferedAudioOutput,
        player: Player,
        origin: Instant,
        pump_interval: Arc<Mutex<Option<(Instant, Instant)>>>,
    }

    impl AudioOutputBackend for ClockReanchoringAudioProbe {
        fn configure(&mut self, f: crate::ffmpeg::PcmFormat) -> crate::audio::Result<()> {
            self.output.configure(f)
        }
        fn start(&mut self) -> crate::audio::Result<()> {
            self.output.start()
        }
        fn pause(&mut self) -> crate::audio::Result<()> {
            self.output.pause()
        }
        fn stop(&mut self) -> crate::audio::Result<()> {
            self.output.stop()
        }
        fn set_volume(&mut self, v: f32) {
            self.output.set_volume(v);
        }
        fn volume(&self) -> f32 {
            self.output.volume()
        }
        fn push(
            &mut self,
            f: crate::ffmpeg::PcmAudioFrame,
        ) -> crate::audio::Result<crate::audio::AudioPushResult> {
            self.output.push(f)
        }
        fn state(&self) -> crate::audio::AudioOutputState {
            self.output.state()
        }
        fn stats(&self) -> crate::audio::AudioRingBufferStats {
            self.output.stats()
        }
        fn can_accept_audio_frame(&self) -> bool {
            let started = Instant::now();
            thread::sleep(Duration::from_millis(10));
            let ended = Instant::now();
            let mut latest = self.player.playback_snapshot();
            latest.clock.sync_to(
                Duration::from_secs(1) + ended.duration_since(self.origin),
                ended,
                crate::playback::PlaybackClockSource::Wall,
            );
            self.player.set_playback_snapshot_for_test(latest);
            *self.pump_interval.lock().unwrap() = Some((started, ended));
            false
        }
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "windows", feature = "wgpu"))]
    fn render_ticks_sample_before_pump_or_at_explicit_display_target() {
        use crate::core::PlayerState;
        use crate::playback::PlaybackClock;
        for timed in [false, true] {
            let mut p = live_danmaku_presenter();
            let origin = Instant::now();
            p.player.set_playback_snapshot_for_test(PlaybackSnapshot {
                clock: PlaybackClock::running_at(Duration::from_secs(1), origin),
                generation: 1,
                state: PlayerState::Playing,
            });
            let pump_interval = Arc::new(Mutex::new(None));
            p.audio.install(Box::new(ClockReanchoringAudioProbe {
                output: crate::audio::BufferedAudioOutput::new(AudioRingBufferConfig::default()),
                player: p.player.clone(),
                origin,
                pump_interval: pump_interval.clone(),
            }));
            let entered = Instant::now();
            let target = entered + Duration::from_secs(1);
            if timed {
                p.render_tick_at(0.0, target).unwrap();
            } else {
                p.render_tick(0.0).unwrap();
            }
            let (pump_started, pump_ended) = pump_interval.lock().unwrap().unwrap();
            let sampled = origin + p.current_media_time - Duration::from_secs(1);
            if timed {
                assert_eq!(sampled, target);
            } else {
                assert!(sampled >= entered);
                assert!(
                    sampled <= pump_started,
                    "pump latency leaked into the untimed frame"
                );
                assert!(sampled < pump_ended);
            }
            assert_eq!(
                p.danmaku_presentation.plan.as_ref().unwrap().media_time,
                p.current_media_time
            );
            assert!(
                !p.danmaku_presentation
                    .plan
                    .as_ref()
                    .unwrap()
                    .items
                    .is_empty()
            );
        }
    }

    #[test]
    #[cfg(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "ios",
        target_os = "tvos",
        feature = "wgpu"
    ))]
    fn display_target_samples_one_clock_for_visuals_and_preserves_commands() {
        use crate::core::PlayerState;
        use crate::playback::PlaybackClock;

        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        let origin = Instant::now();
        let mut snapshot = PlaybackSnapshot {
            clock: PlaybackClock::running_at(Duration::from_secs(10), origin),
            generation: 2,
            state: PlayerState::Playing,
        };
        presenter.current_overlay = Some(CurrentOverlay::Owned(OverlayFrame {
            pts: Duration::ZERO,
            viewport: OverlayViewport::new(640, 360),
            subtitle_planes: vec![],
            subtitle_alpha_planes: vec![],
            subtitle_changed: false,
        }));
        presenter.subtitle_resolution.source = Some(OverlayViewport::new(640, 360));
        presenter.current_surface_metrics = Some(SurfaceMetrics::new(640, 360, 1.0));
        // Replaying the same display target after other work must not move it.
        for hz in [60.0, 120.0] {
            for frame in 1..=6 {
                let elapsed = Duration::from_secs_f64(frame as f64 / hz);
                let target = origin + elapsed;
                presenter.apply_playback_snapshot(&snapshot, Some(target));
                assert_eq!(
                    presenter.current_media_time,
                    Duration::from_secs(10) + elapsed
                );
                let before = presenter.current_media_time;
                presenter.apply_playback_snapshot(&snapshot, Some(target));
                assert_eq!(presenter.current_media_time, before);
                assert_eq!(presenter.current_overlay.as_ref().unwrap().pts, before);
                assert_eq!(presenter.current_generation, 2);
            }
        }
        // Pause and both long and short seeks retain the authoritative epoch.
        snapshot.clock.pause(origin + Duration::from_millis(100));
        snapshot.state = PlayerState::Paused;
        for (generation, position_ms) in [(3, 20000), (4, 8000), (5, 8100), (6, 8000)] {
            snapshot
                .clock
                .seek(Duration::from_millis(position_ms), origin);
            snapshot.generation = generation;
            presenter.apply_playback_snapshot(&snapshot, Some(origin + Duration::from_secs(2)));
            assert_eq!(
                presenter.current_media_time,
                Duration::from_millis(position_ms)
            );
            assert_eq!(presenter.current_generation, generation);
        }
        for rate in [0.5, 1.0, 2.0] {
            snapshot.clock = PlaybackClock::running_at(Duration::from_secs(8), origin);
            snapshot.clock.set_rate(rate, origin);
            snapshot.state = PlayerState::Playing;
            presenter.apply_playback_snapshot(&snapshot, Some(origin + Duration::from_secs(1)));
            assert_eq!(
                presenter.current_media_time,
                Duration::from_secs_f64(8.0 + rate)
            );
            assert_eq!(snapshot.clock.media_time_at(origin), Duration::from_secs(8));
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    struct CapturedComposition {
        has_overlay: bool,
        has_danmaku: bool,
        danmaku_viewport: Option<DanmakuViewport>,
        danmaku_time: Option<Duration>,
        danmaku_generation: Option<u64>,
        danmaku_items: usize,
        width: u32,
        height: u32,
    }

    #[derive(Default)]
    pub(super) struct CaptureCompositionProbe {
        captured: Arc<Mutex<Option<CapturedComposition>>>,
    }

    impl RendererBackend for CaptureCompositionProbe {
        fn attach_surface(&mut self, _surface: PlatformSurface) -> Result<()> {
            Ok(())
        }

        fn detach_surface(&mut self) -> Result<()> {
            Ok(())
        }

        fn resize_surface(&mut self, _metrics: SurfaceMetrics) -> Result<()> {
            Ok(())
        }

        fn render_test_frame(&mut self, _time_seconds: f64) -> Result<()> {
            Ok(())
        }

        fn upload_player_frame(&mut self, _frame: &PlayerVideoFrame) -> Result<()> {
            Ok(())
        }

        fn render_current_frame(&mut self, context: RenderFrameContext<'_>) -> Result<bool> {
            self.observe(context, context.output_width, context.output_height);
            Ok(false)
        }

        fn validate_export_texture_size(&mut self, _width: u32, _height: u32) -> Result<()> {
            Ok(())
        }

        fn export_current_frame_texture(
            &mut self,
            context: RenderFrameContext<'_>,
            width: u32,
            height: u32,
        ) -> Result<Option<crate::core::ExternalTextureFrame>> {
            self.observe(context, width, height);
            Ok(None)
        }

        fn capture_current_frame(
            &mut self,
            context: RenderFrameContext<'_>,
            width: u32,
            height: u32,
        ) -> Result<Option<crate::core::RendererFrameCapture>> {
            self.observe(context, width, height);
            Ok(Some(crate::core::RendererFrameCapture {
                width,
                height,
                rgba: vec![0; width as usize * height as usize * 4],
            }))
        }
    }

    impl CaptureCompositionProbe {
        fn observe(&self, context: RenderFrameContext<'_>, width: u32, height: u32) {
            *self.captured.lock().expect("capture probe mutex poisoned") =
                Some(CapturedComposition {
                    has_overlay: context.overlay.is_some(),
                    has_danmaku: context.danmaku.is_some(),
                    danmaku_viewport: context.danmaku.map(|plan| plan.viewport),
                    danmaku_time: context.danmaku.map(|plan| plan.media_time),
                    danmaku_generation: context.danmaku.map(|plan| plan.generation),
                    danmaku_items: context.danmaku.map_or(0, |plan| plan.items.len()),
                    width,
                    height,
                });
        }
    }

    #[test]
    fn rejected_mediacodec_surface_route_allows_bytebuffer_recovery() {
        let rejected = RejectedVideoImportRoute::new(DecoderBackend::MediaCodec, true, 7);
        let byte_buffer = RejectedVideoImportRoute::new(DecoderBackend::MediaCodec, false, 7);

        assert!(!should_reject_video_import(Some(rejected), byte_buffer));
    }

    #[test]
    fn rejected_mediacodec_bytebuffer_route_suppresses_repeat_failures() {
        let rejected = RejectedVideoImportRoute::new(DecoderBackend::MediaCodec, false, 7);
        let next_byte_buffer = RejectedVideoImportRoute::new(DecoderBackend::MediaCodec, false, 7);
        let software = RejectedVideoImportRoute::new(DecoderBackend::Software, false, 7);

        assert!(should_reject_video_import(Some(rejected), next_byte_buffer));
        assert!(!should_reject_video_import(Some(rejected), software));
    }

    #[test]
    fn rejected_route_does_not_suppress_the_same_route_in_a_new_generation() {
        let rejected = RejectedVideoImportRoute::new(DecoderBackend::MediaCodec, true, 7);
        let reopened_surface = RejectedVideoImportRoute::new(DecoderBackend::MediaCodec, true, 8);

        assert!(!should_reject_video_import(
            Some(rejected),
            reopened_surface
        ));
    }

    #[test]
    fn video_frame_backpressure_logging_is_exponentially_throttled() {
        let reported = (1..=10)
            .filter(|count| should_report_video_frame_backpressure(*count))
            .collect::<Vec<_>>();

        assert_eq!(reported, vec![1, 2, 4, 8]);
    }
    use crate::danmaku::{DanmakuColor, DanmakuItem, DanmakuMode};
    use crate::subtitle::{DecodedSubtitleFrame, SubtitleBitmapPlane};

    pub(super) fn subtitle_frame(start: Duration, end: Option<Duration>) -> PlayerSubtitleFrame {
        let mut frame = DecodedSubtitleFrame::new(2, Some(start), end);
        frame.push_bitmap_plane(
            SubtitleBitmapPlane::new(0, 0, 1, 1, vec![255, 255, 255, 255]),
            false,
        );
        PlayerSubtitleFrame {
            frame,
            pts: Some(start),
            media_time: start,
            late_by: None,
            generation: 1,
        }
    }

    pub(super) fn danmaku_item(id: u64, time: f64, text: &str) -> DanmakuItem {
        DanmakuItem {
            id,
            pts: Duration::from_secs_f64(time),
            text: text.to_string(),
            mode: DanmakuMode::Scroll,
            font_size: 24.0,
            color: DanmakuColor::WHITE,
            opacity: 1.0,
            is_self: false,
            special: None,
        }
    }

    pub(super) fn danmaku_engine(text: &str) -> DfmLayoutEngine {
        let timeline = DanmakuTimeline::new(vec![danmaku_item(1, 1.0, text)]).unwrap();
        DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default())
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_wgpu_presenter_uses_software_decode_until_zero_copy_interop_exists() {
        let mut player = PlayerConfig::default();
        player.renderer = RendererBackendPreference::WgpuFallback;
        player.playback.video_decode = VideoDecodePreference::D3d11va;

        resolve_presenter_player_config(
            &mut player,
            RendererBackendPreference::WgpuFallback,
            false,
        );

        assert_eq!(
            player.playback.video_decode,
            VideoDecodePreference::Software
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_native_presenter_keeps_d3d11va_for_zero_copy_interop() {
        let mut player = PlayerConfig::default();
        player.renderer = RendererBackendPreference::PlatformNative;
        player.playback.video_decode = VideoDecodePreference::D3d11va;

        resolve_presenter_player_config(
            &mut player,
            RendererBackendPreference::PlatformNative,
            false,
        );

        assert_eq!(player.playback.video_decode, VideoDecodePreference::D3d11va);
    }

    #[cfg(target_os = "android")]
    #[test]
    fn android_presenter_uses_bytebuffer_when_ahb_interop_is_unavailable() {
        let mut player = PlayerConfig::default();
        player.playback.video_decode = VideoDecodePreference::MediaCodec;

        resolve_presenter_player_config(&mut player, RendererBackendPreference::Auto, false);

        assert_eq!(
            player.playback.video_decode,
            VideoDecodePreference::MediaCodecByteBuffer
        );
    }

    #[cfg(target_os = "android")]
    #[test]
    fn android_presenter_keeps_surface_mediacodec_when_ahb_interop_is_available() {
        let mut player = PlayerConfig::default();
        player.playback.video_decode = VideoDecodePreference::MediaCodec;

        resolve_presenter_player_config(&mut player, RendererBackendPreference::Auto, true);

        assert_eq!(
            player.playback.video_decode,
            VideoDecodePreference::MediaCodec
        );
    }

    #[cfg(target_os = "android")]
    #[test]
    fn android_presenter_preserves_explicit_non_surface_decode_modes() {
        for mode in [
            VideoDecodePreference::Software,
            VideoDecodePreference::MediaCodecByteBuffer,
        ] {
            let mut player = PlayerConfig::default();
            player.playback.video_decode = mode;

            resolve_presenter_player_config(&mut player, RendererBackendPreference::Auto, false);

            assert_eq!(player.playback.video_decode, mode);
        }
    }

    #[test]
    fn danmaku_generation_bump_clears_stale_plans_after_seek() {
        let mut generation = 7;
        let mut danmaku_generation = 4;

        bump_generation(&mut generation, &mut danmaku_generation);

        assert_eq!(danmaku_generation, 5);
        assert_eq!(generation, 8);
    }

    #[test]
    fn uploaded_frame_keeps_generation_advanced_by_a_danmaku_edit() {
        // Playback generation 3 is on screen; loading danmaku advances the
        // presenter to 4 and a layout is prepared for 4.
        let mut generation = 3;
        let mut danmaku_generation = 1;
        bump_generation(&mut generation, &mut danmaku_generation);
        assert_eq!(generation, 4);

        // A frame decoded for playback generation 3 arrives after the edit. The
        // layout prepared for 4 must stay valid, so the generation stays at 4.
        assert_eq!(generation_after_upload(generation, 3), 4);
        // The formula this replaced, frame.max(danmaku_generation).max(1), went
        // back to 3 here and rejected the prepared layout for one refresh.
        assert_eq!(3u64.max(danmaku_generation).max(1), 3);

        // A frame from a newer playback generation still advances it.
        assert_eq!(generation_after_upload(4, 6), 6);
    }

    #[test]
    fn danmaku_motion_trace_detects_only_opposite_scroll_direction() {
        assert!(danmaku_motion_backstep(DanmakuMode::Scroll, 500.0, 490.0) <= 0.0);
        assert_eq!(
            danmaku_motion_backstep(DanmakuMode::Scroll, 490.0, 495.0),
            5.0
        );
        assert!(danmaku_motion_backstep(DanmakuMode::ScrollReverse, 100.0, 110.0) <= 0.0);
        assert_eq!(
            danmaku_motion_backstep(DanmakuMode::ScrollReverse, 110.0, 104.0),
            6.0
        );
        assert_eq!(danmaku_motion_backstep(DanmakuMode::Top, 100.0, 140.0), 0.0);
    }

    #[test]
    fn presenter_config_disables_idle_test_pattern_by_default() {
        assert!(!PresenterConfig::default().render_test_pattern_when_idle);
    }

    #[test]
    fn repeated_playback_rate_request_keeps_pending_transition_deadline() {
        let deadline = Instant::now() + Duration::from_millis(250);
        let pending = PendingPlaybackRate {
            rate: 2.0,
            commit_at: deadline,
        };

        assert!(playback_rate_request_is_idempotent(1.0, Some(pending), 2.0));
        assert_eq!(pending.commit_at, deadline);
        assert!(playback_rate_request_is_idempotent(2.0, None, 2.0));
        assert!(!playback_rate_request_is_idempotent(
            1.0,
            Some(pending),
            1.5
        ));
    }

    #[test]
    fn audio_transition_bridge_includes_platform_output_duration() {
        let snapshot = AudioClockSnapshot {
            media_time: Some(Duration::from_secs(1)),
            queued_duration: Some(Duration::from_millis(250)),
            queued_frames: 12_000,
            read_frames: 0,
            written_frames: 12_000,
            underflow_frames: 0,
        };

        assert_eq!(
            audio_transition_bridge(Some(snapshot), Duration::from_millis(60)),
            Some(Duration::from_millis(310))
        );
        assert_eq!(
            audio_transition_bridge(
                Some(AudioClockSnapshot {
                    queued_duration: Some(Duration::ZERO),
                    ..snapshot
                }),
                Duration::from_millis(60),
            ),
            Some(Duration::from_millis(60))
        );
    }

    #[cfg(feature = "wgpu")]
    #[test]
    fn audio_reset_preserves_pending_rate_for_transition() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        presenter.pending_playback_rate = Some(PendingPlaybackRate {
            rate: 2.0,
            commit_at: Instant::now(),
        });

        presenter.reset_audio_output();
        assert_eq!(
            presenter.pending_playback_rate.map(|pending| pending.rate),
            Some(2.0)
        );
    }

    #[cfg(feature = "wgpu")]
    #[test]
    fn terminal_audio_reset_restores_committed_rate() {
        use crate::audio::BufferedAudioOutput;
        use crate::ffmpeg::{PcmAudioFrame, PcmFormat};

        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        let output = BufferedAudioOutput::new(AudioRingBufferConfig::default());
        presenter.audio.install(Box::new(output));
        presenter.audio.rate(&presenter.player, 2.0, true);
        presenter.playback_rate = 1.0;
        presenter.pending_playback_rate = Some(PendingPlaybackRate {
            rate: 2.0,
            commit_at: Instant::now(),
        });

        presenter.reset_audio_output_with_committed_rate();
        let format = PcmFormat::f32_interleaved(48_000, 2);
        presenter
            .audio
            .local()
            .push(PcmAudioFrame {
                format,
                pts: Some(Duration::ZERO),
                frames: 24_000,
                samples: vec![0.0; 48_000],
            })
            .unwrap();

        assert_eq!(
            presenter
                .audio
                .local()
                .clock_snapshot()
                .unwrap()
                .queued_frames,
            24_000
        );
        assert!(presenter.pending_playback_rate.is_none());
    }

    #[cfg(feature = "wgpu")]
    #[test]
    fn failed_pending_rate_commit_clears_transition_state() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        presenter.pending_playback_rate = Some(PendingPlaybackRate {
            rate: 2.0,
            commit_at: Instant::now(),
        });

        assert!(presenter.commit_pending_playback_rate_now().is_err());
        assert!(presenter.pending_playback_rate.is_none());
        assert_eq!(presenter.playback_rate, 1.0);
    }

    #[test]
    fn audio_frame_pump_duration_uses_supported_rate_bounds() {
        use crate::core::pcm_audio_frame_playback_duration;
        let frame = crate::ffmpeg::PcmAudioFrame {
            format: crate::ffmpeg::PcmFormat::f32_interleaved(48_000, 2),
            pts: None,
            frames: 48_000,
            samples: vec![0.0; 96_000],
        };

        assert_eq!(
            pcm_audio_frame_playback_duration(&frame, f64::MIN_POSITIVE),
            Duration::from_secs(4)
        );
        assert_eq!(
            pcm_audio_frame_playback_duration(&frame, 64.0),
            Duration::from_secs_f64(1.0 / 16.0)
        );
        assert_eq!(
            pcm_audio_frame_playback_duration(&frame, f64::NAN),
            Duration::from_secs(1)
        );

        let zero_rate = crate::ffmpeg::PcmAudioFrame {
            format: crate::ffmpeg::PcmFormat::f32_interleaved(0, 2),
            pts: None,
            frames: 40,
            samples: Vec::new(),
        };
        assert_eq!(
            pcm_audio_frame_playback_duration(&zero_rate, 1.0),
            Duration::ZERO
        );

        let empty = crate::ffmpeg::PcmAudioFrame {
            format: crate::ffmpeg::PcmFormat::f32_interleaved(48_000, 2),
            pts: None,
            frames: 0,
            samples: Vec::new(),
        };
        assert_eq!(
            pcm_audio_frame_playback_duration(&empty, 1.0),
            Duration::ZERO
        );
    }

    #[test]
    fn audio_pump_duration_limit_reaches_start_buffer_for_short_and_common_frames() {
        use crate::core::pcm_audio_frame_playback_duration;
        for (sample_rate, pcm_frames, playback_rate) in [
            (48_000, 40, 1.0),    // TrueHD 48 kHz
            (48_000, 40, 2.0),    // TrueHD 48 kHz @ 2x
            (96_000, 80, 1.0),    // TrueHD 96 kHz
            (48_000, 1_024, 1.0), // AAC 48 kHz
            (44_100, 1_024, 1.0), // AAC 44.1 kHz
            (48_000, 960, 1.0),   // Opus 20 ms
            (48_000, 1_152, 1.0), // MP3 24 ms
            (48_000, 1_536, 1.0), // AC-3 32 ms
            (48_000, 1_024, 2.0), // AAC 48 kHz @ 2x
        ] {
            let frame = crate::ffmpeg::PcmAudioFrame {
                format: crate::ffmpeg::PcmFormat::f32_interleaved(sample_rate, 2),
                pts: None,
                frames: pcm_frames,
                samples: vec![0.0; pcm_frames * 2],
            };
            let frame_duration = pcm_audio_frame_playback_duration(&frame, playback_rate);
            let mut pumped_duration = Duration::ZERO;
            let mut pumped_frames = 0usize;
            while pumped_duration < AUDIO_PUMP_DURATION_LIMIT {
                pumped_duration = pumped_duration.saturating_add(frame_duration);
                pumped_frames += 1;
            }
            assert!(
                pumped_duration >= AUDIO_START_BUFFER,
                "{sample_rate} Hz ({pcm_frames} samples) at {playback_rate}x only pumped {pumped_duration:?}"
            );
            if pcm_frames == 40 {
                // Must dramatically exceed the legacy 16/24-frame limits.
                assert!(pumped_frames >= 300);
            }
        }
    }

    #[cfg(feature = "wgpu")]
    fn playing_audio_presenter() -> PresenterRuntime {
        let presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        let mut snapshot = presenter.player.playback_snapshot();
        snapshot.state = crate::core::PlayerState::Playing;
        presenter.player.set_playback_snapshot_for_test(snapshot);
        presenter
    }

    #[cfg(feature = "wgpu")]
    #[test]
    fn pump_audio_fills_start_buffer_with_short_truehd_frames_in_one_tick() {
        use crate::audio::BufferedAudioOutput;
        use crate::ffmpeg::{PcmAudioFrame, PcmFormat};

        let mut presenter = playing_audio_presenter();
        presenter.audio.install(Box::new(BufferedAudioOutput::new(
            AudioRingBufferConfig::default(),
        )));
        let (tx, rx) = crossbeam_channel::bounded(600);
        presenter.audio_frames = rx;

        let format = PcmFormat::f32_interleaved(48_000, 2);
        let generation = presenter.player.playback_generation();
        // Queue 500 ms (600 x 40-sample frames) of TrueHD-sized PCM.
        for index in 0..600usize {
            tx.send(PlayerAudioFrame {
                frame: PcmAudioFrame {
                    format,
                    pts: Some(Duration::from_secs_f64((index * 40) as f64 / 48_000.0)),
                    frames: 40,
                    samples: vec![0.0; 80],
                },
                generation,
            })
            .unwrap();
        }

        presenter.pump_audio();
        // A single tick is bounded by AUDIO_PUMP_DURATION_LIMIT (350 ms = 420
        // 40-sample frames) and leaves remaining frames queued for later ticks.
        assert!(presenter.stats().pushed_audio_frames <= 421);
        assert!(!presenter.audio_frames.is_empty());

        // Under normal scheduling a single tick fills AUDIO_START_BUFFER; allow
        // up to 3 extra ticks so an unoptimized CI host preempted past
        // AUDIO_PUMP_TIME_BUDGET (4 ms) cannot flake (the legacy 16-frame cap
        // could pump at most 64 frames / 53 ms in 4 ticks).
        for _ in 0..3 {
            if presenter
                .audio
                .snapshot()
                .clock
                .and_then(|s| s.queued_duration)
                .is_some_and(|d| d >= AUDIO_START_BUFFER)
            {
                break;
            }
            presenter.pump_audio();
        }

        let queued = presenter
            .audio
            .local()
            .clock_snapshot()
            .and_then(|snapshot| snapshot.queued_duration)
            .expect("queued audio duration");
        assert!(
            queued >= AUDIO_START_BUFFER,
            "expected at least {:?} queued, got {:?}",
            AUDIO_START_BUFFER,
            queued
        );
    }

    #[cfg(feature = "wgpu")]
    #[test]
    fn pump_audio_refills_buffer_at_fast_rate_with_soundtouch_warmup() {
        use crate::audio::BufferedAudioOutput;
        use crate::ffmpeg::{PcmAudioFrame, PcmFormat};

        let mut presenter = playing_audio_presenter();
        let mut output = BufferedAudioOutput::new(AudioRingBufferConfig::default());
        output.set_playback_rate(2.0);
        presenter.audio.install(Box::new(output));
        presenter.audio.rate(&presenter.player, 2.0, false);
        presenter.playback_rate = 2.0;

        let (tx, rx) = crossbeam_channel::bounded(128);
        presenter.audio_frames = rx;
        let format = PcmFormat::f32_interleaved(48_000, 2);
        let generation = presenter.player.playback_generation();
        // Queue ~1.7 s of source PCM (~850 ms at 2x). Unoptimized debug builds
        // may hit AUDIO_PUMP_TIME_BUDGET (4 ms) inside SoundTouch, so allow a
        // few back-to-back ticks without waiting for wall-clock intervals.
        for index in 0..80usize {
            tx.send(PlayerAudioFrame {
                frame: PcmAudioFrame {
                    format,
                    pts: Some(Duration::from_secs_f64((index * 1_024) as f64 / 48_000.0)),
                    frames: 1_024,
                    samples: vec![0.0; 2_048],
                },
                generation,
            })
            .unwrap();
        }

        for _ in 0..8 {
            presenter.pump_audio();
            if presenter
                .audio
                .snapshot()
                .clock
                .and_then(|s| s.queued_duration)
                .is_some_and(|d| d >= AUDIO_START_BUFFER)
            {
                break;
            }
        }

        let queued = presenter
            .audio
            .local()
            .clock_snapshot()
            .and_then(|snapshot| snapshot.queued_duration)
            .expect("queued audio duration at 2x");
        assert!(
            queued >= AUDIO_START_BUFFER,
            "expected SoundTouch 2x refill to reach {:?}, got {:?}",
            AUDIO_START_BUFFER,
            queued
        );
    }

    #[cfg(feature = "wgpu")]
    #[test]
    fn pump_audio_counts_oversized_and_failed_frames_against_the_budget() {
        use crate::audio::{
            AudioError, AudioOutputState, AudioRingBufferStats, BufferedAudioOutput,
        };
        use crate::ffmpeg::{PcmAudioFrame, PcmFormat};

        // 1. Oversized frame (> AUDIO_PUMP_DURATION_LIMIT) is admitted once per tick.
        let mut presenter = playing_audio_presenter();
        presenter.audio.install(Box::new(BufferedAudioOutput::new(
            AudioRingBufferConfig::default(),
        )));
        let (tx, rx) = crossbeam_channel::bounded(4);
        presenter.audio_frames = rx;
        let format = PcmFormat::f32_interleaved(48_000, 2);
        let generation = presenter.player.playback_generation();
        for index in 0..2usize {
            tx.send(PlayerAudioFrame {
                frame: PcmAudioFrame {
                    format,
                    pts: Some(Duration::from_millis((index * 500) as u64)),
                    frames: 24_000,
                    samples: vec![0.0; 48_000],
                },
                generation,
            })
            .unwrap();
        }

        presenter.pump_audio();
        assert_eq!(presenter.stats().pushed_audio_frames, 1);
        assert_eq!(presenter.audio_frames.len(), 1);

        // A failing output drains two 200 ms frames before reaching the 350 ms limit.
        struct FailingAudioOutput;
        impl AudioOutputBackend for FailingAudioOutput {
            fn configure(&mut self, _format: PcmFormat) -> crate::audio::Result<()> {
                Ok(())
            }
            fn start(&mut self) -> crate::audio::Result<()> {
                Ok(())
            }
            fn pause(&mut self) -> crate::audio::Result<()> {
                Ok(())
            }
            fn stop(&mut self) -> crate::audio::Result<()> {
                Ok(())
            }
            fn set_volume(&mut self, _volume: f32) {}
            fn volume(&self) -> f32 {
                1.0
            }
            fn push(
                &mut self,
                _frame: PcmAudioFrame,
            ) -> crate::audio::Result<crate::audio::AudioPushResult> {
                Err(AudioError::Backend("simulated disconnect".to_string()))
            }
            fn state(&self) -> AudioOutputState {
                AudioOutputState::Stopped
            }
            fn stats(&self) -> AudioRingBufferStats {
                AudioRingBufferStats::default()
            }
        }

        let mut failing_presenter = playing_audio_presenter();
        failing_presenter
            .audio
            .install(Box::new(FailingAudioOutput));
        let (tx, rx) = crossbeam_channel::bounded(4);
        failing_presenter.audio_frames = rx;
        let generation = failing_presenter.player.playback_generation();
        for _ in 0..3 {
            tx.send(PlayerAudioFrame {
                frame: PcmAudioFrame {
                    format,
                    pts: Some(Duration::ZERO),
                    frames: 9_600,
                    samples: vec![0.0; 19_200],
                },
                generation,
            })
            .unwrap();
        }

        failing_presenter.pump_audio();
        assert_eq!(failing_presenter.stats().audio_failures, 2);
        assert_eq!(failing_presenter.stats().pushed_audio_frames, 0);
        assert_eq!(failing_presenter.audio_frames.len(), 1);
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn layout_config_generation_does_not_disturb_the_playback_clock() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        let playback_generation = presenter.player.playback_generation();
        presenter.current_media_time = Duration::from_millis(2050);

        let original_layout_generation = presenter.current_generation;
        let mut config = DanmakuLayoutConfig::default();
        config.font_size += 1.0;
        presenter.set_danmaku_config(config);

        // A danmaku layout generation invalidates prepared plans; it is not a
        // seek, so it must leave the shared playback clock untouched.
        assert!(presenter.current_generation > original_layout_generation);
        assert_eq!(presenter.player.playback_generation(), playback_generation);
        assert_eq!(presenter.current_media_time, Duration::from_millis(2050));
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn idle_tick_does_not_render_test_pattern_by_default() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();

        let stats = presenter.render_tick(0.0).unwrap();

        assert_eq!(stats.rendered_test_frames, 0);
        assert_eq!(
            presenter.runtime_snapshot().last_render_test_duration,
            Duration::ZERO
        );
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn foreground_tick_keeps_video_resume_pending_until_surface_is_ready() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        presenter.audio_only_tick_active = true;

        presenter.render_tick(0.0).unwrap();
        assert!(presenter.audio_only_tick_active);
        assert!(presenter.resume_pending);

        presenter.render_tick(0.016).unwrap();
        assert!(presenter.audio_only_tick_active);
        assert!(presenter.resume_pending);

        presenter.audio_only_tick().unwrap();
        assert!(presenter.audio_only_tick_active);
        assert!(!presenter.resume_pending);
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn foreground_video_resume_stops_retrying_after_the_attempt_budget() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        presenter.audio_only_tick_active = true;
        presenter.resume_pending = true;

        for attempt in 1..MAX_VIDEO_DECODE_RESUME_ATTEMPTS {
            presenter.note_video_decode_resume_failure("playback worker is not running");
            assert_eq!(presenter.video_decode_resume_attempts, attempt);
            assert!(presenter.resume_pending);
        }

        presenter.note_video_decode_resume_failure("playback worker is not running");
        assert_eq!(
            presenter.video_decode_resume_attempts,
            MAX_VIDEO_DECODE_RESUME_ATTEMPTS
        );
        assert!(!presenter.resume_pending);

        // A spent budget must not be re-armed by the next display frame, or the
        // wedged worker would be probed once per tick again.
        presenter.render_tick(0.016).unwrap();
        assert!(presenter.audio_only_tick_active);
        assert!(!presenter.resume_pending);
        assert_eq!(
            presenter.video_decode_resume_attempts,
            MAX_VIDEO_DECODE_RESUME_ATTEMPTS
        );

        // A new background/foreground cycle opens a fresh window.
        presenter.audio_only_tick().unwrap();
        assert_eq!(presenter.video_decode_resume_attempts, 0);
        presenter.render_tick(0.032).unwrap();
        assert!(presenter.resume_pending);
    }

    #[test]
    #[cfg(all(
        feature = "wgpu",
        any(
            target_os = "macos",
            target_os = "ios",
            target_os = "tvos",
            all(target_os = "linux", not(target_env = "ohos"))
        )
    ))]
    fn export_resumes_video_decode_within_the_foreground_attempt_budget() {
        let mut config = PresenterConfig::default();
        config.player.renderer = RendererBackendPreference::WgpuFallback;
        let mut presenter = PresenterRuntime::new(config).unwrap();

        // A spent budget is not re-probed by export frames either, and the
        // export keeps returning without an error.
        presenter.audio_only_tick_active = true;
        presenter.video_decode_resume_attempts = MAX_VIDEO_DECODE_RESUME_ATTEMPTS;
        for _ in 0..3 {
            assert!(
                presenter
                    .export_frame_texture(320, 180, 1.0)
                    .unwrap()
                    .is_none()
            );
            assert!(presenter.audio_only_tick_active);
            assert_eq!(
                presenter.video_decode_resume_attempts,
                MAX_VIDEO_DECODE_RESUME_ATTEMPTS
            );
        }

        // A new background window lets the next export resume at once,
        // without waiting for a display surface.
        presenter.audio_only_tick().unwrap();
        assert!(
            presenter
                .export_frame_texture(320, 180, 1.0)
                .unwrap()
                .is_none()
        );
        assert!(!presenter.audio_only_tick_active);
        assert!(!presenter.resume_pending);
        assert_eq!(presenter.video_decode_resume_attempts, 0);
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn stop_keeps_the_video_decode_resume_owed_to_the_reused_worker() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        presenter.audio_only_tick_active = true;
        presenter.resume_pending = true;
        presenter.video_decode_resume_attempts = MAX_VIDEO_DECODE_RESUME_ATTEMPTS;

        // `stop` reuses the current engine and never clears its
        // `video_decode_suspended` flag, so the presenter must keep owing it a
        // resume; only the in-flight attempt and its budget are dropped.
        let _ = presenter.stop();
        assert!(presenter.audio_only_tick_active);
        assert!(!presenter.resume_pending);
        assert_eq!(presenter.video_decode_resume_attempts, 0);

        // Returning to the foreground still arms the resume, so playback does
        // not stay audio-only with a frozen frame.
        presenter.render_tick(0.0).unwrap();
        assert!(presenter.resume_pending);
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn only_engine_replacing_boundaries_forget_the_video_decode_resume() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();

        // `open` builds a fresh engine and `close` retires the worker, and a
        // new engine decodes video, so the presenter owes it no resume.
        presenter.audio_only_tick_active = true;
        presenter.resume_pending = true;
        presenter.video_decode_resume_attempts = 2;
        presenter.reset_video_decode_resume_state();
        assert!(!presenter.audio_only_tick_active);
        assert!(!presenter.resume_pending);
        assert_eq!(presenter.video_decode_resume_attempts, 0);

        // `stop` and a stopped-at-end replay reuse the engine, which keeps its
        // `video_decode_suspended` flag set, so the obligation must survive.
        presenter.audio_only_tick_active = true;
        presenter.resume_pending = true;
        presenter.video_decode_resume_attempts = 2;
        presenter.cancel_pending_video_decode_resume();
        assert!(presenter.audio_only_tick_active);
        assert!(!presenter.resume_pending);
        assert_eq!(presenter.video_decode_resume_attempts, 0);
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn repeated_danmaku_config_does_not_bump_generation() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        let original_generation = presenter.current_generation;

        presenter.set_danmaku_config(DanmakuLayoutConfig::default());

        assert_eq!(presenter.current_generation, original_generation);

        let mut config = DanmakuLayoutConfig::default();
        config.font_size += 1.0;
        presenter.set_danmaku_config(config.clone());
        let changed_generation = presenter.current_generation;

        assert!(changed_generation > original_generation);
        presenter.set_danmaku_config(config);

        assert_eq!(presenter.current_generation, changed_generation);
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn paint_only_danmaku_config_does_not_bump_generation() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        let original_generation = presenter.current_generation;
        let mut config = DanmakuLayoutConfig::default();
        config.opacity = 0.45;
        config.shadow_style = crate::danmaku::DanmakuShadowStyle::None;

        presenter.set_danmaku_config(config);

        assert_eq!(presenter.current_generation, original_generation);
        assert_eq!(presenter.danmaku.config().opacity, 0.45);
        assert_eq!(
            presenter.danmaku.config().shadow_style,
            crate::danmaku::DanmakuShadowStyle::None
        );
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn re_enabling_danmaku_requests_the_current_window_immediately() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        presenter.set_danmaku_timeline(
            DanmakuTimeline::new(vec![danmaku_item(1, 5.0, "ready")]).unwrap(),
        );
        let viewport = DanmakuViewport::new(1920, 1080);
        presenter.current_danmaku_viewport = Some(viewport);
        presenter.current_media_time = Duration::from_secs(5);
        let original_generation = presenter.current_generation;
        presenter.danmaku_presentation.plan = Some(DanmakuRenderPlan::empty(
            presenter.current_media_time,
            original_generation,
            viewport,
        ));

        presenter.set_danmaku_enabled(false);
        assert_eq!(
            presenter.current_generation, original_generation,
            "hiding danmaku must not start an asynchronous layout transition"
        );
        assert!(
            presenter.danmaku_presentation.plan.is_none(),
            "hiding danmaku must clear the visible plan synchronously"
        );

        presenter.set_danmaku_enabled(true);

        assert!(presenter.current_generation > original_generation);
        assert!(presenter.current_danmaku_prepared.is_none());
        let request = presenter
            .danmaku_planner
            .last_requested
            .expect("re-enabling danmaku must enqueue a replacement layout");
        assert_eq!(request.generation, presenter.current_generation);
        assert_eq!(request.viewport, viewport);
        assert_eq!(
            request.media_time,
            quantize_duration(presenter.current_media_time, DANMAKU_PLAN_REQUEST_QUANTUM)
        );
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn disabling_danmaku_rejects_an_in_flight_enabled_plan() {
        let viewport = DanmakuViewport::new(640, 360);
        let timeline = DanmakuTimeline::new(vec![crate::danmaku::DanmakuItem {
            id: 1,
            pts: Duration::from_secs(5),
            text: "stale".to_string(),
            mode: DanmakuMode::Top,
            font_size: 24.0,
            color: crate::danmaku::DanmakuColor::WHITE,
            opacity: 1.0,
            is_self: false,
            special: None,
        }])
        .unwrap();
        let mut stale_engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let stale_prepared = stale_engine.prepare(viewport, 1);

        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        presenter.current_danmaku_viewport = Some(viewport);
        presenter.current_media_time = Duration::from_secs(5);
        let generation = presenter.current_generation;
        presenter.set_danmaku_enabled(false);

        // Simulate a planner result that began before the visibility toggle
        // and reaches the presenter immediately after it.
        presenter.current_danmaku_prepared = Some(CurrentDanmakuPrepared {
            key: DanmakuPlanKey {
                media_time: presenter.current_media_time,
                viewport,
                generation,
            },
            prepared: Arc::new(stale_prepared),
            window_start: Duration::ZERO,
            window_end: Duration::from_secs(10),
        });
        presenter.danmaku_presentation.plan = Some(DanmakuRenderPlan::empty(
            presenter.current_media_time,
            generation,
            viewport,
        ));

        presenter.refresh_current_danmaku_plan_from_prepared();
        assert!(
            presenter.danmaku_presentation.plan.is_none(),
            "an enabled plan completed before hiding must not become visible again"
        );

        presenter.current_danmaku_prepared = None;
        presenter.request_current_danmaku_plan_for_current_time();
        assert!(
            presenter.danmaku_planner.last_requested.is_none(),
            "the hidden state must not enqueue empty replacement layouts"
        );
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "windows", feature = "wgpu"))]
    fn host_queries_the_shared_danmaku_window_on_another_thread() {
        let presenter = live_danmaku_presenter();
        let (window, generation) = presenter.danmaku_prepared().expect("a planned window");
        let time = presenter.current_media_time;
        assert!(Arc::ptr_eq(
            &window,
            &presenter
                .current_danmaku_prepared
                .as_ref()
                .unwrap()
                .prepared
        ));
        let layout = window.frame_layout(time, generation);
        assert!(!layout.items.is_empty());
        let later = time + Duration::from_millis(17);
        let reader = Arc::clone(&window);
        let next = std::thread::spawn(move || reader.frame_layout(later, generation))
            .join()
            .unwrap();
        assert!(next.items[0].x < layout.items[0].x);
        assert!(
            presenter
                .danmaku_frame_layout(Duration::from_secs(11))
                .unwrap()
                .items
                .is_empty()
        );
        assert_eq!(layout.generation, generation);
        // Same window, same instant: a pure query, and it agrees with the
        // convenience entry point.
        assert_eq!(window.frame_layout(time, generation).items, layout.items);
        assert_eq!(
            presenter.danmaku_frame_layout(time).unwrap().items.len(),
            layout.items.len()
        );
    }

    /// A new query sees paint edits while a retained snapshot stays immutable.
    #[test]
    #[cfg(any(target_os = "macos", target_os = "windows", feature = "wgpu"))]
    fn danmaku_paint_changes_preserve_outstanding_snapshots() {
        let mut presenter = live_danmaku_presenter();
        let time = presenter.current_media_time;
        let opacity_of = |presenter: &PresenterRuntime| {
            let (window, generation) = presenter.danmaku_prepared().expect("a planned window");
            window
                .frame_layout(time, generation)
                .items
                .first()
                .map(|item| item.opacity)
        };
        let (previous, generation) = presenter.danmaku_prepared().unwrap();
        let before = opacity_of(&presenter);

        let mut config = presenter.danmaku.config().clone();
        config.opacity = if config.opacity > 0.5 { 0.3 } else { 0.9 };
        presenter.set_danmaku_config(config);

        let (current, _) = presenter.danmaku_prepared().unwrap();
        assert!(!Arc::ptr_eq(&previous, &current));
        assert_ne!(before, opacity_of(&presenter));
        assert_eq!(
            before,
            Some(previous.frame_layout(time, generation).items[0].opacity)
        );
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "windows", feature = "wgpu"))]
    fn host_danmaku_placements_match_the_presenter_plan() {
        let mut presenter = live_danmaku_presenter();
        let time = presenter.current_media_time;

        let plan = presenter
            .danmaku_presentation
            .plan
            .as_ref()
            .unwrap()
            .clone();
        let frame = presenter.danmaku_frame_layout(time).unwrap();
        let plan_ids: std::collections::BTreeSet<u64> =
            plan.items.iter().map(|glyph| glyph.item_id).collect();
        let frame_ids: std::collections::BTreeSet<u64> =
            frame.items.iter().map(|item| item.item_id).collect();
        assert!(!frame_ids.is_empty(), "the window holds comments at 1s");
        assert_eq!(
            frame_ids, plan_ids,
            "plan and frame describe the same comments"
        );
        assert_eq!(frame.viewport, plan.viewport);

        presenter.clear_danmaku();
        assert!(presenter.danmaku_prepared().is_none());
        assert!(presenter.danmaku_frame_layout(time).is_none());
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "windows", feature = "wgpu"))]
    fn host_composition_gates_display_and_export_but_preserves_planning() {
        let mut presenter = live_danmaku_presenter();
        let captured = Arc::new(Mutex::new(None));
        presenter.renderer = Box::new(CaptureCompositionProbe {
            captured: captured.clone(),
        });
        assert!(presenter.danmaku_composited());
        for enabled in [true, false, true] {
            presenter.set_danmaku_composited(enabled);
            presenter.render_tick(0.0).unwrap();
            assert_eq!(
                captured.lock().unwrap().take().unwrap().has_danmaku,
                enabled
            );
            presenter.export_frame_texture(1280, 720, 2.0).unwrap();
            assert_eq!(
                captured.lock().unwrap().take().unwrap().has_danmaku,
                enabled
            );
            assert!(presenter.danmaku_prepared().is_some());
        }
        presenter.set_danmaku_enabled(false);
        assert!(presenter.danmaku_prepared().is_none());
        assert!(presenter.danmaku_frame_layout(Duration::ZERO).is_none());
    }

    #[cfg(any(target_os = "macos", target_os = "windows", feature = "wgpu"))]
    fn live_danmaku_presenter() -> PresenterRuntime {
        let viewport = DanmakuViewport::with_scale(1280, 720, 2.0);
        let timeline = DanmakuTimeline::new(
            (0..30)
                .map(|i| crate::danmaku::DanmakuItem {
                    id: i + 1,
                    pts: Duration::from_secs(i),
                    text: "实时调整弹幕".into(),
                    mode: DanmakuMode::Scroll,
                    font_size: 25.0,
                    color: crate::danmaku::DanmakuColor::WHITE,
                    opacity: 1.0,
                    is_self: false,
                    special: None,
                })
                .collect(),
        )
        .unwrap();
        let mut presenter = PresenterRuntime::new(PresenterConfig {
            danmaku: Some(timeline),
            ..PresenterConfig::default()
        })
        .unwrap();
        presenter.renderer = Box::new(CaptureCompositionProbe {
            captured: Arc::new(Mutex::new(None)),
        });
        presenter.current_media_time = Duration::from_secs(1);
        presenter.current_danmaku_viewport = Some(viewport);
        presenter.current_danmaku_prepared = Some(CurrentDanmakuPrepared {
            key: DanmakuPlanKey {
                media_time: presenter.current_media_time,
                viewport,
                generation: presenter.current_generation,
            },
            prepared: Arc::new({
                let mut engine = presenter.danmaku.detached();
                engine.set_timeline(presenter.danmaku_session.active_timeline_clone());
                engine.prepare(viewport, presenter.current_generation)
            }),
            window_start: Duration::ZERO,
            window_end: Duration::from_secs(10),
        });
        presenter.refresh_current_danmaku_plan_from_prepared();
        presenter
    }

    #[test]
    #[ignore = "track update latency with 50,000 imported comments"]
    #[cfg(any(target_os = "macos", target_os = "windows", feature = "wgpu"))]
    fn bench_danmaku_track_edits() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        let viewport = DanmakuViewport::new(1920, 1080);
        let media_time = Duration::from_secs(600);
        for track in 0..2 {
            let timeline = DanmakuTimeline::new(
                (1..=25_000)
                    .map(|id| danmaku_item(id, id as f64 * 0.3, &format!("track {track} #{id:05}")))
                    .collect(),
            )
            .unwrap();
            presenter.add_danmaku_track(
                timeline,
                "track",
                DanmakuTrackSource::Json,
                track * 50_000,
            );
        }
        for action in ["offset", "send"] {
            let mut dispatch = Vec::new();
            let mut complete = Vec::new();
            for i in 0..45 {
                let start = Instant::now();
                if action == "offset" {
                    presenter.set_danmaku_global_offset(if i % 2 == 0 { 50_000 } else { -50_000 });
                } else {
                    presenter
                        .send_danmaku("live", None, DanmakuMode::Scroll, Some(media_time))
                        .unwrap();
                }
                let key = DanmakuPlanKey {
                    media_time,
                    viewport,
                    generation: presenter.current_generation,
                };
                presenter.danmaku_planner.request_plan(key);
                let submitted = start.elapsed();
                let result = loop {
                    if let Some(plan) = presenter.danmaku_planner.try_recv() {
                        break plan;
                    }
                    assert!(start.elapsed() < Duration::from_secs(10));
                    thread::yield_now();
                };
                let elapsed = start.elapsed();
                assert_eq!(result.key, key);
                assert!(!result.prepared.items().is_empty());
                if i >= 5 {
                    dispatch.push(submitted);
                    complete.push(elapsed);
                }
            }
            for (stage, mut samples) in [("dispatch", dispatch), ("complete", complete)] {
                samples.sort_unstable();
                eprintln!(
                    "track {action}_{stage} median {:?} p95 {:?}",
                    samples[20], samples[38]
                );
            }
        }
    }

    #[test]
    #[ignore = "presenter CPU cost after preparing a dense 4K danmaku window"]
    #[cfg(any(target_os = "macos", target_os = "windows", feature = "wgpu"))]
    fn bench_danmaku_presentation() {
        use std::hint::black_box;
        let mut presenter = live_danmaku_presenter();
        let viewport = DanmakuViewport::new(3840, 2160);
        let base = Duration::from_secs(4);
        let timeline = DanmakuTimeline::new(
            (1..=240)
                .map(|id| {
                    let mut item =
                        danmaku_item(id, id as f64 / 60.0, &format!("每秒六十条弹幕 4K #{id:03}"));
                    item.is_self = id % 27 == 0;
                    item
                })
                .collect(),
        )
        .unwrap();
        let mut engine = DfmLayoutEngine::new(
            timeline,
            DanmakuLayoutConfig {
                allow_stacking: true,
                random_colors: true,
                ..DanmakuLayoutConfig::default()
            },
        );
        let mut preparation = Vec::new();
        for i in 0..45 {
            let start = Instant::now();
            let prepared = engine.prepare(viewport, presenter.current_generation);
            let elapsed = start.elapsed();
            assert!(!black_box(prepared.items()).is_empty());
            if i >= 5 {
                preparation.push(elapsed);
            }
        }
        preparation.sort_unstable();
        eprintln!(
            "danmaku prepare median {:?} p95 {:?}",
            preparation[20], preparation[38],
        );
        let generation = presenter.current_generation;
        presenter.current_danmaku_viewport = Some(viewport);
        presenter.current_danmaku_prepared = Some(CurrentDanmakuPrepared {
            key: DanmakuPlanKey {
                media_time: base,
                viewport,
                generation,
            },
            prepared: Arc::new(engine.prepare(viewport, generation)),
            window_start: Duration::ZERO,
            window_end: Duration::from_secs(10),
        });
        // Batch identical display ticks so even a cache hit is measurable.
        for (name, batch) in [("scroll", 1), ("arrivals", 1), ("paused", 64)] {
            let mut samples = Vec::new();
            let mut count = 0;
            for i in 0..320 {
                presenter.current_media_time = match name {
                    "arrivals" => Duration::from_millis(2000 + (i % 120) * 17),
                    "scroll" => base + Duration::from_millis(i * 4),
                    _ => base,
                };
                let started = Instant::now();
                for _ in 0..batch {
                    black_box(&mut presenter).refresh_current_danmaku_plan_from_prepared();
                }
                let elapsed = started.elapsed() / batch;
                count += black_box(&presenter.danmaku_presentation.plan)
                    .as_ref()
                    .unwrap()
                    .items
                    .len();
                if i >= 20 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            assert!(count > 0);
            eprintln!(
                "danmaku {name} median {:?} p95 {:?}, {} glyphs",
                samples[150],
                samples[285],
                count / 320
            );
        }
    }

    #[test]
    #[cfg(any(target_os = "macos", feature = "wgpu"))]
    fn live_opacity_with_unchanged_delay_keeps_layout_and_atlas() {
        let mut presenter = live_danmaku_presenter();
        let original = presenter
            .danmaku_presentation
            .plan
            .as_ref()
            .unwrap()
            .clone();
        let generation = presenter.current_generation;
        for opacity in [0.8, 0.2, 0.5, 0.0, 1.0] {
            let mut config = presenter.danmaku.config().clone();
            config.opacity = opacity;
            presenter.set_danmaku_config(config);
            // The application sends both on every slider update.
            presenter.set_danmaku_global_offset(0);
            assert_eq!(presenter.current_generation, generation);
            assert!(presenter.danmaku_planner.last_requested.is_none());
            let plan = presenter.danmaku_presentation.plan.as_ref().unwrap();
            if opacity == 0.0 {
                assert!(plan.items.is_empty());
            } else {
                assert_eq!(plan.items.len(), original.items.len());
                assert_eq!(
                    plan.atlas.as_ref().unwrap().version,
                    original.atlas.as_ref().unwrap().version
                );
                for (glyph, before) in plan.items.iter().zip(&original.items) {
                    assert_eq!(glyph.rect, before.rect);
                    assert_eq!(glyph.color_rgba, [1.0, 1.0, 1.0, opacity]);
                }
            }
        }
        presenter.set_danmaku_global_offset(100_000);
        assert!(
            presenter.current_generation > generation,
            "a real delay change must still invalidate the timeline"
        );
    }

    #[cfg(any(target_os = "macos", feature = "wgpu"))]
    fn planned_font_size(presenter: &mut PresenterRuntime) -> f32 {
        let key = DanmakuPlanKey {
            media_time: presenter.current_media_time,
            viewport: presenter.current_danmaku_viewport.unwrap(),
            generation: presenter.current_generation,
        };
        presenter.danmaku_planner.request_plan(key);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = presenter.danmaku_planner.try_recv()
                && result.key == key
            {
                return result.prepared.font_size();
            }
            assert!(Instant::now() < deadline, "no result for {key:?}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    #[cfg(any(target_os = "macos", feature = "wgpu"))]
    fn live_font_size_previews_reuse_atlas_then_replace_while_paused() {
        let mut presenter = live_danmaku_presenter();
        let original = presenter
            .danmaku_presentation
            .plan
            .as_ref()
            .unwrap()
            .clone();
        let base_size = presenter.danmaku.config().font_size;
        let generation = presenter.current_generation;
        for font_size in [22.0, 38.0, 24.0, 36.0, 40.0] {
            let mut config = presenter.danmaku.config().clone();
            config.font_size = font_size;
            presenter.set_danmaku_config(config);
            presenter.set_danmaku_global_offset(0);
            let plan = presenter.danmaku_presentation.plan.as_ref().unwrap();
            assert_eq!(presenter.current_generation, generation);
            assert!(
                presenter.danmaku_planner.last_requested.is_none(),
                "pointer events must not each shape a new font size"
            );
            assert_eq!(plan.items.len(), original.items.len());
            assert_eq!(
                plan.atlas.as_ref().unwrap().version,
                original.atlas.as_ref().unwrap().version
            );
            assert_eq!(plan.items[0].tex_rect, original.items[0].tex_rect);
            assert!(
                (plan.items[0].rect[2] / original.items[0].rect[2] - font_size / base_size).abs()
                    < 1e-5
            );
        }
        // Opacity changes during the size preview must not submit that size early.
        let mut config = presenter.danmaku.config().clone();
        config.opacity = 0.5;
        presenter.set_danmaku_config(config);
        assert_eq!(planned_font_size(&mut presenter), base_size);
        let previous_x = presenter.danmaku_presentation.plan.as_ref().unwrap().items[0].rect[0];
        presenter.current_media_time += Duration::from_millis(100);
        presenter.refresh_current_danmaku_plan_from_prepared();
        assert!(
            presenter.danmaku_presentation.plan.as_ref().unwrap().items[0].rect[0] < previous_x
        );

        // No clock/video advance: the final replacement must finish while paused.
        presenter
            .danmaku_font_size_update
            .as_mut()
            .unwrap()
            .settle_at = Instant::now();
        presenter.request_current_danmaku_plan_for_current_time();
        let deadline = Instant::now() + Duration::from_secs(5);
        while presenter.danmaku_plan_replacement_pending && Instant::now() < deadline {
            presenter.refresh_stale_danmaku_plan();
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!presenter.danmaku_plan_replacement_pending);
        assert_eq!(
            presenter
                .current_danmaku_prepared
                .as_ref()
                .unwrap()
                .prepared
                .font_size(),
            40.0
        );
        let plan = presenter.danmaku_presentation.plan.as_ref().unwrap();
        assert!(!plan.is_empty());
        assert_eq!(plan.items[0].color_rgba[3], 0.5);
        assert_eq!(plan.media_time, presenter.current_media_time);
    }

    #[test]
    fn continuous_font_input_has_a_bounded_prepare_deadline() {
        let start = Instant::now();
        let mut pending = None;
        for millis in (0..500).step_by(16) {
            DanmakuFontSizeUpdate::retarget(&mut pending, start + Duration::from_millis(millis));
        }
        assert!(pending.unwrap().ready(start + Duration::from_millis(500)));
    }

    #[test]
    #[cfg(any(target_os = "macos", feature = "wgpu"))]
    fn font_size_drag_refreshes_time_window_and_seek_flushes_pending_size() {
        let mut presenter = live_danmaku_presenter();
        let mut config = presenter.danmaku.config().clone();
        config.font_size = 40.0;
        presenter.set_danmaku_config(config);
        // A drag near the old window boundary can still request the next
        // time window using its cached font size, without waiting for idle.
        presenter.current_media_time = Duration::from_secs(9);
        presenter.request_current_danmaku_plan_for_current_time();
        let deadline = Instant::now() + Duration::from_secs(5);
        while presenter
            .current_danmaku_prepared
            .as_ref()
            .unwrap()
            .window_end
            <= Duration::from_secs(10)
            && Instant::now() < deadline
        {
            presenter.apply_ready_danmaku_plans();
            thread::sleep(Duration::from_millis(5));
        }
        presenter.current_media_time = Duration::from_secs(11);
        presenter.refresh_current_danmaku_plan_from_prepared();
        assert!(
            !presenter
                .danmaku_presentation
                .plan
                .as_ref()
                .unwrap()
                .is_empty()
        );
        presenter.bump_danmaku_generation();
        assert!(presenter.danmaku_font_size_update.is_none());
        assert_eq!(planned_font_size(&mut presenter), 40.0);
    }

    #[test]
    #[cfg(any(target_os = "macos", feature = "wgpu"))]
    fn danmaku_resize_retains_motion_and_replaces_layout_while_paused() {
        let viewport = DanmakuViewport::with_scale(1280, 720, 2.0);
        let timeline = DanmakuTimeline::new(vec![crate::danmaku::DanmakuItem {
            id: 1,
            pts: Duration::ZERO,
            text: "持续移动的弹幕".into(),
            mode: DanmakuMode::Scroll,
            font_size: 25.0,
            color: crate::danmaku::DanmakuColor::WHITE,
            opacity: 1.0,
            is_self: false,
            special: None,
        }])
        .unwrap();
        let mut presenter = PresenterRuntime::new(PresenterConfig {
            danmaku: Some(timeline),
            ..PresenterConfig::default()
        })
        .unwrap();
        presenter.renderer = Box::new(CaptureCompositionProbe {
            captured: Arc::new(Mutex::new(None)),
        });
        presenter.current_media_time = Duration::from_secs(1);
        presenter.current_danmaku_viewport = Some(viewport);
        presenter.current_danmaku_prepared = Some(CurrentDanmakuPrepared {
            key: DanmakuPlanKey {
                media_time: presenter.current_media_time,
                viewport,
                generation: presenter.current_generation,
            },
            prepared: Arc::new({
                let mut engine = presenter.danmaku.detached();
                engine.set_timeline(presenter.danmaku_session.active_timeline_clone());
                engine.prepare(viewport, presenter.current_generation)
            }),
            window_start: Duration::ZERO,
            window_end: Duration::from_secs(10),
        });
        presenter.refresh_current_danmaku_plan_from_prepared();
        let original = presenter
            .danmaku_presentation
            .plan
            .as_ref()
            .unwrap()
            .clone();
        let stale = presenter.current_danmaku_prepared.as_ref().unwrap().clone();
        let mut previous_x = original.items[0].rect[0] / viewport.width as f32;
        for (step, (width, height, scale)) in [(1152, 648, 1.8), (1024, 576, 1.6), (960, 540, 1.5)]
            .into_iter()
            .enumerate()
        {
            presenter.resize_surface(width, height, scale).unwrap();
            let immediate = presenter.danmaku_presentation.plan.as_ref().unwrap();
            assert!(
                !immediate.is_empty(),
                "resize must never clear the visible plan"
            );
            presenter.current_media_time = Duration::from_millis(1100 + step as u64 * 100);
            presenter.refresh_current_danmaku_plan_from_prepared();
            let plan = presenter.danmaku_presentation.plan.as_ref().unwrap();
            assert_eq!(
                plan.viewport,
                DanmakuViewport::with_scale(width, height, scale as f32)
            );
            assert!(Arc::ptr_eq(
                plan.atlas.as_ref().unwrap(),
                original.atlas.as_ref().unwrap()
            ));
            let x = plan.items[0].rect[0] / width as f32;
            assert!(
                x < previous_x,
                "retained comments must keep moving during resize"
            );
            previous_x = x;
            assert!(
                presenter.danmaku_planner.last_requested.is_none(),
                "animation must not rasterize every intermediate size"
            );
        }
        let stale_result = AsyncDanmakuPlanResult {
            key: stale.key,
            prepared: Arc::unwrap_or_clone(stale.prepared),
            window_start: stale.window_start,
            window_end: stale.window_end,
            elapsed: Duration::ZERO,
        };
        assert!(!presenter.danmaku_plan_result_is_current(&stale_result));
        // No video frames or clock advancement: a paused resize must still
        // request, accept, and display a replacement at the final dimensions.
        presenter.danmaku_resize_settle_at = Some(Instant::now());
        presenter.request_current_danmaku_plan_for_current_time();
        assert_eq!(
            presenter.danmaku_planner.last_requested.unwrap().viewport,
            presenter.current_danmaku_viewport.unwrap()
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while presenter.danmaku_plan_replacement_pending && Instant::now() < deadline {
            presenter.refresh_stale_danmaku_plan();
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!presenter.danmaku_plan_replacement_pending);
        let plan = presenter.danmaku_presentation.plan.as_ref().unwrap();
        assert!(!plan.is_empty());
        assert_eq!(plan.media_time, presenter.current_media_time);
        assert_eq!(
            presenter
                .current_danmaku_prepared
                .as_ref()
                .unwrap()
                .key
                .viewport,
            plan.viewport
        );
        // A seek/generation change must not bring the retained old comments back.
        presenter.current_generation += 1;
        presenter.refresh_current_danmaku_plan_from_prepared();
        assert!(presenter.danmaku_presentation.plan.is_none());
    }

    #[test]
    fn danmaku_viewport_ignores_one_pixel_surface_jitter() {
        let current = DanmakuViewport::with_scale(2560, 1440, 2.0);
        let jittered = DanmakuViewport::with_scale(2559, 1441, 2.0);
        let resized = DanmakuViewport::with_scale(2500, 1400, 2.0);
        let other_density = DanmakuViewport::with_scale(1280, 720, 1.0);

        assert!(!danmaku_viewport_requires_relayout(current, jittered));
        assert!(danmaku_viewport_requires_relayout(current, resized));
        assert!(danmaku_viewport_requires_relayout(current, other_density));
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn danmaku_config_change_retains_current_plan_until_replacement_is_ready() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        let viewport = DanmakuViewport::new(1920, 1080);
        presenter.current_danmaku_viewport = Some(viewport);
        presenter.danmaku_presentation.plan = Some(DanmakuRenderPlan::empty(
            Duration::from_secs(5),
            presenter.current_generation,
            viewport,
        ));

        let mut config = DanmakuLayoutConfig::default();
        config.font_size += 1.0;
        presenter.set_danmaku_config(config);

        assert!(presenter.danmaku_plan_replacement_pending);
        assert!(presenter.current_danmaku_prepared.is_none());
        assert_eq!(
            presenter
                .danmaku_presentation
                .plan
                .as_ref()
                .map(|plan| plan.generation),
            Some(presenter.current_generation)
        );

        presenter.refresh_current_danmaku_plan_from_prepared();

        assert!(
            presenter.danmaku_presentation.plan.is_some(),
            "the last complete plan must stay visible while async layout is pending"
        );
    }

    #[test]
    fn config_plan_retention_retags_enabled_plan_and_clears_disabled_plan() {
        let viewport = DanmakuViewport::new(1920, 1080);
        let mut current = Some(DanmakuRenderPlan::empty(
            Duration::from_secs(5),
            7,
            viewport,
        ));
        let mut prepared = None;

        assert!(retain_danmaku_state_for_config_change(
            &mut current,
            &mut prepared,
            true,
            8
        ));
        assert_eq!(current.as_ref().map(|plan| plan.generation), Some(8));

        assert!(!retain_danmaku_state_for_config_change(
            &mut current,
            &mut prepared,
            false,
            9
        ));
        assert!(current.is_none());
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn retained_config_fallback_keeps_scrolling_while_relayout_is_pending() {
        let viewport = DanmakuViewport::new(640, 360);
        let timeline = DanmakuTimeline::new(vec![crate::danmaku::DanmakuItem {
            id: 1,
            pts: Duration::ZERO,
            text: "moving fallback".to_string(),
            mode: DanmakuMode::Scroll,
            font_size: 25.0,
            color: crate::danmaku::DanmakuColor::WHITE,
            opacity: 1.0,
            is_self: false,
            special: None,
        }])
        .unwrap();
        let mut fallback_engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
        let fallback_prepared = fallback_engine.prepare(viewport, 1);

        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        presenter.current_danmaku_viewport = Some(viewport);
        presenter.current_media_time = Duration::from_secs(1);
        presenter.current_danmaku_prepared = Some(CurrentDanmakuPrepared {
            key: DanmakuPlanKey {
                media_time: presenter.current_media_time,
                viewport,
                generation: presenter.current_generation,
            },
            prepared: Arc::new(fallback_prepared),
            window_start: Duration::ZERO,
            window_end: Duration::from_secs(10),
        });
        presenter.refresh_current_danmaku_plan_from_prepared();
        let first_x = presenter.danmaku_presentation.plan.as_ref().unwrap().items[0].rect[0];

        let mut config = DanmakuLayoutConfig::default();
        // Font-size-only updates now preview the retained layout without a
        // generation change. Exercise a full relayout for this fallback test.
        config.scroll_duration_seconds += 4.0;
        presenter.set_danmaku_config(config);
        assert!(presenter.danmaku_plan_replacement_pending);
        assert!(presenter.current_danmaku_prepared.is_some());

        presenter.current_media_time = Duration::from_millis(1200);
        presenter.refresh_current_danmaku_plan_from_prepared();
        let next = presenter.danmaku_presentation.plan.as_ref().unwrap();

        assert_eq!(next.media_time, Duration::from_millis(1200));
        assert!(
            next.items[0].rect[0] < first_x,
            "the retained right-to-left comment must keep moving"
        );
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn audio_clock_report_tracks_queue_and_underflow_changes() {
        let mut report = audio_delivery::ClockReport::default();
        let first = AudioClockSnapshot {
            media_time: Some(Duration::from_secs(1)),
            queued_duration: Some(Duration::from_millis(500)),
            queued_frames: 24_000,
            read_frames: 0,
            written_frames: 24_000,
            underflow_frames: 0,
        };
        assert!(report.changed(first));
        assert!(!report.changed(first));
        assert!(report.changed(AudioClockSnapshot {
            media_time: Some(Duration::from_secs(1)),
            queued_duration: Some(Duration::from_millis(300)),
            queued_frames: 14_400,
            read_frames: 0,
            written_frames: 19_200,
            underflow_frames: 0,
        }));
        assert!(report.changed(AudioClockSnapshot {
            media_time: Some(Duration::from_millis(100)),
            queued_duration: Some(Duration::ZERO),
            queued_frames: 0,
            read_frames: 0,
            written_frames: 24_000,
            underflow_frames: 512,
        }));

        assert!(report.changed(AudioClockSnapshot {
            media_time: Some(Duration::from_secs(1)),
            queued_duration: Some(Duration::from_millis(300)),
            queued_frames: 14_400,
            read_frames: 14_400,
            written_frames: 28_800,
            underflow_frames: 0,
        }));
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn audio_start_is_blocked_while_player_is_not_playing() {
        use crate::audio::{AudioOutputState, BufferedAudioOutput};
        use crate::ffmpeg::{PcmAudioFrame, PcmFormat};

        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        let format = PcmFormat::f32_interleaved(48_000, 2);
        let mut output = BufferedAudioOutput::new(AudioRingBufferConfig::default());
        output.configure(format).unwrap();
        output
            .push(PcmAudioFrame {
                format,
                pts: Some(Duration::ZERO),
                frames: 12_000,
                samples: vec![0.0; 24_000],
            })
            .unwrap();
        presenter.audio.install(Box::new(output));

        presenter.pump_audio();

        assert!(!presenter.audio.snapshot().started);
        assert_eq!(presenter.audio.snapshot().state, AudioOutputState::Stopped);
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn presenter_volume_is_clamped() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();

        assert_eq!(presenter.volume(), 1.0);
        presenter.set_volume(0.4);
        assert!((presenter.volume() - 0.4).abs() < 0.000_001);
        presenter.set_volume(-1.0);
        assert_eq!(presenter.volume(), 0.0);
        presenter.set_volume(f64::NAN);
        assert_eq!(presenter.volume(), 1.0);
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn mute_keeps_the_volume_and_applies_changes_on_unmute() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();

        presenter.set_volume(0.6);
        presenter.set_muted(true);
        assert!(presenter.muted());
        assert_eq!(presenter.audio.volume(), 0.0);
        assert!((presenter.volume() - 0.6).abs() < 0.000_001);

        presenter.set_volume(0.3);
        assert_eq!(presenter.audio.volume(), 0.0);
        assert!((presenter.volume() - 0.3).abs() < 0.000_001);

        presenter.set_muted(false);
        assert!(!presenter.muted());
        assert!((presenter.audio.volume() - 0.3).abs() < 0.000_001);
    }

    #[test]
    fn surface_dimensions_are_converted_to_full_output_danmaku_viewport() {
        let viewport = surface_metrics_to_viewport(SurfaceMetrics::new(1600, 900, 2.0));

        assert_eq!(viewport, DanmakuViewport::with_scale(1600, 900, 2.0));
    }

    #[test]
    fn physical_surface_extent_keeps_pixels_and_applies_content_scale() {
        let viewport = surface_metrics_to_viewport(SurfaceMetrics::new(1081, 607, 2.625));

        assert_eq!(viewport, DanmakuViewport::with_scale(1081, 607, 2.625));
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn resized_capture_rebuilds_subtitle_overlay_for_capture_viewport() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        presenter.subtitles.push(subtitle_frame(
            Duration::from_secs(1),
            Some(Duration::from_secs(3)),
        ));
        presenter.danmaku = danmaku_engine("capture viewport");
        presenter.current_media_time = Duration::from_millis(1500);
        presenter.current_generation = 9;

        let overlay = presenter.capture_overlay(320, 180);

        assert_eq!(overlay.viewport, OverlayViewport::new(320, 180));
        assert_eq!(overlay.subtitle_planes.len(), 1);
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn screenshot_capture_context_omits_danmaku() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        let captured = Arc::new(Mutex::new(None));
        presenter.renderer = Box::new(CaptureCompositionProbe {
            captured: Arc::clone(&captured),
        });
        presenter.danmaku = danmaku_engine("screen-only danmaku");
        presenter.current_media_time = Duration::from_millis(1500);
        presenter.current_generation = 9;

        let screenshot = presenter.capture_frame_rgba(320, 180).unwrap();

        assert_eq!(screenshot.as_ref().map(Vec::len), Some(320 * 180 * 4));
        assert_eq!(
            *captured.lock().expect("capture probe mutex poisoned"),
            Some(CapturedComposition {
                has_overlay: true,
                has_danmaku: false,
                danmaku_viewport: None,
                danmaku_time: None,
                danmaku_generation: None,
                danmaku_items: 0,
                width: 320,
                height: 180,
            })
        );
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn headless_capture_includes_danmaku_at_capture_size_without_changing_surface_plan() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        let captured = Arc::new(Mutex::new(None));
        presenter.renderer = Box::new(CaptureCompositionProbe {
            captured: Arc::clone(&captured),
        });
        let mut item = danmaku_item(1, 0.0, "headless capture");
        item.mode = DanmakuMode::Top;
        presenter.set_danmaku_timeline(DanmakuTimeline::new(vec![item]).unwrap());
        let surface_viewport = DanmakuViewport::with_scale(1280, 720, 2.0);
        presenter.current_danmaku_viewport = Some(surface_viewport);
        presenter.danmaku_presentation.plan = Some(DanmakuRenderPlan::empty(
            Duration::from_secs(5),
            presenter.current_generation,
            surface_viewport,
        ));
        assert!(presenter.current_surface_metrics.is_none());

        // The explicit capture request is independent of the display toggle.
        presenter.set_danmaku_composited(false);
        for (width, height) in [(320, 180), (640, 480), (320, 180)] {
            let rgba = presenter
                .capture_frame_rgba_with_danmaku(width, height)
                .unwrap()
                .unwrap();
            assert_eq!(rgba.len(), width as usize * height as usize * 4);
            let composition = captured.lock().unwrap().unwrap();
            assert!(composition.has_overlay);
            assert!(composition.danmaku_items > 0);
            assert_eq!(
                composition.danmaku_viewport,
                Some(DanmakuViewport::new(width, height))
            );
            assert_eq!(
                composition.danmaku_time,
                Some(presenter.player.current_media_time())
            );
            assert_eq!(
                composition.danmaku_generation,
                Some(presenter.current_generation)
            );
            assert_eq!(presenter.current_danmaku_viewport, Some(surface_viewport));
            let surface_plan = presenter.danmaku_presentation.plan.as_ref().unwrap();
            assert_eq!(surface_plan.viewport, surface_viewport);
            assert_eq!(surface_plan.media_time, Duration::from_secs(5));
        }

        presenter.set_danmaku_enabled(false);
        presenter.capture_frame_rgba_with_danmaku(320, 180).unwrap();
        assert!(!captured.lock().unwrap().unwrap().has_danmaku);
        assert!(presenter.capture_frame_rgba_with_danmaku(0, 180).is_err());
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn capture_danmaku_windows_follow_time_seek_and_track_offsets() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        presenter.set_danmaku_timeline(
            DanmakuTimeline::new(vec![
                danmaku_item(1, 1.0, "early"),
                danmaku_item(2, 100.0, "late"),
            ])
            .unwrap(),
        );
        let viewport = DanmakuViewport::new(640, 360);
        presenter.current_media_time = Duration::from_secs(2);
        let early = presenter.capture_danmaku_plan(viewport).unwrap();
        assert!(!early.is_empty());
        let prepared_window = |presenter: &PresenterRuntime| {
            let capture = presenter.capture_danmaku.as_ref().unwrap();
            (capture.viewport, capture.window_start, capture.window_end)
        };
        let prepared_at = prepared_window(&presenter);
        presenter.current_media_time = Duration::from_millis(2500);
        let moving = presenter.capture_danmaku_plan(viewport).unwrap();
        assert_eq!(prepared_window(&presenter), prepared_at);

        // A 1 px resize keeps the prepared layout and its lanes, retargeted.
        let nudged = DanmakuViewport::new(641, 360);
        let retargeted = presenter.capture_danmaku_plan(nudged).unwrap();
        assert_eq!(prepared_window(&presenter), prepared_at);
        assert_eq!(retargeted.viewport, nudged);
        assert_eq!(retargeted.items[0].item_id, moving.items[0].item_id);
        assert_eq!(moving.items[0].item_id, early.items[0].item_id);
        assert!(moving.items[0].rect[0] < early.items[0].rect[0]);

        presenter.current_media_time = Duration::from_secs(101);
        let late = presenter.capture_danmaku_plan(viewport).unwrap();
        assert!(!late.is_empty());
        assert_ne!(late.items[0].item_id, early.items[0].item_id);
        presenter.current_media_time = Duration::from_secs(2);
        presenter.bump_danmaku_generation();
        let sought = presenter.capture_danmaku_plan(viewport).unwrap();
        assert_eq!(sought.items[0].item_id, early.items[0].item_id);
        assert_eq!(sought.generation, presenter.current_generation);

        presenter.set_danmaku_global_offset(5_000_000);
        assert!(presenter.capture_danmaku_plan(viewport).unwrap().is_empty());
        presenter.clear_danmaku();
        assert!(presenter.capture_danmaku_plan(viewport).unwrap().is_empty());
    }

    #[test]
    #[cfg(all(
        feature = "wgpu",
        any(
            target_os = "macos",
            target_os = "ios",
            target_os = "tvos",
            all(target_os = "linux", not(target_env = "ohos"))
        )
    ))]
    fn exported_native_texture_is_composited_immutable_and_outlives_presenter() {
        use crate::renderer::external_texture_test::read_pixels;
        use crate::renderer::pipeline::{VideoRenderPipeline, VideoUniforms};
        use crate::renderer::wgpu::WgpuRenderer;
        let mut renderer = WgpuRenderer::new().unwrap();
        let uniforms =
            VideoUniforms::from_pipeline(&VideoRenderPipeline::sdr_default(), false, false);
        renderer
            .upload_nv12(64, 36, &[16; 64 * 36], &[128; 64 * 18], uniforms)
            .unwrap();
        let mut config = PresenterConfig::default();
        config.player.renderer = RendererBackendPreference::WgpuFallback;
        let mut presenter = PresenterRuntime::new(config).unwrap();
        presenter.renderer = Box::new(renderer);
        let mut item = danmaku_item(1, 0.0, "EXTERNAL");
        item.mode = DanmakuMode::Top;
        presenter.set_danmaku_timeline(DanmakuTimeline::new(vec![item]).unwrap());
        presenter
            .subtitles
            .push(subtitle_frame(Duration::ZERO, Some(Duration::from_secs(3))));
        let expected = presenter
            .capture_frame_rgba_with_danmaku(320, 180)
            .unwrap()
            .unwrap();
        // Export plans danmaku in the background, like on-screen playback.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut exports = 0;
        let first = loop {
            let frame = presenter
                .export_frame_texture(320, 180, 1.0)
                .unwrap()
                .unwrap();
            exports += 1;
            if presenter
                .danmaku_presentation
                .plan
                .as_ref()
                .is_some_and(|plan| !plan.is_empty())
            {
                break frame;
            }
            assert!(Instant::now() < deadline, "export danmaku was not planned");
            thread::sleep(Duration::from_millis(5));
        };
        assert_eq!((first.info().width, first.info().height), (320, 180));
        assert_eq!(
            presenter.current_danmaku_viewport,
            Some(DanmakuViewport::new(320, 180)),
            "without a surface, danmaku is planned at the export size"
        );
        presenter.clear_danmaku();
        let expected_second = presenter.capture_frame_rgba(320, 180).unwrap().unwrap();
        let second = presenter
            .export_frame_texture(320, 180, 1.0)
            .unwrap()
            .unwrap();
        exports += 1;
        assert_eq!(presenter.stats().rendered_video_frames, exports);
        assert_ne!(first.info().native_handle, second.info().native_handle);
        let ticks = |presenter: &PresenterRuntime| {
            presenter.presentation.to_json(Instant::now())["ticks"].as_u64()
        };
        assert_eq!(ticks(&presenter), Some(exports));
        // Invalid sizes fail before any per-frame work.
        assert!(presenter.export_frame_texture(0, 180, 1.0).is_err());
        assert!(presenter.export_frame_texture(u32::MAX, 180, 1.0).is_err());
        assert_eq!(ticks(&presenter), Some(exports));
        assert_eq!(
            presenter.current_danmaku_viewport,
            Some(DanmakuViewport::new(320, 180))
        );
        drop(presenter);
        assert_eq!(
            read_pixels(&first),
            expected,
            "native consumer sees video, subtitle and danmaku after producer destruction"
        );
        assert_eq!(
            read_pixels(&second),
            expected_second,
            "later exports neither overwrite nor hide retained frames"
        );
        #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
        {
            fn fd_identity(fd: i32) -> Option<(libc::dev_t, libc::ino_t)> {
                let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
                if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
                    return None;
                }
                let stat = unsafe { stat.assume_init() };
                Some((stat.st_dev, stat.st_ino))
            }
            let handles = [first.info().native_handle, second.info().native_handle]
                .map(|fd| (fd as i32, fd_identity(fd as i32).unwrap()));
            drop(first);
            drop(second);
            for (fd, identity) in handles {
                // Other tests may reuse a closed FD number concurrently.
                assert_ne!(
                    fd_identity(fd),
                    Some(identity),
                    "the released frame must no longer own its exported FD"
                );
            }
        }
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn wgpu_headless_capture_composites_danmaku_pixels_and_preserves_screenshot_behavior() {
        use crate::renderer::pipeline::{VideoRenderPipeline, VideoUniforms};
        use crate::renderer::wgpu::WgpuRenderer;

        let mut renderer = WgpuRenderer::new().unwrap();
        let uniforms =
            VideoUniforms::from_pipeline(&VideoRenderPipeline::sdr_default(), false, false);
        renderer
            .upload_nv12(64, 36, &[16; 64 * 36], &[128; 64 * 18], uniforms)
            .unwrap();
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        presenter.renderer = Box::new(renderer);
        let mut item = danmaku_item(1, 0.0, "CAPTURE");
        item.mode = DanmakuMode::Top;
        presenter.set_danmaku_timeline(DanmakuTimeline::new(vec![item]).unwrap());
        presenter
            .subtitles
            .push(subtitle_frame(Duration::ZERO, Some(Duration::from_secs(3))));

        let screenshot = presenter.capture_frame_rgba(320, 180).unwrap().unwrap();
        let composed = presenter
            .capture_frame_rgba_with_danmaku(320, 180)
            .unwrap()
            .unwrap();
        assert_eq!(composed.len(), 320 * 180 * 4);
        let bright_pixels =
            |rgba: &[u8]| rgba.chunks_exact(4).filter(|pixel| pixel[0] > 150).count();
        assert!(bright_pixels(&screenshot) > 0, "subtitle is captured");
        assert!(
            bright_pixels(&composed) > bright_pixels(&screenshot) + 100,
            "danmaku adds visible pixels"
        );
        assert_eq!(
            presenter.capture_frame_rgba(320, 180).unwrap().unwrap(),
            screenshot
        );

        presenter.set_danmaku_enabled(false);
        assert_eq!(
            presenter
                .capture_frame_rgba_with_danmaku(320, 180)
                .unwrap()
                .unwrap(),
            screenshot
        );
        presenter.set_danmaku_enabled(true);
        assert_eq!(
            presenter
                .capture_frame_rgba_with_danmaku(320, 180)
                .unwrap()
                .unwrap(),
            composed
        );
        let mut config = presenter.danmaku_config().unwrap().clone();
        config.opacity = 0.0;
        presenter.set_danmaku_config(config);
        assert_eq!(
            presenter
                .capture_frame_rgba_with_danmaku(320, 180)
                .unwrap()
                .unwrap(),
            screenshot
        );
        presenter.clear_danmaku();
        assert_eq!(
            presenter
                .capture_frame_rgba_with_danmaku(320, 180)
                .unwrap()
                .unwrap(),
            screenshot
        );
    }

    #[test]
    fn stale_danmaku_plan_refreshes_without_new_video_frame() {
        let mut engine = danmaku_engine("first track");
        let mut current_plan = Some(engine.render_plan(
            Duration::from_millis(1500),
            DanmakuViewport::new(640, 360),
            1,
        ));
        let first_item_id = current_plan.as_ref().unwrap().items[0].item_id;

        engine.set_timeline(
            DanmakuTimeline::new(vec![danmaku_item(2, 1.0, "switched track")]).unwrap(),
        );
        refresh_danmaku_plan(
            &mut current_plan,
            Some(DanmakuViewport::new(640, 360)),
            &mut engine,
            Duration::from_millis(1500),
            2,
        );

        let refreshed = current_plan.unwrap();
        assert_eq!(first_item_id, 1);
        assert_eq!(refreshed.generation, 2);
        assert_eq!(refreshed.media_time, Duration::from_millis(1500));
        assert_eq!(refreshed.items[0].item_id, 2);
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn presenter_danmaku_session_merges_tracks_and_applies_track_controls() {
        fn ready_frame(presenter: &mut PresenterRuntime) -> DanmakuFrameLayout {
            presenter.current_media_time = Duration::from_millis(1500);
            presenter.current_danmaku_viewport = Some(DanmakuViewport::new(640, 360));
            presenter.request_current_danmaku_plan_for_current_time();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                presenter.apply_ready_danmaku_plans();
                if let Some(layout) = presenter.danmaku_frame_layout(presenter.current_media_time) {
                    return layout;
                }
                assert!(Instant::now() < deadline, "no merged frame");
                thread::sleep(Duration::from_millis(5));
            }
        }
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        let first = DanmakuTimeline::new(vec![danmaku_item(1, 1.0, "first")]).unwrap();
        let second = DanmakuTimeline::new(vec![danmaku_item(2, 2.0, "second")]).unwrap();

        let first_id = presenter.add_danmaku_track(first, "first", DanmakuTrackSource::Json, 0);
        let second_id =
            presenter.add_danmaku_track(second, "second", DanmakuTrackSource::Json, -1_000_000);

        assert_eq!(presenter.danmaku_tracks().len(), 2);
        let layout = ready_frame(&mut presenter);
        assert!(
            layout
                .items
                .iter()
                .any(|item| item.text.as_ref() == "first")
        );
        assert!(
            layout
                .items
                .iter()
                .any(|item| item.text.as_ref() == "second")
        );
        assert_eq!(
            layout
                .items
                .iter()
                .map(|item| item.item_id)
                .collect::<HashSet<_>>()
                .len(),
            2
        );

        let generation = presenter.current_generation;
        assert!(presenter.set_danmaku_track_enabled(first_id, true));
        assert!(presenter.set_danmaku_track_offset(second_id, -1_000_000));
        assert_eq!(presenter.current_generation, generation);
        assert!(presenter.set_danmaku_track_enabled(first_id, false));
        let layout = ready_frame(&mut presenter);
        assert_eq!(layout.items.len(), 1);
        assert_eq!(layout.items[0].text.as_ref(), "second");

        assert!(presenter.remove_danmaku_track(second_id));
        assert_eq!(presenter.danmaku_tracks().len(), 1);
        assert!(presenter.remove_danmaku_track(first_id));
        assert!(presenter.danmaku_tracks().is_empty());
    }

    #[cfg(feature = "wgpu")]
    #[test]
    fn diagnostics_snapshot_reports_every_section_with_nulls_for_unknowns() {
        let mut presenter = PresenterRuntime::new(PresenterConfig::default()).unwrap();
        let snapshot = presenter.diagnostics_snapshot();
        assert_eq!(snapshot["schema"], crate::diagnostics::DIAGNOSTICS_SCHEMA);
        assert!(snapshot["capturedAtUnixMs"].as_u64().unwrap() > 0);
        for section in [
            "playback",
            "media",
            "decoder",
            "video",
            "presenter",
            "output",
            "hdr",
            "resources",
            "upscaler",
            "audio",
            "buffers",
            "timing",
        ] {
            assert!(
                snapshot.get(section).is_some(),
                "missing {section}: {snapshot}"
            );
        }
        // Nothing is open: unknown values are null rather than zero.
        assert_eq!(snapshot["playback"]["state"], "idle");
        assert!(snapshot["playback"]["durationSeconds"].is_null());
        assert_eq!(snapshot["playback"]["buffering"]["active"], false);
        assert!(snapshot["media"]["video"].is_null());
        assert!(snapshot["media"]["container"].is_null());
        assert!(snapshot["decoder"].is_null());
        assert!(snapshot["buffers"]["playback"].is_null());
        assert!(snapshot["timing"]["scheduler"]["dropToleranceMs"].is_null());
        assert!(snapshot["timing"]["clock"]["lastDriftMs"].is_null());
        assert_eq!(snapshot["timing"]["scheduler"]["presentedFrames"], 0);
        assert_eq!(snapshot["timing"]["presentation"]["newFramesPresented"], 0);
        assert!(snapshot["timing"]["presentation"]["lastPresentAgoMs"].is_null());
        assert_eq!(snapshot["output"]["requestedMode"], "sdr");
        assert!(snapshot["output"]["fallbackReason"].is_string());
        assert_eq!(snapshot["upscaler"]["requestedMode"], "off");
        assert_eq!(snapshot["audio"]["recovery"]["state"], "stable");
        assert!(snapshot["buffers"]["presenterVideoFrames"]["queued"].is_u64());

        // The latest decoder transition becomes queryable instead of being
        // available only to event listeners that were attached in time.
        presenter.latest_video_decoder = Some(VideoDecoderEvent {
            stage: "open_avcodec_to_software".to_string(),
            requested_backend: DecoderBackend::VideoToolbox,
            previous_backend: Some(DecoderBackend::VideoToolbox),
            active_backend: DecoderBackend::Software,
            fallback_count: 1,
            codec: Some("hevc".to_string()),
            pixel_format: Some("yuv420p10le".to_string()),
            line_sizes: None,
            reason: Some("unsupported profile".to_string()),
        });
        let snapshot = presenter.diagnostics_snapshot();
        assert_eq!(snapshot["decoder"]["activeBackend"], "software");
        assert_eq!(snapshot["decoder"]["requestedBackend"], "videotoolbox");
        assert_eq!(snapshot["decoder"]["hardware"], false);
        assert_eq!(snapshot["decoder"]["fellBack"], true);
        assert_eq!(snapshot["decoder"]["reason"], "unsupported profile");
    }
}

#[cfg(all(test, feature = "wgpu"))]
mod audio_tests;
