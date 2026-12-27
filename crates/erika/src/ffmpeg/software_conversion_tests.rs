use super::*;

impl Frame {
    pub(crate) const TEST_CONVERSION_FORMATS: [(&str, i32); 6] = [
        ("yuv444p", sys::AVPixelFormat_AV_PIX_FMT_YUV444P),
        ("bgra", sys::AVPixelFormat_AV_PIX_FMT_BGRA),
        ("yuv422p10le", sys::AVPixelFormat_AV_PIX_FMT_YUV422P10LE),
        ("yuv444p10le", sys::AVPixelFormat_AV_PIX_FMT_YUV444P10LE),
        ("yuv420p12le", sys::AVPixelFormat_AV_PIX_FMT_YUV420P12LE),
        ("gbrp10le", sys::AVPixelFormat_AV_PIX_FMT_GBRP10LE),
    ];

    pub(crate) fn test_conversion_frame(format: i32, width: i32, height: i32) -> Self {
        let frame = Self::alloc(TimeBase { num: 1, den: 60 }).unwrap();
        // SAFETY: these tests use FFmpeg-allocated CPU images with at most
        // three planes. Fill the allocated pitch of every visible row.
        unsafe {
            let desc = &*sys::av_pix_fmt_desc_get(format);
            let depth = desc.comp[0].depth;
            let rgb = desc.flags & sys::AV_PIX_FMT_FLAG_RGB as u64 != 0;
            let raw = &mut *frame.ptr;
            raw.format = format;
            raw.width = width;
            raw.height = height;
            raw.color_range = sys::AVColorRange_AVCOL_RANGE_MPEG;
            raw.colorspace = if rgb {
                sys::AVColorSpace_AVCOL_SPC_RGB
            } else {
                sys::AVColorSpace_AVCOL_SPC_BT709
            };
            raw.color_primaries = sys::AVColorPrimaries_AVCOL_PRI_BT709;
            assert_eq!(sys::av_frame_get_buffer(raw, 64), 0);
            for plane in 0..3 {
                if raw.data[plane].is_null() {
                    continue;
                }
                let rows = if plane == 0 {
                    height as usize
                } else {
                    (height as usize).div_ceil(1 << desc.log2_chroma_h)
                };
                let pitch = raw.linesize[plane] as usize;
                for y in 0..rows {
                    let row = raw.data[plane].add(y * pitch);
                    for x in 0..pitch / if depth > 8 { 2 } else { 1 } {
                        let code = if plane == 0 || rgb {
                            64 + ((x + y) % 877) as u16
                        } else {
                            512
                        };
                        if depth <= 8 {
                            row.add(x).write((code >> 2) as u8);
                        } else {
                            let value =
                                (((code as u32) << depth >> 10) << desc.comp[0].shift) as u16;
                            let word = if desc.flags & sys::AV_PIX_FMT_FLAG_BE as u64 != 0 {
                                value.to_be()
                            } else {
                                value.to_le()
                            };
                            row.cast::<u16>().add(x).write(word);
                        }
                    }
                }
            }
        }
        frame
    }
}

fn codes(bytes: &[u8]) -> impl Iterator<Item = u16> + '_ {
    bytes.chunks_exact(2).map(|p| {
        let word = u16::from_le_bytes([p[0], p[1]]);
        assert_eq!(word & 63, 0, "P010 padding bits");
        word >> 6
    })
}

#[test]
fn higher_depth_yuv_keeps_consecutive_codes_and_ceil_chroma_extent() {
    for format in [
        sys::AVPixelFormat_AV_PIX_FMT_YUV422P10LE,
        sys::AVPixelFormat_AV_PIX_FMT_YUV444P10LE,
        sys::AVPixelFormat_AV_PIX_FMT_YUV420P12LE,
        sys::AVPixelFormat_AV_PIX_FMT_YUV444P16LE,
        sys::AVPixelFormat_AV_PIX_FMT_YUV422P10BE,
        sys::AVPixelFormat_AV_PIX_FMT_P210LE,
    ] {
        for (w, h) in [(1, 1), (17, 5), (62, 34), (65, 39)] {
            let input = Frame::test_conversion_frame(format, w, h);
            let frame = input.to_planar_frame().unwrap();
            let name = input.pixel_format().unwrap();
            assert_eq!(frame.format, PlanarPixelFormat::P010, "{name}");
            assert!(input.to_nv12().is_none());
            let (w, h) = (w as usize, h as usize);
            assert_eq!(frame.luma.len(), w * h * 2);
            assert_eq!(frame.chroma.len(), w.div_ceil(2) * h.div_ceil(2) * 4);
            for (i, y) in codes(&frame.luma).enumerate() {
                let expected = 64 + (i % w + i / w) as u16;
                assert_eq!(y, expected, "{name} {w}x{h} pixel {i}");
            }
            for uv in codes(&frame.chroma) {
                assert_eq!(uv, 512, "{name} {w}x{h} neutral chroma");
            }
        }
    }
}

#[test]
fn a_reused_graph_tracks_colour_depth_and_range_changes() {
    let mut scaler = SoftwareScaler::default();
    let input = Frame::test_conversion_frame(sys::AVPixelFormat_AV_PIX_FMT_YUV444P10LE, 17, 5);
    let first = scaler.prepare(&input).unwrap();
    let buffer = unsafe { (*first.ptr).data[0] };
    assert_ne!(buffer, unsafe { (*input.ptr).data[0] });
    assert!(scaler.buffer_bytes() >= 17 * 5 * 2);
    unsafe {
        let src = &mut *input.ptr;
        src.color_range = sys::AVColorRange_AVCOL_RANGE_JPEG;
        src.color_primaries = sys::AVColorPrimaries_AVCOL_PRI_BT2020;
        src.color_trc = sys::AVColorTransferCharacteristic_AVCOL_TRC_SMPTE2084;
        src.colorspace = sys::AVColorSpace_AVCOL_SPC_BT2020_NCL;
        src.data[0].cast::<u16>().write(0);
        src.data[0].cast::<u16>().add(1).write(1023u16.to_le());
    }
    let second = scaler.prepare(&input).unwrap();
    assert_eq!(unsafe { (*second.ptr).data[0] }, buffer);
    assert_eq!(second.color_primaries(), ColorPrimaries::Bt2020);
    assert_eq!(second.color_range(), ColorRange::Full);
    assert_eq!(second.transfer_function(), input.transfer_function());
    assert_eq!(
        second.matrix_coefficients(),
        MatrixCoefficients::Bt2020NonConstantLuminance
    );
    let planar = second.to_planar_frame().unwrap();
    assert_eq!(
        codes(&planar.luma).take(4).collect::<Vec<_>>(),
        [0, 1023, 66, 67]
    );
    for (name, format) in Frame::TEST_CONVERSION_FORMATS {
        let changed = Frame::test_conversion_frame(format, 17, 5);
        let result = scaler.prepare(&changed).unwrap();
        assert_eq!(
            result.to_planar_frame(),
            changed.to_planar_frame(),
            "{name}"
        );
        assert_eq!(result.color_range(), ColorRange::Limited);
        assert_eq!(result.color_primaries(), ColorPrimaries::Bt709);
    }
    let resized = Frame::test_conversion_frame(sys::AVPixelFormat_AV_PIX_FMT_YUV422P10LE, 120, 40);
    let out = scaler.prepare(&resized).unwrap();
    assert_eq!((out.width(), out.height()), (120, 40));
    let direct = Frame::test_420_frame(sys::AVPixelFormat_AV_PIX_FMT_NV12, 120, 40);
    assert!(std::ptr::eq(scaler.prepare(&direct).unwrap(), &direct));
    assert_eq!(scaler.buffer_bytes(), 0);
}

#[test]
fn rgb_conversion_matches_shader_matrix_and_black_white_levels() {
    let mut scaler = SoftwareScaler::default();
    let frame = Frame::test_conversion_frame(sys::AVPixelFormat_AV_PIX_FMT_BGRA, 8, 4);
    unsafe {
        let raw = &mut *frame.ptr;
        for y in 0..4 {
            let p = raw.data[0].add(y * raw.linesize[0] as usize);
            for x in 0..8 {
                let bgra: [u8; 4] = match x {
                    0..=1 => [0, 0, 0, 255],
                    2..=3 => [255; 4],
                    4..=5 => [0, 0, 255, 255],
                    _ => [255, 0, 0, 255],
                };
                p.add(4 * x).cast::<[u8; 4]>().write(bgra);
            }
        }
    }
    for (range, matrix, black, white, red, blue) in [
        (
            sys::AVColorRange_AVCOL_RANGE_UNSPECIFIED,
            sys::AVColorSpace_AVCOL_SPC_RGB,
            16,
            235,
            63,
            32,
        ),
        (
            sys::AVColorRange_AVCOL_RANGE_JPEG,
            sys::AVColorSpace_AVCOL_SPC_RGB,
            0,
            255,
            54,
            18,
        ),
        (
            sys::AVColorRange_AVCOL_RANGE_MPEG,
            sys::AVColorSpace_AVCOL_SPC_SMPTE170M,
            16,
            235,
            81,
            41,
        ),
        (
            sys::AVColorRange_AVCOL_RANGE_JPEG,
            sys::AVColorSpace_AVCOL_SPC_BT2020_NCL,
            0,
            255,
            67,
            15,
        ),
    ] {
        unsafe {
            (*frame.ptr).color_range = range;
            (*frame.ptr).colorspace = matrix;
        }
        let pixels = scaler.prepare(&frame).unwrap().to_planar_frame().unwrap();
        assert_eq!(pixels.format, PlanarPixelFormat::Nv12);
        for row in pixels.luma.chunks_exact(8) {
            assert_eq!((row[0], row[2]), (black, white));
            assert!(
                row[4].abs_diff(red) <= 1 && row[6].abs_diff(blue) <= 1,
                "{row:?}"
            );
        }
    }
}

#[test]
fn missing_planes_and_impossible_pitches_cannot_replay_cached_pixels() {
    let mut scaler = SoftwareScaler::default();
    let frame = Frame::test_conversion_frame(sys::AVPixelFormat_AV_PIX_FMT_YUV422P10LE, 17, 5);
    let expected = scaler.prepare(&frame).unwrap().to_planar_frame().unwrap();
    for plane in 0..3 {
        let raw = unsafe { &mut *frame.ptr };
        let data = raw.data[plane];
        let stride = raw.linesize[plane];
        raw.data[plane] = std::ptr::null_mut();
        assert!(scaler.prepare(&frame).is_none());
        unsafe { (*frame.ptr).data[plane] = data };
        for invalid in [0, 1, -1, i32::MIN, if plane == 0 { 33 } else { 17 }] {
            unsafe { (*frame.ptr).linesize[plane] = invalid };
            assert!(scaler.prepare(&frame).is_none());
        }
        unsafe { (*frame.ptr).linesize[plane] = stride };
    }
    // Negative source strides are valid when the origin is the last row.
    unsafe {
        let raw = &mut *frame.ptr;
        for i in 0..3 {
            raw.data[i] = raw.data[i].add(4 * raw.linesize[i] as usize);
            raw.linesize[i] = -raw.linesize[i];
        }
    }
    let flipped = scaler.prepare(&frame).unwrap().to_planar_frame().unwrap();
    assert!(
        flipped
            .luma
            .chunks_exact(34)
            .eq(expected.luma.chunks_exact(34).rev())
    );
    let empty = Frame::alloc(TimeBase { num: 1, den: 1 }).unwrap();
    for format in [
        sys::AVPixelFormat_AV_PIX_FMT_NONE,
        sys::AVPixelFormat_AV_PIX_FMT_VIDEOTOOLBOX,
        sys::AVPixelFormat_AV_PIX_FMT_D3D11,
        i32::MAX,
    ] {
        unsafe {
            (*empty.ptr).format = format;
            (*empty.ptr).width = 4;
            (*empty.ptr).height = 4;
        }
        assert!(scaler.prepare(&empty).is_none());
    }
}

impl Frame {
    pub(crate) fn test_hevc_422() -> Vec<Self> {
        let path = crate::test_manifest_dir().join("testdata/software/hevc-422-10bit.hevc");
        let mut demuxer = Demuxer::open_path(path).unwrap();
        let mut decoder = demuxer.open_decoder(0).unwrap();
        assert_eq!(decoder.backend(), DecoderBackend::Software);
        let mut frames = Vec::new();
        while let Some(packet) = demuxer.read_packet().unwrap() {
            decoder.send_packet(&packet).unwrap();
            while let DecoderOutputFrame::Frame(frame) = decoder.receive_frame().unwrap() {
                frames.push(frame);
            }
        }
        decoder.send_eof().unwrap();
        while let DecoderOutputFrame::Frame(frame) = decoder.receive_frame().unwrap() {
            frames.push(frame);
        }
        assert!(decoder.is_end_of_stream());
        assert_eq!(frames.len(), 2);
        frames
    }
}

#[test]
fn lossless_hevc_422_keeps_every_luma_code_after_decode_and_upload_conversion() {
    let mut scaler = SoftwareScaler::default();
    for (index, frame) in Frame::test_hevc_422().into_iter().enumerate() {
        assert_eq!(
            frame.raw_pixel_format(),
            sys::AVPixelFormat_AV_PIX_FMT_YUV422P10LE
        );
        assert_eq!(frame.color_range(), ColorRange::Limited);
        assert_eq!(frame.color_primaries(), ColorPrimaries::Bt2020);
        assert_eq!(frame.transfer_function(), TransferFunction::Pq);
        let target = scaler.prepare(&frame).unwrap();
        let pixels = target.to_planar_frame().unwrap();
        assert_eq!(pixels.format, PlanarPixelFormat::P010);
        assert_eq!((pixels.width, pixels.height), (64, 48));
        for (i, y) in codes(&pixels.luma).enumerate() {
            assert_eq!(y as usize, 64 + i % 64 + 4 * (i / 64) + 256 * index);
        }
        assert!(codes(&pixels.chroma).all(|code| code == 512));
    }
}

#[test]
fn luma_views_accept_only_compatible_separate_y_planes() {
    for (format, layout) in [
        (
            sys::AVPixelFormat_AV_PIX_FMT_YUV444P,
            Some(LumaSampleLayout::U8),
        ),
        (
            sys::AVPixelFormat_AV_PIX_FMT_YUV422P10LE,
            Some(LumaSampleLayout::Packed10),
        ),
        (
            sys::AVPixelFormat_AV_PIX_FMT_YUV444P10LE,
            Some(LumaSampleLayout::Packed10),
        ),
        (
            sys::AVPixelFormat_AV_PIX_FMT_P210LE,
            Some(LumaSampleLayout::P010),
        ),
        (
            sys::AVPixelFormat_AV_PIX_FMT_P410LE,
            Some(LumaSampleLayout::P010),
        ),
        (sys::AVPixelFormat_AV_PIX_FMT_YUV444P16LE, None),
        (sys::AVPixelFormat_AV_PIX_FMT_YUV422P10BE, None),
        (sys::AVPixelFormat_AV_PIX_FMT_GBRP10LE, None),
        (sys::AVPixelFormat_AV_PIX_FMT_BGRA, None),
    ] {
        let input = Frame::test_conversion_frame(format, 17, 5);
        let plane = input.luma_plane_view();
        assert_eq!(plane.map(|view| view.sample_layout()), layout);
        if let Some(view) = plane {
            let sample = view.row(3).unwrap();
            if view.is_10bit() {
                let word = u16::from_le_bytes([sample[0], sample[1]]);
                assert_eq!(view.sample_layout().decode_10bit(word), Some(67));
            } else {
                assert_eq!(sample[0], 16);
            }
        }
    }
}

#[test]
fn odd_hd_conversion_keeps_row_boundaries_and_high_depth_rgb() {
    let input = Frame::test_conversion_frame(sys::AVPixelFormat_AV_PIX_FMT_YUV444P10LE, 1921, 1081);
    let pixels = input.to_planar_frame().unwrap();
    assert_eq!(pixels.format, PlanarPixelFormat::P010);
    for (i, row) in pixels.luma.chunks_exact(1921 * 2).enumerate() {
        for x in [0, 1, 1919, 1920] {
            assert_eq!(
                codes(&row[x * 2..]).next(),
                Some(64 + ((i + x) % 877) as u16),
                "row {i}"
            );
        }
    }
    let rgb = Frame::test_conversion_frame(sys::AVPixelFormat_AV_PIX_FMT_GBRP10LE, 65, 39);
    unsafe {
        (*rgb.ptr).color_range = sys::AVColorRange_AVCOL_RANGE_JPEG;
    }
    let pixels = rgb.to_planar_frame().unwrap();
    assert_eq!(pixels.format, PlanarPixelFormat::P010);
    let distinct = codes(&pixels.luma).take(32).collect::<BTreeSet<_>>();
    assert!(distinct.len() >= 30, "{distinct:?}");
}

#[test]
fn reused_420_conversion_writes_every_edge_chroma_pair_and_clears_padding_bits() {
    let mut scaler = SoftwareScaler::default();
    for (format, extra) in [
        (sys::AVPixelFormat_AV_PIX_FMT_YUV420P12LE, 2),
        (sys::AVPixelFormat_AV_PIX_FMT_YUV420P14LE, 4),
        (sys::AVPixelFormat_AV_PIX_FMT_YUV420P16LE, 6),
    ] {
        for (width, height) in [(1, 1), (17, 5), (34, 7)] {
            let frame = Frame::test_conversion_frame(format, width, height);
            for (u, v) in [(128u16, 860u16), (620, 350)] {
                // Include nonzero bits below the target's precision.
                unsafe {
                    let raw = &*frame.ptr;
                    for (i, value) in [(1, u), (2, v)] {
                        for y in 0..(height as usize).div_ceil(2) {
                            let row = raw.data[i].add(y * raw.linesize[i] as usize).cast::<u16>();
                            for x in 0..(width as usize).div_ceil(2) {
                                row.add(x).write(((value << extra) | 1).to_le());
                            }
                        }
                    }
                }
                let planar = scaler.prepare(&frame).unwrap().to_planar_frame().unwrap();
                assert_eq!(planar.format, PlanarPixelFormat::P010);
                for (i, code) in codes(&planar.chroma).enumerate() {
                    let nominal = if i % 2 == 0 { u } else { v };
                    assert!(
                        code.abs_diff(nominal) <= 1,
                        "format {format} {width}x{height} code {i}: {code} vs {nominal}"
                    );
                }
            }
        }
    }
}
