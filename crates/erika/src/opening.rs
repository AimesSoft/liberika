//! The first seconds of a video, measured: a few numbers for each sampled
//! frame, enough to tell a service's or a studio's ident before the episode
//! (a red letter on black, a logo on white) from the episode itself. Like
//! an export, it runs beside playback with a demuxer and software decoder
//! of its own; call it on a worker thread.

use std::ptr;
use std::time::Duration;

use erika_ffmpeg_sys as sys;

use crate::core::{MediaRequest, TrackKind};
use crate::ffmpeg::{DecoderOutputFrame, Demuxer, Frame, StreamSelection};
use crate::source::source_from_uri_with_proxy;

/// Frames are measured at this size, which is plenty for averages.
const WIDTH: i32 = 64;
const HEIGHT: i32 = 36;

/// One sampled frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize)]
pub struct OpeningFrame {
    /// Seconds from the start.
    pub time: f64,
    /// The average color, from 0 to 1.
    pub red: f32,
    pub green: f32,
    pub blue: f32,
    pub luma: f32,
    /// Shares of the frame, from 0 to 1: nearly black, nearly white, and a
    /// saturated red.
    pub dark: f32,
    pub white: f32,
    pub red_share: f32,
}

/// The frames of the first `seconds` (clamped to `0.5..=60.0`) of the video
/// at `uri`, `per_second` (clamped to `0.5..=30.0`) of them each second. Returns
/// an error if `seconds` or `per_second` is non-finite.
///
/// See [`opening_profile_with_request`] to pass HTTP headers or other
/// [`MediaRequest`] options.
pub fn opening_profile(
    uri: &str,
    seconds: f64,
    per_second: f64,
) -> Result<Vec<OpeningFrame>, String> {
    opening_profile_with_request(&MediaRequest::new(uri), seconds, per_second)
}

/// The frames of the first `seconds` (clamped to `0.5..=60.0`) of the video
/// described by `request`, `per_second` (clamped to `0.5..=30.0`) of them each
/// second. Returns an error if `seconds` or `per_second` is non-finite.
///
/// Honors `request.uri`, `request.source_hint`, `request.http_headers`,
/// `request.http_read_ahead_bytes`, `request.http_back_buffer_bytes`, and
/// `request.http_proxy`
/// (`http_*` fields only apply to HTTP(S) sources and are ignored for non-HTTP
/// sources). Always samples from the beginning of the video
/// (`request.start_position` is ignored).
pub fn opening_profile_with_request(
    request: &MediaRequest,
    seconds: f64,
    per_second: f64,
) -> Result<Vec<OpeningFrame>, String> {
    if !seconds.is_finite() {
        return Err("opening profile duration must be finite".into());
    }
    if !per_second.is_finite() {
        return Err("opening profile sample rate must be finite".into());
    }
    let seconds = seconds.clamp(0.5, 60.0);
    let interval = 1.0 / per_second.clamp(0.5, 30.0);
    let source = source_from_uri_with_proxy(
        &request.uri,
        request.source_hint,
        request.http_headers.clone(),
        request.http_read_ahead_bytes,
        request.http_back_buffer_bytes,
        request.http_proxy.as_deref(),
    )
    .map_err(|error| error.to_string())?;
    let mut demuxer =
        Demuxer::open_source_without_fonts(source).map_err(|error| error.to_string())?;
    let video = demuxer
        .probe()
        .video
        .first()
        .cloned()
        .ok_or("the media has no video")?;
    if !demuxer
        .probe()
        .tracks
        .iter()
        .any(|track| track.id == video.track_id && track.kind == TrackKind::Video)
    {
        return Err("the media has no video".into());
    }
    let stream = i32::try_from(video.track_id).map_err(|_| "video stream index exceeds i32")?;
    demuxer
        .set_stream_selection(StreamSelection::only([stream]))
        .map_err(|error| error.to_string())?;
    let mut decoder = demuxer
        .open_decoder(stream)
        .map_err(|error| error.to_string())?;
    demuxer
        .seek(Duration::ZERO)
        .map_err(|error| error.to_string())?;
    decoder.flush();

    let mut measure = Measure::new();
    let mut frames = Vec::new();
    let mut next = 0.0;
    let mut first: Option<f64> = None;
    loop {
        let mut ended = false;
        loop {
            match decoder.receive_frame().map_err(|error| error.to_string())? {
                DecoderOutputFrame::Frame(frame) => {
                    let Some(time) = frame.pts().map(|pts| pts.seconds()) else {
                        continue;
                    };
                    // Times count from the first frame, whatever the
                    // container's start time.
                    let start = *first.get_or_insert(time);
                    let time = time - start;
                    if time >= seconds {
                        return Ok(frames);
                    }
                    if time + interval * 0.5 >= next {
                        frames.push(measure.frame(&frame, time)?);
                        next += interval;
                    }
                }
                DecoderOutputFrame::NeedMoreInput => break,
                DecoderOutputFrame::EndOfStream => {
                    ended = true;
                    break;
                }
            }
        }
        if ended {
            return Ok(frames);
        }
        match demuxer.read_packet().map_err(|error| error.to_string())? {
            Some(packet) => decoder
                .send_packet(&packet)
                .map_err(|error| error.to_string())?,
            None => decoder.send_eof().map_err(|error| error.to_string())?,
        }
    }
}

/// Scales frames down to RGB and averages them.
struct Measure {
    scaler: *mut sys::SwsContext,
    pixels: Vec<u8>,
}

impl Measure {
    fn new() -> Self {
        Measure {
            scaler: ptr::null_mut(),
            pixels: vec![0; (WIDTH * HEIGHT * 3) as usize],
        }
    }

    fn frame(&mut self, frame: &Frame, time: f64) -> Result<OpeningFrame, String> {
        unsafe {
            self.scaler = sys::sws_getCachedContext(
                self.scaler,
                frame.width() as i32,
                frame.height() as i32,
                frame.raw_pixel_format(),
                WIDTH,
                HEIGHT,
                sys::AVPixelFormat_AV_PIX_FMT_RGB24,
                sys::SwsFlags_SWS_AREA as i32,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            );
            if self.scaler.is_null() {
                return Err("sws_getCachedContext returned null".into());
            }
            let source = frame.as_ptr();
            let destination = [
                self.pixels.as_mut_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ];
            let strides = [WIDTH * 3, 0, 0, 0];
            let rows = sys::sws_scale(
                self.scaler,
                (*source).data.as_ptr() as *const *const u8,
                (*source).linesize.as_ptr(),
                0,
                (*source).height,
                destination.as_ptr(),
                strides.as_ptr(),
            );
            if rows != HEIGHT {
                return Err(format!(
                    "sws_scale converted {rows} rows, expected {HEIGHT}"
                ));
            }
        }
        Ok(measure(&self.pixels, time))
    }
}

impl Drop for Measure {
    fn drop(&mut self) {
        unsafe { sys::sws_freeContext(self.scaler) };
    }
}

/// The numbers of one RGB24 frame.
fn measure(pixels: &[u8], time: f64) -> OpeningFrame {
    let count = (pixels.len() / 3).max(1) as f32;
    let mut sums = [0f32; 3];
    let (mut dark, mut white, mut red) = (0f32, 0f32, 0f32);
    for pixel in pixels.chunks_exact(3) {
        let [r, g, b] = [pixel[0], pixel[1], pixel[2]].map(|c| c as f32 / 255.0);
        sums[0] += r;
        sums[1] += g;
        sums[2] += b;
        let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        if luma < 0.08 {
            dark += 1.0;
        }
        if r > 0.85 && g > 0.85 && b > 0.85 {
            white += 1.0;
        }
        if r > 0.45 && g < 0.25 && b < 0.25 {
            red += 1.0;
        }
    }
    let [r, g, b] = sums.map(|sum| sum / count);
    OpeningFrame {
        time,
        red: r,
        green: g,
        blue: b,
        luma: 0.2126 * r + 0.7152 * g + 0.0722 * b,
        dark: dark / count,
        white: white / count,
        red_share: red / count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::any::Any;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;

    use crate::core::MediaSourceHint;

    const TEST_AUTH_HEADER: &str = "Bearer opening-secret-token";
    const TEST_COOKIE_HEADER: &str = "session=opening-cookie";

    fn playback_fixture_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/playback/playback-fixture.mkv")
    }

    fn read_http_head(stream: &TcpStream) -> Option<String> {
        let mut reader = BufReader::new(stream);
        let mut head = String::new();
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => return None,
                Ok(_) if line == "\r\n" => return Some(head),
                Ok(_) => head.push_str(&line),
                Err(_) => return None,
            }
        }
    }

    fn header_value<'a>(head: &'a str, target_name: &str) -> Option<&'a str> {
        head.lines().skip(1).find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case(target_name)
                .then_some(value.trim())
        })
    }

    fn parse_byte_range(value: &str, len: usize) -> Option<(usize, usize)> {
        let spec = value.strip_prefix("bytes=")?;
        let (start_str, end_str) = spec.trim().split_once('-')?;
        let start = start_str.trim().parse::<usize>().ok()?;
        let last = len.checked_sub(1)?;
        let end = if end_str.trim().is_empty() {
            last
        } else {
            end_str.trim().parse::<usize>().ok()?.min(last)
        };
        (start <= end).then_some((start, end))
    }

    struct ServerHits {
        auth_head: AtomicUsize,
        auth_get: AtomicUsize,
        unauth: AtomicUsize,
        get_ranges: Mutex<Vec<String>>,
    }

    impl ServerHits {
        fn new() -> Self {
            Self {
                auth_head: AtomicUsize::new(0),
                auth_get: AtomicUsize::new(0),
                unauth: AtomicUsize::new(0),
                get_ranges: Mutex::new(Vec::new()),
            }
        }
    }

    struct ClientGuard {
        handles: Vec<thread::JoinHandle<()>>,
    }

    impl ClientGuard {
        fn new() -> Self {
            Self {
                handles: Vec::new(),
            }
        }

        fn push(&mut self, handle: thread::JoinHandle<()>) {
            self.handles.push(handle);
        }

        fn reap_finished(&mut self) {
            let mut index = 0;
            while index < self.handles.len() {
                if self.handles[index].is_finished() {
                    if let Err(payload) = self.handles.swap_remove(index).join() {
                        std::panic::resume_unwind(payload);
                    }
                } else {
                    index += 1;
                }
            }
        }
    }

    impl Drop for ClientGuard {
        fn drop(&mut self) {
            let mut first_panic: Option<Box<dyn Any + Send>> = None;
            for handle in self.handles.drain(..) {
                if let Err(payload) = handle.join()
                    && first_panic.is_none()
                {
                    first_panic = Some(payload);
                }
            }
            if !thread::panicking()
                && let Some(payload) = first_panic
            {
                std::panic::resume_unwind(payload);
            }
        }
    }

    fn handle_http_client(stream: &mut TcpStream, bytes: &[u8], hits: &ServerHits) {
        let wait = Duration::from_secs(5);
        if stream.set_nonblocking(false).is_err()
            || stream.set_read_timeout(Some(wait)).is_err()
            || stream.set_write_timeout(Some(wait)).is_err()
        {
            return;
        }
        let Some(head) = read_http_head(stream) else {
            return;
        };
        let authorized = header_value(&head, "authorization") == Some(TEST_AUTH_HEADER)
            && header_value(&head, "cookie") == Some(TEST_COOKIE_HEADER);
        if !authorized {
            hits.unauth.fetch_add(1, Ordering::Release);
            let _ = stream.write_all(
                b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            return;
        }

        let request_line = head.lines().next().unwrap_or_default();
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or_default();
        let target = parts.next().unwrap_or_default();
        if target != "/fixture.mkv" {
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            return;
        }
        if method == "HEAD" {
            hits.auth_head.fetch_add(1, Ordering::Release);
            let response_head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            let _ = stream.write_all(response_head.as_bytes());
            return;
        }
        if method != "GET" {
            let _ = stream.write_all(
                b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            return;
        }
        hits.auth_get.fetch_add(1, Ordering::Release);

        if let Some(range_value) = header_value(&head, "range") {
            hits.get_ranges
                .lock()
                .unwrap()
                .push(range_value.to_string());
            let Some((start, end)) = parse_byte_range(range_value, bytes.len()) else {
                let response_head = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                let _ = stream.write_all(response_head.as_bytes());
                return;
            };
            let response_head = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                bytes.len(),
                end - start + 1
            );
            if stream.write_all(response_head.as_bytes()).is_ok() {
                let _ = stream.write_all(&bytes[start..=end]);
            }
        } else {
            let response_head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            if stream.write_all(response_head.as_bytes()).is_ok() {
                let _ = stream.write_all(bytes);
            }
        }
    }

    struct AuthHttpFixtureServer {
        uri: String,
        hits: Arc<ServerHits>,
        shutdown: Arc<AtomicBool>,
        worker: Option<thread::JoinHandle<()>>,
    }

    impl AuthHttpFixtureServer {
        fn start(bytes: Vec<u8>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let uri = format!("http://{}/fixture.mkv", listener.local_addr().unwrap());
            let bytes = Arc::new(bytes);
            let hits = Arc::new(ServerHits::new());
            let shutdown = Arc::new(AtomicBool::new(false));
            let worker = {
                let hits = Arc::clone(&hits);
                let shutdown = Arc::clone(&shutdown);
                thread::spawn(move || {
                    let mut clients = ClientGuard::new();
                    while !shutdown.load(Ordering::Acquire) {
                        clients.reap_finished();
                        match listener.accept() {
                            Ok((mut stream, _)) => {
                                let bytes = Arc::clone(&bytes);
                                let hits = Arc::clone(&hits);
                                clients.push(thread::spawn(move || {
                                    handle_http_client(&mut stream, &bytes, &hits);
                                }));
                            }
                            Err(error)
                                if matches!(
                                    error.kind(),
                                    std::io::ErrorKind::WouldBlock
                                        | std::io::ErrorKind::Interrupted
                                        | std::io::ErrorKind::ConnectionAborted
                                        | std::io::ErrorKind::ConnectionReset
                                ) =>
                            {
                                thread::sleep(Duration::from_millis(2));
                            }
                            Err(error) => panic!("mock HTTP accept failed: {error}"),
                        }
                    }
                    drop(listener);
                })
            };
            Self {
                uri,
                hits,
                shutdown,
                worker: Some(worker),
            }
        }

        fn stop(&mut self) {
            self.shutdown.store(true, Ordering::Release);
            if let Some(worker) = self.worker.take() {
                let result = worker.join();
                if !thread::panicking() {
                    result.unwrap();
                }
            }
        }
    }

    impl Drop for AuthHttpFixtureServer {
        fn drop(&mut self) {
            self.stop();
        }
    }

    #[test]
    fn frames_measure_their_shares() {
        // A black frame with a red quarter.
        let mut pixels = vec![0u8; 16 * 3];
        for pixel in pixels.chunks_exact_mut(3).take(4) {
            pixel.copy_from_slice(&[229, 9, 20]);
        }
        let frame = measure(&pixels, 1.0);
        assert_eq!(frame.dark, 0.75);
        assert_eq!(frame.red_share, 0.25);
        assert_eq!(frame.white, 0.0);
        assert!(frame.red > frame.green && frame.red > frame.blue);
    }

    #[test]
    fn opening_profile_with_request_sends_http_headers_and_matches_local_file() {
        let fixture_path = playback_fixture_path();
        let bytes = std::fs::read(&fixture_path).unwrap();
        let mut server = AuthHttpFixtureServer::start(bytes);

        let request = MediaRequest::new(&server.uri)
            .with_http_headers(vec![
                ("Authorization".to_string(), TEST_AUTH_HEADER.to_string()),
                ("Cookie".to_string(), TEST_COOKIE_HEADER.to_string()),
            ])
            .with_http_read_ahead_bytes(64 * 1024)
            .with_http_back_buffer_bytes(16 * 1024);

        let http_frames = opening_profile_with_request(&request, 2.0, 4.0).unwrap();
        let local_frames = opening_profile(fixture_path.to_str().unwrap(), 2.0, 4.0).unwrap();
        server.stop();

        assert!(http_frames.len() >= 8);
        assert_eq!(http_frames[0].time, 0.0);
        assert!(http_frames.last().unwrap().time < 2.0);
        assert_eq!(http_frames, local_frames);
        assert!(server.hits.auth_head.load(Ordering::Acquire) >= 1);
        assert!(server.hits.auth_get.load(Ordering::Acquire) >= 2);
        assert!(
            server
                .hits
                .get_ranges
                .lock()
                .unwrap()
                .iter()
                .any(|range| range == "bytes=0-65535")
        );
        assert_eq!(server.hits.unauth.load(Ordering::Acquire), 0);
    }

    #[test]
    fn opening_profile_with_request_rejects_unauthorized_without_leaking_header_values() {
        let mut server = AuthHttpFixtureServer::start(Vec::new());

        let missing_err = opening_profile(&server.uri, 2.0, 4.0).unwrap_err();
        assert!(
            missing_err.contains("401"),
            "expected HTTP 401 error for missing headers, got: {missing_err}"
        );
        let after_missing = server.hits.unauth.load(Ordering::Acquire);
        assert!(after_missing >= 1);

        let sentinel = "wrong-secret-sentinel-999";
        let wrong_request = MediaRequest::new(&server.uri)
            .with_http_headers(vec![
                ("Authorization".to_string(), format!("Bearer {sentinel}")),
                ("Cookie".to_string(), TEST_COOKIE_HEADER.to_string()),
            ])
            .with_http_read_ahead_bytes(64 * 1024);
        let err = opening_profile_with_request(&wrong_request, 2.0, 4.0).unwrap_err();
        server.stop();

        assert!(err.contains("401"), "expected HTTP 401 error, got: {err}");
        assert!(!err.contains(sentinel), "error leaked credential: {err}");
        assert!(
            !err.contains(TEST_COOKIE_HEADER),
            "error leaked cookie: {err}"
        );
        assert_eq!(server.hits.auth_head.load(Ordering::Acquire), 0);
        assert_eq!(server.hits.auth_get.load(Ordering::Acquire), 0);
        assert!(server.hits.unauth.load(Ordering::Acquire) > after_missing);
    }

    #[test]
    fn opening_profile_with_request_honors_source_hint() {
        let fixture_path = playback_fixture_path();
        let http_on_file = MediaRequest {
            source_hint: MediaSourceHint::Http,
            ..MediaRequest::new(format!("file://{}", fixture_path.display()))
        };
        let err = opening_profile_with_request(&http_on_file, 1.0, 2.0).unwrap_err();
        assert!(
            err.contains("unsupported source URI"),
            "unexpected error for Http hint on file URI: {err}"
        );

        let bytes = std::fs::read(&fixture_path).unwrap();
        let mut server = AuthHttpFixtureServer::start(bytes);
        let local_on_http = MediaRequest {
            source_hint: MediaSourceHint::LocalFile,
            ..MediaRequest::new(&server.uri).with_http_headers(vec![
                ("Authorization".into(), TEST_AUTH_HEADER.into()),
                ("Cookie".into(), TEST_COOKIE_HEADER.into()),
            ])
        };
        let err = opening_profile_with_request(&local_on_http, 1.0, 2.0).unwrap_err();
        server.stop();

        assert!(
            err.contains("io error:"),
            "expected local I/O error for LocalFile hint on HTTP URI, got: {err}"
        );
        assert!(
            !err.contains("http error:"),
            "unexpected HTTP error for LocalFile hint: {err}"
        );
        assert_eq!(server.hits.auth_head.load(Ordering::Acquire), 0);
        assert_eq!(server.hits.auth_get.load(Ordering::Acquire), 0);
        assert_eq!(server.hits.unauth.load(Ordering::Acquire), 0);
    }

    #[test]
    fn opening_profile_with_request_ignores_start_position_and_local_http_headers() {
        let fixture_path = playback_fixture_path();
        let path_str = fixture_path.to_str().unwrap();
        let expected = opening_profile(path_str, 2.0, 4.0).unwrap();

        let request = MediaRequest::new(path_str)
            .with_start_position(Some(Duration::from_secs(4)))
            .with_http_headers(vec![("Authorization".into(), TEST_AUTH_HEADER.into())])
            .with_http_read_ahead_bytes(64 * 1024)
            .with_http_back_buffer_bytes(16 * 1024);
        let actual = opening_profile_with_request(&request, 2.0, 4.0).unwrap();

        assert!(!actual.is_empty());
        assert_eq!(actual, expected);
    }

    #[test]
    fn opening_profile_rejects_non_finite_parameters() {
        let fixture_path = playback_fixture_path();
        let path_str = fixture_path.to_str().unwrap();
        let request = MediaRequest::new(path_str);

        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let err = opening_profile_with_request(&request, invalid, 4.0).unwrap_err();
            assert!(
                err.contains("duration must be finite"),
                "unexpected error for duration {invalid}: {err}"
            );

            let err = opening_profile_with_request(&request, 2.0, invalid).unwrap_err();
            assert!(
                err.contains("sample rate must be finite"),
                "unexpected error for sample rate {invalid}: {err}"
            );

            let err = opening_profile(path_str, invalid, 4.0).unwrap_err();
            assert!(
                err.contains("duration must be finite"),
                "unexpected error for opening_profile duration {invalid}: {err}"
            );

            let err = opening_profile(path_str, 2.0, invalid).unwrap_err();
            assert!(
                err.contains("sample rate must be finite"),
                "unexpected error for opening_profile sample rate {invalid}: {err}"
            );
        }
    }
}

#[cfg(test)]
mod real {
    /// `ERIKA_OPENING_SAMPLE=/path/video.mkv cargo test -p erika opening::real -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn profile_a_real_video() {
        let path = std::env::var("ERIKA_OPENING_SAMPLE").expect("ERIKA_OPENING_SAMPLE");
        let uri = format!("file://{path}");
        for frame in super::opening_profile(&uri, 8.0, 2.0).unwrap() {
            println!(
                "{:5.2}s luma {:.2} rgb {:.2} {:.2} {:.2} dark {:.2} white {:.2} red {:.2}",
                frame.time,
                frame.luma,
                frame.red,
                frame.green,
                frame.blue,
                frame.dark,
                frame.white,
                frame.red_share
            );
        }
    }
}
