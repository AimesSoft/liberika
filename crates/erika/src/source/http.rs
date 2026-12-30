//! Cancellation boundary for persistent HTTP read-ahead streams.
//!
//! Foreground and persistent background reads use reqwest on one shared Tokio
//! runtime. Cancellation drops the request future and interrupts connect, TLS,
//! response headers, and response body waits. System DNS resolution already
//! running in a blocking resolver may finish separately.

use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tokio::runtime::{Builder, Runtime};
use tokio_util::sync::CancellationToken;

use super::{Result, SourceError};

/// One open's retry and interruption capability.
/// Commit and cancellation are serialized; sealed handles cannot affect playback.
#[derive(Clone, Debug, Default)]
pub struct ColdOpenCancellation(Arc<Mutex<ColdOpenState>>);

/// An already reserved open capability. This deliberately has no Clone
/// implementation and cannot be constructed outside the cancellation factory.
#[derive(Debug)]
pub struct ClaimedColdOpenCancellation(ColdOpenCancellation);

impl ClaimedColdOpenCancellation {
    pub(crate) fn into_inner(self) -> ColdOpenCancellation {
        self.0
    }
}

#[derive(Debug, Default)]
struct ColdOpenState {
    used: bool,
    cancelled: bool,
    sealed: bool,
    claimed: bool,
    metadata_backoff: bool,
    source: Option<SourceCancellation>,
}

impl ColdOpenCancellation {
    /// Reserve this one-shot capability before touching a presenter. Two opens
    /// must never bind the same capability to different sources.
    pub fn claim(&self) -> Option<ClaimedColdOpenCancellation> {
        let mut state = self.0.lock().unwrap();
        if state.used || state.sealed {
            return None;
        }
        state.used = true;
        Some(ClaimedColdOpenCancellation(self.clone()))
    }

    /// Cancel only a retry. Ordinary in-flight requests can still complete.
    pub fn cancel(&self) {
        self.request_cancellation(false);
    }

    /// Abandon this open, including network I/O already in progress.
    pub fn interrupt(&self) {
        self.request_cancellation(true);
    }

    fn request_cancellation(&self, interrupt_io: bool) {
        let mut state = self.0.lock().unwrap();
        if !state.sealed {
            state.cancelled = true;
            if interrupt_io || state.claimed || state.metadata_backoff {
                state.claimed = true;
                if let Some(source) = &state.source {
                    source.cancel();
                }
            }
        }
    }

    /// Seal success or failure before publication. Later cancellation is harmless.
    pub fn finish(&self) -> bool {
        let mut state = self.0.lock().unwrap();
        state.sealed = true;
        state.source = None;
        !state.cancelled || !state.claimed
    }

    pub fn is_cancelled(&self) -> bool {
        let state = self.0.lock().unwrap();
        state.cancelled && state.claimed
    }

    pub(super) fn bind_source(&self, source: SourceCancellation) {
        let mut state = self.0.lock().unwrap();
        if state.sealed {
            return;
        }
        if state.cancelled && state.claimed {
            // Stop/replacement can arrive before the owner starts the open.
            source.cancel();
        }
        state.source = Some(source);
    }

    /// Expose only the existing metadata sleep to cancellation, without
    /// consuming the later media GET's one-shot retry capability.
    pub(super) async fn metadata_backoff(&self, duration: Duration) -> Result<()> {
        struct Window<'a> {
            state: &'a Mutex<ColdOpenState>,
        }
        impl Drop for Window<'_> {
            fn drop(&mut self) {
                self.state.lock().unwrap().metadata_backoff = false;
            }
        }
        let window = {
            let mut state = self.0.lock().unwrap();
            if state.sealed || state.claimed {
                None
            } else if state.cancelled {
                state.claimed = true;
                if let Some(source) = &state.source {
                    source.cancel();
                }
                return Err(SourceError::Cancelled);
            } else {
                state.metadata_backoff = true;
                Some(Window { state: &self.0 })
            }
        };
        tokio::time::sleep(duration).await;
        drop(window);
        Ok(())
    }

    pub(super) async fn wait(&self, duration: Duration) -> Result<()> {
        {
            let mut state = self.0.lock().unwrap();
            if state.sealed || state.claimed {
                return Err(SourceError::Http("cold-open retry unavailable".into()));
            }
            state.claimed = true;
            if state.cancelled {
                if let Some(source) = &state.source {
                    source.cancel();
                }
                return Err(SourceError::Cancelled);
            }
        }
        tokio::time::sleep(duration).await;
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct SourceCancellation(Arc<Mutex<CancellationState>>);

#[derive(Debug)]
struct CancellationState {
    token: CancellationToken,
    closed: bool,
    generation: u64,
}

impl Default for SourceCancellation {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(CancellationState {
            token: CancellationToken::new(),
            closed: false,
            generation: 0,
        })))
    }
}

impl SourceCancellation {
    pub fn cancel(&self) {
        let mut state = self.0.lock().expect("source cancellation mutex poisoned");
        state.closed = true;
        state.token.cancel();
    }

    pub(crate) fn interrupt(&self) -> u64 {
        let mut state = self.0.lock().expect("source cancellation mutex poisoned");
        state.token.cancel();
        state.generation = state.generation.wrapping_add(1);
        state.generation
    }

    pub(crate) fn resume(&self, generation: u64) {
        let mut state = self.0.lock().expect("source cancellation mutex poisoned");
        if !state.closed && state.generation == generation && state.token.is_cancelled() {
            state.token = CancellationToken::new();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.token().is_cancelled()
    }

    fn child(&self) -> Self {
        Self(Arc::new(Mutex::new(CancellationState {
            token: self.token().child_token(),
            closed: false,
            generation: 0,
        })))
    }

    fn token(&self) -> CancellationToken {
        self.0
            .lock()
            .expect("source cancellation mutex poisoned")
            .token
            .clone()
    }
}

#[derive(Clone)]
pub(super) struct HttpIo {
    pub(super) client: reqwest::Client,
    pub(super) cancellation: SourceCancellation,
    pub(super) cold_open: Option<ColdOpenCancellation>,
}

impl HttpIo {
    pub(super) fn new() -> Self {
        Self {
            client: shared_client().clone(),
            cancellation: SourceCancellation::default(),
            cold_open: None,
        }
    }

    /// An I/O handle that sends every request through `proxy`. `None` is
    /// [`Self::new`]: the shared client, which follows `HTTP_PROXY` and friends.
    pub(super) fn with_proxy(proxy: Option<&HttpProxy>) -> Self {
        let Some(proxy) = proxy else {
            return Self::new();
        };
        Self {
            client: proxy_client(proxy),
            cancellation: SourceCancellation::default(),
            cold_open: None,
        }
    }

    pub(super) fn child(&self) -> Self {
        Self {
            client: self.client.clone(),
            cancellation: self.cancellation.child(),
            cold_open: None,
        }
    }

    pub(super) fn client(&self) -> &reqwest::Client {
        &self.client
    }

    pub(super) fn cancel(&self) {
        self.cancellation.cancel();
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    pub(super) fn run<T: Send + 'static>(
        &self,
        future: impl Future<Output = Result<T>> + Send + 'static,
    ) -> Result<T> {
        let cancellation = self.cancellation.token();
        let (sender, receiver) = crossbeam_channel::bounded(1);
        runtime().spawn(async move {
            // Keep the future in a narrower scope so its response, socket, and
            // partial buffers are dropped before completion is published to
            // the synchronous caller.
            let result = {
                tokio::pin!(future);
                tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => Err(SourceError::Cancelled),
                    result = &mut future => result,
                }
            };
            let _ = sender.send(result);
        });
        receiver
            .recv()
            .unwrap_or_else(|_| Err(SourceError::Http("HTTP worker stopped".to_string())))
    }

    pub(super) fn wait_cancelled(&self, duration: Duration) -> bool {
        self.run(async move {
            tokio::time::sleep(duration).await;
            Ok(())
        })
        .is_err()
    }
}

fn shared_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()
            .expect("build HTTP client")
    })
}

/// An explicit `http://host[:port]` forward proxy for one open.
///
/// Both `http` and `https` origins use it (`https` through `CONNECT`). Setting
/// one replaces the environment proxy for that open instead of adding to it,
/// and loopback origins are never sent to it. No authentication is supported.
///
/// Errors never repeat the input: it may carry credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct HttpProxy {
    url: String,
}

impl std::fmt::Debug for HttpProxy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("HttpProxy(..)")
    }
}

impl HttpProxy {
    /// Parses `http://host[:port]` (one trailing `/` is tolerated). The raw
    /// text is checked before any URL normalisation, so nothing that a URL
    /// parser would silently rewrite (`/a/..`, an empty `@`) gets through,
    /// and only strings the request layer is guaranteed to accept remain.
    /// Anything else is an error with a fixed reason. Surrounding whitespace
    /// is ignored; callers treat an empty string as "unset" before calling.
    pub fn parse(value: &str) -> Result<Self> {
        let invalid = |reason: &str| {
            SourceError::Http(format!(
                "invalid HTTP proxy: {reason}; expected http://host:port"
            ))
        };
        let value = value.trim();
        let Some((scheme, rest)) = value.split_once("://") else {
            return Err(invalid("missing the `http://` scheme"));
        };
        if !scheme.eq_ignore_ascii_case("http") {
            return Err(invalid("only `http://` proxies are supported"));
        }
        let authority = rest.strip_suffix('/').unwrap_or(rest);
        if authority.contains('@') {
            return Err(invalid("proxy authentication is not supported"));
        }
        if authority.contains(['/', '?', '#', '\\']) {
            return Err(invalid("must not have a path, query or fragment"));
        }
        let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
            let (inner, tail) = bracketed
                .split_once(']')
                .ok_or_else(|| invalid("the host is not valid"))?;
            let ip: std::net::Ipv6Addr = inner
                .parse()
                .map_err(|_| invalid("the host is not valid"))?;
            let port = match tail {
                "" => None,
                tail => Some(
                    tail.strip_prefix(':')
                        .ok_or_else(|| invalid("the host is not valid"))?,
                ),
            };
            (format!("[{ip}]"), port)
        } else {
            let (host, port) = match authority.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            };
            if !valid_proxy_host(host) {
                return Err(invalid("the host is not valid"));
            }
            (host.to_ascii_lowercase(), port)
        };
        let port = match port {
            None => 80,
            Some(port)
                if !port.is_empty()
                    && port.len() <= 5
                    && port.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                match port.parse::<u16>() {
                    Ok(port) if port > 0 => port,
                    _ => return Err(invalid("the port is not valid")),
                }
            }
            Some(_) => return Err(invalid("the port is not valid")),
        };
        let url = format!("http://{host}:{port}");
        // reqwest drops a proxy it can't convert on every request, which would
        // send the media straight to the origin; check the same conversion now.
        reqwest::Proxy::all(url.as_str()).map_err(|_| invalid("the host is not valid"))?;
        Ok(Self { url })
    }

    /// The normalized `http://host:port` form.
    pub fn as_str(&self) -> &str {
        &self.url
    }
}

/// An IPv4 address or a DNS name of letters, digits, `-` and `_` (one trailing
/// dot allowed); no empty labels, no quotes, no percent signs, nothing a URI
/// parser could disagree about.
fn valid_proxy_host(host: &str) -> bool {
    if host.parse::<std::net::Ipv4Addr>().is_ok() {
        return true;
    }
    let name = host.strip_suffix('.').unwrap_or(host);
    !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
}

/// Whether the proxy cannot carry this origin: loopback hosts are reached
/// directly, so a local media server keeps working with a proxy configured.
/// Decided on the parsed host, so `localhost.`, `*.localhost`, `::1` and
/// `::ffff:127.0.0.1` all count.
fn is_loopback_origin(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<std::net::Ipv6Addr>() {
        return ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|ip| ip.is_loopback());
    }
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
        return ip.is_loopback();
    }
    let domain = host.trim_end_matches('.').to_ascii_lowercase();
    domain == "localhost" || domain.ends_with(".localhost")
}

/// A client dedicated to one media source, so its connections and its proxy
/// setting die with it instead of accumulating process-wide.
fn proxy_client(proxy: &HttpProxy) -> reqwest::Client {
    proxy_builder(proxy)
        .build()
        .expect("build HTTP proxy client")
}

fn proxy_builder(proxy: &HttpProxy) -> reqwest::ClientBuilder {
    let target = proxy.url.clone();
    let route =
        reqwest::Proxy::custom(move |url| (!is_loopback_origin(url)).then(|| target.clone()));
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .proxy(route)
}

// The playlist controls every nested URL. Never let a redirect take
// application-defined headers (including API keys) to a different origin.
pub(super) fn hls_client(proxy: Option<&HttpProxy>) -> reqwest::Result<reqwest::Client> {
    let builder = proxy.map_or_else(reqwest::Client::builder, proxy_builder);
    builder
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let url = attempt.url();
            if attempt.previous().len() >= 10
                || !url.username().is_empty()
                || url.password().is_some()
                || !attempt
                    .previous()
                    .first()
                    .is_some_and(|root| root.origin() == url.origin())
            {
                attempt.error("HLS redirect rejected")
            } else {
                attempt.follow()
            }
        }))
        .build()
}

fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("erika-http-io")
            .enable_all()
            .build()
            .expect("create HTTP I/O runtime")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_interrupt_cannot_resume_newer_or_terminal_cancellation() {
        let cancellation = SourceCancellation::default();
        let first = cancellation.interrupt();
        let latest = cancellation.interrupt();
        cancellation.resume(first);
        assert!(cancellation.is_cancelled());
        cancellation.resume(latest);
        assert!(!cancellation.is_cancelled());
        cancellation.cancel();
        cancellation.resume(latest);
        assert!(cancellation.is_cancelled());
    }

    #[test]
    fn cancellation_drops_operation_resources_before_returning() {
        struct Resource(std::sync::mpsc::Sender<()>);
        impl Drop for Resource {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }

        let io = HttpIo::new();
        let cancellation = io.cancellation.clone();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            io.run(async move {
                let _resource = Resource(dropped_tx);
                started_tx.send(()).unwrap();
                std::future::pending::<Result<()>>().await
            })
        });
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        cancellation.cancel();
        assert!(matches!(
            worker.join().unwrap(),
            Err(SourceError::Cancelled)
        ));
        assert!(dropped_rx.try_recv().is_ok());
    }

    #[test]
    fn http_proxy_accepts_only_plain_http_endpoints() {
        for (input, normalized) in [
            ("http://127.0.0.1:7890", "http://127.0.0.1:7890"),
            ("  http://proxy.local:8080/ ", "http://proxy.local:8080"),
            ("HTTP://Proxy.Local:3128", "http://proxy.local:3128"),
            ("http://proxy.local", "http://proxy.local:80"),
            ("http://proxy.local.:8080", "http://proxy.local.:8080"),
            ("http://my_proxy-1:1", "http://my_proxy-1:1"),
            ("http://[::1]:8080", "http://[::1]:8080"),
            ("http://[2001:DB8::1]", "http://[2001:db8::1]:80"),
            ("http://proxy.local:65535", "http://proxy.local:65535"),
        ] {
            assert_eq!(HttpProxy::parse(input).unwrap().as_str(), normalized);
        }
        for (input, reason) in [
            ("", "missing the `http://` scheme"),
            ("127.0.0.1:7890", "missing the `http://` scheme"),
            ("https://proxy.local:443", "only `http://` proxies"),
            ("socks5://127.0.0.1:1080", "only `http://` proxies"),
            (
                "http://u:p@proxy.local:80",
                "authentication is not supported",
            ),
            (
                "http://@proxy.local:8080",
                "authentication is not supported",
            ),
            ("http://proxy.local:80/x", "must not have a path"),
            ("http://proxy.example:8080/a/..", "must not have a path"),
            ("http://proxy.local:80//", "must not have a path"),
            ("http://proxy.local:80?a=1", "must not have a path"),
            ("http://proxy.local:80#f", "must not have a path"),
            ("http://:8080", "the host is not valid"),
            ("http://pro\"xy.local:80", "the host is not valid"),
            ("http://proxy local:80", "the host is not valid"),
            ("http://pro%78y.local:80", "the host is not valid"),
            ("http://proxy..local:80", "the host is not valid"),
            ("http://[::1:80", "the host is not valid"),
            ("http://[::1]x:80", "the host is not valid"),
            ("http://[not-ip]:80", "the host is not valid"),
            ("http://proxy.local:", "the port is not valid"),
            ("http://proxy.local:0", "the port is not valid"),
            ("http://proxy.local:99999", "the port is not valid"),
            ("http://proxy.local:8o", "the port is not valid"),
            ("http://proxy.local:+80", "the port is not valid"),
            ("http://proxy.local\0:80", "the host is not valid"),
            ("http://256.0.0.1:8080", "the host is not valid"),
            ("http://1.2.3.999:8080", "the host is not valid"),
        ] {
            let message = HttpProxy::parse(input).unwrap_err().to_string();
            assert!(message.contains(reason), "{input:?}: {message}");
            assert!(
                message.contains("invalid HTTP proxy"),
                "{input:?}: {message}"
            );
            assert!(
                message.contains("expected http://host:port"),
                "{input:?}: {message}"
            );
        }
    }

    #[test]
    fn http_proxy_errors_and_debug_never_repeat_the_input() {
        for input in [
            "http://user:s3cret@proxy.local:80",
            "socks5://user:s3cret@proxy.local:80",
            "https://user:s3cret@proxy.local:80",
            "http://proxy.local:s3cret",
            "http://s3cret\"@x",
        ] {
            let message = HttpProxy::parse(input).unwrap_err().to_string();
            assert!(
                !message.contains("s3cret") && !message.contains("user"),
                "{message}"
            );
        }
        let proxy = HttpProxy::parse("http://proxy.local:80").unwrap();
        assert!(!format!("{proxy:?}").contains("proxy.local"));
    }

    #[test]
    fn loopback_origins_are_decided_on_the_parsed_host() {
        for loopback in [
            "http://localhost/",
            "http://LOCALHOST:8080/",
            "http://localhost./",
            "http://media.localhost/",
            "http://127.0.0.1/",
            "http://127.9.9.9:81/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[0:0:0:0:0:ffff:7f00:1]:9/",
        ] {
            let url = reqwest::Url::parse(loopback).unwrap();
            assert!(is_loopback_origin(&url), "{loopback}");
        }
        for remote in [
            "http://example.com/",
            "http://notlocalhost/",
            "http://localhost.example.com/",
            "http://10.0.0.1/",
            "http://[2001:db8::1]/",
            "http://[::ffff:10.0.0.1]/",
        ] {
            let url = reqwest::Url::parse(remote).unwrap();
            assert!(!is_loopback_origin(&url), "{remote}");
        }
    }
}
