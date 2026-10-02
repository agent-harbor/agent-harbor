// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provider-shaped re-encoding of committed corrections.
//!
//! `specs/Active-Proxy.md` §"Provider protocol encoder": the encoder MUST
//! "regenerate every repeated representation of changed arguments; preserve
//! provider event ordering and terminal events; preserve IDs, `call_id`, item
//! type, and status; preserve unrelated fields byte-for-byte when feasible";
//! and "for an unchanged item, a byte-for-byte fast path is preferred".
//!
//! The M2a assembler already records, for every frame, each item
//! representation it carries (role and RFC 6901 pointer). Re-encoding is
//! therefore a splice: inside each frame that carries a corrected item, the
//! exact source span of every content-bearing JSON value of that item is
//! replaced, and every other byte of the frame is kept. No frame is added,
//! removed, or reordered, so SSE `event:` names, `id:` lines, Responses
//! `sequence_number`s, usage, and terminal events are untouched. A frame
//! that carries nothing of a corrected item is released as the very same
//! `Arc` the assembler produced.
//!
//! Each representation is classified once ([`classify`]):
//!
//! * a **fragment** (role `Delta`: Chat `function.arguments` and `content`
//!   deltas, Responses `delta`, Anthropic `partial_json` and `text_delta`,
//!   Gemini text parts) — the first fragment that is present in its frame
//!   carries the whole corrected content and every later fragment becomes
//!   `""`, so the fragments still concatenate to the content. A Gemini text
//!   run is the exception: Gemini CLI drops every chunk that has an empty
//!   non-thought `text` part, together with that chunk's other parts (a
//!   function call streamed beside the run's tail would vanish from its
//!   history), so there each later part carries one character and the first
//!   part the rest;
//! * a **whole** copy (roles `Snapshot`, `Terminal`, `ContentDone` whose
//!   pointer ends in a content field: Chat JSON `arguments` and `content`,
//!   Responses `.done` events and `output_item.done` / `content_part.done`
//!   fields, Responses JSON `output[]` fields, Anthropic JSON `input` and
//!   `text`, Gemini `functionCall.args`) — replaced by the complete content,
//!   as a JSON string, or as the JSON value itself for providers that carry
//!   arguments as a structured value (Anthropic `input`, Gemini `args`);
//! * an **echo** (role `Echo`: the Responses `response.completed` copy and a
//!   message's `output_item.done`) — the content field of the echoed object
//!   (`arguments`, `input`, `text`, or `refusal`) is replaced;
//! * container and terminal representations (`Start` objects,
//!   `finish_reason`, `content_block_stop`, part objects) carry no content of
//!   their own and are left untouched.

use std::collections::HashMap;

use crate::event::{FrameKind, FrameRecord};
use crate::item::{
    ArgumentCarrier, FrameId, ItemBody, ItemRef, LogicalItem, RepresentationRole, TextChannel,
    ToolInput, WireFormat,
};
use crate::json_span;
use crate::sse;

/// Last pointer tokens that name an item's complete content.
const CONTENT_FIELDS: [&str; 6] = ["arguments", "input", "args", "text", "refusal", "content"];

/// Why a committed candidate cannot be carried by the provider
/// representations of its item. The transaction then rolls back.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EncodeError {
    /// A complete copy of the content is represented at a pointer that does
    /// not exist in its frame (for example a Gemini `functionCall` without
    /// `args`), so it cannot be replaced without inventing a field.
    #[error("{frame} has no value at {pointer} to carry the corrected content")]
    MissingCarrier {
        /// Frame.
        frame: FrameId,
        /// Pointer.
        pointer: String,
    },
    /// No representation of the item can carry content (for example an
    /// Anthropic `tool_use` that streamed no `input_json_delta`).
    #[error("no representation of the item can carry the corrected content")]
    NoContentCarrier,
    /// A corrected Gemini text run has fewer characters than streamed
    /// parts, so some part would be an empty `text` part, which Gemini CLI
    /// rejects together with the rest of its chunk.
    #[error("{fragments} streamed text parts cannot each carry part of {chars} characters")]
    TooFewCharacters {
        /// Streamed parts of the run.
        fragments: usize,
        /// Characters of the corrected text.
        chars: usize,
    },
}

/// How a representation carries the item's content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Fragment,
    Whole,
    EchoField,
}

fn classify(role: RepresentationRole, pointer: &str) -> Option<Slot> {
    match role {
        RepresentationRole::Delta => Some(Slot::Fragment),
        RepresentationRole::Echo => Some(Slot::EchoField),
        RepresentationRole::Start => None,
        RepresentationRole::Snapshot
        | RepresentationRole::Terminal
        | RepresentationRole::ContentDone => {
            let last = pointer.rsplit('/').next().unwrap_or_default();
            CONTENT_FIELDS.contains(&last).then_some(Slot::Whole)
        }
    }
}

/// Everything needed to rewrite one corrected item in any frame.
#[derive(Clone, Debug)]
pub(crate) struct CorrectionPlan {
    /// The complete corrected content.
    content: String,
    /// Whether a whole copy is a JSON value rather than a JSON string.
    value: bool,
    /// Content field of an echoed item object.
    echo_field: &'static str,
    /// What each present fragment carries, by frame and pointer; a
    /// fragment that is not listed carries `""`.
    fragments: HashMap<(FrameId, String), String>,
}

impl CorrectionPlan {
    /// Plan the re-encoding of `corrected` (whose representations are the
    /// original item's) against the frames that represent it, failing when
    /// the content cannot be carried.
    pub(crate) fn new<'a>(
        corrected: &LogicalItem,
        frame_of: impl Fn(FrameId) -> Option<&'a FrameRecord>,
    ) -> Result<Self, EncodeError> {
        let (content, value, echo_field) = match &corrected.body {
            ItemBody::ToolCall(call) => match &call.input {
                ToolInput::Json(arguments) => (
                    arguments.text().to_owned(),
                    arguments.carrier() == ArgumentCarrier::JsonValue,
                    "arguments",
                ),
                ToolInput::Freeform { text } => (text.clone(), false, "input"),
            },
            ItemBody::Text(text) => (
                text.text.clone(),
                false,
                match text.channel {
                    TextChannel::Output => "text",
                    TextChannel::Refusal => "refusal",
                },
            ),
        };
        let mut present_fragments: Vec<(FrameId, String)> = Vec::new();
        let mut fragments = false;
        let mut wholes = false;
        for repr in &corrected.representations {
            let present = || {
                frame_of(repr.frame)
                    .and_then(payload_text)
                    .and_then(|payload| json_span::value_span(&payload, &repr.pointer))
                    .is_some()
            };
            match classify(repr.role, &repr.pointer) {
                Some(Slot::Fragment) => {
                    fragments = true;
                    let key = (repr.frame, repr.pointer.clone());
                    if !present_fragments.contains(&key) && present() {
                        present_fragments.push(key);
                    }
                }
                Some(Slot::Whole) => {
                    if !present() {
                        return Err(EncodeError::MissingCarrier {
                            frame: repr.frame,
                            pointer: repr.pointer.clone(),
                        });
                    }
                    wholes = true;
                }
                Some(Slot::EchoField) | None => {}
            }
        }
        if present_fragments.is_empty() && (fragments || !wholes) {
            return Err(EncodeError::NoContentCarrier);
        }
        let spread = corrected.format == WireFormat::GeminiGenerateContent
            && matches!(corrected.body, ItemBody::Text(_));
        let fragments = split_fragments(&content, present_fragments, spread)?;
        Ok(Self {
            content,
            value,
            echo_field,
            fragments,
        })
    }
}

/// Assign the content to the present fragments, in stream order: all of it
/// to the first, or, when `spread`, one character to each later fragment and
/// the rest to the first, so that no fragment is empty.
fn split_fragments(
    content: &str,
    present: Vec<(FrameId, String)>,
    spread: bool,
) -> Result<HashMap<(FrameId, String), String>, EncodeError> {
    let mut pieces = HashMap::new();
    let mut present = present.into_iter();
    let Some(first) = present.next() else {
        return Ok(pieces);
    };
    let rest: Vec<(FrameId, String)> = present.collect();
    if !spread || rest.is_empty() {
        pieces.insert(first, content.to_owned());
        return Ok(pieces);
    }
    let chars = content.chars().count();
    if chars <= rest.len() {
        return Err(EncodeError::TooFewCharacters {
            fragments: rest.len() + 1,
            chars,
        });
    }
    let split = content
        .char_indices()
        .nth(chars - rest.len())
        .map_or(content.len(), |(index, _)| index);
    pieces.insert(first, content[..split].to_owned());
    for (key, piece) in rest.into_iter().zip(content[split..].chars()) {
        pieces.insert(key, piece.to_string());
    }
    Ok(pieces)
}

/// The decoded JSON payload of a frame that can carry representations.
fn payload_text(frame: &FrameRecord) -> Option<String> {
    let bytes = match frame.kind {
        FrameKind::JsonBody => frame.raw.to_vec(),
        FrameKind::Event { .. } | FrameKind::UnknownEvent { .. } => {
            sse::data_payload(&frame.raw, frame.span.start == 0)
        }
        _ => return None,
    };
    String::from_utf8(bytes).ok()
}

fn json_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}

/// Re-encode `frame` with every committed correction it carries. Returns
/// `None` when the frame's bytes are unchanged.
pub(crate) fn encode_frame(
    frame: &FrameRecord,
    plans: &HashMap<ItemRef, CorrectionPlan>,
) -> Option<Vec<u8>> {
    let mut slots = frame
        .carries
        .iter()
        .filter_map(|carried| {
            let plan = plans.get(&carried.item)?;
            let slot = classify(carried.role, &carried.pointer)?;
            Some((plan, slot, carried.pointer.as_str()))
        })
        .peekable();
    slots.peek()?;
    let payload = payload_text(frame)?;
    let mut splices: Vec<(usize, usize, String)> = Vec::new();
    for (plan, slot, pointer) in slots {
        let (pointer, text) = match slot {
            Slot::Fragment => {
                let fragment =
                    plan.fragments.get(&(frame.id, pointer.to_owned())).map_or("", String::as_str);
                (pointer.to_owned(), json_string(fragment))
            }
            Slot::Whole if plan.value => (pointer.to_owned(), plan.content.clone()),
            Slot::Whole => (pointer.to_owned(), json_string(&plan.content)),
            Slot::EchoField => (
                format!("{pointer}/{}", plan.echo_field),
                json_string(&plan.content),
            ),
        };
        if let Some((start, end)) = json_span::value_span(&payload, &pointer) {
            splices.push((start, end, text));
        }
    }
    splices.sort_by_key(|(start, _, _)| *start);
    splices.dedup_by_key(|(start, _, _)| *start);
    let mut rewritten = payload.clone();
    for (start, end, text) in splices.into_iter().rev() {
        rewritten.replace_range(start..end, &text);
    }
    if rewritten == payload {
        return None;
    }
    Some(match frame.kind {
        FrameKind::JsonBody => rewritten.into_bytes(),
        _ => sse::replace_data(&frame.raw, frame.span.start == 0, rewritten.as_bytes()),
    })
}
