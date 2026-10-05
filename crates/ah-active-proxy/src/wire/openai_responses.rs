// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenAI Responses decoder.
//!
//! Streaming events (<https://platform.openai.com/docs/api-reference/responses-streaming>)
//! represent one function call up to five times: `response.output_item.added`,
//! `response.function_call_arguments.delta` fragments,
//! `response.function_call_arguments.done`, `response.output_item.done`, and
//! the item inside `response.completed.output`. Every representation is
//! attributed to the item keyed by its provider `item_id`, and each later
//! representation must equal the assembled arguments. The item completes at
//! `response.output_item.done`; the `response.completed` copy is an echo.
//!
//! `custom_tool_call` items (free-form input, e.g. Codex `apply_patch`) use
//! `response.custom_tool_call_input.delta` / `.done`. Message text parts are
//! keyed by `(item_id, content_index)` and complete at
//! `response.content_part.done`. Reasoning and hosted-tool items are opaque.
//!
//! Non-streaming bodies carry the same items in `output[]`
//! (<https://platform.openai.com/docs/api-reference/responses/object>).

use serde_json::Value;

use super::{array_field, normalize_usage, str_field, u32_field};
use crate::assembler::{Field, FrameCx, Key, OpenSpec, Outcome};
use crate::event::{FrameKind, ItemFailureKind};
use crate::item::{
    ArgumentCarrier, ItemPosition, LifecycleKind, RepresentationRole, TextChannel, WireFormat,
};

#[derive(Debug, Default)]
pub(crate) struct ResponsesDecoder;

/// Tool-call item types and the field carrying their input.
fn tool_shape(item_type: &str) -> Option<(&'static str, Option<ArgumentCarrier>)> {
    match item_type {
        "function_call" => Some(("arguments", Some(ArgumentCarrier::JsonString))),
        "custom_tool_call" => Some(("input", None)),
        _ => None,
    }
}

fn text_channel(part_type: &str) -> Option<(TextChannel, &'static str)> {
    match part_type {
        "output_text" => Some((TextChannel::Output, "text")),
        "refusal" => Some((TextChannel::Refusal, "refusal")),
        _ => None,
    }
}

fn tool_spec(item: &Value, carrier: Option<ArgumentCarrier>) -> OpenSpec {
    OpenSpec::Tool {
        name: str_field(item, "name").unwrap_or_default().to_owned(),
        carrier,
    }
}

/// Outcome of an item's `status` in its terminal representation.
fn status_outcome(item: &Value) -> Outcome {
    match str_field(item, "status") {
        Some("completed") | None => Outcome::Complete,
        Some("incomplete") => Outcome::Fail(ItemFailureKind::Truncated {
            detail: "item status incomplete".to_owned(),
        }),
        Some(other) => Outcome::Fail(ItemFailureKind::ProviderTerminated {
            reason: format!("item status {other}"),
        }),
    }
}

fn output_index(value: &Value) -> u32 {
    u32_field(value, "output_index").unwrap_or(0)
}

impl ResponsesDecoder {
    pub(crate) fn decode_event(
        &mut self,
        cx: &mut FrameCx<'_>,
        event: Option<&str>,
        data: &Value,
    ) -> FrameKind {
        let Some(ty) = str_field(data, "type") else {
            return FrameKind::UnknownEvent {
                event: event.map(str::to_owned),
                data_type: None,
            };
        };
        match ty {
            "response.created" | "response.in_progress" | "response.queued" => {
                let response = data.get("response").unwrap_or(&Value::Null);
                cx.set_response_id(str_field(response, "id").map(str::to_owned));
                let kind = if ty == "response.created" {
                    LifecycleKind::ResponseStarted
                } else {
                    LifecycleKind::ResponseInProgress
                };
                cx.lifecycle(kind, str_field(response, "status").map(str::to_owned));
            }
            "response.output_item.added" => {
                if let Some(item) = data.get("item") {
                    added(cx, item, output_index(data), "/item");
                }
            }
            "response.output_item.done" => {
                if let Some(item) = data.get("item") {
                    settle(cx, item, output_index(data), "/item");
                }
            }
            "response.function_call_arguments.delta" | "response.custom_tool_call_input.delta" => {
                // The spec only shapes the failed orphan slot created when the
                // item's `output_item.added` was never seen.
                if let Some(key) = item_key(data) {
                    let delta = str_field(data, "delta").unwrap_or_default();
                    cx.append(&key, tool_spec(data, None), delta, "/delta");
                }
            }
            "response.function_call_arguments.done" | "response.custom_tool_call_input.done" => {
                let field = if ty == "response.function_call_arguments.done" {
                    "arguments"
                } else {
                    "input"
                };
                if let Some(key) = item_key(data) {
                    if let Some(name) = str_field(data, "name") {
                        cx.check_field(&key, Field::Name, name);
                    }
                    let content = str_field(data, field).unwrap_or_default();
                    let pointer = format!("/{field}");
                    cx.snapshot(
                        &key,
                        tool_spec(data, None),
                        content,
                        RepresentationRole::ContentDone,
                        &pointer,
                    );
                }
            }
            "response.content_part.added" => part_added(cx, data),
            "response.output_text.delta" | "response.refusal.delta" => {
                // As above, the channel only shapes a failed orphan slot.
                if let Some(key) = part_key(data) {
                    let delta = str_field(data, "delta").unwrap_or_default();
                    let orphan = OpenSpec::Text {
                        channel: TextChannel::Output,
                    };
                    cx.append(&key, orphan, delta, "/delta");
                }
            }
            "response.output_text.done" | "response.refusal.done" => {
                let field = if ty == "response.output_text.done" {
                    "text"
                } else {
                    "refusal"
                };
                if let Some(key) = part_key(data) {
                    let text = str_field(data, field).unwrap_or_default();
                    let pointer = format!("/{field}");
                    let orphan = OpenSpec::Text {
                        channel: TextChannel::Output,
                    };
                    cx.snapshot(
                        &key,
                        orphan,
                        text,
                        RepresentationRole::ContentDone,
                        &pointer,
                    );
                }
            }
            "response.content_part.done" => part_done(cx, data),
            // `response.completed`, `.incomplete`, `.failed` and `error`:
            // the one list the bypass also reads (`terminal_event_type`).
            _ if is_terminal_type(ty) => {
                if ty == "error" {
                    let reason = str_field(data, "message")
                        .or_else(|| str_field(data, "code"))
                        .unwrap_or("error")
                        .to_owned();
                    cx.lifecycle(LifecycleKind::ProviderError, Some(reason.clone()));
                    cx.fail_all_open(&ItemFailureKind::ProviderTerminated { reason });
                } else {
                    response_terminal(cx, ty, data);
                }
            }
            // Annotations decorate finished text without changing it.
            "response.output_text.annotation.added" => {}
            _ if is_modelled_opaque(ty) => fail_if_references_open_item(cx, ty, data),
            _ => {
                fail_if_references_open_item(cx, ty, data);
                return FrameKind::UnknownEvent {
                    event: event.map(str::to_owned),
                    data_type: Some(ty.to_owned()),
                };
            }
        }
        FrameKind::Event {
            event: event.map(str::to_owned),
            data_type: ty.to_owned(),
        }
    }

    pub(crate) fn decode_body(&mut self, cx: &mut FrameCx<'_>, body: &Value) {
        if let Some(error) = body.get("error").filter(|e| e.is_object()) {
            let reason = str_field(error, "message").unwrap_or("error").to_owned();
            cx.lifecycle(LifecycleKind::ProviderError, Some(reason));
            return;
        }
        cx.set_response_id(str_field(body, "id").map(str::to_owned));
        cx.lifecycle(
            LifecycleKind::ResponseStarted,
            str_field(body, "status").map(str::to_owned),
        );
        for (index, item) in array_field(body, "output").iter().enumerate() {
            let index = u32::try_from(index).unwrap_or(u32::MAX);
            settle(cx, item, index, &format!("/output/{index}"));
        }
        finish_response(cx, str_field(body, "status").unwrap_or("completed"), body);
    }
}

/// Hosted-tool and reasoning events the decoder understands as opaque.
fn is_modelled_opaque(ty: &str) -> bool {
    [
        "response.reasoning_summary_part.",
        "response.reasoning_summary_text.",
        "response.reasoning_text.",
        "response.web_search_call.",
        "response.file_search_call.",
        "response.image_generation_call.",
        "response.code_interpreter_call",
        "response.mcp_",
    ]
    .iter()
    .any(|prefix| ty.starts_with(prefix))
}

/// An event the decoder does not assemble that names an open eligible item
/// makes that item's completeness unprovable.
fn fail_if_references_open_item(cx: &mut FrameCx<'_>, ty: &str, data: &Value) {
    let mut keys = Vec::new();
    if let Some(key) = item_key(data) {
        keys.push(key);
    }
    if let Some(key) = part_key(data) {
        keys.push(key);
    }
    for key in keys {
        if cx.is_open(&key) {
            let kind = ItemFailureKind::UnknownRepresentation {
                event_type: ty.to_owned(),
            };
            cx.terminal(&key, RepresentationRole::Delta, "", Outcome::Fail(kind));
        }
    }
}

fn item_key(data: &Value) -> Option<Key> {
    str_field(data, "item_id").map(|id| Key::Item(id.to_owned()))
}

fn part_key(data: &Value) -> Option<Key> {
    Some(Key::ItemPart {
        item_id: str_field(data, "item_id")?.to_owned(),
        content_index: u32_field(data, "content_index")?,
    })
}

fn added(cx: &mut FrameCx<'_>, item: &Value, output_index: u32, pointer: &str) {
    let item_type = str_field(item, "type").unwrap_or_default();
    let Some(id) = str_field(item, "id") else {
        return;
    };
    let key = Key::Item(id.to_owned());
    let Some((field, carrier)) = tool_shape(item_type) else {
        // Messages are containers (their parts are keyed separately);
        // reasoning and hosted tools are opaque.
        cx.ignore(key);
        return;
    };
    let identity = cx.identity(
        Some(id.to_owned()),
        str_field(item, "call_id").map(str::to_owned),
        ItemPosition {
            choice: 0,
            index: output_index,
            content_index: None,
        },
    );
    let spec = tool_spec(item, carrier);
    if identity.call_id.is_none() || str_field(item, "name").is_none() {
        cx.unsupported(
            key,
            identity,
            spec,
            format!("{item_type} without call_id or name"),
            pointer,
        );
        return;
    }
    if !cx.open(
        key.clone(),
        identity,
        spec.clone(),
        RepresentationRole::Start,
        pointer,
    ) {
        return;
    }
    let initial = str_field(item, field).unwrap_or_default();
    if !initial.is_empty() {
        cx.append(&key, spec, initial, &format!("{pointer}/{field}"));
    }
}

/// An item's complete representation: its own `output_item.done`, a
/// non-streaming `output[]` entry, or the `response.completed` copy.
fn settle(cx: &mut FrameCx<'_>, item: &Value, output_index: u32, pointer: &str) {
    let item_type = str_field(item, "type").unwrap_or_default();
    let Some(id) = str_field(item, "id") else {
        return;
    };
    if item_type == "message" {
        settle_message(cx, item, id, output_index, pointer);
        return;
    }
    let key = Key::Item(id.to_owned());
    let Some((field, carrier)) = tool_shape(item_type) else {
        cx.ignore(key);
        return;
    };
    let spec = tool_spec(item, carrier);
    let content_pointer = format!("{pointer}/{field}");
    let content = str_field(item, field);
    // A key that routes to an ignored item (a reasoning item's id) is not
    // this call's own slot: `open` below fails the call as reusing it.
    if cx.has_slot(&key) {
        if let Some(name) = str_field(item, "name") {
            cx.check_field(&key, Field::Name, name);
        }
        if let Some(call_id) = str_field(item, "call_id") {
            cx.check_field(&key, Field::CallId, call_id);
        }
        if !cx.is_open(&key) {
            cx.echo(&key, content, pointer);
            return;
        }
    } else {
        let identity = cx.identity(
            Some(id.to_owned()),
            str_field(item, "call_id").map(str::to_owned),
            ItemPosition {
                choice: 0,
                index: output_index,
                content_index: None,
            },
        );
        if identity.call_id.is_none() || str_field(item, "name").is_none() {
            cx.unsupported(
                key,
                identity,
                spec,
                format!("{item_type} without call_id or name"),
                pointer,
            );
            return;
        }
        if !cx.open(
            key.clone(),
            identity,
            spec.clone(),
            RepresentationRole::Snapshot,
            pointer,
        ) {
            return;
        }
    }
    let Some(content) = content else {
        let kind = ItemFailureKind::InconsistentRepresentation {
            detail: format!("{item_type} {id} completed without {field}"),
        };
        cx.terminal(
            &key,
            RepresentationRole::Terminal,
            pointer,
            Outcome::Fail(kind),
        );
        return;
    };
    cx.snapshot(
        &key,
        spec,
        content,
        RepresentationRole::Terminal,
        &content_pointer,
    );
    cx.terminal(
        &key,
        RepresentationRole::Terminal,
        pointer,
        status_outcome(item),
    );
}

fn settle_message(cx: &mut FrameCx<'_>, item: &Value, id: &str, output_index: u32, pointer: &str) {
    cx.ignore(Key::Item(id.to_owned()));
    for (ci, part) in array_field(item, "content").iter().enumerate() {
        let Some((channel, field)) = text_channel(str_field(part, "type").unwrap_or_default())
        else {
            continue;
        };
        let content_index = u32::try_from(ci).unwrap_or(u32::MAX);
        let key = Key::ItemPart {
            item_id: id.to_owned(),
            content_index,
        };
        let part_pointer = format!("{pointer}/content/{ci}");
        let text = str_field(part, field).unwrap_or_default();
        let spec = OpenSpec::Text { channel };
        if cx.has_slot(&key) && !cx.is_open(&key) {
            cx.echo(&key, Some(text), &part_pointer);
            continue;
        }
        if !cx.has_slot(&key) {
            let identity = cx.identity(
                Some(id.to_owned()),
                None,
                ItemPosition {
                    choice: 0,
                    index: output_index,
                    content_index: Some(content_index),
                },
            );
            if !cx.open(
                key.clone(),
                identity,
                spec.clone(),
                RepresentationRole::Snapshot,
                &part_pointer,
            ) {
                continue;
            }
        }
        cx.snapshot(
            &key,
            spec,
            text,
            RepresentationRole::Terminal,
            &format!("{part_pointer}/{field}"),
        );
        cx.terminal(
            &key,
            RepresentationRole::Terminal,
            &part_pointer,
            status_outcome(item),
        );
    }
}

fn part_added(cx: &mut FrameCx<'_>, data: &Value) {
    let Some(key @ Key::ItemPart { .. }) = part_key(data) else {
        return;
    };
    let Key::ItemPart {
        item_id,
        content_index,
    } = &key
    else {
        return;
    };
    let part = data.get("part").unwrap_or(&Value::Null);
    let Some((channel, field)) = text_channel(str_field(part, "type").unwrap_or_default()) else {
        cx.ignore(key);
        return;
    };
    let identity = cx.identity(
        Some(item_id.clone()),
        None,
        ItemPosition {
            choice: 0,
            index: output_index(data),
            content_index: Some(*content_index),
        },
    );
    let spec = OpenSpec::Text { channel };
    if !cx.open(
        key.clone(),
        identity,
        spec.clone(),
        RepresentationRole::Start,
        "/part",
    ) {
        return;
    }
    let initial = str_field(part, field).unwrap_or_default();
    if !initial.is_empty() {
        cx.append(&key, spec, initial, &format!("/part/{field}"));
    }
}

fn part_done(cx: &mut FrameCx<'_>, data: &Value) {
    let Some(key) = part_key(data) else {
        return;
    };
    let part = data.get("part").unwrap_or(&Value::Null);
    let Some((channel, field)) = text_channel(str_field(part, "type").unwrap_or_default()) else {
        return;
    };
    let text = str_field(part, field).unwrap_or_default();
    cx.snapshot(
        &key,
        OpenSpec::Text { channel },
        text,
        RepresentationRole::Terminal,
        &format!("/part/{field}"),
    );
    cx.terminal(
        &key,
        RepresentationRole::Terminal,
        "/part",
        Outcome::Complete,
    );
}

/// Event types after which the provider sends nothing more for the
/// response: the three [`response_terminal`] events and `error`. The decoder
/// dispatches on this list ([`ResponsesDecoder::decode_event`]) and every
/// message it does not decode is judged by it ([`terminal_event_type`]), so
/// the two cannot disagree on which events end a response.
const TERMINAL_EVENT_TYPES: [&str; 4] = [
    "response.completed",
    "response.incomplete",
    "response.failed",
    "error",
];

/// The entry of [`TERMINAL_EVENT_TYPES`] equal to `ty`.
fn terminal_type(ty: &str) -> Option<&'static str> {
    TERMINAL_EVENT_TYPES.into_iter().find(|terminal| *terminal == ty)
}

fn is_terminal_type(ty: &str) -> bool {
    terminal_type(ty).is_some()
}

/// The terminal event type of a whole event payload, or `None` when it is
/// not response-terminal, judged exactly as the decoder judges it but
/// without building the document. It decides the end of a WebSocket
/// response at a message the decoder does not decode: one that already
/// failed its stream (possibly over the frame limit), and one the decoder
/// refused as undecodable (over the depth or token limit).
///
/// The decoder parses the payload as UTF-8 into a plain [`Value`]
/// (`crate::plain_json`) and reads `str_field(&value, "type")`: the payload
/// must be one valid JSON document, its top level an object (an array, a
/// string or any other value is never an event), the last of duplicate
/// `type` members wins, and only a string counts. Every key is an ordinary
/// key on both sides: neither the decoder nor this walk lets serde_json's
/// `$serde_json::private::RawValue` key replace an object by the document
/// in its string. [`EventHead`] walks every value through the same
/// `deserialize_any` path the plain [`Value`] takes, so the same syntax, UTF-8,
/// escape, number-range and nesting checks reject the same payloads (every
/// string, key or value, is parsed and so UTF-8-validated; any other
/// non-ASCII byte is a syntax error), but keeps nothing beyond one entry of
/// the list; a `serde_json` scratch buffer for escaped strings is the only
/// allocation. The decoder's resource limits (`max_frame_bytes`, depth,
/// tokens) are deliberately not applied: the message may be the one over a
/// limit, which is why the decoder did not decode it.
pub(crate) fn terminal_event_type(payload: &[u8]) -> Option<&'static str> {
    serde_json::from_slice::<EventHead>(payload).ok().and_then(|head| head.terminal)
}

/// The decoder's view of an event's top level: the terminal event type its
/// (last) `type` member names, if any. Deserializes from an object only.
struct EventHead {
    terminal: Option<&'static str>,
}

/// One JSON value, walked and discarded. For a string it records whether it
/// is the key `type` and which terminal event type it is; every other value
/// records neither ([`Walked::OTHER`]).
struct Walked {
    is_type_key: bool,
    terminal_type: Option<&'static str>,
}

impl Walked {
    const OTHER: Self = Self {
        is_type_key: false,
        terminal_type: None,
    };
}

impl<'de> serde::Deserialize<'de> for EventHead {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct HeadVisitor;
        impl<'de> serde::de::Visitor<'de> for HeadVisitor {
            type Value = EventHead;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an event object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<EventHead, A::Error> {
                let mut terminal = None;
                while let Some(key) = map.next_key::<Walked>()? {
                    let value = map.next_value::<Walked>()?;
                    if key.is_type_key {
                        terminal = value.terminal_type;
                    }
                }
                Ok(EventHead { terminal })
            }
        }
        deserializer.deserialize_any(HeadVisitor)
    }
}

impl<'de> serde::Deserialize<'de> for Walked {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct WalkVisitor;
        impl<'de> serde::de::Visitor<'de> for WalkVisitor {
            type Value = Walked;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }

            fn visit_bool<E>(self, _: bool) -> Result<Walked, E> {
                Ok(Walked::OTHER)
            }

            fn visit_i64<E>(self, _: i64) -> Result<Walked, E> {
                Ok(Walked::OTHER)
            }

            fn visit_u64<E>(self, _: u64) -> Result<Walked, E> {
                Ok(Walked::OTHER)
            }

            fn visit_f64<E>(self, _: f64) -> Result<Walked, E> {
                Ok(Walked::OTHER)
            }

            fn visit_unit<E>(self) -> Result<Walked, E> {
                Ok(Walked::OTHER)
            }

            fn visit_str<E>(self, text: &str) -> Result<Walked, E> {
                Ok(Walked {
                    is_type_key: text == "type",
                    terminal_type: terminal_type(text),
                })
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Walked, A::Error> {
                while seq.next_element::<Walked>()?.is_some() {}
                Ok(Walked::OTHER)
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Walked, A::Error> {
                while map.next_entry::<Walked, Walked>()?.is_some() {}
                Ok(Walked::OTHER)
            }
        }
        deserializer.deserialize_any(WalkVisitor)
    }
}

fn response_terminal(cx: &mut FrameCx<'_>, ty: &str, data: &Value) {
    let response = data.get("response").unwrap_or(&Value::Null);
    cx.set_response_id(str_field(response, "id").map(str::to_owned));
    for (index, item) in array_field(response, "output").iter().enumerate() {
        let index = u32::try_from(index).unwrap_or(u32::MAX);
        settle(cx, item, index, &format!("/response/output/{index}"));
    }
    let status = match ty {
        "response.incomplete" => "incomplete",
        "response.failed" => "failed",
        _ => "completed",
    };
    finish_response(cx, status, response);
}

/// Response-level terminal: lifecycle, usage, and failure of every item that
/// never reached its own terminal representation.
fn finish_response(cx: &mut FrameCx<'_>, status: &str, response: &Value) {
    let (kind, failure) = match status {
        "incomplete" => {
            let reason = response
                .pointer("/incomplete_details/reason")
                .and_then(Value::as_str)
                .unwrap_or("incomplete");
            (
                LifecycleKind::ResponseIncomplete,
                ItemFailureKind::Truncated {
                    detail: format!("response incomplete: {reason}"),
                },
            )
        }
        "failed" | "cancelled" => {
            let reason = response
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or(status)
                .to_owned();
            (
                LifecycleKind::ResponseFailed,
                ItemFailureKind::ProviderTerminated { reason },
            )
        }
        _ => (
            LifecycleKind::ResponseCompleted,
            ItemFailureKind::Truncated {
                detail: "response completed before the item's terminal event".to_owned(),
            },
        ),
    };
    if let Some(usage) = response.get("usage").filter(|u| u.is_object()) {
        cx.usage(usage, normalize_usage(WireFormat::OpenAiResponses, usage));
    }
    cx.lifecycle(kind, Some(status.to_owned()));
    cx.fail_all_open(&failure);
}
