// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process-Memory-Bounds PMB-AREQ1 for the daemon's upstream
//! (`ah_server::direct_upstream`): uploading a session's recording holds a
//! bounded amount of it in memory, however long the recording is.
//!
//! AH-MEM-CAP (2026-11-24): a daemon uploading a live Claude session whose
//! `events.ahr` had reached 435 MB (1.6 M records) read and decoded the whole
//! file on every upload pass, about every half second, to send the few
//! records the server had not acknowledged yet. Each pass held roughly half a
//! gigabyte, and glibc kept each worker thread's peak: the daemon reached
//! 7.4 GB in four hours and an earlier one on the same host was killed by the
//! kernel at 6.7 GB after wedging it.
//!
//! The test measures the heap of this process with a counting global
//! allocator while the real upload worker sends a 64 MiB recording, and then
//! while the session goes on and a few more records arrive. The server is a
//! loopback stand-in that acknowledges every append, the one network boundary
//! replaced: what is measured is the daemon side, and a real hub would add
//! only its own allocations to this process.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ah_rest_api_contract::{
    DaemonDiffAnswer, DirectSessionRegistration, SessionEvent, SessionLogLevel,
};
use ah_rest_server::ahr_events::AhrEventWriterRegistry;
use ah_server::direct_upstream::{
    DirectUpstream, DirectUpstreamConfig, LocalSessions, read_outbox,
};
use ah_server::server_pool::{CatalogOnlyResolver, ServerConnectionPool, ServerPoolConfig};
use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post, put};

/// The system allocator, counting the bytes live and the most live at once.
struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged to the system allocator.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(live, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded unchanged to the system allocator.
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded unchanged to the system allocator.
        let new = unsafe { System.realloc(ptr, layout, new_size) };
        if !new.is_null() {
            if new_size >= layout.size() {
                let grown = new_size - layout.size();
                let live = LIVE.fetch_add(grown, Ordering::Relaxed) + grown;
                PEAK.fetch_max(live, Ordering::Relaxed);
            } else {
                LIVE.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
            }
        }
        new
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Start a measurement: the peak becomes what is live now.
fn reset_peak() -> usize {
    let live = LIVE.load(Ordering::Relaxed);
    PEAK.store(live, Ordering::Relaxed);
    live
}

const MIB: usize = 1024 * 1024;
/// Each record's message: 2 KiB, so 32 Ki records are 64 MiB decoded.
const MESSAGE_BYTES: usize = 2048;
const RECORDS: u32 = 32 * 1024;
/// What one upload pass may add to the heap: a few blocks of the recording
/// (256 KiB each, as `ah-recorder` writes them), one batch of records and the
/// request carrying it, with room for the runtime. A pass that holds the whole
/// recording exceeds it by far.
const PASS_BUDGET: usize = 16 * MIB;

/// A session that is always running.
struct RunningSessions;

fn not_found() -> DaemonDiffAnswer {
    DaemonDiffAnswer {
        status: 404,
        body: serde_json::Value::Null,
    }
}

#[async_trait::async_trait]
impl LocalSessions for RunningSessions {
    async fn describe(&self, _session_id: &str) -> Option<DirectSessionRegistration> {
        None
    }
    async fn diff(&self, _session_id: &str) -> DaemonDiffAnswer {
        not_found()
    }
    async fn logs(
        &self,
        _session_id: &str,
        _query: &ah_rest_api_contract::LogQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn files(
        &self,
        _session_id: &str,
        _query: &ah_rest_api_contract::ListSessionFilesQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn file_metadata(
        &self,
        _session_id: &str,
        _path: &str,
        _query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn file_content(
        &self,
        _session_id: &str,
        _path: &str,
        _query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn file_diff(
        &self,
        _session_id: &str,
        _path: &str,
        _query: &ah_rest_api_contract::SessionFileDiffQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn subscribe_pty(
        &self,
        _session_id: &str,
    ) -> Result<
        (
            Vec<ah_core::task_manager_wire::TaskManagerMessage>,
            tokio::sync::broadcast::Receiver<ah_core::task_manager_wire::TaskManagerMessage>,
        ),
        String,
    > {
        Err("no terminal".to_string())
    }
    async fn inject_bytes(&self, _session_id: &str, _bytes: &[u8]) {}
    async fn inject_resize(&self, _session_id: &str, _cols: u16, _rows: u16) {}
}

/// A stand-in server that accepts registrations and acknowledges every
/// append up to the sequence number it carries.
async fn start_acknowledging_server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let app = Router::new()
        .route(
            "/api/v1/healthz",
            get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
        )
        .route("/api/v1/metrics/tokens", get(idle_sse))
        .route("/api/v1/daemon-channel", get(idle_sse))
        .route(
            "/api/v1/sessions/:id/direct",
            put(|| async {
                (
                    StatusCode::CREATED,
                    axum::Json(serde_json::json!({"sessionId": "s", "origin": "o"})),
                )
            }),
        )
        .route(
            "/api/v1/sessions/:id/recording/append",
            post(|headers: HeaderMap| async move {
                let seq: u64 = headers
                    .get("x-ah-last-event-seq")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(0);
                axum::Json(serde_json::json!({"acknowledged_seq": seq})).into_response()
            }),
        );
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    url
}

async fn idle_sse() -> impl IntoResponse {
    let stream = futures_util::stream::pending::<Result<Event, std::convert::Infallible>>();
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_millis(200)))
}

fn pool_for(url: &str) -> ServerConnectionPool {
    let pool = ServerConnectionPool::new(
        ServerPoolConfig {
            probe_interval: Duration::from_millis(200),
            stability_window: Duration::from_millis(100),
            ..ServerPoolConfig::default()
        },
        Arc::new(CatalogOnlyResolver),
    );
    let entry = ah_config_types::server::ServerEntry {
        fallback_urls: Vec::new(),
        url: url.to_string(),
        auth_mode: ah_config_types::server::ServerAuthMode::Header,
        api_key: None,
        api_key_file: None,
        user_id: None,
        enabled: true,
        ca_cert_file: None,
    };
    pool.reconcile(&[("hub".to_string(), entry)].into_iter().collect());
    pool
}

fn write_events(registry: &AhrEventWriterRegistry, session_id: &str, from: u32, to: u32) {
    let filler = "x".repeat(MESSAGE_BYTES);
    for i in from..to {
        let event = SessionEvent::log(
            SessionLogLevel::Info,
            format!("{i:08} {filler}"),
            None,
            1_700_000_000_000 + u64::from(i),
        );
        registry.write_event(session_id, &event, i).expect("write an event");
    }
    registry.flush_session(session_id);
}

async fn wait_until_acked(dir: &std::path::Path, session_id: &str, records: u64) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    while tokio::time::Instant::now() < deadline {
        if read_outbox(dir, session_id, "hub").is_some_and(|outbox| outbox.acked >= records) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

/// PMB-AREQ1: the upload of a long recording, and every pass after it while
/// the session goes on, holds at most [`PASS_BUDGET`] more than before.
#[tokio::test(flavor = "current_thread")]
async fn pmb_areq1_uploading_a_long_recording_holds_a_bounded_part_of_it() {
    let tmp = tempfile::tempdir().unwrap();
    let session = "s-long";
    let registry = AhrEventWriterRegistry::new(
        tmp.path().to_path_buf(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    write_events(&registry, session, 0, RECORDS);

    let url = start_acknowledging_server().await;
    let pool = pool_for(&url);
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        DirectUpstreamConfig {
            poll_interval: Duration::from_millis(50),
            max_backoff: Duration::from_millis(200),
            ..DirectUpstreamConfig::default()
        },
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while pool.status().is_empty() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(!pool.status().is_empty(), "the pool lists the server");

    // The whole recording is uploaded, batch by batch.
    let before = reset_peak();
    upstream.session_started(session);
    assert!(
        wait_until_acked(tmp.path(), session, u64::from(RECORDS)).await,
        "the server acknowledges the whole recording"
    );
    let first_upload = PEAK.load(Ordering::Relaxed).saturating_sub(before);

    // The session goes on: each few records that arrive are a pass of their
    // own, as they are for a live agent.
    let before = reset_peak();
    let mut written = RECORDS;
    for _ in 0..5 {
        write_events(&registry, session, written, written + 4);
        written += 4;
        assert!(
            wait_until_acked(tmp.path(), session, u64::from(written)).await,
            "the server acknowledges the new records"
        );
    }
    let live_passes = PEAK.load(Ordering::Relaxed).saturating_sub(before);

    upstream.shutdown();
    pool.shutdown();
    assert!(
        first_upload <= PASS_BUDGET,
        "uploading a {} MiB recording held {} MiB more at its peak (budget {} MiB)",
        RECORDS as usize * MESSAGE_BYTES / MIB,
        first_upload / MIB,
        PASS_BUDGET / MIB
    );
    assert!(
        live_passes <= PASS_BUDGET,
        "the passes sending 4 new records each held {} MiB more at their peak (budget {} MiB)",
        live_passes / MIB,
        PASS_BUDGET / MIB
    );
}
