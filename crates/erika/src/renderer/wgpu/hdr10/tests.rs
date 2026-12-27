use std::sync::Arc;
use std::time::Duration;

use super::super::*;
use crate::TransferFunction;
use crate::danmaku::{DanmakuGlyphInstance, DanmakuViewport};
use crate::overlay::OverlayViewport;
use crate::renderer::gamut::pack_rgba16f;
use crate::renderer::pipeline::pq_code_from_nits;
use crate::subtitle::SubtitleBitmapPlane;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgb10a2Unorm;

fn upload(
    renderer: &mut WgpuRenderer,
    width: u32,
    height: u32,
    values: &[[f32; 3]],
    transfer: TransferFunction,
) {
    let source = SourceColorState::new(ColorPrimaries::Bt2020, transfer);
    let pipeline = VideoRenderPipeline::new(source, OutputDescription::hdr10().target);
    let texture = renderer.create_plane_texture(
        "hdr10",
        width,
        height,
        wgpu::TextureFormat::Rgba16Float,
        &pack_rgba16f(values, 1.0),
        width * 8,
    );
    renderer
        .upload_converted_rgb_texture(
            texture,
            width,
            height,
            VideoUniforms::from_pipeline(&pipeline, false, false),
            Some(source),
        )
        .unwrap();
}

fn present(
    renderer: &mut WgpuRenderer,
    width: u32,
    height: u32,
    overlay: Option<&OverlayFrame>,
    danmaku: Option<&DanmakuRenderPlan>,
) -> Vec<[u16; 3]> {
    let output = OutputDescription::hdr10();
    renderer
        .prepare_surface_draw(
            FORMAT,
            width,
            height,
            output,
            overlay.is_some() || danmaku.is_some(),
        )
        .unwrap();
    let target = renderer.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hdr10-test"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    renderer
        .draw_current_video(
            &view,
            width,
            height,
            overlay.map(subtitles::Input::borrowed),
            danmaku,
            output,
        )
        .unwrap();
    // Both RGBA8 and RGB10A2 occupy four bytes per texel.
    renderer
        .read_packed_output(&target)
        .unwrap()
        .chunks_exact(4)
        .map(|b| {
            let word = u32::from_le_bytes(b.try_into().unwrap());
            assert_eq!(word >> 30, 3);
            std::array::from_fn(|c| ((word >> (c * 10)) & 1023) as u16)
        })
        .collect()
}

fn assert_nits(actual: [u16; 3], nits: [f32; 3]) {
    let expected = nits.map(|v| (pq_code_from_nits(v) * 1023.).round() as u16);
    for i in 0..3 {
        assert!(
            actual[i].abs_diff(expected[i]) <= 2,
            "{actual:?} vs {expected:?} at {nits:?} nits"
        );
    }
}

#[test]
fn pq_ramp_keeps_all_ten_bits_without_intermediate_scene() {
    let mut renderer = WgpuRenderer::new().unwrap();
    let ramp: Vec<_> = (0..1024)
        .map(|i| {
            let x = i as f32 / 1023.;
            [x, 1. - x, x]
        })
        .collect();
    upload(&mut renderer, 1024, 1, &ramp, TransferFunction::Pq);
    let pixels = present(&mut renderer, 1024, 1, None, None);
    for (i, pixel) in pixels.into_iter().enumerate() {
        let x = i as u16;
        assert_eq!(pixel, [x, 1023 - x, x]);
    }
    assert_eq!(renderer.stats.tonemap_passes, 0);
    assert!(renderer.hdr10_scene.is_none());
    assert!(renderer.tone_map_cache.plane.is_none());
    // Capturing a PQ presentation still returns a tone-mapped SDR frame.
    let capture = renderer.render_current_offscreen(None).unwrap().unwrap();
    assert_eq!((capture.width, capture.height), (1024, 1));
    assert_eq!(renderer.stats.tonemap_passes, 1);
    assert_eq!(
        present(&mut renderer, 1024, 1, None, None)[512],
        [512, 511, 512]
    );
}

#[test]
fn hlg_white_maps_to_absolute_pq_without_sdr_tone_mapping() {
    let mut renderer = WgpuRenderer::new().unwrap();
    upload(
        &mut renderer,
        3,
        1,
        &[[0.; 3], [0.75; 3], [1.; 3]],
        TransferFunction::Hlg,
    );
    let pixels = present(&mut renderer, 3, 1, None, None);
    assert_nits(pixels[0], [0.; 3]);
    assert_nits(pixels[1], [203.; 3]);
    assert_nits(pixels[2], [1000.; 3]);
    assert_eq!(renderer.stats.tonemap_passes, 0);
}

#[test]
fn subtitles_and_danmaku_blend_in_linear_bt2020_then_encode_once() {
    let mut renderer = WgpuRenderer::new().unwrap();
    let white = pq_code_from_nits(1000.);
    upload(&mut renderer, 8, 4, &[[white; 3]; 32], TransferFunction::Pq);
    let direct = present(&mut renderer, 8, 4, None, None);
    assert_nits(direct[1], [1000.; 3]);
    let subtitles = OverlayFrame {
        pts: Duration::ZERO,
        viewport: OverlayViewport::new(8, 4),
        subtitle_changed: true,
        subtitle_planes: vec![
            SubtitleBitmapPlane::new(0, 0, 2, 2, [255, 255, 255, 255].repeat(4)),
            SubtitleBitmapPlane::new(2, 0, 2, 2, [0, 0, 0, 128].repeat(4)),
            SubtitleBitmapPlane::new(4, 0, 2, 2, [255, 0, 0, 255].repeat(4)),
        ],
        subtitle_alpha_planes: vec![],
    };
    let mut plan = DanmakuRenderPlan::empty(Duration::ZERO, 1, DanmakuViewport::new(8, 4));
    plan.atlas = Some(Arc::new(DanmakuGlyphAtlas {
        width: 1,
        height: 1,
        stride: 1,
        fill_alpha: vec![255],
        outline_alpha: vec![0],
        version: 1,
        update: None,
    }));
    plan.items.push(DanmakuGlyphInstance {
        item_id: 1,
        rect: [6., 0., 1., 1.],
        tex_rect: [0., 0., 1., 1.],
        color_rgba: [0., 1., 0., 1.],
        outline_rgba: [0.; 4],
        shadow_rgba: [0.; 4],
        shadow_offset: [0.; 2],
    });
    let pixels = present(&mut renderer, 8, 4, Some(&subtitles), Some(&plan));
    assert_nits(pixels[0], [203.; 3]);
    // Half black over 1000 nits is ~498 nits. Blending encoded PQ would
    // instead produce a very dark subtitle region.
    assert_nits(pixels[2], [1000. * 127. / 255.; 3]);
    let to_target = VideoRenderPipeline::new(
        SourceColorState::new(ColorPrimaries::Bt709, TransferFunction::Srgb),
        OutputDescription::hdr10().target,
    )
    .gamut_matrix();
    assert_nits(pixels[4], to_target.mul_vec([203., 0., 0.]));
    assert_nits(pixels[6], to_target.mul_vec([0., 203., 0.]));
    assert_nits(pixels[7], [1000.; 3]);
    let scene = renderer.hdr10_scene.as_ref().unwrap().view.clone();
    assert_eq!(present(&mut renderer, 8, 4, None, None), direct);
    assert_eq!(
        present(&mut renderer, 8, 4, Some(&subtitles), Some(&plan)),
        pixels
    );
    assert_eq!(renderer.hdr10_scene.as_ref().unwrap().view, scene);
    renderer.clear_current_frame().unwrap();
    assert!(renderer.hdr10_scene.is_none());
}

#[test]
fn hdr10_post_processing_respects_hook_order() {
    let mut renderer = WgpuRenderer::new().unwrap();
    upload(&mut renderer, 4, 2, &[[0.; 3]; 8], TransferFunction::Pq);
    let subtitle = OverlayFrame {
        pts: Duration::ZERO,
        viewport: OverlayViewport::new(4, 2),
        subtitle_changed: true,
        subtitle_planes: vec![SubtitleBitmapPlane::new(
            0,
            0,
            2,
            2,
            [255, 255, 255, 255].repeat(4),
        )],
        subtitle_alpha_planes: vec![],
    };
    for (hook, white) in [("MAIN", 203.), ("OUTPUT", 0.)] {
        let shader = PostProcessShader::parse_str(
            "black",
            &format!(
                "//!HOOK {hook}\n//!BIND HOOKED\nvec4 hook() {{return vec4(0.0,0.0,0.0,1.0);}}"
            ),
        )
        .unwrap();
        renderer.set_post_process_shader(Some(Arc::new(shader)));
        let pixels = present(&mut renderer, 4, 2, Some(&subtitle), None);
        assert_nits(pixels[0], [white; 3]);
        assert_nits(pixels[3], [0.; 3]);
    }
}

#[test]
fn format_failure_or_oversize_scene_keeps_the_device_usable_for_sdr() {
    let mut renderer = WgpuRenderer::new().unwrap();
    upload(
        &mut renderer,
        2,
        1,
        &[[0.; 3], [1.; 3]],
        TransferFunction::Pq,
    );
    renderer.ensure_overlay_pipeline(OFFSCREEN_FORMAT).unwrap();
    let reference = renderer.render_current_offscreen(None).unwrap().unwrap();
    // Depth-only formats may never be bound as the fragment color target.
    let invalid = wgpu::TextureFormat::Depth32Float;
    assert!(renderer.ensure_video_pipeline(invalid).is_err());
    assert!(renderer.ensure_overlay_pipeline(invalid).is_err());
    assert_eq!(
        renderer.video_pipeline.as_ref().unwrap().format,
        OFFSCREEN_FORMAT
    );
    assert_eq!(
        renderer.overlay_pipeline.as_ref().unwrap().format,
        OFFSCREEN_FORMAT
    );
    let too_wide = renderer.device.limits().max_texture_dimension_2d + 1;
    assert!(
        renderer
            .prepare_surface_draw(FORMAT, too_wide, 1, OutputDescription::hdr10(), true)
            .is_err()
    );
    assert!(renderer.hdr10_scene.is_none());
    let fallback = renderer.render_current_offscreen(None).unwrap().unwrap();
    assert_eq!(reference, fallback);
    assert_eq!(
        present(&mut renderer, 2, 1, None, None),
        [[0; 3], [1023; 3]]
    );
}
