// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live usage records (`specs/LLM-Request-Capture.md` § "Live Usage, Session
//! Cost and Context Occupancy", LRC-AREQ1).
//!
//! Every LLM request a session makes yields one usage record, the wire
//! `ah_rest_api_contract::SessionLlmUsageEvent`, whichever proxy serves it.
//! This module holds what the producers and the consumers of those records
//! share without the wire type (the `ah-llm-usage` crate builds and reads that
//! one; this crate is shared with the platform workspace and stays free of
//! the REST contract):
//!
//! - the request's **role** ([`RequestRole`], [`classify_request_role`]),
//!   decided by the proxy that holds the request's plaintext;
//! - the facts a producer reads off the response: the provider's request id
//!   ([`provider_request_id`]), the usage-window headers
//!   ([`window_headers`]) and the usage of a stream cut before its final
//!   usage event ([`stream_usage`]);
//! - the typed [`UsageRecord`] and the [`UsageLedger`] every consumer reads
//!   records through: it counts each provider request once (de-duplicated by
//!   request id) and says whether the figures built on it are partial (some
//!   record came from the agent's transcript, which omits requests) or
//!   estimated (some stream was cut).
//!
//! No I/O; the producers live in the proxy (`llm-api-proxy`) and the recorder
//! (`ah-tui`), the consumers in the session viewer and the account-limits
//! store.

use std::collections::HashMap;

use ah_domain_types::TokenUsage;
use serde_json::{Map, Value};

use crate::usage::UsageBreakdown;

/// Who made a request (LRC-AREQ1): the session's main conversation, one of
/// its sub-agents, a compaction of its context, or a one-off side call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RequestRole {
    /// A turn of the main conversation: the only role that sets the
    /// session's context occupancy (LRC-AREQ3).
    #[default]
    Main,
    /// A sub-agent's request (Claude Code's `Agent` tool, Codex's spawned
    /// threads and reviews).
    Subagent,
    /// The request that summarises the conversation into a compacted one.
    Compaction,
    /// A side call: titles, summaries, quota probes, side questions.
    Auxiliary,
}

impl RequestRole {
    /// The wire spelling (`SessionLlmUsageEvent::role`; the wire crate checks the
    /// spellings against its constants).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Subagent => "subagent",
            Self::Compaction => "compaction",
            Self::Auxiliary => "auxiliary",
        }
    }

    /// Parse the wire spelling. Anything else is auxiliary: a role a newer
    /// producer adds is never counted as the main conversation, so it cannot
    /// move the context occupancy.
    pub fn from_wire(value: &str) -> Self {
        match value {
            "main" => Self::Main,
            "subagent" => Self::Subagent,
            "compaction" => Self::Compaction,
            _ => Self::Auxiliary,
        }
    }
}

/// Where a usage record came from (`SessionLlmUsageEvent::source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UsageSource {
    /// The device's own capture read the provider's response.
    LocalProxy,
    /// The remote proxy read it, and the hub forwarded the record.
    RemoteProxy,
    /// The agent's transcript (the fallback): true counts, but the
    /// transcript omits requests, so figures built on it are partial.
    Transcript,
    /// Not a record: a marker that records were lost on their way (the hub's
    /// stream fell behind, or cut its backlog). It counts no request and
    /// makes the figures partial.
    Gap,
}

impl UsageSource {
    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalProxy => "local-proxy",
            Self::RemoteProxy => "remote-proxy",
            Self::Transcript => "transcript",
            Self::Gap => "gap",
        }
    }

    /// Parse the wire spelling; an unknown source is treated as a
    /// transcript's, the least trusted, so it can only mark figures partial.
    pub fn from_wire(value: &str) -> Self {
        match value {
            "local-proxy" => Self::LocalProxy,
            "remote-proxy" => Self::RemoteProxy,
            "gap" => Self::Gap,
            _ => Self::Transcript,
        }
    }

    /// Whether the record was read off the provider's response by a proxy.
    pub fn is_proxy(self) -> bool {
        matches!(self, Self::LocalProxy | Self::RemoteProxy)
    }
}

// ---------------------------------------------------------------------------
// Role classification
// ---------------------------------------------------------------------------

/// Claude Code's own classification of a request, which it sends when its
/// gateway hint headers are on (`CLAUDE_CODE_GATEWAY_HINT_HEADERS`, or
/// first-party behind a flag): `main`, `subagent`, `workflow`, `compaction`,
/// `auxiliary` or `side_reply` (read off Claude Code 2.1.312's bundle: the
/// `x-claude-code-request-class` constant and the function that derives it
/// from the request's `querySource`).
pub const CLAUDE_REQUEST_CLASS_HEADER: &str = "x-claude-code-request-class";

/// Anthropic's beta header, whose `context-1m-*` value asks for the 1M window
/// ([`crate::occupancy::effective_context_window`]).
pub const ANTHROPIC_BETA_HEADER: &str = "anthropic-beta";
/// The sub-agent id Claude Code 2.1.312 sends on every request of a
/// sub-agent context (never on the main thread's), whether or not the hint
/// headers are on.
pub const CLAUDE_AGENT_ID_HEADER: &str = "x-claude-code-agent-id";
/// Codex's sub-agent header (`codex-rs/core/src/client.rs`
/// `X_OPENAI_SUBAGENT_HEADER`), valued by `SubAgentSource`
/// (`codex-rs/protocol/src/protocol.rs`): `review`, `compact`,
/// `thread_spawn`, `memory_consolidation` or another name (`guardian`,
/// `collab_spawn`).
pub const CODEX_SUBAGENT_HEADER: &str = "x-openai-subagent";
/// Codex's turn-metadata header (`codex-rs/core/src/responses_metadata.rs`
/// `X_CODEX_TURN_METADATA_HEADER`): a JSON object describing the request's
/// thread and turn, sent on every Responses request and WebSocket handshake.
/// Its `thread_source` names the thread the request belongs to
/// (`ThreadSource` in `codex-rs/protocol/src/protocol.rs`).
pub const CODEX_TURN_METADATA_HEADER: &str = "x-codex-turn-metadata";

/// The request headers [`classify_request_role`] reads: the agents' own word
/// on the role and the `User-Agent` the side-call catalogue matches by. A
/// proxy path that keeps only some of a request's headers keeps these for
/// the role decision; none is a credential.
pub const ROLE_HEADERS: &[&str] = &[
    CLAUDE_REQUEST_CLASS_HEADER,
    CLAUDE_AGENT_ID_HEADER,
    CODEX_SUBAGENT_HEADER,
    CODEX_TURN_METADATA_HEADER,
    "user-agent",
];

/// Claude Code's summarisation prompt, the last user message of its
/// compaction request (Claude Code 2.1.272; read off its requests).
pub const CLAUDE_SUMMARY_PROMPT: &str =
    "Your task is to create a detailed summary of the conversation so far";
/// Codex's default `compact_prompt` (`codex-rs/prompts/templates/compact/prompt.md`).
pub const CODEX_SUMMARY_PROMPT: &str = "You are performing a CONTEXT CHECKPOINT COMPACTION";
/// Gemini CLI's compression system prompt
/// (`packages/core/src/prompts/snippets.ts`, `getCompressionPrompt`).
pub const GEMINI_COMPRESSION_PROMPT: &str =
    "responsible for distilling chat history into a structured XML <state_snapshot>";
/// OpenCode's compaction system prompt (`opencode` 1.19.5, its `compaction`
/// call: `/compact`, or the context overflowing). Its user message is the
/// conversation to summarise, so the system prompt carries the signature.
pub const OPENCODE_SUMMARY_PROMPT: &str = "You are a context summarization agent.";

pub(crate) fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(header, _)| header.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim())
        .filter(|value| !value.is_empty())
}

/// Every text of the request's system prompt, whatever its dialect:
/// Anthropic `system`, Gemini `systemInstruction`, Responses `instructions`,
/// Chat `system`-role messages.
pub fn system_texts(body: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut texts = |value: &Value| collect_texts(value, &mut out);
    if let Some(system) = body.get("system") {
        texts(system);
    }
    if let Some(system) = body.get("systemInstruction").or_else(|| body.get("system_instruction")) {
        texts(system);
    }
    if let Some(instructions) = body.get("instructions") {
        texts(instructions);
    }
    for message in body.get("messages").and_then(Value::as_array).into_iter().flatten() {
        if message.get("role").and_then(Value::as_str) == Some("system") {
            if let Some(content) = message.get("content") {
                texts(content);
            }
        }
    }
    out
}

/// The texts of the request's last user message (Anthropic/Chat `messages`,
/// Responses `input`, Gemini `contents`).
pub fn last_user_texts(body: &Value) -> Vec<String> {
    let items = body
        .get("messages")
        .or_else(|| body.get("input"))
        .or_else(|| body.get("contents"))
        .and_then(Value::as_array);
    let last_user = items.into_iter().flatten().rev().find(|item| {
        item.get("role").and_then(Value::as_str) == Some("user")
            && item.get("type").and_then(Value::as_str).is_none_or(|kind| kind == "message")
    });
    let mut out = Vec::new();
    if let Some(item) = last_user {
        if let Some(content) = item.get("content").or_else(|| item.get("parts")) {
            collect_texts(content, &mut out);
        }
    }
    out
}

fn collect_texts(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|item| collect_texts(item, out)),
        Value::Object(map) => {
            if let Some(Value::String(text)) = map.get("text") {
                out.push(text.clone());
            } else if let Some(parts) = map.get("parts") {
                collect_texts(parts, out);
            }
        }
        _ => {}
    }
}

/// Whether `path` is a provider's remote compaction endpoint (Codex v1,
/// `POST /responses/compact`).
fn is_compact_endpoint(path: &str) -> bool {
    path.split('?')
        .next()
        .unwrap_or(path)
        .trim_end_matches('/')
        .ends_with("/responses/compact")
}

/// Whether the request body is a compaction's own, by the agents' own
/// summarisation prompts (Claude Code's and Codex's default in the last user
/// message, Gemini CLI's compression system prompt) or a Codex remote
/// compaction (the `/responses/compact` endpoint, a `compaction_trigger`
/// input item). Agent-independent: the proxy does not always know which
/// agent it serves, and the prompts do not collide.
pub fn is_compaction_body(path: &str, body: &Value) -> bool {
    if is_compact_endpoint(path) {
        return true;
    }
    let trigger = body.get("input").and_then(Value::as_array).is_some_and(|items| {
        items
            .iter()
            .any(|item| item.get("type").and_then(Value::as_str) == Some("compaction_trigger"))
    });
    trigger
        || last_user_texts(body).iter().any(|text| {
            text.contains(CLAUDE_SUMMARY_PROMPT) || text.trim().starts_with(CODEX_SUMMARY_PROMPT)
        })
        || system_texts(body).iter().any(|text| {
            text.contains(GEMINI_COMPRESSION_PROMPT)
                || text.trim_start().starts_with(OPENCODE_SUMMARY_PROMPT)
        })
}

/// The `x-app` header Claude Code sends on every request (`x-app: cli`).
pub const CLAUDE_CODE_APP_HEADER: &str = "x-app";

/// Whether the request offers the model tools (Anthropic, OpenAI Chat and
/// Responses `tools`, Gemini `tools`).
pub(crate) fn offers_tools(body: &Value) -> bool {
    body.get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| !tools.is_empty())
        || body
            .get("request")
            .and_then(|request| request.get("tools"))
            .and_then(Value::as_array)
            .is_some_and(|tools| !tools.is_empty())
}

/// The role of one request, decided by the proxy that holds its plaintext
/// (`specs/LLM-Request-Capture.md` § "How a request's role is decided"):
///
/// 1. the agent's own word: Claude Code's `x-claude-code-request-class`, or
///    Codex's `x-openai-subagent` (`compact` is a compaction,
///    `memory_consolidation` and `guardian` side calls, any other value a
///    sub-agent);
/// 2. Codex's thread, by the `thread_source` of its
///    `x-codex-turn-metadata` ([`codex_thread_source_role`]): some of its
///    side calls (its TUI's title call) are marked there and nowhere else;
/// 3. a compaction body ([`is_compaction_body`]);
/// 4. Claude Code's sub-agent id header: a sub-agent;
/// 5. the side-call catalogue (LRC-AREQ1, "The side-call catalogue"): a request
///    that matches an entry of [`crate::side_calls`] for its agent and version
///    is an auxiliary call (a title, a suggestion, a routing probe). The
///    entries are signatures of the fixed text, the output limit and the tools
///    of each agent's own prompts, so the tools a request offers do not decide
///    the role on their own;
/// 6. otherwise the main conversation. A request that matches no entry stays
///    `main`, whatever its agent and whether or not it offers tools, so an
///    unrecognised side call is counted as a main turn until its signature is
///    catalogued, and an agent whose main turns offer no tools (aider) is not
///    misread.
///
/// `body` is the parsed request body (`None` when it is not JSON).
pub fn classify_request_role(
    request_headers: &[(String, String)],
    path: &str,
    body: Option<&Value>,
) -> RequestRole {
    if let Some(class) = header(request_headers, CLAUDE_REQUEST_CLASS_HEADER) {
        match class.to_ascii_lowercase().as_str() {
            "main" => return RequestRole::Main,
            "subagent" | "workflow" => return RequestRole::Subagent,
            "compaction" => return RequestRole::Compaction,
            "auxiliary" | "side_reply" => return RequestRole::Auxiliary,
            // A class a later Claude Code adds: decide from the request.
            _ => {}
        }
    }
    if let Some(subagent) = header(request_headers, CODEX_SUBAGENT_HEADER) {
        return match subagent.to_ascii_lowercase().as_str() {
            "compact" => RequestRole::Compaction,
            "memory_consolidation" | "guardian" => RequestRole::Auxiliary,
            _ => RequestRole::Subagent,
        };
    }
    if let Some(role) = codex_thread_source_role(request_headers) {
        return role;
    }
    if body.is_some_and(|body| is_compaction_body(path, body)) || is_compact_endpoint(path) {
        return RequestRole::Compaction;
    }
    if header(request_headers, CLAUDE_AGENT_ID_HEADER).is_some() {
        return RequestRole::Subagent;
    }
    if body.is_some_and(|body| crate::side_calls::matching_entry(request_headers, body).is_some()) {
        return RequestRole::Auxiliary;
    }
    RequestRole::Main
}

/// The role the `thread_source` of Codex's [`CODEX_TURN_METADATA_HEADER`]
/// gives a request, when it decides one.
///
/// Codex runs each conversation as a thread and names, in every request's
/// turn metadata, the thread it belongs to (`ThreadSource` in
/// `codex-rs/protocol/src/protocol.rs`: `user`, `subagent`,
/// `guardian_review`, `memory_consolidation`, or a feature's own name). Some
/// threads are marked nowhere else: the interactive TUI's title call
/// (`codex-rs/tui/src/temporary_structured_request.rs`) sends no
/// `x-openai-subagent`, only `thread_source` `system` (Codex 0.154.0) or
/// `thread_title` (0.167.1, captured from both TUIs on 2026-12-06).
///
/// - `user`, and `automation` (a scheduled thread, which Codex's own
///   analytics count as a user's: `codex-rs/analytics/src/reducer.rs`),
///   decide nothing: the rules after this one do;
/// - `subagent` is a sub-agent;
/// - any other value is a side call: Codex's own side threads
///   (`guardian_review`, `memory_consolidation`, the title's `thread_title`
///   and `system`, `tui_side_chat`, `ambient_suggestions`, `thread_sample`)
///   and a source a later Codex adds, which it marks as not the user's
///   conversation.
///
/// `None` when the header is missing, is not a JSON object or has no string
/// `thread_source`.
fn codex_thread_source_role(request_headers: &[(String, String)]) -> Option<RequestRole> {
    let metadata: Value =
        serde_json::from_str(header(request_headers, CODEX_TURN_METADATA_HEADER)?).ok()?;
    match metadata.get("thread_source")?.as_str()? {
        "user" | "automation" => None,
        "subagent" => Some(RequestRole::Subagent),
        _ => Some(RequestRole::Auxiliary),
    }
}

// ---------------------------------------------------------------------------
// Response facts
// ---------------------------------------------------------------------------

/// The response headers that carry the provider's request id, in order of
/// preference: Anthropic's `request-id` (what Claude Code's transcript
/// records as `requestId`), OpenAI's `x-request-id`.
const REQUEST_ID_HEADERS: &[&str] = &["request-id", "x-request-id", "openai-request-id"];

/// The provider's id of a request: its response's request-id header, else
/// the response message's own id (Anthropic `message.id` in
/// `message_start`, a JSON body's `id`, a Responses stream's `response.id`).
pub fn provider_request_id(
    response_headers: &[(String, String)],
    response_body: &[u8],
) -> Option<String> {
    for name in REQUEST_ID_HEADERS {
        if let Some(value) = header(response_headers, name) {
            return Some(value.to_string());
        }
    }
    let from_document = |document: &Value| -> Option<String> {
        document
            .pointer("/message/id")
            .or_else(|| document.pointer("/response/id"))
            .or_else(|| document.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    if let Ok(document) = crate::read_json::<Value>(response_body) {
        return from_document(&document);
    }
    sse_events(response_body).iter().find_map(from_document)
}

/// The provider's usage-window headers of a response: Anthropic's
/// `anthropic-ratelimit-unified-*` and Codex's `x-codex-*`, names in lower
/// case. `None` when there are none.
pub fn window_headers(response_headers: &[(String, String)]) -> Option<Map<String, Value>> {
    let map: Map<String, Value> = response_headers
        .iter()
        .filter_map(|(name, value)| {
            let name = name.to_ascii_lowercase();
            (name.starts_with("anthropic-ratelimit-unified-") || name.starts_with("x-codex-"))
                .then(|| (name, Value::String(value.clone())))
        })
        .collect();
    (!map.is_empty()).then_some(map)
}

/// The entry of a record's window headers that holds how many were left out
/// to keep the record within the hub's bounds, a number in a string (LRC-AREQ1,
/// "Records within the hub's bounds"). Every header left out was one of
/// [`window_headers`], so the entry says as much as a plan's own header that
/// the response was served on a subscription plan.
pub const OMITTED_HEADERS_ENTRY: &str = "ah-omitted-headers";

/// The request id a record carries in place of `request_id` when that is
/// over the hub's bound for it: `ah-sha256:` and its SHA-256, so the record
/// still names its request, and every producer gives the same request the
/// same id (LRC-AREQ1, "Records within the hub's bounds").
pub fn digest_request_id(request_id: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;
    let mut id = String::from("ah-sha256:");
    for byte in Sha256::digest(request_id) {
        // Writing to a `String` cannot fail.
        let _ = write!(id, "{byte:02x}");
    }
    id
}

fn sse_events(body: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(body)
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("data:"))
        .map(str::trim)
        .filter(|data| !data.is_empty() && *data != "[DONE]")
        .filter_map(|data| crate::read_json::<Value>(data.as_bytes()).ok())
        .collect()
}

/// Output tokens estimated from streamed text: ⌈characters / 4⌉, the
/// estimate the proxy already uses where a provider reports nothing. Never
/// billed; used only for a stream cut before its final usage (LRC-AREQ1)
/// until the local tokenizer of LRC-AREQ4 exists.
pub fn estimate_output_tokens(text: &str) -> u64 {
    let chars = text.chars().count() as u64;
    chars.div_ceil(4)
}

/// The usage of a streamed Anthropic response, and whether it is estimated.
///
/// A complete stream's usage is the provider's: `message_start`'s input and
/// cache counts with the final `message_delta`'s output (deep-merged by
/// [`crate::response_usage`]). A stream cut before its final usage event
/// (no `message_delta` carrying `usage`) keeps `message_start`'s counts and
/// takes as output the larger of `message_start`'s and an estimate from the
/// text, thinking and tool input it streamed; it is then estimated.
/// `None` for a body that is not such a stream.
pub fn stream_usage(response_body: &[u8]) -> Option<(Value, bool)> {
    let events = sse_events(response_body);
    let start = events
        .iter()
        .find(|event| event.get("type").and_then(Value::as_str) == Some("message_start"))?;
    let final_usage = events.iter().any(|event| {
        event.get("type").and_then(Value::as_str) == Some("message_delta")
            && event.get("usage").is_some()
    });
    if final_usage {
        return crate::response_usage(response_body).map(|usage| (usage, false));
    }
    let mut usage = start.pointer("/message/usage").cloned().unwrap_or(Value::Object(Map::new()));
    let streamed: String = events
        .iter()
        .filter(|event| event.get("type").and_then(Value::as_str) == Some("content_block_delta"))
        .filter_map(|event| event.get("delta"))
        .filter_map(|delta| {
            delta
                .get("text")
                .or_else(|| delta.get("thinking"))
                .or_else(|| delta.get("partial_json"))
                .and_then(Value::as_str)
        })
        .collect();
    let started = usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
    let estimated = estimate_output_tokens(&streamed).max(started);
    if let Value::Object(map) = &mut usage {
        map.insert("output_tokens".to_string(), Value::from(estimated));
    }
    Some((usage, true))
}

// ---------------------------------------------------------------------------
// Typed record and ledger
// ---------------------------------------------------------------------------

/// One usage record, typed: what consumers read
/// (`ah_rest_api_contract::SessionLlmUsageEvent` is its wire form;
/// `ah_llm_usage` converts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageRecord {
    /// The provider's request id; empty when unknown.
    pub request_id: String,
    /// Who made the request.
    pub role: RequestRole,
    /// The model.
    pub model: String,
    /// The provider's usage; `None` when none was reported.
    pub usage: Option<TokenUsage>,
    /// Whether the usage is partly estimated (a cut stream).
    pub estimated: bool,
    /// Where the record came from.
    pub source: UsageSource,
    /// The credentials account that served it.
    pub account: Option<String>,
    /// The usage-window headers of the response.
    pub window_headers: Option<Map<String, Value>>,
    /// The provider host.
    pub provider_host: Option<String>,
    /// When it was sent and when it completed, Unix milliseconds (0 when
    /// unknown).
    pub started_at_ms: u64,
    /// See [`Self::started_at_ms`].
    pub completed_at_ms: u64,
    /// When the response's first usage event arrived, Unix milliseconds; 0
    /// when unknown (`SessionLlmUsageEvent::first_usage_at_ms`).
    pub first_usage_at_ms: u64,
    /// The context window the request ran with, which the holder of the
    /// request decided (LRC-AREQ1, "The effective context window"); `None`
    /// for a record that carries none, which a reader measures against the
    /// price table instead.
    pub context_window_tokens: Option<u64>,
}

/// The typed record of an in-process usage record (the form session events
/// carry): the one conversion every usage ledger is fed through.
impl From<&ah_domain_types::LlmUsageRecord> for UsageRecord {
    fn from(record: &ah_domain_types::LlmUsageRecord) -> Self {
        Self {
            request_id: record.request_id.clone(),
            role: RequestRole::from_wire(&record.role),
            model: record.model.clone(),
            usage: record.usage.clone(),
            estimated: record.estimated,
            source: UsageSource::from_wire(&record.source),
            account: record.account.clone(),
            window_headers: record
                .window_headers_json
                .as_deref()
                .and_then(|json| serde_json::from_str::<Map<String, Value>>(json).ok()),
            provider_host: record.provider_host.clone(),
            started_at_ms: record.started_at_ms,
            completed_at_ms: record.completed_at_ms,
            first_usage_at_ms: record.first_usage_at_ms,
            context_window_tokens: record.context_window_tokens,
        }
    }
}

impl UsageRecord {
    /// The usage in disjoint billing categories (zero when none).
    pub fn breakdown(&self) -> UsageBreakdown {
        self.usage.as_ref().map(UsageBreakdown::from_usage).unwrap_or_default()
    }
}

/// What [`UsageLedger::ingest`] did with a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ingested {
    /// A request the ledger had not counted: now counted once.
    New,
    /// A better record of a request already counted (a proxy's record of a
    /// request first counted from the transcript, or a complete one of a
    /// request first counted from a cut stream): it replaced the earlier
    /// one, and the request is still counted once.
    Superseded,
    /// A request already counted, by a record at least as good: ignored.
    Duplicate,
    /// A gap marker ([`UsageSource::Gap`]): no request counted, the figures
    /// are now partial.
    Gap,
}

impl Ingested {
    /// Whether the record changed what the ledger holds.
    pub fn changed(self) -> bool {
        !matches!(self, Self::Duplicate)
    }
}

/// How good a record is, for [`UsageLedger::ingest`]: a proxy's beats the
/// transcript's (it carries the account, the windows and every request), and
/// an exact one beats an estimated one.
fn quality(record: &UsageRecord) -> (bool, bool) {
    (record.source.is_proxy(), !record.estimated)
}

/// A session's usage records, each provider request counted once
/// (LRC-AREQ1). Every consumer of the live feed (the cost and context
/// figures of the session viewer, the account-limits calibration) reads
/// records through one.
#[derive(Debug, Clone, Default)]
pub struct UsageLedger {
    records: Vec<UsageRecord>,
    by_request_id: HashMap<String, usize>,
    /// How many gap markers arrived.
    gaps: usize,
}

impl UsageLedger {
    /// An empty ledger.
    pub fn new() -> Self {
        Self::default()
    }

    /// Count `record` once: a record whose request id the ledger already
    /// holds replaces the earlier one only when it is better
    /// ([`Ingested::Superseded`]), and is ignored otherwise. A record without
    /// a request id cannot be matched and is always counted.
    pub fn ingest(&mut self, record: UsageRecord) -> Ingested {
        if record.source == UsageSource::Gap {
            self.gaps = self.gaps.saturating_add(1);
            return Ingested::Gap;
        }
        if record.request_id.is_empty() {
            self.records.push(record);
            return Ingested::New;
        }
        match self.by_request_id.get(&record.request_id) {
            Some(&index) => {
                if quality(&record) > quality(&self.records[index]) {
                    self.records[index] = record;
                    Ingested::Superseded
                } else {
                    Ingested::Duplicate
                }
            }
            None => {
                self.by_request_id.insert(record.request_id.clone(), self.records.len());
                self.records.push(record);
                Ingested::New
            }
        }
    }

    /// Whether the ledger counts a request with this id.
    pub fn contains(&self, request_id: &str) -> bool {
        self.by_request_id.contains_key(request_id)
    }

    /// Where the record of the request `request_id` is in [`Self::records`].
    pub fn index_of(&self, request_id: &str) -> Option<usize> {
        self.by_request_id.get(request_id).copied()
    }

    /// The records, one per request, in the order their requests were first
    /// seen.
    pub fn records(&self) -> &[UsageRecord] {
        &self.records
    }

    /// How many requests are counted.
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Whether no request is counted.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Whether figures built on the ledger are partial: some request is
    /// counted only from the agent's transcript, which omits requests (the
    /// compaction call itself), or a gap marker said records were lost, so
    /// the true figures are at least these.
    pub fn figures_partial(&self) -> bool {
        self.gaps > 0 || self.records.iter().any(|record| record.source == UsageSource::Transcript)
    }

    /// How many gap markers arrived: times records may have been lost on
    /// their way.
    pub fn gaps(&self) -> usize {
        self.gaps
    }

    /// Whether figures built on the ledger are estimated: some request's
    /// stream was cut and its output estimated.
    pub fn figures_estimated(&self) -> bool {
        self.records.iter().any(|record| record.estimated)
    }

    /// The last record of `role`, by completion time (ties: the later
    /// arrival).
    pub fn last_of(&self, role: RequestRole) -> Option<&UsageRecord> {
        self.records
            .iter()
            .enumerate()
            .filter(|(_, record)| record.role == role)
            .max_by_key(|(index, record)| (record.completed_at_ms, *index))
            .map(|(_, record)| record)
    }
}

#[cfg(test)]
#[path = "live_usage_tests.rs"]
mod tests;
