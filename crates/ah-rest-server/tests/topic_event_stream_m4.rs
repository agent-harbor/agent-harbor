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

/// Whether `frame` is the prevented-halts level the follow publishes
/// (`specs/Prevented-Halts-Metric.md` PHM-AREQ1): a `session` frame with no
/// id, derived state and not part of the timeline.
fn is_halts_publication(frame: &Frame) -> bool {
    frame.id.is_none() && frame.data.contains(r#""type":"prevented_halts""#)
}

/// The ids of the next `n` timeline frames: `session` frames other than the
/// prevented-halts publications (other frame types skipped).
async fn session_ids(sse: &mut mpsc::UnboundedReceiver<Frame>, n: usize) -> Vec<String> {
    let mut ids = Vec::new();
    while ids.len() < n {
        let frame = tokio::time::timeout(WAIT, sse.recv())
            .await
            .expect("a frame within the wait")
            .expect("the stream is open");
        if frame.event == "session" && !is_halts_publication(&frame) {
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

/// The `(leaf, count)` pairs of a `prevented_halts` publication's `leaves`.
fn leaves_of(publication: &serde_json::Value) -> Vec<(String, u64)> {
    publication["leaves"]
        .as_array()
        .expect("the publication carries its leaves")
        .iter()
        .map(|leaf| {
            (
                leaf["leaf"].as_str().expect("a leaf key").to_string(),
                leaf["count"].as_u64().expect("a leaf count"),
            )
        })
        .collect()
}

/// Session-Analytics M7 D3 (`specs/Prevented-Halts-Metric.md` PHM-AREQ1, §
/// "Publication of the leaves"): a follower that reconnects to a session's
/// topic with `Last-Event-ID` mid-history is sent only the events after its
/// cursor, yet the prevented-halts level it is published is the whole
/// session's, episodes before the cursor included. The topic folds every
/// event it publishes, and the follower takes the level from it; the follower
/// reads no history before its cursor for it.
///
/// Over HTTP against the harness's store, which keeps topics, so the session
/// is served by the topic follow and not the legacy stream (checked: every
/// timeline frame carries an id). No mocks beyond the harness's test task
/// controller, which no step here drives.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reconnect_mid_history_is_published_the_level_of_the_whole_session() {
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let session_id = harness.create_session().await;
    assert!(
        harness.session_store.active_sessions().is_some(),
        "the store keeps topics, so the follow is the topic path"
    );
    // The creation's status is event 1. Before the cursor: an interactive
    // stall resumed (recorded twice, one episode) and an absorbed rate limit,
    // then a log line, the follower's last event. After it: a dispatcher
    // restart.
    push(
        &harness,
        &session_id,
        SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 10),
    )
    .await;
    push(
        &harness,
        &session_id,
        SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 11),
    )
    .await;
    push(
        &harness,
        &session_id,
        SessionEvent::proxy_rate_limit_absorbed("req-1", 1, 1_000, 12),
    )
    .await;
    push(&harness, &session_id, line(5)).await;
    push(
        &harness,
        &session_id,
        SessionEvent::dispatcher_restarted("camp-1", 1, 14),
    )
    .await;

    let mut resumed = subscribe(&harness.rest_url, &session_id, Some("5"), "").await;
    let mut ids = Vec::new();
    let publication = loop {
        let frame = tokio::time::timeout(WAIT, resumed.recv())
            .await
            .expect("a frame within the wait")
            .expect("the stream is open");
        if frame.event != "session" {
            continue;
        }
        let data: serde_json::Value =
            serde_json::from_str(&frame.data).expect("a session frame's data is JSON");
        if data["type"] == "prevented_halts" {
            assert_eq!(frame.id, None, "a publication carries no timeline id");
            break data;
        }
        ids.push(frame.id.unwrap_or_else(|| format!("no id: {}", frame.data)));
    };
    assert_eq!(
        ids,
        strings([6]),
        "the follower is sent only the event after its cursor, with its id"
    );
    assert_eq!(
        (publication["count"].as_u64(), leaves_of(&publication)),
        (
            Some(3),
            vec![
                ("proxy.rate_limit".to_string(), 1),
                ("loop.dispatcher_restart".to_string(), 1),
                ("stall.interactive".to_string(), 1),
            ]
        ),
        "the level folds the episodes before the cursor too: {publication}"
    );
    harness.shutdown();
}

/// The next prevented-halts publication of `sse`, and the ids of the
/// timeline frames before it.
async fn next_publication(
    sse: &mut mpsc::UnboundedReceiver<Frame>,
) -> (Vec<String>, serde_json::Value) {
    let mut ids = Vec::new();
    loop {
        let frame = tokio::time::timeout(WAIT, sse.recv())
            .await
            .expect("a frame within the wait")
            .expect("the stream is open");
        if frame.event != "session" {
            continue;
        }
        let data: serde_json::Value =
            serde_json::from_str(&frame.data).expect("a session frame's data is JSON");
        if data["type"] == "prevented_halts" {
            assert_eq!(frame.id, None, "a publication carries no timeline id");
            return (ids, data);
        }
        ids.push(frame.id.unwrap_or_else(|| format!("no id: {}", frame.data)));
    }
}

/// Session-Analytics M7 D3 (`specs/Prevented-Halts-Metric.md` PHM-AREQ1): a
/// topic evicted (HHP-M4 F5) and entered again by the session's next event
/// knows nothing of the events before it, yet its followers are published
/// the level of the whole session: the store seeds the topic's level from
/// the session's events it holds when it publishes that event. A follower
/// resuming at the re-entered topic's floor is served from the ring and
/// reads no history; one resuming further back reads only the gap after its
/// cursor. Over HTTP against the harness's store; no mocks beyond the
/// harness's test task controller, which no step here drives.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_evicted_topic_entered_again_publishes_the_level_of_the_whole_session() {
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let session_id = harness.create_session().await;
    // The creation's status is event 1; then an interactive stall resumed
    // (recorded twice, one episode), an absorbed rate limit and a log line.
    push(
        &harness,
        &session_id,
        SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 10),
    )
    .await;
    push(
        &harness,
        &session_id,
        SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 11),
    )
    .await;
    push(
        &harness,
        &session_id,
        SessionEvent::proxy_rate_limit_absorbed("req-1", 1, 1_000, 12),
    )
    .await;
    push(&harness, &session_id, line(5)).await;

    // Evicted, as the sweep does a while after a session ends; the next
    // event (a dispatcher restart, event 6) enters it again, numbered from
    // the store, with events 1..=5 below its floor.
    let topics = harness.session_store.active_sessions().expect("the store keeps topics");
    assert!(
        topics.remove(&session_id).is_some(),
        "the topic was evicted"
    );
    push(
        &harness,
        &session_id,
        SessionEvent::dispatcher_restarted("camp-1", 1, 14),
    )
    .await;
    let topic = topics.get(&session_id).expect("the next event entered the topic again");
    assert_eq!(
        topic.last_id().map(|id| id.to_string()),
        Some("6".to_string()),
        "the re-entered topic holds the new event"
    );

    let whole_session = (
        Some(3),
        vec![
            ("proxy.rate_limit".to_string(), 1),
            ("loop.dispatcher_restart".to_string(), 1),
            ("stall.interactive".to_string(), 1),
        ],
    );

    // At the floor: the ring serves the follower, and no history is read.
    let loads = ah_rest_server::handlers::sessions::history_loads();
    let mut from_5 = subscribe(&harness.rest_url, &session_id, Some("5"), "").await;
    let (ids, publication) = next_publication(&mut from_5).await;
    assert_eq!(ids, strings([6]), "only the event after the cursor");
    assert_eq!(
        (publication["count"].as_u64(), leaves_of(&publication)),
        whole_session,
        "the level counts the episodes below the re-entered topic's floor: {publication}"
    );
    assert_eq!(
        ah_rest_server::handlers::sessions::history_loads(),
        loads,
        "the reconnect read no history"
    );

    // Further back: the gap after the cursor comes from history, the level
    // is still the whole session's, published once the follower caught up.
    let mut from_3 = subscribe(&harness.rest_url, &session_id, Some("3"), "").await;
    let (ids, publication) = next_publication(&mut from_3).await;
    assert_eq!(ids, strings(4..=6), "history, then the new ring");
    assert_eq!(
        (publication["count"].as_u64(), leaves_of(&publication)),
        whole_session,
        "{publication}"
    );
    harness.shutdown();
}
