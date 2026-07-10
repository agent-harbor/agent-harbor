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
    AllowlistInsertResponse, AllowlistMatchConsumeResponse, Request, Response, decode_ssz,
    encode_ssz,
};
use ah_ipc::{BoxedIpcStream, IpcListener as PlatformListener};
use futures::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;
use tracing::{debug, error, info};

// Anti-halting subsystem for hang detection and diagnosis
pub mod anti_halting;
pub use anti_halting::{AgentFeedback, AntiHaltingConfig, AntiHaltingMonitor};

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
/// internal error. @spec specs/Public/Proxy-Driven-Command-Routing.md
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

/// Command Trace Server for handling shim connections over platform IPC
pub struct CommandTraceServer {
    socket_path: std::path::PathBuf,
    /// Optional server-owned allowlist. When present, the server answers
    /// `AllowlistInsert` / `AllowlistMatchConsume` requests directly (the single
    /// authority for consume-on-match routing) and delegates everything else to
    /// the user handler. `None` on the recording/bridge path, which does not
    /// speak the allowlist ops.
    allowlist: Option<SharedAllowlist>,
}

impl CommandTraceServer {
    /// Create a new server that will listen on the given socket path
    pub fn new<P: AsRef<Path>>(socket_path: P) -> Self {
        Self {
            socket_path: socket_path.as_ref().to_path_buf(),
            allowlist: None,
        }
    }

    /// Attach a server-owned allowlist so this server answers the allowlist ops
    /// (`AllowlistInsert` / `AllowlistMatchConsume`) authoritatively. Returns the
    /// same shared handle for the caller to insert into in-process.
    pub fn with_allowlist(mut self, allowlist: SharedAllowlist) -> Self {
        self.allowlist = Some(allowlist);
        self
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
            // Use timeout to make the server cancellable
            match tokio::time::timeout(std::time::Duration::from_millis(100), listener.accept())
                .await
            {
                Ok(Ok(stream)) => {
                    debug!("Accepted connection");
                    let handler = handler.clone();
                    let allowlist = self.allowlist.clone();
                    tokio::spawn(async move {
                        if let Err(e) = Self::handle_connection(stream, handler, allowlist).await {
                            error!(error = ?e, "Error handling connection");
                        }
                    });
                }
                Ok(Err(e)) => {
                    error!(error = ?e, "Accept error");
                    return Err(ServerError::Io(e));
                }
                Err(_) => {
                    // Check if shutdown was requested
                    match shutdown.try_recv() {
                        Ok(_) => {
                            return Ok(());
                        }
                        Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                            return Ok(());
                        }
                        Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                            // No shutdown requested yet, continue
                        }
                    }
                    // Timeout - continue loop
                }
            }
        }
    }

    /// Handle a single client connection
    async fn handle_connection<F, Fut>(
        mut stream: BoxedIpcStream,
        handler: F,
        allowlist: Option<SharedAllowlist>,
    ) -> Result<(), ServerError>
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<Response>> + Send + 'static,
    {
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
            let request: Request = decode_ssz(&msg_buf).map_err(|_| ServerError::SszDecode)?;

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

        /// Run the server, collecting all requests and responding with success to handshakes
        pub async fn run(&self) -> Result<(), ServerError> {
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
                        | Request::AllowlistMatchConsume(_) => None,
                    }
                }
            };

            // Store the shutdown sender so tests can shut down the server
            // For now, we'll use a timeout approach
            let server_future = server.run(handler, shutdown_rx);
            let timeout_future =
                tokio::time::timeout(std::time::Duration::from_secs(30), server_future);

            match timeout_future.await {
                Ok(result) => result,
                Err(_) => {
                    // Timeout reached, drop the shutdown sender to signal shutdown
                    drop(shutdown_tx);
                    // Give a moment for the server to detect shutdown
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    Ok(())
                }
            }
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
