// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The transport-independent connector interface.
//!
//! A connector is a [`ConnectorHandler`]: it lists its tools with their JSON
//! Schema input schemas and executes a call. It never sees JSON-RPC framing,
//! request ids or the protocol lifecycle; [`crate::McpServer`] owns those, so
//! one handler can be served over stdio by the binary or driven in process by
//! a test or a future executor.

use async_trait::async_trait;
use serde_json::{Map, Value};
use std::fmt;
use std::str::FromStr;

/// The connector's access policy mode, from `--mode` (the manifest's
/// `access_mode` option: `read-only` or `write-gated`,
/// `specs/Department-SaaS-Connectors.md` § Extension Manifest Schema).
///
/// The framework parses and hands it to the connector; what each mode changes
/// in a connector is specified with that connector's handlers (M4-M6). It is
/// not the consent boundary: the Connector Tool Gateway in front of the server
/// decides every call from the connector's `[connector_policy]`. A write tool
/// is listed only in `write-gated` mode, so an approved execution
/// ([`crate::approved`]) needs that mode too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessMode {
    /// `read-only`.
    ReadOnly,
    /// `write-gated`.
    WriteGated,
}

impl AccessMode {
    /// The value as the manifest spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            AccessMode::ReadOnly => "read-only",
            AccessMode::WriteGated => "write-gated",
        }
    }
}

impl fmt::Display for AccessMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A `--mode` value that is neither `read-only` nor `write-gated`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown access mode `{0}` (expected `read-only` or `write-gated`)")]
pub struct UnknownAccessMode(pub String);

impl FromStr for AccessMode {
    type Err = UnknownAccessMode;

    /// Exact spelling only: the manifest option is an enum, so anything else
    /// is a misconfiguration, not a value to guess at.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "read-only" => Ok(AccessMode::ReadOnly),
            "write-gated" => Ok(AccessMode::WriteGated),
            other => Err(UnknownAccessMode(other.to_string())),
        }
    }
}

/// One tool as `tools/list` advertises it
/// (<https://modelcontextprotocol.io/specification/2025-06-18/server/tools#tool>).
#[derive(Clone, Debug, PartialEq)]
pub struct ToolDefinition {
    /// The tool name, as the connector's `[connector_policy]` tiers list it
    /// (`stripe.balance.get`).
    pub name: String,
    /// What the tool does, for the model.
    pub description: String,
    /// The JSON Schema of the call's `arguments`; MCP requires an object
    /// schema (`{"type": "object", ...}`).
    pub input_schema: Value,
}

impl ToolDefinition {
    /// The tool object of a `tools/list` result.
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": self.input_schema,
        })
    }
}

/// One `tools/call`, after the server checked that the tool is one the
/// handler lists and that `arguments` is a JSON object.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    /// The tool name.
    pub name: String,
    /// The call's arguments (an empty object when the client sent none).
    pub arguments: Map<String, Value>,
    /// The idempotency key of an approved proposal's execution, when this
    /// call is one ([`crate::approved::ApprovedCall::claim`]): the only case
    /// in which a handler runs a write tool, passing the key to its write
    /// function. `None` for every other call, and a write tool is then the
    /// tool error of a write that was not executed.
    pub approved_execution: Option<String>,
}

impl ToolCall {
    /// A call of `name` with `arguments` that is not an approved execution.
    pub fn new(name: impl Into<String>, arguments: Map<String, Value>) -> Self {
        Self {
            name: name.into(),
            arguments,
            approved_execution: None,
        }
    }
}

/// A tool's successful result.
///
/// It becomes an MCP tool result with `isError: false`: the structured value
/// as `structuredContent` and, for clients that read only `content`, its JSON
/// text as one text block (the backwards-compatible form the MCP
/// specification recommends,
/// <https://modelcontextprotocol.io/specification/2025-06-18/server/tools#structured-content>).
#[derive(Clone, Debug, PartialEq)]
pub struct ToolOutput {
    /// The result value.
    pub structured: Value,
}

impl ToolOutput {
    /// A result carrying `structured`.
    pub fn new(structured: Value) -> Self {
        Self { structured }
    }
}

/// Why a call did not produce a result.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ToolError {
    /// The arguments do not fit the tool's input schema. A protocol error: the
    /// client sent a call the tool cannot accept (JSON-RPC `-32602`).
    #[error("invalid arguments: {0}")]
    InvalidArguments(String),
    /// The tool ran and failed (the SaaS API refused the call, was
    /// unreachable, answered something unexpected). An MCP tool result with
    /// `isError: true`, so the model sees the failure and can reason about it.
    #[error("{message}")]
    Failed {
        /// A human-readable reason. It must carry no credential.
        message: String,
        /// Optional structured detail (an HTTP status, a provider error code).
        details: Option<Value>,
    },
}

impl ToolError {
    /// A [`ToolError::Failed`] without details.
    pub fn failed(message: impl Into<String>) -> Self {
        ToolError::Failed {
            message: message.into(),
            details: None,
        }
    }
}

/// A connector: its tools and how to execute them.
///
/// Implementations must be safe to share (`Send + Sync`): the server holds one
/// behind an `Arc`. Errors are returned, never turned into a process exit.
#[async_trait]
pub trait ConnectorHandler: Send + Sync {
    /// The connector name the binary is started with (`stripe`), also used in
    /// `serverInfo`.
    fn connector(&self) -> &str;

    /// Every tool the connector serves, in the order `tools/list` lists them.
    /// Names must be unique; the server refuses to start otherwise.
    fn tools(&self) -> Vec<ToolDefinition>;

    /// Execute one call of a tool [`ConnectorHandler::tools`] lists.
    async fn call_tool(&self, call: ToolCall) -> Result<ToolOutput, ToolError>;
}
