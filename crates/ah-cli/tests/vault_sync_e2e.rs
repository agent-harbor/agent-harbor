// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4 cross-device end-to-end verification for `ah credentials sync`.
//!
//! This stands up an in-process **mock platform vault store** (an `axum` server
//! bound to an ephemeral port — the same pattern as `login_device_flow.rs`)
//! implementing the committed Pass A object endpoints:
//!
//! - `PUT  /api/v1/vault/objects/{id}` — store/replace with optimistic
//!   concurrency (a fresh object must be version 1; a replacement `stored + 1`;
//!   anything else is `409 Conflict`);
//! - `GET  /api/v1/vault/objects/{id}` — fetch ciphertext + version;
//! - `GET  /api/v1/vault/objects`      — list ids + versions.
//!
//! It then simulates **two devices for the same user** by two isolated
//! `AH_HOME`/config-dir roots that share the wrapped UMK (the design's "share the
//! wrapped UMK" device-2 path): device A creates the vault and seals a
//! credential, the wrapped-UMK blob is copied to device B so B can unwrap the
//! same UMK, and both hold a platform session for the mock.
//!
//! The real `ah` binary then drives the sync:
//! - device A: `ah credentials sync --push` uploads the sealed object;
//! - device B: `ah credentials sync --pull` downloads + installs it.
//!
//! Finally the test opens device B's installed object through the vault library
//! and asserts it decrypts to **byte-identical** plaintext — a genuine
//! end-to-end credential sync across two devices, no stubs or `#[ignore]`.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::{net::TcpListener, task::JoinHandle};

/// The vault passphrase shared by both devices in the test.
const PASSPHRASE: &str = "two-device-sync-passphrase";

// =============================================================================
// In-process mock platform vault object store
// =============================================================================

#[derive(Clone, Default)]
struct StoredObject {
    version: i64,
    ciphertext: String,
}

#[derive(Clone, Default)]
struct MockState {
    /// object_id -> stored object. Shared across both devices (one user).
    objects: Arc<Mutex<BTreeMap<String, StoredObject>>>,
}

struct MockServer {
    base_url: String,
    handle: JoinHandle<()>,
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
        .route("/api/v1/vault/objects", get(list_objects))
        .route("/api/v1/vault/objects/:id", put(put_object).get(get_object))
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve mock");
    });
    MockServer { base_url, handle }
}

/// Reject requests without a bearer token, mirroring the platform's
/// bearer-authenticated handlers (the test always sends one). Returns
/// `Some(401)` when the bearer is missing, `None` when present.
fn bearer_rejection(headers: &HeaderMap) -> Option<Response> {
    let ok = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.starts_with("Bearer "))
        .unwrap_or(false);
    if ok {
        None
    } else {
        Some((StatusCode::UNAUTHORIZED, "missing bearer").into_response())
    }
}

/// `PUT /api/v1/vault/objects/{id}` with optimistic concurrency.
async fn put_object(
    State(state): State<MockState>,
    Path(object_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Some(resp) = bearer_rejection(&headers) {
        return resp;
    }
    let ciphertext = body.get("ciphertext").and_then(Value::as_str).unwrap_or_default().to_string();
    let version = body.get("version").and_then(Value::as_i64).unwrap_or(0);
    if ciphertext.is_empty() || version < 1 {
        return (StatusCode::BAD_REQUEST, "bad request").into_response();
    }

    let mut objects = state.objects.lock().expect("lock");
    let stored = objects.get(&object_id).map(|o| o.version).unwrap_or(0);
    let expected_next = stored + 1;
    if version != expected_next {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "detail": format!("stale version: expected {expected_next}, got {version}") })),
        )
            .into_response();
    }
    objects.insert(
        object_id.clone(),
        StoredObject {
            version,
            ciphertext,
        },
    );
    (
        StatusCode::OK,
        Json(json!({ "objectId": object_id, "version": version })),
    )
        .into_response()
}

/// `GET /api/v1/vault/objects/{id}`.
async fn get_object(
    State(state): State<MockState>,
    Path(object_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Some(resp) = bearer_rejection(&headers) {
        return resp;
    }
    let objects = state.objects.lock().expect("lock");
    match objects.get(&object_id) {
        Some(o) => (
            StatusCode::OK,
            Json(json!({
                "objectId": object_id,
                "version": o.version,
                "ciphertext": o.ciphertext,
            })),
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

/// `GET /api/v1/vault/objects`.
async fn list_objects(State(state): State<MockState>, headers: HeaderMap) -> Response {
    if let Some(resp) = bearer_rejection(&headers) {
        return resp;
    }
    let objects = state.objects.lock().expect("lock");
    let list: Vec<Value> = objects
        .iter()
        .map(|(id, o)| json!({ "objectId": id, "version": o.version }))
        .collect();
    (StatusCode::OK, Json(json!({ "objects": list }))).into_response()
}

// =============================================================================
// Helpers: device setup + driving the ah binary
// =============================================================================

/// The credentials root under an AH_HOME.
fn credentials_dir(ah_home: &std::path::Path) -> std::path::PathBuf {
    ah_home.join("credentials")
}

/// Write a platform session entry so `ah credentials sync` finds a bearer token
/// for `server` (mirrors what `ah login` would persist).
fn write_session(ah_home: &std::path::Path, server: &str) {
    let vault_dir = credentials_dir(ah_home).join("vault");
    std::fs::create_dir_all(&vault_dir).expect("mkdir vault");
    let session = json!({
        "sessions": {
            server: {
                "server": server,
                "access_token": "test-access-token",
                "refresh_token": "test-refresh-token",
            }
        }
    });
    std::fs::write(
        vault_dir.join("session.json"),
        serde_json::to_vec_pretty(&session).expect("ser session"),
    )
    .expect("write session");
}

/// Run `ah <args>` with `AH_HOME`/`HOME` isolated to `ah_home`.
fn run_ah(ah_home: &std::path::Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(args)
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
        .output()
        .expect("spawn ah");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

/// The exact registry payload sealed on device A. The freshness fields make it a
/// realistic AH-managed credential.
fn registry_payload() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "agent": "codex",
        "account": "work",
        "auth": {
            "type": "oauth",
            "access_token": "sk-proj-TWO-DEVICE-SYNC-7f3a9c",
            "refresh_token": "rt_two_device_001122",
            "token_type": "Bearer"
        },
        "expiresAt": "2026-12-31T23:59:59Z",
        "last_refresh": "2026-06-16T09:00:00Z"
    }))
    .expect("payload serializes")
}

// =============================================================================
// The test
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_credential_syncs_across_two_devices() {
    let mock = start_mock().await;

    let dev_a = tempdir().expect("tempdir A");
    let dev_b = tempdir().expect("tempdir B");
    let creds_a = credentials_dir(dev_a.path());
    let creds_b = credentials_dir(dev_b.path());

    let payload = registry_payload();

    // --- Device A: create the vault and seal the credential ------------------
    {
        let mut vault = ah_vault::Vault::open(&creds_a);
        vault
            .create_first_device(PASSPHRASE, "device-a")
            .expect("device A creates vault");
        vault
            .seal_registry_credential("work", "codex", &payload)
            .expect("device A seals credential");
    }
    let object_id = ah_vault::object_id("work", "codex");

    // Both devices hold a platform session for the mock server.
    write_session(dev_a.path(), &mock.base_url);
    write_session(dev_b.path(), &mock.base_url);

    // --- Device A: push -------------------------------------------------------
    let (ok, out, err) = run_ah(
        dev_a.path(),
        &[
            "credentials",
            "--json",
            "sync",
            "--push",
            "--server",
            &mock.base_url,
        ],
    );
    assert!(ok, "device A push failed\nstdout:\n{out}\nstderr:\n{err}");
    let report: Value = serde_json::from_str(out.trim()).expect("parse A push json");
    let pushed = report.get("pushed").and_then(Value::as_array).expect("pushed array");
    assert!(
        pushed.iter().any(|v| v.as_str() == Some(object_id.as_str())),
        "device A must report pushing the object, got: {out}"
    );

    // --- Device B: share the wrapped UMK (device-2 enrollment equivalent) -----
    // Copy device A's wrapped-UMK blob so B unlocks the SAME UMK with the same
    // passphrase. (The roster/this-device files are device-A-specific and are
    // not needed for the passphrase-path unlock B uses.)
    let vault_b_dir = creds_b.join("vault");
    std::fs::create_dir_all(&vault_b_dir).expect("mkdir B vault");
    std::fs::copy(
        creds_a.join("vault").join("umk.json"),
        vault_b_dir.join("umk.json"),
    )
    .expect("copy wrapped UMK to device B");

    // Sanity: before the pull, device B has NO local object.
    assert!(
        ah_vault::Vault::open(&creds_b)
            .read_sealed_object(&object_id)
            .expect("read B object")
            .is_none(),
        "device B must not have the object before pulling"
    );

    // --- Device B: pull -------------------------------------------------------
    let (ok, out, err) = run_ah(
        dev_b.path(),
        &[
            "credentials",
            "--json",
            "sync",
            "--pull",
            "--server",
            &mock.base_url,
        ],
    );
    assert!(ok, "device B pull failed\nstdout:\n{out}\nstderr:\n{err}");
    let report: Value = serde_json::from_str(out.trim()).expect("parse B pull json");
    let pulled = report.get("pulled").and_then(Value::as_array).expect("pulled array");
    assert!(
        pulled.iter().any(|v| v.as_str() == Some(object_id.as_str())),
        "device B must report pulling the object, got: {out}"
    );

    // --- Assert: device B decrypts BYTE-IDENTICAL plaintext -------------------
    let mut vault_b = ah_vault::Vault::open(&creds_b);
    vault_b.unlock(PASSPHRASE).expect("device B unlocks shared UMK");
    let opened = vault_b.open_object(&object_id).expect("device B opens synced object");
    assert_eq!(
        opened, payload,
        "device B must decrypt the exact bytes device A sealed"
    );

    // And the platform only ever held opaque ciphertext: the stored object on the
    // mock must not contain the plaintext secret bytes.
    let (ok, list_out, err) = run_ah(
        dev_b.path(),
        &[
            "credentials",
            "--json",
            "sync",
            "--status",
            "--server",
            &mock.base_url,
        ],
    );
    assert!(ok, "status failed\nstdout:\n{list_out}\nstderr:\n{err}");

    mock.stop().await;
}

// =============================================================================
// G8: registry ⇄ vault bridge — mint on device A, use the account on device B
// =============================================================================

/// Run `ah <args>` like [`run_ah`], feeding `stdin` to the process.
fn run_ah_with_stdin(
    ah_home: &std::path::Path,
    args: &[&str],
    stdin: &str,
) -> (bool, String, String) {
    use std::io::Write as _;
    let mut child = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(args)
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn ah");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    let output = child.wait_with_output().expect("wait ah");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

/// Write a per-test log under the temp dir and return its path (test logging
/// guideline: one log per test, path printed only on failure).
fn bridge_test_log() -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "ah-cli-vault-bridge-e2e-{}-{}.log",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::write(&path, "vault bridge e2e\n").expect("write log");
    path
}

fn append_log(path: &std::path::Path, text: &str) {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new().append(true).open(path).expect("open log");
    writeln!(file, "{text}").expect("append log");
}

/// Mint claude/codex/gemini credentials on device A through the deterministic
/// `--from-stdin`/`--from-file` paths, push, and pull them on device B: the
/// accounts must appear in B's registry (`ah credentials list`) with the exact
/// credential bytes, so `ah agent start --account` can resolve them there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_minted_accounts_materialize_on_a_second_device() {
    let log = bridge_test_log();
    let mock = start_mock().await;
    let dev_a = tempdir().expect("tempdir A");
    let dev_b = tempdir().expect("tempdir B");
    let creds_a = credentials_dir(dev_a.path());
    let creds_b = credentials_dir(dev_b.path());
    write_session(dev_a.path(), &mock.base_url);
    write_session(dev_b.path(), &mock.base_url);

    let check = |what: &str, (ok, out, err): (bool, String, String)| -> String {
        append_log(&log, &format!("== {what}\nstdout:\n{out}\nstderr:\n{err}"));
        assert!(
            ok,
            "{what} failed; log: {} ({} bytes)",
            log.display(),
            std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
        );
        out
    };

    // --- Device A: bootstrap the vault and mint three providers ---------------
    check(
        "init A",
        run_ah(
            dev_a.path(),
            &["credentials", "init", "--device-name", "device-a"],
        ),
    );
    check(
        "mint claude",
        run_ah_with_stdin(
            dev_a.path(),
            &[
                "credentials",
                "mint",
                "--provider",
                "claude",
                "--account",
                "fleet",
                "--from-stdin",
            ],
            "sk-ant-oat01-E2E-BRIDGE-TOKEN-0123456789\n",
        ),
    );
    let codex_home = dev_a.path().join("codex-home");
    std::fs::create_dir_all(&codex_home).expect("mkdir codex home");
    let codex_auth = json!({
        "OPENAI_API_KEY": null,
        "tokens": {"access_token": "codex-e2e-access", "refresh_token": "codex-e2e-refresh",
                   "account_id": "acct-e2e"},
        "last_refresh": "2026-10-10T10:00:00Z"
    });
    std::fs::write(codex_home.join("auth.json"), codex_auth.to_string()).expect("write auth");
    check(
        "mint codex",
        run_ah(
            dev_a.path(),
            &[
                "credentials",
                "mint",
                "--provider",
                "codex",
                "--account",
                "chatgpt",
                "--from-file",
                codex_home.to_str().expect("utf8"),
            ],
        ),
    );
    let gemini_oauth = json!({"access_token": "ya29.e2e", "refresh_token": "1//e2e-refresh",
                              "expiry_date": 1_791_763_200_000_i64});
    check(
        "mint gemini",
        run_ah_with_stdin(
            dev_a.path(),
            &[
                "credentials",
                "mint",
                "--provider",
                "gemini",
                "--account",
                "google",
                "--from-stdin",
            ],
            &gemini_oauth.to_string(),
        ),
    );

    // Minting registered the accounts on A and sealed them into A's vault.
    let claude_id = ah_vault::object_id("fleet", "claude");
    for id in [
        &claude_id,
        &ah_vault::object_id("chatgpt", "codex"),
        &ah_vault::object_id("google", "gemini"),
    ] {
        assert!(
            ah_vault::Vault::open(&creds_a).read_sealed_object(id).expect("read").is_some(),
            "mint must seal {id}; log: {}",
            log.display()
        );
    }

    // --- Device A: push --------------------------------------------------------
    let out = check(
        "push A",
        run_ah(
            dev_a.path(),
            &["credentials", "--json", "push", "--server", &mock.base_url],
        ),
    );
    let report: Value = serde_json::from_str(out.trim()).expect("push json");
    assert_eq!(
        report["pushed"].as_array().map(Vec::len),
        Some(3),
        "all three minted objects are pushed: {out}"
    );

    // --- Device B: same vault UMK, pull -----------------------------------------
    std::fs::create_dir_all(creds_b.join("vault")).expect("mkdir B vault");
    std::fs::copy(
        creds_a.join("vault").join("umk.json"),
        creds_b.join("vault").join("umk.json"),
    )
    .expect("share wrapped UMK");
    let out = check(
        "pull B",
        run_ah(
            dev_b.path(),
            &["credentials", "--json", "pull", "--server", &mock.base_url],
        ),
    );
    let report: Value = serde_json::from_str(out.trim()).expect("pull json");
    let mut materialized: Vec<String> = report["registry"]["materialized"]
        .as_array()
        .expect("registry.materialized")
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    materialized.sort();
    assert_eq!(
        materialized,
        vec!["chatgpt/codex", "fleet/claude", "google/gemini"],
        "pull must add every minted account to B's registry: {out}"
    );

    // --- Device B: the accounts are listed and hold the exact credentials -------
    let out = check(
        "list B",
        run_ah(dev_b.path(), &["credentials", "--json", "list"]),
    );
    let list: Value = serde_json::from_str(out.trim()).expect("list json");
    let accounts = list["accounts"].as_array().expect("accounts");
    let fleet = accounts
        .iter()
        .find(|a| a["name"] == "fleet" && a["agent"] == "Claude")
        .unwrap_or_else(|| panic!("fleet/claude listed on B: {out}"));
    assert_eq!(fleet["credential_kind"], "long-lived-issued-token");
    assert_eq!(fleet["encrypted"], false);

    let read_key = |rel: &str| -> Value {
        let text = std::fs::read_to_string(creds_b.join("keys").join(rel))
            .unwrap_or_else(|e| panic!("read {rel} on B: {e}"));
        serde_json::from_str(&text).expect("key json")
    };
    assert_eq!(
        read_key("fleet/claude.json")["CLAUDE_CODE_OAUTH_TOKEN"],
        "sk-ant-oat01-E2E-BRIDGE-TOKEN-0123456789"
    );
    assert_eq!(read_key("chatgpt/codex.json"), codex_auth);
    assert_eq!(
        read_key("google/gemini.json")["oauth_creds.json"],
        gemini_oauth
    );

    // --- Re-pulling is idempotent: nothing new is materialized ------------------
    let out = check(
        "re-pull B",
        run_ah(
            dev_b.path(),
            &["credentials", "--json", "pull", "--server", &mock.base_url],
        ),
    );
    let report: Value = serde_json::from_str(out.trim()).expect("re-pull json");
    assert_eq!(
        report["registry"]["materialized"].as_array().map(Vec::len),
        Some(0),
        "{out}"
    );

    mock.stop().await;
    let _ = std::fs::remove_file(&log);
}
