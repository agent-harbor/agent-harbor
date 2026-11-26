// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HHP-M4: `GET /sessions/{id}/events` served from the session's topic, over
//! HTTP: a reconnect with `Last-Event-ID` gets exactly the events it missed,
//! with their ids, and reads no history; `?kinds=` keeps only the named
//! event types; an unknown kind is a 400 that lists the valid ones.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::{SessionEvent, SessionLogLevel};
use ah_rest_server::models::SessionStore;
use common::rest_harness::RestHarness;
use common::test_controller::TestTaskController;
use futures::StreamExt;
use reqwest::{Client, StatusCode};
use tokio::sync::mpsc;

const WAIT: Duration = Duration::from_secs(10);

/// One SSE frame: its event type, id and data.
#[derive(Debug)]
struct Frame {
    event: String,
    id: Option<String>,
    data: String,
}

/// Open the session's event stream with `last_event_id` and `query`, and
/// forward every frame that carries data.
async fn subscribe(
    rest_url: &str,
    session_id: &str,
    last_event_id: Option<&str>,
    query: &str,
) -> mpsc::UnboundedReceiver<Frame> {
    let mut request = Client::new().get(format!(
        "{rest_url}/api/v1/sessions/{session_id}/events{query}"
    ));
    if let Some(id) = last_event_id {
        request = request.header("Last-Event-ID", id);
    }
    let response = request.send().await.expect("open SSE");
    assert_eq!(response.status(), StatusCode::OK, "SSE subscription opens");
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut stream = response.bytes_stream();
        let mut buffer = Vec::new();
        while let Some(Ok(chunk)) = stream.next().await {
            buffer.extend_from_slice(&chunk);
            while let Some(end) = buffer.windows(2).position(|window| window == b"\n\n") {
                let raw: Vec<u8> = buffer.drain(..end + 2).collect();
                let mut frame = Frame {
                    event: "message".into(),
                    id: None,
                    data: String::new(),
                };
                for line in String::from_utf8_lossy(&raw).lines() {
                    if let Some(name) = line.strip_prefix("event:") {
                        frame.event = name.trim().to_string();
                    } else if let Some(id) = line.strip_prefix("id:") {
                        frame.id = Some(id.trim().to_string());
                    } else if let Some(data) = line.strip_prefix("data:") {
                        frame.data.push_str(data.trim());
                    }
                }
                if !frame.data.is_empty() && tx.send(frame).is_err() {
                    return;
                }
            }
        }
    });
    rx
}

/// The ids of the next `n` `session` frames (other frame types skipped).
async fn session_ids(sse: &mut mpsc::UnboundedReceiver<Frame>, n: usize) -> Vec<String> {
    let mut ids = Vec::new();
    while ids.len() < n {
        let frame = tokio::time::timeout(WAIT, sse.recv())
            .await
            .expect("a frame within the wait")
            .expect("the stream is open");
        if frame.event == "session" {
            ids.push(frame.id.unwrap_or_else(|| format!("no id: {}", frame.data)));
        }
    }
    ids
}

/// Append `event` to the session as the store's callers do.
async fn push(harness: &RestHarness, session_id: &str, event: SessionEvent) {
    harness
        .session_store
        .add_session_event(session_id, event)
        .await
        .expect("append");
}

fn line(n: u64) -> SessionEvent {
    SessionEvent::log(
        SessionLogLevel::Info,
        format!("line {n}"),
        None,
        1_700_000_000_000 + n,
    )
}

fn strings(values: impl IntoIterator<Item = u64>) -> Vec<String> {
    values.into_iter().map(|n| n.to_string()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnect_with_last_event_id_is_served_from_the_ring_over_http() {
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let session_id = harness.create_session().await;
    // The creation's status is the session's event 1.
    for n in 2..=6 {
        push(&harness, &session_id, line(n)).await;
    }

    let mut first = subscribe(&harness.rest_url, &session_id, None, "").await;
    assert_eq!(session_ids(&mut first, 6).await, strings(1..=6));

    let loads = ah_rest_server::handlers::sessions::history_loads();
    let mut resumed = subscribe(&harness.rest_url, &session_id, Some("3"), "").await;
    assert_eq!(
        session_ids(&mut resumed, 3).await,
        strings(4..=6),
        "exactly the missed events"
    );
    push(&harness, &session_id, line(7)).await;
    assert_eq!(
        session_ids(&mut resumed, 1).await,
        strings([7]),
        "then live, with its id"
    );
    assert_eq!(
        ah_rest_server::handlers::sessions::history_loads(),
        loads,
        "the reconnect read no history"
    );
    harness.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kinds_keeps_only_the_named_event_types_and_an_unknown_kind_is_refused() {
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let session_id = harness.create_session().await;
    push(&harness, &session_id, line(2)).await;

    // Only the log line, not the creation's status.
    let mut logs = subscribe(&harness.rest_url, &session_id, None, "?kinds=log").await;
    assert_eq!(session_ids(&mut logs, 1).await, strings([2]));
    push(&harness, &session_id, line(3)).await;
    assert_eq!(session_ids(&mut logs, 1).await, strings([3]));

    let refused = Client::new()
        .get(format!(
            "{}/api/v1/sessions/{session_id}/events?kinds=log,nope",
            harness.rest_url
        ))
        .send()
        .await
        .expect("request");
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    let body = refused.text().await.expect("body");
    assert!(
        body.contains("nope") && body.contains("llm_usage"),
        "{body}"
    );
    harness.shutdown();
}

/// An uploaded event of a recorded (not direct) session, as
/// `POST /sessions/{id}/recording/append` hands it to live subscribers.
async fn upload(harness: &RestHarness, session_id: &str, text: &str) {
    let event = SessionEvent::log(
        SessionLogLevel::Info,
        text.to_string(),
        None,
        1_700_000_100_000,
    );
    harness
        .session_store
        .publish_session_event(session_id, event)
        .await
        .expect("publish upload");
}

/// The next frame, or `None` once the stream has ended.
async fn next_frame(sse: &mut mpsc::UnboundedReceiver<Frame>) -> Option<Frame> {
    tokio::time::timeout(WAIT, sse.recv())
        .await
        .expect("a frame, or the end, within the wait")
}

/// Read frames until one whose data contains `text`.
async fn frame_with(sse: &mut mpsc::UnboundedReceiver<Frame>, text: &str) -> Frame {
    loop {
        let frame = next_frame(sse).await.expect("the stream is open");
        if frame.data.contains(text) {
            return frame;
        }
    }
}

/// HHP-M4 (the 2b harness finding): a recorded session's uploads, which the
/// store does not number, reach a live follower with their message; the
/// session is served by the legacy stream, uploads before the follower came.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upload_to_a_recorded_session_reaches_a_follower_who_came_after_it() {
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let session_id = harness.create_session().await;
    upload(&harness, &session_id, "hpb:1").await;

    let mut follower = subscribe(&harness.rest_url, &session_id, None, "").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    upload(&harness, &session_id, "hpb:2").await;
    let live = frame_with(&mut follower, "hpb:2").await;
    assert_eq!(live.event, "session");
    harness.shutdown();
}

/// The same while a follower already follows the session's topic: it is
/// told it lagged and its stream ends, with the legacy stream's position of
/// its last event as the `lagged` frame's id; its reconnect from that id gets
/// the next event with no gap and no repeat, and the uploads live.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upload_to_a_recorded_session_hands_a_topic_follower_over_to_the_live_uploads() {
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let session_id = harness.create_session().await;
    let mut follower = subscribe(&harness.rest_url, &session_id, None, "").await;
    assert_eq!(
        session_ids(&mut follower, 1).await,
        strings([1]),
        "on the topic, with ids"
    );

    upload(&harness, &session_id, "hpb:3").await;
    let lagged = frame_with(&mut follower, "after").await;
    assert_eq!(lagged.event, "lagged");
    let resume = lagged.id.clone().expect("the closing lagged frame names where to resume");
    assert_eq!(
        resume, "1",
        "the legacy position of the follower's last event"
    );
    while next_frame(&mut follower).await.is_some() {}

    // While it is away, the hub appends an event of its own.
    push(&harness, &session_id, line(2)).await;
    let mut reconnected = subscribe(&harness.rest_url, &session_id, Some(&resume), "").await;
    assert_eq!(
        session_ids(&mut reconnected, 1).await,
        strings([2]),
        "contiguous: no gap, no repeat"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    upload(&harness, &session_id, "hpb:4").await;
    assert_eq!(frame_with(&mut reconnected, "hpb:4").await.event, "session");
    harness.shutdown();
}

/// HHP-M4 2c: a topic evicted (F5) and entered again (here by the next
/// event, as after a session comes back) serves its followers contiguous
/// ids: what the new ring does not hold comes from history at the same
/// numbers, then live events follow.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_evicted_topic_entered_again_serves_contiguous_ids() {
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let session_id = harness.create_session().await;
    for n in 2..=3 {
        push(&harness, &session_id, line(n)).await;
    }
    let mut first = subscribe(&harness.rest_url, &session_id, None, "").await;
    assert_eq!(session_ids(&mut first, 3).await, strings(1..=3));
    drop(first);

    // Evicted, as the sweep does a while after a session ends.
    let topics = harness.session_store.active_sessions().expect("the store keeps topics");
    assert!(
        topics.remove(&session_id).is_some(),
        "the topic was evicted"
    );
    // The next event enters the topic again, numbered from the store.
    push(&harness, &session_id, line(4)).await;

    let mut from_1 = subscribe(&harness.rest_url, &session_id, Some("1"), "").await;
    assert_eq!(
        session_ids(&mut from_1, 3).await,
        strings(2..=4),
        "history, then the new ring"
    );
    let mut from_3 = subscribe(&harness.rest_url, &session_id, Some("3"), "").await;
    assert_eq!(session_ids(&mut from_3, 1).await, strings([4]));
    push(&harness, &session_id, line(5)).await;
    assert_eq!(session_ids(&mut from_1, 1).await, strings([5]), "then live");
    assert_eq!(session_ids(&mut from_3, 1).await, strings([5]));
    harness.shutdown();
}
