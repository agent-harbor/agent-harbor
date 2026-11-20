// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub lists the upgrade state a direct session's daemon reports with its
//! registration (`PUT /api/v1/sessions/{id}/direct`), so a manager finds every
//! session with an agent upgrade pending, or a runner on an old build, from
//! the hub.
//!
//! The hub judges nothing itself: it sees neither the origin's installed
//! version nor its runners. A hub that is also a host's daemon has a marks
//! source of its own, which judges only its own sessions; it must not clear
//! what another machine's daemon reported.
//!
//! The handlers run against a real single-user server state (no mock): the
//! only stand-in is the test calling the handler functions directly instead
//! of over HTTP, and the hub's own marks source, a closure that marks nothing
//! and records what it was asked about, in place of the activation store and
//! runners directory a daemon reads.

// specs/Live-Upgrades.md § Display; specs/REST-Service/API.md
// `PUT /api/v1/sessions/{id}/direct`.

use std::sync::{Arc, Mutex};

use ah_local_db::{TeamContext, TenantContext};
use ah_rest_api_contract::{
    DIRECT_SESSION_ORIGIN_HEADER, DirectSessionRegistration, FilterQuery, Session, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::handlers::direct_sessions;
use ah_rest_server::state::AppState;
use ah_rest_server::upgrade_marks::UpgradeMarkSets;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::{Extension, Json};

async fn hub(dir: &std::path::Path) -> AppState {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: dir.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(dir.join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await.expect("server state");
    let (state, _abort) = deps.into_state_with_abort_handles();
    state
}

async fn register(state: &AppState, session_id: &str, registration: DirectSessionRegistration) {
    let mut headers = HeaderMap::new();
    headers.insert(
        DIRECT_SESSION_ORIGIN_HEADER,
        HeaderValue::from_static("device-a"),
    );
    let answer: Result<Response, Response> = direct_sessions::register_direct_session(
        Extension(TenantContext::default()),
        None,
        State(state.clone()),
        Path(session_id.to_string()),
        headers,
        Json(registration),
    )
    .await;
    let status = match answer {
        Ok(response) | Err(response) => response.status(),
    };
    assert!(
        status == StatusCode::CREATED || status == StatusCode::OK,
        "registration of {session_id} answered {status}"
    );
}

fn registration(
    status: SessionStatus,
    runner_behind: bool,
    agent_upgrade_pending: bool,
) -> DirectSessionRegistration {
    DirectSessionRegistration {
        agent: Some("claude".to_string()),
        agent_version: Some("2.1.312".to_string()),
        runner_behind,
        agent_upgrade_pending,
        ..DirectSessionRegistration::bare(status)
    }
}

/// The session as `GET /api/v1/sessions/{id}` answers it.
async fn detail(state: &AppState, session_id: &str) -> Session {
    ah_rest_server::handlers::sessions::get_session(
        Extension(TenantContext::default()),
        State(state.clone()),
        Path(session_id.to_string()),
    )
    .await
    .expect("the session reads back")
    .0
    .session
}

/// The session as `GET /api/v1/sessions` lists it.
async fn listed(state: &AppState, session_id: &str) -> Session {
    let list = ah_rest_server::handlers::sessions::list_sessions(
        Extension(TenantContext::default()),
        Extension(TeamContext::new(TenantContext::default(), None)),
        State(state.clone()),
        Query(FilterQuery::default()),
        axum::http::Extensions::new(),
    )
    .await
    .expect("the hub lists its sessions")
    .0;
    list.items
        .into_iter()
        .find(|session| session.id == session_id)
        .unwrap_or_else(|| panic!("{session_id} is listed"))
}

fn marks(session: &Session) -> (bool, bool) {
    (
        session.activity.runner_behind,
        session.activity.agent_upgrade_pending,
    )
}

/// What a daemon reports is listed and shown, through the hub's own marks
/// source, which is never asked about another machine's session; a
/// re-registration replaces it, and an ended session reads unmarked.
#[tokio::test]
async fn the_hub_lists_the_upgrade_state_a_direct_sessions_daemon_reports() {
    let dir = tempfile::tempdir().unwrap();
    let state = hub(dir.path()).await;
    let asked = Arc::new(Mutex::new(Vec::<String>::new()));
    let recorded = Arc::clone(&asked);
    state.upgrade_marks.install(move |ids: &[String]| {
        recorded.lock().unwrap().extend(ids.iter().cloned());
        UpgradeMarkSets::default()
    });

    register(
        &state,
        "s-pending",
        registration(SessionStatus::Running, true, true),
    )
    .await;
    register(
        &state,
        "s-behind",
        registration(SessionStatus::Running, true, false),
    )
    .await;
    register(
        &state,
        "s-plain",
        registration(SessionStatus::Running, false, false),
    )
    .await;

    for (id, expected) in [
        ("s-pending", (true, true)),
        ("s-behind", (true, false)),
        ("s-plain", (false, false)),
    ] {
        assert_eq!(marks(&listed(&state, id).await), expected, "{id} as listed");
        assert_eq!(marks(&detail(&state, id).await), expected, "{id} in detail");
    }
    assert!(
        asked.lock().unwrap().is_empty(),
        "the hub's own source judges only its own sessions: {:?}",
        asked.lock().unwrap()
    );

    // A re-registration replaces the marks: one that omits them clears them.
    register(
        &state,
        "s-pending",
        registration(SessionStatus::Running, false, true),
    )
    .await;
    assert_eq!(marks(&listed(&state, "s-pending").await), (false, true));
    register(
        &state,
        "s-pending",
        registration(SessionStatus::Running, false, false),
    )
    .await;
    assert_eq!(marks(&listed(&state, "s-pending").await), (false, false));

    // A session the hub holds in its cache (any write of its own through the
    // session store puts it there) reads the marks its row has now: a
    // re-registration that clears them is not undone by the cached copy.
    register(
        &state,
        "s-cached",
        registration(SessionStatus::Running, true, true),
    )
    .await;
    let cached = state
        .session_store
        .get_session("s-cached")
        .await
        .expect("the store reads")
        .expect("the session is held");
    state
        .session_store
        .update_session("s-cached", &cached)
        .await
        .expect("the hub writes the session");
    assert_eq!(marks(&listed(&state, "s-cached").await), (true, true));
    register(
        &state,
        "s-cached",
        registration(SessionStatus::Running, false, false),
    )
    .await;
    assert_eq!(marks(&listed(&state, "s-cached").await), (false, false));
    assert_eq!(marks(&detail(&state, "s-cached").await), (false, false));

    // A session the hub records as ended by a write of its own (only the
    // row's status, as a hub path may write it) reads unmarked, whatever
    // marks its row still holds.
    register(
        &state,
        "s-stale",
        registration(SessionStatus::Running, true, true),
    )
    .await;
    assert_eq!(marks(&listed(&state, "s-stale").await), (true, true));
    ah_local_db::SessionStore::for_database(&state.db, &TenantContext::default())
        .update_status(
            "s-stale",
            "completed",
            Some(&chrono::Utc::now().to_rfc3339()),
        )
        .await
        .expect("the status is written");
    assert_eq!(marks(&listed(&state, "s-stale").await), (false, false));
    assert_eq!(marks(&detail(&state, "s-stale").await), (false, false));

    // A session that ended has no runner and no agent to upgrade, whatever
    // its last registration said.
    let mut ended = registration(SessionStatus::Completed, true, true);
    ended.ended_at = Some(chrono::Utc::now());
    register(&state, "s-behind", ended).await;
    assert_eq!(marks(&listed(&state, "s-behind").await), (false, false));
    assert_eq!(marks(&detail(&state, "s-behind").await), (false, false));
}
