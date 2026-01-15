// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Common data structures for API translation
//!
//! These types represent concepts that have clear mappings across different
//! API formats, allowing for cleaner translation logic.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A tool definition that can be used across API formats
///
/// Different APIs represent tools differently, but they all have:
/// - A name identifying the tool
/// - An optional description
/// - A JSON Schema describing the parameters
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolDef {
    /// The name of the tool/function
    pub name: String,
    /// Optional description of what the tool does
    pub description: Option<String>,
    /// JSON Schema describing the tool's parameters
    /// This is typically an object schema with properties
    pub parameters: Value,
}

impl ToolDef {
    /// Create a new tool definition
    pub fn new(name: String, description: Option<String>, parameters: Value) -> Self {
        Self {
            name,
            description,
            parameters,
        }
    }
}

/// A tool call made by the model
///
/// Represents a request to invoke a specific tool with arguments.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolCall {
    /// Unique identifier for this tool call
    pub id: String,
    /// Name of the tool to invoke
    pub name: String,
    /// Arguments to pass to the tool (as JSON)
    pub arguments: Value,
}

impl ToolCall {
    /// Create a new tool call
    pub fn new(id: String, name: String, arguments: Value) -> Self {
        Self {
            id,
            name,
            arguments,
        }
    }
}

/// Result of a tool execution
///
/// Contains the tool's output and whether it succeeded or failed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolResult {
    /// ID of the tool call this result is for
    pub call_id: String,
    /// The tool's output (typically as text)
    pub output: String,
    /// Whether this result represents an error
    pub is_error: bool,
}

impl ToolResult {
    /// Create a new successful tool result
    pub fn success(call_id: String, output: String) -> Self {
        Self {
            call_id,
            output,
            is_error: false,
        }
    }

    /// Create a new error tool result
    pub fn error(call_id: String, output: String) -> Self {
        Self {
            call_id,
            output,
            is_error: true,
        }
    }
}

/// Reason why generation stopped
///
/// Different APIs use different terminology, but the semantic meanings
/// are similar enough to map between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StopReason {
    /// Normal completion - the model finished naturally
    EndTurn,
    /// Hit the maximum token limit
    MaxTokens,
    /// Model wants to use a tool
    ToolUse,
    /// Stopped due to a specific stop sequence being generated
    StopSequence(StopSequenceKind),
    /// Content was filtered (e.g., for safety)
    ContentFilter,
}

/// Kind of stop sequence that was matched
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StopSequenceKind {
    /// User-provided stop sequence
    UserProvided,
    /// Built-in stop sequence (like end-of-text token)
    BuiltIn,
}

/// Token usage statistics
///
/// Tracks how many tokens were consumed by the request and response.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Usage {
    /// Tokens in the prompt/input
    pub input_tokens: u32,
    /// Tokens in the completion/output
    pub output_tokens: u32,
}

impl Usage {
    /// Create a new usage record
    pub fn new(input_tokens: u32, output_tokens: u32) -> Self {
        Self {
            input_tokens,
            output_tokens,
        }
    }

    /// Get the total tokens (input + output)
    pub fn total_tokens(&self) -> u32 {
        self.input_tokens + self.output_tokens
    }
}

/// Supported API formats for translation
///
/// This enum identifies which API format a request or response is in,
/// allowing the translation infrastructure to apply the correct mappings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApiFormat {
    /// OpenAI Chat Completions API (/v1/chat/completions)
    OpenAIChat,
    /// OpenAI Responses API (/v1/responses) - Used by GPT-5/Codex
    OpenAIResponses,
    /// Anthropic Messages API (/v1/messages)
    Anthropic,
}

impl ApiFormat {
    /// Get a human-readable name for this format
    pub fn name(&self) -> &'static str {
        match self {
            ApiFormat::OpenAIChat => "OpenAI Chat",
            ApiFormat::OpenAIResponses => "OpenAI Responses",
            ApiFormat::Anthropic => "Anthropic Messages",
        }
    }
}
