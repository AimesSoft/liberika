//! Prepared layout lifetime and lane preferences across overlapping windows.

use super::{
    DEFAULT_GENERATION, DEFAULT_STATIC_DURATION, DanmakuColor, DanmakuConfigChange,
    DanmakuFontSelection, DanmakuFrameLayout, DanmakuLayoutConfig, DanmakuMode,
    DanmakuPreparedStats, DanmakuRenderPlan, DanmakuTextRasterizer, DanmakuTimeline,
    DanmakuViewport, DfmPreparedLayout, PreparedDanmakuItem, color_to_argb, dfm,
    dfm_type_code_to_mode, effective_config_font_size, effective_font_size, mode_to_dfm_type_code,
    mode7::PreparedAnimation, presentation, resolve_width_px, scroll_duration_for_viewport,
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

/// A consistent snapshot of the host's sanitized layout settings and fonts.
/// The worker and capture path can adopt it without loading the same fonts again.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) struct DfmLayoutSettings {
    config: DanmakuLayoutConfig,
    rasterizer: DanmakuTextRasterizer,
    font_selection: DanmakuFontSelection,
}

#[derive(Debug, Clone)]
pub struct DfmLayoutEngine {
    timeline: DanmakuTimeline,
    config: DanmakuLayoutConfig,
    pub(super) rasterizer: DanmakuTextRasterizer,
    font_selection: DanmakuFontSelection,
    pub(super) prepared: Option<DfmPreparedLayout>,
    pub(super) stable_tracks: HashMap<u64, usize>,
    rejected_items: HashSet<u64>,
    stable_viewport: Option<DanmakuViewport>,
}

impl DfmLayoutEngine {
    pub fn new(timeline: DanmakuTimeline, config: DanmakuLayoutConfig) -> Self {
        let config = config.sanitized();
        let rasterizer = DanmakuTextRasterizer::for_config(&config);
        Self {
            timeline,
            config,
            rasterizer,
            font_selection: DanmakuFontSelection::default(),
            prepared: None,
            stable_tracks: HashMap::new(),
            rejected_items: HashSet::new(),
            stable_viewport: None,
        }
    }

    pub fn set_timeline(&mut self, timeline: DanmakuTimeline) {
        self.timeline = timeline;
        self.prepared = None;
        self.invalidate_placement_history();
    }

    pub fn sync_timeline(&mut self, timeline: &DanmakuTimeline) {
        if self.timeline != *timeline {
            self.timeline = timeline.clone();
            self.prepared = None;
        }
    }

    pub fn clear_timeline(&mut self) {
        self.release_window();
        self.invalidate_placement_history();
    }

    /// Release a borrowed timeline before editing its backing store. Retain
    /// lane choices and admission decisions for comments already on screen.
    pub(crate) fn release_window(&mut self) {
        self.timeline = DanmakuTimeline::default();
        self.prepared = None;
    }

    pub fn set_config(&mut self, config: DanmakuLayoutConfig) -> bool {
        self.apply_config(config) != DanmakuConfigChange::Unchanged
    }

    pub(crate) fn apply_config(&mut self, config: DanmakuLayoutConfig) -> DanmakuConfigChange {
        let config = config.sanitized();
        if !self.config.same_font_source(&config) {
            self.rasterizer =
                DanmakuTextRasterizer::for_config_and_selection(&config, &self.font_selection);
        }
        self.update_config(config)
    }

    fn update_config(&mut self, config: DanmakuLayoutConfig) -> DanmakuConfigChange {
        if self.config == config {
            return DanmakuConfigChange::Unchanged;
        }
        // Hiding can reuse the prepared geometry and suppress it immediately.
        // Showing cannot assume that geometry still exists because planner
        // windows prepared while disabled intentionally contain no items.
        let re_enabling = !self.config.enabled && config.enabled;
        let layout_changed = re_enabling || !self.config.layout_equivalent(&config);
        self.config = config;
        if layout_changed {
            self.prepared = None;
            self.rejected_items.clear();
            // Track assignments are preferences, not hard constraints. Keeping
            // them across font-size and other layout changes lets overlapping
            // items stay in the same logical lane; the retainer will reject a
            // preference when the new geometry no longer fits.
            DanmakuConfigChange::Layout
        } else {
            if let Some(prepared) = &mut self.prepared {
                prepared.apply_paint_config(&self.config);
            }
            DanmakuConfigChange::PaintOnly
        }
    }

    pub fn set_font_selection(&mut self, selection: DanmakuFontSelection) -> bool {
        if self.font_selection.generation == selection.generation {
            return false;
        }
        self.rasterizer = DanmakuTextRasterizer::for_config_and_selection(&self.config, &selection);
        self.font_selection = selection;
        self.prepared = None;
        self.invalidate_placement_history();
        true
    }

    pub fn config(&self) -> &DanmakuLayoutConfig {
        &self.config
    }

    #[cfg(any(not(target_arch = "wasm32"), test))]
    pub(crate) fn settings(&self) -> DfmLayoutSettings {
        DfmLayoutSettings {
            config: self.config.clone(),
            rasterizer: self.rasterizer.clone(),
            font_selection: self.font_selection.clone(),
        }
    }

    #[cfg(any(not(target_arch = "wasm32"), test))]
    pub(crate) fn sync_settings(&mut self, settings: DfmLayoutSettings) -> DanmakuConfigChange {
        // Memory fonts can change without any change to the layout config.
        // Keep locally recycled caches when only sizing or paint changes.
        if self.font_selection.generation != settings.font_selection.generation {
            self.rasterizer = settings.rasterizer;
            self.font_selection = settings.font_selection;
            self.config = settings.config;
            self.prepared = None;
            self.invalidate_placement_history();
            return DanmakuConfigChange::Layout;
        }
        if !self.config.same_font_source(&settings.config) {
            self.rasterizer = settings.rasterizer;
        }
        self.update_config(settings.config)
    }

    /// A copy with the same settings and fonts, but without the timeline,
    /// prepared layout or placement history.
    #[cfg(any(not(target_arch = "wasm32"), test))]
    pub(crate) fn detached(&self) -> Self {
        Self::from_settings(self.settings())
    }

    #[cfg(any(not(target_arch = "wasm32"), test))]
    pub(crate) fn from_settings(settings: DfmLayoutSettings) -> Self {
        Self {
            timeline: DanmakuTimeline::default(),
            config: settings.config,
            rasterizer: settings.rasterizer,
            font_selection: settings.font_selection,
            prepared: None,
            stable_tracks: HashMap::new(),
            rejected_items: HashSet::new(),
            stable_viewport: None,
        }
    }

    pub fn prepare(&mut self, viewport: DanmakuViewport, _generation: u64) -> DfmPreparedLayout {
        self.rebuild(viewport).clone()
    }

    fn with_layout<T>(
        &mut self,
        viewport: DanmakuViewport,
        render: impl FnOnce(&DfmPreparedLayout) -> T,
    ) -> T {
        if let Some(layout) = self.prepared.as_ref()
            && layout.viewport == viewport
            && layout.config == self.config
        {
            return render(layout);
        }
        render(self.rebuild(viewport))
    }

    fn rebuild(&mut self, viewport: DanmakuViewport) -> &DfmPreparedLayout {
        if self.stable_viewport != Some(viewport) {
            self.invalidate_placement_history();
            self.stable_viewport = Some(viewport);
        }
        // Release our own snapshot first. Readers of completed windows keep
        // their immutable images until the renderer or capture is finished.
        self.prepared = None;
        self.rasterizer.recycle_caches_if_needed();
        let (prepared, rejected) = prepare_layout(
            &self.timeline,
            viewport,
            &self.config,
            &self.rasterizer,
            &self.stable_tracks,
            &self.rejected_items,
        );
        // All current lanes are known. Refill the same allocation instead
        // of building separate ordered sets for planned and displayed IDs.
        self.stable_tracks.clear();
        self.stable_tracks.extend(
            prepared
                .items()
                .iter()
                .map(|item| (item.id, item.track_index)),
        );
        // A later window can forget the reason a comment was rejected.
        // Keep it hidden unless another row with the same source ID survived.
        self.rejected_items.extend(
            rejected
                .into_iter()
                .filter(|id| !self.stable_tracks.contains_key(id)),
        );
        self.prepared.insert(prepared)
    }

    pub fn invalidate_placement_history(&mut self) {
        self.stable_tracks.clear();
        self.rejected_items.clear();
        self.stable_viewport = None;
    }

    pub fn frame_layout(
        &mut self,
        media_time: Duration,
        viewport: DanmakuViewport,
        generation: u64,
    ) -> DanmakuFrameLayout {
        self.with_layout(viewport, |layout| {
            layout.frame_layout(media_time, generation.max(DEFAULT_GENERATION))
        })
    }

    pub fn render_prepared_plan(
        &self,
        prepared: &DfmPreparedLayout,
        media_time: Duration,
        generation: u64,
    ) -> DanmakuRenderPlan {
        let layout = prepared.frame_layout(media_time, generation);
        prepared.render_plan_scaled(&layout, 1.0)
    }

    pub fn render_plan(
        &mut self,
        media_time: Duration,
        viewport: DanmakuViewport,
        generation: u64,
    ) -> DanmakuRenderPlan {
        self.with_layout(viewport, |prepared| {
            let layout = prepared.frame_layout(media_time, generation.max(DEFAULT_GENERATION));
            prepared.render_plan_scaled(&layout, 1.0)
        })
    }
}

fn prepare_layout(
    timeline: &DanmakuTimeline,
    viewport: DanmakuViewport,
    config: &DanmakuLayoutConfig,
    rasterizer: &DanmakuTextRasterizer,
    stable_tracks: &HashMap<u64, usize>,
    rejected_items: &HashSet<u64>,
) -> (DfmPreparedLayout, Vec<u64>) {
    if timeline.is_empty() || !config.enabled {
        let dfm_layout = dfm::PreparedLayout {
            width: viewport.width as f64,
            height: viewport.height as f64,
            scroll_duration_seconds: config.scroll_duration_seconds.max(1.0) as f64,
            static_duration_seconds: DEFAULT_STATIC_DURATION.as_secs_f64(),
            max_duration_seconds: f64::from(config.scroll_duration_seconds.max(1.0))
                .max(DEFAULT_STATIC_DURATION.as_secs_f64()),
            items: Vec::new(),
            item_times: Vec::new(),
            track_count: 0,
        };
        return (
            DfmPreparedLayout {
                atlases: presentation::Atlases::default(),
                viewport,
                config: config.clone(),
                dfm_layout: Arc::new(dfm_layout),
                stats: DanmakuPreparedStats::default(),
                items: Arc::default(),
            },
            Vec::new(),
        );
    }
    let scroll_duration = scroll_duration_for_viewport(config, viewport);
    let base_font_size = effective_config_font_size(config.font_size, viewport.scale_factor);
    let source_count = timeline.items().len();
    let source_items = timeline
        .items()
        .iter()
        .enumerate()
        .filter_map(|(index, source)| {
            // A Special comment without its JSON payload has nothing to draw.
            if (source.mode == DanmakuMode::Special && source.special.is_none())
                || rejected_items.contains(&source.id)
            {
                return None;
            }
            let font_size =
                effective_font_size(source.font_size, config.font_size, viewport.scale_factor);
            Some(dfm::PrepareItem {
                source_id: source.id,
                time_seconds: source.pts.as_secs_f64(),
                text: source.text.clone(),
                type_code: mode_to_dfm_type_code(source.mode),
                color_argb: color_to_argb(source.color),
                opacity: source.opacity,
                is_me: source.is_self,
                font_size,
                special: if source.mode == DanmakuMode::Special {
                    source.special.as_ref().and_then(|special| {
                        PreparedAnimation::new(
                            source.pts,
                            special,
                            timeline.special_motion(index),
                            viewport,
                        )
                    })
                } else {
                    None
                },
            })
        });

    let dfm::Preparation {
        layout: dfm_layout,
        rejected,
    } = dfm::prepare_layout(
        source_items,
        dfm::PrepareRequest {
            width: viewport.width as f64,
            height: viewport.height as f64,
            font_size: base_font_size as f64,
            display_area: config.display_area as f64,
            scroll_duration_seconds: scroll_duration.as_secs_f64(),
            allow_stacking: config.allow_stacking,
            allow_scroll_overwrite: config.allow_scroll_overwrite,
            merge_danmaku: config.merge_duplicates,
            max_quantity: config.max_quantity,
            max_lines_per_type: config.max_lines_per_mode,
            track_gap_ratio: config.track_gap_ratio as f64,
            outline_width: config.outline_width as f64,
            preferred_tracks: stable_tracks,
            block_words: &config.block_words,
            block_top: config.block_top,
            block_bottom: config.block_bottom,
            block_scroll: config.block_scroll,
        },
        |text, font_size| {
            let outline_width = resolve_width_px(font_size, config.outline_width);
            rasterizer.measure_for_layout(text, font_size, outline_width)
        },
    );

    let prepared = dfm_layout
        .items
        .iter()
        .map(|item| {
            let text = Arc::clone(&item.text);
            let font_size = item.font_size as f32;
            let metrics = item.metrics;
            let outline_width = resolve_width_px(font_size, config.outline_width);
            let text_layout = rasterizer.prepare_text_layout_with_metrics(
                Arc::clone(&text),
                font_size,
                outline_width,
                metrics,
                item.special
                    .as_ref()
                    .map(|s| super::Rotation::new(s.base.z_rotate))
                    .unwrap_or_default(),
            );
            let time = Duration::from_secs_f64(item.time_seconds.max(0.0));
            let mode = dfm_type_code_to_mode(item.type_code);
            let color = DanmakuColor::from_argb(item.color_argb as u32);
            PreparedDanmakuItem {
                id: item.source_id,
                time,
                random_color: PreparedDanmakuItem::random_color(time, mode, &text, color.alpha),
                text,
                mode,
                color,
                opacity: item.opacity,
                font_size,
                width: item.width as f32,
                height: item.height as f32,
                y: item.y_position as f32,
                track_index: item.track_index.max(0) as usize,
                scroll_speed: item.scroll_speed as f32,
                duration: Duration::from_secs_f64(item.duration_seconds.max(0.0)),
                duplicate_count: item.duplicate_count,
                is_self: item.is_me,
                text_layout,
            }
        })
        .collect::<Vec<_>>();

    let stats = DanmakuPreparedStats::from_items(
        source_count,
        prepared.len() + rejected.len(),
        &prepared,
        viewport,
        config,
        dfm_layout.track_count.max(0) as usize,
    );
    (
        DfmPreparedLayout {
            atlases: rasterizer.snapshot_atlases(),
            viewport,
            config: config.clone(),
            dfm_layout: Arc::new(dfm_layout),
            stats,
            items: prepared.into(),
        },
        rejected,
    )
}

#[cfg(test)]
mod tests {
    use super::super::tests::item;
    use super::*;

    #[test]
    fn only_rejected_identities_stay_hidden_across_preparations() {
        let entry = |id, text, mode| {
            let mut row = item(0.0, text, mode);
            row.id = id;
            row
        };
        let first = DanmakuTimeline::new(vec![
            entry(u64::MAX, "blocked twin", DanmakuMode::Top),
            entry(u64::MAX, "allowed twin", DanmakuMode::Top),
            entry(2, "blocked single", DanmakuMode::Top),
            entry(3, "repeat", DanmakuMode::Top),
            entry(4, "repeat", DanmakuMode::Top),
            entry(5, "missing path", DanmakuMode::Special),
        ])
        .unwrap();
        let config = DanmakuLayoutConfig {
            block_words: vec!["blocked".to_string()],
            merge_duplicates: true,
            ..Default::default()
        };
        let viewport = DanmakuViewport::new(1920, 1080);
        let mut engine = DfmLayoutEngine::new(first, config.clone());
        let ready = engine.prepare(viewport, 1);
        let stats = ready.stats();
        assert_eq!(
            (
                stats.source_items,
                stats.supported_items,
                stats.filtered_items
            ),
            (6, 5, 3)
        );
        assert_eq!(engine.rejected_items, HashSet::from([2, 4]));
        assert_eq!(engine.stable_tracks.len(), 2);

        // A previously accepted row shares an ID with a filtered one.
        // An unsupported row has never been submitted to the retainer.
        let next = DanmakuTimeline::new(vec![
            entry(u64::MAX, "allowed again", DanmakuMode::Top),
            entry(2, "late", DanmakuMode::Top),
            entry(4, "repeat", DanmakuMode::Top),
            entry(5, "now supported", DanmakuMode::Top),
        ])
        .unwrap();
        engine.sync_timeline(&next);
        let ready = engine.prepare(viewport, 2);
        assert_eq!(
            ready.items().iter().map(|row| row.id).collect::<Vec<_>>(),
            [u64::MAX, 5]
        );
        assert_eq!(ready.stats().supported_items, 2);

        engine.set_config(DanmakuLayoutConfig {
            enabled: false,
            ..config.clone()
        });
        assert!(engine.prepare(viewport, 3).items().is_empty());
        engine.set_config(config);
        assert_eq!(engine.prepare(viewport, 4).items().len(), 4);
        assert!(engine.rejected_items.is_empty());
    }

    #[test]
    #[ignore = "CPU layout work across 48 overlapping 12-second windows"]
    fn bench_sliding_danmaku_windows() {
        use std::time::Instant;
        let viewport = DanmakuViewport::new(1920, 1080);
        for rate in [30, 400] {
            let timeline = DanmakuTimeline::new(
                (0..64 * rate)
                    .map(|i| {
                        let mode = match i % 15 {
                            0 => DanmakuMode::Top,
                            1 => DanmakuMode::Bottom,
                            _ => DanmakuMode::Scroll,
                        };
                        let mut source = item(
                            i as f64 / rate as f64,
                            &format!("评论 {:02} mixed text", i % 60),
                            mode,
                        );
                        source.id = (i as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                        source
                    })
                    .collect(),
            )
            .unwrap();
            let mut engine = DfmLayoutEngine::new(
                DanmakuTimeline::default(),
                DanmakuLayoutConfig {
                    merge_duplicates: false,
                    ..Default::default()
                },
            );
            let mut timings = Vec::new();
            let mut fingerprint = 0u64;
            let mut total = 0;
            for i in 0..52 {
                let window = timeline.window(Duration::from_secs(i), Duration::from_secs(i + 12));
                engine.sync_timeline(&window);
                let begin = Instant::now();
                let ready = engine.prepare(viewport, 1);
                let elapsed = begin.elapsed();
                if i >= 4 {
                    timings.push(elapsed);
                }
                for item in ready.items() {
                    fingerprint = fingerprint.rotate_left(3) ^ item.id ^ item.track_index as u64;
                    total += 1;
                }
            }
            timings.sort_unstable();
            eprintln!(
                "layout rate={rate} visible={total} hash={fingerprint:x} median_us={:.1} p95_us={:.1}",
                timings[timings.len() / 2].as_secs_f64() * 1e6,
                timings[timings.len() * 95 / 100].as_secs_f64() * 1e6
            );
        }
    }
}
