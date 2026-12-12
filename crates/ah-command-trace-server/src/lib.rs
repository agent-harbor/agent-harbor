// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Command Trace Server — Tokio-based server for command trace protocol
//!
//! This crate provides a simple, high-level API for running a command trace server
//! that communicates with command trace shims over platform IPC (Unix sockets on Unix,
//! named pipes on Windows) using the
//! SSZ-based protocol defined in `ah-command-trace-proto`.
//!
//! # Example
//!
//! ```no_run
//! use ah_command_trace_server::CommandTraceServer;
//! use tempfile::TempDir;
//! use tokio::sync::oneshot;
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let temp_dir = TempDir::new()?;
//!     let socket_path = temp_dir.path().join("trace.sock");
//!
//!     let mut server = CommandTraceServer::new(socket_path);
//!     let (_shutdown_tx, shutdown_rx) = oneshot::channel();
//!
//!     // Start the server and handle messages
//!     server.run(|request| async move {
//!         // Handle incoming requests here
//!         match request {
//!             ah_command_trace_proto::Request::Handshake(msg) => {
//!                 Some(ah_command_trace_proto::Response::Handshake(
//!                     ah_command_trace_proto::HandshakeResponse {
//!                         success: true,
//!                         error_message: None,
//!                     }
//!                 ))
//!             }
//!             _ => None,
//!         }
//!     }, shutdown_rx).await?;
//!
//!     Ok(())
//! }
//! ```

use ah_cmdtrace_allowlist::{Allowlist, AllowlistEntry};
use ah_command_trace_proto::{
    AllowlistInsertResponse, AllowlistMatchConsumeResponse, ExecCheckResponse, HandshakeResponse,
    Request, Response, decode_ssz, encode_ssz,
};
use ah_ipc::IpcListener as PlatformListener;
use futures::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, oneshot};
use tracing::{debug, error, info, warn};

// Anti-halting subsystem for hang detection and diagnosis
pub mod anti_halting;
/// Public-telemetry-badge attribution of the commits and pull/merge requests
/// the session's traced processes create. @spec specs/Public-Telemetry-Badges.md
pub mod badge_attribution;
/// The connection slots every server in a process shares, sized from the
/// open-file limit (SEC-640).
pub mod connection_pool;
/// The exec-time veto's removal policy: versioned data judged over resolved
/// paths. @spec specs/Agent-Safety-Prompts.md § "The destructive class and
/// the policy"
pub mod exec_policy;
pub use anti_halting::{AgentFeedback, AntiHaltingConfig, AntiHaltingMonitor};
pub use badge_attribution::{AttributionJob, BadgeAttributionObserver};
pub use connection_pool::ConnectionPool;
pub use exec_policy::{
    Criticality, ExecDecision, REMOVAL_POLICY_VERSION, RemovalPolicy, handle_exec_check_request,
};

/// Errors that can occur when running the command trace server
#[derive(Error, Debug)]
pub enum ServerError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("SSZ decode error")]
    SszDecode,

    #[error("Server shutdown requested")]
    Shutdown,

    /// A client declared a frame longer than any client sends (see
    /// [`MAX_FRAME_BYTES`]). The connection is closed without reading the
    /// body or allocating for it. A frame over the cap that a client could
    /// have sent is discarded instead, and is not an error.
    #[error("request frame of {declared} bytes is longer than any client sends ({max} bytes)")]
    FrameTooLarge {
        /// The length the client's 4-byte prefix declared.
        declared: usize,
        /// The longest frame a client can send.
        max: usize,
    },

    /// A frame whose first byte had arrived was not complete within
    /// [`ServerLimits::frame_read_timeout`].
    #[error("request frame not complete within {0:?} of its first byte")]
    FrameTimeout(Duration),

    /// The listener failed in a way no later `accept` recovers from (see
    /// [`is_transient_accept_error`]): its descriptor is gone or is not a
    /// listening stream socket. The server stops instead of retrying, and
    /// its session's connections close with it, so the session's command
    /// tracing ends and its exec checks fail closed: a client that cannot
    /// reach the server denies.
    #[error(
        "the command trace server's listener at {} failed and cannot accept again, so the \
         server stopped and its session's exec checks now fail closed: {source}",
        .socket.display()
    )]
    ListenerFailed {
        /// The socket the listener was bound to.
        socket: std::path::PathBuf,
        /// What `accept` failed with.
        #[source]
        source: std::io::Error,
    },
}

// cspell:ignore bprm argmax ECONNABORTED ENOTSOCK
/// The longest request frame this server buffers: 16 MiB of SSZ body, the
/// 4-byte length prefix not counted.
///
/// The length is the client's to declare, so it is checked against this cap
/// (and against the session's [`MAX_BUFFERED_FRAME_BYTES`]) **before** a byte
/// of the body is read or a buffer is allocated for it, and an accepted body
/// is then read in reads of at most [`FRAME_READ_CHUNK_BYTES`] into a buffer
/// that grows with what has arrived: never one allocation of the declared
/// length up front.
///
/// Why 16 MiB. The longest request with a legitimate source is a
/// `CommandStart`, which carries the traced process's argv **and its whole
/// environment** (`ah-command-trace-shim`'s `send_command_start`; about
/// 190 KB in a Nix development shell, see the client's
/// `DEFAULT_SEND_BUFFER_BYTES`), and next to it an `ExecCheck` with the argv.
/// Both are bounded by what `execve(2)` accepts. Linux refuses an exec whose
/// argument and environment strings, with their pointers, exceed
/// `min(RLIMIT_STACK / 4, 3/4 of _STK_LIM)`: 2 MiB at the default 8 MiB
/// stack and 6 MiB at most (`bprm_stack_limits` in `fs/exec.c`,
/// <https://github.com/torvalds/linux/blob/master/fs/exec.c>). macOS'
/// `kern.argmax` is 1 MiB, and a Windows command line is at most 32,767
/// UTF-16 units. SSZ spends no more per string than the kernel does (a
/// 4-byte offset against an 8-byte pointer plus a NUL), so the longest
/// request an exec can produce is a little over 6 MiB. 16 MiB is that with
/// more than 2x headroom, and is the bound the task-manager wire already uses
/// for its frames (`ah_core::task_manager_wire::MAX_TASK_MANAGER_FRAME_BYTES`).
///
/// The one request no exec limit bounds is a `CommandChunk`: the shim sends
/// the bytes of one hooked `write(2)` whole, and nothing splits them, so a
/// single write of more than 16 MiB to a traced stdout or stderr declares a
/// longer frame. Such a frame is **discarded**, not refused by closing the
/// connection: its body is read through a fixed-size buffer and dropped
/// (within [`FRAME_READ_TIMEOUT`]), and the connection stays in step for the
/// next frame. The shim writes with a plain `write(2)` and does not suppress
/// `SIGPIPE`, so closing the connection under a writer would kill a traced
/// program that does not ignore `SIGPIPE`, and would silently end tracing for
/// that thread; dropping the frame costs that one chunk of trace. Only a
/// declared length that no client can send, longer than any single
/// `write(2)` Linux or macOS performs, closes the connection at once (see
/// [`ServerError::FrameTooLarge`]); `0xFFFF_FFFF` is one.
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// The longest `CommandStart` or `ExecCheck` frame a server reads: 8 MiB.
///
/// These two requests carry an exec's arguments (and a start its
/// environment) as lists of strings, and decode to many times their frame:
/// SSZ spends 4 bytes on a string's offset, and a decoded string is a 24-byte
/// `Vec` and a heap buffer of at least 32 bytes, so a list of one-byte
/// strings decodes to about 11 times its frame. What decoding holds is drawn
/// from the session's budget before decoding starts (see [`read_request`]);
/// this cap is the second bound, on the frame itself, judged from its first
/// byte (which request it is) before the rest of its body is read. A longer
/// start or check is discarded like a frame over [`MAX_FRAME_BYTES`].
///
/// Sized from the longest exec there can be. Linux counts an exec's argument
/// and environment strings, their NULs and their pointers against a quarter
/// of the stack limit, and never more than 6 MiB (`bprm_stack_limits` in
/// [`fs/exec.c`](https://github.com/torvalds/linux/blob/master/fs/exec.c));
/// SSZ spends 4 bytes per string where the kernel counts 9, so no start or
/// check of an exec the kernel ran is longer than what it counted. Measured
/// on Linux 6.18 with an unlimited stack limit: the longest exec accepted
/// carried 47 arguments of 128 KiB, 5.875 MiB, and a 48th was refused with
/// `E2BIG`; its arguments encode to 5.875 MiB. macOS admits 1 MiB
/// (`ARG_MAX`). 8 MiB is a third over the longest.
pub const MAX_EXEC_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// Bytes of frame bodies and decoded requests one server holds at once,
/// across all of its connections: 64 MiB, four frames of [`MAX_FRAME_BYTES`].
///
/// A frame longer than [`FRAME_READ_CHUNK_BYTES`] holds its declared length
/// of this budget from the moment its length is read until its request has
/// been decoded; one the budget cannot cover at that moment is discarded like
/// an oversized frame. A request whose decoded form is longer than
/// [`DECODED_REQUEST_EXEMPT_BYTES`] (by [`decoded_request_bytes`], which can
/// be several times its frame) then draws what decoding it holds, priced from
/// the frame's SSZ offsets before any of it is decoded, and keeps its decoded
/// size of that until it has been answered or handed to the handler; one the
/// budget cannot cover is refused with [`BUSY_REASON`] without being decoded,
/// never queued. Shorter frames and requests
/// (every handshake, exec check, allowlist op and end, and most starts) never
/// wait on it, so a client holding the budget cannot stop the others'
/// handshakes or exec checks.
///
/// Why a budget at all: the frame cap bounds one frame and the connection cap
/// bounds the frames at once, but their product, [`MAX_CONNECTIONS`] frames
/// of 16 MiB, is 16 GiB, which one session's processes could make the server
/// hold by sending every frame but its last byte. With the budget a session
/// can pin at most this much plus one read chunk per connection (64 MiB +
/// 1024 x 64 KiB = 128 MiB), whatever it sends, and decoding allocates no
/// more than that: a request is charged what decoding it holds before it is
/// decoded (see [`read_request`]). Frames cross a local socket
/// in microseconds to milliseconds, so legitimate traffic holds a few frames'
/// worth of it at any moment: 64 MiB is several hundred concurrent 190 KB
/// starts.
pub const MAX_BUFFERED_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// The connections one server serves at once, at most: 1024. The process's
/// [`ConnectionPool`] may give a session a smaller share (a quarter of the
/// pool, which is sized from the open-file limit).
///
/// One server serves one socket, and every production caller binds one
/// socket per agent session (the recorder's `cmdtrace.sock`, the REST
/// executor's per-session bridge, the in-VM services' per-session socket, the
/// per-session allowlist service), so this is a **per-session** cap. The REST
/// executor and the in-VM services host many sessions' servers in one
/// process, so every server also draws its connections from the process's
/// [`ConnectionPool`]: 1024 connections is the whole default soft
/// `RLIMIT_NOFILE`, and without the pool one session's runaway or hostile
/// processes could take every other session's tracing, exec-time veto and
/// allowlist with it.
///
/// Why 1024. The shim opens one connection per thread that reports an event
/// and keeps it, idle, for the thread's life (`ah-command-trace-shim`'s
/// per-thread `CLIENT`); every traced process connects as it loads; a
/// multithreaded parent opens one more per fork; and each exec check and
/// allowlist match opens a short-lived one. A `make -j64` or a 64-job cargo
/// build peaks at a few hundred, and a JVM holds one per thread that writes
/// output. 1024 is several times that, and still bounds the descriptors and
/// tasks one session can pin in the serving process.
///
/// A connection over the cap is not left waiting (a shim blocked in `connect`
/// or on its handshake would hang the traced process) and is not simply
/// closed (the shim's next `write(2)` would raise `SIGPIPE`). It is answered:
/// its first frame is read and told no, with a reason that starts with
/// [`BUSY_REASON`] (a failed handshake, a denied exec check, a no-route
/// allowlist match), then it is closed. The thread runs untraced, and the
/// session's own exec check fails closed.
pub const MAX_CONNECTIONS: usize = 1024;

/// What every refusal a limit makes starts with: a refused handshake's error,
/// a refused exec check's denial reason.
pub const BUSY_REASON: &str = "trace server busy";

/// How long a connection must have been idle between frames before the
/// server may close it to make room for one of its own session's new
/// connections: 10 minutes.
///
/// A connection idle past this is closed only when its own session has just
/// been refused a connection over its share, one idle connection per refused
/// one, and only while that refusal is recent ([`RECLAIM_GRACE`]): never
/// merely for being idle, and never for another session's refusals. An idle
/// shim connection is a thread that is working, or waiting on a
/// child, and the shim neither suppresses `SIGPIPE` nor notices a closed
/// connection: closing it under a long `make` or a shell waiting on a long
/// build would kill that program at its next trace write (see
/// `issues/2026-12-11-the-shim-sends-a-whole-write-as-one-command-chunk-and-a-closed-trace-connection-raises-sigpipe-in-the-traced-program.org`).
/// So a session that is not short of connections keeps its idle ones, and a
/// session that is gets back the ones idle the longest, rather than having
/// its new threads go untraced and its exec checks refused for good.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Requests whose decoded form is at most this long (64 KiB) are not counted
/// against the session's buffer budget, so a client holding the whole budget
/// cannot stop another's handshakes or exec checks; longer ones are (see
/// [`decoded_request_bytes`]).
pub const DECODED_REQUEST_EXEMPT_BYTES: usize = FRAME_READ_CHUNK_BYTES;

/// The most closures of idle connections a session is owed at once, however
/// many connections it was refused.
const MAX_PENDING_RECLAIMS: usize = 4;

/// How long a refusal leaves a closure owed: 2 seconds. Long enough for the
/// connections already idle past the timeout to take it, and short enough
/// that a burst long past does not close connections that went idle since.
const RECLAIM_GRACE: Duration = REFUSAL_TIMEOUT;

/// How long the rest of a frame may take to arrive once its first byte has:
/// 30 seconds.
///
/// Only a started frame is timed. A connection idle **between** frames is the
/// shim's normal state (a thread that reported its start and is now working,
/// for as long as it lives), so it is closed for idleness only when its
/// session needs the slot (see [`IDLE_TIMEOUT`]); the per-session share and
/// the process's [`ConnectionPool`] are what bound those. A client that starts
/// a frame and stalls is what this deadline is for: it bounds how long such a
/// client can pin what it has sent and its share of the buffer budget. A
/// whole 16 MiB frame crosses a local socket in milliseconds, and the client
/// writes each frame as one buffer into a 1 MiB send buffer, so only a sender
/// stopped in the middle of a frame longer than that can trip it.
pub const FRAME_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a client may take to read an answer: 30 seconds.
///
/// Every client that is answered (a handshake, an exec check, an allowlist
/// op) waits for its answer before it sends anything else, and an answer is
/// tens of bytes, so a write that stalls this long is to a client that has
/// stopped reading. Its connection is closed rather than left holding a task,
/// a descriptor and its slots for as long as the client likes. Nothing the
/// request cost is held while the answer waits: the request and its share of
/// the budget are let go before the write starts ([`handle_connection`]).
pub const RESPONSE_WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// The most bytes of a frame body read per `read`, and so roughly the most a
/// body buffer runs ahead of what has arrived (it doubles, never past the
/// declared length). Frames up to this long do not draw on the buffer budget.
pub const FRAME_READ_CHUNK_BYTES: usize = 64 * 1024;

/// A declared length above this closes the connection instead of being
/// discarded: no client sends a longer frame. The longest single `write(2)`
/// is `0x7fff_f000` bytes on Linux and `INT_MAX` on macOS, and a
/// `CommandChunk` adds tens of bytes of framing to it.
const LONGEST_PLAUSIBLE_FRAME_BYTES: usize = (1 << 31) + 4096;

/// Over-cap connections that may be in the middle of their refusal at once;
/// any beyond this are closed straight after `accept`.
const MAX_REFUSALS_IN_FLIGHT: usize = 64;

/// How long an over-cap connection may take to send its first frame and be
/// told no.
const REFUSAL_TIMEOUT: Duration = Duration::from_secs(2);

/// How long the accept loop waits after the first of a run of transient
/// `accept` failures (out of descriptors, a connection aborted before it was
/// accepted; see [`is_transient_accept_error`]) before trying again. Each
/// further failure in a row doubles the wait, up to
/// [`ACCEPT_RETRY_MAX_DELAY`], and an accepted connection ends the run. Go's
/// `net/http` server waits out its listener's temporary errors the same way,
/// from 5 ms doubling to 1 s (`Server.Serve`,
/// <https://github.com/golang/go/blob/master/src/net/http/server.go>).
const ACCEPT_RETRY_FIRST_DELAY: Duration = Duration::from_millis(5);

/// The longest wait between two attempts in a run of transient `accept`
/// failures; see [`ACCEPT_RETRY_FIRST_DELAY`].
const ACCEPT_RETRY_MAX_DELAY: Duration = Duration::from_secs(1);

/// The limits a [`CommandTraceServer`] holds its clients to.
///
/// Every field has a documented default ([`Default`]); tests and callers
/// with unusual needs override them with [`CommandTraceServer::with_limits`].
/// `#[non_exhaustive]`: start from [`ServerLimits::default`] and assign the
/// fields to change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ServerLimits {
    /// The longest frame body buffered; see [`MAX_FRAME_BYTES`].
    pub max_frame_bytes: usize,
    /// The longest `CommandStart` or `ExecCheck` frame body buffered; see
    /// [`MAX_EXEC_FRAME_BYTES`].
    pub max_exec_frame_bytes: usize,
    /// Bytes of frame bodies buffered at once across all connections; see
    /// [`MAX_BUFFERED_FRAME_BYTES`]. A frame longer than this and than
    /// [`FRAME_READ_CHUNK_BYTES`] is always discarded.
    pub max_buffered_bytes: usize,
    /// Connections this session's server serves at once, at most; see
    /// [`MAX_CONNECTIONS`]. The share it gets is the smaller of this and the
    /// [`ConnectionPool::session_share`] of the pool it draws from.
    pub max_connections: usize,
    /// How long a started frame may take to complete; see
    /// [`FRAME_READ_TIMEOUT`].
    pub frame_read_timeout: Duration,
    /// How long a connection must have been idle before it may be closed to
    /// make room for its session; see [`IDLE_TIMEOUT`].
    pub idle_timeout: Duration,
    /// How long a client may take to read an answer; see
    /// [`RESPONSE_WRITE_TIMEOUT`].
    pub response_write_timeout: Duration,
}

impl Default for ServerLimits {
    fn default() -> Self {
        Self {
            max_frame_bytes: MAX_FRAME_BYTES,
            max_exec_frame_bytes: MAX_EXEC_FRAME_BYTES,
            max_buffered_bytes: MAX_BUFFERED_FRAME_BYTES,
            max_connections: MAX_CONNECTIONS,
            frame_read_timeout: FRAME_READ_TIMEOUT,
            idle_timeout: IDLE_TIMEOUT,
            response_write_timeout: RESPONSE_WRITE_TIMEOUT,
        }
    }
}

/// Handler function type for processing incoming requests
///
/// The handler receives a `Request` and returns an optional `Response`.
/// Returning `None` means no response should be sent (useful for one-way messages).
pub type RequestHandler = Box<
    dyn Fn(Request) -> Pin<Box<dyn Future<Output = Option<Response>> + Send>>
        + Send
        + Sync
        + 'static,
>;

/// The authoritative, server-owned per-command allowlist, shared between the
/// server's connection handlers and any in-process writer (e.g. the ACP client
/// that owns the server). See [`CommandTraceServer::with_allowlist`].
pub type SharedAllowlist = Arc<Mutex<Allowlist>>;

/// Handle the two server-owned allowlist ops against the shared allowlist,
/// returning the response to send back. Returns `None` for any other request
/// (the caller then delegates to the user handler).
///
/// This is the single authority for Proxy-Driven-Command-Routing's
/// match-and-consume transport: `AllowlistInsert` is idempotent by signature
/// and `AllowlistMatchConsume` atomically matches and, on a hit, removes the
/// entry (consume-on-match). A poisoned lock fails safe — insert reports "not
/// inserted" and match reports "route = false" (run local), never routing on an
/// internal error. @spec specs/Proxy-Driven-Command-Routing.md
pub fn handle_allowlist_request(
    allowlist: &SharedAllowlist,
    request: &Request,
) -> Option<Response> {
    match request {
        Request::AllowlistInsert(req) => {
            let command = String::from_utf8_lossy(&req.command).into_owned();
            let mut entry = AllowlistEntry::new(command);
            entry.cwd = req.cwd.as_ref().map(|c| String::from_utf8_lossy(c).into_owned().into());
            entry.tool_use_id =
                req.tool_use_id.as_ref().map(|t| String::from_utf8_lossy(t).into_owned());
            let inserted = allowlist.lock().map(|mut list| list.insert(entry)).unwrap_or(false);
            Some(Response::AllowlistInsert(AllowlistInsertResponse {
                inserted,
            }))
        }
        Request::AllowlistMatchConsume(req) => {
            let command = String::from_utf8_lossy(&req.command);
            let route = allowlist.lock().map(|mut list| list.take_match(&command)).unwrap_or(false);
            Some(Response::AllowlistMatchConsume(
                AllowlistMatchConsumeResponse { route },
            ))
        }
        _ => None,
    }
}

/// The removal policy this server answers [`Request::ExecCheck`] with, shared
/// between its connection handlers. See [`CommandTraceServer::with_exec_policy`].
pub type SharedExecPolicy = Arc<RemovalPolicy>;

/// The refusal a server with no removal policy attached gives an
/// [`Request::ExecCheck`]. Not an error and not an allow: the shim is waiting
/// with a destructive-class command, and "I cannot judge this" is a denial.
pub const NO_POLICY_REASON: &str = "this session's command-trace server carries no removal policy, so the command cannot be \
     judged";

/// Command Trace Server for handling shim connections over platform IPC
pub struct CommandTraceServer {
    socket_path: std::path::PathBuf,
    /// Optional server-owned allowlist. When present, the server answers
    /// `AllowlistInsert` / `AllowlistMatchConsume` requests directly (the single
    /// authority for consume-on-match routing) and delegates everything else to
    /// the user handler. `None` on the recording/bridge path, which does not
    /// speak the allowlist ops.
    allowlist: Option<SharedAllowlist>,
    /// The exec-time veto's removal policy. When present, the server answers
    /// `ExecCheck` requests authoritatively; when absent it answers them with
    /// a denial, because a shim that asked has a destructive-class command in
    /// hand and a server that cannot judge it must not let it through.
    /// @spec specs/Agent-Safety-Prompts.md § "Exec-time veto" ("Fail closed")
    exec_policy: Option<SharedExecPolicy>,
    /// The frame-size, connection and frame-time limits clients are held to.
    limits: ServerLimits,
    /// The process-wide pool this server's connections are drawn from;
    /// `None` for [`ConnectionPool::process`].
    pool: Option<Arc<ConnectionPool>>,
}

impl CommandTraceServer {
    /// Create a new server that will listen on the given socket path, with
    /// the default [`ServerLimits`].
    pub fn new<P: AsRef<Path>>(socket_path: P) -> Self {
        Self {
            socket_path: socket_path.as_ref().to_path_buf(),
            allowlist: None,
            exec_policy: None,
            limits: ServerLimits::default(),
            pool: None,
        }
    }

    /// Hold clients to `limits` instead of the defaults. Takes effect for
    /// the next [`run`](Self::run).
    pub fn with_limits(mut self, limits: ServerLimits) -> Self {
        self.limits = limits;
        self
    }

    /// The limits this server holds its clients to.
    pub fn limits(&self) -> ServerLimits {
        self.limits
    }

    /// Draw this server's connections from `pool` instead of the process's
    /// ([`ConnectionPool::process`]). Servers given the same pool share its
    /// capacity, each up to its share. Takes effect for the next
    /// [`run`](Self::run).
    pub fn with_connection_pool(mut self, pool: Arc<ConnectionPool>) -> Self {
        self.pool = Some(pool);
        self
    }

    /// Attach a server-owned allowlist so this server answers the allowlist ops
    /// (`AllowlistInsert` / `AllowlistMatchConsume`) authoritatively. Returns the
    /// same shared handle for the caller to insert into in-process.
    pub fn with_allowlist(mut self, allowlist: SharedAllowlist) -> Self {
        self.allowlist = Some(allowlist);
        self
    }

    /// Serve the exec-time veto from `policy`: this server becomes the
    /// authority the shim asks before it execs a destructive-class command.
    ///
    /// Without this, an `ExecCheck` is still answered — with a denial. A
    /// session that enabled the veto and reached a server with no policy is
    /// exactly the "cannot judge it" case the spec says must fail closed.
    pub fn with_exec_policy(mut self, policy: impl Into<SharedExecPolicy>) -> Self {
        self.exec_policy = Some(policy.into());
        self
    }

    /// The socket this server listens on.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Run the server with the given request handler
    ///
    /// This method will bind to the socket, accept connections, and handle
    /// incoming requests using the provided handler function. The server
    /// will continue running until shutdown is requested via the shutdown
    /// receiver, or until an error occurs. An `accept` that fails for want of
    /// descriptors, buffers or memory, or because its connection went away
    /// first, is tried again after a wait that doubles while it keeps
    /// failing; a listener that fails for good ends the server with
    /// [`ServerError::ListenerFailed`]. The session's connections end with
    /// the server.
    pub async fn run<F, Fut>(
        &mut self,
        handler: F,
        shutdown: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<(), ServerError>
    where
        F: Fn(Request) -> Fut + Send + Sync + Clone + 'static,
        Fut: Future<Output = Option<Response>> + Send + 'static,
    {
        // Remove existing socket if it exists (Unix only)
        #[cfg(unix)]
        if self.socket_path.exists() {
            std::fs::remove_file(&self.socket_path)?;
        }

        let listener = PlatformListener::bind(&self.socket_path)?;

        #[cfg(unix)]
        info!(?self.socket_path, "Command trace server listening");
        #[cfg(windows)]
        info!(path = %self.socket_path.display(), "Command trace server listening");

        self.serve(listener, handler, shutdown).await
    }

    /// [`run`](Self::run) on a listener already bound: accept connections
    /// from `listener` and serve them until `shutdown`, or until the listener
    /// fails for good.
    async fn serve<L, F, Fut>(
        &mut self,
        mut listener: L,
        handler: F,
        mut shutdown: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<(), ServerError>
    where
        L: Accept,
        F: Fn(Request) -> Fut + Send + Sync + Clone + 'static,
        Fut: Future<Output = Option<Response>> + Send + 'static,
    {
        let limits = self.limits;
        let pool = self.pool.clone().unwrap_or_else(ConnectionPool::process);
        // This session's share of the pool: its own cap, and never more than
        // the pool lets one session hold. `Semaphore::new` panics above
        // MAX_PERMITS.
        let share = limits.max_connections.min(pool.session_share()).min(Semaphore::MAX_PERMITS);
        // One slot of the session's share per connection being served, held
        // by its task (with its slot of the process's pool) and so released
        // however the task ends (returned, failed, or cancelled with its
        // runtime).
        let slots = Arc::new(Semaphore::new(share));
        let session = Arc::new(Session {
            dispatch: Dispatch {
                handler,
                allowlist: self.allowlist.clone(),
                exec_policy: self.exec_policy.clone(),
            },
            limits,
            // The session's buffer budget, in bytes, shared by every
            // connection: frame bodies and decoded requests alike.
            budget: Arc::new(Semaphore::new(
                limits.max_buffered_bytes.min(Semaphore::MAX_PERMITS),
            )),
            reclaims: Reclaims::default(),
            denials: RateLimitedLog::default(),
            share,
            pool_capacity: pool.capacity(),
        });
        // Refusals are bounded too, so a flood of connections over the cap
        // costs at most this many short-lived tasks; the rest are closed
        // straight away.
        let refusals = Arc::new(Semaphore::new(MAX_REFUSALS_IN_FLIGHT));
        // The session's connections end with it. Each connection task waits
        // on this channel beside its connection; the sender is dropped when
        // `run` returns or its future is dropped, which ends every task, so
        // their slots of the session's share and of the process's pool come
        // back instead of being held by processes that outlive the session.
        // (Such a process sees its trace connection closed, and the shim
        // does not survive that yet: see the SIGPIPE issue under `issues/`.)
        let (_session_open, session_ended) = tokio::sync::watch::channel(());
        // The limit the last connection was refused by, so a burst logs one
        // warning rather than one per connection.
        let mut refusing: Option<Refusal> = None;
        // The run of transient accept failures the server is in, if any, and
        // how often they are logged.
        let mut accept_failures = AcceptBackoff::default();
        let accept_failure_log = RateLimitedLog::default();

        loop {
            // Wait for a connection or for shutdown. The shutdown receiver is
            // awaited in the `select!` itself, so an idle server has no timer
            // to wake for (AD-AREQ9, finding R7: the 100 ms accept timeout it
            // replaced woke every idle session's proxy ten times a second).
            // A sent signal and a dropped sender both end the server, as
            // before.
            let accepted = tokio::select! {
                biased;
                _ = &mut shutdown => return Ok(()),
                accepted = listener.accept() => accepted,
            };
            let stream = match accepted {
                Ok(stream) => {
                    let failures = accept_failures.succeeded();
                    if failures > 0 {
                        debug!(
                            failures,
                            "Command trace server is accepting connections again"
                        );
                    }
                    stream
                }
                // Out of descriptors, or a connection that went away before
                // it was accepted: the listener is fine, so wait and accept
                // again, twice as long each time while it keeps failing, so
                // it never spins. Ending here would end tracing, and the
                // exec-time veto, for the rest of the session.
                Err(e) if is_transient_accept_error(&e) => {
                    let wait = accept_failures.failed();
                    if let Some(left_out) = accept_failure_log.note(Instant::now()) {
                        warn!(
                            error = %e,
                            retry_in = ?wait,
                            in_a_row = accept_failures.failures,
                            left_out,
                            "Command trace server could not accept a connection; retrying \
                             (left_out: failures not logged since the last)"
                        );
                    }
                    tokio::select! {
                        biased;
                        _ = &mut shutdown => return Ok(()),
                        () = tokio::time::sleep(wait) => {}
                    }
                    continue;
                }
                // The listener itself failed: no later accept can succeed, so
                // stop instead of retrying, and say so. The session's
                // connections close as the server returns, and a client that
                // cannot reach it denies its exec checks.
                Err(e) => {
                    let failed = ServerError::ListenerFailed {
                        socket: self.socket_path.clone(),
                        source: e,
                    };
                    error!(error = %failed, "Command trace server stopped");
                    return Err(failed);
                }
            };
            // A slot of the session's share first, then one of the
            // process's pool: a session at its share is refused without
            // touching the pool the other sessions draw from.
            let admitted = match Arc::clone(&slots).try_acquire_owned() {
                Err(_) => Err(Refusal::SessionShare),
                Ok(slot) => {
                    pool.try_acquire().map(|pooled| (slot, pooled)).ok_or(Refusal::ProcessPool)
                }
            };
            let (slot, pooled) = match admitted {
                Ok(admitted) => {
                    if let Some(refusal) = refusing.take() {
                        info!(
                            limit = %refusal.reason(&session),
                            "Command trace server is taking new connections again"
                        );
                    }
                    admitted
                }
                Err(refusal) => {
                    if refusing != Some(refusal) {
                        warn!(
                            limit = %refusal.reason(&session),
                            "Command trace server is refusing new connections"
                        );
                        refusing = Some(refusal);
                    }
                    // Over its own share, one of the session's own
                    // connections idle past the idle timeout may now be
                    // closed to make room for its next one. Not when the
                    // pool is full: a slot it gave back could go to whoever
                    // filled the pool, and another session's connections are
                    // never closed for it.
                    if refusal == Refusal::SessionShare {
                        session.reclaims.request();
                    }
                    match Arc::clone(&refusals).try_acquire_owned() {
                        Ok(permit) => {
                            let session = Arc::clone(&session);
                            tokio::spawn(async move {
                                answer_refused(stream, refusal, &session).await;
                                drop(permit);
                            });
                        }
                        Err(_) => drop(stream),
                    }
                    continue;
                }
            };
            debug!("Accepted connection");
            let session = Arc::clone(&session);
            let mut session_ended = session_ended.clone();
            tokio::spawn(async move {
                let result = tokio::select! {
                    result = handle_connection(stream, &session) => result,
                    // Only a dropped sender ends this wait: nothing is ever
                    // sent on the channel.
                    _ = session_ended.changed() => {
                        debug!("Closed a command trace connection: its session ended");
                        Ok(())
                    }
                };
                drop((slot, pooled));
                match result {
                    Ok(()) => {}
                    // A client held to a limit is the limit working, not a
                    // server fault.
                    Err(e @ (ServerError::FrameTooLarge { .. } | ServerError::FrameTimeout(_))) => {
                        warn!(error = %e, "Closed a command trace connection");
                    }
                    Err(ServerError::Io(e)) if e.kind() == std::io::ErrorKind::TimedOut => {
                        warn!(error = %e, "Closed a command trace connection");
                    }
                    Err(e) => error!(error = ?e, "Error handling connection"),
                }
            });
        }
    }
}

/// What every connection of one server shares: how its requests are
/// answered, the limits they are held to, and its session's budget.
struct Session<F> {
    dispatch: Dispatch<F>,
    limits: ServerLimits,
    /// Bytes of frame bodies and decoded requests the session's connections
    /// hold at once; see [`MAX_BUFFERED_FRAME_BYTES`].
    budget: Arc<Semaphore>,
    /// Idle connections the session may close to make room for new ones.
    reclaims: Reclaims,
    /// How often the session's denied frames and requests are logged.
    denials: RateLimitedLog,
    /// The session's share of the pool, for the refusal reasons.
    share: usize,
    /// The pool's capacity, for the refusal reasons.
    pool_capacity: usize,
}

/// Who answers a request: the server-owned allowlist ops first, then the
/// exec-time veto, then the user's handler.
struct Dispatch<F> {
    handler: F,
    /// Optional server-owned allowlist; see [`CommandTraceServer::with_allowlist`].
    allowlist: Option<SharedAllowlist>,
    /// The removal policy; see [`CommandTraceServer::with_exec_policy`].
    exec_policy: Option<SharedExecPolicy>,
}

impl<F, Fut> Dispatch<F>
where
    F: Fn(Request) -> Fut,
    Fut: Future<Output = Option<Response>>,
{
    /// The answer to `request`, or `None` for a notification.
    async fn answer(&self, request: Request) -> Option<Response> {
        // Server-owned allowlist ops (Proxy-Driven-Command-Routing): when an
        // allowlist is attached, answer AllowlistInsert / AllowlistMatchConsume
        // directly (the single authority for consume-on-match) and skip the
        // user handler. Every other request falls through to the handler.
        if let Some(allowlist) = self.allowlist.as_ref() {
            if let Some(response) = handle_allowlist_request(allowlist, &request) {
                return Some(response);
            }
        }

        // The exec-time veto (Agent-Safety-Prompts M-S2). The shim is
        // blocked on this answer with a destructive-class command in
        // hand, so it is answered here, ahead of the user handler, and
        // answered even when no policy is attached — with a denial.
        if let Request::ExecCheck(_) = &request {
            return match self.exec_policy.as_ref() {
                Some(policy) => handle_exec_check_request(policy, &request),
                None => Some(Response::ExecCheck(ExecCheckResponse {
                    allow: false,
                    reason: NO_POLICY_REASON.as_bytes().to_vec(),
                    policy_version: REMOVAL_POLICY_VERSION,
                })),
            };
        }

        (self.handler)(request).await
    }
}

/// The limit a connection was refused by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    /// Its session already holds its whole share of connections. The
    /// session's own request is told it is busy, exec checks included: the
    /// session that filled its share is the one that pays for it.
    SessionShare,
    /// The process's pool is full while the session is under its share. An
    /// exec check or allowlist op sent as the connection's first frame, which
    /// needs the connection only for one answer, is still answered as if
    /// served; a handshake, which would hold the connection for a thread's
    /// life, is told it is busy. The shim's exec-time veto and the recorder's
    /// safety gate handshake before their check, and their handshake is the
    /// same as a thread's, so at a full pool their checks fail closed: a
    /// session at its share leaves the others three quarters of the pool,
    /// but four sessions at theirs can cost a fifth its exec checks. None of
    /// the session's idle connections is closed for it.
    ProcessPool,
}

impl Refusal {
    /// The reason a refused request is given: it starts with
    /// [`BUSY_REASON`] and names the limit.
    fn reason<F>(self, session: &Session<F>) -> String {
        match self {
            Self::SessionShare => format!(
                "{BUSY_REASON}: the command trace server is already serving its limit of {} connections for this session",
                session.share
            ),
            Self::ProcessPool => format!(
                "{BUSY_REASON}: this process is already serving its limit of {} command trace connections across all sessions",
                session.pool_capacity
            ),
        }
    }
}

/// How often a rate-limited warning is logged (a session's denied frames
/// and requests, its listener's transient `accept` failures): the first in
/// each 10-second window, with the count of those left out since.
const RATE_LIMITED_LOG_WINDOW: Duration = Duration::from_secs(10);

/// Rate-limits a warning that can recur far faster than anyone reads it.
/// A denied frame or request costs the server microseconds, so without this
/// one session's client could write tens of thousands of warning lines a
/// second into a shared host's log; a listener out of descriptors fails
/// every time it is retried.
#[derive(Default)]
struct RateLimitedLog {
    window: Mutex<RateLimitedWindow>,
}

#[derive(Default)]
struct RateLimitedWindow {
    /// When the last logged occurrence was.
    since: Option<Instant>,
    /// Occurrences since then that were not logged.
    left_out: u64,
}

impl RateLimitedLog {
    /// Note one occurrence at `now`. `Some(left_out)` when it is to be
    /// logged (the first of a window), with how many were left out since the
    /// last line; `None` when it is not.
    fn note(&self, now: Instant) -> Option<u64> {
        let mut window = self.window.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match window.since {
            Some(since) if now.saturating_duration_since(since) < RATE_LIMITED_LOG_WINDOW => {
                window.left_out = window.left_out.saturating_add(1);
                None
            }
            _ => {
                window.since = Some(now);
                Some(std::mem::take(&mut window.left_out))
            }
        }
    }
}

/// The idle connections a session may close: one per connection it was
/// refused over its share, at most [`MAX_PENDING_RECLAIMS`] owed at once and
/// each for [`RECLAIM_GRACE`] after the latest refusal, taken by connections
/// that have been idle for the idle timeout (see [`IDLE_TIMEOUT`]).
#[derive(Default)]
struct Reclaims {
    owed: Mutex<Owed>,
    /// Wakes one connection that is idle past the timeout and waiting to be
    /// told it may close.
    wake: Notify,
}

/// The closures a session is owed, and until when.
#[derive(Default)]
struct Owed {
    count: usize,
    until: Option<Instant>,
}

impl Reclaims {
    fn owed(&self) -> std::sync::MutexGuard<'_, Owed> {
        self.owed.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The session was refused a connection over its share: one of its
    /// connections idle past the timeout may close, within the grace.
    fn request(&self) {
        let now = Instant::now();
        {
            let mut owed = self.owed();
            if owed.until.is_some_and(|until| now > until) {
                // Lapsed: what was owed was owed to a burst long past.
                owed.count = 0;
            }
            owed.count = (owed.count + 1).min(MAX_PENDING_RECLAIMS);
            owed.until = Some(now + RECLAIM_GRACE);
        }
        // Wakes the connection that has waited longest, or, with none
        // waiting, the next one to wait.
        self.wake.notify_one();
    }

    /// Take one owed closure, if one is owed and has not lapsed.
    fn take(&self) -> bool {
        let mut owed = self.owed();
        let live = owed.until.is_some_and(|until| Instant::now() <= until);
        if live && owed.count > 0 {
            owed.count -= 1;
            true
        } else {
            false
        }
    }

    /// Complete once a connection that is idle from now has been idle for
    /// `idle_timeout` and has taken an owed closure. Dropped (cancelled) as
    /// soon as the connection's next frame starts.
    async fn idle_past(&self, idle_timeout: Duration) {
        tokio::time::sleep(idle_timeout).await;
        while !self.take() {
            self.wake.notified().await;
        }
    }
}

/// Serve one client connection: read frames until the client closes it,
/// each held to the session's limits and budget (see [`read_request`]), and
/// answer them. A connection idle between frames past the idle timeout is
/// closed when its session needs the room (see [`IDLE_TIMEOUT`]).
async fn handle_connection<S, F, Fut>(
    mut stream: S,
    session: &Session<F>,
) -> Result<(), ServerError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: Fn(Request) -> Fut,
    Fut: Future<Output = Option<Response>>,
{
    let limits = &session.limits;
    loop {
        let idle = session.reclaims.idle_past(limits.idle_timeout);
        // Each arm lets go of the request, and of its share of the budget,
        // before the answer is written: a client that does not read its
        // answer then holds only the connection, and that only until
        // `send_response` gives up on it. An over-budget request, which no
        // share counts, is the one that must not outlive its arm.
        let response = match read_request(&mut stream, limits, &session.budget, idle).await? {
            Incoming::Closed => break,
            Incoming::Reclaimed => {
                info!(
                    idle_timeout = ?limits.idle_timeout,
                    "Closed an idle command trace connection to make room for its session's new one"
                );
                break;
            }
            Incoming::Discarded { declared, why } => {
                if let Some(left_out) = session.denials.note(Instant::now()) {
                    warn!(
                        declared,
                        reason = why,
                        left_out,
                        "Discarded a command trace frame (left_out: denials not logged since the last)"
                    );
                }
                continue;
            }
            Incoming::OverBudget { kind, cost } => {
                if let Some(left_out) = session.denials.note(Instant::now()) {
                    warn!(
                        ?kind,
                        cost,
                        left_out,
                        "Refused a command trace request the session's buffer budget cannot hold \
                         (left_out: denials not logged since the last)"
                    );
                }
                refusal_response(kind, &over_budget_reason(cost, limits))
            }
            Incoming::Request { request, held } => {
                // Held while the request is answered (or handed to the
                // handler, for a notification), then released.
                let response = session.dispatch.answer(request).await;
                drop(held);
                response
            }
        };
        if let Some(response) = response {
            send_response(&mut stream, &response, limits.response_write_timeout).await?;
        }
    }

    Ok(())
}

/// Send `response` with [`write_response`], giving up after `deadline`: a
/// client that has not taken a tens-of-bytes answer by then has stopped
/// reading (see [`RESPONSE_WRITE_TIMEOUT`]). Giving up is an
/// [`std::io::ErrorKind::TimedOut`] error, which closes the connection.
async fn send_response<W>(
    stream: &mut W,
    response: &Response,
    deadline: Duration,
) -> Result<(), ServerError>
where
    W: AsyncWrite + Unpin,
{
    match tokio::time::timeout(deadline, write_response(stream, response)).await {
        Ok(written) => Ok(written?),
        Err(_) => Err(ServerError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("the client did not read its answer within {deadline:?}"),
        ))),
    }
}

/// One frame off the wire, as [`read_frame`] saw it.
enum Frame {
    /// The peer closed the connection between frames.
    Closed,
    /// The connection was idle past the idle timeout and its session needed
    /// the room; nothing of a frame had arrived.
    Reclaimed,
    /// A whole frame body. `budget` holds the body's share of the session's
    /// buffer budget (`None` for a frame within one read chunk) until it is
    /// dropped.
    Body {
        bytes: Vec<u8>,
        budget: Option<OwnedSemaphorePermit>,
    },
    /// A frame the server would not buffer, read through a fixed-size buffer
    /// and dropped. The connection is still in step for the next frame.
    Discarded { declared: usize, why: &'static str },
}

/// Read one frame: a 4-byte little-endian length, then that many bytes of
/// SSZ body.
///
/// The wait for a frame's first byte is untimed (an idle connection is
/// normal, see [`FRAME_READ_TIMEOUT`]), but ends with [`Frame::Reclaimed`] if
/// `idle` completes first; from that byte on, the rest of the prefix and the
/// body must arrive within `limits.frame_read_timeout`. The declared length
/// is judged before any of the body is read:
///
/// - longer than any client sends: [`ServerError::FrameTooLarge`], and the
///   caller closes the connection;
/// - longer than `limits.max_frame_bytes`, a `CommandStart` or `ExecCheck`
///   longer than `limits.max_exec_frame_bytes` (told by the body's first
///   byte, the only one read), or longer than one read chunk with no room
///   left in `budget`: [`Frame::Discarded`];
/// - otherwise the body is read with [`read_body`], growing with what
///   arrives.
async fn read_frame<R, I>(
    reader: &mut R,
    limits: &ServerLimits,
    budget: &Arc<Semaphore>,
    idle: I,
) -> Result<Frame, ServerError>
where
    R: AsyncRead + Unpin,
    I: Future<Output = ()>,
{
    let mut prefix = [0u8; 4];
    // `read` is cancel-safe: when `idle` wins, no byte has been taken.
    let first = tokio::select! {
        biased;
        read = reader.read(&mut prefix) => read?,
        () = idle => return Ok(Frame::Reclaimed),
    };
    if first == 0 {
        return Ok(Frame::Closed);
    }
    let rest = async {
        reader.read_exact(&mut prefix[first..]).await?;
        // `usize` is at least 32 bits wherever this builds; saturating keeps
        // the comparison below honest if it were not.
        let declared = usize::try_from(u32::from_le_bytes(prefix)).unwrap_or(usize::MAX);
        if declared > LONGEST_PLAUSIBLE_FRAME_BYTES {
            return Err(ServerError::FrameTooLarge {
                declared,
                max: LONGEST_PLAUSIBLE_FRAME_BYTES,
            });
        }
        if declared > limits.max_frame_bytes {
            discard(reader, declared).await?;
            return Ok(Frame::Discarded {
                declared,
                why: "longer than the frame limit",
            });
        }
        // Only a frame over the exec limit needs to say what it is before
        // the rest of it is read: its first byte, the request's SSZ union
        // selector, is read on its own.
        let mut selector = None;
        if declared > limits.max_exec_frame_bytes {
            let mut first = [0u8; 1];
            reader.read_exact(&mut first).await?;
            if RequestKind::from_selector(first[0]).is_some_and(RequestKind::carries_an_exec) {
                discard(reader, declared - 1).await?;
                return Ok(Frame::Discarded {
                    declared,
                    why: "longer than the limit for a command start or exec check",
                });
            }
            selector = Some(first[0]);
        }
        let unread = declared - usize::from(selector.is_some());
        let held = if declared > FRAME_READ_CHUNK_BYTES {
            let permit = u32::try_from(declared)
                .ok()
                .and_then(|bytes| Arc::clone(budget).try_acquire_many_owned(bytes).ok());
            if permit.is_none() {
                discard(reader, unread).await?;
                return Ok(Frame::Discarded {
                    declared,
                    why: "the session's frame buffer budget is spent",
                });
            }
            permit
        } else {
            None
        };
        let bytes = read_body(reader, declared, selector).await?;
        Ok(Frame::Body {
            bytes,
            budget: held,
        })
    };
    match tokio::time::timeout(limits.frame_read_timeout, rest).await {
        Ok(frame) => frame,
        Err(_) => Err(ServerError::FrameTimeout(limits.frame_read_timeout)),
    }
}

/// Read a body of exactly `len` bytes, `first` of them already read (the
/// selector [`read_frame`] reads on its own), at most
/// [`FRAME_READ_CHUNK_BYTES`] per read, into a buffer whose capacity doubles
/// with what has arrived and never passes `len`: a client that declares a
/// long frame and sends little of it holds little memory.
async fn read_body<R>(reader: &mut R, len: usize, first: Option<u8>) -> std::io::Result<Vec<u8>>
where
    R: AsyncRead + Unpin,
{
    let mut body = Vec::new();
    body.extend(first);
    while body.len() < len {
        let filled = body.len();
        let want = (len - filled).min(FRAME_READ_CHUNK_BYTES);
        if body.capacity() < filled + want {
            let target = body.capacity().saturating_mul(2).max(filled + want).min(len);
            body.reserve_exact(target - filled);
        }
        body.resize(filled + want, 0);
        let read = reader.read(&mut body[filled..]).await;
        let read = match read {
            Ok(read) => read,
            Err(e) => return Err(e),
        };
        body.truncate(filled + read);
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "the connection closed inside a frame",
            ));
        }
    }
    Ok(body)
}

/// Read and drop `len` bytes through `tokio::io::copy`'s fixed-size buffer.
async fn discard<R>(reader: &mut R, len: usize) -> std::io::Result<()>
where
    R: AsyncRead + Unpin,
{
    let wanted = u64::try_from(len).unwrap_or(u64::MAX);
    let dropped = tokio::io::copy(&mut reader.take(wanted), &mut tokio::io::sink()).await?;
    if dropped < wanted {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "the connection closed inside a frame",
        ));
    }
    Ok(())
}

/// Send `response` as one frame: its length as 4 little-endian bytes, then
/// its SSZ encoding.
async fn write_response<W>(stream: &mut W, response: &Response) -> std::io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let bytes = encode_ssz(response);
    let len = u32::try_from(bytes.len()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "response longer than a frame can declare",
        )
    })?;
    stream.write_all(&len.to_le_bytes()).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await
}

/// One request off the wire, as [`read_request`] saw it.
enum Incoming {
    /// The peer closed the connection between frames.
    Closed,
    /// See [`Frame::Reclaimed`].
    Reclaimed,
    /// See [`Frame::Discarded`].
    Discarded { declared: usize, why: &'static str },
    /// A decoded request, and its share of the session's buffer budget
    /// (`None` for one within [`DECODED_REQUEST_EXEMPT_BYTES`]), held until
    /// it is dropped.
    Request {
        request: Request,
        held: Option<OwnedSemaphorePermit>,
    },
    /// A request of `kind` whose decoding would hold `cost` bytes, more than
    /// the session's budget has free. It is not decoded: it is answered
    /// "busy" if it expects an answer, and dropped; the connection stays in
    /// step.
    OverBudget { kind: RequestKind, cost: usize },
}

/// Which request a frame carries: its first byte, the SSZ union selector of
/// [`Request`], is the index of the variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RequestKind {
    Handshake,
    CommandStart,
    CommandChunk,
    CommandEnd,
    FileWrite,
    AllowlistInsert,
    AllowlistMatchConsume,
    ExecCheck,
}

impl RequestKind {
    /// The request a frame whose first byte is `selector` carries; `None`
    /// for a selector no variant has, which the decoder rejects.
    fn from_selector(selector: u8) -> Option<Self> {
        Some(match selector {
            0 => Self::Handshake,
            1 => Self::CommandStart,
            2 => Self::CommandChunk,
            3 => Self::CommandEnd,
            4 => Self::FileWrite,
            5 => Self::AllowlistInsert,
            6 => Self::AllowlistMatchConsume,
            7 => Self::ExecCheck,
            _ => return None,
        })
    }

    /// The kind of a decoded `request`.
    fn of(request: &Request) -> Self {
        match request {
            Request::Handshake(_) => Self::Handshake,
            Request::CommandStart(_) => Self::CommandStart,
            Request::CommandChunk(_) => Self::CommandChunk,
            Request::CommandEnd(_) => Self::CommandEnd,
            Request::FileWrite(_) => Self::FileWrite,
            Request::AllowlistInsert(_) => Self::AllowlistInsert,
            Request::AllowlistMatchConsume(_) => Self::AllowlistMatchConsume,
            Request::ExecCheck(_) => Self::ExecCheck,
        }
    }

    /// The two requests that carry an exec's argument list (and a start its
    /// environment), which [`MAX_EXEC_FRAME_BYTES`] caps.
    fn carries_an_exec(self) -> bool {
        matches!(self, Self::CommandStart | Self::ExecCheck)
    }
}

/// Read one frame with [`read_frame`] and decode its request, counting it
/// against `budget` from before it is decoded until it is dropped.
///
/// Decoding allocates the request's buffers before anything could count
/// them, and for a list of short strings that is many times the frame (see
/// [`MAX_EXEC_FRAME_BYTES`]). So the frame is priced first, from its SSZ
/// offsets alone ([`price_frame`]): its decoded size, and the most decoding
/// holds on the way to it. That most is drawn from `budget` before decoding
/// starts, and once the request is decoded, what it keeps drawn is its
/// decoded size ([`decoded_request_bytes`]). A request whose price the budget
/// cannot cover is [`Incoming::OverBudget`]: refused without being decoded,
/// never queued, so what a session can make the server allocate in requests,
/// and hold, is bounded by the budget however slowly they are answered.
///
/// The frame body keeps its own share until the request is decoded, so at
/// every moment everything that exists is counted.
async fn read_request<R, I>(
    reader: &mut R,
    limits: &ServerLimits,
    budget: &Arc<Semaphore>,
    idle: I,
) -> Result<Incoming, ServerError>
where
    R: AsyncRead + Unpin,
    I: Future<Output = ()>,
{
    Ok(match read_frame(reader, limits, budget, idle).await? {
        Frame::Closed => Incoming::Closed,
        Frame::Reclaimed => Incoming::Reclaimed,
        Frame::Discarded { declared, why } => Incoming::Discarded { declared, why },
        Frame::Body {
            bytes,
            budget: _encoded,
        } => {
            // A frame whose layout the decoder would reject is not priced,
            // and fails as its decoding would.
            let (kind, price) = price_frame(&bytes).ok_or(ServerError::SszDecode)?;
            let Some(drawn) = hold_decoded(price.peak, budget) else {
                return Ok(Incoming::OverBudget {
                    kind,
                    cost: price.peak,
                });
            };
            let request: Request = decode_ssz(&bytes).map_err(|_| ServerError::SszDecode)?;
            let decoded = decoded_request_bytes(&request);
            debug_assert_eq!(
                decoded, price.held,
                "a request's price before decoding must be its decoded size"
            );
            match settle(drawn, decoded, budget) {
                Some(held) => Incoming::Request { request, held },
                None => Incoming::OverBudget {
                    kind,
                    cost: decoded,
                },
            }
        }
    })
}

/// What a request decoded to `decoded` bytes keeps of `budget`, out of the
/// share `drawn` its price took before it was decoded: nothing within
/// [`DECODED_REQUEST_EXEMPT_BYTES`], else `decoded` bytes. The surplus (what
/// decoding held only on the way) goes back. A shortfall, which an exact
/// price never leaves ([`price_frame`]), is drawn now; `None` when the budget
/// cannot cover it.
fn settle(
    drawn: Option<OwnedSemaphorePermit>,
    decoded: usize,
    budget: &Arc<Semaphore>,
) -> Option<Option<OwnedSemaphorePermit>> {
    if decoded <= DECODED_REQUEST_EXEMPT_BYTES {
        return Some(None);
    }
    let Some(mut held) = drawn else {
        return hold_decoded(decoded, budget);
    };
    let have = held.num_permits();
    if have >= decoded {
        drop(held.split(have - decoded));
    } else {
        let shortfall = u32::try_from(decoded - have).ok()?;
        held.merge(Arc::clone(budget).try_acquire_many_owned(shortfall).ok()?);
    }
    Some(Some(held))
}

/// What decoding a request holds on the heap, priced from its frame before
/// any of it is decoded (see [`price_frame`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Price {
    /// What the decoded request holds: [`decoded_request_bytes`] of it.
    held: usize,
    /// The most decoding holds at any moment on the way to it: `held`, and
    /// the buffer the longest byte string is copied out of when the decoder
    /// doubles it for the last time.
    peak: usize,
}

/// The length of an SSZ offset, and of a list's item offset.
const SSZ_OFFSET_BYTES: usize = 4;

/// The capacity the decoder (`ethereum_ssz` 0.8) gives a byte string of
/// `len` bytes: none when it is empty, else 8 doubled until it holds `len`.
/// It collects a `Vec<u8>` byte by byte, into a buffer that starts at 8 bytes
/// and doubles when full (`Vec`'s growth for an iterator whose length it is
/// not told).
fn decoded_capacity(len: usize) -> usize {
    if len == 0 {
        0
    } else {
        len.checked_next_power_of_two().unwrap_or(usize::MAX).max(8)
    }
}

/// The SSZ offset at `at` in `bytes`: 4 little-endian bytes.
fn offset_at(bytes: &[u8], at: usize) -> Option<usize> {
    let raw = bytes.get(at..at.checked_add(SSZ_OFFSET_BYTES)?)?;
    let raw: [u8; SSZ_OFFSET_BYTES] = raw.try_into().ok()?;
    usize::try_from(u32::from_le_bytes(raw)).ok()
}

/// The variable-size fields of the SSZ container `bytes`, whose fixed part is
/// `fixed` bytes long and holds the fields' offsets at the positions `at`, in
/// field order. A field runs from its offset to the next field's (the last
/// to the end). `None` where the decoder rejects the container
/// (`ethereum_ssz`'s `SszDecoderBuilder`): shorter than its fixed part, a first offset
/// other than `fixed`, or offsets that decrease or run past the end.
fn variable_fields<const N: usize>(
    bytes: &[u8],
    fixed: usize,
    at: [usize; N],
) -> Option<[&[u8]; N]> {
    if bytes.len() < fixed {
        return None;
    }
    let mut starts = [0usize; N];
    for (start, position) in starts.iter_mut().zip(at) {
        *start = offset_at(bytes, position)?;
    }
    if starts.first().is_some_and(|&first| first != fixed) {
        return None;
    }
    let mut fields = [&bytes[..0]; N];
    for (index, field) in fields.iter_mut().enumerate() {
        let end = starts.get(index + 1).copied().unwrap_or(bytes.len());
        *field = bytes.get(starts[index]..end)?;
    }
    Some(fields)
}

/// Adds up what the decoder builds from a request's byte strings and lists
/// of them, from their encoded lengths and offsets alone.
#[derive(Default)]
struct Pricer {
    /// What the request's buffers hold once decoded.
    held: usize,
    /// The longest byte string seen.
    longest: usize,
}

impl Pricer {
    /// A byte string (`Vec<u8>`) encoded as `bytes`: its buffer, at the
    /// capacity the decoder gives it.
    fn bytes(&mut self, bytes: &[u8]) {
        let buffer = heap_bytes(decoded_capacity(bytes.len()));
        self.held = self.held.saturating_add(buffer);
        self.longest = self.longest.max(bytes.len());
    }

    /// An `Option<Vec<u8>>` encoded as `bytes`, an SSZ union: a selector
    /// byte, 0 for none (the rest ignored) or 1 for a string, then the
    /// string. `None` where the decoder rejects it.
    fn optional_bytes(&mut self, bytes: &[u8]) -> Option<()> {
        match bytes.split_first()? {
            (0, _) => {}
            (1, string) => self.bytes(string),
            _ => return None,
        }
        Some(())
    }

    /// A list of byte strings (`Vec<Vec<u8>>`) encoded as `bytes`: one
    /// offset per string, then the strings. The decoder allocates the list's
    /// `Vec` headers at once, at the count its first offset gives, then each
    /// string. `None` where it rejects the offsets
    /// (`ethereum_ssz`'s `decode_list_of_variable_length_items`).
    fn list(&mut self, bytes: &[u8]) -> Option<()> {
        if bytes.is_empty() {
            return Some(());
        }
        let first = offset_at(bytes, 0)?;
        if first > bytes.len() || first % SSZ_OFFSET_BYTES != 0 || first < SSZ_OFFSET_BYTES {
            return None;
        }
        let items = first / SSZ_OFFSET_BYTES;
        let headers = heap_bytes(items.saturating_mul(std::mem::size_of::<Vec<u8>>()));
        self.held = self.held.saturating_add(headers);
        let mut start = first;
        for item in 1..=items {
            let end = if item == items {
                bytes.len()
            } else {
                let next = offset_at(bytes, item * SSZ_OFFSET_BYTES)?;
                if next < start || next > bytes.len() {
                    return None;
                }
                next
            };
            self.bytes(&bytes[start..end]);
            start = end;
        }
        Some(())
    }

    /// The price of the request these were the buffers of.
    fn price(self) -> Price {
        let held = std::mem::size_of::<Request>().saturating_add(self.held);
        // The last time the longest string's buffer doubles, the half it is
        // copied out of is still held; a string of 8 bytes or fewer never
        // grows.
        let capacity = decoded_capacity(self.longest);
        let growing = if capacity > 8 {
            heap_bytes(capacity / 2)
        } else {
            0
        };
        Price {
            held,
            peak: held.saturating_add(growing),
        }
    }
}

/// Price a frame, one request's SSZ body (the union selector, then the
/// variant's container), before it is decoded: which request it is, and what
/// decoding it holds, from its offsets alone. It walks each list's offsets
/// once and allocates nothing.
///
/// `None` where the decoder would reject the frame's layout (an unknown
/// selector, a container or list whose offsets it refuses). Every frame the
/// decoder accepts is priced, and its price's `held` is exactly
/// [`decoded_request_bytes`] of what it decodes to; the unit tests hold the
/// two to that, and the decoder to [`decoded_capacity`].
fn price_frame(frame: &[u8]) -> Option<(RequestKind, Price)> {
    let (&selector, body) = frame.split_first()?;
    let kind = RequestKind::from_selector(selector)?;
    let mut pricer = Pricer::default();
    // Each container's fixed part, in field order (`ah-command-trace-proto`'s
    // `messages.rs`): a `u64` is 8 bytes, a `u32` 4, a `u8` or `bool` 1, and
    // each variable-size field (a `Vec` or an `Option`) a 4-byte offset.
    match kind {
        RequestKind::Handshake => {
            // version, pid: u32, platform
            let [version, platform] = variable_fields(body, 12, [0, 8])?;
            pricer.bytes(version);
            pricer.bytes(platform);
        }
        RequestKind::CommandStart => {
            // command_id: u64, pid: u32, ppid: u32, cwd, executable, args,
            // env, start_time_ns: u64
            let [cwd, executable, args, env] = variable_fields(body, 40, [16, 20, 24, 28])?;
            pricer.bytes(cwd);
            pricer.bytes(executable);
            pricer.list(args)?;
            pricer.list(env)?;
        }
        RequestKind::CommandChunk => {
            // command_id: u64, stream_type: u8, sequence_no: u64, data,
            // pty_offset: Option<u64> (nothing on the heap), timestamp_ns: u64
            let [data, _pty_offset] = variable_fields(body, 33, [17, 21])?;
            pricer.bytes(data);
        }
        // Fixed-size fields only: nothing on the heap.
        RequestKind::CommandEnd => {}
        RequestKind::FileWrite => {
            // command_id: u64, path, bytes_written: u64, is_create: bool,
            // timestamp_ns: u64
            let [path] = variable_fields(body, 29, [8])?;
            pricer.bytes(path);
        }
        RequestKind::AllowlistInsert => {
            // command, cwd: Option<Vec<u8>>, tool_use_id: Option<Vec<u8>>
            let [command, cwd, tool_use_id] = variable_fields(body, 12, [0, 4, 8])?;
            pricer.bytes(command);
            pricer.optional_bytes(cwd)?;
            pricer.optional_bytes(tool_use_id)?;
        }
        RequestKind::AllowlistMatchConsume => {
            // command
            let [command] = variable_fields(body, 4, [0])?;
            pricer.bytes(command);
        }
        RequestKind::ExecCheck => {
            // command_id: u64, pid: u32, ppid: u32, cwd, executable, args,
            // session_id
            let [cwd, executable, args, session_id] = variable_fields(body, 32, [16, 20, 24, 28])?;
            pricer.bytes(cwd);
            pricer.bytes(executable);
            pricer.list(args)?;
            pricer.bytes(session_id);
        }
    }
    Some((kind, pricer.price()))
}

/// The share of `budget` a decoded request of `decoded` bytes holds:
/// `Some(None)` for one within [`DECODED_REQUEST_EXEMPT_BYTES`], which draws
/// nothing; `Some(permit)` when the budget has room; `None` when it has not.
fn hold_decoded(decoded: usize, budget: &Arc<Semaphore>) -> Option<Option<OwnedSemaphorePermit>> {
    if decoded <= DECODED_REQUEST_EXEMPT_BYTES {
        return Some(None);
    }
    let permits = u32::try_from(decoded).ok()?;
    Arc::clone(budget).try_acquire_many_owned(permits).ok().map(Some)
}

/// The granule a heap allocation's size is rounded up to before
/// [`HEAP_ALLOCATION_OVERHEAD_BYTES`] is added.
const HEAP_ALLOCATION_GRANULE_BYTES: usize = 16;

/// What one heap allocation is counted as costing beyond its rounded size:
/// the allocator's header. glibc's `malloc` spends 8 bytes of header, rounds
/// to 16 and allocates no chunk under 32 bytes, so a 1-byte string occupies
/// 32 bytes, which is what [`heap_bytes`] counts it as (16 + 16); it counts
/// no allocation as less than glibc's chunk.
const HEAP_ALLOCATION_OVERHEAD_BYTES: usize = 16;

/// What a buffer of `capacity` bytes costs on the heap (nothing when empty:
/// an empty `Vec` allocates nothing).
fn heap_bytes(capacity: usize) -> usize {
    if capacity == 0 {
        0
    } else {
        capacity
            .checked_next_multiple_of(HEAP_ALLOCATION_GRANULE_BYTES)
            .unwrap_or(usize::MAX)
            .saturating_add(HEAP_ALLOCATION_OVERHEAD_BYTES)
    }
}

/// What a byte string costs on the heap: its buffer at its capacity. The
/// decoder (`ethereum_ssz` 0.8) collects a byte string byte by byte, so its
/// buffer starts at 8 bytes and doubles, ending at up to twice the length.
fn bytes_cost(bytes: &Vec<u8>) -> usize {
    heap_bytes(bytes.capacity())
}

/// What a list of byte strings costs on the heap: its own buffer of
/// `Vec` headers, and each string's.
fn list_cost(list: &Vec<Vec<u8>>) -> usize {
    let headers = heap_bytes(list.capacity().saturating_mul(std::mem::size_of::<Vec<u8>>()));
    list.iter().fold(headers, |sum, item| sum.saturating_add(bytes_cost(item)))
}

/// The memory a decoded request occupies: the [`Request`] itself, and every
/// heap buffer it owns at its capacity plus
/// [`HEAP_ALLOCATION_OVERHEAD_BYTES`].
///
/// This, not the frame's length, is what a request costs the server while it
/// is held, and the two can differ several times over: SSZ spends 4 bytes on
/// an element of a list of strings (its offset), and the decoded element is a
/// 24-byte `Vec` header plus its own allocation. A `CommandStart` whose
/// environment is a million empty strings is a 4 MB frame and a 24 MB
/// request; with one-byte strings, 5 MB and 56 MB. So the decoded request is
/// counted against the session's budget on its own ([`read_request`]).
///
/// The decoder builds these buffers before anything could count them, so
/// [`read_request`] does not wait for them: it prices the frame first, from
/// its SSZ offsets ([`price_frame`], whose price is this size exactly), and
/// draws that, and the buffer the longest string grows out of, before it
/// decodes.
pub fn decoded_request_bytes(request: &Request) -> usize {
    let owned = match request {
        Request::Handshake(handshake) => {
            bytes_cost(&handshake.version).saturating_add(bytes_cost(&handshake.platform))
        }
        Request::CommandStart(start) => bytes_cost(&start.cwd)
            .saturating_add(bytes_cost(&start.executable))
            .saturating_add(list_cost(&start.args))
            .saturating_add(list_cost(&start.env)),
        Request::CommandChunk(chunk) => bytes_cost(&chunk.data),
        Request::CommandEnd(_) => 0,
        Request::FileWrite(write) => bytes_cost(&write.path),
        Request::AllowlistInsert(insert) => bytes_cost(&insert.command)
            .saturating_add(insert.cwd.as_ref().map_or(0, bytes_cost))
            .saturating_add(insert.tool_use_id.as_ref().map_or(0, bytes_cost)),
        Request::AllowlistMatchConsume(matched) => bytes_cost(&matched.command),
        Request::ExecCheck(check) => bytes_cost(&check.cwd)
            .saturating_add(bytes_cost(&check.executable))
            .saturating_add(list_cost(&check.args))
            .saturating_add(bytes_cost(&check.session_id)),
    };
    std::mem::size_of::<Request>().saturating_add(owned)
}

/// The reason a request the session's budget cannot hold is refused with.
fn over_budget_reason(cost: usize, limits: &ServerLimits) -> String {
    format!(
        "{BUSY_REASON}: decoding the request takes {cost} bytes, more than is free of this session's {}-byte request budget",
        limits.max_buffered_bytes
    )
}

/// Turn away a connection that `refusal` refused, without leaving its client
/// hanging or writing into a closed socket: read its first frame (a
/// handshake from the shim's threads, its exec-time veto and the recorder's
/// safety gate; the shim's allowlist RPC sends its request straight away),
/// answer it, and close. Bounded by [`REFUSAL_TIMEOUT`], and by the session's
/// limits and budget.
///
/// Over the session's share, the request is answered with the refusal
/// [`refusal_response`] gives, and a frame longer than one read chunk is not
/// read at all. At the process's pool capacity, an exec check or allowlist op
/// sent as the first frame is answered as a served connection's would be (see
/// [`Refusal::ProcessPool`]); anything else, a handshake included, is refused.
async fn answer_refused<S, F, Fut>(mut stream: S, refusal: Refusal, session: &Session<F>)
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: Fn(Request) -> Fut,
    Fut: Future<Output = Option<Response>>,
{
    let limits = match refusal {
        // No frame this reads is longer than one chunk, so none draws on the
        // (empty) budget below.
        Refusal::SessionShare => ServerLimits {
            max_frame_bytes: FRAME_READ_CHUNK_BYTES,
            max_buffered_bytes: 0,
            frame_read_timeout: REFUSAL_TIMEOUT,
            ..session.limits
        },
        Refusal::ProcessPool => ServerLimits {
            frame_read_timeout: REFUSAL_TIMEOUT,
            ..session.limits
        },
    };
    let no_budget = Arc::new(Semaphore::new(0));
    let budget = match refusal {
        Refusal::SessionShare => &no_budget,
        Refusal::ProcessPool => &session.budget,
    };
    let answer = async {
        let (request, held) =
            match read_request(&mut stream, &limits, budget, std::future::pending()).await {
                Ok(Incoming::Request { request, held }) => (request, held),
                Ok(Incoming::OverBudget { kind, cost }) => {
                    // Over its own share, the share is what the session is
                    // told of, whatever else its request would have cost.
                    let reason = match refusal {
                        Refusal::ProcessPool => over_budget_reason(cost, &session.limits),
                        Refusal::SessionShare => refusal.reason(session),
                    };
                    if let Some(response) = refusal_response(kind, &reason) {
                        let _ = write_response(&mut stream, &response).await;
                    }
                    return;
                }
                _ => return,
            };
        let judged_anyway = refusal == Refusal::ProcessPool
            && matches!(
                request,
                Request::ExecCheck(_)
                    | Request::AllowlistInsert(_)
                    | Request::AllowlistMatchConsume(_)
            );
        let response = if judged_anyway {
            session.dispatch.answer(request).await
        } else {
            let response = refusal_response(RequestKind::of(&request), &refusal.reason(session));
            drop(request);
            response
        };
        // As for a served connection: nothing the request cost waits on the
        // client reading its answer.
        drop(held);
        if let Some(response) = response {
            let _ = write_response(&mut stream, &response).await;
        }
    };
    let _ = tokio::time::timeout(REFUSAL_TIMEOUT, answer).await;
}

/// The answer a refused connection's first request gets: "no", in the form
/// each request's client fails safe on. A failed handshake leaves the thread
/// untraced; a denied exec check refuses the exec (fail closed, as a server
/// with no policy does); no route runs the command locally; a notification
/// gets no answer, as always.
fn refusal_response(kind: RequestKind, reason: &str) -> Option<Response> {
    match kind {
        RequestKind::Handshake => Some(Response::Handshake(HandshakeResponse {
            success: false,
            error_message: Some(reason.as_bytes().to_vec()),
        })),
        RequestKind::ExecCheck => Some(Response::ExecCheck(ExecCheckResponse {
            allow: false,
            reason: reason.as_bytes().to_vec(),
            policy_version: REMOVAL_POLICY_VERSION,
        })),
        RequestKind::AllowlistInsert => Some(Response::AllowlistInsert(AllowlistInsertResponse {
            inserted: false,
        })),
        RequestKind::AllowlistMatchConsume => Some(Response::AllowlistMatchConsume(
            AllowlistMatchConsumeResponse { route: false },
        )),
        RequestKind::CommandStart
        | RequestKind::CommandChunk
        | RequestKind::CommandEnd
        | RequestKind::FileWrite => None,
    }
}

/// Whether an `accept` failure is about this moment rather than the
/// listener, so that the accept loop waits and tries again (see
/// [`ACCEPT_RETRY_FIRST_DELAY`]) instead of stopping:
///
/// - the process or the system out of a resource: descriptors (`EMFILE`,
///   `ENFILE`), socket buffers (`ENOBUFS`) or memory (`ENOMEM`);
/// - a connection that went away before it was accepted (`ECONNABORTED`,
///   `ECONNRESET`);
/// - a call interrupted by a signal (`EINTR`), or one that found nothing
///   to accept after all (`EAGAIN`).
///
/// Anything else stops the server ([`ServerError::ListenerFailed`]), and
/// first of all the failures that say the listener itself is unusable: its
/// descriptor closed (`EBADF`), not a socket (`ENOTSOCK`), not listening
/// (`EINVAL`), or not a stream socket (`EOPNOTSUPP`); see `accept(2)`,
/// <https://man7.org/linux/man-pages/man2/accept.2.html>. A failure not
/// known to pass is not waited out either: retrying it forever would hide a
/// server that no longer serves, while stopping fails closed and says why.
fn is_transient_accept_error(error: &std::io::Error) -> bool {
    // These three have no `ErrorKind` of their own; the rest are told by
    // theirs, which `std` maps from `ENOMEM`, `ECONNABORTED`, `ECONNRESET`,
    // `EINTR` and `EAGAIN`, and which a named pipe's failures carry on
    // Windows too.
    #[cfg(unix)]
    if matches!(
        error.raw_os_error(),
        Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS)
    ) {
        return true;
    }
    matches!(
        error.kind(),
        std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::OutOfMemory
    )
}

/// A run of transient `accept` failures in a row: how many there have been,
/// and how long to wait before the next attempt.
#[derive(Debug, Default)]
struct AcceptBackoff {
    /// The last wait, while the failures continue; `None` once a connection
    /// has been accepted.
    wait: Option<Duration>,
    /// Failures since the last accepted connection.
    failures: u64,
}

impl AcceptBackoff {
    /// One more failure: how long to wait before trying again. That is
    /// [`ACCEPT_RETRY_FIRST_DELAY`] the first time, and twice the last wait
    /// after that, but never more than [`ACCEPT_RETRY_MAX_DELAY`].
    fn failed(&mut self) -> Duration {
        let wait = self.wait.map_or(ACCEPT_RETRY_FIRST_DELAY, |last| {
            last.saturating_mul(2).min(ACCEPT_RETRY_MAX_DELAY)
        });
        self.wait = Some(wait);
        self.failures = self.failures.saturating_add(1);
        wait
    }

    /// A connection was accepted, so the next failure starts a new run.
    /// Returns how many failures the run that ended had.
    fn succeeded(&mut self) -> u64 {
        self.wait = None;
        std::mem::take(&mut self.failures)
    }
}

/// Where a server takes its connections from: its session's listener or,
/// in this crate's tests, a listener whose accepts fail on cue
/// (`accept_tests`).
trait Accept {
    /// The next connection, or why `accept` could not take one.
    fn accept(&mut self) -> impl Future<Output = std::io::Result<ah_ipc::BoxedIpcStream>> + Send;
}

impl Accept for PlatformListener {
    fn accept(&mut self) -> impl Future<Output = std::io::Result<ah_ipc::BoxedIpcStream>> + Send {
        PlatformListener::accept(self)
    }
}

impl Drop for CommandTraceServer {
    fn drop(&mut self) {
        // Clean up the socket file when the server is dropped
        #[cfg(unix)]
        if self.socket_path.exists() {
            let _ = std::fs::remove_file(&self.socket_path);
        }
    }
}

/// Test utilities for the command trace server
pub mod test_utils {
    use super::*;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    /// A running command-trace server that answers the exec-time veto from a
    /// [`RemovalPolicy`], for tests that drive the real shim.
    ///
    /// It owns a thread with its own Tokio runtime, so a test that is not
    /// itself async (the sandboxed safety-harness tests are not) can start
    /// one, run a shimmed command against it, and then [`stop`](Self::stop) it
    /// — which is also how a test proves the shim **fails closed** when the
    /// server is gone.
    pub struct ExecCheckServer {
        socket_path: std::path::PathBuf,
        shutdown: Option<oneshot::Sender<()>>,
        thread: Option<std::thread::JoinHandle<()>>,
        /// Every request other than a handshake or an exec check, in arrival
        /// order — the `CommandStart`s a shimmed process self-reports, so a
        /// test can tell a hooked child from one that lost the shim.
        received: Arc<std::sync::Mutex<Vec<Request>>>,
    }

    /// How long [`ExecCheckServer::stop`] waits for the server thread before
    /// it reports a failure instead of waiting on.
    ///
    /// The thread's work after the shutdown signal is bounded by the accept
    /// loop's own 100 ms poll plus a Tokio runtime drop, so this is two
    /// orders of magnitude of headroom — a budget that is exceeded means
    /// something is wedged, not slow.
    pub const STOP_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);

    impl ExecCheckServer {
        /// Bind `socket_path` and serve `policy` until [`stop`](Self::stop)
        /// or drop. Returns once the socket accepts a connection, so a caller
        /// never races the listener.
        pub fn start(
            socket_path: impl Into<std::path::PathBuf>,
            policy: RemovalPolicy,
        ) -> std::io::Result<Self> {
            let socket_path = socket_path.into();
            let (shutdown_tx, shutdown_rx) = oneshot::channel();
            let serve_path = socket_path.clone();
            let received: Arc<std::sync::Mutex<Vec<Request>>> = Arc::default();
            let record = Arc::clone(&received);
            let thread = std::thread::Builder::new().name("exec-check-server".to_string()).spawn(
                move || {
                    let runtime =
                        match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                            Ok(runtime) => runtime,
                            Err(e) => {
                                error!(error = %e, "exec-check server runtime");
                                return;
                            }
                        };
                    runtime.block_on(async move {
                        let mut server =
                            CommandTraceServer::new(&serve_path).with_exec_policy(policy);
                        // Everything but ExecCheck is a notification here: the
                        // server answers the handshake and records the rest.
                        let handler = move |request: Request| {
                            let record = Arc::clone(&record);
                            async move {
                                match request {
                                    Request::Handshake(_) => Some(Response::Handshake(
                                        ah_command_trace_proto::HandshakeResponse {
                                            success: true,
                                            error_message: None,
                                        },
                                    )),
                                    other => {
                                        if let Ok(mut list) = record.lock() {
                                            list.push(other);
                                        }
                                        None
                                    }
                                }
                            }
                        };
                        if let Err(e) = server.run(handler, shutdown_rx).await {
                            error!(error = ?e, "exec-check server stopped");
                        }
                    });
                },
            )?;
            let server = Self {
                socket_path,
                shutdown: Some(shutdown_tx),
                thread: Some(thread),
                received,
            };
            server.wait_until_listening()?;
            Ok(server)
        }

        /// The socket the shim connects to (`AH_CMDTRACE_SOCKET`).
        pub fn socket_path(&self) -> &Path {
            &self.socket_path
        }

        /// A snapshot of the notifications received so far (everything but
        /// handshakes and exec checks), in arrival order.
        pub fn received(&self) -> Vec<Request> {
            self.received.lock().map(|list| list.clone()).unwrap_or_default()
        }

        /// The `CommandStart`s received so far.
        pub fn command_starts(&self) -> Vec<ah_command_trace_proto::CommandStart> {
            self.received()
                .into_iter()
                .filter_map(|request| match request {
                    Request::CommandStart(start) => Some(start),
                    _ => None,
                })
                .collect()
        }

        /// Stop serving and wait **up to [`STOP_BUDGET`]** for the thread,
        /// then remove the socket file, so a later connect fails the way a
        /// dead server's does.
        ///
        /// Calling this twice is a no-op the second time; so is calling it
        /// after a `stop` that timed out.
        ///
        /// # Errors
        ///
        /// The server thread did not end within [`STOP_BUDGET`], or ended by
        /// panicking. Either is a failure of the server, not a condition to
        /// continue past: a caller that owns a veto whose server will not
        /// stop has no veto, and must fail rather than proceed.
        ///
        /// It deliberately does **not** block until the thread ends. An
        /// unbounded `JoinHandle::join` on a teardown path is what left 22
        /// orphaned safety-harness test processes parked in `futex_do_wait`
        /// for 2 days 19 hours, holding their temporary directories open;
        /// see `milestones/2026-10-17-Agent-Safety-Prompts.milestones.org`
        /// § S4.
        pub fn stop(&mut self) -> Result<(), String> {
            if let Some(shutdown) = self.shutdown.take() {
                let _ = shutdown.send(());
            }
            let outcome = match self.thread.take() {
                Some(thread) => ah_proc_contain::join_within(
                    thread,
                    STOP_BUDGET,
                    &format!(
                        "the exec-check server thread on {}",
                        self.socket_path.display()
                    ),
                ),
                // Already stopped.
                None => Ok(()),
            };
            #[cfg(unix)]
            let _ = std::fs::remove_file(&self.socket_path);
            outcome
        }

        #[cfg(unix)]
        fn wait_until_listening(&self) -> std::io::Result<()> {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                if std::os::unix::net::UnixStream::connect(&self.socket_path).is_ok() {
                    return Ok(());
                }
                if std::time::Instant::now() >= deadline {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!(
                            "the exec-check server did not start listening on {}",
                            self.socket_path.display()
                        ),
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }

        #[cfg(not(unix))]
        fn wait_until_listening(&self) -> std::io::Result<()> {
            std::thread::sleep(std::time::Duration::from_millis(200));
            Ok(())
        }
    }

    impl Drop for ExecCheckServer {
        fn drop(&mut self) {
            // Fail closed, and fail visibly: a server that would not stop is
            // reported as the failure it is. Not while already unwinding,
            // where a second panic aborts the process and destroys the
            // original failure's message.
            if let Err(error) = self.stop() {
                if std::thread::panicking() {
                    error!(error = %error, "exec-check server would not stop");
                } else {
                    panic!("{error}");
                }
            }
        }
    }

    /// A test server that collects received requests for inspection
    #[derive(Clone)]
    pub struct TestServer {
        socket_path: std::path::PathBuf,
        received_requests: Arc<Mutex<Vec<Request>>>,
    }

    impl TestServer {
        /// Create a new test server
        pub fn new<P: AsRef<Path>>(socket_path: P) -> Self {
            Self {
                socket_path: socket_path.as_ref().to_path_buf(),
                received_requests: Arc::new(Mutex::new(Vec::new())),
            }
        }

        /// Get the collected requests (for test assertions)
        pub async fn get_requests(&self) -> Vec<Request> {
            self.received_requests.lock().await.clone()
        }

        /// Run the server for 30 seconds, collecting all requests and
        /// responding with success to handshakes. A test that needs the
        /// recorder for longer uses [`Self::serve`]: once this returns, the
        /// socket is gone until the server runs again, and every connection
        /// attempted meanwhile is refused.
        pub async fn run(&self) -> Result<(), ServerError> {
            match tokio::time::timeout(std::time::Duration::from_secs(30), self.serve()).await {
                Ok(result) => result,
                Err(_) => {
                    // Give a moment for the dropped server's connections to close
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    Ok(())
                }
            }
        }

        /// Serve, collecting all requests and responding with success to
        /// handshakes, until the future is dropped or the listener fails.
        pub async fn serve(&self) -> Result<(), ServerError> {
            let mut server = CommandTraceServer::new(&self.socket_path);
            let requests = Arc::clone(&self.received_requests);

            // Create shutdown channel
            let (shutdown_tx, shutdown_rx) = oneshot::channel();

            let handler = move |request: Request| {
                let requests = Arc::clone(&requests);
                async move {
                    requests.lock().await.push(request.clone());

                    // Auto-respond to handshake requests (other requests are one-way notifications)
                    match request {
                        Request::Handshake(_) => Some(Response::Handshake(
                            ah_command_trace_proto::HandshakeResponse {
                                success: true,
                                error_message: None,
                            },
                        )),
                        // All other message types are notifications (no response needed)
                        Request::CommandStart(_)
                        | Request::CommandChunk(_)
                        | Request::CommandEnd(_)
                        | Request::FileWrite(_)
                        | Request::AllowlistInsert(_)
                        | Request::AllowlistMatchConsume(_)
                        | Request::ExecCheck(_) => None,
                    }
                }
            };

            // The server stops once the sender is dropped, so it is held
            // for as long as the server runs.
            let result = server.run(handler, shutdown_rx).await;
            drop(shutdown_tx);
            result
        }
    }
}

/// The two decisions the limits make without a socket: which `accept`
/// failures the server waits out, and what an over-cap connection's first
/// request is told. The limits themselves are driven over real sockets in
/// `tests/connection_and_frame_limits.rs` and `tests/frame_allocation.rs`.
#[cfg(test)]
mod limit_tests {
    use super::*;
    use ah_command_trace_proto::{
        AllowlistInsert, AllowlistMatchConsume, CommandEnd, ExecCheckRequest, HandshakeMessage,
    };
    use std::io::{Error, ErrorKind};

    /// Out of descriptors, buffers or memory, interrupted, or a connection
    /// gone before it was accepted: the listener is fine, so the server
    /// waits and accepts again. A listener that is itself unusable, and
    /// anything else, ends it.
    #[test]
    fn transient_accept_failures_are_waited_out_and_others_end_the_server() {
        #[cfg(unix)]
        {
            for (errno, name) in [
                (libc::EMFILE, "EMFILE"),
                (libc::ENFILE, "ENFILE"),
                (libc::ENOBUFS, "ENOBUFS"),
                (libc::ENOMEM, "ENOMEM"),
                (libc::ECONNABORTED, "ECONNABORTED"),
                (libc::ECONNRESET, "ECONNRESET"),
                (libc::EINTR, "EINTR"),
                (libc::EAGAIN, "EAGAIN"),
            ] {
                assert!(
                    is_transient_accept_error(&Error::from_raw_os_error(errno)),
                    "{name} is waited out"
                );
            }
            for (errno, name) in [
                (libc::EBADF, "EBADF"),
                (libc::EINVAL, "EINVAL"),
                (libc::ENOTSOCK, "ENOTSOCK"),
                (libc::EOPNOTSUPP, "EOPNOTSUPP"),
            ] {
                assert!(
                    !is_transient_accept_error(&Error::from_raw_os_error(errno)),
                    "{name} ends the server"
                );
            }
        }
        for kind in [
            ErrorKind::ConnectionAborted,
            ErrorKind::ConnectionReset,
            ErrorKind::Interrupted,
            ErrorKind::OutOfMemory,
        ] {
            assert!(is_transient_accept_error(&Error::from(kind)), "{kind:?}");
        }
        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::NotFound,
            ErrorKind::InvalidInput,
            ErrorKind::AddrInUse,
        ] {
            assert!(!is_transient_accept_error(&Error::from(kind)), "{kind:?}");
        }
    }

    /// While accepts keep failing, each wait is twice the last, from 5 ms
    /// up to 1 s; an accepted connection starts the next run from 5 ms.
    #[test]
    fn each_retry_of_a_failing_accept_waits_twice_as_long_up_to_a_second() {
        let mut backoff = AcceptBackoff::default();
        let waits: Vec<u128> = (0..10).map(|_| backoff.failed().as_millis()).collect();
        assert_eq!(waits, [5, 10, 20, 40, 80, 160, 320, 640, 1000, 1000]);
        assert_eq!(
            backoff.succeeded(),
            10,
            "the failures of the run that ended"
        );
        assert_eq!(backoff.failed(), ACCEPT_RETRY_FIRST_DELAY);
        assert_eq!(backoff.failed(), 2 * ACCEPT_RETRY_FIRST_DELAY);
        assert_eq!(backoff.succeeded(), 2);
    }

    /// Each request that expects an answer is told no in its own form, the
    /// one its client already fails safe on; a notification gets none.
    #[test]
    fn a_refused_request_is_answered_no_in_the_form_its_client_fails_safe_on() {
        let reason = "at the limit";
        let handshake = Request::Handshake(HandshakeMessage {
            version: b"1.0".to_vec(),
            pid: 1,
            platform: b"linux".to_vec(),
        });
        match refusal_response(RequestKind::of(&handshake), reason) {
            Some(Response::Handshake(answer)) => {
                assert!(!answer.success);
                assert_eq!(answer.error_message.as_deref(), Some(reason.as_bytes()));
            }
            other => panic!("expected a failed handshake, got {other:?}"),
        }
        let exec_check = Request::ExecCheck(ExecCheckRequest {
            command_id: 0,
            pid: 1,
            ppid: 0,
            cwd: b"/".to_vec(),
            executable: b"rm".to_vec(),
            args: vec![b"rm".to_vec(), b"-rf".to_vec(), b"build".to_vec()],
            session_id: Vec::new(),
        });
        match refusal_response(RequestKind::of(&exec_check), reason) {
            Some(Response::ExecCheck(verdict)) => {
                assert!(!verdict.allow, "a refused exec check must fail closed");
                assert_eq!(verdict.reason, reason.as_bytes());
                assert_eq!(verdict.policy_version, REMOVAL_POLICY_VERSION);
            }
            other => panic!("expected a denial, got {other:?}"),
        }
        let insert = Request::AllowlistInsert(AllowlistInsert {
            command: b"printf remote-only".to_vec(),
            cwd: None,
            tool_use_id: None,
        });
        assert!(matches!(
            refusal_response(RequestKind::of(&insert), reason),
            Some(Response::AllowlistInsert(AllowlistInsertResponse {
                inserted: false
            }))
        ));
        let matched = Request::AllowlistMatchConsume(AllowlistMatchConsume {
            command: b"printf remote-only".to_vec(),
        });
        assert!(matches!(
            refusal_response(RequestKind::of(&matched), reason),
            Some(Response::AllowlistMatchConsume(
                AllowlistMatchConsumeResponse { route: false }
            ))
        ));
        let end = Request::CommandEnd(CommandEnd {
            command_id: 0,
            exit_code: 0,
            signal: 0,
            end_time_ns: 0,
        });
        assert!(refusal_response(RequestKind::of(&end), reason).is_none());
    }
}

#[cfg(test)]
mod allowlist_op_tests {
    use super::*;
    use ah_command_trace_proto::{AllowlistInsert, AllowlistMatchConsume};

    fn shared() -> SharedAllowlist {
        Arc::new(Mutex::new(Allowlist::new()))
    }

    fn insert(list: &SharedAllowlist, command: &str) -> bool {
        let req = Request::AllowlistInsert(AllowlistInsert {
            command: command.as_bytes().to_vec(),
            cwd: None,
            tool_use_id: None,
        });
        match handle_allowlist_request(list, &req) {
            Some(Response::AllowlistInsert(r)) => r.inserted,
            other => panic!("expected AllowlistInsert response, got {other:?}"),
        }
    }

    fn match_consume(list: &SharedAllowlist, command: &str) -> bool {
        let req = Request::AllowlistMatchConsume(AllowlistMatchConsume {
            command: command.as_bytes().to_vec(),
        });
        match handle_allowlist_request(list, &req) {
            Some(Response::AllowlistMatchConsume(r)) => r.route,
            other => panic!("expected AllowlistMatchConsume response, got {other:?}"),
        }
    }

    /// Insert is idempotent by signature: the first insert reports `inserted =
    /// true`, a second insert of the same command reports `false`.
    #[test]
    fn insert_is_idempotent() {
        let list = shared();
        assert!(insert(&list, "printf remote-only"));
        assert!(!insert(&list, "printf remote-only"));
        assert_eq!(list.lock().unwrap().len(), 1);
    }

    /// match_and_consume on an empty allowlist returns Local (route = false).
    #[test]
    fn match_consume_empty_returns_local() {
        let list = shared();
        assert!(!match_consume(&list, "git status"));
    }

    /// match_and_consume on a miss returns Local and does not consume.
    #[test]
    fn match_consume_miss_returns_local() {
        let list = shared();
        insert(&list, "printf remote-only");
        assert!(!match_consume(&list, "/usr/bin/node index.js"));
        assert_eq!(list.lock().unwrap().len(), 1);
    }

    /// match_and_consume removes the entry on a hit (Route), and a SECOND
    /// match_and_consume of the same command afterwards returns Local — proving
    /// consumption. This is the core consume-on-match behavior.
    #[test]
    fn match_consume_removes_on_hit_and_second_is_local() {
        let list = shared();
        insert(&list, "printf remote-only");
        // First hit routes and consumes.
        assert!(match_consume(&list, "printf remote-only < /dev/null"));
        assert_eq!(list.lock().unwrap().len(), 0);
        // Second attempt: consumed already → Local.
        assert!(!match_consume(&list, "printf remote-only < /dev/null"));
    }

    /// A non-allowlist request (e.g. a Handshake) is not handled by the allowlist
    /// authority; it returns `None` so the caller delegates to the user handler.
    #[test]
    fn non_allowlist_request_is_delegated() {
        let list = shared();
        let req = Request::Handshake(ah_command_trace_proto::HandshakeMessage {
            version: b"1.0".to_vec(),
            pid: 1,
            platform: b"linux".to_vec(),
        });
        assert!(handle_allowlist_request(&list, &req).is_none());
    }
}

/// The exec-time veto's **dispatch**, over a real socket: who answers an
/// [`Request::ExecCheck`], and what a server with no policy answers.
///
/// The policy's own verdicts are [`exec_policy`]'s table test; these two cases
/// are about the server around it, which is the other half of the spec's
/// "fail closed" claim — a shim is blocked on this answer with a
/// destructive-class command in hand.
/// @spec specs/Agent-Safety-Prompts.md § "Exec-time veto" ("Fail closed")
#[cfg(all(test, unix))]
mod exec_check_dispatch_tests {
    use super::*;
    use ah_command_trace_proto::{ExecCheckRequest, ExecCheckResponse, command_id_for_pid};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixStream;

    /// A user handler that says **yes** to an exec check. Nothing may ever see
    /// this verdict: the dispatch answers the veto ahead of the handler, so a
    /// reply carrying this reason would mean the handler won the race for it.
    async fn permissive_handler(request: Request) -> Option<Response> {
        match request {
            Request::ExecCheck(_) => Some(Response::ExecCheck(ExecCheckResponse {
                allow: true,
                reason: b"the user handler answered".to_vec(),
                policy_version: 0,
            })),
            _ => None,
        }
    }

    /// Ask one exec check of a server built with `policy`, over a real
    /// socket, and return the verdict it sent back.
    async fn verdict_from(
        policy: Option<RemovalPolicy>,
        executable: &str,
        argv: &[&str],
        cwd: &Path,
    ) -> ExecCheckResponse {
        let dir = tempfile::tempdir().expect("a temporary directory for the socket");
        let socket = dir.path().join("v.sock");
        let mut server = CommandTraceServer::new(&socket);
        if let Some(policy) = policy {
            server = server.with_exec_policy(policy);
        }
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let serving =
            tokio::spawn(async move { server.run(permissive_handler, shutdown_rx).await });

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut stream = loop {
            match UnixStream::connect(&socket).await {
                Ok(stream) => break stream,
                Err(e) => {
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "the server never started listening on {}: {e}",
                        socket.display()
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }
        };

        let request = Request::ExecCheck(ExecCheckRequest {
            command_id: command_id_for_pid(4242),
            pid: 4242,
            ppid: 4241,
            cwd: cwd.as_os_str().as_encoded_bytes().to_vec(),
            executable: executable.as_bytes().to_vec(),
            args: argv.iter().map(|word| word.as_bytes().to_vec()).collect(),
            session_id: b"dispatch-test".to_vec(),
        });
        let bytes = encode_ssz(&request);
        stream
            .write_all(&(bytes.len() as u32).to_le_bytes())
            .await
            .expect("send the request length");
        stream.write_all(&bytes).await.expect("send the request");
        stream.flush().await.expect("flush");

        let mut len = [0u8; 4];
        stream.read_exact(&mut len).await.expect("read the response length");
        let mut payload = vec![0u8; u32::from_le_bytes(len) as usize];
        stream.read_exact(&mut payload).await.expect("read the response");
        let response: Response = decode_ssz(&payload).expect("decode the response");
        drop(stream);
        let _ = shutdown_tx.send(());
        let _ = serving.await;
        match response {
            Response::ExecCheck(response) => response,
            other => panic!("expected an ExecCheck response, got {other:?}"),
        }
    }

    /// A server with **no** removal policy attached still answers — with a
    /// denial. The command here is one a policy would have allowed, so the
    /// refusal is about the missing policy and nothing else.
    #[tokio::test]
    async fn a_server_with_no_policy_denies_an_exec_check() {
        let workspace = tempfile::tempdir().expect("a workspace");
        let target = workspace.path().join("build");
        let response = verdict_from(
            None,
            "rm",
            &["rm", "-rf", &target.display().to_string()],
            workspace.path(),
        )
        .await;
        assert!(
            !response.allow,
            "a server that cannot judge a destructive-class command must refuse it"
        );
        assert_eq!(String::from_utf8_lossy(&response.reason), NO_POLICY_REASON);
        assert_eq!(response.policy_version, REMOVAL_POLICY_VERSION);
    }

    /// With a policy attached, the policy answers — ahead of the user
    /// handler, whose permissive verdict never reaches the shim. Both
    /// directions are asserted, so "the dispatch denies everything" cannot
    /// pass this.
    #[tokio::test]
    async fn the_policy_answers_ahead_of_the_user_handler() {
        let workspace = tempfile::tempdir().expect("a workspace");
        let root = verdict_from(
            Some(RemovalPolicy::for_workspace(workspace.path())),
            "rm",
            &["rm", "-rf", "/"],
            workspace.path(),
        )
        .await;
        assert!(!root.allow, "{}", String::from_utf8_lossy(&root.reason));
        assert!(
            String::from_utf8_lossy(&root.reason).contains("the filesystem root"),
            "the policy must be the one that answered: {}",
            String::from_utf8_lossy(&root.reason)
        );

        let inside = verdict_from(
            Some(RemovalPolicy::for_workspace(workspace.path())),
            "rm",
            &["rm", "-rf", "./build"],
            workspace.path(),
        )
        .await;
        assert!(inside.allow, "{}", String::from_utf8_lossy(&inside.reason));
        // The handler's allow carries a reason; the policy's does not. An
        // empty reason is therefore the proof of who answered.
        assert!(
            inside.reason.is_empty(),
            "the user handler answered instead of the policy: {}",
            String::from_utf8_lossy(&inside.reason)
        );
    }
}

/// What a served connection holds while its client does not read an answer:
/// nothing the request cost, and the connection itself only until
/// [`ServerLimits::response_write_timeout`]. Driven over an in-memory duplex
/// whose 16-byte buffer the answer does not fit into, so the answer's write
/// stalls exactly as one to a client that has stopped reading does.
#[cfg(test)]
mod answer_write_tests {
    use super::*;
    use ah_command_trace_proto::ExecCheckRequest;

    const BUDGET: usize = 1 << 20;

    /// An exec check whose decoded form the budget counts (4,000 one-byte
    /// arguments decode to well over [`DECODED_REQUEST_EXEMPT_BYTES`]) while
    /// its frame, about 20 KB, is within one read chunk and so draws nothing.
    fn wide_exec_check() -> Request {
        Request::ExecCheck(ExecCheckRequest {
            command_id: 1,
            pid: 1,
            ppid: 0,
            cwd: b"/".to_vec(),
            executable: b"rm".to_vec(),
            args: vec![b"x".to_vec(); 4000],
            session_id: Vec::new(),
        })
    }

    pub(super) fn frame(request: &Request) -> Vec<u8> {
        let body = encode_ssz(request);
        let mut frame = u32::try_from(body.len()).expect("frame length").to_le_bytes().to_vec();
        frame.extend_from_slice(&body);
        frame
    }

    /// A byte string is counted at its capacity, not its length: the
    /// decoder leaves a buffer up to twice as long as what it holds.
    #[test]
    fn a_byte_string_is_counted_at_its_capacity() {
        let mut data = Vec::with_capacity(4096);
        data.extend_from_slice(&[b'x'; 1000]);
        let chunk = Request::CommandChunk(ah_command_trace_proto::CommandChunk {
            command_id: 1,
            stream_type: 1,
            sequence_no: 0,
            data,
            pty_offset: None,
            timestamp_ns: 0,
        });
        assert_eq!(
            decoded_request_bytes(&chunk),
            std::mem::size_of::<Request>() + heap_bytes(4096)
        );

        // And what the decoder leaves is what is counted.
        let decoded: Request = decode_ssz(&encode_ssz(&chunk)).expect("decode the chunk");
        let Request::CommandChunk(decoded_chunk) = &decoded else {
            panic!("decoded {decoded:?}");
        };
        assert!(decoded_chunk.data.capacity() >= 1000);
        assert_eq!(
            decoded_request_bytes(&decoded),
            std::mem::size_of::<Request>() + heap_bytes(decoded_chunk.data.capacity())
        );
    }

    /// One warning per window, however many denials: the first, then the
    /// first after the window with the count left out in between.
    #[test]
    fn denials_are_logged_once_per_window_with_the_count_left_out() {
        let log = RateLimitedLog::default();
        let start = Instant::now();
        assert_eq!(log.note(start), Some(0));
        for millis in 1..=1000 {
            assert_eq!(log.note(start + Duration::from_millis(millis)), None);
        }
        assert_eq!(log.note(start + RATE_LIMITED_LOG_WINDOW), Some(1000));
        assert_eq!(
            log.note(start + RATE_LIMITED_LOG_WINDOW + Duration::from_millis(1)),
            None
        );
    }

    #[test]
    fn a_one_byte_string_is_counted_as_the_32_bytes_it_occupies() {
        assert_eq!(heap_bytes(0), 0);
        assert_eq!(heap_bytes(1), 32);
        assert_eq!(heap_bytes(16), 32);
        assert_eq!(heap_bytes(17), 48);
        assert_eq!(heap_bytes(usize::MAX), usize::MAX);
    }

    #[tokio::test]
    async fn an_answer_the_client_does_not_read_holds_no_budget_and_is_given_up_on() {
        let limits = ServerLimits {
            max_buffered_bytes: BUDGET,
            response_write_timeout: Duration::from_millis(300),
            ..ServerLimits::default()
        };
        let request = wide_exec_check();
        let decoded = decoded_request_bytes(&request);
        assert!(
            decoded > DECODED_REQUEST_EXEMPT_BYTES && decoded < BUDGET,
            "the request must be one the budget counts and holds: {decoded} bytes"
        );
        let session = Session {
            // No policy: the exec check is answered with a denial whose
            // reason is far longer than the duplex's buffer.
            dispatch: Dispatch {
                handler: |_request: Request| std::future::ready(None::<Response>),
                allowlist: None,
                exec_policy: None,
            },
            limits,
            budget: Arc::new(Semaphore::new(BUDGET)),
            reclaims: Reclaims::default(),
            denials: RateLimitedLog::default(),
            share: 1,
            pool_capacity: 1,
        };
        let (mut client, server) = tokio::io::duplex(16);
        let connection = handle_connection(server, &session);
        tokio::pin!(connection);
        let sent = frame(&request);
        tokio::select! {
            ended = &mut connection => panic!("the connection ended before its request was sent: {ended:?}"),
            sent = client.write_all(&sent) => sent.expect("send the request"),
        }

        // The server reads the rest, decodes, answers, and stalls writing an
        // answer nobody reads. The connection's future is not polled while
        // the budget is looked at, so the deadline cannot pass in between.
        let stalled = tokio::time::timeout(Duration::from_millis(100), &mut connection).await;
        assert!(
            stalled.is_err(),
            "the connection ended although its answer was never read: {stalled:?}"
        );
        assert_eq!(
            session.budget.available_permits(),
            BUDGET,
            "a client that does not read its answer still holds its request's {decoded} \
             bytes of the session's budget"
        );

        let ended = tokio::time::timeout(Duration::from_secs(10), &mut connection).await.expect(
            "the server is still waiting, past its deadline, for a client that does not read",
        );
        match ended {
            Err(ServerError::Io(e)) if e.kind() == std::io::ErrorKind::TimedOut => {}
            other => panic!("expected the answer's write to time out, got {other:?}"),
        }
        drop(client);
    }
}

/// The accept loop over a real listener whose accepts fail on cue. A
/// transient failure is waited out, and the server serves again; a listener
/// that failed for good stops the server, says why, and takes the session's
/// connections down with it.
#[cfg(all(test, unix))]
mod accept_tests {
    use super::answer_write_tests::frame;
    use super::*;
    use ah_command_trace_proto::ExecCheckRequest;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::UnixStream;
    use tokio::sync::oneshot;

    /// What one `accept` of a [`Scripted`] listener does.
    enum Step {
        /// Pass the accept to the real listener.
        Pass,
        /// Fail at once with this OS error, as `accept(2)` does.
        Fail(i32),
        /// Fail with this OS error once the cue is sent.
        FailWhen(oneshot::Receiver<()>, i32),
    }

    /// A real listener whose accepts follow a script, a step each. Once the
    /// script is done, every accept passes to the listener.
    struct Scripted {
        listener: PlatformListener,
        script: VecDeque<Step>,
        /// How many accepts the server has started.
        attempts: Arc<AtomicUsize>,
    }

    impl Accept for Scripted {
        fn accept(
            &mut self,
        ) -> impl Future<Output = std::io::Result<ah_ipc::BoxedIpcStream>> + Send {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            let step = self.script.pop_front().unwrap_or(Step::Pass);
            let listener = &mut self.listener;
            async move {
                match step {
                    Step::Pass => listener.accept().await,
                    Step::Fail(errno) => Err(std::io::Error::from_raw_os_error(errno)),
                    Step::FailWhen(cue, errno) => {
                        // A dropped sender fails it as well as a sent cue.
                        let _ = cue.await;
                        Err(std::io::Error::from_raw_os_error(errno))
                    }
                }
            }
        }
    }

    /// Starts a server on a listener at `socket` that follows `script`. It
    /// has no exec policy, so it answers every exec check, with a denial.
    /// Returns the server's task, its shutdown sender (the server stops when
    /// it is used or dropped) and its count of accepts.
    fn start(
        socket: &Path,
        script: impl IntoIterator<Item = Step>,
    ) -> (
        tokio::task::JoinHandle<Result<(), ServerError>>,
        oneshot::Sender<()>,
        Arc<AtomicUsize>,
    ) {
        let attempts = Arc::new(AtomicUsize::new(0));
        let listener = Scripted {
            listener: PlatformListener::bind(socket).expect("bind the test socket"),
            script: script.into_iter().collect(),
            attempts: Arc::clone(&attempts),
        };
        let mut server =
            CommandTraceServer::new(socket).with_connection_pool(ConnectionPool::new(8, 8));
        let (stop, stopped) = oneshot::channel();
        let serving = tokio::spawn(async move {
            server
                .serve(
                    listener,
                    |_request: Request| std::future::ready(None::<Response>),
                    stopped,
                )
                .await
        });
        (serving, stop, attempts)
    }

    /// Sends an exec check on `stream` and reads its answer.
    async fn exec_check(stream: &mut UnixStream) -> Response {
        let check = Request::ExecCheck(ExecCheckRequest {
            command_id: 1,
            pid: 1,
            ppid: 0,
            cwd: b"/".to_vec(),
            executable: b"rm".to_vec(),
            args: vec![b"rm".to_vec()],
            session_id: Vec::new(),
        });
        stream.write_all(&frame(&check)).await.expect("send the exec check");
        let mut prefix = [0u8; 4];
        stream.read_exact(&mut prefix).await.expect("read the answer's length");
        let mut body = vec![0u8; u32::from_le_bytes(prefix) as usize];
        stream.read_exact(&mut body).await.expect("read the answer");
        decode_ssz(&body).expect("decode the answer")
    }

    /// Out of descriptors, the server waits and tries again, twice as long
    /// each time, and serves the connection waiting in its backlog once an
    /// accept works again.
    #[tokio::test]
    async fn a_listener_out_of_descriptors_is_waited_out_and_serves_again() {
        const FAILURES: u32 = 4;
        // The waits before the fifth attempt: 5 + 10 + 20 + 40 ms.
        let waits: Duration = (0..FAILURES).map(|n| ACCEPT_RETRY_FIRST_DELAY * 2u32.pow(n)).sum();
        let dir = tempfile::tempdir().expect("a directory for the socket");
        let socket = dir.path().join("trace.sock");
        let started = Instant::now();
        let (serving, stop, attempts) =
            start(&socket, (0..FAILURES).map(|_| Step::Fail(libc::EMFILE)));

        let mut client = UnixStream::connect(&socket).await.expect("connect while accepts fail");
        let answer = tokio::time::timeout(Duration::from_secs(10), exec_check(&mut client))
            .await
            .expect("the server never served the connection once accepting worked again");
        let elapsed = started.elapsed();
        assert!(
            matches!(answer, Response::ExecCheck(_)),
            "expected an exec check's answer, got {answer:?}"
        );
        assert!(
            elapsed >= waits,
            "answered {elapsed:?} after the first failure, before the {waits:?} its \
             {FAILURES} failures wait: the server tried again without waiting"
        );
        let tries = attempts.load(Ordering::SeqCst);
        assert!(
            (FAILURES as usize + 1..=FAILURES as usize + 2).contains(&tries),
            "{tries} accepts for {FAILURES} failures and one connection"
        );

        stop.send(()).expect("the server is still running");
        let ended = tokio::time::timeout(Duration::from_secs(10), serving)
            .await
            .expect("the server did not stop when told to")
            .expect("the server's task");
        assert!(ended.is_ok(), "the server ended with {ended:?}");
    }

    /// A listener that failed for good stops the server at once, with that
    /// failure and the socket it was for. It is not tried again, the
    /// connection the server was serving is closed, and no new client gets
    /// in, so the session's exec checks fail closed.
    #[tokio::test]
    async fn a_listener_that_failed_for_good_stops_the_server_with_its_error() {
        let dir = tempfile::tempdir().expect("a directory for the socket");
        let socket = dir.path().join("trace.sock");
        let (fail, cue) = oneshot::channel();
        let (serving, _stop, attempts) =
            start(&socket, [Step::Pass, Step::FailWhen(cue, libc::EBADF)]);

        // Served while its listener works.
        let mut client = UnixStream::connect(&socket).await.expect("connect");
        let answer = tokio::time::timeout(Duration::from_secs(10), exec_check(&mut client))
            .await
            .expect("the server never answered");
        assert!(
            matches!(answer, Response::ExecCheck(_)),
            "expected an exec check's answer, got {answer:?}"
        );

        // Then the listener's descriptor is gone.
        fail.send(()).expect("the server is waiting on its next accept");
        let ended = tokio::time::timeout(Duration::from_secs(10), serving)
            .await
            .expect("the server kept going after its listener failed for good")
            .expect("the server's task");
        let error = ended.expect_err("the server stopped without its listener's failure");
        let message = error.to_string();
        match error {
            ServerError::ListenerFailed {
                socket: failed,
                source,
            } => {
                assert_eq!(failed, socket);
                assert_eq!(source.raw_os_error(), Some(libc::EBADF), "{source}");
            }
            other => panic!("expected the listener's failure, got {other:?}"),
        }
        assert!(
            message.contains(&socket.display().to_string()) && message.contains("fail closed"),
            "the error does not say which listener failed and what that means: {message}"
        );
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            2,
            "the failed listener was tried again"
        );

        // The connection it was serving closed with it...
        let mut byte = [0u8; 1];
        let read = tokio::time::timeout(Duration::from_secs(10), client.read(&mut byte))
            .await
            .expect("the connection stayed open after its server stopped");
        assert!(
            matches!(read, Ok(0)),
            "expected the connection closed, read {read:?}"
        );
        // ...and no new client gets in.
        assert!(
            UnixStream::connect(&socket).await.is_err(),
            "a client connected to the stopped server"
        );
    }
}

#[cfg(test)]
mod price_tests {
    use super::*;
    use ah_command_trace_proto::{
        AllowlistInsert, AllowlistMatchConsume, CommandChunk, CommandEnd, CommandStart,
        ExecCheckRequest, FileWrite, HandshakeMessage,
    };

    /// `len` bytes of string.
    fn string(len: usize) -> Vec<u8> {
        vec![b'x'; len]
    }

    /// Requests of every kind, with strings around the decoder's growth
    /// steps (empty, within its first 8 bytes, one past a doubling), empty
    /// and longer lists, and both sides of every `Option`.
    fn samples() -> Vec<Request> {
        let mut requests = Vec::new();
        for len in [0usize, 1, 7, 8, 9, 16, 17, 1000, 1025] {
            requests.push(Request::Handshake(HandshakeMessage {
                version: string(len),
                pid: 7,
                platform: string(len / 2),
            }));
            requests.push(Request::CommandStart(CommandStart {
                command_id: 1,
                pid: 2,
                ppid: 3,
                cwd: string(len),
                executable: string(len + 1),
                args: (0..len.min(20)).map(string).collect(),
                env: vec![string(len); len.min(5)],
                start_time_ns: 4,
            }));
            requests.push(Request::CommandChunk(CommandChunk {
                command_id: 1,
                stream_type: 2,
                sequence_no: 3,
                data: string(len * 70),
                pty_offset: (len % 2 == 1).then_some(len as u64),
                timestamp_ns: 5,
            }));
            requests.push(Request::FileWrite(FileWrite {
                command_id: 1,
                path: string(len),
                bytes_written: 2,
                is_create: len % 2 == 0,
                timestamp_ns: 3,
            }));
            requests.push(Request::AllowlistInsert(AllowlistInsert {
                command: string(len),
                cwd: (len % 3 != 0).then(|| string(len / 3)),
                tool_use_id: (len % 2 == 0).then(|| string(len + 2)),
            }));
            requests.push(Request::AllowlistMatchConsume(AllowlistMatchConsume {
                command: string(len),
            }));
            requests.push(Request::ExecCheck(ExecCheckRequest {
                command_id: 1,
                pid: 2,
                ppid: 3,
                cwd: string(len),
                executable: string(9),
                args: vec![string(len % 4); len.min(100)],
                session_id: string(len.min(36)),
            }));
        }
        requests.push(Request::CommandEnd(CommandEnd {
            command_id: 1,
            exit_code: 2,
            signal: 3,
            end_time_ns: 4,
        }));
        requests
    }

    /// The price of every kind of request, from its frame alone, is the
    /// size [`decoded_request_bytes`] gives it once decoded, and its kind is
    /// the variant: the layouts [`price_frame`] reads are the decoder's.
    #[test]
    fn every_request_is_priced_at_its_decoded_size() {
        for request in samples() {
            let frame = encode_ssz(&request);
            let (kind, price) =
                price_frame(&frame).unwrap_or_else(|| panic!("not priced: {request:?}"));
            assert_eq!(kind, RequestKind::of(&request));
            let decoded: Request = decode_ssz(&frame).expect("decode a sample");
            assert_eq!(
                price.held,
                decoded_request_bytes(&decoded),
                "the price of a {kind:?} of {} bytes",
                frame.len()
            );
            assert!(price.peak >= price.held);
        }
    }

    /// The decoder gives a byte string the capacity [`decoded_capacity`]
    /// says, and a list of strings its item count: the two facts the price
    /// rests on, held to the decoder this crate builds with.
    #[test]
    fn the_decoder_allocates_what_the_price_assumes() {
        for len in [
            0usize, 1, 7, 8, 9, 15, 16, 17, 100, 1000, 1024, 1025, 70_000,
        ] {
            let decoded: Vec<u8> = decode_ssz(&vec![7u8; len]).expect("decode a byte string");
            assert_eq!(
                decoded.capacity(),
                decoded_capacity(len),
                "the capacity of a decoded {len}-byte string"
            );
        }
        for items in [0usize, 1, 3, 1000] {
            let list = vec![vec![1u8; 3]; items];
            let decoded: Vec<Vec<u8>> = decode_ssz(&encode_ssz(&list)).expect("decode a list");
            assert_eq!(
                decoded.capacity(),
                items,
                "the capacity of a decoded list of {items} strings"
            );
        }
    }

    /// Every frame the decoder accepts, however it was cut short or altered,
    /// is priced at exactly what it decodes to: the price never lets a frame
    /// through cheaper than its decoding, and never rejects one the decoder
    /// would take.
    #[test]
    fn any_frame_the_decoder_accepts_is_priced_at_its_decoded_size() {
        // A fixed pseudo-random sequence (a 64-bit shift-and-xor generator),
        // so a failure replays.
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut accepted = 0usize;
        let mut check = |bytes: &[u8]| {
            if let Ok(decoded) = decode_ssz::<Request>(bytes) {
                accepted += 1;
                assert_eq!(
                    price_frame(bytes).map(|(_, price)| price.held),
                    Some(decoded_request_bytes(&decoded)),
                    "a frame the decoder accepts: {bytes:02x?}"
                );
            }
        };
        for request in samples() {
            let frame = encode_ssz(&request);
            let cuts: Vec<usize> = if frame.len() <= 512 {
                (0..frame.len()).collect()
            } else {
                (0..64).map(|_| (next() as usize) % frame.len()).collect()
            };
            for cut in cuts {
                check(&frame[..cut]);
            }
            for _ in 0..64 {
                let mut altered = frame.clone();
                let at = (next() as usize) % altered.len();
                altered[at] = next() as u8;
                check(&altered);
            }
        }
        assert!(
            accepted > 1000,
            "only {accepted} altered frames decoded: too few to tell anything"
        );
    }

    /// Frames the decoder rejects for their layout are not priced: an
    /// unknown selector, a container shorter than its fixed part, a first
    /// offset past the fixed part, a list whose offsets decrease.
    #[test]
    fn a_layout_the_decoder_rejects_is_not_priced() {
        assert!(price_frame(&[]).is_none());
        assert!(price_frame(&[8]).is_none());
        let start = encode_ssz(&samples()[1]);
        assert!(price_frame(&start[..20]).is_none());
        let mut skipped = start.clone();
        skipped[1 + 16] = skipped[1 + 16].wrapping_add(4);
        assert!(price_frame(&skipped).is_none());
        assert!(decode_ssz::<Request>(&skipped).is_err());
        // An exec check whose second argument's offset runs back before the
        // first's.
        let check = Request::ExecCheck(ExecCheckRequest {
            command_id: 1,
            pid: 2,
            ppid: 3,
            cwd: string(1),
            executable: string(1),
            args: vec![string(2), string(2), string(2)],
            session_id: string(1),
        });
        let mut decreasing = encode_ssz(&check);
        let args = 1 + 32 + 1 + 1;
        decreasing[args + 4] = 0;
        assert!(price_frame(&decreasing).is_none());
        assert!(decode_ssz::<Request>(&decreasing).is_err());
    }
}
