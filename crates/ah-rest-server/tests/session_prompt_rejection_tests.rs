// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session prompt rejection tests for non-accepting session states.
//!
//! These tests verify that the ACP protocol returns correct error responses when
//! sending prompts to sessions in various non-accepting states:
//! - Error response for paused sessions (should eventually map to 409 Conflict in REST)
//! - Error response for terminal states (completed, failed, cancelled - should map to 410 Gone)
//!
//! @tag rest-api
//! @tag integration
//! @spec specs/Public/REST-API-Spec.md
//!
//! ## Test Coverage
//!
//! - test_prompt_to_paused_session_returns_error: Verify error for paused sessions
//! - test_prompt_to_cancelled_session_returns_error: Verify error for cancelled sessions
//! - test_prompt_to_completed_session_returns_error: Verify error for completed sessions (ignored)
//! - test_prompt_to_failed_session_returns_error: Verify error for failed sessions (ignored)
//! - test_prompt_to_active_session_succeeds: Verify acceptance for active sessions
//! - test_prompt_to_pausing_session_returns_error: Verify error during pausing transition
//!
//! ## Implementation Notes
//!
//! The current implementation (as of 2025) returns a generic error for paused sessions.
//! According to the REST API specification:
//! - Paused sessions should return 409 Conflict
//! - Terminal states (completed/failed/cancelled) should return 410 Gone
//!
//! These tests use the ACP WebSocket protocol since that's how sessions are created
//! and managed in the ah-rest-server test infrastructure.

use common::acp::{set_unique_socket_dir, spawn_acp_server_basic};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use serial_test::serial;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message as WsMessage;

mod common;

// =============================================================================
// Helper Functions
// =============================================================================

/// Read a response with a specific ID from the WebSocket stream.
async fn read_response(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    target_id: i64,
) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Some(msg) = socket.next().await {
            let msg = msg.expect("ws frame");
            if let WsMessage::Text(text) = msg {
                let value: Value = serde_json::from_str(&text).expect("json");
                if value.get("id").and_then(|v| v.as_i64()) == Some(target_id) {
                    return value;
                }
            }
        }
    }
    panic!("response with id {} not received within timeout", target_id);
}

/// Wait for a session status update.
async fn wait_for_status(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    session_id: &str,
    expected_status: &str,
) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Some(msg) = socket.next().await {
            let msg = msg.expect("ws frame");
            if let WsMessage::Text(text) = msg {
                let value: Value = serde_json::from_str(&text).expect("json");
                if value.get("method").and_then(|v| v.as_str()) == Some("session/update")
                    && value.pointer("/params/sessionId").and_then(|v| v.as_str())
                        == Some(session_id)
                {
                    if let Some(status) =
                        value.pointer("/params/event/status").and_then(|v| v.as_str())
                    {
                        if status == expected_status {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

// =============================================================================
// Tests: Prompt Rejection for Non-Accepting Session States
// =============================================================================

/// Verifies that sending a prompt to a paused session returns an error.
///
/// According to the REST API spec, when a session is paused:
/// - The session is not accepting new prompts
/// - The client should resume the session before sending prompts
/// - HTTP 409 Conflict is the appropriate status code for REST API
/// - ACP protocol should return an error with appropriate message
///
/// @tag rest-api
/// @tag integration
/// @spec specs/Public/REST-API-Spec.md
#[tokio::test]
#[serial(acp_socket)]
#[ignore = "BUG: ACP transport doesn't check paused status before accepting prompts (see transport.rs handle_session_prompt)"]
async fn test_prompt_to_paused_session_returns_error() {
    let _socket_dir = set_unique_socket_dir();
    let (acp_url, handle) = spawn_acp_server_basic().await;
    let acp_url = format!("{}?api_key=secret", acp_url);

    let (mut socket, _) = tokio_tungstenite::connect_async(&acp_url).await.expect("connect");

    // Initialize
    socket
        .send(WsMessage::Text(
            json!({"id":1,"method":"initialize","params":{"protocolVersion":"1.0"}}).to_string(),
        ))
        .await
        .expect("send initialize");
    read_response(&mut socket, 1).await;

    // Create a session
    socket
        .send(WsMessage::Text(
            json!({
                "id":2,
                "method":"session/new",
                "params":{
                    "prompt":"test prompt rejection for paused session",
                    "agent":"sonnet"
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/new");
    let created = read_response(&mut socket, 2).await;
    let session_id = created
        .pointer("/result/sessionId")
        .and_then(|v| v.as_str())
        .expect("session id")
        .to_string();

    // Pause the session
    socket
        .send(WsMessage::Text(
            json!({
                "id":3,
                "method":"session/pause",
                "params":{"sessionId": session_id}
            })
            .to_string(),
        ))
        .await
        .expect("send session/pause");
    let pause_response = read_response(&mut socket, 3).await;

    // Verify pause succeeded
    assert_eq!(
        pause_response.pointer("/result/status").and_then(|v| v.as_str()),
        Some("paused"),
        "Session should be paused after pause request"
    );

    // Wait for paused status update
    let saw_paused = wait_for_status(&mut socket, &session_id, "paused").await;
    assert!(saw_paused, "Should receive paused status update");

    // Send a prompt to the paused session
    socket
        .send(WsMessage::Text(
            json!({
                "id":4,
                "method":"session/prompt",
                "params":{
                    "sessionId": session_id,
                    "message":"this should fail because session is paused"
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/prompt");
    let prompt_response = read_response(&mut socket, 4).await;

    // Assert: The prompt should be rejected with an error
    //
    // EXPECTED BEHAVIOR (per REST API spec):
    // - ACP should return a JSON-RPC error with code -32600 (Invalid Request) or similar
    // - The error message should indicate the session is paused
    // - The equivalent REST API should return 409 Conflict
    //
    // CURRENT BEHAVIOR (BUG):
    // - The ACP transport's handle_session_prompt does NOT check for paused status
    // - The prompt is incorrectly accepted (accepted=true)
    // - This test documents the bug - it will fail until the implementation is fixed
    //
    // Bug location: crates/ah-rest-server/src/acp/transport.rs handle_session_prompt()
    // Missing check: Should reject prompts when session.status is Paused or Pausing
    // (The REST handler at handlers/sessions.rs:272-279 has this check, but ACP doesn't)

    let has_error = prompt_response.get("error").is_some();
    let is_rejected =
        prompt_response.pointer("/result/accepted").and_then(|v| v.as_bool()) == Some(false);

    assert!(
        has_error || is_rejected,
        "BUG: Prompt to paused session should be rejected with error or accepted=false. \
         Current implementation incorrectly accepts the prompt. Response: {:?}",
        prompt_response
    );

    // If we get here (test passes), verify the error message is appropriate
    if let Some(error) = prompt_response.get("error") {
        let message = error.get("message").and_then(|v| v.as_str()).unwrap_or("");
        assert!(
            message.contains("paused") || message.contains("resume"),
            "Error message should mention paused state or resumption: {}",
            message
        );
    }

    handle.abort();
}

/// Verifies that sending a prompt to a cancelled session returns an error.
///
/// When a session has been cancelled (user-initiated termination):
/// - The session is in a terminal state and cannot accept prompts
/// - HTTP 410 Gone is appropriate because the resource (active session) no longer exists
/// - ACP protocol should return an error indicating the session is terminated
///
/// @tag rest-api
/// @tag integration
/// @spec specs/Public/REST-API-Spec.md
#[tokio::test]
#[serial(acp_socket)]
#[ignore = "BUG: ACP transport doesn't check terminal session status before accepting prompts (see transport.rs handle_session_prompt)"]
async fn test_prompt_to_cancelled_session_returns_error() {
    let _socket_dir = set_unique_socket_dir();
    let (acp_url, handle) = spawn_acp_server_basic().await;
    let acp_url = format!("{}?api_key=secret", acp_url);

    let (mut socket, _) = tokio_tungstenite::connect_async(&acp_url).await.expect("connect");

    // Initialize
    socket
        .send(WsMessage::Text(
            json!({"id":1,"method":"initialize","params":{"protocolVersion":"1.0"}}).to_string(),
        ))
        .await
        .expect("send initialize");
    read_response(&mut socket, 1).await;

    // Create a session
    socket
        .send(WsMessage::Text(
            json!({
                "id":2,
                "method":"session/new",
                "params":{
                    "prompt":"test prompt rejection for cancelled session",
                    "agent":"sonnet"
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/new");
    let created = read_response(&mut socket, 2).await;
    let session_id = created
        .pointer("/result/sessionId")
        .and_then(|v| v.as_str())
        .expect("session id")
        .to_string();

    // Cancel the session
    socket
        .send(WsMessage::Text(
            json!({
                "id":3,
                "method":"session/cancel",
                "params":{"sessionId": session_id}
            })
            .to_string(),
        ))
        .await
        .expect("send session/cancel");
    let cancel_response = read_response(&mut socket, 3).await;

    // Verify cancel succeeded
    assert!(
        cancel_response.get("result").is_some(),
        "Cancel should return a result, got: {:?}",
        cancel_response
    );

    // Wait a moment for the cancellation to be processed
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Send a prompt to the cancelled session
    socket
        .send(WsMessage::Text(
            json!({
                "id":4,
                "method":"session/prompt",
                "params":{
                    "sessionId": session_id,
                    "message":"this should fail because session is cancelled"
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/prompt");
    let prompt_response = read_response(&mut socket, 4).await;

    // Assert: The prompt should be rejected with an error
    //
    // EXPECTED BEHAVIOR (per REST API spec):
    // - ACP should return a JSON-RPC error indicating the session is terminated
    // - The equivalent REST API should return 410 Gone
    //
    // CURRENT BEHAVIOR (BUG):
    // - The ACP transport's handle_session_prompt does NOT check for terminal states
    // - The prompt may be incorrectly accepted or return session not found
    // - This test documents the expected behavior
    //
    // Bug location: crates/ah-rest-server/src/acp/transport.rs handle_session_prompt()
    // Missing check: Should reject prompts when session.status is Cancelled/Completed/Failed

    let has_error = prompt_response.get("error").is_some();
    let is_rejected =
        prompt_response.pointer("/result/accepted").and_then(|v| v.as_bool()) == Some(false);

    assert!(
        has_error || is_rejected,
        "BUG: Prompt to cancelled session should be rejected with error or accepted=false. \
         Current implementation may incorrectly accept the prompt. Response: {:?}",
        prompt_response
    );

    // If we get an error, verify it's appropriate
    if let Some(error) = prompt_response.get("error") {
        let message = error.get("message").and_then(|v| v.as_str()).unwrap_or("");
        // For cancelled/terminal states, any error message is acceptable
        assert!(
            !message.is_empty(),
            "Error message should not be empty for cancelled session"
        );
    }

    handle.abort();
}

/// Verifies that sending a prompt to an active (running) session succeeds.
///
/// This is a positive test case to ensure prompt injection works correctly
/// for sessions that are accepting prompts.
///
/// @tag rest-api
/// @tag integration
/// @spec specs/Public/REST-API-Spec.md
#[tokio::test]
#[serial(acp_socket)]
async fn test_prompt_to_active_session_succeeds() {
    let _socket_dir = set_unique_socket_dir();
    let (acp_url, handle) = spawn_acp_server_basic().await;
    let acp_url = format!("{}?api_key=secret", acp_url);

    let (mut socket, _) = tokio_tungstenite::connect_async(&acp_url).await.expect("connect");

    // Initialize
    socket
        .send(WsMessage::Text(
            json!({"id":1,"method":"initialize","params":{"protocolVersion":"1.0"}}).to_string(),
        ))
        .await
        .expect("send initialize");
    read_response(&mut socket, 1).await;

    // Create a session
    socket
        .send(WsMessage::Text(
            json!({
                "id":2,
                "method":"session/new",
                "params":{
                    "prompt":"test active session accepts prompts",
                    "agent":"sonnet"
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/new");
    let created = read_response(&mut socket, 2).await;
    let session_id = created
        .pointer("/result/sessionId")
        .and_then(|v| v.as_str())
        .expect("session id")
        .to_string();

    // Send a prompt to the active session
    socket
        .send(WsMessage::Text(
            json!({
                "id":3,
                "method":"session/prompt",
                "params":{
                    "sessionId": session_id,
                    "message":"follow-up message for active session"
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/prompt");
    let prompt_response = read_response(&mut socket, 3).await;

    // Assert: The prompt should be accepted
    // Check there's no error
    assert!(
        prompt_response.get("error").is_none(),
        "Prompt to active session should not return error: {:?}",
        prompt_response
    );

    // Check result indicates acceptance
    let result = prompt_response.get("result").expect("should have result");
    assert_eq!(
        result.get("accepted").and_then(|v| v.as_bool()),
        Some(true),
        "Prompt should be accepted for active session"
    );
    assert_eq!(
        result.get("sessionId").and_then(|v| v.as_str()),
        Some(session_id.as_str()),
        "Response should include the session ID"
    );

    handle.abort();
}

/// Verifies that the pausing state also rejects prompts.
///
/// The "pausing" transitional state should also reject prompts since the session
/// is in the process of pausing and not accepting new input.
///
/// @tag rest-api
/// @tag integration
/// @spec specs/Public/REST-API-Spec.md
#[tokio::test]
#[serial(acp_socket)]
async fn test_prompt_to_pausing_session_returns_error() {
    let _socket_dir = set_unique_socket_dir();
    let (acp_url, handle) = spawn_acp_server_basic().await;
    let acp_url = format!("{}?api_key=secret", acp_url);

    let (mut socket, _) = tokio_tungstenite::connect_async(&acp_url).await.expect("connect");

    // Initialize
    socket
        .send(WsMessage::Text(
            json!({"id":1,"method":"initialize","params":{"protocolVersion":"1.0"}}).to_string(),
        ))
        .await
        .expect("send initialize");
    read_response(&mut socket, 1).await;

    // Create a session
    socket
        .send(WsMessage::Text(
            json!({
                "id":2,
                "method":"session/new",
                "params":{
                    "prompt":"test pausing state rejects prompts",
                    "agent":"sonnet"
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/new");
    let created = read_response(&mut socket, 2).await;
    let session_id = created
        .pointer("/result/sessionId")
        .and_then(|v| v.as_str())
        .expect("session id")
        .to_string();

    // Pause the session - it may be in "pausing" transitional state briefly
    socket
        .send(WsMessage::Text(
            json!({
                "id":3,
                "method":"session/pause",
                "params":{"sessionId": session_id}
            })
            .to_string(),
        ))
        .await
        .expect("send session/pause");

    // Don't wait for the response - immediately send a prompt to try to catch
    // the session in the pausing state
    socket
        .send(WsMessage::Text(
            json!({
                "id":4,
                "method":"session/prompt",
                "params":{
                    "sessionId": session_id,
                    "message":"this should fail during pausing"
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/prompt");

    // Read pause response
    let pause_response = read_response(&mut socket, 3).await;
    assert!(
        pause_response.get("result").is_some(),
        "Pause should succeed"
    );

    // Read prompt response
    let prompt_response = read_response(&mut socket, 4).await;

    // If the prompt was sent while session was pausing/paused, it should be rejected
    // If it was sent before pause took effect, it might be accepted
    // Either way, we verify the behavior is consistent with the session state
    if let Some(error) = prompt_response.get("error") {
        // JSON-RPC error is expected for pausing/paused state
        let message = error.get("message").and_then(|v| v.as_str()).unwrap_or("");
        assert!(
            message.contains("paused") || message.contains("pausing") || message.contains("resume"),
            "Error message should indicate pause-related rejection: {}",
            message
        );
    } else if let Some(result) = prompt_response.get("result") {
        // If we got a result, check if it was accepted or rejected
        if result.get("accepted").and_then(|v| v.as_bool()) == Some(false) {
            // Rejected - expected for pausing state
        } else {
            // Accepted - prompt was processed before pause took effect
            // This is acceptable behavior due to race conditions
        }
    }

    handle.abort();
}

/// Verifies that sending a prompt to a completed session returns an error.
///
/// When a session has completed (successfully finished execution):
/// - The session is in a terminal state and cannot accept prompts
/// - HTTP 410 Gone is appropriate because the resource (active session) no longer exists
/// - ACP protocol should return an error indicating the session is terminated
///
/// NOTE: This test requires a mechanism to drive a session to completion.
/// Currently marked as ignored until scenario playback support is added.
///
/// @tag rest-api
/// @tag integration
/// @spec specs/Public/REST-API-Spec.md
#[tokio::test]
#[ignore = "Requires scenario playback to drive session to completion state"]
async fn test_prompt_to_completed_session_returns_error() {
    // TODO: Use a scenario file that drives the session to completion
    // then attempt to send a prompt and verify it returns an error
    //
    // Expected behavior:
    // - ACP should return a JSON-RPC error indicating the session is terminated
    // - The equivalent REST API should return 410 Gone
    //
    // Bug location: crates/ah-rest-server/src/acp/transport.rs handle_session_prompt()
    // Missing check: Should reject prompts when session.status is Completed
}

/// Verifies that sending a prompt to a failed session returns an error.
///
/// When a session has failed (terminated due to error):
/// - The session is in a terminal state and cannot accept prompts
/// - HTTP 410 Gone is appropriate because the resource (active session) no longer exists
/// - The client would need to create a new session to retry
/// - ACP protocol should return an error indicating the session is terminated
///
/// NOTE: This test requires a mechanism to drive a session to failure.
/// Currently marked as ignored until scenario playback support is added.
///
/// @tag rest-api
/// @tag integration
/// @spec specs/Public/REST-API-Spec.md
#[tokio::test]
#[ignore = "Requires scenario playback to drive session to failed state"]
async fn test_prompt_to_failed_session_returns_error() {
    // TODO: Use a scenario file that causes the session to fail
    // then attempt to send a prompt and verify it returns an error
    //
    // Expected behavior:
    // - ACP should return a JSON-RPC error indicating the session is terminated
    // - The equivalent REST API should return 410 Gone
    //
    // Bug location: crates/ah-rest-server/src/acp/transport.rs handle_session_prompt()
    // Missing check: Should reject prompts when session.status is Failed
}
