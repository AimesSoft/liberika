use crate::danmaku::{
    DanmakuLayoutConfig, DanmakuPresentation, DanmakuSession, DanmakuTimeline, DanmakuTrackSource,
    DanmakuViewport, DfmLayoutEngine, DfmPreparedLayout,
};
use std::{sync::Arc, time::Duration};

fn xml(at: &str, payload: &str) -> String {
    format!(r#"<d p="{at},7,25,16777215,1291190667,0,x,7">{payload}</d>"#)
}

fn layout(at: &str, payload: &str, width: u32, height: u32) -> DfmPreparedLayout {
    let timeline = DanmakuTimeline::from_bilibili_xml(&xml(at, payload)).unwrap();
    DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default())
        .prepare(DanmakuViewport::new(width, height), 1)
}

fn check(layout: &DfmPreparedLayout, ms: u64, expected: [f32; 3]) {
    let frame = layout.frame_layout(Duration::from_millis(ms), 1);
    assert_eq!(frame.items.len(), 1);
    let item = &frame.items[0];
    let point = [item.x, item.y, item.opacity];
    for (a, b) in point.into_iter().zip(expected) {
        assert!(
            (a - b).abs() < 1e-4,
            "{point:?} at {ms} ms, wanted {expected:?}"
        );
    }
}

#[test]
fn movement_delay_and_duration_leave_the_opacity_clock_running() {
    let plain = layout(
        "0",
        r#"[10,20,"0.2-1.0",4,"move",0,0,110,220,"1000",500]"#,
        545,
        388,
    );
    check(&plain, 0, [10.0, 20.0, 0.2]);
    check(&plain, 500, [10.0, 20.0, 0.3]);
    check(&plain, 1000, [60.0, 120.0, 0.4]);
    check(&plain, 1500, [110.0, 220.0, 0.5]);
    check(&plain, 3500, [110.0, 220.0, 0.9]);
    assert!(
        plain
            .frame_layout(Duration::from_secs(4), 1)
            .items
            .is_empty()
    );

    let ease = layout(
        "0",
        r#"[10,20,1,4,"ease",0,0,110,220,1000,500,true,"","0"]"#,
        545,
        388,
    );
    check(&ease, 1000, [85.0, 170.0, 1.0]);
    let fallback = layout(
        "0",
        r#"[10,20,1,4,"fallback",0,0,110,220,"inf",-1]"#,
        545,
        388,
    );
    check(&fallback, 1000, [35.0, 70.0, 1.0]);
}

#[test]
fn fractional_timestamps_keep_the_jump_and_exclusive_end_exact() {
    let prepared = layout(
        "49.5001",
        r#"[10,20,1,2.0002,"jump",0,0,90,20,0,300]"#,
        545,
        388,
    );
    let x = |ns| {
        prepared
            .frame_layout(Duration::from_nanos(ns), 1)
            .items
            .first()
            .map(|row| row.x)
    };
    assert_eq!(x(49_500_099_999), None);
    assert_eq!(x(49_500_100_000), Some(10.0));
    assert_eq!(x(49_800_099_999), Some(10.0));
    assert_eq!(x(49_800_100_000), Some(90.0));
    assert_eq!(x(51_500_299_999), Some(90.0));
    assert_eq!(x(51_500_300_000), None);
}

#[test]
fn path_speed_follows_display_distance_and_survives_non_linear_seeks() {
    let payload = r#"[3,9,"1-0",5,"path/nrow",0,0,32,42,4000,500,true,"","0","M10,20L110,20L110,20L110,320"]"#;
    let prepared = Arc::new(layout("0", payload, 545, 388));
    check(&prepared, 0, [10.0, 20.0, 1.0]);
    check(&prepared, 1500, [110.0, 20.0, 0.7]);
    check(&prepared, 3000, [110.0, 170.0, 0.4]);
    check(&prepared, 4600, [110.0, 320.0, 0.08]);

    let wide = layout("0", payload, 1090, 388);
    check(&wide, 1500, [145.0, 20.0, 0.7]);
    check(&wide, 2100, [220.0, 20.0, 0.58]);
    let mut cache = DanmakuPresentation::default();
    for time in [3000, 1499, 1500, 1501, 3000, 5000, 4600, 0] {
        let at = Duration::from_millis(time);
        let frame = prepared.frame_layout(at, 3);
        let plan = prepared.render_plan_scaled(&frame, 1.25);
        let actual = cache.refresh(&prepared, at, 3, prepared.font_size() * 1.25, None);
        assert_eq!(actual, &plan);
    }
}

#[test]
fn normalized_paths_and_malformed_optional_data_do_not_poison_the_frame() {
    let normalized = layout(
        "0",
        r#"[30,30,1,4,"fraction",0,0,50,50,2000,0,true,"",1,"M0.1 0.5 L 0.3,0.5 L 0.3,0.9"]"#,
        800,
        400,
    );
    check(&normalized, 1000, [240.0, 200.0, 1.0]);
    for path in [
        "",
        "M0,0L0,0",
        "M10,10L11,12L",
        "M100,20LNaN,55",
        "M10,20L1e100,30",
    ] {
        let payload = format!(r#"[10,20,1,4,"fallback",0,0,110,20,2000,0,true,"",1,"{path}"]"#);
        check(&layout("0", &payload, 545, 388), 1000, [60.0, 20.0, 1.0]);
    }
    let huge = layout("0", r#"["1e308",20,1,4,"invalid"]"#, 1090, 388);
    assert!(huge.items().is_empty());
    check(
        &layout("0", r#"[10,-1,1,4,"clipped"]"#, 545, 388),
        0,
        [10.0, -1.0, 1.0],
    );
}

#[test]
fn json_values_and_encoded_arrays_keep_the_same_motion() {
    let payload = r#"[10,20,1,4,"line/nrow",0,0,110,20,2000,200,true,"",1,"M10,20L20,30"]"#;
    let nested = format!(r#"[{{"mode":7,"c":{payload}}}]"#);
    let encoded = serde_json::json!({"type":"7","content":payload}).to_string();
    let a = DanmakuTimeline::from_json(&nested).unwrap();
    let b = DanmakuTimeline::from_json_lines(&encoded).unwrap();
    assert_eq!(a, b);
    assert_eq!(b.items()[0].text, "line\nrow");
    assert_eq!(
        b.special_motion(0).unwrap().path,
        [[10.0, 20.0], [20.0, 30.0]]
    );
    assert_ne!(a, DanmakuTimeline::new(a.items().to_vec()).unwrap());
    assert_eq!(a.special_motion(usize::MAX), None);
}

fn delayed(time: &str, text: &str, delay: u64) -> String {
    xml(
        time,
        &format!(r#"[10,20,1,50,"{text}",0,0,110,20,2000,{delay}]"#),
    )
}

fn delays(timeline: &DanmakuTimeline) -> Vec<(&str, Option<u128>)> {
    timeline
        .items()
        .iter()
        .enumerate()
        .map(|(i, row)| {
            (
                row.text.as_str(),
                timeline.special_motion(i).map(|m| m.delay.as_millis()),
            )
        })
        .collect()
}

#[test]
fn motion_belongs_to_the_source_row_across_ties_edits_and_track_merges() {
    let first = DanmakuTimeline::from_bilibili_xml(
        &[
            delayed("2", "a", 300),
            delayed("1", "early", 100),
            delayed("2", "b", 400),
        ]
        .concat(),
    )
    .unwrap();
    let second = DanmakuTimeline::from_bilibili_xml(
        &[delayed("2", "c", 500), delayed("1", "d", 200)].concat(),
    )
    .unwrap();
    assert!(
        first
            .items()
            .iter()
            .chain(second.items())
            .all(|i| i.id == 7)
    );
    let mut web = DanmakuTimeline::default();
    web.append_layout_track(first.clone());
    web.append_layout_track(second.clone());
    let mut session = DanmakuSession::default();
    session.add_track(first.clone(), "first", DanmakuTrackSource::Manual);
    let other = session.add_track(second, "second", DanmakuTrackSource::Manual);
    assert_eq!(&web, session.active_timeline());
    assert_eq!(
        delays(&web),
        [
            ("early", Some(100)),
            ("d", Some(200)),
            ("a", Some(300)),
            ("b", Some(400)),
            ("c", Some(500)),
        ]
    );
    let mut view = web.window(Duration::from_secs(2), Duration::MAX);
    let snapshot = view.clone();
    // Pushing a plain item from a legacy API does not copy the extra motion.
    view.push(first.items()[0].clone()).unwrap();
    view.extend([first.items()[0].clone()]).unwrap();
    assert_eq!(
        delays(&view),
        [
            ("early", None),
            ("early", None),
            ("a", Some(300)),
            ("b", Some(400)),
            ("c", Some(500)),
        ]
    );
    assert_eq!(delays(&snapshot), delays(&web)[2..]);
    session.set_track_offset(other, -1_500_000);
    assert_eq!(
        delays(session.active_timeline()),
        [
            ("c", Some(500)),
            ("early", Some(100)),
            ("a", Some(300)),
            ("b", Some(400)),
        ]
    );
}

#[test]
fn sparse_lookback_retains_motion_on_both_sides_of_a_gap() {
    let xml = [
        delayed("1", "long", 2000),
        r#"<d p="3,1,25,16777215,1291190667,0,x,7">expired</d>"#.to_string(),
        delayed("29", "recent", 1000),
    ]
    .concat();
    let timeline = DanmakuTimeline::from_bilibili_xml(&xml).unwrap();
    let viewport = DanmakuViewport::new(545, 388);
    let config = DanmakuLayoutConfig::default();
    let start = Duration::from_secs(30);
    let window = timeline.layout_window(start, start, &config, viewport);
    let mut session = DanmakuSession::default();
    session.add_track(timeline, "single", DanmakuTrackSource::Manual);
    let merged = session
        .layout_source()
        .layout_window(start, start, &config, viewport);
    assert_eq!(
        delays(&window),
        [("long", Some(2000)), ("recent", Some(1000))]
    );
    assert_eq!(delays(&merged), delays(&window));
    let layout = DfmLayoutEngine::new(merged, config).prepare(viewport, 1);
    let frame = layout.frame_layout(start, 1);
    assert_eq!(frame.items.len(), 2);
    assert_eq!((frame.items[0].x, frame.items[1].x), (110.0, 10.0));
}

#[test]
#[ignore = "measure the cost of animated comments preceding a stable scroll window"]
fn bench_danmaku_animated_prefix() {
    use std::{fmt::Write, hint::black_box, time::Instant};
    for animated in [false, true] {
        let mut xml = if animated {
            xml(
                "0",
                r#"[50,30,"1-0.2",5,"path/nrow",0,0,200,30,4000,200,true,"",1,"M50,30L110,20L110,320"]"#,
            )
        } else {
            String::new()
        };
        for i in 0..128 {
            write!(
                &mut xml,
                r#"<d p="0.1,1,25,16777215,1291190667,0,x,{}">Erika comments #{i}</d>"#,
                i + 100
            )
            .unwrap();
        }
        let timeline = DanmakuTimeline::from_bilibili_xml(&xml).unwrap();
        let mut engine = DfmLayoutEngine::new(
            timeline,
            DanmakuLayoutConfig {
                allow_stacking: true,
                ..Default::default()
            },
        );
        let viewport = DanmakuViewport::new(1920, 1080);
        let prepared = Arc::new(engine.prepare(viewport, 1));
        let mut cache = DanmakuPresentation::default();
        let mut draw = |ms| {
            let t = Duration::from_millis(ms);
            let plan = cache.refresh(&prepared, t, 1, prepared.font_size(), None);
            black_box(plan).items.len()
        };
        let glyphs = draw(300);
        assert!(glyphs >= 1000);
        let start = Instant::now();
        for i in 0..4096 {
            assert_eq!(draw(300 + i % 3000), glyphs);
        }
        eprintln!(
            "animated={animated} glyphs={glyphs} ns={}",
            start.elapsed().as_nanos() / 4096
        );
    }
}
