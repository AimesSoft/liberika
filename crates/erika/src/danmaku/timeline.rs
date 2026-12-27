//! Source files, editable track state and cheap immutable timeline views.

use super::{DanmakuError, DanmakuItem, DanmakuMode, DanmakuMotion, Result};
use std::{
    fs,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

mod json;
mod window;
mod xml;
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) use window::DanmakuLayoutSource;
pub use xml::parse_bilibili_xml;
#[cfg(test)]
mod tests;

const DEFAULT_DANMAKU_TRACK_ID: u64 = 1;

/// Clones and contiguous windows share an ordered source. Editing a view
/// detaches only its own rows, including when the original has been dropped.
#[derive(Clone, Default, PartialEq)]
pub struct DanmakuTimeline {
    view: TimelineView,
}

/// Keep index arithmetic, equality and copy-on-write on the same slice.
/// A subview of a larger source compares equal to the same standalone rows.
#[derive(Clone, Default)]
struct TimelineView {
    source: Arc<TimelineData>,
    range: Range<usize>,
}

#[derive(Clone, Default)]
struct TimelineData {
    items: Vec<DanmakuItem>,
    // Only mode 7 can outlive the normal scroll/static lookback. Index those
    // separately so a single long animation never pulls in a minute of chat.
    specials: Vec<SpecialRow>,
}

// Source IDs can collide, even for two rows at the same timestamp. Address
// the motion by its row in this immutable source, never by ID or timestamp.
#[derive(Clone, Debug)]
struct SpecialRow {
    index: usize,
    motion: Option<Arc<DanmakuMotion>>,
}

fn has_special(item: &DanmakuItem) -> bool {
    item.mode == DanmakuMode::Special && item.special.is_some()
}

impl TimelineData {
    fn push_row(&mut self, item: DanmakuItem, motion: Option<Arc<DanmakuMotion>>) {
        if has_special(&item) {
            self.specials.push(SpecialRow {
                index: self.items.len(),
                motion,
            });
        }
        self.items.push(item);
    }

    fn import(&mut self, item: DanmakuItem, motion: Option<DanmakuMotion>) -> Result<()> {
        let fallback = self.items.len() as u64 + 1;
        match item.normalized(fallback) {
            Ok(item) => self.push_row(item, motion.map(Arc::new)),
            Err(DanmakuError::MissingText) => (),
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn sort(&mut self) {
        if self.items.is_sorted_by_key(|item| item.pts) {
            return;
        }
        // Both sorts are stable, so equal-PTS rows have the same order
        // in the sparse index as in the full timeline.
        self.specials
            .sort_by_key(|entry| self.items[entry.index].pts);
        self.items.sort_by_key(|item| item.pts);
        if !self.specials.is_empty() {
            let indices = self
                .items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| has_special(item).then_some(index));
            for (entry, index) in self.specials.iter_mut().zip(indices) {
                entry.index = index;
            }
        }
    }
}

impl std::fmt::Debug for DanmakuTimeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DanmakuTimeline")
            .field("items", &self.items())
            .finish()
    }
}

impl PartialEq for TimelineView {
    fn eq(&self, other: &Self) -> bool {
        (Arc::ptr_eq(&self.source, &other.source) && self.range == other.range)
            || (self.items() == other.items()
                && self
                    .special_rows()
                    .iter()
                    .map(|r| &r.motion)
                    .eq(other.special_rows().iter().map(|r| &r.motion)))
    }
}

impl TimelineView {
    fn items(&self) -> &[DanmakuItem] {
        &self.source.items[self.range.clone()]
    }

    fn subview(&self, range: Range<usize>) -> Self {
        debug_assert!(range.start <= range.end && range.end <= self.range.len());
        Self {
            source: Arc::clone(&self.source),
            range: self.range.start + range.start..self.range.start + range.end,
        }
    }

    fn special_rows(&self) -> &[SpecialRow] {
        let rows = &self.source.specials;
        let start = rows.partition_point(|row| row.index < self.range.start);
        let end = rows.partition_point(|row| row.index < self.range.end);
        &rows[start..end]
    }

    fn motion_at(&self, index: usize) -> Option<&Arc<DanmakuMotion>> {
        if !has_special(self.items().get(index)?) {
            return None;
        }
        let rows = &self.source.specials;
        let at = rows
            .binary_search_by_key(&(self.range.start + index), |row| row.index)
            .ok()?;
        rows[at].motion.as_ref()
    }

    fn editable(&mut self) -> &mut TimelineData {
        if self.range != (0..self.source.items.len()) {
            let specials = self
                .special_rows()
                .iter()
                .map(|row| SpecialRow {
                    index: row.index - self.range.start,
                    motion: row.motion.clone(),
                })
                .collect();
            let items = self.items().to_vec();
            self.range = 0..items.len();
            self.source = Arc::new(TimelineData { items, specials });
        }
        Arc::make_mut(&mut self.source)
    }
}

impl DanmakuTimeline {
    pub fn new(items: Vec<DanmakuItem>) -> Result<Self> {
        let mut timeline = Self::default();
        timeline.extend(items)?;
        Ok(timeline)
    }

    fn from_data(mut source: TimelineData) -> Self {
        source.sort();
        Self::from_ordered(source)
    }

    fn from_ordered(source: TimelineData) -> Self {
        Self {
            view: TimelineView {
                range: 0..source.items.len(),
                source: Arc::new(source),
            },
        }
    }

    /// Optional motion for a zero-based row in [`Self::items`]. Ordinary
    /// comments and legacy straight-line animations have no extra data.
    pub fn special_motion(&self, index: usize) -> Option<&DanmakuMotion> {
        self.view.motion_at(index).map(Arc::as_ref)
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let input =
            fs::read_to_string(path).map_err(|error| DanmakuError::Io(error.to_string()))?;
        match path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase)
        {
            Some(ext) if ext == "xml" => Self::from_bilibili_xml(&input),
            Some(ext) if ext == "jsonl" || ext == "ndjson" => Self::from_json_lines(&input),
            Some(ext) if ext == "json" => Self::from_json(&input),
            _ => Self::parse_auto(&input),
        }
    }

    pub fn parse_auto(input: &str) -> Result<Self> {
        let trimmed = input.trim_start_matches('\u{feff}').trim_start();
        if trimmed.starts_with('<') {
            Self::from_bilibili_xml(input)
        } else if trimmed.starts_with('{') {
            Self::from_json(input).or_else(|_| Self::from_json_lines(input))
        } else if trimmed.starts_with('[') {
            Self::from_json(input)
        } else {
            Self::from_json_lines(input)
        }
    }

    /// Web mounts tracks directly into one editable layout timeline. Assign
    /// dense identities as in DanmakuSession, independent of arbitrary source
    /// IDs. Keep existing IDs stable across out-of-order insertions.
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn append_layout_track(&mut self, mut track: Self) {
        if track.is_empty() {
            return;
        }
        let base = self.len() as u64;
        let incoming = track.view.editable();
        for (index, item) in incoming.items.iter_mut().enumerate() {
            item.id = base + index as u64 + 1;
        }
        if base == 0 {
            *self = track;
            return;
        }
        let source = self.view.editable();
        for row in &mut incoming.specials {
            row.index += source.items.len();
        }
        source.items.append(&mut incoming.items);
        source.specials.append(&mut incoming.specials);
        source.sort();
        self.view.range.end = source.items.len();
    }

    pub fn push(&mut self, item: DanmakuItem) -> Result<()> {
        let item = item.normalized(self.len() as u64 + 1)?;
        let source = self.view.editable();
        let index = source.items.partition_point(|old| old.pts <= item.pts);
        let special = source.specials.partition_point(|row| row.index < index);
        for row in &mut source.specials[special..] {
            row.index += 1;
        }
        if has_special(&item) {
            source.specials.insert(
                special,
                SpecialRow {
                    index,
                    motion: None,
                },
            );
        }
        source.items.insert(index, item);
        self.view.range.end = source.items.len();
        Ok(())
    }

    pub fn extend<I>(&mut self, items: I) -> Result<()>
    where
        I: IntoIterator<Item = DanmakuItem>,
    {
        let source = self.view.editable();
        for item in items {
            source.import(item, None)?;
        }
        source.sort();
        self.view.range.end = source.items.len();
        Ok(())
    }

    pub fn items(&self) -> &[DanmakuItem] {
        self.view.items()
    }

    /// Keep motion and row identity together even when filtering a view.
    /// A block list with no hits can share the entire source.
    pub(crate) fn filtered(&self, mut keep: impl FnMut(&DanmakuItem) -> bool) -> Self {
        let Some(first_drop) = self.items().iter().position(|row| !keep(row)) else {
            return self.clone();
        };
        let mut selected = TimelineData::default();
        selected.items.reserve(first_drop);
        for (i, row) in self.items().iter().enumerate() {
            if i < first_drop || (i > first_drop && keep(row)) {
                selected.push_row(row.clone(), self.view.motion_at(i).cloned());
            }
        }
        Self::from_ordered(selected)
    }

    pub fn window(&self, start: Duration, end: Duration) -> Self {
        if end < start || self.is_empty() {
            return Self::default();
        }
        let first = self.items().partition_point(|item| item.pts < start);
        let last = self.items().partition_point(|item| item.pts <= end);
        Self {
            view: self.view.subview(first..last),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.view.range.is_empty()
    }

    pub fn len(&self) -> usize {
        self.view.range.len()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DanmakuTrackSource {
    Unknown,
    File(PathBuf),
    Json,
    Remote(String),
    Manual,
}

impl DanmakuTrackSource {
    pub fn label(&self) -> String {
        match self {
            Self::Unknown => String::new(),
            Self::File(path) => path.to_string_lossy().into_owned(),
            Self::Json => "json".to_string(),
            Self::Remote(value) => value.clone(),
            Self::Manual => "manual".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DanmakuTrack {
    id: u64,
    name: String,
    source: DanmakuTrackSource,
    timeline: DanmakuTimeline,
    enabled: bool,
    offset: i64,
    /// Viewer-sent comments are written against this video's own timeline, so
    /// the global offset, which aligns imported comment files, does not move
    /// them. Their track offset still applies.
    live: bool,
}

impl DanmakuTrack {
    pub fn new(
        id: u64,
        name: impl Into<String>,
        source: DanmakuTrackSource,
        timeline: DanmakuTimeline,
    ) -> Self {
        Self {
            id: id.max(DEFAULT_DANMAKU_TRACK_ID),
            name: name.into(),
            source,
            timeline,
            enabled: true,
            offset: 0,
            live: false,
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn source(&self) -> &DanmakuTrackSource {
        &self.source
    }

    pub fn timeline(&self) -> &DanmakuTimeline {
        &self.timeline
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn offset(&self) -> i64 {
        self.offset
    }

    pub fn offset_duration(&self) -> Duration {
        Duration::from_micros(self.offset.max(0) as u64)
    }

    pub fn item_count(&self) -> usize {
        self.timeline.len()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DanmakuTrackInfo {
    pub id: u64,
    pub name: String,
    pub source: String,
    pub enabled: bool,
    pub offset_micros: i64,
    pub item_count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DanmakuSession {
    tracks: Vec<DanmakuTrack>,
    active_timeline: DanmakuTimeline,
    next_track_id: u64,
    global_offset: i64,
    version: u64,
    dirty: bool,
}

impl Default for DanmakuSession {
    fn default() -> Self {
        Self::new()
    }
}

impl DanmakuSession {
    pub fn new() -> Self {
        Self {
            tracks: Vec::new(),
            active_timeline: DanmakuTimeline::default(),
            next_track_id: DEFAULT_DANMAKU_TRACK_ID,
            global_offset: 0,
            version: 1,
            dirty: false,
        }
    }

    pub fn from_timeline(timeline: DanmakuTimeline) -> Self {
        let mut session = Self::new();
        session.replace_default_track(timeline, "default", DanmakuTrackSource::Unknown);
        session
    }

    pub fn add_track(
        &mut self,
        timeline: DanmakuTimeline,
        name: impl Into<String>,
        source: DanmakuTrackSource,
    ) -> u64 {
        let id = self.allocate_track_id();
        self.add_track_with_id(id, timeline, name, source)
    }

    pub fn add_track_with_offset(
        &mut self,
        timeline: DanmakuTimeline,
        name: impl Into<String>,
        source: DanmakuTrackSource,
        offset_micros: i64,
    ) -> u64 {
        let id = self.add_track(timeline, name, source);
        let _ = self.set_track_offset(id, offset_micros);
        id
    }

    pub fn replace_default_track(
        &mut self,
        timeline: DanmakuTimeline,
        name: impl Into<String>,
        source: DanmakuTrackSource,
    ) -> u64 {
        self.tracks.clear();
        self.next_track_id = DEFAULT_DANMAKU_TRACK_ID + 1;
        self.add_track_with_id(DEFAULT_DANMAKU_TRACK_ID, timeline, name, source)
    }

    /// Appends a viewer-sent comment to the session's live track, creating it on
    /// first use, and returns that track's id. The comment keeps its media time:
    /// the live track ignores the global offset, which aligns imported files,
    /// and a track the user turned off stays off.
    pub fn push_live_item(&mut self, mut item: DanmakuItem) -> Result<u64> {
        let existing_index = self.tracks.iter().position(|track| track.live);
        if let Some(index) = existing_index {
            let track = &mut self.tracks[index];
            // Only this method appends to the live track.
            item.id = track.timeline.len() as u64 + 1;
            track.timeline.push(item)?;
            let id = track.id;
            self.mark_dirty();
            Ok(id)
        } else {
            item.id = 1;
            let timeline = DanmakuTimeline::new(vec![item])?;
            let id = self.add_track(timeline, "live", DanmakuTrackSource::Manual);
            if let Some(track) = self.tracks.iter_mut().find(|track| track.id == id) {
                track.live = true;
            }
            Ok(id)
        }
    }

    pub fn clear(&mut self) {
        if self.tracks.is_empty() && self.active_timeline.is_empty() {
            return;
        }
        self.tracks.clear();
        self.active_timeline = DanmakuTimeline::default();
        self.dirty = false;
        self.next_track_id = DEFAULT_DANMAKU_TRACK_ID;
        self.mark_changed();
    }

    pub fn remove_track(&mut self, track_id: u64) -> bool {
        let before = self.tracks.len();
        self.tracks.retain(|track| track.id != track_id);
        let removed = self.tracks.len() != before;
        if removed {
            self.mark_dirty();
        }
        removed
    }

    pub fn set_track_enabled(&mut self, track_id: u64, enabled: bool) -> bool {
        let Some(track) = self.tracks.iter_mut().find(|track| track.id == track_id) else {
            return false;
        };
        if track.enabled != enabled {
            track.enabled = enabled;
            self.mark_dirty();
        }
        true
    }

    pub fn set_track_offset(&mut self, track_id: u64, offset_micros: i64) -> bool {
        let Some(track) = self.tracks.iter_mut().find(|track| track.id == track_id) else {
            return false;
        };
        if track.offset != offset_micros {
            track.offset = offset_micros;
            self.mark_dirty();
        }
        true
    }

    pub fn set_global_offset(&mut self, offset_micros: i64) {
        if self.global_offset != offset_micros {
            self.global_offset = offset_micros;
            self.mark_dirty();
        }
    }

    pub fn global_offset(&self) -> i64 {
        self.global_offset
    }

    pub fn tracks(&self) -> &[DanmakuTrack] {
        &self.tracks
    }

    pub fn track_infos(&self) -> Vec<DanmakuTrackInfo> {
        self.tracks
            .iter()
            .map(|track| DanmakuTrackInfo {
                id: track.id,
                name: track.name.clone(),
                source: track.source.label(),
                enabled: track.enabled,
                offset_micros: track.offset,
                item_count: track.item_count(),
            })
            .collect()
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn active_timeline(&mut self) -> &DanmakuTimeline {
        self.rebuild_if_dirty();
        &self.active_timeline
    }

    pub fn active_timeline_clone(&mut self) -> DanmakuTimeline {
        self.active_timeline().clone()
    }

    pub fn is_empty(&mut self) -> bool {
        self.active_timeline().is_empty()
    }

    fn add_track_with_id(
        &mut self,
        id: u64,
        timeline: DanmakuTimeline,
        name: impl Into<String>,
        source: DanmakuTrackSource,
    ) -> u64 {
        let track = DanmakuTrack::new(id, name, source, timeline);
        self.tracks.push(track);
        self.next_track_id = self.next_track_id.max(id.saturating_add(1));
        self.mark_dirty();
        id
    }

    fn allocate_track_id(&mut self) -> u64 {
        let id = self.next_track_id.max(DEFAULT_DANMAKU_TRACK_ID);
        self.next_track_id = id.saturating_add(1).max(DEFAULT_DANMAKU_TRACK_ID + 1);
        id
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.mark_changed();
    }

    fn mark_changed(&mut self) {
        self.version = self.version.saturating_add(1).max(1);
    }

    fn rebuild_if_dirty(&mut self) {
        if !self.dirty {
            return;
        }
        self.active_timeline = self.layout_source().merged();
        self.dirty = false;
    }
}
