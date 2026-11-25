// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The wire model of the LLM traffic visualizer
//! (`specs/LLM-Traffic-Visualizer.md` § "Data model").
//!
//! These types are what the REST routes serve, what the live stream sends and
//! what the terminal UI renders. They are JSON, camelCase, and every one of
//! them deserializes too, so a client reads exactly what the server wrote.

use serde::{Deserialize, Serialize};

/// The resolution of an exchange's times.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum TimingPrecision {
    /// The capture recorded millisecond times (`startedAtMs` in the head).
    Ms,
    /// Only the whole-second chunk or event timestamps were available.
    #[default]
    S,
}

/// How an exchange ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum ExchangeState {
    /// The response ended normally.
    #[default]
    Complete,
    /// The response broke off (the stream failed, the agent went away).
    Incomplete,
    /// The response status was an error, or the stream carried an error event.
    Error,
    /// Chunks of a part are missing from the recording.
    Partial,
}

impl ExchangeState {
    /// The lowercase name the filters and the wire use.
    pub fn as_str(self) -> &'static str {
        match self {
            ExchangeState::Complete => "complete",
            ExchangeState::Incomplete => "incomplete",
            ExchangeState::Error => "error",
            ExchangeState::Partial => "partial",
        }
    }
}

/// The provider API an exchange spoke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum ApiKind {
    /// Anthropic Messages (`/v1/messages`).
    AnthropicMessages,
    /// OpenAI Responses (`/v1/responses`, HTTP or WebSocket).
    OpenaiResponses,
    /// OpenAI Chat Completions (`/v1/chat/completions`).
    OpenaiChat,
    /// Gemini `generateContent` / `streamGenerateContent`.
    Gemini,
    /// Anything else (model lists, telemetry, unknown APIs).
    #[default]
    Other,
}

impl ApiKind {
    /// The kebab-case name the wire uses.
    pub fn as_str(self) -> &'static str {
        match self {
            ApiKind::AnthropicMessages => "anthropic-messages",
            ApiKind::OpenaiResponses => "openai-responses",
            ApiKind::OpenaiChat => "openai-chat",
            ApiKind::Gemini => "gemini",
            ApiKind::Other => "other",
        }
    }
}

/// Whether an exchange's bodies are in the recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum BodiesState {
    /// The request and response bodies were captured.
    Captured,
    /// A body was not text and was not stored (`bodyOmitted` in its head).
    Omitted,
    /// Only the `LlmRequest` metadata exists: traffic capture was off.
    #[default]
    Absent,
}

/// Token usage of one exchange, normalized across providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    /// Input tokens (uncached and cached together, as the provider reported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    /// Output tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    /// Input tokens read from the prompt cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    /// Input tokens written to the prompt cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    /// Reasoning or thinking output tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
}

impl Usage {
    /// Whether no counter is known.
    pub fn is_empty(&self) -> bool {
        *self == Usage::default()
    }
}

/// A tool call a response made.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ToolCallRef {
    /// The provider's call id (`toolu_…`, `call_…`).
    pub id: String,
    /// The tool's name.
    pub name: String,
}

/// One exchange, as lists and live updates carry it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ExchangeSummary {
    /// The `exchangeId`, or `llm-<cursor>` for an `LlmRequest` without traffic.
    pub id: String,
    /// 1-based order of first appearance.
    pub seq: u32,
    /// The session-event cursor of the exchange's first event.
    pub event_cursor: u64,
    /// When the exchange started (Unix milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
    /// When the response head arrived (Unix milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responded_at_ms: Option<u64>,
    /// When the exchange ended (Unix milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<u64>,
    /// `endedAtMs - startedAtMs`, when both are known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// The resolution of the times above.
    pub timing_precision: TimingPrecision,
    /// `http` or `websocket`; empty without traffic.
    #[serde(default)]
    pub transport: String,
    /// The request method.
    #[serde(default)]
    pub method: String,
    /// The provider host the agent addressed.
    #[serde(default)]
    pub host: String,
    /// The request path.
    #[serde(default)]
    pub path: String,
    /// The response status, when there was a response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// How the exchange ended.
    pub state: ExchangeState,
    /// Whether it is an LLM inference call.
    pub inference: bool,
    /// The provider API.
    pub api: ApiKind,
    /// The requested model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Whether the response was streamed.
    #[serde(default)]
    pub stream: bool,
    /// Token usage.
    #[serde(default, skip_serializing_if = "Usage::is_empty")]
    pub usage: Usage,
    /// The serving credentials account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// `host` + `path`.
    #[serde(default)]
    pub route: String,
    /// The thread the exchange belongs to.
    pub thread_id: String,
    /// Messages in the request.
    #[serde(default)]
    pub message_count: u32,
    /// Tool calls the response made.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallRef>,
    /// Tool results the request carried.
    #[serde(default)]
    pub tool_results: u32,
    /// The provider's stop or finish reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    /// A short excerpt to recognise the exchange by.
    #[serde(default)]
    pub preview: String,
    /// Stored (redacted) request body size.
    #[serde(default)]
    pub request_bytes: u64,
    /// Stored (redacted) response body size.
    #[serde(default)]
    pub response_bytes: u64,
    /// How many values redaction replaced, over both parts and every pass.
    #[serde(default)]
    pub redactions: u32,
    /// Whether the bodies are in the recording.
    pub bodies: BodiesState,
    /// Where the record came from.
    #[serde(default)]
    pub origin: ExchangeOrigin,
    /// What the request added to the prompt since the previous request of its
    /// thread; absent for a thread's first request and without a parsed body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_delta: Option<PromptDelta>,
    /// The API-equivalent cost of the exchange's usage (USD), from the price
    /// table of `ah_llm_cost`; absent without usage or for an unpriced model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// How [`Self::cost_usd`] splits by token category (uncached input,
    /// cache read, cache write, output) at the price table's rates, and what
    /// the prompt would have cost without the provider's prompt cache
    /// (`specs/LLM-Traffic-Visualizer.md` LTV-AREQ10); absent when unpriced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_breakdown: Option<ExchangeCost>,
}

/// One token category of an exchange's cost: the tokens, the rate (USD per
/// million tokens) and their product.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CostLine {
    pub tokens: u64,
    pub usd_per_mtok: f64,
    pub usd: f64,
}

/// An exchange's API-equivalent cost by token category
/// (`specs/LLM-Traffic-Visualizer.md` LTV-AREQ10): what the provider served
/// from its prompt cache, what it wrote to it, what it billed uncached, and
/// the output.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ExchangeCost {
    pub uncached_input: CostLine,
    pub cache_read: CostLine,
    /// Writes at their lifetimes' rates, summed (the rate is the tokens'
    /// average).
    pub cache_write: CostLine,
    pub output: CostLine,
    /// The prompt's every token at the uncached input rate, plus the output:
    /// the cost without the prompt cache.
    pub without_cache_usd: f64,
}

/// What a request added to the prompt since the previous request of its
/// thread (`specs/LLM-Traffic-Visualizer.md` LTV-AREQ4, the Turn tab): a
/// coding agent resends the whole history every turn, so what is new is the
/// tail from `added_from_message` on. When the prefix changed (the system
/// prompt, the tools or an earlier message differ: compaction, a
/// cache-busting edit), the prompt was rewritten rather than grown, which is
/// what explains a cache miss.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PromptDelta {
    /// The previous exchange of the thread.
    pub previous_id: String,
    /// The index of the first message the request added. The previous
    /// request's messages, and the echo of its response, come before it.
    pub added_from_message: u32,
    /// Whether the prompt was rewritten rather than grown.
    pub changed_prefix: bool,
    /// What changed in the prefix: `system`, `tools`, `messages`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<String>,
    /// How many of the previous request's messages the request no longer has.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub removed_messages: u32,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// What kind of conversation a thread is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum ThreadKind {
    /// The session's main conversation.
    #[default]
    Main,
    /// A sub-agent: more than one exchange, or tool calls.
    Subagent,
    /// A one-off side call (titles, quota probes, summaries).
    Auxiliary,
    /// Traffic that is not an inference call.
    Other,
}

/// One conversation thread and its lane.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TrafficThread {
    /// Stable id: `t-<16 hex digits>` of the thread key, or `other`.
    pub id: String,
    /// `main`, `sub-agent N`, `aux N` or `other`.
    pub label: String,
    /// The thread's kind.
    pub kind: ThreadKind,
    /// The lane it is drawn in; 0 is the main thread.
    pub lane: u32,
    /// `seq` of its first exchange.
    pub first_seq: u32,
    /// `seq` of its last exchange.
    pub last_seq: u32,
    /// How many exchanges it has.
    pub exchange_count: u32,
    /// The exchange it forked from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_from: Option<String>,
    /// The exchange where it rejoined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join_at: Option<String>,
    /// Whether fork and join were found through the launching tool call
    /// rather than by time.
    #[serde(default)]
    pub fork_exact: bool,
}

/// The capture stopped at `monitoring.llm-traffic-max-bytes`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CapNotice {
    /// Bytes captured before the cap.
    pub captured_bytes: u64,
    /// The configured cap.
    pub max_bytes: u64,
    /// The first exchange that was not captured.
    pub dropped_exchange_id: String,
}

/// Where the session's other views are.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TrafficLinks {
    /// The WebUI traffic page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web: Option<String>,
    /// The WebUI task page, whose activity timeline `?at=<ms>` focuses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeline: Option<String>,
}

/// `GET /api/v1/sessions/{id}/llm-traffic`, and the stream's `snapshot`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TrafficList {
    /// The session.
    pub session_id: String,
    /// Whether the session has captured traffic (bodies), not only metadata.
    pub captured: bool,
    /// Set when the capture stopped at its cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_reached: Option<CapNotice>,
    /// The exchanges that pass the filter, in order.
    pub exchanges: Vec<ExchangeSummary>,
    /// Every thread (not only those the filter kept), with its lane.
    pub threads: Vec<TrafficThread>,
    /// Links to the session's other views.
    #[serde(default)]
    pub links: TrafficLinks,
    /// What every source of the session's traffic held
    /// (`specs/LLM-Traffic-Sources.md` § "Availability").
    #[serde(default)]
    pub availability: TrafficAvailability,
    /// The device relay's tunnel records, redacted, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tunnels: Vec<TunnelSummary>,
}

/// Where an exchange's record came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum ExchangeOrigin {
    /// The session's own capture (`LlmRequest`, `LlmTraffic`).
    #[default]
    Session,
    /// The remote LLM proxy's capture-session log (metadata only).
    RemoteProxy,
}

/// A source of a session's traffic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum SourceKind {
    /// The session's own events.
    #[default]
    SessionEvents,
    /// The remote LLM proxy's capture-session log.
    ProxyCapture,
    /// The device relay's tunnel log.
    RelayTunnels,
}

/// What one source held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum SourceState {
    /// Records were found.
    Read,
    /// The source was in use and read, and held nothing.
    Empty,
    /// Recording was off, so the source recorded nothing by design.
    Off,
    /// The source was in use and could not be read.
    Unreachable,
    /// The session runs and nothing has arrived from the source yet.
    Pending,
    /// The session did not use the source.
    #[default]
    NotApplicable,
}

/// The overall availability of a session's traffic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum AvailabilityState {
    /// Some exchange has captured bodies.
    Bodies,
    /// There are records, but no bodies.
    Metadata,
    /// Established: there is no traffic. The only state in which a surface
    /// may say so, and in which the task page's button is disabled.
    None,
    /// No records, and it cannot be established that there are none.
    #[default]
    Unknown,
}

/// One source's report.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SourceReport {
    /// The source.
    pub kind: SourceKind,
    /// What it held.
    pub state: SourceState,
    /// How many records it contributed.
    pub records: u64,
    /// A stable code, when the state needs one (`unreachable`, `off`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// One sentence, redacted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// `GET /api/v1/sessions/{id}/llm-traffic/availability`, and the list's
/// `availability`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TrafficAvailability {
    /// The overall state.
    pub state: AvailabilityState,
    /// A stable code (`captured`, `metadata_only`, `proxy_metadata_only`,
    /// `recording_off`, `capture_off`, `no_requests`, `source_unreachable`,
    /// `source_pending`, `sources_not_declared`).
    pub reason: String,
    /// One sentence for a person, redacted.
    pub detail: String,
    /// Every source, in a fixed order: session events, proxy, tunnels.
    pub sources: Vec<SourceReport>,
}

/// One tunnel record of the device relay, redacted.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TunnelSummary {
    /// The relay's 1-based order.
    pub seq: u64,
    /// When (Unix milliseconds), when the record's time parses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<u64>,
    /// `CONNECT` for every tunnel.
    pub method: String,
    /// `host:port`.
    pub target: String,
    /// `remote_proxy`, `device` or `none`.
    pub route: String,
    /// Whether the agent was refused.
    pub refused: bool,
    /// The status the agent was answered.
    pub status: u16,
    /// The refusal's code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// The refusal's cause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    /// More detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// The kind of a content block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    /// Plain text.
    #[default]
    Text,
    /// A thinking or reasoning block.
    Thinking,
    /// A tool call.
    ToolUse,
    /// A tool result.
    ToolResult,
    /// An image (its data is never carried).
    Image,
    /// Anything else, as raw JSON.
    Other,
}

/// One content block of a message or a response.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Block {
    /// The block's kind.
    pub kind: BlockKind,
    /// The text of a text, thinking or tool-result block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The call id of a tool call or tool result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_id: Option<String>,
    /// The tool's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// A tool call's input, as JSON text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    /// A tool result that reported an error.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_error: bool,
    /// The raw JSON of an `other` block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
}

impl Block {
    /// A text block.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            kind: BlockKind::Text,
            text: Some(text.into()),
            ..Self::default()
        }
    }
}

/// One message of a request.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Message {
    /// `user`, `assistant`, `system`, `developer`, `tool`, …
    pub role: String,
    /// The message's content.
    pub blocks: Vec<Block>,
}

/// A tool the request offered the model.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ToolDef {
    /// The tool's name.
    pub name: String,
    /// Its description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A request body, parsed.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    /// The system prompt (or instructions).
    #[serde(default)]
    pub system: Vec<Block>,
    /// The tools offered.
    #[serde(default)]
    pub tools: Vec<ToolDef>,
    /// The messages, in order.
    #[serde(default)]
    pub messages: Vec<Message>,
    /// The remaining request parameters.
    #[serde(default)]
    #[cfg_attr(feature = "utoipa", schema(value_type = Object))]
    pub params: serde_json::Value,
    /// Why the body could not be parsed; the raw body is still shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parse_error: Option<String>,
}

/// A response body, parsed (a stream rebuilt from its events).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ParsedResponse {
    /// The content the model produced.
    #[serde(default)]
    pub blocks: Vec<Block>,
    /// Stop or finish reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    /// Usage the response reported.
    #[serde(default, skip_serializing_if = "Usage::is_empty")]
    pub usage: Usage,
    /// An error the response carried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The provider's response id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_id: Option<String>,
    /// The model the provider reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// How many stream events the body held (0 when not streamed).
    #[serde(default)]
    pub event_count: u32,
    /// Why the body could not be parsed; the raw body is still shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parse_error: Option<String>,
}

/// One part (request or response) of an exchange, as stored.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PartView {
    /// The headers, in order, values redacted.
    /// Each header as a `[name, value]` pair.
    #[cfg_attr(feature = "utoipa", schema(value_type = Vec<Vec<String>>))]
    pub headers: Vec<(String, String)>,
    /// The redacted body.
    pub body: String,
    /// The body was not text and was not stored.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub body_omitted: bool,
    /// The response ended before it completed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
    /// Chunk indices that are not in the recording.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_chunks: Vec<u32>,
}

/// `GET /api/v1/sessions/{id}/llm-traffic/exchanges/{exchangeId}`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ExchangeDetail {
    /// The exchange's summary.
    pub summary: ExchangeSummary,
    /// The request as stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<PartView>,
    /// The response as stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<PartView>,
    /// The request, parsed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<Conversation>,
    /// The response, parsed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_content: Option<ParsedResponse>,
}

/// One live update of the stream (`specs/LLM-Traffic-Visualizer.md` § "Live
/// updates (SSE)"). The SSE event name is [`TrafficUpdate::event_name`].
#[derive(Debug, Clone, PartialEq)]
pub enum TrafficUpdate {
    /// An exchange appeared or changed: upsert it by `id`.
    Exchange(Box<ExchangeSummary>),
    /// The thread list changed: replace it.
    Threads(Vec<TrafficThread>),
    /// The capture stopped at its cap.
    CapReached(CapNotice),
}

/// SSE event name of the opening snapshot.
pub const SNAPSHOT_SSE_EVENT: &str = "snapshot";
/// SSE event name of an exchange upsert.
pub const EXCHANGE_SSE_EVENT: &str = "exchange";
/// SSE event name of a thread-list replacement.
pub const THREADS_SSE_EVENT: &str = "threads";
/// SSE event name of the cap notice.
pub const CAP_REACHED_SSE_EVENT: &str = "cap_reached";
/// SSE event name of the stream's end: the session ended, and nothing more
/// will be sent. A client closes instead of reconnecting.
pub const END_SSE_EVENT: &str = "end";

impl TrafficUpdate {
    /// The SSE event name this update is sent as.
    pub fn event_name(&self) -> &'static str {
        match self {
            TrafficUpdate::Exchange(_) => EXCHANGE_SSE_EVENT,
            TrafficUpdate::Threads(_) => THREADS_SSE_EVENT,
            TrafficUpdate::CapReached(_) => CAP_REACHED_SSE_EVENT,
        }
    }

    /// The SSE data: the update's payload as JSON.
    pub fn to_json(&self) -> serde_json::Result<String> {
        match self {
            TrafficUpdate::Exchange(summary) => serde_json::to_string(summary),
            TrafficUpdate::Threads(threads) => serde_json::to_string(threads),
            TrafficUpdate::CapReached(notice) => serde_json::to_string(notice),
        }
    }
}
