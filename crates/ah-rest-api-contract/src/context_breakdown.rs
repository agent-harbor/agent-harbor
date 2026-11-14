// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The wire contract of the on-demand context breakdown
//! (`specs/LLM-Request-Capture.md` LRC-AREQ4; `specs/REST-Service/API.md`
//! § Context Breakdown and § Remote LLM Proxy).
//!
//! A normal request and response, not an event: `GET
//! /api/v1/sessions/{id}/context-breakdown` answers a [`ContextBreakdown`], or
//! a Problem+JSON error with one of [`ContextBreakdownErrorCode`]. The
//! component that holds the request's plaintext computes the answer
//! (`ah_llm_cost::context_breakdown` in the remote proxy or the local capture);
//! this module is only its shape, which the hub validates, the viewer reads and
//! the OpenAPI document publishes. The holder builds the same JSON from its
//! own wire-free types; a test in `llm-api-proxy` checks the two agree.
//!
//! The answer carries counts, labels, paths and line ranges, never request or
//! response text.

use serde::{Deserialize, Serialize};

/// The most bytes an answer's JSON may take.
pub const CONTEXT_BREAKDOWN_BYTES_MAX: usize = 256 * 1024;

/// The effective context window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ContextBreakdownWindow {
    /// Tokens.
    pub tokens: u64,
    /// `record` (the usage record's `contextWindowTokens`), `catalog` (the
    /// price table) or `default` (200,000).
    pub source: String,
}

/// A token count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ContextBreakdownTokens {
    /// Tokens.
    pub tokens: u64,
}

/// The tokenizer that produced the counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum ContextBreakdownCountingMethod {
    /// OpenAI's tiktoken, locally (exact for OpenAI models).
    #[serde(rename = "tiktoken")]
    Tiktoken,
    /// The legacy Claude BPE vocabulary.
    #[serde(rename = "claude-legacy-bpe")]
    ClaudeLegacyBpe,
    /// Characters divided by 4, rounded up.
    #[serde(rename = "estimated")]
    Estimated,
}

/// Why counts are estimates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum ContextBreakdownCountingReason {
    /// The tokenizer is the provider's own: exact.
    #[serde(rename = "ok")]
    Ok,
    /// Not the model's own tokenizer: a proportional share of the provider's
    /// exact prompt total.
    #[serde(rename = "proportional")]
    Proportional,
    /// The family has no tokenizer in the build, or its licence is unsettled.
    #[serde(rename = "no_tokenizer")]
    NoTokenizer,
    /// A model newer than the pinned tiktoken table.
    #[serde(rename = "unsupported_model")]
    UnsupportedModel,
    /// The 30-second computation limit ran out.
    #[serde(rename = "budget")]
    Budget,
}

/// How the counts were made.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ContextBreakdownCounting {
    /// The tokenizer.
    pub method: ContextBreakdownCountingMethod,
    /// Whether the counts are estimates (true for every method but tiktoken).
    pub estimated: bool,
    /// Why.
    pub reason: ContextBreakdownCountingReason,
    /// The provider's prompt tokens over the sum of the counts, before the
    /// parts were rescaled.
    pub scale: f64,
}

/// The four kinds of part of a prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum ContextBreakdownPartKind {
    /// The system prompt.
    System,
    /// Tool definitions.
    Tools,
    /// Memory files and the reminders injected with them.
    Memory,
    /// Everything else the conversation carries.
    Messages,
}

/// One part of the prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ContextBreakdownPart {
    /// Which part.
    pub kind: ContextBreakdownPartKind,
    /// Its tokens; the four parts sum to the provider's prompt tokens.
    pub tokens: u64,
    /// Whether the count is an estimate.
    pub estimated: bool,
}

/// The tools part divided by source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ContextBreakdownToolSet {
    /// `built-in`, or `mcp__<server>`.
    pub label: String,
    /// Its tokens.
    pub tokens: u64,
    /// The number of definitions.
    pub tools: u32,
}

/// A one-based, inclusive range of lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct ContextBreakdownLineRange {
    /// The first line.
    pub start: u32,
    /// The last line.
    pub end: u32,
}

/// A file still in the context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ContextBreakdownFile {
    /// The path as the agent gave it (cut at 1024 bytes).
    pub path: String,
    /// Its tokens.
    pub tokens: u64,
    /// The ranges present, sorted and merged (at most 64); `null` when the
    /// lines are unknown or there is no range to give.
    pub ranges: Option<Vec<ContextBreakdownLineRange>>,
    /// Whether more ranges existed than are listed.
    #[serde(default)]
    pub ranges_truncated: bool,
    /// How it got into the context: a non-empty, sorted set of `read`,
    /// `edit`, `write`, `search`, `list`, `patch`, `mention`, `memory`.
    pub access: Vec<String>,
    /// The tool calls (or injections) that put it there.
    pub calls: u32,
    /// Whether the count is an estimate.
    pub estimated: bool,
}

/// The files the 200-entry or size bound left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct ContextBreakdownFilesOmitted {
    /// How many.
    pub count: u32,
    /// Their tokens.
    pub tokens: u64,
}

/// The tool results no extractor attributes to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct ContextBreakdownOtherToolResults {
    /// Their tokens.
    pub tokens: u64,
    /// How many.
    pub count: u32,
}

/// One of the largest tool results or attachments, named by what it is and
/// where it is, never by its content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ContextBreakdownLargestItem {
    /// A tool result.
    #[serde(rename_all = "camelCase")]
    ToolResult {
        /// The tool.
        tool: String,
        /// The one-based conversation turn (user message) it belongs to.
        turn: u32,
        /// Its tokens.
        tokens: u64,
        /// Whether the count is an estimate.
        estimated: bool,
    },
    /// An image or document.
    #[serde(rename_all = "camelCase")]
    Attachment {
        /// The media type.
        media_type: String,
        /// The one-based conversation turn it belongs to.
        turn: u32,
        /// Its tokens.
        tokens: u64,
        /// Whether the count is an estimate.
        estimated: bool,
    },
}

/// The cache lifetime in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum ContextBreakdownCacheLifetime {
    /// Five minutes.
    #[serde(rename = "5m")]
    FiveMinutes,
    /// One hour.
    #[serde(rename = "1h")]
    OneHour,
    /// The provider's one automatic lifetime.
    #[serde(rename = "default")]
    Default,
    /// Not known.
    #[serde(rename = "unknown")]
    Unknown,
}

/// The request's cache shares and the state of its cache entry at the moment
/// of the answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ContextBreakdownCache {
    /// Input read from the cache.
    pub read_tokens: u64,
    /// Input written to a 5-minute entry.
    pub write5m_tokens: u64,
    /// Input written to a 1-hour entry.
    pub write1h_tokens: u64,
    /// Input written at the provider's single lifetime.
    pub write_default_tokens: u64,
    /// Input billed at the base rate.
    pub uncached_tokens: u64,
    /// The lifetime in use.
    pub lifetime: ContextBreakdownCacheLifetime,
    /// The time left at `answeredAtMs`, a duration because the holder does
    /// not see the viewer's clock; `0` with `expired: true` once it has
    /// passed; absent when the lifetime is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_ms: Option<u64>,
    /// Whether the entry's lifetime has passed.
    pub expired: bool,
}

/// What the cost was priced against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ContextBreakdownPriceBasis {
    /// The price table's version.
    pub table_version: String,
    /// The model's row.
    pub model: String,
}

/// The context breakdown of one request: `GET
/// /api/v1/sessions/{id}/context-breakdown`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ContextBreakdown {
    /// The Agent Harbor session.
    pub session_id: String,
    /// The provider request it describes (the viewer's latest `main` usage
    /// record's `requestId`).
    pub request_id: String,
    /// The model that served it.
    pub model: String,
    /// When this answer was made, Unix ms, the holder's clock.
    pub answered_at_ms: u64,
    /// When the parts were counted (differs from `answeredAtMs` when the
    /// answer came from the holder's cache).
    pub computed_at_ms: u64,
    /// The effective context window.
    pub window: ContextBreakdownWindow,
    /// The provider-reported prompt tokens (uncached, cache-read and
    /// cache-write input).
    pub prompt: ContextBreakdownTokens,
    /// The provider-reported output tokens.
    pub output: ContextBreakdownTokens,
    /// How the counts were made.
    pub counting: ContextBreakdownCounting,
    /// The four parts, in the order system, tools, memory, messages.
    pub parts: Vec<ContextBreakdownPart>,
    /// The tools part by source.
    pub tool_sets: Vec<ContextBreakdownToolSet>,
    /// The files still in the context: at most 200, by descending tokens.
    pub files: Vec<ContextBreakdownFile>,
    /// The files not listed.
    pub files_omitted: ContextBreakdownFilesOmitted,
    /// The tool results no extractor attributes to a file.
    pub other_tool_results: ContextBreakdownOtherToolResults,
    /// The largest tool results and attachments, at most 10.
    pub largest_items: Vec<ContextBreakdownLargestItem>,
    /// The cache.
    pub cache: ContextBreakdownCache,
    /// The next request's API-equivalent cost if the cache went cold, in
    /// millionths of a dollar; absent, never 0, for an unpriced model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_if_cold_micro_usd: Option<u64>,
    /// What it was priced against; absent with the cost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_basis: Option<ContextBreakdownPriceBasis>,
}

impl ContextBreakdown {
    /// Whether the answer names `session_id` and its parts sum to its prompt:
    /// the checks a hub makes before relaying an answer it did not compute.
    pub fn is_consistent_for(&self, session_id: &str) -> bool {
        self.session_id == session_id
            && self.parts.len() == 4
            && self.parts.iter().map(|part| part.tokens).sum::<u64>() == self.prompt.tokens
    }
}

/// The `code` of a context-breakdown error (API.md § Context Breakdown).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ContextBreakdownErrorCode {
    /// `400`: `requestId` is empty, over 256 bytes or has a control
    /// character, or `refresh` is not a boolean.
    InvalidRequestId,
    /// `401`: no credential.
    Unauthorized,
    /// `404`: no such session, or the caller may not read its records.
    SessionNotFound,
    /// `409`: `requestId` is not the request the holder keeps.
    RequestSuperseded,
    /// `410`: the holder no longer has the body.
    BodyUnavailable,
    /// `422`: the held body is not a JSON request of a known dialect.
    UnparseableBody,
    /// `429`: a per-user or per-session limit, or `refresh` inside its minute.
    TooManyRequests,
    /// `502`: the holder answered with an error of its own, or an answer the
    /// hub's validation refused.
    HolderError,
    /// `503`: no proxy is polling for this session, or the session is
    /// local-MITM and the caller reached the hub.
    HolderUnreachable,
    /// `504`: no answer in 60 seconds.
    HolderTimeout,
}

impl ContextBreakdownErrorCode {
    /// The HTTP status of the code.
    pub fn status(self) -> u16 {
        match self {
            Self::InvalidRequestId => 400,
            Self::Unauthorized => 401,
            Self::SessionNotFound => 404,
            Self::RequestSuperseded => 409,
            Self::BodyUnavailable => 410,
            Self::UnparseableBody => 422,
            Self::TooManyRequests => 429,
            Self::HolderError => 502,
            Self::HolderUnreachable => 503,
            Self::HolderTimeout => 504,
        }
    }

    /// The code's wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequestId => "invalid_request_id",
            Self::Unauthorized => "unauthorized",
            Self::SessionNotFound => "session_not_found",
            Self::RequestSuperseded => "request_superseded",
            Self::BodyUnavailable => "body_unavailable",
            Self::UnparseableBody => "unparseable_body",
            Self::TooManyRequests => "too_many_requests",
            Self::HolderError => "holder_error",
            Self::HolderUnreachable => "holder_unreachable",
            Self::HolderTimeout => "holder_timeout",
        }
    }
}

/// Why a holder no longer has the body (`reason` of a `410`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ContextBodyUnavailableReason {
    /// The capture session ended.
    SessionEnded,
    /// The holder's bound or idle limit evicted it.
    Evicted,
    /// The body was over 16 MiB and never held.
    TooLarge,
    /// No completed `main` request with usage was captured by this holder
    /// (a transcript-only session, or the proxy restarted).
    NotCaptured,
}

impl ContextBodyUnavailableReason {
    /// The reason's wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionEnded => "session_ended",
            Self::Evicted => "evicted",
            Self::TooLarge => "too_large",
            Self::NotCaptured => "not_captured",
        }
    }
}

/// The body of a Problem+JSON context-breakdown error beyond the standard
/// Problem fields: the `code`, and the code's own fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ContextBreakdownProblem {
    /// The error code.
    pub code: ContextBreakdownErrorCode,
    /// Why the body is unavailable (`410`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<ContextBodyUnavailableReason>,
    /// The request the holder keeps (`409`): the client asks again without
    /// `requestId`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_request_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_error_codes_have_the_statuses_of_the_table() {
        use ContextBreakdownErrorCode::*;
        let table = [
            (InvalidRequestId, 400, "invalid_request_id"),
            (Unauthorized, 401, "unauthorized"),
            (SessionNotFound, 404, "session_not_found"),
            (RequestSuperseded, 409, "request_superseded"),
            (BodyUnavailable, 410, "body_unavailable"),
            (UnparseableBody, 422, "unparseable_body"),
            (TooManyRequests, 429, "too_many_requests"),
            (HolderError, 502, "holder_error"),
            (HolderUnreachable, 503, "holder_unreachable"),
            (HolderTimeout, 504, "holder_timeout"),
        ];
        for (code, status, spelling) in table {
            assert_eq!(code.status(), status);
            assert_eq!(code.as_str(), spelling);
            assert_eq!(serde_json::to_value(code).unwrap(), spelling);
        }
    }

    #[test]
    fn unknown_fields_are_refused_so_an_answer_must_fit_the_schema() {
        let mut answer = serde_json::json!({
            "sessionId": "s", "requestId": "r", "model": "m", "answeredAtMs": 1, "computedAtMs": 1,
            "window": {"tokens": 1, "source": "record"}, "prompt": {"tokens": 4}, "output": {"tokens": 1},
            "counting": {"method": "estimated", "estimated": true, "reason": "no_tokenizer", "scale": 1.0},
            "parts": [
                {"kind": "system", "tokens": 1, "estimated": true}, {"kind": "tools", "tokens": 1, "estimated": true},
                {"kind": "memory", "tokens": 1, "estimated": true}, {"kind": "messages", "tokens": 1, "estimated": true}],
            "toolSets": [], "files": [], "filesOmitted": {"count": 0, "tokens": 0},
            "otherToolResults": {"tokens": 0, "count": 0}, "largestItems": [],
            "cache": {"readTokens": 0, "write5mTokens": 0, "write1hTokens": 0, "writeDefaultTokens": 0,
                      "uncachedTokens": 4, "lifetime": "unknown", "expired": false}
        });
        let parsed: ContextBreakdown =
            serde_json::from_value(answer.clone()).expect("a valid answer");
        assert!(parsed.is_consistent_for("s"));
        assert!(!parsed.is_consistent_for("other"));
        answer["text"] = serde_json::json!("a field the schema does not have");
        assert!(serde_json::from_value::<ContextBreakdown>(answer).is_err());
    }
}
