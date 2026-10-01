// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Anthropic Messages decoder.
//!
//! Streaming (<https://docs.anthropic.com/en/docs/build-with-claude/streaming>):
//! a `tool_use` content block opens with `content_block_start` (its `input`
//! is always `{}`), receives `input_json_delta.partial_json` fragments keyed by
//! the block `index`, and ends with `content_block_stop`. The final input is
//! the concatenation of the fragments, or the start event's `input` when no
//! fragment was sent.
//!
//! A `content_block_stop` does not prove the block was complete: when the
//! model hits `max_tokens` inside a block, the provider still stops the block
//! and reports the cut only in the later `message_delta.stop_reason`. A
//! stopped block therefore completes only once a *later* block starts (the
//! model continued past it) or `message_delta` reports a stop reason other
//! than a cutoff. Otherwise the item fails as truncated rather than being
//! handed onward with partial input.
//!
//! Non-streaming bodies carry `content[]` blocks with structured `input`
//! (<https://docs.anthropic.com/en/api/messages>); the same completion rule
//! applies to the last block.

use std::collections::HashMap;

use serde_json::Value;

use super::{array_field, normalize_usage, str_field, u32_field};
use crate::assembler::{FrameCx, Key, OpenSpec, Outcome};
use crate::event::{FrameKind, ItemFailureKind};
use crate::item::{
    ArgumentCarrier, ItemPosition, LifecycleKind, RepresentationRole, TextChannel, WireFormat,
};

#[derive(Debug, Default)]
pub(crate) struct AnthropicDecoder {
    /// Exact `input` text of each `tool_use` start event, by block index.
    start_inputs: HashMap<u32, String>,
}

fn tool_spec(name: &str) -> OpenSpec {
    OpenSpec::Tool {
        name: name.to_owned(),
        carrier: Some(ArgumentCarrier::JsonValue),
    }
}

const TEXT: OpenSpec = OpenSpec::Text {
    channel: TextChannel::Output,
};

/// Resolution of the last stopped block by the message stop reason.
/// <https://docs.anthropic.com/en/api/handling-stop-reasons>
fn stop_outcome(reason: Option<&str>) -> Outcome {
    match reason {
        Some(reason @ ("max_tokens" | "model_context_window_exceeded")) => {
            Outcome::Fail(ItemFailureKind::Truncated {
                detail: format!("stop_reason {reason}"),
            })
        }
        Some("refusal") => Outcome::Fail(ItemFailureKind::ProviderTerminated {
            reason: "stop_reason refusal".to_owned(),
        }),
        Some(_) => Outcome::Complete,
        None => Outcome::Fail(ItemFailureKind::Truncated {
            detail: "message has no stop_reason".to_owned(),
        }),
    }
}

fn block_identity(cx: &FrameCx<'_>, block: &Value, index: u32) -> crate::item::ItemIdentity {
    cx.identity(
        None,
        str_field(block, "id").map(str::to_owned),
        ItemPosition {
            choice: 0,
            index,
            content_index: None,
        },
    )
}

fn provider_error(cx: &mut FrameCx<'_>, error: &Value) {
    let reason = str_field(error, "type")
        .or_else(|| str_field(error, "message"))
        .unwrap_or("error")
        .to_owned();
    cx.lifecycle(LifecycleKind::ProviderError, Some(reason.clone()));
    cx.fail_all_open(&ItemFailureKind::ProviderTerminated { reason });
}

impl AnthropicDecoder {
    pub(crate) fn decode_event(
        &mut self,
        cx: &mut FrameCx<'_>,
        event: Option<&str>,
        data: &Value,
        text: &str,
    ) -> FrameKind {
        let Some(ty) = str_field(data, "type") else {
            return FrameKind::UnknownEvent {
                event: event.map(str::to_owned),
                data_type: None,
            };
        };
        match ty {
            "message_start" => {
                let message = data.get("message").unwrap_or(&Value::Null);
                cx.set_response_id(str_field(message, "id").map(str::to_owned));
                cx.lifecycle(LifecycleKind::ResponseStarted, None);
                if let Some(usage) = message.get("usage").filter(|u| u.is_object()) {
                    cx.usage(usage, normalize_usage(WireFormat::AnthropicMessages, usage));
                }
            }
            "content_block_start" => {
                let Some(index) = u32_field(data, "index") else {
                    return unknown(event, ty);
                };
                // A new block proves every stopped block before it was not cut.
                for key in cx.awaiting_keys() {
                    cx.resolve_awaiting(&key, Outcome::Complete);
                }
                let block = data.get("content_block").unwrap_or(&Value::Null);
                let key = Key::Block(index);
                match str_field(block, "type") {
                    Some("tool_use") => {
                        let identity = block_identity(cx, block, index);
                        let name = str_field(block, "name");
                        if identity.call_id.is_none() || name.is_none() {
                            cx.unsupported(
                                key,
                                identity,
                                tool_spec(name.unwrap_or_default()),
                                "tool_use without id or name".to_owned(),
                                "/content_block",
                            );
                        } else if cx.open(
                            key,
                            identity,
                            tool_spec(name.unwrap_or_default()),
                            RepresentationRole::Start,
                            "/content_block",
                        ) {
                            let input = cx
                                .raw_text(text, "/content_block/input")
                                .unwrap_or_else(|| "{}".to_owned());
                            self.start_inputs.insert(index, input);
                        }
                    }
                    Some("text") => {
                        let identity = block_identity(cx, block, index);
                        if cx.open(
                            key.clone(),
                            identity,
                            TEXT,
                            RepresentationRole::Start,
                            "/content_block",
                        ) {
                            let initial = str_field(block, "text").unwrap_or_default();
                            if !initial.is_empty() {
                                cx.append(&key, TEXT, initial, "/content_block/text");
                            }
                        }
                    }
                    // thinking, redacted_thinking, server_tool_use, and
                    // provider-executed tool results are opaque.
                    _ => cx.ignore(key),
                }
            }
            "content_block_delta" => {
                let Some(index) = u32_field(data, "index") else {
                    return unknown(event, ty);
                };
                let key = Key::Block(index);
                let delta = data.get("delta").unwrap_or(&Value::Null);
                match str_field(delta, "type") {
                    Some("input_json_delta") => {
                        let fragment = str_field(delta, "partial_json").unwrap_or_default();
                        cx.append(&key, tool_spec(""), fragment, "/delta/partial_json");
                    }
                    Some("text_delta") => {
                        let fragment = str_field(delta, "text").unwrap_or_default();
                        cx.append(&key, TEXT, fragment, "/delta/text");
                    }
                    other => {
                        if cx.is_open(&key) {
                            let kind = ItemFailureKind::UnknownRepresentation {
                                event_type: format!("{ty}:{}", other.unwrap_or("untyped")),
                            };
                            cx.terminal(
                                &key,
                                RepresentationRole::Delta,
                                "/delta",
                                Outcome::Fail(kind),
                            );
                        }
                    }
                }
            }
            "content_block_stop" => {
                let Some(index) = u32_field(data, "index") else {
                    return unknown(event, ty);
                };
                let key = Key::Block(index);
                if let Some(input) = self.start_inputs.remove(&index) {
                    cx.default_content(&key, &input);
                }
                cx.terminal(
                    &key,
                    RepresentationRole::Terminal,
                    "",
                    Outcome::AwaitConfirmation,
                );
            }
            "message_delta" => {
                let reason = data.pointer("/delta/stop_reason").and_then(Value::as_str);
                if let Some(reason) = reason {
                    cx.lifecycle(LifecycleKind::FinishReason, Some(reason.to_owned()));
                    for key in cx.awaiting_keys() {
                        cx.resolve_awaiting(&key, stop_outcome(Some(reason)));
                    }
                }
                if let Some(usage) = data.get("usage").filter(|u| u.is_object()) {
                    cx.usage(usage, normalize_usage(WireFormat::AnthropicMessages, usage));
                }
                if reason.is_some() {
                    cx.fail_all_open(&ItemFailureKind::Truncated {
                        detail: "message ended before content_block_stop".to_owned(),
                    });
                }
            }
            "message_stop" => {
                cx.lifecycle(LifecycleKind::ResponseCompleted, None);
                cx.fail_all_open(&ItemFailureKind::Truncated {
                    detail: "message_stop without a confirming stop_reason".to_owned(),
                });
            }
            "ping" => cx.lifecycle(LifecycleKind::KeepAlive, None),
            "error" => provider_error(cx, data.get("error").unwrap_or(&Value::Null)),
            _ => {
                if let Some(index) = u32_field(data, "index") {
                    let key = Key::Block(index);
                    if cx.is_open(&key) {
                        let kind = ItemFailureKind::UnknownRepresentation {
                            event_type: ty.to_owned(),
                        };
                        cx.terminal(&key, RepresentationRole::Delta, "", Outcome::Fail(kind));
                    }
                }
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

    pub(crate) fn decode_body(&mut self, cx: &mut FrameCx<'_>, body: &Value, text: &str) {
        if str_field(body, "type") == Some("error") {
            provider_error(cx, body.get("error").unwrap_or(&Value::Null));
            return;
        }
        cx.set_response_id(str_field(body, "id").map(str::to_owned));
        cx.lifecycle(LifecycleKind::ResponseStarted, None);
        let stop_reason = str_field(body, "stop_reason");
        let blocks = array_field(body, "content");
        for (position, block) in blocks.iter().enumerate() {
            let index = u32::try_from(position).unwrap_or(u32::MAX);
            let key = Key::Block(index);
            let pointer = format!("/content/{position}");
            // Blocks followed by another block are proven complete; the last
            // one is resolved by the stop reason.
            let outcome = if position + 1 < blocks.len() {
                Outcome::Complete
            } else {
                stop_outcome(stop_reason)
            };
            let identity = block_identity(cx, block, index);
            match str_field(block, "type") {
                Some("tool_use") => {
                    let name = str_field(block, "name");
                    let input_pointer = format!("{pointer}/input");
                    let input = cx.raw_text(text, &input_pointer);
                    let (Some(name), Some(input), Some(_)) =
                        (name, input, identity.call_id.as_ref())
                    else {
                        cx.unsupported(
                            key,
                            identity,
                            tool_spec(name.unwrap_or_default()),
                            "tool_use without id, name, or input".to_owned(),
                            &pointer,
                        );
                        continue;
                    };
                    if cx.open(
                        key.clone(),
                        identity,
                        tool_spec(name),
                        RepresentationRole::Snapshot,
                        &pointer,
                    ) {
                        cx.snapshot(
                            &key,
                            tool_spec(name),
                            &input,
                            RepresentationRole::Snapshot,
                            &input_pointer,
                        );
                        cx.terminal(&key, RepresentationRole::Terminal, &pointer, outcome);
                    }
                }
                Some("text") => {
                    let content = str_field(block, "text").unwrap_or_default();
                    if cx.open(
                        key.clone(),
                        identity,
                        TEXT,
                        RepresentationRole::Snapshot,
                        &pointer,
                    ) {
                        let text_pointer = format!("{pointer}/text");
                        cx.snapshot(
                            &key,
                            TEXT,
                            content,
                            RepresentationRole::Snapshot,
                            &text_pointer,
                        );
                        cx.terminal(&key, RepresentationRole::Terminal, &pointer, outcome);
                    }
                }
                _ => cx.ignore(key),
            }
        }
        if let Some(reason) = stop_reason {
            cx.lifecycle(LifecycleKind::FinishReason, Some(reason.to_owned()));
        }
        if let Some(usage) = body.get("usage").filter(|u| u.is_object()) {
            cx.usage(usage, normalize_usage(WireFormat::AnthropicMessages, usage));
        }
        cx.lifecycle(LifecycleKind::ResponseCompleted, None);
    }
}

fn unknown(event: Option<&str>, ty: &str) -> FrameKind {
    FrameKind::UnknownEvent {
        event: event.map(str::to_owned),
        data_type: Some(ty.to_owned()),
    }
}
