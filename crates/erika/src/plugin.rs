//! The JavaScript plugin interface for players built on this crate: the
//! `erika_plugin` crate, with its comments read from and made into danmaku
//! timelines.

pub use erika_plugin::*;

use crate::danmaku::{
    DanmakuColor, DanmakuItem, DanmakuMode, DanmakuTimeline, LIVE_SOURCE_FONT_SIZE, item_duration,
};

/// A comment as plugins see it, of a timeline's item.
pub fn comment(item: &DanmakuItem) -> Comment {
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    Comment {
        time: item.pts.as_secs_f64(),
        content: item.text.clone(),
        kind: match item.mode {
            DanmakuMode::Top => CommentKind::Top,
            DanmakuMode::Bottom => CommentKind::Bottom,
            _ => CommentKind::Scroll,
        },
        color: [
            channel(item.color.red),
            channel(item.color.green),
            channel(item.color.blue),
        ],
        is_me: item.is_self,
    }
}

/// The comments of `timeline`, in its order.
pub fn comments(timeline: &DanmakuTimeline) -> Vec<Comment> {
    timeline.items().iter().map(comment).collect()
}

/// A timeline of `comments`, as the danmaku JSON reader makes it.
pub fn timeline(comments: &[Comment]) -> crate::danmaku::Result<DanmakuTimeline> {
    // Plugins already return typed comments. Convert them directly and keep
    // the JSON reader's source ordinals even when it would skip an empty row.
    let mut timeline = DanmakuTimeline::default();
    timeline.extend(comments.iter().enumerate().filter_map(|(index, comment)| {
        // Non-finite values used to serialize to null, which defaults to zero.
        let time = if comment.time.is_finite() {
            comment.time
        } else {
            0.0
        };
        let [r, g, b] = comment.color;
        Some(DanmakuItem {
            id: index as u64 + 1,
            pts: item_duration(time)?,
            text: comment.content.clone(),
            mode: match comment.kind {
                CommentKind::Scroll => DanmakuMode::Scroll,
                CommentKind::Top => DanmakuMode::Top,
                CommentKind::Bottom => DanmakuMode::Bottom,
            },
            color: DanmakuColor::rgb_u8(r, g, b),
            font_size: LIVE_SOURCE_FONT_SIZE,
            is_self: comment.is_me,
            opacity: 1.0,
            special: None,
        })
    }))?;
    Ok(timeline)
}

/// The comments of `timeline` `list` lets through.
pub fn filter(list: &BlockList, timeline: &DanmakuTimeline) -> DanmakuTimeline {
    if list.is_empty() {
        return timeline.clone();
    }
    timeline.filtered(|item| !list.blocks(&item.text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_round_trip_through_a_timeline() {
        let comments = vec![
            Comment {
                time: 1.5,
                content: "第一".into(),
                kind: CommentKind::Scroll,
                color: [255, 255, 255],
                is_me: false,
            },
            Comment {
                time: 2.0,
                content: "我的".into(),
                kind: CommentKind::Bottom,
                color: [0, 128, 255],
                is_me: true,
            },
        ];
        let timeline = timeline(&comments).unwrap();
        assert_eq!(super::comments(&timeline), comments);
        let hidden = filter(&BlockList::new(["我的"]), &timeline);
        assert_eq!(super::comments(&hidden), comments[..1].to_vec());
    }

    #[test]
    fn filtered_views_keep_animation_metadata_for_retained_rows() {
        let timeline = DanmakuTimeline::from_bilibili_xml(
            r#"
            <d p="0,7">[10,20,1,3,"outside",0,0,40,20,1000,100]</d>
            <d p="1,7">[10,20,1,3,"first",0,0,40,20,1000,200]</d>
            <d p="1,1">blocked</d>
            <d p="2,7">[10,20,1,3,"last",0,0,40,20,1000,300]</d>"#,
        )
        .unwrap();
        let view = timeline.window(std::time::Duration::from_secs(1), std::time::Duration::MAX);
        let result = filter(&BlockList::new(["blocked"]), &view);
        assert_eq!(result.len(), 2);
        assert_eq!(result.special_motion(0), timeline.special_motion(1));
        assert_eq!(result.special_motion(1), timeline.special_motion(3));
        let all = filter(&BlockList::new(["missing"]), &view);
        assert_eq!(all, view);
        assert!(std::ptr::eq(all.items(), view.items()));
    }

    #[test]
    fn plugin_input_matches_json_time_and_id_normalization() {
        let comments = [-0.5, f64::NAN, 3.25, 0.0, 1.0, f64::MAX]
            .into_iter()
            .enumerate()
            .map(|(i, time)| Comment {
                time,
                content: if i == 3 {
                    "   ".into()
                } else {
                    format!("item {i}")
                },
                color: [17, 99, 201],
                kind: CommentKind::Top,
                is_me: true,
            })
            .collect::<Vec<_>>();
        let reference = DanmakuTimeline::from_json(&comments_json(&comments).to_string()).unwrap();
        assert_eq!(timeline(&comments).unwrap(), reference);
    }

    #[test]
    #[ignore = "measure importing comments already returned by a plugin"]
    fn bench_danmaku_plugin_import() {
        let comments = (0..50_000)
            .map(|i| Comment {
                time: f64::from(i) / 1000.0,
                content: format!("测试 & Erika #{i}"),
                kind: CommentKind::Scroll,
                color: [255; 3],
                is_me: false,
            })
            .collect::<Vec<_>>();
        let start = std::time::Instant::now();
        let result = timeline(&comments).unwrap();
        let elapsed = start.elapsed();
        assert_eq!(result.len(), comments.len());
        assert_eq!(result.items().last().unwrap().id, 50_000);
        eprintln!("rows={} import_us={}", result.len(), elapsed.as_micros());
    }
}
