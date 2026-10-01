// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Google Gemini `generateContent` / `streamGenerateContent` decoder.
//!
//! Each SSE event (`?alt=sse`, CRLF-delimited) and each element of a
//! non-SSE `streamGenerateContent` JSON array is one `GenerateContentResponse`
//! (<https://ai.google.dev/api/generate-content#v1beta.GenerateContentResponse>).
//! Gemini CLI's Code Assist endpoint wraps it as `{"response": {...}}`.
//!
//! A `functionCall` part is never split across chunks, so each one is a
//! complete item in a single frame. Parallel calls are separate parts, keyed
//! by candidate and call ordinal (and carrying `functionCall.id` when the
//! endpoint provides one). Text parts of a candidate accumulate into one text
//! run that completes when a later non-text part proves the model moved on,
//! or at the candidate's `finishReason`. Streamed `partialArgs` /
//! `willContinue` function arguments are not assembled; such calls fail as
//! unsupported instead of being handed onward incomplete.

use std::collections::HashMap;

use serde_json::Value;

use super::{array_field, normalize_usage, str_field, u32_field};
use crate::assembler::{FrameCx, Key, OpenSpec, Outcome};
use crate::event::{FrameKind, ItemFailureKind};
use crate::item::{
    ArgumentCarrier, ItemPosition, LifecycleKind, RepresentationRole, TextChannel, WireFormat,
};

#[derive(Debug, Default)]
struct CandidateState {
    next_call: u32,
    text_run: u32,
    text_open: bool,
}

#[derive(Debug, Default)]
pub(crate) struct GeminiDecoder {
    started: bool,
    candidates: HashMap<u32, CandidateState>,
}

const TEXT: OpenSpec = OpenSpec::Text {
    channel: TextChannel::Output,
};

/// <https://ai.google.dev/api/generate-content#FinishReason>
fn finish_outcome(reason: &str) -> Outcome {
    match reason {
        "STOP" => Outcome::Complete,
        "MAX_TOKENS" => Outcome::Fail(ItemFailureKind::Truncated {
            detail: "finishReason MAX_TOKENS".to_owned(),
        }),
        other => Outcome::Fail(ItemFailureKind::ProviderTerminated {
            reason: format!("finishReason {other}"),
        }),
    }
}

impl GeminiDecoder {
    pub(crate) fn decode_event(
        &mut self,
        cx: &mut FrameCx<'_>,
        event: Option<&str>,
        data: &Value,
        text: &str,
    ) -> FrameKind {
        if !data.is_object() {
            return FrameKind::UnknownEvent {
                event: event.map(str::to_owned),
                data_type: None,
            };
        }
        self.decode_chunk(cx, data, "", text);
        FrameKind::Event {
            event: event.map(str::to_owned),
            data_type: "GenerateContentResponse".to_owned(),
        }
    }

    pub(crate) fn decode_body(&mut self, cx: &mut FrameCx<'_>, body: &Value, text: &str) {
        match body {
            Value::Array(chunks) => {
                for (index, chunk) in chunks.iter().enumerate() {
                    self.decode_chunk(cx, chunk, &format!("/{index}"), text);
                }
            }
            _ => self.decode_chunk(cx, body, "", text),
        }
    }

    fn decode_chunk(&mut self, cx: &mut FrameCx<'_>, chunk: &Value, prefix: &str, text: &str) {
        let (response, prefix) = match chunk.get("response") {
            Some(inner) if inner.is_object() => (inner, format!("{prefix}/response")),
            _ => (chunk, prefix.to_owned()),
        };
        if let Some(error) = response.get("error").filter(|e| e.is_object()) {
            let reason = str_field(error, "status")
                .or_else(|| str_field(error, "message"))
                .unwrap_or("error")
                .to_owned();
            cx.lifecycle(LifecycleKind::ProviderError, Some(reason.clone()));
            cx.fail_all_open(&ItemFailureKind::ProviderTerminated { reason });
            return;
        }
        cx.set_response_id(str_field(response, "responseId").map(str::to_owned));
        if !self.started {
            self.started = true;
            cx.lifecycle(LifecycleKind::ResponseStarted, None);
        }
        for (k, candidate) in array_field(response, "candidates").iter().enumerate() {
            let ci = u32_field(candidate, "index").unwrap_or(u32::try_from(k).unwrap_or(u32::MAX));
            let base = format!("{prefix}/candidates/{k}");
            let parts = candidate
                .pointer("/content/parts")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            for (p, part) in parts.iter().enumerate() {
                let pointer = format!("{base}/content/parts/{p}");
                if let Some(call) = part.get("functionCall") {
                    self.close_text(cx, ci, &pointer, Outcome::Complete);
                    self.function_call(cx, ci, call, &pointer, text);
                } else if let Some(fragment) = str_field(part, "text") {
                    if part.get("thought").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }
                    self.text(cx, ci, fragment, &format!("{pointer}/text"));
                } else {
                    // inlineData, executableCode, codeExecutionResult, …:
                    // opaque, but they end the current text run.
                    self.close_text(cx, ci, &pointer, Outcome::Complete);
                }
            }
            if let Some(reason) = str_field(candidate, "finishReason") {
                let pointer = format!("{base}/finishReason");
                self.close_text(cx, ci, &pointer, finish_outcome(reason));
                cx.lifecycle(LifecycleKind::FinishReason, Some(reason.to_owned()));
            }
        }
        if let Some(reason) =
            response.pointer("/promptFeedback/blockReason").and_then(Value::as_str)
        {
            cx.lifecycle(LifecycleKind::ProviderError, Some(reason.to_owned()));
            cx.fail_all_open(&ItemFailureKind::ProviderTerminated {
                reason: format!("blockReason {reason}"),
            });
        }
        if let Some(usage) = response.get("usageMetadata").filter(|u| u.is_object()) {
            cx.usage(
                usage,
                normalize_usage(WireFormat::GeminiGenerateContent, usage),
            );
        }
    }

    fn function_call(
        &mut self,
        cx: &mut FrameCx<'_>,
        ci: u32,
        call: &Value,
        pointer: &str,
        text: &str,
    ) {
        let state = self.candidates.entry(ci).or_default();
        let ordinal = state.next_call;
        state.next_call += 1;
        let key = Key::GeminiCall {
            candidate: ci,
            ordinal,
        };
        let identity = cx.identity(
            None,
            str_field(call, "id").map(str::to_owned),
            ItemPosition {
                choice: ci,
                index: ordinal,
                content_index: None,
            },
        );
        let name = str_field(call, "name");
        let spec = OpenSpec::Tool {
            name: name.unwrap_or_default().to_owned(),
            carrier: Some(ArgumentCarrier::JsonValue),
        };
        let partial = call.get("partialArgs").is_some() || call.get("willContinue").is_some();
        if name.is_none() || partial {
            let detail = if partial {
                "streamed functionCall partialArgs"
            } else {
                "functionCall without name"
            };
            cx.unsupported(key, identity, spec, detail.to_owned(), pointer);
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
        let args_pointer = format!("{pointer}/functionCall/args");
        // An omitted `args` is a call without arguments.
        let args = cx.raw_text(text, &args_pointer).unwrap_or_else(|| "{}".to_owned());
        cx.snapshot(
            &key,
            spec,
            &args,
            RepresentationRole::Snapshot,
            &args_pointer,
        );
        cx.terminal(
            &key,
            RepresentationRole::Terminal,
            pointer,
            Outcome::Complete,
        );
    }

    fn text(&mut self, cx: &mut FrameCx<'_>, ci: u32, fragment: &str, pointer: &str) {
        let state = self.candidates.entry(ci).or_default();
        let key = Key::GeminiText {
            candidate: ci,
            ordinal: state.text_run,
        };
        if !state.text_open {
            // Streams often end with an empty text part next to finishReason;
            // it does not start a new text item.
            if fragment.is_empty() {
                return;
            }
            state.text_open = true;
            let identity = cx.identity(
                None,
                None,
                ItemPosition {
                    choice: ci,
                    index: state.text_run,
                    content_index: None,
                },
            );
            if !cx.open(
                key.clone(),
                identity,
                TEXT,
                RepresentationRole::Start,
                pointer,
            ) {
                return;
            }
        }
        cx.append(&key, TEXT, fragment, pointer);
    }

    fn close_text(&mut self, cx: &mut FrameCx<'_>, ci: u32, pointer: &str, outcome: Outcome) {
        let state = self.candidates.entry(ci).or_default();
        if !state.text_open {
            return;
        }
        let key = Key::GeminiText {
            candidate: ci,
            ordinal: state.text_run,
        };
        state.text_open = false;
        state.text_run += 1;
        cx.terminal(&key, RepresentationRole::Terminal, pointer, outcome);
    }
}
