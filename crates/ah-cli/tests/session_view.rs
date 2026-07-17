// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration test for the `ah session view` launch path (Session-Sharing
//! **M12**).
//!
//! `ah session view <SESSION_ID>` is the production command that finally makes
//! the TUI Share popup user-reachable against a *remote REST session*: it
//! resolves an `ah_rest_client::RestClient`, fetches the session's recorded
//! event history, and builds the Agent Activity viewer dependencies with the
//! client threaded in as the live Share-popup seam (`session_share_api`) and the
//! `session_id` set.
//!
//! Driving the full interactive terminal loop in a test is impractical, so this
//! test exercises the *real* construction seam end-to-end against an in-process
//! REST stub:
//!
//! 1. Fetch recorded history through the real
//!    [`ah_cli::session_cmd::fetch_session_activity_history`] (hits the stub's
//!    `/events/history` endpoint and lowers contract events into core events).
//! 2. Build the viewer deps through the real
//!    [`ah_tui::agent_session_loop::build_remote_session_view_deps`].
//!
//! It then asserts the two properties that make Share reachable — a threaded
//! `session_share_api` and a populated `session_id` — plus that the recorded
//! history actually populated the timeline via the shared
//! `task_event_to_activity_row` mapping.
//!
//! @tag session-sharing cli

use std::sync::Arc;

use ah_rest_api_contract::{SessionEvent, SessionThoughtEvent};
use ah_rest_client::{AuthConfig, RestClient};
use ah_tui::view_model::task_execution::AgentActivityRow;
use axum::{Json, Router, extract::Path as AxPath, routing::get};
use serde_json::json;
use tokio::{net::TcpListener, task::JoinHandle};

struct RunningStub {
    base_url: String,
    handle: JoinHandle<()>,
}

/// Start an in-process stub serving `GET /events/history` for a session with a
/// fixed, newest-first recorded event history (exactly as the real server
/// returns it).
async fn start_history_stub() -> RunningStub {
    // Two recorded thoughts. The server returns events newest-first, so the
    // later thought ("planning") is listed before the earlier one ("reading").
    let planning = SessionEvent::Thought(SessionThoughtEvent {
        thought: b"planning the change".to_vec(),
        reasoning: None,
        timestamp: 2,
    });
    let reading = SessionEvent::Thought(SessionThoughtEvent {
        thought: b"reading the files".to_vec(),
        reasoning: None,
        timestamp: 1,
    });
    let events_json = vec![
        serde_json::to_value(&planning).expect("serialize planning"),
        serde_json::to_value(&reading).expect("serialize reading"),
    ];

    let app = Router::new().route(
        "/api/v1/sessions/:id/events/history",
        get(move |AxPath(_id): AxPath<String>| {
            let events = events_json.clone();
            async move {
                Json(json!({
                    "events": events,
                    "has_more": false,
                    "oldest_timestamp": 1,
                    "total_count": 2,
                }))
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind stub");
    let addr = listener.local_addr().expect("stub addr");
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve stub");
    });
    RunningStub {
        base_url: format!("http://{addr}"),
        handle,
    }
}

#[tokio::test]
async fn session_view_threads_share_client_and_populates_timeline() {
    let stub = start_history_stub().await;
    let client =
        RestClient::from_url(&stub.base_url, AuthConfig::default()).expect("build rest client");

    // Real fetch path: hits `/events/history`, reverses to chronological order,
    // and lowers contract events into core `SessionEvent`s.
    let history = ah_cli::session_cmd::fetch_session_activity_history(&client, "sess-view-1")
        .await
        .expect("fetch recorded history");
    assert_eq!(history.len(), 2, "both recorded events were fetched");
    // Oldest-first after the reversal: the "reading" thought (ts=1) comes first.
    match &history[0] {
        ah_core::SessionEvent::Thought { thought, .. } => {
            assert_eq!(thought, "reading the files", "history is chronological");
        }
        other => panic!("expected first history event to be a Thought, got {other:?}"),
    }

    // Real deps-construction seam: threads the client in as the Share popup API
    // and pre-populates the timeline from the fetched history.
    let deps = ah_tui::agent_session_loop::build_remote_session_view_deps(
        Arc::new(client),
        "sess-view-1",
        &history,
    );

    // The whole point of the launch path: the Share popup is now reachable and
    // wired live to the server.
    assert!(
        deps.session_share_api.is_some(),
        "the RestClient must be threaded in as the live Share popup seam"
    );
    assert_eq!(
        deps.session_id.as_deref(),
        Some("sess-view-1"),
        "the session id must be set so open_share binds to the right session"
    );

    // The recorded history populated the timeline via task_event_to_activity_row.
    assert_eq!(
        deps.activity_entries.len(),
        2,
        "recorded history populated the Agent Activity timeline"
    );
    match &deps.activity_entries[0].1 {
        AgentActivityRow::AgentThought { thought } => {
            assert_eq!(thought, "reading the files");
        }
        other => panic!("expected first timeline row to be an AgentThought, got {other:?}"),
    }

    stub.handle.abort();
}
