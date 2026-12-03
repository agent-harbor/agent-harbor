// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The M10 upstream uploader ([`AhrUploader`]) across a hub cutover (FHA-M5,
//! plan `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`): a hub
//! that answers `401`/`403`/`404` for a while after a cutover (an API key or a
//! session row not yet brought over) must not stop a live session's upload
//! for good, and a hub that is simply away must not lose a frame however long
//! it is away.
//!
//! * `a_404_shorter_than_the_cutover_window_loses_nothing`
//! * `a_refusal_that_outlasts_the_window_stops_visibly`
//! * `a_bad_request_stops_at_once_and_visibly`
//! * `a_hub_away_longer_than_the_window_loses_no_frame`
//! * `a_restarted_daemon_whose_upload_is_accepted_removes_the_stop_marker`
//!
//! The times are the production ones scaled down: the window is a few seconds
//! instead of `[hub] cutover-buffer`'s 30 minutes, and the backoff is the
//! uploader's own (1 s, 2 s, 5 s, ...). Only the hub is mocked: an in-process
//! `recording/append` that answers a chosen status until a chosen instant,
//! then accepts and acknowledges every frame it is sent.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, RecAgentEvent, Record};
use ah_rest_client::{RestClient, auth::AuthConfig};
use ah_server::uploader::{AhrUploader, EncodedFrame, upload_stopped};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;

#[derive(Clone)]
struct Hub {
    /// The status answered until `refuse_until`.
    refusal: StatusCode,
    refuse_until: Arc<Mutex<Option<Instant>>>,
    /// The sequence numbers accepted, in arrival order.
    accepted: Arc<Mutex<Vec<u64>>>,
    /// Appends answered with the refusal.
    refused: Arc<Mutex<u32>>,
}

async fn append(State(hub): State<Hub>, headers: HeaderMap, _body: axum::body::Bytes) -> Response {
    let refusing = hub.refuse_until.lock().unwrap().is_none_or(|until| Instant::now() < until);
    if refusing {
        *hub.refused.lock().unwrap() += 1;
        return (
            hub.refusal,
            axum::Json(serde_json::json!({
                "type": "about:blank", "title": "refused", "status": hub.refusal.as_u16(), "detail": "test"
            })),
        )
            .into_response();
    }
    let last: u64 = headers
        .get("X-AH-Last-Event-Seq")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let frames: u64 = headers
        .get("X-AH-Frame-Count")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    {
        let mut accepted = hub.accepted.lock().unwrap();
        for seq in (last + 1 - frames)..=last {
            accepted.push(seq);
        }
    }
    axum::Json(serde_json::json!({ "acknowledged_seq": last })).into_response()
}

/// A hub answering `refusal` for `refuse_for` (forever when `None`), then
/// accepting.
async fn spawn_hub(refusal: StatusCode, refuse_for: Option<Duration>) -> (String, Hub) {
    let hub = Hub {
        refusal,
        refuse_until: Arc::new(Mutex::new(refuse_for.map(|d| Instant::now() + d))),
        accepted: Arc::default(),
        refused: Arc::default(),
    };
    let app = Router::new()
        .route("/api/v1/sessions/:id/recording/append", post(append))
        .with_state(hub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind the hub");
    let addr = listener.local_addr().expect("the hub's address");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve the hub");
    });
    (format!("http://{addr}"), hub)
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

fn uploader(base_url: &str, recordings: &std::path::Path, window: Duration) -> AhrUploader {
    let client = RestClient::from_url(base_url, AuthConfig::default()).expect("a REST client");
    AhrUploader::with_client(client, recordings.to_path_buf()).with_cutover_buffer(window)
}

async fn wait_until(what: &str, deadline: Duration, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + deadline;
    while !done() {
        assert!(
            Instant::now() < until,
            "{what} did not happen within {deadline:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_404_shorter_than_the_cutover_window_loses_nothing() {
    let recordings = tempfile::tempdir().expect("tempdir");
    // A third of the window: the production case is 10 minutes of a 30-minute
    // window.
    let (url, hub) = spawn_hub(StatusCode::NOT_FOUND, Some(Duration::from_secs(3))).await;
    let uploader = uploader(&url, recordings.path(), Duration::from_secs(9));
    let session = "cutover-404";
    for seq in 1..=5 {
        uploader.enqueue(session, frame(seq));
    }
    let accepted = Arc::clone(&hub.accepted);
    wait_until(
        "the upload resuming after the 404s",
        Duration::from_secs(30),
        || accepted.lock().unwrap().len() >= 5,
    )
    .await;
    assert_eq!(
        *hub.accepted.lock().unwrap(),
        vec![1, 2, 3, 4, 5],
        "every frame, in order"
    );
    assert!(
        *hub.refused.lock().unwrap() >= 1,
        "the hub refused at least once"
    );
    assert_eq!(uploader.acknowledged_seq(session).await, 5);
    assert_eq!(
        upload_stopped(recordings.path(), session),
        None,
        "the upload never stopped"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refusal_that_outlasts_the_window_stops_visibly() {
    let recordings = tempfile::tempdir().expect("tempdir");
    let (url, hub) = spawn_hub(StatusCode::NOT_FOUND, None).await;
    let uploader = uploader(&url, recordings.path(), Duration::from_secs(2));
    let session = "cutover-404-forever";
    uploader.enqueue(session, frame(1));
    let dir = recordings.path().to_path_buf();
    wait_until("the upload stopping", Duration::from_secs(30), || {
        upload_stopped(&dir, session).is_some()
    })
    .await;
    let stopped = upload_stopped(recordings.path(), session).expect("the stop is recorded");
    assert_eq!(stopped.status, Some(404));
    assert_eq!(stopped.acknowledged_seq, 0);
    assert!(
        stopped.reason.contains("cutover window"),
        "{}",
        stopped.reason
    );
    // Retried more than once before it stopped, and nothing accepted.
    assert!(
        *hub.refused.lock().unwrap() >= 2,
        "{} refusals",
        hub.refused.lock().unwrap()
    );
    assert!(hub.accepted.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_request_stops_at_once_and_visibly() {
    let recordings = tempfile::tempdir().expect("tempdir");
    let (url, hub) = spawn_hub(StatusCode::BAD_REQUEST, None).await;
    // A long window: a 400 does not wait for it.
    let uploader = uploader(&url, recordings.path(), Duration::from_secs(600));
    let session = "bad-request";
    uploader.enqueue(session, frame(1));
    let dir = recordings.path().to_path_buf();
    wait_until(
        "the upload stopping on a 400",
        Duration::from_secs(5),
        || upload_stopped(&dir, session).is_some(),
    )
    .await;
    assert_eq!(
        upload_stopped(recordings.path(), session).unwrap().status,
        Some(400)
    );
    assert_eq!(*hub.refused.lock().unwrap(), 1, "a 400 is not retried");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hub_away_longer_than_the_window_loses_no_frame() {
    // Class (a) of FHA-M5's stream table: a hub that is simply away (here
    // answering 503, as a stopped hub behind a proxy does) for longer than
    // the cutover window loses no frame; transient failures have no limit.
    let recordings = tempfile::tempdir().expect("tempdir");
    let (url, hub) = spawn_hub(
        StatusCode::SERVICE_UNAVAILABLE,
        Some(Duration::from_secs(5)),
    )
    .await;
    let uploader = uploader(&url, recordings.path(), Duration::from_secs(2));
    let session = "hub-away";
    for seq in 1..=3 {
        uploader.enqueue(session, frame(seq));
    }
    // More frames while the hub is away.
    tokio::time::sleep(Duration::from_secs(1)).await;
    for seq in 4..=6 {
        uploader.enqueue(session, frame(seq));
    }
    let accepted = Arc::clone(&hub.accepted);
    wait_until(
        "the upload resuming after the outage",
        Duration::from_secs(40),
        || accepted.lock().unwrap().len() >= 6,
    )
    .await;
    assert_eq!(*hub.accepted.lock().unwrap(), vec![1, 2, 3, 4, 5, 6]);
    assert_eq!(upload_stopped(recordings.path(), session), None);
}

/// A stop an earlier daemon recorded is over once the hub accepts this
/// daemon's upload of the session: the `<events.ahr>.upload-stopped` marker is
/// removed, as the connected-server upload does, so it never names a stop
/// that has ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restarted_daemon_whose_upload_is_accepted_removes_the_stop_marker() {
    let recordings = tempfile::tempdir().expect("tempdir");
    let session = "cutover-resumed";
    // The earlier daemon's stop.
    let (url, hub) = spawn_hub(StatusCode::BAD_REQUEST, None).await;
    let first = uploader(&url, recordings.path(), Duration::from_secs(9));
    first.enqueue(session, frame(1));
    let dir = recordings.path().to_path_buf();
    wait_until("the upload stopping", Duration::from_secs(30), || {
        upload_stopped(&dir, session).is_some()
    })
    .await;
    drop(first);
    // The hub is right again, and the daemon starts again.
    *hub.refuse_until.lock().unwrap() = Some(Instant::now());
    let second = uploader(&url, recordings.path(), Duration::from_secs(9));
    second.enqueue(session, frame(2));
    let accepted = Arc::clone(&hub.accepted);
    wait_until("the upload resuming", Duration::from_secs(30), || {
        accepted.lock().unwrap().contains(&2)
    })
    .await;
    wait_until("the marker being removed", Duration::from_secs(10), || {
        upload_stopped(&dir, session).is_none()
    })
    .await;
}
