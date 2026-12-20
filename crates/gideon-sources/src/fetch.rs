//! HTTP fetching abstraction.
//!
//! Network access goes through the [`Fetcher`] trait so everything above it
//! (list parsing, source resolution, chapter downloads) can be tested with
//! canned responses and no network.

use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use url::Url;

use crate::{Error, Result};

/// Transient network failures are retried this many times before giving up:
/// a dropped packet or a Wi-Fi hiccup mid-download then heals itself instead
/// of failing the whole action (or, for a chapter, the whole CBZ).
const RETRY_ATTEMPTS: u32 = 3;

/// Backoff before retry N (1-indexed): 0.5s, 1s. The last attempt doesn't
/// sleep afterwards.
fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(500 * (1 << (attempt.saturating_sub(1)).min(4)))
}

/// One fetch attempt's failure, tagged for the retry loop: a transient
/// transport error is worth retrying; an HTTP/status error is not.
enum Attempt {
    Transient(Error),
    Permanent(Error),
}

/// Run `attempt` up to `attempts` times (at least once), sleeping (via
/// `sleep`) between transient failures. Permanent failures return
/// immediately. Split out from the network so the retry policy is
/// unit-testable.
fn with_retry<T>(
    sleep: impl Fn(Duration),
    attempts: u32,
    mut attempt: impl FnMut(u32) -> std::result::Result<T, Attempt>,
) -> Result<T> {
    let attempts = attempts.max(1);
    let mut last = Error::Offline;
    for n in 1..=attempts {
        match attempt(n) {
            Ok(value) => return Ok(value),
            Err(Attempt::Permanent(e)) => return Err(e),
            Err(Attempt::Transient(e)) => {
                last = e;
                if n < attempts {
                    sleep(backoff(n));
                }
            }
        }
    }
    Err(last)
}

/// A download in progress, shared with whoever shows it: the bytes received
/// so far, the size the server announced, and a switch that cancels it.
///
/// [`UreqFetcher::get_with_transfer`] fills it in from its own thread; the
/// UI reads it and may call [`Transfer::cancel`] at any time.
#[derive(Debug, Default)]
pub struct Transfer {
    received: AtomicU64,
    /// The announced size; 0 when the server sent none.
    total: AtomicU64,
    cancelled: AtomicBool,
}

impl Transfer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes received so far, and the whole size when the server said it.
    pub fn progress(&self) -> (u64, Option<u64>) {
        let total = self.total.load(Ordering::Relaxed);
        (
            self.received.load(Ordering::Relaxed),
            (total > 0).then_some(total),
        )
    }

    /// Stop the download: the fetch gives up at its next chunk (or retry)
    /// with [`Error::Cancelled`].
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// A (new) response began: nothing received yet, of `total` bytes.
    pub fn begin(&self, total: Option<u64>) {
        self.received.store(0, Ordering::Relaxed);
        self.total.store(total.unwrap_or(0), Ordering::Relaxed);
    }

    /// `bytes` more arrived.
    pub fn advance(&self, bytes: u64) {
        self.received.fetch_add(bytes, Ordering::Relaxed);
    }
}

/// Minimal HTTP GET abstraction.
pub trait Fetcher {
    fn get(&self, url: &Url) -> Result<Vec<u8>>;
}

/// How long one fetcher waits on the network, and how often it tries.
///
/// ureq 2 sets no read timeout and leaves connecting to the OS (about 30 s
/// on Linux and macOS), so without one a blackholed host holds a fetch for
/// minutes once retries are counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FetchPolicy {
    /// Ceiling on resolving and connecting to the host.
    pub connect_timeout: Duration,
    /// Ceiling on any single read — between bytes, not for the whole body,
    /// so a large file that keeps arriving is never cut off.
    pub read_timeout: Duration,
    /// Total attempts, the first included (see [`with_retry`]).
    pub attempts: u32,
}

impl FetchPolicy {
    /// For work the user asked for: source lists, covers, catalogues and OTA
    /// bundles. Generous enough for a slow Wi-Fi link and a multi-megabyte
    /// download, but finite.
    pub const DEFAULT: Self = Self {
        connect_timeout: Duration::from_secs(10),
        read_timeout: Duration::from_secs(30),
        attempts: RETRY_ATTEMPTS,
    };

    /// For lookups nobody is waiting on (MyAnimeList metadata): a dead or
    /// blackholed host must cost seconds, and one retry covers a dropped
    /// packet. Worst case is about 2 × 4 s plus a 0.5 s backoff.
    pub const BEST_EFFORT: Self = Self {
        connect_timeout: Duration::from_secs(4),
        read_timeout: Duration::from_secs(8),
        attempts: 2,
    };
}

impl Default for FetchPolicy {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Real fetcher backed by `ureq`.
pub struct UreqFetcher {
    agent: ureq::Agent,
    policy: FetchPolicy,
}

impl Default for UreqFetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl UreqFetcher {
    /// A fetcher with [`FetchPolicy::DEFAULT`].
    pub fn new() -> Self {
        Self::with_policy(FetchPolicy::DEFAULT)
    }

    /// A fetcher with its own timeouts and attempt budget.
    pub fn with_policy(policy: FetchPolicy) -> Self {
        let agent = ureq::AgentBuilder::new()
            .user_agent(concat!("gideon/", env!("CARGO_PKG_VERSION")))
            .tls_config(std::sync::Arc::new(tls_config()))
            .timeout_connect(policy.connect_timeout)
            .timeout_read(policy.read_timeout)
            .build();
        Self { agent, policy }
    }

    /// The timeouts and attempt budget this fetcher was built with.
    pub fn policy(&self) -> FetchPolicy {
        self.policy
    }
}

/// TLS roots: the embedded Mozilla store (always present and current at
/// build time — Kobo firmware ships an outdated CA bundle that can't
/// validate modern chains) merged with whatever system certs exist (so
/// corporate/proxy CAs keep working).
fn tls_config() -> rustls::ClientConfig {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Ok(certs) = rustls_native_certs::load_native_certs() {
        for cert in certs {
            let _ = roots.add(cert);
        }
    }
    rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth()
}

impl UreqFetcher {
    /// One GET attempt, classifying its failure for the retry loop. A
    /// transport error (no route, DNS, timeout, dropped connection mid-body)
    /// is transient → [`Error::Offline`] once retries are exhausted; an HTTP
    /// status error is permanent and keeps its detail.
    fn fetch_once(&self, url: &Url) -> std::result::Result<Vec<u8>, Attempt> {
        self.fetch_once_with(url, None)
    }

    /// [`Self::fetch_once`], reporting into `transfer` (when given) as the
    /// body arrives and giving up as soon as it is cancelled.
    fn fetch_once_with(
        &self,
        url: &Url,
        transfer: Option<&Transfer>,
    ) -> std::result::Result<Vec<u8>, Attempt> {
        let mut request = self.agent.get(url.as_str());
        // Authenticate GitHub API requests when a token is provided —
        // required for OTA update checks against private repositories.
        if url.domain() == Some("api.github.com") {
            if let Ok(token) = std::env::var("GIDEON_GITHUB_TOKEN") {
                request = request.set("Authorization", &format!("Bearer {token}"));
            }
        }
        let response = match request.call() {
            Ok(response) => response,
            // Transport = the network itself failed (unreachable, DNS,
            // timeout): retry, then surface as "offline".
            Err(ureq::Error::Transport(_)) => return Err(Attempt::Transient(Error::Offline)),
            // A status code came back: the network works, the server said no.
            Err(e @ ureq::Error::Status(..)) => {
                return Err(Attempt::Permanent(Error::Fetch {
                    url: url.to_string(),
                    message: e.to_string(),
                }))
            }
        };

        let Some(transfer) = transfer else {
            let mut buf = Vec::new();
            return match response.into_reader().read_to_end(&mut buf) {
                Ok(_) => Ok(buf),
                // The connection dropped mid-body: a retry usually completes.
                Err(_) => Err(Attempt::Transient(Error::Offline)),
            };
        };
        let total = response
            .header("Content-Length")
            .and_then(|v| v.trim().parse::<u64>().ok());
        transfer.begin(total);
        // Never trust the announced size for more than a hint.
        let mut buf = Vec::with_capacity(total.unwrap_or(0).min(256 << 20) as usize);
        let mut reader = response.into_reader();
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            if transfer.is_cancelled() {
                return Err(Attempt::Permanent(Error::Cancelled));
            }
            match reader.read(&mut chunk) {
                Ok(0) => return Ok(buf),
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    transfer.advance(n as u64);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Err(Attempt::Transient(Error::Offline)),
            }
        }
    }

    /// GET `url` as [`Fetcher::get`] does (same retries), reporting the
    /// body's progress into `transfer` and stopping with
    /// [`Error::Cancelled`] once it is cancelled — between chunks, and
    /// during the pause before a retry.
    pub fn get_with_transfer(&self, url: &Url, transfer: &Transfer) -> Result<Vec<u8>> {
        let pause = |d: Duration| {
            let step = Duration::from_millis(50);
            let mut left = d;
            while !left.is_zero() && !transfer.is_cancelled() {
                let nap = left.min(step);
                std::thread::sleep(nap);
                left -= nap;
            }
        };
        with_retry(pause, self.policy.attempts, |_| {
            if transfer.is_cancelled() {
                return Err(Attempt::Permanent(Error::Cancelled));
            }
            self.fetch_once_with(url, Some(transfer))
        })
    }
}

impl Fetcher for UreqFetcher {
    fn get(&self, url: &Url) -> Result<Vec<u8>> {
        with_retry(std::thread::sleep, self.policy.attempts, |_| {
            self.fetch_once(url)
        })
    }
}

/// In-memory fetcher for tests: maps exact URLs to canned bodies.
#[derive(Default)]
pub struct FakeFetcher {
    responses: HashMap<String, Vec<u8>>,
}

impl FakeFetcher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, url: &str, body: impl Into<Vec<u8>>) -> Self {
        self.responses.insert(url.to_string(), body.into());
        self
    }
}

impl Fetcher for FakeFetcher {
    fn get(&self, url: &Url) -> Result<Vec<u8>> {
        self.responses
            .get(url.as_str())
            .cloned()
            .ok_or_else(|| Error::Fetch {
                url: url.to_string(),
                message: "no canned response".into(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// A no-op sleeper so retry tests don't actually wait.
    fn no_sleep(_: Duration) {}

    #[test]
    fn retry_returns_on_first_success() {
        let calls = Cell::new(0);
        let out: Result<u8> = with_retry(no_sleep, RETRY_ATTEMPTS, |_| {
            calls.set(calls.get() + 1);
            Ok(7)
        });
        assert_eq!(out.unwrap(), 7);
        assert_eq!(calls.get(), 1, "no retries once it succeeds");
    }

    #[test]
    fn retry_recovers_after_transient_failures() {
        // Fails transiently twice, then succeeds on the third attempt.
        let calls = Cell::new(0);
        let out: Result<u8> = with_retry(no_sleep, RETRY_ATTEMPTS, |n| {
            calls.set(calls.get() + 1);
            if n < 3 {
                Err(Attempt::Transient(Error::Offline))
            } else {
                Ok(42)
            }
        });
        assert_eq!(out.unwrap(), 42);
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn retry_gives_up_after_the_attempt_limit_as_offline() {
        let calls = Cell::new(0);
        let out: Result<u8> = with_retry(no_sleep, RETRY_ATTEMPTS, |_| {
            calls.set(calls.get() + 1);
            Err(Attempt::Transient(Error::Offline))
        });
        assert!(matches!(out, Err(Error::Offline)));
        assert_eq!(
            calls.get(),
            RETRY_ATTEMPTS as i32,
            "exactly the attempt cap"
        );
    }

    #[test]
    fn permanent_failures_are_not_retried() {
        // An HTTP status error must fail immediately, keeping its detail.
        let calls = Cell::new(0);
        let out: Result<u8> = with_retry(no_sleep, RETRY_ATTEMPTS, |_| {
            calls.set(calls.get() + 1);
            Err(Attempt::Permanent(Error::Fetch {
                url: "u".into(),
                message: "404".into(),
            }))
        });
        assert!(matches!(out, Err(Error::Fetch { .. })));
        assert_eq!(calls.get(), 1, "permanent errors never retry");
    }

    #[test]
    fn retry_honours_a_smaller_attempt_budget() {
        // A best-effort lookup asks for fewer attempts than a download.
        let calls = Cell::new(0);
        let out: Result<u8> = with_retry(no_sleep, 1, |_| {
            calls.set(calls.get() + 1);
            Err(Attempt::Transient(Error::Offline))
        });
        assert!(matches!(out, Err(Error::Offline)));
        assert_eq!(calls.get(), 1, "a one-attempt policy never retries");
    }

    #[test]
    fn the_default_policy_bounds_every_request() {
        // ureq 2 has no connect or read timeout of its own beyond the OS's
        // (about 30 s to connect, unbounded to read), so an unreachable host
        // could hold a fetch for minutes. Generous enough for a chapter or an
        // OTA bundle: the read timeout is per read, not for the whole body.
        let policy = UreqFetcher::new().policy();
        assert_eq!(policy, FetchPolicy::DEFAULT);
        assert_eq!(policy.connect_timeout, Duration::from_secs(10));
        assert_eq!(policy.read_timeout, Duration::from_secs(30));
        assert_eq!(policy.attempts, RETRY_ATTEMPTS);
    }

    #[test]
    fn the_best_effort_policy_gives_up_quickly() {
        // Metadata is a nicety: a dead host must cost seconds, not minutes.
        let quick = FetchPolicy::BEST_EFFORT;
        assert!(quick.connect_timeout <= Duration::from_secs(5));
        assert!(quick.read_timeout <= Duration::from_secs(10));
        assert!(quick.attempts < FetchPolicy::DEFAULT.attempts);
        assert!(quick.attempts >= 1);
        assert_eq!(
            UreqFetcher::with_policy(quick).policy(),
            quick,
            "the policy a fetcher is built with is the one it keeps"
        );
    }

    #[test]
    fn the_read_timeout_reaches_the_http_agent() {
        // A local server that accepts the connection and never answers:
        // without a read timeout the fetch would hang forever. No network
        // beyond loopback.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (hold_tx, hold_rx) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let held: Vec<_> = listener.incoming().take(2).collect();
            let _ = hold_rx.recv(); // keep the sockets open, silent
            drop(held);
        });
        let fetcher = UreqFetcher::with_policy(FetchPolicy {
            connect_timeout: Duration::from_secs(2),
            read_timeout: Duration::from_millis(200),
            attempts: 1,
        });
        let url = Url::parse(&format!("http://{addr}/silent")).unwrap();

        let started = std::time::Instant::now();
        let out = fetcher.get(&url);
        let took = started.elapsed();
        let _ = hold_tx.send(());

        assert!(matches!(out, Err(Error::Offline)), "a timeout is offline");
        assert!(
            took < Duration::from_secs(5),
            "the read timeout must cut the fetch short (took {took:?})"
        );
    }

    #[test]
    fn backoff_grows_then_caps() {
        assert_eq!(backoff(1), Duration::from_millis(500));
        assert_eq!(backoff(2), Duration::from_millis(1000));
        assert_eq!(backoff(3), Duration::from_millis(2000));
        // Saturates rather than overflowing for absurd attempt counts.
        assert_eq!(backoff(99), Duration::from_millis(500 * 16));
    }

    /// A one-shot HTTP server on localhost: it announces `len` bytes and
    /// sends `send` of them in 8 KB pieces, `gap` apart, then holds the
    /// connection open until the client hangs up.
    fn slow_server(len: usize, send: usize, gap: Duration) -> Url {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!("http://{}/a.dmg", listener.local_addr().unwrap())).unwrap();
        std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut req = [0u8; 1024];
            let _ = conn.read(&mut req);
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\n\r\n");
            if conn.write_all(head.as_bytes()).is_err() {
                return;
            }
            let mut sent = 0;
            while sent < send {
                let n = (send - sent).min(8192);
                if conn.write_all(&vec![7u8; n]).is_err() {
                    return;
                }
                sent += n;
                std::thread::sleep(gap);
            }
            let _ = conn.read(&mut req);
        });
        url
    }

    #[test]
    fn a_transfer_reports_the_bytes_and_the_announced_size() {
        let url = slow_server(40_000, 40_000, Duration::ZERO);
        let transfer = Transfer::new();
        let body = UreqFetcher::new()
            .get_with_transfer(&url, &transfer)
            .unwrap();
        assert_eq!(body.len(), 40_000);
        assert_eq!(transfer.progress(), (40_000, Some(40_000)));
    }

    #[test]
    fn a_cancelled_transfer_stops_mid_body() {
        // A body that would take minutes: it is cancelled after a few pieces.
        let url = slow_server(10_000_000, 10_000_000, Duration::from_millis(20));
        let transfer = std::sync::Arc::new(Transfer::new());
        let shared = std::sync::Arc::clone(&transfer);
        let started = std::time::Instant::now();
        let job = std::thread::spawn(move || UreqFetcher::new().get_with_transfer(&url, &shared));
        while transfer.progress().0 < 16_384 {
            assert!(started.elapsed() < Duration::from_secs(10), "bytes arrive");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(transfer.progress().1, Some(10_000_000));
        transfer.cancel();
        let out = job.join().unwrap();
        assert!(matches!(out, Err(Error::Cancelled)), "{out:?}");
        assert!(transfer.progress().0 < 10_000_000);
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
