// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The serve transport: one long-lived `guiassert serve` speaking NDJSON.
//!
//! GuiAssert spec §8 (<https://github.com/metacraft-labs/GuiAssert/blob/agents/Planned-Work/Desktop-Substrate.md#8-guiassert-serve>):
//!
//! * §8.1 — `serve --stdio` (the daemon is this process's child; its stdin
//!   reaching EOF shuts it down and stops the `owner` sessions it holds) or
//!   `serve --listen unix:<path>` (an existing, owner-only socket).
//! * §8.2 — one JSON object per line, `"v": 1` on every message, and a `ready`
//!   line before the daemon reads anything.
//! * §8.3 — `run` (the CLI argv, plus an optional `stdin` string), `hello`,
//!   `cancel`, `shutdown`.
//! * §8.4 — zero or more `event`s per request with a gap-free `seq`, then
//!   exactly one `result` whose `envelope` is byte-identical to the CLI's line.
//!   `session-state` is the one connection event (`"id": null`, its own
//!   `seq`). Results may arrive out of order; they are matched by `id`.
//!
//! A reader thread owns the daemon's output and files every line under the
//! request it belongs to; callers block on a condition variable for their own
//! request's result. Anything that breaks the stream — a `protocol-error`, a
//! non-JSON line, a `seq` gap, the daemon exiting — leaves the affected
//! requests' outcome **unknown** ([`GuiAssertError::StateUnknown`]): once a
//! request reached the daemon, a broken stream does not say whether it ran.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::contract::{
    CONTRACT_NAME, ContractVersion, HelloData, REQUIRED_CONTRACT_MAJOR, SERVE_PROTOCOL_VERSION,
};
use crate::error::GuiAssertError;
use crate::transport::{RawOutcome, interpret};

/// How long the daemon may take to print its `ready` line.
const READY_TIMEOUT: Duration = Duration::from_secs(15);

/// How long [`ServeConnection::shutdown`] and `Drop` wait for the daemon to
/// finish before killing it.
const EXIT_GRACE: Duration = Duration::from_secs(10);

/// How long a `cancel`, or a non-draining `shutdown`, may take to answer.
/// Both are control requests the daemon answers without running a verb
/// (§8.6–§8.7); a daemon that does not answer in this time is wedged.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(15);

/// The longest message line the reader accepts. Messages carry envelopes,
/// which hold metadata and file paths rather than pixels (§7.5).
const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

/// The daemon's `ready` line (§8.2).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReadyInfo {
    pub pid: i64,
    pub guiassert: String,
    pub contract: ContractVersion,
    /// `stdio` or `unix`.
    pub transport: String,
}

/// One `event` message of a request (or of the connection).
#[derive(Debug, Clone, PartialEq)]
pub struct ServeEvent {
    pub seq: u64,
    /// `progress`, `poll`, `windows-changed`, `frame`, `session-state`, or a
    /// type a later minor adds.
    pub event: String,
    pub data: serde_json::Value,
}

/// The daemon's final `shutdown` line (§8.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShutdownSummary {
    pub cancelled: u64,
    pub sessions_stopped: u64,
}

/// A request that has been sent and awaits its `result`.
#[derive(Debug)]
struct Pending {
    verb: String,
    events: Vec<ServeEvent>,
    next_seq: u64,
    result: Option<RawOutcome>,
    /// Why this request's outcome became unknown.
    broken: Option<String>,
}

impl Pending {
    fn new(verb: &str) -> Self {
        Self {
            verb: verb.to_string(),
            events: Vec::new(),
            next_seq: 0,
            result: None,
            broken: None,
        }
    }
}

#[derive(Debug, Default)]
struct ConnState {
    ready: Option<Result<ReadyInfo, ReadyFailure>>,
    pending: HashMap<String, Pending>,
    /// Why the stream ended, once it has.
    closed: Option<String>,
    connection_events: Vec<ServeEvent>,
    next_connection_seq: u64,
    shutdown: Option<ShutdownSummary>,
}

/// What came instead of a `ready` line.
#[derive(Debug, Clone)]
enum ReadyFailure {
    /// The daemon answered with a CLI envelope (it refused to start).
    Envelope(RawOutcome),
    /// Anything else: a closed stream, garbage, a `ready` of another protocol.
    Other(String),
}

#[derive(Debug, Default)]
struct Shared {
    state: Mutex<ConnState>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, ConnState> {
        // A panicking reader thread must not wedge every caller; the state it
        // leaves is still consistent enough to report "outcome unknown".
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The write half of the connection.
enum Writer {
    Child(ChildStdin),
    #[cfg(unix)]
    Socket(std::os::unix::net::UnixStream),
}

impl Writer {
    fn write_line(&mut self, line: &str) -> std::io::Result<()> {
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        match self {
            Self::Child(stdin) => {
                stdin.write_all(&bytes)?;
                stdin.flush()
            }
            #[cfg(unix)]
            Self::Socket(stream) => {
                stream.write_all(&bytes)?;
                stream.flush()
            }
        }
    }

    /// Close the write half: EOF tells a `--stdio` daemon to shut down, and a
    /// socket daemon that this connection is gone.
    fn close(self) {
        match self {
            Self::Child(stdin) => drop(stdin),
            #[cfg(unix)]
            Self::Socket(stream) => {
                // Both halves: the reader thread then sees end-of-stream at
                // once instead of waiting for the daemon to notice.
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        }
    }
}

/// One connection to a `guiassert serve` daemon.
pub struct ServeConnection {
    shared: Arc<Shared>,
    writer: Mutex<Option<Writer>>,
    child: Mutex<Option<Child>>,
    reader: Mutex<Option<JoinHandle<()>>>,
    ready: ReadyInfo,
    next_id: AtomicU64,
    /// The binary (or socket) named in errors.
    label: String,
}

impl std::fmt::Debug for ServeConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServeConnection")
            .field("label", &self.label)
            .field("ready", &self.ready)
            .finish_non_exhaustive()
    }
}

/// How to reach the daemon.
#[derive(Debug, Clone)]
pub(crate) enum ServeEndpoint {
    /// Spawn `<binary> --contract 1 [--state-dir D] serve --stdio`.
    Spawn {
        binary: PathBuf,
        state_dir: Option<PathBuf>,
        child_env: Vec<(OsString, OsString)>,
    },
    /// Connect to `guiassert serve --listen unix:<path>`.
    Socket(PathBuf),
}

impl ServeConnection {
    /// Start (or connect to) the daemon, read its `ready` line, and complete
    /// the `hello` handshake for contract major 1.
    ///
    /// Errors: the daemon cannot be started or reached →
    /// [`GuiAssertError::CapabilityUnavailable`] naming `guiassert serve`
    /// (nothing ran); a `ready` line or `hello` answer for another major →
    /// [`GuiAssertError::ContractMismatch`], after the daemon is stopped.
    pub(crate) fn open(endpoint: &ServeEndpoint) -> Result<Arc<Self>, GuiAssertError> {
        let (writer, output, child, label): (Writer, Box<dyn Read + Send>, Option<Child>, String) =
            match endpoint {
                ServeEndpoint::Spawn {
                    binary,
                    state_dir,
                    child_env,
                } => {
                    let mut command = Command::new(binary);
                    command.arg("--contract").arg(REQUIRED_CONTRACT_MAJOR.to_string());
                    if let Some(dir) = state_dir {
                        command.arg("--state-dir").arg(dir);
                    }
                    command
                        .arg("serve")
                        .arg("--stdio")
                        .envs(child_env.iter().map(|(k, v)| (k, v)))
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        // Diagnostics are not part of the contract (§8.1), and
                        // GuiAssert keeps captured content out of them (C15);
                        // nothing here reads them.
                        .stderr(Stdio::null());
                    let mut child = command.spawn().map_err(|e| spawn_failed(binary, &e))?;
                    let stdin = child.stdin.take().expect("piped stdin");
                    let stdout = child.stdout.take().expect("piped stdout");
                    (
                        Writer::Child(stdin),
                        Box::new(stdout),
                        Some(child),
                        binary.display().to_string(),
                    )
                }
                ServeEndpoint::Socket(path) => {
                    let (writer, output) = connect_socket(path)?;
                    (writer, output, None, format!("unix:{}", path.display()))
                }
            };

        let shared = Arc::new(Shared::default());
        let reader = {
            let shared = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("guiassert-serve-reader".to_string())
                .spawn(move || read_loop(output, &shared))
                .map_err(|e| unavailable(Path::new(&label), &e.to_string()))?
        };

        let ready = wait_ready(&shared, &label);
        let mut partial = PartialConnection {
            shared,
            writer: Some(writer),
            child,
            reader: Some(reader),
        };
        let ready = match ready {
            Ok(ready) => ready,
            Err(error) => {
                partial.abandon();
                return Err(error);
            }
        };
        let connection = Arc::new(partial.finish(ready, label));
        connection.hello()?;
        Ok(connection)
    }

    /// The daemon's `ready` line.
    pub fn ready(&self) -> &ReadyInfo {
        &self.ready
    }

    /// Whether the stream is still open (a closed one is restarted by the
    /// client for the next request; the lost request is not replayed).
    pub fn is_alive(&self) -> bool {
        self.shared.lock().closed.is_none()
    }

    /// `hello` with `contract: [1]`; `accepted: false` stops the daemon.
    fn hello(&self) -> Result<(), GuiAssertError> {
        let id = self.fresh_id("hello");
        let request = serde_json::json!({
            "v": SERVE_PROTOCOL_VERSION,
            "id": id,
            "op": "hello",
            "contract": [REQUIRED_CONTRACT_MAJOR],
        });
        let outcome = self
            .send(&id, "hello", &request)
            .and_then(|()| self.wait(&id, Some(Instant::now() + READY_TIMEOUT)));
        let data = match outcome.and_then(|(raw, _)| interpret("hello", raw, &self.label)) {
            Ok(data) => data,
            Err(error) => {
                self.terminate();
                return Err(error);
            }
        };
        let hello: HelloData = match serde_json::from_value(data) {
            Ok(hello) => hello,
            Err(e) => {
                self.terminate();
                return Err(GuiAssertError::Internal {
                    verb: "hello".to_string(),
                    message: format!("the hello answer does not match the contract: {e}"),
                });
            }
        };
        if !hello.accepted || hello.contract.major != REQUIRED_CONTRACT_MAJOR {
            self.terminate();
            return Err(GuiAssertError::ContractMismatch {
                required_major: REQUIRED_CONTRACT_MAJOR,
                binary: self.label.clone(),
                offered: Some(format!("major {}", hello.contract.major)),
                message: "the daemon did not accept contract major 1 in hello".to_string(),
            });
        }
        Ok(())
    }

    fn fresh_id(&self, prefix: &str) -> String {
        format!("{prefix}-{}", self.next_id.fetch_add(1, Ordering::Relaxed))
    }

    /// Send a `run` request and return its id without waiting.
    pub(crate) fn submit(
        &self,
        verb: &str,
        argv: &[String],
        stdin: Option<&str>,
    ) -> Result<String, GuiAssertError> {
        let id = self.fresh_id("r");
        let mut request = serde_json::json!({
            "v": SERVE_PROTOCOL_VERSION,
            "id": id,
            "op": "run",
            "argv": argv,
        });
        if let Some(text) = stdin {
            request["stdin"] = serde_json::Value::String(text.to_string());
        }
        self.send(&id, verb, &request)?;
        Ok(id)
    }

    /// Ask the daemon to cancel request `target` (§8.6) and return the
    /// `cancel` result's `state` (`cancelled` or `already-finished`).
    pub(crate) fn cancel(&self, target: &str) -> Result<String, GuiAssertError> {
        let id = self.fresh_id("c");
        let request = serde_json::json!({
            "v": SERVE_PROTOCOL_VERSION,
            "id": id,
            "op": "cancel",
            "target": target,
        });
        self.send(&id, "cancel", &request)?;
        let (raw, _) = self.wait(&id, Some(Instant::now() + CONTROL_TIMEOUT))?;
        let data = interpret("cancel", raw, &self.label)?;
        let cancel: crate::contract::CancelData =
            serde_json::from_value(data).map_err(|e| GuiAssertError::Internal {
                verb: "cancel".to_string(),
                message: format!("the cancel answer does not match the contract: {e}"),
            })?;
        Ok(cancel.state)
    }

    /// `shutdown` (§8.7): stop accepting requests, cancel (or, with `drain`,
    /// finish) the in-flight ones, stop this connection's `owner` sessions, and
    /// wait for the daemon's `shutdown` line and exit.
    pub(crate) fn shutdown(&self, drain: bool) -> Result<ShutdownSummary, GuiAssertError> {
        let id = self.fresh_id("s");
        let request = serde_json::json!({
            "v": SERVE_PROTOCOL_VERSION,
            "id": id,
            "op": "shutdown",
            "drain": drain,
        });
        self.send(&id, "shutdown", &request)?;
        // With `drain` the answer waits for the in-flight verbs, which have
        // their own deadlines; without it the daemon answers promptly. Either
        // way a failure here still stops the daemon (`terminate`), so nothing
        // is left running.
        let deadline = (!drain).then(|| Instant::now() + CONTROL_TIMEOUT);
        let answered = self
            .wait(&id, deadline)
            .and_then(|(raw, _)| interpret("shutdown", raw, &self.label));
        if let Err(error) = answered {
            self.terminate();
            return Err(error);
        }

        let deadline = Instant::now() + EXIT_GRACE;
        let mut state = self.shared.lock();
        while state.shutdown.is_none() && state.closed.is_none() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = self
                .shared
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        let summary = state.shutdown;
        drop(state);
        self.terminate();
        summary.ok_or_else(|| GuiAssertError::StateUnknown {
            verb: "shutdown".to_string(),
            message: "the daemon ended without its shutdown line".to_string(),
        })
    }

    /// Connection events (`session-state` for this connection's `owner`
    /// sessions) received so far, in `seq` order.
    pub fn connection_events(&self) -> Vec<ServeEvent> {
        self.shared.lock().connection_events.clone()
    }

    fn send(
        &self,
        id: &str,
        verb: &str,
        request: &serde_json::Value,
    ) -> Result<(), GuiAssertError> {
        {
            let mut state = self.shared.lock();
            if let Some(why) = &state.closed {
                // Nothing was written, so nothing ran: the daemon is gone.
                return Err(GuiAssertError::CapabilityUnavailable {
                    verb: verb.to_string(),
                    feature: Some("guiassert serve".to_string()),
                    reason: Some("daemon-gone".to_string()),
                    message: format!("the guiassert serve connection is closed: {why}"),
                    remedy: None,
                });
            }
            state.pending.insert(id.to_string(), Pending::new(verb));
        }
        let line = request.to_string();
        let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let result = match writer.as_mut() {
            Some(w) => w.write_line(&line),
            None => Err(std::io::Error::other("the connection was closed")),
        };
        drop(writer);
        if let Err(e) = result {
            self.shared.lock().pending.remove(id);
            // A failed write may still have delivered part of the line.
            return Err(GuiAssertError::StateUnknown {
                verb: verb.to_string(),
                message: format!("writing the request to guiassert serve failed: {e}"),
            });
        }
        Ok(())
    }

    /// Wait for request `id`'s `result`, or until `deadline`.
    pub(crate) fn wait(
        &self,
        id: &str,
        deadline: Option<Instant>,
    ) -> Result<(RawOutcome, Vec<ServeEvent>), GuiAssertError> {
        let mut state = self.shared.lock();
        loop {
            let Some(slot) = state.pending.get_mut(id) else {
                return Err(GuiAssertError::Internal {
                    verb: String::new(),
                    message: format!("no in-flight request `{id}`"),
                });
            };
            if let Some(outcome) = slot.result.take() {
                let slot = state.pending.remove(id).expect("slot present");
                return Ok((outcome, slot.events));
            }
            if let Some(why) = slot.broken.take() {
                let slot = state.pending.remove(id).expect("slot present");
                return Err(GuiAssertError::StateUnknown {
                    verb: slot.verb,
                    message: why,
                });
            }
            if let Some(why) = state.closed.clone() {
                let slot = state.pending.remove(id).expect("slot present");
                return Err(GuiAssertError::StateUnknown {
                    verb: slot.verb,
                    message: format!("the stream ended before the result: {why}"),
                });
            }
            state = match deadline {
                None => self.shared.changed.wait(state).unwrap_or_else(|e| e.into_inner()),
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        let slot = state.pending.remove(id).expect("slot present");
                        return Err(GuiAssertError::StateUnknown {
                            verb: slot.verb,
                            message: "no result before the client deadline".to_string(),
                        });
                    }
                    self.shared
                        .changed
                        .wait_timeout(state, left)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
            };
        }
    }

    /// Close the write half, wait (bounded) for the daemon to exit, kill it if
    /// it does not, and join the reader.
    fn terminate(&self) {
        if let Some(writer) = self.writer.lock().unwrap_or_else(|e| e.into_inner()).take() {
            writer.close();
        }
        if let Some(mut child) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            reap(&mut child);
        }
        if let Some(reader) = self.reader.lock().unwrap_or_else(|e| e.into_inner()).take() {
            // The child exited (closing its stdout) or the socket was shut
            // down, so the reader normally reaches end-of-stream at once. A
            // grandchild that inherited the pipe could keep it open; the
            // join is therefore bounded and the thread is left to finish on
            // its own rather than wedging the caller.
            join_bounded(reader);
        }
    }
}

fn join_bounded(reader: JoinHandle<()>) {
    let deadline = Instant::now() + EXIT_GRACE;
    while !reader.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    if reader.is_finished() {
        let _ = reader.join();
    }
}

impl Drop for ServeConnection {
    /// Closing stdin is the documented way to end a `--stdio` daemon (§8.7):
    /// it cancels in-flight requests and stops the `owner` sessions it holds.
    fn drop(&mut self) {
        self.terminate();
    }
}

/// The pieces of a connection before its `ready` line has been read.
struct PartialConnection {
    shared: Arc<Shared>,
    writer: Option<Writer>,
    child: Option<Child>,
    reader: Option<JoinHandle<()>>,
}

impl PartialConnection {
    fn abandon(&mut self) {
        if let Some(writer) = self.writer.take() {
            writer.close();
        }
        if let Some(mut child) = self.child.take() {
            reap(&mut child);
        }
        if let Some(reader) = self.reader.take() {
            join_bounded(reader);
        }
    }

    fn finish(mut self, ready: ReadyInfo, label: String) -> ServeConnection {
        ServeConnection {
            shared: Arc::clone(&self.shared),
            writer: Mutex::new(self.writer.take()),
            child: Mutex::new(self.child.take()),
            reader: Mutex::new(self.reader.take()),
            ready,
            next_id: AtomicU64::new(0),
            label,
        }
    }
}

fn reap(child: &mut Child) {
    let deadline = Instant::now() + EXIT_GRACE;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
}

/// The daemon could not be spawned: a missing or non-executable binary names
/// the same fix as on the CLI transport
/// ([`crate::config::missing_binary_remedy`]); any other failure is the
/// generic [`unavailable`].
fn spawn_failed(binary: &Path, error: &std::io::Error) -> GuiAssertError {
    match error.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => {
            GuiAssertError::CapabilityUnavailable {
                verb: "serve".to_string(),
                feature: Some("guiassert serve".to_string()),
                reason: Some("missing-binary".to_string()),
                message: format!(
                    "the GuiAssert binary `{}` is missing or not executable ({error})",
                    binary.display()
                ),
                remedy: Some(crate::config::missing_binary_remedy().into()),
            }
        }
        _ => unavailable(binary, &error.to_string()),
    }
}

fn unavailable(what: &Path, why: &str) -> GuiAssertError {
    GuiAssertError::CapabilityUnavailable {
        verb: "serve".to_string(),
        feature: Some("guiassert serve".to_string()),
        reason: Some("daemon-unavailable".to_string()),
        message: format!(
            "guiassert serve could not be started or reached ({}): {why}",
            what.display()
        ),
        remedy: Some(
            format!(
                "check {} / {}, or use the cli transport",
                crate::config::BIN_ENV,
                crate::config::SOCKET_ENV
            )
            .into(),
        ),
    }
}

#[cfg(unix)]
fn connect_socket(path: &Path) -> Result<(Writer, Box<dyn Read + Send>), GuiAssertError> {
    let stream = std::os::unix::net::UnixStream::connect(path)
        .map_err(|e| unavailable(path, &e.to_string()))?;
    let read_half = stream.try_clone().map_err(|e| unavailable(path, &e.to_string()))?;
    Ok((Writer::Socket(stream), Box::new(read_half)))
}

#[cfg(not(unix))]
fn connect_socket(path: &Path) -> Result<(Writer, Box<dyn Read + Send>), GuiAssertError> {
    Err(unavailable(
        path,
        "the Unix-socket transport is not built on this platform",
    ))
}

fn wait_ready(shared: &Shared, label: &str) -> Result<ReadyInfo, GuiAssertError> {
    let deadline = Instant::now() + READY_TIMEOUT;
    let mut state = shared.lock();
    while state.ready.is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(unavailable(Path::new(label), "no ready line"));
        }
        state = shared.changed.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
    }
    match state.ready.clone().expect("ready is set") {
        Ok(ready) => {
            if ready.contract.name != CONTRACT_NAME
                || ready.contract.major != REQUIRED_CONTRACT_MAJOR
            {
                return Err(GuiAssertError::ContractMismatch {
                    required_major: REQUIRED_CONTRACT_MAJOR,
                    binary: label.to_string(),
                    offered: Some(format!(
                        "{} major {}",
                        ready.contract.name, ready.contract.major
                    )),
                    message: "the daemon's ready line names another contract".to_string(),
                });
            }
            Ok(ready)
        }
        Err(ReadyFailure::Envelope(raw)) => {
            // The daemon refused to start and said why, as a CLI envelope.
            // `contract-unsupported` stays a contract mismatch; anything
            // else means the daemon could not be started.
            match interpret("serve", raw, label) {
                Err(e @ GuiAssertError::ContractMismatch { .. }) => Err(e),
                Err(e) => Err(unavailable(Path::new(label), &e.to_string())),
                Ok(_) => Err(unavailable(
                    Path::new(label),
                    "an ok envelope instead of ready",
                )),
            }
        }
        Err(ReadyFailure::Other(why)) => Err(unavailable(Path::new(label), &why)),
    }
}

/// The reader thread: file every line the daemon writes.
fn read_loop(output: Box<dyn Read + Send>, shared: &Shared) {
    let mut lines = BufReader::new(output);
    let mut buf = String::new();
    loop {
        buf.clear();
        // Bounded: a daemon that never ends a line cannot grow this buffer
        // without limit. A line longer than the bound ends the stream (every
        // pending outcome becomes unknown) rather than being parsed in part.
        let limit = MAX_MESSAGE_BYTES as u64 + 1;
        let end = match (&mut lines).take(limit).read_line(&mut buf) {
            Ok(0) => Some("the daemon closed its output".to_string()),
            Ok(n) if n as u64 == limit && !buf.ends_with('\n') => Some(format!(
                "the daemon wrote a line longer than {MAX_MESSAGE_BYTES} bytes"
            )),
            Ok(_) => None,
            Err(e) => Some(format!("reading the daemon's output failed: {e}")),
        };
        let mut state = shared.lock();
        if let Some(why) = end {
            if state.ready.is_none() {
                state.ready = Some(Err(ReadyFailure::Other(why.clone())));
            }
            state.closed = Some(why);
            drop(state);
            shared.changed.notify_all();
            return;
        }
        handle_line(&mut state, buf.trim_end_matches(['\n', '\r']));
        drop(state);
        shared.changed.notify_all();
    }
}

fn break_all(state: &mut ConnState, why: &str) {
    for slot in state.pending.values_mut() {
        if slot.result.is_none() && slot.broken.is_none() {
            slot.broken = Some(why.to_string());
        }
    }
}

fn handle_line(state: &mut ConnState, line: &str) {
    let message: serde_json::Value = match serde_json::from_str(line) {
        Ok(serde_json::Value::Object(map)) => serde_json::Value::Object(map),
        _ => {
            if state.ready.is_none() {
                state.ready = Some(Err(ReadyFailure::Other(format!(
                    "the first line is not a JSON object: {}",
                    truncate(line)
                ))));
            } else {
                break_all(state, "the daemon wrote a line that is not a JSON object");
            }
            return;
        }
    };

    if state.ready.is_none() {
        state.ready = Some(first_line(message));
        return;
    }

    if message.get("v").and_then(serde_json::Value::as_u64) != Some(SERVE_PROTOCOL_VERSION) {
        break_all(state, "the daemon wrote a message without \"v\": 1");
        return;
    }
    let id = message.get("id").and_then(serde_json::Value::as_str).map(str::to_string);
    match message.get("type").and_then(serde_json::Value::as_str) {
        Some("result") => {
            let (Some(id), Some(exit)) =
                (id, message.get("exit").and_then(serde_json::Value::as_i64))
            else {
                break_all(state, "a result without an id or exit code");
                return;
            };
            let envelope = message.get("envelope").cloned().unwrap_or(serde_json::Value::Null);
            if let Some(slot) = state.pending.get_mut(&id) {
                slot.result = Some(RawOutcome { exit, envelope });
            }
        }
        Some("event") => {
            let seq = message.get("seq").and_then(serde_json::Value::as_u64);
            let event = ServeEvent {
                seq: seq.unwrap_or(u64::MAX),
                event: message
                    .get("event")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                data: message.get("data").cloned().unwrap_or(serde_json::Value::Null),
            };
            match id {
                None => {
                    // The connection's own sequence (`session-state`).
                    if seq != Some(state.next_connection_seq) {
                        break_all(state, "a gap in the connection event sequence");
                        return;
                    }
                    state.next_connection_seq += 1;
                    state.connection_events.push(event);
                }
                Some(id) => {
                    if let Some(slot) = state.pending.get_mut(&id) {
                        if seq != Some(slot.next_seq) {
                            slot.broken = Some(format!(
                                "a gap in the event sequence (expected {}, got {seq:?})",
                                slot.next_seq
                            ));
                            return;
                        }
                        slot.next_seq += 1;
                        slot.events.push(event);
                    }
                }
            }
        }
        Some("protocol-error") => {
            let message_text = message
                .pointer("/error/message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("protocol error")
                .to_string();
            // A protocol error names the offending request in
            // `error.details.id` when it can; otherwise every pending
            // request's outcome is unknown.
            let target = message
                .pointer("/error/details/id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
                .or(id);
            let why = format!("guiassert serve reported a protocol error: {message_text}");
            match target.and_then(|t| state.pending.get_mut(&t)) {
                Some(slot) => slot.broken = Some(why),
                None => break_all(state, &why),
            }
        }
        Some("shutdown") => {
            if let Some(data) = message.get("data") {
                state.shutdown = serde_json::from_value(data.clone()).ok();
            }
        }
        // Unknown message types are a later minor's additions: ignored.
        _ => {}
    }
}

fn first_line(message: serde_json::Value) -> Result<ReadyInfo, ReadyFailure> {
    if message.get("type").and_then(serde_json::Value::as_str) == Some("ready") {
        if message.get("v").and_then(serde_json::Value::as_u64) != Some(SERVE_PROTOCOL_VERSION) {
            return Err(ReadyFailure::Other(
                "the ready line is not serve protocol v1".to_string(),
            ));
        }
        return serde_json::from_value(message.get("data").cloned().unwrap_or_default())
            .map_err(|e| ReadyFailure::Other(format!("the ready line does not parse: {e}")));
    }
    if message.get("ok").is_some() {
        // A refusal to start is a CLI envelope; its code is its exit code.
        let exit = message.pointer("/error/code").and_then(serde_json::Value::as_i64).unwrap_or(1);
        return Err(ReadyFailure::Envelope(RawOutcome {
            exit,
            envelope: message,
        }));
    }
    Err(ReadyFailure::Other(
        "the first line is not a ready line".to_string(),
    ))
}

fn truncate(line: &str) -> String {
    line.chars().take(200).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready_state() -> ConnState {
        ConnState {
            ready: Some(Ok(ReadyInfo {
                pid: 1,
                guiassert: "0".into(),
                contract: ContractVersion {
                    name: CONTRACT_NAME.into(),
                    major: 1,
                    minor: 0,
                },
                transport: "stdio".into(),
            })),
            ..ConnState::default()
        }
    }

    #[test]
    fn results_are_matched_by_id_in_any_order() {
        let mut state = ready_state();
        state.pending.insert("a".into(), Pending::new("click"));
        state.pending.insert("b".into(), Pending::new("tree"));
        handle_line(
            &mut state,
            r#"{"v":1,"id":"b","type":"result","exit":0,"envelope":{"ok":true,"verb":"tree","data":{}}}"#,
        );
        assert!(state.pending["b"].result.is_some());
        assert!(state.pending["a"].result.is_none());
    }

    #[test]
    fn an_event_sequence_gap_makes_the_outcome_unknown() {
        let mut state = ready_state();
        state.pending.insert("r".into(), Pending::new("record"));
        handle_line(
            &mut state,
            r#"{"v":1,"id":"r","type":"event","seq":0,"event":"progress","data":{}}"#,
        );
        assert_eq!(state.pending["r"].events.len(), 1);
        handle_line(
            &mut state,
            r#"{"v":1,"id":"r","type":"event","seq":2,"event":"progress","data":{}}"#,
        );
        assert!(state.pending["r"].broken.is_some());
    }

    #[test]
    fn a_protocol_error_breaks_the_named_request_or_all() {
        let mut state = ready_state();
        state.pending.insert("x".into(), Pending::new("click"));
        state.pending.insert("y".into(), Pending::new("tree"));
        handle_line(
            &mut state,
            r#"{"v":1,"id":null,"type":"protocol-error","error":{"code":2,"kind":"bad-args","message":"m","reason":"invalid-value","remedy":null,"details":{"id":"x"}}}"#,
        );
        assert!(state.pending["x"].broken.is_some());
        assert!(state.pending["y"].broken.is_none());
        handle_line(
            &mut state,
            r#"{"v":1,"id":null,"type":"protocol-error","error":{"code":2,"kind":"bad-args","message":"m"}}"#,
        );
        assert!(state.pending["y"].broken.is_some());
    }

    #[test]
    fn unknown_message_types_are_ignored_and_garbage_breaks() {
        let mut state = ready_state();
        state.pending.insert("x".into(), Pending::new("click"));
        handle_line(
            &mut state,
            r#"{"v":1,"id":"x","type":"added-in-1.9","data":{}}"#,
        );
        assert!(state.pending["x"].broken.is_none());
        handle_line(&mut state, "not json");
        assert!(state.pending["x"].broken.is_some());
    }

    #[test]
    fn connection_events_keep_their_own_sequence() {
        let mut state = ready_state();
        handle_line(
            &mut state,
            r#"{"v":1,"id":null,"type":"event","seq":0,"event":"session-state","data":{"session":{}}}"#,
        );
        handle_line(
            &mut state,
            r#"{"v":1,"id":null,"type":"event","seq":1,"event":"session-state","data":{"session":{}}}"#,
        );
        assert_eq!(state.connection_events.len(), 2);
    }

    #[test]
    fn the_first_line_must_be_ready_for_this_protocol() {
        let ok = first_line(serde_json::json!({
            "v": 1, "type": "ready",
            "data": {"pid": 7, "guiassert": "0.1.0",
                     "contract": {"name": "guiassert-desktop", "major": 1, "minor": 3},
                     "transport": "stdio"}
        }));
        assert_eq!(ok.unwrap().contract.minor, 3);
        assert!(matches!(
            first_line(serde_json::json!({"ok": false, "verb": "serve",
                "error": {"code": 2, "kind": "bad-args", "message": "m",
                          "reason": "contract-unsupported", "remedy": null, "details": null}})),
            Err(ReadyFailure::Envelope(RawOutcome { exit: 2, .. }))
        ));
        assert!(first_line(serde_json::json!({"v": 2, "type": "ready", "data": {}})).is_err());
    }
}
