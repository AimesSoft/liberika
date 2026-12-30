//! HLS opens its playlists, initialization sections and media segments
//! independently of the top-level AVIO. Keep those AVIOs alive until
//! io_close2, including when multiple renditions are open together.
mod aes;

use super::*;
use crate::source::SourceCancellation;
use std::collections::HashMap;

// HTTP custom IO has no MIME type to give FFmpeg. Its HLS probe rejects
// extensionless URLs even when these playlist tags are present. A plain M3U
// channel list shares the header and EXTINF, but has no HLS-specific tags.
fn is_playlist(prefix: &[u8]) -> bool {
    let mut lines = prefix.split(|&byte| byte == b'\n');
    matches!(lines.next(), Some(b"#EXTM3U" | b"#EXTM3U\r"))
        && lines.any(|line| {
            line.starts_with(b"#EXT-X-STREAM-INF:")
                || line.starts_with(b"#EXT-X-TARGETDURATION:")
                || line.starts_with(b"#EXT-X-MEDIA-SEQUENCE:")
        })
}

/// Peek inside the existing AVIO buffer before opening a fresh HTTP input.
/// Start with FFmpeg's first probe size. Stay within the AVIO seek-back
/// window even when many alternate renditions precede the first variant.
pub(super) unsafe fn input_format(pb: *mut sys::AVIOContext) -> Result<*const sys::AVInputFormat> {
    let mut prefix = [0u8; 2048];
    let n = unsafe { sys::avio_read(pb, prefix.as_mut_ptr(), prefix.len() as c_int) };
    if n <= 0 {
        // Leave EOF or a source error intact for avformat_open_input.
        return Ok(ptr::null());
    }
    let mut hls = is_playlist(&prefix[..n as usize]);
    if !hls && n as usize == prefix.len() && prefix.starts_with(b"#EXTM3U") {
        let mut extended = vec![0; CustomAvio::BUFFER_SIZE / 2];
        extended[..prefix.len()].copy_from_slice(&prefix);
        let rest = &mut extended[prefix.len()..];
        let extra = unsafe { sys::avio_read(pb, rest.as_mut_ptr(), rest.len() as c_int) };
        if extra > 0 {
            hls = is_playlist(&extended[..prefix.len() + extra as usize]);
        }
    }
    check(
        unsafe { sys::avio_seek(pb, 0, SEEK_SET) } as c_int,
        "avio_seek(probe)",
    )?;
    if hls {
        // A build without HLS returns null, preserving normal auto-detection.
        return Ok(unsafe { sys::av_find_input_format(c"hls".as_ptr()) });
    }
    Ok(ptr::null())
}

#[test]
fn only_hls_playlists_get_a_format_hint() {
    assert!(is_playlist(b"#EXTM3U\r\n#EXT-X-TARGETDURATION:6\r\n"));
    assert!(is_playlist(
        b"#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-MEDIA-SEQUENCE:42\n"
    ));
    assert!(!is_playlist(
        b"#EXTM3U\n#EXTINF:-1,TV\nhttps://example.org/ch1\n"
    ));
    assert!(!is_playlist(
        b"#EXTM3U\n#EXTINF:-1,#EXT-X-STREAM-INF:news\n"
    ));
    assert!(!is_playlist(b"other\n#EXT-X-TARGETDURATION:6\n"));
}

type Open = unsafe extern "C" fn(
    *mut sys::AVFormatContext,
    *mut *mut sys::AVIOContext,
    *const c_char,
    c_int,
    *mut *mut sys::AVDictionary,
) -> c_int;

pub(super) struct Children {
    cancellation: Option<Arc<SourceCancellation>>,
    default_open: Option<Open>,
    active: HashMap<*mut sys::AVIOContext, Box<CustomAvio>>,
}

impl Children {
    pub(super) fn interrupted(&self) -> bool {
        self.cancellation.as_ref().is_some_and(|c| c.is_cancelled())
    }

    pub(super) fn release_buffers(&mut self) {
        for child in self.active.values_mut() {
            child.source.release_buffer();
        }
    }
}

// HLS can wait inside libavformat for the next live playlist refresh
// without calling a read callback. Stop and seek must break that wait too.
unsafe extern "C" fn interrupt(opaque: *mut c_void) -> c_int {
    std::panic::catch_unwind(|| {
        let cancellation = unsafe { &*opaque.cast::<SourceCancellation>() };
        c_int::from(cancellation.is_cancelled())
    })
    .unwrap_or(1)
}

pub(super) unsafe fn install(ctx: *mut sys::AVFormatContext, root: &mut CustomAvio) {
    unsafe {
        let cancellation = root.source.cancellation().map(Arc::new);
        if let Some(handle) = &cancellation {
            (*ctx).interrupt_callback = sys::AVIOInterruptCB {
                callback: Some(interrupt),
                opaque: Arc::as_ptr(handle).cast_mut().cast(),
            };
        }
        root.hls = Some(Children {
            cancellation,
            default_open: (*ctx).io_open,
            active: HashMap::new(),
        });
        // The boxed root outlives avformat_close_input. FFmpeg propagates
        // opaque to nested contexts even when their pb changes.
        (*ctx).opaque = (*root.context).opaque;
        (*ctx).io_open = Some(open);
        (*ctx).io_close2 = Some(close);
    }
}

unsafe extern "C" fn open(
    ctx: *mut sys::AVFormatContext,
    pb: *mut *mut sys::AVIOContext,
    url: *const c_char,
    flags: c_int,
    options: *mut *mut sys::AVDictionary,
) -> c_int {
    std::panic::catch_unwind(|| {
        let Some(root) = (unsafe { (*ctx).opaque.cast::<CustomAvio>().as_mut() }) else {
            return av_error(EINVAL);
        };
        let Some(children) = &mut root.hls else {
            return av_error(EINVAL);
        };
        if unsafe { input_format_name(ctx) }.as_deref() != Some("hls") {
            let Some(default) = children.default_open else {
                return av_error(EINVAL);
            };
            return unsafe { default(ctx, pb, url, flags, options) };
        }
        if flags != sys::AVIO_FLAG_READ as c_int || url.is_null() || pb.is_null() {
            return av_error(EINVAL);
        }
        let Ok(uri) = unsafe { CStr::from_ptr(url) }.to_str() else {
            return av_error(EINVAL);
        };
        if children.interrupted() {
            return AVERROR_EXIT;
        }
        let encrypted = uri.strip_prefix("crypto+");
        let url = encrypted.unwrap_or(uri);
        if !crate::source::is_http_uri(url) {
            root.last_error = Some("HLS resource requires HTTP(S)".into());
            return av_error(libc::EACCES);
        }
        let option = |key: &CStr| {
            if options.is_null() {
                return None;
            }
            let entry =
                unsafe { sys::av_dict_get(*options, key.as_ptr(), ptr::null(), 0).as_ref()? };
            Some(unsafe { CStr::from_ptr(entry.value) }.to_bytes())
        };
        // FFmpeg skips its own seek for HTTP and supplies an exclusive end.
        let number = |bytes: &[u8]| std::str::from_utf8(bytes).ok()?.parse::<u64>().ok();
        let range = match (option(c"offset"), option(c"end_offset")) {
            (None, None) => None,
            (Some(a), Some(b)) => match (number(a), number(b)) {
                (Some(start), Some(end)) if start < end => Some(start..end),
                _ => return av_error(EINVAL),
            },
            _ => return av_error(EINVAL),
        };
        let start = range.as_ref().map_or(0, |r| r.start);
        let Some(mut source) = root.source.hls_resource(url, range) else {
            root.last_error = Some("HLS resource denied (expected same-origin HTTP(S))".into());
            return av_error(libc::EACCES);
        };
        if encrypted.is_some() {
            let block = |key: &CStr| {
                let bytes = option(key)?;
                let mut result = [0; 16];
                if bytes.len() != 32 {
                    return None;
                }
                for (i, pair) in bytes.chunks_exact(2).enumerate() {
                    result[i] = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
                }
                Some(result)
            };
            let (Some(key), Some(iv)) = (block(c"key"), block(c"iv")) else {
                return av_error(EINVAL);
            };
            source = Box::new(aes::Segment {
                source,
                base: start,
                key,
                iv,
            });
        }
        let Ok(mut child) = CustomAvio::new(source) else {
            return av_error(EIO);
        };
        if encrypted.is_none() {
            child.offset = start;
        }
        let ptr = child.context();
        children.active.insert(ptr, child);
        unsafe { *pb = ptr };
        0
    })
    .unwrap_or_else(|_| av_error(EIO))
}

unsafe extern "C" fn close(ctx: *mut sys::AVFormatContext, pb: *mut sys::AVIOContext) -> c_int {
    std::panic::catch_unwind(|| {
        let Some(root) = (unsafe { (*ctx).opaque.cast::<CustomAvio>().as_mut() }) else {
            return av_error(EINVAL);
        };
        if let Some(child) = root.hls.as_mut().and_then(|h| h.active.remove(&pb)) {
            // Seek can close a child from the previous, interrupted generation
            // after the parent has already resumed.
            if child.read_cancelled && root.hls.as_ref().is_some_and(Children::interrupted) {
                root.read_cancelled = true;
            }
            if child.last_error.is_some() {
                root.last_error = child.last_error.clone();
            }
            return 0;
        }
        // Not opened by us. Preserve libavformat's default io_close2.
        unsafe { sys::avio_close(pb) }
    })
    .unwrap_or_else(|_| av_error(EIO))
}
