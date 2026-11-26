// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fixture server and helpers shared by the client tests.
//!
//! # Why a fixture server
//!
//! The real service is `api.anthropic.com`. The tests cannot use it: the live
//! account may not be written to (a send would queue a real message), its
//! login is not available on test hosts and must not be refreshed (spec
//! § Access token), and live reads are not hermetic (sessions and events
//! change). So the tests run the production client against a real HTTP
//! server bound to 127.0.0.1 on an ephemeral port, started in the test: the
//! reqwest, plain-HTTP and JSON paths production uses all run, and only the
//! answers are scripted (the hand-made fixtures of `tests/fixtures/`). The
//! server also records every request, so a test can assert what was sent and
//! that nothing was sent.

#![allow(dead_code)] // Each test binary uses a different part of this module.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use url::Url;

/// An invented access token, searched for in every error and `Debug` text.
pub const TOKEN: &str = "sk-ant-oat01-CLDM2MARKER-hand-made-access-7f3a";
/// An invented refresh token: the client must never read or send it.
pub const REFRESH_TOKEN: &str = "sk-ant-ort01-CLDM2MARKER-hand-made-refresh-19bd";

/// A fixture file's text. The path goes through the crates directory, so
/// the module works the same when `ah-cli`'s tests include it by `#[path]`.
pub fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../ah-claude-cloud/tests/fixtures")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// One scripted answer: method, path and `cursor` query value to match.
#[derive(Clone, Debug)]
pub struct Route {
    pub method: Method,
    pub path: String,
    /// `None` matches a request without a `cursor`.
    pub cursor: Option<String>,
    pub status: u16,
    pub body: String,
}

impl Route {
    pub fn get(path: &str, status: u16, body: impl Into<String>) -> Self {
        Self {
            method: Method::GET,
            path: path.to_owned(),
            cursor: None,
            status,
            body: body.into(),
        }
    }

    pub fn post(path: &str, status: u16, body: impl Into<String>) -> Self {
        Self {
            method: Method::POST,
            ..Self::get(path, status, body)
        }
    }

    pub fn with_cursor(mut self, cursor: &str) -> Self {
        self.cursor = Some(cursor.to_owned());
        self
    }
}

/// A request as the server saw it.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: Method,
    pub path: String,
    pub query: Vec<(String, String)>,
    /// Lower-case names, in arrival order.
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Recorded {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub fn query_values(&self, name: &str) -> Vec<&str> {
        self.query.iter().filter(|(k, _)| k == name).map(|(_, v)| v.as_str()).collect()
    }
}

#[derive(Clone)]
struct ServerState {
    routes: Arc<Vec<Route>>,
    log: Arc<Mutex<Vec<Recorded>>>,
}

/// The running fixture server. Dropping it stops the server task.
pub struct FixtureServer {
    pub base: Url,
    state: ServerState,
    task: tokio::task::JoinHandle<()>,
}

impl FixtureServer {
    pub async fn start(routes: Vec<Route>) -> Self {
        let state = ServerState {
            routes: Arc::new(routes),
            log: Arc::new(Mutex::new(Vec::new())),
        };
        let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .expect("bind the fixture server");
        let addr = listener.local_addr().expect("fixture server address");
        let app = Router::new().fallback(handle).with_state(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve fixtures");
        });
        Self {
            base: Url::parse(&format!("http://{addr}")).expect("base URL"),
            state,
            task,
        }
    }

    /// Every request so far, in arrival order.
    pub fn requests(&self) -> Vec<Recorded> {
        self.state.log.lock().expect("request log").clone()
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn handle(
    State(state): State<ServerState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let query: Vec<(String, String)> = uri
        .query()
        .map(|q| url::form_urlencoded::parse(q.as_bytes()).into_owned().collect())
        .unwrap_or_default();
    let cursor = query.iter().find(|(k, _)| k == "cursor").map(|(_, v)| v.clone());
    state.log.lock().expect("request log").push(Recorded {
        method: method.clone(),
        path: uri.path().to_owned(),
        query,
        headers: headers
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str().to_owned(),
                    v.to_str().unwrap_or("<binary>").to_owned(),
                )
            })
            .collect(),
        body: String::from_utf8_lossy(&body).into_owned(),
    });
    let route = state
        .routes
        .iter()
        .find(|r| r.method == method && r.path == uri.path() && r.cursor == cursor);
    match route {
        Some(r) => (
            StatusCode::from_u16(r.status).expect("route status"),
            [("content-type", "application/json")],
            r.body.clone(),
        )
            .into_response(),
        None => (
            StatusCode::IM_A_TEAPOT,
            r#"{"error":{"code":"no_fixture","message":"no fixture route"}}"#,
        )
            .into_response(),
    }
}

/// A config dir in a temp dir holding a credentials file with [`TOKEN`] and
/// [`REFRESH_TOKEN`], expiring at `expires_at_ms`.
pub fn config_dir_with_credentials(expires_at_ms: i64) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("temp config dir");
    let path = dir.path().join(".credentials.json");
    let body = serde_json::json!({
        "claudeAiOauth": {
            "accessToken": TOKEN,
            "refreshToken": REFRESH_TOKEN,
            "expiresAt": expires_at_ms,
            "scopes": ["user:inference", "user:profile", "user:sessions:claude_code"],
        }
    });
    std::fs::write(&path, body.to_string()).expect("write credentials");
    (dir, path)
}

/// Far in the future (2100-01-01), epoch ms.
pub const FAR_FUTURE_MS: i64 = 4_102_444_800_000;
