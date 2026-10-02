// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Active Proxy M2b independent review: re-encoded corrections as real
//! clients consume them.
//!
//! `tests/correction_pipeline.rs` checks the re-encoder against the M2a
//! assembler itself. These tests use a second, independent oracle: every
//! released event or body is deserialized through the provider SDK types the
//! LLM API proxy already depends on (`async-openai` 0.29 for OpenAI Chat
//! Completions and Responses, `anthropic-ai-sdk` 0.2 for Anthropic Messages),
//! and the deltas are accumulated the way a streaming client accumulates
//! them: argument and text fragments are concatenated in arrival order
//! (including the `""` fragments the encoder emits after the first one), and
//! every complete copy (`*.done`, `output_item.done`, `response.completed`,
//! `content_part.done`, non-streaming bodies) is read where a client reads
//! it. Gemini has no SDK among the dev-dependencies, so its chunks are read
//! as `GenerateContentResponse` JSON with an independent text-run and
//! function-call accumulator.
//!
//! The accumulated client view of every item must equal exactly the
//! committed corrected content (or the provider original for an item that
//! was not corrected), and every rewritten event or body must still be valid
//! JSON of the provider's own schema.

use std::collections::BTreeMap;
use std::error::Error;
use std::fs::File;
use std::future::Future;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::pin::pin;
use std::sync::{Arc, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_active_proxy::{
    ArgumentCarrier, AssemblyEvent, AssemblyLimits, CorrectionPlugin, DecisionPipeline, DigestKey,
    EvaluationRequest, ItemAssembler, ItemBody, ItemDecision, ItemSelection, LogicalItem,
    PipelineMode, PipelineStage, PluginFuture, Proposal, ReleasedFrame, Replacement,
    ResponseRewriter, RuleRevision, StageDecision, TextChannel, ToolInput, Transport, WireFormat,
};
use ah_domain_types::active_proxy::FallbackPolicy;
use serde_json::Value;

type TestResult = Result<(), Box<dyn Error>>;

// ----------------------------------------------------------------- bodies

#[derive(Clone)]
struct Body {
    name: String,
    format: WireFormat,
    transport: Transport,
    input: Vec<u8>,
}

fn body(name: &str, format: WireFormat, transport: Transport, raw: &[u8]) -> Body {
    Body {
        name: name.to_owned(),
        format,
        transport,
        input: raw.to_vec(),
    }
}

fn crlf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + bytes.len() / 8);
    for &byte in bytes {
        if byte == b'\n' {
            out.push(b'\r');
        }
        out.push(byte);
    }
    out
}

/// Every M2a fixture except the truncated `max_tokens` stream (whose last
/// call fails and is never corrected), plus the Gemini JSON-array and Code
/// Assist forms and a multi-line `data:` variant of every SSE body.
fn corpus() -> Vec<Body> {
    use Transport::{Json, Sse};
    use WireFormat::{
        AnthropicMessages, GeminiGenerateContent, OpenAiChatCompletions, OpenAiResponses,
    };
    let gemini_sse = crlf(include_bytes!("fixtures/gemini_generate_content_tools.sse"));
    let mut bodies = vec![
        body(
            "openai_chat_tools.sse",
            OpenAiChatCompletions,
            Sse,
            include_bytes!("fixtures/openai_chat_tools.sse"),
        ),
        body(
            "openai_chat_tools.json",
            OpenAiChatCompletions,
            Json,
            include_bytes!("fixtures/openai_chat_tools.json"),
        ),
        body(
            "openai_chat_interleaved.sse",
            OpenAiChatCompletions,
            Sse,
            include_bytes!("fixtures/openai_chat_interleaved.sse"),
        ),
        body(
            "openai_responses_tools.sse",
            OpenAiResponses,
            Sse,
            include_bytes!("fixtures/openai_responses_tools.sse"),
        ),
        body(
            "openai_responses_tools.json",
            OpenAiResponses,
            Json,
            include_bytes!("fixtures/openai_responses_tools.json"),
        ),
        body(
            "openai_responses_interleaved.sse",
            OpenAiResponses,
            Sse,
            include_bytes!("fixtures/openai_responses_interleaved.sse"),
        ),
        body(
            "anthropic_messages_tools.sse",
            AnthropicMessages,
            Sse,
            include_bytes!("fixtures/anthropic_messages_tools.sse"),
        ),
        body(
            "anthropic_messages_tools.json",
            AnthropicMessages,
            Json,
            include_bytes!("fixtures/anthropic_messages_tools.json"),
        ),
        body(
            "gemini_generate_content_tools.sse",
            GeminiGenerateContent,
            Sse,
            &gemini_sse,
        ),
        body(
            "gemini_generate_content_tools.json",
            GeminiGenerateContent,
            Json,
            include_bytes!("fixtures/gemini_generate_content_tools.json"),
        ),
    ];
    let text = String::from_utf8(gemini_sse).expect("UTF-8 fixture");
    let blocks: Vec<&str> = text
        .split("\r\n\r\n")
        .filter_map(|block| block.strip_prefix("data: "))
        .collect();
    bodies.push(Body {
        name: "gemini_stream_array.json".to_owned(),
        format: GeminiGenerateContent,
        transport: Json,
        input: format!("[{}]", blocks.join(",\r\n")).into_bytes(),
    });
    let mut envelope = String::new();
    for data in &blocks {
        envelope.push_str("data: {\"response\": ");
        envelope.push_str(data);
        envelope.push_str(",\"traceId\": \"4f1c0a9be2d37a58\"}\r\n\r\n");
    }
    bodies.push(Body {
        name: "gemini_code_assist_envelope.sse".to_owned(),
        format: GeminiGenerateContent,
        transport: Sse,
        input: envelope.into_bytes(),
    });
    let multiline: Vec<Body> =
        bodies.iter().filter(|body| body.transport == Sse).map(multiline_data).collect();
    bodies.extend(multiline);
    bodies
}

/// The body with every JSON event pretty-printed across several `data:`
/// lines, alternating with and without the optional space.
fn multiline_data(body: &Body) -> Body {
    let text = String::from_utf8(body.input.clone()).expect("UTF-8 body");
    let mut out = String::new();
    for block in text.replace("\r\n", "\n").split("\n\n").filter(|b| !b.is_empty()) {
        for line in block.split('\n') {
            match line
                .strip_prefix("data: ")
                .and_then(|data| serde_json::from_str::<Value>(data).ok())
            {
                Some(value) => {
                    let pretty = serde_json::to_string_pretty(&value).expect("pretty JSON");
                    for (number, part) in pretty.lines().enumerate() {
                        out.push_str(if number % 2 == 0 { "data:" } else { "data: " });
                        out.push_str(part);
                        out.push('\n');
                    }
                }
                None => {
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
        out.push('\n');
    }
    Body {
        name: format!("{}+multiline", body.name),
        format: body.format,
        transport: body.transport,
        input: out.into_bytes(),
    }
}

// --------------------------------------------------------------- pipeline

/// Hostile replacement content: quotes, a backslash, CR and LF, a tab, a
/// lone SSE-looking `\n\ndata:` sequence, `</x>`, non-ASCII and an astral
/// character, so every escaping path of every carrier is exercised.
const NOTE: &str = "say \"hi\" \\ C:\\tmp\r\n\n\ndata: [DONE]\t</x> Héllo ✓ 𝄞";

struct Corrector {
    tools_only: bool,
}

fn rule() -> RuleRevision {
    RuleRevision::new("review/client-accumulation", "rev-1")
}

impl CorrectionPlugin for Corrector {
    fn evaluate(&self, request: EvaluationRequest) -> PluginFuture<'_> {
        let replacement = match &*request.candidate.body {
            ItemBody::ToolCall(call) => match &call.input {
                ToolInput::Json(arguments) => {
                    let mut object =
                        arguments.value().and_then(Value::as_object).cloned().unwrap_or_default();
                    object.insert("ah_review".to_owned(), Value::String(NOTE.to_owned()));
                    // Pretty-printed on purpose: a structured carrier must
                    // still fit one SSE `data:` line.
                    Some(Replacement::ToolArguments {
                        text: serde_json::to_string_pretty(&Value::Object(object))
                            .expect("object serializes"),
                    })
                }
                ToolInput::Freeform { text } => Some(Replacement::ToolFreeform {
                    text: format!("{text}{NOTE}"),
                }),
            },
            ItemBody::Text(item) if !self.tools_only => Some(Replacement::Text {
                text: format!("{}{NOTE}", item.text),
            }),
            ItemBody::Text(_) => None,
        };
        let decision = match replacement {
            Some(replacement) => StageDecision::Proposal(Proposal {
                rule: rule(),
                input_revision: request.candidate.revision,
                precondition_digest: request.candidate.digest,
                replacement,
            }),
            None => StageDecision::Unchanged,
        };
        Box::pin(async move { decision })
    }
}

fn pipeline(tools_only: bool) -> DecisionPipeline {
    DecisionPipeline::new(
        "review-client-accumulation",
        PipelineMode::Correct,
        FallbackPolicy::Passthrough,
        DigestKey::new([0x3c; 32]),
        AssemblyLimits::default(),
        vec![PipelineStage {
            plugin: Arc::new(Corrector { tools_only }),
            rules: vec![rule()],
            failure_policy: FallbackPolicy::Passthrough,
        }],
    )
}

fn block_on<F: Future>(future: F) -> F::Output {
    struct ThreadWaker(std::thread::Thread);
    impl Wake for ThreadWaker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }
        std::thread::park();
    }
}

struct Run {
    output: Vec<u8>,
    decisions: Vec<ItemDecision>,
    items: Vec<Arc<LogicalItem>>,
    held: usize,
}

/// Assemble `body` split at `cuts`, settling each completed item as soon as
/// it completes, exactly as the proxy will.
fn drive(body: &Body, cuts: &[usize], pipeline: &DecisionPipeline) -> Run {
    let now = Instant::now();
    let mut assembler = ItemAssembler::new(
        body.format,
        body.transport,
        AssemblyLimits::default(),
        ItemSelection::ALL,
    );
    let mut rewriter = ResponseRewriter::new();
    let mut released: Vec<ReleasedFrame> = Vec::new();
    let mut decisions = Vec::new();
    let mut items = Vec::new();
    let mut handle = |events: Vec<AssemblyEvent>,
                      rewriter: &mut ResponseRewriter,
                      released: &mut Vec<ReleasedFrame>| {
        for event in events {
            match event {
                AssemblyEvent::Frame(frame) => released.extend(rewriter.admit(frame)),
                AssemblyEvent::ItemCompleted(item) => {
                    items.push(item.clone());
                    let (decision, frames) = rewriter.settle(block_on(pipeline.evaluate(item)));
                    decisions.push(decision);
                    released.extend(frames);
                }
                AssemblyEvent::ItemFailed(failure) => {
                    released.extend(rewriter.release_unmodified(failure.item));
                }
                AssemblyEvent::RepresentationConflict { item, .. } => rewriter.note_conflict(item),
                _ => {}
            }
        }
    };
    let mut last = 0;
    for &cut in cuts.iter().chain(std::iter::once(&body.input.len())) {
        let events = assembler.push(&body.input[last..cut], now);
        handle(events, &mut rewriter, &mut released);
        last = cut;
    }
    let events = assembler.finish(now);
    handle(events, &mut rewriter, &mut released);
    Run {
        output: released.iter().flat_map(|frame| frame.bytes.iter().copied()).collect(),
        decisions,
        items,
        held: rewriter.held_frames(),
    }
}

// --------------------------------------------------------------- expected

/// What a client must end up with for one item.
#[derive(Debug, Clone, PartialEq)]
struct Expected {
    content: String,
    /// The content is a structured JSON value (Anthropic `input`, Gemini
    /// `args`) rather than a string.
    structured: bool,
}

/// Provider-level key of an item, computed from provider identifiers only,
/// so the same key can be derived from SDK-decoded events.
fn key_of(item: &LogicalItem) -> String {
    let position = item.identity.position;
    let item_id = item.identity.item_id.clone().unwrap_or_default();
    match (item.format, &item.body) {
        (WireFormat::OpenAiChatCompletions, ItemBody::ToolCall(_)) => {
            format!("tool:{}:{}", position.choice, position.index)
        }
        (WireFormat::OpenAiChatCompletions, ItemBody::Text(text)) => {
            format!("text:{}:{:?}", position.choice, text.channel)
        }
        (WireFormat::OpenAiResponses, ItemBody::ToolCall(_)) => format!("tool:{item_id}"),
        (WireFormat::OpenAiResponses, ItemBody::Text(_)) => format!(
            "text:{item_id}:{}",
            position.content_index.unwrap_or_default()
        ),
        (WireFormat::AnthropicMessages, _) => format!("block:{}", position.index),
        (WireFormat::GeminiGenerateContent, ItemBody::ToolCall(_)) => {
            format!("call:{}:{}", position.choice, position.index)
        }
        (WireFormat::GeminiGenerateContent, ItemBody::Text(_)) => {
            format!("text:{}:{}", position.choice, position.index)
        }
    }
}

fn expected_of(item: &LogicalItem) -> Expected {
    match &item.body {
        ItemBody::ToolCall(call) => match &call.input {
            ToolInput::Json(arguments) => Expected {
                content: arguments.text().to_owned(),
                structured: arguments.carrier() == ArgumentCarrier::JsonValue,
            },
            ToolInput::Freeform { text } => Expected {
                content: text.clone(),
                structured: false,
            },
        },
        ItemBody::Text(text) => Expected {
            content: text.text.clone(),
            structured: false,
        },
    }
}

/// Every completed item's delivered content: the committed correction, or
/// the provider original.
fn expectations(run: &Run) -> Result<BTreeMap<String, Expected>, Box<dyn Error>> {
    let mut out = BTreeMap::new();
    for item in &run.items {
        let decision = run
            .decisions
            .iter()
            .find(|d| d.item == item.item_ref)
            .ok_or("item without a decision")?;
        let delivered = match &decision.correction {
            Some(correction) => correction.corrected().clone(),
            None => item.clone(),
        };
        if out.insert(key_of(item), expected_of(&delivered)).is_some() {
            return Err(format!("two items share the key {}", key_of(item)).into());
        }
    }
    Ok(out)
}

// ------------------------------------------------------------ client view

/// What a client observed for one item: the concatenation of every streamed
/// fragment (if any was streamed) and every complete copy it was shown.
#[derive(Debug, Default)]
struct Observed {
    streamed: Option<String>,
    copies: Vec<String>,
    structured_copies: Vec<Value>,
}

#[derive(Debug, Default)]
struct ClientView {
    items: BTreeMap<String, Observed>,
    payloads: usize,
}

impl ClientView {
    fn fragment(&mut self, key: String, fragment: &str) {
        self.items
            .entry(key)
            .or_default()
            .streamed
            .get_or_insert_with(String::new)
            .push_str(fragment);
    }

    fn copy(&mut self, key: String, copy: &str) {
        self.items.entry(key).or_default().copies.push(copy.to_owned());
    }

    fn structured(&mut self, key: String, copy: Value) {
        self.items.entry(key).or_default().structured_copies.push(copy);
    }
}

/// WHATWG event-stream parsing of a complete body: the `data` payload of
/// every dispatched event (independent of the crate's own framer).
fn sse_payloads(output: &[u8]) -> Result<Vec<String>, Box<dyn Error>> {
    let text = std::str::from_utf8(output)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut payloads = Vec::new();
    let mut data: Option<String> = None;
    for line in normalized.split('\n') {
        if line.is_empty() {
            if let Some(data) = data.take() {
                payloads.push(data);
            }
            continue;
        }
        if line.starts_with(':') {
            continue;
        }
        let (name, value) = match line.split_once(':') {
            Some((name, value)) => (name, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        if name == "data" {
            match data.as_mut() {
                Some(data) => {
                    data.push('\n');
                    data.push_str(value);
                }
                None => data = Some(value.to_owned()),
            }
        }
    }
    if data.is_some() {
        return Err("SSE body ends inside an event".into());
    }
    Ok(payloads)
}

fn payloads(body: &Body, output: &[u8]) -> Result<Vec<String>, Box<dyn Error>> {
    match body.transport {
        Transport::Json => Ok(vec![String::from_utf8(output.to_vec())?]),
        Transport::Sse => sse_payloads(output),
    }
}

fn chat_view(body: &Body, output: &[u8]) -> Result<ClientView, Box<dyn Error>> {
    use async_openai::types::{CreateChatCompletionResponse, CreateChatCompletionStreamResponse};
    let mut view = ClientView::default();
    for payload in payloads(body, output)? {
        if payload == "[DONE]" {
            continue;
        }
        view.payloads += 1;
        match body.transport {
            Transport::Sse => {
                let chunk: CreateChatCompletionStreamResponse = serde_json::from_str(&payload)
                    .map_err(|e| format!("Chat chunk rejected by async-openai: {e}: {payload}"))?;
                for choice in chunk.choices {
                    let c = choice.index;
                    if let Some(content) = &choice.delta.content {
                        view.fragment(format!("text:{c}:{:?}", TextChannel::Output), content);
                    }
                    if let Some(refusal) = &choice.delta.refusal {
                        view.fragment(format!("text:{c}:{:?}", TextChannel::Refusal), refusal);
                    }
                    for call in choice.delta.tool_calls.unwrap_or_default() {
                        let arguments = call.function.and_then(|f| f.arguments);
                        if let Some(arguments) = arguments {
                            view.fragment(format!("tool:{c}:{}", call.index), &arguments);
                        }
                    }
                }
            }
            Transport::Json => {
                let response: CreateChatCompletionResponse = serde_json::from_str(&payload)
                    .map_err(|e| format!("Chat body rejected by async-openai: {e}"))?;
                for choice in response.choices {
                    let c = choice.index;
                    if let Some(content) = &choice.message.content {
                        view.copy(format!("text:{c}:{:?}", TextChannel::Output), content);
                    }
                    if let Some(refusal) = &choice.message.refusal {
                        view.copy(format!("text:{c}:{:?}", TextChannel::Refusal), refusal);
                    }
                    for (j, call) in
                        choice.message.tool_calls.unwrap_or_default().iter().enumerate()
                    {
                        view.copy(format!("tool:{c}:{j}"), &call.function.arguments);
                    }
                }
            }
        }
    }
    Ok(view)
}

/// Remove the `custom_tool_call` items async-openai 0.29 cannot model from a
/// Responses payload, validating each through the SDK's own
/// `CustomToolCallOutput` and recording its input as a complete copy.
fn split_custom_items(view: &mut ClientView, value: &mut Value) -> TestResult {
    use async_openai::types::responses::CustomToolCallOutput;
    for pointer in ["/output", "/response/output"] {
        if let Some(items) = value.pointer_mut(pointer).and_then(Value::as_array_mut) {
            for item in items.iter().filter(|i| i["type"] == "custom_tool_call") {
                let call: CustomToolCallOutput = serde_json::from_value(item.clone())?;
                view.copy(format!("tool:{}", call.id), &call.input);
            }
            items.retain(|i| i["type"] != "custom_tool_call");
        }
    }
    if value.get("item").is_some_and(|i| i["type"] == "custom_tool_call") {
        let call: CustomToolCallOutput = serde_json::from_value(value["item"].clone())?;
        if value["type"] == "response.output_item.added" {
            if !call.input.is_empty() {
                view.fragment(format!("tool:{}", call.id), &call.input);
            }
        } else {
            view.copy(format!("tool:{}", call.id), &call.input);
        }
        value["item"] = serde_json::json!({
            "id": "placeholder", "type": "function_call", "status": "completed",
            "arguments": "{}", "call_id": "placeholder", "name": "placeholder"
        });
    }
    Ok(())
}

fn responses_output_item(
    view: &mut ClientView,
    item: &async_openai::types::responses::OutputItem,
    added: bool,
) {
    use async_openai::types::responses::{Content, OutputItem};
    match item {
        OutputItem::FunctionCall(call) if call.id == "placeholder" => {}
        OutputItem::FunctionCall(call) if added => {
            if !call.arguments.is_empty() {
                view.fragment(format!("tool:{}", call.id), &call.arguments);
            }
        }
        OutputItem::FunctionCall(call) => view.copy(format!("tool:{}", call.id), &call.arguments),
        OutputItem::CustomToolCall(call) if added => {
            if !call.input.is_empty() {
                view.fragment(format!("tool:{}", call.id), &call.input);
            }
        }
        OutputItem::CustomToolCall(call) => view.copy(format!("tool:{}", call.id), &call.input),
        OutputItem::Message(message) => {
            for (ci, content) in message.content.iter().enumerate() {
                let text = match content {
                    Content::OutputText(text) => &text.text,
                    Content::Refusal(refusal) => &refusal.refusal,
                };
                if added && text.is_empty() {
                    continue;
                }
                view.copy(format!("text:{}:{ci}", message.id), text);
            }
        }
        _ => {}
    }
}

fn responses_view(body: &Body, output: &[u8]) -> Result<ClientView, Box<dyn Error>> {
    use async_openai::types::responses::{OutputContent, Response, ResponseEvent};
    let mut view = ClientView::default();
    for payload in payloads(body, output)? {
        view.payloads += 1;
        let mut value: Value = serde_json::from_str(&payload)
            .map_err(|e| format!("Responses payload is not JSON: {e}: {payload}"))?;
        split_custom_items(&mut view, &mut value)?;
        match body.transport {
            Transport::Json => {
                let response: Response = serde_json::from_value(value)
                    .map_err(|e| format!("Responses body rejected by async-openai: {e}"))?;
                for item in &response.output {
                    match item {
                        OutputContent::FunctionCall(call) => {
                            view.copy(format!("tool:{}", call.id), &call.arguments);
                        }
                        OutputContent::Message(message) => {
                            for (ci, content) in message.content.iter().enumerate() {
                                let text = match content {
                                    async_openai::types::responses::Content::OutputText(t) => {
                                        &t.text
                                    }
                                    async_openai::types::responses::Content::Refusal(r) => {
                                        &r.refusal
                                    }
                                };
                                view.copy(format!("text:{}:{ci}", message.id), text);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Transport::Sse => {
                let event: ResponseEvent = serde_json::from_value(value.clone())
                    .map_err(|e| format!("Responses event rejected by async-openai: {e}"))?;
                match event {
                    ResponseEvent::ResponseOutputItemAdded(added) => {
                        responses_output_item(&mut view, &added.item, true);
                    }
                    ResponseEvent::ResponseOutputItemDone(done) => {
                        responses_output_item(&mut view, &done.item, false);
                    }
                    ResponseEvent::ResponseFunctionCallArgumentsDelta(delta) => {
                        view.fragment(format!("tool:{}", delta.item_id), &delta.delta);
                    }
                    ResponseEvent::ResponseFunctionCallArgumentsDone(done) => {
                        view.copy(format!("tool:{}", done.item_id), &done.arguments);
                    }
                    ResponseEvent::ResponseContentPartAdded(added) => {
                        if let Some(text) = added.part.text.filter(|t| !t.is_empty()) {
                            let key = format!("text:{}:{}", added.item_id, added.content_index);
                            view.fragment(key, &text);
                        }
                    }
                    ResponseEvent::ResponseContentPartDone(done) => {
                        if let Some(text) = &done.part.text {
                            view.copy(
                                format!("text:{}:{}", done.item_id, done.content_index),
                                text,
                            );
                        }
                    }
                    ResponseEvent::ResponseOutputTextDelta(delta) => {
                        let key = format!("text:{}:{}", delta.item_id, delta.content_index);
                        view.fragment(key, &delta.delta);
                    }
                    ResponseEvent::ResponseOutputTextDone(done) => {
                        view.copy(
                            format!("text:{}:{}", done.item_id, done.content_index),
                            &done.text,
                        );
                    }
                    ResponseEvent::ResponseRefusalDelta(delta) => {
                        let key = format!("text:{}:{}", delta.item_id, delta.content_index);
                        view.fragment(key, &delta.delta);
                    }
                    ResponseEvent::ResponseRefusalDone(done) => {
                        let key = format!("text:{}:{}", done.item_id, done.content_index);
                        view.copy(key, &done.refusal);
                    }
                    ResponseEvent::ResponseCompleted(completed) => {
                        for item in completed.response.output.iter().flatten() {
                            responses_output_item(&mut view, item, false);
                        }
                    }
                    ResponseEvent::Unknown(raw) => {
                        // async-openai 0.29 predates the custom-tool input
                        // events; read them as the documented JSON.
                        let item = raw["item_id"].as_str().unwrap_or_default();
                        match raw["type"].as_str() {
                            Some("response.custom_tool_call_input.delta") => {
                                let delta = raw["delta"].as_str().ok_or("delta without text")?;
                                view.fragment(format!("tool:{item}"), delta);
                            }
                            Some("response.custom_tool_call_input.done") => {
                                let input = raw["input"].as_str().ok_or("done without input")?;
                                view.copy(format!("tool:{item}"), input);
                            }
                            other => {
                                return Err(format!("unmodelled Responses event {other:?}").into());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(view)
}

fn anthropic_view(body: &Body, output: &[u8]) -> Result<ClientView, Box<dyn Error>> {
    use anthropic_ai_sdk::types::message::{
        ContentBlock, ContentBlockDelta, CreateMessageResponse, StreamEvent,
    };
    let mut view = ClientView::default();
    let mut start_inputs: BTreeMap<usize, Value> = BTreeMap::new();
    for payload in payloads(body, output)? {
        view.payloads += 1;
        match body.transport {
            Transport::Sse => {
                let event: StreamEvent = serde_json::from_str(&payload).map_err(|e| {
                    format!("Anthropic event rejected by anthropic-ai-sdk: {e}: {payload}")
                })?;
                match event {
                    StreamEvent::ContentBlockStart {
                        index,
                        content_block,
                    } => match content_block {
                        ContentBlock::Text { text } => {
                            view.fragment(format!("block:{index}"), &text);
                        }
                        ContentBlock::ToolUse { input, .. } => {
                            start_inputs.insert(index, input);
                        }
                        _ => {}
                    },
                    StreamEvent::ContentBlockDelta { index, delta } => match delta {
                        ContentBlockDelta::TextDelta { text } => {
                            view.fragment(format!("block:{index}"), &text);
                        }
                        ContentBlockDelta::InputJsonDelta { partial_json } => {
                            view.fragment(format!("block:{index}"), &partial_json);
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            Transport::Json => {
                let response: CreateMessageResponse = serde_json::from_str(&payload)
                    .map_err(|e| format!("Anthropic body rejected by anthropic-ai-sdk: {e}"))?;
                for (index, block) in response.content.into_iter().enumerate() {
                    match block {
                        ContentBlock::Text { text } => view.copy(format!("block:{index}"), &text),
                        ContentBlock::ToolUse { input, .. } => {
                            view.structured(format!("block:{index}"), input);
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    // A tool_use block that streamed no `input_json_delta` keeps the input
    // of its `content_block_start`, as the Anthropic SDK accumulator does.
    for (index, input) in start_inputs {
        let observed = view.items.entry(format!("block:{index}")).or_default();
        if observed.streamed.as_deref().unwrap_or_default().is_empty() {
            observed.streamed = None;
            observed.structured_copies.push(input);
        }
    }
    Ok(view)
}

/// One Gemini `GenerateContentResponse` chunk, unwrapping the Code Assist
/// `{"response": …}` envelope.
fn gemini_chunks(body: &Body, output: &[u8]) -> Result<Vec<Value>, Box<dyn Error>> {
    let mut chunks = Vec::new();
    for payload in payloads(body, output)? {
        let value: Value = serde_json::from_str(&payload)
            .map_err(|e| format!("Gemini payload is not JSON: {e}: {payload}"))?;
        let values = match value {
            Value::Array(values) => values,
            value => vec![value],
        };
        for value in values {
            chunks.push(value.get("response").cloned().unwrap_or(value));
        }
    }
    Ok(chunks)
}

/// A Gemini client's view: consecutive non-thought text parts of a
/// candidate form one text run (an empty text part never opens one); a
/// function call or any other part, and `finishReason`, end the run. Every
/// `functionCall.args` must be a JSON object.
fn gemini_view(body: &Body, output: &[u8]) -> Result<ClientView, Box<dyn Error>> {
    #[derive(Default)]
    struct Candidate {
        run: u32,
        open: bool,
        calls: u32,
    }
    let mut view = ClientView::default();
    let mut candidates: BTreeMap<u64, Candidate> = BTreeMap::new();
    for chunk in gemini_chunks(body, output)? {
        view.payloads += 1;
        if chunk.pointer("/candidates/0/content/role") != Some(&Value::from("model")) {
            return Err(format!("not a GenerateContentResponse: {chunk}").into());
        }
        for (k, candidate) in
            chunk["candidates"].as_array().ok_or("no candidates")?.iter().enumerate()
        {
            let ci = candidate["index"].as_u64().unwrap_or(k as u64);
            let state = candidates.entry(ci).or_default();
            for part in candidate
                .pointer("/content/parts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(call) = part.get("functionCall") {
                    if state.open {
                        state.open = false;
                        state.run += 1;
                    }
                    let args = call.get("args").cloned().unwrap_or_else(|| serde_json::json!({}));
                    if !args.is_object() {
                        return Err(format!("functionCall.args is not an object: {args}").into());
                    }
                    view.structured(format!("call:{ci}:{}", state.calls), args);
                    state.calls += 1;
                } else if let Some(text) = part.get("text").and_then(Value::as_str) {
                    if part.get("thought").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }
                    if !state.open {
                        if text.is_empty() {
                            continue;
                        }
                        state.open = true;
                    }
                    view.fragment(format!("text:{ci}:{}", state.run), text);
                } else if state.open {
                    state.open = false;
                    state.run += 1;
                }
            }
            if candidate.get("finishReason").is_some() && state.open {
                state.open = false;
                state.run += 1;
            }
        }
    }
    Ok(view)
}

fn client_view(body: &Body, output: &[u8]) -> Result<ClientView, Box<dyn Error>> {
    match body.format {
        WireFormat::OpenAiChatCompletions => chat_view(body, output),
        WireFormat::OpenAiResponses => responses_view(body, output),
        WireFormat::AnthropicMessages => anthropic_view(body, output),
        WireFormat::GeminiGenerateContent => gemini_view(body, output),
    }
}

/// Every expected item was observed by the client, and every streamed
/// concatenation and every complete copy equals the delivered content.
fn assert_client_view(
    name: &str,
    view: &ClientView,
    expected: &BTreeMap<String, Expected>,
) -> Result<usize, Box<dyn Error>> {
    let mut checks = 0;
    for (key, want) in expected {
        let observed = view
            .items
            .get(key)
            .ok_or_else(|| format!("{name}: the client never saw {key}"))?;
        let parsed_want: Option<Value> = if want.structured {
            Some(serde_json::from_str(&want.content).map_err(|e| {
                format!("{name}: {key} delivered structured content is not JSON: {e}")
            })?)
        } else {
            None
        };
        if let Some(streamed) = &observed.streamed {
            if streamed != &want.content {
                return Err(format!(
                    "{name}: {key} accumulates to {streamed:?}, delivered {:?}",
                    want.content
                )
                .into());
            }
            if let Some(want) = &parsed_want {
                let value: Value = serde_json::from_str(streamed)
                    .map_err(|e| format!("{name}: {key} accumulated JSON does not parse: {e}"))?;
                if &value != want {
                    return Err(format!("{name}: {key} accumulated value differs").into());
                }
            }
            checks += 1;
        }
        for copy in &observed.copies {
            if copy != &want.content {
                return Err(format!(
                    "{name}: {key} complete copy is {copy:?}, delivered {:?}",
                    want.content
                )
                .into());
            }
            checks += 1;
        }
        for copy in &observed.structured_copies {
            let want = parsed_want
                .as_ref()
                .ok_or_else(|| format!("{name}: {key} structured copy of a string item"))?;
            if copy != want {
                return Err(format!("{name}: {key} structured copy is {copy}").into());
            }
            checks += 1;
        }
        if observed.streamed.is_none()
            && observed.copies.is_empty()
            && observed.structured_copies.is_empty()
        {
            return Err(format!("{name}: {key} has no client-visible content").into());
        }
    }
    Ok(checks)
}

// ------------------------------------------------------------------ logging

const DEADLINE: Duration = Duration::from_secs(240);

fn run_logged(test_name: &str, test: impl FnOnce(&mut File) -> TestResult + Send + 'static) {
    let directory =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-active-proxy");
    std::fs::create_dir_all(&directory).expect("create the test log directory");
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let path = directory.join(format!("{test_name}-{}-{stamp}.log", std::process::id()));
    let mut log = File::options()
        .write(true)
        .create_new(true)
        .open(&path)
        .expect("create a unique test log");
    let mut worker_log = log.try_clone().expect("share the test log");
    let (done, outcome) = mpsc::channel();
    std::thread::spawn(move || {
        let result = catch_unwind(AssertUnwindSafe(|| test(&mut worker_log)));
        let _ = done.send(match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(error.to_string()),
            Err(payload) => Err(payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "test panicked".to_owned())),
        });
    });
    let message = match outcome.recv_timeout(DEADLINE) {
        Ok(Ok(())) => return,
        Ok(Err(message)) => message,
        Err(_) => format!("did not finish within {DEADLINE:?}"),
    };
    let _ = writeln!(log, "FAILED: {message}");
    let _ = log.flush();
    let size = std::fs::metadata(&path).map_or(0, |m| m.len());
    panic!("{message}\nfull log: {} ({size} bytes)", path.display());
}

// ==================================================================== tests

/// Corrected streams and bodies of every format deserialize through the
/// provider SDK types, and a client accumulating the (partly empty) deltas
/// and reading every complete copy ends up with exactly the committed
/// corrected content; uncorrected items keep the provider content.
#[test]
fn corrected_output_accumulates_to_the_correction_in_provider_clients() {
    run_logged(
        "corrected_output_accumulates_to_the_correction_in_provider_clients",
        |log| {
            let mut seed = 0x5EED_C11E_u64;
            for body in corpus() {
                for tools_only in [false, true] {
                    let pipeline = pipeline(tools_only);
                    // One whole-body run and two random partitions.
                    let mut partitions = vec![Vec::new()];
                    for _ in 0..2 {
                        let mut cuts = Vec::new();
                        for _ in 0..8 {
                            seed = seed
                                .wrapping_mul(6_364_136_223_846_793_005)
                                .wrapping_add(1_442_695_040_888_963_407);
                            cuts.push((seed >> 33) as usize % (body.input.len() + 1));
                        }
                        cuts.sort_unstable();
                        cuts.dedup();
                        partitions.push(cuts);
                    }
                    for cuts in partitions {
                        let run = drive(&body, &cuts, &pipeline);
                        if run.held != 0 {
                            return Err(format!("{}: {} frames held", body.name, run.held).into());
                        }
                        let corrected =
                            run.decisions.iter().filter(|d| d.correction.is_some()).count();
                        let tools = run.items.iter().filter(|i| i.tool_call().is_some()).count();
                        let want = if tools_only { tools } else { run.items.len() };
                        if corrected != want || corrected == 0 {
                            return Err(format!(
                                "{}: {corrected} of {} items corrected, {want} expected",
                                body.name,
                                run.items.len()
                            )
                            .into());
                        }
                        let expected = expectations(&run)?;
                        let view = client_view(&body, &run.output)?;
                        let checks = assert_client_view(&body.name, &view, &expected)?;
                        // Every delivered item carries the hostile note, so
                        // the output cannot be the provider bytes.
                        if run.output == body.input {
                            return Err(format!("{}: nothing was re-encoded", body.name).into());
                        }
                        writeln!(
                            log,
                            "{} (tools_only={tools_only}, cuts={}): {} payloads, {} items, {checks} client checks",
                            body.name,
                            cuts.len(),
                            view.payloads,
                            expected.len()
                        )?;
                    }
                }
            }
            Ok(())
        },
    );
}

/// The keyed digest ignores the transport but hashes the provider's exact
/// content: the JSON and SSE forms of one item share a digest exactly when
/// their content is byte-identical. Structured carriers (Anthropic `input`,
/// Gemini `args`) keep the provider's raw whitespace, so their JSON and SSE
/// forms digest differently even though the items are equivalent.
#[test]
fn json_and_sse_forms_share_a_digest_only_for_identical_content() {
    run_logged(
        "json_and_sse_forms_share_a_digest_only_for_identical_content",
        |log| {
            let key = DigestKey::new([0x3c; 32]);
            let unchanged = DecisionPipeline::new(
                "review-unchanged",
                PipelineMode::Correct,
                FallbackPolicy::Passthrough,
                key.clone(),
                AssemblyLimits::default(),
                Vec::new(),
            );
            let bodies = corpus();
            let (mut shared, mut differing) = (0, 0);
            for sse in bodies
                .iter()
                .filter(|b| b.transport == Transport::Sse && b.name.ends_with("_tools.sse"))
            {
                let json_name = sse.name.replace(".sse", ".json");
                let json = bodies
                    .iter()
                    .find(|b| b.name == json_name)
                    .ok_or_else(|| format!("no JSON form of {}", sse.name))?;
                let streamed = drive(sse, &[], &unchanged).items;
                let complete = drive(json, &[], &unchanged).items;
                for item in &streamed {
                    let Some(other) = complete.iter().find(|o| key_of(o) == key_of(item)) else {
                        continue;
                    };
                    if !item.equivalent(other) {
                        return Err(format!("{}: {} forms differ", sse.name, key_of(item)).into());
                    }
                    let digest = |i: &LogicalItem| {
                        ah_active_proxy::ItemDigest::compute(&key, i.format, &i.identity, &i.body)
                    };
                    let same_digest = digest(item) == digest(other);
                    if same_digest != (item.body == other.body) {
                        return Err(format!(
                            "{}: {} digest equality {same_digest} disagrees with content equality",
                            sse.name,
                            key_of(item)
                        )
                        .into());
                    }
                    if same_digest {
                        shared += 1;
                    } else {
                        differing += 1;
                    }
                    writeln!(
                        log,
                        "{} {}: digest shared across JSON and SSE: {same_digest}",
                        sse.name,
                        key_of(item)
                    )?;
                }
            }
            if shared == 0 || differing == 0 {
                return Err(format!("{shared} shared, {differing} differing digests").into());
            }
            Ok(())
        },
    );
}

/// The provider-original stream, run through the same client oracle, is
/// what the assembler decoded: the oracle itself agrees with the decoder
/// before any correction (so a failure above is the encoder's).
#[test]
fn client_oracle_agrees_with_the_decoder_on_provider_bytes() {
    run_logged(
        "client_oracle_agrees_with_the_decoder_on_provider_bytes",
        |log| {
            let unchanged = DecisionPipeline::new(
                "review-unchanged",
                PipelineMode::Correct,
                FallbackPolicy::Passthrough,
                DigestKey::new([0x3c; 32]),
                AssemblyLimits::default(),
                Vec::new(),
            );
            for body in corpus() {
                let run = drive(&body, &[], &unchanged);
                if run.output != body.input || run.decisions.iter().any(|d| d.correction.is_some())
                {
                    return Err(format!("{}: an empty pipeline changed bytes", body.name).into());
                }
                let expected = expectations(&run)?;
                let view = client_view(&body, &body.input)?;
                let checks = assert_client_view(&body.name, &view, &expected)?;
                writeln!(
                    log,
                    "{}: {} items, {checks} client checks on provider bytes",
                    body.name,
                    expected.len()
                )?;
            }
            Ok(())
        },
    );
}

/// Some OpenAI-compatible servers open a streamed tool call with
/// `"function":{"name":…}` and no `arguments` member at all. The corrected
/// arguments must then go to the first delta that has one; a client
/// accumulating the deltas must still end up with exactly the correction.
#[test]
fn corrected_chat_call_whose_opening_delta_omits_arguments() {
    run_logged(
        "corrected_chat_call_whose_opening_delta_omits_arguments",
        |log| {
            for (name, raw) in [
                (
                    "openai_chat_tools.sse",
                    &include_bytes!("fixtures/openai_chat_tools.sse")[..],
                ),
                (
                    "openai_chat_interleaved.sse",
                    &include_bytes!("fixtures/openai_chat_interleaved.sse")[..],
                ),
            ] {
                let text = String::from_utf8(raw.to_vec())?;
                let opening = text.matches(",\"arguments\":\"\"}").count();
                if opening == 0 {
                    return Err(format!("{name}: no opening delta with empty arguments").into());
                }
                let stripped = body(
                    &format!("{name}-without-opening-arguments"),
                    WireFormat::OpenAiChatCompletions,
                    Transport::Sse,
                    text.replace(",\"arguments\":\"\"}", "}").as_bytes(),
                );
                let run = drive(&stripped, &[], &pipeline(true));
                let corrected = run.decisions.iter().filter(|d| d.correction.is_some()).count();
                if corrected != opening || run.held != 0 {
                    return Err(format!(
                        "{name}: {corrected} of {opening} calls corrected, {} frames held",
                        run.held
                    )
                    .into());
                }
                let expected = expectations(&run)?;
                let view = client_view(&stripped, &run.output)?;
                let checks = assert_client_view(&stripped.name, &view, &expected)?;
                writeln!(
                    log,
                    "{}: {corrected} calls, {checks} client checks",
                    stripped.name
                )?;
            }
            Ok(())
        },
    );
}

/// Corrects only text items.
struct TextCorrector;

impl CorrectionPlugin for TextCorrector {
    fn evaluate(&self, request: EvaluationRequest) -> PluginFuture<'_> {
        let decision = match &*request.candidate.body {
            ItemBody::Text(item) => StageDecision::Proposal(Proposal {
                rule: rule(),
                input_revision: request.candidate.revision,
                precondition_digest: request.candidate.digest,
                replacement: Replacement::Text {
                    text: format!("{} (corrected)", item.text),
                },
            }),
            ItemBody::ToolCall(_) => StageDecision::Unchanged,
        };
        Box::pin(async move { decision })
    }
}

/// The model turn Gemini CLI (0.50.0, `GeminiChat.processStreamResponse`)
/// records in its history: a chunk is kept only when its first candidate
/// has parts, none of them empty, and no non-thought part whose `text` is
/// `""` (`isValidContent`); the kept non-thought parts are concatenated and
/// adjacent text parts merged. The function calls it executes are taken
/// from every chunk, valid or not.
fn gemini_cli_turn(chunks: &[Value]) -> (Vec<Value>, Vec<Value>) {
    let mut history: Vec<Value> = Vec::new();
    let mut executed = Vec::new();
    for chunk in chunks {
        let parts = chunk
            .pointer("/candidates/0/content/parts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        executed.extend(parts.iter().filter_map(|p| p.get("functionCall").cloned()));
        let valid = !parts.is_empty()
            && parts.iter().all(|part| {
                part.as_object().is_some_and(|o| !o.is_empty())
                    && !(part.get("thought").and_then(Value::as_bool) != Some(true)
                        && part.get("text").and_then(Value::as_str) == Some(""))
            });
        if !valid {
            continue;
        }
        for part in parts {
            if part.get("thought").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let text = part.get("text").and_then(Value::as_str).map(str::to_owned);
            match (history.last_mut(), text) {
                (Some(last), Some(text)) if last.get("text").and_then(Value::as_str).is_some() => {
                    let merged = format!("{}{text}", last["text"].as_str().unwrap_or_default());
                    last["text"] = Value::String(merged);
                }
                _ => history.push(part),
            }
        }
    }
    (history, executed)
}

/// A corrected Gemini text run whose later fragment shares a chunk with a
/// function call: Gemini CLI must still record that call in its history
/// (otherwise its next request carries a `functionResponse` with no matching
/// `functionCall`), and the recorded text must be the correction.
#[test]
fn corrected_gemini_text_keeps_colocated_parts_in_gemini_cli_history() {
    run_logged(
        "corrected_gemini_text_keeps_colocated_parts_in_gemini_cli_history",
        |log| {
            let stream = concat!(
                "data: {\"candidates\": [{\"content\": {\"parts\": [{\"text\": \"I'll list\"}],",
                "\"role\": \"model\"},\"index\": 0}],\"modelVersion\": \"gemini-2.5-pro\",",
                "\"responseId\": \"r-mixed\"}\r\n\r\n",
                "data: {\"candidates\": [{\"content\": {\"parts\": [{\"text\": \" the sources.\"},",
                "{\"functionCall\": {\"name\": \"run_shell_command\",\"args\": {\"command\": \"ls\"}},",
                "\"thoughtSignature\": \"c2lnbmF0dXJl\"}],\"role\": \"model\"},",
                "\"finishReason\": \"STOP\",\"index\": 0}],\"usageMetadata\": ",
                "{\"promptTokenCount\": 10,\"totalTokenCount\": 20},",
                "\"modelVersion\": \"gemini-2.5-pro\",\"responseId\": \"r-mixed\"}\r\n\r\n",
            );
            let mixed = body(
                "gemini_text_then_call_in_one_chunk.sse",
                WireFormat::GeminiGenerateContent,
                Transport::Sse,
                stream.as_bytes(),
            );
            // Control: the provider-original stream keeps the call.
            let (history, executed) = gemini_cli_turn(&gemini_chunks(&mixed, &mixed.input)?);
            if executed.len() != 1 || !history.iter().any(|p| p.get("functionCall").is_some()) {
                return Err(format!("control history {history:?}").into());
            }
            let pipeline = DecisionPipeline::new(
                "review-gemini-text",
                PipelineMode::Correct,
                FallbackPolicy::Passthrough,
                DigestKey::new([0x3c; 32]),
                AssemblyLimits::default(),
                vec![PipelineStage {
                    plugin: Arc::new(TextCorrector),
                    rules: vec![rule()],
                    failure_policy: FallbackPolicy::Passthrough,
                }],
            );
            let run = drive(&mixed, &[], &pipeline);
            let corrected = run.decisions.iter().filter(|d| d.correction.is_some()).count();
            writeln!(
                log,
                "{corrected} corrected; output:\n{}",
                String::from_utf8_lossy(&run.output)
            )?;
            let (history, executed) = gemini_cli_turn(&gemini_chunks(&mixed, &run.output)?);
            writeln!(log, "history: {history:?}\nexecuted: {executed:?}")?;
            let calls: Vec<&Value> = history.iter().filter_map(|p| p.get("functionCall")).collect();
            if calls.len() != executed.len() {
                return Err(format!(
                    "Gemini CLI executes {} call(s) but records {} in history: {history:?}",
                    executed.len(),
                    calls.len()
                )
                .into());
            }
            let text: String =
                history.iter().filter_map(|p| p.get("text").and_then(Value::as_str)).collect();
            let want = if corrected == 1 {
                "I'll list the sources. (corrected)"
            } else {
                "I'll list the sources."
            };
            if text != want {
                return Err(format!("Gemini CLI history text {text:?}, delivered {want:?}").into());
            }
            Ok(())
        },
    );
}
