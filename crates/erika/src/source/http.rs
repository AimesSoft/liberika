//! Cancellation boundary for persistent HTTP read-ahead streams.
//!
//! Foreground and persistent background reads use reqwest on one shared Tokio
//! runtime. Cancellation drops the request future and interrupts connect, TLS,
//! response headers, and response body waits. System DNS resolution already
//! running in a blocking resolver may finish separately.

use std::collections::HashMap;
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpProxy {
    url: String,
}

impl HttpProxy {
    /// Parses `http://host[:port]`. Anything else (`https://`, `socks5://`, a
    /// path, credentials, no scheme) is an error that names the problem.
    /// Surrounding whitespace is ignored; callers treat an empty string as
    /// "unset" before calling this.
    pub fn parse(value: &str) -> Result<Self> {
        let value = value.trim();
        let invalid = |reason: &str| {
            SourceError::Http(format!(
                "invalid HTTP proxy `{value}`: {reason}; expected http://host:port"
            ))
        };
        let (scheme, _) = value
            .split_once("://")
            .ok_or_else(|| invalid("missing the `http://` scheme"))?;
        if !scheme.eq_ignore_ascii_case("http") {
            return Err(invalid(&format!(
                "unsupported scheme `{scheme}` (only `http://` proxies are supported)"
            )));
        }
        let url = reqwest::Url::parse(value).map_err(|_| invalid("not a valid URL"))?;
        if !url.username().is_empty() || url.password().is_some() {
            return Err(invalid("proxy authentication is not supported"));
        }
        if !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some() {
            return Err(invalid("must not have a path, query or fragment"));
        }
        let Some(host) = url.host_str().filter(|host| !host.is_empty()) else {
            return Err(invalid("missing host"));
        };
        let port = url.port_or_known_default().unwrap_or(80);
        Ok(Self {
            url: format!("http://{host}:{port}"),
        })
    }

    /// The normalized `http://host:port` form.
    pub fn as_str(&self) -> &str {
        &self.url
    }
}

/// Never proxied: the proxy cannot reach the host's own loopback, and local
/// media servers must keep working with a proxy configured.
const PROXY_BYPASS: &str = "localhost,127.0.0.0/8,::1";

fn proxy_client(proxy: &HttpProxy) -> reqwest::Client {
    static CLIENTS: OnceLock<Mutex<HashMap<String, reqwest::Client>>> = OnceLock::new();
    let mut clients = CLIENTS
        .get_or_init(Mutex::default)
        .lock()
        .expect("proxy client cache poisoned");
    clients
        .entry(proxy.url.clone())
        .or_insert_with(|| {
            let proxy = reqwest::Proxy::all(&proxy.url)
                .expect("validated proxy URL")
                .no_proxy(reqwest::NoProxy::from_string(PROXY_BYPASS));
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .proxy(proxy)
                .build()
                .expect("build HTTP proxy client")
        })
        .clone()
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
            ("http://[::1]:8080", "http://[::1]:8080"),
        ] {
            assert_eq!(HttpProxy::parse(input).unwrap().as_str(), normalized);
        }
        for (input, reason) in [
            ("", "missing the `http://` scheme"),
            ("127.0.0.1:7890", "missing the `http://` scheme"),
            ("https://proxy.local:443", "unsupported scheme `https`"),
            ("socks5://127.0.0.1:1080", "unsupported scheme `socks5`"),
            (
                "http://u:p@proxy.local:80",
                "authentication is not supported",
            ),
            ("http://proxy.local:80/x", "must not have a path"),
            ("http://proxy.local:80?a=1", "must not have a path"),
            ("http://:8080", "not a valid URL"),
            ("http://proxy.local:99999", "not a valid URL"),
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
}
