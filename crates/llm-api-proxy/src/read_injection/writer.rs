// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The read injection's response writers
//! (`specs/Shared-Agent-Configuration/Proxy-Delivery.md` § "The edited
//! response"): one [`ResponseEditor`] per edited response, Anthropic
//! Messages and Chat Completions, SSE and JSON.
//!
//! The response the agent gets **replaces** the model's turn:
//!
//! - **kept**, unmodified: the provider's reasoning (Anthropic `thinking` and
//!   `redacted_thinking` blocks with their signatures; Chat Completions'
//!   `reasoning_content`, `reasoning` and `reasoning_details` delta fields),
//!   the usage figures and the response's ids;
//! - **withheld**: the model's text and tool calls, recorded in the ledger
//!   ([`EditRecord`]) and never delivered;
//! - **added**: one read call per file due ([`InjectedCall`]), after the
//!   kept reasoning, and the protocol's tool-call stop (Anthropic
//!   `stop_reason: tool_use`, Chat Completions `finish_reason: tool_calls`).
//!   No text is added.
//!
//! A stream is edited as it streams. Events pass through, byte for byte,
//! until the first one the edit withholds (a text or tool-use block, the
//! stop); from then on every event is held, so that a response the writer
//! must give up on is still relayed exactly as the provider sent it, in its
//! order. When the provider's stream ends (Anthropic `message_stop`, Chat
//! Completions `[DONE]` or the end of the body after a finish reason) the
//! held events are released with the withheld ones left out (a kept Anthropic
//! reasoning block after a withheld block is renumbered: block indices are
//! contiguous on the wire), then the injected calls, then the stop.
//!
//! The terminal step hands the edit to a `commit` callback (the session's
//! ledger) **before** returning its bytes; when the callback fails the held
//! events are released unchanged and nothing is injected. A response this
//! writer does not know (an unknown event, block or stop reason, a body that
//! is not the expected JSON, more than [`MAX_HELD_BYTES`]), a provider error
//! inside the stream, and a stream cut before its end are relayed as they
//! came, with nothing injected ([`EditOutcome`]).
//!
//! SSE events are split and re-encoded with the question rewrite's parser
//! (`crate::question_rewrite::stream::Event`), per the HTML Living Standard
//! (<https://html.spec.whatwg.org/multipage/server-sent-events.html#event-stream-interpretation>).
//! The wire shapes: Anthropic Messages streaming
//! (<https://docs.anthropic.com/en/docs/build-with-claude/streaming>) and
//! OpenAI Chat Completions streaming
//! (<https://platform.openai.com/docs/api-reference/chat-streaming>).

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::ReadWire;
use crate::question_rewrite::stream::{Event, event_end};

/// The most of a provider response held while it is edited (its original
/// bytes, kept for the ledger). A larger response is relayed unchanged.
pub const MAX_HELD_BYTES: usize = 8 * 1024 * 1024;

/// The Anthropic stop reasons a model turn the edit replaces may end with.
/// Any other (`refusal`, `pause_turn`, a future one) is not replaced.
const ANTHROPIC_REPLACEABLE_STOPS: &[&str] =
    &["end_turn", "tool_use", "max_tokens", "stop_sequence"];

/// The Chat Completions finish reasons a model turn the edit replaces may
/// end with. `content_filter` and any other is not replaced.
const CHAT_REPLACEABLE_FINISHES: &[&str] = &["stop", "tool_calls", "length", "function_call"];

/// The Chat Completions delta fields that carry the model's turn: withheld.
/// Every other delta field (`role`, and the reasoning fields
/// `reasoning_content`, `reasoning`, `reasoning_details`) passes as it is.
const CHAT_WITHHELD_FIELDS: &[&str] = &["content", "tool_calls", "function_call"];

/// One read call to inject.
#[derive(Debug, Clone, PartialEq)]
pub struct InjectedCall {
    /// Its id, under the wire's reserved prefix.
    pub id: String,
    /// The read tool.
    pub tool: String,
    /// The absolute path it reads.
    pub path: String,
    /// The launch report key of the value it delivers.
    pub key: String,
    /// The trigger that made it due, as the events name it.
    pub trigger: &'static str,
    /// Its arguments.
    pub arguments: Map<String, Value>,
}

impl InjectedCall {
    /// The call as the ledger records it.
    pub fn ledger_entry(&self) -> Value {
        json!({
            "id": self.id,
            "tool": self.tool,
            "path": self.path,
            "key": self.key,
            "trigger": self.trigger,
            "arguments": Value::Object(self.arguments.clone()),
        })
    }

    fn arguments_text(&self) -> String {
        Value::Object(self.arguments.clone()).to_string()
    }
}

/// What became of one edited response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditOutcome {
    /// Not decided yet: the provider's response has not ended.
    Pending,
    /// The model's turn was replaced by the injected calls.
    Injected,
    /// A shape this writer does not know (why): relayed unchanged.
    NotRecognised(String),
    /// The provider reported an error inside the response (why): relayed
    /// as it is.
    ProviderError(String),
    /// The provider's response ended before the protocol's end: relayed as
    /// it is.
    Cut,
    /// The ledger could not record the edit (why): relayed unchanged.
    NotRecorded(String),
}

/// The edit a terminal step is about to deliver, for the ledger.
#[derive(Debug)]
pub struct EditRecord<'a> {
    /// The wire.
    pub wire: ReadWire,
    /// Whether the response is an SSE stream.
    pub streaming: bool,
    /// Every byte of the provider's response read so far.
    pub provider_original: &'a [u8],
    /// Every byte the agent will have received once the injection is
    /// released: what passed through before, and what this step releases.
    pub delivered: &'a [u8],
    /// The model's withheld text.
    pub withheld_text: &'a str,
    /// The model's withheld tool calls (`id`, `name`, `input`).
    pub withheld_calls: &'a [Value],
    /// The injected calls.
    pub calls: &'a [InjectedCall],
}

/// The callback a terminal step records the edit with: `Err` (why) when it
/// could not, and then nothing is injected.
pub type Commit<'c> = dyn FnMut(&EditRecord<'_>) -> Result<(), String> + 'c;

/// What an Anthropic content block index is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Block {
    /// A `thinking` or `redacted_thinking` block: kept.
    Reasoning,
    /// A `text` block: withheld.
    Text,
    /// A `tool_use` block, the index of its withheld call.
    ToolUse(usize),
}

/// A withheld tool call being assembled from its events.
#[derive(Debug, Clone, Default)]
struct WithheldCall {
    id: Option<String>,
    name: Option<String>,
    /// The arguments' text fragments (`input_json_delta`, `arguments`).
    arguments: String,
    /// The arguments the call's start already carried (an Anthropic
    /// `tool_use` block's `input`).
    initial: Option<Value>,
}

impl WithheldCall {
    fn ledger_entry(&self) -> Value {
        let input = if self.arguments.is_empty() {
            self.initial.clone().unwrap_or(Value::Null)
        } else {
            serde_json::from_str(&self.arguments)
                .unwrap_or_else(|_| Value::String(self.arguments.clone()))
        };
        json!({ "id": self.id, "name": self.name, "input": input })
    }
}

/// The writer of one edited response (module documentation).
#[derive(Debug)]
pub struct ResponseEditor {
    wire: ReadWire,
    streaming: bool,
    calls: Vec<InjectedCall>,
    /// Bytes of an SSE event not yet complete, or the whole JSON body.
    pending: Vec<u8>,
    /// The provider's bytes so far, for the ledger.
    original: Vec<u8>,
    /// The bytes released to the agent so far: for the ledger until the
    /// decision, and, once the model's turn was replaced, every byte the
    /// agent received ([`Self::delivered_when_injected`]).
    delivered: Vec<u8>,
    /// Events held since the first withheld one.
    held: Vec<Event>,
    holding: bool,
    outcome: EditOutcome,
    /// Anthropic: what each content block index is.
    blocks: HashMap<u64, Block>,
    /// Anthropic: the index each kept block has on the agent's side.
    renumber: HashMap<u64, u64>,
    /// Anthropic: the next free index on the agent's side.
    next_index: u64,
    /// Chat Completions: the withheld call of each `tool_calls[].index`.
    chat_calls: HashMap<u64, usize>,
    /// Chat Completions: a finish reason was seen.
    finish_seen: bool,
    withheld_text: String,
    withheld_calls: Vec<WithheldCall>,
}

/// Whether an SSE event carries a non-empty `data` field (an event with
/// none, a comment or a keep-alive, carries nothing to edit).
fn has_data(event: &Event) -> bool {
    String::from_utf8_lossy(&event.raw)
        .lines()
        .any(|line| line.strip_prefix("data:").is_some_and(|data| !data.trim().is_empty()))
}

impl ResponseEditor {
    /// The writer of a `wire` response, an SSE stream when `streaming`, that
    /// injects `calls`.
    pub fn new(wire: ReadWire, streaming: bool, calls: Vec<InjectedCall>) -> Self {
        Self {
            wire,
            streaming,
            calls,
            pending: Vec::new(),
            original: Vec::new(),
            delivered: Vec::new(),
            held: Vec::new(),
            holding: false,
            outcome: EditOutcome::Pending,
            blocks: HashMap::new(),
            renumber: HashMap::new(),
            next_index: 0,
            chat_calls: HashMap::new(),
            finish_seen: false,
            withheld_text: String::new(),
            withheld_calls: Vec::new(),
        }
    }

    /// What became of the response so far.
    pub fn outcome(&self) -> &EditOutcome {
        &self.outcome
    }

    fn decided(&self) -> bool {
        self.outcome != EditOutcome::Pending
    }

    /// Every byte the agent received, once the model's turn was replaced
    /// ([`EditOutcome::Injected`]): the kept reasoning and the injected calls,
    /// without the withheld turn. `None` for any other outcome, whose bytes
    /// are the provider's own. The tool calls the agent will run are read
    /// from these bytes, never from the provider's: a withheld call never
    /// reaches the agent (Proxy-Delivery.md § "The edited response").
    pub fn delivered_when_injected(&self) -> Option<&[u8]> {
        (self.outcome == EditOutcome::Injected).then_some(self.delivered.as_slice())
    }

    /// `bytes`, released after the decision, as they reach the agent; kept
    /// for [`Self::delivered_when_injected`] when the turn was replaced.
    fn after_decision(&mut self, bytes: Vec<u8>) -> Vec<u8> {
        if self.outcome == EditOutcome::Injected {
            self.delivered.extend_from_slice(&bytes);
        }
        bytes
    }

    /// The agent-facing bytes for the next provider chunk.
    pub fn push(&mut self, chunk: &[u8], commit: &mut Commit<'_>) -> Vec<u8> {
        if self.decided() {
            return self.after_decision(chunk.to_vec());
        }
        self.original.extend_from_slice(chunk);
        self.pending.extend_from_slice(chunk);
        if self.original.len() > MAX_HELD_BYTES {
            let mut out = self.give_up(
                EditOutcome::NotRecognised(format!(
                    "the response is larger than {MAX_HELD_BYTES} bytes"
                )),
                None,
            );
            out.extend(std::mem::take(&mut self.pending));
            return out;
        }
        if !self.streaming {
            return Vec::new();
        }
        let mut out = Vec::new();
        while let Some(end) = event_end(&self.pending) {
            let raw: Vec<u8> = self.pending.drain(..end).collect();
            out.extend(self.on_event_tracked(Event::parse(raw), commit));
            if self.decided() {
                // After the decision every later byte is relayed as it came.
                let rest = std::mem::take(&mut self.pending);
                out.extend(self.after_decision(rest));
                break;
            }
        }
        out
    }

    /// Everything still held once the provider's response ended (its body
    /// was read to its end, or the stream's terminal event was seen).
    pub fn finish(&mut self, commit: &mut Commit<'_>) -> Vec<u8> {
        if self.decided() {
            let rest = std::mem::take(&mut self.pending);
            return self.after_decision(rest);
        }
        if !self.streaming {
            return self.finish_json(commit);
        }
        let mut out = Vec::new();
        // A last event without its blank line is complete: the relay stops
        // reading at the terminal event's data line.
        if !self.pending.iter().all(u8::is_ascii_whitespace) {
            let raw = std::mem::take(&mut self.pending);
            out.extend(self.on_event_tracked(Event::parse(raw), commit));
        }
        if !self.decided() {
            if self.wire == ReadWire::ChatCompletions && self.finish_seen {
                // Some providers end a Chat Completions stream after its
                // finish reason without `[DONE]`.
                out.extend(self.finalize_chat(None, commit));
            } else {
                out.extend(self.give_up(EditOutcome::Cut, None));
            }
        }
        let rest = std::mem::take(&mut self.pending);
        out.extend(self.after_decision(rest));
        out
    }

    /// The provider's response failed before its end: everything held, as
    /// the provider sent it; nothing is injected.
    pub fn abandon(&mut self) -> Vec<u8> {
        if self.decided() {
            let rest = std::mem::take(&mut self.pending);
            return self.after_decision(rest);
        }
        let mut out = self.give_up(EditOutcome::Cut, None);
        out.extend(std::mem::take(&mut self.pending));
        out
    }

    /// [`Self::on_event`], noting what it releases before the decision as
    /// delivered, for the ledger record of a later terminal step. The
    /// terminal step's own bytes are in its record already.
    fn on_event_tracked(&mut self, event: Event, commit: &mut Commit<'_>) -> Vec<u8> {
        let produced = self.on_event(event, commit);
        if !self.decided() {
            self.delivered.extend_from_slice(&produced);
        }
        produced
    }

    /// Release every held event (and `current`) as the provider sent it,
    /// with `outcome`.
    fn give_up(&mut self, outcome: EditOutcome, current: Option<Event>) -> Vec<u8> {
        self.outcome = outcome;
        let mut out: Vec<u8> = self.held.drain(..).flat_map(|event| event.raw).collect();
        if let Some(event) = current {
            out.extend(event.raw);
        }
        self.original = Vec::new();
        out
    }

    /// An event the edit neither keeps apart nor withholds: passed through
    /// until holding started, held after.
    fn neutral(&mut self, event: Event) -> Vec<u8> {
        if self.holding {
            self.held.push(event);
            Vec::new()
        } else {
            event.raw
        }
    }

    fn hold(&mut self, event: Event) -> Vec<u8> {
        self.holding = true;
        self.held.push(event);
        Vec::new()
    }

    fn on_event(&mut self, event: Event, commit: &mut Commit<'_>) -> Vec<u8> {
        match self.wire {
            ReadWire::AnthropicMessages => self.on_anthropic(event, commit),
            ReadWire::ChatCompletions => self.on_chat(event, commit),
        }
    }

    /// Record the edit, then release `out`; when it cannot be recorded,
    /// release the held events and `current` as the provider sent them.
    fn commit_or_relay(
        &mut self,
        out: Vec<u8>,
        current: Vec<u8>,
        commit: &mut Commit<'_>,
    ) -> Vec<u8> {
        let mut delivered = self.delivered.clone();
        delivered.extend_from_slice(&out);
        let withheld_calls: Vec<Value> =
            self.withheld_calls.iter().map(WithheldCall::ledger_entry).collect();
        let record = EditRecord {
            wire: self.wire,
            streaming: self.streaming,
            provider_original: &self.original,
            delivered: &delivered,
            withheld_text: &self.withheld_text,
            withheld_calls: &withheld_calls,
            calls: &self.calls,
        };
        match commit(&record) {
            Ok(()) => {
                self.outcome = EditOutcome::Injected;
                self.held.clear();
                self.original = Vec::new();
                self.delivered = delivered;
                out
            }
            Err(why) => {
                let mut raw = self.give_up(EditOutcome::NotRecorded(why), None);
                raw.extend(current);
                raw
            }
        }
    }

    // ----- Anthropic Messages ---------------------------------------------

    fn on_anthropic(&mut self, event: Event, commit: &mut Commit<'_>) -> Vec<u8> {
        let Some(json) = event.json.clone() else {
            if has_data(&event) {
                return self.give_up(
                    EditOutcome::NotRecognised("an event whose data is not JSON".to_string()),
                    Some(event),
                );
            }
            return self.neutral(event);
        };
        let kind = json.get("type").and_then(Value::as_str).unwrap_or_default();
        match kind {
            "message_start" | "ping" => self.neutral(event),
            "content_block_start" => {
                let Some(index) = json.get("index").and_then(Value::as_u64) else {
                    return self.give_up(
                        EditOutcome::NotRecognised("a content block with no index".to_string()),
                        Some(event),
                    );
                };
                let block = json.get("content_block");
                match block.and_then(|b| b.get("type")).and_then(Value::as_str) {
                    Some("thinking" | "redacted_thinking") => {
                        self.blocks.insert(index, Block::Reasoning);
                        if self.holding {
                            // Delivered later, after every earlier block the
                            // agent gets: renumbered to the next free index.
                            self.renumber.insert(index, self.next_index);
                            self.next_index += 1;
                            self.held.push(event);
                            Vec::new()
                        } else {
                            self.renumber.insert(index, index);
                            self.next_index = self.next_index.max(index + 1);
                            event.raw
                        }
                    }
                    Some("text") => {
                        self.blocks.insert(index, Block::Text);
                        if let Some(text) =
                            block.and_then(|b| b.get("text")).and_then(Value::as_str)
                        {
                            self.withheld_text.push_str(text);
                        }
                        self.hold(event)
                    }
                    Some("tool_use") => {
                        self.withheld_calls.push(WithheldCall {
                            id: block
                                .and_then(|b| b.get("id"))
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            name: block
                                .and_then(|b| b.get("name"))
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            arguments: String::new(),
                            initial: block.and_then(|b| b.get("input")).cloned(),
                        });
                        self.blocks.insert(index, Block::ToolUse(self.withheld_calls.len() - 1));
                        self.hold(event)
                    }
                    other => self.give_up(
                        EditOutcome::NotRecognised(format!(
                            "a content block of type {}",
                            other.unwrap_or("(none)")
                        )),
                        Some(event),
                    ),
                }
            }
            "content_block_delta" | "content_block_stop" => {
                let block = json
                    .get("index")
                    .and_then(Value::as_u64)
                    .and_then(|index| self.blocks.get(&index).copied());
                match block {
                    None => self.give_up(
                        EditOutcome::NotRecognised(format!(
                            "a {kind} of a block that never started"
                        )),
                        Some(event),
                    ),
                    Some(Block::Reasoning) => self.neutral(event),
                    Some(Block::Text) => {
                        if let Some(text) = json.pointer("/delta/text").and_then(Value::as_str) {
                            self.withheld_text.push_str(text);
                        }
                        self.hold(event)
                    }
                    Some(Block::ToolUse(call)) => {
                        if let Some(fragment) =
                            json.pointer("/delta/partial_json").and_then(Value::as_str)
                        {
                            self.withheld_calls[call].arguments.push_str(fragment);
                        }
                        self.hold(event)
                    }
                }
            }
            "message_delta" => match json.pointer("/delta/stop_reason").and_then(Value::as_str) {
                Some(stop) if ANTHROPIC_REPLACEABLE_STOPS.contains(&stop) => self.hold(event),
                stop => self.give_up(
                    EditOutcome::NotRecognised(format!(
                        "the stop reason {}",
                        stop.unwrap_or("(none)")
                    )),
                    Some(event),
                ),
            },
            "message_stop" => self.finalize_anthropic(event, commit),
            "error" => self.give_up(
                EditOutcome::ProviderError(format!(
                    "the provider reported an error inside the stream ({})",
                    json.pointer("/error/type").and_then(Value::as_str).unwrap_or("untyped")
                )),
                Some(event),
            ),
            other => self.give_up(
                EditOutcome::NotRecognised(format!("an event of type {other:?}")),
                Some(event),
            ),
        }
    }

    /// `message_stop`: the kept events, renumbered where a withheld block
    /// came before them, the injected blocks, the `message_delta` with the
    /// tool-use stop, and `stop` itself.
    fn finalize_anthropic(&mut self, stop: Event, commit: &mut Commit<'_>) -> Vec<u8> {
        let mut out = Vec::new();
        let mut message_delta = None;
        for event in &self.held {
            let Some(json) = &event.json else {
                out.extend_from_slice(&event.raw);
                continue;
            };
            match json.get("type").and_then(Value::as_str).unwrap_or_default() {
                "content_block_start" | "content_block_delta" | "content_block_stop" => {
                    let index = json.get("index").and_then(Value::as_u64).unwrap_or(u64::MAX);
                    if self.blocks.get(&index) != Some(&Block::Reasoning) {
                        continue; // withheld
                    }
                    let delivered_index = self.renumber.get(&index).copied().unwrap_or(index);
                    if delivered_index == index {
                        out.extend_from_slice(&event.raw);
                    } else {
                        let mut renumbered = json.clone();
                        renumbered["index"] = json!(delivered_index);
                        out.extend(event.render(&renumbered));
                    }
                }
                "message_delta" => {
                    let mut delta = json.clone();
                    delta["delta"]["stop_reason"] = json!("tool_use");
                    delta["delta"]["stop_sequence"] = Value::Null;
                    message_delta = Some(event.render(&delta));
                }
                _ => out.extend_from_slice(&event.raw),
            }
        }
        let Some(message_delta) = message_delta else {
            return self.give_up(
                EditOutcome::NotRecognised("a message_stop with no message_delta".to_string()),
                Some(stop),
            );
        };
        for (offset, call) in self.calls.iter().enumerate() {
            out.extend(anthropic_injected_block(
                self.next_index + offset as u64,
                call,
            ));
        }
        out.extend(message_delta);
        out.extend_from_slice(&stop.raw);
        self.commit_or_relay(out, stop.raw, commit)
    }

    // ----- Chat Completions -----------------------------------------------

    fn on_chat(&mut self, event: Event, commit: &mut Commit<'_>) -> Vec<u8> {
        if event.done_marker {
            return self.finalize_chat(Some(event), commit);
        }
        let Some(json) = event.json.clone() else {
            if has_data(&event) {
                return self.give_up(
                    EditOutcome::NotRecognised("a chunk whose data is not JSON".to_string()),
                    Some(event),
                );
            }
            return self.neutral(event);
        };
        if json.get("error").is_some_and(|error| !error.is_null()) {
            return self.give_up(
                EditOutcome::ProviderError(
                    "the provider reported an error inside the stream".to_string(),
                ),
                Some(event),
            );
        }
        let Some(choices) = json.get("choices").and_then(Value::as_array) else {
            return self.give_up(
                EditOutcome::NotRecognised("a chunk with no choices".to_string()),
                Some(event),
            );
        };
        // A chunk with no choice carries the usage (`stream_options.include_usage`).
        let Some(choice) = choices.first() else {
            return self.neutral(event);
        };
        if choices.len() > 1 || choice.get("index").and_then(Value::as_u64).unwrap_or(0) != 0 {
            return self.give_up(
                EditOutcome::NotRecognised("a chunk of several choices".to_string()),
                Some(event),
            );
        }
        let delta = choice.get("delta");
        if delta
            .and_then(|d| d.get("refusal"))
            .and_then(Value::as_str)
            .is_some_and(|refusal| !refusal.is_empty())
        {
            return self.give_up(
                EditOutcome::NotRecognised("a refusal".to_string()),
                Some(event),
            );
        }
        let mut withheld = false;
        if let Some(text) = delta.and_then(|d| d.get("content")).and_then(Value::as_str) {
            if !text.is_empty() {
                self.withheld_text.push_str(text);
                withheld = true;
            }
        }
        let tool_calls = delta.and_then(|d| d.get("tool_calls")).and_then(Value::as_array);
        for (position, call) in tool_calls.into_iter().flatten().enumerate() {
            withheld = true;
            let index = call.get("index").and_then(Value::as_u64).unwrap_or(position as u64);
            let next = self.withheld_calls.len();
            let slot = *self.chat_calls.entry(index).or_insert(next);
            if slot == next {
                self.withheld_calls.push(WithheldCall::default());
            }
            let withheld_call = &mut self.withheld_calls[slot];
            if let Some(id) = call.get("id").and_then(Value::as_str) {
                withheld_call.id = Some(id.to_string());
            }
            let function = call.get("function");
            if let Some(name) = function.and_then(|f| f.get("name")).and_then(Value::as_str) {
                withheld_call.name = Some(name.to_string());
            }
            if let Some(fragment) =
                function.and_then(|f| f.get("arguments")).and_then(Value::as_str)
            {
                withheld_call.arguments.push_str(fragment);
            }
        }
        if let Some(function) = delta.and_then(|d| d.get("function_call")).filter(|f| f.is_object())
        {
            withheld = true;
            if self.withheld_calls.is_empty() {
                self.withheld_calls.push(WithheldCall::default());
            }
            let legacy = &mut self.withheld_calls[0];
            if let Some(name) = function.get("name").and_then(Value::as_str) {
                legacy.name = Some(name.to_string());
            }
            if let Some(fragment) = function.get("arguments").and_then(Value::as_str) {
                legacy.arguments.push_str(fragment);
            }
        }
        let finish = choice.get("finish_reason").filter(|finish| !finish.is_null());
        if let Some(finish) = finish {
            match finish.as_str() {
                Some(reason) if CHAT_REPLACEABLE_FINISHES.contains(&reason) => {}
                other => {
                    return self.give_up(
                        EditOutcome::NotRecognised(format!(
                            "the finish reason {}",
                            other.unwrap_or("(not a string)")
                        )),
                        Some(event),
                    );
                }
            }
            if self.finish_seen {
                return self.give_up(
                    EditOutcome::NotRecognised("a second finish reason".to_string()),
                    Some(event),
                );
            }
            self.finish_seen = true;
        }
        if withheld || finish.is_some() {
            self.hold(event)
        } else {
            self.neutral(event)
        }
    }

    /// `[DONE]` (`done`), or the end of a stream after its finish reason
    /// (`None`): the held chunks with the withheld fields left out, the
    /// injected calls and the finish chunk with `finish_reason: tool_calls`
    /// in its place, the chunks after it (usage), and `[DONE]`.
    fn finalize_chat(&mut self, done: Option<Event>, commit: &mut Commit<'_>) -> Vec<u8> {
        if !self.finish_seen {
            return self.give_up(
                EditOutcome::NotRecognised("the stream ended with no finish reason".to_string()),
                done,
            );
        }
        let mut out = Vec::new();
        for event in &self.held {
            let Some(json) = &event.json else {
                out.extend_from_slice(&event.raw);
                continue;
            };
            let finishes =
                json.pointer("/choices/0/finish_reason").is_some_and(|finish| !finish.is_null());
            let mut stripped = json.clone();
            let removed = strip_chat_delta(&mut stripped);
            if finishes {
                out.extend(chat_injected_chunk(json, &self.calls));
                stripped["choices"][0]["finish_reason"] = json!("tool_calls");
                out.extend(event.render(&stripped));
            } else if !removed {
                out.extend_from_slice(&event.raw);
            } else if !chat_chunk_is_empty(&stripped) {
                out.extend(event.render(&stripped));
            }
            // A chunk that carried only withheld content is left out.
        }
        let current = match &done {
            Some(done) => {
                out.extend_from_slice(&done.raw);
                done.raw.clone()
            }
            None => Vec::new(),
        };
        self.commit_or_relay(out, current, commit)
    }

    // ----- JSON bodies ----------------------------------------------------

    fn finish_json(&mut self, commit: &mut Commit<'_>) -> Vec<u8> {
        let body = std::mem::take(&mut self.pending);
        let Ok(parsed) = serde_json::from_slice::<Value>(&body) else {
            self.outcome = EditOutcome::NotRecognised("the body is not JSON".to_string());
            return body;
        };
        let edited = match self.wire {
            ReadWire::AnthropicMessages => self.edit_anthropic_json(parsed),
            ReadWire::ChatCompletions => self.edit_chat_json(parsed),
        };
        match edited.and_then(|value| {
            serde_json::to_vec(&value).map_err(|error| {
                EditOutcome::NotRecognised(format!("the edited body does not serialize: {error}"))
            })
        }) {
            Ok(out) => self.commit_or_relay(out, body, commit),
            Err(outcome) => {
                self.outcome = outcome;
                body
            }
        }
    }

    fn edit_anthropic_json(&mut self, mut message: Value) -> Result<Value, EditOutcome> {
        if message.get("type").and_then(Value::as_str) == Some("error") {
            return Err(EditOutcome::ProviderError(
                "the provider answered with an error body".to_string(),
            ));
        }
        if message.get("type").and_then(Value::as_str) != Some("message") {
            return Err(EditOutcome::NotRecognised(
                "the body is not a message".to_string(),
            ));
        }
        match message.get("stop_reason").and_then(Value::as_str) {
            Some(stop) if ANTHROPIC_REPLACEABLE_STOPS.contains(&stop) => {}
            stop => {
                return Err(EditOutcome::NotRecognised(format!(
                    "the stop reason {}",
                    stop.unwrap_or("(none)")
                )));
            }
        }
        let Some(content) = message.get("content").and_then(Value::as_array) else {
            return Err(EditOutcome::NotRecognised(
                "the message has no content".to_string(),
            ));
        };
        let mut kept = Vec::new();
        for block in content {
            match block.get("type").and_then(Value::as_str) {
                Some("thinking" | "redacted_thinking") => kept.push(block.clone()),
                Some("text") => {
                    self.withheld_text
                        .push_str(block.get("text").and_then(Value::as_str).unwrap_or_default());
                }
                Some("tool_use") => self.withheld_calls.push(WithheldCall {
                    id: block.get("id").and_then(Value::as_str).map(str::to_string),
                    name: block.get("name").and_then(Value::as_str).map(str::to_string),
                    arguments: String::new(),
                    initial: block.get("input").cloned(),
                }),
                other => {
                    return Err(EditOutcome::NotRecognised(format!(
                        "a content block of type {}",
                        other.unwrap_or("(none)")
                    )));
                }
            }
        }
        kept.extend(self.calls.iter().map(|call| {
            json!({
                "type": "tool_use",
                "id": call.id,
                "name": call.tool,
                "input": Value::Object(call.arguments.clone()),
            })
        }));
        message["content"] = Value::Array(kept);
        message["stop_reason"] = json!("tool_use");
        message["stop_sequence"] = Value::Null;
        Ok(message)
    }

    fn edit_chat_json(&mut self, mut completion: Value) -> Result<Value, EditOutcome> {
        if completion.get("error").is_some_and(|error| !error.is_null()) {
            return Err(EditOutcome::ProviderError(
                "the provider answered with an error body".to_string(),
            ));
        }
        let Some(choices) = completion.get("choices").and_then(Value::as_array) else {
            return Err(EditOutcome::NotRecognised(
                "the completion has no choices".to_string(),
            ));
        };
        if choices.len() != 1 {
            return Err(EditOutcome::NotRecognised(format!(
                "the completion has {} choices",
                choices.len()
            )));
        }
        let choice = &choices[0];
        match choice.get("finish_reason").and_then(Value::as_str) {
            Some(reason) if CHAT_REPLACEABLE_FINISHES.contains(&reason) => {}
            other => {
                return Err(EditOutcome::NotRecognised(format!(
                    "the finish reason {}",
                    other.unwrap_or("(none)")
                )));
            }
        }
        let Some(message) = choice.get("message").and_then(Value::as_object) else {
            return Err(EditOutcome::NotRecognised(
                "the choice has no message".to_string(),
            ));
        };
        if message.get("refusal").is_some_and(|refusal| !refusal.is_null()) {
            return Err(EditOutcome::NotRecognised("a refusal".to_string()));
        }
        match message.get("content") {
            Some(Value::String(text)) => self.withheld_text.push_str(text),
            Some(Value::Array(parts)) => {
                for part in parts {
                    self.withheld_text
                        .push_str(part.get("text").and_then(Value::as_str).unwrap_or_default());
                }
            }
            _ => {}
        }
        for call in message.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
            let function = call.get("function");
            self.withheld_calls.push(WithheldCall {
                id: call.get("id").and_then(Value::as_str).map(str::to_string),
                name: function
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                arguments: function
                    .and_then(|f| f.get("arguments"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                initial: None,
            });
        }
        if let Some(function) = message.get("function_call").filter(|f| f.is_object()) {
            self.withheld_calls.push(WithheldCall {
                id: None,
                name: function.get("name").and_then(Value::as_str).map(str::to_string),
                arguments: function
                    .get("arguments")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                initial: None,
            });
        }
        let tool_calls: Vec<Value> = self
            .calls
            .iter()
            .map(|call| {
                json!({
                    "id": call.id,
                    "type": "function",
                    "function": { "name": call.tool, "arguments": call.arguments_text() },
                })
            })
            .collect();
        let choice = &mut completion["choices"][0];
        if let Some(message) = choice.get_mut("message").and_then(Value::as_object_mut) {
            message.insert("content".to_string(), Value::Null);
            message.insert("tool_calls".to_string(), Value::Array(tool_calls));
            message.remove("function_call");
        }
        choice["finish_reason"] = json!("tool_calls");
        Ok(completion)
    }
}

/// One injected Anthropic `tool_use` block at `index`: its start (empty
/// input), one `input_json_delta` with the whole arguments, its stop
/// (Proxy-Delivery.md § "The edited response", Per wire protocol).
fn anthropic_injected_block(index: u64, call: &InjectedCall) -> Vec<u8> {
    let start = json!({
        "type": "content_block_start",
        "index": index,
        "content_block": { "type": "tool_use", "id": call.id, "name": call.tool, "input": {} },
    });
    let delta = json!({
        "type": "content_block_delta",
        "index": index,
        "delta": { "type": "input_json_delta", "partial_json": call.arguments_text() },
    });
    let stop = json!({ "type": "content_block_stop", "index": index });
    format!(
        "event: content_block_start\ndata: {start}\n\n\
         event: content_block_delta\ndata: {delta}\n\n\
         event: content_block_stop\ndata: {stop}\n\n"
    )
    .into_bytes()
}

/// The Chat Completions chunk that carries the injected calls, with the
/// response's own ids and model from `template` (a chunk of the response).
fn chat_injected_chunk(template: &Value, calls: &[InjectedCall]) -> Vec<u8> {
    let mut chunk = Map::new();
    for field in [
        "id",
        "object",
        "created",
        "model",
        "system_fingerprint",
        "service_tier",
    ] {
        if let Some(value) = template.get(field) {
            chunk.insert(field.to_string(), value.clone());
        }
    }
    let tool_calls: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(index, call)| {
            json!({
                "index": index,
                "id": call.id,
                "type": "function",
                "function": { "name": call.tool, "arguments": call.arguments_text() },
            })
        })
        .collect();
    chunk.insert(
        "choices".to_string(),
        json!([{ "index": 0, "delta": { "tool_calls": tool_calls }, "finish_reason": null }]),
    );
    format!("data: {}\n\n", Value::Object(chunk)).into_bytes()
}

/// Leave the withheld fields out of a chunk's first choice's delta: whether
/// any was there.
fn strip_chat_delta(chunk: &mut Value) -> bool {
    let Some(delta) = chunk.pointer_mut("/choices/0/delta").and_then(Value::as_object_mut) else {
        return false;
    };
    let mut removed = false;
    for field in CHAT_WITHHELD_FIELDS {
        removed |= delta.remove(*field).is_some();
    }
    removed
}

/// Whether a stripped chunk carries nothing for the agent: an empty delta,
/// no finish reason, no usage. A delta that keeps its `role` is not empty:
/// the role is not the model's text or a call, so it is never withheld
/// (Proxy-Delivery.md § "The edited response"), and a client that takes the
/// message's role from its first delta still finds it.
fn chat_chunk_is_empty(chunk: &Value) -> bool {
    let delta_empty = chunk
        .pointer("/choices/0/delta")
        .and_then(Value::as_object)
        .is_none_or(serde_json::Map::is_empty);
    let usage = chunk.get("usage").is_some_and(|usage| !usage.is_null());
    delta_empty && !usage
}
