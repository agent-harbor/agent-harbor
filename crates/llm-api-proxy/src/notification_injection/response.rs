// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The response side of the note: finding the **structured-item boundary** in
//! a provider response where a note may go, and rendering the note in that
//! response's own wire format.
//!
//! [`ResponseNoter`] sits on the provider's byte stream. It passes every
//! provider byte through unchanged and in order, and reports at most one
//! [`Boundary`] — the point where the note's bytes go. It never reports one
//! inside a structured item:
//!
//! | Wire | Boundary | Never inside |
//! | --- | --- | --- |
//! | Anthropic Messages SSE | before `message_delta`, once every content block has stopped | a content block (text, `tool_use` with its `input_json_delta`s, thinking) |
//! | OpenAI Chat Completions SSE | before choice 0's `finish_reason` chunk, when that chunk carries no content or tool-call delta | a streamed tool call or text delta |
//! | OpenAI Responses SSE | before `response.completed`, once every output item is done | an output item (message, function call with its argument deltas, reasoning) |
//! | Gemini `streamGenerateContent` SSE | after the provider's last chunk, once the stream ended with `finishReason: STOP` | a candidate's parts (every chunk carries whole parts; the note is its own final chunk) |
//! | each wire's JSON body | at the end of the content array / output array / message text / parts array | — (the body is complete) |
//!
//! The note therefore comes **after** everything the model produced — after a
//! tool-use item, never in its place — and the response's stop reason is the
//! provider's. A response that does not end the way the boundary needs (a
//! stream cut short, an `error` event, a stop reason such as `max_tokens` or
//! `refusal` after which the client may not read on, more than one choice)
//! reports no boundary, and the caller injects nothing.
//!
//! Gemini has no terminal event, so its boundary is the end of the stream:
//! Gemini CLI reads every chunk to the end and keeps the `finishReason` an
//! earlier chunk carried (`packages/core/src/core/geminiChat.ts`,
//! `processStreamResponse`, gemini-cli 0.66.0-nightly.20261013). It also
//! joins adjacent model text parts into one, so a note that follows model
//! text starts with a blank line, which is what lets the fold find it.
//!
//! Streams are parsed by SSE event (<https://html.spec.whatwg.org/multipage/server-sent-events.html#event-stream-interpretation>):
//! only the bytes of an event not yet complete are held back, so an agent
//! receives each provider event as soon as it is whole. A JSON body is held
//! until it is complete — it is not consumable before then anyway — up to
//! [`MAX_JSON_BODY_BYTES`].

use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::json_span::{PathStep, container_is_empty, value_span};
use super::wire::{NoteWire, RESPONSES_NOTE_ITEM_PREFIX};
use ah_domain_types::proxy_note::{NOTE_ID_PREFIX, NOTE_SEPARATOR};

/// The largest JSON body held back to look for a boundary; a larger one is
/// passed through un-noted.
pub const MAX_JSON_BODY_BYTES: usize = 16 * 1024 * 1024;

/// The largest single SSE event held back while it completes; a larger one
/// ends the search and the rest of the stream passes through un-noted.
pub const MAX_SSE_EVENT_BYTES: usize = 8 * 1024 * 1024;

/// Anthropic stop reasons after which the response is complete and the
/// client reads it to the end: a natural end, a tool call, a stop sequence.
const ANTHROPIC_NOTED_STOPS: &[&str] = &["end_turn", "tool_use", "stop_sequence"];

/// The Chat Completions finish reasons of the same kind.
const CHAT_NOTED_FINISHES: &[&str] = &["stop", "tool_calls"];

/// The Gemini finish reason of the same kind (`STOP` also ends a turn that
/// calls a function).
const GEMINI_NOTED_FINISH: &str = "STOP";

/// What [`ResponseNoter`] hands its caller, in stream order.
#[derive(Debug, Clone, PartialEq)]
pub enum Piece {
    /// Provider bytes, unchanged.
    Provider(Vec<u8>),
    /// The place a note goes.
    Boundary(Boundary),
}

/// The line ending a stream uses, which inserted events copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Eol {
    Lf,
    CrLf,
}

impl Eol {
    fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::CrLf => "\r\n",
        }
    }
}

/// How the note is shaped at a boundary.
#[derive(Debug, Clone, PartialEq)]
enum NoteShape {
    AnthropicSse {
        eol: Eol,
        index: u64,
    },
    ChatSse {
        eol: Eol,
        separator: bool,
        chunk: serde_json::Map<String, Value>,
    },
    ResponsesSse {
        eol: Eol,
        event_lines: bool,
        output_index: u64,
    },
    AnthropicJson {
        leading_comma: bool,
    },
    ChatJsonAppend {
        separator: bool,
    },
    ChatJsonReplaceNull,
    ChatJsonAddContent {
        leading_comma: bool,
    },
    ResponsesJson {
        leading_comma: bool,
    },
    GeminiSse {
        eol: Eol,
        wrapped: bool,
        separator: bool,
        envelope: serde_json::Map<String, Value>,
    },
    GeminiJson {
        leading_comma: bool,
        separator: bool,
    },
}

/// The one place in a response where a note goes.
#[derive(Debug, Clone, PartialEq)]
pub struct Boundary {
    /// The offset in the provider's byte stream at which the note's bytes go.
    pub provider_offset: u64,
    /// Provider bytes the note's bytes stand in place of — empty for a pure
    /// insertion; `null` when a Chat Completions message's `null` content
    /// becomes the note. Delivered unchanged when no note is.
    pub replaced: Vec<u8>,
    /// The provider's response id (`msg_…`, `chatcmpl-…`, `resp_…`), for the
    /// audit record.
    pub provider_response_id: Option<String>,
    /// What [`Self::provider_offset`] counts: provider bytes
    /// ([`OFFSET_UNIT_BYTES`]), or provider WebSocket messages
    /// ([`OFFSET_UNIT_MESSAGES`]).
    pub offset_unit: &'static str,
    shape: NoteShape,
}

impl Boundary {
    /// The bytes that go at this boundary for `note` (a rendered note,
    /// [`ah_domain_types::proxy_note::render_proxy_note`]) with id `note_id`,
    /// which only an OpenAI Responses item id carries: the text does not.
    pub fn render(&self, note_id: &str, note: &str) -> Vec<u8> {
        let hex = note_id.strip_prefix(NOTE_ID_PREFIX).unwrap_or(note_id);
        let item_id = format!("{RESPONSES_NOTE_ITEM_PREFIX}{hex}");
        let separated = |separator: bool| {
            if separator {
                format!("{NOTE_SEPARATOR}{note}")
            } else {
                note.to_string()
            }
        };
        match &self.shape {
            NoteShape::AnthropicSse { eol, index } => {
                let mut out = String::new();
                for data in [
                    json!({"type": "content_block_start", "index": index,
                           "content_block": {"type": "text", "text": ""}}),
                    json!({"type": "content_block_delta", "index": index,
                           "delta": {"type": "text_delta", "text": note}}),
                    json!({"type": "content_block_stop", "index": index}),
                ] {
                    push_sse_event(&mut out, *eol, true, &data);
                }
                out.into_bytes()
            }
            NoteShape::ChatSse {
                eol,
                separator,
                chunk,
            } => {
                let mut chunk = chunk.clone();
                chunk.insert(
                    "choices".into(),
                    json!([{"index": 0, "delta": {"content": separated(*separator)},
                            "finish_reason": null}]),
                );
                let mut out = String::new();
                push_sse_event(&mut out, *eol, false, &Value::Object(chunk));
                out.into_bytes()
            }
            NoteShape::ResponsesSse {
                eol,
                event_lines,
                output_index,
            } => {
                let mut out = String::new();
                for data in responses_note_events(*output_index, &item_id, note) {
                    push_sse_event(&mut out, *eol, *event_lines, &data);
                }
                out.into_bytes()
            }
            NoteShape::AnthropicJson { leading_comma } => {
                let block = json!({"type": "text", "text": note}).to_string();
                comma_joined(*leading_comma, &block)
            }
            NoteShape::ChatJsonAppend { separator } => {
                let encoded = Value::String(separated(*separator)).to_string();
                // The text goes inside the provider's string, before its
                // closing quote: the encoded string without its own quotes.
                encoded.as_bytes()[1..encoded.len() - 1].to_vec()
            }
            NoteShape::ChatJsonReplaceNull => {
                Value::String(note.to_string()).to_string().into_bytes()
            }
            NoteShape::ChatJsonAddContent { leading_comma } => {
                let member = format!("\"content\":{}", Value::String(note.to_string()));
                comma_joined(*leading_comma, &member)
            }
            NoteShape::GeminiSse {
                eol,
                wrapped,
                separator,
                envelope,
            } => {
                let mut chunk = envelope.clone();
                chunk.insert(
                    "candidates".into(),
                    json!([{"content": {"role": "model",
                                        "parts": [{"text": separated(*separator)}]},
                            "index": 0}]),
                );
                let chunk = Value::Object(chunk);
                let data = if *wrapped {
                    json!({"response": chunk})
                } else {
                    chunk
                };
                let mut out = String::new();
                push_sse_event(&mut out, *eol, false, &data);
                out.into_bytes()
            }
            NoteShape::GeminiJson {
                leading_comma,
                separator,
            } => {
                let part = json!({"text": separated(*separator)}).to_string();
                comma_joined(*leading_comma, &part)
            }
            NoteShape::ResponsesJson { leading_comma } => {
                let item = json!({"id": item_id, "type": "message", "status": "completed",
                                  "role": "assistant",
                                  "content": [{"type": "output_text", "text": note,
                                               "annotations": []}]})
                .to_string();
                comma_joined(*leading_comma, &item)
            }
        }
    }
}

impl Boundary {
    /// The note as OpenAI Responses **WebSocket** messages — one JSON event per
    /// message, the transport's framing — for a boundary found in a stream of
    /// Responses events; `None` for any other wire.
    pub fn render_websocket_events(&self, note_id: &str, note: &str) -> Option<Vec<String>> {
        let NoteShape::ResponsesSse { output_index, .. } = &self.shape else {
            return None;
        };
        let hex = note_id.strip_prefix(NOTE_ID_PREFIX).unwrap_or(note_id);
        let item_id = format!("{RESPONSES_NOTE_ITEM_PREFIX}{hex}");
        Some(
            responses_note_events(*output_index, &item_id, note)
                .iter()
                .map(Value::to_string)
                .collect(),
        )
    }
}

/// The OpenAI Responses events of a note's own output item at
/// `output_index`, in the order the provider streams an item's events.
fn responses_note_events(output_index: u64, item_id: &str, note: &str) -> Vec<Value> {
    let part_done = json!({"type": "output_text", "text": note, "annotations": []});
    vec![
        json!({"type": "response.output_item.added", "output_index": output_index,
               "item": {"id": item_id, "type": "message", "status": "in_progress",
                        "role": "assistant", "content": []}}),
        json!({"type": "response.content_part.added", "item_id": item_id,
               "output_index": output_index, "content_index": 0,
               "part": {"type": "output_text", "text": "", "annotations": []}}),
        json!({"type": "response.output_text.delta", "item_id": item_id,
               "output_index": output_index, "content_index": 0, "delta": note}),
        json!({"type": "response.output_text.done", "item_id": item_id,
               "output_index": output_index, "content_index": 0, "text": note}),
        json!({"type": "response.content_part.done", "item_id": item_id,
               "output_index": output_index, "content_index": 0, "part": part_done}),
        json!({"type": "response.output_item.done", "output_index": output_index,
               "item": {"id": item_id, "type": "message", "status": "completed",
                        "role": "assistant", "content": [part_done]}}),
    ]
}

/// Finds the boundary in an OpenAI Responses stream carried over a
/// **WebSocket**, where each provider message is one event (no SSE framing).
/// The same event grammar as the SSE stream ([`ResponseNoter`]); the boundary's
/// offset counts provider messages, not bytes.
#[derive(Debug)]
pub struct WebSocketNoter {
    noter: ResponseNoter,
    messages: u64,
}

impl Default for WebSocketNoter {
    fn default() -> Self {
        Self {
            noter: ResponseNoter::new(NoteWire::OpenAiResponses, true),
            messages: 0,
        }
    }
}

impl WebSocketNoter {
    /// Observe the next provider text message; the boundary before it, if
    /// this message is where the note goes.
    pub fn observe(&mut self, text: &str) -> Option<Boundary> {
        // One event per message: frame it as the one SSE event it is.
        let framed = format!("data: {}\n\n", text.replace(['\r', '\n'], ""));
        let boundary =
            self.noter.push(framed.as_bytes()).into_iter().find_map(|piece| match piece {
                Piece::Boundary(boundary) => Some(boundary),
                Piece::Provider(_) => None,
            });
        let index = self.messages;
        self.messages += 1;
        boundary.map(|mut boundary| {
            boundary.provider_offset = index;
            boundary.offset_unit = OFFSET_UNIT_MESSAGES;
            boundary
        })
    }
}

/// [`Boundary::offset_unit`] for a byte stream.
pub const OFFSET_UNIT_BYTES: &str = "bytes";

/// [`Boundary::offset_unit`] for a WebSocket, whose provider events are whole
/// messages.
pub const OFFSET_UNIT_MESSAGES: &str = "websocket_messages";

fn comma_joined(leading_comma: bool, text: &str) -> Vec<u8> {
    let mut out = String::with_capacity(text.len() + 1);
    if leading_comma {
        out.push(',');
    }
    out.push_str(text);
    out.into_bytes()
}

/// Append one SSE event: an `event:` line naming its `type` when the stream
/// uses them, one `data:` line (JSON never contains a raw line break), and
/// the blank line that ends it.
fn push_sse_event(out: &mut String, eol: Eol, event_line: bool, data: &Value) {
    let eol = eol.as_str();
    if event_line {
        if let Some(name) = data.get("type").and_then(Value::as_str) {
            out.push_str("event: ");
            out.push_str(name);
            out.push_str(eol);
        }
    }
    out.push_str("data: ");
    out.push_str(&data.to_string());
    out.push_str(eol);
    out.push_str(eol);
}

/// Finds the boundary in one provider response (module docs).
#[derive(Debug)]
pub struct ResponseNoter {
    body: Body,
}

#[derive(Debug)]
enum Body {
    Sse(SseNoter),
    Json(JsonNoter),
}

impl ResponseNoter {
    /// A noter for a `wire` response whose body is an SSE stream
    /// (`event_stream`) or one JSON document.
    pub fn new(wire: NoteWire, event_stream: bool) -> Self {
        let body = if event_stream {
            Body::Sse(SseNoter {
                pending: Vec::new(),
                offset: 0,
                eol: None,
                passthrough: false,
                state: match wire {
                    NoteWire::AnthropicMessages => SseState::Anthropic(AnthropicSse::default()),
                    NoteWire::OpenAiChatCompletions => SseState::Chat(ChatSse::default()),
                    NoteWire::OpenAiResponses => SseState::Responses(ResponsesSse::default()),
                    NoteWire::GeminiGenerateContent => SseState::Gemini(GeminiSse::default()),
                },
            })
        } else {
            Body::Json(JsonNoter {
                wire,
                held: Vec::new(),
                passthrough: false,
            })
        };
        Self { body }
    }

    /// Feed the next provider chunk; returns what may be released now.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Piece> {
        match &mut self.body {
            Body::Sse(noter) => noter.push(chunk),
            Body::Json(noter) => noter.push(chunk),
        }
    }

    /// The provider stream ended; returns everything still held.
    pub fn finish(&mut self) -> Vec<Piece> {
        match &mut self.body {
            Body::Sse(noter) => noter.finish(),
            Body::Json(noter) => noter.finish(),
        }
    }
}

/// Coalesce provider bytes into the last piece when it is provider bytes.
fn push_provider(pieces: &mut Vec<Piece>, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    if let Some(Piece::Provider(last)) = pieces.last_mut() {
        last.extend_from_slice(bytes);
    } else {
        pieces.push(Piece::Provider(bytes.to_vec()));
    }
}

#[derive(Debug)]
struct SseNoter {
    pending: Vec<u8>,
    /// The provider offset of `pending[0]`.
    offset: u64,
    eol: Option<Eol>,
    /// The boundary was reported or ruled out: everything passes.
    passthrough: bool,
    state: SseState,
}

/// What one complete SSE event means for the search.
enum Decision {
    Continue,
    BoundaryBefore(NoteShape),
    Abandon,
}

/// The end of the first complete event in `bytes` (just past its blank
/// line), and the line ending that blank line used.
fn event_end(bytes: &[u8]) -> Option<(usize, Eol)> {
    let mut index = 0;
    while index + 1 < bytes.len() {
        match (bytes[index], bytes[index + 1]) {
            (b'\n', b'\n') => return Some((index + 2, Eol::Lf)),
            (b'\r', b'\n') if bytes.get(index + 2..index + 4) == Some(b"\r\n") => {
                return Some((index + 4, Eol::CrLf));
            }
            (b'\r', b'\r') => return Some((index + 2, Eol::Lf)),
            _ => {}
        }
        index += 1;
    }
    None
}

/// The `event` name and joined `data` of one SSE event.
fn parse_event(bytes: &[u8]) -> (Option<String>, Option<String>) {
    let text = String::from_utf8_lossy(bytes);
    let mut name = None;
    let mut data: Option<String> = None;
    for line in text.split(['\n', '\r']) {
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "event" => name = Some(value.to_string()),
            "data" => match &mut data {
                Some(existing) => {
                    existing.push('\n');
                    existing.push_str(value);
                }
                None => data = Some(value.to_string()),
            },
            _ => {}
        }
    }
    (name, data)
}

impl SseNoter {
    fn push(&mut self, chunk: &[u8]) -> Vec<Piece> {
        let mut pieces = Vec::new();
        if self.passthrough {
            push_provider(&mut pieces, chunk);
            return pieces;
        }
        self.pending.extend_from_slice(chunk);
        while let Some((end, eol)) = event_end(&self.pending) {
            let eol = *self.eol.get_or_insert(eol);
            let event: Vec<u8> = self.pending.drain(..end).collect();
            let (name, data) = parse_event(&event);
            let decision = self.state.observe(eol, name.as_deref(), data.as_deref());
            match decision {
                Decision::Continue => push_provider(&mut pieces, &event),
                Decision::BoundaryBefore(shape) => {
                    pieces.push(Piece::Boundary(Boundary {
                        provider_offset: self.offset,
                        replaced: Vec::new(),
                        provider_response_id: self.state.response_id(),
                        offset_unit: OFFSET_UNIT_BYTES,
                        shape,
                    }));
                    push_provider(&mut pieces, &event);
                    self.passthrough = true;
                }
                Decision::Abandon => {
                    push_provider(&mut pieces, &event);
                    self.passthrough = true;
                }
            }
            self.offset += event.len() as u64;
            if self.passthrough {
                break;
            }
        }
        if self.passthrough || self.pending.len() > MAX_SSE_EVENT_BYTES {
            self.passthrough = true;
            let rest = std::mem::take(&mut self.pending);
            self.offset += rest.len() as u64;
            push_provider(&mut pieces, &rest);
        }
        pieces
    }

    fn finish(&mut self) -> Vec<Piece> {
        // The stream ended cleanly only if nothing is left of an event that
        // never completed (a trailing line break is not an event).
        let ended_cleanly = !self.passthrough && self.pending.iter().all(u8::is_ascii_whitespace);
        self.passthrough = true;
        let mut pieces = Vec::new();
        let rest = std::mem::take(&mut self.pending);
        self.offset += rest.len() as u64;
        push_provider(&mut pieces, &rest);
        if ended_cleanly {
            if let Some(shape) = self.state.at_end(self.eol.unwrap_or(Eol::Lf)) {
                pieces.push(Piece::Boundary(Boundary {
                    provider_offset: self.offset,
                    replaced: Vec::new(),
                    provider_response_id: self.state.response_id(),
                    offset_unit: OFFSET_UNIT_BYTES,
                    shape,
                }));
            }
        }
        pieces
    }
}

#[derive(Debug)]
enum SseState {
    Anthropic(AnthropicSse),
    Chat(ChatSse),
    Responses(ResponsesSse),
    Gemini(GeminiSse),
}

impl SseState {
    fn observe(&mut self, eol: Eol, name: Option<&str>, data: Option<&str>) -> Decision {
        let Some(data) = data else {
            return Decision::Continue;
        };
        match self {
            Self::Anthropic(state) => state.observe(eol, data),
            Self::Chat(state) => state.observe(eol, data),
            Self::Responses(state) => state.observe(eol, name.is_some(), data),
            Self::Gemini(state) => state.observe(data),
        }
    }

    /// The boundary a wire puts at the end of a cleanly ended stream (only
    /// Gemini, which has no terminal event to put it before).
    fn at_end(&self, eol: Eol) -> Option<NoteShape> {
        match self {
            Self::Gemini(state) => state.at_end(eol),
            _ => None,
        }
    }

    fn response_id(&self) -> Option<String> {
        match self {
            Self::Anthropic(state) => state.message_id.clone(),
            Self::Chat(state) => state
                .chunk
                .as_ref()
                .and_then(|chunk| chunk.get("id"))
                .and_then(Value::as_str)
                .map(str::to_string),
            Self::Responses(state) => state.response_id.clone(),
            Self::Gemini(state) => {
                state.envelope.get("responseId").and_then(Value::as_str).map(str::to_string)
            }
        }
    }
}

/// What a Gemini part is, for where a note may follow it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum GeminiPart {
    #[default]
    None,
    /// Model text: Gemini CLI joins a following text part onto it.
    Text,
    /// Anything else (a thought, a function call, inline data).
    Other,
}

fn gemini_part_kind(part: &Value) -> GeminiPart {
    if part.get("text").is_some_and(Value::is_string)
        && !part.get("thought").and_then(Value::as_bool).unwrap_or(false)
    {
        GeminiPart::Text
    } else {
        GeminiPart::Other
    }
}

/// The Gemini response itself: the document, or the `response` it wraps in
/// the Code Assist envelope; and whether it was wrapped.
fn gemini_response(document: &Value) -> Option<(&Value, bool)> {
    if document.get("candidates").is_some() {
        Some((document, false))
    } else {
        document
            .get("response")
            .filter(|response| response.is_object())
            .map(|r| (r, true))
    }
}

#[derive(Debug, Default)]
struct GeminiSse {
    finish: Option<String>,
    wrapped: bool,
    last_part: GeminiPart,
    /// `responseId` and `modelVersion`, which the note's chunk repeats.
    envelope: serde_json::Map<String, Value>,
}

impl GeminiSse {
    fn observe(&mut self, data: &str) -> Decision {
        let Ok(document) = serde_json::from_str::<Value>(data) else {
            return Decision::Continue;
        };
        if document.get("error").is_some() {
            return Decision::Abandon;
        }
        let Some((response, wrapped)) = gemini_response(&document) else {
            return Decision::Continue;
        };
        if response.get("error").is_some()
            || present(response.pointer("/promptFeedback/blockReason"))
        {
            return Decision::Abandon;
        }
        self.wrapped = wrapped;
        for field in ["responseId", "modelVersion"] {
            if let Some(value) = response.get(field) {
                self.envelope.insert(field.into(), value.clone());
            }
        }
        for candidate in response.get("candidates").and_then(Value::as_array).into_iter().flatten()
        {
            if candidate.get("index").and_then(Value::as_u64).unwrap_or(0) != 0 {
                return Decision::Abandon;
            }
            let parts = candidate.pointer("/content/parts").and_then(Value::as_array);
            if let Some(last) = parts.and_then(|parts| parts.last()) {
                self.last_part = gemini_part_kind(last);
            }
            if let Some(finish) = candidate.get("finishReason").and_then(Value::as_str) {
                self.finish = Some(finish.to_string());
            }
        }
        Decision::Continue
    }

    fn at_end(&self, eol: Eol) -> Option<NoteShape> {
        (self.finish.as_deref() == Some(GEMINI_NOTED_FINISH)).then(|| NoteShape::GeminiSse {
            eol,
            wrapped: self.wrapped,
            separator: self.last_part == GeminiPart::Text,
            envelope: self.envelope.clone(),
        })
    }
}

/// Whether a complete Responses body carries a refusal content part.
fn responses_refused(document: &Value) -> bool {
    document["output"].as_array().into_iter().flatten().any(|item| {
        item["content"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|part| part["type"] == "refusal")
    })
}

fn present(value: Option<&Value>) -> bool {
    value.is_some_and(|value| !value.is_null())
}

fn index_of(data: &Value, field: &str) -> Option<u64> {
    data.get(field).and_then(Value::as_u64)
}

#[derive(Debug, Default)]
struct AnthropicSse {
    started: bool,
    message_id: Option<String>,
    open: BTreeSet<u64>,
    next_index: u64,
}

impl AnthropicSse {
    fn observe(&mut self, eol: Eol, data: &str) -> Decision {
        let Ok(data) = serde_json::from_str::<Value>(data) else {
            // An event this grammar does not know is preserved, not judged.
            return Decision::Continue;
        };
        match data.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                self.started = true;
                self.message_id =
                    data.pointer("/message/id").and_then(Value::as_str).map(str::to_string);
                Decision::Continue
            }
            Some("content_block_start") => match index_of(&data, "index") {
                Some(index) => {
                    self.open.insert(index);
                    self.next_index = self.next_index.max(index + 1);
                    Decision::Continue
                }
                None => Decision::Abandon,
            },
            Some("content_block_stop") => match index_of(&data, "index") {
                Some(index) => {
                    self.open.remove(&index);
                    Decision::Continue
                }
                None => Decision::Abandon,
            },
            Some("message_delta") => {
                let stop = data.pointer("/delta/stop_reason").and_then(Value::as_str);
                if self.started
                    && self.open.is_empty()
                    && stop.is_some_and(|stop| ANTHROPIC_NOTED_STOPS.contains(&stop))
                {
                    Decision::BoundaryBefore(NoteShape::AnthropicSse {
                        eol,
                        index: self.next_index,
                    })
                } else {
                    Decision::Abandon
                }
            }
            Some("error" | "message_stop") => Decision::Abandon,
            _ => Decision::Continue,
        }
    }
}

#[derive(Debug, Default)]
struct ChatSse {
    /// The first chunk's envelope (`id`, `object`, `created`, `model`,
    /// `system_fingerprint`), which the note's chunk repeats.
    chunk: Option<serde_json::Map<String, Value>>,
    content_seen: bool,
    /// The model refused (`delta.refusal`): a refusal is not a response a
    /// note may be added to.
    refused: bool,
}

fn has_nonempty_text(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| !text.is_empty())
}

impl ChatSse {
    fn observe(&mut self, eol: Eol, data: &str) -> Decision {
        if data.trim() == "[DONE]" {
            return Decision::Abandon;
        }
        let Ok(data) = serde_json::from_str::<Value>(data) else {
            return Decision::Continue;
        };
        if data.get("error").is_some() {
            return Decision::Abandon;
        }
        if self.chunk.is_none() {
            let mut envelope = serde_json::Map::new();
            for field in ["id", "object", "created", "model", "system_fingerprint"] {
                if let Some(value) = data.get(field) {
                    envelope.insert(field.into(), value.clone());
                }
            }
            self.chunk = Some(envelope);
        }
        let Some(choices) = data.get("choices").and_then(Value::as_array) else {
            return Decision::Continue;
        };
        for choice in choices {
            if choice.get("index").and_then(Value::as_u64).unwrap_or(0) != 0 {
                return Decision::Abandon;
            }
            let delta = choice.get("delta");
            let carries_content = has_nonempty_text(delta.and_then(|d| d.get("content")));
            let carries_call = delta.is_some_and(|delta| {
                delta.get("tool_calls").is_some_and(|calls| !calls.is_null())
                    || delta.get("function_call").is_some_and(|call| !call.is_null())
            });
            if carries_content {
                self.content_seen = true;
            }
            if has_nonempty_text(delta.and_then(|d| d.get("refusal"))) {
                self.refused = true;
            }
            let Some(finish) = choice.get("finish_reason").filter(|finish| !finish.is_null())
            else {
                continue;
            };
            let qualifies =
                finish.as_str().is_some_and(|finish| CHAT_NOTED_FINISHES.contains(&finish));
            return if qualifies && !carries_content && !carries_call && !self.refused {
                Decision::BoundaryBefore(NoteShape::ChatSse {
                    eol,
                    separator: self.content_seen,
                    chunk: self.chunk.clone().unwrap_or_default(),
                })
            } else {
                Decision::Abandon
            };
        }
        Decision::Continue
    }
}

#[derive(Debug, Default)]
struct ResponsesSse {
    response_id: Option<String>,
    open: BTreeSet<u64>,
    next_index: u64,
    event_lines: Option<bool>,
    /// The model refused (a `refusal` content part).
    refused: bool,
}

impl ResponsesSse {
    fn observe(&mut self, eol: Eol, has_event_line: bool, data: &str) -> Decision {
        let event_lines = *self.event_lines.get_or_insert(has_event_line);
        let Ok(data) = serde_json::from_str::<Value>(data) else {
            return Decision::Continue;
        };
        match data.get("type").and_then(Value::as_str) {
            Some("response.created" | "response.in_progress") => {
                if let Some(id) = data.pointer("/response/id").and_then(Value::as_str) {
                    self.response_id = Some(id.to_string());
                }
                Decision::Continue
            }
            Some("response.output_item.added") => match index_of(&data, "output_index") {
                Some(index) => {
                    self.open.insert(index);
                    self.next_index = self.next_index.max(index + 1);
                    Decision::Continue
                }
                None => Decision::Abandon,
            },
            Some("response.output_item.done") => match index_of(&data, "output_index") {
                Some(index) => {
                    self.open.remove(&index);
                    self.next_index = self.next_index.max(index + 1);
                    Decision::Continue
                }
                None => Decision::Abandon,
            },
            Some("response.refusal.delta" | "response.refusal.done") => {
                self.refused = true;
                Decision::Continue
            }
            Some("response.completed") => {
                let completed =
                    data.pointer("/response/status").and_then(Value::as_str) == Some("completed");
                if completed && self.open.is_empty() && !self.refused {
                    Decision::BoundaryBefore(NoteShape::ResponsesSse {
                        eol,
                        event_lines,
                        output_index: self.next_index,
                    })
                } else {
                    Decision::Abandon
                }
            }
            Some("response.failed" | "response.incomplete" | "error") => Decision::Abandon,
            _ => Decision::Continue,
        }
    }
}

#[derive(Debug)]
struct JsonNoter {
    wire: NoteWire,
    held: Vec<u8>,
    passthrough: bool,
}

impl JsonNoter {
    fn push(&mut self, chunk: &[u8]) -> Vec<Piece> {
        let mut pieces = Vec::new();
        if self.passthrough {
            push_provider(&mut pieces, chunk);
            return pieces;
        }
        self.held.extend_from_slice(chunk);
        if self.held.len() > MAX_JSON_BODY_BYTES {
            self.passthrough = true;
            push_provider(&mut pieces, &std::mem::take(&mut self.held));
        }
        pieces
    }

    fn finish(&mut self) -> Vec<Piece> {
        let body = std::mem::take(&mut self.held);
        let mut pieces = Vec::new();
        if self.passthrough {
            return pieces;
        }
        self.passthrough = true;
        match json_boundary(self.wire, &body) {
            Some((range, boundary)) => {
                push_provider(&mut pieces, &body[..range.start]);
                pieces.push(Piece::Boundary(boundary));
                push_provider(&mut pieces, &body[range.end..]);
            }
            None => push_provider(&mut pieces, &body),
        }
        pieces
    }
}

/// The boundary of a complete JSON response body and the provider range it
/// stands in place of (empty for an insertion).
fn json_boundary(wire: NoteWire, body: &[u8]) -> Option<(std::ops::Range<usize>, Boundary)> {
    let document: Value = serde_json::from_slice(body).ok()?;
    let response_id = document.get("id").and_then(Value::as_str).map(str::to_string);
    let insertion = |at: usize, shape: NoteShape| {
        Some((
            at..at,
            Boundary {
                provider_offset: at as u64,
                replaced: Vec::new(),
                provider_response_id: response_id.clone(),
                offset_unit: OFFSET_UNIT_BYTES,
                shape,
            },
        ))
    };
    match wire {
        NoteWire::AnthropicMessages => {
            let stop = document.get("stop_reason").and_then(Value::as_str)?;
            if document.get("type").and_then(Value::as_str) != Some("message")
                || !ANTHROPIC_NOTED_STOPS.contains(&stop)
                || !document.get("content").is_some_and(Value::is_array)
            {
                return None;
            }
            let span = value_span(body, &[PathStep::Key("content")])?;
            insertion(
                span.end - 1,
                NoteShape::AnthropicJson {
                    leading_comma: !container_is_empty(body, &span),
                },
            )
        }
        NoteWire::OpenAiChatCompletions => {
            let choices = document.get("choices").and_then(Value::as_array)?;
            let [choice] = choices.as_slice() else {
                return None;
            };
            let finish = choice.get("finish_reason").and_then(Value::as_str)?;
            if !CHAT_NOTED_FINISHES.contains(&finish) {
                return None;
            }
            let message_path = [
                PathStep::Key("choices"),
                PathStep::Index(0),
                PathStep::Key("message"),
            ];
            let content_path = [
                PathStep::Key("choices"),
                PathStep::Index(0),
                PathStep::Key("message"),
                PathStep::Key("content"),
            ];
            if present(choice.pointer("/message/refusal")) {
                return None;
            }
            match choice.pointer("/message/content") {
                Some(Value::String(text)) => {
                    let span = value_span(body, &content_path)?;
                    insertion(
                        span.end - 1,
                        NoteShape::ChatJsonAppend {
                            separator: !text.is_empty(),
                        },
                    )
                }
                Some(Value::Null) => {
                    let span = value_span(body, &content_path)?;
                    Some((
                        span.clone(),
                        Boundary {
                            provider_offset: span.start as u64,
                            replaced: body[span].to_vec(),
                            provider_response_id: response_id,
                            offset_unit: OFFSET_UNIT_BYTES,
                            shape: NoteShape::ChatJsonReplaceNull,
                        },
                    ))
                }
                None if choice.get("message").is_some_and(Value::is_object) => {
                    let span = value_span(body, &message_path)?;
                    insertion(
                        span.end - 1,
                        NoteShape::ChatJsonAddContent {
                            leading_comma: !container_is_empty(body, &span),
                        },
                    )
                }
                _ => None,
            }
        }
        NoteWire::GeminiGenerateContent => {
            let (response, wrapped) = gemini_response(&document)?;
            let candidates = response.get("candidates").and_then(Value::as_array)?;
            let [candidate] = candidates.as_slice() else {
                return None;
            };
            if candidate.get("finishReason").and_then(Value::as_str) != Some(GEMINI_NOTED_FINISH) {
                return None;
            }
            let parts = candidate.pointer("/content/parts").and_then(Value::as_array)?;
            let separator = parts.last().map(gemini_part_kind) == Some(GeminiPart::Text);
            let mut path = Vec::with_capacity(5);
            if wrapped {
                path.push(PathStep::Key("response"));
            }
            path.extend([
                PathStep::Key("candidates"),
                PathStep::Index(0),
                PathStep::Key("content"),
                PathStep::Key("parts"),
            ]);
            let span = value_span(body, &path)?;
            let response_id =
                response.get("responseId").and_then(Value::as_str).map(str::to_string);
            Some((
                span.end - 1..span.end - 1,
                Boundary {
                    provider_offset: (span.end - 1) as u64,
                    replaced: Vec::new(),
                    provider_response_id: response_id,
                    offset_unit: OFFSET_UNIT_BYTES,
                    shape: NoteShape::GeminiJson {
                        leading_comma: !container_is_empty(body, &span),
                        separator,
                    },
                },
            ))
        }
        NoteWire::OpenAiResponses => {
            if document.get("status").and_then(Value::as_str) != Some("completed")
                || !document.get("output").is_some_and(Value::is_array)
                || responses_refused(&document)
            {
                return None;
            }
            let span = value_span(body, &[PathStep::Key("output")])?;
            insertion(
                span.end - 1,
                NoteShape::ResponsesJson {
                    leading_comma: !container_is_empty(body, &span),
                },
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "ahnote_0000000000000000000000000000000f";

    /// Run `body` through a noter in `chunk`-byte pieces, rendering `note` at
    /// the boundary.
    fn noted(
        wire: NoteWire,
        stream: bool,
        body: &[u8],
        chunk: usize,
        note: &str,
    ) -> (Vec<u8>, usize) {
        let mut noter = ResponseNoter::new(wire, stream);
        let mut out = Vec::new();
        let mut boundaries = 0;
        let mut pieces = Vec::new();
        for part in body.chunks(chunk.max(1)) {
            pieces.extend(noter.push(part));
        }
        pieces.extend(noter.finish());
        for piece in pieces {
            match piece {
                Piece::Provider(bytes) => out.extend(bytes),
                Piece::Boundary(boundary) => {
                    boundaries += 1;
                    out.extend(boundary.render(ID, note));
                }
            }
        }
        (out, boundaries)
    }

    #[test]
    fn a_chat_json_null_content_becomes_the_note_and_a_string_one_is_appended_to() {
        let null = br#"{"id":"c1","choices":[{"index":0,"message":{"role":"assistant","content":null,"tool_calls":[{"id":"t","type":"function","function":{"name":"f","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}"#;
        let (out, boundaries) = noted(NoteWire::OpenAiChatCompletions, false, null, 7, "N");
        assert_eq!(boundaries, 1);
        let value: Value = serde_json::from_slice(&out).expect("parses");
        assert_eq!(value["choices"][0]["message"]["content"], "N");
        assert_eq!(value["choices"][0]["message"]["tool_calls"][0]["id"], "t");

        let text = br#"{"choices":[{"index":0,"message":{"role":"assistant","content":"hi \"x\""},"finish_reason":"stop"}]}"#;
        let (out, _) = noted(NoteWire::OpenAiChatCompletions, false, text, 3, "N\n\"q\"");
        let value: Value = serde_json::from_slice(&out).expect("parses");
        assert_eq!(
            value["choices"][0]["message"]["content"],
            "hi \"x\"\n\nN\n\"q\""
        );
    }

    #[test]
    fn a_response_that_did_not_end_cleanly_has_no_boundary() {
        for (wire, body) in [
            (
                NoteWire::AnthropicMessages,
                &br#"{"type":"message","content":[],"stop_reason":"max_tokens"}"#[..],
            ),
            (
                NoteWire::OpenAiChatCompletions,
                br#"{"choices":[{"index":0,"message":{"content":"x"},"finish_reason":"length"}]}"#,
            ),
            (
                NoteWire::OpenAiResponses,
                br#"{"status":"incomplete","output":[]}"#,
            ),
        ] {
            let (out, boundaries) = noted(wire, false, body, 5, "N");
            assert_eq!(boundaries, 0, "{wire:?}");
            assert_eq!(out, body, "{wire:?}: provider bytes pass unchanged");
        }
        let cut = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\"}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n";
        let (out, boundaries) = noted(NoteWire::AnthropicMessages, true, cut, 9, "N");
        assert_eq!((out.as_slice(), boundaries), (&cut[..], 0));
    }

    #[test]
    fn a_refusal_carries_no_note() {
        for (wire, stream, body) in [
            (
                NoteWire::OpenAiChatCompletions,
                false,
                &br#"{"choices":[{"index":0,"message":{"role":"assistant","content":null,"refusal":"I can't help with that."},"finish_reason":"stop"}]}"#[..],
            ),
            (
                NoteWire::OpenAiChatCompletions,
                true,
                b"data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"refusal\":\"No.\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            ),
            (
                NoteWire::OpenAiResponses,
                false,
                br#"{"id":"resp_1","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"refusal","refusal":"No."}]}]}"#,
            ),
            (
                NoteWire::OpenAiResponses,
                true,
                b"event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\"}}\n\nevent: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"message\"}}\n\nevent: response.refusal.done\ndata: {\"type\":\"response.refusal.done\",\"output_index\":0,\"refusal\":\"No.\"}\n\nevent: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"message\"}}\n\nevent: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\"}}\n\n",
            ),
        ] {
            let (out, boundaries) = noted(wire, stream, body, 13, "N");
            assert_eq!(boundaries, 0, "{wire:?} stream={stream}: a refusal is not noted");
            assert_eq!(out, body, "{wire:?} stream={stream}: provider bytes pass unchanged");
        }
    }

    #[test]
    fn a_crlf_stream_gets_crlf_events() {
        let body = "data: {\"id\":\"c\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":null}]}\r\n\r\ndata: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\r\n\r\ndata: [DONE]\r\n\r\n";
        let (out, boundaries) = noted(
            NoteWire::OpenAiChatCompletions,
            true,
            body.as_bytes(),
            11,
            "N",
        );
        assert_eq!(boundaries, 1);
        let out = String::from_utf8(out).expect("utf8");
        let events: Vec<&str> = out.split("\r\n\r\n").filter(|e| !e.is_empty()).collect();
        assert_eq!(events.len(), 4, "{out:?}");
        assert!(
            events[1].contains("\"content\":\"\\n\\nN\""),
            "{}",
            events[1]
        );
        assert_eq!(
            out.matches('\n').count(),
            out.matches("\r\n").count(),
            "every line break is the stream's CRLF: {out:?}"
        );
    }
}
