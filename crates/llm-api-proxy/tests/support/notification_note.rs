// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared support for the Active Proxy response-note tests (Agent Notification
//! Channel M5): `tests/notification_injection.rs` (end to end through the
//! proxy) and `tests/notification_injection_properties.rs` (the boundary
//! property over arbitrary responses and chunkings).
//!
//! Three things live here, so both files judge a response the same way:
//!
//! - a **provider response model** ([`ProviderResponse`]) and its rendering in
//!   each wire format, SSE and JSON, exactly as the provider streams it —
//!   tool input as `input_json_delta` / argument-delta fragments, text in
//!   deltas, the provider's stop reason;
//! - **strict agent-side parsers** for each wire ([`parse`]): they accept only
//!   what the provider's documented grammar allows (a block or item opened
//!   before its deltas, closed before the next opens, indices in order, the
//!   terminal events last), and they reassemble tool input from its fragments
//!   the way an agent harness does, so "the agent still parses the response"
//!   is a falsifiable check rather than a hope;
//! - per-test log files ([`TestLog`]).

use std::io::Write as _;
use std::path::PathBuf;

use serde_json::{Map, Value, json};

/// The id prefix of a note's own output item in the OpenAI Responses wire.
pub const NOTE_ITEM_PREFIX: &str = "msg_agentharbor_note_";

// ---------------------------------------------------------------------------
// Test log (one file per test; path and size printed only on failure)
// ---------------------------------------------------------------------------

/// One log file per test, named after it. Nothing is printed on success; on
/// failure the path and size are.
pub struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("llm-api-proxy-notification-injection-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or_default();
        let path = dir.join(format!("{name}-{}-{unique}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    pub fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write the test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// The provider response model
// ---------------------------------------------------------------------------

/// The wire formats under test, mirroring the proxy's `NoteWire`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wire {
    Anthropic,
    Chat,
    Responses,
    Gemini,
}

impl Wire {
    pub const ALL: [Wire; 4] = [Wire::Anthropic, Wire::Chat, Wire::Responses, Wire::Gemini];

    /// The request path an agent uses (Gemini names streaming in the path).
    pub fn path(self, stream: bool) -> &'static str {
        match (self, stream) {
            (Wire::Anthropic, _) => "/v1/messages",
            (Wire::Chat, _) => "/v1/chat/completions",
            (Wire::Responses, _) => "/v1/responses",
            (Wire::Gemini, true) => "/v1beta/models/gemini-test:streamGenerateContent?alt=sse",
            (Wire::Gemini, false) => "/v1beta/models/gemini-test:generateContent",
        }
    }
}

/// One item the model produced.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Text(String),
    Tool {
        id: String,
        name: String,
        input: Value,
    },
}

/// How the model's response ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// A natural end (`end_turn`, `stop`, `completed`).
    Natural,
    /// A tool call ends the turn (`tool_use`, `tool_calls`).
    ToolCall,
    /// Cut off by the output limit (`max_tokens`, `length`, `incomplete`):
    /// the client may continue, so no note goes on it.
    Truncated,
}

/// A provider response, and how its stream is cut into deltas.
#[derive(Debug, Clone)]
pub struct ProviderResponse {
    pub items: Vec<Item>,
    pub ending: Ending,
    /// Delta sizes, cycled, for cutting text and tool input into fragments.
    pub delta_sizes: Vec<usize>,
    /// Chat Completions only: the last content delta rides on the
    /// `finish_reason` chunk, so the boundary would sit inside the text.
    pub finish_carries_delta: bool,
    /// The stream uses CRLF line endings.
    pub crlf: bool,
    /// Gemini only: the response is wrapped in the Code Assist envelope
    /// (`{"response": …}`), as Gemini CLI receives it under a Google login.
    pub gemini_wrapped: bool,
}

impl ProviderResponse {
    /// A plain response: `items`, ending as they imply, `\n` line endings.
    pub fn simple(items: Vec<Item>) -> Self {
        let ending = if items.iter().any(|item| matches!(item, Item::Tool { .. })) {
            Ending::ToolCall
        } else {
            Ending::Natural
        };
        Self {
            items,
            ending,
            delta_sizes: vec![5, 3, 11],
            finish_carries_delta: false,
            crlf: false,
            gemini_wrapped: false,
        }
    }

    /// Whether the proxy should find a boundary in this response.
    pub fn expects_note(&self, wire: Wire, stream: bool) -> bool {
        if self.ending == Ending::Truncated {
            return false;
        }
        !(wire == Wire::Chat && stream && self.finish_chunk_carries_content())
    }

    /// Chat Completions SSE: whether the `finish_reason` chunk also carries
    /// the last content delta — when asked to, and when model text (not a
    /// tool call) is the last thing streamed.
    fn finish_chunk_carries_content(&self) -> bool {
        let last_text = self
            .items
            .iter()
            .rposition(|item| matches!(item, Item::Text(text) if !text.is_empty()));
        let last_tool = self.items.iter().rposition(|item| matches!(item, Item::Tool { .. }));
        self.finish_carries_delta
            && match (last_text, last_tool) {
                (Some(text), Some(tool)) => text > tool,
                (Some(_), None) => true,
                (None, _) => false,
            }
    }

    /// All text items joined: the Chat Completions `content`.
    pub fn text(&self) -> String {
        self.items
            .iter()
            .filter_map(|item| match item {
                Item::Text(text) => Some(text.as_str()),
                Item::Tool { .. } => None,
            })
            .collect()
    }

    fn tools(&self) -> impl Iterator<Item = (&String, &String, &Value)> {
        self.items.iter().filter_map(|item| match item {
            Item::Tool { id, name, input } => Some((id, name, input)),
            Item::Text(_) => None,
        })
    }

    /// `text` cut into fragments by [`Self::delta_sizes`] (at least one, on
    /// character boundaries).
    fn fragments(&self, text: &str) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        if chars.is_empty() {
            return vec![String::new()];
        }
        let mut fragments = Vec::new();
        let mut at = 0;
        let mut sizes = self.delta_sizes.iter().cycle();
        while at < chars.len() {
            let size = (*sizes.next().unwrap_or(&4)).max(1);
            let end = (at + size).min(chars.len());
            fragments.push(chars[at..end].iter().collect());
            at = end;
        }
        fragments
    }

    fn eol(&self) -> &'static str {
        if self.crlf { "\r\n" } else { "\n" }
    }

    fn sse_event(&self, out: &mut String, name: Option<&str>, data: &Value) {
        let eol = self.eol();
        if let Some(name) = name {
            out.push_str(&format!("event: {name}{eol}"));
        }
        out.push_str(&format!("data: {data}{eol}{eol}"));
    }
}

/// The response body the provider sends for `response` in `wire`.
pub fn render(wire: Wire, stream: bool, response: &ProviderResponse) -> Vec<u8> {
    match (wire, stream) {
        (Wire::Anthropic, true) => anthropic_sse(response),
        (Wire::Anthropic, false) => anthropic_json(response).to_string().into_bytes(),
        (Wire::Chat, true) => chat_sse(response),
        (Wire::Chat, false) => chat_json(response).to_string().into_bytes(),
        (Wire::Responses, true) => responses_sse(response),
        (Wire::Responses, false) => responses_json(response).to_string().into_bytes(),
        (Wire::Gemini, true) => gemini_sse(response),
        (Wire::Gemini, false) => gemini_json(response).to_string().into_bytes(),
    }
}

fn gemini_finish(response: &ProviderResponse) -> &'static str {
    if response.ending == Ending::Truncated {
        "MAX_TOKENS"
    } else {
        "STOP"
    }
}

/// The parts of a Gemini response, chunk by chunk: each text fragment its
/// own part, each function call whole (Gemini streams a call in one part).
fn gemini_chunks(response: &ProviderResponse) -> Vec<Vec<Value>> {
    let mut chunks = Vec::new();
    for item in &response.items {
        match item {
            Item::Text(text) => {
                for fragment in response.fragments(text) {
                    chunks.push(vec![json!({"text": fragment})]);
                }
            }
            Item::Tool { id, name, input } => chunks.push(vec![
                json!({"functionCall": {"id": id, "name": name, "args": input}}),
            ]),
        }
    }
    if chunks.is_empty() {
        chunks.push(vec![json!({"text": ""})]);
    }
    chunks
}

fn gemini_envelope(response: &ProviderResponse, inner: Value) -> Value {
    if response.gemini_wrapped {
        json!({"response": inner, "traceId": "trace-provider"})
    } else {
        inner
    }
}

fn gemini_json(response: &ProviderResponse) -> Value {
    let parts: Vec<Value> = gemini_chunks(response).into_iter().flatten().collect();
    gemini_envelope(
        response,
        json!({"candidates": [{"content": {"role": "model", "parts": parts},
                               "finishReason": gemini_finish(response), "index": 0}],
               "usageMetadata": {"promptTokenCount": 12, "candidatesTokenCount": 7},
               "modelVersion": "gemini-test", "responseId": "gem_provider"}),
    )
}

fn gemini_sse(response: &ProviderResponse) -> Vec<u8> {
    let mut out = String::new();
    let chunks = gemini_chunks(response);
    let last = chunks.len() - 1;
    for (index, parts) in chunks.into_iter().enumerate() {
        let mut candidate = json!({"content": {"role": "model", "parts": parts}, "index": 0});
        let mut chunk = json!({"modelVersion": "gemini-test", "responseId": "gem_provider"});
        if index == last {
            candidate["finishReason"] = json!(gemini_finish(response));
            chunk["usageMetadata"] = json!({"promptTokenCount": 12, "candidatesTokenCount": 7});
        }
        chunk["candidates"] = json!([candidate]);
        response.sse_event(&mut out, None, &gemini_envelope(response, chunk));
    }
    out.into_bytes()
}

fn anthropic_stop(response: &ProviderResponse) -> &'static str {
    match response.ending {
        Ending::Natural => "end_turn",
        Ending::ToolCall => "tool_use",
        Ending::Truncated => "max_tokens",
    }
}

fn anthropic_json(response: &ProviderResponse) -> Value {
    let content: Vec<Value> = response
        .items
        .iter()
        .map(|item| match item {
            Item::Text(text) => json!({"type": "text", "text": text}),
            Item::Tool { id, name, input } => {
                json!({"type": "tool_use", "id": id, "name": name, "input": input})
            }
        })
        .collect();
    json!({"id": "msg_provider", "type": "message", "role": "assistant", "model": "claude-test",
           "content": content, "stop_reason": anthropic_stop(response), "stop_sequence": null,
           "usage": {"input_tokens": 12, "output_tokens": 7}})
}

fn anthropic_sse(response: &ProviderResponse) -> Vec<u8> {
    let mut out = String::new();
    let event = |out: &mut String, data: Value| {
        let name = data["type"].as_str().unwrap_or_default().to_string();
        response.sse_event(out, Some(&name), &data);
    };
    event(
        &mut out,
        json!({"type": "message_start", "message": {"id": "msg_provider", "type": "message",
               "role": "assistant", "model": "claude-test", "content": [], "stop_reason": null,
               "stop_sequence": null, "usage": {"input_tokens": 12, "output_tokens": 1}}}),
    );
    event(&mut out, json!({"type": "ping"}));
    for (index, item) in response.items.iter().enumerate() {
        match item {
            Item::Text(text) => {
                event(
                    &mut out,
                    json!({"type": "content_block_start", "index": index,
                           "content_block": {"type": "text", "text": ""}}),
                );
                for fragment in response.fragments(text) {
                    event(
                        &mut out,
                        json!({"type": "content_block_delta", "index": index,
                               "delta": {"type": "text_delta", "text": fragment}}),
                    );
                }
            }
            Item::Tool { id, name, input } => {
                event(
                    &mut out,
                    json!({"type": "content_block_start", "index": index,
                           "content_block": {"type": "tool_use", "id": id, "name": name,
                                             "input": {}}}),
                );
                for fragment in response.fragments(&input.to_string()) {
                    event(
                        &mut out,
                        json!({"type": "content_block_delta", "index": index,
                               "delta": {"type": "input_json_delta", "partial_json": fragment}}),
                    );
                }
            }
        }
        event(
            &mut out,
            json!({"type": "content_block_stop", "index": index}),
        );
    }
    event(
        &mut out,
        json!({"type": "message_delta", "delta": {"stop_reason": anthropic_stop(response),
               "stop_sequence": null}, "usage": {"output_tokens": 7}}),
    );
    event(&mut out, json!({"type": "message_stop"}));
    out.into_bytes()
}

fn chat_finish(response: &ProviderResponse) -> &'static str {
    match response.ending {
        Ending::Natural => "stop",
        Ending::ToolCall => "tool_calls",
        Ending::Truncated => "length",
    }
}

fn chat_tool_calls(response: &ProviderResponse) -> Vec<Value> {
    response
        .tools()
        .map(|(id, name, input)| {
            json!({"id": id, "type": "function",
                   "function": {"name": name, "arguments": input.to_string()}})
        })
        .collect()
}

fn chat_json(response: &ProviderResponse) -> Value {
    let text = response.text();
    let mut message = json!({"role": "assistant",
                             "content": if text.is_empty() { Value::Null } else { Value::String(text) }});
    let calls = chat_tool_calls(response);
    if !calls.is_empty() {
        message["tool_calls"] = Value::Array(calls);
    }
    json!({"id": "chatcmpl-provider", "object": "chat.completion", "created": 1_760_000_000,
           "model": "gpt-test", "choices": [{"index": 0, "message": message,
           "finish_reason": chat_finish(response)}],
           "usage": {"prompt_tokens": 12, "completion_tokens": 7, "total_tokens": 19}})
}

fn chat_sse(response: &ProviderResponse) -> Vec<u8> {
    let mut out = String::new();
    let chunk = |choices: Value| {
        json!({"id": "chatcmpl-provider", "object": "chat.completion.chunk",
               "created": 1_760_000_000, "model": "gpt-test", "choices": choices})
    };
    response.sse_event(
        &mut out,
        None,
        &chunk(
            json!([{"index": 0, "delta": {"role": "assistant", "content": ""},
                       "finish_reason": null}]),
        ),
    );
    let mut deferred: Option<String> = None;
    let mut tool_index = 0;
    for item in &response.items {
        match item {
            Item::Text(text) if !text.is_empty() => {
                for fragment in response.fragments(text) {
                    if let Some(previous) = deferred.replace(fragment) {
                        response.sse_event(
                            &mut out,
                            None,
                            &chunk(json!([{"index": 0, "delta": {"content": previous},
                                           "finish_reason": null}])),
                        );
                    }
                }
            }
            Item::Text(_) => {}
            Item::Tool { id, name, input } => {
                if let Some(previous) = deferred.take() {
                    response.sse_event(
                        &mut out,
                        None,
                        &chunk(json!([{"index": 0, "delta": {"content": previous},
                                       "finish_reason": null}])),
                    );
                }
                response.sse_event(
                    &mut out,
                    None,
                    &chunk(
                        json!([{"index": 0, "delta": {"tool_calls": [{"index": tool_index,
                        "id": id, "type": "function",
                        "function": {"name": name, "arguments": ""}}]},
                        "finish_reason": null}]),
                    ),
                );
                for fragment in response.fragments(&input.to_string()) {
                    response.sse_event(
                        &mut out,
                        None,
                        &chunk(
                            json!([{"index": 0, "delta": {"tool_calls": [{"index": tool_index,
                            "function": {"arguments": fragment}}]}, "finish_reason": null}]),
                        ),
                    );
                }
                tool_index += 1;
            }
        }
    }
    let finish = chat_finish(response);
    match deferred {
        Some(last) if response.finish_carries_delta => response.sse_event(
            &mut out,
            None,
            &chunk(json!([{"index": 0, "delta": {"content": last}, "finish_reason": finish}])),
        ),
        Some(last) => {
            response.sse_event(
                &mut out,
                None,
                &chunk(json!([{"index": 0, "delta": {"content": last}, "finish_reason": null}])),
            );
            response.sse_event(
                &mut out,
                None,
                &chunk(json!([{"index": 0, "delta": {}, "finish_reason": finish}])),
            );
        }
        None => response.sse_event(
            &mut out,
            None,
            &chunk(json!([{"index": 0, "delta": {}, "finish_reason": finish}])),
        ),
    }
    // `stream_options.include_usage`: a usage-only chunk after the finish.
    response.sse_event(
        &mut out,
        None,
        &json!({"id": "chatcmpl-provider", "object": "chat.completion.chunk",
                "created": 1_760_000_000, "model": "gpt-test", "choices": [],
                "usage": {"prompt_tokens": 12, "completion_tokens": 7, "total_tokens": 19}}),
    );
    let eol = response.eol();
    out.push_str(&format!("data: [DONE]{eol}{eol}"));
    out.into_bytes()
}

fn responses_items(response: &ProviderResponse) -> Vec<Value> {
    response
        .items
        .iter()
        .enumerate()
        .map(|(index, item)| match item {
            Item::Text(text) => json!({"id": format!("msg_provider_{index}"), "type": "message",
                "status": "completed", "role": "assistant",
                "content": [{"type": "output_text", "text": text, "annotations": []}]}),
            Item::Tool { id, name, input } => json!({"id": format!("fc_provider_{index}"),
                "type": "function_call", "status": "completed", "call_id": id, "name": name,
                "arguments": input.to_string()}),
        })
        .collect()
}

fn responses_json(response: &ProviderResponse) -> Value {
    let status = if response.ending == Ending::Truncated {
        "incomplete"
    } else {
        "completed"
    };
    json!({"id": "resp_provider", "object": "response", "status": status, "model": "gpt-test",
           "output": responses_items(response),
           "usage": {"input_tokens": 12, "output_tokens": 7, "total_tokens": 19}})
}

fn responses_sse(response: &ProviderResponse) -> Vec<u8> {
    let mut out = String::new();
    let mut sequence = 0u64;
    let mut event = |out: &mut String, mut data: Value| {
        data["sequence_number"] = json!(sequence);
        sequence += 1;
        let name = data["type"].as_str().unwrap_or_default().to_string();
        response.sse_event(out, Some(&name), &data);
    };
    event(
        &mut out,
        json!({"type": "response.created", "response": {"id": "resp_provider",
               "object": "response", "status": "in_progress", "output": []}}),
    );
    let items = responses_items(response);
    for (index, (item, done)) in response.items.iter().zip(&items).enumerate() {
        let item_id = done["id"].clone();
        match item {
            Item::Text(text) => {
                event(
                    &mut out,
                    json!({"type": "response.output_item.added", "output_index": index,
                           "item": {"id": item_id, "type": "message", "status": "in_progress",
                                    "role": "assistant", "content": []}}),
                );
                event(
                    &mut out,
                    json!({"type": "response.content_part.added", "item_id": item_id,
                           "output_index": index, "content_index": 0,
                           "part": {"type": "output_text", "text": "", "annotations": []}}),
                );
                for fragment in response.fragments(text) {
                    event(
                        &mut out,
                        json!({"type": "response.output_text.delta", "item_id": item_id,
                               "output_index": index, "content_index": 0, "delta": fragment}),
                    );
                }
                event(
                    &mut out,
                    json!({"type": "response.output_text.done", "item_id": item_id,
                           "output_index": index, "content_index": 0, "text": text}),
                );
                event(
                    &mut out,
                    json!({"type": "response.content_part.done", "item_id": item_id,
                           "output_index": index, "content_index": 0,
                           "part": {"type": "output_text", "text": text, "annotations": []}}),
                );
            }
            Item::Tool { id, name, input } => {
                event(
                    &mut out,
                    json!({"type": "response.output_item.added", "output_index": index,
                           "item": {"id": item_id, "type": "function_call",
                                    "status": "in_progress", "call_id": id, "name": name,
                                    "arguments": ""}}),
                );
                for fragment in response.fragments(&input.to_string()) {
                    event(
                        &mut out,
                        json!({"type": "response.function_call_arguments.delta",
                               "item_id": item_id, "output_index": index, "delta": fragment}),
                    );
                }
                event(
                    &mut out,
                    json!({"type": "response.function_call_arguments.done", "item_id": item_id,
                           "output_index": index, "arguments": input.to_string()}),
                );
            }
        }
        event(
            &mut out,
            json!({"type": "response.output_item.done", "output_index": index, "item": done}),
        );
    }
    let terminal = if response.ending == Ending::Truncated {
        json!({"type": "response.incomplete", "response": {"id": "resp_provider",
               "status": "incomplete", "output": items,
               "incomplete_details": {"reason": "max_output_tokens"}}})
    } else {
        json!({"type": "response.completed", "response": {"id": "resp_provider",
               "status": "completed", "output": items,
               "usage": {"input_tokens": 12, "output_tokens": 7, "total_tokens": 19}}})
    };
    event(&mut out, terminal);
    out.into_bytes()
}

// ---------------------------------------------------------------------------
// Strict agent-side parsers
// ---------------------------------------------------------------------------

/// One item as an agent assembles it.
#[derive(Debug, Clone, PartialEq)]
pub enum Parsed {
    /// Text; `id` is the Responses item id (`None` elsewhere).
    Text { id: Option<String>, text: String },
    /// A tool call with its input reassembled from fragments.
    Tool {
        id: String,
        name: String,
        input: Value,
    },
}

/// An assembled response.
#[derive(Debug, Clone, PartialEq)]
pub struct Assembled {
    pub items: Vec<Parsed>,
    /// The stop reason / finish reason / status.
    pub ending: String,
}

/// Parse `body` as the agent does, or say exactly why the agent could not.
pub fn parse(wire: Wire, stream: bool, body: &[u8]) -> Result<Assembled, String> {
    let text = std::str::from_utf8(body).map_err(|error| format!("not UTF-8: {error}"))?;
    match (wire, stream) {
        (Wire::Anthropic, true) => parse_anthropic_sse(text),
        (Wire::Anthropic, false) => parse_anthropic_json(text),
        (Wire::Chat, true) => parse_chat_sse(text),
        (Wire::Chat, false) => parse_chat_json(text),
        (Wire::Responses, true) => parse_responses_sse(text),
        (Wire::Responses, false) => parse_responses_json(text),
        (Wire::Gemini, true) => parse_gemini_sse(text),
        (Wire::Gemini, false) => parse_gemini_json(text),
    }
}

/// The Gemini response inside a document, unwrapped from the Code Assist
/// envelope when it is in one.
fn gemini_inner(document: &Value) -> Result<&Value, String> {
    if document.get("candidates").is_some() {
        Ok(document)
    } else {
        document
            .get("response")
            .ok_or_else(|| format!("neither candidates nor response: {document}"))
    }
}

/// Collect one Gemini response document's parts and finish reason.
fn gemini_collect(
    document: &Value,
    parts: &mut Vec<Value>,
    finish: &mut Option<String>,
) -> Result<(), String> {
    let response = gemini_inner(document)?;
    if response.get("error").is_some() || document.get("error").is_some() {
        return Err(format!("an error chunk: {document}"));
    }
    let candidates = response["candidates"].as_array().ok_or("no candidates array")?;
    for candidate in candidates {
        if candidate["index"].as_u64().unwrap_or(0) != 0 {
            return Err("a second candidate".into());
        }
        if let Some(chunk_parts) = candidate.pointer("/content/parts").and_then(Value::as_array) {
            if chunk_parts.is_empty() {
                return Err("a chunk with an empty parts array".into());
            }
            parts.extend(chunk_parts.iter().cloned());
        }
        if let Some(reason) = candidate["finishReason"].as_str() {
            *finish = Some(reason.to_string());
        }
    }
    Ok(())
}

/// Parts as Gemini CLI assembles them: adjacent model text parts joined
/// (`geminiChat.ts`, `processStreamResponse`), function calls whole.
fn gemini_items(parts: &[Value]) -> Result<Vec<Parsed>, String> {
    let mut items: Vec<Parsed> = Vec::new();
    for part in parts {
        if let Some(text) = part["text"].as_str() {
            if let Some(Parsed::Text { text: last, .. }) = items.last_mut() {
                last.push_str(text);
            } else {
                items.push(Parsed::Text {
                    id: None,
                    text: text.to_string(),
                });
            }
        } else if let Some(call) = part.get("functionCall") {
            items.push(Parsed::Tool {
                id: str_field(call, "/id")?,
                name: str_field(call, "/name")?,
                input: call["args"].clone(),
            });
        } else {
            return Err(format!("an unknown part {part}"));
        }
    }
    Ok(items)
}

fn parse_gemini_sse(body: &str) -> Result<Assembled, String> {
    let mut parts = Vec::new();
    let mut finish = None;
    for (name, data) in sse_events(body)? {
        if name.is_some() {
            return Err("Gemini events carry no event line".into());
        }
        gemini_collect(&json_of(&data)?, &mut parts, &mut finish)?;
    }
    Ok(Assembled {
        items: gemini_items(&parts)?,
        ending: finish.ok_or("no finishReason")?,
    })
}

fn parse_gemini_json(body: &str) -> Result<Assembled, String> {
    let mut parts = Vec::new();
    let mut finish = None;
    gemini_collect(&json_of(body)?, &mut parts, &mut finish)?;
    Ok(Assembled {
        items: gemini_items(&parts)?,
        ending: finish.ok_or("no finishReason")?,
    })
}

/// The SSE events of `body`: (event name, data JSON or `[DONE]` text). Every
/// event must end with a blank line and carry exactly one `data` line.
fn sse_events(body: &str) -> Result<Vec<(Option<String>, String)>, String> {
    let body = body.replace("\r\n", "\n");
    if !body.is_empty() && !body.ends_with("\n\n") {
        return Err(format!(
            "the stream does not end with a complete event: {:?}",
            &body[body.len().saturating_sub(80)..]
        ));
    }
    let mut events = Vec::new();
    for frame in body.split("\n\n").filter(|frame| !frame.is_empty()) {
        let mut name = None;
        let mut data = None;
        for line in frame.lines() {
            if let Some(value) = line.strip_prefix("event: ") {
                if name.replace(value.to_string()).is_some() {
                    return Err(format!("two event lines in {frame:?}"));
                }
            } else if let Some(value) = line.strip_prefix("data: ") {
                if data.replace(value.to_string()).is_some() {
                    return Err(format!("two data lines in {frame:?}"));
                }
            } else {
                return Err(format!("a line that is neither event nor data: {line:?}"));
            }
        }
        events.push((
            name,
            data.ok_or_else(|| format!("a frame without data: {frame:?}"))?,
        ));
    }
    Ok(events)
}

fn json_of(data: &str) -> Result<Value, String> {
    serde_json::from_str(data).map_err(|error| format!("data is not JSON ({error}): {data}"))
}

fn str_field(value: &Value, pointer: &str) -> Result<String, String> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("missing string {pointer} in {value}"))
}

fn parse_anthropic_sse(body: &str) -> Result<Assembled, String> {
    let mut items: Vec<Parsed> = Vec::new();
    let mut started = false;
    let mut open: Option<(usize, String)> = None;
    let mut ending: Option<String> = None;
    let mut stopped = false;
    for (name, data) in sse_events(body)? {
        if stopped {
            return Err("an event after message_stop".into());
        }
        let data = json_of(&data)?;
        let ty = str_field(&data, "/type")?;
        if name.as_deref() != Some(ty.as_str()) {
            return Err(format!("event {name:?} carries type {ty}"));
        }
        if !started && ty != "message_start" {
            return Err(format!("{ty} before message_start"));
        }
        match ty.as_str() {
            "message_start" => {
                if started {
                    return Err("a second message_start".into());
                }
                started = true;
            }
            "ping" => {}
            "content_block_start" => {
                if open.is_some() {
                    return Err("a block started inside another".into());
                }
                if ending.is_some() {
                    return Err("a block after message_delta".into());
                }
                if data["index"].as_u64() != Some(items.len() as u64) {
                    return Err(format!("block index {} out of order", data["index"]));
                }
                let block = &data["content_block"];
                match block["type"].as_str() {
                    Some("text") => {
                        if block["text"] != "" {
                            return Err("a text block must start empty".into());
                        }
                        items.push(Parsed::Text {
                            id: None,
                            text: String::new(),
                        });
                    }
                    Some("tool_use") => {
                        if block["input"] != json!({}) {
                            return Err("a tool_use block must start with an empty input".into());
                        }
                        items.push(Parsed::Tool {
                            id: str_field(block, "/id")?,
                            name: str_field(block, "/name")?,
                            input: Value::Null,
                        });
                    }
                    other => return Err(format!("unknown block type {other:?}")),
                }
                open = Some((items.len() - 1, String::new()));
            }
            "content_block_delta" => {
                let (index, partial) = open.as_mut().ok_or("a delta outside a block")?;
                if data["index"].as_u64() != Some(*index as u64) {
                    return Err("a delta for a block that is not open".into());
                }
                match (&mut items[*index], data["delta"]["type"].as_str()) {
                    (Parsed::Text { text, .. }, Some("text_delta")) => {
                        text.push_str(&str_field(&data, "/delta/text")?)
                    }
                    (Parsed::Tool { .. }, Some("input_json_delta")) => {
                        partial.push_str(&str_field(&data, "/delta/partial_json")?)
                    }
                    (item, delta) => return Err(format!("delta {delta:?} does not fit {item:?}")),
                }
            }
            "content_block_stop" => {
                let (index, partial) = open.take().ok_or("a stop outside a block")?;
                if data["index"].as_u64() != Some(index as u64) {
                    return Err("a stop for a block that is not open".into());
                }
                if let Parsed::Tool { input, .. } = &mut items[index] {
                    *input = serde_json::from_str(&partial)
                        .map_err(|error| format!("tool input fragments are not JSON: {error}"))?;
                }
            }
            "message_delta" => {
                if open.is_some() {
                    return Err("message_delta inside a block".into());
                }
                ending = Some(str_field(&data, "/delta/stop_reason")?);
            }
            "message_stop" => stopped = true,
            other => return Err(format!("an unknown event {other}")),
        }
    }
    if !stopped {
        return Err("the stream never sent message_stop".into());
    }
    Ok(Assembled {
        items,
        ending: ending.ok_or("no message_delta")?,
    })
}

fn parse_anthropic_json(body: &str) -> Result<Assembled, String> {
    let message = json_of(body)?;
    if message["type"] != "message" {
        return Err(format!("not a message: {message}"));
    }
    let blocks = message["content"].as_array().ok_or("no content array")?;
    let items = blocks
        .iter()
        .map(|block| match block["type"].as_str() {
            Some("text") => Ok(Parsed::Text {
                id: None,
                text: str_field(block, "/text")?,
            }),
            Some("tool_use") => Ok(Parsed::Tool {
                id: str_field(block, "/id")?,
                name: str_field(block, "/name")?,
                input: block["input"].clone(),
            }),
            other => Err(format!("unknown block type {other:?}")),
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(Assembled {
        items,
        ending: str_field(&message, "/stop_reason")?,
    })
}

/// Chat Completions: one text item holding the whole `content` (when it is
/// not empty), then the tool calls in index order.
fn chat_assembled(
    content: String,
    calls: Vec<(String, String, String)>,
    ending: String,
) -> Result<Assembled, String> {
    let mut items = Vec::new();
    if !content.is_empty() {
        items.push(Parsed::Text {
            id: None,
            text: content,
        });
    }
    for (id, name, arguments) in calls {
        items.push(Parsed::Tool {
            id,
            name,
            input: serde_json::from_str(&arguments)
                .map_err(|error| format!("tool arguments are not JSON ({error}): {arguments}"))?,
        });
    }
    Ok(Assembled { items, ending })
}

fn parse_chat_sse(body: &str) -> Result<Assembled, String> {
    let mut content = String::new();
    let mut calls: Vec<(String, String, String)> = Vec::new();
    let mut finish: Option<String> = None;
    let mut done = false;
    for (name, data) in sse_events(body)? {
        if name.is_some() {
            return Err("Chat Completions events carry no event line".into());
        }
        if done {
            return Err("an event after [DONE]".into());
        }
        if data == "[DONE]" {
            done = true;
            continue;
        }
        let chunk = json_of(&data)?;
        if chunk["object"] != "chat.completion.chunk" {
            return Err(format!("not a chunk: {chunk}"));
        }
        let choices = chunk["choices"].as_array().ok_or("a chunk without choices")?;
        for choice in choices {
            if choice["index"] != 0 {
                return Err("a second choice".into());
            }
            if finish.is_some() {
                return Err(format!("a choice delta after finish_reason: {choice}"));
            }
            let delta = &choice["delta"];
            if let Some(text) = delta["content"].as_str() {
                content.push_str(text);
            }
            if let Some(fragments) = delta["tool_calls"].as_array() {
                for fragment in fragments {
                    let index =
                        fragment["index"].as_u64().ok_or("a tool fragment without index")? as usize;
                    if index == calls.len() {
                        calls.push((
                            str_field(fragment, "/id")?,
                            str_field(fragment, "/function/name")?,
                            String::new(),
                        ));
                    } else if index + 1 != calls.len() {
                        return Err(format!("tool call {index} fragment out of order"));
                    }
                    if let Some(arguments) =
                        fragment.pointer("/function/arguments").and_then(Value::as_str)
                    {
                        calls[index].2.push_str(arguments);
                    }
                }
            }
            if let Some(reason) = choice["finish_reason"].as_str() {
                finish = Some(reason.to_string());
            }
        }
    }
    if !done {
        return Err("the stream never sent [DONE]".into());
    }
    chat_assembled(content, calls, finish.ok_or("no finish_reason")?)
}

fn parse_chat_json(body: &str) -> Result<Assembled, String> {
    let completion = json_of(body)?;
    let choices = completion["choices"].as_array().ok_or("no choices")?;
    let [choice] = choices.as_slice() else {
        return Err("not exactly one choice".into());
    };
    let message = &choice["message"];
    let content = match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => return Err(format!("content is neither a string nor null: {other}")),
    };
    let calls = message["tool_calls"]
        .as_array()
        .map(|calls| {
            calls
                .iter()
                .map(|call| {
                    Ok((
                        str_field(call, "/id")?,
                        str_field(call, "/function/name")?,
                        str_field(call, "/function/arguments")?,
                    ))
                })
                .collect::<Result<Vec<_>, String>>()
        })
        .transpose()?
        .unwrap_or_default();
    chat_assembled(content, calls, str_field(choice, "/finish_reason")?)
}

fn responses_item(item: &Value) -> Result<Parsed, String> {
    match item["type"].as_str() {
        Some("message") => {
            let parts = item["content"].as_array().ok_or("a message without content")?;
            let mut text = String::new();
            for part in parts {
                if part["type"] != "output_text" {
                    return Err(format!("unknown content part {part}"));
                }
                text.push_str(&str_field(part, "/text")?);
            }
            Ok(Parsed::Text {
                id: Some(str_field(item, "/id")?),
                text,
            })
        }
        Some("function_call") => Ok(Parsed::Tool {
            id: str_field(item, "/call_id")?,
            name: str_field(item, "/name")?,
            input: serde_json::from_str(&str_field(item, "/arguments")?)
                .map_err(|error| format!("arguments are not JSON: {error}"))?,
        }),
        other => Err(format!("unknown output item type {other:?}")),
    }
}

fn parse_responses_sse(body: &str) -> Result<Assembled, String> {
    let mut items: Vec<Parsed> = Vec::new();
    // The open item: its index, id, and the text or arguments built so far.
    let mut open: Option<(usize, String, String)> = None;
    let mut ending: Option<String> = None;
    for (name, data) in sse_events(body)? {
        if ending.is_some() {
            return Err("an event after the terminal event".into());
        }
        let data = json_of(&data)?;
        let ty = str_field(&data, "/type")?;
        if name.as_deref() != Some(ty.as_str()) {
            return Err(format!("event {name:?} carries type {ty}"));
        }
        let check_open = |open: &Option<(usize, String, String)>| -> Result<(), String> {
            let (index, id, _) = open.as_ref().ok_or_else(|| format!("{ty} outside an item"))?;
            if data["output_index"].as_u64() != Some(*index as u64) {
                return Err(format!("{ty} for an item that is not open"));
            }
            if let Some(item_id) = data["item_id"].as_str() {
                if item_id != id {
                    return Err(format!("{ty} names item {item_id}, open is {id}"));
                }
            }
            Ok(())
        };
        match ty.as_str() {
            "response.created" | "response.in_progress" => {}
            "response.output_item.added" => {
                if open.is_some() {
                    return Err("an item added inside another".into());
                }
                if data["output_index"].as_u64() != Some(items.len() as u64) {
                    return Err(format!(
                        "output index {} out of order",
                        data["output_index"]
                    ));
                }
                let id = str_field(&data, "/item/id")?;
                open = Some((items.len(), id, String::new()));
                items.push(Parsed::Text {
                    id: None,
                    text: String::new(),
                });
            }
            "response.content_part.added" | "response.content_part.done" => check_open(&open)?,
            "response.output_text.delta" | "response.function_call_arguments.delta" => {
                check_open(&open)?;
                if let Some((_, _, built)) = open.as_mut() {
                    built.push_str(&str_field(&data, "/delta")?);
                }
            }
            "response.output_text.done" => {
                check_open(&open)?;
                let built = open.as_ref().map(|(_, _, built)| built.clone()).unwrap_or_default();
                if str_field(&data, "/text")? != built {
                    return Err("output_text.done disagrees with its deltas".into());
                }
            }
            "response.function_call_arguments.done" => {
                check_open(&open)?;
                let built = open.as_ref().map(|(_, _, built)| built.clone()).unwrap_or_default();
                if str_field(&data, "/arguments")? != built {
                    return Err("arguments.done disagrees with its deltas".into());
                }
            }
            "response.output_item.done" => {
                check_open(&open)?;
                let (index, _, built) = open.take().unwrap_or_default();
                let item = responses_item(&data["item"])?;
                match &item {
                    Parsed::Text { text, .. } if *text != built => {
                        return Err("a message's item.done disagrees with its deltas".into());
                    }
                    Parsed::Tool { input, .. }
                        if serde_json::from_str::<Value>(&built).ok().as_ref() != Some(input) =>
                    {
                        return Err("a call's item.done disagrees with its argument deltas".into());
                    }
                    _ => {}
                }
                items[index] = item;
            }
            "response.completed" | "response.incomplete" | "response.failed" => {
                if open.is_some() {
                    return Err(format!("{ty} inside an open item"));
                }
                ending = Some(str_field(&data, "/response/status")?);
            }
            other => return Err(format!("an unknown event {other}")),
        }
    }
    Ok(Assembled {
        items,
        ending: ending.ok_or("the stream never ended")?,
    })
}

fn parse_responses_json(body: &str) -> Result<Assembled, String> {
    let response = json_of(body)?;
    let output = response["output"].as_array().ok_or("no output array")?;
    Ok(Assembled {
        items: output.iter().map(responses_item).collect::<Result<_, _>>()?,
        ending: str_field(&response, "/status")?,
    })
}

/// What an agent assembles from the provider's response alone.
pub fn provider_items(wire: Wire, response: &ProviderResponse) -> Vec<Parsed> {
    match wire {
        Wire::Gemini => {
            let parts: Vec<Value> = gemini_chunks(response).into_iter().flatten().collect();
            gemini_items(&parts).expect("the model renders valid parts")
        }
        Wire::Anthropic => response
            .items
            .iter()
            .map(|item| match item {
                Item::Text(text) => Parsed::Text {
                    id: None,
                    text: text.clone(),
                },
                Item::Tool { id, name, input } => Parsed::Tool {
                    id: id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                },
            })
            .collect(),
        Wire::Chat => {
            let mut items = Vec::new();
            let text = response.text();
            if !text.is_empty() {
                items.push(Parsed::Text { id: None, text });
            }
            items.extend(response.tools().map(|(id, name, input)| Parsed::Tool {
                id: id.clone(),
                name: name.clone(),
                input: input.clone(),
            }));
            items
        }
        Wire::Responses => response
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| match item {
                Item::Text(text) => Parsed::Text {
                    id: Some(format!("msg_provider_{index}")),
                    text: text.clone(),
                },
                Item::Tool { id, name, input } => Parsed::Tool {
                    id: id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                },
            })
            .collect(),
    }
}

/// Check that `assembled` is the provider's response plus, when `note` is
/// given, exactly that note as one more item **after** every provider item —
/// never inside or in place of one — in the wire's representation.
pub fn check_items(
    wire: Wire,
    assembled: &Assembled,
    provider: &ProviderResponse,
    note: Option<&str>,
) -> Result<(), String> {
    let mut expected = provider_items(wire, provider);
    let Some(note) = note else {
        return if assembled.items == expected {
            Ok(())
        } else {
            Err(format!(
                "expected the provider's items {expected:?}, got {:?}",
                assembled.items
            ))
        };
    };
    match wire {
        Wire::Anthropic => expected.push(Parsed::Text {
            id: None,
            text: note.to_string(),
        }),
        // Gemini CLI joins the note onto model text it follows (after a blank
        // line); after a function call it is a text part of its own.
        Wire::Gemini => match expected.last_mut() {
            Some(Parsed::Text { text, .. }) => text.push_str(&format!("\n\n{note}")),
            _ => expected.push(Parsed::Text {
                id: None,
                text: note.to_string(),
            }),
        },
        Wire::Responses => {
            let Some(Parsed::Text { id: Some(id), .. }) = assembled.items.last() else {
                return Err(format!("no trailing note item in {:?}", assembled.items));
            };
            if !id.starts_with(NOTE_ITEM_PREFIX) {
                return Err(format!("the trailing item {id} is not the note's"));
            }
            expected.push(Parsed::Text {
                id: Some(id.clone()),
                text: note.to_string(),
            });
        }
        Wire::Chat => {
            // The note is appended to the message text, after a blank line
            // when there is model text before it.
            let text = provider.text();
            let joined = if text.is_empty() {
                note.to_string()
            } else {
                format!("{text}\n\n{note}")
            };
            let tools: Vec<Parsed> = expected
                .into_iter()
                .filter(|item| matches!(item, Parsed::Tool { .. }))
                .collect();
            expected = vec![Parsed::Text {
                id: None,
                text: joined,
            }];
            expected.extend(tools);
        }
    }
    if assembled.items == expected {
        Ok(())
    } else {
        Err(format!(
            "expected {expected:?}\n     got {:?}",
            assembled.items
        ))
    }
}

/// The provider ending the parsers report for `response` in `wire`.
pub fn expected_ending(wire: Wire, response: &ProviderResponse) -> &'static str {
    match wire {
        Wire::Anthropic => anthropic_stop(response),
        Wire::Chat => chat_finish(response),
        Wire::Responses => {
            if response.ending == Ending::Truncated {
                "incomplete"
            } else {
                "completed"
            }
        }
        Wire::Gemini => gemini_finish(response),
    }
}

/// A tool input object from `pairs`.
pub fn object(pairs: &[(String, Value)]) -> Value {
    Value::Object(pairs.iter().cloned().collect::<Map<String, Value>>())
}
