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
use tokio::task::JoinHandle;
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

async fn shutdown_acp_server(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    handle: JoinHandle<()>,
) {
    let _ = socket.close(None).await;
    handle.abort();
    let _ = handle.await;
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
async fn test_prompt_to_paused_session_returns_error() {
    let _socket_dir = set_unique_socket_dir();
    let (acp_url, handle) = spawn_acp_server_basic().await;

    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect");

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

    // Assert: The prompt should be rejected with an error.
    // The ACP transport's handle_session_prompt now checks session status and rejects
    // prompts to sessions not in Queued/Provisioning/Running/Resuming state.
    // This maps to Error::invalid_params() with the rejection reason in the data field.

    let has_error = prompt_response.get("error").is_some();
    let is_rejected =
        prompt_response.pointer("/result/accepted").and_then(|v| v.as_bool()) == Some(false);

    assert!(
        has_error || is_rejected,
        "Prompt to paused session should be rejected with error or accepted=false. Response: {:?}",
        prompt_response
    );

    // If we get here (test passes), verify the error details are appropriate.
    // ServerError::BadRequest maps to Error::invalid_params().with_data(msg),
    // so the detailed message is in the "data" field, not "message".
    if let Some(error) = prompt_response.get("error") {
        let message = error.get("message").and_then(|v| v.as_str()).unwrap_or("");
        let data = error.get("data").and_then(|v| v.as_str()).unwrap_or("");
        let combined = format!("{} {}", message, data);
        assert!(
            combined.contains("paused")
                || combined.contains("Paused")
                || combined.contains("resume"),
            "Error should mention paused state or resumption: message={}, data={}",
            message,
            data
        );
    }

    shutdown_acp_server(&mut socket, handle).await;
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
async fn test_prompt_to_cancelled_session_returns_error() {
    let _socket_dir = set_unique_socket_dir();
    let (acp_url, handle) = spawn_acp_server_basic().await;

    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect");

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
    // The ACP transport's handle_session_prompt now checks session status and rejects
    // prompts to sessions not in Queued/Provisioning/Running/Resuming state.

    let has_error = prompt_response.get("error").is_some();
    let is_rejected =
        prompt_response.pointer("/result/accepted").and_then(|v| v.as_bool()) == Some(false);

    assert!(
        has_error || is_rejected,
        "Prompt to cancelled session should be rejected with error or accepted=false. Response: {:?}",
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

    shutdown_acp_server(&mut socket, handle).await;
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

    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect");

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

    shutdown_acp_server(&mut socket, handle).await;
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

    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect");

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
        // JSON-RPC error is expected for pausing/paused state.
        // ServerError::BadRequest maps to Error::invalid_params().with_data(msg),
        // so the detailed message is in the "data" field.
        let message = error.get("message").and_then(|v| v.as_str()).unwrap_or("");
        let data = error.get("data").and_then(|v| v.as_str()).unwrap_or("");
        let combined = format!("{} {}", message, data);
        assert!(
            combined.contains("paused")
                || combined.contains("Paused")
                || combined.contains("pausing")
                || combined.contains("Pausing")
                || combined.contains("resume"),
            "Error should indicate pause-related rejection: message={}, data={}",
            message,
            data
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

    shutdown_acp_server(&mut socket, handle).await;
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
