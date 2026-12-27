//! Local embedded subtitle recovery across seeks and track switches.

use super::Result;
use crate::{
    ffmpeg::{self, Demuxer, StreamSelection, SubtitleDecoder},
    source::{LocalFileSource, source_from_uri_with_hint},
    subtitle::DecodedSubtitleFrame,
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

/// How far before a seek's target the backfill starts reading.
pub(super) const SUBTITLE_BACKFILL_WINDOW: Duration = Duration::from_secs(15);

pub(super) fn subtitle_backfill_source_is_local(uri: &str) -> bool {
    match uri.split_once("://") {
        None => uri.starts_with('/') || uri.chars().nth(1) == Some(':'),
        Some((scheme, _)) => scheme.eq_ignore_ascii_case("file"),
    }
}

/// What a backfill found at a seek's target.
pub(super) struct BackfilledCues {
    pub(super) frames: Vec<DecodedSubtitleFrame>,
    /// The cue index was not complete, so cues that began before the window
    /// may be missing; ask [`SubtitleBackfill::earlier_active_at`] later.
    pub(super) earlier_cues_pending: bool,
}

pub(super) enum EarlierCues {
    /// The index is still being built.
    Scanning,
    /// There is no index to ask (it failed, or the source has none).
    Unavailable,
    Frames(Vec<DecodedSubtitleFrame>),
}

/// A second reader of the media file with only the selected subtitle
/// stream on, to read the cues that are on at a seek's target.
pub(super) struct SubtitleBackfill {
    demuxer: Demuxer,
    decoder: SubtitleDecoder,
    pub(super) stream_index: i32,
    index: Option<SubtitleCueIndex>,
}

impl SubtitleBackfill {
    #[cfg(test)]
    pub(super) fn open(uri: &str, stream_index: i32) -> Option<Self> {
        Self::open_with_origin(uri, stream_index, None)
    }

    pub(super) fn open_with_origin(
        uri: &str,
        stream_index: i32,
        timeline_origin_micros: Option<i64>,
    ) -> Option<Self> {
        let source = source_from_uri_with_hint(uri, crate::core::MediaSourceHint::Auto).ok()?;
        let mut demuxer =
            Demuxer::open_source_for_subtitle_stream(source, stream_index, timeline_origin_micros)
                .ok()?;
        let decoder = demuxer.open_subtitle_decoder(stream_index).ok()?;
        demuxer
            .set_stream_selection(StreamSelection::only([stream_index]))
            .ok()?;
        Some(Self {
            demuxer,
            decoder,
            stream_index,
            index: SubtitleCueIndex::start(uri, stream_index, timeline_origin_micros),
        })
    }

    /// The frames whose cues are on at `position`. With a complete cue index
    /// (or one that has been built past `position`) they all come from it.
    /// Otherwise the stream is read from [`SUBTITLE_BACKFILL_WINDOW`] before
    /// `position`, which finds every cue that began in the window.
    pub(super) fn active_at(
        &mut self,
        position: Duration,
        main: &SubtitleDecoder,
        track_id: i64,
    ) -> Result<BackfilledCues> {
        let bitmap = main.uses_bitmap_display_sets();
        if bitmap {
            self.decoder = self.demuxer.open_subtitle_decoder(self.stream_index)?;
        } else {
            self.decoder.share_ass_track_with(main);
        }
        let window_start = position.saturating_sub(SUBTITLE_BACKFILL_WINDOW);
        if let Some(index) = &self.index {
            let packets = index.lock();
            if packets.covers(position) {
                let frames = if bitmap {
                    packets.bitmap_at(&mut self.decoder, position, track_id)?
                } else {
                    self.decoder.flush();
                    decode_active(
                        &mut self.decoder,
                        packets.candidates(position, CueScope::All),
                        position,
                        track_id,
                    )?
                };
                return Ok(BackfilledCues {
                    frames,
                    earlier_cues_pending: false,
                });
            }
        }
        self.demuxer.seek(window_start)?;
        self.decoder.flush();
        let mut active = Vec::new();
        while let Some(packet) = self.demuxer.read_packet()? {
            if packet
                .pts()
                .and_then(|pts| pts.as_duration())
                .is_some_and(|pts| pts > position)
            {
                break;
            }
            if let Some(frame) = self.decoder.decode_playback_packet(&packet)? {
                collect_active(&mut active, frame, position, track_id, bitmap);
            }
        }
        Ok(BackfilledCues {
            earlier_cues_pending: (!bitmap || active.is_empty())
                && self.index.as_ref().is_some_and(|index| !index.failed()),
            frames: active,
        })
    }

    /// Continue decoding bitmap updates with the objects and palettes that
    /// produced the recovered display, even when the video seek started later.
    pub(super) fn transfer_bitmap_state(&mut self, main: &mut SubtitleDecoder) {
        if self.decoder.uses_bitmap_display_sets() {
            std::mem::swap(&mut self.decoder, main);
        }
    }

    /// Earlier text cues, or the picture that needed objects or palettes
    /// outside the read-back window. Only called for bitmaps if the window
    /// yielded no active picture.
    pub(super) fn earlier_active_at(
        &mut self,
        position: Duration,
        media_time: Duration,
        main: &SubtitleDecoder,
        track_id: i64,
    ) -> Result<EarlierCues> {
        let Some(index) = &self.index else {
            return Ok(EarlierCues::Unavailable);
        };
        let packets = index.lock();
        if packets.failed() {
            return Ok(EarlierCues::Unavailable);
        }
        if !packets.complete() {
            return Ok(EarlierCues::Scanning);
        }
        if main.uses_bitmap_display_sets() {
            // The scan may finish after a clear or a replacement. Check
            // the current picture before adding anything to the front.
            self.decoder = self.demuxer.open_subtitle_decoder(self.stream_index)?;
            let mut frames =
                packets.bitmap_at(&mut self.decoder, media_time.max(position), track_id)?;
            // A recent palette-only update can refer to a much older
            // object. Its timestamp need not precede the read-back window.
            frames.retain(|frame| frame.start.is_none_or(|start| start <= position));
            return Ok(EarlierCues::Frames(frames));
        }
        self.decoder.share_ass_track_with(main);
        self.decoder.flush();
        let frames = decode_active(
            &mut self.decoder,
            packets.candidates(position, CueScope::BeforeWindow),
            position,
            track_id,
        )?;
        Ok(EarlierCues::Frames(frames))
    }
}

fn cue_is_active_at(frame: &DecodedSubtitleFrame, position: Duration) -> bool {
    frame.start.is_none_or(|start| start <= position) && frame.end.is_none_or(|end| end > position)
}

fn collect_active(
    active: &mut Vec<DecodedSubtitleFrame>,
    frame: DecodedSubtitleFrame,
    position: Duration,
    track_id: i64,
    bitmap: bool,
) {
    if bitmap && frame.start.is_none_or(|start| start <= position) {
        // An expired replacement also ends the preceding open-ended set.
        active.clear();
        if frame.is_empty() {
            return;
        }
    }
    if cue_is_active_at(&frame, position) {
        active.push(frame.with_track_id(track_id));
    }
}

fn decode_active<'a>(
    decoder: &mut SubtitleDecoder,
    packets: impl Iterator<Item = &'a ffmpeg::Packet>,
    position: Duration,
    track_id: i64,
) -> Result<Vec<DecodedSubtitleFrame>> {
    let mut active = Vec::new();
    for packet in packets {
        if let Some(frame) = decoder.decode_playback_packet(packet)?
            && cue_is_active_at(&frame, position)
        {
            active.push(frame.with_track_id(track_id));
        }
    }
    Ok(active)
}

/// Which of the indexed cues a query wants.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CueScope {
    /// Every cue on at the position.
    All,
    /// Only those that began before the backfill window.
    BeforeWindow,
}

/// Every packet of one subtitle stream of a local file, read once by a
/// background thread the first time a seek needs it. Subtitle packets are
/// small (a few hundred bytes a cue), so a whole film's worth fits in memory,
/// and a cue that began at any time before a seek's target is found by
/// looking at the packets' times, however long it has been on screen.
///
/// The container's own index is no help: Matroska cues point at video
/// keyframes, and nothing in the format says how long before a position a
/// cue may have started. The scan reads the file once through the
/// subtitle-only demuxer, so it costs sequential I/O but no decoding; it
/// never runs on the playback thread, and the queries only take the lock for
/// the few packets they decode. While it runs, [`SubtitleBackfill`] falls
/// back to the window read and adds the earlier cues when the scan is done.
/// A scan that fails or outgrows [`SUBTITLE_CUE_INDEX_BYTE_LIMIT`] leaves the
/// window read as the only backfill. Dropping the index stops the scan.
struct SubtitleCueIndex {
    state: Arc<Mutex<IndexedCues<ffmpeg::Packet>>>,
    cancelled: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum CueScanStatus {
    #[default]
    Scanning,
    Complete,
    Failed,
}

impl SubtitleCueIndex {
    fn start(uri: &str, stream_index: i32, timeline_origin_micros: Option<i64>) -> Option<Self> {
        if !subtitle_backfill_source_is_local(uri) {
            return None;
        }
        let state = Arc::new(Mutex::new(IndexedCues::default()));
        let output = state.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let uri = uri.to_owned();
        let worker = thread::Builder::new()
            .name("erika-subtitle-index".into())
            .spawn(move || {
                let result =
                    scan_subtitle_cues(&uri, stream_index, timeline_origin_micros, &stop, &output);
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let mut cues = output.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(result, Ok(true)) {
                    cues.status = CueScanStatus::Complete;
                } else {
                    let old = std::mem::take(&mut *cues);
                    cues.status = CueScanStatus::Failed;
                    // Packet cleanup can take time after a large failed scan.
                    drop(cues);
                    drop(old);
                }
            })
            .ok()?;
        Some(Self {
            state,
            cancelled,
            worker: Some(worker),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, IndexedCues<ffmpeg::Packet>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn failed(&self) -> bool {
        self.lock().failed()
    }

    #[cfg(test)]
    fn wait_until_scanned(&self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !self.lock().complete() {
            assert!(!self.failed(), "the cue scan failed");
            assert!(
                std::time::Instant::now() < deadline,
                "the cue scan did not finish"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Drop for SubtitleCueIndex {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Also cancel at the file read boundary. A sparse subtitle track can cause
/// one demux call to skip many megabytes before returning its next packet.
fn scan_subtitle_cues(
    uri: &str,
    stream_index: i32,
    timeline_origin_micros: Option<i64>,
    stop: &Arc<AtomicBool>,
    output: &Mutex<IndexedCues<ffmpeg::Packet>>,
) -> Result<bool> {
    let source = LocalFileSource::for_scan(uri, stop.clone())?;
    let mut demuxer = Demuxer::open_source_for_subtitle_stream(
        Box::new(source),
        stream_index,
        timeline_origin_micros,
    )?;
    demuxer.set_stream_selection(StreamSelection::only([stream_index]))?;
    while !stop.load(Ordering::Relaxed) {
        let Some(packet) = demuxer.read_packet()? else {
            return Ok(true);
        };
        let Some(start) = packet.pts().and_then(|pts| pts.as_duration()) else {
            continue;
        };
        let end = packet
            .duration_seconds()
            .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
            .map(|duration| start.saturating_add(duration));
        let bytes = packet.retained_bytes();
        let mut index = output.lock().unwrap_or_else(|e| e.into_inner());
        if !index.push(start, end, packet, bytes) {
            break;
        }
    }
    Ok(false)
}

const SUBTITLE_CUE_INDEX_BYTE_LIMIT: usize = 64 * 1024 * 1024;
const PAGE_SIZE: usize = 64;

struct Cue<T> {
    start: Duration,
    end: Option<Duration>,
    packet: T,
}

/// Preserve demux order. A page's prefix bound lets a binary search skip
/// earlier pages even if individual cues overlap or arrive out of order.
struct Page<T> {
    earliest: Duration,
    latest: Duration,
    prefix_latest: Duration,
    cues: Vec<Cue<T>>,
}

struct IndexedCues<T> {
    pages: Vec<Page<T>>,
    bytes: usize,
    scanned_until: Duration,
    out_of_order: bool,
    status: CueScanStatus,
}

impl<T> Default for IndexedCues<T> {
    fn default() -> Self {
        Self {
            pages: Vec::new(),
            bytes: 0,
            scanned_until: Duration::ZERO,
            out_of_order: false,
            status: CueScanStatus::Scanning,
        }
    }
}

impl<T> IndexedCues<T> {
    fn push(&mut self, start: Duration, end: Option<Duration>, packet: T, bytes: usize) -> bool {
        let new_page = self.pages.last().is_none_or(|p| p.cues.len() == PAGE_SIZE);
        let mut total = self.bytes.saturating_add(bytes);
        if new_page {
            total = total.saturating_add(
                std::mem::size_of::<Page<T>>() + PAGE_SIZE * std::mem::size_of::<Cue<T>>(),
            );
        }
        if total > SUBTITLE_CUE_INDEX_BYTE_LIMIT {
            return false;
        }
        self.bytes = total;
        self.out_of_order |= start < self.scanned_until;
        self.scanned_until = self.scanned_until.max(start);
        // Undated text remains eligible through the normal window.
        // Stateful bitmap display sets use a separate replay query.
        let latest = end.unwrap_or_else(|| start.saturating_add(SUBTITLE_BACKFILL_WINDOW));
        if new_page {
            let prefix_latest = self
                .pages
                .last()
                .map_or(latest, |p| p.prefix_latest.max(latest));
            let mut cues = Vec::with_capacity(PAGE_SIZE);
            cues.push(Cue { start, end, packet });
            self.pages.push(Page {
                earliest: start,
                latest,
                prefix_latest,
                cues,
            });
        } else if let Some(page) = self.pages.last_mut() {
            page.earliest = page.earliest.min(start);
            page.latest = page.latest.max(latest);
            page.prefix_latest = page.prefix_latest.max(latest);
            page.cues.push(Cue { start, end, packet });
        }
        true
    }

    fn complete(&self) -> bool {
        self.status == CueScanStatus::Complete
    }

    fn failed(&self) -> bool {
        self.status == CueScanStatus::Failed
    }

    fn covers(&self, position: Duration) -> bool {
        match self.status {
            CueScanStatus::Complete => true,
            CueScanStatus::Scanning => !self.out_of_order && self.scanned_until > position,
            CueScanStatus::Failed => false,
        }
    }

    fn candidates(&self, position: Duration, scope: CueScope) -> impl Iterator<Item = &T> {
        let window_start = position.saturating_sub(SUBTITLE_BACKFILL_WINDOW);
        let first = self.pages.partition_point(|p| p.prefix_latest < position);
        self.pages[first..]
            .iter()
            .take_while(move |p| self.out_of_order || p.earliest <= position)
            .filter(move |p| p.earliest <= position && p.latest >= position)
            .flat_map(|p| &p.cues)
            .filter_map(move |cue| {
                if cue.start > position
                    || (scope == CueScope::BeforeWindow && cue.start >= window_start)
                {
                    return None;
                }
                let active = match cue.end {
                    Some(end) => end > position,
                    None => scope == CueScope::All && cue.start >= window_start,
                };
                active.then_some(&cue.packet)
            })
    }
}

impl IndexedCues<ffmpeg::Packet> {
    /// Presentation sets depend on previous objects and palettes. Choose a
    /// bounded prefix by packet count and bytes, independent of cue duration.
    fn bitmap_at(
        &self,
        decoder: &mut SubtitleDecoder,
        position: Duration,
        track_id: i64,
    ) -> Result<Vec<DecodedSubtitleFrame>> {
        const MAX_REPLAY_PACKETS: usize = 32;
        const MAX_REPLAY_BYTES: usize = 4 * 1024 * 1024;
        let end = if self.out_of_order {
            self.pages.len()
        } else {
            self.pages.partition_point(|p| p.earliest <= position)
        };
        let mut replay = smallvec::SmallVec::<[&ffmpeg::Packet; 8]>::new();
        let mut bytes = 0usize;
        for cue in self.pages[..end]
            .iter()
            .rev()
            .flat_map(|p| p.cues.iter().rev())
            .filter(|cue| cue.start <= position)
            .take(MAX_REPLAY_PACKETS)
        {
            bytes = bytes.saturating_add(cue.packet.retained_bytes());
            if !replay.is_empty() && bytes > MAX_REPLAY_BYTES {
                break;
            }
            replay.push(&cue.packet);
            if decoder.begins_bitmap_epoch(&cue.packet) {
                break;
            }
        }
        let mut active = Vec::new();
        for packet in replay.into_iter().rev() {
            if let Some(frame) = decoder.decode_playback_packet(packet)? {
                collect_active(&mut active, frame, position, track_id, true);
            }
        }
        Ok(active)
    }
}

#[cfg(test)]
mod tests;
