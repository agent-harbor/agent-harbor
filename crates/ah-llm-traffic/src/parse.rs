// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provider-specific parsing of captured request and response bodies into the
//! visualizer's conversation model (`specs/LLM-Traffic-Visualizer.md` §
//! "Exchange detail").
//!
//! The parsers are lenient by design: they read what they recognise and keep
//! the rest as `other` blocks or request parameters, and a body that is not
//! the expected JSON yields a `parseError` beside the raw body rather than an
//! error. The formats followed:
//!
//! - Anthropic Messages, including its SSE stream:
//!   <https://docs.anthropic.com/en/api/messages>,
//!   <https://docs.anthropic.com/en/docs/build-with-claude/streaming>
//! - OpenAI Responses (HTTP SSE, and the WebSocket turn whose frames the
//!   capture stores one per line): <https://platform.openai.com/docs/api-reference/responses>
//! - OpenAI Chat Completions and its `chat.completion.chunk` stream:
//!   <https://platform.openai.com/docs/api-reference/chat>
//! - Gemini `generateContent` / `streamGenerateContent?alt=sse`:
//!   <https://ai.google.dev/api/generate-content>

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::model::{
    ApiKind, Block, BlockKind, Conversation, Message, ParsedResponse, ToolCallRef, ToolDef, Usage,
};

/// What the thread grouping and the summary need from a request, beyond the
/// conversation itself.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RequestFacts {
    /// The requested model.
    pub model: Option<String>,
    /// Whether the request asked for a stream.
    pub stream: bool,
    /// The system prompt's text, joined.
    pub system_text: String,
    /// The text of the first user message.
    pub first_user_text: String,
    /// The text of the last user message that has text.
    pub last_user_text: String,
    /// Messages in the request.
    pub message_count: u32,
    /// The call ids of the tool results the request carried.
    pub tool_result_ids: Vec<String>,
    /// OpenAI Responses `previous_response_id`.
    pub previous_response_id: Option<String>,
    /// Whether the body held a conversation at all (a model list or a
    /// telemetry post does not).
    pub has_conversation: bool,
}

/// Which API a request spoke, from its path, falling back to its body.
pub fn detect_api(path: &str, body: Option<&Value>) -> ApiKind {
    let path = path.split('?').next().unwrap_or(path);
    if path.contains("count_tokens") {
        return ApiKind::Other;
    }
    if path.ends_with("/messages") {
        return ApiKind::AnthropicMessages;
    }
    if path.ends_with("/responses") {
        return ApiKind::OpenaiResponses;
    }
    if path.ends_with("/chat/completions") {
        return ApiKind::OpenaiChat;
    }
    if path.contains(":generateContent") || path.contains(":streamGenerateContent") {
        return ApiKind::Gemini;
    }
    let Some(Value::Object(object)) = body else {
        return ApiKind::Other;
    };
    if object.get("type").and_then(Value::as_str) == Some("response.create") {
        return ApiKind::OpenaiResponses;
    }
    if object.contains_key("contents") {
        ApiKind::Gemini
    } else if object.contains_key("input") && object.contains_key("model") {
        ApiKind::OpenaiResponses
    } else if object.contains_key("messages")
        && (object.contains_key("max_tokens") || object.contains_key("system"))
        && !object.get("messages").and_then(Value::as_array).is_some_and(|messages| {
            messages.iter().any(|m| m.get("role").and_then(Value::as_str) == Some("system"))
        })
    {
        ApiKind::AnthropicMessages
    } else if object.contains_key("messages") {
        ApiKind::OpenaiChat
    } else {
        ApiKind::Other
    }
}

/// The model a Gemini path names (`/v1beta/models/<model>:generateContent`).
fn gemini_model_from_path(path: &str) -> Option<String> {
    let after = path.split("/models/").nth(1)?;
    let model = after.split(':').next()?;
    (!model.is_empty()).then(|| model.to_string())
}

/// Parse a request body.
pub fn parse_request(api: ApiKind, path: &str, body: &str) -> (Conversation, RequestFacts) {
    let value = match serde_json::from_str::<Value>(body) {
        Ok(value) => value,
        Err(error) => {
            let conversation = Conversation {
                parse_error: (!body.trim().is_empty()).then(|| format!("not JSON: {error}")),
                params: Value::Object(Map::new()),
                ..Conversation::default()
            };
            return (conversation, RequestFacts::default());
        }
    };
    // A Responses WebSocket turn opens with a `response.create` frame; its
    // request is either nested under `response` or the frame itself.
    let value = match value.get("type").and_then(Value::as_str) {
        Some("response.create") => match value.get("response") {
            Some(inner @ Value::Object(_)) => inner.clone(),
            _ => value,
        },
        _ => value,
    };
    let Value::Object(object) = value else {
        return (
            Conversation {
                parse_error: Some("the body is not a JSON object".to_string()),
                params: Value::Object(Map::new()),
                ..Conversation::default()
            },
            RequestFacts::default(),
        );
    };
    let (mut conversation, consumed) = match api {
        ApiKind::AnthropicMessages => anthropic_request(&object),
        ApiKind::OpenaiResponses => responses_request(&object),
        ApiKind::OpenaiChat => chat_request(&object),
        ApiKind::Gemini => gemini_request(&object),
        ApiKind::Other => (Conversation::default(), Vec::new()),
    };
    let mut params = Map::new();
    for (key, value) in &object {
        if !consumed.contains(&key.as_str()) {
            params.insert(key.clone(), value.clone());
        }
    }
    conversation.params = Value::Object(params);

    let mut facts =
        RequestFacts {
            model: object.get("model").and_then(Value::as_str).map(str::to_string).or_else(|| {
                (api == ApiKind::Gemini).then(|| gemini_model_from_path(path)).flatten()
            }),
            stream: object.get("stream").and_then(Value::as_bool).unwrap_or(false)
                || path.contains(":streamGenerateContent"),
            system_text: blocks_text(&conversation.system),
            message_count: conversation.messages.len() as u32,
            previous_response_id: object
                .get("previous_response_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            has_conversation: !conversation.messages.is_empty(),
            ..RequestFacts::default()
        };
    let user_messages = conversation.messages.iter().filter(|message| message.role == "user");
    if let Some(first) = user_messages.clone().next() {
        facts.first_user_text = text_of_kind(&first.blocks, BlockKind::Text);
    }
    if let Some(last) = user_messages
        .clone()
        .rfind(|message| message.blocks.iter().any(|block| block.kind == BlockKind::Text))
    {
        facts.last_user_text = text_of_kind(&last.blocks, BlockKind::Text);
    }
    facts.tool_result_ids = conversation
        .messages
        .iter()
        .flat_map(|message| &message.blocks)
        .filter(|block| block.kind == BlockKind::ToolResult)
        .filter_map(|block| block.tool_id.clone())
        .collect();
    (conversation, facts)
}

/// The texts of the blocks of one kind, joined by blank lines.
fn text_of_kind(blocks: &[Block], kind: BlockKind) -> String {
    blocks
        .iter()
        .filter(|block| block.kind == kind)
        .filter_map(|block| block.text.as_deref())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The texts of text blocks, joined.
pub fn blocks_text(blocks: &[Block]) -> String {
    text_of_kind(blocks, BlockKind::Text)
}

fn json_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

fn other_block(value: &Value) -> Block {
    Block {
        kind: BlockKind::Other,
        raw: Some(serde_json::to_string(value).unwrap_or_default()),
        ..Block::default()
    }
}

fn str_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

// --- Anthropic Messages ---------------------------------------------------

fn anthropic_block(value: &Value) -> Block {
    let Some(kind) = value.get("type").and_then(Value::as_str) else {
        return match value {
            Value::String(text) => Block::text(text.clone()),
            other => other_block(other),
        };
    };
    match kind {
        "text" => Block::text(str_field(value, "text").unwrap_or_default()),
        "thinking" => Block {
            kind: BlockKind::Thinking,
            text: str_field(value, "thinking"),
            ..Block::default()
        },
        "redacted_thinking" => Block {
            kind: BlockKind::Thinking,
            text: Some("[redacted thinking]".to_string()),
            ..Block::default()
        },
        "tool_use" | "server_tool_use" => Block {
            kind: BlockKind::ToolUse,
            tool_id: str_field(value, "id"),
            tool_name: str_field(value, "name"),
            input: value.get("input").map(|input| serde_json::to_string(input).unwrap_or_default()),
            ..Block::default()
        },
        "tool_result" => {
            let text = match value.get("content") {
                Some(Value::Array(parts)) => parts
                    .iter()
                    .map(|part| match part.get("type").and_then(Value::as_str) {
                        Some("text") => str_field(part, "text").unwrap_or_default(),
                        Some("image") => "[image]".to_string(),
                        _ => json_text(part),
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                Some(other) => json_text(other),
                None => String::new(),
            };
            Block {
                kind: BlockKind::ToolResult,
                text: Some(text),
                tool_id: str_field(value, "tool_use_id"),
                is_error: value.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                ..Block::default()
            }
        }
        "image" | "document" => Block {
            kind: BlockKind::Image,
            text: Some(format!("[{kind}]")),
            ..Block::default()
        },
        _ => other_block(value),
    }
}

fn anthropic_content(content: Option<&Value>) -> Vec<Block> {
    match content {
        Some(Value::String(text)) => vec![Block::text(text.clone())],
        Some(Value::Array(blocks)) => blocks.iter().map(anthropic_block).collect(),
        Some(other) => vec![other_block(other)],
        None => Vec::new(),
    }
}

fn anthropic_request(object: &Map<String, Value>) -> (Conversation, Vec<&'static str>) {
    let system = anthropic_content(object.get("system"));
    let messages = object
        .get("messages")
        .and_then(Value::as_array)
        .map(|messages| {
            messages
                .iter()
                .map(|message| Message {
                    role: str_field(message, "role").unwrap_or_default(),
                    blocks: anthropic_content(message.get("content")),
                })
                .collect()
        })
        .unwrap_or_default();
    let tools = object
        .get("tools")
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .map(|tool| ToolDef {
                    name: str_field(tool, "name").unwrap_or_default(),
                    description: str_field(tool, "description"),
                })
                .collect()
        })
        .unwrap_or_default();
    (
        Conversation {
            system,
            tools,
            messages,
            ..Conversation::default()
        },
        vec!["system", "messages", "tools"],
    )
}

fn anthropic_usage(usage: &Value, into: &mut Usage) {
    let get = |key: &str| usage.get(key).and_then(Value::as_u64);
    if let Some(value) = get("input_tokens") {
        into.input_tokens = Some(value);
    }
    if let Some(value) = get("output_tokens") {
        into.output_tokens = Some(value);
    }
    if let Some(value) = get("cache_read_input_tokens") {
        into.cache_read_tokens = Some(value);
    }
    if let Some(value) = get("cache_creation_input_tokens") {
        into.cache_write_tokens = Some(value);
    }
}

fn anthropic_message(value: &Value, out: &mut ParsedResponse) {
    out.response_id = str_field(value, "id");
    out.model = str_field(value, "model");
    out.blocks = anthropic_content(value.get("content"));
    out.stop_reason = str_field(value, "stop_reason");
    if let Some(usage) = value.get("usage") {
        anthropic_usage(usage, &mut out.usage);
    }
}

/// Accumulates one streamed content block.
#[derive(Default)]
struct StreamBlock {
    block: Block,
    partial_json: String,
}

fn anthropic_stream(events: &[Value], out: &mut ParsedResponse) {
    let mut blocks: BTreeMap<u64, StreamBlock> = BTreeMap::new();
    for event in events {
        match event.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                if let Some(message) = event.get("message") {
                    out.response_id = str_field(message, "id");
                    out.model = str_field(message, "model");
                    if let Some(usage) = message.get("usage") {
                        anthropic_usage(usage, &mut out.usage);
                    }
                }
            }
            Some("content_block_start") => {
                let index = event.get("index").and_then(Value::as_u64).unwrap_or(0);
                let block = event.get("content_block").map(anthropic_block).unwrap_or_default();
                // The start carries an empty `input: {}`; the deltas carry the
                // real one.
                let block = Block {
                    input: None,
                    ..block
                };
                blocks.insert(
                    index,
                    StreamBlock {
                        block,
                        partial_json: String::new(),
                    },
                );
            }
            Some("content_block_delta") => {
                let index = event.get("index").and_then(Value::as_u64).unwrap_or(0);
                let entry = blocks.entry(index).or_default();
                let Some(delta) = event.get("delta") else {
                    continue;
                };
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        entry.block.text.get_or_insert_with(String::new).push_str(
                            delta.get("text").and_then(Value::as_str).unwrap_or_default(),
                        );
                    }
                    Some("thinking_delta") => {
                        entry.block.kind = BlockKind::Thinking;
                        entry.block.text.get_or_insert_with(String::new).push_str(
                            delta.get("thinking").and_then(Value::as_str).unwrap_or_default(),
                        );
                    }
                    Some("input_json_delta") => entry.partial_json.push_str(
                        delta.get("partial_json").and_then(Value::as_str).unwrap_or_default(),
                    ),
                    _ => {}
                }
            }
            Some("message_delta") => {
                if let Some(reason) =
                    event.get("delta").and_then(|delta| str_field(delta, "stop_reason"))
                {
                    out.stop_reason = Some(reason);
                }
                if let Some(usage) = event.get("usage") {
                    anthropic_usage(usage, &mut out.usage);
                }
            }
            Some("error") => {
                out.error = Some(error_message(event));
            }
            _ => {}
        }
    }
    out.blocks = blocks
        .into_values()
        .map(|mut entry| {
            if entry.block.kind == BlockKind::ToolUse {
                let json = if entry.partial_json.is_empty() {
                    "{}".to_string()
                } else {
                    entry.partial_json
                };
                entry.block.input = Some(json);
            }
            entry.block
        })
        .collect();
}

fn error_message(value: &Value) -> String {
    let error = value.get("error").unwrap_or(value);
    match error {
        Value::String(text) => text.clone(),
        other => str_field(other, "message")
            .or_else(|| str_field(other, "type"))
            .unwrap_or_else(|| serde_json::to_string(other).unwrap_or_default()),
    }
}

// --- OpenAI Responses -----------------------------------------------------

fn responses_content(content: Option<&Value>) -> Vec<Block> {
    match content {
        Some(Value::String(text)) => vec![Block::text(text.clone())],
        Some(Value::Array(parts)) => parts
            .iter()
            .map(|part| match part.get("type").and_then(Value::as_str) {
                Some("input_text" | "output_text" | "text" | "summary_text" | "reasoning_text") => {
                    Block::text(str_field(part, "text").unwrap_or_default())
                }
                Some("refusal") => Block::text(str_field(part, "refusal").unwrap_or_default()),
                Some("input_image" | "input_file") => Block {
                    kind: BlockKind::Image,
                    text: Some("[image]".to_string()),
                    ..Block::default()
                },
                _ => other_block(part),
            })
            .collect(),
        Some(other) => vec![other_block(other)],
        None => Vec::new(),
    }
}

/// One Responses input or output item, as the role it speaks with and its
/// block.
fn responses_item(item: &Value) -> (String, Vec<Block>) {
    let kind = item.get("type").and_then(Value::as_str).unwrap_or("message");
    match kind {
        "message" => (
            str_field(item, "role").unwrap_or_else(|| "user".to_string()),
            responses_content(item.get("content")),
        ),
        "function_call" | "custom_tool_call" | "local_shell_call" | "web_search_call" => (
            "assistant".to_string(),
            vec![Block {
                kind: BlockKind::ToolUse,
                tool_id: str_field(item, "call_id").or_else(|| str_field(item, "id")),
                tool_name: str_field(item, "name").or_else(|| Some(kind.to_string())),
                input: item
                    .get("arguments")
                    .or_else(|| item.get("input"))
                    .or_else(|| item.get("action"))
                    .map(|input| match input {
                        Value::String(text) => text.clone(),
                        other => serde_json::to_string(other).unwrap_or_default(),
                    }),
                ..Block::default()
            }],
        ),
        "function_call_output" | "custom_tool_call_output" | "local_shell_call_output" => (
            "tool".to_string(),
            vec![Block {
                kind: BlockKind::ToolResult,
                tool_id: str_field(item, "call_id"),
                text: item.get("output").map(json_text),
                ..Block::default()
            }],
        ),
        "reasoning" => {
            let text = item
                .get("summary")
                .and_then(Value::as_array)
                .map(|parts| {
                    parts
                        .iter()
                        .filter_map(|part| str_field(part, "text"))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .filter(|text| !text.is_empty())
                .unwrap_or_else(|| "[reasoning]".to_string());
            (
                "assistant".to_string(),
                vec![Block {
                    kind: BlockKind::Thinking,
                    text: Some(text),
                    ..Block::default()
                }],
            )
        }
        _ => ("assistant".to_string(), vec![other_block(item)]),
    }
}

fn responses_request(object: &Map<String, Value>) -> (Conversation, Vec<&'static str>) {
    let system = object
        .get("instructions")
        .and_then(Value::as_str)
        .map(|text| vec![Block::text(text)])
        .unwrap_or_default();
    let mut messages: Vec<Message> = Vec::new();
    match object.get("input") {
        Some(Value::String(text)) => messages.push(Message {
            role: "user".to_string(),
            blocks: vec![Block::text(text.clone())],
        }),
        Some(Value::Array(items)) => {
            for item in items {
                let (role, blocks) = responses_item(item);
                // Consecutive tool calls (or outputs) are one turn.
                match messages.last_mut() {
                    Some(last)
                        if last.role == role
                            && role != "user"
                            && item.get("type").and_then(Value::as_str) != Some("message") =>
                    {
                        last.blocks.extend(blocks);
                    }
                    _ => messages.push(Message { role, blocks }),
                }
            }
        }
        _ => {}
    }
    let tools = object
        .get("tools")
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .map(|tool| ToolDef {
                    name: str_field(tool, "name")
                        .or_else(|| str_field(tool, "type"))
                        .unwrap_or_default(),
                    description: str_field(tool, "description"),
                })
                .collect()
        })
        .unwrap_or_default();
    (
        Conversation {
            system,
            tools,
            messages,
            ..Conversation::default()
        },
        vec!["instructions", "input", "tools"],
    )
}

fn responses_usage(usage: &Value, into: &mut Usage) {
    let get = |key: &str| usage.get(key).and_then(Value::as_u64);
    if let Some(value) = get("input_tokens").or_else(|| get("prompt_tokens")) {
        into.input_tokens = Some(value);
    }
    if let Some(value) = get("output_tokens").or_else(|| get("completion_tokens")) {
        into.output_tokens = Some(value);
    }
    if let Some(value) = usage
        .get("input_tokens_details")
        .or_else(|| usage.get("prompt_tokens_details"))
        .and_then(|details| details.get("cached_tokens"))
        .and_then(Value::as_u64)
    {
        into.cache_read_tokens = Some(value);
    }
    if let Some(value) = usage
        .get("output_tokens_details")
        .or_else(|| usage.get("completion_tokens_details"))
        .and_then(|details| details.get("reasoning_tokens"))
        .and_then(Value::as_u64)
    {
        into.reasoning_tokens = Some(value);
    }
}

fn responses_object(response: &Value, out: &mut ParsedResponse) {
    if let Some(id) = str_field(response, "id") {
        out.response_id = Some(id);
    }
    if let Some(model) = str_field(response, "model") {
        out.model = Some(model);
    }
    if let Some(items) = response.get("output").and_then(Value::as_array) {
        if !items.is_empty() {
            out.blocks = items.iter().flat_map(|item| responses_item(item).1).collect();
        }
    }
    if let Some(usage) = response.get("usage") {
        responses_usage(usage, &mut out.usage);
    }
    if let Some(status) = str_field(response, "status") {
        out.stop_reason = Some(status);
    }
    if let Some(error) = response.get("error").filter(|error| !error.is_null()) {
        out.error = Some(error_message(&serde_json::json!({ "error": error })));
    }
}

fn responses_stream(events: &[Value], out: &mut ParsedResponse) {
    let mut items: Vec<Block> = Vec::new();
    let mut text = String::new();
    for event in events {
        match event.get("type").and_then(Value::as_str) {
            Some("response.created" | "response.in_progress") => {
                if let Some(response) = event.get("response") {
                    responses_object(response, out);
                }
            }
            Some("response.output_text.delta") => {
                text.push_str(event.get("delta").and_then(Value::as_str).unwrap_or_default());
            }
            Some("response.output_item.done") => {
                if let Some(item) = event.get("item") {
                    items.extend(responses_item(item).1);
                }
            }
            Some("response.completed" | "response.failed" | "response.incomplete") => {
                if let Some(response) = event.get("response") {
                    responses_object(response, out);
                }
            }
            Some("error") => out.error = Some(error_message(event)),
            _ => {}
        }
    }
    if !items.is_empty() {
        out.blocks = items;
    } else if out.blocks.is_empty() && !text.is_empty() {
        out.blocks = vec![Block::text(text)];
    }
}

// --- OpenAI Chat Completions ----------------------------------------------

fn chat_content(content: Option<&Value>) -> Vec<Block> {
    match content {
        Some(Value::String(text)) => vec![Block::text(text.clone())],
        Some(Value::Array(parts)) => parts
            .iter()
            .map(|part| match part.get("type").and_then(Value::as_str) {
                Some("text") => Block::text(str_field(part, "text").unwrap_or_default()),
                Some("image_url") => Block {
                    kind: BlockKind::Image,
                    text: Some("[image]".to_string()),
                    ..Block::default()
                },
                _ => other_block(part),
            })
            .collect(),
        Some(Value::Null) | None => Vec::new(),
        Some(other) => vec![other_block(other)],
    }
}

fn chat_tool_calls(calls: Option<&Value>) -> Vec<Block> {
    calls
        .and_then(Value::as_array)
        .map(|calls| {
            calls
                .iter()
                .map(|call| Block {
                    kind: BlockKind::ToolUse,
                    tool_id: str_field(call, "id"),
                    tool_name: call.get("function").and_then(|f| str_field(f, "name")),
                    input: call.get("function").and_then(|f| str_field(f, "arguments")),
                    ..Block::default()
                })
                .collect()
        })
        .unwrap_or_default()
}

fn chat_request(object: &Map<String, Value>) -> (Conversation, Vec<&'static str>) {
    let mut system = Vec::new();
    let mut messages = Vec::new();
    for message in object.get("messages").and_then(Value::as_array).into_iter().flatten() {
        let role = str_field(message, "role").unwrap_or_default();
        if role == "system" || role == "developer" {
            system.extend(chat_content(message.get("content")));
            continue;
        }
        let mut blocks = if role == "tool" {
            vec![Block {
                kind: BlockKind::ToolResult,
                tool_id: str_field(message, "tool_call_id"),
                text: Some(blocks_text(&chat_content(message.get("content")))),
                ..Block::default()
            }]
        } else {
            chat_content(message.get("content"))
        };
        blocks.extend(chat_tool_calls(message.get("tool_calls")));
        messages.push(Message { role, blocks });
    }
    let tools = object
        .get("tools")
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .map(|tool| {
                    let function = tool.get("function").unwrap_or(tool);
                    ToolDef {
                        name: str_field(function, "name").unwrap_or_default(),
                        description: str_field(function, "description"),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    (
        Conversation {
            system,
            tools,
            messages,
            ..Conversation::default()
        },
        vec!["messages", "tools"],
    )
}

fn chat_object(value: &Value, out: &mut ParsedResponse) {
    out.response_id = str_field(value, "id");
    out.model = str_field(value, "model");
    if let Some(choice) = value.get("choices").and_then(Value::as_array).and_then(|c| c.first()) {
        if let Some(message) = choice.get("message") {
            let mut blocks = chat_content(message.get("content"));
            blocks.extend(chat_tool_calls(message.get("tool_calls")));
            out.blocks = blocks;
        }
        out.stop_reason = str_field(choice, "finish_reason");
    }
    if let Some(usage) = value.get("usage") {
        responses_usage(usage, &mut out.usage);
    }
    if value.get("error").is_some() {
        out.error = Some(error_message(value));
    }
}

fn chat_stream(events: &[Value], out: &mut ParsedResponse) {
    let mut text = String::new();
    let mut calls: BTreeMap<u64, (Option<String>, Option<String>, String)> = BTreeMap::new();
    for event in events {
        if let Some(id) = str_field(event, "id") {
            out.response_id = Some(id);
        }
        if let Some(model) = str_field(event, "model") {
            out.model = Some(model);
        }
        if let Some(usage) = event.get("usage").filter(|usage| !usage.is_null()) {
            responses_usage(usage, &mut out.usage);
        }
        if event.get("error").is_some() {
            out.error = Some(error_message(event));
        }
        let Some(choice) = event.get("choices").and_then(Value::as_array).and_then(|c| c.first())
        else {
            continue;
        };
        if let Some(reason) = str_field(choice, "finish_reason") {
            out.stop_reason = Some(reason);
        }
        let Some(delta) = choice.get("delta") else {
            continue;
        };
        if let Some(part) = delta.get("content").and_then(Value::as_str) {
            text.push_str(part);
        }
        for call in delta.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
            let index = call.get("index").and_then(Value::as_u64).unwrap_or(0);
            let entry = calls.entry(index).or_default();
            if let Some(id) = str_field(call, "id") {
                entry.0 = Some(id);
            }
            if let Some(function) = call.get("function") {
                if let Some(name) = str_field(function, "name") {
                    entry.1 = Some(name);
                }
                if let Some(arguments) = function.get("arguments").and_then(Value::as_str) {
                    entry.2.push_str(arguments);
                }
            }
        }
    }
    let mut blocks = Vec::new();
    if !text.is_empty() {
        blocks.push(Block::text(text));
    }
    blocks.extend(calls.into_values().map(|(id, name, arguments)| Block {
        kind: BlockKind::ToolUse,
        tool_id: id,
        tool_name: name,
        input: Some(arguments),
        ..Block::default()
    }));
    out.blocks = blocks;
}

// --- Gemini ---------------------------------------------------------------

fn gemini_parts(parts: Option<&Value>) -> Vec<Block> {
    parts
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .map(|part| {
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        if part.get("thought").and_then(Value::as_bool) == Some(true) {
                            return Block {
                                kind: BlockKind::Thinking,
                                text: Some(text.to_string()),
                                ..Block::default()
                            };
                        }
                        return Block::text(text);
                    }
                    if let Some(call) = part.get("functionCall") {
                        return Block {
                            kind: BlockKind::ToolUse,
                            tool_id: str_field(call, "id"),
                            tool_name: str_field(call, "name"),
                            input: call
                                .get("args")
                                .map(|args| serde_json::to_string(args).unwrap_or_default()),
                            ..Block::default()
                        };
                    }
                    if let Some(response) = part.get("functionResponse") {
                        return Block {
                            kind: BlockKind::ToolResult,
                            tool_id: str_field(response, "id")
                                .or_else(|| str_field(response, "name")),
                            tool_name: str_field(response, "name"),
                            text: response.get("response").map(json_text),
                            ..Block::default()
                        };
                    }
                    if part.get("inlineData").is_some() || part.get("fileData").is_some() {
                        return Block {
                            kind: BlockKind::Image,
                            text: Some("[inline data]".to_string()),
                            ..Block::default()
                        };
                    }
                    other_block(part)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn gemini_request(object: &Map<String, Value>) -> (Conversation, Vec<&'static str>) {
    let system = object
        .get("systemInstruction")
        .or_else(|| object.get("system_instruction"))
        .map(|instruction| gemini_parts(instruction.get("parts")))
        .unwrap_or_default();
    let messages = object
        .get("contents")
        .and_then(Value::as_array)
        .map(|contents| {
            contents
                .iter()
                .map(|content| Message {
                    role: str_field(content, "role").unwrap_or_else(|| "user".to_string()),
                    blocks: gemini_parts(content.get("parts")),
                })
                .collect()
        })
        .unwrap_or_default();
    let tools = object
        .get("tools")
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .flat_map(|tool| {
                    tool.get("functionDeclarations")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                })
                .map(|declaration| ToolDef {
                    name: str_field(&declaration, "name").unwrap_or_default(),
                    description: str_field(&declaration, "description"),
                })
                .collect()
        })
        .unwrap_or_default();
    (
        Conversation {
            system,
            tools,
            messages,
            ..Conversation::default()
        },
        vec![
            "systemInstruction",
            "system_instruction",
            "contents",
            "tools",
        ],
    )
}

fn gemini_chunk(value: &Value, out: &mut ParsedResponse) {
    if let Some(candidate) =
        value.get("candidates").and_then(Value::as_array).and_then(|c| c.first())
    {
        let blocks =
            gemini_parts(candidate.get("content").and_then(|content| content.get("parts")));
        // Consecutive text parts of a stream are one block.
        for block in blocks {
            match (out.blocks.last_mut(), block.kind) {
                (Some(last), BlockKind::Text) if last.kind == BlockKind::Text => {
                    last.text
                        .get_or_insert_with(String::new)
                        .push_str(block.text.as_deref().unwrap_or_default());
                }
                _ => out.blocks.push(block),
            }
        }
        if let Some(reason) = str_field(candidate, "finishReason") {
            out.stop_reason = Some(reason);
        }
    }
    if let Some(usage) = value.get("usageMetadata") {
        let get = |key: &str| usage.get(key).and_then(Value::as_u64);
        out.usage.input_tokens = get("promptTokenCount").or(out.usage.input_tokens);
        out.usage.output_tokens = get("candidatesTokenCount").or(out.usage.output_tokens);
        out.usage.cache_read_tokens =
            get("cachedContentTokenCount").or(out.usage.cache_read_tokens);
        out.usage.reasoning_tokens = get("thoughtsTokenCount").or(out.usage.reasoning_tokens);
    }
    if let Some(model) = str_field(value, "modelVersion") {
        out.model = Some(model);
    }
    if let Some(id) = str_field(value, "responseId") {
        out.response_id = Some(id);
    }
    if value.get("error").is_some() {
        out.error = Some(error_message(value));
    }
}

// --- Responses, any API ---------------------------------------------------

/// The JSON events of a stream body: SSE `data:` lines
/// (<https://html.spec.whatwg.org/multipage/server-sent-events.html>), or
/// WebSocket frames one per line. `None` when the body is not a stream.
pub fn stream_events(body: &str) -> Option<Vec<Value>> {
    let mut events = Vec::new();
    let mut saw_data = false;
    let mut data = String::new();
    let flush = |data: &mut String, events: &mut Vec<Value>| {
        if !data.is_empty() {
            if let Ok(value) = serde_json::from_str::<Value>(data.trim()) {
                events.push(value);
            }
            data.clear();
        }
    };
    for line in body.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("data:") {
            saw_data = true;
            let rest = rest.strip_prefix(' ').unwrap_or(rest);
            if rest.trim() == "[DONE]" {
                continue;
            }
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest);
        } else if line.is_empty() {
            flush(&mut data, &mut events);
        }
    }
    flush(&mut data, &mut events);
    if saw_data {
        return Some(events);
    }
    // WebSocket frames: every non-empty line is one JSON object with a type.
    let frames: Vec<Value> = body
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line.trim()))
        .collect::<Result<_, _>>()
        .ok()?;
    (frames.len() > 1 && frames.iter().all(|frame| frame.get("type").is_some())).then_some(frames)
}

/// Parse a response body of `api`.
pub fn parse_response(api: ApiKind, body: &str) -> ParsedResponse {
    let mut out = ParsedResponse::default();
    if body.trim().is_empty() {
        return out;
    }
    if let Some(events) = stream_events(body) {
        out.event_count = events.len() as u32;
        match api {
            ApiKind::AnthropicMessages => anthropic_stream(&events, &mut out),
            ApiKind::OpenaiResponses => responses_stream(&events, &mut out),
            ApiKind::OpenaiChat => chat_stream(&events, &mut out),
            ApiKind::Gemini => events.iter().for_each(|event| gemini_chunk(event, &mut out)),
            ApiKind::Other => {}
        }
        return out;
    }
    let value = match serde_json::from_str::<Value>(body) {
        Ok(value) => value,
        Err(error) => {
            out.parse_error = Some(format!("not JSON: {error}"));
            return out;
        }
    };
    if value.get("type").and_then(Value::as_str) == Some("error") {
        out.error = Some(error_message(&value));
        return out;
    }
    match api {
        ApiKind::AnthropicMessages => anthropic_message(&value, &mut out),
        ApiKind::OpenaiResponses => {
            responses_object(value.get("response").unwrap_or(&value), &mut out)
        }
        ApiKind::OpenaiChat => chat_object(&value, &mut out),
        ApiKind::Gemini => match &value {
            // A non-SSE stream is a JSON array of chunks.
            Value::Array(chunks) => chunks.iter().for_each(|chunk| gemini_chunk(chunk, &mut out)),
            other => gemini_chunk(other, &mut out),
        },
        ApiKind::Other => {
            if value.get("error").is_some() {
                out.error = Some(error_message(&value));
            }
        }
    }
    out
}

/// The tool calls of a parsed response.
pub fn tool_calls(response: &ParsedResponse) -> Vec<ToolCallRef> {
    response
        .blocks
        .iter()
        .filter(|block| block.kind == BlockKind::ToolUse)
        .map(|block| ToolCallRef {
            id: block.tool_id.clone().unwrap_or_default(),
            name: block.tool_name.clone().unwrap_or_default(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_stream_rebuilds_text_thinking_and_tool_input() {
        let body = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude-x\",\"usage\":{\"input_tokens\":10,\"cache_read_input_tokens\":4}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hmm\"}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"Bash\",\"input\":{}}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"command\\\":\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"ls\\\"}\"}}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":7}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        let parsed = parse_response(ApiKind::AnthropicMessages, body);
        assert_eq!(parsed.event_count, 11);
        assert_eq!(parsed.response_id.as_deref(), Some("msg_1"));
        assert_eq!(parsed.blocks.len(), 3);
        assert_eq!(parsed.blocks[0].kind, BlockKind::Thinking);
        assert_eq!(parsed.blocks[1].text.as_deref(), Some("Hello"));
        assert_eq!(
            parsed.blocks[2].input.as_deref(),
            Some("{\"command\":\"ls\"}")
        );
        assert_eq!(parsed.stop_reason.as_deref(), Some("tool_use"));
        assert_eq!(parsed.usage.input_tokens, Some(10));
        assert_eq!(parsed.usage.output_tokens, Some(7));
        assert_eq!(parsed.usage.cache_read_tokens, Some(4));
        assert_eq!(tool_calls(&parsed)[0].name, "Bash");
    }

    #[test]
    fn anthropic_request_reads_system_tools_and_tool_results() {
        let body = r#"{"model":"claude-x","max_tokens":10,"stream":true,
            "system":[{"type":"text","text":"You are X."}],
            "tools":[{"name":"Bash","description":"run"}],
            "messages":[{"role":"user","content":"do it"},
              {"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"ls"}}]},
              {"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":[{"type":"text","text":"a.txt"}],"is_error":true}]}]}"#;
        let api = detect_api("/v1/messages", serde_json::from_str(body).ok().as_ref());
        assert_eq!(api, ApiKind::AnthropicMessages);
        let (conversation, facts) = parse_request(api, "/v1/messages", body);
        assert_eq!(facts.model.as_deref(), Some("claude-x"));
        assert!(facts.stream);
        assert_eq!(facts.system_text, "You are X.");
        assert_eq!(facts.first_user_text, "do it");
        assert_eq!(facts.last_user_text, "do it");
        assert_eq!(facts.tool_result_ids, vec!["toolu_1".to_string()]);
        assert_eq!(conversation.tools[0].name, "Bash");
        let result = &conversation.messages[2].blocks[0];
        assert!(result.is_error);
        assert_eq!(result.text.as_deref(), Some("a.txt"));
        assert_eq!(conversation.params["max_tokens"], 10);
        assert!(conversation.params.get("messages").is_none());
    }

    #[test]
    fn responses_stream_and_websocket_frames_parse_alike() {
        let events = [
            r#"{"type":"response.created","response":{"id":"resp_1","model":"gpt-x"}}"#,
            r#"{"type":"response.output_item.done","item":{"type":"function_call","call_id":"call_1","name":"shell","arguments":"{\"cmd\":\"ls\"}"}}"#,
            r#"{"type":"response.completed","response":{"id":"resp_1","status":"completed","usage":{"input_tokens":5,"output_tokens":2,"input_tokens_details":{"cached_tokens":3},"output_tokens_details":{"reasoning_tokens":1}}}}"#,
        ];
        let sse: String = events.iter().map(|event| format!("data: {event}\n\n")).collect();
        let frames: String = events.iter().map(|event| format!("{event}\n")).collect();
        for body in [sse, frames] {
            let parsed = parse_response(ApiKind::OpenaiResponses, &body);
            assert_eq!(parsed.response_id.as_deref(), Some("resp_1"));
            assert_eq!(tool_calls(&parsed)[0].id, "call_1");
            assert_eq!(parsed.usage.cache_read_tokens, Some(3));
            assert_eq!(parsed.usage.reasoning_tokens, Some(1));
            assert_eq!(parsed.stop_reason.as_deref(), Some("completed"));
        }
    }

    #[test]
    fn responses_request_reads_previous_response_and_function_outputs() {
        let body = r#"{"type":"response.create","response":{"model":"gpt-x","instructions":"be brief",
            "previous_response_id":"resp_0",
            "input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]},
                     {"type":"function_call_output","call_id":"call_1","output":"ok"}]}}"#;
        let api = detect_api("/v1/responses", None);
        let (conversation, facts) = parse_request(api, "/v1/responses", body);
        assert_eq!(facts.previous_response_id.as_deref(), Some("resp_0"));
        assert_eq!(facts.system_text, "be brief");
        assert_eq!(facts.first_user_text, "hi");
        assert_eq!(facts.tool_result_ids, vec!["call_1".to_string()]);
        assert_eq!(conversation.messages.len(), 2);
    }

    #[test]
    fn chat_stream_joins_content_and_tool_call_arguments() {
        let body = concat!(
            "data: {\"id\":\"c1\",\"model\":\"m\",\"choices\":[{\"delta\":{\"content\":\"He\"}}]}\n\n",
            "data: {\"id\":\"c1\",\"choices\":[{\"delta\":{\"content\":\"y\",\"tool_calls\":[{\"index\":0,\"id\":\"call_9\",\"function\":{\"name\":\"f\",\"arguments\":\"{\\\"a\\\"\"}}]}}]}\n\n",
            "data: {\"id\":\"c1\",\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\":1}\"}}]},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":4}}\n\n",
            "data: [DONE]\n\n",
        );
        let parsed = parse_response(ApiKind::OpenaiChat, body);
        assert_eq!(parsed.blocks[0].text.as_deref(), Some("Hey"));
        assert_eq!(parsed.blocks[1].input.as_deref(), Some("{\"a\":1}"));
        assert_eq!(parsed.stop_reason.as_deref(), Some("tool_calls"));
        assert_eq!(parsed.usage.output_tokens, Some(4));
    }

    #[test]
    fn chat_request_moves_system_messages_and_reads_tool_messages() {
        let body = r#"{"model":"m","messages":[{"role":"system","content":"sys"},{"role":"user","content":"q"},
            {"role":"assistant","content":null,"tool_calls":[{"id":"call_1","function":{"name":"f","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"call_1","content":"r"}]}"#;
        let api = detect_api("/v1/chat/completions", None);
        let (conversation, facts) = parse_request(api, "/v1/chat/completions", body);
        assert_eq!(facts.system_text, "sys");
        assert_eq!(conversation.messages.len(), 3);
        assert_eq!(facts.tool_result_ids, vec!["call_1".to_string()]);
    }

    #[test]
    fn gemini_request_and_stream() {
        let request = r#"{"systemInstruction":{"parts":[{"text":"sys"}]},"contents":[{"role":"user","parts":[{"text":"q"}]}],
            "tools":[{"functionDeclarations":[{"name":"f","description":"d"}]}]}"#;
        let path = "/v1beta/models/gemini-x:streamGenerateContent?alt=sse";
        let api = detect_api(path, None);
        assert_eq!(api, ApiKind::Gemini);
        let (conversation, facts) = parse_request(api, path, request);
        assert_eq!(facts.model.as_deref(), Some("gemini-x"));
        assert!(facts.stream);
        assert_eq!(conversation.tools[0].name, "f");
        let body = concat!(
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"a\"}]}}]}\n\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"b\"},{\"functionCall\":{\"name\":\"f\",\"args\":{}}}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":2,\"candidatesTokenCount\":3}}\n\n",
        );
        let parsed = parse_response(api, body);
        assert_eq!(parsed.blocks[0].text.as_deref(), Some("ab"));
        assert_eq!(parsed.blocks[1].kind, BlockKind::ToolUse);
        assert_eq!(parsed.usage.output_tokens, Some(3));
    }

    #[test]
    fn errors_and_unparsable_bodies_are_reported_not_dropped() {
        let parsed = parse_response(
            ApiKind::AnthropicMessages,
            r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
        );
        assert_eq!(parsed.error.as_deref(), Some("Overloaded"));
        let parsed = parse_response(ApiKind::AnthropicMessages, "<html>bad gateway</html>");
        assert!(parsed.parse_error.is_some());
        let (conversation, _) = parse_request(ApiKind::AnthropicMessages, "/v1/messages", "{oops");
        assert!(conversation.parse_error.is_some());
    }
}
