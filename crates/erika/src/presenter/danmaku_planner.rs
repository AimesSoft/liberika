//! Layout work is coalesced independently from presentation. Keep only one
//! pending request and one completed window so a paused renderer cannot pin
//! an unbounded series of atlas snapshots.

use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

use crate::danmaku::{
    DanmakuLayoutConfig, DanmakuLayoutSource, DanmakuTimeline, DanmakuViewport, DfmLayoutEngine,
    DfmLayoutSettings, DfmPreparedLayout,
};
use crate::trace;

const DANMAKU_PLAN_LOOKAHEAD: Duration = Duration::from_secs(8);
const DANMAKU_PLAN_LOOKBACK_PADDING: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct DanmakuPlanKey {
    pub(super) media_time: Duration,
    pub(super) viewport: DanmakuViewport,
    pub(super) generation: u64,
}

#[derive(Debug)]
pub(super) struct AsyncDanmakuPlanResult {
    pub(super) key: DanmakuPlanKey,
    pub(super) prepared: DfmPreparedLayout,
    pub(super) window_start: Duration,
    pub(super) window_end: Duration,
    pub(super) elapsed: Duration,
}

#[derive(Default)]
struct Pending {
    timeline: Option<DanmakuLayoutSource>,
    settings: Option<DfmLayoutSettings>,
    request: Option<DanmakuPlanKey>,
}

impl Pending {
    fn is_empty(&self) -> bool {
        self.request.is_none() && self.timeline.is_none() && self.settings.is_none()
    }
}

#[derive(Default)]
struct State {
    pending: Pending,
    ready: Option<AsyncDanmakuPlanResult>,
    shutdown: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn next(&self) -> Option<Pending> {
        let mut state = self
            .wake
            .wait_while(self.lock(), |state| {
                !state.shutdown && state.pending.is_empty()
            })
            .unwrap_or_else(|e| e.into_inner());
        // Take updates together with the request, even if they arrived before
        // the worker's first instruction. No shaping or font I/O under lock.
        (!state.shutdown).then(|| std::mem::take(&mut state.pending))
    }
}

pub(super) struct AsyncDanmakuPlanner {
    shared: Arc<Shared>,
    pub(super) last_requested: Option<DanmakuPlanKey>,
    worker: Option<thread::JoinHandle<()>>,
    has_source: bool,
}

impl AsyncDanmakuPlanner {
    pub(super) fn new(engine: &DfmLayoutEngine, timeline: DanmakuLayoutSource) -> Self {
        let has_source = !timeline.is_empty();
        // Snapshot the committed settings. The presenter may already be
        // previewing a different font size by the time the first request arrives.
        let pending = Pending {
            timeline: Some(timeline),
            settings: Some(engine.settings()),
            request: None,
        };
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    pending,
                    ..State::default()
                }),
                wake: Condvar::new(),
            }),
            last_requested: None,
            worker: None,
            has_source,
        }
    }

    pub(super) fn set_timeline(&mut self, timeline: DanmakuLayoutSource) {
        self.last_requested = None;
        self.has_source = !timeline.is_empty();
        let previous = {
            let mut state = self.shared.lock();
            state.pending.request = None;
            (state.pending.timeline.replace(timeline), state.ready.take())
        };
        if self.worker.is_some() {
            self.shared.wake.notify_one();
        }
        drop(previous);
    }

    pub(super) fn clear_timeline(&mut self) {
        self.set_timeline(DanmakuLayoutSource::default());
    }

    pub(super) fn set_config(&mut self, engine: &DfmLayoutEngine) {
        self.last_requested = None;
        let settings = engine.settings();
        let previous = {
            let mut state = self.shared.lock();
            state.pending.request = None;
            state.pending.settings.replace(settings)
        };
        if self.worker.is_some() {
            self.shared.wake.notify_one();
        }
        drop(previous);
    }

    pub(super) fn invalidate_requests(&mut self) {
        self.last_requested = None;
        if self.worker.is_some() {
            self.shared.lock().pending.request = None;
        }
    }

    pub(super) fn request_plan(&mut self, key: DanmakuPlanKey) {
        if !self.has_source || self.last_requested == Some(key) {
            return;
        }
        self.last_requested = Some(key);
        self.shared.lock().pending.request = Some(key);
        if self.worker.is_some() {
            self.shared.wake.notify_one();
            return;
        }
        let shared = Arc::clone(&self.shared);
        match thread::Builder::new()
            .name("erika-danmaku".to_string())
            .spawn(move || run(&shared))
        {
            Ok(worker) => self.worker = Some(worker),
            // Keep video playback available. A new window or edit can retry.
            Err(error) => trace::diagnostic(format!("spawn danmaku planner: {error}")),
        }
    }

    pub(super) fn try_recv(&self) -> Option<AsyncDanmakuPlanResult> {
        self.worker.as_ref()?;
        self.shared.lock().ready.take()
    }
}

impl Drop for AsyncDanmakuPlanner {
    fn drop(&mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        self.shared.lock().shutdown = true;
        self.shared.wake.notify_one();
        // A native host can unload the library as soon as it drops the last
        // presenter. Release the state lock before waiting for any in-flight work.
        let _ = worker.join();
    }
}

fn run(shared: &Shared) {
    let Some(settings) = shared.lock().pending.settings.take() else {
        trace::diagnostic("danmaku planner started without settings");
        return;
    };
    let mut engine = DfmLayoutEngine::from_settings(settings);
    let mut timeline = DanmakuLayoutSource::default();
    while let Some(pending) = shared.next() {
        if let Some(next) = pending.timeline
            && next != timeline
        {
            // A window may retain the old timeline's entire backing store.
            engine.clear_timeline();
            timeline = next;
        }
        if let Some(settings) = pending.settings {
            engine.sync_settings(settings);
        }
        let Some(key) = pending.request else {
            continue;
        };
        let started = Instant::now();
        let (window, window_start, window_end) =
            danmaku_plan_window(&timeline, key.media_time, engine.config(), key.viewport);
        engine.sync_timeline(&window);
        let prepared = engine.prepare(key.viewport, key.generation);
        let result = AsyncDanmakuPlanResult {
            key,
            prepared,
            window_start,
            window_end,
            elapsed: started.elapsed(),
        };
        // Keep useful in-flight work during a size drag. The presenter checks
        // generation, viewport and time and applies its current paint on receipt.
        let previous = shared.lock().ready.replace(result);
        drop(previous);
    }
}

pub(super) fn danmaku_plan_window(
    timeline: &DanmakuLayoutSource,
    media_time: Duration,
    config: &DanmakuLayoutConfig,
    viewport: DanmakuViewport,
) -> (DanmakuTimeline, Duration, Duration) {
    // Advertise only times for which the window includes the full history.
    let start = media_time.saturating_sub(DANMAKU_PLAN_LOOKBACK_PADDING);
    let end = media_time.saturating_add(DANMAKU_PLAN_LOOKAHEAD);
    (
        timeline.layout_window(start, end, config, viewport),
        start,
        end,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::danmaku::{DanmakuFontSelection, DanmakuSession};
    use crate::presenter::tests::{danmaku_engine, danmaku_item};
    use crate::subtitle::SubtitleFontAttachment;

    fn receive(planner: &AsyncDanmakuPlanner) -> AsyncDanmakuPlanResult {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = planner.try_recv() {
                return result;
            }
            assert!(Instant::now() < deadline, "async planner timed out");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn sample_timeline() -> DanmakuLayoutSource {
        let timeline = DanmakuTimeline::new(vec![danmaku_item(1, 1.0, "first")]).unwrap();
        DanmakuSession::from_timeline(timeline).layout_source()
    }

    fn sample_key() -> DanmakuPlanKey {
        DanmakuPlanKey {
            media_time: Duration::from_secs(1),
            viewport: DanmakuViewport::new(640, 360),
            generation: 1,
        }
    }

    #[test]
    fn only_the_first_nonempty_request_starts_a_worker() {
        let mut engine = danmaku_engine("empty");
        let mut planner = AsyncDanmakuPlanner::new(&engine, DanmakuLayoutSource::default());
        let mut key = sample_key();
        for generation in 1..=32 {
            key.generation = generation;
            planner.request_plan(key);
            assert!(planner.try_recv().is_none());
        }
        assert!(planner.last_requested.is_none());
        planner.set_timeline(sample_timeline());
        planner.clear_timeline();
        planner.request_plan(key);
        assert!(planner.worker.is_none());
        let mut config = engine.config().clone();
        config.font_size = 46.0;
        engine.set_config(config);
        planner.set_config(&engine);
        planner.set_timeline(sample_timeline());
        assert!(planner.worker.is_none());

        key.viewport = DanmakuViewport::new(1280, 720);
        planner.request_plan(key);
        let result = receive(&planner);
        assert_eq!(result.key, key);
        assert_eq!(result.prepared.font_size(), 46.0);
        assert_eq!(result.prepared.items().len(), 1);

        planner.clear_timeline();
        planner.request_plan(key);
        assert!(planner.last_requested.is_none());
        planner.set_timeline(sample_timeline());
        planner.request_plan(key);
        assert_eq!(receive(&planner).key, key);
    }

    #[test]
    fn danmaku_worker_exits_before_presenter_can_unload() {
        let engine = danmaku_engine("shutdown");
        for _ in 0..32 {
            let mut planner = AsyncDanmakuPlanner::new(&engine, sample_timeline());
            planner.request_plan(sample_key());
            assert!(planner.worker.is_some());
            let shared = Arc::clone(&planner.shared);
            drop(planner);
            // No worker, including one not yet scheduled, may retain state
            // and execute Rust code after the containing DLL is unloaded.
            assert_eq!(Arc::strong_count(&shared), 1);
        }
    }

    #[test]
    fn async_danmaku_planner_applies_font_selection_generation() {
        let mut engine = danmaku_engine("async font");
        let previous =
            engine.render_plan(Duration::from_secs(1), DanmakuViewport::new(640, 360), 1);
        let timeline = DanmakuTimeline::new(vec![danmaku_item(1, 1.0, "async font")]).unwrap();
        let mut planner = AsyncDanmakuPlanner::new(
            &engine,
            DanmakuSession::from_timeline(timeline).layout_source(),
        );
        let selection = DanmakuFontSelection::new(
            9,
            Arc::from(vec![SubtitleFontAttachment::new(
                "memory",
                None,
                Vec::new(),
                Arc::<[u8]>::from(crate::NIPAPLAY_FALLBACK_FONT),
            )]),
        );
        assert!(engine.set_font_selection(selection));
        planner.set_config(&engine);
        let key = DanmakuPlanKey {
            media_time: Duration::from_secs(1),
            viewport: DanmakuViewport::new(640, 360),
            generation: 9,
        };
        planner.request_plan(key);

        let result = receive(&planner);
        assert_eq!(result.key, key);
        assert!(!result.prepared.items().is_empty());
        let frame = result.prepared.frame_layout(key.media_time, key.generation);
        let updated = result.prepared.render_plan_scaled(&frame, 1.0);
        assert!(
            !Arc::ptr_eq(
                previous.atlas.as_ref().unwrap(),
                updated.atlas.as_ref().unwrap()
            ),
            "worker returned glyphs from the previous font selection"
        );
        let expected = engine.render_plan(key.media_time, key.viewport, key.generation);
        assert!(
            Arc::ptr_eq(
                expected.atlas.as_ref().unwrap(),
                updated.atlas.as_ref().unwrap()
            ),
            "worker loaded a second copy of the selected font"
        );
    }

    #[test]
    fn immediate_updates_replace_pending_work_and_unread_windows() {
        let mut engine = danmaku_engine("initial");
        let mut planner = AsyncDanmakuPlanner::new(&engine, DanmakuLayoutSource::default());
        let mut config = engine.config().clone();
        config.font_size = 62.0;
        engine.set_config(config);
        planner.set_config(&engine);
        planner.set_timeline(
            DanmakuSession::from_timeline(
                DanmakuTimeline::new(vec![danmaku_item(3, 1.0, "latest")]).unwrap(),
            )
            .layout_source(),
        );
        let mut key = DanmakuPlanKey {
            media_time: Duration::from_secs(1),
            viewport: DanmakuViewport::new(960, 540),
            generation: 1,
        };
        for generation in 1..=3 {
            key.generation = generation;
            planner.request_plan(key);
            let deadline = Instant::now() + Duration::from_secs(5);
            while planner
                .shared
                .lock()
                .ready
                .as_ref()
                .is_none_or(|result| result.key != key)
            {
                assert!(Instant::now() < deadline, "no result for {key:?}");
                thread::sleep(Duration::from_millis(5));
            }
        }
        let result = receive(&planner);
        assert_eq!(result.key, key);
        assert_eq!(result.prepared.font_size(), 62.0);
        assert_eq!(result.prepared.items().len(), 1);
        assert!(planner.try_recv().is_none());
    }
}
