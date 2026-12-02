// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `any` path of a granted Extension intent reaches a session's origin
//! daemon only for the organization the session belongs to.
//!
//! A plugin's tenant names an organization (specs/Plugin-Framework.md, PF-AREQ4:
//! a plugin enabled for tenant A never receives a session of tenant B). On a
//! single-tenant server the plugin routes' default tenant `t1` is tenant zero,
//! the organization the session and its daemon's reverse stream are keyed by
//! ([`ah_rest_server::plugin_sessions::org_of_tenant`]). These tests pin both
//! sides of that rule through the real handlers: the session registered by its
//! daemon over HTTP, a real reverse stream from that daemon, and the intent
//! answered by [`ah_rest_server::plugin_intents::answer_session`].
//!
//! Stand-ins: the test answers the daemon's `viewerIntent` itself (it plays the
//! daemon's answer, which a real daemon gives after its viewer registry), and
//! calls the handlers directly rather than over HTTP, as
//! `direct_session_registration_logs.rs` does. Nothing else is mocked.

use std::sync::{Arc, Mutex};

use ah_core::dashboard_wire::{ViewerIntent, ViewerPopup};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_plugin_protocol::messages::IntentResultParams;
use ah_rest_api_contract::{
    DIRECT_SESSION_ORIGIN_HEADER, DaemonDiffAnswer, DirectSessionRegistration, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::daemon_channel::DaemonChannelRequest;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::handlers::direct_sessions;
use ah_rest_server::plugin_frames::DEFAULT_TENANT;
use ah_rest_server::plugin_intents::{answer_session, register_intent_state};
use ah_rest_server::state::AppState;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue};
use axum::{Extension, Json};

const SESSION: &str = "sess-org-m9h";
const DEVICE: &str = "dev-org-m9h";
/// Another organization. Its sessions are not on this server's daemon.
const OTHER_ORG: &str = "org-b-m9h";

async fn single_user_state(dir: &std::path::Path) -> AppState {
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

/// The daemon `DEVICE` registers `SESSION` as its own, as it does over HTTP.
async fn register_session_of_daemon(state: &AppState) {
    let mut headers = HeaderMap::new();
    headers.insert(
        DIRECT_SESSION_ORIGIN_HEADER,
        HeaderValue::from_str(DEVICE).unwrap(),
    );
    let registration = DirectSessionRegistration {
        agent: Some("claude".to_string()),
        ..DirectSessionRegistration::bare(SessionStatus::Running)
    };
    let answer = direct_sessions::register_direct_session(
        Extension(TenantContext::default()),
        None,
        State(state.clone()),
        Path(SESSION.to_string()),
        headers,
        Json(registration),
    )
    .await;
    let status = match answer {
        Ok(response) | Err(response) => response.status(),
    };
    assert!(
        status.is_success(),
        "the daemon registers its session: {status}"
    );
}

fn intent() -> ViewerIntent {
    ViewerIntent::Popup {
        popup: ViewerPopup::Cost,
    }
}

fn requested(plugin: &str) -> IntentResultParams {
    IntentResultParams {
        request_id: "r-m9h-org".to_string(),
        plugin: plugin.to_string(),
        ok: true,
        error: None,
        extra: serde_json::Map::new(),
    }
}

/// Plays the daemon: answers every `viewerIntent` it receives as delivered, and
/// records the session and intent of each, so a test can see what reached it.
fn play_daemon(state: &AppState) -> Arc<Mutex<Vec<(String, ViewerIntent)>>> {
    let received = Arc::new(Mutex::new(Vec::new()));
    let mut opened = state.daemon_channels.open(DEFAULT_TENANT_ID, DEVICE);
    let channels = state.daemon_channels.clone();
    let log = received.clone();
    tokio::spawn(async move {
        // Keep the guard alive for the whole test: dropping it removes the stream.
        let _keep = opened.guard;
        while let Some(request) = opened.requests.recv().await {
            if let DaemonChannelRequest::ViewerIntent {
                id,
                session_id,
                intent,
            } = request
            {
                log.lock().unwrap().push((session_id, intent));
                channels.answer_json(
                    DEFAULT_TENANT_ID,
                    DEVICE,
                    &id,
                    DaemonDiffAnswer {
                        status: 200,
                        body: serde_json::json!({ "outcome": "delivered" }),
                    },
                );
            }
        }
    });
    received
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plugin_tenant_reaches_only_the_daemon_of_its_own_organization() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = single_user_state(dir.path()).await;
    register_session_of_daemon(&state).await;
    let received = play_daemon(&state);
    register_intent_state(state.clone());

    // 1. The single-tenant default `t1` is tenant zero, the organization the
    //    session belongs to: its intent reaches the daemon and is delivered.
    let delivered = answer_session(DEFAULT_TENANT, SESSION, &intent(), requested("p")).await;
    assert!(
        delivered.ok,
        "the default tenant's intent reaches the session's daemon: {:?}",
        delivered.error
    );
    assert_eq!(
        received.lock().unwrap().as_slice(),
        &[(SESSION.to_string(), intent())],
        "the daemon receives the intent once, for its session"
    );

    // 2. An intent of another organization names a session it does not own.
    //    It is refused as unavailable, and the daemon receives nothing.
    let refused = answer_session(OTHER_ORG, SESSION, &intent(), requested("p")).await;
    assert!(!refused.ok, "another organization's intent is refused");
    assert_eq!(
        refused.error.as_ref().map(|e| e.code.as_str()),
        Some("unavailable"),
        "the refusal is unavailable"
    );
    assert_eq!(
        received.lock().unwrap().len(),
        1,
        "the refused intent never reaches the daemon"
    );
}
