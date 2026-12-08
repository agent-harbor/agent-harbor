// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The feed stage's **seed script** (`specs/Active-Proxy.md` § "Journal-feed
//! turns", the seeded start; `specs/Manager-Agent.md` `FM-AREQ36`).
//!
//! A baseline whose spec carries a [`SeedScript`] is answered with the
//! script's turns instead of the fixed feed reply. Which turn a request gets
//! is read from the request itself, never from a counter, so a retried
//! request gets the answer it got before ([`decide`]):
//!
//! - its last message answers step k's calls (their [`tool_use_id`]s): step
//!   k+1, or the hand-off turn after the last step. Any of step k's results
//!   that is an error or missing fails the seed;
//! - it holds no seed results and the seed has not started: the first
//!   main-loop turn (it offers tools, or holds [`SEED_START_PROMPT`] as a
//!   text block of its own) gets step 1, failing as `ToolNotOffered` when it
//!   offers none of the step's tools; any other request (a quota probe, a
//!   title request: no tools) gets the fixed reply;
//! - the seed was handed off, and the request is not a retry of the request
//!   the hand-off answered: the fixed feed reply, as for any baseline. The
//!   baseline is never forwarded; its forks are (`FM-AREQ36`).
//!
//! Seed turns are never warmed: they stand mid tool loop, where a
//! `max_tokens: 1` copy may be refused under thinking. The first fork
//! writes the seeded prefix to the provider's cache.
//!
//! A failed seed is answered once with a text turn naming the failure, which
//! ends the agent's tool loop, and every later turn of the baseline is
//! refused (`400`): a session that believes something false is never handed off.
//! Whether the seed was handed off or failed is kept in a small file per
//! baseline in the spec's `state_dir`, so a proxy restarted mid-session keeps
//! answering (or refusing) as before.

use std::path::Path;

use ah_domain_types::manager_seed::{
    SEED_START_PROMPT, SEED_TOOL_USE_ID_PREFIX, SeedScript, seed_tool_use_id,
};
pub use ah_domain_types::manager_seed::{SeedState, read_state, state_path};
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Value, json};

use crate::manager_feed::conversation_messages;
use crate::monitor_bootstrap::SyntheticResponse;

/// Every message id of a scripted seed turn starts with this (inside the
/// proxy's reserved `msg_agentharbor_` prefix).
pub const SEED_MESSAGE_ID_PREFIX: &str = "msg_agentharbor_seed_";

/// The `x-agent-harbor-synthesized` value of a scripted seed turn.
pub const SYNTHESIZED_MANAGER_SEED: &str = "manager-seed";

/// The step and call a seed tool-use id names
/// ([`seed_tool_use_id`]: `toolu_ahseed_<step>_<call>`, 0-based), or `None`
/// for any other id. Strict: decimal digits without a leading zero, so no
/// other spelling reads as a seed call.
pub fn parse_seed_tool_use_id(id: &str) -> Option<(usize, usize)> {
    let (step, call) = id.strip_prefix(SEED_TOOL_USE_ID_PREFIX)?.split_once('_')?;
    let field = |text: &str| {
        let canonical = !text.is_empty()
            && text.len() <= 4
            && text.bytes().all(|byte| byte.is_ascii_digit())
            && (text == "0" || !text.starts_with('0'));
        canonical.then(|| text.parse::<usize>().ok()).flatten()
    };
    Some((field(step)?, field(call)?))
}

/// The most bytes of a failed call's result a ledger record or the failure
/// turn quotes.
pub const MAX_ERROR_EXCERPT_BYTES: usize = 512;

/// What a seeded baseline's turn gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeedDecision {
    /// Answer with this step (0-based).
    Step(usize),
    /// Answer with the hand-off turn.
    Handoff,
    /// The fixed feed reply: a side request while seeding, or any turn
    /// after the hand-off.
    FixedReply,
    /// The seed fails here: answer with the failure turn, and refuse what
    /// follows.
    Fail(SeedFailure),
    /// The seed failed earlier: refuse the request.
    Refuse,
}

/// Why a seed failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeedFailure {
    /// The step (0-based) whose call failed, or the step that could not be
    /// played.
    pub step: usize,
    /// The call (0-based), when one call is to blame.
    pub call: Option<usize>,
    /// The call's tool, when one call is to blame.
    pub tool: Option<String>,
    /// What went wrong.
    pub reason: SeedFailureReason,
    /// An excerpt of the call's result, at most
    /// [`MAX_ERROR_EXCERPT_BYTES`].
    pub excerpt: Option<String>,
}

/// The kinds of [`SeedFailure`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SeedFailureReason {
    /// The agent ran the call and reported an error (`is_error`).
    ToolError,
    /// The agent's request holds no result for the call.
    MissingResult,
    /// The agent does not offer the step's tool.
    ToolNotOffered,
    /// The session went on without the step's results: the agent's turn was
    /// interrupted, or the conversation was changed under the seed.
    Interrupted,
}

impl SeedFailureReason {
    fn describe(self) -> &'static str {
        match self {
            Self::ToolError => "the tool reported an error",
            Self::MissingResult => "the agent sent no result for it",
            Self::ToolNotOffered => "the agent does not offer this tool",
            Self::Interrupted => "the session went on without the step's results",
        }
    }
}

/// What a seeded baseline's request gets ([`SeedDecision`]), from the
/// script, the request and the baseline's [`SeedState`]. Pure.
pub fn decide(script: &SeedScript, state: SeedState, payload: &Value) -> SeedDecision {
    if state.failed {
        return SeedDecision::Refuse;
    }
    let messages = conversation_messages(payload);
    if let Some(last) = messages.last().filter(|message| role(message) == Some("user")) {
        let results = seed_results(last);
        if let Some(step) = results.first().map(|result| result.step) {
            return after_step(script, payload, step, &results);
        }
    }
    if state.handed_off || handed_off_in(script, messages) {
        return SeedDecision::FixedReply;
    }
    if let Some(step) = latest_seed_step(messages) {
        // Seed calls in the history, but the request neither answers the
        // latest step nor follows the hand-off: the agent's turn was
        // interrupted, or someone typed into the session mid-seed.
        return SeedDecision::Fail(SeedFailure {
            step,
            call: None,
            tool: None,
            reason: SeedFailureReason::Interrupted,
            excerpt: None,
        });
    }
    let tools = offered_tools(payload);
    if tools.is_none() && !holds_start_prompt(messages) {
        // A side request (no tools, and not S's first main-loop turn): the
        // fixed reply, as for any feed turn.
        return SeedDecision::FixedReply;
    }
    if script.steps.is_empty() {
        return SeedDecision::Handoff;
    }
    // S's first main-loop turn. One that offers no tools fails step 1 as
    // `ToolNotOffered`, so a misread of its tools is a recorded failure,
    // never a baseline that ends without a hand-off.
    play(script, payload, &tools.unwrap_or_default(), 0)
}

/// Whether a user message holds the launcher's start prompt
/// ([`SEED_START_PROMPT`]) as a text block (or string content) of its own.
/// A title request quotes the prompt inside its own text, so it does not.
fn holds_start_prompt(messages: &[Value]) -> bool {
    messages.iter().filter(|message| role(message) == Some("user")).any(|message| {
        match message.get("content") {
            Some(Value::String(text)) => text.trim() == SEED_START_PROMPT,
            Some(Value::Array(blocks)) => blocks.iter().any(|block| {
                block.get("type").and_then(Value::as_str) == Some("text")
                    && block.get("text").and_then(Value::as_str).map(str::trim)
                        == Some(SEED_START_PROMPT)
            }),
            _ => false,
        }
    })
}

/// The request answers `step`'s calls with `results`: check them, then the
/// next step or the hand-off.
fn after_step(
    script: &SeedScript,
    payload: &Value,
    step: usize,
    results: &[SeedResult],
) -> SeedDecision {
    let Some(scripted) = script.steps.get(step) else {
        return fail(step, None, None, SeedFailureReason::Interrupted, None);
    };
    if results.iter().any(|result| result.step != step) {
        return fail(step, None, None, SeedFailureReason::Interrupted, None);
    }
    for (index, call) in scripted.calls.iter().enumerate() {
        let tool = Some(call.name.clone());
        match results.iter().find(|result| result.call == index) {
            None => {
                return fail(
                    step,
                    Some(index),
                    tool,
                    SeedFailureReason::MissingResult,
                    None,
                );
            }
            Some(result) if result.is_error => {
                return fail(
                    step,
                    Some(index),
                    tool,
                    SeedFailureReason::ToolError,
                    Some(result.excerpt.clone()),
                );
            }
            Some(_) => {}
        }
    }
    if step + 1 == script.steps.len() {
        return SeedDecision::Handoff;
    }
    let tools = offered_tools(payload).unwrap_or_default();
    play(script, payload, &tools, step + 1)
}

/// Step `step`, unless the agent's request `payload` does not offer one of
/// its tools (`tools`, as [`offered_tools`] read them).
fn play(script: &SeedScript, payload: &Value, tools: &[String], step: usize) -> SeedDecision {
    let missing = script.steps[step]
        .calls
        .iter()
        .enumerate()
        .find(|(_, call)| !tools.contains(&call.name));
    match missing {
        Some((index, call)) => fail(
            step,
            Some(index),
            Some(call.name.clone()),
            SeedFailureReason::ToolNotOffered,
            // What the request did offer, so a failure explains itself; when
            // it offered nothing the stage reads, its structure, so a form of
            // offering tools the stage does not read shows in the record.
            Some(if tools.is_empty() {
                truncate(
                    &format!("The request offered no tools. {}", request_shape(payload)),
                    MAX_ERROR_EXCERPT_BYTES,
                )
            } else {
                format!("The request offered: {}.", tools.join(", "))
            }),
        ),
        None => SeedDecision::Step(step),
    }
}

/// The structure of a request: its top-level keys, how `tools` is set, and
/// each message's role with its block types (a block naming a `tool` also
/// gives that tool's `type` and keys; any other block of an unknown type gives
/// its keys). Names only, never text or values, so it may go in a ledger
/// record. Runs of one block type are counted (`text×3`).
fn request_shape(payload: &Value) -> String {
    fn keys(value: &Value) -> String {
        value
            .as_object()
            .map(|object| object.keys().map(String::as_str).collect::<Vec<_>>().join(","))
            .unwrap_or_default()
    }
    fn kind(value: &Value) -> &'static str {
        match value {
            Value::Null => "null",
            Value::Bool(_) => "bool",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        }
    }
    fn block(value: &Value) -> String {
        let name = value.get("type").and_then(Value::as_str).unwrap_or("?");
        match value.get("tool") {
            Some(tool) => format!(
                "{name}(tool {}{{{}}})",
                tool.get("type").and_then(Value::as_str).unwrap_or("?"),
                keys(tool)
            ),
            None if matches!(
                name,
                "text" | "tool_use" | "tool_result" | "thinking" | "image"
            ) =>
            {
                name.to_string()
            }
            None => format!("{name}{{{}}}", keys(value)),
        }
    }
    let tools = match payload.get("tools") {
        None => "absent".to_string(),
        Some(Value::Array(tools)) => tools.len().to_string(),
        Some(other) => kind(other).to_string(),
    };
    let messages: Vec<String> = payload
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|message| {
            let blocks = match message.get("content") {
                Some(Value::Array(blocks)) => {
                    let mut runs: Vec<(String, usize)> = Vec::new();
                    for name in blocks.iter().map(block) {
                        match runs.last_mut() {
                            Some((last, count)) if *last == name => *count += 1,
                            _ => runs.push((name, 1)),
                        }
                    }
                    runs.into_iter()
                        .map(|(name, count)| {
                            if count == 1 {
                                name
                            } else {
                                format!("{name}×{count}")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                }
                Some(other) => kind(other).to_string(),
                None => "none".to_string(),
            };
            format!("{}[{blocks}]", role(message).unwrap_or("?"))
        })
        .collect();
    format!(
        "Request keys: {}; tools: {tools}; system: {}; messages: {}.",
        keys(payload),
        payload.get("system").map_or("absent", kind),
        messages.join(" ")
    )
}

fn fail(
    step: usize,
    call: Option<usize>,
    tool: Option<String>,
    reason: SeedFailureReason,
    excerpt: Option<String>,
) -> SeedDecision {
    SeedDecision::Fail(SeedFailure {
        step,
        call,
        tool,
        reason,
        excerpt,
    })
}

/// One `tool_result` block answering a seed call.
#[derive(Debug, Clone)]
struct SeedResult {
    step: usize,
    call: usize,
    is_error: bool,
    excerpt: String,
}

fn role(message: &Value) -> Option<&str> {
    message.get("role").and_then(Value::as_str)
}

fn blocks(message: &Value) -> &[Value] {
    message.get("content").and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// The seed calls `message` (a user message) holds results of.
fn seed_results(message: &Value) -> Vec<SeedResult> {
    blocks(message)
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
        .filter_map(|block| {
            let (step, call) =
                parse_seed_tool_use_id(block.get("tool_use_id").and_then(Value::as_str)?)?;
            Some(SeedResult {
                step,
                call,
                is_error: block.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                excerpt: excerpt(block.get("content")),
            })
        })
        .collect()
}

/// The latest step whose calls an assistant message of `messages` holds.
fn latest_seed_step(messages: &[Value]) -> Option<usize> {
    messages
        .iter()
        .filter(|message| role(message) == Some("assistant"))
        .flat_map(blocks)
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
        .filter_map(|block| parse_seed_tool_use_id(block.get("id").and_then(Value::as_str)?))
        .map(|(step, _)| step)
        .max()
}

/// Whether `messages` show the hand-off: the user message answering the
/// last step is followed by an assistant message (the hand-off turn).
fn handed_off_in(script: &SeedScript, messages: &[Value]) -> bool {
    // A script without steps leaves no results to find: its kept state
    // decides.
    let Some(last_step) = script.steps.len().checked_sub(1) else {
        return false;
    };
    messages
        .iter()
        .position(|message| {
            role(message) == Some("user")
                && seed_results(message).iter().any(|result| result.step == last_step)
        })
        .and_then(|index| messages.get(index + 1))
        .is_some_and(|next| role(next) == Some("assistant"))
}

/// The tool names the request offers, or `None` when it offers none (a side
/// request).
/// The tools a request offers: its `tools`, then, in order, the
/// mid-conversation changes Claude Code sends as system-role messages under
/// its `mid-conversation-tool-changes` and `inline-tools` betas (blocks
/// `tool_addition` and `tool_removal`, naming a tool by `tool_definition` or
/// `tool_reference`). Those messages may trail the conversation, so the whole
/// `messages` array is read, not [`conversation_messages`].
fn offered_tools(payload: &Value) -> Option<Vec<String>> {
    let mut names: Vec<String> = payload
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|tool| tool.get("name").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    let messages = payload.get("messages").and_then(Value::as_array);
    for block in messages
        .into_iter()
        .flatten()
        .filter_map(|message| message.get("content").and_then(Value::as_array))
        .flatten()
    {
        let Some(name) = block.get("tool").and_then(changed_tool_name) else {
            continue;
        };
        match block.get("type").and_then(Value::as_str) {
            Some("tool_addition") if !names.contains(&name) => names.push(name),
            Some("tool_removal") => names.retain(|offered| *offered != name),
            _ => {}
        }
    }
    (!names.is_empty()).then_some(names)
}

/// The tool a mid-conversation `tool_addition` or `tool_removal` names.
fn changed_tool_name(tool: &Value) -> Option<String> {
    let name = match tool.get("type").and_then(Value::as_str)? {
        "tool_definition" => tool.pointer("/definition/name"),
        "tool_reference" => tool.get("name").or_else(|| tool.get("tool_name")),
        _ => None,
    };
    name.and_then(Value::as_str).map(str::to_string)
}

/// A bounded excerpt of a tool result's content (a string, or text blocks).
fn excerpt(content: Option<&Value>) -> String {
    let text = match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    truncate(&text, MAX_ERROR_EXCERPT_BYTES)
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// The assistant content of step `step`: its text, then its calls with their
/// positional ids.
pub fn step_content(script: &SeedScript, step: usize) -> Vec<Value> {
    let scripted = &script.steps[step];
    let mut content = Vec::new();
    if let Some(text) = scripted.text.as_deref().filter(|text| !text.is_empty()) {
        content.push(json!({"type": "text", "text": text}));
    }
    for (index, call) in scripted.calls.iter().enumerate() {
        content.push(json!({
            "type": "tool_use",
            "id": seed_tool_use_id(step, index),
            "name": call.name,
            "input": call.input,
        }));
    }
    content
}

/// The text of the failure turn.
pub fn failure_text(failure: &SeedFailure) -> String {
    let mut text = format!("The Manager's seed failed at step {}", failure.step + 1);
    if let (Some(call), Some(tool)) = (failure.call, failure.tool.as_deref()) {
        text.push_str(&format!(", call {} ({tool})", call + 1));
    }
    text.push_str(&format!(": {}.", failure.reason.describe()));
    if let Some(excerpt) = failure.excerpt.as_deref().filter(|excerpt| !excerpt.is_empty()) {
        text.push_str(&format!("\n\n{excerpt}"));
    }
    text.push_str("\n\nThis session was not handed off; its next turns are refused.");
    text
}

/// A scripted assistant turn of `content` on the Anthropic Messages wire,
/// ending with `stop_reason`: an SSE stream when the request streams, a JSON
/// message otherwise (<https://docs.anthropic.com/en/docs/build-with-claude/streaming>).
/// Zero usage; a fresh `msg_agentharbor_seed_` id.
pub fn synthesize_turn(
    payload: &Value,
    content: Vec<Value>,
    stop_reason: &str,
) -> SyntheticResponse {
    let model = payload.get("model").and_then(Value::as_str).unwrap_or("unknown");
    let id = format!("{SEED_MESSAGE_ID_PREFIX}{}", uuid::Uuid::new_v4().simple());
    let usage = json!({
        "input_tokens": 0,
        "output_tokens": 0,
        "cache_creation_input_tokens": 0,
        "cache_read_input_tokens": 0
    });
    let message = json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": null,
        "usage": usage
    });
    let streaming = payload.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let body = if streaming {
        let mut events = vec![(
            "message_start",
            json!({"type": "message_start", "message": {
                "id": id, "type": "message", "role": "assistant", "model": model,
                "content": [], "stop_reason": null, "stop_sequence": null, "usage": usage}}),
        )];
        for (index, block) in content.iter().enumerate() {
            let (start, delta) = if block["type"] == "tool_use" {
                (
                    json!({"type": "tool_use", "id": block["id"], "name": block["name"], "input": {}}),
                    json!({"type": "input_json_delta", "partial_json": block["input"].to_string()}),
                )
            } else {
                (
                    json!({"type": "text", "text": ""}),
                    json!({"type": "text_delta", "text": block["text"]}),
                )
            };
            events.push((
                "content_block_start",
                json!({"type": "content_block_start", "index": index, "content_block": start}),
            ));
            events.push((
                "content_block_delta",
                json!({"type": "content_block_delta", "index": index, "delta": delta}),
            ));
            events.push((
                "content_block_stop",
                json!({"type": "content_block_stop", "index": index}),
            ));
        }
        events.push((
            "message_delta",
            json!({"type": "message_delta",
                   "delta": {"stop_reason": stop_reason, "stop_sequence": null},
                   "usage": {"output_tokens": 0}}),
        ));
        events.push(("message_stop", json!({"type": "message_stop"})));
        events
            .iter()
            .map(|(name, data)| format!("event: {name}\ndata: {data}\n\n"))
            .collect::<String>()
            .into_bytes()
    } else {
        serde_json::to_vec(&message).unwrap_or_default()
    };
    SyntheticResponse {
        streaming,
        message,
        body,
        marker: SYNTHESIZED_MANAGER_SEED,
    }
}

/// Keep the baseline's [`SeedState`] (atomically, `0600`).
pub fn write_state(state_dir: &Path, conversation: &str, state: SeedState) -> Result<()> {
    crate::manager_feed::write_json_atomically(&state_path(state_dir, conversation), &state)
        .context("write the seed state")
}

/// The ledger record of an answered seed turn, or of a failure.
pub fn ledger_record(script: &SeedScript, conversation: &str, decision: &SeedDecision) -> Value {
    let at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    match decision {
        SeedDecision::Step(step) => json!({
            "kind": "manager_seed_turn",
            "origin": "agent_harbor_synthesized",
            "conversation": conversation,
            "step": step + 1,
            "steps": script.steps.len(),
            "tools": script.steps[*step].calls.iter().map(|call| call.name.as_str()).collect::<Vec<_>>(),
            "tool_use_ids": (0..script.steps[*step].calls.len()).map(|call| seed_tool_use_id(*step, call)).collect::<Vec<_>>(),
            "at_ms": at_ms,
        }),
        SeedDecision::Handoff => json!({
            "kind": "manager_seed_handoff",
            "origin": "agent_harbor_synthesized",
            "conversation": conversation,
            "steps": script.steps.len(),
            "at_ms": at_ms,
        }),
        SeedDecision::Fail(failure) => json!({
            "kind": "manager_seed_failed",
            "origin": "agent_harbor_synthesized",
            "conversation": conversation,
            "step": failure.step + 1,
            "call": failure.call.map(|call| call + 1),
            "tool": failure.tool,
            "reason": failure.reason,
            "error": failure.excerpt,
            "at_ms": at_ms,
        }),
        SeedDecision::FixedReply | SeedDecision::Refuse => Value::Null,
    }
}

#[cfg(test)]
#[path = "manager_seed_tests.rs"]
mod tests;
