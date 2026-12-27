use super::*;
use crate::source::{HttpRangeSource, LocalFileSource};

#[test]
#[ignore = "AVIO CPU time for a warm local file and a fully cached HTTP response"]
fn bench_avio_reads() {
    use std::hint::black_box;
    use std::io::Write;
    use std::time::Instant;

    const FILE_SIZE: usize = 16 << 20;
    let bytes: Vec<u8> = (0..FILE_SIZE)
        .map(|i| (i ^ (i >> 8) ^ (i >> 16)) as u8)
        .collect();
    let path = std::env::temp_dir().join(format!("erika-avio-{}.bin", std::process::id()));
    let mut file = std::fs::File::create_new(&path).unwrap();
    file.write_all(&bytes).unwrap();
    drop(file);

    for name in ["file", "http_cache"] {
        let source: Box<dyn MediaSource> = if name == "file" {
            Box::new(LocalFileSource::open(&path).unwrap())
        } else {
            Box::new(HttpRangeSource::fully_cached(bytes.clone()))
        };
        let mut io = CustomAvio::new(source).unwrap();
        let mut buf = vec![0; CustomAvio::BUFFER_SIZE];
        for (size, random, count) in [(CustomAvio::BUFFER_SIZE, false, 4096), (4096, true, 8192)] {
            let blocks = FILE_SIZE / size;
            let mut check = 0;
            let start = Instant::now();
            for i in 0..count {
                let index = if random { i * 2671 + 7 } else { i };
                let at = index % blocks * size;
                if io.offset != at as u64 {
                    assert_eq!(io.seek(at as i64, SEEK_SET), at as i64);
                }
                let n = unsafe {
                    custom_avio_read_packet(
                        (&mut *io as *mut CustomAvio).cast(),
                        buf.as_mut_ptr(),
                        size as c_int,
                    )
                };
                assert_eq!(n, size as c_int);
                let pos = (i * 61) % size;
                check |= black_box(&buf)[pos] ^ bytes[at + pos];
            }
            let elapsed = start.elapsed();
            assert_eq!(check, 0);
            eprintln!(
                "avio {name} bytes={size} random={random} calls={count} us/call={:.3}",
                elapsed.as_secs_f64() * 1e6 / count as f64
            );
        }
    }
    std::fs::remove_file(path).unwrap();
}

fn read(io: &mut CustomAvio, dst: &mut [u8]) -> c_int {
    unsafe {
        custom_avio_read_packet(
            (io as *mut CustomAvio).cast(),
            dst.as_mut_ptr(),
            dst.len() as c_int,
        )
    }
}

#[test]
fn avio_accepts_borrowed_chunks_and_handles_short_reads() {
    struct Direct;
    impl MediaSource for Direct {
        fn uri(&self) -> &str {
            "test:direct"
        }
        fn len(&mut self) -> crate::source::Result<Option<u64>> {
            Ok(Some(3))
        }
        fn read_range(&mut self, _: ByteRange) -> crate::source::Result<Vec<u8>> {
            panic!("unexpected owned range allocation")
        }
        fn read_chunk(
            &mut self,
            offset: u64,
            limit: usize,
        ) -> crate::source::Result<std::borrow::Cow<'_, [u8]>> {
            let data = b"abc".get(offset as usize..).unwrap_or_default();
            Ok(std::borrow::Cow::Borrowed(
                &data[..limit.min(2).min(data.len())],
            ))
        }
    }
    let mut io = CustomAvio::new(Box::new(Direct)).unwrap();
    let mut dst = [0; 8];
    assert_eq!(read(&mut io, &mut dst), 2);
    assert_eq!(&dst[..2], b"ab");
    assert_eq!(read(&mut io, &mut dst), 1);
    assert_eq!(dst[0], b'c');
    assert_eq!(read(&mut io, &mut dst), AVERROR_EOF);
    assert_eq!(io.offset, 3);
    assert_eq!(io.seek(-2, SEEK_END), 1);
    assert_eq!(read(&mut io, &mut dst), 2);
    assert_eq!(&dst[..2], b"bc");
}

#[test]
fn file_scans_honor_cancellation_before_the_next_read() {
    let stop = Arc::new(AtomicBool::new(false));
    let path = crate::test_manifest_dir().join("testdata/playback/playback-fixture.mkv");
    let source = LocalFileSource::for_scan(path.to_str().unwrap(), stop.clone()).unwrap();
    let mut io = CustomAvio::new(Box::new(source)).unwrap();
    let mut dst = [0; 16];
    assert_eq!(read(&mut io, &mut dst), 16);
    let previous = dst;
    stop.store(true, Ordering::Relaxed);
    assert_eq!(read(&mut io, &mut dst), AVERROR_EXIT);
    assert_eq!(dst, previous);
    assert_eq!(io.offset, 16);
    assert!(io.read_cancelled);
    assert!(io.last_error.is_none());
}

#[test]
fn cached_and_memory_sources_respect_short_destination_ranges() {
    use crate::subtitle_charset::TranscodedMemorySource;
    let sources: [Box<dyn MediaSource>; 2] = [
        Box::new(HttpRangeSource::fully_cached(b"packet".to_vec())),
        Box::new(TranscodedMemorySource::new("memory", b"packet".to_vec())),
    ];
    for mut source in sources {
        assert!(source.read_chunk(1, 0).unwrap().is_empty());
        assert!(matches!(
            source.read_chunk(1, 4).unwrap(),
            std::borrow::Cow::Borrowed(b"acke")
        ));
        let mut io = CustomAvio::new(source).unwrap();
        let mut dst = [0xa5; 12];
        assert_eq!(io.seek(4, SEEK_SET), 4);
        assert_eq!(read(&mut io, &mut dst), 2);
        assert_eq!(&dst[..2], b"et");
        assert_eq!(&dst[2..], &[0xa5; 10]);
        let previous = dst;
        assert_eq!(read(&mut io, &mut dst), AVERROR_EOF);
        assert_eq!(io.offset, 6);
        assert_eq!(dst, previous);
    }
}

#[test]
fn owned_range_fallback_limits_oversized_reads_and_preserves_data_on_failure() {
    struct Owned;
    impl MediaSource for Owned {
        fn uri(&self) -> &str {
            "test:owned"
        }
        fn len(&mut self) -> crate::source::Result<Option<u64>> {
            Ok(None)
        }
        fn read_range(&mut self, range: ByteRange) -> crate::source::Result<Vec<u8>> {
            assert_eq!(range.length, Some(4));
            if range.start == 0 {
                Ok(b"oversized".to_vec())
            } else {
                Err(SourceError::Io("read failed".into()))
            }
        }
    }
    let mut io = CustomAvio::new(Box::new(Owned)).unwrap();
    let mut dst = [0xa5; 8];
    assert_eq!(read(&mut io, &mut dst[..4]), 4);
    assert_eq!(&dst[..4], b"over");
    assert_eq!(&dst[4..], &[0xa5; 4]);
    let saved = dst;
    assert_eq!(read(&mut io, &mut dst[..4]), av_error(EIO));
    assert_eq!(io.offset, 4);
    assert_eq!(dst, saved);
    assert_eq!(io.last_read_failure.as_ref().unwrap().0, 4);
}

#[test]
fn large_avio_buffers_read_http_incrementally_without_skipping_bytes() {
    struct TestSource(&'static str);

    impl MediaSource for TestSource {
        fn uri(&self) -> &str {
            self.0
        }

        fn len(&mut self) -> crate::source::Result<Option<u64>> {
            Ok(None)
        }

        fn read_range(&mut self, range: ByteRange) -> crate::source::Result<Vec<u8>> {
            let block = range.start / CustomAvio::BUFFER_SIZE as u64;
            Ok(vec![block as u8; range.length.unwrap() as usize])
        }
    }

    let chunk = CustomAvio::BUFFER_SIZE;
    let mut buffer = vec![0xff; 2 * chunk];
    let mut io = CustomAvio::new(Box::new(TestSource("https://example.invalid/av.mp4"))).unwrap();
    for i in 0..2 {
        let n = read(&mut io, &mut buffer);
        assert_eq!(n as usize, chunk);
        assert_eq!(buffer[0], i);
        assert_eq!(buffer[chunk], 0xff);
    }
    let mut file = CustomAvio::new(Box::new(TestSource("file:///av.mp4"))).unwrap();
    let n = read(&mut file, &mut buffer);
    assert_eq!(n as usize, buffer.len());
}
