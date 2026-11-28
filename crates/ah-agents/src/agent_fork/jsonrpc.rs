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
use std::sync::atomic::{AtomicI64, AtomicU8, Ordering};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, broadcast, oneshot};
use tokio::time::Instant;
use tokio_util::codec::{FramedRead, FramedWrite, LinesCodec};
use tracing::{debug, warn};

/// How many notifications a slow subscriber may fall behind before it is told
/// it lagged. Generous because a turn's streaming deltas arrive in bursts.
const NOTIFICATION_CHANNEL_CAPACITY: usize = 4096;

/// How long the reader task may spend writing its answer to a request from
/// the agent. While it writes it is not reading the agent's output, so an
/// agent that stopped reading its stdin would otherwise wedge both directions
/// of the connection; past this bound the peer is marked broken instead.
const SERVER_REPLY_WRITE_TIMEOUT: Duration = Duration::from_secs(30);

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
    /// The message could not be written, or got no answer, within the
    /// deadline.
    #[error("`{method}` was not sent and answered within {timeout:?}")]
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

/// [`PeerWriter`] state: writes are allowed.
const WRITER_OPEN: u8 = 0;
/// [`PeerWriter`] state: a write timed out part-way, so a partial line may be
/// on the wire (or still buffered) and the framing can no longer be trusted.
const WRITER_BROKEN: u8 = 1;
/// [`PeerWriter`] state: [`JsonRpcPeer::shutdown`] has begun.
const WRITER_SHUT: u8 = 2;

/// The agent's stdin, shared by the peer and its reader task (which answers
/// the agent's own requests).
///
/// Every write is bounded: an agent that stops reading fills the pipe buffer,
/// and an unbounded write would then hold the sink's lock forever, taking with
/// it every later write and [`JsonRpcPeer::shutdown`]. The bound covers waiting
/// for the lock as well as the write itself; cancelling the write drops the
/// lock guard, so a stuck writer gives the lock back when its time is up.
///
/// The sink becomes `None` once shutdown has closed it. Closing has to *drop*
/// the `ChildStdin`: on a pipe tokio's `poll_shutdown` is a no-op, so
/// `SinkExt::close` only flushes and the write end stays open until the last
/// handle is gone, and the agent never sees EOF.
struct PeerWriter {
    sink: Mutex<Option<FramedWrite<ChildStdin, LinesCodec>>>,
    /// One of `WRITER_OPEN`, `WRITER_BROKEN`, `WRITER_SHUT`. Checked again
    /// under the lock, so a write queued behind the lock when shutdown starts
    /// never reaches the agent.
    state: AtomicU8,
}

impl PeerWriter {
    fn new(stdin: ChildStdin) -> Self {
        Self {
            sink: Mutex::new(Some(FramedWrite::new(stdin, LinesCodec::new()))),
            state: AtomicU8::new(WRITER_OPEN),
        }
    }

    /// The error a write gets instead of being attempted, if any.
    fn refusal(&self, method: &str) -> Option<PeerError> {
        match self.state.load(Ordering::Acquire) {
            WRITER_OPEN => None,
            WRITER_BROKEN => Some(PeerError::Io(format!(
                "not sending `{method}`: an earlier write to the agent timed out, \
                 so the connection is no longer usable"
            ))),
            _ => Some(PeerError::Closed(method.to_string())),
        }
    }

    /// Write one message line to the agent by `deadline`. A write that misses
    /// it marks the writer broken (the line may be half-sent) and fails with
    /// [`PeerError::Timeout`]; a write after shutdown began fails with
    /// [`PeerError::Closed`].
    async fn write_line(
        &self,
        line: String,
        method: &str,
        deadline: Instant,
        timeout: Duration,
    ) -> Result<(), PeerError> {
        if let Some(error) = self.refusal(method) {
            return Err(error);
        }
        let attempt = async {
            let mut sink = self.sink.lock().await;
            if let Some(error) = self.refusal(method) {
                return Err(error);
            }
            match sink.as_mut() {
                Some(sink) => {
                    sink.send(line).await.map_err(|error| PeerError::Io(error.to_string()))
                }
                None => Err(PeerError::Closed(method.to_string())),
            }
        };
        match tokio::time::timeout_at(deadline, attempt).await {
            Ok(outcome) => outcome,
            Err(_) => {
                // Only an open writer becomes broken: a shutdown in progress
                // keeps its own state.
                let _ = self.state.compare_exchange(
                    WRITER_OPEN,
                    WRITER_BROKEN,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                Err(PeerError::Timeout {
                    method: method.to_string(),
                    timeout,
                })
            }
        }
    }
}

/// A running JSON-RPC peer: the child process and the tasks serving its stdio.
pub struct JsonRpcPeer {
    dialect: Dialect,
    writer: Arc<PeerWriter>,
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
        command: Command,
        dialect: Dialect,
        stderr_log: Option<PathBuf>,
        server_requests: ServerRequestHandler,
    ) -> anyhow::Result<Self> {
        Self::spawn_with_reply_timeout(
            command,
            dialect,
            stderr_log,
            server_requests,
            SERVER_REPLY_WRITE_TIMEOUT,
        )
    }

    /// [`Self::spawn`] with an explicit bound on writing each answer to a
    /// request from the agent (see [`SERVER_REPLY_WRITE_TIMEOUT`]), so a test
    /// can exercise that bound without waiting out the production value.
    fn spawn_with_reply_timeout(
        mut command: Command,
        dialect: Dialect,
        stderr_log: Option<PathBuf>,
        server_requests: ServerRequestHandler,
        reply_timeout: Duration,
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
        let writer = Arc::new(PeerWriter::new(stdin));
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
                            let written = writer
                                .write_line(
                                    reply.to_string(),
                                    method,
                                    Instant::now() + reply_timeout,
                                    reply_timeout,
                                )
                                .await;
                            if let Err(error) = written {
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
    ///
    /// `timeout` bounds the whole exchange: writing the request (an agent
    /// that stopped reading its stdin cannot hold the caller past it) and
    /// waiting for the answer. A write that misses the deadline leaves the
    /// peer unusable, because part of the line may already be on the wire;
    /// every later write fails with [`PeerError::Io`].
    pub async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, PeerError> {
        let deadline = Instant::now() + timeout;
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
        if let Err(error) =
            self.writer.write_line(message.to_string(), method, deadline, timeout).await
        {
            self.pending.lock().await.remove(&id_key(&json!(id)));
            return Err(error);
        }
        match tokio::time::timeout_at(deadline, receiver).await {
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

    /// Send a notification, failing with [`PeerError::Timeout`] (and leaving
    /// the peer unusable, as for [`Self::request`]) if it cannot be written
    /// within `timeout`.
    pub async fn notify(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<(), PeerError> {
        let message = envelope(self.dialect, json!({"method": method, "params": params}));
        self.writer
            .write_line(
                message.to_string(),
                method,
                Instant::now() + timeout,
                timeout,
            )
            .await
    }

    /// Close the agent's stdin, give it `grace` to exit, then kill its process
    /// group: all of it if the agent outlived the grace, and whatever it left
    /// behind if it exited on its own. Returns the agent's exit status.
    ///
    /// The grace bounds everything before the kill, including getting hold of
    /// stdin: a write blocked on an agent that stopped reading holds it, and
    /// killing the group is what releases that write (it fails with `EPIPE`
    /// once the pipe has no reader). No write starts once shutdown has begun.
    pub async fn shutdown(&self, grace: Duration) -> anyhow::Result<Option<ExitStatus>> {
        let deadline = Instant::now() + grace;
        // From here on every write is refused, including any already queued
        // behind the sink's lock (they re-check the state under it).
        let previous = self.writer.state.swap(WRITER_SHUT, Ordering::AcqRel);
        // Closing stdin is the end-of-session signal both protocols honour.
        // Flush what is buffered, then drop the sink: only dropping the
        // `ChildStdin` closes the pipe (see [`PeerWriter`]). The reader task
        // shares the sink, so taking it closes stdin for both. A broken
        // writer may hold half a line, which is dropped rather than flushed.
        let close_stdin = async {
            let sink = self.writer.sink.lock().await.take();
            if let Some(mut sink) = sink {
                if previous != WRITER_BROKEN {
                    let _ = SinkExt::<String>::close(&mut sink).await;
                }
            }
        };
        if tokio::time::timeout_at(deadline, close_stdin).await.is_err() {
            debug!("agent stdin could not be closed within the shutdown grace");
        }
        let mut guard = self.child.lock().await;
        let Some(mut child) = guard.take() else {
            return Ok(None);
        };
        // Captured before waiting: `Child::id` is `None` once it is reaped,
        // and the group still has to be swept after that.
        let group = child.id();
        let status = match tokio::time::timeout_at(deadline, child.wait()).await {
            Ok(status) => status?,
            Err(_) => {
                kill_process_group(group);
                let _ = child.start_kill();
                child.wait().await?
            }
        };
        // The leader exiting on EOF does not end its group: a wrapper's
        // payload, or a helper the agent started (an MCP or LSP server), can
        // outlive it. Sweep whatever is left. This is safe after the reap
        // because POSIX does not reuse a process ID while a process group with
        // that ID still has members
        // (the "Process ID" definition in
        // <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/V1_chap03.html>);
        // an empty group makes this a no-op (`ESRCH`).
        kill_process_group(group);
        if let Some(reader) = self.reader.lock().await.take() {
            reader.abort();
        }
        // If stdin was still held when the grace ran out, its holder has had
        // `EPIPE` since the kill; drop the sink if it is free by now, and
        // otherwise leave it to be dropped with the peer.
        if let Ok(mut sink) = self.writer.sink.try_lock() {
            sink.take();
        }
        Ok(Some(status))
    }
}

impl Drop for JsonRpcPeer {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.child.try_lock() {
            if let Some(child) = guard.as_mut() {
                kill_process_group(child.id());
            }
        }
        if let Ok(mut guard) = self.reader.try_lock() {
            if let Some(reader) = guard.take() {
                reader.abort();
            }
        }
    }
}

/// Signal the child's whole process group (it was started as a group leader,
/// so the group ID is its PID), so a wrapper's payload does not outlive it.
fn kill_process_group(group: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = group.and_then(|pid| libc::pid_t::try_from(pid).ok()) {
        // SAFETY: kill(2) with a negative PID addresses the process group this
        // module created with `process_group(0)`; it has no memory effects.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = group;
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

#[cfg(all(test, unix))]
mod tests {
    //! [`JsonRpcPeer::shutdown`] against real child processes on real pipes.
    //! No mocks: the behaviour under test is what the kernel delivers on the
    //! child's stdin when the peer closes it.

    use std::os::unix::process::ExitStatusExt as _;
    use std::time::Instant;

    use super::*;

    /// A bound for writes the test expects to complete at once.
    const WRITE_BOUND: Duration = Duration::from_secs(10);

    /// Larger than any pipe buffer the kernel gives an unprivileged process
    /// by default (Linux: 64 KiB, raisable to `/proc/sys/fs/pipe-max-size`,
    /// 1 MiB by default; macOS: up to 64 KiB), so writing it to an agent that
    /// does not read cannot complete.
    const OVERSIZED_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;

    /// A stand-in agent that keeps its stdin open and never reads it. `exec`
    /// makes `sleep` the only holder of the pipe's read end, so killing the
    /// group leaves the pipe readerless and a blocked write fails with EPIPE.
    const NEVER_READS: &str = "exec sleep 600";

    fn peer(script: &str) -> JsonRpcPeer {
        let mut command = Command::new("bash");
        command.arg("-c").arg(script);
        JsonRpcPeer::spawn(
            command,
            Dialect::JsonRpc2,
            None,
            refuse_all_server_requests(),
        )
        .expect("spawn the stand-in agent")
    }

    /// Regression: `shutdown` used to "close" stdin through `SinkExt::close`,
    /// which only flushes a tokio `ChildStdin` (its `poll_shutdown` is a no-op
    /// on a pipe), so the write end stayed open, an agent that exits on EOF
    /// never saw it, and every shutdown waited out its whole grace and then
    /// killed the agent.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn shutdown_delivers_eof_and_lets_the_agent_exit_on_its_own() {
        // Exits with a distinctive code only once stdin reaches EOF.
        let peer = peer("while IFS= read -r _; do :; done; exit 7");
        // Prove the pipe works before closing it.
        peer.notify("ping", json!({}), WRITE_BOUND).await.expect("write to the agent");
        let grace = Duration::from_secs(5);
        let started = Instant::now();
        let status = peer.shutdown(grace).await.expect("shutdown").expect("a child to reap");
        let elapsed = started.elapsed();
        assert_eq!(status.signal(), None, "the agent was killed: {status:?}");
        assert_eq!(status.code(), Some(7), "{status:?}");
        assert!(
            elapsed < Duration::from_secs(1),
            "shutdown took {elapsed:?} of its {grace:?} grace: EOF was not delivered"
        );
        // A closed peer refuses to write instead of panicking.
        assert!(matches!(
            peer.notify("late", json!({}), WRITE_BOUND).await,
            Err(PeerError::Closed(_))
        ));
    }

    /// An agent that ignores EOF is killed once the grace runs out.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn shutdown_kills_an_agent_that_outlives_the_grace() {
        let peer = peer("exec 0</dev/null; exec sleep 30");
        let started = Instant::now();
        let status = peer
            .shutdown(Duration::from_millis(200))
            .await
            .expect("shutdown")
            .expect("a child to reap");
        assert_eq!(status.signal(), Some(libc::SIGKILL), "{status:?}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// An agent that exits cleanly on EOF does not take its process group
    /// with it: a helper it started in the background (an MCP or LSP server,
    /// a wrapper's payload) is still running. Shutdown must sweep the group
    /// after reaping the agent, as it did when every shutdown ended in a kill.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn shutdown_sweeps_helpers_left_behind_by_an_agent_that_exits_cleanly() {
        // On its first input line, start a long-lived helper in the agent's
        // group and report the helper's PID; exit 0 at EOF.
        let peer = peer(
            r#"IFS= read -r _
sleep 300 </dev/null >/dev/null 2>&1 &
printf '{"jsonrpc":"2.0","method":"helper","params":{"pid":%d}}\n' "$!"
while IFS= read -r _; do :; done
exit 0"#,
        );
        let mut notifications = peer.subscribe();
        peer.notify("start", json!({}), WRITE_BOUND).await.expect("write to the agent");
        let report = tokio::time::timeout(Duration::from_secs(10), notifications.recv())
            .await
            .expect("the agent reports its helper in time")
            .expect("a notification");
        let helper = report["params"]["pid"]
            .as_i64()
            .and_then(|pid| libc::pid_t::try_from(pid).ok())
            .expect("the helper's PID");
        // SAFETY: kill(2) with signal 0 only checks that the process exists.
        let alive = || unsafe { libc::kill(helper, 0) } == 0;
        assert!(alive(), "the helper should be running before shutdown");

        let status = peer
            .shutdown(Duration::from_secs(5))
            .await
            .expect("shutdown")
            .expect("a child to reap");
        assert_eq!(
            status.code(),
            Some(0),
            "the agent itself exits cleanly: {status:?}"
        );

        // The helper was reparented when the agent exited, so its new parent
        // reaps it; until then `kill(pid, 0)` still finds the zombie.
        let deadline = Instant::now() + Duration::from_secs(10);
        while alive() && !is_zombie(helper) {
            assert!(
                Instant::now() < deadline,
                "the agent's helper {helper} outlived the shutdown"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Regression: a write to an agent that stopped reading its stdin
    /// blocked forever once the pipe buffer filled, so the request hung past
    /// its own timeout while holding stdin's lock. The write must be bounded
    /// by the request's timeout and leave the peer marked unusable.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn request_write_is_bounded_when_the_agent_stops_reading() {
        let peer = peer(NEVER_READS);
        let pid = peer.pid().await.expect("a running agent");
        let timeout = Duration::from_millis(300);
        let started = Instant::now();
        let outcome = peer
            .request(
                "flood",
                json!({ "blob": "x".repeat(OVERSIZED_PAYLOAD_BYTES) }),
                timeout,
            )
            .await;
        let elapsed = started.elapsed();
        assert!(
            matches!(&outcome, Err(PeerError::Timeout { method, .. }) if method == "flood"),
            "{outcome:?}"
        );
        // The regression this guards was a write that blocked *forever*: the
        // test hung until nextest killed it. So the slack over the timeout is
        // generous on purpose -- it separates "bounded" from "unbounded", not
        // 300ms from 400ms. On a runner finishing 22142 tests the same
        // bounded write measured 3.613803712s against a 2.3s bound (run
        // 44300242055, job 134807678854), which is scheduler latency plus a
        // multi-megabyte write, not a regression.
        let slack = Duration::from_secs(10);
        assert!(
            elapsed < timeout + slack,
            "the request took {elapsed:?} against its {timeout:?} timeout plus {slack:?}"
        );
        // Part of the line may be on the wire, so nothing more may follow it.
        assert!(
            matches!(
                peer.notify("after", json!({}), WRITE_BOUND).await,
                Err(PeerError::Io(_))
            ),
            "a write after a timed-out write must be refused"
        );

        let grace = Duration::from_millis(500);
        let started = Instant::now();
        let status = peer.shutdown(grace).await.expect("shutdown").expect("a child to reap");
        assert_eq!(status.signal(), Some(libc::SIGKILL), "{status:?}");
        assert!(
            started.elapsed() < grace + Duration::from_secs(2),
            "shutdown took {:?} against its {grace:?} grace",
            started.elapsed()
        );
        assert_process_gone(pid);
    }

    /// Regression: `shutdown` waited for stdin's lock with no bound, so a
    /// write blocked on a full pipe (here with a deadline far beyond the
    /// test) hung shutdown too. Shutdown must give up on the lock after its
    /// grace, kill the group, and thereby fail the blocked write with EPIPE.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn shutdown_is_bounded_while_a_write_is_blocked_on_a_full_pipe() {
        let peer = Arc::new(peer(NEVER_READS));
        let pid = peer.pid().await.expect("a running agent");
        let long = Duration::from_secs(600);
        let writer = tokio::spawn({
            let peer = peer.clone();
            async move {
                peer.request(
                    "flood",
                    json!({ "blob": "x".repeat(OVERSIZED_PAYLOAD_BYTES) }),
                    long,
                )
                .await
            }
        });
        // The request holds stdin's lock for as long as it writes; the
        // payload guarantees that is until something unblocks it.
        let deadline = Instant::now() + Duration::from_secs(10);
        while peer.writer.sink.try_lock().is_ok() {
            assert!(
                Instant::now() < deadline,
                "the request never started writing"
            );
            tokio::task::yield_now().await;
        }

        let grace = Duration::from_millis(500);
        let started = Instant::now();
        let status = tokio::time::timeout(Duration::from_secs(20), peer.shutdown(grace))
            .await
            .expect("shutdown must not wait on the blocked writer")
            .expect("shutdown")
            .expect("a child to reap");
        let elapsed = started.elapsed();
        assert_eq!(status.signal(), Some(libc::SIGKILL), "{status:?}");
        assert!(
            elapsed < grace + Duration::from_secs(2),
            "shutdown took {elapsed:?} against its {grace:?} grace"
        );
        assert_process_gone(pid);

        // The kill left the pipe without a reader, which ends the write.
        let outcome = tokio::time::timeout(Duration::from_secs(10), writer)
            .await
            .expect("the blocked write ends once the agent is killed")
            .expect("the request task");
        assert!(matches!(outcome, Err(PeerError::Io(_))), "{outcome:?}");
        // And nothing is written after shutdown began.
        assert!(matches!(
            peer.notify("late", json!({}), WRITE_BOUND).await,
            Err(PeerError::Closed(_))
        ));
    }

    /// The reader task answers the agent's requests on the agent's stdin; if
    /// the agent does not read that answer, the reader must not block on it
    /// forever (it would stop reading the agent's output too). Past its bound
    /// the peer is marked unusable.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn reply_to_an_agent_request_is_bounded_when_the_agent_stops_reading() {
        let mut command = Command::new("bash");
        command.arg("-c").arg(
            r#"printf '{"jsonrpc":"2.0","id":"q","method":"ask","params":{}}\n'
exec sleep 600"#,
        );
        // The answer itself overflows the pipe, so writing it blocks.
        let oversized: ServerRequestHandler =
            Arc::new(|_, _| Ok(json!({ "blob": "x".repeat(OVERSIZED_PAYLOAD_BYTES) })));
        let reply_timeout = Duration::from_millis(300);
        let peer = JsonRpcPeer::spawn_with_reply_timeout(
            command,
            Dialect::JsonRpc2,
            None,
            oversized,
            reply_timeout,
        )
        .expect("spawn the stand-in agent");
        let pid = peer.pid().await.expect("a running agent");

        let deadline = Instant::now() + Duration::from_secs(10);
        while peer.writer.state.load(Ordering::Acquire) != WRITER_BROKEN {
            assert!(
                Instant::now() < deadline,
                "the reply write was not bounded by its {reply_timeout:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(matches!(
            peer.notify("after", json!({}), WRITE_BOUND).await,
            Err(PeerError::Io(_))
        ));

        let grace = Duration::from_millis(500);
        let started = Instant::now();
        let status = peer.shutdown(grace).await.expect("shutdown").expect("a child to reap");
        assert_eq!(status.signal(), Some(libc::SIGKILL), "{status:?}");
        assert!(started.elapsed() < grace + Duration::from_secs(2));
        assert_process_gone(pid);
    }

    /// Assert the reaped agent `pid` no longer exists (`kill(pid, 0)` fails
    /// with `ESRCH`). Valid only after `shutdown` reaped it.
    fn assert_process_gone(pid: u32) {
        let pid = libc::pid_t::try_from(pid).expect("a PID");
        // SAFETY: kill(2) with signal 0 only checks that the process exists.
        let exists = unsafe { libc::kill(pid, 0) } == 0;
        assert!(!exists, "the agent {pid} is still running after shutdown");
    }

    /// Whether `pid` is a zombie, read from `/proc` where there is one; other
    /// Unixes fall back to waiting for the reaper.
    fn is_zombie(pid: libc::pid_t) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                // The state follows the parenthesised command name.
                stat.rsplit_once(')')
                    .and_then(|(_, rest)| rest.split_whitespace().next().map(str::to_owned))
            })
            .is_some_and(|state| state == "Z")
    }
}
