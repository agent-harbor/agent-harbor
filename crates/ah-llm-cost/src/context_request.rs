// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A captured LLM request read as the context breakdown needs it
//! (`specs/LLM-Request-Capture.md` LRC-AREQ4): the prompt's system prompt, its
//! tool definitions and its conversation, in one shape for every provider
//! dialect.
//!
//! The breakdown and the per-agent extractors ([`crate::context_files`]) do
//! not care whether a tool call was an Anthropic `tool_use` block, an OpenAI
//! Responses `function_call` item or a Chat Completions `tool_calls` entry;
//! [`RequestSections::from_request`] reads each into [`Item`]s, pairing calls
//! with their results by id and numbering the conversation turns (a turn is
//! one user message, one-based, as the REST contract's `largestItems[].turn`).
//!
//! Wire formats:
//! - Anthropic Messages: <https://docs.anthropic.com/en/api/messages>
//! - OpenAI Responses: <https://platform.openai.com/docs/api-reference/responses/create>
//! - OpenAI Chat Completions: <https://platform.openai.com/docs/api-reference/chat/create>
//! - Gemini `generateContent`: <https://ai.google.dev/api/generate-content>
//!
//! Nothing here keeps request text beyond the value it is given; the caller
//! decides how long the body lives (the proxy's in-memory body store).

use serde_json::Value;

use crate::usage::UsageDialect;

/// Who wrote a [`ItemKind::Text`] item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The user (or the harness speaking as the user: reminders, injected
    /// file contents, environment blocks).
    User,
    /// The model.
    Assistant,
}

/// An image or document the conversation carries (it has no path and no text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    /// The media type (`image/png`, `application/pdf`), `image/*` or
    /// `application/octet-stream` when the request names none.
    pub media_type: String,
    /// The size of the attachment's payload as carried (base64 text length for
    /// inline data, the URL's length for a reference).
    pub payload_bytes: usize,
    /// The pixel dimensions when the payload is a PNG whose header was read.
    pub dimensions: Option<(u32, u32)>,
}

/// What one conversation item is.
#[derive(Debug, Clone, PartialEq)]
pub enum ItemKind {
    /// Text of the conversation.
    Text {
        /// Who wrote it.
        role: Role,
        /// The text.
        text: String,
    },
    /// A call of a tool by the model.
    ToolCall {
        /// The provider's id of the call (`tool_use_id`, `call_id`).
        id: String,
        /// The tool's name.
        name: String,
        /// The call's arguments as a JSON value (a string value when the
        /// provider sent arguments that were not JSON).
        input: Value,
        /// The arguments as the request carried them, for counting.
        raw: String,
    },
    /// The result of a tool call.
    ToolResult {
        /// The id of the call it answers.
        call_id: String,
        /// The result's text (its text parts joined by newlines).
        text: String,
        /// Whether the agent marked the result an error (`is_error`).
        is_error: bool,
    },
    /// An image or a document, in a user message or inside a tool result.
    Attachment(Attachment),
}

/// One item of the conversation, with the turn it belongs to.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// The one-based index of the user message the item follows or is.
    pub turn: u32,
    /// What it is.
    pub kind: ItemKind,
}

/// One tool definition of the request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolDef {
    /// The tool's name as the model calls it.
    pub name: String,
    /// The definition's JSON text, which is what the prompt carries.
    pub text: String,
}

/// A request read into the sections the breakdown partitions.
#[derive(Debug, Clone, PartialEq)]
pub struct RequestSections {
    /// The dialect it was read as.
    pub dialect: UsageDialect,
    /// The system prompt's texts (system, developer and instruction fields).
    pub system: Vec<String>,
    /// The tool definitions.
    pub tools: Vec<ToolDef>,
    /// The conversation, in order.
    pub items: Vec<Item>,
}

/// Why a body could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RequestError {
    /// The body is not JSON.
    #[error("the request body is not JSON")]
    NotJson,
    /// The body is JSON, but no known dialect's conversation is in it.
    #[error("the request body is not a request of a known provider dialect")]
    UnknownDialect,
}

/// The dialect of a request body whose path did not name one: by the field
/// that holds its conversation.
fn sniff(root: &Value) -> Option<UsageDialect> {
    if root.get("input").is_some_and(|input| input.is_array() || input.is_string()) {
        return Some(UsageDialect::OpenAiResponses);
    }
    let gemini = root.get("request").filter(|inner| inner.get("contents").is_some());
    if root.get("contents").is_some() || gemini.is_some() {
        return Some(UsageDialect::GeminiGenerateContent);
    }
    if root.get("messages").is_some_and(Value::is_array) {
        let chat_tools = root
            .get("tools")
            .and_then(Value::as_array)
            .is_some_and(|tools| tools.iter().any(|tool| tool.get("function").is_some()));
        let chat_messages =
            root.get("messages").and_then(Value::as_array).is_some_and(|messages| {
                messages.iter().any(|m| {
                    m.get("role").and_then(Value::as_str) == Some("tool")
                        || m.get("tool_calls").is_some()
                })
            });
        let anthropic_system = root.get("system").is_some();
        return Some(if (chat_tools || chat_messages) && !anthropic_system {
            UsageDialect::OpenAiChatCompletions
        } else if anthropic_system || root.get("max_tokens").is_some() {
            UsageDialect::AnthropicMessages
        } else {
            UsageDialect::OpenAiChatCompletions
        });
    }
    None
}

/// The text of a JSON value that is a string, or a block array's `text`
/// fields joined by newlines.
fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| match part {
                Value::String(text) => Some(text.as_str()),
                other => other.get("text").and_then(Value::as_str),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The width and height of a PNG from its base64 payload, read off the
/// 24-byte header (signature, then the `IHDR` chunk): [PNG §11.2.2](
/// https://www.w3.org/TR/png-3/#11IHDR).
fn png_dimensions(base64_payload: &str) -> Option<(u32, u32)> {
    // 32 base64 characters decode to 24 bytes.
    let head: String = base64_payload.chars().take(32).collect();
    let bytes = decode_base64(&head)?;
    if bytes.len() < 24 || bytes[..8] != [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    Some((width, height))
}

/// A minimal standard-alphabet base64 decoder for the few bytes of a header
/// (padding optional).
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0;
    for c in text.bytes().filter(|c| *c != b'=') {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

/// The attachment of an Anthropic `image`/`document` block or an OpenAI/Gemini
/// image part, when `part` is one.
fn attachment_of(part: &Value) -> Option<Attachment> {
    let kind = part.get("type").and_then(Value::as_str).unwrap_or_default();
    match kind {
        "image" | "document" => {
            let source = part.get("source")?;
            let data = source.get("data").and_then(Value::as_str);
            let media_type = source
                .get("media_type")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if kind == "image" {
                        "image/*"
                    } else {
                        "application/octet-stream"
                    }
                    .to_string()
                });
            let payload_bytes = data
                .map(str::len)
                .or_else(|| source.get("url").and_then(Value::as_str).map(str::len))
                .unwrap_or(0);
            Some(Attachment {
                dimensions: data.filter(|_| media_type == "image/png").and_then(png_dimensions),
                media_type,
                payload_bytes,
            })
        }
        "input_image" | "image_url" => {
            let url = part
                .get("image_url")
                .and_then(|v| v.get("url").and_then(Value::as_str).or_else(|| v.as_str()))
                .unwrap_or_default();
            let (media_type, payload) =
                match url.strip_prefix("data:").and_then(|d| d.split_once(";base64,")) {
                    Some((media_type, payload)) => (media_type.to_string(), Some(payload)),
                    None => ("image/*".to_string(), None),
                };
            Some(Attachment {
                dimensions: payload.filter(|_| media_type == "image/png").and_then(png_dimensions),
                media_type,
                payload_bytes: url.len(),
            })
        }
        _ => None,
    }
}

/// Builds the item list, numbering turns.
struct Builder {
    items: Vec<Item>,
    turn: u32,
}

impl Builder {
    fn new() -> Self {
        Self {
            items: Vec::new(),
            turn: 0,
        }
    }

    /// A user message starts a turn.
    fn start_turn(&mut self) {
        self.turn += 1;
    }

    fn push(&mut self, kind: ItemKind) {
        // Anything before the first user message belongs to turn 1.
        self.items.push(Item {
            turn: self.turn.max(1),
            kind,
        });
    }

    fn text(&mut self, role: Role, text: String) {
        self.push(ItemKind::Text { role, text });
    }
}

fn anthropic(root: &Value) -> (Vec<String>, Vec<ToolDef>, Vec<Item>) {
    let system = match root.get("system") {
        Some(Value::String(text)) => vec![text.clone()],
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str).map(str::to_string))
            .collect(),
        _ => Vec::new(),
    };
    let tools = tool_defs(root.get("tools"), |tool| {
        tool.get("name").and_then(Value::as_str).map(str::to_string)
    });
    let mut builder = Builder::new();
    for message in root.get("messages").and_then(Value::as_array).into_iter().flatten() {
        let role = match message.get("role").and_then(Value::as_str) {
            Some("assistant") => Role::Assistant,
            _ => Role::User,
        };
        let content = message.get("content");
        let blocks: Vec<&Value> = match content {
            Some(Value::Array(blocks)) => blocks.iter().collect(),
            _ => Vec::new(),
        };
        // A user message that carries tool results is the harness handing
        // back the previous turn's results (with reminders it appends as
        // text blocks): it is not a new user turn.
        let carries_results = role == Role::User
            && blocks.iter().any(|block| {
                matches!(
                    block.get("type").and_then(Value::as_str),
                    Some("tool_result" | "web_search_tool_result" | "mcp_tool_result")
                )
            });
        if role == Role::User && !carries_results {
            builder.start_turn();
        }
        if let Some(Value::String(text)) = content {
            builder.text(role, text.clone());
            continue;
        }
        for block in blocks {
            match block.get("type").and_then(Value::as_str).unwrap_or_default() {
                "text" => builder.text(role, text_of(&block["text"])),
                "tool_use" | "server_tool_use" | "mcp_tool_use" => {
                    let input = block.get("input").cloned().unwrap_or(Value::Null);
                    builder.push(ItemKind::ToolCall {
                        id: str_field(block, "id"),
                        name: str_field(block, "name"),
                        raw: input.to_string(),
                        input,
                    });
                }
                "tool_result" | "web_search_tool_result" | "mcp_tool_result" => {
                    let inner = block.get("content");
                    builder.push(ItemKind::ToolResult {
                        call_id: str_field(block, "tool_use_id"),
                        text: inner.map(text_of).unwrap_or_default(),
                        is_error: block.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                    });
                    for part in inner.and_then(Value::as_array).into_iter().flatten() {
                        if let Some(attachment) = attachment_of(part) {
                            builder.push(ItemKind::Attachment(attachment));
                        }
                    }
                }
                "image" | "document" => {
                    if let Some(attachment) = attachment_of(block) {
                        builder.push(ItemKind::Attachment(attachment));
                    }
                }
                // Thinking blocks are counted as the assistant's text; their
                // signature is opaque.
                "thinking" => builder.text(role, text_of(&block["thinking"])),
                "redacted_thinking" | "" => {}
                _ => builder.text(role, block.to_string()),
            }
        }
    }
    (system, tools, builder.items)
}

fn str_field(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// The tool definitions of a `tools` array; `name_of` reads a definition's
/// name. A definition that nests tools (a namespace) is flattened so each
/// nested tool is a definition of its own named by its own name.
fn tool_defs(
    tools: Option<&Value>,
    name_of: impl Fn(&Value) -> Option<String> + Copy,
) -> Vec<ToolDef> {
    let mut defs = Vec::new();
    for tool in tools.and_then(Value::as_array).into_iter().flatten() {
        if let Some(nested) = tool.get("tools").and_then(Value::as_array) {
            for inner in nested {
                if let Some(name) = name_of(inner) {
                    defs.push(ToolDef {
                        name,
                        text: inner.to_string(),
                    });
                }
            }
            continue;
        }
        // A definition with no name (a hosted tool such as `web_search`) is
        // named by its type.
        let name =
            name_of(tool).or_else(|| tool.get("type").and_then(Value::as_str).map(str::to_string));
        defs.push(ToolDef {
            name: name.unwrap_or_default(),
            text: tool.to_string(),
        });
    }
    defs
}

fn responses(root: &Value) -> (Vec<String>, Vec<ToolDef>, Vec<Item>) {
    let mut system = Vec::new();
    if let Some(instructions) = root.get("instructions").and_then(Value::as_str) {
        system.push(instructions.to_string());
    }
    let tools = tool_defs(root.get("tools"), |tool| {
        tool.get("name").and_then(Value::as_str).map(str::to_string)
    });
    let mut builder = Builder::new();
    match root.get("input") {
        Some(Value::String(text)) => {
            builder.start_turn();
            builder.text(Role::User, text.clone());
        }
        Some(Value::Array(items)) => {
            for item in items {
                let kind = item.get("type").and_then(Value::as_str).unwrap_or("message");
                match kind {
                    "message" => {
                        let role = item.get("role").and_then(Value::as_str).unwrap_or("user");
                        let content = item.get("content");
                        if matches!(role, "system" | "developer") {
                            let text = content.map(text_of).unwrap_or_default();
                            if !text.is_empty() {
                                system.push(text);
                            }
                            continue;
                        }
                        let role = if role == "assistant" {
                            Role::Assistant
                        } else {
                            Role::User
                        };
                        if role == Role::User {
                            builder.start_turn();
                        }
                        match content {
                            Some(Value::String(text)) => builder.text(role, text.clone()),
                            Some(Value::Array(parts)) => {
                                for part in parts {
                                    if let Some(attachment) = attachment_of(part) {
                                        builder.push(ItemKind::Attachment(attachment));
                                    } else {
                                        builder.text(role, text_of(&part["text"]));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    "function_call" | "custom_tool_call" | "local_shell_call" | "mcp_call" => {
                        let raw = item
                            .get("arguments")
                            .or_else(|| item.get("input"))
                            .or_else(|| item.get("action"))
                            .map(|v| match v {
                                Value::String(text) => text.clone(),
                                other => other.to_string(),
                            })
                            .unwrap_or_default();
                        let input = serde_json::from_str(&raw)
                            .unwrap_or_else(|_| Value::String(raw.clone()));
                        builder.push(ItemKind::ToolCall {
                            id: item
                                .get("call_id")
                                .or_else(|| item.get("id"))
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            name: str_field(item, "name"),
                            input,
                            raw,
                        });
                    }
                    "function_call_output" | "custom_tool_call_output" | "mcp_call_output" => {
                        let output = item.get("output");
                        builder.push(ItemKind::ToolResult {
                            call_id: str_field(item, "call_id"),
                            text: output.map(text_of).unwrap_or_default(),
                            is_error: false,
                        });
                        for part in output.and_then(Value::as_array).into_iter().flatten() {
                            if let Some(attachment) = attachment_of(part) {
                                builder.push(ItemKind::Attachment(attachment));
                            }
                        }
                    }
                    "reasoning" => {
                        let summary = item.get("summary").map(text_of).unwrap_or_default();
                        if !summary.is_empty() {
                            builder.text(Role::Assistant, summary);
                        }
                    }
                    _ => builder.text(Role::Assistant, item.to_string()),
                }
            }
        }
        _ => {}
    }
    (system, tools, builder.items)
}

fn chat(root: &Value) -> (Vec<String>, Vec<ToolDef>, Vec<Item>) {
    let mut system = Vec::new();
    let tools = tool_defs(root.get("tools"), |tool| {
        tool.get("function")
            .and_then(|function| function.get("name"))
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    let mut builder = Builder::new();
    for message in root.get("messages").and_then(Value::as_array).into_iter().flatten() {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("user");
        let content = message.get("content");
        match role {
            "system" | "developer" => {
                let text = content.map(text_of).unwrap_or_default();
                if !text.is_empty() {
                    system.push(text);
                }
            }
            "tool" => builder.push(ItemKind::ToolResult {
                call_id: str_field(message, "tool_call_id"),
                text: content.map(text_of).unwrap_or_default(),
                is_error: false,
            }),
            other => {
                let role = if other == "assistant" {
                    Role::Assistant
                } else {
                    Role::User
                };
                if role == Role::User {
                    builder.start_turn();
                }
                match content {
                    Some(Value::String(text)) if !text.is_empty() => {
                        builder.text(role, text.clone())
                    }
                    Some(Value::Array(parts)) => {
                        for part in parts {
                            if let Some(attachment) = attachment_of(part) {
                                builder.push(ItemKind::Attachment(attachment));
                            } else {
                                builder.text(role, text_of(&part["text"]));
                            }
                        }
                    }
                    _ => {}
                }
                for call in
                    message.get("tool_calls").and_then(Value::as_array).into_iter().flatten()
                {
                    let function = call.get("function").unwrap_or(&Value::Null);
                    let raw = function
                        .get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let input =
                        serde_json::from_str(&raw).unwrap_or_else(|_| Value::String(raw.clone()));
                    builder.push(ItemKind::ToolCall {
                        id: str_field(call, "id"),
                        name: str_field(function, "name"),
                        input,
                        raw,
                    });
                }
            }
        }
    }
    (system, tools, builder.items)
}

fn gemini(root: &Value) -> (Vec<String>, Vec<ToolDef>, Vec<Item>) {
    // Cloud Code's `v1internal` wraps the request in `{"request": ...}`.
    let root = root.get("request").filter(|inner| inner.is_object()).unwrap_or(root);
    let mut system = Vec::new();
    if let Some(instruction) =
        root.get("systemInstruction").or_else(|| root.get("system_instruction"))
    {
        let text = text_of(instruction.get("parts").unwrap_or(instruction));
        if !text.is_empty() {
            system.push(text);
        }
    }
    let mut tools = Vec::new();
    for tool in root.get("tools").and_then(Value::as_array).into_iter().flatten() {
        let declarations = tool
            .get("functionDeclarations")
            .or_else(|| tool.get("function_declarations"))
            .and_then(Value::as_array);
        match declarations {
            Some(declarations) => {
                for declaration in declarations {
                    tools.push(ToolDef {
                        name: str_field(declaration, "name"),
                        text: declaration.to_string(),
                    });
                }
            }
            None => tools.push(ToolDef {
                name: String::new(),
                text: tool.to_string(),
            }),
        }
    }
    let mut builder = Builder::new();
    for content in root.get("contents").and_then(Value::as_array).into_iter().flatten() {
        let role = if content.get("role").and_then(Value::as_str) == Some("model") {
            Role::Assistant
        } else {
            Role::User
        };
        let parts: Vec<&Value> =
            content.get("parts").and_then(Value::as_array).into_iter().flatten().collect();
        let only_responses = role == Role::User
            && !parts.is_empty()
            && parts.iter().all(|part| part.get("functionResponse").is_some());
        if role == Role::User && !only_responses {
            builder.start_turn();
        }
        for part in parts {
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                builder.text(role, text.to_string());
            } else if let Some(call) = part.get("functionCall") {
                let input = call.get("args").cloned().unwrap_or(Value::Null);
                let name = str_field(call, "name");
                builder.push(ItemKind::ToolCall {
                    // Gemini pairs a call with its response by name and order.
                    id: name.clone(),
                    name,
                    raw: input.to_string(),
                    input,
                });
            } else if let Some(response) = part.get("functionResponse") {
                builder.push(ItemKind::ToolResult {
                    call_id: str_field(response, "name"),
                    text: response.get("response").map(Value::to_string).unwrap_or_default(),
                    is_error: false,
                });
            } else if let Some(inline) = part.get("inlineData").or_else(|| part.get("inline_data"))
            {
                let media_type = inline
                    .get("mimeType")
                    .or_else(|| inline.get("mime_type"))
                    .and_then(Value::as_str)
                    .unwrap_or("application/octet-stream")
                    .to_string();
                let data = inline.get("data").and_then(Value::as_str);
                builder.push(ItemKind::Attachment(Attachment {
                    dimensions: data.filter(|_| media_type == "image/png").and_then(png_dimensions),
                    media_type,
                    payload_bytes: data.map(str::len).unwrap_or(0),
                }));
            }
        }
    }
    (system, tools, builder.items)
}

impl RequestSections {
    /// Read `request` as a request of `dialect` (sniffed from the body when
    /// `dialect` is [`UsageDialect::Unknown`]).
    pub fn from_request(dialect: UsageDialect, request: &Value) -> Result<Self, RequestError> {
        let dialect = match dialect {
            UsageDialect::Unknown => sniff(request).ok_or(RequestError::UnknownDialect)?,
            known => known,
        };
        // A body of the dialect's path that holds no conversation (no `messages`,
        // `input` or `contents`) is not a request of that dialect.
        let root = if dialect == UsageDialect::GeminiGenerateContent {
            request.get("request").filter(|inner| inner.is_object()).unwrap_or(request)
        } else {
            request
        };
        let conversation_key = match dialect {
            UsageDialect::OpenAiResponses => "input",
            UsageDialect::GeminiGenerateContent => "contents",
            _ => "messages",
        };
        if root.get(conversation_key).is_none() {
            return Err(RequestError::UnknownDialect);
        }
        let (system, tools, items) = match dialect {
            UsageDialect::AnthropicMessages => anthropic(request),
            UsageDialect::OpenAiResponses => responses(request),
            UsageDialect::OpenAiChatCompletions => chat(request),
            UsageDialect::GeminiGenerateContent => gemini(request),
            UsageDialect::Unknown => return Err(RequestError::UnknownDialect),
        };
        Ok(Self {
            dialect,
            system,
            tools,
            items,
        })
    }

    /// Read a request body.
    pub fn from_body(dialect: UsageDialect, body: &[u8]) -> Result<Self, RequestError> {
        let request: Value = serde_json::from_slice(body).map_err(|_| RequestError::NotJson)?;
        Self::from_request(dialect, &request)
    }
}

impl ItemKind {
    /// The item's text as the prompt carries it, for counting; empty for an
    /// attachment, which is not text.
    pub fn counted_text(&self) -> String {
        match self {
            ItemKind::Text { text, .. } | ItemKind::ToolResult { text, .. } => text.clone(),
            ItemKind::ToolCall { name, raw, .. } => format!("{name} {raw}"),
            ItemKind::Attachment(_) => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn anthropic_calls_pair_with_results_and_user_messages_number_the_turns() {
        let request = json!({
            "system": [{"type": "text", "text": "be brief"}],
            "tools": [{"name": "Read", "input_schema": {}}],
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "hi"}]},
                {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": "a"}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "1\tx"}]},
                {"role": "user", "content": "next"}
            ]
        });
        let sections =
            RequestSections::from_request(UsageDialect::AnthropicMessages, &request).unwrap();
        assert_eq!(sections.system, ["be brief"]);
        assert_eq!(sections.tools[0].name, "Read");
        let turns: Vec<u32> = sections.items.iter().map(|item| item.turn).collect();
        // The tool-result carrier is not a new user turn; "next" is turn 2.
        assert_eq!(turns, [1, 1, 1, 2]);
        assert!(
            matches!(&sections.items[2].kind, ItemKind::ToolResult { call_id, .. } if call_id == "t1")
        );
    }

    #[test]
    fn responses_developer_messages_are_the_system_prompt_and_namespaced_tools_are_flattened() {
        let request = json!({
            "tools": [
                {"type": "function", "name": "exec_command"},
                {"type": "namespace", "name": "multi_agent_v1", "tools": [{"type": "function", "name": "close_agent"}]},
                {"type": "web_search"}
            ],
            "input": [
                {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "dev"}]},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "go"}]},
                {"type": "function_call", "name": "exec_command", "arguments": "{\"cmd\":\"ls\"}", "call_id": "c1"},
                {"type": "function_call_output", "call_id": "c1", "output": "out"}
            ]
        });
        let sections = RequestSections::from_request(UsageDialect::Unknown, &request).unwrap();
        assert_eq!(sections.dialect, UsageDialect::OpenAiResponses);
        assert_eq!(sections.system, ["dev"]);
        let names: Vec<&str> = sections.tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, ["exec_command", "close_agent", "web_search"]);
        assert!(matches!(
            &sections.items[1].kind,
            ItemKind::ToolCall { name, input, .. } if name == "exec_command" && input["cmd"] == "ls"
        ));
    }

    #[test]
    fn chat_tool_calls_and_tool_messages_are_read_and_the_dialect_is_sniffed() {
        let request = json!({
            "messages": [
                {"role": "system", "content": "sys"},
                {"role": "user", "content": "go"},
                {"role": "assistant", "content": "", "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "read", "arguments": "{\"filePath\":\"a\"}"}}]},
                {"role": "tool", "tool_call_id": "c1", "content": "1: x"}
            ],
            "tools": [{"type": "function", "function": {"name": "read"}}]
        });
        let sections = RequestSections::from_request(UsageDialect::Unknown, &request).unwrap();
        assert_eq!(sections.dialect, UsageDialect::OpenAiChatCompletions);
        assert_eq!(sections.system, ["sys"]);
        assert_eq!(sections.tools[0].name, "read");
        assert!(
            matches!(&sections.items[1].kind, ItemKind::ToolCall { input, .. } if input["filePath"] == "a")
        );
        assert!(
            matches!(&sections.items[2].kind, ItemKind::ToolResult { text, .. } if text == "1: x")
        );
    }

    #[test]
    fn gemini_contents_are_read_including_the_cloud_code_wrapper() {
        let request = json!({"request": {
            "systemInstruction": {"parts": [{"text": "sys"}]},
            "tools": [{"functionDeclarations": [{"name": "read_file"}]}],
            "contents": [
                {"role": "user", "parts": [{"text": "go"}]},
                {"role": "model", "parts": [{"functionCall": {"name": "read_file", "args": {"path": "a"}}}]},
                {"role": "user", "parts": [{"functionResponse": {"name": "read_file", "response": {"output": "x"}}}]}
            ]
        }});
        let sections = RequestSections::from_request(UsageDialect::Unknown, &request).unwrap();
        assert_eq!(sections.dialect, UsageDialect::GeminiGenerateContent);
        assert_eq!(sections.system, ["sys"]);
        assert_eq!(sections.tools[0].name, "read_file");
        assert_eq!(sections.items.len(), 3);
        assert_eq!(
            sections.items[2].turn, 1,
            "a function response is not a new turn"
        );
    }

    #[test]
    fn an_unreadable_body_is_refused_by_kind() {
        assert_eq!(
            RequestSections::from_body(UsageDialect::Unknown, b"not json"),
            Err(RequestError::NotJson)
        );
        assert_eq!(
            RequestSections::from_body(UsageDialect::Unknown, b"{\"hello\":1}"),
            Err(RequestError::UnknownDialect)
        );
    }

    #[test]
    fn a_png_attachment_carries_its_dimensions() {
        // 1x1 PNG.
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
        let request = json!({"messages": [{"role": "user", "content": [
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": png}}
        ]}], "system": "s", "max_tokens": 1});
        let sections =
            RequestSections::from_request(UsageDialect::AnthropicMessages, &request).unwrap();
        let ItemKind::Attachment(attachment) = &sections.items[0].kind else {
            panic!("an attachment");
        };
        assert_eq!(attachment.dimensions, Some((1, 1)));
        assert_eq!(attachment.media_type, "image/png");
    }

    /// A Responses `reasoning` item handed back in `input` carries the model's
    /// summary of its reasoning as text: it is read as the assistant's text in
    /// its place in the conversation, as an Anthropic thinking block's text is
    /// (one shape for every provider dialect), so the breakdown counts it in
    /// `messages` (`specs/LLM-Request-Capture.md` LRC-AREQ4, "Parts":
    /// everything else the conversation carries).
    #[test]
    fn a_responses_reasoning_summary_is_read_as_the_assistants_text() {
        let summary = "**Reading the sources**\n\nI'll print src/b.rs before patching beta_2.";
        let request = json!({
            "model": "gpt-5",
            "instructions": "You are a coding agent running in the Codex CLI.",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Inspect the sources and patch beta_2."}]},
                {"type": "reasoning", "summary": [{"type": "summary_text", "text": summary}], "content": null, "encrypted_content": "gAAAAABpQ2lwaGVydGV4dA=="},
                {"type": "function_call", "name": "exec_command", "arguments": "{\"cmd\":\"cat src/b.rs\"}", "call_id": "call_52d24fa5ab7d4744"},
                {"type": "function_call_output", "call_id": "call_52d24fa5ab7d4744", "output": "pub fn beta_2() -> u32 { 6 }\n"}
            ],
            "reasoning": {"summary": "auto"},
            "include": ["reasoning.encrypted_content"],
            "store": false
        });
        let sections =
            RequestSections::from_request(UsageDialect::OpenAiResponses, &request).unwrap();
        assert_eq!(
            sections.items[1],
            Item {
                turn: 1,
                kind: ItemKind::Text {
                    role: Role::Assistant,
                    text: summary.to_string(),
                },
            },
            "the summary follows the user's message, in its turn"
        );
        assert!(matches!(
            &sections.items[2].kind,
            ItemKind::ToolCall { name, .. } if name == "exec_command"
        ));
    }
}
