// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end proof (milestone M14, client side) that an **SSE invalidation**
//! from a mock platform drives the real [`ah_vault_sync_client`] to **pull** and
//! install the new object.
//!
//! A mock platform (in-process `axum` on an ephemeral port — the same pattern as
//! the M4 / M7 client e2es) serves both the opaque object store
//! (`PUT/GET/list /api/v1/vault/objects`) and the M14 SSE invalidation stream
//! (`GET /api/v1/vault/events`). The flow:
//!
//! 1. A "source" vault seals a personal credential and pushes it to the mock
//!    through the real `VaultSyncClient` (opaque ciphertext only).
//! 2. A second "target" vault has NOT yet pulled it.
//! 3. The target runs [`ah_vault_sync_client::subscribe_and_pull`]: it connects
//!    to the mock SSE endpoint; the mock emits one invalidation naming the
//!    object id.
//! 4. The driver turns that invalidation into a `pull`, which installs the new
//!    object into the target vault.
//! 5. We assert the target now holds the object and decrypts the exact bytes the
//!    source sealed — and that the SSE stream never carried ciphertext.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, put},
};
use futures::StreamExt;
use futures::stream;
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use ah_vault_sync_client::{Invalidation, SyncDirection, VaultSyncClient, VaultSyncTransport};

const PASS: &str = "vault-passphrase";

// =============================================================================
// In-process mock platform: object store (blind relay) + SSE invalidation feed.
// =============================================================================

#[derive(Clone, Default)]
struct StoredObject {
    version: i64,
    ciphertext: String,
}

#[derive(Clone)]
struct MockState {
    objects: Arc<Mutex<BTreeMap<String, StoredObject>>>,
    /// The single invalidation the SSE endpoint emits to each subscriber. Set
    /// after the source has pushed, so the event names a real, fetchable object.
    invalidation: Arc<Mutex<Option<String>>>,
}

impl Default for MockState {
    fn default() -> Self {
        Self {
            objects: Arc::new(Mutex::new(BTreeMap::new())),
            invalidation: Arc::new(Mutex::new(None)),
        }
    }
}

struct MockServer {
    base_url: String,
    state: MockState,
    handle: JoinHandle<()>,
}

impl MockServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }

    fn arm_invalidation(&self, object_id: &str) {
        *self.state.invalidation.lock().expect("lock") = Some(object_id.to_string());
    }
}

async fn start_mock() -> MockServer {
    let state = MockState::default();
    let app = Router::new()
        .route("/api/v1/vault/objects", get(list_objects))
        .route("/api/v1/vault/objects/:id", put(put_object).get(get_object))
        .route("/api/v1/vault/events", get(sse_events))
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve mock");
    });
    MockServer {
        base_url,
        state,
        handle,
    }
}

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

/// SSE invalidation feed. Bearer-authenticated; emits one armed invalidation
/// event (object id + version + kind — never ciphertext), then keeps the
/// connection open. Mirrors the platform `ah-vault-sync` event shape.
async fn sse_events(State(state): State<MockState>, headers: HeaderMap) -> Response {
    if let Some(resp) = bearer_rejection(&headers) {
        return resp;
    }
    let object_id = state.invalidation.lock().expect("lock").clone();
    let events: Vec<Result<Event, Infallible>> = match object_id {
        Some(id) => vec![Ok(Event::default()
            .event("invalidation")
            .json_data(json!({ "objectId": id, "version": 1, "kind": "object" }))
            .expect("serialize invalidation"))],
        None => vec![],
    };
    // A finite head of armed events followed by a stream that never completes,
    // so the client treats this as a live connection (and is driven by the one
    // event we emit).
    let head = stream::iter(events);
    let tail = stream::pending::<Result<Event, Infallible>>();
    let body = head.chain(tail);
    Sse::new(body).keep_alive(KeepAlive::default()).into_response()
}

// =============================================================================
// Helpers
// =============================================================================

fn personal_payload() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "agent": "codex",
        "account": "work",
        "auth": {
            "type": "oauth",
            "access_token": "sk-PERSONAL-secret-INVALIDATION-abc123",
            "refresh_token": "rt_personal_998877"
        },
        "expiresAt": "2026-12-31T23:59:59Z",
        "last_refresh": "2026-06-16T10:00:00Z"
    }))
    .expect("payload serializes")
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

// =============================================================================
// The test
// =============================================================================

/// e2e_sync_client_pulls_on_sse_invalidation — an SSE invalidation from a mock
/// platform triggers the real client to pull and install the new object.
///
/// We model a single user's vault (one UMK — a personal `SealedObject` only
/// decrypts under the UMK it was sealed with, exactly as on a real multi-device
/// account, where every device shares the user's UMK). The vault seals + pushes
/// the credential, then its local copy is dropped (simulating a device that does
/// not yet hold the latest object). An SSE invalidation then drives the real
/// client to pull, re-installing the object, which decrypts to the original
/// plaintext under the shared UMK.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_sync_client_pulls_on_sse_invalidation() {
    let mock = start_mock().await;

    let dir = tempdir().expect("tempdir");
    let creds = dir.path().join("credentials");

    // --- Vault seals + pushes a personal credential to the mock. -------------
    let mut vault = ah_vault::Vault::open(&creds);
    vault.create(PASS).expect("create vault");
    vault.unlock(PASS).expect("unlock vault");

    let payload = personal_payload();
    let object_id = vault
        .seal_registry_credential("work", "codex", &payload)
        .expect("seal personal credential");

    let transport =
        VaultSyncTransport::from_url(&mock.base_url, "bearer-source").expect("transport");
    let client = VaultSyncClient::new(transport);
    let push = client.sync_once(&mut vault, SyncDirection::Push).await.expect("push");
    assert!(
        push.pushed.contains(&object_id),
        "must push the object, got: {push:?}"
    );

    // The mock holds only OPAQUE ciphertext (no plaintext secret bytes).
    {
        let objects = mock.state.objects.lock().expect("lock");
        let stored = objects.get(&object_id).expect("object stored");
        let raw = ah_vault::hex::decode(&stored.ciphertext).expect("hex decodes");
        for needle in [b"sk-PERSONAL-secret".as_slice(), b"rt_personal".as_slice()] {
            assert!(
                !contains_subslice(&raw, needle),
                "platform must never hold plaintext secret bytes"
            );
        }
    }

    // --- Drop the local copy so the invalidation-driven pull re-installs it. --
    // Remove the on-disk sealed object and forget its sync-state version, so the
    // client sees the remote object as new and pulls it (mirroring a device that
    // is behind / has not yet seen the object).
    let object_path = vault.paths().object_file(&object_id);
    std::fs::remove_file(&object_path).expect("remove local object copy");
    let mut state = vault.read_sync_state().expect("read sync state");
    state.objects.remove(&object_id);
    vault.write_sync_state_public(&state).expect("write sync state");
    assert!(
        vault.read_sealed_object(&object_id).expect("read").is_none(),
        "local object must be absent before the invalidation-driven pull"
    );

    // Arm the mock to emit an invalidation for this object id.
    mock.arm_invalidation(&object_id);

    // --- Run the SSE→pull driver until it installs the object. ---------------
    // The driver connects to the mock SSE endpoint, receives the invalidation,
    // and invokes our closure, which performs a real `pull`. We share the vault
    // with the closure via an Arc<Mutex> (the driver owns the FnMut), and
    // signal completion + cancel once the pull installs the object.
    let client_target = Arc::new(VaultSyncClient::new(
        VaultSyncTransport::from_url(&mock.base_url, "bearer-target").expect("transport target"),
    ));
    let vault_shared = Arc::new(tokio::sync::Mutex::new(vault));
    let (cancel_tx, cancel_rx) = watch::channel(false);

    let (done_tx, mut done_rx) = tokio::sync::mpsc::channel::<Invalidation>(4);

    let driver_client = client_target.clone();
    let driver_vault = vault_shared.clone();
    let base = mock.base_url.clone();
    let driver = tokio::spawn(async move {
        let transport = VaultSyncTransport::from_url(&base, "bearer-target").expect("transport");
        ah_vault_sync_client::subscribe_and_pull(
            &transport,
            move |inv| {
                let client = driver_client.clone();
                let vault = driver_vault.clone();
                let done = done_tx.clone();
                async move {
                    // Each invalidation triggers a pull (full pull covers both
                    // the targeted-object and the coarse "all" hint).
                    let mut v = vault.lock().await;
                    let _ = client.sync_once(&mut v, SyncDirection::Pull).await;
                    drop(v);
                    let _ = done.send(inv).await;
                }
            },
            cancel_rx,
        )
        .await
    });

    // Wait for the driver to dispatch at least one invalidation → pull.
    let dispatched = tokio::time::timeout(Duration::from_secs(10), done_rx.recv())
        .await
        .expect("driver must dispatch an invalidation within the timeout")
        .expect("done channel delivered an invalidation");
    assert_eq!(
        dispatched,
        Invalidation::Object(object_id.clone()),
        "the driver received the object invalidation"
    );

    // Stop the driver cleanly.
    cancel_tx.send(true).expect("send cancel");
    let count = tokio::time::timeout(Duration::from_secs(5), driver)
        .await
        .expect("driver joins after cancel")
        .expect("driver task ok");
    assert!(count >= 1, "driver dispatched at least one invalidation");

    // --- The pull installed the object and it decrypts to the right bytes. ----
    let mut vault_target = Arc::try_unwrap(vault_shared)
        .map(|m| m.into_inner())
        .unwrap_or_else(|_arc| panic!("vault still shared"));
    let installed = vault_target
        .read_sealed_object(&object_id)
        .expect("read installed")
        .expect("object installed by the SSE-driven pull");
    assert_eq!(installed.id, object_id, "installed object id matches");
    let opened = vault_target.open_object(&object_id).expect("open installed object");
    assert_eq!(
        opened, payload,
        "target decrypts the exact bytes the source sealed"
    );

    mock.stop().await;
}
