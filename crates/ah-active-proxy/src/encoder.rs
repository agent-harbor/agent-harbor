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
//! `Arc` the assembler produced. A WebSocket message is its own payload, so
//! a re-encoded event is the spliced payload, sent as one message of the
//! same kind; an HTTP/2 body is re-encoded exactly like its HTTP/1.1 form.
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
//!   part the rest, and a correction with fewer characters than the run has
//!   parts — an empty correction of a one-part run included — cannot be
//!   encoded ([`EncodeError::TooFewCharacters`]). Every Gemini text value is
//!   such a fragment (SSE chunks, `streamGenerateContent` arrays, the Code
//!   Assist envelope and non-streaming bodies alike), so no Gemini text part
//!   is ever re-encoded as `""`;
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

use crate::event::{FrameCarrier, FrameKind, FrameRecord};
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
    /// A corrected Gemini text run has fewer characters than it has text
    /// parts (a single part and an empty correction included), so some part
    /// would be an empty `text` part, which Gemini CLI rejects together with
    /// the rest of its chunk. Omitting the part instead would not be a
    /// splice: it removes a JSON array element, and a chunk whose only part
    /// it is would be left with `parts: []`.
    #[error("{fragments} Gemini text parts cannot each carry part of {chars} characters")]
    TooFewCharacters {
        /// Text parts of the run (streamed or in one body).
        fragments: usize,
        /// Characters (Unicode scalar values) of the corrected text.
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
/// to the first, or, when `spread` (a Gemini text run), one character to
/// each later fragment and the rest to the first. A spread run must give
/// every one of its parts at least one character, so a content with fewer
/// characters than parts, including an empty content for a single part, is
/// [`EncodeError::TooFewCharacters`]: no Gemini text part is ever re-encoded
/// as `""`.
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
    let later: Vec<(FrameId, String)> = present.collect();
    if !spread {
        pieces.insert(first, content.to_owned());
        return Ok(pieces);
    }
    let fragments = later.len() + 1;
    let chars = content.chars().count();
    if chars < fragments {
        return Err(EncodeError::TooFewCharacters { fragments, chars });
    }
    let split = content
        .char_indices()
        .nth(chars - later.len())
        .map_or(content.len(), |(index, _)| index);
    pieces.insert(first, content[..split].to_owned());
    for (key, piece) in later.into_iter().zip(content[split..].chars()) {
        pieces.insert(key, piece.to_string());
    }
    Ok(pieces)
}

/// The decoded JSON payload of a frame that can carry representations: a
/// whole JSON body, the `data` of an SSE event, or a whole WebSocket
/// message.
fn payload_text(frame: &FrameRecord) -> Option<String> {
    let bytes = match (frame.carrier, &frame.kind) {
        (FrameCarrier::Body, FrameKind::JsonBody) => frame.raw.to_vec(),
        (FrameCarrier::Body, FrameKind::Event { .. } | FrameKind::UnknownEvent { .. }) => {
            sse::data_payload(&frame.raw, frame.span.start == 0)
        }
        (FrameCarrier::Message(_), FrameKind::Event { .. } | FrameKind::UnknownEvent { .. }) => {
            frame.raw.to_vec()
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
    // A JSON body and a WebSocket message are the payload itself; an SSE
    // event keeps every non-`data` line.
    Some(match (frame.carrier, &frame.kind) {
        (FrameCarrier::Body, FrameKind::Event { .. } | FrameKind::UnknownEvent { .. }) => {
            sse::replace_data(&frame.raw, frame.span.start == 0, rewritten.as_bytes())
        }
        _ => rewritten.into_bytes(),
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::Arc;
    use std::time::Instant;

    use super::*;
    use crate::event::AssemblyEvent;
    use crate::item::{Representation, TextItem, Transport};
    use crate::{AssemblyLimits, ItemAssembler, ItemSelection};

    fn keys(count: u64) -> Vec<(FrameId, String)> {
        (0..count)
            .map(|frame| {
                (
                    FrameId(frame),
                    format!("/candidates/0/content/parts/{frame}/text"),
                )
            })
            .collect()
    }

    /// The expected assignment: `pieces[i]` for the `i`-th present fragment.
    fn assigned(pieces: &[&str]) -> HashMap<(FrameId, String), String> {
        keys(pieces.len() as u64)
            .into_iter()
            .zip(pieces.iter().map(|piece| (*piece).to_owned()))
            .collect()
    }

    /// The exact assignment of every split: the first fragment carries all
    /// but the last `parts - 1` characters, which go one per later fragment
    /// in stream order; a Gemini run with fewer characters than parts — one
    /// part and no characters included — is the exact typed failure; any
    /// other format's first fragment carries the whole content and no later
    /// fragment is listed (it is re-encoded as `""`).
    #[test]
    fn split_fragments_assigns_exact_pieces_in_stream_order() {
        crate::test_log::run_logged(
            "split_fragments_assigns_exact_pieces_in_stream_order",
            |log| {
                let spread =
                    |content: &str, parts: u64| split_fragments(content, keys(parts), true);
                let cases: [(&str, u64, Result<HashMap<_, _>, EncodeError>); 13] = [
                    ("abcdef", 3, Ok(assigned(&["abcd", "e", "f"]))),
                    ("abcd", 3, Ok(assigned(&["ab", "c", "d"]))),
                    // Boundary: exactly one character per part.
                    ("abc", 3, Ok(assigned(&["a", "b", "c"]))),
                    ("x", 1, Ok(assigned(&["x"]))),
                    ("xyz", 1, Ok(assigned(&["xyz"]))),
                    ("ab", 2, Ok(assigned(&["a", "b"]))),
                    // Code points, not bytes or graphemes: a combining accent
                    // and an astral character are one character each.
                    (
                        "汉😀字e\u{301}",
                        3,
                        Ok(assigned(&["汉😀字", "e", "\u{301}"])),
                    ),
                    // One character short of the parts, down to none.
                    (
                        "ab",
                        3,
                        Err(EncodeError::TooFewCharacters {
                            fragments: 3,
                            chars: 2,
                        }),
                    ),
                    (
                        "a",
                        2,
                        Err(EncodeError::TooFewCharacters {
                            fragments: 2,
                            chars: 1,
                        }),
                    ),
                    (
                        "😀",
                        2,
                        Err(EncodeError::TooFewCharacters {
                            fragments: 2,
                            chars: 1,
                        }),
                    ),
                    (
                        "",
                        3,
                        Err(EncodeError::TooFewCharacters {
                            fragments: 3,
                            chars: 0,
                        }),
                    ),
                    (
                        "",
                        2,
                        Err(EncodeError::TooFewCharacters {
                            fragments: 2,
                            chars: 0,
                        }),
                    ),
                    // The defect: a one-part run corrected to nothing.
                    (
                        "",
                        1,
                        Err(EncodeError::TooFewCharacters {
                            fragments: 1,
                            chars: 0,
                        }),
                    ),
                ];
                for (content, parts, want) in cases {
                    let got = spread(content, parts);
                    let _ = writeln!(log, "spread {content:?} over {parts}: {got:?}");
                    assert_eq!(got, want, "spread {content:?} over {parts} parts");
                    if let Ok(pieces) = &got {
                        let mut joined = String::new();
                        for key in keys(parts) {
                            let piece = &pieces[&key];
                            assert!(!piece.is_empty(), "{key:?} is empty");
                            joined.push_str(piece);
                        }
                        assert_eq!(joined, content);
                    }
                }
                for (content, parts) in [("Hi there", 3), ("", 3), ("", 1), ("a", 2)] {
                    let got = split_fragments(content, keys(parts), false);
                    let _ = writeln!(log, "first-gets-all {content:?} over {parts}: {got:?}");
                    assert_eq!(got, Ok(assigned(&[content])), "{content:?} over {parts}");
                }
                for spread in [false, true] {
                    assert_eq!(
                        split_fragments("abc", Vec::new(), spread),
                        Ok(HashMap::new())
                    );
                }
            },
        );
    }

    /// Assemble a Gemini SSE body: every frame by id and the completed items.
    fn assemble(body: &str) -> (HashMap<FrameId, FrameRecord>, Vec<Arc<LogicalItem>>) {
        let mut assembler = ItemAssembler::new(
            WireFormat::GeminiGenerateContent,
            Transport::Sse,
            AssemblyLimits::default(),
            ItemSelection::ALL,
        );
        let now = Instant::now();
        let mut events = assembler.push(body.as_bytes(), now);
        events.extend(assembler.finish(now));
        let mut frames = HashMap::new();
        let mut items = Vec::new();
        for event in events {
            match event {
                AssemblyEvent::Frame(frame) => {
                    frames.insert(frame.id, frame);
                }
                AssemblyEvent::ItemCompleted(item) => items.push(item),
                _ => {}
            }
        }
        (frames, items)
    }

    /// A text part recorded twice for one item is still one part: the plan
    /// lists it once and the corrected run keeps every character.
    #[test]
    fn a_repeated_fragment_representation_is_one_part() {
        crate::test_log::run_logged("a_repeated_fragment_representation_is_one_part", |log| {
            let (frames, items) = assemble(concat!(
                "data: {\"candidates\": [{\"content\": {\"parts\": [{\"text\": \"Run\"}],",
                "\"role\": \"model\"},\"index\": 0}]}\r\n\r\n",
                "data: {\"candidates\": [{\"content\": {\"parts\": [{\"text\": \" it.\"}],",
                "\"role\": \"model\"},\"finishReason\": \"STOP\",\"index\": 0}]}\r\n\r\n",
            ));
            let [item] = items.as_slice() else {
                panic!("expected one text item, got {items:?}");
            };
            let mut corrected = LogicalItem::clone(item);
            corrected.body = ItemBody::Text(TextItem {
                channel: TextChannel::Output,
                text: "abc".to_owned(),
            });
            let deltas: Vec<Representation> = corrected
                .representations
                .iter()
                .filter(|r| r.role == RepresentationRole::Delta)
                .cloned()
                .collect();
            let [first, second] = deltas.as_slice() else {
                panic!("expected two text parts, got {deltas:?}");
            };
            corrected.representations.push(second.clone());
            corrected.representations.push(first.clone());
            let plan = CorrectionPlan::new(&corrected, |id| frames.get(&id))
                .unwrap_or_else(|error| panic!("unencodable: {error}"));
            let _ = writeln!(log, "plan: {:?}", plan.fragments);
            let want: HashMap<_, _> = [
                ((first.frame, first.pointer.clone()), "ab".to_owned()),
                ((second.frame, second.pointer.clone()), "c".to_owned()),
            ]
            .into();
            assert_eq!(plan.fragments, want);
        });
    }
}
