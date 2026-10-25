// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Common message routing logic for ACP agent processes.
//!
//! This module extracts the shared message routing patterns used by both
//! `access_point.rs` and `acp_pool.rs`. The routing logic is abstracted
//! via the `MessageRoutingContext` trait, allowing different architectures
//! to provide their own implementations while sharing the core routing flow.
//!
//! # Architecture
//!
//! The message router implements the following flow:
//! 1. Read messages from agent stdout
//! 2. Update activity timestamps
//! 3. Parse JSON and extract sessionId
//! 4. Check for pending request responses (has "id" but no "method")
//! 5. Route responses by request ID when sessionId is not present
//! 6. Route messages to sessions by sessionId
//!
//! # Usage
//!
//! Implement the `MessageRoutingContext` trait for your architecture-specific
//! context, then use `route_message()` to handle each message:
//!
//! ```rust,ignore
//! use ah_agents::message_router::{MessageRoutingContext, route_message};
//!
//! struct MyContext {
//!     // ... your fields
//! }
//!
//! #[async_trait::async_trait]
//! impl MessageRoutingContext for MyContext {
//!     async fn update_activity(&self) { /* ... */ }
//!     async fn try_complete_pending_request(&self, response_id: &Value, line: String) -> bool { /* ... */ }
//!     async fn take_request_session(&self, request_id: &str) -> Option<String> { /* ... */ }
//!     async fn route_to_session(&self, session_id: &str, line: String) -> Result<()> { /* ... */ }
//!     async fn on_unknown_session(&self, session_id: &str, line: &str) { /* ... */ }
//! }
//!
//! // In your router task:
//! while let Some(line_result) = stdout_reader.next().await {
//!     let line = line_result?;
//!     if let Err(e) = route_message(&context, &line).await {
//!         warn!("Routing error: {}", e);
//!     }
//! }
//! ```

use ah_acp_bridge::parsing::extract_session_id;
use anyhow::{Context, Result};
use futures::StreamExt;
use serde_json::Value;
use tokio::process::ChildStdout;
use tokio_util::codec::{FramedRead, LinesCodec};
use tracing::debug;

fn jsonrpc_id_key(id: &Value) -> Option<String> {
    match id {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Context trait for message routing operations.
///
/// This trait abstracts the differences between the access_point and acp_pool
/// architectures, allowing them to share the core routing logic while providing
/// their own implementations for architecture-specific operations.
///
/// # Design Intent
///
/// The intent of this design is to factor out the common message routing
/// pattern (read stdout → parse → extract sessionId → route) while allowing
/// each architecture to handle the details of:
/// - Activity tracking
/// - Pending request completion
/// - Session lookup and message delivery
/// - Unknown session handling
///
/// # Implementation Guidelines
///
/// Implementations should:
/// - Update activity timestamps in `update_activity()`
/// - Check pending request trackers in `try_complete_pending_request()`
/// - Look up session-request mappings in `take_request_session()`
/// - Route messages to the appropriate session in `route_to_session()`
/// - Handle unknown sessions appropriately in `on_unknown_session()`
#[async_trait::async_trait]
pub trait MessageRoutingContext: Send + Sync {
    /// Update the activity timestamp for this process/session.
    ///
    /// This is called every time a message is received from the agent stdout.
    /// Implementations should update the last activity timestamp for idle
    /// timeout tracking.
    async fn update_activity(&self);

    /// Try to complete a pending request with the given response.
    ///
    /// This is called when a message has an "id" field but no "method" field,
    /// indicating it's a response rather than a request or notification.
    ///
    /// # Arguments
    ///
    /// * `response_id` - The "id" field value from the response message
    /// * `line` - The complete response message as a JSON string
    ///
    /// # Returns
    ///
    /// `true` if a pending request was found and completed, `false` otherwise.
    ///
    /// # Implementation Notes
    ///
    /// Implementations should:
    /// - Check if this response_id matches a pending request
    /// - If found, restore the original request ID and send the response
    /// - Return true to indicate the message was handled
    /// - Return false to continue with normal routing
    async fn try_complete_pending_request(&self, response_id: &Value, line: String) -> bool;

    /// Look up and remove a session ID by request ID.
    ///
    /// This is called when a response doesn't have a sessionId in its payload,
    /// but we need to route it to a session. This uses the request ID to look
    /// up which session originated the request.
    ///
    /// # Arguments
    ///
    /// * `request_id` - The request ID to look up
    ///
    /// # Returns
    ///
    /// The session ID if a mapping exists, or `None` if not found.
    ///
    /// # Implementation Notes
    ///
    /// This should remove the mapping after lookup (take semantics), since
    /// request IDs are single-use.
    async fn take_request_session(&self, request_id: &str) -> Option<String>;

    /// Route a message to the specified session.
    ///
    /// This is the main routing method that delivers a message to its
    /// destination session.
    ///
    /// # Arguments
    ///
    /// * `session_id` - The session identifier to route to
    /// * `line` - The complete message as a JSON string
    ///
    /// # Returns
    ///
    /// `Ok(())` if the message was successfully routed, or an error if routing failed.
    ///
    /// # Implementation Notes
    ///
    /// Implementations should:
    /// - Look up the session by ID
    /// - Send the message through the appropriate channel (broadcast, mpsc, etc.)
    /// - Handle any session-specific processing (backlog, state tracking, etc.)
    /// - Return an error if the session is not found or the send fails
    async fn route_to_session(&self, session_id: &str, line: String) -> Result<()>;

    /// Handle a message for an unknown session.
    ///
    /// This is called when a message has a sessionId but no corresponding
    /// session is found in the registry or session map.
    ///
    /// # Arguments
    ///
    /// * `session_id` - The session ID that was not found
    /// * `line` - The message content (for logging purposes)
    ///
    /// # Implementation Notes
    ///
    /// Implementations typically log a warning here. In some architectures,
    /// this may indicate a configuration error or race condition.
    async fn on_unknown_session(&self, session_id: &str, line: &str);
}

/// Route a single message using the provided routing context.
///
/// This function implements the common routing logic:
/// 1. Updates activity timestamp
/// 2. Parses the JSON message
/// 3. Checks for pending request responses
/// 4. Extracts sessionId or looks up by request ID
/// 5. Routes to the appropriate session
///
/// # Arguments
///
/// * `ctx` - The routing context implementation
/// * `line` - The message line as received from agent stdout
///
/// # Returns
///
/// `Ok(())` if the message was successfully routed, or an error if parsing
/// or routing failed.
///
/// # Errors
///
/// Returns an error if:
/// - The message is not valid JSON
/// - Routing to the session fails
///
/// # Notes
///
/// Messages without a sessionId that can't be routed via request ID are
/// silently dropped (logged at debug level). This is expected behavior for
/// certain types of messages.
pub async fn route_message<C: MessageRoutingContext>(ctx: &C, line: &str) -> Result<()> {
    // Update activity timestamp
    ctx.update_activity().await;

    // Parse message to JSON
    let val: Value = serde_json::from_str(line).context("parse message as JSON")?;
    let is_response = val.get("result").is_some() || val.get("error").is_some();
    let response_id_key = if is_response {
        val.get("id").and_then(jsonrpc_id_key)
    } else {
        None
    };

    // Check if this is a response to a pending request (has "id" but no "method")
    // These are responses to requests like session/new before sessionId is established
    if let Some(response_id) = val.get("id") {
        if val.get("method").is_none() {
            // This is a response, not a request/notification
            if ctx.try_complete_pending_request(response_id, line.to_string()).await {
                // Successfully routed to pending request handler
                debug!(
                    response_id = ?response_id,
                    "routed response to pending request"
                );
                return Ok(());
            }
            // Otherwise fall through to sessionId-based routing
            debug!(
                response_id = ?response_id,
                "pending request not found, trying sessionId routing"
            );
        }
    }

    // Extract sessionId from the message
    // This checks both params.sessionId and result.sessionId
    let session_id_from_message = extract_session_id(&val);

    // If no sessionId in message, try to look up by request ID (for responses)
    let session_id: String = if let Some(sid) = session_id_from_message {
        // Best-effort cleanup for request->session mappings when responses already
        // include sessionId, so prompt mappings do not accumulate in shared mode.
        if let Some(response_id) = response_id_key.as_deref() {
            let _ = ctx.take_request_session(response_id).await;
        }
        sid
    } else if let Some(response_id) = response_id_key {
        // This is a response without sessionId - look up session by request ID
        if let Some(sid) = ctx.take_request_session(&response_id).await {
            debug!(
                request_id = %response_id,
                session_id = %sid,
                "routed response by request ID"
            );
            sid
        } else {
            debug!("message without sessionId and unknown request ID: {}", line);
            return Ok(()); // Silently drop - this is expected for some messages
        }
    } else {
        debug!("message without sessionId: {}", line);
        return Ok(()); // Silently drop - this is expected for some messages
    };

    // Route to the session
    // Note: The context implementation handles session lookup and any
    // architecture-specific processing (backlog, state tracking, etc.)
    match ctx.route_to_session(&session_id, line.to_string()).await {
        Ok(()) => {
            debug!(session_id = %session_id, "routed message to session");
            Ok(())
        }
        Err(e) => {
            // Check if this is a "session not found" case
            // Different implementations may return different errors, so we
            // delegate to the context to handle this case
            ctx.on_unknown_session(&session_id, line).await;
            Err(e)
        }
    }
}

/// Spawns a background task that reads messages from agent stdout and routes them.
///
/// This is a generic helper that works with any `MessageRoutingContext` implementation.
/// The task runs until the stdout stream closes or an error occurs.
///
/// # Arguments
/// * `context` - The routing context implementing `MessageRoutingContext`
/// * `stdout_reader` - Framed reader for the agent's stdout
///
/// # Returns
///
/// A `JoinHandle` for the spawned task. Await this handle if you need to wait for
/// the routing task to complete (e.g., to perform cleanup after stdout closes).
///
/// # Example
/// ```ignore
/// let context = MyRoutingContext::new(...);
/// let stdout_reader = FramedRead::new(child.stdout.take().unwrap(), LinesCodec::new());
/// let handle = spawn_message_router_task(context, stdout_reader);
/// // Optionally wait for completion:
/// handle.await.ok();
/// ```
pub fn spawn_message_router_task<C>(
    context: C,
    mut stdout_reader: FramedRead<ChildStdout, LinesCodec>,
) -> tokio::task::JoinHandle<()>
where
    C: MessageRoutingContext + 'static,
{
    tokio::spawn(async move {
        while let Some(line_result) = stdout_reader.next().await {
            match line_result {
                Ok(line) => {
                    if let Err(e) = route_message(&context, &line).await {
                        tracing::warn!(error = %e, "message routing error");
                    }
                }
                Err(e) => {
                    tracing::error!(error = %e, "stdout read error");
                    break;
                }
            }
        }
        tracing::debug!("message router task exiting");
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    /// Mock routing context for testing
    struct MockContext {
        activity_count: Arc<Mutex<usize>>,
        pending_requests: Arc<Mutex<std::collections::HashMap<String, String>>>,
        request_sessions: Arc<Mutex<std::collections::HashMap<String, String>>>,
        routed_messages: Arc<Mutex<Vec<(String, String)>>>,
        unknown_sessions: Arc<Mutex<Vec<String>>>,
    }

    impl MockContext {
        fn new() -> Self {
            Self {
                activity_count: Arc::new(Mutex::new(0)),
                pending_requests: Arc::new(Mutex::new(std::collections::HashMap::new())),
                request_sessions: Arc::new(Mutex::new(std::collections::HashMap::new())),
                routed_messages: Arc::new(Mutex::new(Vec::new())),
                unknown_sessions: Arc::new(Mutex::new(Vec::new())),
            }
        }

        async fn add_pending_request(&self, response_id: &str, original_id: &str) {
            let mut pending = self.pending_requests.lock().await;
            pending.insert(response_id.to_string(), original_id.to_string());
        }

        async fn add_request_session(&self, request_id: &str, session_id: &str) {
            let mut sessions = self.request_sessions.lock().await;
            sessions.insert(request_id.to_string(), session_id.to_string());
        }

        async fn activity_count(&self) -> usize {
            *self.activity_count.lock().await
        }

        async fn routed_messages(&self) -> Vec<(String, String)> {
            self.routed_messages.lock().await.clone()
        }

        #[allow(dead_code)] // Helper for potential future tests
        async fn unknown_sessions(&self) -> Vec<String> {
            self.unknown_sessions.lock().await.clone()
        }
    }

    #[async_trait::async_trait]
    impl MessageRoutingContext for MockContext {
        async fn update_activity(&self) {
            let mut count = self.activity_count.lock().await;
            *count += 1;
        }

        async fn try_complete_pending_request(&self, response_id: &Value, _line: String) -> bool {
            let mut pending = self.pending_requests.lock().await;
            if let Some(response_id_str) = response_id.as_str() {
                pending.remove(response_id_str).is_some()
            } else {
                false
            }
        }

        async fn take_request_session(&self, request_id: &str) -> Option<String> {
            let mut sessions = self.request_sessions.lock().await;
            sessions.remove(request_id)
        }

        async fn route_to_session(&self, session_id: &str, line: String) -> Result<()> {
            let mut routed = self.routed_messages.lock().await;
            routed.push((session_id.to_string(), line));
            Ok(())
        }

        async fn on_unknown_session(&self, session_id: &str, _line: &str) {
            let mut unknown = self.unknown_sessions.lock().await;
            unknown.push(session_id.to_string());
        }
    }

    /// Verifies message routed by sessionId in params.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_route_message_with_session_id() {
        let ctx = MockContext::new();

        let message = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "session-123",
                "update": {"status": "active"}
            }
        })
        .to_string();

        route_message(&ctx, &message).await.unwrap();

        assert_eq!(ctx.activity_count().await, 1);
        let routed = ctx.routed_messages().await;
        assert_eq!(routed.len(), 1);
        assert_eq!(routed[0].0, "session-123");
    }

    /// Verifies pending request response handled correctly.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_route_pending_request_response() {
        let ctx = MockContext::new();
        ctx.add_pending_request("req-uuid", "req-123").await;

        let message = json!({
            "jsonrpc": "2.0",
            "id": "req-uuid",
            "result": {"sessionId": "session-456"}
        })
        .to_string();

        route_message(&ctx, &message).await.unwrap();

        assert_eq!(ctx.activity_count().await, 1);
        // Should be handled by pending request, not routed to session
        let routed = ctx.routed_messages().await;
        assert_eq!(routed.len(), 0);
    }

    /// Verifies response routed by request-to-session mapping.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_route_response_by_request_id() {
        let ctx = MockContext::new();
        ctx.add_request_session("req-789", "session-999").await;

        let message = json!({
            "jsonrpc": "2.0",
            "id": "req-789",
            "result": {"data": "test"}
        })
        .to_string();

        route_message(&ctx, &message).await.unwrap();

        assert_eq!(ctx.activity_count().await, 1);
        let routed = ctx.routed_messages().await;
        assert_eq!(routed.len(), 1);
        assert_eq!(routed[0].0, "session-999");
    }

    /// Verifies numeric response IDs are routed via request-to-session mapping.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_route_response_by_numeric_request_id() {
        let ctx = MockContext::new();
        ctx.add_request_session("42", "session-321").await;

        let message = json!({
            "jsonrpc": "2.0",
            "id": 42,
            "result": {"data": "test"}
        })
        .to_string();

        route_message(&ctx, &message).await.unwrap();

        assert_eq!(ctx.activity_count().await, 1);
        let routed = ctx.routed_messages().await;
        assert_eq!(routed.len(), 1);
        assert_eq!(routed[0].0, "session-321");
    }

    /// Verifies responses with explicit sessionId still consume request mappings.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_route_response_with_session_id_cleans_request_mapping() {
        let ctx = MockContext::new();
        ctx.add_request_session("42", "session-legacy").await;

        let message = json!({
            "jsonrpc": "2.0",
            "id": 42,
            "result": {
                "sessionId": "session-123",
                "data": "test"
            }
        })
        .to_string();

        route_message(&ctx, &message).await.unwrap();

        let routed = ctx.routed_messages().await;
        assert_eq!(routed.len(), 1);
        assert_eq!(routed[0].0, "session-123");
        assert_eq!(ctx.take_request_session("42").await, None);
    }

    /// Verifies messages without session ID update activity but not routed.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_route_message_without_session_id() {
        let ctx = MockContext::new();

        let message = json!({
            "jsonrpc": "2.0",
            "method": "some/notification",
            "params": {"data": "test"}
        })
        .to_string();

        // Should succeed but not route anywhere
        route_message(&ctx, &message).await.unwrap();

        assert_eq!(ctx.activity_count().await, 1);
        let routed = ctx.routed_messages().await;
        assert_eq!(routed.len(), 0);
    }

    /// Verifies error returned for invalid JSON input.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_route_invalid_json() {
        let ctx = MockContext::new();

        let message = "not valid json";

        // Should return an error
        let result = route_message(&ctx, message).await;
        assert!(result.is_err());
    }
}
