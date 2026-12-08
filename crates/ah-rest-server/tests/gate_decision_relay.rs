// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A person decides a sudo or egress request on the hub, for a session a
//! daemon runs: the hub relays the decision to the session's daemon over the
//! daemon's reverse stream, and answers what the daemon answers
//! (`specs/Sandboxing/Sudo-Broker.md` § Approval transport, "Decided on any
//! of those servers").
//!
//! - The decision travels with its credential, which the request's `Debug`
//!   never shows.
//! - The daemon's `200` is the route's `200`; its `404` (the request is not
//!   parked there) is the route's `404`.
//! - A daemon with no open stream answers `503`.
//!
//! # Mocks
//!
//! The daemon is this test, answering the hub's request on the real reverse
//! stream registry, as `direct_session_prompt_relay.rs` does.

use ah_local_db::TenantContext;
use ah_rest_api_contract::sudo::{ResolveSudoApprovalRequest, SudoDecision, SudoPolicyScope};
use ah_rest_api_contract::{
    DIRECT_SESSION_ORIGIN_HEADER, DaemonDiffAnswer, DirectSessionRegistration, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::daemon_channel::{DaemonChannelRequest, OpenedChannel};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::handlers::{direct_sessions, sudo_approvals};
use ah_rest_server::state::AppState;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::{Extension, Json};

const SESSION: &str = "direct-gate-session";
const ORIGIN: &str = "origin-device";

async fn hub_with_direct_session(dir: &std::path::Path) -> AppState {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: dir.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(dir.join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await.expect("server state");
    let (state, _abort) = deps.into_state_with_abort_handles();
    let mut headers = HeaderMap::new();
    headers.insert(
        DIRECT_SESSION_ORIGIN_HEADER,
        HeaderValue::from_static(ORIGIN),
    );
    let registered = direct_sessions::register_direct_session(
        Extension(TenantContext::default()),
        None,
        State(state.clone()),
        Path(SESSION.to_string()),
        headers,
        Json(DirectSessionRegistration {
            agent: Some("claude-code".to_string()),
            ..DirectSessionRegistration::bare(SessionStatus::Running)
        }),
    )
    .await
    .unwrap_or_else(|refusal| panic!("registration refused: {}", refusal.status()));
    assert_eq!(registered.status(), StatusCode::CREATED);
    state
}

fn org() -> String {
    TenantContext::default().org_id().as_str().to_string()
}

async fn decide(state: AppState, request_id: u64) -> Result<StatusCode, StatusCode> {
    sudo_approvals::resolve_sudo_approval(
        Extension(TenantContext::default()),
        State(state),
        Path((SESSION.to_string(), request_id)),
        Json(ResolveSudoApprovalRequest {
            decision: SudoDecision::AllowPersist {
                scope: SudoPolicyScope::Project,
            },
            credential: Some("hunter2".to_string()),
        }),
    )
    .await
    .map(|_| StatusCode::OK)
    .map_err(|error| axum::response::IntoResponse::into_response(error).status())
}

/// The hub's request to the daemon, answered with `status`.
async fn answer(state: &AppState, opened: &mut OpenedChannel, status: u16) -> DaemonChannelRequest {
    let request = tokio::time::timeout(std::time::Duration::from_secs(10), opened.requests.recv())
        .await
        .expect("the hub asks the daemon")
        .expect("the stream stays open");
    let DaemonChannelRequest::GateDecision { id, .. } = &request else {
        panic!("expected a gate decision, got {request:?}");
    };
    assert!(state.daemon_channels.answer_json(
        &org(),
        ORIGIN,
        id,
        DaemonDiffAnswer {
            status,
            body: serde_json::json!({"id": 7, "resolved": status == 200}),
        }
    ));
    request
}

#[tokio::test]
async fn the_hub_relays_a_decision_to_the_sessions_daemon_and_answers_as_it_does() {
    let dir = tempfile::tempdir().unwrap();
    let state = hub_with_direct_session(dir.path()).await;
    let mut opened = state.daemon_channels.open(&org(), ORIGIN);

    let pending = tokio::spawn(decide(state.clone(), 7));
    let request = answer(&state, &mut opened, 200).await;
    assert!(
        !format!("{request:?}").contains("hunter2"),
        "the credential is never shown"
    );
    let DaemonChannelRequest::GateDecision {
        session_id,
        decision,
        ..
    } = request
    else {
        unreachable!()
    };
    assert_eq!(session_id, SESSION);
    assert_eq!(
        (
            decision.gate.as_str(),
            decision.request_id,
            decision.verdict,
            decision.scope
        ),
        ("sudo", 7, 2, 2),
        "allow-persist at project scope"
    );
    assert!(
        decision.credential.as_deref() == Some("hunter2"),
        "the credential travels"
    );
    assert_eq!(pending.await.unwrap(), Ok(StatusCode::OK));

    let pending = tokio::spawn(decide(state.clone(), 8));
    answer(&state, &mut opened, 404).await;
    assert_eq!(
        pending.await.unwrap(),
        Err(StatusCode::NOT_FOUND),
        "the daemon's 404 (not parked there) is relayed"
    );

    // The daemon's own words come back: its recorder is unreachable.
    let pending = tokio::spawn(decide(state.clone(), 9));
    let request = tokio::time::timeout(std::time::Duration::from_secs(10), opened.requests.recv())
        .await
        .expect("the hub asks the daemon")
        .expect("the stream stays open");
    let DaemonChannelRequest::GateDecision { id, .. } = &request else {
        panic!("expected a gate decision, got {request:?}");
    };
    assert!(state.daemon_channels.answer_json(
        &org(),
        ORIGIN,
        id,
        DaemonDiffAnswer {
            status: 503,
            body: serde_json::json!({"detail": "the sudo decision could not reach the recorder"}),
        }
    ));
    assert_eq!(pending.await.unwrap(), Err(StatusCode::SERVICE_UNAVAILABLE));
}

#[tokio::test]
async fn a_daemon_with_no_stream_answers_503() {
    let dir = tempfile::tempdir().unwrap();
    let state = hub_with_direct_session(dir.path()).await;
    assert_eq!(decide(state, 7).await, Err(StatusCode::SERVICE_UNAVAILABLE));
}
