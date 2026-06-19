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
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, RwLock};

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

/// Tracks the state of an ongoing browser conversation session.
///
/// When `keepAlive` is used, the Electron process keeps the browser tab open
/// on the same conversation. This struct records what has been sent so that
/// follow-up requests only send the delta (new messages).
struct ConversationState {
    /// The browser session ID returned by submitResearchBrief.
    browser_session_id: String,
    /// Number of messages that have already been sent to the browser conversation.
    /// We compare this against the incoming request's messages array to compute
    /// the delta. Only the messages at indices >= `sent_message_count` are new.
    sent_message_count: usize,
    /// The Electron child process (kept alive between calls).
    child: Child,
    /// Writer to the child's stdin.
    writer: tokio::process::ChildStdin,
    /// Reader from the child's stdout.
    reader: BufReader<tokio::process::ChildStdout>,
    /// RPC request counter for JSON-RPC id field.
    rpc_id: u64,
}

/// Dispatches a single LLM request through the browser backend.
///
/// This spawns an Electron process (or mock process for testing),
/// sends a `submitResearchBrief` JSON-RPC call, collects streamed
/// events, and returns the accumulated response.
///
/// Supports conversation continuity: when the same dispatcher is reused
/// (via the pool), it tracks which messages have been sent and uses
/// `continueResearchBrief` for follow-up prompts, sending only the
/// delta to the cloud LLM.
pub struct BrowserBackendDispatcher {
    config: BrowserBackendConfig,
    /// Override for the Electron executable path (for testing with mocks).
    electron_command: Option<Vec<String>>,
    /// Active conversation state (None = no active session).
    conversation: Option<ConversationState>,
}

impl BrowserBackendDispatcher {
    pub fn new(config: BrowserBackendConfig) -> Self {
        Self {
            config,
            electron_command: None,
            conversation: None,
        }
    }

    /// Create a dispatcher with a custom command (for testing with mock processes).
    pub fn with_command(config: BrowserBackendConfig, command: Vec<String>) -> Self {
        Self {
            config,
            electron_command: Some(command),
            conversation: None,
        }
    }

    /// Reset the conversation state (e.g., after an error or session close).
    async fn reset_conversation(&mut self) {
        if let Some(mut conv) = self.conversation.take() {
            let _ = conv.child.kill().await;
        }
    }

    /// Get the current message count from the payload.
    fn message_count(payload: &serde_json::Value) -> usize {
        payload.get("messages").and_then(|m| m.as_array()).map(|a| a.len()).unwrap_or(0)
    }

    /// Determine if this is a follow-up to an existing conversation.
    /// Returns `true` if we have an active session and the message count has grown.
    fn is_continuation(&self, payload: &serde_json::Value) -> bool {
        match &self.conversation {
            Some(conv) => Self::message_count(payload) > conv.sent_message_count,
            None => false,
        }
    }

    /// Extract only the new messages as a prompt string for continuation.
    fn extract_delta(&self, payload: &serde_json::Value, client_format: ApiFormat) -> String {
        let prev_count = self.conversation.as_ref().map(|c| c.sent_message_count).unwrap_or(0);

        let messages =
            payload.get("messages").and_then(|m| m.as_array()).cloned().unwrap_or_default();

        let new_messages = &messages[prev_count..];
        let mut delta_parts = Vec::new();

        for msg in new_messages {
            let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
            let content = crate::tool_calling::extract_single_message_content(msg, client_format);
            if !content.is_empty() {
                let role_label = match role {
                    "user" => "Human",
                    "assistant" => "Assistant",
                    "tool" => "Tool Result",
                    "system" | "developer" => "System",
                    _ => role,
                };
                delta_parts.push(format!("[{role_label}]\n{content}"));
            }
        }

        delta_parts.join("\n\n")
    }

    /// Build the initial prompt (for new conversations).
    fn build_initial_prompt(
        payload: &serde_json::Value,
        client_format: ApiFormat,
        has_tools: bool,
    ) -> Result<String> {
        if has_tools {
            Ok(
                crate::tool_calling::build_tool_augmented_prompt(payload, client_format)
                    .unwrap_or_else(|| {
                        Self::extract_prompt(payload, client_format).unwrap_or_default()
                    }),
            )
        } else {
            Self::extract_prompt(payload, client_format)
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

    /// Send a JSON-RPC request to the child process's stdin.
    async fn send_rpc_request(
        writer: &mut tokio::process::ChildStdin,
        rpc_request: &JsonRpcRequest,
    ) -> Result<()> {
        let request_json =
            serde_json::to_string(rpc_request).map_err(|e| Error::BrowserBackend {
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
        Ok(())
    }

    /// Read streaming events and the final JSON-RPC response from the child's stdout.
    ///
    /// Returns `(accumulated_content, response_model, session_id)`.
    async fn read_rpc_response(
        reader: &mut BufReader<tokio::process::ChildStdout>,
        timeout_secs: u64,
    ) -> Result<(String, Option<String>, Option<String>)> {
        let mut accumulated_content = String::new();
        let mut response_model: Option<String> = None;
        let mut session_id: Option<String> = None;

        let timeout = tokio::time::Duration::from_secs(timeout_secs);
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
                        if let Some(sid) = result.get("sessionId").and_then(|s| s.as_str()) {
                            session_id = Some(sid.to_string());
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

        match result {
            Ok(Ok(())) => Ok((accumulated_content, response_model, session_id)),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(Error::BrowserBackend {
                message: format!("Browser backend timed out after {}s", timeout_secs),
            }),
        }
    }

    /// Build a `submitResearchBrief` RPC request with `keepAlive: true`.
    fn build_submit_rpc(
        &self,
        prompt: &str,
        model: &Option<String>,
        rpc_id: u64,
    ) -> JsonRpcRequest {
        let rpc_params = serde_json::json!({
            "provider": self.config.provider_type,
            "profilePath": self.config.browser_profile_path,
            "researchBrief": prompt,
            "options": {
                "timeout": self.config.timeout_seconds,
                "stream": true,
                "model": model,
                "keepAlive": true,
            }
        });

        JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            method: "submitResearchBrief".to_string(),
            params: rpc_params,
            id: rpc_id,
        }
    }

    /// Build a `continueResearchBrief` RPC request.
    fn build_continue_rpc(&self, session_id: &str, prompt: &str, rpc_id: u64) -> JsonRpcRequest {
        let rpc_params = serde_json::json!({
            "sessionId": session_id,
            "prompt": prompt,
            "options": {
                "timeout": self.config.timeout_seconds,
                "stream": true,
            }
        });

        JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            method: "continueResearchBrief".to_string(),
            params: rpc_params,
            id: rpc_id,
        }
    }

    /// Dispatch a new conversation: spawn process, send `submitResearchBrief`,
    /// read response, and store conversation state.
    ///
    /// Returns `(accumulated_content, response_model)`.
    async fn dispatch_new_conversation(
        &mut self,
        prompt: &str,
        model: &Option<String>,
        payload: &serde_json::Value,
    ) -> Result<(String, Option<String>)> {
        // Kill any existing conversation
        self.reset_conversation().await;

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

        let rpc_request = self.build_submit_rpc(prompt, model, 1);
        Self::send_rpc_request(&mut writer, &rpc_request).await?;

        let (content, response_model, session_id) =
            match Self::read_rpc_response(&mut reader, self.config.timeout_seconds).await {
                Ok(result) => result,
                Err(e) => {
                    let _ = child.kill().await;
                    return Err(e);
                }
            };

        // If we got a session_id, store the conversation state for reuse.
        // Otherwise (process exited, no keepAlive support), just clean up.
        if let Some(sid) = session_id {
            self.conversation = Some(ConversationState {
                browser_session_id: sid,
                sent_message_count: Self::message_count(payload),
                child,
                writer,
                reader,
                rpc_id: 1,
            });
        } else {
            // Process will exit on its own (e.g., mock scripts)
            let _ = child.wait().await;
        }

        Ok((content, response_model))
    }

    /// Dispatch a continuation to an existing conversation.
    ///
    /// Returns `(accumulated_content, response_model)` on success, or an error
    /// if the process has died or communication failed.
    async fn dispatch_continuation(
        &mut self,
        delta_prompt: &str,
        payload: &serde_json::Value,
    ) -> Result<(String, Option<String>)> {
        let conv = self.conversation.as_mut().ok_or_else(|| Error::BrowserBackend {
            message: "No active conversation for continuation".to_string(),
        })?;

        let next_rpc_id = conv.rpc_id + 1;
        let session_id = conv.browser_session_id.clone();
        let timeout_secs = self.config.timeout_seconds;

        let rpc_request = self.build_continue_rpc(&session_id, delta_prompt, next_rpc_id);

        // Borrow conversation mutably for the send/read
        let conv = self.conversation.as_mut().unwrap();
        Self::send_rpc_request(&mut conv.writer, &rpc_request).await?;

        let (content, response_model, _session_id) =
            Self::read_rpc_response(&mut conv.reader, timeout_secs).await?;

        // Update conversation state
        conv.rpc_id = next_rpc_id;
        conv.sent_message_count = Self::message_count(payload);

        Ok((content, response_model))
    }

    /// Dispatch a request through the browser backend.
    ///
    /// Returns a ProviderResponse with the browser's response formatted
    /// as a chat completion in the requested API format.
    ///
    /// When the request contains tool definitions, the prompt is augmented
    /// with structured XML instructions and the response is parsed for
    /// tool call XML blocks. See [`crate::tool_calling`] for details.
    pub async fn dispatch(
        &mut self,
        payload: &serde_json::Value,
        client_format: ApiFormat,
    ) -> Result<ProviderResponse> {
        // Check if this request has tools — if so, use the tool-augmented prompt
        let has_tools =
            payload.get("tools").and_then(|t| t.as_array()).is_some_and(|a| !a.is_empty());
        let model = payload.get("model").and_then(|m| m.as_str()).map(|s| s.to_string());

        let (accumulated_content, response_model) = if self.is_continuation(payload) {
            // Follow-up: send only the delta via continueResearchBrief
            let delta = self.extract_delta(payload, client_format);
            match self.dispatch_continuation(&delta, payload).await {
                Ok(result) => result,
                Err(_) => {
                    // Continuation failed (process died, etc.) — retry as new conversation
                    self.reset_conversation().await;
                    let prompt = Self::build_initial_prompt(payload, client_format, has_tools)?;
                    self.dispatch_new_conversation(&prompt, &model, payload).await?
                }
            }
        } else {
            // New conversation
            let prompt = Self::build_initial_prompt(payload, client_format, has_tools)?;
            self.dispatch_new_conversation(&prompt, &model, payload).await?
        };

        // Build the response — check for tool calls if the request had tools
        let model_name = response_model.as_deref().unwrap_or("browser-backend");
        let response_body = if has_tools {
            // Parse the response for tool call XML blocks
            match crate::tool_calling::parse_response(&accumulated_content) {
                crate::tool_calling::ParsedResponse::ToolCalls { calls, preamble } => {
                    crate::tool_calling::build_tool_call_response(
                        &calls,
                        &preamble,
                        model_name,
                        client_format,
                    )
                }
                crate::tool_calling::ParsedResponse::Text(_) => {
                    // No tool calls found — return as normal text response
                    Self::build_response_body(&accumulated_content, model_name, client_format)
                }
            }
        } else {
            Self::build_response_body(&accumulated_content, model_name, client_format)
        };

        Ok(ProviderResponse {
            status: 200,
            body: response_body,
            headers: Default::default(),
            sse_data: None,
        })
    }

    /// Read streaming events and the final JSON-RPC response, building SSE data.
    ///
    /// Returns `(accumulated_content, response_model, session_id, sse_parts)`.
    #[allow(clippy::too_many_arguments)]
    async fn read_rpc_response_streaming(
        reader: &mut BufReader<tokio::process::ChildStdout>,
        timeout_secs: u64,
        client_format: ApiFormat,
        model_hint: &Option<String>,
        stream_id: &str,
        created: i64,
    ) -> Result<(String, Option<String>, Option<String>, Vec<String>)> {
        let mut accumulated_content = String::new();
        let mut response_model: Option<String> = None;
        let mut session_id: Option<String> = None;
        let mut sse_parts: Vec<String> = Vec::new();

        // For Anthropic format, track content block index for thinking vs text blocks
        let mut anthropic_block_index: usize = 0;
        let mut in_thinking_block = false;
        let mut emitted_message_start = false;

        let timeout = tokio::time::Duration::from_secs(timeout_secs);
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
                        if let Some(sid) = result.get("sessionId").and_then(|s| s.as_str()) {
                            session_id = Some(sid.to_string());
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
                                let model_str = response_model
                                    .as_deref()
                                    .or(model_hint.as_deref())
                                    .unwrap_or("browser-backend");

                                match event_type {
                                    "textDelta" => {
                                        if let Some(delta) =
                                            event.get("delta").and_then(|d| d.as_str())
                                        {
                                            accumulated_content.push_str(delta);

                                            match client_format {
                                                ApiFormat::OpenAI | ApiFormat::OpenAIResponses => {
                                                    sse_parts.push(Self::build_openai_sse_chunk(
                                                        stream_id,
                                                        created,
                                                        model_str,
                                                        Some(delta),
                                                        None,
                                                    ));
                                                }
                                                ApiFormat::Anthropic => {
                                                    // Emit message_start and content_block_start on first delta
                                                    if !emitted_message_start {
                                                        sse_parts.push(
                                                            Self::build_anthropic_message_start(
                                                                model_str,
                                                            ),
                                                        );
                                                        emitted_message_start = true;
                                                    }
                                                    // If we were in a thinking block, close it and start a text block
                                                    if in_thinking_block {
                                                        sse_parts.push(
                                                            Self::build_anthropic_content_block_stop(
                                                                anthropic_block_index,
                                                            ),
                                                        );
                                                        anthropic_block_index += 1;
                                                        in_thinking_block = false;
                                                    }
                                                    // Start a text block if this is the first text delta at this index
                                                    if !in_thinking_block
                                                        && (anthropic_block_index == 0
                                                            || sse_parts.iter().all(|p| {
                                                                !p.contains(&format!(
                                                                    "\"index\":{}",
                                                                    anthropic_block_index
                                                                )) || !p.contains("\"type\":\"text\"")
                                                            }))
                                                    {
                                                        // Check if we already started a text block at this index
                                                        let already_started = sse_parts.iter().any(|p| {
                                                            p.contains("content_block_start")
                                                                && p.contains(&format!(
                                                                    "\"index\":{}",
                                                                    anthropic_block_index
                                                                ))
                                                                && p.contains("\"type\":\"text\"")
                                                        });
                                                        if !already_started {
                                                            sse_parts.push(
                                                                Self::build_anthropic_content_block_start(
                                                                    anthropic_block_index,
                                                                    "text",
                                                                ),
                                                            );
                                                        }
                                                    }
                                                    sse_parts.push(
                                                        Self::build_anthropic_text_delta(
                                                            anthropic_block_index,
                                                            delta,
                                                        ),
                                                    );
                                                }
                                            }
                                        }
                                    }
                                    "thinkingDelta" => {
                                        if let Some(delta) =
                                            event.get("delta").and_then(|d| d.as_str())
                                        {
                                            match client_format {
                                                ApiFormat::Anthropic => {
                                                    if !emitted_message_start {
                                                        sse_parts.push(
                                                            Self::build_anthropic_message_start(
                                                                model_str,
                                                            ),
                                                        );
                                                        emitted_message_start = true;
                                                    }
                                                    if !in_thinking_block {
                                                        sse_parts.push(
                                                            Self::build_anthropic_content_block_start(
                                                                anthropic_block_index,
                                                                "thinking",
                                                            ),
                                                        );
                                                        in_thinking_block = true;
                                                    }
                                                    sse_parts.push(
                                                        Self::build_anthropic_thinking_delta(
                                                            anthropic_block_index,
                                                            delta,
                                                        ),
                                                    );
                                                }
                                                ApiFormat::OpenAI | ApiFormat::OpenAIResponses => {
                                                    // OpenAI format doesn't have a standard thinking stream,
                                                    // so we skip thinking deltas for OpenAI clients
                                                }
                                            }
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
                                    _ => {} // Ignore other events
                                }
                            }
                        }
                    }
                }
            }
            Ok(())
        })
        .await;

        match result {
            Ok(Ok(())) => Ok((accumulated_content, response_model, session_id, sse_parts)),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(Error::BrowserBackend {
                message: format!("Browser backend timed out after {}s", timeout_secs),
            }),
        }
    }

    /// Dispatch a new streaming conversation: spawn process, send `submitResearchBrief`,
    /// read response with SSE data, and store conversation state.
    ///
    /// Returns `(accumulated_content, response_model, sse_parts)`.
    async fn dispatch_new_conversation_streaming(
        &mut self,
        prompt: &str,
        model: &Option<String>,
        payload: &serde_json::Value,
        client_format: ApiFormat,
        stream_id: &str,
        created: i64,
    ) -> Result<(String, Option<String>, Vec<String>)> {
        // Kill any existing conversation
        self.reset_conversation().await;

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

        let rpc_request = self.build_submit_rpc(prompt, model, 1);
        Self::send_rpc_request(&mut writer, &rpc_request).await?;

        let (content, response_model, session_id, sse_parts) =
            match Self::read_rpc_response_streaming(
                &mut reader,
                self.config.timeout_seconds,
                client_format,
                model,
                stream_id,
                created,
            )
            .await
            {
                Ok(result) => result,
                Err(e) => {
                    let _ = child.kill().await;
                    return Err(e);
                }
            };

        // If we got a session_id, store the conversation state for reuse.
        if let Some(sid) = session_id {
            self.conversation = Some(ConversationState {
                browser_session_id: sid,
                sent_message_count: Self::message_count(payload),
                child,
                writer,
                reader,
                rpc_id: 1,
            });
        } else {
            let _ = child.wait().await;
        }

        Ok((content, response_model, sse_parts))
    }

    /// Dispatch a streaming continuation to an existing conversation.
    ///
    /// Returns `(accumulated_content, response_model, sse_parts)` on success.
    async fn dispatch_continuation_streaming(
        &mut self,
        delta_prompt: &str,
        payload: &serde_json::Value,
        client_format: ApiFormat,
        model_hint: &Option<String>,
        stream_id: &str,
        created: i64,
    ) -> Result<(String, Option<String>, Vec<String>)> {
        let conv = self.conversation.as_mut().ok_or_else(|| Error::BrowserBackend {
            message: "No active conversation for continuation".to_string(),
        })?;

        let next_rpc_id = conv.rpc_id + 1;
        let session_id = conv.browser_session_id.clone();
        let timeout_secs = self.config.timeout_seconds;

        let rpc_request = self.build_continue_rpc(&session_id, delta_prompt, next_rpc_id);

        let conv = self.conversation.as_mut().unwrap();
        Self::send_rpc_request(&mut conv.writer, &rpc_request).await?;

        let (content, response_model, _session_id, sse_parts) = Self::read_rpc_response_streaming(
            &mut conv.reader,
            timeout_secs,
            client_format,
            model_hint,
            stream_id,
            created,
        )
        .await?;

        // Update conversation state
        conv.rpc_id = next_rpc_id;
        conv.sent_message_count = Self::message_count(payload);

        Ok((content, response_model, sse_parts))
    }

    /// Dispatch a streaming request through the browser backend.
    ///
    /// Like `dispatch`, but also builds SSE data for streaming responses.
    /// Returns a ProviderResponse with `sse_data` populated for the HTTP handler
    /// to return as `text/event-stream`.
    pub async fn dispatch_streaming(
        &mut self,
        payload: &serde_json::Value,
        client_format: ApiFormat,
    ) -> Result<ProviderResponse> {
        // Check if this request has tools — if so, use the tool-augmented prompt
        let has_tools =
            payload.get("tools").and_then(|t| t.as_array()).is_some_and(|a| !a.is_empty());
        let model = payload.get("model").and_then(|m| m.as_str()).map(|s| s.to_string());

        let stream_id = format!(
            "chatcmpl-browser-{}",
            uuid::Uuid::new_v4().to_string().split('-').next().unwrap_or("0")
        );
        let created = chrono::Utc::now().timestamp();

        let (accumulated_content, response_model, mut sse_parts) = if self.is_continuation(payload)
        {
            // Follow-up: send only the delta via continueResearchBrief
            let delta = self.extract_delta(payload, client_format);
            match self
                .dispatch_continuation_streaming(
                    &delta,
                    payload,
                    client_format,
                    &model,
                    &stream_id,
                    created,
                )
                .await
            {
                Ok(result) => result,
                Err(_) => {
                    // Continuation failed — retry as new conversation
                    self.reset_conversation().await;
                    let prompt = Self::build_initial_prompt(payload, client_format, has_tools)?;
                    self.dispatch_new_conversation_streaming(
                        &prompt,
                        &model,
                        payload,
                        client_format,
                        &stream_id,
                        created,
                    )
                    .await?
                }
            }
        } else {
            // New conversation
            let prompt = Self::build_initial_prompt(payload, client_format, has_tools)?;
            self.dispatch_new_conversation_streaming(
                &prompt,
                &model,
                payload,
                client_format,
                &stream_id,
                created,
            )
            .await?
        };

        let final_model = response_model.as_deref().unwrap_or("browser-backend");

        // Build the final SSE termination events
        match client_format {
            ApiFormat::OpenAI | ApiFormat::OpenAIResponses => {
                sse_parts.push(Self::build_openai_sse_chunk(
                    &stream_id,
                    created,
                    final_model,
                    None,
                    Some("stop"),
                ));
                sse_parts.push("data: [DONE]\n\n".to_string());
            }
            ApiFormat::Anthropic => {
                // Close the last content block if any content was streamed
                if !sse_parts.is_empty() {
                    // Find the last content block index by checking what was emitted
                    let has_message_start = sse_parts.iter().any(|p| p.contains("message_start"));
                    if has_message_start {
                        // Count content blocks started
                        let block_count =
                            sse_parts.iter().filter(|p| p.contains("content_block_start")).count();
                        let blocks_stopped =
                            sse_parts.iter().filter(|p| p.contains("content_block_stop")).count();
                        let current_index = if block_count > 0 { block_count - 1 } else { 0 };

                        // Close the last block if not already closed
                        if block_count > blocks_stopped {
                            sse_parts.push(Self::build_anthropic_content_block_stop(current_index));
                        }
                        sse_parts.push(Self::build_anthropic_message_delta());
                        sse_parts.push(
                            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
                                .to_string(),
                        );
                    }
                }
            }
        }

        // If the request had tools, check if the accumulated response contains
        // tool call XML. If so, we replace the streaming SSE with a tool call
        // response (we can't stream tool calls incrementally because we need to
        // see the complete XML to parse it).
        if has_tools {
            match crate::tool_calling::parse_response(&accumulated_content) {
                crate::tool_calling::ParsedResponse::ToolCalls { calls, preamble } => {
                    let response_body = crate::tool_calling::build_tool_call_response(
                        &calls,
                        &preamble,
                        final_model,
                        client_format,
                    );
                    // For tool call responses, we return the body without SSE data.
                    // The proxy will return this as a JSON response, which is correct
                    // because tool call responses aren't streamed in the standard APIs either.
                    return Ok(ProviderResponse {
                        status: 200,
                        body: response_body,
                        headers: Default::default(),
                        sse_data: None,
                    });
                }
                crate::tool_calling::ParsedResponse::Text(_) => {
                    // No tool calls — fall through to normal streaming response
                }
            }
        }

        let sse_data = sse_parts.join("");

        // Build the response body (same as non-streaming)
        let response_body =
            Self::build_response_body(&accumulated_content, final_model, client_format);

        Ok(ProviderResponse {
            status: 200,
            body: response_body,
            headers: Default::default(),
            sse_data: Some(sse_data),
        })
    }

    // =========================================================================
    // SSE chunk builders
    // =========================================================================

    /// Build an OpenAI-format SSE chunk for streaming.
    fn build_openai_sse_chunk(
        id: &str,
        created: i64,
        model: &str,
        content_delta: Option<&str>,
        finish_reason: Option<&str>,
    ) -> String {
        let delta = if let Some(content) = content_delta {
            serde_json::json!({"content": content})
        } else {
            serde_json::json!({})
        };

        let chunk = serde_json::json!({
            "id": id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": model,
            "choices": [{
                "index": 0,
                "delta": delta,
                "finish_reason": finish_reason,
            }]
        });

        format!("data: {}\n\n", serde_json::to_string(&chunk).unwrap())
    }

    /// Build the Anthropic `message_start` SSE event.
    fn build_anthropic_message_start(model: &str) -> String {
        let msg = serde_json::json!({
            "type": "message_start",
            "message": {
                "id": format!("msg_browser_{}", uuid::Uuid::new_v4().to_string().split('-').next().unwrap_or("0")),
                "type": "message",
                "role": "assistant",
                "content": [],
                "model": model,
                "stop_reason": null,
                "usage": {"input_tokens": 0, "output_tokens": 0}
            }
        });
        format!(
            "event: message_start\ndata: {}\n\n",
            serde_json::to_string(&msg).unwrap()
        )
    }

    /// Build an Anthropic `content_block_start` SSE event.
    fn build_anthropic_content_block_start(index: usize, block_type: &str) -> String {
        let content_block = match block_type {
            "thinking" => serde_json::json!({"type": "thinking", "thinking": ""}),
            _ => serde_json::json!({"type": "text", "text": ""}),
        };
        let event = serde_json::json!({
            "type": "content_block_start",
            "index": index,
            "content_block": content_block,
        });
        format!(
            "event: content_block_start\ndata: {}\n\n",
            serde_json::to_string(&event).unwrap()
        )
    }

    /// Build an Anthropic `content_block_delta` SSE event for text.
    fn build_anthropic_text_delta(index: usize, text: &str) -> String {
        let event = serde_json::json!({
            "type": "content_block_delta",
            "index": index,
            "delta": {"type": "text_delta", "text": text}
        });
        format!(
            "event: content_block_delta\ndata: {}\n\n",
            serde_json::to_string(&event).unwrap()
        )
    }

    /// Build an Anthropic `content_block_delta` SSE event for thinking.
    fn build_anthropic_thinking_delta(index: usize, thinking: &str) -> String {
        let event = serde_json::json!({
            "type": "content_block_delta",
            "index": index,
            "delta": {"type": "thinking_delta", "thinking": thinking}
        });
        format!(
            "event: content_block_delta\ndata: {}\n\n",
            serde_json::to_string(&event).unwrap()
        )
    }

    /// Build an Anthropic `content_block_stop` SSE event.
    fn build_anthropic_content_block_stop(index: usize) -> String {
        let event = serde_json::json!({
            "type": "content_block_stop",
            "index": index,
        });
        format!(
            "event: content_block_stop\ndata: {}\n\n",
            serde_json::to_string(&event).unwrap()
        )
    }

    /// Build the Anthropic `message_delta` SSE event (before message_stop).
    fn build_anthropic_message_delta() -> String {
        let event = serde_json::json!({
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn"},
            "usage": {"output_tokens": 0}
        });
        format!(
            "event: message_delta\ndata: {}\n\n",
            serde_json::to_string(&event).unwrap()
        )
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

// =============================================================================
// Browser Backend Pool
// =============================================================================

/// Key for pool entries: (provider_type, profile_path)
type PoolKey = (String, String);

/// Pool entry wrapping a dispatcher with state tracking
struct PoolEntry {
    dispatcher: BrowserBackendDispatcher,
    last_used: std::time::Instant,
    /// Whether this dispatcher is currently handling a request
    busy: bool,
}

/// Manages a pool of browser backend dispatchers.
///
/// Each unique (provider_type, profile_path) combination gets at most one
/// dispatcher. Concurrent requests to the same combination are serialized
/// via a per-entry mutex. Idle dispatchers are cleaned up after a configurable
/// timeout.
pub struct BrowserBackendPool {
    /// Pool entries keyed by (provider_type, profile_path)
    entries: Arc<RwLock<HashMap<PoolKey, Arc<Mutex<PoolEntry>>>>>,
    /// Idle timeout in seconds (default: 300 = 5 minutes)
    idle_timeout_secs: u64,
    /// Command override for testing (passed to created dispatchers)
    command_override: Option<Vec<String>>,
}

impl BrowserBackendPool {
    pub fn new() -> Self {
        Self {
            entries: Arc::new(RwLock::new(HashMap::new())),
            idle_timeout_secs: 300,
            command_override: None,
        }
    }

    pub fn with_idle_timeout(idle_timeout_secs: u64) -> Self {
        Self {
            entries: Arc::new(RwLock::new(HashMap::new())),
            idle_timeout_secs,
            command_override: None,
        }
    }

    /// Create a pool with a custom command override for testing.
    pub fn with_command_override(command: Vec<String>) -> Self {
        Self {
            entries: Arc::new(RwLock::new(HashMap::new())),
            idle_timeout_secs: 300,
            command_override: Some(command),
        }
    }

    /// Set the idle timeout (builder pattern). Returns self for chaining.
    pub fn set_idle_timeout(&mut self, secs: u64) -> &mut Self {
        self.idle_timeout_secs = secs;
        self
    }

    /// Dispatch a request through a pooled browser backend.
    ///
    /// If no dispatcher exists for this provider/profile combination,
    /// one is created lazily. Concurrent requests to the same combination
    /// are serialized (the second caller waits for the first to complete).
    pub async fn dispatch(
        &self,
        config: &BrowserBackendConfig,
        payload: &serde_json::Value,
        client_format: ApiFormat,
        streaming: bool,
    ) -> Result<ProviderResponse> {
        let key = (
            config.provider_type.clone(),
            config.browser_profile_path.clone(),
        );

        // Get or create the pool entry
        let entry = {
            let mut entries = self.entries.write().await;
            entries
                .entry(key.clone())
                .or_insert_with(|| {
                    let dispatcher = if let Some(cmd) = &self.command_override {
                        BrowserBackendDispatcher::with_command(config.clone(), cmd.clone())
                    } else {
                        BrowserBackendDispatcher::new(config.clone())
                    };
                    Arc::new(Mutex::new(PoolEntry {
                        dispatcher,
                        last_used: std::time::Instant::now(),
                        busy: false,
                    }))
                })
                .clone()
        };

        // Acquire the entry mutex -- this serializes concurrent requests
        let mut entry_guard = entry.lock().await;
        entry_guard.busy = true;
        entry_guard.last_used = std::time::Instant::now();

        let result = if streaming {
            entry_guard.dispatcher.dispatch_streaming(payload, client_format).await
        } else {
            entry_guard.dispatcher.dispatch(payload, client_format).await
        };

        entry_guard.busy = false;
        entry_guard.last_used = std::time::Instant::now();

        // If the dispatch failed, remove the entry so a fresh one is created next time
        if result.is_err() {
            let mut entries = self.entries.write().await;
            entries.remove(&key);
        }

        result
    }

    /// Remove idle dispatchers that haven't been used within the idle timeout.
    /// Returns the number of entries removed.
    pub async fn cleanup_idle(&self) -> usize {
        let mut entries = self.entries.write().await;
        let timeout = std::time::Duration::from_secs(self.idle_timeout_secs);
        let before = entries.len();

        entries.retain(|_key, entry| {
            // Try to check if idle -- if we can't lock (it's busy), keep it
            match entry.try_lock() {
                Ok(guard) => {
                    if guard.busy {
                        true // Keep busy entries
                    } else {
                        guard.last_used.elapsed() < timeout
                    }
                }
                Err(_) => true, // Entry is locked (busy), keep it
            }
        });

        before - entries.len()
    }

    /// Get the number of entries in the pool (for testing/monitoring).
    pub async fn len(&self) -> usize {
        self.entries.read().await.len()
    }

    /// Check if the pool is empty (for testing/monitoring).
    pub async fn is_empty(&self) -> bool {
        self.entries.read().await.is_empty()
    }

    /// Remove a specific entry from the pool (e.g., when its process has died).
    pub async fn remove(&self, provider_type: &str, profile_path: &str) {
        let key = (provider_type.to_string(), profile_path.to_string());
        let mut entries = self.entries.write().await;
        entries.remove(&key);
    }
}

impl Default for BrowserBackendPool {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submit_rpc_omits_deprecated_browser_executable() {
        let config = BrowserBackendConfig {
            browser_profile_path: "/tmp/profile".to_string(),
            provider_type: "claude".to_string(),
            browser_executable: Some("/usr/bin/chromium".to_string()),
            timeout_seconds: 300,
        };
        let dispatcher = BrowserBackendDispatcher::new(config);

        let request = dispatcher.build_submit_rpc("hello", &None, 7);
        let options = request
            .params
            .get("options")
            .and_then(|value| value.as_object())
            .expect("submitResearchBrief options should be an object");

        assert!(
            !options.contains_key("browserExecutable"),
            "deprecated browser_executable config must not be forwarded to Electron RPC"
        );
        assert_eq!(
            options.get("keepAlive").and_then(|v| v.as_bool()),
            Some(true)
        );
    }
}
