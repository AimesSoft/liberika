use super::*;
use crate::danmaku::tests::item;

#[test]
fn timeline_clones_and_nested_windows_share_storage_until_edited() {
    let mut timeline = DanmakuTimeline::new(
        (0..6)
            .map(|i| item(f64::from(i), &i.to_string(), DanmakuMode::Top))
            .collect(),
    )
    .unwrap();
    let original = timeline.clone();
    let mut view = timeline
        .window(Duration::from_secs(1), Duration::from_secs(4))
        .window(Duration::from_secs(2), Duration::from_secs(3));
    assert!(Arc::ptr_eq(&timeline.view.source, &original.view.source));
    assert!(Arc::ptr_eq(&timeline.view.source, &view.view.source));
    assert_eq!(view.items(), &timeline.items()[2..4]);
    view.push(item(2.0, "tie", DanmakuMode::Bottom)).unwrap();
    assert_eq!(
        view.items()
            .iter()
            .map(|i| i.text.as_str())
            .collect::<Vec<_>>(),
        ["2", "tie", "3"]
    );
    assert!(!Arc::ptr_eq(&timeline.view.source, &view.view.source));
    timeline
        .extend([item(2.5, "new", DanmakuMode::Bottom)])
        .unwrap();
    assert_eq!(timeline.len(), 7);
    assert_eq!(original.len(), 6);
    assert_eq!(view.len(), 3);
    let mut detached = original.window(Duration::from_secs(4), Duration::MAX);
    drop(original);
    detached
        .push(item(1.0, "early", DanmakuMode::Bottom))
        .unwrap();
    assert_eq!(
        detached
            .items()
            .iter()
            .map(|i| i.text.as_str())
            .collect::<Vec<_>>(),
        ["early", "4", "5"]
    );
}

/// Exhaustive reference for window planning. Assign IDs before filtering the
/// merged rows so neither binary search nor the special-row index is shared.
fn merged_rows(session: &DanmakuSession) -> Vec<DanmakuItem> {
    let mut all = Vec::new();
    for track in &session.tracks {
        if !track.enabled {
            continue;
        }
        let delay = if track.live {
            track.offset
        } else {
            session.global_offset.saturating_add(track.offset)
        };
        for source in track.timeline.items() {
            let pts = if delay < 0 {
                let Some(pts) = source
                    .pts
                    .checked_sub(Duration::from_micros(delay.unsigned_abs()))
                else {
                    continue;
                };
                pts
            } else {
                source
                    .pts
                    .saturating_add(Duration::from_micros(delay as u64))
            };
            all.push(DanmakuItem {
                id: all.len() as u64 + 1,
                pts,
                ..source.clone()
            });
        }
    }
    all.sort_by_key(|item| item.pts);
    all
}

#[test]
fn multi_track_windows_match_full_merge_for_offsets_ties_and_long_animations() {
    use crate::danmaku::{
        DEFAULT_STATIC_DURATION, DanmakuLayoutConfig, DanmakuViewport, mode7::parse_mode7_json,
        scroll_duration_for_viewport,
    };
    let (_, special, _) = parse_mode7_json(r#"[10,15,"0-1",60,"move",450,100]"#, 0).unwrap();
    let viewport = DanmakuViewport::new(1280, 720);
    let mut session = DanmakuSession::default();
    let mut ids = Vec::new();
    for track in 0..3 {
        let mut rows = Vec::new();
        for i in 0..180 {
            let mut row = item((i / 2) as f64, &format!("{track}-{i}"), DanmakuMode::Top);
            row.id = u64::MAX;
            if (i + track) % 13 == 0 {
                row.special = Some(special.clone());
                row.mode = DanmakuMode::Special;
            }
            rows.push(row);
        }
        let mut last = item(0.0, "last", DanmakuMode::Scroll);
        last.pts = Duration::MAX - Duration::from_secs(1);
        rows.push(last);
        let timeline = DanmakuTimeline::new(rows)
            .unwrap()
            .window(Duration::from_secs(track), Duration::MAX);
        ids.push(session.add_track(timeline, "track", DanmakuTrackSource::Json));
    }
    session
        .push_live_item(item(12.0, "live", DanmakuMode::Scroll))
        .unwrap();
    session.set_track_offset(ids[0], -1_000_000);
    session.set_track_offset(ids[1], 1_000_000);
    for offset in [i64::MIN, -999_999, 0, 1, 3_000_000, i64::MAX] {
        session.set_global_offset(offset);
        for enabled in [false, true] {
            session.set_track_enabled(ids[2], enabled);
            let source = session.layout_source();
            let merged = merged_rows(&session);
            assert_eq!(session.active_timeline().items(), merged);
            for speed in [0.2, 1.0, 4.0] {
                let config = DanmakuLayoutConfig {
                    scroll_speed_factor: speed,
                    ..DanmakuLayoutConfig::default()
                };
                let lookback =
                    scroll_duration_for_viewport(&config, viewport).max(DEFAULT_STATIC_DURATION);
                for start in [
                    Duration::ZERO,
                    Duration::from_micros(1),
                    Duration::from_secs(13),
                    Duration::from_secs(60),
                    Duration::from_secs(90),
                    Duration::from_micros(i64::MAX as u64),
                    Duration::MAX,
                ] {
                    let end = start.saturating_add(Duration::from_secs(8));
                    let selected = source.layout_window(start, end, &config, viewport);
                    let expected = merged.iter().filter(|item| {
                        item.pts <= end
                            && (item.pts >= start.saturating_sub(lookback)
                                || item.special.as_ref().is_some_and(|animation| {
                                    start.saturating_sub(item.pts).as_secs_f64()
                                        < animation.duration_seconds
                                }))
                    });
                    assert!(
                        selected.items().iter().eq(expected),
                        "offset={offset} enabled={enabled} start={start:?} speed={speed}"
                    );
                }
            }
        }
    }
}

#[test]
fn dense_single_track_windows_borrow_storage_and_snapshots_survive_edits() {
    use crate::danmaku::{DanmakuLayoutConfig, DanmakuViewport};
    let timeline = DanmakuTimeline::new(
        (0..120)
            .map(|i| {
                let mut row = item(i as f64, &format!("{i}"), DanmakuMode::Scroll);
                row.id = i + 1;
                row
            })
            .collect(),
    )
    .unwrap();
    let mut session = DanmakuSession::from_timeline(timeline.clone());
    let source = session.layout_source();
    session.set_global_offset(1_000_000);
    session.clear();
    let window = source.layout_window(
        Duration::from_secs(65),
        Duration::from_secs(70),
        &DanmakuLayoutConfig::default(),
        DanmakuViewport::new(1280, 720),
    );
    assert!(Arc::ptr_eq(&window.view.source, &timeline.view.source));
    assert!(window.len() < timeline.len());
    let last = window.items().last().unwrap();
    assert_eq!(last.id, 71);
    assert_eq!(last.pts, Duration::from_secs(70));
    assert!(session.active_timeline().is_empty());
}

const IMPORT_COUNT: usize = 50_000;

fn time_import(input: String) {
    use std::time::Instant;
    let start = Instant::now();
    let result = DanmakuTimeline::parse_auto(&input).unwrap();
    let elapsed = start.elapsed();
    assert_eq!(result.len(), IMPORT_COUNT);
    assert_eq!(result.items()[0].text, "测试 & Erika #0");
    assert_eq!(result.items()[IMPORT_COUNT - 1].id, IMPORT_COUNT as u64);
    assert_eq!(result.items()[10].pts, Duration::from_millis(10));
    eprintln!(
        "rows={} bytes={} import_us={}",
        result.len(),
        input.len(),
        elapsed.as_micros()
    );
}

#[test]
#[ignore = "measure timeline parsing and peak memory separately for XML"]
fn bench_danmaku_import_xml() {
    use std::fmt::Write;
    let mut input = String::from("<i>");
    for i in 0..IMPORT_COUNT {
        write!(
            input,
            r#"<d p="{}.{:03},1,25,16777215,1291190667,0,abc123,{}">测试 &amp; Erika #{i}</d>"#,
            i / 1000,
            i % 1000,
            i + 1
        )
        .unwrap();
    }
    input.push_str("</i>");
    time_import(input);
}

#[test]
#[ignore = "measure timeline parsing and peak memory separately for JSON"]
fn bench_danmaku_import_json() {
    use std::fmt::Write;
    let mut input = String::from(r#"{"comments":["#);
    for i in 0..IMPORT_COUNT {
        if i != 0 {
            input.push(',');
        }
        write!(input,r#"{{"time":{}.{:03},"type":1,"fontSize":25,"color":16777215,"date":1291190667,"user":"abc123","id":{},"content":"测试 & Erika #{i}"}}"#,i/1000,i%1000,i+1).unwrap();
    }
    input.push_str("]}");
    time_import(input);
}

#[test]
fn xml_reads_whitespace_quotes_entities_and_cdata_exactly_once() {
    let input = concat!(
        "\u{feff}<?xml version=\"1.0\"?><i>",
        "<!-- <d p=\"1\">ignored</d> -->",
        "<d\n type='x' p = ' 0.25, 5, 24, 255, 10, 0, hash, 45 '>",
        "one &amp;quot; &#35;&#x1F44B;<![CDATA[&lt; + <d>]]><!-- skipped --> &unknown;</d>",
        "<d p=\"0.3,7,25,1\"><![CDATA[[20,40,1,2,\"&amp;/nB\"]]]></d></i>"
    );
    let timeline = DanmakuTimeline::parse_auto(input).unwrap();
    assert_eq!(timeline.len(), 2);
    let a = &timeline.items()[0];
    assert_eq!(a.id, 45);
    assert_eq!(a.pts, Duration::from_millis(250));
    assert_eq!(a.mode, DanmakuMode::Top);
    assert_eq!(a.font_size, 24.0);
    assert_eq!(a.color, crate::danmaku::DanmakuColor::rgb_u8(0, 0, 255));
    assert_eq!(a.text, "one &quot; #👋&lt; + <d> &unknown;");
    assert_eq!(timeline.items()[1].text, "&amp;\nB");
}

#[test]
fn xml_fragments_drop_broken_rows_and_keep_later_comments() {
    let xml = r#"<d p='nan'>skip</d><d p='1,8'>script</d><d p='2,9'>BAS</d>
       <d pp="0">fake</d><d p="1">unfinished
       <d p="2">A & B</d><d p="3">hello</d><d p="4">partial"#;
    let rows = parse_bilibili_xml(xml).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].text, "A & B");
    assert_eq!(rows[0].id, 6);
    assert_eq!(rows[1].text, "hello");
}

#[test]
fn json_streams_aliases_skips_script_rows_and_preserves_fallback_ids() {
    let body = r#"[null,1,{"type":"8","text":"script"},{"y":9,"c":"BAS"},
        {"mode_code":8,"text":"script"},{"content":"  "},
        {"y":"5","time":4,"content":"later","text":"ignored","r":"rgb(1,2,3)"},
        {"t":1,"c":42,"id":"18446744073709551615","s":14,"mine":1}]"#;
    for input in [
        body.to_string(),
        format!("{{\"comments\":{body},\"items\":[{{\"text\":\"ignored\"}}]}}"),
        format!("{{\"items\":[],\"danmaku\":{body},\"metadata\":[1,2,{{}}]}}"),
        format!("{{\"items\":null,\"comments\":{body}}}"),
        format!("{{\"items\":false,\"danmaku\":{{\"info\":[]}},\"comments\":{body}}}"),
        format!("{{\"danmaku\":{body},\"items\":0}}"),
        format!("\u{feff}{{\"items\":{body}}}"),
    ] {
        let rows = DanmakuTimeline::from_json(&input).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            (rows.items()[0].id, rows.items()[0].text.as_str()),
            (u64::MAX, "42")
        );
        assert!(rows.items()[0].is_self);
        assert_eq!(rows.items()[0].font_size, 14.0);
        let later = &rows.items()[1];
        assert_eq!((later.id, later.text.as_str()), (7, "later"));
        assert_eq!(later.mode, DanmakuMode::Top);
        assert_eq!(later.color, crate::danmaku::DanmakuColor::rgb_u8(1, 2, 3));
    }
}

#[test]
fn json_import_reports_malformed_documents_without_partial_rows() {
    for invalid in ["[] true", r#"[{"text":"prefix"},"#, r#"{"comments":[{}"#] {
        assert!(matches!(
            DanmakuTimeline::from_json(invalid),
            Err(DanmakuError::Parse(_))
        ));
    }
    for invalid in [r#"{"comments":false}"#, "42", r#"{"nested":[]}"#] {
        assert!(matches!(
            DanmakuTimeline::from_json(invalid),
            Err(DanmakuError::InvalidField(_))
        ));
    }
    assert!(matches!(
        DanmakuTimeline::from_json_lines("{\"text\":\"a\"}\n\n{"),
        Err(DanmakuError::Parse(error)) if error.contains("line 3")
    ));
}
