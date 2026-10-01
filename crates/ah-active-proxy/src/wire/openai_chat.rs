// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenAI Chat Completions decoder.
//!
//! Streaming: every SSE event is one `chat.completion.chunk`
//! (<https://platform.openai.com/docs/api-reference/chat-streaming/streaming>).
//! A tool call opens with the `tool_calls[]` delta that carries its `id` and
//! `function.name`; later deltas of the same `index` append
//! `function.arguments` fragments. Parallel calls are keyed by
//! `(choices[].index, tool_calls[].index)`, so interleaved fragments never
//! mix. Every item of a choice completes at that choice's `finish_reason`
//! chunk; `length` proves truncation and `content_filter` a provider stop.
//!
//! Non-streaming: `choices[].message.tool_calls[]` with the complete
//! `function.arguments` string
//! (<https://platform.openai.com/docs/api-reference/chat/object>).

use serde_json::Value;

use super::{array_field, normalize_usage, str_field, u32_field};
use crate::assembler::{Field, FrameCx, Key, OpenSpec, Outcome};
use crate::event::{FrameKind, ItemFailureKind};
use crate::item::{
    ArgumentCarrier, ItemPosition, LifecycleKind, RepresentationRole, TextChannel, WireFormat,
};

#[derive(Debug, Default)]
pub(crate) struct ChatDecoder {
    started: bool,
}

fn tool_spec(name: &str) -> OpenSpec {
    OpenSpec::Tool {
        name: name.to_owned(),
        carrier: Some(ArgumentCarrier::JsonString),
    }
}

/// Resolution of every item of a choice by its `finish_reason`.
fn finish_outcome(reason: Option<&str>) -> Outcome {
    match reason {
        Some("tool_calls" | "stop" | "function_call") => Outcome::Complete,
        Some("length") => Outcome::Fail(ItemFailureKind::Truncated {
            detail: "finish_reason length".to_owned(),
        }),
        Some(other) => Outcome::Fail(ItemFailureKind::ProviderTerminated {
            reason: format!("finish_reason {other}"),
        }),
        None => Outcome::Fail(ItemFailureKind::Truncated {
            detail: "choice has no finish_reason".to_owned(),
        }),
    }
}

fn choice_index(choice: &Value, position: usize) -> u32 {
    u32_field(choice, "index").unwrap_or(u32::try_from(position).unwrap_or(u32::MAX))
}

fn keys_of_choice(cx: &FrameCx<'_>, choice: u32) -> Vec<Key> {
    cx.open_keys()
        .into_iter()
        .filter(|key| match key {
            Key::ChatTool { choice: c, .. }
            | Key::ChatText { choice: c, .. }
            | Key::ChatLegacyFunction { choice: c } => *c == choice,
            _ => false,
        })
        .collect()
}

fn provider_error(cx: &mut FrameCx<'_>, error: &Value) {
    let reason = str_field(error, "message")
        .or_else(|| str_field(error, "type"))
        .unwrap_or("error")
        .to_owned();
    cx.lifecycle(LifecycleKind::ProviderError, Some(reason.clone()));
    cx.fail_all_open(&ItemFailureKind::ProviderTerminated { reason });
}

impl ChatDecoder {
    pub(crate) fn decode_event(
        &mut self,
        cx: &mut FrameCx<'_>,
        event: Option<&str>,
        chunk: &Value,
    ) -> FrameKind {
        if !chunk.is_object() {
            return FrameKind::UnknownEvent {
                event: event.map(str::to_owned),
                data_type: None,
            };
        }
        if let Some(error) = chunk.get("error").filter(|e| !e.is_null()) {
            provider_error(cx, error);
            return FrameKind::Event {
                event: event.map(str::to_owned),
                data_type: "error".to_owned(),
            };
        }
        cx.set_response_id(str_field(chunk, "id").map(str::to_owned));
        if !self.started {
            self.started = true;
            cx.lifecycle(LifecycleKind::ResponseStarted, None);
        }
        for (k, choice) in array_field(chunk, "choices").iter().enumerate() {
            let ci = choice_index(choice, k);
            let base = format!("/choices/{k}");
            if let Some(delta) = choice.get("delta").filter(|d| d.is_object()) {
                for (field, channel) in [
                    ("content", TextChannel::Output),
                    ("refusal", TextChannel::Refusal),
                ] {
                    if let Some(text) = str_field(delta, field) {
                        stream_text(cx, ci, channel, text, &format!("{base}/delta/{field}"));
                    }
                }
                for (j, call) in array_field(delta, "tool_calls").iter().enumerate() {
                    stream_tool(cx, ci, j, call, &format!("{base}/delta/tool_calls/{j}"));
                }
                if delta.get("function_call").is_some_and(|f| !f.is_null()) {
                    legacy_function_call(cx, ci, &format!("{base}/delta/function_call"));
                }
            }
            if let Some(reason) = str_field(choice, "finish_reason") {
                let pointer = format!("{base}/finish_reason");
                for key in keys_of_choice(cx, ci) {
                    cx.terminal(
                        &key,
                        RepresentationRole::Terminal,
                        &pointer,
                        finish_outcome(Some(reason)),
                    );
                }
                cx.lifecycle(LifecycleKind::FinishReason, Some(reason.to_owned()));
            }
        }
        if let Some(usage) = chunk.get("usage").filter(|u| u.is_object()) {
            cx.usage(
                usage,
                normalize_usage(WireFormat::OpenAiChatCompletions, usage),
            );
        }
        FrameKind::Event {
            event: event.map(str::to_owned),
            data_type: str_field(chunk, "object").unwrap_or("chat.completion.chunk").to_owned(),
        }
    }

    pub(crate) fn decode_body(&mut self, cx: &mut FrameCx<'_>, body: &Value) {
        if let Some(error) = body.get("error").filter(|e| !e.is_null()) {
            provider_error(cx, error);
            return;
        }
        cx.set_response_id(str_field(body, "id").map(str::to_owned));
        cx.lifecycle(LifecycleKind::ResponseStarted, None);
        for (k, choice) in array_field(body, "choices").iter().enumerate() {
            let ci = choice_index(choice, k);
            let base = format!("/choices/{k}");
            let reason = str_field(choice, "finish_reason");
            let finish_pointer = format!("{base}/finish_reason");
            let Some(message) = choice.get("message") else {
                continue;
            };
            for (field, channel) in [
                ("content", TextChannel::Output),
                ("refusal", TextChannel::Refusal),
            ] {
                let Some(text) = str_field(message, field).filter(|t| !t.is_empty()) else {
                    continue;
                };
                let pointer = format!("{base}/message/{field}");
                let key = Key::ChatText {
                    choice: ci,
                    channel,
                };
                let identity = cx.identity(
                    None,
                    None,
                    ItemPosition {
                        choice: ci,
                        index: 0,
                        content_index: None,
                    },
                );
                let spec = OpenSpec::Text { channel };
                if cx.open(
                    key.clone(),
                    identity,
                    spec.clone(),
                    RepresentationRole::Snapshot,
                    &pointer,
                ) {
                    cx.snapshot(&key, spec, text, RepresentationRole::Snapshot, &pointer);
                    cx.terminal(
                        &key,
                        RepresentationRole::Terminal,
                        &finish_pointer,
                        finish_outcome(reason),
                    );
                }
            }
            for (j, call) in array_field(message, "tool_calls").iter().enumerate() {
                let pointer = format!("{base}/message/tool_calls/{j}");
                let index = u32::try_from(j).unwrap_or(u32::MAX);
                let key = Key::ChatTool { choice: ci, index };
                let function = call.get("function");
                let name = function.and_then(|f| str_field(f, "name"));
                let arguments = function.and_then(|f| str_field(f, "arguments"));
                let identity = cx.identity(
                    None,
                    str_field(call, "id").map(str::to_owned),
                    ItemPosition {
                        choice: ci,
                        index,
                        content_index: None,
                    },
                );
                let (Some(name), Some(arguments), Some(_)) =
                    (name, arguments, identity.call_id.as_ref())
                else {
                    cx.unsupported(
                        key,
                        identity,
                        tool_spec(name.unwrap_or_default()),
                        "tool call without id, name, or arguments".to_owned(),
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
                        arguments,
                        RepresentationRole::Snapshot,
                        &format!("{pointer}/function/arguments"),
                    );
                    cx.terminal(
                        &key,
                        RepresentationRole::Terminal,
                        &finish_pointer,
                        finish_outcome(reason),
                    );
                }
            }
            if message.get("function_call").is_some_and(|f| !f.is_null()) {
                legacy_function_call(cx, ci, &format!("{base}/message/function_call"));
            }
            if let Some(reason) = reason {
                cx.lifecycle(LifecycleKind::FinishReason, Some(reason.to_owned()));
            }
        }
        if let Some(usage) = body.get("usage").filter(|u| u.is_object()) {
            cx.usage(
                usage,
                normalize_usage(WireFormat::OpenAiChatCompletions, usage),
            );
        }
    }
}

fn stream_text(cx: &mut FrameCx<'_>, choice: u32, channel: TextChannel, text: &str, pointer: &str) {
    let key = Key::ChatText { choice, channel };
    let spec = OpenSpec::Text { channel };
    if !cx.is_known(&key) {
        // The first chunk of every choice carries `"content": ""`; an empty
        // fragment does not start a text item.
        if text.is_empty() {
            return;
        }
        let identity = cx.identity(
            None,
            None,
            ItemPosition {
                choice,
                index: 0,
                content_index: None,
            },
        );
        if !cx.open(
            key.clone(),
            identity,
            spec.clone(),
            RepresentationRole::Start,
            pointer,
        ) {
            return;
        }
    }
    cx.append(&key, spec, text, pointer);
}

fn stream_tool(cx: &mut FrameCx<'_>, choice: u32, position: usize, call: &Value, pointer: &str) {
    let function = call.get("function");
    let name = function.and_then(|f| str_field(f, "name"));
    let arguments = function.and_then(|f| str_field(f, "arguments")).unwrap_or("");
    let arguments_pointer = format!("{pointer}/function/arguments");
    let Some(index) = u32_field(call, "index") else {
        let fallback = u32::try_from(position).unwrap_or(u32::MAX);
        let identity = cx.identity(
            None,
            None,
            ItemPosition {
                choice,
                index: fallback,
                content_index: None,
            },
        );
        cx.unsupported(
            Key::ChatTool {
                choice,
                index: fallback,
            },
            identity,
            tool_spec(name.unwrap_or_default()),
            "streamed tool call delta without index".to_owned(),
            pointer,
        );
        return;
    };
    let key = Key::ChatTool { choice, index };
    let id = str_field(call, "id");
    if !cx.is_known(&key) {
        if let (Some(id), Some(name)) = (id, name) {
            let identity = cx.identity(
                None,
                Some(id.to_owned()),
                ItemPosition {
                    choice,
                    index,
                    content_index: None,
                },
            );
            if !cx.open(
                key.clone(),
                identity,
                tool_spec(name),
                RepresentationRole::Start,
                pointer,
            ) {
                return;
            }
        }
        // Without `id` and `name` the item's opening delta was never seen;
        // `append` records the fragment as an orphan item failure.
    } else {
        if let Some(id) = id {
            cx.check_field(&key, Field::CallId, id);
        }
        if let Some(name) = name {
            cx.check_field(&key, Field::Name, name);
        }
    }
    cx.append(
        &key,
        tool_spec(name.unwrap_or_default()),
        arguments,
        &arguments_pointer,
    );
}

fn legacy_function_call(cx: &mut FrameCx<'_>, choice: u32, pointer: &str) {
    let identity = cx.identity(
        None,
        None,
        ItemPosition {
            choice,
            index: 0,
            content_index: None,
        },
    );
    cx.unsupported(
        Key::ChatLegacyFunction { choice },
        identity,
        tool_spec(""),
        "deprecated function_call representation".to_owned(),
        pointer,
    );
}
