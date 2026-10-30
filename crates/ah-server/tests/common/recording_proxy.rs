// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test fixtures shared by the Federated-Remote-Daemon M3 routing tests
//! (`crates/ah-server/tests/session_routing.rs`) and the CLI brokering tests
//! (`crates/ah-cli/tests/session_brokering.rs`, which includes this file by
//! path):
//!
//! - [`RecordingProxy`]: a loopback HTTP proxy in front of the real
//!   `ah-rest-server`. It speaks HTTP/1.1 and h2c to its clients exactly as
//!   the server does, numbers every TCP connection it accepts, and records
//!   each request with the connection that carried it, then forwards it
//!   (streaming both bodies, so the lifecycle feed and the PTY stream pass
//!   through live). A test reads, on the server side of the wire, which
//!   requests arrived and over which connection — the daemon's one pooled
//!   connection or any other. It can cut every connection and refuse new
//!   ones (an outage), and listen again on the same port.
//! - [`RecordingController`]: the server's task controller, recording each
//!   stop it is asked for and otherwise behaving exactly as the test
//!   harness's `TestTaskController` (which it delegates to).

#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ah_core::task_manager_wire::TaskManagerMessage;
use ah_rest_server::dependencies::TaskController;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use axum::Router;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use tokio::sync::broadcast;
use tokio::task::JoinSet;

/// One request the proxy forwarded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRequest {
    /// The accepted TCP connection that carried it, numbered from 1.
    pub connection: usize,
    pub method: String,
    pub path: String,
}

#[derive(Clone)]
struct ConnectionState {
    connection: usize,
    target: String,
    http: reqwest::Client,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
}

/// See the module docs.
pub struct RecordingProxy {
    addr: SocketAddr,
    target: String,
    http: reqwest::Client,
    accepted: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    accept: Mutex<Option<tokio::task::JoinHandle<()>>>,
    connections: Arc<Mutex<JoinSet<()>>>,
}

/// A listener on `addr` that can rebind the port of a stopped one.
fn listen(addr: SocketAddr) -> tokio::net::TcpListener {
    let socket = tokio::net::TcpSocket::new_v4().expect("socket");
    socket.set_reuseaddr(true).expect("SO_REUSEADDR");
    socket.bind(addr).expect("bind");
    socket.listen(64).expect("listen")
}

impl RecordingProxy {
    /// Start a proxy to the server at `target` (an `http://` base URL).
    pub fn start(target: &str) -> Self {
        let listener = listen("127.0.0.1:0".parse().expect("loopback address"));
        let proxy = Self {
            addr: listener.local_addr().expect("proxy address"),
            target: target.trim_end_matches('/').to_string(),
            http: reqwest::Client::builder().no_proxy().build().expect("forwarding client"),
            accepted: Arc::new(AtomicUsize::new(0)),
            requests: Arc::new(Mutex::new(Vec::new())),
            accept: Mutex::new(None),
            connections: Arc::new(Mutex::new(JoinSet::new())),
        };
        proxy.serve(listener);
        proxy
    }

    fn serve(&self, listener: tokio::net::TcpListener) {
        let accepted = self.accepted.clone();
        let connections = self.connections.clone();
        let requests = self.requests.clone();
        let target = self.target.clone();
        let http = self.http.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let connection = accepted.fetch_add(1, Ordering::SeqCst) + 1;
                let app = Router::new().fallback(forward).with_state(ConnectionState {
                    connection,
                    target: target.clone(),
                    http: http.clone(),
                    requests: requests.clone(),
                });
                let service = hyper_util::service::TowerToHyperService::new(app);
                connections.lock().unwrap().spawn(async move {
                    let builder = hyper_util::server::conn::auto::Builder::new(
                        hyper_util::rt::TokioExecutor::new(),
                    );
                    let _ = builder
                        .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        *self.accept.lock().unwrap() = Some(task);
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// TCP connections accepted so far.
    pub fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }

    /// Every request forwarded so far.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }

    /// The forwarded requests with this method and path.
    pub fn requests_to(&self, method: &str, path: &str) -> Vec<RecordedRequest> {
        self.requests()
            .into_iter()
            .filter(|request| request.method == method && request.path == path)
            .collect()
    }

    /// The connection that carried the first request to `path` (any
    /// method), if any.
    pub fn connection_of(&self, path: &str) -> Option<usize> {
        self.requests()
            .into_iter()
            .find(|request| request.path == path)
            .map(|request| request.connection)
    }

    /// Cut every connection and stop listening.
    pub async fn cut(&self) {
        let accept = self.accept.lock().unwrap().take();
        if let Some(accept) = accept {
            accept.abort();
            let _ = accept.await;
        }
        let mut connections = std::mem::take(&mut *self.connections.lock().unwrap());
        connections.shutdown().await;
    }

    /// Listen again on the same port.
    pub fn restore(&self) {
        self.serve(listen(self.addr));
    }
}

/// Hop-by-hop headers (RFC 9110 §7.6.1) and the ones the forwarding client
/// sets itself.
fn forwardable(name: &axum::http::HeaderName) -> bool {
    !matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-connection"
            | "transfer-encoding"
            | "upgrade"
            | "te"
            | "trailer"
            | "host"
            | "content-length"
    )
}

async fn forward(
    State(state): State<ConnectionState>,
    request: axum::extract::Request,
) -> Response {
    let (parts, body) = request.into_parts();
    state.requests.lock().unwrap().push(RecordedRequest {
        connection: state.connection,
        method: parts.method.to_string(),
        path: parts.uri.path().to_string(),
    });
    let path_and_query = parts.uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");
    let mut upstream = state
        .http
        .request(
            parts.method.clone(),
            format!("{}{path_and_query}", state.target),
        )
        .body(reqwest::Body::wrap_stream(body.into_data_stream()));
    for (name, value) in &parts.headers {
        if forwardable(name) {
            upstream = upstream.header(name, value);
        }
    }
    let answer = match upstream.send().await {
        Ok(answer) => answer,
        Err(error) => {
            return (
                axum::http::StatusCode::BAD_GATEWAY,
                format!("proxy: {error}"),
            )
                .into_response();
        }
    };
    let mut response = Response::builder().status(answer.status());
    for (name, value) in answer.headers() {
        if forwardable(name) {
            response = response.header(name, value);
        }
    }
    response
        .body(axum::body::Body::from_stream(answer.bytes_stream()))
        .unwrap_or_else(|_| axum::http::StatusCode::BAD_GATEWAY.into_response())
}

/// See the module docs.
#[derive(Clone, Default)]
pub struct RecordingController {
    inner: TestTaskController,
    stops: Arc<Mutex<Vec<String>>>,
}

impl RecordingController {
    pub fn new() -> Self {
        Self {
            inner: TestTaskController::new(),
            stops: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// The sessions the server was asked to stop, in order.
    pub fn stops(&self) -> Vec<String> {
        self.stops.lock().unwrap().clone()
    }

    /// The prompts and keystrokes the server delivered to `session`.
    pub async fn delivered(&self, session: &str) -> Vec<String> {
        self.inner
            .injected_frames(session)
            .await
            .into_iter()
            .filter_map(|frame| match frame {
                ah_rest_server::test_harness::test_controller::InjectedFrame::Bytes(bytes) => {
                    Some(String::from_utf8_lossy(&bytes).into_owned())
                }
                _ => None,
            })
            .collect()
    }
}

#[async_trait::async_trait]
impl TaskController for RecordingController {
    async fn stop_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.stops.lock().unwrap().push(session_id.to_string());
        self.inner.stop_task(session_id).await
    }

    async fn pause_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.inner.pause_task(session_id).await
    }

    async fn resume_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.inner.resume_task(session_id).await
    }

    async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
        self.inner.inject_message(session_id, message).await
    }

    async fn structured_prompt_ready(&self, session_id: &str) -> bool {
        self.inner.structured_prompt_ready(session_id).await
    }

    async fn send_prompt(
        &self,
        session_id: &str,
        message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        self.inner.send_prompt(session_id, message).await
    }

    async fn inject_bytes(&self, session_id: &str, bytes: &[u8]) -> anyhow::Result<()> {
        self.inner.inject_bytes(session_id, bytes).await
    }

    async fn inject_resize(&self, session_id: &str, cols: u16, rows: u16) -> anyhow::Result<()> {
        self.inner.inject_resize(session_id, cols, rows).await
    }

    async fn session_socket_path(&self, session_id: &str) -> anyhow::Result<Option<PathBuf>> {
        self.inner.session_socket_path(session_id).await
    }

    async fn subscribe_pty(
        &self,
        session_id: &str,
    ) -> anyhow::Result<(
        Vec<TaskManagerMessage>,
        broadcast::Receiver<TaskManagerMessage>,
    )> {
        self.inner.subscribe_pty(session_id).await
    }
}

/// The line [`launch_session_with_diff`]'s session adds to `app.txt`.
pub const DIFF_MARKER: &str = "brokered-diff-head";

/// Launch a session on the server at `server_url` (directly, not through any
/// proxy) whose workspace is `workspace`, and give it a real snapshot-backed
/// diff: a base snapshot, a branch, `app.txt` gaining [`DIFF_MARKER`], and a
/// head snapshot. Returns the session id.
pub async fn launch_session_with_diff(
    server_url: &str,
    api_key: &str,
    workspace: &std::path::Path,
) -> String {
    use ah_rest_api_contract::{CreateAgentHarborFsBranchRequest, CreateSnapshotRequest};
    std::fs::create_dir_all(workspace).expect("create the workspace");
    std::fs::write(workspace.join("app.txt"), "base\n").expect("write app.txt");
    let client = ah_rest_client::RestClient::from_url(
        server_url,
        ah_rest_client::AuthConfig::with_api_key(api_key),
    )
    .expect("client");
    let mut request =
        ah_rest_server::test_harness::rest_harness::RestHarness::sample_task_request();
    request.prompt = "brokered session".to_string();
    request.workspace_path = Some(workspace.to_string_lossy().to_string());
    request.working_copy_mode = Some("in_place".to_string());
    let created = client.create_task(&request).await.expect("the server creates the task");
    let session_id = created.session_ids.into_iter().next().expect("one session");
    let base = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: None,
            name: Some("base".to_string()),
        })
        .await
        .expect("base snapshot");
    let branch = client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: base.id.clone(),
            name: Some("main".to_string()),
            session_id: Some(session_id.clone()),
        })
        .await
        .expect("branch");
    std::fs::write(workspace.join("app.txt"), format!("base\n{DIFF_MARKER}\n"))
        .expect("write app.txt");
    client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: Some(branch.id.clone()),
            name: Some("head".to_string()),
        })
        .await
        .expect("head snapshot");
    session_id
}
