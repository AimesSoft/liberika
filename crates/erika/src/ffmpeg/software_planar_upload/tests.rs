use super::*;
use crate::ffmpeg::TimeBase;

impl Frame {
    pub(crate) const TEST_420_FORMATS: [(&str, i32); 4] = [
        ("nv12", sys::AVPixelFormat_AV_PIX_FMT_NV12),
        ("yuv420p", sys::AVPixelFormat_AV_PIX_FMT_YUV420P),
        ("p010", sys::AVPixelFormat_AV_PIX_FMT_P010LE),
        ("yuv420p10", sys::AVPixelFormat_AV_PIX_FMT_YUV420P10LE),
    ];

    pub(crate) fn test_420_frame(format: i32, width: i32, height: i32) -> Self {
        let frame = Self::alloc(TimeBase { num: 1, den: 60 }).unwrap();
        // SAFETY: this private AVFrame has no other owners. Fill only the
        // visible bytes, leaving decoder padding out of the test data.
        unsafe {
            (*frame.ptr).format = format;
            (*frame.ptr).width = width;
            (*frame.ptr).height = height;
            assert_eq!(sys::av_frame_get_buffer(frame.ptr, 64), 0);
            let raw = &*frame.ptr;
            for i in 0..3 {
                if raw.data[i].is_null() {
                    continue;
                }
                let (sample, interleaved) = match format {
                    sys::AVPixelFormat_AV_PIX_FMT_NV12 => (1, true),
                    sys::AVPixelFormat_AV_PIX_FMT_P010LE => (2, true),
                    sys::AVPixelFormat_AV_PIX_FMT_YUV420P => (1, false),
                    sys::AVPixelFormat_AV_PIX_FMT_YUV420P10LE => (2, false),
                    _ => panic!("unsupported test pixel format"),
                };
                let bytes = sample
                    * if i == 0 {
                        width
                    } else {
                        ((width + 1) / 2) * if interleaved { 2 } else { 1 }
                    };
                assert!(bytes > 0 && bytes <= raw.linesize[i]);
                let rows = if i == 0 { height } else { (height + 1) / 2 };
                for row in 0..rows {
                    let dst = raw.data[i].add(row as usize * raw.linesize[i] as usize);
                    for x in 0..bytes as usize {
                        dst.add(x).write((row as usize * 7 + x * 31 + i * 67) as u8);
                    }
                }
            }
        }
        frame
    }
}

fn reference(format: i32, width: u32, height: u32) -> PlanarFrame {
    let (split, ten_bit) = match format {
        sys::AVPixelFormat_AV_PIX_FMT_YUV420P => (true, false),
        sys::AVPixelFormat_AV_PIX_FMT_NV12 => (false, false),
        sys::AVPixelFormat_AV_PIX_FMT_P010LE => (false, true),
        sys::AVPixelFormat_AV_PIX_FMT_YUV420P10LE => (true, true),
        _ => unreachable!(),
    };
    let sample = |dst: &mut Vec<u8>, plane, row, x: u32| {
        let byte = |index: u32| (67u32 * plane + 7 * row + 31 * index) as u8;
        if ten_bit {
            let word = u16::from_le_bytes([byte(2 * x), byte(2 * x + 1)]);
            let p010 = if split { word << 6 } else { word };
            dst.extend_from_slice(&p010.to_le_bytes());
        } else {
            dst.push(byte(x));
        }
    };
    let mut luma = Vec::new();
    let mut chroma = Vec::new();
    for row in 0..height {
        for col in 0..width {
            sample(&mut luma, 0, row, col);
        }
    }
    for row in 0..height.div_ceil(2) {
        for col in 0..width.div_ceil(2) {
            if split {
                sample(&mut chroma, 1, row, col);
                sample(&mut chroma, 2, row, col);
            } else {
                sample(&mut chroma, 1, row, 2 * col);
                sample(&mut chroma, 1, row, 2 * col + 1);
            }
        }
    }
    PlanarFrame {
        format: if ten_bit {
            PlanarPixelFormat::P010
        } else {
            PlanarPixelFormat::Nv12
        },
        width,
        height,
        luma,
        chroma,
    }
}

#[test]
fn all_420_layouts_match_scalar_reference_and_reuse_storage() {
    let mut scratch = PlanarFrame::empty();
    for (name, format) in Frame::TEST_420_FORMATS {
        for (w, h) in [(1, 1), (65, 39), (128, 66), (64, 64)] {
            let input = Frame::test_420_frame(format, w, h);
            let expected = reference(format, w as u32, h as u32);
            assert_eq!(input.to_planar_frame().unwrap(), expected, "{name} {w}x{h}");
            if expected.format == PlanarPixelFormat::Nv12 {
                let nv12 = input.to_nv12().unwrap();
                assert_eq!(nv12.luma, expected.luma);
                assert_eq!(nv12.chroma, expected.chroma);
            } else {
                assert!(input.to_nv12().is_none());
            }

            let first = input.prepare_planes(&mut scratch, true).unwrap();
            assert_eq!(first, PlanarView::from(&expected), "{name} {w}x{h}");
            let pointers = (first.luma.as_ptr(), first.chroma.as_ptr());
            // SAFETY: input owns the frame. Inspect pointer identity only.
            let raw = unsafe { &*input.as_ptr() };
            let tight = |i: usize, len| raw.linesize[i] as usize == len;
            let direct = matches!(
                format,
                sys::AVPixelFormat_AV_PIX_FMT_NV12 | sys::AVPixelFormat_AV_PIX_FMT_P010LE
            );
            let borrow_y = format != sys::AVPixelFormat_AV_PIX_FMT_YUV420P10LE
                && tight(0, first.luma.len() / h as usize);
            let borrow_uv = direct && tight(1, first.chroma.len() / (h as usize).div_ceil(2));
            assert_eq!(pointers.0 == raw.data[0].cast_const(), borrow_y);
            assert_eq!(pointers.1 == raw.data[1].cast_const(), borrow_uv);
            assert_eq!(scratch.luma.is_empty(), borrow_y);
            assert_eq!(scratch.chroma.is_empty(), borrow_uv);
            let second = input.prepare_planes(&mut scratch, true).unwrap();
            assert_eq!(pointers, (second.luma.as_ptr(), second.chroma.as_ptr()));
            assert_eq!(second, PlanarView::from(&expected));
        }
    }
}

#[test]
fn incomplete_or_negative_pitch_rejects_both_planes_atomically() {
    let expected = reference(sys::AVPixelFormat_AV_PIX_FMT_NV12, 7, 5);
    for (_, format) in Frame::TEST_420_FORMATS {
        for pitch in [-64, 0, 1] {
            let frame = Frame::test_420_frame(format, 7, 5);
            // SAFETY: only reduce the reported layout of this private frame.
            unsafe {
                let raw = &mut *frame.ptr;
                let last = if raw.data[2].is_null() { 1 } else { 2 };
                raw.linesize[last] = pitch;
            }
            let mut target = expected.clone();
            target.luma[0] ^= 255;
            let original = target.clone();
            assert!(frame.write_planar_frame(&mut target).is_none());
            assert_eq!(target, original);
            assert!(frame.to_planar_frame().is_none());
        }
    }
}

#[test]
fn padding_is_not_needed_after_the_final_visible_row() {
    let mut y = [1, 2, 3, 0, 0, 4, 5, 6, 0, 0, 7, 8, 9];
    let mut uv = [10, 11, 12, 13, 0, 0, 0, 14, 15, 16, 17];
    let frame = Frame::alloc(TimeBase { num: 1, den: 60 }).unwrap();
    // SAFETY: both local arrays outlive the unbuffered AVFrame. FFmpeg
    // only frees AVBufferRefs, and this frame has none.
    unsafe {
        let raw = &mut *frame.ptr;
        raw.format = sys::AVPixelFormat_AV_PIX_FMT_NV12;
        raw.width = 3;
        raw.height = 3;
        raw.data[0] = y.as_mut_ptr();
        raw.data[1] = uv.as_mut_ptr();
        raw.linesize[0] = 5;
        raw.linesize[1] = 7;
    }
    let mut scratch = PlanarFrame::empty();
    let packed = frame.prepare_planes(&mut scratch, true).unwrap();
    assert_eq!(packed.luma, &[1, 2, 3, 4, 5, 6, 7, 8, 9]);
    assert_eq!(packed.chroma, &[10, 11, 12, 13, 14, 15, 16, 17]);
    assert_eq!(frame.to_planar_frame().unwrap(), scratch);
}
