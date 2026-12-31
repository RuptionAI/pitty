//! Shared async runtime, pooled HTTP clients, and event-driven cancellation.
//!
//! Reusing one Tokio runtime and pooled `reqwest::Client` instances avoids
//! rebuilding TLS root stores and repeating TCP/TLS handshakes across
//! multi-turn agent loops, Organize calls, model discovery, and web searches.
use reqwest::Client;
use std::{
    sync::{
        Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Notify;

pub const USER_AGENT: &str = concat!(
    "Pitty/",
    env!("CARGO_PKG_VERSION"),
    " (+https://pitty.tech)"
);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(90);

static RUNTIME: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();
static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
static NO_PROXY_CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
static LOCAL_PROBE_CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
static CANCEL_NOTIFY: OnceLock<Notify> = OnceLock::new();
static CANCEL_SYNC: OnceLock<(Mutex<u64>, Condvar)> = OnceLock::new();

pub fn runtime() -> Result<&'static tokio::runtime::Runtime, String> {
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("pitty-net")
                .enable_all()
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Pooled HTTP client honoring system proxy settings and disabling redirects.
pub fn client() -> Result<&'static Client, String> {
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .user_agent(USER_AGENT)
                .connect_timeout(CONNECT_TIMEOUT)
                .pool_idle_timeout(POOL_IDLE_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Pooled HTTP client bypassing proxies, for loopback endpoints and local tests.
pub fn no_proxy_client() -> Result<&'static Client, String> {
    NO_PROXY_CLIENT
        .get_or_init(|| {
            Client::builder()
                .user_agent(USER_AGENT)
                .connect_timeout(CONNECT_TIMEOUT)
                .pool_idle_timeout(POOL_IDLE_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Fast-failing loopback client for probing local model servers.
pub fn local_probe_client() -> Result<&'static Client, String> {
    LOCAL_PROBE_CLIENT
        .get_or_init(|| {
            Client::builder()
                .user_agent(USER_AGENT)
                .connect_timeout(Duration::from_millis(500))
                .timeout(Duration::from_millis(2500))
                .pool_idle_timeout(Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Choose the pooled client for `url`: loopback addresses bypass proxies.
pub fn client_for(url: &str) -> Result<&'static Client, String> {
    if crate::local::is_loopback(url) {
        no_proxy_client()
    } else {
        client()
    }
}

fn cancel_notify() -> &'static Notify {
    CANCEL_NOTIFY.get_or_init(Notify::new)
}

fn cancel_sync() -> &'static (Mutex<u64>, Condvar) {
    CANCEL_SYNC.get_or_init(|| (Mutex::new(0), Condvar::new()))
}

/// Mark `flag` canceled and wake async and blocking waiters immediately.
pub fn cancel(flag: &AtomicBool) {
    flag.store(true, Ordering::SeqCst);
    cancel_notify().notify_waiters();
    let (lock, condvar) = cancel_sync();
    if let Ok(mut generation) = lock.lock() {
        *generation = generation.wrapping_add(1);
        condvar.notify_all();
    }
}

/// Resolves as soon as `flag` becomes true. Wakes immediately when canceled via
/// [`cancel`], with a bounded fallback poll if a caller stores directly.
pub async fn canceled(flag: &AtomicBool) {
    let notify = cancel_notify();
    loop {
        let notified = notify.notified();
        if flag.load(Ordering::SeqCst) {
            return;
        }
        let _ = tokio::time::timeout(Duration::from_millis(120), notified).await;
    }
}

/// Wait for up to `duration`, returning `true` immediately if `flag` is set.
pub fn sleep_cancelable(duration: Duration, flag: &AtomicBool) -> bool {
    let deadline = Instant::now() + duration;
    let (lock, condvar) = cancel_sync();
    loop {
        if flag.load(Ordering::SeqCst) {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let step = remaining.min(Duration::from_millis(120));
        let Ok(guard) = lock.lock() else {
            std::thread::sleep(step);
            continue;
        };
        if flag.load(Ordering::SeqCst) {
            return true;
        }
        let _ = condvar.wait_timeout(guard, step);
    }
}

/// Read an HTTP response body as bounded UTF-8 text without allocating beyond `limit`.
pub async fn read_limited_text(
    mut response: reqwest::Response,
    limit: usize,
    too_large: &str,
    invalid_utf8: &str,
) -> Result<String, String> {
    if response
        .content_length()
        .is_some_and(|len| len > limit as u64)
    {
        return Err(too_large.into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err(too_large.into());
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).map_err(|_| invalid_utf8.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn event_driven_cancel_wakes_async_and_sync_waiters_immediately() {
        let flag = Arc::new(AtomicBool::new(false));
        let trigger = flag.clone();
        let start = Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            cancel(&trigger);
        });
        assert!(sleep_cancelable(Duration::from_secs(5), &flag));
        assert!(start.elapsed() < Duration::from_secs(1));

        let async_flag = Arc::new(AtomicBool::new(false));
        let trigger = async_flag.clone();
        let start = Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            cancel(&trigger);
        });
        runtime().unwrap().block_on(canceled(&async_flag));
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}
