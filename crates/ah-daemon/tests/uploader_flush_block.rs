// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Synchronous AHR flush-and-block-until-acked (Session-Leadership-Migration M0).
//!
//! These tests exercise [`AhrUploader::flush_and_block_until_acked`] against an
//! in-process mock `POST /api/v1/sessions/{id}/recording/append` server. Only
//! the network/server boundary is mocked; the uploader, its spool, the
//! append/ack pipeline, and the REST client all run for real.
//!
//! The contract under test: `switch-os` must force-drain the event spool and
//! must NOT return until the server's `acknowledged_seq` covers every appended
//! frame. The mock server withholds acknowledgement (acking a low ceiling)
//! until the test releases it, and the test asserts the flush stays blocked
//! until the full recorded history is acknowledged.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ah_daemon::uploader::{AhrUploader, EncodedFrame};
use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, RecAgentEvent, Record};
use ah_rest_client::{RestClient, auth::AuthConfig};
use axum::Router;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::post;

const AHR_LAST_EVENT_SEQ_HEADER: &str = "X-AH-Last-Event-Seq";

/// Shared state for the mock append server.
#[derive(Clone)]
struct MockAppendState {
    /// The highest producer seq the server is currently willing to
    /// acknowledge. Frames beyond this are accepted (200 OK) but the
    /// reported `acknowledged_seq` is capped here, simulating an upstream
    /// that has not yet durably committed the tail.
    ack_ceiling: Arc<AtomicU64>,
    /// Highest `last_event_seq` header the server has ever seen (i.e. how far
    /// the client has actually pushed frames).
    highest_seen: Arc<AtomicU64>,
    /// Number of append requests received (proves the flush keeps retrying).
    append_calls: Arc<AtomicU64>,
}

async fn mock_append(
    Path(_session_id): Path<String>,
    State(state): State<MockAppendState>,
    headers: HeaderMap,
    _body: axum::body::Bytes,
) -> axum::Json<serde_json::Value> {
    state.append_calls.fetch_add(1, Ordering::SeqCst);
    let last_event_seq: u64 = headers
        .get(AHR_LAST_EVENT_SEQ_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    // Track how far the client has pushed.
    state.highest_seen.fetch_max(last_event_seq, Ordering::SeqCst);
    // Ack only up to the currently-permitted ceiling. This is the withholding
    // behaviour that makes the flush block.
    let ceiling = state.ack_ceiling.load(Ordering::SeqCst);
    let acknowledged = last_event_seq.min(ceiling);
    axum::Json(serde_json::json!({ "acknowledged_seq": acknowledged }))
}

/// Spawn the mock append server; returns (base_url, shared_state).
async fn spawn_mock_append_server() -> (String, MockAppendState) {
    let state = MockAppendState {
        ack_ceiling: Arc::new(AtomicU64::new(0)),
        highest_seen: Arc::new(AtomicU64::new(0)),
        append_calls: Arc::new(AtomicU64::new(0)),
    };
    let app = Router::new()
        .route("/api/v1/sessions/:id/recording/append", post(mock_append))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock append server");
    let addr = listener.local_addr().expect("mock append server addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve mock append");
    });
    (format!("http://{addr}"), state)
}

fn make_frame(seq: u64) -> EncodedFrame {
    let record = Record::AgentEvent(RecAgentEvent::new(
        seq,
        seq.saturating_sub(1) as u32,
        EVENT_TAG_AGENT_MESSAGE,
        format!("event-{seq}").into_bytes(),
    ));
    EncodedFrame::from_record(seq, &record).expect("encode frame")
}

fn build_uploader(base_url: &str) -> AhrUploader {
    // Keep the recordings dir alive for the duration of the test process; the
    // uploader writes `.uploaded` sidecar markers under it.
    #[allow(deprecated)]
    let recordings_dir = tempfile::tempdir().expect("tempdir").into_path();
    let client = RestClient::from_url(base_url, AuthConfig::default()).expect("build rest client");
    // Small batch interval so the background driver does not race the
    // synchronous path; the synchronous flush drives its own retries.
    AhrUploader::with_client(client, recordings_dir)
        .with_batch_params(64, Duration::from_millis(50))
}

/// The synchronous flush blocks while the server withholds acknowledgement of
/// the tail, and only returns once `acknowledged_seq` covers ALL appended
/// frames.
///
/// @tag session-leadership-migration
/// @tag recorder
/// @spec specs/Public/Session-Leadership-Migration.md
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_switch_os_flush_blocks_until_acked() {
    let (base_url, state) = spawn_mock_append_server().await;
    let uploader = build_uploader(&base_url);
    let session_id = "switch-os-session";

    // Enqueue five frames (seq 1..=5). The server starts by only acking up to
    // seq 2 — the migration must NOT proceed on this partial flush.
    state.ack_ceiling.store(2, Ordering::SeqCst);
    for seq in 1..=5 {
        uploader.enqueue(session_id, make_frame(seq));
    }

    // Spawn the synchronous flush. It targets seq 5 (the full history).
    let flush_uploader = uploader.clone();
    let flush_session = session_id.to_string();
    let flush_handle = tokio::spawn(async move {
        flush_uploader
            .flush_and_block_until_acked(&flush_session, Some(5), Duration::from_secs(10))
            .await
    });

    // Give the flush time to push frames and observe the withheld ack. It must
    // still be running: the server has only acked seq 2 of 5.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !flush_handle.is_finished(),
        "flush must block while acknowledged_seq (2) does not cover all appended frames (5)"
    );
    // The client did push the full history to the server...
    assert!(
        state.highest_seen.load(Ordering::SeqCst) >= 5,
        "the spool must be force-drained (all frames pushed) even while the ack is withheld"
    );
    // ...but the uploader has NOT accepted the partial ack as complete.
    assert_eq!(
        uploader.acknowledged_seq(session_id).await,
        2,
        "acknowledged_seq must reflect the withheld ceiling until the server catches up"
    );

    // Now let the server acknowledge the full history.
    state.ack_ceiling.store(5, Ordering::SeqCst);

    // The flush must now complete and report the full high-water-mark.
    let acked = tokio::time::timeout(Duration::from_secs(5), flush_handle)
        .await
        .expect("flush should complete once the server acks all frames")
        .expect("flush task join")
        .expect("flush result ok");
    assert_eq!(
        acked, 5,
        "flush must return the acknowledged high-water-mark covering all frames"
    );
    assert_eq!(uploader.acknowledged_seq(session_id).await, 5);
    assert_eq!(
        uploader.pending_len_for_tests(session_id).await,
        0,
        "the spool must be fully drained after a successful flush"
    );
    assert!(
        state.append_calls.load(Ordering::SeqCst) >= 2,
        "the flush must have retried the append while the ack was withheld"
    );
}

/// Flushing a session that never recorded anything is a trivial success: there
/// is nothing to block on.
///
/// @tag session-leadership-migration
/// @tag recorder
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switch_os_flush_no_frames_is_immediate() {
    let (base_url, _state) = spawn_mock_append_server().await;
    let uploader = build_uploader(&base_url);
    let acked = uploader
        .flush_and_block_until_acked("empty-session", None, Duration::from_secs(2))
        .await
        .expect("empty flush ok");
    assert_eq!(acked, 0);
}
