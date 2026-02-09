// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mock RPC server for testing ask-expert command.
//!
//! This module provides a mock JSON-RPC 2.0 server that simulates the behavior
//! of the Electron automation RPC server. It can be configured with:
//!
//! - Predefined responses for specific methods
//! - Streaming events (notifications)
//! - Configurable delays for timeout testing
//! - Error conditions for error handling tests

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::time::Duration;

use crate::{Result, TestError};

/// Configuration for mock RPC server behavior.
#[derive(Debug, Clone)]
pub struct MockRpcServerConfig {
    /// Pre-configured responses keyed by method name.
    pub responses: HashMap<String, MockResponse>,
    /// Streaming events to send as notifications before the response.
    pub streaming_events: Vec<StreamingEvent>,
    /// Delay before sending response (for timeout testing).
    pub response_delay: Option<Duration>,
    /// Whether to send "ready" notification on startup.
    pub send_ready: bool,
    /// Session ID to use in responses.
    pub session_id: String,
}

impl Default for MockRpcServerConfig {
    fn default() -> Self {
        Self {
            responses: HashMap::new(),
            streaming_events: Vec::new(),
            response_delay: None,
            send_ready: true,
            session_id: uuid::Uuid::new_v4().to_string(),
        }
    }
}

impl MockRpcServerConfig {
    /// Create a configuration for a successful response.
    pub fn success(content: &str) -> Self {
        let session_id = uuid::Uuid::new_v4().to_string();
        let mut config = Self {
            session_id: session_id.clone(),
            ..Default::default()
        };

        // Add streaming events
        config.streaming_events = vec![
            StreamingEvent::Started {
                model: "mock-model".to_string(),
            },
            StreamingEvent::TextDelta {
                content: content.to_string(),
            },
            StreamingEvent::Completed { duration_ms: 1000 },
        ];

        // Add response
        config.responses.insert(
            "submitResearchBrief".to_string(),
            MockResponse::Success(serde_json::json!({
                "sessionId": session_id,
                "content": content,
                "model": "mock-model",
                "durationMs": 1000
            })),
        );

        config
    }

    /// Create a configuration for an authentication failure.
    pub fn auth_failure() -> Self {
        let mut config = Self::default();
        config.responses.insert(
            "submitResearchBrief".to_string(),
            MockResponse::Error {
                code: -32003,
                message: "AuthenticationFailed: Not logged in".to_string(),
            },
        );
        config
    }

    /// Create a configuration for a timeout scenario.
    pub fn timeout(delay: Duration) -> Self {
        let mut config = Self::success("Delayed response");
        config.response_delay = Some(delay);
        config
    }

    /// Create a configuration with streaming content.
    pub fn streaming(chunks: Vec<&str>) -> Self {
        let session_id = uuid::Uuid::new_v4().to_string();
        let mut events = vec![StreamingEvent::Started {
            model: "mock-model".to_string(),
        }];

        let mut full_content = String::new();
        for chunk in &chunks {
            events.push(StreamingEvent::TextDelta {
                content: chunk.to_string(),
            });
            full_content.push_str(chunk);
        }

        events.push(StreamingEvent::Completed { duration_ms: 1500 });

        let mut config = Self {
            session_id: session_id.clone(),
            streaming_events: events,
            ..Default::default()
        };

        config.responses.insert(
            "submitResearchBrief".to_string(),
            MockResponse::Success(serde_json::json!({
                "sessionId": session_id,
                "content": full_content,
                "model": "mock-model",
                "durationMs": 1500
            })),
        );

        config
    }

    /// Create a configuration with thinking content.
    pub fn with_thinking(thinking: &str, response: &str) -> Self {
        let session_id = uuid::Uuid::new_v4().to_string();
        let events = vec![
            StreamingEvent::Started {
                model: "mock-model".to_string(),
            },
            StreamingEvent::ThinkingDelta {
                content: thinking.to_string(),
                summarized: false,
            },
            StreamingEvent::TextDelta {
                content: response.to_string(),
            },
            StreamingEvent::Completed { duration_ms: 2000 },
        ];

        let mut config = Self {
            session_id: session_id.clone(),
            streaming_events: events,
            ..Default::default()
        };

        config.responses.insert(
            "submitResearchBrief".to_string(),
            MockResponse::Success(serde_json::json!({
                "sessionId": session_id,
                "content": response,
                "model": "mock-model",
                "durationMs": 2000
            })),
        );

        config
    }

    /// Create a configuration for a failed stream.
    pub fn stream_failure(partial_content: &str, error: &str) -> Self {
        let session_id = uuid::Uuid::new_v4().to_string();
        let events = vec![
            StreamingEvent::Started {
                model: "mock-model".to_string(),
            },
            StreamingEvent::TextDelta {
                content: partial_content.to_string(),
            },
            StreamingEvent::Failed {
                error: error.to_string(),
                error_code: Some("STREAM_ERROR".to_string()),
            },
        ];

        let mut config = Self {
            session_id: session_id.clone(),
            streaming_events: events,
            ..Default::default()
        };

        config.responses.insert(
            "submitResearchBrief".to_string(),
            MockResponse::Error {
                code: -32001,
                message: error.to_string(),
            },
        );

        config
    }
}

/// A mock response that can be either success or error.
#[derive(Debug, Clone)]
pub enum MockResponse {
    /// Successful response with JSON result.
    Success(serde_json::Value),
    /// Error response with code and message.
    Error { code: i32, message: String },
}

/// Streaming event types for mock server.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum StreamingEvent {
    /// Stream started.
    Started { model: String },
    /// Text content delta.
    TextDelta { content: String },
    /// Thinking delta.
    ThinkingDelta { content: String, summarized: bool },
    /// Stream completed.
    Completed {
        #[serde(rename = "durationMs")]
        duration_ms: u64,
    },
    /// Stream failed.
    Failed {
        error: String,
        #[serde(rename = "errorCode")]
        error_code: Option<String>,
    },
}

/// Mock RPC server that simulates Electron automation RPC.
pub struct MockRpcServer {
    config: MockRpcServerConfig,
}

impl MockRpcServer {
    /// Create a new mock server with the given configuration.
    pub fn new(config: MockRpcServerConfig) -> Self {
        Self { config }
    }

    /// Create a mock server for successful responses.
    pub fn success(content: &str) -> Self {
        Self::new(MockRpcServerConfig::success(content))
    }

    /// Create a mock server for auth failure.
    pub fn auth_failure() -> Self {
        Self::new(MockRpcServerConfig::auth_failure())
    }

    /// Create a mock server for timeout testing.
    pub fn timeout(delay: Duration) -> Self {
        Self::new(MockRpcServerConfig::timeout(delay))
    }

    /// Generate the JSON-RPC ready notification.
    pub fn ready_notification(&self) -> String {
        serde_json::to_string(&serde_json::json!({
            "jsonrpc": "2.0",
            "method": "ready"
        }))
        .expect("ready notification")
    }

    /// Generate streaming event notifications for a session.
    pub fn streaming_notifications(&self) -> Vec<String> {
        self.config
            .streaming_events
            .iter()
            .map(|event| {
                serde_json::to_string(&serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "researchBriefEvent",
                    "params": {
                        "sessionId": self.config.session_id,
                        "event": event
                    }
                }))
                .expect("streaming notification")
            })
            .collect()
    }

    /// Generate response for a method call.
    pub fn response_for(&self, method: &str, id: u64) -> String {
        match self.config.responses.get(method) {
            Some(MockResponse::Success(result)) => serde_json::to_string(&serde_json::json!({
                "jsonrpc": "2.0",
                "result": result,
                "id": id
            }))
            .expect("success response"),
            Some(MockResponse::Error { code, message }) => {
                serde_json::to_string(&serde_json::json!({
                    "jsonrpc": "2.0",
                    "error": {
                        "code": code,
                        "message": message
                    },
                    "id": id
                }))
                .expect("error response")
            }
            None => serde_json::to_string(&serde_json::json!({
                "jsonrpc": "2.0",
                "error": {
                    "code": -32601,
                    "message": format!("Method not found: {}", method)
                },
                "id": id
            }))
            .expect("not found response"),
        }
    }

    /// Get the configured response delay.
    pub fn response_delay(&self) -> Option<Duration> {
        self.config.response_delay
    }

    /// Check if ready notification should be sent.
    pub fn should_send_ready(&self) -> bool {
        self.config.send_ready
    }

    /// Get the session ID for this mock server.
    pub fn session_id(&self) -> &str {
        &self.config.session_id
    }
}

/// JSON-RPC request structure for parsing incoming requests.
#[derive(Debug, Clone, Deserialize)]
pub struct JsonRpcRequest {
    #[allow(dead_code)]
    pub jsonrpc: String,
    pub method: String,
    pub params: Option<serde_json::Value>,
    pub id: u64,
}

/// Result of a simulated RPC session that includes the captured request.
#[derive(Debug)]
pub struct SimulatedSessionResult {
    /// The captured JSON-RPC request from the client.
    pub request: JsonRpcRequest,
    /// The full output that was written (ready notification, streaming events, response).
    pub output: String,
}

/// Simulates a mock RPC server session for testing.
///
/// This function simulates the behavior of the Electron RPC server by:
/// 1. Sending a "ready" notification (if configured)
/// 2. Reading a JSON-RPC request from the provided reader
/// 3. Sending streaming notifications (if configured)
/// 4. Sending the response
///
/// This is useful for testing without actually spawning a separate process.
pub fn simulate_rpc_session<R: BufRead, W: Write>(
    server: &MockRpcServer,
    reader: &mut R,
    writer: &mut W,
) -> Result<()> {
    // Send ready notification
    if server.should_send_ready() {
        writeln!(writer, "{}", server.ready_notification())
            .map_err(|e| TestError::MockServer(format!("Failed to write ready: {}", e)))?;
        writer
            .flush()
            .map_err(|e| TestError::MockServer(format!("Failed to flush: {}", e)))?;
    }

    // Read request
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| TestError::MockServer(format!("Failed to read request: {}", e)))?;

    let request: JsonRpcRequest = serde_json::from_str(&line)
        .map_err(|e| TestError::Protocol(format!("Invalid JSON-RPC request: {}", e)))?;

    // Apply response delay if configured
    if let Some(delay) = server.response_delay() {
        std::thread::sleep(delay);
    }

    // Send streaming notifications
    for notification in server.streaming_notifications() {
        writeln!(writer, "{}", notification)
            .map_err(|e| TestError::MockServer(format!("Failed to write notification: {}", e)))?;
        writer
            .flush()
            .map_err(|e| TestError::MockServer(format!("Failed to flush: {}", e)))?;
    }

    // Send response
    let response = server.response_for(&request.method, request.id);
    writeln!(writer, "{}", response)
        .map_err(|e| TestError::MockServer(format!("Failed to write response: {}", e)))?;
    writer
        .flush()
        .map_err(|e| TestError::MockServer(format!("Failed to flush: {}", e)))?;

    Ok(())
}

/// Simulates a mock RPC server session and captures the incoming request.
///
/// This variant of `simulate_rpc_session` returns the captured request along with
/// the session output, which is useful for testing that specific parameters
/// (like `browserExecutable`) are passed correctly.
///
/// # Arguments
///
/// * `server` - The mock RPC server configuration
/// * `reader` - Input stream to read the JSON-RPC request from
/// * `writer` - Output stream to write responses and notifications to
///
/// # Returns
///
/// A `SimulatedSessionResult` containing the captured request and full output.
pub fn simulate_rpc_session_capturing<R: BufRead, W: Write>(
    server: &MockRpcServer,
    reader: &mut R,
    writer: &mut W,
) -> Result<SimulatedSessionResult> {
    // Send ready notification
    if server.should_send_ready() {
        writeln!(writer, "{}", server.ready_notification())
            .map_err(|e| TestError::MockServer(format!("Failed to write ready: {}", e)))?;
        writer
            .flush()
            .map_err(|e| TestError::MockServer(format!("Failed to flush: {}", e)))?;
    }

    // Read request
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| TestError::MockServer(format!("Failed to read request: {}", e)))?;

    let request: JsonRpcRequest = serde_json::from_str(&line)
        .map_err(|e| TestError::Protocol(format!("Invalid JSON-RPC request: {}", e)))?;

    // Apply response delay if configured
    if let Some(delay) = server.response_delay() {
        std::thread::sleep(delay);
    }

    // Send streaming notifications
    for notification in server.streaming_notifications() {
        writeln!(writer, "{}", notification)
            .map_err(|e| TestError::MockServer(format!("Failed to write notification: {}", e)))?;
        writer
            .flush()
            .map_err(|e| TestError::MockServer(format!("Failed to flush: {}", e)))?;
    }

    // Send response
    let response = server.response_for(&request.method, request.id);
    writeln!(writer, "{}", response)
        .map_err(|e| TestError::MockServer(format!("Failed to write response: {}", e)))?;
    writer
        .flush()
        .map_err(|e| TestError::MockServer(format!("Failed to flush: {}", e)))?;

    // Capture output from writer (this requires the writer to support reading back)
    // For Vec<u8> writers, we can't easily get the output here, so callers should
    // convert their writer to a string after this function returns.
    // We return an empty output here; the caller is responsible for reading the writer.
    Ok(SimulatedSessionResult {
        request,
        output: String::new(), // Caller should read from their writer
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn test_mock_server_config_success() {
        let config = MockRpcServerConfig::success("Hello world");

        assert!(config.responses.contains_key("submitResearchBrief"));
        assert!(!config.streaming_events.is_empty());
        assert!(config.send_ready);
        assert!(config.response_delay.is_none());
    }

    #[test]
    fn test_mock_server_config_auth_failure() {
        let config = MockRpcServerConfig::auth_failure();

        match config.responses.get("submitResearchBrief") {
            Some(MockResponse::Error { code, message }) => {
                assert_eq!(*code, -32003);
                assert!(message.contains("AuthenticationFailed"));
            }
            _ => panic!("Expected error response"),
        }
    }

    #[test]
    fn test_mock_server_config_timeout() {
        let delay = Duration::from_secs(5);
        let config = MockRpcServerConfig::timeout(delay);

        assert_eq!(config.response_delay, Some(delay));
    }

    #[test]
    fn test_mock_server_ready_notification() {
        let server = MockRpcServer::success("test");
        let notification = server.ready_notification();

        let parsed: serde_json::Value = serde_json::from_str(&notification).unwrap();
        assert_eq!(parsed["jsonrpc"], "2.0");
        assert_eq!(parsed["method"], "ready");
    }

    #[test]
    fn test_mock_server_streaming_notifications() {
        let server = MockRpcServer::success("test content");
        let notifications = server.streaming_notifications();

        assert!(!notifications.is_empty());

        // First should be started
        let first: serde_json::Value = serde_json::from_str(&notifications[0]).unwrap();
        assert_eq!(first["method"], "researchBriefEvent");
        assert_eq!(first["params"]["event"]["event"], "started");
    }

    #[test]
    fn test_mock_server_response_success() {
        let server = MockRpcServer::success("test");
        let response = server.response_for("submitResearchBrief", 42);

        let parsed: serde_json::Value = serde_json::from_str(&response).unwrap();
        assert_eq!(parsed["jsonrpc"], "2.0");
        assert_eq!(parsed["id"], 42);
        assert!(parsed.get("result").is_some());
        assert!(parsed.get("error").is_none());
    }

    #[test]
    fn test_mock_server_response_error() {
        let server = MockRpcServer::auth_failure();
        let response = server.response_for("submitResearchBrief", 99);

        let parsed: serde_json::Value = serde_json::from_str(&response).unwrap();
        assert_eq!(parsed["jsonrpc"], "2.0");
        assert_eq!(parsed["id"], 99);
        assert!(parsed.get("error").is_some());
        assert_eq!(parsed["error"]["code"], -32003);
    }

    #[test]
    fn test_mock_server_response_not_found() {
        let server = MockRpcServer::success("test");
        let response = server.response_for("unknownMethod", 1);

        let parsed: serde_json::Value = serde_json::from_str(&response).unwrap();
        assert_eq!(parsed["error"]["code"], -32601);
    }

    #[test]
    fn test_simulate_rpc_session() {
        let server = MockRpcServer::success("Hello!");

        let request =
            r#"{"jsonrpc": "2.0", "method": "submitResearchBrief", "params": {}, "id": 1}"#;
        let mut reader = Cursor::new(format!("{}\n", request));
        let mut writer = Vec::new();

        let result = simulate_rpc_session(&server, &mut reader, &mut writer);
        assert!(result.is_ok());

        let output = String::from_utf8(writer).unwrap();
        let lines: Vec<&str> = output.lines().collect();

        // Should have ready, streaming events, and response
        assert!(lines.len() >= 2, "Should have multiple output lines");

        // First line should be ready notification
        let ready: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(ready["method"], "ready");

        // Last line should be the response
        let response: serde_json::Value = serde_json::from_str(lines.last().unwrap()).unwrap();
        assert_eq!(response["id"], 1);
        assert!(response.get("result").is_some());
    }
}
