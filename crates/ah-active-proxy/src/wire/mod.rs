// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-provider decoders that map provider events onto item operations.
//!
//! Each decoder understands one [`WireFormat`] in both its non-streaming JSON
//! body and its SSE event form, and routes every representation to the item
//! table through [`FrameCx`]. Decoders never buffer bytes themselves and never
//! decide release; they only attribute and assemble.

mod anthropic;
mod gemini;
mod openai_chat;
mod openai_responses;

use serde_json::Value;

use crate::assembler::FrameCx;
use crate::event::FrameKind;
use crate::item::{NormalizedUsage, WireFormat};

/// The terminal event type of one whole WebSocket message payload of
/// `format`, or `None` when it does not end its response, decided without
/// the decoder: for a response whose stream already failed into bypass, and
/// for a message the decoder refused as undecodable. OpenAI Responses is the
/// only provider wire carried over WebSocket; no other format's message ends
/// a response here.
pub(crate) fn websocket_terminal_event(format: WireFormat, payload: &[u8]) -> Option<&'static str> {
    match format {
        WireFormat::OpenAiResponses => openai_responses::terminal_event_type(payload),
        WireFormat::OpenAiChatCompletions
        | WireFormat::AnthropicMessages
        | WireFormat::GeminiGenerateContent => None,
    }
}

#[derive(Debug)]
pub(crate) enum Decoder {
    Chat(openai_chat::ChatDecoder),
    Responses(openai_responses::ResponsesDecoder),
    Anthropic(anthropic::AnthropicDecoder),
    Gemini(gemini::GeminiDecoder),
}

impl Decoder {
    pub(crate) fn new(format: WireFormat) -> Self {
        match format {
            WireFormat::OpenAiChatCompletions => Self::Chat(Default::default()),
            WireFormat::OpenAiResponses => Self::Responses(Default::default()),
            WireFormat::AnthropicMessages => Self::Anthropic(Default::default()),
            WireFormat::GeminiGenerateContent => Self::Gemini(Default::default()),
        }
    }

    /// Decode one SSE event payload.
    pub(crate) fn decode_event(
        &mut self,
        cx: &mut FrameCx<'_>,
        event: Option<&str>,
        data: &Value,
        text: &str,
    ) -> FrameKind {
        match self {
            Self::Chat(decoder) => decoder.decode_event(cx, event, data),
            Self::Responses(decoder) => decoder.decode_event(cx, event, data),
            Self::Anthropic(decoder) => decoder.decode_event(cx, event, data, text),
            Self::Gemini(decoder) => decoder.decode_event(cx, event, data, text),
        }
    }

    /// Decode one complete non-streaming JSON body.
    pub(crate) fn decode_body(&mut self, cx: &mut FrameCx<'_>, body: &Value, text: &str) {
        match self {
            Self::Chat(decoder) => decoder.decode_body(cx, body),
            Self::Responses(decoder) => decoder.decode_body(cx, body),
            Self::Anthropic(decoder) => decoder.decode_body(cx, body, text),
            Self::Gemini(decoder) => decoder.decode_body(cx, body, text),
        }
    }
}

/// `value[key]` as a string.
pub(super) fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `value[key]` as a `u32`.
pub(super) fn u32_field(value: &Value, key: &str) -> Option<u32> {
    value.get(key).and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok())
}

/// `value[key]` as an array, or an empty slice.
pub(super) fn array_field<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

/// Read the first present numeric field of `usage` along each path.
fn usage_number(usage: &Value, paths: &[&str]) -> Option<u64> {
    paths.iter().find_map(|path| usage.pointer(path).and_then(Value::as_u64))
}

/// Normalize a usage object. Each slot lists the provider pointers that feed
/// it, first match wins; unknown fields stay only in the verbatim copy.
pub(super) fn normalize_usage(format: WireFormat, usage: &Value) -> NormalizedUsage {
    match format {
        // https://platform.openai.com/docs/api-reference/chat/object#chat/object-usage
        WireFormat::OpenAiChatCompletions => NormalizedUsage {
            input_tokens: usage_number(usage, &["/prompt_tokens"]),
            output_tokens: usage_number(usage, &["/completion_tokens"]),
            cache_read_tokens: usage_number(usage, &["/prompt_tokens_details/cached_tokens"]),
            cache_write_tokens: usage_number(usage, &["/prompt_tokens_details/cache_write_tokens"]),
            reasoning_tokens: usage_number(usage, &["/completion_tokens_details/reasoning_tokens"]),
            total_tokens: usage_number(usage, &["/total_tokens"]),
        },
        // https://platform.openai.com/docs/api-reference/responses/object#responses/object-usage
        WireFormat::OpenAiResponses => NormalizedUsage {
            input_tokens: usage_number(usage, &["/input_tokens"]),
            output_tokens: usage_number(usage, &["/output_tokens"]),
            cache_read_tokens: usage_number(usage, &["/input_tokens_details/cached_tokens"]),
            cache_write_tokens: usage_number(usage, &["/input_tokens_details/cache_write_tokens"]),
            reasoning_tokens: usage_number(usage, &["/output_tokens_details/reasoning_tokens"]),
            total_tokens: usage_number(usage, &["/total_tokens"]),
        },
        // https://docs.anthropic.com/en/api/messages#response-usage
        WireFormat::AnthropicMessages => NormalizedUsage {
            input_tokens: usage_number(usage, &["/input_tokens"]),
            output_tokens: usage_number(usage, &["/output_tokens"]),
            cache_read_tokens: usage_number(usage, &["/cache_read_input_tokens"]),
            cache_write_tokens: usage_number(usage, &["/cache_creation_input_tokens"]),
            reasoning_tokens: None,
            total_tokens: None,
        },
        // https://ai.google.dev/api/generate-content#UsageMetadata
        WireFormat::GeminiGenerateContent => NormalizedUsage {
            input_tokens: usage_number(usage, &["/promptTokenCount"]),
            output_tokens: usage_number(usage, &["/candidatesTokenCount"]),
            cache_read_tokens: usage_number(usage, &["/cachedContentTokenCount"]),
            cache_write_tokens: None,
            reasoning_tokens: usage_number(usage, &["/thoughtsTokenCount"]),
            total_tokens: usage_number(usage, &["/totalTokenCount"]),
        },
    }
}
