use super::*;
use crate::core::SurfaceMetrics;
use std::mem::MaybeUninit;
use std::time::Duration;

#[test]
fn checked_extent_includes_row_padding_and_allocation_limits() {
    let mut limits = wgpu::Limits {
        max_texture_dimension_2d: 128,
        max_buffer_size: 1536,
        ..Default::default()
    };
    let layout = Layout::checked(65, 3, &limits).unwrap();
    assert_eq!(layout.pitch, 512);
    assert_eq!(layout.buffer_size, 1536);
    for (width, height) in [(0, 1), (1, 0), (129, 1), (65, 4), (u32::MAX, 2)] {
        assert!(Layout::checked(width, height, &limits).is_err());
    }
    limits.max_buffer_size = 1535;
    assert!(Layout::checked(65, 3, &limits).is_err());
    limits.max_texture_dimension_2d = u32::MAX;
    limits.max_buffer_size = u64::MAX;
    assert!(Layout::checked(u32::MAX / 4, 1, &limits).is_err());
    assert!(Layout::checked(u32::MAX, u32::MAX, &limits).is_err());
}

fn upload(renderer: &mut WgpuRenderer, y: u8) {
    let uniforms = VideoUniforms::from_pipeline(&VideoRenderPipeline::sdr_default(), false, false);
    renderer
        .upload_nv12(4, 4, &[y; 16], &[128; 8], uniforms)
        .unwrap();
}

fn render(renderer: &mut WgpuRenderer) {
    let context = RenderFrameContext::new(Duration::ZERO, 1);
    assert!(renderer.render_with_subtitles(context, None).unwrap());
}

#[test]
fn rejected_dimensions_leave_the_previous_frame_intact() {
    let mut renderer = WgpuRenderer::new().unwrap();
    upload(&mut renderer, 235);
    let first = renderer.render_current_offscreen(None).unwrap().unwrap();
    let stats = renderer.stats();
    for (w, h) in [(0, 1), (1, 0), (u32::MAX, 1), (u32::MAX, u32::MAX)] {
        assert!(
            renderer
                .clear_offscreen(w, h, WgpuClearColor::new(0., 0., 0., 1.))
                .is_err()
        );
        assert!(
            renderer
                .render_current_offscreen_sized(w, h, None, None)
                .is_err()
        );
        let uniforms =
            VideoUniforms::from_pipeline(&VideoRenderPipeline::sdr_default(), false, false);
        assert!(renderer.upload_nv12(w, h, &[], &[], uniforms).is_err());
    }
    assert_eq!(stats.offscreen_frames, renderer.stats().offscreen_frames);
    assert_eq!(
        renderer.render_current_offscreen(None).unwrap().unwrap(),
        first
    );
}

#[test]
fn flutter_delivery_strips_padding_and_consumes_once_on_success_or_error() {
    let mut renderer = WgpuRenderer::new().unwrap();
    let (w, h) = (65, 39);
    renderer.flutter_metrics = Some(SurfaceMetrics::new(w, h, 1.));
    upload(&mut renderer, 16);
    let baseline = renderer.resource_stats().renderer_tracked_bytes;
    render(&mut renderer);
    let target = renderer.flutter_frame.as_ref().unwrap();
    let buffer = target.buffer.clone();
    let view = target.view.clone();
    assert_eq!(
        renderer.resource_stats().renderer_tracked_bytes,
        baseline + target.tracked_bytes()
    );

    // Leave the dark frame pending. The next tick must replace it even if
    // no consumer was ready, without writing into a mapped GPU buffer.
    upload(&mut renderer, 235);
    render(&mut renderer);
    let target = renderer.flutter_frame.as_ref().unwrap();
    assert_eq!(target.buffer, buffer);
    assert_eq!(target.view, view);

    // Capturing at a different size must leave the latest Flutter frame alone.
    let _ = renderer.render_current_offscreen(None).unwrap().unwrap();
    let expected = renderer
        .render_current_offscreen_sized(w, h, None, None)
        .unwrap()
        .unwrap();
    assert!(expected.pixel(w / 2, h / 2)[0] > 240);
    let mut pixels = vec![MaybeUninit::new(0x55); expected.rgba.len() + 3];
    assert_eq!(
        renderer.copy_flutter_frame(&mut pixels).unwrap(),
        Some((w, h))
    );
    assert!(renderer.take_flutter_frame().is_none());
    assert!(renderer.copy_flutter_frame(&mut pixels).unwrap().is_none());
    // SAFETY: the sentinel initialized every byte and the copy only writes u8.
    let bytes = pixels
        .iter()
        .map(|b| unsafe { b.assume_init() })
        .collect::<Vec<_>>();
    assert_eq!(&bytes[..expected.rgba.len()], expected.rgba);
    assert_eq!(&bytes[expected.rgba.len()..], &[0x55; 3]);

    render(&mut renderer);
    let mut short = [MaybeUninit::new(7); 3];
    assert!(renderer.copy_flutter_frame(&mut short).is_err());
    // SAFETY: the short buffer is initialized and must be left untouched.
    assert_eq!(short.map(|b| unsafe { b.assume_init() }), [7; 3]);
    assert!(renderer.take_flutter_frame().is_none());

    render(&mut renderer);
    assert_eq!(renderer.take_flutter_frame().unwrap().rgba, expected.rgba);
    render(&mut renderer);
    renderer
        .resize_surface(SurfaceMetrics::new(64, 2, 1.))
        .unwrap();
    assert!(renderer.flutter_frame.is_none());
    render(&mut renderer);
    let mut pixels = [MaybeUninit::uninit(); 64 * 2 * 4];
    assert_eq!(
        renderer.copy_flutter_frame(&mut pixels).unwrap(),
        Some((64, 2))
    );
    render(&mut renderer);
    renderer.clear_current_frame().unwrap();
    assert!(renderer.flutter_frame.is_none());
    assert!(renderer.take_flutter_frame().is_none());
}
