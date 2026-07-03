// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M9 verification test for remote credential refresh via an executor.
//!
//! [`e2e_remote_refresh_via_executor_pushes_credential`] drives the real
//! production [`run_remote_refresh`] orchestration against an **in-process axum
//! mock executor endpoint** (the same harness pattern as `vault_sync_e2e.rs` /
//! `local_refresh_m8.rs`). The mock stands in for the executor that runs the
//! refresh adapter and exposes a viewport via the WebUI remote desktop, so the
//! genuine select-executor → launch-adapter → surface-viewport → capture → sign
//! → push path is exercised end to end without a live executor + remote desktop
//! (which is not available headless).
//!
//! The mock implements the executor's refresh surface used by
//! [`HttpExecutorEndpoint`]:
//!
//! - `POST /api/v1/executors/<id>/refresh/launch` → `{session_id, remote_view}`
//!   (the adapter is "launched" on the executor and a RustDesk viewport URL is
//!   published);
//! - `POST /api/v1/executors/<id>/refresh/capture` → `{credential}` (the operator
//!   "completed" the login; the freshly minted credential is returned).
//!
//! The test then asserts the captured credential was written through the
//! registry, re-sealed + **signed by the authorized refresher** (M7 provenance
//! verifies), version-bumped, and recorded in the sync-state ledger (queued for
//! sync) — i.e. a remote-driven refresh produced a signed credential synced to
//! the team.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use std::sync::Arc;

use ah_cli::credentials::remote_refresh::{
    ExecutorRefreshEndpoint, HttpExecutorEndpoint, run_remote_refresh,
};
use ah_credentials::{Account, AccountRegistry, AgentSoftware, CredentialsConfig};
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::{net::TcpListener, task::JoinHandle};

const PASSPHRASE: &str = "remote-refresher-passphrase-m9";
const TEAM: &str = "eng";
const EXECUTOR_ID: &str = "executor-7";

// =============================================================================
// In-process mock executor endpoint
// =============================================================================

#[derive(Clone)]
struct MockExecutorState {
    /// The credential the executor "mints" once the operator completes the login.
    minted: Arc<Value>,
}

struct MockExecutor {
    base_url: String,
    handle: JoinHandle<()>,
}

impl MockExecutor {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_mock_executor(minted: Value) -> MockExecutor {
    let state = MockExecutorState {
        minted: Arc::new(minted),
    };
    let app = Router::new()
        .route(
            &format!("/api/v1/executors/{EXECUTOR_ID}/refresh/launch"),
            post(launch),
        )
        .route(
            &format!("/api/v1/executors/{EXECUTOR_ID}/refresh/capture"),
            post(capture),
        )
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock executor");
    let base_url = format!(
        "http://{}/api/v1/executors/{EXECUTOR_ID}",
        listener.local_addr().expect("addr")
    );
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve mock executor");
    });
    MockExecutor { base_url, handle }
}

/// `POST /refresh/launch` — "launch" the adapter on the executor and publish a
/// remote-desktop viewport for the operator to drive.
async fn launch(State(_state): State<MockExecutorState>, Json(body): Json<Value>) -> Response {
    let account = body.get("account").and_then(Value::as_str).unwrap_or_default();
    let agent = body.get("agent").and_then(Value::as_str).unwrap_or_default();
    if account.is_empty() || agent.is_empty() {
        return (StatusCode::BAD_REQUEST, "missing account/agent").into_response();
    }
    let session_id = format!("rrs-{account}-{agent}");
    Json(json!({
        "session_id": session_id,
        "remote_view": {
            "provider": "rustdesk",
            "serverEndpoint": "relay.executor-7.internal:21116",
            "hostId": EXECUTOR_ID,
            "webClientUrl": format!("https://webui.internal/remote/{session_id}"),
        }
    }))
    .into_response()
}

/// `POST /refresh/capture` — the operator "finished" the login; return the
/// freshly minted credential.
async fn capture(State(state): State<MockExecutorState>, Json(body): Json<Value>) -> Response {
    if body.get("session_id").and_then(Value::as_str).unwrap_or_default().is_empty() {
        return (StatusCode::BAD_REQUEST, "missing session_id").into_response();
    }
    Json(json!({ "credential": (*state.minted).clone() })).into_response()
}

// =============================================================================
// Helpers
// =============================================================================

fn creds_config(ah_home: &std::path::Path) -> CredentialsConfig {
    let mut config = CredentialsConfig::default().with_base_config_dir(ah_home.to_path_buf());
    config.ah_home_override = Some(ah_home.to_path_buf());
    assert_eq!(
        config.storage_dir().expect("test credentials storage dir"),
        ah_home.join("credentials"),
        "test setup must ignore inherited AH_HOME and use this test's isolated home"
    );
    config
}

// =============================================================================
// e2e_remote_refresh_via_executor_pushes_credential
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_remote_refresh_via_executor_pushes_credential() {
    let home = tempdir().expect("tempdir");
    let creds_dir = home.path().join("credentials");
    std::fs::create_dir_all(&creds_dir).expect("mkdir creds");
    let config = creds_config(home.path());

    // --- Enroll this device's vault; it is the authorized refresher -----------
    let (x25519, ed25519) = {
        let mut v = ah_vault::Vault::open(&creds_dir);
        v.create_first_device(PASSPHRASE, "device-a").expect("create vault");
        let x = v.identity_x25519_public().expect("x25519");
        let e = v.identity_ed25519_public().expect("ed25519");
        (x, e)
    };

    // --- Seed a (stale) account in the registry -------------------------------
    let registry = AccountRegistry::new(config.clone());
    registry.load().await.expect("load registry");
    let mut account = Account::new("work".to_string(), AgentSoftware::Codex);
    account.encrypted = false;
    registry.add_account(account.clone()).await.expect("add account");
    registry.save().await.expect("save registry");
    let stale = json!({ "auth": { "access_token": "sk-STALE" } });
    ah_credentials::storage::write_account_credentials(&config, &account, &stale, None, None)
        .await
        .expect("seed stale credential");

    // --- Create a team where this device is the authorized refresher and share
    //     v1 of the credential (mimics `ah credentials share --refresher`) ------
    let object_id = ah_vault::object_id("work", "codex");
    {
        let mut v = ah_vault::Vault::open(&creds_dir);
        v.unlock(PASSPHRASE).expect("unlock");
        v.create_team(TEAM, &[("alice".to_string(), x25519)]).expect("create team");
        v.set_team_default_refresher(TEAM, "alice", ed25519)
            .expect("designate refresher");
        let team_key = v.unwrap_team_key_as_identity(TEAM).expect("team key");
        let v1 = serde_json::to_vec(&json!({
            "auth": { "access_token": "sk-v1-old", "refresh_token": "rt-v1" }
        }))
        .unwrap();
        v.seal_shared_credential_signed(TEAM, &team_key, "work", "codex", &v1, "alice")
            .expect("seal v1");
        v.set_team_secret_refresher(TEAM, &object_id, "alice", ed25519)
            .expect("per-secret refresher override");
    }
    let v1_version = {
        let v = ah_vault::Vault::open(&creds_dir);
        v.read_sync_state()
            .expect("sync state")
            .objects
            .get(&object_id)
            .expect("v1")
            .version
    };
    assert_eq!(v1_version, 1, "shared object starts at version 1");

    // --- Stand up the in-process mock executor that mints a fresh credential ---
    let minted = json!({
        "auth": { "access_token": "sk-v2-REMOTE-FRESH", "refresh_token": "rt-v2" }
    });
    let mock = start_mock_executor(minted.clone()).await;
    let endpoint = HttpExecutorEndpoint::new(EXECUTOR_ID, mock.base_url.clone(), None);

    // Sanity: the abstraction's launch publishes a viewport URL (the WebUI remote
    // desktop surface the operator would open).
    let session = endpoint
        .launch(
            "work",
            "codex",
            ah_cli::credentials::refresh_adapter::RefreshMode::Web,
        )
        .await
        .expect("launch on executor");
    assert!(
        session
            .viewport_url()
            .is_some_and(|u| u.starts_with("https://webui.internal/remote/")),
        "executor published a remote-desktop viewport URL: {:?}",
        session.viewport_url()
    );

    // --- Drive the REAL production remote-refresh orchestration ----------------
    run_remote_refresh(
        &config,
        &endpoint,
        "work",
        EXECUTOR_ID,
        ah_cli::credentials::refresh_adapter::RefreshMode::Web,
        None,             // account at-rest passphrase (plaintext account)
        Some(PASSPHRASE), // vault passphrase for signing as the authorized refresher
        false,
    )
    .await
    .expect("remote refresh succeeds");

    mock.stop().await;

    // --- The registry now serves the freshly captured remote credential -------
    let stored = ah_credentials::storage::read_account_credentials(&config, &account, None)
        .await
        .expect("read refreshed credential");
    assert_eq!(
        stored["auth"]["access_token"], "sk-v2-REMOTE-FRESH",
        "registry serves the remotely minted token"
    );
    assert_ne!(stored, stale, "stale token replaced");

    // --- The shared version is SIGNED by the authorized refresher, version
    //     bumped, provenance verifies (M7), and queued for sync ----------------
    let v = ah_vault::Vault::open(&creds_dir);
    let obj = v.read_shared_object(&object_id).expect("read").expect("object present");
    let prov = obj.provenance.as_ref().expect("remote-refreshed version is SIGNED");
    assert_eq!(prov.version, 2, "the signed version is bumped to 2");

    let team = v.read_team(TEAM).expect("team state");
    obj.verify_provenance(&team).expect("authorized-refresher provenance verifies");

    let synced = v.read_sync_state().expect("sync state");
    assert_eq!(
        synced.objects.get(&object_id).expect("object in ledger").version,
        2,
        "the new version is recorded in the sync-state ledger (queued for sync)"
    );

    // The signed ciphertext decrypts back to exactly the remotely minted payload.
    let team_key = {
        let mut vv = ah_vault::Vault::open(&creds_dir);
        vv.unlock(PASSPHRASE).expect("unlock");
        vv.unwrap_team_key_as_identity(TEAM).expect("team key")
    };
    let recovered = obj.open_verified(&team, &team_key).expect("open verified");
    let expected = serde_json::to_vec(&minted).unwrap();
    assert_eq!(
        recovered, expected,
        "recovered the remotely refreshed credential"
    );
}
