// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The connection pool's health is visible above DEBUG
//! (`specs/Auto-Daemonization.md` § AHR streaming upstream, "Logged events"):
//! a failure streak is warned once, with its failure count and the error,
//! repeats stay at DEBUG but for a WARN on a fixed period while the server
//! stays offline, and the connection that ends the streak is logged at
//! INFO with `recovered=true`, the outage's duration and its failure count.
//! The server's error text passes through `redact_secrets`.
//!
//! The pool runs on the test's current-thread runtime, whose tracing output the
//! test captures and writes to a log file; its path and size are printed only
//! on failure.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_server::server_pool::{
    BackoffPolicy, CatalogOnlyResolver, PoolEvent, ServerConnectionPool, ServerPoolConfig,
};
use axum::Router;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::get;

/// A credential-shaped string in the server's error text; never logged.
const LEAKED: &str = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("captured logs").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

struct TestLog {
    path: PathBuf,
    captured: Captured,
    _guard: tracing::subscriber::DefaultGuard,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-server-pool-logging-{name}-{}-{}.log",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let captured = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(captured.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        Self {
            path,
            captured,
            _guard: guard,
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.captured.0.lock().expect("captured logs")).into_owned()
    }

    fn lines(&self, level: &str, event: &str) -> Vec<String> {
        let level = format!(" {level} ");
        let event = format!("event=\"{event}\"");
        self.text()
            .lines()
            .filter(|line| line.contains(&level) && line.contains(&event))
            .map(str::to_string)
            .collect()
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.path, self.text());
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn assert_fields(line: &str, fields: &[&str]) {
    for field in fields {
        assert!(line.contains(field), "{field} missing from: {line}");
    }
}

/// A server whose stream answers `503` (with an error text naming a
/// credential) while `failing` is set, and streams a frame every 100 ms
/// otherwise.
async fn start_server(failing: Arc<AtomicBool>, attempts: Arc<AtomicUsize>) -> String {
    let app = Router::new()
        .route(
            "/api/v1/healthz",
            get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
        )
        .route(
            "/api/v1/metrics/tokens",
            get(move || {
                let failing = failing.clone();
                let attempts = attempts.clone();
                async move {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    if failing.load(Ordering::SeqCst) {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            axum::Json(serde_json::json!({
                                "type": "about:blank",
                                "title": format!("maintenance; token {LEAKED}"),
                                "detail": "",
                            })),
                        )
                            .into_response();
                    }
                    let frames = futures_util::stream::unfold((), |()| async {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        Some((Ok::<Event, Infallible>(Event::default().data("{}")), ()))
                    });
                    Sse::new(frames)
                        .keep_alive(KeepAlive::new().interval(Duration::from_millis(100)))
                        .into_response()
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    url
}

fn fast_config() -> ServerPoolConfig {
    ServerPoolConfig {
        backoff: BackoffPolicy {
            initial: Duration::from_millis(20),
            max: Duration::from_millis(40),
            jitter: 0.0,
        },
        probe_interval: Duration::from_millis(200),
        stability_window: Duration::from_millis(300),
        ..ServerPoolConfig::default()
    }
}

fn pool_for(url: &str) -> ServerConnectionPool {
    pool_with(url, fast_config())
}

fn pool_with(url: &str, config: ServerPoolConfig) -> ServerConnectionPool {
    let pool = ServerConnectionPool::new(config, Arc::new(CatalogOnlyResolver));
    let catalog: BTreeMap<String, ServerEntry> = BTreeMap::from([(
        "hub".to_string(),
        ServerEntry {
            url: url.to_string(),
            auth_mode: ServerAuthMode::Header,
            fallback_urls: Vec::new(),
            api_key: None,
            api_key_file: None,
            user_id: None,
            enabled: true,
            ca_cert_file: None,
        },
    )]);
    pool.reconcile(&catalog);
    pool
}

async fn wait_online(events: &mut tokio::sync::broadcast::Receiver<PoolEvent>) {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Ok(PoolEvent::Presence { online: true, .. }) = events.recv().await {
                return;
            }
        }
    })
    .await
    .expect("the server comes online");
}

/// A server unavailable for several attempts: one WARN for the streak (no
/// other WARN), DEBUG for the repeats, and an INFO with `recovered=true`, the outage and the
/// failure count when it comes back. The first connection is logged online
/// with `recovered=false`.
#[tokio::test(flavor = "current_thread")]
async fn a_failure_streak_is_warned_once_and_its_recovery_is_logged() {
    let log = TestLog::new("streak");
    let failing = Arc::new(AtomicBool::new(true));
    let attempts = Arc::new(AtomicUsize::new(0));
    let url = start_server(failing.clone(), attempts.clone()).await;
    let pool = pool_for(&url);
    let mut events = pool.subscribe();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while attempts.load(Ordering::SeqCst) < 5 {
        assert!(tokio::time::Instant::now() < deadline, "the pool retries");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    failing.store(false, Ordering::SeqCst);
    wait_online(&mut events).await;

    let warned = log.lines("WARN", "upstream_server_reconnect_failed");
    assert_eq!(warned.len(), 1, "one WARN per streak: {warned:?}");
    assert_fields(&warned[0], &["server=hub", "failures=", "error=", "503"]);
    let repeats = log.lines("DEBUG", "upstream_server_reconnect_failed");
    assert!(!repeats.is_empty(), "the repeats stay at DEBUG");
    let warnings: Vec<String> = log
        .text()
        .lines()
        .filter(|line| line.contains(" WARN "))
        .map(str::to_string)
        .collect();
    assert_eq!(
        warnings.len(),
        1,
        "the streak warns once and only once: {warnings:?}"
    );
    let online = log.lines("INFO", "upstream_server_online");
    assert_eq!(online.len(), 1, "{online:?}");
    assert_fields(
        &online[0],
        &["server=hub", "protocol=", "recovered=true", "outage_ms="],
    );
    let failures: u32 = online[0]
        .split("failures=")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .expect("a failure count");
    assert!(
        failures >= 5,
        "the streak's failures are counted: {failures}"
    );
    assert!(
        !log.text().contains(LEAKED),
        "the server's error text is redacted"
    );

    pool.shutdown();
}

/// A server that stays unreachable is reported again at WARN on a fixed
/// period, with how long it has been down, rather than once and then only at
/// DEBUG (Fleet-Observability.md FOBS-AREQ14: 192 failed reconnects were
/// logged at DEBUG after a single WARN). The period is 10 minutes by default;
/// here it is shortened to 200 ms.
#[tokio::test(flavor = "current_thread")]
async fn a_server_that_stays_offline_is_reported_again_after_the_period() {
    let log = TestLog::new("offline-repeat");
    let failing = Arc::new(AtomicBool::new(true));
    let attempts = Arc::new(AtomicUsize::new(0));
    let url = start_server(failing.clone(), attempts.clone()).await;
    let pool = pool_with(
        &url,
        ServerPoolConfig {
            offline_report_interval: Duration::from_millis(200),
            ..fast_config()
        },
    );
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let warned = log.lines("WARN", "upstream_server_reconnect_failed");
    pool.shutdown();
    assert!(
        (3..=9).contains(&warned.len()),
        "an outage of about 1.5 s at a 200 ms period is warned 3 to 9 times: {warned:#?}"
    );
    assert!(
        warned[1..].iter().all(|line| line.contains("outage_ms=")),
        "a repeat says how long the server has been down: {warned:#?}"
    );
    assert!(
        attempts.load(Ordering::SeqCst) > warned.len(),
        "the repeats are periodic, not one per attempt"
    );
}

/// A server that answers at once is logged online once, not as a recovery.
#[tokio::test(flavor = "current_thread")]
async fn a_first_connection_is_not_a_recovery() {
    let log = TestLog::new("first");
    let url = start_server(
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicUsize::new(0)),
    )
    .await;
    let pool = pool_for(&url);
    let mut events = pool.subscribe();
    wait_online(&mut events).await;
    let online = log.lines("INFO", "upstream_server_online");
    assert_eq!(online.len(), 1, "{online:?}");
    assert_fields(
        &online[0],
        &[
            "server=hub",
            "protocol=",
            "recovered=false",
            "outage_ms=0",
            "failures=0",
        ],
    );
    assert!(log.lines("WARN", "upstream_server_reconnect_failed").is_empty());
    pool.shutdown();
}

/// The stand-in for macOS Local Network privacy's refusal: a connect refused
/// outright. The real one (the kernel's NECP answering `EHOSTUNREACH`) cannot
/// be produced on a Linux test host; the pool's detection of it is unit-tested
/// in `server_pool.rs`, and this replaces only that predicate
/// (`ServerPoolConfig::local_network_refusal`), so the walk, the outage and the
/// logging under test are the production ones.
fn connection_refused(err: &(dyn std::error::Error + 'static)) -> bool {
    let mut cause = Some(err);
    while let Some(error) = cause {
        if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::ConnectionRefused)
        {
            return true;
        }
        cause = error.source();
    }
    false
}

/// The 2026-11-05 m3 outage (issue
/// `2026-11-05-a-mac-daemon-handed-over-over-ssh-loses-the-lan-hub-when-the-session-ends`):
/// every reconnect was refused by Local Network privacy, and the pool said so
/// only in one WARN about a broken pipe and DEBUG repeats. A refused reconnect
/// that reads as that refusal is reported once per outage at ERROR, with the
/// remedy, and named in the server's `last_error`.
#[tokio::test(flavor = "current_thread")]
async fn a_local_network_refusal_is_reported_once_at_error_with_its_remedy() {
    let log = TestLog::new("local-network");
    // A port nothing listens on: every connect is refused.
    let url = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        format!("http://{}", listener.local_addr().expect("addr"))
    };
    let config = ServerPoolConfig {
        backoff: BackoffPolicy {
            initial: Duration::from_millis(20),
            max: Duration::from_millis(40),
            jitter: 0.0,
        },
        local_network_refusal: connection_refused,
        ..ServerPoolConfig::default()
    };
    let pool = ServerConnectionPool::new(config, Arc::new(CatalogOnlyResolver));
    pool.reconcile(&BTreeMap::from([(
        "hub".to_string(),
        ServerEntry {
            url: url.clone(),
            auth_mode: ServerAuthMode::Header,
            fallback_urls: Vec::new(),
            api_key: None,
            api_key_file: None,
            user_id: None,
            enabled: true,
            ca_cert_file: None,
        },
    )]));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while log.lines("DEBUG", "upstream_server_reconnect_failed").len() < 3 {
        assert!(tokio::time::Instant::now() < deadline, "the pool retries");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let status = pool.status_of("hub").expect("the server's status");
    pool.shutdown();

    let alerts = log.lines("ERROR", "upstream_server_local_network_refused");
    assert_eq!(alerts.len(), 1, "one ERROR per outage: {alerts:?}");
    assert_fields(
        &alerts[0],
        &[
            "server=hub",
            "error=",
            "terminal window in the Mac's GUI session",
        ],
    );
    let last_error = status.last_error.unwrap_or_default();
    assert!(
        last_error.contains("probably refused by macOS Local Network privacy"),
        "the server list names the cause: {last_error}"
    );
}

/// A server's error text reaches the status document (`ah server list`'s
/// `last_error`) scrubbed, as it reaches the log (FOBS-AREQ4): the
/// explanation is kept, the credential it quotes is not.
#[tokio::test(flavor = "current_thread")]
async fn a_servers_error_text_is_scrubbed_in_the_status() {
    let _log = TestLog::new("status-scrub");
    let url = start_server(
        Arc::new(AtomicBool::new(true)),
        Arc::new(AtomicUsize::new(0)),
    )
    .await;
    let pool = pool_for(&url);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let last_error = loop {
        if let Some(error) = pool.status_of("hub").and_then(|status| status.last_error) {
            break error;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no failure was recorded"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    pool.shutdown();
    assert!(
        last_error.contains("maintenance"),
        "the text is kept: {last_error}"
    );
    assert!(
        !last_error.contains(LEAKED),
        "the credential is scrubbed: {last_error}"
    );
}
