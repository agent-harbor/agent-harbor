// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Extraction helpers for converting from API formats to common types
//!
//! These functions parse API-specific payloads and extract information into
//! our common types, making it easier to write format-agnostic translation logic.

use serde_json::Value;

use super::types::{ApiFormat, ToolCall, ToolDef};

/// Extract tool definitions from an OpenAI Chat request
///
/// OpenAI Chat format wraps tools in a `function` object:
/// ```json
/// {
///   "type": "function",
///   "function": {
///     "name": "get_weather",
///     "description": "Get weather for a location",
///     "parameters": { "type": "object", "properties": {...} }
///   }
/// }
/// ```
///
/// # Arguments
/// * `payload` - The request payload containing a `tools` array
///
/// # Returns
/// A vector of extracted tool definitions, or empty if no tools found
pub fn extract_tools_openai(payload: &Value) -> Vec<ToolDef> {
    let mut tools = Vec::new();

    if let Some(tools_array) = payload.get("tools").and_then(|t| t.as_array()) {
        for tool in tools_array {
            if let Some(function) = tool.get("function") {
                let name = function.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();

                let description =
                    function.get("description").and_then(|d| d.as_str()).map(|s| s.to_string());

                let parameters = function
                    .get("parameters")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({"type": "object", "properties": {}}));

                if !name.is_empty() {
                    tools.push(ToolDef::new(name, description, parameters));
                }
            }
        }
    }

    tools
}

/// Extract tool definitions from an Anthropic request
///
/// Anthropic format is simpler with `input_schema` instead of `parameters`:
/// ```json
/// {
///   "name": "get_weather",
///   "description": "Get weather for a location",
///   "input_schema": { "type": "object", "properties": {...} }
/// }
/// ```
///
/// # Arguments
/// * `payload` - The request payload containing a `tools` array
///
/// # Returns
/// A vector of extracted tool definitions, or empty if no tools found
pub fn extract_tools_anthropic(payload: &Value) -> Vec<ToolDef> {
    let mut tools = Vec::new();

    if let Some(tools_array) = payload.get("tools").and_then(|t| t.as_array()) {
        for tool in tools_array {
            let name = tool.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();

            let description =
                tool.get("description").and_then(|d| d.as_str()).map(|s| s.to_string());

            let parameters = tool
                .get("input_schema")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({"type": "object", "properties": {}}));

            if !name.is_empty() {
                tools.push(ToolDef::new(name, description, parameters));
            }
        }
    }

    tools
}

/// Extract tool definitions from an OpenAI Responses request
///
/// OpenAI Responses format is a hybrid - no `function` wrapper:
/// ```json
/// {
///   "type": "function",
///   "name": "get_weather",
///   "description": "Get weather for a location",
///   "parameters": { "type": "object", "properties": {...} }
/// }
/// ```
///
/// # Arguments
/// * `payload` - The request payload containing a `tools` array
///
/// # Returns
/// A vector of extracted tool definitions, or empty if no tools found
pub fn extract_tools_responses(payload: &Value) -> Vec<ToolDef> {
    let mut tools = Vec::new();

    if let Some(tools_array) = payload.get("tools").and_then(|t| t.as_array()) {
        for tool in tools_array {
            let name = tool.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();

            let description =
                tool.get("description").and_then(|d| d.as_str()).map(|s| s.to_string());

            let parameters = tool
                .get("parameters")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({"type": "object", "properties": {}}));

            if !name.is_empty() {
                tools.push(ToolDef::new(name, description, parameters));
            }
        }
    }

    tools
}

/// Extract system prompt from a request payload
///
/// Different APIs handle system prompts differently:
/// - OpenAI Chat: System messages in the messages array
/// - OpenAI Responses: `instructions` field at top level
/// - Anthropic: `system` field at top level
///
/// # Arguments
/// * `payload` - The request payload
/// * `format` - The API format to extract from
///
/// # Returns
/// The system prompt if found, or None
pub fn extract_system_prompt(payload: &Value, format: ApiFormat) -> Option<String> {
    match format {
        ApiFormat::OpenAIChat => {
            // OpenAI Chat puts system messages in the messages array
            if let Some(messages) = payload.get("messages").and_then(|m| m.as_array()) {
                let system_messages: Vec<String> = messages
                    .iter()
                    .filter(|msg| {
                        msg.get("role")
                            .and_then(|r| r.as_str())
                            .map(|r| r == "system" || r == "developer")
                            .unwrap_or(false)
                    })
                    .filter_map(|msg| {
                        msg.get("content").and_then(|c| match c {
                            Value::String(s) => Some(s.clone()),
                            Value::Array(arr) => {
                                // Handle array of content parts
                                let texts: Vec<String> = arr
                                    .iter()
                                    .filter_map(|part| {
                                        part.get("text")
                                            .and_then(|t| t.as_str())
                                            .map(|text| text.to_string())
                                    })
                                    .collect();
                                if texts.is_empty() {
                                    None
                                } else {
                                    Some(texts.join("\n"))
                                }
                            }
                            _ => None,
                        })
                    })
                    .collect();

                if system_messages.is_empty() {
                    None
                } else {
                    Some(system_messages.join("\n"))
                }
            } else {
                None
            }
        }
        ApiFormat::OpenAIResponses => {
            // OpenAI Responses uses top-level "instructions" field
            payload.get("instructions").and_then(|i| i.as_str()).map(|s| s.to_string())
        }
        ApiFormat::Anthropic => {
            // Anthropic uses top-level "system" field
            payload.get("system").and_then(|s| match s {
                Value::String(text) => Some(text.clone()),
                Value::Array(blocks) => {
                    // System can be an array of text blocks
                    let texts: Vec<String> = blocks
                        .iter()
                        .filter_map(|block| {
                            block.get("text").and_then(|t| t.as_str()).map(|t| t.to_string())
                        })
                        .collect();
                    if texts.is_empty() {
                        None
                    } else {
                        Some(texts.join("\n"))
                    }
                }
                _ => None,
            })
        }
    }
}

/// Extract tool calls from an OpenAI Chat response
///
/// OpenAI Chat format:
/// ```json
/// {
///   "choices": [{
///     "message": {
///       "tool_calls": [{
///         "id": "call_abc123",
///         "type": "function",
///         "function": {
///           "name": "get_weather",
///           "arguments": "{\"location\": \"NYC\"}"
///         }
///       }]
///     }
///   }]
/// }
/// ```
///
/// # Arguments
/// * `response` - The response payload
///
/// # Returns
/// A vector of extracted tool calls, or empty if none found
pub fn extract_tool_calls_openai(response: &Value) -> Vec<ToolCall> {
    let mut calls = Vec::new();

    if let Some(choices) = response.get("choices").and_then(|c| c.as_array()) {
        if let Some(first_choice) = choices.first() {
            if let Some(message) = first_choice.get("message") {
                if let Some(tool_calls) = message.get("tool_calls").and_then(|tc| tc.as_array()) {
                    for call in tool_calls {
                        let id = call.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string();

                        if let Some(function) = call.get("function") {
                            let name = function
                                .get("name")
                                .and_then(|n| n.as_str())
                                .unwrap_or("")
                                .to_string();

                            let arguments = function
                                .get("arguments")
                                .and_then(|a| a.as_str())
                                .and_then(|s| serde_json::from_str(s).ok())
                                .unwrap_or_else(|| Value::Object(serde_json::Map::new()));

                            if !id.is_empty() && !name.is_empty() {
                                calls.push(ToolCall::new(id, name, arguments));
                            }
                        }
                    }
                }
            }
        }
    }

    calls
}

/// Extract tool calls from an Anthropic response
///
/// Anthropic format uses content blocks:
/// ```json
/// {
///   "content": [{
///     "type": "tool_use",
///     "id": "toolu_abc123",
///     "name": "get_weather",
///     "input": { "location": "NYC" }
///   }]
/// }
/// ```
///
/// # Arguments
/// * `response` - The response payload
///
/// # Returns
/// A vector of extracted tool calls, or empty if none found
pub fn extract_tool_calls_anthropic(response: &Value) -> Vec<ToolCall> {
    let mut calls = Vec::new();

    if let Some(content) = response.get("content").and_then(|c| c.as_array()) {
        for block in content {
            if let Some(block_type) = block.get("type").and_then(|t| t.as_str()) {
                if block_type == "tool_use" {
                    let id = block.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string();

                    let name = block.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();

                    let arguments = block
                        .get("input")
                        .cloned()
                        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));

                    if !id.is_empty() && !name.is_empty() {
                        calls.push(ToolCall::new(id, name, arguments));
                    }
                }
            }
        }
    }

    calls
}

/// Extract tool calls from an OpenAI Responses response
///
/// OpenAI Responses format (for function calls in Codex/GPT-5):
/// ```json
/// {
///   "output": [{
///     "type": "message",
///     "content": [{
///       "type": "function_call",
///       "id": "call_abc123",
///       "name": "get_weather",
///       "arguments": { "location": "NYC" }
///     }]
///   }]
/// }
/// ```
///
/// Note: The actual structure may vary based on the Codex API format
///
/// # Arguments
/// * `response` - The response payload
///
/// # Returns
/// A vector of extracted tool calls, or empty if none found
pub fn extract_tool_calls_responses(response: &Value) -> Vec<ToolCall> {
    let mut calls = Vec::new();

    // Try to find function calls in the output structure
    if let Some(output) = response.get("output").and_then(|o| o.as_array()) {
        for item in output {
            if let Some(content) = item.get("content").and_then(|c| c.as_array()) {
                for block in content {
                    if let Some(block_type) = block.get("type").and_then(|t| t.as_str()) {
                        if block_type == "function_call" {
                            let id =
                                block.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string();

                            let name = block
                                .get("name")
                                .and_then(|n| n.as_str())
                                .unwrap_or("")
                                .to_string();

                            let arguments = block
                                .get("arguments")
                                .cloned()
                                .unwrap_or_else(|| Value::Object(serde_json::Map::new()));

                            if !id.is_empty() && !name.is_empty() {
                                calls.push(ToolCall::new(id, name, arguments));
                            }
                        }
                    }
                }
            }
        }
    }

    calls
}
