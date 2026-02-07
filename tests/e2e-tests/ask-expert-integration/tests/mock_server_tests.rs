// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for the mock RPC server infrastructure.

use ask_expert_integration::mock_server::*;
use ask_expert_integration::{Result, init_test_tracing};
use std::io::Cursor;
use std::time::Duration;

/// Write a test log file for debugging test failures.
fn write_log(test_name: &str) -> std::path::PathBuf {
    let timestamp = chrono::Utc::now().timestamp_nanos_opt().expect("timestamp within range");
    let path = std::env::temp_dir().join(format!("mock-server-test-{test_name}-{timestamp}.log"));
    let mut file = std::fs::File::create(&path).expect("log file");
    use std::io::Write;
    writeln!(file, "test:{test_name} timestamp:{timestamp}").expect("write log");
    path
}

// =============================================================================
// MockRpcServerConfig Tests
// =============================================================================

/// Tests that success configuration creates correct responses.
#[test]
fn test_mock_rpc_config_success() {
    let _log_path = write_log("test_mock_rpc_config_success");

    let config = MockRpcServerConfig::success("Test response content");

    // Should have submitResearchBrief response
    assert!(config.responses.contains_key("submitResearchBrief"));

    // Should have streaming events
    assert!(!config.streaming_events.is_empty());

    // Should send ready notification by default
    assert!(config.send_ready);

    // Should have no response delay by default
    assert!(config.response_delay.is_none());
}

/// Tests that auth failure configuration creates correct error response.
#[test]
fn test_mock_rpc_config_auth_failure() {
    let _log_path = write_log("test_mock_rpc_config_auth_failure");

    let config = MockRpcServerConfig::auth_failure();

    match config.responses.get("submitResearchBrief") {
        Some(MockResponse::Error { code, message }) => {
            assert_eq!(*code, -32003);
            assert!(message.contains("AuthenticationFailed"));
        }
        _ => panic!("Expected error response for submitResearchBrief"),
    }
}

/// Tests that timeout configuration sets correct delay.
#[test]
fn test_mock_rpc_config_timeout() {
    let _log_path = write_log("test_mock_rpc_config_timeout");

    let delay = Duration::from_secs(10);
    let config = MockRpcServerConfig::timeout(delay);

    assert_eq!(config.response_delay, Some(delay));
    assert!(config.responses.contains_key("submitResearchBrief"));
}

/// Tests streaming configuration with multiple chunks.
#[test]
fn test_mock_rpc_config_streaming() {
    let _log_path = write_log("test_mock_rpc_config_streaming");

    let chunks = vec!["First chunk ", "second chunk ", "final chunk."];
    let config = MockRpcServerConfig::streaming(chunks);

    // Should have started, text deltas, and completed events
    let event_types: Vec<_> = config
        .streaming_events
        .iter()
        .map(|e| match e {
            StreamingEvent::Started { .. } => "started",
            StreamingEvent::TextDelta { .. } => "text_delta",
            StreamingEvent::ThinkingDelta { .. } => "thinking_delta",
            StreamingEvent::Completed { .. } => "completed",
            StreamingEvent::Failed { .. } => "failed",
        })
        .collect();

    assert!(event_types.contains(&"started"));
    assert!(event_types.contains(&"text_delta"));
    assert!(event_types.contains(&"completed"));
}

/// Tests configuration with thinking content.
#[test]
fn test_mock_rpc_config_with_thinking() {
    let _log_path = write_log("test_mock_rpc_config_with_thinking");

    let config = MockRpcServerConfig::with_thinking("Analyzing...", "The answer is clear.");

    let has_thinking = config
        .streaming_events
        .iter()
        .any(|e| matches!(e, StreamingEvent::ThinkingDelta { .. }));

    assert!(has_thinking, "Should have thinking event");
}

/// Tests stream failure configuration.
#[test]
fn test_mock_rpc_config_stream_failure() {
    let _log_path = write_log("test_mock_rpc_config_stream_failure");

    let config = MockRpcServerConfig::stream_failure("Partial response", "Connection lost");

    // Should have started, text delta, then failed events
    let has_failed = config
        .streaming_events
        .iter()
        .any(|e| matches!(e, StreamingEvent::Failed { .. }));

    assert!(has_failed, "Should have failed event");

    // Response should be an error
    match config.responses.get("submitResearchBrief") {
        Some(MockResponse::Error { message, .. }) => {
            assert!(message.contains("Connection lost"));
        }
        _ => panic!("Expected error response"),
    }
}

// =============================================================================
// MockRpcServer Tests
// =============================================================================

/// Tests that mock server generates correct ready notification.
#[test]
fn test_mock_server_ready_notification() {
    let _log_path = write_log("test_mock_server_ready_notification");

    let server = MockRpcServer::success("test");
    let notification = server.ready_notification();

    let parsed: serde_json::Value = serde_json::from_str(&notification).expect("valid JSON");
    assert_eq!(parsed["jsonrpc"], "2.0");
    assert_eq!(parsed["method"], "ready");
}

/// Tests that mock server generates correct streaming notifications.
#[test]
fn test_mock_server_streaming_notifications() {
    let _log_path = write_log("test_mock_server_streaming_notifications");

    let server = MockRpcServer::success("Test content");
    let notifications = server.streaming_notifications();

    assert!(!notifications.is_empty());

    // Parse each notification
    for (i, notification) in notifications.iter().enumerate() {
        let parsed: serde_json::Value = serde_json::from_str(notification)
            .unwrap_or_else(|_| panic!("Valid JSON at index {}", i));
        assert_eq!(parsed["jsonrpc"], "2.0");
        assert_eq!(parsed["method"], "researchBriefEvent");
        assert!(parsed.get("params").is_some());
    }
}

/// Tests that mock server generates correct success response.
#[test]
fn test_mock_server_success_response() {
    let _log_path = write_log("test_mock_server_success_response");

    let server = MockRpcServer::success("Response content");
    let response = server.response_for("submitResearchBrief", 42);

    let parsed: serde_json::Value = serde_json::from_str(&response).expect("valid JSON");
    assert_eq!(parsed["jsonrpc"], "2.0");
    assert_eq!(parsed["id"], 42);
    assert!(parsed.get("result").is_some());
    assert!(parsed.get("error").is_none());
}

/// Tests that mock server generates correct error response.
#[test]
fn test_mock_server_error_response() {
    let _log_path = write_log("test_mock_server_error_response");

    let server = MockRpcServer::auth_failure();
    let response = server.response_for("submitResearchBrief", 99);

    let parsed: serde_json::Value = serde_json::from_str(&response).expect("valid JSON");
    assert_eq!(parsed["jsonrpc"], "2.0");
    assert_eq!(parsed["id"], 99);
    assert!(parsed.get("error").is_some());
    assert_eq!(parsed["error"]["code"], -32003);
}

/// Tests that mock server returns method not found for unknown methods.
#[test]
fn test_mock_server_method_not_found() {
    let _log_path = write_log("test_mock_server_method_not_found");

    let server = MockRpcServer::success("test");
    let response = server.response_for("unknownMethod", 1);

    let parsed: serde_json::Value = serde_json::from_str(&response).expect("valid JSON");
    assert!(parsed.get("error").is_some());
    assert_eq!(parsed["error"]["code"], -32601);
}

// =============================================================================
// RPC Session Simulation Tests
// =============================================================================

/// Tests simulate_rpc_session with successful response.
#[test]
fn test_simulate_rpc_session_success() {
    let _log_path = write_log("test_simulate_rpc_session_success");

    let server = MockRpcServer::success("Hello, world!");

    let request = r#"{"jsonrpc": "2.0", "method": "submitResearchBrief", "params": {}, "id": 1}"#;
    let mut reader = Cursor::new(format!("{}\n", request));
    let mut writer = Vec::new();

    let result = simulate_rpc_session(&server, &mut reader, &mut writer);
    assert!(result.is_ok(), "Session should succeed: {:?}", result.err());

    let output = String::from_utf8(writer).expect("valid UTF-8");
    let lines: Vec<&str> = output.lines().collect();

    // Should have ready, streaming events, and response
    assert!(lines.len() >= 2, "Should have multiple output lines");

    // First line should be ready notification
    let ready: serde_json::Value = serde_json::from_str(lines[0]).expect("valid JSON");
    assert_eq!(ready["method"], "ready");

    // Last line should be the response
    let response: serde_json::Value =
        serde_json::from_str(lines.last().unwrap()).expect("valid JSON");
    assert_eq!(response["id"], 1);
    assert!(response.get("result").is_some());
}

/// Tests simulate_rpc_session with auth failure.
#[test]
fn test_simulate_rpc_session_auth_failure() {
    let _log_path = write_log("test_simulate_rpc_session_auth_failure");

    let server = MockRpcServer::auth_failure();

    let request = r#"{"jsonrpc": "2.0", "method": "submitResearchBrief", "params": {}, "id": 42}"#;
    let mut reader = Cursor::new(format!("{}\n", request));
    let mut writer = Vec::new();

    let result = simulate_rpc_session(&server, &mut reader, &mut writer);
    assert!(result.is_ok());

    let output = String::from_utf8(writer).expect("valid UTF-8");
    let lines: Vec<&str> = output.lines().collect();

    // Last line should be error response
    let response: serde_json::Value =
        serde_json::from_str(lines.last().unwrap()).expect("valid JSON");
    assert_eq!(response["id"], 42);
    assert!(response.get("error").is_some());
    assert_eq!(response["error"]["code"], -32003);
}

/// Tests simulate_rpc_session with streaming events.
#[test]
fn test_simulate_rpc_session_streaming() {
    let _log_path = write_log("test_simulate_rpc_session_streaming");

    let chunks = vec!["First ", "second ", "third."];
    let server = MockRpcServer::new(MockRpcServerConfig::streaming(chunks));

    let request = r#"{"jsonrpc": "2.0", "method": "submitResearchBrief", "params": {}, "id": 1}"#;
    let mut reader = Cursor::new(format!("{}\n", request));
    let mut writer = Vec::new();

    simulate_rpc_session(&server, &mut reader, &mut writer).expect("session");

    let output = String::from_utf8(writer).expect("valid UTF-8");
    let lines: Vec<&str> = output.lines().collect();

    // Should have ready + (started + 3 text_delta + completed) + response = 7 lines
    assert!(lines.len() >= 6, "Should have multiple streaming events");

    // Count streaming event notifications
    let streaming_count = lines
        .iter()
        .filter(|line| {
            let json: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
            json.get("method") == Some(&serde_json::json!("researchBriefEvent"))
        })
        .count();

    assert!(
        streaming_count >= 4,
        "Should have at least 4 streaming events (started + 3 deltas)"
    );
}

/// Tests simulate_rpc_session handles invalid JSON gracefully.
#[test]
fn test_simulate_rpc_session_invalid_json() {
    let _log_path = write_log("test_simulate_rpc_session_invalid_json");

    let server = MockRpcServer::success("test");

    let request = "not valid json\n";
    let mut reader = Cursor::new(request);
    let mut writer = Vec::new();

    let result = simulate_rpc_session(&server, &mut reader, &mut writer);
    assert!(result.is_err(), "Should fail with invalid JSON");
}

// =============================================================================
// Integration Tests
// =============================================================================

/// Tests full flow with multiple request types.
#[test]
fn test_mock_server_multiple_scenarios() {
    let _log_path = write_log("test_mock_server_multiple_scenarios");

    let scenarios = vec![
        (MockRpcServerConfig::success("Success 1"), true),
        (MockRpcServerConfig::auth_failure(), false),
        (
            MockRpcServerConfig::streaming(vec!["chunk1", "chunk2"]),
            true,
        ),
    ];

    for (i, (config, expect_success)) in scenarios.iter().enumerate() {
        let server = MockRpcServer::new(config.clone());
        let request = format!(
            r#"{{"jsonrpc": "2.0", "method": "submitResearchBrief", "params": {{}}, "id": {}}}"#,
            i + 1
        );
        let mut reader = Cursor::new(format!("{}\n", request));
        let mut writer = Vec::new();

        simulate_rpc_session(&server, &mut reader, &mut writer).expect("session");

        let output = String::from_utf8(writer).expect("valid UTF-8");
        let response: serde_json::Value =
            serde_json::from_str(output.lines().last().unwrap()).expect("valid JSON");

        if *expect_success {
            assert!(
                response.get("result").is_some(),
                "Scenario {} should succeed",
                i
            );
        } else {
            assert!(
                response.get("error").is_some(),
                "Scenario {} should fail",
                i
            );
        }
    }
}
