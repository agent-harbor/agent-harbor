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
