use super::*;
use crate::danmaku::{
    DanmakuLayoutConfig, DanmakuPresentation, DanmakuTextRasterizer, DanmakuTimeline,
    DanmakuViewport, DfmLayoutEngine, GlyphCacheKey, RasterizedGlyph, rasterize_font_glyph,
};
use std::time::Duration;

fn turn(degrees: f32) -> Rotation {
    Rotation::new(degrees.to_radians())
}

fn close(a: f32, b: f32) {
    assert!((a - b).abs() < 0.001, "{a} vs {b}");
}

fn bitmap() -> Arc<ColorBitmap> {
    Arc::new(ColorBitmap {
        width: 2,
        height: 3,
        left: 0.25,
        em_width: 0.5,
        em_height: 0.75,
        advance: 1.0,
        rgba: [10u8, 20, 30, 40, 50, 60]
            .into_iter()
            .flat_map(|r| [r, 0, 0, r])
            .collect(),
    })
}

#[test]
fn right_angles_preserve_premultiplied_pixels_and_full_turns_share_the_source() {
    let original = bitmap();
    let (same, _) = turn(360.0).picture(original.clone()).unwrap();
    assert!(Arc::ptr_eq(&same, &original));
    assert_eq!(turn(-90.0), turn(270.0));
    assert_eq!(std::mem::size_of::<GlyphCacheKey>(), 16);
    let (cw, top) = turn(90.0).picture(original.clone()).unwrap();
    assert_eq!((cw.width, cw.height), (3, 2));
    assert_eq!((cw.left, top), (-0.375, 0.25));
    assert_eq!((cw.em_width, cw.em_height), (0.75, 0.5));
    let reds = cw.rgba.chunks_exact(4).map(|p| p[0]).collect::<Vec<_>>();
    assert_eq!(reds, [50, 30, 10, 60, 40, 20]);
    let (angled, _) = turn(-37.5).picture(original).unwrap();
    assert!(
        angled
            .rgba
            .chunks_exact(4)
            .all(|p| p[0] == p[3] && p[1] == 0 && p[2] == 0)
    );
    assert!(angled.rgba.iter().any(|v| *v > 0));
}

#[test]
fn vector_outlines_turn_before_rasterization_and_keep_their_advance() {
    let rasterizer = DanmakuTextRasterizer::default();
    let face = rasterizer.resolve_font('L').unwrap();
    let key = GlyphCacheKey::new(face.id, 'L', 48.0, 2.0, true);
    let a = rasterize_font_glyph(&face.font, key);
    let b = rasterize_font_glyph(
        &face.font,
        GlyphCacheKey {
            rotation: turn(90.0),
            ..key
        },
    );
    assert_eq!(a.advance, b.advance);
    assert_eq!((a.width, a.height), (b.height, b.width));
    assert!(a.has_bitmap() && b.has_bitmap());
    close(
        b.offset_x,
        -a.offset_y - a.height as f32 / key.raster_scale(),
    );
    close(b.offset_y, a.offset_x);
    for (before, after) in [
        (&a.fill_alpha, &b.fill_alpha),
        (&a.outline_alpha, &b.outline_alpha),
    ] {
        let mut diff = 0u64;
        let mut total = 0u64;
        for (i, &v) in before.iter().enumerate() {
            let row = i / a.stride;
            let col = i % a.stride;
            let actual = after[col * b.stride + b.stride - 1 - row];
            diff += u64::from(actual.abs_diff(v));
            total += u64::from(v);
        }
        assert!(
            total > 0 && diff * 100 < total,
            "difference {diff} of {total}"
        );
    }
}

#[test]
fn rotation_uses_the_comment_origin_and_separate_glyph_and_text_cache_keys() {
    let xml=[0,90,360,-270].map(|angle|format!(
        r#"<d p="0,7,25,16777215,1291190667,0,x,7">[250,100,1,5,"LL/nL",{angle},0,250,100]</d>"#
    )).concat();
    let timeline = DanmakuTimeline::from_bilibili_xml(&xml).unwrap();
    let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
    let prepared = engine.prepare(DanmakuViewport::new(545, 388), 1);
    let items = prepared.items();
    assert_eq!(items.len(), 4);
    let layouts = items.iter().map(|i| &i.text_layout).collect::<Vec<_>>();
    assert!(Arc::ptr_eq(layouts[0], layouts[2]));
    assert!(Arc::ptr_eq(layouts[1], layouts[3]));
    assert!(!Arc::ptr_eq(layouts[0], layouts[1]));
    assert!(!Arc::ptr_eq(
        &layouts[0].glyphs[0].glyph,
        &layouts[1].glyphs[0].glyph
    ));
    let frame = prepared.frame_layout(Duration::from_secs(1), 1);
    for scale in [1.0, 1.5] {
        let plan = prepared.render_plan_scaled(&frame, scale);
        assert_eq!(plan.items.len(), 12);
        for i in 0..3 {
            let [x, y, w, h] = plan.items[i].rect;
            let [u, v, width, height] = plan.items[i + 3].rect;
            close(u, 250.0 - (y - 100.0) - h);
            close(v, 100.0 + (x - 250.0));
            close(width, h);
            close(height, w);
        }
    }
}

#[test]
fn animated_picture_and_self_border_match_full_rebuild_through_fades() {
    let timeline = DanmakuTimeline::from_json(
        r#"[
        {"time":0,"type":7,"is_me":true,"content":[200,100,"0-1",3,"*",90,0,220,120,1500,500]},
        {"time":0.1,"type":7,"content":[10,20,"1-0",3,"*",0,0,30,40]},
        {"time":0.2,"content":"next"}
    ]"#,
    )
    .unwrap();
    let viewport = DanmakuViewport::new(545, 388);
    let mut engine = DfmLayoutEngine::new(timeline, DanmakuLayoutConfig::default());
    let seed = engine.prepare(viewport, 1);
    let keys: Vec<_> = seed.items()[..2]
        .iter()
        .map(|i| i.text_layout.glyphs[0].glyph.key)
        .collect();
    {
        let mut cache = engine.rasterizer.glyph_cache.lock().unwrap();
        *cache = super::super::GlyphCache::new();
        for key in keys {
            cache.insert(&RasterizedGlyph::picture(key, bitmap()));
        }
    }
    engine.rasterizer.text_layout_cache.lock().unwrap().clear();
    let prepared = Arc::new(engine.prepare(viewport, 1));
    let mut cache = DanmakuPresentation::default();
    for t in [0, 200, 400, 900, 1400, 1800, 0, 1, 2999, 3000, 3200, 500] {
        let time = Duration::from_millis(t);
        let plan = cache.refresh(&prepared, time, 1, prepared.font_size(), None);
        let frame = prepared.frame_layout(time, 1);
        assert_eq!(plan, &prepared.render_plan_scaled(&frame, 1.0));
        if (200..3000).contains(&t) {
            assert_eq!(plan.color_glyphs.len(), 2);
            let pic = plan.color_glyphs[0].rect;
            let plain = plan.color_glyphs[1].rect;
            let a = &frame.items[0];
            let b = &frame.items[1];
            close(pic[0], a.x - (plain[1] - b.y) - plain[3]);
            close(pic[1], a.y + (plain[0] - b.x));
            close(pic[2], plain[3]);
            close(pic[3], plain[2]);
            assert_ne!(plan.color_glyphs[0].tex_rect, plan.color_glyphs[1].tex_rect);
            assert!(plan.items[0].rect[0] < pic[0]);
            close(plan.items[0].color_rgba[3], a.opacity);
            close(plan.color_glyphs[0].opacity, a.opacity);
        }
    }
}
