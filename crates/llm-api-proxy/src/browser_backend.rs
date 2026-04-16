// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Browser backend dispatcher for Electron JSON-RPC communication.
//!
//! This module implements the communication protocol between the LLM API proxy
//! and an Electron-based browser automation process. It spawns a child process,
//! sends JSON-RPC 2.0 requests over stdin, and reads NDJSON responses from stdout.

use crate::config::BrowserBackendConfig;
use crate::converters::ApiFormat;
use crate::error::{Error, Result};
use crate::proxy::ProviderResponse;

use serde::{Deserialize, Serialize};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};

/// JSON-RPC 2.0 request
#[derive(Debug, Serialize)]
struct JsonRpcRequest {
    jsonrpc: String,
    method: String,
    params: serde_json::Value,
    id: u64,
}

/// JSON-RPC 2.0 response
#[derive(Debug, Deserialize)]
struct JsonRpcResponse {
    #[allow(dead_code)]
    jsonrpc: String,
    #[serde(default)]
    result: Option<serde_json::Value>,
    #[serde(default)]
    error: Option<JsonRpcError>,
    #[allow(dead_code)]
    id: u64,
}

/// JSON-RPC 2.0 error
#[derive(Debug, Deserialize)]
struct JsonRpcError {
    code: i64,
    message: String,
    #[serde(default)]
    #[allow(dead_code)]
    data: Option<serde_json::Value>,
}

/// Notification from the Electron process (no id field)
#[derive(Debug, Deserialize)]
struct JsonRpcNotification {
    #[allow(dead_code)]
    jsonrpc: String,
    method: String,
    #[serde(default)]
    params: Option<serde_json::Value>,
}

/// Dispatches a single LLM request through the browser backend.
///
/// This spawns an Electron process (or mock process for testing),
/// sends a `submitResearchBrief` JSON-RPC call, collects streamed
/// events, and returns the accumulated response.
pub struct BrowserBackendDispatcher {
    config: BrowserBackendConfig,
    /// Override for the Electron executable path (for testing with mocks).
    electron_command: Option<Vec<String>>,
}

impl BrowserBackendDispatcher {
    pub fn new(config: BrowserBackendConfig) -> Self {
        Self {
            config,
            electron_command: None,
        }
    }

    /// Create a dispatcher with a custom command (for testing with mock processes).
    pub fn with_command(config: BrowserBackendConfig, command: Vec<String>) -> Self {
        Self {
            config,
            electron_command: Some(command),
        }
    }

    /// Extract the user's prompt text from an OpenAI or Anthropic request payload.
    fn extract_prompt(payload: &serde_json::Value, format: ApiFormat) -> Result<String> {
        match format {
            ApiFormat::Anthropic => {
                // Anthropic: messages[last].content (string or array of content blocks)
                if let Some(messages) = payload.get("messages").and_then(|m| m.as_array()) {
                    if let Some(last_msg) = messages.last() {
                        if let Some(content) = last_msg.get("content") {
                            if let Some(text) = content.as_str() {
                                return Ok(text.to_string());
                            }
                            // Array of content blocks
                            if let Some(blocks) = content.as_array() {
                                let texts: Vec<&str> = blocks
                                    .iter()
                                    .filter_map(|b| {
                                        if b.get("type").and_then(|t| t.as_str()) == Some("text") {
                                            b.get("text").and_then(|t| t.as_str())
                                        } else {
                                            None
                                        }
                                    })
                                    .collect();
                                if !texts.is_empty() {
                                    return Ok(texts.join("\n"));
                                }
                            }
                        }
                    }
                }
                Err(Error::BrowserBackend {
                    message: "Could not extract prompt from Anthropic request".to_string(),
                })
            }
            ApiFormat::OpenAI | ApiFormat::OpenAIResponses => {
                // OpenAI: messages[last].content (string)
                if let Some(messages) = payload.get("messages").and_then(|m| m.as_array()) {
                    if let Some(last_msg) = messages.last() {
                        if let Some(content) = last_msg.get("content").and_then(|c| c.as_str()) {
                            return Ok(content.to_string());
                        }
                    }
                }
                // OpenAI Responses format: input (string)
                if let Some(input) = payload.get("input").and_then(|i| i.as_str()) {
                    return Ok(input.to_string());
                }
                Err(Error::BrowserBackend {
                    message: "Could not extract prompt from OpenAI request".to_string(),
                })
            }
        }
    }

    /// Dispatch a request through the browser backend.
    ///
    /// Returns a ProviderResponse with the browser's response formatted
    /// as a chat completion in the requested API format.
    pub async fn dispatch(
        &self,
        payload: &serde_json::Value,
        client_format: ApiFormat,
    ) -> Result<ProviderResponse> {
        let prompt = Self::extract_prompt(payload, client_format)?;
        let model = payload.get("model").and_then(|m| m.as_str()).map(|s| s.to_string());

        // Build the submitResearchBrief RPC request
        let rpc_params = serde_json::json!({
            "provider": self.config.provider_type,
            "profilePath": self.config.browser_profile_path,
            "researchBrief": prompt,
            "options": {
                "timeout": self.config.timeout_seconds,
                "stream": true,
                "model": model,
                "browserExecutable": self.config.browser_executable,
            }
        });

        let rpc_request = JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            method: "submitResearchBrief".to_string(),
            params: rpc_params,
            id: 1,
        };

        // Spawn the Electron process
        let mut child = self.spawn_process()?;
        let stdin = child.stdin.take().ok_or_else(|| Error::BrowserBackend {
            message: "Failed to open stdin for browser backend process".to_string(),
        })?;
        let stdout = child.stdout.take().ok_or_else(|| Error::BrowserBackend {
            message: "Failed to open stdout for browser backend process".to_string(),
        })?;

        let mut writer = stdin;
        let mut reader = BufReader::new(stdout);

        // Send the RPC request (NDJSON -- newline-delimited JSON)
        let request_json =
            serde_json::to_string(&rpc_request).map_err(|e| Error::BrowserBackend {
                message: format!("Failed to serialize RPC request: {}", e),
            })?;
        writer
            .write_all(request_json.as_bytes())
            .await
            .map_err(|e| Error::BrowserBackend {
                message: format!("Failed to write to browser backend process: {}", e),
            })?;
        writer.write_all(b"\n").await.map_err(|e| Error::BrowserBackend {
            message: format!("Failed to write newline: {}", e),
        })?;
        writer.flush().await.map_err(|e| Error::BrowserBackend {
            message: format!("Failed to flush: {}", e),
        })?;

        // Read responses -- collect text_delta events and the final response
        let mut accumulated_content = String::new();
        let mut response_model: Option<String> = None;

        let timeout = tokio::time::Duration::from_secs(self.config.timeout_seconds);
        let result = tokio::time::timeout(timeout, async {
            let mut line = String::new();
            loop {
                line.clear();
                let bytes_read =
                    reader.read_line(&mut line).await.map_err(|e| Error::BrowserBackend {
                        message: format!("Failed to read from browser backend: {}", e),
                    })?;
                if bytes_read == 0 {
                    break; // EOF
                }

                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }

                // Try to parse as a JSON-RPC response (has id field)
                if let Ok(response) = serde_json::from_str::<JsonRpcResponse>(trimmed) {
                    if let Some(error) = response.error {
                        return Err(Error::BrowserBackend {
                            message: format!(
                                "Browser backend RPC error {}: {}",
                                error.code, error.message
                            ),
                        });
                    }
                    if let Some(result) = response.result {
                        // Final response -- extract content
                        if let Some(content) = result.get("content").and_then(|c| c.as_str()) {
                            if accumulated_content.is_empty() {
                                accumulated_content = content.to_string();
                            }
                        }
                        if let Some(m) = result.get("model").and_then(|m| m.as_str()) {
                            response_model = Some(m.to_string());
                        }
                    }
                    break; // Final response received
                }

                // Try to parse as a notification (streaming event)
                if let Ok(notification) = serde_json::from_str::<JsonRpcNotification>(trimmed) {
                    if notification.method == "researchBriefEvent" {
                        if let Some(params) = &notification.params {
                            if let Some(event) = params.get("event") {
                                let event_type =
                                    event.get("type").and_then(|t| t.as_str()).unwrap_or("");
                                match event_type {
                                    "textDelta" => {
                                        if let Some(delta) =
                                            event.get("delta").and_then(|d| d.as_str())
                                        {
                                            accumulated_content.push_str(delta);
                                        }
                                    }
                                    "started" => {
                                        if let Some(m) = event.get("model").and_then(|m| m.as_str())
                                        {
                                            response_model = Some(m.to_string());
                                        }
                                    }
                                    "failed" => {
                                        let error_msg = event
                                            .get("error")
                                            .and_then(|e| e.as_str())
                                            .unwrap_or("Unknown error");
                                        return Err(Error::BrowserBackend {
                                            message: format!(
                                                "Browser backend streaming failed: {}",
                                                error_msg
                                            ),
                                        });
                                    }
                                    _ => {} // Ignore other events (thinkingDelta, etc.)
                                }
                            }
                        }
                    }
                }
            }
            Ok(())
        })
        .await;

        // Handle timeout
        match result {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                // Kill the process on timeout
                let _ = child.kill().await;
                return Err(Error::BrowserBackend {
                    message: format!(
                        "Browser backend timed out after {}s",
                        self.config.timeout_seconds
                    ),
                });
            }
        }

        // Wait for the child process to exit
        let _ = child.wait().await;

        // Build the response in the requested format
        let response_body = Self::build_response_body(
            &accumulated_content,
            response_model.as_deref().unwrap_or("browser-backend"),
            client_format,
        );

        Ok(ProviderResponse {
            status: 200,
            body: response_body,
            headers: Default::default(),
        })
    }

    fn spawn_process(&self) -> Result<Child> {
        let (program, args) = if let Some(cmd) = &self.electron_command {
            if cmd.is_empty() {
                return Err(Error::BrowserBackend {
                    message: "Empty electron command".to_string(),
                });
            }
            (cmd[0].clone(), cmd[1..].to_vec())
        } else {
            // Default: use the Electron app in automation mode
            // The actual path would be configured at runtime
            (
                "electron".to_string(),
                vec!["--automation-mode".to_string()],
            )
        };

        Command::new(&program)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| Error::BrowserBackend {
                message: format!(
                    "Failed to spawn browser backend process '{}': {}",
                    program, e
                ),
            })
    }

    /// Build a response body in the requested API format.
    fn build_response_body(content: &str, model: &str, format: ApiFormat) -> serde_json::Value {
        match format {
            ApiFormat::OpenAI | ApiFormat::OpenAIResponses => {
                serde_json::json!({
                    "id": format!("chatcmpl-browser-{}", uuid::Uuid::new_v4()),
                    "object": "chat.completion",
                    "created": chrono::Utc::now().timestamp(),
                    "model": model,
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": content
                        },
                        "finish_reason": "stop"
                    }],
                    "usage": {
                        "prompt_tokens": 0,
                        "completion_tokens": 0,
                        "total_tokens": 0
                    }
                })
            }
            ApiFormat::Anthropic => {
                serde_json::json!({
                    "id": format!("msg_browser_{}", uuid::Uuid::new_v4()),
                    "type": "message",
                    "role": "assistant",
                    "content": [{
                        "type": "text",
                        "text": content
                    }],
                    "model": model,
                    "stop_reason": "end_turn",
                    "stop_sequence": null,
                    "usage": {
                        "input_tokens": 0,
                        "output_tokens": 0
                    }
                })
            }
        }
    }
}
