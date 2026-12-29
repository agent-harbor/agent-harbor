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
    AllowlistInsertResponse, AllowlistMatchConsumeResponse, ENVIRONMENT_HANDSHAKE_VERSION,
    EXEC_CHECK_SELECTORS, Request, Response, decode_ssz, encode_ssz,
};
use ah_ipc::{BoxedIpcStream, IpcListener as PlatformListener};
use futures::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;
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

/// The refusal a server gives an exec check it cannot decode: the frame
/// starts with an exec-check index ([`EXEC_CHECK_SELECTORS`]) but is not one
/// this server can read, so the shim waiting on it gets a denial instead of
/// a closed connection.
pub const UNREADABLE_EXEC_CHECK_REASON: &str = "the command-trace server could not read this exec \
     check (the shim and the server may be different versions), so the command cannot be judged";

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
}

/// Set once a shim that does not send the environment its check needs has
/// been logged: the warning is given once per server process, as each check
/// opens its own connection.
static OLDER_PEER_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl CommandTraceServer {
    /// Create a new server that will listen on the given socket path
    pub fn new<P: AsRef<Path>>(socket_path: P) -> Self {
        Self {
            socket_path: socket_path.as_ref().to_path_buf(),
            allowlist: None,
            exec_policy: None,
        }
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

        loop {
            // Wait for a connection or for shutdown. The shutdown receiver is
            // awaited in the `select!` itself, so an idle server has no timer
            // to wake for (AD-AREQ9, finding R7: the 100 ms accept timeout it
            // replaced woke every idle session's proxy ten times a second).
            // A sent signal and a dropped sender both end the server, as
            // before.
            let stream = tokio::select! {
                biased;
                _ = &mut shutdown => return Ok(()),
                accepted = listener.accept() => match accepted {
                    Ok(stream) => stream,
                    Err(e) => {
                        error!(error = ?e, "Accept error");
                        return Err(ServerError::Io(e));
                    }
                },
            };
            debug!("Accepted connection");
            let handler = handler.clone();
            let allowlist = self.allowlist.clone();
            let exec_policy = self.exec_policy.clone();
            tokio::spawn(async move {
                if let Err(e) =
                    Self::handle_connection(stream, handler, allowlist, exec_policy).await
                {
                    error!(error = ?e, "Error handling connection");
                }
            });
        }
    }

    /// Handle a single client connection
    async fn handle_connection<F, Fut>(
        mut stream: BoxedIpcStream,
        handler: F,
        allowlist: Option<SharedAllowlist>,
        exec_policy: Option<SharedExecPolicy>,
    ) -> Result<(), ServerError>
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<Response>> + Send + 'static,
    {
        // The handshake version this connection's peer sent: a shim that does
        // not send the environment its exec checks need says so by
        // an older version, and its exec checks are logged.
        let mut peer_version: Option<Vec<u8>> = None;
        loop {
            // Read message length (4 bytes, little endian)
            let mut len_buf = [0u8; 4];
            match stream.read_exact(&mut len_buf).await {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    // Connection closed cleanly
                    break;
                }
                Err(e) => return Err(ServerError::Io(e)),
            }

            let msg_len = u32::from_le_bytes(len_buf) as usize;

            // Read SSZ message
            let mut msg_buf = vec![0u8; msg_len];
            stream.read_exact(&mut msg_buf).await?;

            // Decode the request
            let request: Request = match decode_ssz(&msg_buf) {
                Ok(request) => request,
                Err(_) => {
                    // A shim is blocked on an exec check: answer it with a
                    // refusal it can show, then drop the connection as for
                    // any frame that cannot be read.
                    if msg_buf.first().is_some_and(|index| EXEC_CHECK_SELECTORS.contains(index)) {
                        let response =
                            Response::ExecCheck(ah_command_trace_proto::ExecCheckResponse {
                                allow: false,
                                reason: UNREADABLE_EXEC_CHECK_REASON.as_bytes().to_vec(),
                                policy_version: REMOVAL_POLICY_VERSION,
                            });
                        let response_bytes = encode_ssz(&response);
                        let response_len = (response_bytes.len() as u32).to_le_bytes();
                        stream.write_all(&response_len).await?;
                        stream.write_all(&response_bytes).await?;
                        stream.flush().await?;
                    }
                    return Err(ServerError::SszDecode);
                }
            };
            if let Request::Handshake(handshake) = &request {
                peer_version = Some(handshake.version.clone());
            }

            // Server-owned allowlist ops (Proxy-Driven-Command-Routing): when an
            // allowlist is attached, answer AllowlistInsert / AllowlistMatchConsume
            // directly (the single authority for consume-on-match) and skip the
            // user handler. Every other request falls through to the handler.
            if let Some(allowlist) = allowlist.as_ref() {
                if let Some(response) = handle_allowlist_request(allowlist, &request) {
                    let response_bytes = encode_ssz(&response);
                    let response_len = (response_bytes.len() as u32).to_le_bytes();
                    stream.write_all(&response_len).await?;
                    stream.write_all(&response_bytes).await?;
                    stream.flush().await?;
                    continue;
                }
            }

            // The exec-time veto (Agent-Safety-Prompts M-S2). The shim is
            // blocked on this answer with a destructive-class command in
            // hand, so it is answered here, ahead of the user handler, and
            // answered even when no policy is attached — with a denial.
            if let Request::ExecCheck(_) | Request::ExecCheckWithEnvironment(_) = &request {
                if matches!(request, Request::ExecCheck(_))
                    && peer_version.as_deref() != Some(ENVIRONMENT_HANDSHAKE_VERSION.as_bytes())
                    && !OLDER_PEER_LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed)
                {
                    let version = peer_version.as_deref().unwrap_or_default();
                    warn!(
                        peer_version = %String::from_utf8_lossy(version),
                        "an exec check from a shim that does not send the environment its check \
                         needs: such checks from it are refused until the shim is updated"
                    );
                }
                let response = match exec_policy.as_ref() {
                    Some(policy) => {
                        handle_exec_check_request(policy, &request, peer_version.as_deref())
                    }
                    None => Some(Response::ExecCheck(
                        ah_command_trace_proto::ExecCheckResponse {
                            allow: false,
                            reason: NO_POLICY_REASON.as_bytes().to_vec(),
                            policy_version: REMOVAL_POLICY_VERSION,
                        },
                    )),
                };
                if let Some(response) = response {
                    let response_bytes = encode_ssz(&response);
                    let response_len = (response_bytes.len() as u32).to_le_bytes();
                    stream.write_all(&response_len).await?;
                    stream.write_all(&response_bytes).await?;
                    stream.flush().await?;
                }
                continue;
            }

            // Call the handler
            if let Some(response) = handler(request).await {
                // Encode and send the response
                let response_bytes = encode_ssz(&response);
                let response_len = (response_bytes.len() as u32).to_le_bytes();

                stream.write_all(&response_len).await?;
                stream.write_all(&response_bytes).await?;
                stream.flush().await?;
            }
        }

        Ok(())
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
                        | Request::ExecCheck(_)
                        | Request::ReportsEnd(_)
                        | Request::ExecCheckWithEnvironment(_) => None,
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
        let request = Request::ExecCheck(check(executable, argv, cwd));
        match answer_to(policy, encode_ssz(&request)).await {
            Some(Response::ExecCheck(response)) => response,
            other => panic!("expected an ExecCheck response, got {other:?}"),
        }
    }

    fn check(executable: &str, argv: &[&str], cwd: &Path) -> ExecCheckRequest {
        ExecCheckRequest {
            command_id: command_id_for_pid(4242),
            pid: 4242,
            ppid: 4241,
            cwd: cwd.as_os_str().as_encoded_bytes().to_vec(),
            executable: executable.as_bytes().to_vec(),
            args: argv.iter().map(|word| word.as_bytes().to_vec()).collect(),
            session_id: b"dispatch-test".to_vec(),
        }
    }

    /// Send one frame holding `bytes` to a server built with `policy`, over a
    /// real socket, and return its answer: `None` when the server closed the
    /// connection without one.
    async fn answer_to(policy: Option<RemovalPolicy>, bytes: Vec<u8>) -> Option<Response> {
        answer_after(policy, vec![bytes]).await
    }

    /// A handshake frame naming `version`, as a shim sends first.
    fn handshake(version: &str) -> Vec<u8> {
        encode_ssz(&Request::Handshake(
            ah_command_trace_proto::HandshakeMessage {
                version: version.as_bytes().to_vec(),
                pid: 4242,
                platform: b"linux".to_vec(),
            },
        ))
    }

    /// Send `frames` in order on one connection to a server built with
    /// `policy` and return its first answer: `None` when the server closed
    /// the connection without one. A handshake gets no answer.
    async fn answer_after(policy: Option<RemovalPolicy>, frames: Vec<Vec<u8>>) -> Option<Response> {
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
        for bytes in &frames {
            stream
                .write_all(&(bytes.len() as u32).to_le_bytes())
                .await
                .expect("send the request length");
            stream.write_all(bytes).await.expect("send the request");
        }
        stream.flush().await.expect("flush");

        let mut len = [0u8; 4];
        let answer = match stream.read_exact(&mut len).await {
            Ok(_) => {
                let mut payload = vec![0u8; u32::from_le_bytes(len) as usize];
                stream.read_exact(&mut payload).await.expect("read the response");
                Some(decode_ssz(&payload).expect("decode the response"))
            }
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => None,
            Err(e) => panic!("reading the answer failed: {e}"),
        };
        drop(stream);
        let _ = shutdown_tx.send(());
        let _ = serving.await;
        answer
    }

    /// An exec check the server cannot decode is still answered, with a
    /// refusal a person can read, at both exec-check indices; any other frame
    /// it cannot decode ends the connection without an answer, as before.
    #[tokio::test]
    async fn an_exec_check_that_cannot_be_decoded_is_refused_with_a_reason() {
        let workspace = tempfile::tempdir().expect("a workspace");
        for selector in EXEC_CHECK_SELECTORS {
            let answer = answer_to(
                Some(RemovalPolicy::for_workspace(workspace.path())),
                vec![selector, 1, 2, 3],
            )
            .await;
            match answer {
                Some(Response::ExecCheck(response)) => {
                    assert!(!response.allow, "an unreadable exec check must be refused");
                    assert_eq!(
                        String::from_utf8_lossy(&response.reason),
                        UNREADABLE_EXEC_CHECK_REASON
                    );
                    assert_eq!(response.policy_version, REMOVAL_POLICY_VERSION);
                }
                other => panic!("index {selector}: expected a refusal, got {other:?}"),
            }
        }
        // A frame that is no exec check gets no answer: the refusal is for
        // the exec checks, not for anything that fails to decode.
        assert_eq!(
            answer_to(
                Some(RemovalPolicy::for_workspace(workspace.path())),
                vec![200, 1, 2, 3]
            )
            .await,
            None
        );
        // A readable exec check still reaches the policy.
        let readable = encode_ssz(&Request::ExecCheck(check(
            "rm",
            &["rm", "-rf", "./build"],
            workspace.path(),
        )));
        match answer_to(
            Some(RemovalPolicy::for_workspace(workspace.path())),
            readable,
        )
        .await
        {
            Some(Response::ExecCheck(response)) => assert!(response.allow),
            other => panic!("expected an allow, got {other:?}"),
        }
    }

    /// The exec check carrying the environment is answered by the policy,
    /// ahead of the user handler, and judged with that environment: here the
    /// `HOME` whose `.popt` may rewrite an rsync's options.
    #[tokio::test]
    async fn an_exec_check_with_its_environment_is_judged_by_the_policy() {
        let workspace = tempfile::tempdir().expect("a workspace");
        let system = tempfile::tempdir().expect("a system directory with no alias file");
        let home = tempfile::tempdir().expect("a stand-in HOME");
        std::fs::write(
            home.path().join(".popt"),
            "rsync alias -a --remove-source-files\n",
        )
        .expect("an alias file");
        let policy = || {
            RemovalPolicy::for_workspace(workspace.path()).with_option_alias_dirs([system.path()])
        };
        let with_home = |home: &Path| {
            let mut entry = b"HOME=".to_vec();
            entry.extend_from_slice(home.as_os_str().as_encoded_bytes());
            encode_ssz(&Request::ExecCheckWithEnvironment(
                ah_command_trace_proto::ExecCheckEnvironmentRequest {
                    check: check("rsync", &["rsync", "-a", "src/", "dst/"], workspace.path()),
                    environment: vec![entry],
                },
            ))
        };
        // Sent by a shim of this handshake, as every check with the
        // environment is.
        let current = |frame: Vec<u8>| vec![handshake(ENVIRONMENT_HANDSHAKE_VERSION), frame];
        match answer_after(Some(policy()), current(with_home(home.path()))).await {
            Some(Response::ExecCheck(response)) => {
                assert!(!response.allow);
                assert!(
                    String::from_utf8_lossy(&response.reason)
                        .contains("holds an option alias for rsync"),
                    "{}",
                    String::from_utf8_lossy(&response.reason)
                );
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        match answer_after(Some(policy()), current(with_home(system.path()))).await {
            Some(Response::ExecCheck(response)) => {
                assert!(
                    response.allow,
                    "{}",
                    String::from_utf8_lossy(&response.reason)
                );
                assert!(response.reason.is_empty(), "the user handler answered");
            }
            other => panic!("expected an allow, got {other:?}"),
        }
        match answer_to(None, with_home(system.path())).await {
            Some(Response::ExecCheck(response)) => {
                assert!(!response.allow);
                assert_eq!(String::from_utf8_lossy(&response.reason), NO_POLICY_REASON);
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        // The same rsync as a plain exec check, which no shim of this
        // handshake sends: refused, saying to update, whatever the HOME holds
        // and whatever handshake came first.
        let without = encode_ssz(&Request::ExecCheck(check(
            "rsync",
            &["rsync", "-a", "src/", "dst/"],
            workspace.path(),
        )));
        for (peer, frames) in [
            (
                ENVIRONMENT_HANDSHAKE_VERSION,
                vec![handshake(ENVIRONMENT_HANDSHAKE_VERSION), without.clone()],
            ),
            ("no handshake", vec![without]),
        ] {
            match answer_after(Some(policy()), frames).await {
                Some(Response::ExecCheck(response)) => {
                    assert!(!response.allow, "{peer}: a plain rsync check is refused");
                    assert_eq!(
                        String::from_utf8_lossy(&response.reason),
                        crate::exec_policy::NO_ENVIRONMENT_REASON,
                        "{peer}"
                    );
                }
                other => panic!("{peer}: expected a refusal, got {other:?}"),
            }
        }
        // A git removal with none of its variables set is sent as the plain
        // exec check by a shim of this handshake, and judged by the policy:
        // not refused for the missing environment.
        let plain_git = encode_ssz(&Request::ExecCheck(check(
            "git",
            &["git", "clean", "-xdf"],
            workspace.path(),
        )));
        match answer_after(
            Some(policy()),
            vec![handshake(ENVIRONMENT_HANDSHAKE_VERSION), plain_git.clone()],
        )
        .await
        {
            Some(Response::ExecCheck(response)) => assert_ne!(
                String::from_utf8_lossy(&response.reason),
                crate::exec_policy::NO_ENVIRONMENT_REASON,
                "a plain git check from a current shim is judged, not refused for its environment"
            ),
            other => panic!("expected an ExecCheck response, got {other:?}"),
        }
        // From a shim with an older handshake, or none, the same check is
        // refused: such a shim does not send the variables when they are set.
        for (peer, frames) in [
            ("1.1", vec![handshake("1.1"), plain_git.clone()]),
            ("no handshake", vec![plain_git]),
        ] {
            match answer_after(Some(policy()), frames).await {
                Some(Response::ExecCheck(response)) => {
                    assert!(!response.allow, "{peer}: a plain git check is refused");
                    assert_eq!(
                        String::from_utf8_lossy(&response.reason),
                        crate::exec_policy::NO_ENVIRONMENT_REASON,
                        "{peer}"
                    );
                }
                other => panic!("{peer}: expected a refusal, got {other:?}"),
            }
        }
        // A check sent with its environment by a shim of an older handshake,
        // or none, is refused too: it may not send every value the check
        // needs (a git removal's index file).
        for (peer, frames) in [
            ("1.2", vec![handshake("1.2"), with_home(system.path())]),
            ("no handshake", vec![with_home(system.path())]),
        ] {
            match answer_after(Some(policy()), frames).await {
                Some(Response::ExecCheck(response)) => {
                    assert!(
                        !response.allow,
                        "{peer}: a check with the environment is refused"
                    );
                    assert_eq!(
                        String::from_utf8_lossy(&response.reason),
                        crate::exec_policy::NO_ENVIRONMENT_REASON,
                        "{peer}"
                    );
                }
                other => panic!("{peer}: expected a refusal, got {other:?}"),
            }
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
