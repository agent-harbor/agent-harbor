// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pending Request Tracking for ACP Messages
//!
//! This module provides shared infrastructure for tracking pending ACP requests
//! that expect responses. It handles request ID rewriting to prevent collisions
//! when multiple clients send requests with overlapping IDs.
//!
//! # Design
//!
//! The tracker maintains two mappings:
//! - **Pending Requests**: Internal UUID → (original request ID, response channel)
//! - **Request-to-Session**: Request ID → Session ID for response routing
//!
//! # Usage Pattern
//!
//! 1. **Register Request**: Call `register_pending_request()` with the original
//!    request ID and a oneshot channel. This returns a UUID to use in the message.
//! 2. **Send Message**: Rewrite the message to use the UUID instead of the original ID.
//! 3. **Receive Response**: Call `try_complete_pending_request()` with the response.
//!    This restores the original ID and sends the response through the channel.
//!
//! # Thread Safety
//!
//! All methods are async and use Arc<Mutex<...>> internally for thread-safe access.

use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Type alias for the pending requests map.
///
/// Maps internal UUID to (original request ID, response channel).
type PendingRequestsMap = HashMap<String, (Value, tokio::sync::oneshot::Sender<String>)>;

/// Type alias for the reverse lookup map.
///
/// Maps original request ID (as JSON string) to internal UUID.
/// This allows us to find pending requests even when the agent responds
/// with the original ID instead of the rewritten UUID.
type ReverseRequestMap = HashMap<String, String>;

/// Tracker for pending ACP requests that expect responses.
///
/// This tracker prevents request ID collisions by generating unique UUIDs
/// for each pending request and mapping them back to the original IDs.
/// It also provides request-to-session routing for responses that don't
/// include sessionId in their payload.
///
/// # Example
///
/// ```rust,ignore
/// use ah_agents::pending_request::PendingRequestTracker;
/// use tokio::sync::oneshot;
/// use serde_json::json;
///
/// let tracker = PendingRequestTracker::new();
///
/// // Register a pending request
/// let (tx, rx) = oneshot::channel();
/// let original_id = json!(123);
/// let internal_id = tracker.register_pending_request(original_id, tx).await;
///
/// // Later, when response arrives...
/// let response = json!({
///     "jsonrpc": "2.0",
///     "id": internal_id,
///     "result": {"status": "ok"}
/// });
/// let completed = tracker.try_complete_pending_request(
///     response.get("id").unwrap(),
///     response.to_string()
/// ).await;
/// assert!(completed);
/// ```
#[derive(Clone)]
pub struct PendingRequestTracker {
    /// Map internal UUID to (original request ID, response sender)
    ///
    /// When a request is registered, we generate a UUID to prevent ID collisions.
    /// This map stores the original request ID and the channel to send the
    /// response back to the caller.
    pending_requests: Arc<Mutex<PendingRequestsMap>>,

    /// Reverse map from original request ID to internal UUID
    ///
    /// This allows looking up pending requests when the agent responds with
    /// the original request ID instead of the rewritten UUID. This can happen
    /// if the agent's JSON-RPC layer doesn't properly echo back the request ID.
    reverse_lookup: Arc<Mutex<ReverseRequestMap>>,

    /// Map request ID to session ID for routing
    ///
    /// Some responses don't include sessionId in their payload. This map
    /// allows routing such responses to the correct session by request ID.
    request_to_session: Arc<Mutex<HashMap<String, String>>>,
}

impl PendingRequestTracker {
    /// Create a new empty pending request tracker.
    pub fn new() -> Self {
        Self {
            pending_requests: Arc::new(Mutex::new(HashMap::new())),
            reverse_lookup: Arc::new(Mutex::new(HashMap::new())),
            request_to_session: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Register a pending request that expects a response.
    ///
    /// Returns a unique internal request ID (UUID) to use for this request.
    /// The caller should rewrite the request message to use this UUID instead
    /// of the original request ID to prevent collisions.
    ///
    /// # Arguments
    ///
    /// * `original_id` - The original request ID from the client message
    /// * `tx` - A oneshot channel to send the response back when it arrives
    ///
    /// # Returns
    ///
    /// A UUID string that should be used as the request ID in the outgoing message.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let (response_tx, response_rx) = oneshot::channel();
    /// let internal_id = tracker.register_pending_request(
    ///     json!(123),
    ///     response_tx
    /// ).await;
    /// ```
    pub async fn register_pending_request(
        &self,
        original_id: Value,
        tx: tokio::sync::oneshot::Sender<String>,
    ) -> String {
        let internal_id = uuid::Uuid::new_v4().to_string();
        let mut pending = self.pending_requests.lock().await;
        pending.insert(internal_id.clone(), (original_id.clone(), tx));

        // Add reverse lookup mapping for cases where agent responds with original ID
        // Convert original ID to string for lookup
        let original_id_key = original_id.to_string();
        let mut reverse = self.reverse_lookup.lock().await;
        reverse.insert(original_id_key, internal_id.clone());

        internal_id
    }

    /// Try to complete a pending request with a response.
    ///
    /// If a pending request is found with the given internal ID, this method
    /// restores the original request ID in the response and sends it through
    /// the registered channel.
    ///
    /// # Arguments
    ///
    /// * `internal_id` - The internal UUID that was returned by `register_pending_request()`
    /// * `response_line` - The full response message as a JSON string
    ///
    /// # Returns
    ///
    /// `true` if a pending request was found and completed, `false` otherwise.
    ///
    /// # Behavior
    ///
    /// If the response can be parsed as JSON, the method attempts to restore
    /// the original request ID in the `id` field. If JSON parsing fails, the
    /// original response is sent as-is.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let response_line = r#"{"jsonrpc":"2.0","id":"uuid-here","result":{}}"#;
    /// let completed = tracker.try_complete_pending_request(
    ///     &json!("uuid-here"),
    ///     response_line.to_string()
    /// ).await;
    /// ```
    pub async fn try_complete_pending_request(
        &self,
        internal_id: &Value,
        response_line: String,
    ) -> bool {
        // Try to get the internal ID as a string (UUID)
        let internal_id_str = if let Some(s) = internal_id.as_str() {
            s.to_string()
        } else {
            // If the ID is not a string (e.g., it's a number), convert it to string
            // and try to look it up in the reverse mapping
            let id_key = internal_id.to_string();
            tracing::debug!(
                response_id = ?internal_id,
                response_id_str = %id_key,
                "response ID is not a string, trying reverse lookup"
            );

            let reverse = self.reverse_lookup.lock().await;
            if let Some(uuid) = reverse.get(&id_key) {
                tracing::debug!(
                    response_id = %id_key,
                    internal_id = %uuid,
                    "found internal ID via reverse lookup"
                );
                uuid.clone()
            } else {
                tracing::debug!(
                    response_id = %id_key,
                    "no reverse lookup mapping found"
                );
                return false;
            }
        };

        let mut pending = self.pending_requests.lock().await;
        let Some((original_request_id, tx)) = pending.remove(&internal_id_str) else {
            tracing::debug!(
                internal_id = %internal_id_str,
                pending_count = pending.len(),
                "no pending request found for internal ID"
            );
            return false;
        };

        // Clean up reverse lookup mapping
        let original_id_key = original_request_id.to_string();
        let mut reverse = self.reverse_lookup.lock().await;
        reverse.remove(&original_id_key);

        // Restore the original request ID in the response
        if let Ok(mut response_val) = serde_json::from_str::<Value>(&response_line) {
            if let Some(obj) = response_val.as_object_mut() {
                obj.insert("id".to_string(), original_request_id);
                let modified_response =
                    serde_json::to_string(&response_val).unwrap_or(response_line);
                let _ = tx.send(modified_response);
                return true;
            }
        }

        // Fallback: send original response if JSON parsing fails
        let _ = tx.send(response_line);
        true
    }

    /// Register a request ID to session ID mapping for response routing.
    ///
    /// This is used when responses may not include sessionId in their payload.
    /// By registering the request-to-session mapping, responses can be routed
    /// to the correct session even without an explicit sessionId field.
    ///
    /// # Arguments
    ///
    /// * `request_id` - The request ID to map (typically a UUID from `register_pending_request()`)
    /// * `session_id` - The session ID that originated the request
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// tracker.register_request_session(
    ///     "uuid-abc123".to_string(),
    ///     "session-xyz789".to_string()
    /// ).await;
    /// ```
    pub async fn register_request_session(&self, request_id: String, session_id: String) {
        let mut mappings = self.request_to_session.lock().await;
        mappings.insert(request_id, session_id);
    }

    /// Look up and remove a session ID by request ID.
    ///
    /// This is used when routing responses that don't include sessionId.
    /// The mapping is removed after retrieval to prevent memory leaks.
    ///
    /// # Arguments
    ///
    /// * `request_id` - The request ID to look up
    ///
    /// # Returns
    ///
    /// The session ID if found, or `None` if no mapping exists.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// if let Some(session_id) = tracker.take_request_session("uuid-abc123").await {
    ///     // Route response to this session
    /// }
    /// ```
    pub async fn take_request_session(&self, request_id: &str) -> Option<String> {
        let mut mappings = self.request_to_session.lock().await;
        mappings.remove(request_id)
    }
}

impl Default for PendingRequestTracker {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::sync::oneshot;

    /// Verifies request registration and completion with ID restoration.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_register_and_complete_request() {
        let tracker = PendingRequestTracker::new();
        let (tx, rx) = oneshot::channel();
        let original_id = json!(123);

        // Register request
        let internal_id = tracker.register_pending_request(original_id.clone(), tx).await;
        assert!(!internal_id.is_empty());

        // Create a response with the internal ID
        let response = json!({
            "jsonrpc": "2.0",
            "id": internal_id,
            "result": {"status": "ok"}
        });

        // Complete the request
        let completed = tracker
            .try_complete_pending_request(response.get("id").unwrap(), response.to_string())
            .await;
        assert!(completed);

        // Verify the response was sent with restored ID
        let received = rx.await.unwrap();
        let received_json: Value = serde_json::from_str(&received).unwrap();
        assert_eq!(received_json.get("id").unwrap(), &original_id);
    }

    /// Verifies false returned for completing unknown request.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_complete_nonexistent_request() {
        let tracker = PendingRequestTracker::new();
        let fake_id = json!("nonexistent-uuid");
        let response = json!({"jsonrpc": "2.0", "id": "fake", "result": {}});

        let completed = tracker.try_complete_pending_request(&fake_id, response.to_string()).await;
        assert!(!completed);
    }

    /// Verifies request-to-session mapping registration and retrieval.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_request_to_session_mapping() {
        let tracker = PendingRequestTracker::new();
        let request_id = "req-123".to_string();
        let session_id = "session-456".to_string();

        // Register mapping
        tracker.register_request_session(request_id.clone(), session_id.clone()).await;

        // Retrieve mapping
        let retrieved = tracker.take_request_session(&request_id).await;
        assert_eq!(retrieved, Some(session_id));

        // Verify it was removed
        let retrieved_again = tracker.take_request_session(&request_id).await;
        assert_eq!(retrieved_again, None);
    }

    /// Verifies Default trait creates a usable tracker.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_default_constructor() {
        let tracker = PendingRequestTracker::default();
        let (tx, _rx) = oneshot::channel();
        let internal_id = tracker.register_pending_request(json!(1), tx).await;
        assert!(!internal_id.is_empty());
    }

    /// Verifies cloned tracker shares state with original.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_clone() {
        let tracker = PendingRequestTracker::new();
        let (tx, _rx) = oneshot::channel();
        let internal_id = tracker.register_pending_request(json!(1), tx).await;

        // Clone the tracker
        let tracker_clone = tracker.clone();

        // The clone should see the same pending request
        let completed = tracker_clone
            .try_complete_pending_request(
                &json!(internal_id),
                json!({"id": internal_id, "result": {}}).to_string(),
            )
            .await;
        assert!(completed);
    }
}
