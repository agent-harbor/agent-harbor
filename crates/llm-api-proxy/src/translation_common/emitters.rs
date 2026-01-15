// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Emission helpers for converting from common types to API formats
//!
//! These functions take our common types and emit them in the format
//! expected by specific APIs, complementing the extractors.

use serde_json::{Value, json};

use super::types::{ToolCall, ToolDef};

/// Emit tool definitions in OpenAI Chat format
///
/// OpenAI Chat wraps each tool in a function object:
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
/// * `tools` - The tool definitions to emit
///
/// # Returns
/// A JSON array suitable for the `tools` field in an OpenAI Chat request
pub fn emit_tools_openai(tools: &[ToolDef]) -> Value {
    let tools_array: Vec<Value> = tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.parameters
                }
            })
        })
        .collect();

    Value::Array(tools_array)
}

/// Emit tool definitions in Anthropic format
///
/// Anthropic format uses `input_schema` instead of `parameters`:
/// ```json
/// {
///   "name": "get_weather",
///   "description": "Get weather for a location",
///   "input_schema": { "type": "object", "properties": {...} }
/// }
/// ```
///
/// # Arguments
/// * `tools` - The tool definitions to emit
///
/// # Returns
/// A JSON array suitable for the `tools` field in an Anthropic request
pub fn emit_tools_anthropic(tools: &[ToolDef]) -> Value {
    let tools_array: Vec<Value> = tools
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "input_schema": tool.parameters
            })
        })
        .collect();

    Value::Array(tools_array)
}

/// Emit tool definitions in OpenAI Responses format
///
/// OpenAI Responses format is a hybrid - no function wrapper:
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
/// * `tools` - The tool definitions to emit
///
/// # Returns
/// A JSON array suitable for the `tools` field in an OpenAI Responses request
pub fn emit_tools_responses(tools: &[ToolDef]) -> Value {
    let tools_array: Vec<Value> = tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "name": tool.name,
                "description": tool.description,
                "parameters": tool.parameters
            })
        })
        .collect();

    Value::Array(tools_array)
}

/// Emit a tool call in OpenAI Chat format
///
/// OpenAI Chat format:
/// ```json
/// {
///   "id": "call_abc123",
///   "type": "function",
///   "function": {
///     "name": "get_weather",
///     "arguments": "{\"location\": \"NYC\"}"
///   }
/// }
/// ```
///
/// Note: arguments must be a JSON string, not an object
///
/// # Arguments
/// * `call` - The tool call to emit
///
/// # Returns
/// A JSON object representing the tool call
pub fn emit_tool_call_openai(call: &ToolCall) -> Value {
    let arguments_str = serde_json::to_string(&call.arguments).unwrap_or_else(|_| "{}".to_string());

    json!({
        "id": call.id,
        "type": "function",
        "function": {
            "name": call.name,
            "arguments": arguments_str
        }
    })
}

/// Emit a tool call in Anthropic format
///
/// Anthropic format uses a content block:
/// ```json
/// {
///   "type": "tool_use",
///   "id": "toolu_abc123",
///   "name": "get_weather",
///   "input": { "location": "NYC" }
/// }
/// ```
///
/// # Arguments
/// * `call` - The tool call to emit
///
/// # Returns
/// A JSON object representing the tool use content block
pub fn emit_tool_call_anthropic(call: &ToolCall) -> Value {
    json!({
        "type": "tool_use",
        "id": call.id,
        "name": call.name,
        "input": call.arguments
    })
}

/// Emit a tool call in OpenAI Responses format
///
/// OpenAI Responses format:
/// ```json
/// {
///   "type": "function_call",
///   "id": "call_abc123",
///   "name": "get_weather",
///   "arguments": { "location": "NYC" }
/// }
/// ```
///
/// # Arguments
/// * `call` - The tool call to emit
///
/// # Returns
/// A JSON object representing the function call
pub fn emit_tool_call_responses(call: &ToolCall) -> Value {
    json!({
        "type": "function_call",
        "id": call.id,
        "name": call.name,
        "arguments": call.arguments
    })
}

/// Emit a system prompt in OpenAI Chat format
///
/// Creates a system message object for inclusion in the messages array
///
/// # Arguments
/// * `prompt` - The system prompt text
///
/// # Returns
/// A JSON object representing a system message
pub fn emit_system_prompt_openai(prompt: &str) -> Value {
    json!({
        "role": "system",
        "content": prompt
    })
}

/// Emit a system prompt in Anthropic format
///
/// Returns the prompt as-is, to be placed in the top-level `system` field
///
/// # Arguments
/// * `prompt` - The system prompt text
///
/// # Returns
/// The prompt text as a JSON string
pub fn emit_system_prompt_anthropic(prompt: &str) -> Value {
    Value::String(prompt.to_string())
}

/// Emit a system prompt in OpenAI Responses format
///
/// Returns the prompt as-is, to be placed in the top-level `instructions` field
///
/// # Arguments
/// * `prompt` - The system prompt text
///
/// # Returns
/// The prompt text as a JSON string
pub fn emit_system_prompt_responses(prompt: &str) -> Value {
    Value::String(prompt.to_string())
}
