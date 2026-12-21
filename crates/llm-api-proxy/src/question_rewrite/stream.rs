// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The complete-tool-call gate of the question rewrite, per provider wire.
//!
//! [`QuestionRewriteStream`] sits on the provider's response bytes. Bytes
//! before a question tool call stream through unchanged. From the event that
//! opens a question call, every event is held until the call is complete,
//! the call is decided ([`super::RewritePlan::decide`]), and the held events
//! are released, re-encoded only where they carry the call:
//!
//! | Wire | Opens | Complete at | Re-encoded |
//! | --- | --- | --- | --- |
//! | Anthropic Messages SSE | `content_block_start` `tool_use` | its `content_block_stop` | `name`; first `input_json_delta` carries the whole input, later ones dropped |
//! | Chat Completions SSE | a `tool_calls[]` delta naming the tool | a `finish_reason` (or `[DONE]`) | `function.name`; first fragment carries the arguments, later ones `""` |
//! | Responses SSE | `response.output_item.added` `function_call` | its `response.output_item.done` | `added`, argument `delta`s (first whole, then `""`), `.done`, `output_item.done`, and the item in `response.completed`/`.incomplete`/`.failed` |
//! | Gemini SSE | — (each chunk carries whole parts) | the chunk | `functionCall.name` and `args` |
//! | any JSON body | — | the body's end | the tool call in place |
//!
//! Unchanged events are released as the identical bytes. SSE events are split
//! per the HTML Living Standard
//! (<https://html.spec.whatwg.org/multipage/server-sent-events.html#event-stream-interpretation>);
//! a re-encoded event keeps its non-`data` lines (`event:`, `id:`) in order
//! and carries its JSON on one `data:` line. A held response larger than
//! [`MAX_HELD_BYTES`] is released unchanged and the rest of it streams
//! through: a question is never truncated.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Map, Value};

use super::{Decision, QuestionCall, RewritePlan};
use crate::notification_injection::NoteWire;

/// The most bytes held while a question call completes.
pub const MAX_HELD_BYTES: usize = 8 * 1024 * 1024;

/// The largest JSON body held to rewrite.
pub const MAX_JSON_BODY_BYTES: usize = 16 * 1024 * 1024;

/// A rewritten call: the shell tool and its arguments as compact JSON text.
#[derive(Debug, Clone)]
struct Rewritten {
    shell_tool: String,
    arguments: String,
}

/// The question rewrite of one provider response body.
pub struct QuestionRewriteStream {
    plan: Arc<RewritePlan>,
    streaming: bool,
    /// Bytes of an SSE event not yet complete, or the whole JSON body.
    pending: Vec<u8>,
    /// Events held while a question call completes.
    held: Vec<Event>,
    held_bytes: usize,
    /// Everything streams through unchanged from here on.
    bypass: bool,
    /// Calls being assembled, keyed per wire.
    open: HashMap<String, OpenCall>,
    /// Decided rewrites by key, applied to every later copy of the item.
    rewrites: HashMap<String, Rewritten>,
    /// Keys whose first argument fragment has been re-encoded.
    first_fragment_sent: HashSet<String>,
    /// Number of question calls decided as rewritten.
    rewritten_calls: usize,
}

#[derive(Debug, Default)]
struct OpenCall {
    tool: String,
    call_id: Option<String>,
    args: String,
    /// Responses `function_call_arguments.done` / `output_item.done` copy.
    final_args: Option<String>,
}

/// One SSE event: its exact bytes and its parsed `data` JSON. Shared with
/// the read injection's response writers (`crate::read_injection::writer`),
/// which split and re-encode events the same way.
#[derive(Debug, Clone)]
pub(crate) struct Event {
    /// The event's exact bytes, its terminating blank line included.
    pub(crate) raw: Vec<u8>,
    /// Its `data` lines joined and parsed as JSON, when they are JSON.
    pub(crate) json: Option<Value>,
    /// Its data is the `[DONE]` sentinel (Chat Completions, Responses).
    pub(crate) done_marker: bool,
}

impl Event {
    pub(crate) fn parse(raw: Vec<u8>) -> Self {
        let mut data = String::new();
        let mut any = false;
        for line in String::from_utf8_lossy(&raw).lines() {
            if let Some(rest) = line.strip_prefix("data:") {
                if any {
                    data.push('\n');
                }
                data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
                any = true;
            }
        }
        let trimmed = data.trim();
        Self {
            json: (any && !trimmed.is_empty())
                .then(|| serde_json::from_str(trimmed).ok())
                .flatten(),
            done_marker: trimmed == "[DONE]",
            raw,
        }
    }

    /// The event's bytes with its data replaced by `json`.
    pub(crate) fn render(&self, json: &Value) -> Vec<u8> {
        let mut out = String::new();
        let mut data_written = false;
        for line in String::from_utf8_lossy(&self.raw).lines() {
            if line.starts_with("data:") {
                if !data_written {
                    out.push_str("data: ");
                    out.push_str(&json.to_string());
                    out.push('\n');
                    data_written = true;
                }
            } else if !line.is_empty() {
                out.push_str(line);
                out.push('\n');
            }
        }
        out.push('\n');
        out.into_bytes()
    }

    pub(crate) fn event_type(&self) -> Option<&str> {
        self.json.as_ref()?.get("type")?.as_str()
    }
}

/// The end of the first complete SSE event in `buf` (after its blank line).
pub(crate) fn event_end(buf: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < buf.len() {
        match buf[i] {
            b'\n' if buf.get(i + 1) == Some(&b'\n') => return Some(i + 2),
            b'\r' if buf[i + 1..].starts_with(b"\n\r\n") => return Some(i + 4),
            b'\r' if buf.get(i + 1) == Some(&b'\r') => return Some(i + 2),
            _ => {}
        }
        i += 1;
    }
    None
}

impl QuestionRewriteStream {
    /// The stage for a response, or `None` when its body is not one the
    /// rewrite can read: not a success, content-encoded, or neither SSE nor
    /// JSON.
    pub fn for_response(
        plan: Arc<RewritePlan>,
        status: u16,
        content_type: Option<&str>,
        content_encoding: Option<&str>,
    ) -> Option<Self> {
        if !(200..300).contains(&status) {
            return None;
        }
        if content_encoding.is_some_and(|e| {
            let e = e.trim();
            !e.is_empty() && !e.eq_ignore_ascii_case("identity")
        }) {
            return None;
        }
        let content_type = content_type.unwrap_or_default().to_ascii_lowercase();
        let streaming = if content_type.contains("text/event-stream") {
            true
        } else if content_type.contains("json") {
            false
        } else {
            return None;
        };
        Some(Self::new(plan, streaming))
    }

    /// A stage over an SSE (`streaming`) or JSON body.
    pub fn new(plan: Arc<RewritePlan>, streaming: bool) -> Self {
        Self {
            plan,
            streaming,
            pending: Vec::new(),
            held: Vec::new(),
            held_bytes: 0,
            bypass: false,
            open: HashMap::new(),
            rewrites: HashMap::new(),
            first_fragment_sent: HashSet::new(),
            rewritten_calls: 0,
        }
    }

    /// How many question calls this response had rewritten so far.
    pub fn rewritten_calls(&self) -> usize {
        self.rewritten_calls
    }

    /// The agent-facing bytes for the next provider chunk.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        if self.bypass {
            return chunk.to_vec();
        }
        self.pending.extend_from_slice(chunk);
        if !self.streaming {
            if self.pending.len() > MAX_JSON_BODY_BYTES {
                self.bypass = true;
                return std::mem::take(&mut self.pending);
            }
            return Vec::new();
        }
        let mut out = Vec::new();
        while let Some(end) = event_end(&self.pending) {
            let raw: Vec<u8> = self.pending.drain(..end).collect();
            out.extend(self.on_event(Event::parse(raw)));
            if self.bypass {
                out.extend(std::mem::take(&mut self.pending));
                return out;
            }
        }
        if self.held_bytes + self.pending.len() > MAX_HELD_BYTES {
            out.extend(self.give_up("limit"));
            out.extend(std::mem::take(&mut self.pending));
        }
        out
    }

    /// Everything still held once the provider stream ended.
    pub fn finish(mut self) -> Vec<u8> {
        if self.bypass {
            return std::mem::take(&mut self.pending);
        }
        if !self.streaming {
            let body = std::mem::take(&mut self.pending);
            return self.rewrite_json_body(&body).unwrap_or(body);
        }
        // A stream cut before its call completed: release what was held, as
        // the provider sent it.
        let mut out = Vec::new();
        if !self.pending.is_empty() {
            let raw = std::mem::take(&mut self.pending);
            out.extend(self.on_event(Event::parse(raw)));
        }
        if !self.open.is_empty() {
            out.extend(self.give_up("stream_incomplete"));
        } else {
            out.extend(self.release());
        }
        out
    }

    /// Release the held events unchanged, record the open calls as passed
    /// through, and stream the rest unchanged.
    fn give_up(&mut self, reason: &'static str) -> Vec<u8> {
        tracing::warn!(
            component = "llm-api-proxy",
            operation = "question_rewrite",
            reason,
            open_calls = self.open.len(),
            "question rewrite gave up on this response; it passes through"
        );
        self.bypass = true;
        self.open.clear();
        self.held_bytes = 0;
        self.held.drain(..).flat_map(|e| e.raw).collect()
    }

    fn hold(&mut self, event: Event) {
        self.held_bytes += event.raw.len();
        self.held.push(event);
    }

    fn on_event(&mut self, event: Event) -> Vec<u8> {
        match self.plan.wire() {
            NoteWire::AnthropicMessages => self.on_anthropic(event),
            NoteWire::OpenAiChatCompletions => self.on_chat(event),
            NoteWire::OpenAiResponses => self.on_responses(event),
            NoteWire::GeminiGenerateContent => self.on_gemini(event),
        }
    }

    /// Decide every open call whose key `ready` admits.
    fn decide_ready(&mut self, ready: impl Fn(&str, &OpenCall) -> bool) {
        let keys: Vec<String> =
            self.open.iter().filter(|(k, c)| ready(k, c)).map(|(k, _)| k.clone()).collect();
        for key in keys {
            let Some(call) = self.open.remove(&key) else {
                continue;
            };
            let args = call.final_args.as_deref().unwrap_or(&call.args);
            let decision = self.plan.decide(
                QuestionCall {
                    tool: &call.tool,
                    call_id: call.call_id.as_deref(),
                    raw_args: args.as_bytes(),
                },
                self.streaming,
            );
            if let Decision::Rewrite {
                shell_tool,
                arguments,
            } = decision
            {
                self.rewritten_calls += 1;
                self.rewrites.insert(
                    key,
                    Rewritten {
                        shell_tool,
                        arguments: Value::Object(arguments).to_string(),
                    },
                );
            }
        }
    }

    /// Release every held event, re-encoding those that carry a rewrite.
    fn release(&mut self) -> Vec<u8> {
        self.held_bytes = 0;
        let held = std::mem::take(&mut self.held);
        held.into_iter().flat_map(|event| self.encode(event)).collect()
    }

    /// The bytes of `event` as delivered: re-encoded when it carries a
    /// rewritten call, else the identical bytes.
    fn encode(&mut self, event: Event) -> Vec<u8> {
        if self.rewrites.is_empty() {
            return event.raw;
        }
        let Some(mut json) = event.json.clone() else {
            return event.raw;
        };
        let changed = match self.plan.wire() {
            NoteWire::AnthropicMessages => match self.patch_anthropic(&mut json) {
                Some(changed) => changed,
                None => return Vec::new(),
            },
            NoteWire::OpenAiChatCompletions => self.patch_chat(&mut json),
            NoteWire::OpenAiResponses => self.patch_responses(&mut json),
            NoteWire::GeminiGenerateContent => false,
        };
        if changed {
            event.render(&json)
        } else {
            event.raw
        }
    }

    // ----- Anthropic Messages -------------------------------------------

    fn on_anthropic(&mut self, event: Event) -> Vec<u8> {
        let json = event.json.as_ref();
        let kind = event.event_type().unwrap_or_default().to_string();
        let index = json.and_then(|j| j.get("index")).and_then(Value::as_u64);
        if self.open.is_empty() && self.held.is_empty() {
            let block = json.and_then(|j| j.get("content_block"));
            let is_question = kind == "content_block_start"
                && block.and_then(|b| b.get("type")).and_then(Value::as_str) == Some("tool_use")
                && block
                    .and_then(|b| b.get("name"))
                    .and_then(Value::as_str)
                    .is_some_and(|n| self.plan.is_question_tool(n));
            if !is_question {
                return event.raw;
            }
            let block = block.expect("checked above");
            let key = format!("{}", index.unwrap_or(0));
            self.open.insert(
                key,
                OpenCall {
                    tool: block["name"].as_str().unwrap_or_default().to_string(),
                    call_id: block.get("id").and_then(Value::as_str).map(str::to_string),
                    ..OpenCall::default()
                },
            );
            self.hold(event);
            return Vec::new();
        }
        let key = format!("{}", index.unwrap_or(u64::MAX));
        if kind == "content_block_delta" {
            if let Some(call) = self.open.get_mut(&key) {
                if let Some(fragment) = json
                    .and_then(|j| j.get("delta"))
                    .filter(|d| d.get("type").and_then(Value::as_str) == Some("input_json_delta"))
                    .and_then(|d| d.get("partial_json"))
                    .and_then(Value::as_str)
                {
                    call.args.push_str(fragment);
                }
            }
        }
        let completes = kind == "content_block_stop" && self.open.contains_key(&key);
        self.hold(event);
        if completes {
            self.decide_ready(|k, _| k == key);
            let mut out = self.release_anthropic(&key);
            self.rewrites.remove(&key);
            self.first_fragment_sent.remove(&key);
            if self.open.is_empty() {
                out.extend(self.release());
            }
            return out;
        }
        Vec::new()
    }

    /// Anthropic: a rewritten call with no `input_json_delta` gets one
    /// synthesized after its `content_block_start`.
    fn release_anthropic(&mut self, key: &str) -> Vec<u8> {
        if !self.rewrites.contains_key(key) {
            return self.release();
        }
        let index: u64 = key.parse().unwrap_or(0);
        let has_delta = self.held.iter().any(|e| {
            e.event_type() == Some("content_block_delta")
                && e.json.as_ref().and_then(|j| j.get("index")).and_then(Value::as_u64)
                    == Some(index)
        });
        if !has_delta {
            if let Some(position) =
                self.held.iter().position(|e| e.event_type() == Some("content_block_start"))
            {
                let delta = serde_json::json!({
                    "type": "content_block_delta",
                    "index": index,
                    "delta": { "type": "input_json_delta", "partial_json": "" },
                });
                let raw = format!("event: content_block_delta\ndata: {delta}\n\n").into_bytes();
                self.held.insert(position + 1, Event::parse(raw));
            }
        }
        self.release()
    }

    /// `Some(changed)`, or `None` when the event is dropped.
    fn patch_anthropic(&mut self, json: &mut Value) -> Option<bool> {
        let key = format!(
            "{}",
            json.get("index").and_then(Value::as_u64).unwrap_or(u64::MAX)
        );
        let Some(rewrite) = self.rewrites.get(&key).cloned() else {
            return Some(false);
        };
        match json.get("type").and_then(Value::as_str) {
            Some("content_block_start") => {
                if let Some(block) = json.get_mut("content_block").and_then(Value::as_object_mut) {
                    block.insert("name".into(), Value::from(rewrite.shell_tool.clone()));
                    block.insert("input".into(), Value::Object(Map::new()));
                }
                Some(true)
            }
            Some("content_block_delta") => {
                if !self.first_fragment_sent.insert(key) {
                    return None;
                }
                if let Some(delta) = json.get_mut("delta").and_then(Value::as_object_mut) {
                    delta.insert(
                        "partial_json".into(),
                        Value::from(rewrite.arguments.clone()),
                    );
                }
                Some(true)
            }
            _ => Some(false),
        }
    }

    // ----- OpenAI Chat Completions --------------------------------------

    fn on_chat(&mut self, event: Event) -> Vec<u8> {
        if event.done_marker {
            if self.held.is_empty() && self.open.is_empty() {
                return event.raw;
            }
            self.decide_ready(|_, _| true);
            let mut out = self.release();
            out.extend(event.raw);
            return out;
        }
        let mut finished = false;
        if let Some(choices) =
            event.json.as_ref().and_then(|j| j.get("choices")).and_then(Value::as_array)
        {
            for (position, choice) in choices.iter().enumerate() {
                let choice_index =
                    choice.get("index").and_then(Value::as_u64).unwrap_or(position as u64);
                let calls = choice
                    .get("delta")
                    .and_then(|d| d.get("tool_calls"))
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten();
                for (position, call) in calls.enumerate() {
                    let index =
                        call.get("index").and_then(Value::as_u64).unwrap_or(position as u64);
                    let key = format!("{choice_index}:{index}");
                    let function = call.get("function");
                    if let Some(name) = function.and_then(|f| f.get("name")).and_then(Value::as_str)
                    {
                        if self.plan.is_question_tool(name) && !self.open.contains_key(&key) {
                            self.open.insert(
                                key.clone(),
                                OpenCall {
                                    tool: name.to_string(),
                                    call_id: call
                                        .get("id")
                                        .and_then(Value::as_str)
                                        .map(str::to_string),
                                    ..OpenCall::default()
                                },
                            );
                        }
                    }
                    if let Some(open) = self.open.get_mut(&key) {
                        if let Some(fragment) =
                            function.and_then(|f| f.get("arguments")).and_then(Value::as_str)
                        {
                            open.args.push_str(fragment);
                        }
                    }
                }
                if choice.get("finish_reason").is_some_and(|r| !r.is_null()) {
                    finished = true;
                }
            }
        }
        if self.open.is_empty() && self.held.is_empty() {
            return event.raw;
        }
        self.hold(event);
        if finished {
            self.decide_ready(|_, _| true);
            return self.release();
        }
        Vec::new()
    }

    fn patch_chat(&mut self, json: &mut Value) -> bool {
        let mut changed = false;
        let Some(choices) = json.get_mut("choices").and_then(Value::as_array_mut) else {
            return false;
        };
        for (position, choice) in choices.iter_mut().enumerate() {
            let choice_index =
                choice.get("index").and_then(Value::as_u64).unwrap_or(position as u64);
            let Some(calls) = choice
                .get_mut("delta")
                .and_then(|d| d.get_mut("tool_calls"))
                .and_then(Value::as_array_mut)
            else {
                continue;
            };
            for (position, call) in calls.iter_mut().enumerate() {
                let index = call.get("index").and_then(Value::as_u64).unwrap_or(position as u64);
                let key = format!("{choice_index}:{index}");
                let Some(rewrite) = self.rewrites.get(&key) else {
                    continue;
                };
                let Some(function) = call.get_mut("function").and_then(Value::as_object_mut) else {
                    continue;
                };
                if function.contains_key("name") {
                    function.insert("name".into(), Value::from(rewrite.shell_tool.clone()));
                }
                if function.contains_key("name") && self.first_fragment_sent.insert(key) {
                    function.insert("arguments".into(), Value::from(rewrite.arguments.clone()));
                } else if function.contains_key("arguments") {
                    function.insert("arguments".into(), Value::from(""));
                }
                changed = true;
            }
        }
        changed
    }

    // ----- OpenAI Responses ---------------------------------------------

    fn on_responses(&mut self, event: Event) -> Vec<u8> {
        let kind = event.event_type().unwrap_or_default().to_string();
        let json = event.json.as_ref();
        let item = json.and_then(|j| j.get("item"));
        let item_key = item
            .and_then(|i| i.get("id").or_else(|| i.get("call_id")))
            .or_else(|| json.and_then(|j| j.get("item_id")))
            .and_then(Value::as_str)
            .map(str::to_string);
        if kind == "response.output_item.added"
            && item.and_then(|i| i.get("type")).and_then(Value::as_str) == Some("function_call")
        {
            if let (Some(name), Some(key)) = (
                item.and_then(|i| i.get("name")).and_then(Value::as_str),
                item_key.clone(),
            ) {
                if self.plan.is_question_tool(name) {
                    self.open.insert(
                        key,
                        OpenCall {
                            tool: name.to_string(),
                            call_id: item
                                .and_then(|i| i.get("call_id"))
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            args: item
                                .and_then(|i| i.get("arguments"))
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            final_args: None,
                        },
                    );
                }
            }
        }
        let mut completes = None;
        if let Some(key) = &item_key {
            if let Some(call) = self.open.get_mut(key) {
                match kind.as_str() {
                    "response.function_call_arguments.delta" => {
                        if let Some(delta) =
                            json.and_then(|j| j.get("delta")).and_then(Value::as_str)
                        {
                            call.args.push_str(delta);
                        }
                    }
                    "response.function_call_arguments.done" => {
                        call.final_args = json
                            .and_then(|j| j.get("arguments"))
                            .and_then(Value::as_str)
                            .map(str::to_string);
                    }
                    "response.output_item.done" => {
                        if let Some(arguments) =
                            item.and_then(|i| i.get("arguments")).and_then(Value::as_str)
                        {
                            call.final_args = Some(arguments.to_string());
                        }
                        completes = Some(key.clone());
                    }
                    _ => {}
                }
            }
        }
        if self.open.is_empty() && self.held.is_empty() && completes.is_none() {
            return self.encode(event);
        }
        self.hold(event);
        if let Some(key) = completes {
            self.decide_ready(|k, _| k == key);
            if self.open.is_empty() {
                return self.release();
            }
        }
        Vec::new()
    }

    fn patch_responses(&mut self, json: &mut Value) -> bool {
        let kind = json.get("type").and_then(Value::as_str).unwrap_or_default().to_string();
        let mut changed = false;
        if let Some(item) = json.get_mut("item").and_then(Value::as_object_mut) {
            changed |= self.patch_responses_item(item, kind == "response.output_item.added");
        }
        let item_id = json.get("item_id").and_then(Value::as_str).map(str::to_string);
        if let Some(rewrite) = item_id.as_ref().and_then(|k| self.rewrites.get(k)).cloned() {
            let key = item_id.expect("checked");
            let object = json.as_object_mut().expect("event is an object");
            match kind.as_str() {
                "response.function_call_arguments.delta" => {
                    let first = self.first_fragment_sent.insert(key);
                    object.insert(
                        "delta".into(),
                        Value::from(if first {
                            rewrite.arguments.clone()
                        } else {
                            String::new()
                        }),
                    );
                    changed = true;
                }
                "response.function_call_arguments.done" => {
                    object.insert("arguments".into(), Value::from(rewrite.arguments.clone()));
                    if object.contains_key("name") {
                        object.insert("name".into(), Value::from(rewrite.shell_tool.clone()));
                    }
                    changed = true;
                }
                _ => {}
            }
        }
        if let Some(output) = json
            .get_mut("response")
            .and_then(|r| r.get_mut("output"))
            .and_then(Value::as_array_mut)
        {
            for item in output.iter_mut().filter_map(Value::as_object_mut) {
                changed |= self.patch_responses_item(item, false);
            }
        }
        changed
    }

    fn patch_responses_item(&mut self, item: &mut Map<String, Value>, added: bool) -> bool {
        let key = item.get("id").or_else(|| item.get("call_id")).and_then(Value::as_str);
        let Some(rewrite) = key.and_then(|k| self.rewrites.get(k)).cloned() else {
            return false;
        };
        let key = key.expect("checked").to_string();
        item.insert("name".into(), Value::from(rewrite.shell_tool.clone()));
        let carries = item.get("arguments").and_then(Value::as_str).is_some_and(|a| !a.is_empty());
        if !added {
            item.insert("arguments".into(), Value::from(rewrite.arguments.clone()));
        } else if carries {
            // An `added` that already carries the arguments carries them
            // whole; the deltas after it then carry nothing.
            item.insert("arguments".into(), Value::from(rewrite.arguments.clone()));
            self.first_fragment_sent.insert(key);
        }
        true
    }

    // ----- Gemini -------------------------------------------------------

    fn on_gemini(&mut self, event: Event) -> Vec<u8> {
        let Some(mut json) = event.json.clone() else {
            return event.raw;
        };
        if self.rewrite_gemini_value(&mut json) {
            event.render(&json)
        } else {
            event.raw
        }
    }

    /// Rewrite every question `functionCall` of a Gemini response object
    /// (plain, or in the Code Assist `response` envelope).
    fn rewrite_gemini_value(&mut self, json: &mut Value) -> bool {
        let root = if json.get("candidates").is_some() {
            json
        } else {
            match json.get_mut("response") {
                Some(inner) => inner,
                None => return false,
            }
        };
        let mut changed = false;
        let Some(candidates) = root.get_mut("candidates").and_then(Value::as_array_mut) else {
            return false;
        };
        for candidate in candidates {
            let Some(parts) = candidate
                .get_mut("content")
                .and_then(|c| c.get_mut("parts"))
                .and_then(Value::as_array_mut)
            else {
                continue;
            };
            for part in parts {
                let Some(call) = part.get_mut("functionCall").and_then(Value::as_object_mut) else {
                    continue;
                };
                let id = call.get("id").and_then(Value::as_str).map(str::to_string);
                changed |= self.rewrite_structured_call(call, "args", id);
            }
        }
        changed
    }

    /// Rewrite a whole call object whose arguments are a structured value
    /// (`args` / `input`) or a JSON string (`arguments`).
    fn rewrite_structured_call(
        &mut self,
        call: &mut Map<String, Value>,
        field: &str,
        call_id: Option<String>,
    ) -> bool {
        let Some(name) = call.get("name").and_then(Value::as_str).map(str::to_string) else {
            return false;
        };
        if !self.plan.is_question_tool(&name) {
            return false;
        }
        let raw = match call.get(field) {
            Some(Value::String(text)) => text.clone(),
            Some(value) => value.to_string(),
            None => String::new(),
        };
        let decision = self.plan.decide(
            QuestionCall {
                tool: &name,
                call_id: call_id.as_deref(),
                raw_args: raw.as_bytes(),
            },
            self.streaming,
        );
        let Decision::Rewrite {
            shell_tool,
            arguments,
        } = decision
        else {
            return false;
        };
        self.rewritten_calls += 1;
        call.insert("name".into(), Value::from(shell_tool));
        let value = if matches!(call.get(field), Some(Value::String(_))) {
            Value::from(Value::Object(arguments).to_string())
        } else {
            Value::Object(arguments)
        };
        call.insert(field.into(), value);
        true
    }

    // ----- JSON bodies --------------------------------------------------

    /// The rewritten body, or `None` when nothing in it changed.
    fn rewrite_json_body(&mut self, body: &[u8]) -> Option<Vec<u8>> {
        let mut json: Value = serde_json::from_slice(body).ok()?;
        let changed = match self.plan.wire() {
            NoteWire::AnthropicMessages => {
                let mut changed = false;
                for block in json
                    .get_mut("content")
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_object_mut)
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
                {
                    let id = block.get("id").and_then(Value::as_str).map(str::to_string);
                    changed |= self.rewrite_structured_call(block, "input", id);
                }
                changed
            }
            NoteWire::OpenAiChatCompletions => {
                let mut changed = false;
                for choice in
                    json.get_mut("choices").and_then(Value::as_array_mut).into_iter().flatten()
                {
                    for call in choice
                        .get_mut("message")
                        .and_then(|m| m.get_mut("tool_calls"))
                        .and_then(Value::as_array_mut)
                        .into_iter()
                        .flatten()
                    {
                        let id = call.get("id").and_then(Value::as_str).map(str::to_string);
                        if let Some(function) =
                            call.get_mut("function").and_then(Value::as_object_mut)
                        {
                            changed |= self.rewrite_structured_call(function, "arguments", id);
                        }
                    }
                }
                changed
            }
            NoteWire::OpenAiResponses => {
                let mut changed = false;
                for item in json
                    .get_mut("output")
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_object_mut)
                    .filter(|i| i.get("type").and_then(Value::as_str) == Some("function_call"))
                {
                    let id = item.get("call_id").and_then(Value::as_str).map(str::to_string);
                    changed |= self.rewrite_structured_call(item, "arguments", id);
                }
                changed
            }
            NoteWire::GeminiGenerateContent => match &mut json {
                Value::Array(chunks) => {
                    let mut changed = false;
                    for chunk in chunks {
                        changed |= self.rewrite_gemini_value(chunk);
                    }
                    changed
                }
                other => self.rewrite_gemini_value(other),
            },
        };
        changed.then(|| serde_json::to_vec(&json).ok()).flatten()
    }
}
