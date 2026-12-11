// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The ONE provider-usage normaliser (EP14).
//!
//! Before EP14 four parsers turned provider `usage` objects into counters —
//! the MITM capture (`llm-api-proxy` `mitm.rs`), the recorder's
//! capture-artifact fallback (`ah-tui` `record.rs`), the mitmproxy dump parser
//! (`ah-core` `mitmproxy_parser.rs`) and the Active Proxy (`ah-active-proxy`
//! `wire::normalize_usage`) — and each knew a different subset of the cache
//! fields. They now all call [`normalize_usage`], so a field added here reaches
//! every capture path at once.
//!
//! Field semantics differ by dialect and are kept AS REPORTED in
//! [`TokenUsage`]; [`UsageBreakdown`] is where the dialects are reconciled into
//! disjoint billing categories:
//!
//! - Anthropic Messages: `input_tokens` EXCLUDES cache reads and writes, which
//!   are reported beside it as `cache_read_input_tokens` and
//!   `cache_creation_input_tokens` (split by lifetime in `cache_creation`).
//!   <https://platform.claude.com/docs/en/build-with-claude/prompt-caching>
//! - OpenAI Chat Completions / Responses: `prompt_tokens` / `input_tokens`
//!   INCLUDE `cached_tokens` and `cache_write_tokens`.
//!   <https://developers.openai.com/api/docs/guides/prompt-caching>
//! - Gemini: `promptTokenCount` INCLUDES `cachedContentTokenCount`.
//!   <https://ai.google.dev/api/generate-content#UsageMetadata>

use ah_domain_types::{ModalityTokenUsage, TokenUsage, TokenUsagePhase, TokenUsageSource};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The wire dialect a usage object (and its request) is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageDialect {
    /// Anthropic Messages API (`POST /v1/messages`).
    AnthropicMessages,
    /// OpenAI Chat Completions (`POST /v1/chat/completions`).
    OpenAiChatCompletions,
    /// OpenAI Responses (`POST /v1/responses`, also the Codex ChatGPT backend).
    OpenAiResponses,
    /// Gemini `generateContent` / `streamGenerateContent`, including the Cloud
    /// Code `v1internal` wrapper.
    GeminiGenerateContent,
    /// Not identifiable from the path; every dialect's field names are probed.
    Unknown,
}

impl UsageDialect {
    /// Identify the dialect from an HTTP request path.
    ///
    /// The path is authoritative where the body is ambiguous: the scenario
    /// mock's streamed Chat chunk, for one, carries both `prompt_tokens` and a
    /// Responses-style `input_tokens_details`.
    pub fn from_path(path: &str) -> Self {
        let path = path.split('?').next().unwrap_or(path);
        if path.ends_with("/messages") || path.contains("/v1/messages") {
            Self::AnthropicMessages
        } else if path.contains("/chat/completions") {
            Self::OpenAiChatCompletions
        } else if path.contains("/responses") {
            Self::OpenAiResponses
        } else if path.contains(":generateContent") || path.contains(":streamGenerateContent") {
            Self::GeminiGenerateContent
        } else {
            Self::Unknown
        }
    }

    /// The provider that bills this dialect, as the price table names it.
    pub fn provider(self) -> Option<&'static str> {
        match self {
            Self::AnthropicMessages => Some("anthropic"),
            Self::OpenAiChatCompletions | Self::OpenAiResponses => Some("openai"),
            Self::GeminiGenerateContent => Some("google"),
            Self::Unknown => None,
        }
    }
}

/// Locate the usage object inside one response document or SSE event.
///
/// Covers every envelope the supported providers use: top-level `usage`
/// (Anthropic, OpenAI), `usageMetadata` (Gemini), `message.usage` (Anthropic
/// `message_start`), `response.usage` (Responses `response.completed`) and
/// `response.usageMetadata` (Cloud Code `v1internal`).
pub fn usage_object(value: &Value) -> Option<&Value> {
    value
        .get("usage")
        .filter(|usage| usage.is_object())
        .or_else(|| value.get("usageMetadata"))
        .or_else(|| value.get("message").and_then(|message| message.get("usage")))
        .or_else(|| value.get("response").and_then(|response| response.get("usage")))
        .or_else(|| value.get("response").and_then(|response| response.get("usageMetadata")))
        .filter(|usage| usage.is_object())
}

/// Deep-merge `from` into `into`: nested objects merge key by key, scalars from
/// `from` replace those in `into`.
///
/// A streamed response reports usage in pieces — Anthropic's `message_start`
/// carries input and cache counts and `message_delta` the cumulative output;
/// Gemini repeats a cumulative `usageMetadata` on every chunk — so the last
/// value of each counter is the authoritative one. A SHALLOW merge would let a
/// later `cache_creation: {}` erase an earlier tier split.
///
/// A `null` in a later piece says nothing and never erases an earlier value:
/// a `message_delta` may report `"inference_geo": null` after its
/// `message_start` said `"us"`, and the request was still billed at the US
/// rate. Claude Code merges its stream's usage the same way (each field is
/// the delta's `??` the start's).
pub fn merge_usage(into: &mut Map<String, Value>, from: &Map<String, Value>) {
    for (key, value) in from {
        match (into.get_mut(key), value) {
            (Some(Value::Object(existing)), Value::Object(incoming)) => {
                merge_usage(existing, incoming);
            }
            (Some(_), Value::Null) => {}
            _ => {
                into.insert(key.clone(), value.clone());
            }
        }
    }
}

/// The usage object of a whole response body: a JSON document, or an SSE
/// stream whose usage pieces are merged with [`merge_usage`].
pub fn response_usage(body: &[u8]) -> Option<Value> {
    if let Ok(document) = serde_json::from_slice::<Value>(body) {
        if let Some(usage) = usage_object(&document) {
            return Some(usage.clone());
        }
        // A JSON array of streamed chunks (Gemini's non-SSE stream form).
        if let Some(items) = document.as_array() {
            return merge_usage_values(items.iter());
        }
        return None;
    }
    let text = String::from_utf8_lossy(body);
    let events = text
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("data:"))
        .map(str::trim)
        .filter(|data| !data.is_empty() && *data != "[DONE]")
        .filter_map(|data| serde_json::from_str::<Value>(data).ok())
        .collect::<Vec<_>>();
    merge_usage_values(events.iter())
}

fn merge_usage_values<'a>(values: impl Iterator<Item = &'a Value>) -> Option<Value> {
    let mut merged = Map::new();
    for value in values {
        if let Some(Value::Object(usage)) = usage_object(value) {
            merge_usage(&mut merged, usage);
        }
    }
    (!merged.is_empty()).then_some(Value::Object(merged))
}

/// Read the first present numeric field along each JSON pointer.
fn first_u64(usage: &Value, pointers: &[&str]) -> Option<u64> {
    pointers
        .iter()
        .find_map(|pointer| usage.pointer(pointer).and_then(Value::as_u64))
}

/// Normalise one provider usage object into the typed [`TokenUsage`] superset.
///
/// `usage` may be the usage object itself or a document that contains one
/// (see [`usage_object`]). Each field lists the provider pointers that feed it
/// for `dialect`; [`UsageDialect::Unknown`] probes every dialect's names plus
/// the flat names Agent Harbor's own session-file decoders write. The verbatim
/// object is kept in `raw_provider_usage_json` so a counter a provider adds
/// later is never lost.
///
/// `total_tokens` is the provider's own total when it reports one, and
/// otherwise `input_tokens + output_tokens` — the rule every existing consumer
/// (tray metrics, the budget) already applies.
pub fn normalize_usage(
    dialect: UsageDialect,
    usage: &Value,
    source: TokenUsageSource,
) -> TokenUsage {
    let mut out = normalize_usage_as_reported(dialect, usage, source);
    if out.total_tokens.is_none() {
        if let (Some(input), Some(output)) = (out.input_tokens, out.output_tokens) {
            out.total_tokens = Some(input.saturating_add(output));
        }
    }
    out
}

/// [`normalize_usage`] without the derived total: every field is exactly what
/// the provider reported, `None` otherwise. For consumers whose contract is
/// "nothing is estimated" (the Active Proxy's `NormalizedUsage`).
pub fn normalize_usage_as_reported(
    dialect: UsageDialect,
    usage: &Value,
    source: TokenUsageSource,
) -> TokenUsage {
    let usage = usage_object(usage).unwrap_or(usage);
    let preferred = normalize_strict(dialect, usage, source);
    if dialect == UsageDialect::Unknown {
        return preferred;
    }
    // Gateways do not always speak the dialect their path names: Grok's
    // `/v1/responses` reports Chat-style `prompt_tokens`. A field the path's
    // dialect leaves empty is therefore filled from any dialect's names — the
    // path decides precedence, never whether a reported count is kept.
    let fallback = normalize_strict(UsageDialect::Unknown, usage, source);
    merge_missing(preferred, fallback)
}

fn merge_missing(mut out: TokenUsage, fallback: TokenUsage) -> TokenUsage {
    macro_rules! fill {
        ($($field:ident),*) => {
            $(
                if out.$field.is_none() {
                    out.$field = fallback.$field;
                }
            )*
        };
    }
    fill!(
        input_tokens,
        output_tokens,
        total_tokens,
        input_cached_tokens,
        cache_read_input_tokens,
        cache_creation_input_tokens,
        cache_creation_ephemeral_5m_input_tokens,
        cache_creation_ephemeral_1h_input_tokens,
        cache_write_tokens,
        cached_content_tokens,
        input_audio_tokens,
        output_audio_tokens,
        output_reasoning_tokens,
        output_thoughts_tokens,
        accepted_prediction_tokens,
        rejected_prediction_tokens,
        tool_use_prompt_tokens,
        server_web_search_requests
    );
    if out.modality_details.is_empty() {
        out.modality_details = fallback.modality_details;
    }
    out
}

fn normalize_strict(dialect: UsageDialect, usage: &Value, source: TokenUsageSource) -> TokenUsage {
    use UsageDialect as D;
    let any = dialect == D::Unknown;
    let anthropic = any || dialect == D::AnthropicMessages;
    let chat = any || dialect == D::OpenAiChatCompletions;
    let responses = any || dialect == D::OpenAiResponses;
    let gemini = any || dialect == D::GeminiGenerateContent;

    let pick = |enabled: bool, pointers: &'static [&'static str]| -> &'static [&'static str] {
        if enabled { pointers } else { &[] }
    };
    let read = |groups: &[&[&str]]| -> Option<u64> {
        groups.iter().find_map(|pointers| first_u64(usage, pointers))
    };

    let mut out = TokenUsage {
        source,
        raw_provider_usage_json: serde_json::to_string(usage).ok(),
        ..TokenUsage::default()
    };

    out.input_tokens = read(&[
        pick(anthropic || responses, &["/input_tokens"]),
        pick(chat, &["/prompt_tokens"]),
        pick(gemini, &["/promptTokenCount"]),
    ]);
    out.output_tokens = read(&[
        pick(anthropic || responses, &["/output_tokens"]),
        pick(chat, &["/completion_tokens"]),
        pick(gemini, &["/candidatesTokenCount"]),
    ]);
    out.total_tokens = read(&[
        pick(chat || responses || any, &["/total_tokens", "/totalTokens"]),
        pick(gemini, &["/totalTokenCount"]),
    ]);

    // Cache READS. OpenAI's live in a details object whose name differs
    // between Chat and Responses; Anthropic and Gemini report a top-level count.
    out.input_cached_tokens = read(&[
        pick(responses, &["/input_tokens_details/cached_tokens"]),
        pick(chat, &["/prompt_tokens_details/cached_tokens"]),
        pick(any, &["/input_cached_tokens"]),
    ]);
    out.cache_read_input_tokens = read(&[pick(anthropic, &["/cache_read_input_tokens"])]);
    out.cached_content_tokens = read(&[pick(gemini, &["/cachedContentTokenCount"])]);

    // Cache WRITES. Anthropic splits by lifetime tier; OpenAI reports one
    // count (current models price writes at 1.25x, earlier ones not at all).
    out.cache_creation_input_tokens = read(&[pick(anthropic, &["/cache_creation_input_tokens"])]);
    out.cache_creation_ephemeral_5m_input_tokens = read(&[pick(
        anthropic,
        &[
            "/cache_creation/ephemeral_5m_input_tokens",
            "/cache_creation_input_tokens_details/ephemeral_5m_input_tokens",
        ],
    )]);
    out.cache_creation_ephemeral_1h_input_tokens = read(&[pick(
        anthropic,
        &[
            "/cache_creation/ephemeral_1h_input_tokens",
            "/cache_creation_input_tokens_details/ephemeral_1h_input_tokens",
        ],
    )]);
    out.cache_write_tokens = read(&[
        pick(responses, &["/input_tokens_details/cache_write_tokens"]),
        pick(chat, &["/prompt_tokens_details/cache_write_tokens"]),
        // Some gateways flatten the details object.
        pick(chat || responses, &["/cache_write_tokens"]),
    ]);

    out.input_audio_tokens = read(&[
        pick(responses, &["/input_tokens_details/audio_tokens"]),
        pick(chat, &["/prompt_tokens_details/audio_tokens"]),
        pick(any, &["/input_audio_tokens"]),
    ]);
    out.output_audio_tokens = read(&[
        pick(responses, &["/output_tokens_details/audio_tokens"]),
        pick(chat, &["/completion_tokens_details/audio_tokens"]),
        pick(any, &["/output_audio_tokens"]),
    ]);
    out.output_reasoning_tokens = read(&[
        pick(responses, &["/output_tokens_details/reasoning_tokens"]),
        pick(chat, &["/completion_tokens_details/reasoning_tokens"]),
        pick(any, &["/output_reasoning_tokens"]),
    ]);
    out.output_thoughts_tokens = read(&[
        pick(gemini, &["/thoughtsTokenCount"]),
        pick(any, &["/output_thoughts_tokens"]),
    ]);
    out.accepted_prediction_tokens = read(&[
        pick(
            chat,
            &["/completion_tokens_details/accepted_prediction_tokens"],
        ),
        pick(any, &["/accepted_prediction_tokens"]),
    ]);
    out.rejected_prediction_tokens = read(&[
        pick(
            chat,
            &["/completion_tokens_details/rejected_prediction_tokens"],
        ),
        pick(any, &["/rejected_prediction_tokens"]),
    ]);
    out.tool_use_prompt_tokens = read(&[
        pick(gemini, &["/toolUsePromptTokenCount"]),
        pick(any, &["/tool_use_prompt_tokens"]),
    ]);
    out.server_web_search_requests = read(&[
        pick(
            anthropic || responses,
            &["/server_tool_use/web_search_requests"],
        ),
        pick(any, &["/server_web_search_requests"]),
    ]);

    if gemini {
        for (field, phase) in [
            ("promptTokensDetails", TokenUsagePhase::Input),
            ("cacheTokensDetails", TokenUsagePhase::Cache),
            ("candidatesTokensDetails", TokenUsagePhase::Output),
            ("toolUsePromptTokensDetails", TokenUsagePhase::ToolInput),
        ] {
            push_modality_details(&mut out.modality_details, usage, field, phase);
        }
    }

    out
}

fn push_modality_details(
    details: &mut Vec<ModalityTokenUsage>,
    usage: &Value,
    field: &str,
    phase: TokenUsagePhase,
) {
    let Some(items) = usage.get(field).and_then(Value::as_array) else {
        return;
    };
    for item in items {
        let Some(modality) = item.get("modality").and_then(Value::as_str) else {
            continue;
        };
        let Some(tokens) = item
            .get("tokenCount")
            .or_else(|| item.get("token_count"))
            .or_else(|| item.get("tokens"))
            .and_then(Value::as_u64)
        else {
            continue;
        };
        details.push(ModalityTokenUsage {
            phase,
            modality: modality.to_string(),
            tokens,
        });
    }
}

/// How the typed fields of a [`TokenUsage`] relate to its `input_tokens`.
///
/// Inferred from WHICH cache fields are present, because each dialect fills
/// a disjoint set: Anthropic the `cache_*_input_tokens` family, OpenAI
/// `input_cached_tokens` / `cache_write_tokens`, Gemini `cached_content_tokens`.
/// A usage with no cache fields at all is unambiguous either way — every
/// input token is uncached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputSemantics {
    /// `input_tokens` excludes cache reads and writes (Anthropic).
    Exclusive,
    /// `input_tokens` includes cache reads and writes (OpenAI, Gemini).
    Inclusive,
}

fn input_semantics(usage: &TokenUsage) -> InputSemantics {
    let anthropic = usage.cache_read_input_tokens.is_some()
        || usage.cache_creation_input_tokens.is_some()
        || usage.cache_creation_ephemeral_5m_input_tokens.is_some()
        || usage.cache_creation_ephemeral_1h_input_tokens.is_some();
    if anthropic {
        InputSemantics::Exclusive
    } else {
        InputSemantics::Inclusive
    }
}

/// A request's tokens in disjoint billing categories.
///
/// Every input token lands in exactly one of `uncached_input`, `cache_read`
/// or one `cache_write_*` bucket, whatever the dialect's own convention, so
/// a cost is a dot product with the price row and a hit rate is a ratio of
/// two of these fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageBreakdown {
    /// Input billed at the base input rate.
    pub uncached_input: u64,
    /// Input read from the prompt cache.
    pub cache_read: u64,
    /// Input written to a 5-minute cache entry (Anthropic default lifetime;
    /// Anthropic writes reported without a tier split land here, because 5
    /// minutes is the API's default `ttl`).
    pub cache_write_5m: u64,
    /// Input written to a 1-hour cache entry (Anthropic `"ttl": "1h"`).
    pub cache_write_1h: u64,
    /// Input written at the provider's single default lifetime (OpenAI).
    pub cache_write_default: u64,
    /// Output tokens, reasoning included.
    pub output: u64,
}

/// Whether a usage object carries each category of [`UsageBreakdown`]
/// ([`UsageBreakdown::carried`]); the fields are named alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CarriedCategories {
    pub uncached_input: bool,
    pub cache_read: bool,
    pub cache_write_5m: bool,
    pub cache_write_1h: bool,
    pub cache_write_default: bool,
    pub output: bool,
}

impl From<UsageBreakdown> for ah_domain_types::spend::SpendTurnUsage {
    /// The same six categories, as the spend ledger stores a turn
    /// (`specs/Spend-Circuit-Breakers.md` §"Precision and Accounting Rules").
    fn from(usage: UsageBreakdown) -> Self {
        Self {
            uncached_input: usage.uncached_input,
            cache_read: usage.cache_read,
            cache_write_5m: usage.cache_write_5m,
            cache_write_1h: usage.cache_write_1h,
            cache_write_default: usage.cache_write_default,
            output: usage.output,
        }
    }
}

impl UsageBreakdown {
    /// Split a typed usage record into billing categories.
    pub fn from_usage(usage: &TokenUsage) -> Self {
        let input = usage.input_tokens.unwrap_or(0);
        // Gemini reports its thinking apart from the candidates and bills it
        // as output (https://ai.google.dev/gemini-api/docs/pricing); no other
        // dialect fills `output_thoughts_tokens`, and OpenAI's reasoning is
        // already inside its output.
        let output = usage
            .output_tokens
            .unwrap_or(0)
            .saturating_add(usage.output_thoughts_tokens.unwrap_or(0));
        match input_semantics(usage) {
            InputSemantics::Exclusive => {
                let tier_5m = usage.cache_creation_ephemeral_5m_input_tokens.unwrap_or(0);
                let tier_1h = usage.cache_creation_ephemeral_1h_input_tokens.unwrap_or(0);
                let total_write =
                    usage.cache_creation_input_tokens.unwrap_or(0).max(tier_5m + tier_1h);
                // A write the provider did not split by tier is a 5-minute
                // write: that is the API default lifetime.
                let untiered = total_write.saturating_sub(tier_5m + tier_1h);
                Self {
                    uncached_input: input,
                    cache_read: usage.cache_read_input_tokens.unwrap_or(0),
                    cache_write_5m: tier_5m + untiered,
                    cache_write_1h: tier_1h,
                    cache_write_default: 0,
                    output,
                }
            }
            InputSemantics::Inclusive => {
                let read = usage.input_cached_tokens.or(usage.cached_content_tokens).unwrap_or(0);
                let write = usage.cache_write_tokens.unwrap_or(0);
                Self {
                    uncached_input: input.saturating_sub(read).saturating_sub(write),
                    cache_read: read,
                    cache_write_5m: 0,
                    cache_write_1h: 0,
                    cache_write_default: write,
                    output,
                }
            }
        }
    }

    /// Which categories `usage` carries on the wire, field by field (a field
    /// reported as 0 is carried; one absent is not), read with the same
    /// input semantics as [`Self::from_usage`]. For a consumer that must not
    /// turn an absent count into a 0 (the remote proxy's usage metrics,
    /// `specs/Remote-LLM-Proxy-Usage-Metrics.md` RUM-AREQ1).
    pub fn carried(usage: &TokenUsage) -> CarriedCategories {
        let input = usage.input_tokens.is_some();
        let output = usage.output_tokens.is_some() || usage.output_thoughts_tokens.is_some();
        match input_semantics(usage) {
            InputSemantics::Exclusive => CarriedCategories {
                uncached_input: input,
                cache_read: usage.cache_read_input_tokens.is_some(),
                // An untiered total lands in the 5-minute tier (see above).
                cache_write_5m: usage.cache_creation_ephemeral_5m_input_tokens.is_some()
                    || usage.cache_creation_input_tokens.is_some(),
                cache_write_1h: usage.cache_creation_ephemeral_1h_input_tokens.is_some(),
                cache_write_default: false,
                output,
            },
            InputSemantics::Inclusive => CarriedCategories {
                uncached_input: input,
                cache_read: usage.input_cached_tokens.is_some()
                    || usage.cached_content_tokens.is_some(),
                cache_write_5m: false,
                cache_write_1h: false,
                cache_write_default: usage.cache_write_tokens.is_some(),
                output,
            },
        }
    }

    /// Every cache write, whatever its lifetime.
    pub fn cache_write(&self) -> u64 {
        self.cache_write_5m + self.cache_write_1h + self.cache_write_default
    }

    /// Every input token: uncached, read and written.
    pub fn prompt(&self) -> u64 {
        self.uncached_input + self.cache_read + self.cache_write()
    }

    /// Add another request's tokens.
    pub fn add(&mut self, other: &Self) {
        self.uncached_input += other.uncached_input;
        self.cache_read += other.cache_read;
        self.cache_write_5m += other.cache_write_5m;
        self.cache_write_1h += other.cache_write_1h;
        self.cache_write_default += other.cache_write_default;
        self.output += other.output;
    }

    /// Fraction of input tokens served from the cache, or `None` with no input.
    pub fn cache_hit_rate(&self) -> Option<f64> {
        let prompt = self.prompt();
        (prompt > 0).then(|| self.cache_read as f64 / prompt as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dialect_is_read_from_the_path() {
        assert_eq!(
            UsageDialect::from_path("/v1/messages"),
            UsageDialect::AnthropicMessages
        );
        assert_eq!(
            UsageDialect::from_path("/v1/chat/completions"),
            UsageDialect::OpenAiChatCompletions
        );
        assert_eq!(
            UsageDialect::from_path("/backend-api/codex/responses"),
            UsageDialect::OpenAiResponses
        );
        assert_eq!(
            UsageDialect::from_path(
                "/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
            ),
            UsageDialect::GeminiGenerateContent
        );
        assert_eq!(UsageDialect::from_path("/v1/models"), UsageDialect::Unknown);
    }

    #[test]
    fn anthropic_cache_tiers_are_typed_and_exclusive_of_input() {
        let usage = normalize_usage(
            UsageDialect::AnthropicMessages,
            &json!({"input_tokens": 10, "output_tokens": 4, "cache_read_input_tokens": 900,
                    "cache_creation_input_tokens": 300,
                    "cache_creation": {"ephemeral_5m_input_tokens": 100, "ephemeral_1h_input_tokens": 200}}),
            TokenUsageSource::ProxyResponse,
        );
        assert_eq!(usage.cache_read_input_tokens, Some(900));
        assert_eq!(usage.cache_creation_ephemeral_1h_input_tokens, Some(200));
        let breakdown = UsageBreakdown::from_usage(&usage);
        assert_eq!(breakdown.uncached_input, 10);
        assert_eq!(breakdown.cache_write_5m, 100);
        assert_eq!(breakdown.cache_write_1h, 200);
        assert_eq!(breakdown.prompt(), 1210);
    }

    #[test]
    fn openai_reads_and_writes_are_subtracted_from_input() {
        let usage = normalize_usage(
            UsageDialect::OpenAiResponses,
            &json!({"input_tokens": 1000, "output_tokens": 5,
                    "input_tokens_details": {"cached_tokens": 600, "cache_write_tokens": 300}}),
            TokenUsageSource::ProxyResponse,
        );
        assert_eq!(usage.input_cached_tokens, Some(600));
        assert_eq!(usage.cache_write_tokens, Some(300));
        let breakdown = UsageBreakdown::from_usage(&usage);
        assert_eq!(breakdown.uncached_input, 100);
        assert_eq!(breakdown.cache_write_default, 300);
    }

    #[test]
    fn the_path_dialect_wins_over_mixed_field_names() {
        // A Chat chunk carrying a Responses-style details object reads the
        // Chat fields only.
        let usage = normalize_usage(
            UsageDialect::OpenAiChatCompletions,
            &json!({"prompt_tokens": 50, "completion_tokens": 5,
                    "prompt_tokens_details": {"cached_tokens": 20},
                    "input_tokens_details": {"cached_tokens": 0}}),
            TokenUsageSource::ProxyResponse,
        );
        assert_eq!(usage.input_cached_tokens, Some(20));
    }

    #[test]
    fn streamed_usage_is_deep_merged() {
        let body = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":3,\"output_tokens\":1,\"cache_read_input_tokens\":70,\"cache_creation\":{\"ephemeral_1h_input_tokens\":9}}}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":12,\"cache_creation\":{}}}\n\n";
        let usage = response_usage(body).expect("usage");
        assert_eq!(usage["output_tokens"], 12);
        assert_eq!(usage["cache_read_input_tokens"], 70);
        assert_eq!(usage["cache_creation"]["ephemeral_1h_input_tokens"], 9);
    }

    /// A later piece's `null` keeps the earlier value (the request's
    /// `inference_geo` and `speed` are its `message_start`'s), and a
    /// `null` for a key no earlier piece had is kept as reported.
    #[test]
    fn a_null_in_a_later_piece_does_not_erase_an_earlier_value() {
        let body = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":3,\"output_tokens\":1,\"inference_geo\":\"us\",\"speed\":\"fast\"}}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":12,\"inference_geo\":null,\"speed\":null,\"service_tier\":null}}\n\n";
        let usage = response_usage(body).expect("usage");
        assert_eq!(usage["inference_geo"], "us");
        assert_eq!(usage["speed"], "fast");
        assert_eq!(usage["output_tokens"], 12);
        assert!(usage["service_tier"].is_null());
    }

    #[test]
    fn gemini_cached_content_is_inclusive() {
        let usage = normalize_usage(
            UsageDialect::GeminiGenerateContent,
            &json!({"usageMetadata": {"promptTokenCount": 4000, "candidatesTokenCount": 10,
                    "cachedContentTokenCount": 3000, "totalTokenCount": 4010}}),
            TokenUsageSource::ProxyResponse,
        );
        assert_eq!(usage.cached_content_tokens, Some(3000));
        let breakdown = UsageBreakdown::from_usage(&usage);
        assert_eq!(breakdown.uncached_input, 1000);
        assert_eq!(breakdown.cache_read, 3000);
    }

    /// Gemini reports thinking as `thoughtsTokenCount`, apart from
    /// `candidatesTokenCount`, and bills both as output; the breakdown's
    /// output is all of it (issues/2026-11-23-gemini-thinking-tokens-are-left-
    /// out-of-the-usage-breakdown-so-gemini-thinking-is-never-priced.org).
    #[test]
    fn gemini_thoughts_are_output() {
        let usage = normalize_usage(
            UsageDialect::GeminiGenerateContent,
            &json!({"usageMetadata": {"promptTokenCount": 500, "candidatesTokenCount": 120,
                    "thoughtsTokenCount": 880, "totalTokenCount": 1500}}),
            TokenUsageSource::ProxyResponse,
        );
        // Vacuity guard: the thoughts are read, and apart from the candidates.
        assert_eq!(usage.output_tokens, Some(120));
        assert_eq!(usage.output_thoughts_tokens, Some(880));
        let breakdown = UsageBreakdown::from_usage(&usage);
        assert_eq!(breakdown.output, 1000);
        assert_eq!(breakdown.uncached_input, 500);

        // OpenAI's reasoning is already inside its output: not added twice.
        let openai = normalize_usage(
            UsageDialect::OpenAiResponses,
            &json!({"usage": {"input_tokens": 50, "output_tokens": 300,
                    "output_tokens_details": {"reasoning_tokens": 200}}}),
            TokenUsageSource::ProxyResponse,
        );
        assert_eq!(UsageBreakdown::from_usage(&openai).output, 300);
    }

    /// The provider a dialect names is the one the price table bills its
    /// models under ("as the price table names it"), and an unidentified
    /// dialect names none.
    #[test]
    fn each_dialect_names_the_price_table_provider_of_its_models() {
        let table = crate::prices::PriceTable::builtin().expect("builtin table");
        for (dialect, model) in [
            (UsageDialect::AnthropicMessages, "claude-sonnet-4-5"),
            (UsageDialect::OpenAiChatCompletions, "gpt-5-mini"),
            (UsageDialect::OpenAiResponses, "gpt-5-mini"),
            (UsageDialect::GeminiGenerateContent, "gemini-2.5-flash"),
        ] {
            let (provider, _) = table.find(model, None).expect(model);
            assert_eq!(
                dialect.provider(),
                Some(provider.id.as_str()),
                "{dialect:?}"
            );
        }
        assert_eq!(UsageDialect::Unknown.provider(), None);
    }

    /// A gateway that does not speak the dialect its path names keeps every
    /// count it reports: Grok's `/v1/responses` answers with Chat-style
    /// `prompt_tokens`, and each field the Responses names leave empty is
    /// filled from the other dialects' names, so the request is priced from
    /// its real input, cache read and output (`specs/LLM-Request-Capture.md`
    /// § "Implementation status (EP14)", "One usage normalizer").
    #[test]
    fn a_chat_style_usage_on_the_responses_path_keeps_its_reported_counts() {
        let dialect = UsageDialect::from_path("/v1/responses");
        assert_eq!(dialect, UsageDialect::OpenAiResponses);
        let usage = normalize_usage_as_reported(
            dialect,
            &json!({"id": "resp_grok", "object": "response", "model": "grok-build",
                    "usage": {"prompt_tokens": 2900, "completion_tokens": 110,
                              "total_tokens": 3010,
                              "prompt_tokens_details": {"cached_tokens": 2688}}}),
            TokenUsageSource::ProxyResponse,
        );
        assert_eq!(usage.input_tokens, Some(2900));
        assert_eq!(usage.output_tokens, Some(110));
        assert_eq!(usage.total_tokens, Some(3010));
        assert_eq!(usage.input_cached_tokens, Some(2688));
        let breakdown = UsageBreakdown::from_usage(&usage);
        assert_eq!(breakdown.uncached_input, 212);
        assert_eq!(breakdown.cache_read, 2688);
        assert_eq!(breakdown.output, 110);
    }

    /// The cache hit rate is the share of ALL input (uncached, read and
    /// written) that was read from the cache, and there is none while no
    /// input is reported (a session before its first request, a usage that
    /// carries only output): `None`, not a 0/0
    /// (`UsageBreakdown::cache_hit_rate`).
    #[test]
    fn the_cache_hit_rate_is_the_read_share_of_all_input_and_none_without_input() {
        let usage = normalize_usage(
            UsageDialect::AnthropicMessages,
            &json!({"input_tokens": 12, "output_tokens": 420, "cache_read_input_tokens": 30000,
                    "cache_creation_input_tokens": 1500}),
            TokenUsageSource::ProxyResponse,
        );
        let rate = UsageBreakdown::from_usage(&usage).cache_hit_rate().expect("input reported");
        assert!((rate - 30_000.0 / 31_512.0).abs() < 1e-12, "{rate}");

        assert_eq!(UsageBreakdown::default().cache_hit_rate(), None);
        let output_only = normalize_usage(
            UsageDialect::AnthropicMessages,
            &json!({"output_tokens": 12}),
            TokenUsageSource::ProxyResponse,
        );
        assert_eq!(
            UsageBreakdown::from_usage(&output_only).cache_hit_rate(),
            None
        );
    }
}
