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

use std::collections::HashMap;
use std::process::Command;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::{
    Json, Router,
    extract::{Query, State},
    http::{StatusCode, header::LOCATION},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::tempdir;
use tokio::{net::TcpListener, task::JoinHandle};

/// Shared mock state: a poll counter so the token endpoint can return
/// `authorization_pending` on the first poll and tokens thereafter, and a
/// monotonically increasing access-token suffix so refreshes are observable.
/// `pkce_codes` maps an issued authorization code to the PKCE `code_challenge`
/// it was bound to, so the mock token endpoint can validate the S256 binding.
#[derive(Clone, Default)]
struct MockState {
    polls: Arc<AtomicUsize>,
    refreshes: Arc<AtomicUsize>,
    pkce_codes: Arc<Mutex<HashMap<String, String>>>,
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
        // PKCE browser flow (M13): authorize redirects to the loopback with a
        // code; token validates the S256 binding and issues a bearer token.
        .route("/api/v1/auth/authorize", get(pkce_authorize))
        .route("/api/v1/auth/token", post(pkce_token))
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

/// `GET /api/v1/auth/authorize` — the PKCE authorize endpoint. Mints an
/// authorization code bound to the supplied `code_challenge`, remembers the
/// binding, and 302-redirects to the loopback `redirect_uri` carrying the code
/// and the echoed `state` (the shape the CLI's loopback listener expects). In a
/// real platform this is preceded by an interactive sign-in; the mock skips
/// straight to issuing the code (the auth step is exercised by the device-flow
/// tests and the platform's own integration tests).
async fn pkce_authorize(
    State(state): State<MockState>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let challenge = params.get("code_challenge").cloned().unwrap_or_default();
    let redirect_uri = params.get("redirect_uri").cloned().unwrap_or_default();
    let state_param = params.get("state").cloned();
    assert_eq!(
        params.get("code_challenge_method").map(String::as_str),
        Some("S256"),
        "CLI must request S256"
    );
    assert_eq!(
        params.get("response_type").map(String::as_str),
        Some("code"),
        "CLI must request the authorization-code grant"
    );

    // Bind a fresh opaque code to the challenge for the later exchange.
    let code = format!("auth-code-{}", state.pkce_codes.lock().unwrap().len() + 1);
    state.pkce_codes.lock().unwrap().insert(code.clone(), challenge);

    let mut location = format!("{redirect_uri}?code={code}");
    if let Some(s) = state_param {
        location.push_str(&format!("&state={s}"));
    }
    (StatusCode::FOUND, [(LOCATION, location)]).into_response()
}

/// `POST /api/v1/auth/token` — the PKCE token-exchange endpoint. Validates the
/// S256 binding (`BASE64URL(SHA256(verifier)) == code_challenge`) and the
/// single-use code, then issues a bearer token pair. A wrong verifier or a
/// reused code is rejected with `invalid_grant`.
async fn pkce_token(State(state): State<MockState>, Json(body): Json<Value>) -> Response {
    if body.get("grant_type").and_then(Value::as_str) != Some("authorization_code") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "unsupported_grant_type" })),
        )
            .into_response();
    }
    let code = body.get("code").and_then(Value::as_str).unwrap_or_default();
    let verifier = body.get("code_verifier").and_then(Value::as_str).unwrap_or_default();

    // Single-use: remove the binding as we consume it.
    let bound_challenge = state.pkce_codes.lock().unwrap().remove(code);
    let Some(bound_challenge) = bound_challenge else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_grant" })),
        )
            .into_response();
    };

    // PKCE S256: the presented verifier's challenge must match the bound one.
    let presented = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    if presented != bound_challenge {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_grant" })),
        )
            .into_response();
    }

    (
        StatusCode::OK,
        Json(json!({
            "access_token": "browser-access-token-1",
            "refresh_token": "browser-refresh-token-1",
            "token_type": "Bearer",
            "expires_in": 3600
        })),
    )
        .into_response()
}

/// Run `ah <args>` with `AH_HOME` pointed at a temp dir so all config /
/// credentials / session state is isolated. Returns (success, stdout, stderr).
fn run_ah(ah_home: &std::path::Path, args: &[&str]) -> (bool, String, String) {
    run_ah_env(ah_home, args, &[])
}

/// Like [`run_ah`] but with additional `(key, value)` environment variables set
/// on the child process (e.g. `AH_LOGIN_BROWSER_CMD` for the browser flow).
fn run_ah_env(
    ah_home: &std::path::Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> (bool, String, String) {
    let mut command = Command::new(assert_cmd::cargo::cargo_bin("ah"));
    command
        .args(args)
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env_remove("AH_VAULT_PASSPHRASE");
    for (k, v) in extra_env {
        command.env(k, v);
    }
    let output = command.output().expect("spawn ah");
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

/// `ah login --browser` completes the Authorization-Code + PKCE loopback flow
/// against the in-process mock platform and stores a bearer token (M13).
///
/// ## How the loopback is driven without a real browser
///
/// `ah login --browser` binds an ephemeral `127.0.0.1` listener and "opens" the
/// authorize URL. Opening the browser is abstracted behind a command named by
/// `AH_LOGIN_BROWSER_CMD`; here we set it to `curl -sL`, so the CLI spawns
/// `curl -sL <authorize_url>`. `curl` GETs the mock's `/api/v1/auth/authorize`,
/// which 302-redirects to the CLI's loopback `redirect_uri` carrying the issued
/// `code` + echoed `state`; `curl -L` follows that redirect, hitting the CLI's
/// loopback listener and delivering the code exactly as a browser would. The
/// CLI then POSTs `/api/v1/auth/token` with the PKCE `code_verifier`; the mock
/// validates the S256 binding and returns the bearer token pair. No GUI browser
/// is involved — the redirect callback is genuinely exercised over TCP.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_ah_login_browser_pkce_obtains_token() {
    // curl must be available to act as the headless "browser" that follows the
    // authorize redirect into the loopback listener.
    if which_curl().is_none() {
        eprintln!("skipping: curl not found on PATH");
        return;
    }

    let mock = start_mock().await;
    let home = tempdir().expect("tempdir");

    let (ok, stdout, stderr) = run_ah_env(
        home.path(),
        &[
            "login",
            "--browser",
            "--server",
            &mock.base_url,
            "--device-name",
            "browser-box",
        ],
        &[("AH_LOGIN_BROWSER_CMD", "curl -sL")],
    );
    assert!(
        ok,
        "ah login --browser failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    // Exactly one authorization code must have been issued + consumed (the map
    // is emptied on a successful single-use exchange).
    assert!(
        mock.state.pkce_codes.lock().unwrap().is_empty(),
        "the authorization code must have been consumed by the token exchange"
    );
    // The device-flow path must NOT have been used (browser flow succeeded).
    assert_eq!(
        mock.state.polls.load(Ordering::SeqCst),
        0,
        "browser flow must not fall back to the device grant"
    );

    // The session token file exists and holds the PKCE-issued bearer token.
    let path = session_path(home.path());
    assert!(
        path.is_file(),
        "session file not created at {}",
        path.display()
    );
    let parsed: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).expect("parse session json");
    let entry = parsed
        .get("sessions")
        .and_then(|s| s.get(&mock.base_url))
        .expect("session entry for server");
    assert_eq!(
        entry.get("access_token").and_then(Value::as_str),
        Some("browser-access-token-1"),
        "stored bearer token must be the PKCE-exchanged access token"
    );
    assert_eq!(
        entry.get("refresh_token").and_then(Value::as_str),
        Some("browser-refresh-token-1")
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

/// Locate `curl` on `PATH` (the headless browser stand-in for the e2e).
fn which_curl() -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join("curl");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}
