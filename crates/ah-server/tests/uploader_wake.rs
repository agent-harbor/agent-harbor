// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HHP-M5: the M10 upstream uploader ([`AhrUploader`]) sends a frame queued
//! to an idle session at once, and batches only what arrives while an append
//! is in flight. It used to sleep its batch interval (250 ms) before every
//! flush, which added 0-250 ms to every live event's way to the hub.
//!
//! Only the server is mocked: an in-process `recording/append` that times
//! each append and can hold the first one.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, RecAgentEvent, Record};
use ah_rest_client::{RestClient, auth::AuthConfig};
use ah_server::uploader::{AhrUploader, EncodedFrame};
use axum::Router;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;

/// What the mock saw of one append.
struct TimedAppend {
    arrived: Instant,
    last_seq: u64,
    frames: u64,
    answered: Option<Instant>,
}

#[derive(Clone)]
struct MockState {
    appends: Arc<Mutex<Vec<TimedAppend>>>,
    /// How long the first append is held before it is answered.
    hold_first: Duration,
}

fn header_u64(headers: &HeaderMap, name: &str) -> u64 {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

async fn mock_append(
    State(state): State<MockState>,
    headers: HeaderMap,
    _body: axum::body::Bytes,
) -> axum::Json<serde_json::Value> {
    let last_seq = header_u64(&headers, "X-AH-Last-Event-Seq");
    let index = {
        let mut appends = state.appends.lock().unwrap();
        appends.push(TimedAppend {
            arrived: Instant::now(),
            last_seq,
            frames: header_u64(&headers, "X-AH-Frame-Count"),
            answered: None,
        });
        appends.len() - 1
    };
    if index == 0 && !state.hold_first.is_zero() {
        tokio::time::sleep(state.hold_first).await;
    }
    state.appends.lock().unwrap()[index].answered = Some(Instant::now());
    axum::Json(serde_json::json!({ "acknowledged_seq": last_seq }))
}

async fn spawn_mock(hold_first: Duration) -> (String, Arc<Mutex<Vec<TimedAppend>>>) {
    let appends = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/api/v1/sessions/:id/recording/append", post(mock_append))
        .with_state(MockState {
            appends: Arc::clone(&appends),
            hold_first,
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind the mock");
    let addr = listener.local_addr().expect("the mock's address");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve the mock");
    });
    (format!("http://{addr}"), appends)
}

fn frame(seq: u64) -> EncodedFrame {
    let record = Record::AgentEvent(RecAgentEvent::new(
        seq,
        seq as u32,
        EVENT_TAG_AGENT_MESSAGE,
        format!("event-{seq}").into_bytes(),
    ));
    EncodedFrame::from_record(seq, &record).expect("encode a frame")
}

/// The uploader as production builds it: default batch size and linger.
fn uploader(base_url: &str, recordings: &std::path::Path) -> AhrUploader {
    let client = RestClient::from_url(base_url, AuthConfig::default()).expect("a REST client");
    AhrUploader::with_client(client, recordings.to_path_buf())
}

async fn wait_for_appends(appends: &Mutex<Vec<TimedAppend>>, at_least: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while appends.lock().unwrap().len() < at_least {
        assert!(
            Instant::now() < deadline,
            "{at_least} appends did not arrive"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// A frame queued to an idle session's uploader reaches the server well
/// under the old 250 ms batch interval, the first time and after the
/// session has been idle a while.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_frame_queued_while_idle_is_sent_at_once() {
    let recordings = tempfile::tempdir().expect("tempdir");
    let (url, appends) = spawn_mock(Duration::ZERO).await;
    let uploader = uploader(&url, recordings.path());
    let session_id = "idle-session";

    for (round, seq) in [1u64, 2, 3].into_iter().enumerate() {
        let queued = Instant::now();
        uploader.enqueue(session_id, frame(seq));
        wait_for_appends(&appends, round + 1).await;
        let waited = appends.lock().unwrap()[round].arrived.saturating_duration_since(queued);
        assert!(
            waited < Duration::from_millis(50),
            "frame {seq}, queued to an idle uploader, reached the server after {waited:?}"
        );
        // Idle between frames: the driver must wait for the next one, not poll.
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    let appends = appends.lock().unwrap();
    assert_eq!(appends.len(), 3, "no append without a frame");
    assert!(appends.iter().all(|append| append.frames == 1));
}

/// Frames queued while an append is in flight wait for it and then go in one
/// following append, sent as soon as the first is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frames_queued_during_an_append_go_together_in_the_next() {
    let recordings = tempfile::tempdir().expect("tempdir");
    let (url, appends) = spawn_mock(Duration::from_millis(200)).await;
    let uploader = uploader(&url, recordings.path());
    let session_id = "busy-session";

    uploader.enqueue(session_id, frame(1));
    wait_for_appends(&appends, 1).await;
    // The first append is held by the server; three more frames arrive.
    for seq in 2..=4 {
        uploader.enqueue(session_id, frame(seq));
    }
    wait_for_appends(&appends, 2).await;
    // Let any stray append arrive before asserting there is none.
    tokio::time::sleep(Duration::from_millis(100)).await;

    let appends = appends.lock().unwrap();
    assert_eq!(appends.len(), 2, "the three frames went in one append");
    assert_eq!((appends[0].last_seq, appends[0].frames), (1, 1));
    assert_eq!((appends[1].last_seq, appends[1].frames), (4, 3));
    let answered = appends[0].answered.expect("the first append was answered");
    let after = appends[1].arrived.saturating_duration_since(answered);
    assert!(
        after < Duration::from_millis(50),
        "the batch waited {after:?} after the append in flight was answered"
    );
}
