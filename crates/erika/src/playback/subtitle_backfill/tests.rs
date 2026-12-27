use super::super::tests::subtitle_seek_fixture;
use super::*;
use std::time::Instant;

#[test]
#[ignore = "random seek cost after scanning 50,000 local subtitle cues"]
fn bench_subtitle_index_queries() {
    use std::io::Write;
    const CUES: u32 = 50_000;
    const SEEKS: u32 = 512;
    let path =
        std::env::temp_dir().join(format!("erika-subtitle-bench-{}.srt", std::process::id()));
    let mut file = std::io::BufWriter::new(std::fs::File::create_new(&path).unwrap());
    for i in 0..CUES {
        let (h, m, s) = (i / 3600, (i / 60) % 60, i % 60);
        writeln!(
            file,
            "{}\n{h:02}:{m:02}:{s:02},000 --> {h:02}:{m:02}:{s:02},900\nCue {i}\n",
            i + 1
        )
        .unwrap();
    }
    file.flush().unwrap();
    drop(file);
    let start = Instant::now();
    let index = SubtitleCueIndex::start(path.to_str().unwrap(), 0, None).unwrap();
    index.wait_until_scanned();
    let scan = start.elapsed();
    let begin = Instant::now();
    let packets = index.lock();
    for i in 0..SEEKS {
        let sec = u64::from((i * 23837 + 87) % CUES);
        let position = Duration::from_millis(sec * 1000 + 600);
        let mut cues = packets.candidates(position, CueScope::All);
        assert_eq!(
            cues.next().unwrap().pts().unwrap().as_duration(),
            Some(Duration::from_secs(sec))
        );
        assert!(cues.next().is_none());
    }
    let elapsed = begin.elapsed();
    eprintln!(
        "subtitle index cues={CUES} seeks={SEEKS} scan_ms={:.3} us/seek={:.3}",
        scan.as_secs_f64() * 1e3,
        elapsed.as_secs_f64() * 1e6 / f64::from(SEEKS)
    );
    drop(packets);
    drop(index);
    std::fs::remove_file(path).unwrap();
}

fn long_cue_fixture() -> (String, SubtitleDecoder) {
    let path = subtitle_seek_fixture("long.mkv");
    let main = Demuxer::open_path(&path)
        .unwrap()
        .open_subtitle_decoder(1)
        .unwrap();
    (path, main)
}

#[test]
fn backfill_keeps_long_cue() {
    let (path, main) = long_cue_fixture();
    let mut backfill = SubtitleBackfill::open(&path, 1).unwrap();
    backfill.index.as_ref().unwrap().wait_until_scanned();
    let read_back = backfill
        .active_at(Duration::from_secs(40), &main, 1)
        .unwrap();
    assert!(
        !read_back.frames.is_empty(),
        "LONG covers 0-50 s and must be recovered at 40 s"
    );
    assert!(!read_back.earlier_cues_pending);
    // A cue that ended before the target is not among them.
    let read_back = backfill
        .active_at(Duration::from_secs(55), &main, 1)
        .unwrap();
    assert!(read_back.frames.is_empty());
}

#[test]
fn backfill_adds_cues_before_the_window_when_the_scan_finishes() {
    let (path, main) = long_cue_fixture();
    let mut backfill = SubtitleBackfill::open(&path, 1).unwrap();
    let index = backfill.index.as_ref().unwrap();
    index.wait_until_scanned();
    // Go back to a scan that has not got anywhere yet.
    {
        let mut state = index.lock();
        state.status = CueScanStatus::Scanning;
        state.scanned_until = Duration::ZERO;
    }
    let target = Duration::from_secs(40);
    let read_back = backfill.active_at(target, &main, 1).unwrap();
    assert!(read_back.earlier_cues_pending);
    assert!(
        read_back.frames.is_empty(),
        "only the 15 s window is read while the scan runs"
    );
    assert!(matches!(
        backfill
            .earlier_active_at(target, target, &main, 1)
            .unwrap(),
        EarlierCues::Scanning
    ));
    backfill.index.as_ref().unwrap().lock().status = CueScanStatus::Complete;
    let EarlierCues::Frames(frames) = backfill
        .earlier_active_at(target, target, &main, 1)
        .unwrap()
    else {
        panic!("the finished scan must give the earlier cues");
    };
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].start, Some(Duration::ZERO));
    assert_eq!(frames[0].end, Some(Duration::from_secs(50)));
}

#[test]
fn backfill_window_still_finds_recent_cues_before_the_scan_finishes() {
    let (path, main) = long_cue_fixture();
    let mut backfill = SubtitleBackfill::open(&path, 1).unwrap();
    backfill.index.as_ref().unwrap().wait_until_scanned();
    {
        let mut state = backfill.index.as_ref().unwrap().lock();
        state.status = CueScanStatus::Scanning;
        state.scanned_until = Duration::ZERO;
    }
    // NEXT is on 30-31 s, inside the window of a seek to 30.5 s.
    let read_back = backfill
        .active_at(Duration::from_millis(30_500), &main, 1)
        .unwrap();
    assert_eq!(read_back.frames.len(), 1);
    assert_eq!(read_back.frames[0].start, Some(Duration::from_secs(30)));
}

#[test]
fn page_search_matches_a_full_scan_for_overlaps_and_unsorted_packets() {
    const COUNT: usize = 2049;
    for shuffled in [false, true] {
        let mut index = IndexedCues::default();
        let mut rows = Vec::new();
        for i in 0..COUNT {
            let slot = if shuffled { (i * 239) % COUNT } else { i };
            let start = Duration::from_millis(slot as u64 / 3 * 250);
            let end = match i % 193 {
                0 => Some(start + Duration::from_secs(120)),
                1..=17 => None,
                _ => Some(start + Duration::from_millis((i as u64 * 51) % 4500)),
            };
            assert!(index.push(start, end, i, 32));
            rows.push((start, end));
        }
        assert_eq!(index.out_of_order, shuffled);
        assert_eq!(index.covers(Duration::from_secs(1)), !shuffled);
        index.status = CueScanStatus::Complete;
        assert!(index.covers(Duration::from_secs(1)));
        for i in 0..800 {
            let position = Duration::from_millis(i * 275);
            let window = position.saturating_sub(SUBTITLE_BACKFILL_WINDOW);
            for scope in [CueScope::All, CueScope::BeforeWindow] {
                let expected = rows.iter().enumerate().filter_map(|(n, &(start, end))| {
                    let on = match end {
                        Some(end) => position < end,
                        None => scope == CueScope::All && start >= window,
                    };
                    (start <= position && on && (scope == CueScope::All || start < window))
                        .then_some(n)
                });
                assert!(
                    index.candidates(position, scope).copied().eq(expected),
                    "mismatched packets at {position:?}, shuffled={shuffled}"
                );
            }
        }
    }
}

#[test]
fn undated_cue_expires_after_the_inclusive_window_and_known_ends_are_exclusive() {
    let mut index = IndexedCues::default();
    let start = Duration::from_secs(4);
    let end = start + SUBTITLE_BACKFILL_WINDOW;
    assert!(index.push(start, None, 1, 1));
    assert!(index.push(start, Some(end), 2, 1));
    assert!(index.candidates(end, CueScope::All).copied().eq([1]));
    assert!(
        index
            .candidates(end + Duration::from_nanos(1), CueScope::All)
            .next()
            .is_none()
    );
    assert!(!index.push(start, None, 3, usize::MAX));
    assert_eq!(index.pages[0].cues.len(), 2);
}

#[test]
fn dropping_a_scan_waits_for_its_reader_and_prevents_late_publication() {
    let uri = subtitle_seek_fixture("long.mkv");
    for _ in 0..16 {
        let index = SubtitleCueIndex::start(&uri, 1, None).unwrap();
        let state = index.state.clone();
        let stop = index.cancelled.clone();
        drop(index);
        assert!(stop.load(Ordering::Relaxed));
        assert_eq!(Arc::strong_count(&state), 1);
        assert_eq!(Arc::strong_count(&stop), 1);
    }
}

#[test]
fn bitmap_replay_restores_a_long_picture_and_respects_replacement_and_clear() {
    let path = subtitle_seek_fixture("bitmap.mkv");
    for stream in 1..=3 {
        let main = Demuxer::open_path(&path)
            .unwrap()
            .open_subtitle_decoder(stream)
            .unwrap();
        let mut backfill = SubtitleBackfill::open(&path, stream).unwrap();
        backfill.index.as_ref().unwrap().wait_until_scanned();
        for (seconds, expected) in [
            (64, Some((24, 132))),
            (68, None),
            (22, Some((24, 132))),
            (40, None),
            (43, Some((180, 54))),
            (49, None),
            (5, Some((24, 132))),
            (32, (stream != 3).then_some((24, 132))),
        ] {
            let result = backfill
                .active_at(Duration::from_secs(seconds), &main, 77)
                .unwrap();
            let planes: Vec<_> = result
                .frames
                .iter()
                .flat_map(|frame| &frame.bitmap.planes)
                .collect();
            assert_eq!(
                planes.len(),
                usize::from(expected.is_some()),
                "stream {stream} at {seconds}s"
            );
            if let Some((x, y)) = expected {
                let plane = planes[0];
                assert_eq!((plane.x, plane.y), (x, y));
                assert_eq!((plane.width, plane.height), (80, 24));
                assert_eq!((plane.canvas_width, plane.canvas_height), (320, 180));
                assert_eq!(plane.rgba[3], 255);
                assert!(plane.rgba[if x == 24 { 0 } else { 2 }] > 240);
                assert!(plane.rgba[60 * 4 + 1] > 240);
                assert!((120..=144).contains(&plane.rgba[60 * 4 + 3]));
            }
        }
    }
}

#[test]
fn delayed_bitmap_index_restores_dependencies_without_reviving_a_cleared_picture() {
    let path = subtitle_seek_fixture("bitmap.mkv");
    let main = Demuxer::open_path(&path)
        .unwrap()
        .open_subtitle_decoder(1)
        .unwrap();
    let mut backfill = SubtitleBackfill::open(&path, 1).unwrap();
    let index = backfill.index.as_ref().unwrap();
    index.wait_until_scanned();
    let position = Duration::from_secs(64);
    {
        let mut state = index.lock();
        state.status = CueScanStatus::Scanning;
        state.scanned_until = Duration::ZERO;
    }
    let pending = backfill.active_at(position, &main, 7).unwrap();
    assert!(pending.earlier_cues_pending);
    assert!(pending.frames.is_empty());
    backfill.index.as_ref().unwrap().lock().status = CueScanStatus::Complete;
    for (now, expected) in [(64, 1), (66, 0), (68, 0)] {
        let EarlierCues::Frames(frames) = backfill
            .earlier_active_at(position, Duration::from_secs(now), &main, 7)
            .unwrap()
        else {
            panic!("missing result")
        };
        assert_eq!(frames.len(), expected, "at {now}s");
    }
}
