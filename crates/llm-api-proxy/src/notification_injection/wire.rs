// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The request side of the response note, per wire format: which endpoint a
//! request is for, whether its response may carry a note at all
//! (**suppression**), and the **fold** that takes a delivered note out of the
//! model's own turn when the agent replays its history.

use ah_domain_types::proxy_note::{NoteFilter, StrippedNote, folded_note_text, strip_notes_where};
use serde_json::{Map, Value, json};

/// The id prefix of a note's own output item in the OpenAI Responses wire
/// format, inside the `[A-Za-z0-9_-]` set item ids use. The note id's hex
/// follows it.
pub const RESPONSES_NOTE_ITEM_PREFIX: &str = "msg_agentharbor_note_";

/// A wire format the proxy can put a note into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NoteWire {
    /// Anthropic Messages (`POST /v1/messages`).
    AnthropicMessages,
    /// OpenAI Chat Completions (`POST …/chat/completions`).
    OpenAiChatCompletions,
    /// OpenAI Responses (`POST …/responses`).
    OpenAiResponses,
    /// Gemini `generateContent` / `streamGenerateContent`, plain
    /// (`/v1beta/models/<model>:streamGenerateContent`) or wrapped in the Code
    /// Assist envelope Gemini CLI uses under a Google login
    /// (`/v1internal:streamGenerateContent`, request in `request`, response in
    /// `response`).
    GeminiGenerateContent,
}

impl NoteWire {
    /// The name the audit record uses.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AnthropicMessages => "anthropic-messages",
            Self::OpenAiChatCompletions => "openai-chat-completions",
            Self::OpenAiResponses => "openai-responses",
            Self::GeminiGenerateContent => "google-generate-content",
        }
    }
}

/// What a request to a [`NoteWire`] endpoint is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteEndpoint {
    /// Inference: its response may carry a note, and its history is folded.
    Inference(NoteWire),
    /// Token counting (`/v1/messages/count_tokens`): folded only, so the
    /// count describes what inference will actually send.
    FoldOnly(NoteWire),
}

impl NoteEndpoint {
    /// The wire format either way.
    pub fn wire(self) -> NoteWire {
        match self {
            Self::Inference(wire) | Self::FoldOnly(wire) => wire,
        }
    }
}

/// The note endpoint `method` and `path` address, if any. The query string is
/// ignored and a base-URL prefix is allowed (`/api/v1/chat/completions`,
/// Codex's `/backend-api/codex/responses`, Gemini's
/// `/v1beta/models/<model>:streamGenerateContent`).
pub fn note_endpoint(method: &str, path: &str) -> Option<NoteEndpoint> {
    if !method.eq_ignore_ascii_case("POST") {
        return None;
    }
    let path = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    if path.ends_with(":streamGenerateContent") || path.ends_with(":generateContent") {
        Some(NoteEndpoint::Inference(NoteWire::GeminiGenerateContent))
    } else if path.ends_with(":countTokens") {
        Some(NoteEndpoint::FoldOnly(NoteWire::GeminiGenerateContent))
    } else if path.ends_with("/v1/messages") {
        Some(NoteEndpoint::Inference(NoteWire::AnthropicMessages))
    } else if path.ends_with("/v1/messages/count_tokens") {
        Some(NoteEndpoint::FoldOnly(NoteWire::AnthropicMessages))
    } else if path.ends_with("/chat/completions") {
        Some(NoteEndpoint::Inference(NoteWire::OpenAiChatCompletions))
    } else if path.ends_with("/responses") {
        Some(NoteEndpoint::Inference(NoteWire::OpenAiResponses))
    } else {
        None
    }
}

/// Why a request's response must not carry a note, or `None` when it may.
///
/// A note is an **extra item**, which only adds to a free-form response. In a
/// constrained output mode it changes what the response means:
///
/// - structured output (Anthropic `output_config.format` / `output_format`,
///   OpenAI `response_format` or `text.format` of type `json_schema` or
///   `json_object`, Gemini `generationConfig.responseMimeType` JSON or enum
///   or a response schema): the client parses the response as one JSON
///   document;
/// - forced tool use (`tool_choice` that requires a tool, Gemini
///   `functionCallingConfig.mode: ANY`): the client expects the response to
///   be that tool call and nothing else;
/// - an assistant prefill (the conversation ends with an assistant turn): the
///   response continues text the client already holds.
///
/// Also not noted: a Chat Completions request for several choices (a client
/// picks among them, and a note in one would bias the pick), a Responses
/// request that continues a Conversations API conversation (`conversation`),
/// whose next turn the provider builds from stored output that never held the
/// note and that no request ties back to the noted response, and a WebSocket
/// prewarm (`generate: false`), which produces nothing the agent reads. A
/// request continuing a response by `previous_response_id` **is** noted: the
/// proxy carries the note into the request that continues it
/// (`NoteInjector::carry_into`).
pub fn suppression(wire: NoteWire, payload: &Value) -> Option<String> {
    match wire {
        NoteWire::AnthropicMessages => anthropic_suppression(payload),
        NoteWire::OpenAiChatCompletions => chat_suppression(payload),
        NoteWire::OpenAiResponses => responses_suppression(payload),
        NoteWire::GeminiGenerateContent => gemini_suppression(payload),
    }
}

/// The Gemini request itself: the payload, or the `request` it wraps in the
/// Code Assist envelope.
fn gemini_request(payload: &Value) -> &Value {
    payload
        .get("request")
        .filter(|request| request.get("contents").is_some())
        .unwrap_or(payload)
}

/// [`gemini_request`], mutably.
fn gemini_request_mut(payload: &mut Value) -> &mut Value {
    let wrapped = payload.get("request").is_some_and(|request| request.get("contents").is_some());
    if wrapped {
        &mut payload["request"]
    } else {
        payload
    }
}

fn gemini_suppression(payload: &Value) -> Option<String> {
    let request = gemini_request(payload);
    let config = request.get("generationConfig");
    let structured_mime = config
        .and_then(|config| config.get("responseMimeType"))
        .and_then(Value::as_str)
        .is_some_and(|mime| mime.starts_with("application/json") || mime == "text/x.enum");
    let schema = [
        "responseSchema",
        "responseJsonSchema",
        "_responseJsonSchema",
    ]
    .iter()
    .any(|field| present(config.and_then(|config| config.get(*field))));
    if structured_mime || schema {
        return Some("the request is constrained to structured output".into());
    }
    let mode = request
        .pointer("/toolConfig/functionCallingConfig/mode")
        .and_then(Value::as_str);
    if mode.is_some_and(|mode| mode.eq_ignore_ascii_case("ANY")) {
        return Some("the request forces a tool call".into());
    }
    let last_role = request
        .get("contents")
        .and_then(Value::as_array)
        .and_then(|contents| contents.last())
        .and_then(role_of);
    if last_role == Some("model") {
        return Some("the response continues a model prefill".into());
    }
    None
}

fn present(value: Option<&Value>) -> bool {
    value.is_some_and(|value| !value.is_null())
}

fn ends_with_assistant_turn(payload: &Value, field: &str) -> bool {
    payload
        .get(field)
        .and_then(Value::as_array)
        .and_then(|messages| messages.last())
        .and_then(|message| message.get("role"))
        .and_then(Value::as_str)
        == Some("assistant")
}

fn anthropic_suppression(payload: &Value) -> Option<String> {
    if present(payload.pointer("/output_config/format")) || present(payload.get("output_format")) {
        return Some("the request is constrained to structured output".into());
    }
    if let Some(choice) = payload.get("tool_choice").filter(|choice| !choice.is_null()) {
        if matches!(
            choice.get("type").and_then(Value::as_str),
            Some("any" | "tool")
        ) {
            return Some("the request forces a tool call".into());
        }
    }
    if ends_with_assistant_turn(payload, "messages") {
        return Some("the response continues an assistant prefill".into());
    }
    None
}

/// Whether an OpenAI `response_format` / `text.format` asks for JSON.
fn json_format(format: Option<&Value>) -> bool {
    matches!(
        format.and_then(|format| format.get("type")).and_then(Value::as_str),
        Some("json_schema" | "json_object")
    )
}

fn chat_suppression(payload: &Value) -> Option<String> {
    if json_format(payload.get("response_format")) {
        return Some("the request is constrained to structured output".into());
    }
    let forced = match payload.get("tool_choice") {
        Some(Value::String(choice)) => choice == "required",
        Some(Value::Object(_)) => true,
        _ => false,
    } || payload.get("function_call").is_some_and(Value::is_object);
    if forced {
        return Some("the request forces a tool call".into());
    }
    if payload.get("n").and_then(Value::as_u64).is_some_and(|n| n > 1) {
        return Some("the request asks for several choices".into());
    }
    if ends_with_assistant_turn(payload, "messages") {
        return Some("the response continues an assistant prefill".into());
    }
    None
}

fn responses_suppression(payload: &Value) -> Option<String> {
    if json_format(payload.pointer("/text/format")) {
        return Some("the request is constrained to structured output".into());
    }
    let forced = match payload.get("tool_choice") {
        Some(Value::String(choice)) => choice == "required",
        Some(Value::Object(choice)) => {
            !(choice.get("type").and_then(Value::as_str) == Some("allowed_tools")
                && choice.get("mode").and_then(Value::as_str) == Some("auto"))
        }
        _ => false,
    };
    if forced {
        return Some("the request forces a tool call".into());
    }
    if present(payload.get("conversation")) {
        return Some(
            "the request continues a Conversations API conversation, whose next turn the \
             provider builds from output that never held the note"
                .into(),
        );
    }
    if payload.get("generate").and_then(Value::as_bool) == Some(false) {
        return Some("the request is a prewarm that generates no output".into());
    }
    None
}

/// One note [`fold_injected_notes_where`] took out of the model's turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoldedNote {
    /// The note's id.
    pub note_id: String,
    /// Whether the note was placed in a following turn (`false` when the
    /// history ended with the noted turn, so there was nowhere to put it).
    pub placed: bool,
}

/// [`fold_injected_notes_where`] admitting every note-shaped text as the note
/// `note_id`: the fold's mechanics, for the wire tests. No proxy path folds
/// this way — a path folds only what its session's ledger records
/// (`LedgerNotes::fold`).
#[cfg(test)]
fn fold_injected_notes(wire: NoteWire, payload: &mut Value, note_id: &str) -> Vec<FoldedNote> {
    fold_injected_notes_where(wire, payload, &|_| Some(note_id.to_string()))
}

/// Fold the delivered notes `accept` admits out of the assistant turn each
/// was delivered in, into the turn that follows, as [`folded_note_text`].
/// Returns the notes folded; an empty list means the payload is untouched.
///
/// `accept` admits a note-shaped text as a note Agent Harbor delivered, naming
/// its id: the proxy admits only the notes its session's audit ledger records
/// with exactly that text (`LedgerNotes::fold`). Note-shaped text it refuses —
/// harness elements the model echoed — stays in the model's turn as the
/// model's own: moving it into the following turn under Agent Harbor's name
/// would hand text the model was induced to write the substrate's authority.
/// Only assistant (model) turns are searched, so an element a user turn or a
/// tool result holds is never touched.
///
/// The fold is a pure function of the request and the ledger, keyed by the
/// note's text where the proxy put it
/// (`ah_domain_types::proxy_note::find_note`), so it yields the same bytes on
/// every request of the conversation (the provider's prompt cache sees an
/// append-only history) and it holds across a proxy restart. Removing the
/// note restores the model's turn to what the provider produced, which also
/// keeps a signed thinking block valid for the turn it belongs to.
pub fn fold_injected_notes_where(
    wire: NoteWire,
    payload: &mut Value,
    accept: NoteFilter<'_>,
) -> Vec<FoldedNote> {
    match wire {
        NoteWire::AnthropicMessages => fold_anthropic(payload, accept),
        NoteWire::OpenAiChatCompletions => fold_chat(payload, accept),
        NoteWire::OpenAiResponses => fold_responses(payload, accept),
        NoteWire::GeminiGenerateContent => fold_gemini(payload, accept),
    }
}

fn role_of(message: &Value) -> Option<&str> {
    message.get("role").and_then(Value::as_str)
}

/// A message's content as a block array (a string content is one text
/// block).
fn content_blocks(message: &mut Value) -> Option<&mut Vec<Value>> {
    let content = message.get_mut("content")?;
    if let Value::String(text) = content {
        *content = json!([{"type": "text", "text": text.clone()}]);
    }
    content.as_array_mut()
}

fn fold_anthropic(payload: &mut Value, accept: NoteFilter<'_>) -> Vec<FoldedNote> {
    let Some(messages) = payload.get_mut("messages").and_then(Value::as_array_mut) else {
        return Vec::new();
    };
    let mut folded = Vec::new();
    let mut index = 0;
    while index < messages.len() {
        if role_of(&messages[index]) != Some("assistant") {
            index += 1;
            continue;
        }
        // Each text is offered to `accept` once: the ledger's filter counts
        // what it admits (`LedgerFold`), so a second look would fold a note
        // twice or not at all.
        let mut notes: Vec<StrippedNote> = Vec::new();
        let assistant_empty = match messages[index].get_mut("content") {
            Some(Value::String(text)) => {
                let (stripped, found) = strip_notes_where(text, accept);
                notes = found;
                let empty = stripped.is_empty();
                if !notes.is_empty() {
                    // As a block array, the shape the turn takes once it is
                    // folded, as the API accepts either.
                    messages[index]["content"] = if empty {
                        json!([])
                    } else {
                        json!([{"type": "text", "text": stripped}])
                    };
                }
                empty
            }
            Some(Value::Array(blocks)) => {
                blocks.retain_mut(|block| {
                    if block.get("type").and_then(Value::as_str) != Some("text") {
                        return true;
                    }
                    let Some(text) = block.get("text").and_then(Value::as_str) else {
                        return true;
                    };
                    let (stripped, found) = strip_notes_where(text, accept);
                    if found.is_empty() {
                        return true;
                    }
                    notes.extend(found);
                    if stripped.is_empty() {
                        return false;
                    }
                    block["text"] = Value::String(stripped);
                    true
                });
                blocks.is_empty()
            }
            _ => false,
        };
        if notes.is_empty() {
            index += 1;
            continue;
        }

        // The note goes into the next user turn, after its leading
        // tool_result blocks: the API requires tool results to come first.
        let next_is_user = messages.get(index + 1).is_some_and(|m| role_of(m) == Some("user"));
        if next_is_user {
            if let Some(blocks) = content_blocks(&mut messages[index + 1]) {
                let position = blocks
                    .iter()
                    .position(|block| {
                        block.get("type").and_then(Value::as_str) != Some("tool_result")
                    })
                    .unwrap_or(blocks.len());
                for (offset, note) in notes.iter().enumerate() {
                    blocks.insert(
                        position + offset,
                        json!({"type": "text", "text": folded_note_text(&note.text)}),
                    );
                }
            }
        }
        folded.extend(notes.into_iter().map(|note| FoldedNote {
            note_id: note.note_id,
            placed: next_is_user,
        }));

        if !assistant_empty {
            index += 1;
            continue;
        }
        // A turn that held nothing but a note is removed, and the user turns
        // on either side are merged so roles keep alternating.
        messages.remove(index);
        let merge = index > 0
            && index < messages.len()
            && role_of(&messages[index - 1]) == Some("user")
            && role_of(&messages[index]) == Some("user");
        if merge {
            let mut following = messages.remove(index);
            let moved = content_blocks(&mut following).map(std::mem::take).unwrap_or_default();
            if let Some(blocks) = content_blocks(&mut messages[index - 1]) {
                blocks.extend(moved);
            }
        }
    }
    folded
}

/// Strip notes from a Chat Completions `content` (a string, or text parts).
fn strip_chat_content(content: &mut Value, accept: NoteFilter<'_>) -> Vec<StrippedNote> {
    match content {
        Value::String(text) => {
            let (stripped, notes) = strip_notes_where(text, accept);
            if !notes.is_empty() {
                *text = stripped;
            }
            notes
        }
        Value::Array(parts) => {
            let mut notes = Vec::new();
            parts.retain_mut(|part| {
                let Some(text) = part.get("text").and_then(Value::as_str) else {
                    return true;
                };
                let (stripped, found) = strip_notes_where(text, accept);
                if found.is_empty() {
                    return true;
                }
                notes.extend(found);
                if stripped.is_empty() {
                    return false;
                }
                part["text"] = Value::String(stripped);
                true
            });
            notes
        }
        _ => Vec::new(),
    }
}

fn fold_chat(payload: &mut Value, accept: NoteFilter<'_>) -> Vec<FoldedNote> {
    let Some(messages) = payload.get_mut("messages").and_then(Value::as_array_mut) else {
        return Vec::new();
    };
    let mut folded = Vec::new();
    let mut index = 0;
    while index < messages.len() {
        if role_of(&messages[index]) != Some("assistant") {
            index += 1;
            continue;
        }
        let notes = match messages[index].get_mut("content") {
            Some(content) => strip_chat_content(content, accept),
            None => Vec::new(),
        };
        if notes.is_empty() {
            index += 1;
            continue;
        }
        // A content the note was all of goes back to what the provider sent:
        // `null` beside tool calls; an empty string otherwise, since an
        // assistant message needs one of the two.
        let message = &mut messages[index];
        let emptied = match message.get("content") {
            Some(Value::String(text)) => text.is_empty(),
            Some(Value::Array(parts)) => parts.is_empty(),
            _ => false,
        };
        if emptied {
            let has_tool_calls = message
                .get("tool_calls")
                .and_then(Value::as_array)
                .is_some_and(|calls| !calls.is_empty())
                || message.get("function_call").is_some_and(Value::is_object);
            message["content"] = if has_tool_calls {
                Value::Null
            } else {
                Value::String(String::new())
            };
        }
        // After the tool results that answer this turn.
        let mut position = index + 1;
        while messages.get(position).is_some_and(|m| role_of(m) == Some("tool")) {
            position += 1;
        }
        let text = notes
            .iter()
            .map(|note| folded_note_text(&note.text))
            .collect::<Vec<_>>()
            .join("\n\n");
        messages.insert(position, json!({"role": "user", "content": text}));
        folded.extend(notes.into_iter().map(|note| FoldedNote {
            note_id: note.note_id,
            placed: true,
        }));
        index = position + 1;
    }
    folded
}

/// Whether a Responses input item is a note's own output item.
fn is_responses_note_item(item: &Value) -> bool {
    item.get("type").and_then(Value::as_str) == Some("message")
        && item
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|id| id.starts_with(RESPONSES_NOTE_ITEM_PREFIX))
}

/// The note texts an assistant message item's `output_text` parts carry,
/// removed from it.
fn strip_responses_item(item: &mut Value, accept: NoteFilter<'_>) -> Vec<StrippedNote> {
    let Some(parts) = item.get_mut("content").and_then(Value::as_array_mut) else {
        return Vec::new();
    };
    let mut notes = Vec::new();
    parts.retain_mut(|part| {
        let Some(text) = part.get("text").and_then(Value::as_str) else {
            return true;
        };
        let (stripped, found) = strip_notes_where(text, accept);
        if found.is_empty() {
            return true;
        }
        notes.extend(found);
        if stripped.is_empty() {
            return false;
        }
        part["text"] = Value::String(stripped);
        true
    });
    notes
}

fn fold_responses(payload: &mut Value, accept: NoteFilter<'_>) -> Vec<FoldedNote> {
    let Some(items) = payload.get_mut("input").and_then(Value::as_array_mut) else {
        return Vec::new();
    };
    let mut folded = Vec::new();
    let mut index = 0;
    while index < items.len() {
        let is_assistant_message = items[index].get("type").and_then(Value::as_str)
            == Some("message")
            && role_of(&items[index]) == Some("assistant");
        if !is_assistant_message {
            index += 1;
            continue;
        }
        let own_item = is_responses_note_item(&items[index]);
        let notes = strip_responses_item(&mut items[index], accept);
        if notes.is_empty() {
            index += 1;
            continue;
        }
        let emptied = items[index]
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|parts| parts.is_empty());
        let mut position = index + 1;
        if own_item || emptied {
            items.remove(index);
            position = index;
        }
        // After the tool outputs that answer the turn the note closed.
        while items.get(position).is_some_and(|item| {
            item.get("type")
                .and_then(Value::as_str)
                .is_some_and(|ty| ty.ends_with("_output"))
        }) {
            position += 1;
        }
        let text = notes
            .iter()
            .map(|note| folded_note_text(&note.text))
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut message = Map::new();
        message.insert("type".into(), Value::String("message".into()));
        message.insert("role".into(), Value::String("user".into()));
        message.insert(
            "content".into(),
            json!([{"type": "input_text", "text": text}]),
        );
        items.insert(position, Value::Object(message));
        folded.extend(notes.into_iter().map(|note| FoldedNote {
            note_id: note.note_id,
            placed: true,
        }));
        index = position + 1;
    }
    folded
}

/// Whether a Gemini part is model text (not a thought summary), the kind a
/// note can be appended to or found in.
fn is_gemini_text_part(part: &Value) -> bool {
    part.get("text").is_some_and(Value::is_string)
        && !part.get("thought").and_then(Value::as_bool).unwrap_or(false)
}

fn fold_gemini(payload: &mut Value, accept: NoteFilter<'_>) -> Vec<FoldedNote> {
    let Some(contents) =
        gemini_request_mut(payload).get_mut("contents").and_then(Value::as_array_mut)
    else {
        return Vec::new();
    };
    let mut folded = Vec::new();
    let mut index = 0;
    while index < contents.len() {
        if role_of(&contents[index]) != Some("model") {
            index += 1;
            continue;
        }
        let Some(parts) = contents[index].get_mut("parts").and_then(Value::as_array_mut) else {
            index += 1;
            continue;
        };
        let mut notes: Vec<StrippedNote> = Vec::new();
        parts.retain_mut(|part| {
            if !is_gemini_text_part(part) {
                return true;
            }
            let Some(text) = part.get("text").and_then(Value::as_str) else {
                return true;
            };
            let (stripped, found) = strip_notes_where(text, accept);
            if found.is_empty() {
                return true;
            }
            notes.extend(found);
            if stripped.is_empty() {
                return false;
            }
            part["text"] = Value::String(stripped);
            true
        });
        if notes.is_empty() {
            index += 1;
            continue;
        }
        let emptied = parts.is_empty();
        // The note goes at the end of the next user turn, after the function
        // responses that answer this turn.
        let next_is_user = contents.get(index + 1).is_some_and(|c| role_of(c) == Some("user"));
        if next_is_user {
            if let Some(next) = contents[index + 1].get_mut("parts").and_then(Value::as_array_mut) {
                for note in &notes {
                    next.push(json!({"text": folded_note_text(&note.text)}));
                }
            }
        }
        folded.extend(notes.into_iter().map(|note| FoldedNote {
            note_id: note.note_id,
            placed: next_is_user,
        }));
        if !emptied {
            index += 1;
            continue;
        }
        // A turn that held nothing but a note is removed; the user turns on
        // either side are merged so roles keep alternating.
        contents.remove(index);
        let merge = index > 0
            && index < contents.len()
            && role_of(&contents[index - 1]) == Some("user")
            && role_of(&contents[index]) == Some("user");
        if merge {
            let following = contents.remove(index);
            let moved =
                following.get("parts").and_then(Value::as_array).cloned().unwrap_or_default();
            if let Some(parts) = contents[index - 1].get_mut("parts").and_then(Value::as_array_mut)
            {
                parts.extend(moved);
            }
        }
    }
    folded
}

/// Whether `body` may carry a delivered note: a cheap byte test that spares
/// parsing every request of every session. It looks for the harness element's
/// tag prefix — verbatim, or with its `<` as the `\u003c` escape a JSON
/// encoder that escapes HTML characters writes — and for the begin marker of
/// a note an earlier release delivered. All are ASCII, so a client that
/// escapes non-ASCII text still carries them.
pub fn may_carry_note(body: &[u8]) -> bool {
    let contains = |needle: &[u8]| body.windows(needle.len()).any(|window| window == needle);
    contains(ah_domain_types::notification_notice::HARNESS_ELEMENT_PREFIX.as_bytes())
        || contains(b"\\u003charness-")
        || contains(b"\\u003Charness-")
        || contains(ah_domain_types::proxy_note::EARLIER_NOTE_BEGIN_MARKER.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::notification_notice::{AgentNotice, NoticeTrust};
    use ah_domain_types::proxy_note::{
        EARLIER_FOLDED_NOTE_LEAD, EARLIER_NOTE_BEGIN_MARKER, EARLIER_NOTE_END_MARKER,
        NOTE_SEPARATOR, render_proxy_note,
    };

    const ID: &str = "ahnote_00000000000000000000000000000001";

    fn note() -> String {
        render_proxy_note(&[AgentNotice {
            id: 4,
            kind: "session.finished".into(),
            severity: "info".into(),
            source: "executor:a".into(),
            summary: "run finished".into(),
            follow_up: None,
            trust: NoticeTrust::Substrate,
            retracted: false,
            supersedes: None,
            supersession: None,
        }])
        .expect("note")
    }

    #[test]
    fn endpoints_are_recognised_by_suffix() {
        assert_eq!(
            note_endpoint("POST", "/v1/messages?beta=true"),
            Some(NoteEndpoint::Inference(NoteWire::AnthropicMessages))
        );
        assert_eq!(
            note_endpoint("POST", "/v1/messages/count_tokens"),
            Some(NoteEndpoint::FoldOnly(NoteWire::AnthropicMessages))
        );
        assert_eq!(
            note_endpoint("POST", "/api/v1/chat/completions"),
            Some(NoteEndpoint::Inference(NoteWire::OpenAiChatCompletions))
        );
        assert_eq!(
            note_endpoint("POST", "/backend-api/codex/responses"),
            Some(NoteEndpoint::Inference(NoteWire::OpenAiResponses))
        );
        assert_eq!(
            note_endpoint(
                "POST",
                "/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
            ),
            Some(NoteEndpoint::Inference(NoteWire::GeminiGenerateContent))
        );
        assert_eq!(
            note_endpoint("POST", "/v1internal:generateContent"),
            Some(NoteEndpoint::Inference(NoteWire::GeminiGenerateContent))
        );
        assert_eq!(
            note_endpoint("POST", "/v1internal:countTokens"),
            Some(NoteEndpoint::FoldOnly(NoteWire::GeminiGenerateContent))
        );
        assert_eq!(note_endpoint("GET", "/v1/messages"), None);
        assert_eq!(note_endpoint("POST", "/v1/models"), None);
    }

    #[test]
    fn constrained_requests_are_suppressed_and_free_form_ones_are_not() {
        let user = json!([{"role": "user", "content": "hi"}]);
        for (wire, payload) in [
            (
                NoteWire::AnthropicMessages,
                json!({"messages": user.clone(), "output_config": {"format": {"type": "json_schema"}}}),
            ),
            (
                NoteWire::AnthropicMessages,
                json!({"messages": user.clone(), "tool_choice": {"type": "any"}}),
            ),
            (
                NoteWire::AnthropicMessages,
                json!({"messages": [{"role": "user", "content": "hi"}, {"role": "assistant", "content": "{"}]}),
            ),
            (
                NoteWire::OpenAiChatCompletions,
                json!({"messages": user.clone(), "response_format": {"type": "json_object"}}),
            ),
            (
                NoteWire::OpenAiChatCompletions,
                json!({"messages": user.clone(), "tool_choice": "required"}),
            ),
            (
                NoteWire::OpenAiChatCompletions,
                json!({"messages": user.clone(), "tool_choice": {"type": "function", "function": {"name": "f"}}}),
            ),
            (
                NoteWire::OpenAiChatCompletions,
                json!({"messages": user.clone(), "n": 2}),
            ),
            (
                NoteWire::OpenAiResponses,
                json!({"input": [], "text": {"format": {"type": "json_schema"}}}),
            ),
            (
                NoteWire::OpenAiResponses,
                json!({"input": [], "tool_choice": {"type": "function", "name": "f"}}),
            ),
            (
                NoteWire::OpenAiResponses,
                json!({"input": [], "conversation": "conv_1"}),
            ),
            (
                NoteWire::OpenAiResponses,
                json!({"input": [], "generate": false}),
            ),
            (
                NoteWire::GeminiGenerateContent,
                json!({"contents": [], "generationConfig": {"responseMimeType": "application/json"}}),
            ),
            (
                NoteWire::GeminiGenerateContent,
                json!({"request": {"contents": [], "generationConfig": {"responseJsonSchema": {}}}}),
            ),
            (
                NoteWire::GeminiGenerateContent,
                json!({"contents": [], "toolConfig": {"functionCallingConfig": {"mode": "ANY"}}}),
            ),
        ] {
            assert!(suppression(wire, &payload).is_some(), "{wire:?} {payload}");
        }
        for (wire, payload) in [
            (
                NoteWire::AnthropicMessages,
                json!({"messages": user.clone(), "tool_choice": {"type": "auto"}, "output_config": {"effort": "high"}}),
            ),
            (
                NoteWire::OpenAiChatCompletions,
                json!({"messages": user.clone(), "tool_choice": "auto", "response_format": {"type": "text"}}),
            ),
            (
                NoteWire::OpenAiResponses,
                json!({"input": [], "tool_choice": "auto", "text": {"format": {"type": "text"}}}),
            ),
            (
                NoteWire::OpenAiResponses,
                json!({"input": [], "previous_response_id": "resp_1"}),
            ),
            (
                NoteWire::GeminiGenerateContent,
                json!({"request": {"contents": [{"role": "user", "parts": [{"text": "hi"}]}], "generationConfig": {"responseMimeType": "text/plain"}, "toolConfig": {"functionCallingConfig": {"mode": "AUTO"}}}}),
            ),
        ] {
            assert_eq!(suppression(wire, &payload), None, "{wire:?} {payload}");
        }
    }

    #[test]
    fn the_anthropic_fold_restores_the_turn_and_places_the_note_after_tool_results() {
        let build = || {
            json!({"messages": [
                {"role": "user", "content": "go"},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "t", "signature": "sig"},
                    {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "ls"}},
                    {"type": "text", "text": note()}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1", "content": "ok"},
                    {"type": "text", "text": "<system-reminder>r</system-reminder>"}
                ]}
            ]})
        };
        let mut payload = build();
        let folded = fold_injected_notes(NoteWire::AnthropicMessages, &mut payload, ID);
        assert_eq!(
            folded,
            vec![FoldedNote {
                note_id: ID.into(),
                placed: true
            }]
        );
        assert_eq!(
            payload["messages"][1]["content"],
            json!([
                {"type": "thinking", "thinking": "t", "signature": "sig"},
                {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "ls"}}
            ])
        );
        let user = payload["messages"][2]["content"].as_array().expect("user blocks");
        assert_eq!(user[0]["type"], "tool_result");
        assert_eq!(user[1]["text"], json!(folded_note_text(&note())));
        assert_eq!(user[2]["text"], "<system-reminder>r</system-reminder>");
        let mut again = build();
        fold_injected_notes(NoteWire::AnthropicMessages, &mut again, ID);
        assert_eq!(payload, again, "the fold is deterministic");
        assert!(fold_injected_notes(NoteWire::AnthropicMessages, &mut again, ID).is_empty());
    }

    #[test]
    fn the_chat_fold_restores_content_and_adds_a_user_turn_after_tool_results() {
        let mut payload = json!({"messages": [
            {"role": "user", "content": "go"},
            {"role": "assistant", "content": format!("Running it.{NOTE_SEPARATOR}{}", note()),
             "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "sh", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": "ok"},
            {"role": "assistant", "content": note(),
             "tool_calls": [{"id": "call_2", "type": "function", "function": {"name": "sh", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "call_2", "content": "ok"}
        ]});
        let folded = fold_injected_notes(NoteWire::OpenAiChatCompletions, &mut payload, ID);
        assert_eq!(folded.len(), 2);
        let messages = payload["messages"].as_array().expect("messages");
        let roles: Vec<_> = messages.iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(
            roles,
            [
                "user",
                "assistant",
                "tool",
                "user",
                "assistant",
                "tool",
                "user"
            ]
        );
        assert_eq!(messages[1]["content"], "Running it.");
        assert_eq!(messages[4]["content"], Value::Null);
        assert_eq!(
            messages[3]["content"],
            json!(note()),
            "the note, exactly as delivered, with nothing around it"
        );
        assert_eq!(messages[6]["content"], json!(note()));
    }

    #[test]
    fn the_gemini_fold_restores_the_model_turn_inside_the_code_assist_envelope() {
        let mut payload = json!({"model": "gemini-2.5-pro", "request": {"contents": [
            {"role": "user", "parts": [{"text": "go"}]},
            {"role": "model", "parts": [
                {"text": format!("Running it.{NOTE_SEPARATOR}{}", note())},
                {"functionCall": {"name": "run_shell_command", "args": {"command": "ls"}},
                 "thoughtSignature": "sig"}
            ]},
            {"role": "user", "parts": [{"functionResponse": {"name": "run_shell_command",
                                                              "response": {"output": "ok"}}}]}
        ]}});
        let folded = fold_injected_notes(NoteWire::GeminiGenerateContent, &mut payload, ID);
        assert_eq!(
            folded,
            vec![FoldedNote {
                note_id: ID.into(),
                placed: true
            }]
        );
        let contents = &payload["request"]["contents"];
        assert_eq!(contents[1]["parts"][0], json!({"text": "Running it."}));
        assert_eq!(contents[1]["parts"][1]["thoughtSignature"], "sig");
        assert_eq!(
            contents[2]["parts"][1],
            json!({"text": folded_note_text(&note())})
        );
    }

    #[test]
    fn the_responses_fold_removes_the_note_item_and_adds_a_user_message() {
        let item_id = format!("{RESPONSES_NOTE_ITEM_PREFIX}00000000000000000000000000000001");
        let mut payload = json!({"input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "go"}]},
            {"type": "function_call", "call_id": "c1", "name": "sh", "arguments": "{}"},
            {"type": "message", "id": item_id, "role": "assistant",
             "content": [{"type": "output_text", "text": note(), "annotations": []}]},
            {"type": "function_call_output", "call_id": "c1", "output": "ok"}
        ]});
        let folded = fold_injected_notes(NoteWire::OpenAiResponses, &mut payload, ID);
        assert_eq!(folded.len(), 1);
        let types: Vec<_> = payload["input"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                format!(
                    "{}:{}",
                    item["type"].as_str().unwrap(),
                    item["role"].as_str().unwrap_or("")
                )
            })
            .collect();
        assert_eq!(
            types,
            [
                "message:user",
                "function_call:",
                "function_call_output:",
                "message:user"
            ]
        );
        assert!(!serde_json::to_string(&payload).unwrap().contains(RESPONSES_NOTE_ITEM_PREFIX));
    }

    /// A request replaying a note an earlier release delivered (begin and end
    /// markers carrying its id) is folded as that release folded it, lead
    /// line included, so a conversation resumed across the upgrade keeps its
    /// bytes.
    #[test]
    fn a_note_an_earlier_release_delivered_is_folded_with_its_lead() {
        let earlier = format!(
            "{EARLIER_NOTE_BEGIN_MARKER}{ID}]\nAdded to this response by Agent Harbor.\n  \
             done\n{EARLIER_NOTE_END_MARKER}{ID}]"
        );
        let mut payload = json!({"messages": [
            {"role": "user", "content": "go"},
            {"role": "assistant", "content": format!("Done.{NOTE_SEPARATOR}{earlier}")},
            {"role": "user", "content": "next"}
        ]});
        let folded =
            fold_injected_notes_where(NoteWire::OpenAiChatCompletions, &mut payload, &|text| {
                (text == earlier).then(|| ID.to_string())
            });
        assert_eq!(
            folded,
            vec![FoldedNote {
                note_id: ID.into(),
                placed: true
            }]
        );
        assert_eq!(payload["messages"][1]["content"], "Done.");
        assert_eq!(
            payload["messages"][2]["content"],
            json!(format!("{EARLIER_FOLDED_NOTE_LEAD}\n{earlier}"))
        );
    }

    /// The cheap test finds a note however the client encoded the request:
    /// the element tag verbatim, with its `<` JSON-escaped, or an earlier
    /// release's begin marker; and passes over a request with none.
    #[test]
    fn may_carry_note_sees_every_encoding_of_a_note() {
        let element = serde_json::to_vec(&json!({"text": note()})).expect("encode");
        assert!(may_carry_note(&element));
        let escaped = String::from_utf8(element).expect("utf-8").replace('<', "\\u003c");
        assert!(escaped.contains("\\u003charness-"), "{escaped}");
        assert!(may_carry_note(escaped.as_bytes()));
        assert!(may_carry_note(escaped.replace("u003c", "u003C").as_bytes()));
        assert!(may_carry_note(
            format!("{{\"text\":\"{EARLIER_NOTE_BEGIN_MARKER}{ID}]\"}}").as_bytes()
        ));
        assert!(!may_carry_note(
            br#"{"messages":[{"role":"user","content":"<harness>"}]}"#
        ));
    }
}
