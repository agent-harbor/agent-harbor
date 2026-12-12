// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Higher-layer verification for Session-Lifecycle M0: the authoritative
//! Live/Dormant/Resuming liveness state is persisted on session records and
//! exposed over REST, and a dormant session remains addressable.
//!
//! The lowest-layer contract is pinned in
//! `crates/ah-running-agent/tests/session_state.rs`
//! (`test_session_state_live_dormant_resuming`); this cell drives the real
//! `/api/v1/sessions` REST surface to prove the state shows up at the
//! user-facing boundary and that the previous "prompt errors on a paused
//! session" behavior is replaced by an addressable, resumable session.
//!
//! Validates `specs/Session-Lifecycle.md` and the M0 milestone in
//! `milestones/Session-Lifecycle.milestones.org`.
//!
//! It also carries M3 of
//! `milestones/2026-10-01-agentic-ux-improvements.milestones.org`
//! (`test_existing_terminal_checks_accept_both_states`), because the question
//! that milestone risks — "does a waiter still leave on a status it has never
//! seen?" — is the same question this file already drives at the REST
//! boundary, over the same persisted column.
//!
//! @tag session-lifecycle
//! @tag rest-api
//! @tag integration
//! @spec specs/Session-Lifecycle.md
//! @spec specs/Agent-Session-Supervision.md

use std::net::TcpListener;
use std::time::Duration;

use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
    models::DatabaseSessionStore,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use serial_test::serial;
use tokio::task::JoinHandle;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
    pool: sqlx::AnyPool,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_server() -> RunningServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    let addr = listener.local_addr().expect("local addr");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let mut state = deps.into_state();
    // Session lifecycle delivery is defined in terms of the durable SQL inbox;
    // the mock-control store deliberately cannot model process-restart
    // recovery. Keep the mock controller, but exercise the production store.
    let durable_session_store =
        std::sync::Arc::new(DatabaseSessionStore::new(std::sync::Arc::clone(&state.db)));
    state.session_store = durable_session_store.clone();
    state.background_session_store = durable_session_store;
    let pool = state.db.pool().clone();
    let server = Server::with_state(config, state).await.expect("server");
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });
    wait_for_health(&base_url).await;
    RunningServer {
        base_url,
        handle,
        pool,
    }
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn create_session(client: &Client, base_url: &str) -> String {
    let response = client
        .post(format!("{base_url}/api/v1/sessions"))
        .json(&json!({ "prompt": "drive the session liveness state machine" }))
        .send()
        .await
        .expect("create session request");
    assert!(
        response.status().is_success(),
        "session must be created, got {}",
        response.status()
    );
    let body: Value = response.json().await.expect("create session json");
    body["session_id"].as_str().expect("session_id in response").to_string()
}

async fn get_session(client: &Client, base_url: &str, session_id: &str) -> (StatusCode, Value) {
    let response = client
        .get(format!("{base_url}/api/v1/sessions/{session_id}"))
        .send()
        .await
        .expect("get session request");
    let status = response.status();
    let body: Value = response.json().await.expect("get session json");
    (status, body)
}

async fn post_lifecycle(
    client: &Client,
    base_url: &str,
    session_id: &str,
    verb: &str,
) -> (StatusCode, String) {
    let response = client
        .post(format!("{base_url}/api/v1/sessions/{session_id}/{verb}"))
        .send()
        .await
        .unwrap_or_else(|_| panic!("{verb} request"));
    let status = response.status();
    let body = response.text().await.expect("lifecycle response body");
    (status, body)
}

/// Liveness/restore state is persisted and returned over REST; a dormant
/// session is addressable.
#[tokio::test]
#[serial]
async fn test_session_state_persisted_and_exposed() {
    let mut log = FailureLog::new("session-liveness-state", "persisted-and-exposed");
    let server = spawn_server().await;
    let client = Client::new();
    let base_url = server.base_url.clone();

    // A freshly created session is queued: no live process backs it yet, so it
    // is Dormant — and immediately addressable over REST with its authoritative
    // liveness exposed.
    let session_id = create_session(&client, &base_url).await;
    let (status, body) = get_session(&client, &base_url, &session_id).await;
    log.record(format_args!(
        "created_session={session_id} status={status} body={body}"
    ));
    assert_eq!(
        status,
        StatusCode::OK,
        "dormant session must be addressable"
    );
    assert_eq!(body["id"].as_str(), Some(session_id.as_str()));
    assert_eq!(body["status"].as_str(), Some("queued"));
    assert_eq!(
        body["liveness"].as_str(),
        Some("dormant"),
        "queued session must expose liveness=dormant; body={body}"
    );

    // The mock controller owns its resume boundary. Production TaskExecutor
    // coverage separately proves the full M2 filesystem continuation path.
    // Once the handler returns, the persisted REST projection is Running / Live.
    let (resume_status, resume_body) =
        post_lifecycle(&client, &base_url, &session_id, "resume").await;
    log.record(format_args!(
        "resume_status={resume_status} body={resume_body}"
    ));
    assert!(
        resume_status.is_success(),
        "resume should succeed, got {resume_status}"
    );
    let (_, body) = get_session(&client, &base_url, &session_id).await;
    let durable_status: String = sqlx::query_scalar("SELECT status FROM sessions WHERE id = ?")
        .bind(&session_id)
        .fetch_one(&server.pool)
        .await
        .expect("read durable status after resume");
    let delivery_operations: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM session_delivery_operations WHERE session_id = ?")
            .bind(&session_id)
            .fetch_one(&server.pool)
            .await
            .expect("count delivery operations after resume");
    log.record(format_args!(
        "after_resume={body} durable_status={durable_status} delivery_operations={delivery_operations}"
    ));
    assert_eq!(body["status"].as_str(), Some("running"));
    assert_eq!(
        body["liveness"].as_str(),
        Some("live"),
        "resumed session must expose liveness=live; body={body}"
    );

    // Parking the session returns it to Dormant; it stays addressable.
    let (pause_status, pause_body) = post_lifecycle(&client, &base_url, &session_id, "pause").await;
    log.record(format_args!(
        "pause_status={pause_status} body={pause_body}"
    ));
    assert!(
        pause_status.is_success(),
        "pause should succeed, got {pause_status}"
    );
    let (status, body) = get_session(&client, &base_url, &session_id).await;
    log.record(format_args!("after_pause_status={status} body={body}"));
    assert_eq!(
        status,
        StatusCode::OK,
        "paused session must stay addressable"
    );
    assert_eq!(body["status"].as_str(), Some("pausing"));
    assert_eq!(
        body["liveness"].as_str(),
        Some("dormant"),
        "paused session must expose liveness=dormant; body={body}"
    );

    // Prompting a paused (Dormant) session resumes the runtime before delivering
    // the structured turn. A successful response therefore means the resumed
    // consumer is live, rather than exposing the transient Resuming state.
    let prompt_response = client
        .post(format!("{base_url}/api/v1/sessions/{session_id}/prompt"))
        .json(&json!({ "prompt": "please continue" }))
        .send()
        .await
        .expect("prompt request");
    let prompt_status = prompt_response.status();
    assert_eq!(
        prompt_status,
        StatusCode::OK,
        "prompting a dormant session must be addressable, not rejected"
    );
    let prompt_body: Value = prompt_response.json().await.expect("prompt json");
    log.record(format_args!(
        "prompt_status={prompt_status} body={prompt_body}"
    ));
    assert_eq!(
        prompt_body["accepted"].as_bool(),
        Some(true),
        "dormant prompt must be accepted; body={prompt_body}"
    );

    let (_, body) = get_session(&client, &base_url, &session_id).await;
    log.record(format_args!("after_prompt={body}"));
    assert_eq!(
        body["liveness"].as_str(),
        Some("live"),
        "an accepted dormant prompt has resumed a live structured consumer; body={body}"
    );
}

/// Every waiter that leaves on a terminal status leaves on both of the
/// resource-axis states, and the persisted column survives the round trip to
/// REST.
///
/// ## The failure mode, which is a hang rather than an error
///
/// Adding a variant to `SessionStatus` is free. The hazard is the dozen
/// independent places that decided terminality with their own
/// `matches!(status, Completed | Failed | Cancelled | Stopped)`: a `matches!`
/// with no arm for a new variant compiles, answers `false`, and the loop that
/// consulted it keeps going on a session that will never change again. Nothing
/// fails; the process simply does not stop.
///
/// Three vocabularies had to be reconciled, and this is the cell that holds
/// them together:
///
///   * `SessionStatus::is_terminal` — the contract's own predicate, which
///     every enum-level waiter and reconciler now delegates to;
///   * `ah_rest_server::budget::is_terminal` — spend accounting, which the
///     notification channel's `TERMINAL_STATUSES` doc names as the set it
///     mirrors;
///   * `ah_notification_routing::lifecycle_of_status` — the raw-column
///     classifier `ah agent notifications` exits on, reached from a different crate
///     and a different type.
///
/// ## Why the REST round trip is here too
///
/// The agreement above is a property of three functions. The *projection* is
/// where the worst silent failure lived: `models.rs::string_to_session_status`
/// ended `_ => SessionStatus::Queued`, so a persisted `finished` row would
/// have been served over REST as **queued** — a terminal session re-entering
/// the active set, with every terminal check correctly agreeing it had not
/// happened yet. So the second half writes each status into the durable
/// `sessions` table the server reads and asks the real handler for it back.
///
/// @tag session-lifecycle
/// @tag session-supervision
/// @tag rest-api
/// @tag integration
/// @spec specs/Agent-Session-Supervision.md
#[tokio::test]
#[serial]
async fn test_existing_terminal_checks_accept_both_states() {
    use ah_notification_routing::{SessionLifecycle, lifecycle_of_status};
    use ah_rest_api_contract::{SessionLiveness, SessionStatus};

    let mut log = FailureLog::new("session-liveness-state", "terminal-checks-accept-both");

    // The two states, named, so a failure says which one is missing.
    for status in [SessionStatus::Finished, SessionStatus::Reclaimed] {
        assert!(
            status.is_terminal(),
            "{status} must be terminal for the contract"
        );
        assert!(
            ah_rest_server::budget::is_terminal(status.clone()),
            "{status} must be terminal for spend accounting, or a finished \
             session keeps being charged"
        );
        assert_eq!(
            lifecycle_of_status(&status.to_string()),
            SessionLifecycle::Ended,
            "{status} must end the notification stream, or `ah agent notifications` \
             polls a session that will never change again"
        );
    }

    // And all three agree across the WHOLE taxonomy, in both directions, so a
    // fourteenth variant cannot be added to one vocabulary alone.
    for status in SessionStatus::all() {
        let column = status.to_string();
        let contract = status.is_terminal();
        let spend = ah_rest_server::budget::is_terminal(status.clone());
        let stream = lifecycle_of_status(&column) == SessionLifecycle::Ended;
        assert_eq!(
            (contract, spend, stream),
            (contract, contract, contract),
            "the three terminal vocabularies disagree about {column:?}: \
             contract={contract} spend={spend} stream={stream}. Whichever one \
             says `false` is the one whose waiter never leaves"
        );
    }

    // The boundary. Each status is written into the durable column the server
    // serves from, and read back through the real handler.
    let server = spawn_server().await;
    let client = Client::new();
    let base_url = server.base_url.clone();
    let session_id = create_session(&client, &base_url).await;

    for status in SessionStatus::all() {
        let column = status.to_string();
        sqlx::query("UPDATE sessions SET status = ? WHERE id = ?")
            .bind(&column)
            .bind(&session_id)
            .execute(&server.pool)
            .await
            .expect("write the durable status");
        let (code, body) = get_session(&client, &base_url, &session_id).await;
        log.record(format_args!("durable={column} http={code} body={body}"));
        assert_eq!(code, StatusCode::OK, "{column} must stay addressable");
        assert_eq!(
            body["status"].as_str(),
            Some(column.as_str()),
            "a persisted {column:?} row must be served back as {column:?}. A \
             fallback variant in the projection is how a terminal session \
             re-enters the active set: body={body}"
        );
        let expected_liveness = match status.liveness() {
            SessionLiveness::Live => "live",
            SessionLiveness::Dormant => "dormant",
            SessionLiveness::Resuming => "resuming",
        };
        assert_eq!(
            body["liveness"].as_str(),
            Some(expected_liveness),
            "{column} must expose liveness={expected_liveness}; body={body}"
        );
    }
}
