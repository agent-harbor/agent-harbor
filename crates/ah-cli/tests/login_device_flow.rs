// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M2 verification tests for the `ah login` / `ah logout` CLI surface.
//!
//! These drive the real `ah` binary against an in-test **mock platform** that
//! implements the RFC 8628 device-grant endpoints (`/api/v1/auth/device/code`,
//! `/api/v1/auth/device/token`) plus `/api/v1/auth/refresh`, matching the wire
//! shapes the platform's `device_auth_handlers.rs` (M2 Pass A) emits. The mock
//! is a small `axum` server bound to an ephemeral port — the same pattern used
//! by `rest_branch_share_cli.rs` and other CLI tests in this crate.
//!
//! Tests (exact names required by the milestone):
//! - `e2e_ah_login_device_flow_obtains_token`
//! - `e2e_ah_login_idempotent_relogin_refreshes_token`
//! - `e2e_ah_logout_revokes_and_locks`

#![allow(clippy::disallowed_methods)] // Tests print diagnostics / use println.

use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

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

/// Shared mock state: a poll counter so the token endpoint can return
/// `authorization_pending` on the first poll and tokens thereafter, and a
/// monotonically increasing access-token suffix so refreshes are observable.
#[derive(Clone, Default)]
struct MockState {
    polls: Arc<AtomicUsize>,
    refreshes: Arc<AtomicUsize>,
}

struct MockServer {
    base_url: String,
    handle: JoinHandle<()>,
    state: MockState,
}

impl MockServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_mock() -> MockServer {
    let state = MockState::default();
    let app = Router::new()
        .route("/api/v1/auth/device/code", post(device_code))
        .route("/api/v1/auth/device/token", post(device_token))
        .route("/api/v1/auth/refresh", post(refresh))
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve mock");
    });
    MockServer {
        base_url,
        handle,
        state,
    }
}

/// `POST /api/v1/auth/device/code` — issue codes + polling params. We set a
/// 0-second interval so the CLI polls without a real wall-clock delay.
async fn device_code(State(_state): State<MockState>, _body: Option<Json<Value>>) -> Response {
    (
        StatusCode::OK,
        Json(json!({
            "device_code": "dev-code-abc",
            "user_code": "BCDF-GHJK",
            "verification_uri": "https://example.test/device",
            "verification_uri_complete": "https://example.test/device?user_code=BCDF-GHJK",
            "expires_in": 600,
            "interval": 0
        })),
    )
        .into_response()
}

/// `POST /api/v1/auth/device/token` — first poll returns the RFC 8628
/// `authorization_pending` (HTTP 400 + `{"error":...}`), subsequent polls issue
/// the token pair. This exercises the CLI's polling loop end-to-end.
async fn device_token(State(state): State<MockState>, _body: Json<Value>) -> Response {
    let n = state.polls.fetch_add(1, Ordering::SeqCst);
    if n == 0 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "authorization_pending" })),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        Json(json!({
            "access_token": "access-token-1",
            "refresh_token": "refresh-token-1",
            "token_type": "Bearer",
            "expires_in": 3600
        })),
    )
        .into_response()
}

/// `POST /api/v1/auth/refresh` — mint a fresh, observably-different pair.
async fn refresh(State(state): State<MockState>, _body: Json<Value>) -> Response {
    let n = state.refreshes.fetch_add(1, Ordering::SeqCst) + 1;
    (
        StatusCode::OK,
        Json(json!({
            "accessToken": format!("access-token-refreshed-{n}"),
            "refreshToken": format!("refresh-token-refreshed-{n}")
        })),
    )
        .into_response()
}

/// Run `ah <args>` with `AH_HOME` pointed at a temp dir so all config /
/// credentials / session state is isolated. Returns (success, stdout, stderr).
fn run_ah(ah_home: &std::path::Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(args)
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env_remove("AH_VAULT_PASSPHRASE")
        .output()
        .expect("spawn ah");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

/// Path of the session store under the AH_HOME credentials tree.
fn session_path(ah_home: &std::path::Path) -> std::path::PathBuf {
    ah_home.join("credentials").join("vault").join("session.json")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_ah_login_device_flow_obtains_token() {
    let mock = start_mock().await;
    let home = tempdir().expect("tempdir");

    let (ok, stdout, stderr) = run_ah(
        home.path(),
        &[
            "login",
            "--server",
            &mock.base_url,
            "--device-name",
            "test-box",
        ],
    );
    assert!(ok, "ah login failed\nstdout:\n{stdout}\nstderr:\n{stderr}");

    // The CLO must have polled at least twice (pending → tokens).
    assert!(
        mock.state.polls.load(Ordering::SeqCst) >= 2,
        "expected the device-token endpoint to be polled through the pending state"
    );

    // The session token file exists and contains the issued bearer token.
    let path = session_path(home.path());
    assert!(
        path.is_file(),
        "session file not created at {}",
        path.display()
    );

    let body = std::fs::read_to_string(&path).expect("read session");
    let parsed: Value = serde_json::from_str(&body).expect("parse session json");
    let entry = parsed
        .get("sessions")
        .and_then(|s| s.get(&mock.base_url))
        .expect("session entry for server");
    assert_eq!(
        entry.get("access_token").and_then(Value::as_str),
        Some("access-token-1")
    );
    assert_eq!(
        entry.get("refresh_token").and_then(Value::as_str),
        Some("refresh-token-1")
    );

    // Token file must be mode 0600 (owner-only).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "expected mode 0600, got 0o{mode:o}");
    }

    mock.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_ah_login_idempotent_relogin_refreshes_token() {
    let mock = start_mock().await;
    let home = tempdir().expect("tempdir");

    // First login.
    let (ok, stdout, stderr) = run_ah(home.path(), &["login", "--server", &mock.base_url]);
    assert!(
        ok,
        "first login failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let path = session_path(home.path());
    let first: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let first_sessions = first.get("sessions").and_then(Value::as_object).unwrap();
    assert_eq!(
        first_sessions.len(),
        1,
        "exactly one session after first login"
    );

    // Second login for the SAME server: must replace, not duplicate, and must
    // re-drive the grant (mock issues a fresh pair).
    let (ok, stdout, stderr) = run_ah(home.path(), &["login", "--server", &mock.base_url]);
    assert!(
        ok,
        "second login failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let second: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let second_sessions = second.get("sessions").and_then(Value::as_object).unwrap();
    assert_eq!(
        second_sessions.len(),
        1,
        "re-login must not duplicate the session entry"
    );
    // Still keyed by the same server URL.
    assert!(
        second_sessions.contains_key(&mock.base_url),
        "session must remain keyed by the server URL"
    );

    // The second login must have refreshed (not re-prompted): it hit the
    // refresh endpoint and replaced the token in place with the mock's
    // observably-different refreshed value.
    assert_eq!(
        mock.state.refreshes.load(Ordering::SeqCst),
        1,
        "re-login must exchange the stored refresh token via /api/v1/auth/refresh"
    );
    let refreshed_access = second_sessions[&mock.base_url]
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap();
    assert_eq!(
        refreshed_access, "access-token-refreshed-1",
        "re-login must replace the access token with the refreshed value"
    );
    // And it did NOT re-drive the device grant a second time (the device-code
    // path is only polled during the first login).
    assert!(
        mock.state.polls.load(Ordering::SeqCst) <= 2,
        "re-login must not re-run the full device grant"
    );

    mock.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_ah_logout_revokes_and_locks() {
    let mock = start_mock().await;
    let home = tempdir().expect("tempdir");

    // Log in first.
    let (ok, stdout, stderr) = run_ah(home.path(), &["login", "--server", &mock.base_url]);
    assert!(ok, "login failed\nstdout:\n{stdout}\nstderr:\n{stderr}");

    let path = session_path(home.path());
    assert!(path.is_file(), "session must exist after login");

    // Simulate a present local vault by writing the M1 vault sentinel +
    // an "unlocked since login" marker, so logout has a vault to lock and
    // synced ciphertext to leave behind.
    let vault_dir = home.path().join("credentials").join("vault");
    std::fs::create_dir_all(vault_dir.join("objects")).unwrap();
    std::fs::write(vault_dir.join("umk.json"), b"{\"sentinel\":true}").unwrap();
    std::fs::write(vault_dir.join("session-unlocked"), b"unlocked\n").unwrap();
    std::fs::write(
        vault_dir.join("objects").join("obj-1.json"),
        b"{\"ciphertext\":\"opaque\"}",
    )
    .unwrap();

    // Log out.
    let (ok, stdout, stderr) = run_ah(home.path(), &["logout", "--server", &mock.base_url]);
    assert!(ok, "logout failed\nstdout:\n{stdout}\nstderr:\n{stderr}");

    // 1) Local session token for this server is revoked.
    let after: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let sessions = after.get("sessions").and_then(Value::as_object).unwrap();
    assert!(
        !sessions.contains_key(&mock.base_url),
        "session token must be removed for the logged-out server"
    );

    // 2) Vault is left locked: the "unlocked since login" marker is gone.
    assert!(
        !vault_dir.join("session-unlocked").exists(),
        "vault unlock marker must be removed on logout (vault left locked)"
    );

    // 3) Synced ciphertext stays on disk for offline use (no --wipe).
    assert!(
        vault_dir.join("objects").join("obj-1.json").exists(),
        "synced ciphertext must remain on disk after a plain logout"
    );

    mock.stop().await;
}
