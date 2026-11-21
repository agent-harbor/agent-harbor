// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The MCP server: JSON-RPC 2.0 over newline-delimited stdio.
//!
//! The stdio transport carries one JSON-RPC message per line, UTF-8, with no
//! embedded newline
//! (<https://modelcontextprotocol.io/specification/2025-06-18/basic/transports#stdio>).
//! The server answers every request it can identify and never stops on bad
//! input: each malformed line gets the JSON-RPC error the specification
//! assigns (<https://www.jsonrpc.org/specification#error_object>) and the next
//! line is read. Only end of input, or a failure to write, ends [`McpServer::serve`].
//!
//! | Input                                            | Answer                                   |
//! | ------------------------------------------------ | ---------------------------------------- |
//! | not JSON (including invalid UTF-8)               | `-32700`, `id: null`                     |
//! | a batch (JSON array)                             | `-32600`, `id: null` (MCP 2025-06-18 removed batching) |
//! | not an object, no/wrong `jsonrpc`, bad `method`  | `-32600`, with the id when it is valid   |
//! | an id that is not a string or number             | `-32600`, `id: null`                     |
//! | a line over [`MAX_MESSAGE_BYTES`]                | `-32600`, `id: null`; the line is skipped |
//! | an unknown method                                | `-32601`                                 |
//! | bad params, an unknown tool, invalid arguments   | `-32602`                                 |
//! | a notification, or a response (we send no requests) | nothing                               |
//!
//! Requests are answered one at a time, in order. The server is stateless
//! across requests apart from the tool list it captured at construction and
//! whether its approved call ([`crate::approved`]) has been claimed, so it
//! does not refuse a `tools/list` that arrives before `initialize`; the client
//! is the party the lifecycle constrains.

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncWrite, AsyncWriteExt as _};

use crate::approved::ApprovedCall;
use crate::handler::{ConnectorHandler, ToolCall, ToolDefinition, ToolError};
use crate::jsonrpc::{self, RpcError};

/// The longest message line the server reads (16 MiB, the limit the Connector
/// Tool Gateway applies to the same stream). A longer line is skipped to its
/// newline without being buffered and answered with `-32600`.
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// MCP protocol revisions the server speaks, newest first. `initialize`
/// echoes the client's revision when it is one of these and answers with the
/// newest otherwise, as version negotiation specifies
/// (<https://modelcontextprotocol.io/specification/2025-06-18/basic/lifecycle#version-negotiation>).
/// The server uses nothing that differs between them.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// The longest piece of client input quoted back in an error message.
const QUOTE_LIMIT: usize = 128;

/// Why the server could not be built or stopped serving.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The handler's tool list is not servable (duplicate or empty names, a
    /// non-object input schema).
    #[error("connector `{connector}` lists an invalid tool: {reason}")]
    InvalidTools {
        /// The connector.
        connector: String,
        /// What is wrong.
        reason: String,
    },
    /// Reading the input or writing an answer failed.
    #[error("stdio transport failed: {0}")]
    Io(#[from] std::io::Error),
}

/// An MCP server for one [`ConnectorHandler`].
pub struct McpServer {
    handler: Arc<dyn ConnectorHandler>,
    /// The handler's tools, captured and validated once.
    tools: Vec<ToolDefinition>,
    tool_names: HashSet<String>,
    /// The approved call this process may execute, when the approved-call
    /// executor started it ([`McpServer::with_approved_call`]).
    approved_call: Option<ApprovedCall>,
}

impl std::fmt::Debug for McpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServer")
            .field("connector", &self.handler.connector())
            .field("tools", &self.tool_names.len())
            .field("approved_call", &self.approved_call.is_some())
            .finish()
    }
}

/// One line read from the transport.
enum Line {
    Message(Vec<u8>),
    TooLong,
    Eof,
}

impl McpServer {
    /// A server for `handler`. Its tool list is read once and validated: each
    /// name non-empty and unique, each input schema a JSON object whose
    /// `type` is `"object"` (what MCP requires of `inputSchema`).
    pub fn new(handler: Arc<dyn ConnectorHandler>) -> Result<Self, ServeError> {
        let tools = handler.tools();
        let invalid = |reason: String| ServeError::InvalidTools {
            connector: handler.connector().to_string(),
            reason,
        };
        let mut tool_names = HashSet::new();
        for tool in &tools {
            if tool.name.is_empty() {
                return Err(invalid("a tool has an empty name".to_string()));
            }
            if !tool_names.insert(tool.name.clone()) {
                return Err(invalid(format!("`{}` is listed twice", tool.name)));
            }
            if tool.input_schema.get("type").and_then(Value::as_str) != Some("object") {
                return Err(invalid(format!(
                    "`{}` has an input schema that is not a JSON Schema object (`\"type\": \"object\"`)",
                    tool.name
                )));
            }
        }
        Ok(Self {
            handler,
            tools,
            tool_names,
            approved_call: None,
        })
    }

    /// This server, started by the approved-call executor for `approved`: the
    /// one call carrying its key is an approved execution, which runs a write
    /// tool ([`crate::approved`]). Every other call is served as without it.
    pub fn with_approved_call(mut self, approved: Option<ApprovedCall>) -> Self {
        self.approved_call = approved;
        self
    }

    /// Serve `reader` until end of input, writing each answer to `writer` as
    /// one line and flushing it. Returns `Ok` at end of input; an I/O error
    /// (a closed stdout included) is returned, not retried.
    pub async fn serve<R, W>(&self, mut reader: R, mut writer: W) -> Result<(), ServeError>
    where
        R: AsyncBufRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        loop {
            let answer = match read_bounded_line(&mut reader, MAX_MESSAGE_BYTES).await? {
                Line::Eof => break,
                Line::TooLong => Some(jsonrpc::failure(
                    &Value::Null,
                    &RpcError::new(
                        jsonrpc::INVALID_REQUEST,
                        format!("message exceeds {MAX_MESSAGE_BYTES} bytes"),
                    ),
                )),
                Line::Message(line) => self.handle_line(&line).await,
            };
            if let Some(answer) = answer {
                let mut bytes = serde_json::to_vec(&answer).map_err(std::io::Error::other)?;
                bytes.push(b'\n');
                writer.write_all(&bytes).await?;
                writer.flush().await?;
            }
        }
        writer.flush().await?;
        Ok(())
    }

    /// Answer one message line (without its newline). `None` for a line that
    /// gets no answer: blank, a notification, or a response.
    pub async fn handle_line(&self, line: &[u8]) -> Option<Value> {
        if line.iter().all(u8::is_ascii_whitespace) {
            return None;
        }
        let message: Value = match serde_json::from_slice(line) {
            Ok(message) => message,
            Err(error) => {
                return Some(jsonrpc::failure(
                    &Value::Null,
                    &RpcError::new(jsonrpc::PARSE_ERROR, format!("parse error: {error}")),
                ));
            }
        };
        let object = match message {
            Value::Object(object) => object,
            Value::Array(_) => {
                return Some(invalid_request(&Value::Null, "batches are not supported"));
            }
            _ => {
                return Some(invalid_request(
                    &Value::Null,
                    "a message must be a JSON object",
                ));
            }
        };

        let id = object.get("id");
        // The id to answer an invalid request with: its own when usable.
        let reply_id =
            id.filter(|id| jsonrpc::is_valid_request_id(id)).cloned().unwrap_or(Value::Null);

        if !object.contains_key("method") {
            // A response to a request of ours. The server sends none, so there
            // is nothing to match it with; it is dropped, never answered (an
            // answer to an answer could loop with a confused peer).
            if object.contains_key("result") || object.contains_key("error") {
                return None;
            }
            return Some(invalid_request(&reply_id, "a request needs a `method`"));
        }
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Some(invalid_request(&reply_id, "`jsonrpc` must be \"2.0\""));
        }
        let Some(method) = object.get("method").and_then(Value::as_str) else {
            return Some(invalid_request(&reply_id, "`method` must be a string"));
        };
        let Some(id) = id else {
            // A notification (`notifications/initialized`,
            // `notifications/cancelled`, ...). None needs an action from a
            // server that answers requests in order, and none is answered.
            return None;
        };
        if !jsonrpc::is_valid_request_id(id) {
            return Some(invalid_request(
                &Value::Null,
                "`id` must be a string or a number",
            ));
        }

        let params = match object.get("params") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(params)) => params.clone(),
            Some(_) => {
                return Some(jsonrpc::failure(
                    id,
                    &RpcError::new(jsonrpc::INVALID_PARAMS, "`params` must be an object"),
                ));
            }
        };

        let outcome = match method {
            "initialize" => Ok(self.initialize(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => self.list_tools(&params),
            "tools/call" => self.call_tool(&params).await,
            other => Err(RpcError::new(
                jsonrpc::METHOD_NOT_FOUND,
                format!("method not found: {}", quote(other)),
            )),
        };
        Some(match outcome {
            Ok(result) => jsonrpc::success(id, result),
            Err(error) => jsonrpc::failure(id, &error),
        })
    }

    fn initialize(&self, params: &Map<String, Value>) -> Value {
        let requested = params.get("protocolVersion").and_then(Value::as_str);
        let version = requested
            .and_then(|requested| SUPPORTED_PROTOCOL_VERSIONS.iter().find(|v| **v == requested))
            .copied()
            .unwrap_or(SUPPORTED_PROTOCOL_VERSIONS[0]);
        json!({
            "protocolVersion": version,
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {
                "name": "ah-mcp-connector",
                "title": format!("Agent Harbor {} connector", self.handler.connector()),
                "version": env!("CARGO_PKG_VERSION"),
            },
        })
    }

    fn list_tools(&self, params: &Map<String, Value>) -> Result<Value, RpcError> {
        // The whole list is one page, so no cursor is ever issued; one the
        // client invents cannot be honoured.
        match params.get("cursor") {
            None | Some(Value::Null) => {}
            Some(_) => {
                return Err(RpcError::new(
                    jsonrpc::INVALID_PARAMS,
                    "unknown cursor: this server lists every tool on one page",
                ));
            }
        }
        let tools: Vec<Value> = self.tools.iter().map(ToolDefinition::to_json).collect();
        Ok(json!({"tools": tools}))
    }

    async fn call_tool(&self, params: &Map<String, Value>) -> Result<Value, RpcError> {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return Err(RpcError::new(
                jsonrpc::INVALID_PARAMS,
                "`name` must be a string",
            ));
        };
        if !self.tool_names.contains(name) {
            return Err(RpcError::new(
                jsonrpc::INVALID_PARAMS,
                format!("unknown tool: {}", quote(name)),
            ));
        }
        let arguments = match params.get("arguments") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(arguments)) => arguments.clone(),
            Some(_) => {
                return Err(RpcError::new(
                    jsonrpc::INVALID_PARAMS,
                    "`arguments` must be an object",
                ));
            }
        };
        // Claimed only by a call that is otherwise valid, so a malformed call
        // carrying the key cannot use up the process's one approved execution.
        let approved_execution =
            self.approved_call.as_ref().and_then(|approved| approved.claim(params));
        let call = ToolCall {
            name: name.to_string(),
            arguments,
            approved_execution,
        };
        match self.handler.call_tool(call).await {
            Ok(output) => {
                let text = serde_json::to_string(&output.structured).map_err(|error| {
                    RpcError::new(
                        jsonrpc::INTERNAL_ERROR,
                        format!("unserializable result: {error}"),
                    )
                })?;
                let mut result = json!({
                    "content": [{"type": "text", "text": text}],
                    "isError": false,
                });
                // MCP's `structuredContent` is an object; any other value is
                // carried by the text block alone.
                if output.structured.is_object() {
                    result["structuredContent"] = output.structured;
                }
                Ok(result)
            }
            Err(ToolError::InvalidArguments(reason)) => Err(RpcError::new(
                jsonrpc::INVALID_PARAMS,
                format!("invalid arguments for {name}: {reason}"),
            )),
            Err(ToolError::Failed { message, details }) => {
                let mut structured = json!({"error": message});
                if let Some(details) = details {
                    structured["details"] = details;
                }
                Ok(json!({
                    "content": [{"type": "text", "text": message}],
                    "structuredContent": structured,
                    "isError": true,
                }))
            }
        }
    }
}

fn invalid_request(id: &Value, message: &str) -> Value {
    jsonrpc::failure(id, &RpcError::new(jsonrpc::INVALID_REQUEST, message))
}

/// `text` for an error message, cut to [`QUOTE_LIMIT`] characters so a huge
/// method or tool name is not echoed back whole.
fn quote(text: &str) -> String {
    let mut quoted: String = text.chars().take(QUOTE_LIMIT).collect();
    if quoted.len() < text.len() {
        quoted.push('…');
    }
    quoted
}

/// Read one `\n`-terminated line of at most `max` bytes (without the newline).
/// A longer line is consumed to its newline without being buffered and
/// reported as [`Line::TooLong`]. A final line without a newline is a line.
async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max: usize,
) -> std::io::Result<Line> {
    let mut line = Vec::new();
    let mut too_long = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(if too_long {
                Line::TooLong
            } else if line.is_empty() {
                Line::Eof
            } else {
                Line::Message(line)
            });
        }
        let (chunk, found_newline) = match available.iter().position(|byte| *byte == b'\n') {
            Some(index) => (&available[..index], true),
            None => (available, false),
        };
        if !too_long {
            if line.len() + chunk.len() > max {
                too_long = true;
                line = Vec::new();
            } else {
                line.extend_from_slice(chunk);
            }
        }
        let consumed = chunk.len() + usize::from(found_newline);
        reader.consume(consumed);
        if found_newline {
            return Ok(if too_long {
                Line::TooLong
            } else {
                Line::Message(line)
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handler::ToolOutput;
    use async_trait::async_trait;

    /// A handler with fixed tools, standing in for a connector (none exists
    /// yet): the claims here are about framing and dispatch, not any API.
    struct Fixed(Vec<ToolDefinition>);

    #[async_trait]
    impl ConnectorHandler for Fixed {
        fn connector(&self) -> &str {
            "fixed"
        }
        fn tools(&self) -> Vec<ToolDefinition> {
            self.0.clone()
        }
        async fn call_tool(&self, call: ToolCall) -> Result<ToolOutput, ToolError> {
            Ok(ToolOutput::new(
                json!({"called": call.name, "approved": call.approved_execution}),
            ))
        }
    }

    fn tool(name: &str, schema: Value) -> ToolDefinition {
        ToolDefinition {
            name: name.into(),
            description: String::new(),
            input_schema: schema,
        }
    }

    #[test]
    fn a_tool_list_with_duplicates_or_a_non_object_schema_is_refused() {
        let object = json!({"type": "object"});
        for tools in [
            vec![tool("a", object.clone()), tool("a", object.clone())],
            vec![tool("", object.clone())],
            vec![tool("a", json!({"type": "string"}))],
            vec![tool("a", json!(true))],
        ] {
            let error = McpServer::new(Arc::new(Fixed(tools))).expect_err("must be refused");
            assert!(matches!(error, ServeError::InvalidTools { .. }), "{error}");
        }
        McpServer::new(Arc::new(Fixed(vec![
            tool("a", object.clone()),
            tool("b", object),
        ])))
        .expect("a valid list is accepted");
    }

    #[tokio::test]
    async fn bounded_reader_skips_an_over_long_line_and_reads_the_next() {
        let input = b"0123456789\nabc\nlast".to_vec();
        let mut reader = tokio::io::BufReader::with_capacity(4, &input[..]);
        assert!(matches!(
            read_bounded_line(&mut reader, 5).await.unwrap(),
            Line::TooLong
        ));
        assert!(
            matches!(read_bounded_line(&mut reader, 5).await.unwrap(), Line::Message(l) if l == b"abc")
        );
        assert!(
            matches!(read_bounded_line(&mut reader, 5).await.unwrap(), Line::Message(l) if l == b"last")
        );
        assert!(matches!(
            read_bounded_line(&mut reader, 5).await.unwrap(),
            Line::Eof
        ));
    }

    /// Only a server started with an approved call marks a call as its
    /// execution, only when the call carries that key, and only once.
    #[tokio::test]
    async fn only_the_approved_key_marks_one_call_as_an_approved_execution() {
        let key = "prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B";
        let call = |meta_key: &str| {
            serde_json::to_vec(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "a", "arguments": {}, "_meta": {crate::IDEMPOTENCY_META_KEY: meta_key}},
            }))
            .unwrap()
        };
        let approved = |answer: Option<Value>| {
            answer.unwrap()["result"]["structuredContent"]["approved"].clone()
        };
        let tools = || vec![tool("a", json!({"type": "object"}))];

        let plain = McpServer::new(Arc::new(Fixed(tools()))).unwrap();
        assert_eq!(approved(plain.handle_line(&call(key)).await), Value::Null);

        let executor = McpServer::new(Arc::new(Fixed(tools())))
            .unwrap()
            .with_approved_call(Some(ApprovedCall::new(key).unwrap()));
        assert_eq!(
            approved(executor.handle_line(&call("prop_other")).await),
            Value::Null
        );
        assert_eq!(approved(executor.handle_line(&call(key)).await), json!(key));
        assert_eq!(
            approved(executor.handle_line(&call(key)).await),
            Value::Null,
            "the approved call runs once"
        );
    }

    #[test]
    fn quoting_cuts_long_input() {
        let long = "x".repeat(1000);
        assert_eq!(quote(&long).chars().count(), QUOTE_LIMIT + 1);
        assert_eq!(quote("short"), "short");
    }
}
