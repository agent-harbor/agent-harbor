// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah mcp history`: the history operations as MCP tools (Sensitive Data
//! Sources SDS8; `specs/Sensitive-Data-Sources.md` § "Delivery to agents").
//!
//! A Model Context Protocol server over stdio (JSON-RPC 2.0, one message per
//! line; [https://modelcontextprotocol.io/specification/2024-11-05]) with
//! five tools: `history_list_sources`, `history_search`,
//! `history_get_conversation`, `history_get_thread` and (SDS17)
//! `screen_activity_search`. Each calls the same
//! daemon endpoint as the matching `ah history` subcommand, with the
//! session's capability token, so an agent that speaks MCP gets exactly the
//! CLI's view: the sources its grant lists, masked, budgeted and audited.
//!
//! The server runs **only inside a session**: without `AH_SESSION_TOKEN` it
//! refuses to start. An MCP client outside Agent Harbor is an LLM agent the
//! daemon cannot govern, and serving it with a human's credential would hand
//! it the human's view without the session governance (the account the
//! source allows, the governing set) that every agent read is held to.
//!
//! A tool call the daemon refuses is a tool result with `isError: true`
//! whose structured content carries the HTTP status and problem type
//! (`403` / `data-source-not-granted` for a source the session is not
//! granted), never a JSON-RPC error: the agent should see and reason about
//! the refusal.

use anyhow::{Result, bail};
use clap::Args;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncWrite, AsyncWriteExt as _};

use super::client::{HistoryCallError, HistoryClient};
use super::{HistoryFilterArgs, HistoryOps, ScreenActivityFilterArgs, render};
use ah_domain_types::screen_activity::SCREEN_ACTIVITY_SOURCE;

/// The MCP protocol revision this server speaks.
pub const PROTOCOL_VERSION: &str = "2024-11-05";

/// `ah mcp`.
#[derive(Args, Clone, Debug)]
pub struct McpArgs {
    #[command(subcommand)]
    pub command: McpCommands,
}

/// Subcommands under `ah mcp`.
#[derive(clap::Subcommand, Clone, Debug)]
pub enum McpCommands {
    /// Serve the history tools over stdio, with this session's token
    /// (history_list_sources, history_search, history_get_conversation,
    /// history_get_thread, screen_activity_search).
    History(McpHistoryArgs),
}

/// `ah mcp history`.
#[derive(Args, Clone, Debug, Default)]
pub struct McpHistoryArgs {
    /// Speak MCP over stdio (the only transport; accepted for clients that
    /// pass it).
    #[arg(long)]
    pub stdio: bool,
}

impl McpArgs {
    pub async fn run(self) -> Result<()> {
        match self.command {
            McpCommands::History(args) => args.run().await,
        }
    }
}

impl McpHistoryArgs {
    pub async fn run(self) -> Result<()> {
        let Some(client) = HistoryClient::session_only()? else {
            bail!(
                "`ah mcp history` serves the history to an agent session and runs only inside one \
                 (with its capability token); outside a session use `ah history`"
            );
        };
        let server = HistoryMcpServer::new(HistoryOps::new(client));
        let stdin = tokio::io::BufReader::new(tokio::io::stdin());
        server.serve(stdin, tokio::io::stdout()).await
    }
}

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

/// The history tools' MCP server over some [`HistoryOps`].
#[derive(Debug)]
pub struct HistoryMcpServer {
    ops: HistoryOps,
}

/// The history tools, with their input schemas.
pub fn tool_definitions() -> Vec<Value> {
    let filter_properties = json!({
        "sources": {
            "type": "array",
            "items": {"type": "string", "enum": ["llm-chat-history", "session-history"]},
            "description": "Only these sources (default: every source this session may read)."
        },
        "partition": {"type": "string", "description": "Only this account partition (<platform>:<account>)."},
        "participant": {"type": "string", "description": "Only conversations with a participant containing this text."},
        "platform": {"type": "string", "description": "Only this platform (chatgpt, claude, an agent's name)."},
        "after": {"type": "string", "description": "Only conversations active at or after this RFC 3339 instant."},
        "before": {"type": "string", "description": "Only conversations begun at or before this RFC 3339 instant."}
    });
    let mut search_properties = filter_properties.as_object().cloned().unwrap_or_default();
    search_properties.insert(
        "query".to_string(),
        json!({
            "type": "string",
            "description": "Words (all must match), \"quoted phrases\" and prefix* words; anything else is literal text."
        }),
    );
    search_properties.insert(
        "limit".to_string(),
        json!({"type": "integer", "minimum": 1, "maximum": 100, "description": "At most this many hits (default 20)."}),
    );
    vec![
        json!({
            "name": "history_list_sources",
            "description": "List the history sources this session may read, with conversation counts per account partition.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        }),
        json!({
            "name": "history_search",
            "description": "Search every history source this session may read with one query. Returns conversation-level hits with a snippet and the matched message.",
            "inputSchema": {
                "type": "object",
                "properties": search_properties,
                "required": ["query"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "history_get_conversation",
            "description": "Get one conversation as a normalized transcript (Markdown, with the JSON in structured content).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "conversation_id": {"type": "string", "description": "The conversation's id, as history_search returns it."}
                },
                "required": ["conversation_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "history_get_thread",
            "description": "Get the messages around one message of a conversation (at most 50 on each side).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "conversation_id": {"type": "string"},
                    "message_id": {"type": "string", "description": "The anchor message's id (matchedMessage of a search hit)."},
                    "before": {"type": "integer", "minimum": 0, "maximum": 50},
                    "after": {"type": "integer", "minimum": 0, "maximum": 50}
                },
                "required": ["conversation_id", "message_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "screen_activity_search",
            "description": "Search the screen-activity archive (SDS17). Returns entries (time, application, window, matching text and, only when the grant allows it, a keyframe image), newest first. Needs a screen-activity grant.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Words, \"quoted phrases\" and prefix* words; empty lists recent entries."},
                    "mode": {"type": "string", "enum": ["personal", "agent-session", "org-monitored"], "description": "The trust mode to search (default personal)."},
                    "app": {"type": "string", "description": "Only entries whose application contains this text."},
                    "window": {"type": "string", "description": "Only entries whose window title contains this text."},
                    "url": {"type": "string", "description": "Only entries whose URL contains this text."},
                    "session": {"type": "string", "description": "Only entries of this agent session."},
                    "after": {"type": "string", "description": "Only entries captured at or after this RFC 3339 instant."},
                    "before": {"type": "string", "description": "Only entries captured at or before this RFC 3339 instant."},
                    "images": {"type": "boolean", "description": "Ask for keyframe images; returned only when the grant allows them."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 100, "description": "At most this many entries (default 20)."}
                },
                "additionalProperties": false
            }
        }),
    ]
}

/// A tool's arguments, or the reason they are invalid.
fn string_arg(arguments: &Value, name: &str) -> Result<Option<String>, String> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(format!("`{name}` must be a string")),
    }
}

fn required_string(arguments: &Value, name: &str) -> Result<String, String> {
    string_arg(arguments, name)?
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("`{name}` is required"))
}

fn integer_arg(arguments: &Value, name: &str, max: u64) -> Result<Option<u64>, String> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|n| *n <= max)
            .map(Some)
            .ok_or_else(|| format!("`{name}` must be an integer from 0 to {max}")),
    }
}

fn filter_args(arguments: &Value) -> Result<HistoryFilterArgs, String> {
    let sources = match arguments.get("sources") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_string).ok_or("`sources` must be strings"))
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err("`sources` must be an array of strings".to_string()),
    };
    Ok(HistoryFilterArgs {
        sources,
        partition: string_arg(arguments, "partition")?,
        participant: string_arg(arguments, "participant")?,
        platform: string_arg(arguments, "platform")?,
        after: string_arg(arguments, "after")?,
        before: string_arg(arguments, "before")?,
    })
}

/// A successful tool result: the Markdown rendering as text and the model's
/// JSON as structured content.
fn tool_result<T: serde::Serialize>(value: &T, markdown: impl FnOnce(&T) -> String) -> Value {
    json!({
        "content": [{"type": "text", "text": markdown(value)}],
        "structuredContent": serde_json::to_value(value).unwrap_or(Value::Null),
        "isError": false
    })
}

/// A tool result that reports a failure to the agent.
fn tool_error(message: &str, status: Option<u16>, problem: Option<&str>) -> Value {
    json!({
        "content": [{"type": "text", "text": message}],
        "structuredContent": {
            "error": message,
            "status": status,
            "problem": problem,
        },
        "isError": true
    })
}

fn call_error(error: &anyhow::Error) -> Value {
    match error.downcast_ref::<HistoryCallError>() {
        Some(refused) => tool_error(
            &refused.to_string(),
            Some(refused.status),
            Some(refused.problem.as_str()).filter(|p| !p.is_empty()),
        ),
        None => tool_error(&format!("{error:#}"), None, None),
    }
}

impl HistoryMcpServer {
    /// A server over `ops`.
    pub fn new(ops: HistoryOps) -> Self {
        Self { ops }
    }

    /// Serve requests from `input` until it ends, answering on `output`.
    pub async fn serve(
        &self,
        mut input: impl AsyncBufRead + Unpin,
        mut output: impl AsyncWrite + Unpin,
    ) -> Result<()> {
        let mut line = String::new();
        loop {
            line.clear();
            if input.read_line(&mut line).await? == 0 {
                return Ok(());
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let response = match serde_json::from_str::<JsonRpcRequest>(trimmed) {
                Ok(request) => self.handle(request).await,
                Err(error) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {"code": -32700, "message": format!("Parse error: {error}")}
                })),
            };
            if let Some(response) = response {
                output.write_all(response.to_string().as_bytes()).await?;
                output.write_all(b"\n").await?;
                output.flush().await?;
            }
        }
    }

    /// The response to one request (`None` for a notification).
    async fn handle(&self, request: JsonRpcRequest) -> Option<Value> {
        let JsonRpcRequest {
            id, method, params, ..
        } = request;
        let result = match method.as_str() {
            "initialize" => Ok(json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "ah-history", "version": env!("CARGO_PKG_VERSION")}
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": tool_definitions()})),
            "tools/call" => Ok(self.call(&params).await),
            _ if id.is_none() => return None,
            _ => Err((-32601, "Method not found".to_string())),
        };
        id.as_ref()?;
        Some(match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
            }
        })
    }

    async fn call(&self, params: &Value) -> Value {
        let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
        let empty = json!({});
        let arguments = params.get("arguments").unwrap_or(&empty);
        match self.call_tool(name, arguments).await {
            Ok(result) => result,
            Err(message) => tool_error(&message, None, None),
        }
    }

    async fn call_tool(&self, name: &str, arguments: &Value) -> Result<Value, String> {
        Ok(match name {
            "history_list_sources" => match self.ops.sources(&HistoryFilterArgs::default()).await {
                Ok(sources) => tool_result(&sources, render::sources),
                Err(error) => call_error(&error),
            },
            "history_search" => {
                let query = required_string(arguments, "query")?;
                let filter = filter_args(arguments)?;
                let limit = integer_arg(arguments, "limit", 100)?.unwrap_or(20).max(1);
                match self.ops.search(&query, &filter, limit as usize).await {
                    Ok(results) => tool_result(&results, render::search),
                    Err(error) => call_error(&error),
                }
            }
            "history_get_conversation" => {
                let conversation = required_string(arguments, "conversation_id")?;
                match self.ops.show(&conversation, &[]).await {
                    Ok(transcript) => tool_result(&transcript, render::transcript),
                    Err(error) => call_error(&error),
                }
            }
            "history_get_thread" => {
                let conversation = required_string(arguments, "conversation_id")?;
                let message = required_string(arguments, "message_id")?;
                let before = integer_arg(arguments, "before", 50)?.map(|n| n as u32);
                let after = integer_arg(arguments, "after", 50)?.map(|n| n as u32);
                match self.ops.thread(&conversation, &message, before, after, &[]).await {
                    Ok(thread) => tool_result(&thread, render::thread),
                    Err(error) => call_error(&error),
                }
            }
            "screen_activity_search" => {
                let query = string_arg(arguments, "query")?.unwrap_or_default();
                let filter = HistoryFilterArgs {
                    sources: vec![SCREEN_ACTIVITY_SOURCE.to_string()],
                    after: string_arg(arguments, "after")?,
                    before: string_arg(arguments, "before")?,
                    ..HistoryFilterArgs::default()
                };
                let screen = ScreenActivityFilterArgs {
                    mode: string_arg(arguments, "mode")?,
                    app: string_arg(arguments, "app")?,
                    window: string_arg(arguments, "window")?,
                    url: string_arg(arguments, "url")?,
                    session: string_arg(arguments, "session")?,
                    images: matches!(arguments.get("images"), Some(Value::Bool(true))),
                };
                let limit = integer_arg(arguments, "limit", 100)?.unwrap_or(20).max(1);
                match self
                    .ops
                    .screen_activity_search(&query, &filter, &screen, limit as usize)
                    .await
                {
                    Ok(results) => tool_result(&results, render::screen_activity),
                    Err(error) => call_error(&error),
                }
            }
            other => return Err(format!("unknown tool `{other}`")),
        })
    }
}
