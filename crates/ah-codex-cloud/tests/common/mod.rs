// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A fixture Codex Cloud environment-config server for the client tests.
//!
//! # Why a fixture server
//!
//! The real service is a third-party API where every write creates or
//! publishes a real environment in a paid account, its errors (a stale draft,
//! a failed publication, an expired login) cannot be produced on demand, and
//! it is unreachable from CI. This server is a real HTTP server on
//! 127.0.0.1, so the client's real reqwest stack, URL encoding, headers and
//! status mapping are exercised end to end. Its semantics are the ones
//! observed live on 2026-12-16 (milestone CODEX-M1 notes): create answers
//! revision 1; a draft edit with `base_version_id` keeps the fields it leaves
//! out; approve requires the draft's `expected_revision` and publishes the
//! next revision; a stale `base_version_id` or revision answers 409. The live
//! counterpart is `tests/live.rs`, gated on a real login.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde_json::{Value, json};

/// The token the fixture accepts.
pub const TOKEN: &str = "tok-fixture-SECRET-7f3a";
/// The account the fixture expects.
pub const ACCOUNT: &str = "acct-fixture";

/// One recorded request.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    pub authorization: Option<String>,
    pub account: Option<String>,
    pub sku: Option<String>,
    pub body: Option<Value>,
}

/// What a fixture configuration holds.
#[derive(Clone, Debug)]
struct Config {
    published: Value,
    revision: u64,
    version: String,
    draft: Option<(u64, Value)>,
    status: String,
}

/// Fault injection.
#[derive(Clone, Debug, Default)]
pub struct Faults {
    /// Approve answers this status with an error body.
    pub approve_status: Option<u16>,
    /// Published versions stay `pending` for this many reads, then become
    /// `ready` (or `failed` with `fail_publication`).
    pub pending_reads: u32,
    pub fail_publication: bool,
    /// Every request answers 401.
    pub unauthorized: bool,
}

#[derive(Default)]
pub struct Inner {
    pub requests: Vec<Recorded>,
    configs: BTreeMap<String, Config>,
    next_id: u64,
    draft_counter: u64,
    pub faults: Faults,
    pending_left: u32,
}

pub type Shared = Arc<Mutex<Inner>>;

/// The versioned settings keys.
const SETTINGS: [&str; 4] = ["repositories", "install_script", "cwd", "network_policy"];

fn view(id: &str, c: &Config) -> Value {
    let mut v = c.published.clone();
    v["id"] = json!(id);
    v["version_id"] = json!(c.version);
    v["version_revision"] = json!(c.revision);
    v["status"] = json!(c.status);
    v["latest_ready_version_id"] = if c.status == "ready" {
        json!(c.version)
    } else {
        json!(format!("{id}~cecfgver_{}", c.revision - 1))
    };
    v["provider"] = json!("caas");
    v["portals"] = json!({"ssh": true});
    if let Some((rev, d)) = &c.draft {
        let mut draft = json!({"id": format!("{id}~cecfgdraft_{rev}"), "revision": rev,
                               "base_version_id": c.version});
        for k in SETTINGS {
            if let Some(x) = d.get(k) {
                draft[k] = x.clone();
            }
        }
        v["draft"] = draft;
    }
    v
}

fn err(status: StatusCode, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": -32602, "message": message}})),
    )
        .into_response()
}

fn record(s: &Shared, method: &Method, uri: &Uri, headers: &HeaderMap, body: Option<&Value>) {
    let h = |n: &str| headers.get(n).and_then(|v| v.to_str().ok()).map(str::to_owned);
    s.lock().unwrap().requests.push(Recorded {
        method: method.to_string(),
        path: uri.path().to_owned(),
        authorization: h("authorization"),
        account: h("chatgpt-account-id"),
        sku: h("x-openai-product-sku"),
        body: body.cloned(),
    });
}

fn authorized(s: &Shared, headers: &HeaderMap) -> Option<Response> {
    let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
    if s.lock().unwrap().faults.unauthorized || auth != Some(&format!("Bearer {TOKEN}")) {
        return Some(err(
            StatusCode::UNAUTHORIZED,
            &format!("Provided authentication token is expired: {TOKEN}"),
        ));
    }
    None
}

async fn list(
    State(s): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(q): Query<BTreeMap<String, String>>,
) -> Response {
    record(&s, &method, &uri, &headers, None);
    if let Some(r) = authorized(&s, &headers) {
        return r;
    }
    let inner = s.lock().unwrap();
    let all: Vec<Value> = inner
        .configs
        .iter()
        .filter(|(_, c)| {
            q.get("scope").map(String::as_str)
                == Some(if c.published["share_settings"] == "workspace" {
                    "workspace"
                } else {
                    "user"
                })
        })
        .map(|(id, c)| view(id, c))
        .collect();
    // One entry per page, so the client's paging is exercised.
    let start: usize = q.get("cursor").and_then(|c| c.parse().ok()).unwrap_or(0);
    let page: Vec<Value> = all.iter().skip(start).take(1).cloned().collect();
    let next = (start + 1 < all.len()).then(|| (start + 1).to_string());
    Json(json!({"data": page, "next_cursor": next})).into_response()
}

async fn create(
    State(s): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    record(&s, &method, &uri, &headers, Some(&body));
    if let Some(r) = authorized(&s, &headers) {
        return r;
    }
    if body.get("name").and_then(Value::as_str).unwrap_or("").is_empty() {
        return err(StatusCode::BAD_REQUEST, "missing field `name`");
    }
    let mut inner = s.lock().unwrap();
    inner.next_id += 1;
    let id = format!("u{}~asenvcfg_{}", inner.next_id, inner.next_id);
    let c = Config {
        published: body,
        revision: 1,
        version: format!("{id}~cecfgver_1"),
        draft: None,
        status: "ready".into(),
    };
    let v = view(&id, &c);
    inner.configs.insert(id, c);
    Json(v).into_response()
}

async fn read(
    State(s): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    record(&s, &method, &uri, &headers, None);
    if let Some(r) = authorized(&s, &headers) {
        return r;
    }
    let mut inner = s.lock().unwrap();
    let fail = inner.faults.fail_publication;
    let left = inner.pending_left;
    if left > 0 {
        inner.pending_left -= 1;
    }
    let Some(c) = inner.configs.get_mut(&id) else {
        return err(
            StatusCode::NOT_FOUND,
            &format!("environment config not found: {id}"),
        );
    };
    if c.status == "pending" && left <= 1 {
        c.status = if fail { "failed" } else { "ready" }.into();
    }
    Json(view(&id, c)).into_response()
}

async fn remove(
    State(s): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    record(&s, &method, &uri, &headers, None);
    if let Some(r) = authorized(&s, &headers) {
        return r;
    }
    match s.lock().unwrap().configs.remove(&id) {
        Some(_) => Json(json!({})).into_response(),
        None => err(StatusCode::NOT_FOUND, "not found"),
    }
}

async fn edit_metadata(
    State(s): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    record(&s, &method, &uri, &headers, Some(&body));
    if let Some(r) = authorized(&s, &headers) {
        return r;
    }
    let mut inner = s.lock().unwrap();
    let Some(c) = inner.configs.get_mut(&id) else {
        return err(StatusCode::NOT_FOUND, "not found");
    };
    for k in ["name", "description", "share_settings"] {
        if let Some(x) = body.get(k) {
            c.published[k] = x.clone();
        }
    }
    Json(view(&id, c)).into_response()
}

async fn edit_draft(
    State(s): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    record(&s, &method, &uri, &headers, Some(&body));
    if let Some(r) = authorized(&s, &headers) {
        return r;
    }
    let mut inner = s.lock().unwrap();
    inner.draft_counter += 1;
    let counter = inner.draft_counter;
    let Some(c) = inner.configs.get_mut(&id) else {
        return err(StatusCode::NOT_FOUND, "not found");
    };
    if body.get("base_version_id").and_then(Value::as_str) != Some(c.version.as_str()) {
        return err(
            StatusCode::CONFLICT,
            "draft base version is stale; read the configuration and retry",
        );
    }
    if !SETTINGS.iter().any(|k| body.get(*k).is_some()) {
        return err(
            StatusCode::BAD_REQUEST,
            "a draft edit must change a setting",
        );
    }
    let mut d = c.draft.take().map(|(_, d)| d).unwrap_or_else(|| c.published.clone());
    for k in SETTINGS {
        if let Some(x) = body.get(k) {
            d[k] = x.clone();
        }
    }
    c.draft = Some((counter, d));
    Json(view(&id, c)).into_response()
}

async fn approve(
    State(s): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    record(&s, &method, &uri, &headers, Some(&body));
    if let Some(r) = authorized(&s, &headers) {
        return r;
    }
    let mut inner = s.lock().unwrap();
    if let Some(code) = inner.faults.approve_status {
        return err(StatusCode::from_u16(code).unwrap(), "approval unavailable");
    }
    let pending = inner.faults.pending_reads;
    inner.pending_left = pending;
    let Some(c) = inner.configs.get_mut(&id) else {
        return err(StatusCode::NOT_FOUND, "not found");
    };
    let Some(expected) = body.get("expected_revision").and_then(Value::as_u64) else {
        return err(StatusCode::BAD_REQUEST, "missing field `expected_revision`");
    };
    let Some((rev, d)) = c.draft.clone() else {
        return err(StatusCode::CONFLICT, "no draft to approve");
    };
    if rev != expected {
        return err(
            StatusCode::CONFLICT,
            "draft revision is stale; read the configuration and retry",
        );
    }
    for k in SETTINGS {
        if let Some(x) = d.get(k) {
            c.published[k] = x.clone();
        }
    }
    c.revision += 1;
    c.version = format!("{id}~cecfgver_{}", c.revision);
    c.draft = None;
    c.status = if pending > 0 { "pending" } else { "ready" }.into();
    Json(view(&id, c)).into_response()
}

/// A running fixture server.
pub struct Fixture {
    pub base: url::Url,
    pub state: Shared,
}

impl Fixture {
    /// Starts the server on an ephemeral loopback port.
    pub async fn start() -> Self {
        let state: Shared = Arc::default();
        let app = Router::new()
            .route("/v1/environment-configs", get(list).post(create))
            .route(
                "/v1/environment-configs/:id",
                get(read).patch(edit_metadata).delete(remove),
            )
            .route("/v1/environment-configs/:id/draft", patch(edit_draft))
            .route("/v1/environment-configs/:id/draft/approve", post(approve))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            base: format!("http://{addr}").parse().unwrap(),
            state,
        }
    }

    /// The recorded requests so far.
    pub fn requests(&self) -> Vec<Recorded> {
        self.state.lock().unwrap().requests.clone()
    }

    /// Sets the fault injection.
    pub fn set_faults(&self, faults: Faults) {
        self.state.lock().unwrap().faults = faults;
    }

    /// Writes a pending draft into `id`, as another writer would.
    pub fn plant_draft(&self, id: &str, install_script: &str) {
        let mut inner = self.state.lock().unwrap();
        inner.draft_counter += 1;
        let counter = inner.draft_counter;
        let c = inner.configs.get_mut(id).unwrap();
        let mut d = c.published.clone();
        d["install_script"] = json!(install_script);
        c.draft = Some((counter, d));
    }
}
