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
    /// The LLM proxy registration `GET /api/v1/llm-proxy/registration`
    /// answers (`404` while unset).
    registration: Arc<Mutex<Option<Value>>>,
    /// Object ids `GET /api/v1/vault/objects` leaves out of its listing,
    /// while `GET` and `PUT` of them work as usual
    /// ([`MockVaultRelay::hide_from_listing`]).
    hidden_from_listing: Arc<Mutex<std::collections::BTreeSet<String>>>,
    /// How many more `PUT`s are stored before every further one is answered
    /// `503` ([`MockVaultRelay::fail_puts_after`]); `None`: never.
    puts_before_failure: Arc<Mutex<Option<usize>>>,
}

/// A running relay; [`MockVaultRelay::stop`] shuts it down.
pub struct MockVaultRelay {
    /// `http://127.0.0.1:<port>`, the value to pass as `--server`.
    pub base_url: String,
    #[allow(dead_code)] // read by `stop`, which not every suite calls
    handle: JoinHandle<()>,
    state: MockState,
}

impl MockVaultRelay {
    /// Bind an ephemeral loopback port and serve the relay on it.
    pub async fn start() -> Self {
        Self::start_with_routes(Router::new()).await
    }

    /// [`Self::start`], also serving `extra` on the same address.
    ///
    /// A platform serves its vault relay beside its other endpoints, so a
    /// suite that signs in through the device grant before syncing mounts its
    /// stand-in grant routes here and points one server URL at both.
    pub async fn start_with_routes(extra: Router) -> Self {
        let state = MockState::default();
        let app = Router::new()
            .route("/api/v1/vault/objects", get(list_objects))
            .route("/api/v1/vault/objects/:id", put(put_object).get(get_object))
            .route("/api/v1/llm-proxy/registration", get(get_registration))
            .with_state(state.clone())
            .merge(extra);

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock vault relay");
        let base_url = format!("http://{}", listener.local_addr().expect("relay addr"));
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve mock vault relay");
        });
        Self {
            base_url,
            handle,
            state,
        }
    }

    /// Answer `GET /api/v1/llm-proxy/registration` with `registration`.
    #[allow(dead_code)]
    pub fn set_registration(&self, registration: Value) {
        *self.state.registration.lock().expect("lock") = Some(registration);
    }

    /// Every stored object: id to `(version, ciphertext)` exactly as the
    /// relay holds it.
    #[allow(dead_code)]
    pub fn stored_objects(&self) -> BTreeMap<String, (i64, String)> {
        self.state
            .objects
            .lock()
            .expect("lock")
            .iter()
            .map(|(id, object)| (id.clone(), (object.version, object.ciphertext.clone())))
            .collect()
    }

    /// Act as a malicious relay replaying an old object: store `ciphertext`
    /// under `id` at a version above the current one (the relay does not
    /// authenticate versions, so a device's pull installs it).
    #[allow(dead_code)]
    pub fn replay_object(&self, id: &str, ciphertext: String) {
        let mut objects = self.state.objects.lock().expect("lock");
        let version = objects.get(id).map_or(1, |object| object.version + 1);
        objects.insert(
            id.to_string(),
            StoredObject {
                version,
                ciphertext,
            },
        );
    }

    /// Take `id` off the relay, returning `(version, ciphertext)` as it was
    /// stored: a test hides one device's write from another this way, to
    /// stage two writes neither device saw before making its own.
    #[allow(dead_code)]
    pub fn remove_object(&self, id: &str) -> Option<(i64, String)> {
        self.state
            .objects
            .lock()
            .expect("lock")
            .remove(id)
            .map(|object| (object.version, object.ciphertext))
    }

    /// Leave `id` out of the object listing (a device that lists the relay
    /// before it writes does not see it), while a `PUT` of it still meets
    /// the stored version and a `GET` still answers it: a test stages two
    /// writes made from the same read this way, the second refused with
    /// `409` (decision Q69's compare-and-set). [`Self::show_in_listing`]
    /// ends it.
    #[allow(dead_code)]
    pub fn hide_from_listing(&self, id: &str) {
        self.state.hidden_from_listing.lock().expect("lock").insert(id.to_string());
    }

    /// List `id` again ([`Self::hide_from_listing`]).
    #[allow(dead_code)]
    pub fn show_in_listing(&self, id: &str) {
        self.state.hidden_from_listing.lock().expect("lock").remove(id);
    }

    /// Store the next `stored` `PUT`s, then answer every further `PUT` with
    /// `503` until [`Self::stop_failing_puts`]: a command interrupted between
    /// two of its uploads, as a crash or a lost connection leaves it.
    #[allow(dead_code)]
    pub fn fail_puts_after(&self, stored: usize) {
        *self.state.puts_before_failure.lock().expect("lock") = Some(stored);
    }

    /// Store every `PUT` again ([`Self::fail_puts_after`]).
    #[allow(dead_code)]
    pub fn stop_failing_puts(&self) {
        *self.state.puts_before_failure.lock().expect("lock") = None;
    }

    /// Stop serving.
    #[allow(dead_code)]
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

    {
        let mut budget = state.puts_before_failure.lock().expect("lock");
        match budget.as_mut() {
            Some(0) => {
                return (StatusCode::SERVICE_UNAVAILABLE, "interrupted by the test")
                    .into_response();
            }
            Some(left) => *left -= 1,
            None => {}
        }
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

/// `GET /api/v1/llm-proxy/registration` (a user session).
async fn get_registration(State(state): State<MockState>, headers: HeaderMap) -> Response {
    if let Some(resp) = bearer_rejection(&headers) {
        return resp;
    }
    match state.registration.lock().expect("lock").clone() {
        Some(registration) => (StatusCode::OK, Json(registration)).into_response(),
        None => (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" }))).into_response(),
    }
}

/// `GET /api/v1/vault/objects`.
async fn list_objects(State(state): State<MockState>, headers: HeaderMap) -> Response {
    if let Some(resp) = bearer_rejection(&headers) {
        return resp;
    }
    let objects = state.objects.lock().expect("lock");
    let hidden = state.hidden_from_listing.lock().expect("lock").clone();
    let list: Vec<Value> = objects
        .iter()
        .filter(|(id, _)| !hidden.contains(*id))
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
