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
use std::time::Duration;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};
use tracing::{debug, error, info, warn};

// Anti-halting subsystem for hang detection and diagnosis
pub mod anti_halting;
/// Public-telemetry-badge attribution of the commits and pull/merge requests
/// the session's traced processes create. @spec specs/Public-Telemetry-Badges.md
pub mod badge_attribution;
/// The exec-time veto's removal policy: versioned data judged over resolved
/// paths. @spec specs/Agent-Safety-Prompts.md § "The destructive class and
/// the policy"
pub mod exec_policy;
pub use anti_halting::{AgentFeedback, AntiHaltingConfig, AntiHaltingMonitor};
pub use badge_attribution::{AttributionJob, BadgeAttributionObserver};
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
}

// cspell:ignore bprm argmax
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

/// Bytes of frame bodies one server buffers at once, across all of its
/// connections: 64 MiB, four frames of [`MAX_FRAME_BYTES`].
///
/// A frame longer than [`FRAME_READ_CHUNK_BYTES`] holds its declared length
/// of this budget from the moment its length is read until its request has
/// been decoded; one the budget cannot cover at that moment is discarded like
/// an oversized frame. Shorter frames (every handshake, exec check, allowlist
/// op and end, and most starts) never wait on it, so a client holding the
/// budget cannot stop the others' handshakes or exec checks.
///
/// Why a budget at all: the frame cap bounds one frame and the connection cap
/// bounds the frames at once, but their product, [`MAX_CONNECTIONS`] frames
/// of 16 MiB, is 16 GiB, which one session's processes could make the server
/// hold by sending every frame but its last byte. With the budget a session
/// can pin at most this much plus one read chunk per connection (64 MiB +
/// 1024 x 64 KiB = 128 MiB), whatever it sends. Frames cross a local socket
/// in microseconds to milliseconds, so legitimate traffic holds a few frames'
/// worth of it at any moment: 64 MiB is several hundred concurrent 190 KB
/// starts.
pub const MAX_BUFFERED_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// The connections one server serves at once: 1024.
///
/// One server serves one socket, and every production caller binds one
/// socket per agent session (the recorder's `cmdtrace.sock`, the REST
/// executor's per-session bridge, the in-VM services' per-session socket, the
/// per-session allowlist service), so this is a **per-session** cap. The REST
/// executor and the in-VM services host many sessions' servers in one
/// process; a global cap would let one session's runaway or hostile
/// processes take every other session's tracing, exec-time veto and
/// allowlist with it, where a per-session one confines them to their own.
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
/// its first frame is read and told no (a failed handshake, a denied exec
/// check, a no-route allowlist match), then it is closed. The thread runs
/// untraced, and an exec check fails closed.
pub const MAX_CONNECTIONS: usize = 1024;

/// How long the rest of a frame may take to arrive once its first byte has:
/// 30 seconds.
///
/// Only a started frame is timed. A connection idle **between** frames is the
/// shim's normal state (a thread that reported its start and is now working,
/// for as long as it lives), so it is never closed for idleness; the
/// per-session [`MAX_CONNECTIONS`] is what bounds those. A client that starts
/// a frame and stalls is what this deadline is for: it bounds how long such a
/// client can pin what it has sent and its share of the buffer budget. A
/// whole 16 MiB frame crosses a local socket in milliseconds, and the client
/// writes each frame as one buffer into a 1 MiB send buffer, so only a sender
/// stopped in the middle of a frame longer than that can trip it.
pub const FRAME_READ_TIMEOUT: Duration = Duration::from_secs(30);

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

/// How long the accept loop waits after a transient `accept` failure (out of
/// descriptors, a connection aborted before it was accepted) before trying
/// again.
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);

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
    /// Bytes of frame bodies buffered at once across all connections; see
    /// [`MAX_BUFFERED_FRAME_BYTES`]. A frame longer than this and than
    /// [`FRAME_READ_CHUNK_BYTES`] is always discarded.
    pub max_buffered_bytes: usize,
    /// Connections served at once; see [`MAX_CONNECTIONS`].
    pub max_connections: usize,
    /// How long a started frame may take to complete; see
    /// [`FRAME_READ_TIMEOUT`].
    pub frame_read_timeout: Duration,
}

impl Default for ServerLimits {
    fn default() -> Self {
        Self {
            max_frame_bytes: MAX_FRAME_BYTES,
            max_buffered_bytes: MAX_BUFFERED_FRAME_BYTES,
            max_connections: MAX_CONNECTIONS,
            frame_read_timeout: FRAME_READ_TIMEOUT,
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
    /// will continue running until an error occurs or shutdown is requested
    /// via the shutdown receiver.
    pub async fn run<F, Fut>(
        &mut self,
        handler: F,
        mut shutdown: tokio::sync::oneshot::Receiver<()>,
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

        let mut listener = PlatformListener::bind(&self.socket_path)?;

        #[cfg(unix)]
        info!(?self.socket_path, "Command trace server listening");
        #[cfg(windows)]
        info!(path = %self.socket_path.display(), "Command trace server listening");

        let limits = self.limits;
        // One slot per connection being served, held by its task and so
        // released however the task ends (returned, failed, or cancelled
        // with its runtime). `Semaphore::new` panics above MAX_PERMITS.
        let slots = Arc::new(Semaphore::new(
            limits.max_connections.min(Semaphore::MAX_PERMITS),
        ));
        // The session's buffer budget, in bytes, shared by every connection.
        let budget = Arc::new(Semaphore::new(
            limits.max_buffered_bytes.min(Semaphore::MAX_PERMITS),
        ));
        // Refusals are bounded too, so a flood of connections over the cap
        // costs at most this many short-lived tasks; the rest are closed
        // straight away.
        let refusals = Arc::new(Semaphore::new(MAX_REFUSALS_IN_FLIGHT));
        // Whether the last connection was refused, and whether the last
        // accept failed, so a burst logs one warning rather than one per
        // connection.
        let mut refusing = false;
        let mut accept_failing = false;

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
                    accept_failing = false;
                    stream
                }
                // Out of descriptors, or a connection that went away before
                // it was accepted: the listener is fine, so wait and accept
                // again. Ending here would end tracing, and the exec-time
                // veto, for the rest of the session.
                Err(e) if is_transient_accept_error(&e) => {
                    if !accept_failing {
                        warn!(error = %e, "Command trace server could not accept a connection; retrying");
                        accept_failing = true;
                    }
                    tokio::select! {
                        biased;
                        _ = &mut shutdown => return Ok(()),
                        () = tokio::time::sleep(ACCEPT_RETRY_DELAY) => {}
                    }
                    continue;
                }
                Err(e) => {
                    error!(error = ?e, "Accept error");
                    return Err(ServerError::Io(e));
                }
            };
            let slot = match Arc::clone(&slots).try_acquire_owned() {
                Ok(slot) => {
                    if refusing {
                        info!(
                            max_connections = limits.max_connections,
                            "Command trace server is below its connection limit again"
                        );
                        refusing = false;
                    }
                    slot
                }
                Err(_) => {
                    if !refusing {
                        warn!(
                            max_connections = limits.max_connections,
                            "Command trace server is at its connection limit; refusing new connections"
                        );
                        refusing = true;
                    }
                    match Arc::clone(&refusals).try_acquire_owned() {
                        Ok(permit) => {
                            tokio::spawn(async move {
                                refuse_connection(stream, limits.max_connections).await;
                                drop(permit);
                            });
                        }
                        Err(_) => drop(stream),
                    }
                    continue;
                }
            };
            debug!("Accepted connection");
            let handler = handler.clone();
            let allowlist = self.allowlist.clone();
            let exec_policy = self.exec_policy.clone();
            let budget = Arc::clone(&budget);
            tokio::spawn(async move {
                let result = Self::handle_connection(
                    stream,
                    handler,
                    allowlist,
                    exec_policy,
                    limits,
                    budget,
                )
                .await;
                drop(slot);
                match result {
                    Ok(()) => {}
                    // A client held to a limit is the limit working, not a
                    // server fault.
                    Err(e @ (ServerError::FrameTooLarge { .. } | ServerError::FrameTimeout(_))) => {
                        warn!(error = %e, "Closed a command trace connection");
                    }
                    Err(e) => error!(error = ?e, "Error handling connection"),
                }
            });
        }
    }

    /// Handle a single client connection: read frames until the client
    /// closes it, each held to `limits` and the session's `budget` (see
    /// [`read_frame`]), and answer them.
    async fn handle_connection<S, F, Fut>(
        mut stream: S,
        handler: F,
        allowlist: Option<SharedAllowlist>,
        exec_policy: Option<SharedExecPolicy>,
        limits: ServerLimits,
        budget: Arc<Semaphore>,
    ) -> Result<(), ServerError>
    where
        S: AsyncRead + AsyncWrite + Unpin,
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<Response>> + Send + 'static,
    {
        loop {
            let request: Request = match read_frame(&mut stream, &limits, &budget).await? {
                Frame::Closed => break,
                Frame::Discarded { declared, why } => {
                    warn!(declared, reason = why, "Discarded a command trace frame");
                    continue;
                }
                // Decoded while the body still holds its share of the
                // budget; both are released before the request is handled.
                Frame::Body {
                    bytes,
                    budget: _held,
                } => decode_ssz(&bytes).map_err(|_| ServerError::SszDecode)?,
            };

            // Server-owned allowlist ops (Proxy-Driven-Command-Routing): when an
            // allowlist is attached, answer AllowlistInsert / AllowlistMatchConsume
            // directly (the single authority for consume-on-match) and skip the
            // user handler. Every other request falls through to the handler.
            if let Some(allowlist) = allowlist.as_ref() {
                if let Some(response) = handle_allowlist_request(allowlist, &request) {
                    write_response(&mut stream, &response).await?;
                    continue;
                }
            }

            // The exec-time veto (Agent-Safety-Prompts M-S2). The shim is
            // blocked on this answer with a destructive-class command in
            // hand, so it is answered here, ahead of the user handler, and
            // answered even when no policy is attached — with a denial.
            if let Request::ExecCheck(_) = &request {
                let response = match exec_policy.as_ref() {
                    Some(policy) => handle_exec_check_request(policy, &request),
                    None => Some(Response::ExecCheck(
                        ah_command_trace_proto::ExecCheckResponse {
                            allow: false,
                            reason: NO_POLICY_REASON.as_bytes().to_vec(),
                            policy_version: REMOVAL_POLICY_VERSION,
                        },
                    )),
                };
                if let Some(response) = response {
                    write_response(&mut stream, &response).await?;
                }
                continue;
            }

            // Call the handler
            if let Some(response) = handler(request).await {
                write_response(&mut stream, &response).await?;
            }
        }

        Ok(())
    }
}

/// One frame off the wire, as [`read_frame`] saw it.
enum Frame {
    /// The peer closed the connection between frames.
    Closed,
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
/// normal, see [`FRAME_READ_TIMEOUT`]); from that byte on, the rest of the
/// prefix and the body must arrive within `limits.frame_read_timeout`. The
/// declared length is judged before any of the body is read:
///
/// - longer than any client sends: [`ServerError::FrameTooLarge`], and the
///   caller closes the connection;
/// - longer than `limits.max_frame_bytes`, or longer than one read chunk with
///   no room left in `budget`: [`Frame::Discarded`];
/// - otherwise the body is read with [`read_body`], growing with what
///   arrives.
async fn read_frame<R>(
    reader: &mut R,
    limits: &ServerLimits,
    budget: &Arc<Semaphore>,
) -> Result<Frame, ServerError>
where
    R: AsyncRead + Unpin,
{
    let mut prefix = [0u8; 4];
    let first = reader.read(&mut prefix).await?;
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
        let held = if declared > FRAME_READ_CHUNK_BYTES {
            let permit = u32::try_from(declared)
                .ok()
                .and_then(|bytes| Arc::clone(budget).try_acquire_many_owned(bytes).ok());
            if permit.is_none() {
                discard(reader, declared).await?;
                return Ok(Frame::Discarded {
                    declared,
                    why: "the session's frame buffer budget is spent",
                });
            }
            permit
        } else {
            None
        };
        let bytes = read_body(reader, declared).await?;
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

/// Read exactly `len` bytes, at most [`FRAME_READ_CHUNK_BYTES`] per read,
/// into a buffer whose capacity doubles with what has arrived and never
/// passes `len`: a client that declares a long frame and sends little of it
/// holds little memory.
async fn read_body<R>(reader: &mut R, len: usize) -> std::io::Result<Vec<u8>>
where
    R: AsyncRead + Unpin,
{
    let mut body = Vec::new();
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

/// Turn away a connection over the per-session cap without leaving its
/// client hanging or writing into a closed socket: read its first frame (the
/// shim's handshake; the one-shot exec-check and allowlist clients send their
/// request straight away), answer it with the refusal [`refusal_response`]
/// gives, and close. Bounded by [`REFUSAL_TIMEOUT`] and by the read chunk.
async fn refuse_connection<S>(mut stream: S, max_connections: usize)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let limits = ServerLimits {
        max_frame_bytes: FRAME_READ_CHUNK_BYTES,
        max_buffered_bytes: 0,
        max_connections,
        frame_read_timeout: REFUSAL_TIMEOUT,
    };
    // No frame this reads is longer than one chunk, so none draws on it.
    let budget = Arc::new(Semaphore::new(0));
    let reason = format!(
        "the command trace server is already serving its limit of {max_connections} connections for this session"
    );
    let answer = async {
        let Ok(Frame::Body { bytes, .. }) = read_frame(&mut stream, &limits, &budget).await else {
            return;
        };
        let Ok(request) = decode_ssz::<Request>(&bytes) else {
            return;
        };
        if let Some(response) = refusal_response(&request, &reason) {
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
fn refusal_response(request: &Request, reason: &str) -> Option<Response> {
    match request {
        Request::Handshake(_) => Some(Response::Handshake(HandshakeResponse {
            success: false,
            error_message: Some(reason.as_bytes().to_vec()),
        })),
        Request::ExecCheck(_) => Some(Response::ExecCheck(ExecCheckResponse {
            allow: false,
            reason: reason.as_bytes().to_vec(),
            policy_version: REMOVAL_POLICY_VERSION,
        })),
        Request::AllowlistInsert(_) => Some(Response::AllowlistInsert(AllowlistInsertResponse {
            inserted: false,
        })),
        Request::AllowlistMatchConsume(_) => Some(Response::AllowlistMatchConsume(
            AllowlistMatchConsumeResponse { route: false },
        )),
        Request::CommandStart(_)
        | Request::CommandChunk(_)
        | Request::CommandEnd(_)
        | Request::FileWrite(_) => None,
    }
}

/// Whether an `accept` failure is about this moment rather than the
/// listener: the process or the system out of descriptors (`EMFILE`,
/// `ENFILE`, which are 24 and 23 on Linux, macOS and the BSDs alike), or a
/// connection aborted or reset before it was accepted.
fn is_transient_accept_error(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    if matches!(error.raw_os_error(), Some(23 | 24)) {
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

    /// Out of descriptors, or a connection gone before it was accepted: the
    /// listener is fine, so the server waits and accepts again. Anything
    /// else still ends it, as before.
    #[test]
    fn transient_accept_failures_are_waited_out_and_others_end_the_server() {
        #[cfg(unix)]
        {
            assert!(
                is_transient_accept_error(&Error::from_raw_os_error(24)),
                "EMFILE"
            );
            assert!(
                is_transient_accept_error(&Error::from_raw_os_error(23)),
                "ENFILE"
            );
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
        match refusal_response(&handshake, reason) {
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
        match refusal_response(&exec_check, reason) {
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
            refusal_response(&insert, reason),
            Some(Response::AllowlistInsert(AllowlistInsertResponse {
                inserted: false
            }))
        ));
        let matched = Request::AllowlistMatchConsume(AllowlistMatchConsume {
            command: b"printf remote-only".to_vec(),
        });
        assert!(matches!(
            refusal_response(&matched, reason),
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
        assert!(refusal_response(&end, reason).is_none());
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
