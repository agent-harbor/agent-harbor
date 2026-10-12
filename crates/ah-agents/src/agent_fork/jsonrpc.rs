// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A line-delimited JSON-RPC peer over a child process's stdio, shared by the
//! two in-process fork hosts: the ACP host ([`super::acp_host`]) and the Codex
//! app-server host ([`super::codex_app_server`]).
//!
//! Both protocols put one JSON object per line on stdin/stdout, and both need
//! what [`crate::acp_session::AcpAgentSession`] does not offer: **several
//! requests in flight at once**, each answered by ID. An in-process fork is a
//! second conversation inside the parent's agent process, so the parent's turn
//! and the fork's turn are concurrent requests on one connection; a client that
//! can only wait for "the next response" would serialise them, which is the
//! exact failure `e2e_agent_fork_while_parent_busy` exists to catch.
//!
//! What the peer does:
//!
//! - **Responses** (an `id` and a `result` or `error`, no `method`) complete the
//!   pending request with that ID.
//! - **Notifications** (a `method`, no `id`) are broadcast to subscribers.
//!   Subscribe *before* sending the request whose notifications you need.
//! - **Requests from the agent** (a `method` and an `id`) are answered by the
//!   [`ServerRequestHandler`] the owner supplies; the fork hosts decline
//!   everything, because a fork answers a question and is not authorised to
//!   act (see the hosts for what they decline).
//!
//! JSON-RPC 2.0: <https://www.jsonrpc.org/specification>. ACP requires the
//! `"jsonrpc": "2.0"` member; the Codex app-server omits it on the wire and
//! accepts messages without it, so it is a per-peer choice ([`Dialect`]).

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, broadcast, oneshot};
use tokio_util::codec::{FramedRead, FramedWrite, LinesCodec};
use tracing::{debug, warn};

/// How many notifications a slow subscriber may fall behind before it is told
/// it lagged. Generous because a turn's streaming deltas arrive in bursts.
const NOTIFICATION_CHANNEL_CAPACITY: usize = 4096;

/// Which JSON-RPC envelope the peer writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// Include `"jsonrpc": "2.0"` (ACP).
    JsonRpc2,
    /// Omit it (the Codex app-server protocol).
    Bare,
}

/// A JSON-RPC error object returned by the agent.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    /// The error code. `-32601` is "Method not found".
    pub code: i64,
    /// The message.
    pub message: String,
    /// Optional structured data.
    pub data: Option<Value>,
}

/// JSON-RPC's "Method not found" code.
pub const METHOD_NOT_FOUND: i64 = -32601;

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "JSON-RPC error {}: {}", self.code, self.message)?;
        if let Some(data) = &self.data {
            write!(f, " ({data})")?;
        }
        Ok(())
    }
}

/// Why a request did not produce a result.
#[derive(Debug, thiserror::Error)]
pub enum PeerError {
    /// The agent answered with a JSON-RPC error.
    #[error("{0}")]
    Rpc(RpcError),
    /// No answer within the deadline.
    #[error("`{method}` got no response within {timeout:?}")]
    Timeout {
        /// The method that timed out.
        method: String,
        /// The deadline.
        timeout: Duration,
    },
    /// The agent's stdout closed (it exited) before answering.
    #[error("the agent closed its output before answering `{0}`")]
    Closed(String),
    /// Writing to the agent failed.
    #[error("writing to the agent failed: {0}")]
    Io(String),
}

/// Answers requests the agent sends to the client: given the request's method
/// and params, returns either a `result` value or an [`RpcError`].
pub type ServerRequestHandler =
    Arc<dyn Fn(&str, &Value) -> Result<Value, RpcError> + Send + Sync + 'static>;

/// A handler that refuses every agent request with "Method not found".
pub fn refuse_all_server_requests() -> ServerRequestHandler {
    Arc::new(|method, _| {
        Err(RpcError {
            code: METHOD_NOT_FOUND,
            message: format!("{method} is not served by this client"),
            data: None,
        })
    })
}

type PendingMap = Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value, RpcError>>>>>;

/// A running JSON-RPC peer: the child process and the tasks serving its stdio.
pub struct JsonRpcPeer {
    dialect: Dialect,
    writer: Arc<Mutex<FramedWrite<ChildStdin, LinesCodec>>>,
    pending: PendingMap,
    notifications: broadcast::Sender<Value>,
    next_id: AtomicI64,
    child: Mutex<Option<Child>>,
    reader: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Set by the reader when stdout closes, so a request sent after the
    /// agent died fails at once instead of waiting out its deadline.
    closed: Arc<std::sync::atomic::AtomicBool>,
    stderr_log: Option<PathBuf>,
}

impl std::fmt::Debug for JsonRpcPeer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JsonRpcPeer")
            .field("dialect", &self.dialect)
            .field("stderr_log", &self.stderr_log)
            .finish_non_exhaustive()
    }
}

impl JsonRpcPeer {
    /// Spawn `command` with piped stdin/stdout and serve its stdio.
    ///
    /// The command's stderr goes to `stderr_log` when given (so a failing
    /// agent leaves evidence without flooding the caller's output), otherwise
    /// it is discarded. The child is put in its own process group on Unix and
    /// killed on drop, so a wrapper script and its payload go together.
    pub fn spawn(
        mut command: Command,
        dialect: Dialect,
        stderr_log: Option<PathBuf>,
        server_requests: ServerRequestHandler,
    ) -> anyhow::Result<Self> {
        use anyhow::Context as _;

        command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true);
        match &stderr_log {
            Some(path) => {
                let file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .with_context(|| format!("open agent stderr log {}", path.display()))?;
                command.stderr(file);
            }
            None => {
                command.stderr(std::process::Stdio::null());
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            command.as_std_mut().process_group(0);
        }

        let mut child = command.spawn().context("spawn the agent")?;
        let stdin = child.stdin.take().context("agent stdin")?;
        let stdout = child.stdout.take().context("agent stdout")?;
        // No line-length cap: a Codex `thread/fork` response carries the whole
        // thread, and ACP updates can embed large tool outputs.
        let writer = Arc::new(Mutex::new(FramedWrite::new(stdin, LinesCodec::new())));
        let mut lines = FramedRead::new(stdout, LinesCodec::new());
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let (notifications, _) = broadcast::channel(NOTIFICATION_CHANNEL_CAPACITY);
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let reader = {
            let pending = pending.clone();
            let notifications = notifications.clone();
            let writer = writer.clone();
            let closed = closed.clone();
            tokio::spawn(async move {
                while let Some(line) = lines.next().await {
                    let line = match line {
                        Ok(line) => line,
                        Err(error) => {
                            warn!(%error, "agent stdout framing failed");
                            break;
                        }
                    };
                    let Ok(message) = serde_json::from_str::<Value>(&line) else {
                        debug!(line = %line.chars().take(200).collect::<String>(), "non-JSON agent output");
                        continue;
                    };
                    let method = message.get("method").and_then(Value::as_str);
                    let id = message.get("id").filter(|id| !id.is_null());
                    match (method, id) {
                        (None, Some(id)) => {
                            let key = id_key(id);
                            let outcome = match message.get("error") {
                                Some(error) => Err(parse_rpc_error(error)),
                                None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                            };
                            if let Some(waiter) = pending.lock().await.remove(&key) {
                                let _ = waiter.send(outcome);
                            } else {
                                debug!(id = %key, "response to no pending request");
                            }
                        }
                        (Some(method), Some(id)) => {
                            let params = message.get("params").cloned().unwrap_or(Value::Null);
                            let reply = match server_requests(method, &params) {
                                Ok(result) => {
                                    envelope(dialect, json!({"id": id, "result": result}))
                                }
                                Err(error) => envelope(
                                    dialect,
                                    json!({"id": id, "error": {
                                        "code": error.code,
                                        "message": error.message,
                                        "data": error.data,
                                    }}),
                                ),
                            };
                            if let Err(error) = writer.lock().await.send(reply.to_string()).await {
                                warn!(%error, method, "failed to answer an agent request");
                            }
                        }
                        (Some(_), None) => {
                            // No subscribers is normal between turns.
                            let _ = notifications.send(message);
                        }
                        (None, None) => {
                            debug!("agent message with neither method nor id");
                        }
                    }
                }
                closed.store(true, Ordering::Release);
                // Fail every request still waiting: the agent is gone.
                for (_, waiter) in pending.lock().await.drain() {
                    let _ = waiter.send(Err(RpcError {
                        code: -32000,
                        message: "agent closed its output".to_string(),
                        data: None,
                    }));
                }
            })
        };

        Ok(Self {
            dialect,
            writer,
            pending,
            notifications,
            next_id: AtomicI64::new(1),
            child: Mutex::new(Some(child)),
            reader: Mutex::new(Some(reader)),
            closed,
            stderr_log,
        })
    }

    /// Subscribe to the agent's notifications from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.notifications.subscribe()
    }

    /// Where the agent's stderr is being written, if anywhere.
    pub fn stderr_log(&self) -> Option<&std::path::Path> {
        self.stderr_log.as_deref()
    }

    /// The child's process ID, while it runs.
    pub async fn pid(&self) -> Option<u32> {
        self.child.lock().await.as_ref().and_then(Child::id)
    }

    /// Send a request and wait for its result.
    pub async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, PeerError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(PeerError::Closed(method.to_string()));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().await.insert(id_key(&json!(id)), sender);
        let message = envelope(
            self.dialect,
            json!({"id": id, "method": method, "params": params}),
        );
        if let Err(error) = self.writer.lock().await.send(message.to_string()).await {
            self.pending.lock().await.remove(&id_key(&json!(id)));
            return Err(PeerError::Io(error.to_string()));
        }
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(Ok(result))) => Ok(result),
            Ok(Ok(Err(error))) if error.code == -32000 && self.closed.load(Ordering::Acquire) => {
                Err(PeerError::Closed(method.to_string()))
            }
            Ok(Ok(Err(error))) => Err(PeerError::Rpc(error)),
            Ok(Err(_)) => Err(PeerError::Closed(method.to_string())),
            Err(_) => {
                self.pending.lock().await.remove(&id_key(&json!(id)));
                Err(PeerError::Timeout {
                    method: method.to_string(),
                    timeout,
                })
            }
        }
    }

    /// Send a notification.
    pub async fn notify(&self, method: &str, params: Value) -> Result<(), PeerError> {
        let message = envelope(self.dialect, json!({"method": method, "params": params}));
        self.writer
            .lock()
            .await
            .send(message.to_string())
            .await
            .map_err(|error| PeerError::Io(error.to_string()))
    }

    /// Close the agent's stdin, give it `grace` to exit, then kill its process
    /// group. Returns the exit status.
    pub async fn shutdown(&self, grace: Duration) -> anyhow::Result<Option<ExitStatus>> {
        // Closing stdin is the end-of-session signal both protocols honour.
        let _ = SinkExt::<String>::close(&mut *self.writer.lock().await).await;
        let mut guard = self.child.lock().await;
        let Some(mut child) = guard.take() else {
            return Ok(None);
        };
        let status = match tokio::time::timeout(grace, child.wait()).await {
            Ok(status) => status?,
            Err(_) => {
                kill_process_group(&child);
                let _ = child.start_kill();
                child.wait().await?
            }
        };
        if let Some(reader) = self.reader.lock().await.take() {
            reader.abort();
        }
        Ok(Some(status))
    }
}

impl Drop for JsonRpcPeer {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.child.try_lock() {
            if let Some(child) = guard.as_mut() {
                kill_process_group(child);
            }
        }
        if let Ok(mut guard) = self.reader.try_lock() {
            if let Some(reader) = guard.take() {
                reader.abort();
            }
        }
    }
}

/// Signal the child's whole process group (it was started as a group leader),
/// so a wrapper's payload does not outlive it.
fn kill_process_group(child: &Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id().and_then(|pid| libc::pid_t::try_from(pid).ok()) {
        // SAFETY: kill(2) with a negative PID addresses the process group this
        // module created with `process_group(0)`; it has no memory effects.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = child;
}

fn envelope(dialect: Dialect, mut message: Value) -> Value {
    if dialect == Dialect::JsonRpc2 {
        message["jsonrpc"] = json!("2.0");
    }
    message
}

/// Normalise an ID so a numeric `1` and a string `"1"` from the agent both
/// find the request this peer sent as `1`.
fn id_key(id: &Value) -> String {
    match id {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn parse_rpc_error(error: &Value) -> RpcError {
    RpcError {
        code: error.get("code").and_then(Value::as_i64).unwrap_or(-32603),
        message: error.get("message").and_then(Value::as_str).unwrap_or("").to_string(),
        data: error.get("data").cloned(),
    }
}
