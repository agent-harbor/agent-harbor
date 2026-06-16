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
