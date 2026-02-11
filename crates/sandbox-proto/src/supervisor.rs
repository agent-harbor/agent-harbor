// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Supervisor protocol implementation for bidirectional request-response communication.
//!
//! This module provides the infrastructure for connecting sandbox clients with
//! supervisor decision-makers. The design uses paired channels for communication:
//!
//! ```text
//! +------------------+                       +------------------+
//! |  Sandbox Client  |                       |   Supervisor     |
//! |                  |                       |     Server       |
//! |  (request_access)|  -- request_tx -->   |  (recv_request)  |
//! |                  |                       |                  |
//! |  (await response)|  <-- response_rx --  |  (send_response) |
//! +------------------+                       +------------------+
//! ```
//!
//! ## Usage
//!
//! Create a supervisor channel pair, then use the client in the sandbox
//! notification handler and the server to receive and respond to requests:
//!
//! ```rust
//! use sandbox_proto::supervisor::{SupervisorChannel, SupervisorError};
//! use sandbox_proto::{FilesystemRequest, FilesystemResponse};
//! use std::time::Duration;
//!
//! # async fn example() -> Result<(), SupervisorError> {
//! // Create the channel pair
//! let (client, server) = SupervisorChannel::new();
//!
//! // In the sandbox/notification handler:
//! let request = FilesystemRequest {
//!     path: "/etc/passwd".to_string(),
//!     operation: "read".to_string(),
//!     pid: 1234,
//! };
//!
//! // Request access with a timeout
//! let timeout = Duration::from_secs(30);
//! // let response = client.request_access(request, timeout).await?;
//!
//! // In the supervisor:
//! // let incoming = server.recv_request().await?;
//! // server.send_response(incoming.request_id, FilesystemResponse { allow: true, reason: None }).await?;
//! # Ok(())
//! # }
//! ```
//!
//! ## Thread Safety
//!
//! Both `SupervisorClient` and `SupervisorServer` are `Send + Sync` and can be
//! safely shared across threads (when wrapped in Arc).

use crate::{
    EscapeRequest, EscapeResponse, FilesystemRequest, FilesystemResponse, SupervisorEscapeRequest,
    SupervisorEscapeResponse, SupervisorRequest, SupervisorResponse,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

/// Error type for supervisor protocol operations.
#[derive(Debug)]
pub enum SupervisorError {
    /// The request channel was closed (supervisor disconnected).
    RequestChannelClosed,
    /// The response channel was closed (client disconnected).
    ResponseChannelClosed,
    /// The request timed out waiting for a response.
    Timeout,
    /// Response received for an unknown request ID.
    UnknownRequestId(u64),
    /// Internal error in the protocol implementation.
    Internal(String),
}

impl fmt::Display for SupervisorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SupervisorError::RequestChannelClosed => {
                write!(f, "Request channel closed (supervisor disconnected)")
            }
            SupervisorError::ResponseChannelClosed => {
                write!(f, "Response channel closed (client disconnected)")
            }
            SupervisorError::Timeout => write!(f, "Request timed out"),
            SupervisorError::UnknownRequestId(id) => {
                write!(f, "Response received for unknown request ID: {}", id)
            }
            SupervisorError::Internal(msg) => write!(f, "Internal protocol error: {}", msg),
        }
    }
}

impl std::error::Error for SupervisorError {}

/// Result type for supervisor protocol operations.
pub type Result<T> = std::result::Result<T, SupervisorError>;

/// A pending request that is waiting for a response.
///
/// This holds the one-shot channel sender that will be used to deliver
/// the response back to the waiting client.
#[derive(Debug)]
struct PendingRequest {
    /// One-shot sender to deliver the response
    response_tx: tokio::sync::oneshot::Sender<SupervisorResponse>,
}

/// A pending escape request that is waiting for a response.
///
/// Similar to `PendingRequest` but for the escape protocol (M22).
#[derive(Debug)]
struct PendingEscapeRequest {
    /// One-shot sender to deliver the escape response
    response_tx: tokio::sync::oneshot::Sender<SupervisorEscapeResponse>,
}

/// Shared state for the response dispatcher.
///
/// This state is accessed by both the dispatcher task (which adds responses)
/// and the request_access calls (which register pending requests).
struct DispatcherState {
    /// Map of request_id -> pending request waiting for a response
    pending: HashMap<u64, PendingRequest>,
    /// The response receiver channel - taken by the dispatcher when it starts.
    /// Using Option allows the dispatcher to take ownership without requiring
    /// the channel creation to happen in an async context.
    response_rx: Option<tokio::sync::mpsc::UnboundedReceiver<SupervisorResponse>>,
    /// Whether the dispatcher task has been spawned
    dispatcher_started: bool,
}

/// Shared state for the escape response dispatcher (M22).
///
/// Separate from the filesystem dispatcher to keep the escape channel
/// independent and avoid breaking the existing protocol.
struct EscapeDispatcherState {
    /// Map of request_id -> pending escape request waiting for a response
    pending: HashMap<u64, PendingEscapeRequest>,
    /// The escape response receiver channel - taken by the dispatcher when it starts.
    escape_response_rx: Option<tokio::sync::mpsc::UnboundedReceiver<SupervisorEscapeResponse>>,
    /// Whether the escape dispatcher task has been spawned
    dispatcher_started: bool,
}

/// Handle for the supervisor protocol, providing bidirectional communication.
///
/// This is the main entry point for creating supervisor communication channels.
/// Use `SupervisorChannel::new()` to create a paired client and server.
pub struct SupervisorChannel;

impl SupervisorChannel {
    /// Creates a new supervisor channel pair.
    #[allow(clippy::new_ret_no_self)]
    ///
    /// Returns a tuple of (client, server) that can be used to establish
    /// bidirectional communication between a sandbox and its supervisor.
    ///
    /// The client should be used in the sandbox/notification handler to
    /// request access permissions. The server should be used by the
    /// supervisor to receive and respond to these requests.
    ///
    /// ## Implementation Details
    ///
    /// The client uses a dedicated background dispatcher task that receives all
    /// responses from the shared channel and routes them to the appropriate
    /// pending request via oneshot channels. This design avoids race conditions
    /// that can occur when multiple tasks compete to poll the shared channel.
    ///
    /// The dispatcher task is lazily spawned on the first call to `request_access`,
    /// which allows `new()` to be called outside of an async context.
    pub fn new() -> (SupervisorClient, SupervisorServer) {
        // Create the filesystem request channel (client -> server)
        let (request_tx, request_rx) = tokio::sync::mpsc::unbounded_channel::<SupervisorRequest>();

        // Create the filesystem response channel (server -> client)
        let (response_tx, response_rx) =
            tokio::sync::mpsc::unbounded_channel::<SupervisorResponse>();

        // Create the escape request channel (client -> server) [M22]
        let (escape_request_tx, escape_request_rx) =
            tokio::sync::mpsc::unbounded_channel::<SupervisorEscapeRequest>();

        // Create the escape response channel (server -> client) [M22]
        let (escape_response_tx, escape_response_rx) =
            tokio::sync::mpsc::unbounded_channel::<SupervisorEscapeResponse>();

        // Shared state for the filesystem response dispatcher - stores the
        // response_rx until the dispatcher is started. This allows new() to be
        // called outside of a tokio runtime context.
        let dispatcher_state = Arc::new(tokio::sync::Mutex::new(DispatcherState {
            pending: HashMap::new(),
            response_rx: Some(response_rx),
            dispatcher_started: false,
        }));

        // Shared state for the escape response dispatcher [M22]
        let escape_dispatcher_state = Arc::new(tokio::sync::Mutex::new(EscapeDispatcherState {
            pending: HashMap::new(),
            escape_response_rx: Some(escape_response_rx),
            dispatcher_started: false,
        }));

        let client = SupervisorClient {
            request_tx,
            dispatcher_state,
            escape_request_tx,
            escape_dispatcher_state,
        };

        let server = SupervisorServer {
            request_rx: Arc::new(tokio::sync::Mutex::new(request_rx)),
            response_tx,
            escape_request_rx: Arc::new(tokio::sync::Mutex::new(escape_request_rx)),
            escape_response_tx,
        };

        (client, server)
    }

    /// Background dispatcher task that routes responses to pending requests.
    ///
    /// This task exclusively owns the response channel receiver, ensuring there's
    /// no race condition between multiple tasks trying to receive responses.
    /// When a response arrives, it looks up the corresponding pending request
    /// by request_id and delivers the response via the oneshot channel.
    async fn run_dispatcher(
        mut response_rx: tokio::sync::mpsc::UnboundedReceiver<SupervisorResponse>,
        dispatcher_state: Arc<tokio::sync::Mutex<DispatcherState>>,
    ) {
        while let Some(response) = response_rx.recv().await {
            let request_id = response.request_id;

            // Look up and remove the pending request for this response
            let pending = {
                let mut state = dispatcher_state.lock().await;
                state.pending.remove(&request_id)
            };

            if let Some(pending_request) = pending {
                // Deliver the response via the oneshot channel.
                // Ignore errors - the receiver may have been dropped (e.g., due to timeout)
                let _ = pending_request.response_tx.send(response);
            }
            // If no pending request found, the request may have timed out
            // and been removed - just drop the response silently
        }
        // Channel closed - supervisor disconnected, dispatcher exits
    }

    /// Background dispatcher task for escape responses (M22).
    ///
    /// This task routes escape responses to their corresponding pending
    /// escape requests, mirroring the filesystem response dispatcher.
    async fn run_escape_dispatcher(
        mut escape_response_rx: tokio::sync::mpsc::UnboundedReceiver<SupervisorEscapeResponse>,
        escape_dispatcher_state: Arc<tokio::sync::Mutex<EscapeDispatcherState>>,
    ) {
        while let Some(response) = escape_response_rx.recv().await {
            let request_id = response.request_id;

            let pending = {
                let mut state = escape_dispatcher_state.lock().await;
                state.pending.remove(&request_id)
            };

            if let Some(pending_request) = pending {
                // Deliver the escape response via the oneshot channel.
                let _ = pending_request.response_tx.send(response);
            }
            // If no pending request found, the request may have timed out
        }
        // Channel closed - supervisor disconnected, escape dispatcher exits
    }
}

impl Default for SupervisorChannel {
    fn default() -> Self {
        SupervisorChannel
    }
}

/// Client side of the supervisor protocol.
///
/// Used by the sandbox/notification handler to request filesystem access
/// permissions and receive responses from the supervisor.
///
/// ## Cloning
///
/// `SupervisorClient` can be cloned to share it across multiple tasks.
/// All clones share the same underlying channels and dispatcher state.
///
/// ## Concurrency
///
/// Multiple concurrent requests are handled safely through a dedicated
/// background dispatcher task that routes responses to the correct pending
/// request. Each `request_access` call registers a oneshot channel and waits
/// only on that channel, avoiding race conditions.
pub struct SupervisorClient {
    /// Channel to send filesystem requests to the supervisor
    request_tx: tokio::sync::mpsc::UnboundedSender<SupervisorRequest>,
    /// Shared dispatcher state for registering pending filesystem requests
    dispatcher_state: Arc<tokio::sync::Mutex<DispatcherState>>,
    /// Channel to send escape requests to the supervisor (M22)
    escape_request_tx: tokio::sync::mpsc::UnboundedSender<SupervisorEscapeRequest>,
    /// Shared dispatcher state for registering pending escape requests (M22)
    escape_dispatcher_state: Arc<tokio::sync::Mutex<EscapeDispatcherState>>,
}

impl Clone for SupervisorClient {
    fn clone(&self) -> Self {
        Self {
            request_tx: self.request_tx.clone(),
            dispatcher_state: Arc::clone(&self.dispatcher_state),
            escape_request_tx: self.escape_request_tx.clone(),
            escape_dispatcher_state: Arc::clone(&self.escape_dispatcher_state),
        }
    }
}

impl SupervisorClient {
    /// Requests filesystem access permission from the supervisor.
    ///
    /// This method sends the request to the supervisor and waits for a response,
    /// with the given timeout. If no response is received within the timeout,
    /// returns `SupervisorError::Timeout`.
    ///
    /// ## Arguments
    ///
    /// * `request` - The filesystem access request
    /// * `timeout` - Maximum time to wait for a response
    ///
    /// ## Returns
    ///
    /// Returns `Ok(FilesystemResponse)` if a response is received within the timeout,
    /// or an error if the request times out or the channel is closed.
    ///
    /// ## Concurrency
    ///
    /// Multiple requests can be in flight simultaneously. Each request is assigned
    /// a unique ID and responses are correlated by this ID. A background dispatcher
    /// task routes responses to the correct waiting request via oneshot channels,
    /// ensuring no race conditions between concurrent callers.
    pub async fn request_access(
        &self,
        request: FilesystemRequest,
        timeout: Duration,
    ) -> Result<FilesystemResponse> {
        // Ensure the dispatcher task is running. This is done lazily so that
        // new() can be called outside of an async context.
        self.ensure_dispatcher_started().await;

        // Wrap the request with a unique ID
        let supervisor_request = SupervisorRequest::new(request);
        let request_id = supervisor_request.request_id;

        // Create a one-shot channel for the response.
        // The dispatcher task will send the response here when it arrives.
        let (response_tx, response_rx) = tokio::sync::oneshot::channel();

        // Register the pending request so the dispatcher knows where to route the response
        {
            let mut state = self.dispatcher_state.lock().await;
            state.pending.insert(request_id, PendingRequest { response_tx });
        }

        // Send the request to the supervisor
        self.request_tx
            .send(supervisor_request)
            .map_err(|_| SupervisorError::RequestChannelClosed)?;

        // Wait for the response with timeout.
        // The background dispatcher task will receive the response from the shared channel
        // and send it through the oneshot channel we registered above.
        let result = tokio::time::timeout(timeout, response_rx).await;

        match result {
            Ok(Ok(response)) => {
                // Defensive check: verify the response is for our request
                if response.request_id == request_id {
                    Ok(response.payload)
                } else {
                    // This shouldn't happen with oneshot channels, but handle defensively
                    Err(SupervisorError::Internal(format!(
                        "Response ID mismatch: expected {}, got {}",
                        request_id, response.request_id
                    )))
                }
            }
            Ok(Err(_)) => {
                // The oneshot sender was dropped without sending - this means the
                // dispatcher task exited (channel closed) before delivering our response
                Err(SupervisorError::ResponseChannelClosed)
            }
            Err(_) => {
                // Timeout - remove the pending request to clean up.
                // The dispatcher might still deliver a late response, but we'll ignore it.
                let mut state = self.dispatcher_state.lock().await;
                state.pending.remove(&request_id);
                Err(SupervisorError::Timeout)
            }
        }
    }

    /// Ensures the background dispatcher task is running.
    ///
    /// This method is called lazily on the first request, allowing `new()` to be
    /// called outside of a tokio runtime context. The dispatcher is only spawned
    /// once, even if called from multiple concurrent tasks.
    async fn ensure_dispatcher_started(&self) {
        let mut state = self.dispatcher_state.lock().await;

        if state.dispatcher_started {
            return;
        }

        // Take the response receiver from the state - the dispatcher will own it
        if let Some(response_rx) = state.response_rx.take() {
            state.dispatcher_started = true;

            // Spawn the dispatcher task that routes responses to pending requests.
            // The dispatcher exclusively owns the response_rx, avoiding race conditions
            // when multiple tasks are waiting for responses concurrently.
            let dispatcher_state_clone = Arc::clone(&self.dispatcher_state);
            tokio::spawn(async move {
                SupervisorChannel::run_dispatcher(response_rx, dispatcher_state_clone).await;
            });
        }
        // If response_rx is None but dispatcher_started is false, this is an internal
        // error - the state was corrupted. In practice, this shouldn't happen.
    }

    /// Requests escape from the sandbox via the supervisor (M22).
    ///
    /// This method sends an escape request to the supervisor and waits for
    /// a response, with the given timeout. If no response is received within
    /// the timeout, returns `SupervisorError::Timeout`.
    ///
    /// ## Arguments
    ///
    /// * `request` - The escape request with session ID, PID, and command
    /// * `timeout` - Maximum time to wait for a response
    ///
    /// ## Returns
    ///
    /// Returns `Ok(EscapeResponse)` if a response is received within the timeout,
    /// or an error if the request times out or the channel is closed.
    pub async fn request_escape(
        &self,
        request: EscapeRequest,
        timeout: Duration,
    ) -> Result<EscapeResponse> {
        // Ensure the escape dispatcher task is running
        self.ensure_escape_dispatcher_started().await;

        // Wrap the request with a unique ID
        let supervisor_request = SupervisorEscapeRequest::new(request);
        let request_id = supervisor_request.request_id;

        // Create a one-shot channel for the response
        let (response_tx, response_rx) = tokio::sync::oneshot::channel();

        // Register the pending escape request
        {
            let mut state = self.escape_dispatcher_state.lock().await;
            state.pending.insert(request_id, PendingEscapeRequest { response_tx });
        }

        // Send the escape request to the supervisor
        self.escape_request_tx
            .send(supervisor_request)
            .map_err(|_| SupervisorError::RequestChannelClosed)?;

        // Wait for the response with timeout
        let result = tokio::time::timeout(timeout, response_rx).await;

        match result {
            Ok(Ok(response)) => {
                if response.request_id == request_id {
                    Ok(response.payload)
                } else {
                    Err(SupervisorError::Internal(format!(
                        "Escape response ID mismatch: expected {}, got {}",
                        request_id, response.request_id
                    )))
                }
            }
            Ok(Err(_)) => Err(SupervisorError::ResponseChannelClosed),
            Err(_) => {
                // Timeout - clean up the pending request
                let mut state = self.escape_dispatcher_state.lock().await;
                state.pending.remove(&request_id);
                Err(SupervisorError::Timeout)
            }
        }
    }

    /// Ensures the background escape dispatcher task is running (M22).
    ///
    /// Lazily spawned on the first escape request, mirroring the filesystem
    /// dispatcher pattern.
    async fn ensure_escape_dispatcher_started(&self) {
        let mut state = self.escape_dispatcher_state.lock().await;

        if state.dispatcher_started {
            return;
        }

        if let Some(escape_response_rx) = state.escape_response_rx.take() {
            state.dispatcher_started = true;

            let escape_dispatcher_state_clone = Arc::clone(&self.escape_dispatcher_state);
            tokio::spawn(async move {
                SupervisorChannel::run_escape_dispatcher(
                    escape_response_rx,
                    escape_dispatcher_state_clone,
                )
                .await;
            });
        }
    }

    /// Checks if the supervisor is still connected.
    pub fn is_connected(&self) -> bool {
        !self.request_tx.is_closed()
    }
}

/// Server side of the supervisor protocol.
///
/// Used by the supervisor to receive filesystem access requests from the
/// sandbox and send responses back.
///
/// ## Example
///
/// ```rust,ignore
/// let server = /* ... */;
///
/// // Receive requests in a loop
/// while let Ok(request) = server.recv_request().await {
///     // Evaluate the request against policy
///     let allow = check_policy(&request.payload);
///
///     // Send the response
///     server.send_response(
///         request.request_id,
///         FilesystemResponse { allow, reason: None }
///     ).await?;
/// }
/// ```
pub struct SupervisorServer {
    /// Channel to receive filesystem requests from the client
    request_rx: Arc<tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<SupervisorRequest>>>,
    /// Channel to send filesystem responses back to the client
    response_tx: tokio::sync::mpsc::UnboundedSender<SupervisorResponse>,
    /// Channel to receive escape requests from the client (M22)
    escape_request_rx:
        Arc<tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<SupervisorEscapeRequest>>>,
    /// Channel to send escape responses back to the client (M22)
    escape_response_tx: tokio::sync::mpsc::UnboundedSender<SupervisorEscapeResponse>,
}

impl Clone for SupervisorServer {
    fn clone(&self) -> Self {
        Self {
            request_rx: Arc::clone(&self.request_rx),
            response_tx: self.response_tx.clone(),
            escape_request_rx: Arc::clone(&self.escape_request_rx),
            escape_response_tx: self.escape_response_tx.clone(),
        }
    }
}

impl SupervisorServer {
    /// Receives the next filesystem access request from the sandbox.
    ///
    /// This method blocks until a request is available or the client
    /// disconnects.
    ///
    /// ## Returns
    ///
    /// Returns `Ok(SupervisorRequest)` when a request is received, or
    /// `SupervisorError::RequestChannelClosed` if the client has disconnected.
    pub async fn recv_request(&self) -> Result<SupervisorRequest> {
        let mut rx = self.request_rx.lock().await;
        rx.recv().await.ok_or(SupervisorError::RequestChannelClosed)
    }

    /// Tries to receive a request without blocking.
    ///
    /// Returns `None` if no request is currently available, or
    /// `Some(Err(...))` if the channel is closed.
    pub fn try_recv_request(&self) -> Option<Result<SupervisorRequest>> {
        // We need to try_lock to avoid blocking
        match self.request_rx.try_lock() {
            Ok(mut rx) => match rx.try_recv() {
                Ok(req) => Some(Ok(req)),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => None,
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    Some(Err(SupervisorError::RequestChannelClosed))
                }
            },
            Err(_) => {
                // Lock is held by another task - treat as no request available
                None
            }
        }
    }

    /// Sends a response back to the sandbox client.
    ///
    /// ## Arguments
    ///
    /// * `request_id` - The ID of the request this response is for
    /// * `response` - The filesystem access response
    ///
    /// ## Returns
    ///
    /// Returns `Ok(())` if the response was sent successfully, or
    /// `SupervisorError::ResponseChannelClosed` if the client has disconnected.
    pub async fn send_response(&self, request_id: u64, response: FilesystemResponse) -> Result<()> {
        let supervisor_response = SupervisorResponse::new(request_id, response);
        self.response_tx
            .send(supervisor_response)
            .map_err(|_| SupervisorError::ResponseChannelClosed)
    }

    /// Sends an allow response back to the sandbox client.
    ///
    /// This is a convenience method that creates and sends an allow response.
    pub async fn send_allow(&self, request_id: u64) -> Result<()> {
        self.send_response(
            request_id,
            FilesystemResponse {
                allow: true,
                reason: None,
            },
        )
        .await
    }

    /// Sends a deny response back to the sandbox client.
    ///
    /// This is a convenience method that creates and sends a deny response.
    pub async fn send_deny(&self, request_id: u64, reason: Option<String>) -> Result<()> {
        self.send_response(
            request_id,
            FilesystemResponse {
                allow: false,
                reason,
            },
        )
        .await
    }

    // =========================================================================
    // Escape hatch methods (M22)
    // =========================================================================

    /// Receives the next escape request from the sandbox (M22).
    ///
    /// This method blocks until an escape request is available or the client
    /// disconnects.
    ///
    /// ## Returns
    ///
    /// Returns `Ok(SupervisorEscapeRequest)` when a request is received, or
    /// `SupervisorError::RequestChannelClosed` if the client has disconnected.
    pub async fn recv_escape_request(&self) -> Result<SupervisorEscapeRequest> {
        let mut rx = self.escape_request_rx.lock().await;
        rx.recv().await.ok_or(SupervisorError::RequestChannelClosed)
    }

    /// Tries to receive an escape request without blocking (M22).
    ///
    /// Returns `None` if no escape request is currently available.
    pub fn try_recv_escape_request(&self) -> Option<Result<SupervisorEscapeRequest>> {
        match self.escape_request_rx.try_lock() {
            Ok(mut rx) => match rx.try_recv() {
                Ok(req) => Some(Ok(req)),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => None,
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    Some(Err(SupervisorError::RequestChannelClosed))
                }
            },
            Err(_) => None,
        }
    }

    /// Sends an escape response back to the sandbox client (M22).
    ///
    /// ## Arguments
    ///
    /// * `request_id` - The ID of the escape request this response is for
    /// * `response` - The escape response (allowed/denied with reason)
    pub async fn send_escape_response(
        &self,
        request_id: u64,
        response: EscapeResponse,
    ) -> Result<()> {
        let supervisor_response = SupervisorEscapeResponse::new(request_id, response);
        self.escape_response_tx
            .send(supervisor_response)
            .map_err(|_| SupervisorError::ResponseChannelClosed)
    }

    /// Sends an "escape denied" response back to the sandbox client (M22).
    ///
    /// Convenience method for the common denial case.
    pub async fn send_escape_denied(&self, request_id: u64, reason: Option<String>) -> Result<()> {
        self.send_escape_response(
            request_id,
            EscapeResponse {
                allowed: false,
                reason,
            },
        )
        .await
    }

    /// Sends an "escape allowed" response back to the sandbox client (M22).
    ///
    /// Convenience method for the approval case.
    pub async fn send_escape_allowed(&self, request_id: u64) -> Result<()> {
        self.send_escape_response(
            request_id,
            EscapeResponse {
                allowed: true,
                reason: None,
            },
        )
        .await
    }

    /// Checks if the client is still connected.
    pub fn is_connected(&self) -> bool {
        !self.response_tx.is_closed()
    }
}

/// Policy decision callback type.
///
/// This type alias defines the signature for policy decision functions
/// that can be used with `AutoRespondingSupervisor`.
pub type PolicyDecisionFn =
    Box<dyn Fn(&FilesystemRequest) -> FilesystemResponse + Send + Sync + 'static>;

/// A supervisor that automatically responds to requests based on a policy function.
///
/// This is useful for testing or for implementing simple policy-based supervisors
/// that don't require interactive approval.
///
/// ## Example
///
/// ```rust,ignore
/// use sandbox_proto::supervisor::{SupervisorChannel, AutoRespondingSupervisor};
/// use sandbox_proto::{FilesystemRequest, FilesystemResponse};
///
/// let (client, server) = SupervisorChannel::new();
///
/// // Create a supervisor that allows all reads but denies writes
/// let policy = |req: &FilesystemRequest| {
///     if req.operation == "read" {
///         FilesystemResponse { allow: true, reason: None }
///     } else {
///         FilesystemResponse { allow: false, reason: Some("Write not allowed".into()) }
///     }
/// };
///
/// let auto_supervisor = AutoRespondingSupervisor::new(server, Box::new(policy));
/// tokio::spawn(auto_supervisor.run());
/// ```
pub struct AutoRespondingSupervisor {
    server: SupervisorServer,
    policy: PolicyDecisionFn,
}

impl AutoRespondingSupervisor {
    /// Creates a new auto-responding supervisor with the given policy function.
    pub fn new(server: SupervisorServer, policy: PolicyDecisionFn) -> Self {
        Self { server, policy }
    }

    /// Runs the auto-responding supervisor loop.
    ///
    /// This method runs until the client disconnects, automatically responding
    /// to each request using the configured policy function.
    pub async fn run(self) -> Result<()> {
        loop {
            match self.server.recv_request().await {
                Ok(request) => {
                    let request_id = request.request_id;
                    let response = (self.policy)(&request.payload);
                    self.server.send_response(request_id, response).await?;
                }
                Err(SupervisorError::RequestChannelClosed) => {
                    // Client disconnected - normal shutdown
                    return Ok(());
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Processes a single request if available, returning whether one was processed.
    ///
    /// This is useful for integration with event loops that need to process
    /// supervisor requests alongside other events.
    pub async fn process_one(&self) -> Result<bool> {
        match self.server.try_recv_request() {
            Some(Ok(request)) => {
                let request_id = request.request_id;
                let response = (self.policy)(&request.payload);
                self.server.send_response(request_id, response).await?;
                Ok(true)
            }
            Some(Err(e)) => Err(e),
            None => Ok(false),
        }
    }
}

// =============================================================================
// SERIALIZATION SUPPORT
// =============================================================================
//
// These types support JSON serialization for use with external supervisor
// processes communicating over pipes, sockets, or files.

/// A framed message for wire protocol serialization.
///
/// This enum wraps both request and response types for use in a
/// bidirectional communication channel where both message types
/// may appear.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum SupervisorMessage {
    /// A filesystem access request
    #[serde(rename = "request")]
    Request(SupervisorRequest),
    /// A response to a filesystem access request
    #[serde(rename = "response")]
    Response(SupervisorResponse),
    /// An escape request from the sandbox (M22)
    #[serde(rename = "escape_request")]
    EscapeRequest(SupervisorEscapeRequest),
    /// A response to an escape request (M22)
    #[serde(rename = "escape_response")]
    EscapeResponse(SupervisorEscapeResponse),
}

impl From<SupervisorRequest> for SupervisorMessage {
    fn from(req: SupervisorRequest) -> Self {
        SupervisorMessage::Request(req)
    }
}

impl From<SupervisorResponse> for SupervisorMessage {
    fn from(resp: SupervisorResponse) -> Self {
        SupervisorMessage::Response(resp)
    }
}

impl From<SupervisorEscapeRequest> for SupervisorMessage {
    fn from(req: SupervisorEscapeRequest) -> Self {
        SupervisorMessage::EscapeRequest(req)
    }
}

impl From<SupervisorEscapeResponse> for SupervisorMessage {
    fn from(resp: SupervisorEscapeResponse) -> Self {
        SupervisorMessage::EscapeResponse(resp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    // =========================================================================
    // SupervisorChannel Tests
    // =========================================================================

    /// Verifies that SupervisorChannel::new creates connected client and server.
    #[tokio::test]
    async fn test_channel_creation() {
        let (client, server) = SupervisorChannel::new();

        assert!(client.is_connected(), "Client should be connected");
        assert!(server.is_connected(), "Server should be connected");
    }

    /// Verifies that dropping the client closes the server's receive channel.
    #[tokio::test]
    async fn test_client_disconnect_detected_by_server() {
        let (client, server) = SupervisorChannel::new();

        // Drop the client
        drop(client);

        // Server should detect the disconnect
        let result = server.recv_request().await;
        assert!(
            matches!(result, Err(SupervisorError::RequestChannelClosed)),
            "Server should detect client disconnect"
        );
    }

    /// Verifies that dropping the server causes client requests to fail.
    #[tokio::test]
    async fn test_server_disconnect_detected_by_client() {
        let (client, server) = SupervisorChannel::new();

        // Drop the server
        drop(server);

        // Client request should fail
        let request = FilesystemRequest {
            path: "/test".to_string(),
            operation: "read".to_string(),
            pid: 1,
        };

        let result = client.request_access(request, Duration::from_millis(100)).await;
        assert!(
            matches!(result, Err(SupervisorError::RequestChannelClosed)),
            "Client should detect server disconnect"
        );
    }

    // =========================================================================
    // Request-Response Correlation Tests
    // =========================================================================

    /// Verifies basic request-response flow works correctly.
    #[tokio::test]
    async fn test_basic_request_response() {
        let (client, server) = SupervisorChannel::new();

        // Use a oneshot channel to signal the server to exit after the client is done
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();

        // Spawn a task to handle the request
        let server_handle = tokio::spawn(async move {
            let request = server.recv_request().await.unwrap();
            assert_eq!(request.payload.path, "/etc/passwd");
            assert_eq!(request.payload.operation, "read");
            server.send_allow(request.request_id).await.unwrap();
            // Wait for the client to signal it's done before dropping the server
            let _ = done_rx.await;
        });

        // Send a request
        let request = FilesystemRequest {
            path: "/etc/passwd".to_string(),
            operation: "read".to_string(),
            pid: 1234,
        };

        let response = client.request_access(request, Duration::from_secs(5)).await.unwrap();

        assert!(response.allow, "Response should allow access");

        // Signal the server it can exit
        let _ = done_tx.send(());
        server_handle.await.unwrap();
    }

    /// Verifies that deny responses are correctly received.
    #[tokio::test]
    async fn test_deny_response() {
        let (client, server) = SupervisorChannel::new();

        // Use a oneshot channel to signal the server to exit after the client is done
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();

        let server_handle = tokio::spawn(async move {
            let request = server.recv_request().await.unwrap();
            server
                .send_deny(request.request_id, Some("Not allowed".to_string()))
                .await
                .unwrap();
            // Wait for the client to signal it's done before dropping the server
            let _ = done_rx.await;
        });

        let request = FilesystemRequest {
            path: "/etc/shadow".to_string(),
            operation: "read".to_string(),
            pid: 1,
        };

        let response = client.request_access(request, Duration::from_secs(5)).await.unwrap();

        assert!(!response.allow, "Response should deny access");
        assert_eq!(response.reason, Some("Not allowed".to_string()));

        // Signal the server it can exit
        let _ = done_tx.send(());
        server_handle.await.unwrap();
    }

    /// Verifies that multiple concurrent requests work correctly.
    #[tokio::test]
    async fn test_concurrent_requests() {
        let (client, server) = SupervisorChannel::new();

        // Use a oneshot channel to signal the server to exit after clients are done
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();

        // Spawn server task that handles multiple requests
        let server_handle = tokio::spawn(async move {
            for _ in 0..3 {
                let request = server.recv_request().await.unwrap();
                // Allow requests to /allowed, deny others
                if request.payload.path.contains("allowed") {
                    server.send_allow(request.request_id).await.unwrap();
                } else {
                    server.send_deny(request.request_id, None).await.unwrap();
                }
            }
            // Wait for the clients to signal they're done before dropping the server
            let _ = done_rx.await;
        });

        // Send three concurrent requests
        let client1 = client.clone();
        let client2 = client.clone();
        let client3 = client.clone();

        let handle1 = tokio::spawn(async move {
            let req = FilesystemRequest {
                path: "/allowed/file1".to_string(),
                operation: "read".to_string(),
                pid: 1,
            };
            client1.request_access(req, Duration::from_secs(5)).await
        });

        let handle2 = tokio::spawn(async move {
            let req = FilesystemRequest {
                path: "/denied/file2".to_string(),
                operation: "read".to_string(),
                pid: 2,
            };
            client2.request_access(req, Duration::from_secs(5)).await
        });

        let handle3 = tokio::spawn(async move {
            let req = FilesystemRequest {
                path: "/allowed/file3".to_string(),
                operation: "read".to_string(),
                pid: 3,
            };
            client3.request_access(req, Duration::from_secs(5)).await
        });

        let (r1, r2, r3) = tokio::join!(handle1, handle2, handle3);

        assert!(r1.unwrap().unwrap().allow, "Request 1 should be allowed");
        assert!(!r2.unwrap().unwrap().allow, "Request 2 should be denied");
        assert!(r3.unwrap().unwrap().allow, "Request 3 should be allowed");

        // Signal the server it can exit
        let _ = done_tx.send(());
        server_handle.await.unwrap();
    }

    // =========================================================================
    // Timeout Tests
    // =========================================================================

    /// Verifies that requests timeout correctly when no response is received.
    #[tokio::test]
    async fn test_request_timeout() {
        let (client, server) = SupervisorChannel::new();

        // Don't respond - just hold the server
        let _server = server;

        let request = FilesystemRequest {
            path: "/test".to_string(),
            operation: "read".to_string(),
            pid: 1,
        };

        let start = std::time::Instant::now();
        let result = client.request_access(request, Duration::from_millis(100)).await;
        let elapsed = start.elapsed();

        assert!(
            matches!(result, Err(SupervisorError::Timeout)),
            "Request should timeout"
        );
        assert!(
            elapsed >= Duration::from_millis(100),
            "Should wait at least the timeout duration"
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "Should not wait much longer than timeout"
        );
    }

    /// Verifies that timeout cleans up pending request state.
    #[tokio::test]
    async fn test_timeout_cleanup() {
        let (client, _server) = SupervisorChannel::new();

        let request = FilesystemRequest {
            path: "/test".to_string(),
            operation: "read".to_string(),
            pid: 1,
        };

        // This should timeout
        let _ = client.request_access(request, Duration::from_millis(50)).await;

        // Check that pending requests were cleaned up
        let state = client.dispatcher_state.lock().await;
        assert!(
            state.pending.is_empty(),
            "Pending requests should be cleaned up after timeout"
        );
    }

    // =========================================================================
    // AutoRespondingSupervisor Tests
    // =========================================================================

    /// Verifies that AutoRespondingSupervisor applies policy correctly.
    #[tokio::test]
    async fn test_auto_responding_supervisor() {
        let (client, server) = SupervisorChannel::new();

        // Create a policy that allows reads, denies writes
        let policy: PolicyDecisionFn = Box::new(|req: &FilesystemRequest| {
            if req.operation == "read" {
                FilesystemResponse {
                    allow: true,
                    reason: None,
                }
            } else {
                FilesystemResponse {
                    allow: false,
                    reason: Some("Write operations not allowed".to_string()),
                }
            }
        });

        let auto_supervisor = AutoRespondingSupervisor::new(server, policy);

        // Spawn the auto-responder
        let supervisor_handle = tokio::spawn(auto_supervisor.run());

        // Test a read request (should be allowed)
        let read_req = FilesystemRequest {
            path: "/test".to_string(),
            operation: "read".to_string(),
            pid: 1,
        };
        let read_response = client.request_access(read_req, Duration::from_secs(5)).await.unwrap();
        assert!(read_response.allow, "Read should be allowed");

        // Test a write request (should be denied)
        let write_req = FilesystemRequest {
            path: "/test".to_string(),
            operation: "write".to_string(),
            pid: 1,
        };
        let write_response =
            client.request_access(write_req, Duration::from_secs(5)).await.unwrap();
        assert!(!write_response.allow, "Write should be denied");
        assert_eq!(
            write_response.reason,
            Some("Write operations not allowed".to_string())
        );

        // Drop the client to stop the supervisor
        drop(client);
        let _ = supervisor_handle.await;
    }

    /// Verifies that process_one handles requests correctly.
    #[tokio::test]
    async fn test_auto_responding_supervisor_process_one() {
        let (client, server) = SupervisorChannel::new();

        let policy: PolicyDecisionFn = Box::new(|_| FilesystemResponse {
            allow: true,
            reason: None,
        });

        let auto_supervisor = AutoRespondingSupervisor::new(server, policy);

        // No requests yet
        let processed = auto_supervisor.process_one().await.unwrap();
        assert!(!processed, "Should return false when no requests");

        // Send a request
        let request = FilesystemRequest {
            path: "/test".to_string(),
            operation: "read".to_string(),
            pid: 1,
        };

        let client_clone = client.clone();
        let request_handle = tokio::spawn(async move {
            client_clone.request_access(request, Duration::from_secs(5)).await
        });

        // Give time for the request to be sent
        tokio::time::sleep(Duration::from_millis(10)).await;

        // Process the request
        let processed = auto_supervisor.process_one().await.unwrap();
        assert!(processed, "Should return true when request processed");

        // Verify the response was received
        let response = request_handle.await.unwrap().unwrap();
        assert!(response.allow);
    }

    // =========================================================================
    // SupervisorMessage Serialization Tests
    // =========================================================================

    /// Verifies SupervisorMessage::Request serialization.
    #[test]
    fn test_supervisor_message_request_serialization() {
        let request = SupervisorRequest::with_id(
            123,
            FilesystemRequest {
                path: "/test".to_string(),
                operation: "read".to_string(),
                pid: 1,
            },
        );

        let message = SupervisorMessage::from(request);
        let json = serde_json::to_string(&message).unwrap();

        assert!(json.contains(r#""type":"request""#), "JSON: {}", json);
        assert!(json.contains(r#""request_id":123"#), "JSON: {}", json);
    }

    /// Verifies SupervisorMessage::Response serialization.
    #[test]
    fn test_supervisor_message_response_serialization() {
        let response = SupervisorResponse::allow(456);

        let message = SupervisorMessage::from(response);
        let json = serde_json::to_string(&message).unwrap();

        assert!(json.contains(r#""type":"response""#), "JSON: {}", json);
        assert!(json.contains(r#""request_id":456"#), "JSON: {}", json);
    }

    /// Verifies SupervisorMessage round-trips correctly.
    #[test]
    fn test_supervisor_message_roundtrip() {
        let request = SupervisorRequest::with_id(
            789,
            FilesystemRequest {
                path: "/etc/passwd".to_string(),
                operation: "read".to_string(),
                pid: 1234,
            },
        );

        let original = SupervisorMessage::from(request);
        let json = serde_json::to_string(&original).unwrap();
        let deserialized: SupervisorMessage = serde_json::from_str(&json).unwrap();

        match deserialized {
            SupervisorMessage::Request(req) => {
                assert_eq!(req.request_id, 789);
                assert_eq!(req.payload.path, "/etc/passwd");
            }
            _ => panic!("Expected Request variant"),
        }
    }

    // =========================================================================
    // Error Display Tests
    // =========================================================================

    /// Verifies that SupervisorError variants display correctly.
    #[test]
    fn test_supervisor_error_display() {
        let errors = [
            (
                SupervisorError::RequestChannelClosed,
                "Request channel closed",
            ),
            (
                SupervisorError::ResponseChannelClosed,
                "Response channel closed",
            ),
            (SupervisorError::Timeout, "timed out"),
            (SupervisorError::UnknownRequestId(42), "42"),
            (
                SupervisorError::Internal("test".to_string()),
                "Internal protocol error",
            ),
        ];

        for (error, expected_substr) in errors {
            let display = format!("{}", error);
            assert!(
                display.contains(expected_substr),
                "Error '{:?}' should contain '{}', got: {}",
                error,
                expected_substr,
                display
            );
        }
    }

    /// Verifies that SupervisorError implements std::error::Error.
    #[test]
    fn test_supervisor_error_is_std_error() {
        fn assert_error<E: std::error::Error>() {}
        assert_error::<SupervisorError>();
    }

    // =========================================================================
    // Escape Channel Tests (M22)
    // =========================================================================

    /// Verifies basic escape request-response flow works correctly.
    #[tokio::test]
    async fn test_escape_basic_request_response() {
        let (client, server) = SupervisorChannel::new();

        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();

        // Spawn a server task that handles one escape request
        let server_handle = tokio::spawn(async move {
            let escape_req = server.recv_escape_request().await.unwrap();
            assert_eq!(escape_req.payload.session_id, "test-session");
            assert_eq!(escape_req.payload.command, vec!["whoami"]);

            // Deny the escape request
            server
                .send_escape_denied(escape_req.request_id, Some("Escape disabled".to_string()))
                .await
                .unwrap();

            let _ = done_rx.await;
        });

        // Send an escape request from the client
        let escape_request = EscapeRequest {
            session_id: "test-session".to_string(),
            requesting_pid: 42,
            command: vec!["whoami".to_string()],
            timestamp: 1700000000,
        };

        let response = client.request_escape(escape_request, Duration::from_secs(5)).await.unwrap();

        assert!(!response.allowed, "Escape should be denied");
        assert_eq!(response.reason, Some("Escape disabled".to_string()));

        let _ = done_tx.send(());
        server_handle.await.unwrap();
    }

    /// Verifies that escape allow responses are correctly received.
    #[tokio::test]
    async fn test_escape_allow_response() {
        let (client, server) = SupervisorChannel::new();

        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();

        let server_handle = tokio::spawn(async move {
            let escape_req = server.recv_escape_request().await.unwrap();
            server.send_escape_allowed(escape_req.request_id).await.unwrap();
            let _ = done_rx.await;
        });

        let escape_request = EscapeRequest {
            session_id: "sess-1".to_string(),
            requesting_pid: 1,
            command: vec![],
            timestamp: 0,
        };

        let response = client.request_escape(escape_request, Duration::from_secs(5)).await.unwrap();

        assert!(response.allowed, "Escape should be allowed");
        assert!(response.reason.is_none());

        let _ = done_tx.send(());
        server_handle.await.unwrap();
    }

    /// Verifies that escape requests timeout correctly when no response is received.
    #[tokio::test]
    async fn test_escape_request_timeout() {
        let (client, _server) = SupervisorChannel::new();

        let escape_request = EscapeRequest {
            session_id: "timeout-test".to_string(),
            requesting_pid: 1,
            command: vec!["sleep".to_string(), "100".to_string()],
            timestamp: 0,
        };

        let start = std::time::Instant::now();
        let result = client.request_escape(escape_request, Duration::from_millis(100)).await;
        let elapsed = start.elapsed();

        assert!(
            matches!(result, Err(SupervisorError::Timeout)),
            "Escape request should timeout"
        );
        assert!(
            elapsed >= Duration::from_millis(100),
            "Should wait at least the timeout duration"
        );
    }

    /// Verifies that escape channels work independently of filesystem channels.
    #[tokio::test]
    async fn test_escape_and_filesystem_channels_independent() {
        let (client, server) = SupervisorChannel::new();

        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();

        // Spawn server that handles both filesystem and escape requests
        let server_handle = tokio::spawn(async move {
            // Handle the filesystem request first
            let fs_req = server.recv_request().await.unwrap();
            server.send_allow(fs_req.request_id).await.unwrap();

            // Then handle the escape request
            let escape_req = server.recv_escape_request().await.unwrap();
            server
                .send_escape_denied(escape_req.request_id, Some("Not allowed".to_string()))
                .await
                .unwrap();

            let _ = done_rx.await;
        });

        // Send a filesystem request
        let fs_request = FilesystemRequest {
            path: "/test".to_string(),
            operation: "read".to_string(),
            pid: 1,
        };
        let fs_response = client.request_access(fs_request, Duration::from_secs(5)).await.unwrap();
        assert!(fs_response.allow, "Filesystem request should be allowed");

        // Send an escape request (independent channel)
        let escape_request = EscapeRequest {
            session_id: "test".to_string(),
            requesting_pid: 1,
            command: vec!["ls".to_string()],
            timestamp: 0,
        };
        let escape_response =
            client.request_escape(escape_request, Duration::from_secs(5)).await.unwrap();
        assert!(!escape_response.allowed, "Escape request should be denied");

        let _ = done_tx.send(());
        server_handle.await.unwrap();
    }

    /// Verifies SupervisorMessage escape variants serialize correctly (M22).
    #[test]
    fn test_supervisor_message_escape_request_serialization() {
        let escape_req = SupervisorEscapeRequest::with_id(
            42,
            EscapeRequest {
                session_id: "sess".to_string(),
                requesting_pid: 1,
                command: vec!["ls".to_string()],
                timestamp: 100,
            },
        );

        let message = SupervisorMessage::from(escape_req);
        let json = serde_json::to_string(&message).unwrap();

        assert!(
            json.contains(r#""type":"escape_request""#),
            "JSON: {}",
            json
        );
        assert!(json.contains(r#""request_id":42"#), "JSON: {}", json);

        // Verify round-trip
        let deserialized: SupervisorMessage = serde_json::from_str(&json).unwrap();
        match deserialized {
            SupervisorMessage::EscapeRequest(req) => {
                assert_eq!(req.request_id, 42);
                assert_eq!(req.payload.session_id, "sess");
            }
            _ => panic!("Expected EscapeRequest variant"),
        }
    }

    /// Verifies SupervisorMessage escape response variants serialize correctly (M22).
    #[test]
    fn test_supervisor_message_escape_response_serialization() {
        let escape_resp = SupervisorEscapeResponse::deny(99, Some("Denied".to_string()));

        let message = SupervisorMessage::from(escape_resp);
        let json = serde_json::to_string(&message).unwrap();

        assert!(
            json.contains(r#""type":"escape_response""#),
            "JSON: {}",
            json
        );
        assert!(json.contains(r#""request_id":99"#), "JSON: {}", json);

        // Verify round-trip
        let deserialized: SupervisorMessage = serde_json::from_str(&json).unwrap();
        match deserialized {
            SupervisorMessage::EscapeResponse(resp) => {
                assert_eq!(resp.request_id, 99);
                assert!(!resp.payload.allowed);
            }
            _ => panic!("Expected EscapeResponse variant"),
        }
    }
}
