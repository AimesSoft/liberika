//! A track edit publishes immutable timeline views. Only requested rows are
//! shifted, reindexed and sorted. One full, zero-offset track with matching
//! IDs can supply a window without copying its strings.

use super::{DanmakuTimeline, TimelineData};
use crate::danmaku::{
    DEFAULT_STATIC_DURATION, DanmakuLayoutConfig, DanmakuViewport, MODE7_MAX_DURATION_SECONDS,
    MODE7_MIN_DURATION_SECONDS, scroll_duration_for_viewport,
};
use std::{ops::Range, time::Duration};

#[derive(Clone, Copy)]
struct Window {
    start: Duration,
    history: Duration,
    end: Duration,
}

impl Window {
    const ALL: Self = Self {
        start: Duration::ZERO,
        history: Duration::ZERO,
        end: Duration::MAX,
    };

    fn new(
        start: Duration,
        end: Duration,
        config: &DanmakuLayoutConfig,
        viewport: DanmakuViewport,
    ) -> Self {
        let lookback = scroll_duration_for_viewport(config, viewport).max(DEFAULT_STATIC_DURATION);
        Self {
            start,
            history: start.saturating_sub(lookback),
            end,
        }
    }

    /// Indices are relative to the track view, not to its original file.
    /// Retain only mode 7 rows still active before the normal lookback.
    fn select(self, timeline: &DanmakuTimeline, offset: i64) -> Selection {
        if self.end < self.start {
            return Selection {
                range: 0..0,
                earlier: Vec::new(),
            };
        }
        let items = timeline.items();
        let first = items.partition_point(|item| shifted(item.pts, offset) < self.history);
        let last = items.partition_point(|item| shifted(item.pts, offset) <= self.end);
        let mut rows = Selection {
            range: first..last,
            earlier: Vec::new(),
        };
        if first == 0 || timeline.view.source.specials.is_empty() {
            return rows;
        }
        let earliest = self
            .start
            .saturating_sub(Duration::from_secs_f64(MODE7_MAX_DURATION_SECONDS));
        let specials = &timeline.view.source.specials;
        let base = timeline.view.range.start;
        let lo = specials.partition_point(|row| {
            let i = row.index;
            i < base || shifted(timeline.view.source.items[i].pts, offset) < earliest
        });
        let hi = specials.partition_point(|row| row.index < base + first);
        if lo < hi {
            rows.earlier
                .extend(specials[lo..hi].iter().filter_map(|row| {
                    let i = row.index;
                    let item = &timeline.view.source.items[i];
                    let age = self.start.saturating_sub(shifted(item.pts, offset));
                    let duration = item
                        .special
                        .as_ref()?
                        .duration_seconds
                        .clamp(MODE7_MIN_DURATION_SECONDS, MODE7_MAX_DURATION_SECONDS);
                    (age.as_secs_f64() < duration).then_some(i - base)
                }));
        }
        rows
    }
}

struct Selection {
    range: Range<usize>,
    earlier: Vec<usize>,
}

impl Selection {
    fn contiguous(&self, timeline: &DanmakuTimeline) -> Option<DanmakuTimeline> {
        self.earlier.is_empty().then(|| DanmakuTimeline {
            view: timeline.view.subview(self.range.clone()),
        })
    }

    fn indices(self) -> impl Iterator<Item = usize> {
        self.earlier.into_iter().chain(self.range)
    }
}

impl DanmakuTimeline {
    /// A direct timeline, as used by Web, already has layout identities.
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn layout_window(
        &self,
        start: Duration,
        end: Duration,
        config: &DanmakuLayoutConfig,
        viewport: DanmakuViewport,
    ) -> Self {
        let rows = Window::new(start, end, config, viewport).select(self, 0);
        rows.contiguous(self).unwrap_or_else(|| {
            let mut source = TimelineData::default();
            source.items.reserve(rows.range.len() + rows.earlier.len());
            for i in rows.indices() {
                source.push_row(self.items()[i].clone(), self.view.motion_at(i).cloned());
            }
            Self::from_ordered(source)
        })
    }
}

#[derive(Default, PartialEq)]
pub(crate) struct DanmakuLayoutSource(Vec<Track>);

#[derive(PartialEq)]
struct Track {
    offset: i64,
    timeline: DanmakuTimeline,
}

impl super::DanmakuSession {
    pub(crate) fn layout_source(&self) -> DanmakuLayoutSource {
        let mut tracks = Vec::with_capacity(self.tracks.len());
        for track in self.tracks.iter().filter(|track| track.enabled) {
            let global = if track.live { 0 } else { self.global_offset };
            let offset = track.offset.saturating_add(global);
            let mut timeline = track.timeline.clone();
            if offset < 0 {
                // Rows shifted before zero neither render nor consume IDs.
                let minimum = Duration::from_micros(offset.unsigned_abs());
                timeline.view.range.start +=
                    timeline.items().partition_point(|item| item.pts < minimum);
            }
            if !timeline.is_empty() {
                tracks.push(Track { timeline, offset });
            }
        }
        DanmakuLayoutSource(tracks)
    }
}

fn shifted(pts: Duration, offset: i64) -> Duration {
    if offset == 0 {
        pts
    } else if offset > 0 {
        pts.saturating_add(Duration::from_micros(offset as u64))
    } else {
        pts.saturating_sub(Duration::from_micros(offset.unsigned_abs()))
    }
}

impl DanmakuLayoutSource {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn merged(&self) -> DanmakuTimeline {
        self.materialize(Window::ALL)
    }

    #[cfg(any(not(target_arch = "wasm32"), test))]
    pub(crate) fn layout_window(
        &self,
        start: Duration,
        end: Duration,
        config: &DanmakuLayoutConfig,
        viewport: DanmakuViewport,
    ) -> DanmakuTimeline {
        self.materialize(Window::new(start, end, config, viewport))
    }

    fn materialize(&self, window: Window) -> DanmakuTimeline {
        let mut source = TimelineData::default();
        let mut first_id = 1u64;
        for track in &self.0 {
            let timeline = &track.timeline;
            let rows = window.select(timeline, track.offset);
            if self.0.len() == 1
                && track.offset == 0
                && let Some(view) = rows.contiguous(timeline)
                && rows
                    .range
                    .clone()
                    .all(|i| timeline.items()[i].id == i as u64 + 1)
            {
                return view;
            }
            source.items.reserve(rows.range.len() + rows.earlier.len());
            for i in rows.indices() {
                let mut item = timeline.items()[i].clone();
                // Match a full merge even when earlier rows are outside this
                // window or different files have duplicate 64-bit source IDs.
                item.id = first_id + i as u64;
                item.pts = shifted(item.pts, track.offset);
                source.push_row(item, timeline.view.motion_at(i).cloned());
            }
            first_id += timeline.len() as u64;
        }
        if self.0.len() > 1 {
            source.sort();
        }
        DanmakuTimeline::from_ordered(source)
    }
}
