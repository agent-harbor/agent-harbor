// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream); nothing here
// runs on Windows in practice, so gate the whole test target on unix
// to keep the Windows workspace build green.
#![cfg(unix)]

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

use ah_process_output::ReliableOutput;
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
    let output = command.reliable_output().expect("spawn ah");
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

/// M17 — Headless device-flow + TPM-sealed, non-interactive unlock end to end.
///
/// This is the full-stack verification deferred from M3 (its blockers — swtpm in
/// the dev shell + the M5 `tpm` unlock backend — are now resolved). It proves the
/// design's *headless / SSH executor* path (design §"Headless and SSH unlock"):
///
/// 1. A **no-browser host** completes the RFC 8628 device-authorization grant via
///    `ah login` against the in-process mock platform (the same mock the M2 tests
///    drive) — no browser, no loopback, no TTY assumption. The bearer token is
///    persisted to the session store under `{AH_HOME}/credentials`.
/// 2. The local vault is created as the **first device**: the UMK is generated and
///    **wrapped to this device's** X25519 public key (and the device keypair is
///    sealed at rest), exactly as device enrollment does (M3).
/// 3. The **TPM** unlock backend is enrolled (M5, feature `tpm`): a Root Unlock
///    Key is sealed to the host TPM — here a **software TPM (`swtpm`)** — and the
///    UMK is wrapped under it. The sealed blob is useless off-host.
/// 4. The vault is locked, then **unlocked non-interactively** via the TPM backend
///    (`unlock_with_method(Tpm, None)`) — no passphrase, no prompt — and recovers
///    the exact same UMK. A fresh `Vault` instance over the same directory unlocks
///    the same way, proving the sealed material persisted (no in-memory carryover).
///
/// ## swtpm / TCTI wiring (reused from the M5 `test_tpm_seal_unseal_roundtrip`)
///
/// `tss-esapi` resolves its transport (TCTI) from `TPM2TOOLS_TCTI` (then `TCTI` /
/// `TEST_TCTI`). The dev shell provides `swtpm`, `tpm2-tss`, and the
/// `libtss2-tcti-swtpm.so` loader; the harness exports
/// `TPM2TOOLS_TCTI=swtpm:host=localhost,port=<p>` and adds the tpm2-tss `lib`
/// dir to `LD_LIBRARY_PATH` so `tctildr` can `dlopen` the swtpm TCTI. When no
/// such TCTI is configured (developer machines / CI without a TPM) the test
/// **self-skips** with a printed message rather than failing — identical to the
/// M5 unit test — but it RUNS for real wherever swtpm is wired up (the Nix dev
/// shell here, and CI).
///
/// Run it (from the repo root, inside the Nix dev shell):
///
/// ```text
/// STATE=$(mktemp -d)
/// swtpm socket --tpm2 --server type=tcp,port=2321 --ctrl type=tcp,port=2322 \
///     --flags not-need-init,startup-clear --tpmstate dir="$STATE" &
/// export LD_LIBRARY_PATH="$(nix eval --raw nixpkgs#tpm2-tss)/lib:$LD_LIBRARY_PATH"
/// export TPM2TOOLS_TCTI="swtpm:host=localhost,port=2321"
/// AH_TEST_RESOURCE_GUARD=1 cargo nextest run -p ah-cli --features vault-tpm \
///     --test login_device_flow \
///     -E 'test(e2e_headless_device_flow_enrolls_and_unlocks_via_tpm)' --no-capture
/// ```
///
/// The test is compiled only with the `vault-tpm` feature (the ah-cli passthrough
/// to `ah-vault/tpm`); without it there is no TPM backend to exercise. It is
/// further gated to Linux because the TPM backend itself is Linux-only (tpm2-tss
/// is a Linux facility; see ah-vault's `tpm_backend` cfg), so `enroll_tpm` does
/// not exist on macOS even when `--all-features` turns `vault-tpm` on.
#[cfg(all(feature = "vault-tpm", target_os = "linux"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_headless_device_flow_enrolls_and_unlocks_via_tpm() {
    use ah_vault::Vault;
    use ah_vault::unlock::UnlockMethod;

    // Self-skip when no TPM TCTI is configured: without swtpm/a TPM there is
    // nothing to seal to, and we must not turn that into a hard failure on
    // developer machines or CI that lack a TPM. `tss-esapi` reads TPM2TOOLS_TCTI
    // (then TCTI / TEST_TCTI); the swtpm-based harness sets TPM2TOOLS_TCTI.
    let tcti_configured = std::env::var_os("TPM2TOOLS_TCTI").is_some()
        || std::env::var_os("TCTI").is_some()
        || std::env::var_os("TEST_TCTI").is_some();
    if !tcti_configured {
        eprintln!(
            "skipping e2e_headless_device_flow_enrolls_and_unlocks_via_tpm: no TPM TCTI \
             configured (set TPM2TOOLS_TCTI, e.g. swtpm:host=localhost,port=2321, and put \
             the tpm2-tss lib dir on LD_LIBRARY_PATH)"
        );
        return;
    }

    let mock = start_mock().await;
    let home = tempdir().expect("tempdir");

    // --- Step 1: headless device-flow login (no browser). -------------------
    // `--device-code` pins the RFC 8628 grant so the test never depends on a
    // browser/TTY being present (it isn't, under nextest). This drives the same
    // mock device endpoints as the M2 device-flow test.
    let (ok, stdout, stderr) = run_ah(
        home.path(),
        &[
            "login",
            "--device-code",
            "--server",
            &mock.base_url,
            "--device-name",
            "headless-executor",
        ],
    );
    assert!(
        ok,
        "headless `ah login --device-code` failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        mock.state.polls.load(Ordering::SeqCst) >= 2,
        "device-token endpoint must have been polled through the pending state"
    );

    // The session token is stored under {AH_HOME}/credentials/vault/session.json
    // (the same credentials tree the vault uses below).
    let session = session_path(home.path());
    assert!(
        session.is_file(),
        "device-flow login must store a session at {}",
        session.display()
    );
    let parsed: Value =
        serde_json::from_str(&std::fs::read_to_string(&session).unwrap()).expect("parse session");
    assert_eq!(
        parsed
            .get("sessions")
            .and_then(|s| s.get(&mock.base_url))
            .and_then(|e| e.get("access_token"))
            .and_then(Value::as_str),
        Some("access-token-1"),
        "stored bearer token must be the device-flow access token"
    );

    // --- Step 2: enroll this host as the FIRST device. ----------------------
    // The vault lives under the SAME credentials dir the login session used
    // ({AH_HOME}/credentials). Creating the first device wraps the UMK to this
    // device's X25519 public key and seals the device keypair at rest.
    let credentials_dir = home.path().join("credentials");
    let mut vault = Vault::open(&credentials_dir);
    assert!(!vault.is_initialized(), "no vault before enrollment");

    // A headless executor's enrollment passphrase is provisioned out of band
    // (e.g. an emergency-kit-derived secret); the TPM path replaces interactive
    // re-entry of it on every unlock.
    let bootstrap_passphrase = "headless-executor-bootstrap-passphrase";
    let upload = vault
        .create_first_device(bootstrap_passphrase, "headless-executor")
        .expect("create first device (UMK wrapped to this device)");
    assert!(vault.is_initialized(), "vault initialized after enrollment");
    assert!(
        !upload.wrapped_umk.is_empty(),
        "the UMK must be wrapped to this device (opaque ciphertext)"
    );

    // Seal a credential object so the post-unlock recovery is meaningful (we
    // re-open it after the non-interactive TPM unlock).
    let secret = br#"{"agent":"codex","account":"work","auth":{"access_token":"sk-headless"}}"#;
    vault
        .seal_registry_credential("work", "codex", secret)
        .expect("seal a credential object");

    // --- Step 3: enroll the TPM backend (RUK sealed to swtpm). --------------
    // Enrollment seals a fresh Root Unlock Key to the host TPM (swtpm here) and
    // wraps the UMK under it. If the (configured) TCTI is not actually reachable
    // the seal fails with a clear TPM error; surface it rather than masking it.
    vault.enroll_tpm().expect(
        "enroll TPM backend (seal RUK to swtpm) — is swtpm running and TPM2TOOLS_TCTI reachable?",
    );
    assert!(
        vault.unlock_methods().expect("methods").contains(&UnlockMethod::Tpm),
        "TPM must be listed as an enrolled unlock method"
    );

    // --- Step 4: lock, then unlock NON-INTERACTIVELY via the TPM. -----------
    vault.lock();
    assert!(!vault.is_unlocked(), "vault locked");

    // The headless unlock: no passphrase, no prompt — the RUK is unsealed from
    // the TPM and unwraps the UMK.
    vault
        .unlock_with_method(UnlockMethod::Tpm, None)
        .expect("non-interactive TPM unlock (unseal RUK from swtpm)");
    assert!(
        vault.is_unlocked(),
        "vault unlocked via TPM without a passphrase"
    );

    // The credential object opens byte-for-byte after the passwordless unlock.
    assert_eq!(
        vault
            .open_object(&ah_vault::object_id("work", "codex"))
            .expect("open object after TPM unlock"),
        secret,
        "the sealed credential opens unchanged after the non-interactive TPM unlock"
    );

    // A FRESH Vault over the same directory unlocks the same way — proving the
    // sealed TPM material persisted on disk (no in-memory carryover) and that a
    // subsequent process (a rebooted executor) unlocks with no human present.
    let mut reopened = Vault::open(&credentials_dir);
    reopened
        .unlock_with_method(UnlockMethod::Tpm, None)
        .expect("reopened vault unlocks non-interactively via the TPM");
    assert_eq!(
        reopened
            .open_object(&ah_vault::object_id("work", "codex"))
            .expect("reopened vault opens the object"),
        secret,
        "a fresh process unseals from the TPM and recovers the same vault"
    );

    mock.stop().await;
}
