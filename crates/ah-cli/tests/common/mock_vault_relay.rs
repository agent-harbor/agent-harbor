// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An in-process stand-in for the platform's zero-knowledge vault relay, shared
//! by the `ah credentials push/pull` end-to-end suites through `#[path]`.
//!
//! The relay is a blind ciphertext store, and the real one lives in the
//! commercial platform workspace behind Postgres and platform auth. This `axum`
//! server, bound to an ephemeral loopback port, implements the committed object
//! endpoints the sync client speaks, with the same optimistic concurrency:
//!
//! - `PUT  /api/v1/vault/objects/{id}` — store/replace (a fresh object must be
//!   version 1, a replacement `stored + 1`; anything else is `409 Conflict`);
//! - `GET  /api/v1/vault/objects/{id}` — fetch ciphertext + version;
//! - `GET  /api/v1/vault/objects`      — list ids + versions.
//!
//! Every request must carry a bearer token, as the platform's handlers require.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use serde_json::{Value, json};
use tokio::{net::TcpListener, task::JoinHandle};

#[derive(Clone, Default)]
struct StoredObject {
    version: i64,
    ciphertext: String,
}

#[derive(Clone, Default)]
struct MockState {
    /// object_id -> stored object. Shared by every device (one user).
    objects: Arc<Mutex<BTreeMap<String, StoredObject>>>,
}

/// A running relay; [`MockVaultRelay::stop`] shuts it down.
pub struct MockVaultRelay {
    /// `http://127.0.0.1:<port>`, the value to pass as `--server`.
    pub base_url: String,
    handle: JoinHandle<()>,
}

impl MockVaultRelay {
    /// Bind an ephemeral loopback port and serve the relay on it.
    pub async fn start() -> Self {
        let state = MockState::default();
        let app = Router::new()
            .route("/api/v1/vault/objects", get(list_objects))
            .route("/api/v1/vault/objects/:id", put(put_object).get(get_object))
            .with_state(state);

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock vault relay");
        let base_url = format!("http://{}", listener.local_addr().expect("relay addr"));
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve mock vault relay");
        });
        Self { base_url, handle }
    }

    /// Stop serving.
    pub async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

/// `Some(401)` when the request carries no bearer token.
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

/// Write a platform session for `server` under `<ah_home>/credentials/vault`,
/// as `ah login` would, so `ah credentials push/pull --server <server>` finds a
/// bearer token.
#[allow(dead_code)] // not every suite that includes this module uses it
pub fn write_session(ah_home: &std::path::Path, server: &str) {
    let vault_dir = ah_home.join("credentials").join("vault");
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
