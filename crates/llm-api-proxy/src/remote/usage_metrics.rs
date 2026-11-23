// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The usage metrics of `serve-remote` (`specs/Remote-LLM-Proxy-Usage-Metrics.md`,
//! milestone EWS12): the tokens each relayed exchange's usage object reports,
//! by the normalized types of RUM-AREQ1, and how many exchanges carried one
//! (RUM-AREQ2).
//!
//! [`UsageCounters`] is fed at the remote path's usage hook
//! (`super::injection`, beside the cold-cache ledger), after the response is
//! relayed, and by the replay loop for every fault answer it replays or
//! detours (each attempt is one exchange, under the account it was sent on).
//! Counting never changes or delays an exchange (RUM-INV1): a body that
//! cannot be read counts the exchange `absent` and nothing else.
//!
//! # Labels (RUM-AREQ5)
//!
//! `agent` and `account` are the account's, written as every `account_*`
//! family writes them; `provider` is the upstream's ([`UsageProvider`]);
//! `model` is the price table's row id when the served model is in the
//! table's section of that provider, else `other` ([`model_label`]), so the
//! label set is closed whatever model string a client sends. No session,
//! request, device or prompt reaches a label.
//!
//! The token and exchange series are created at their first increment: one
//! exchange lost to `increase()` per new label set is negligible against their
//! volume (RUM-AREQ5). Every family is described even with no sample.

use std::collections::BTreeMap;
use std::sync::Mutex;

use ah_domain_types::{TokenUsage, TokenUsageSource};
use ah_llm_cost::{PriceTable, UsageBreakdown, UsageDialect};

use crate::admin::{MetricKind, PrometheusText, Sample};

/// The upstream an exchange went to, the `provider` label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UsageProvider {
    Anthropic,
    OpenAi,
    Gemini,
    Xai,
    Other,
}

impl UsageProvider {
    /// Every provider, the closed `provider` label set.
    pub const ALL: [Self; 5] = [
        Self::Anthropic,
        Self::OpenAi,
        Self::Gemini,
        Self::Xai,
        Self::Other,
    ];

    /// The provider serving `origin_host`: the host itself or any of its
    /// subdomains (`api.anthropic.com`, `chatgpt.com`,
    /// `cloudcode-pa.googleapis.com`, `api.x.ai`).
    pub fn of_host(origin_host: &str) -> Self {
        let host = origin_host.trim().trim_end_matches('.').to_ascii_lowercase();
        let host = host.split(':').next().unwrap_or_default();
        let under = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
        if under("anthropic.com") || under("claude.ai") {
            Self::Anthropic
        } else if under("openai.com") || under("chatgpt.com") {
            Self::OpenAi
        } else if under("googleapis.com") {
            Self::Gemini
        } else if under("x.ai") {
            Self::Xai
        } else {
            Self::Other
        }
    }

    /// The `provider` label value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAi => "openai",
            Self::Gemini => "gemini",
            Self::Xai => "xai",
            Self::Other => "other",
        }
    }

    /// The price table's section of this provider's models; `None` for a
    /// provider the table does not price, whose every model is `other`.
    pub fn price_section(self) -> Option<&'static str> {
        match self {
            Self::Anthropic => Some("anthropic"),
            Self::OpenAi => Some("openai"),
            Self::Gemini => Some("google"),
            Self::Xai | Self::Other => None,
        }
    }
}

/// The `model` label of every series whose model is outside the allow-list.
pub const OTHER_MODEL: &str = "other";

/// The `model` label of `model` served by `provider`: the price table row's
/// id when the table's section of `provider` prices it (a dated snapshot or
/// an alias names its row), else [`OTHER_MODEL`]. An id of another
/// provider's section is `other` too, which bounds each account's series by
/// its own provider's models (RUM-AREQ5).
pub fn model_label(provider: UsageProvider, model: &str) -> String {
    let (Some(section), Some(table)) = (provider.price_section(), PriceTable::builtin_shared())
    else {
        return OTHER_MODEL.to_string();
    };
    match table.find(model, None) {
        Some((prices, row)) if prices.id == section => row.id.clone(),
        _ => OTHER_MODEL.to_string(),
    }
}

/// The allow-listed `model` labels of `provider`, `other` included: the
/// label set a per-account family of that provider ranges over.
pub fn allowed_models(provider: UsageProvider) -> Vec<String> {
    let mut models: Vec<String> = provider
        .price_section()
        .zip(PriceTable::builtin_shared())
        .into_iter()
        .flat_map(|(section, table)| {
            table
                .providers
                .iter()
                .filter(move |prices| prices.id == section)
                .flat_map(|prices| prices.models.iter().map(|row| row.id.clone()))
        })
        .collect();
    models.sort();
    models.dedup();
    models.push(OTHER_MODEL.to_string());
    models
}

/// The model a request names: its body's `model`, or for Gemini the
/// `models/<id>:<method>` segment of its path. Empty when it names none.
fn requested_model(path: &str, request_body: &[u8]) -> String {
    let from_body = serde_json::from_slice::<serde_json::Value>(request_body)
        .ok()
        .and_then(|request| request.get("model")?.as_str().map(ToOwned::to_owned));
    from_body
        .or_else(|| {
            let (_, rest) = path.split_once("/models/")?;
            Some(rest.split([':', '/', '?']).next().unwrap_or_default().to_string())
        })
        .unwrap_or_default()
}

/// The normalized token types of RUM-AREQ1, the categories of
/// [`UsageBreakdown`] (disjoint: the five input types sum to the whole input).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TokenType {
    Input,
    CacheRead,
    CacheWrite5m,
    CacheWrite1h,
    CacheWrite,
    Output,
}

impl TokenType {
    /// Every type, the closed `type` label set.
    pub const ALL: [Self; 6] = [
        Self::Input,
        Self::CacheRead,
        Self::CacheWrite5m,
        Self::CacheWrite1h,
        Self::CacheWrite,
        Self::Output,
    ];

    /// The `type` label value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::CacheRead => "cache_read",
            Self::CacheWrite5m => "cache_write_5m",
            Self::CacheWrite1h => "cache_write_1h",
            Self::CacheWrite => "cache_write",
            Self::Output => "output",
        }
    }
}

/// Whether an exchange's usage figures cover it (RUM-AREQ2), the `usage`
/// label of `usage_exchanges_total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UsageCoverage {
    /// The response carried a usage object and its stream (if any) ended.
    Reported,
    /// A stream cut before its final usage event: the counts it carried are
    /// counted, an output estimated from its text is not.
    Estimated,
    /// A non-2xx answer, or a body with no usage object (or none readable).
    Absent,
}

impl UsageCoverage {
    /// Every state, the closed `usage` label set.
    pub const ALL: [Self; 3] = [Self::Reported, Self::Estimated, Self::Absent];

    /// The `usage` label value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reported => "reported",
            Self::Estimated => "estimated",
            Self::Absent => "absent",
        }
    }
}

/// The labels every usage series carries.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UsageSeries {
    /// The account's agent (`cli_arg` spelling).
    pub agent: String,
    pub provider: UsageProvider,
    /// The account name, as the `account_*` families write it.
    pub account: String,
    /// The allow-listed model, or `other` ([`model_label`]).
    pub model: String,
}

impl UsageSeries {
    fn labels(&self) -> Vec<(&'static str, String)> {
        vec![
            ("agent", self.agent.clone()),
            ("provider", self.provider.as_str().to_string()),
            ("account", self.account.clone()),
            ("model", self.model.clone()),
        ]
    }
}

/// One upstream response the proxy relayed or replayed.
#[derive(Debug, Clone, Copy)]
pub struct UsageExchange<'a> {
    /// The account's agent (`cli_arg` spelling).
    pub agent: &'a str,
    /// The account the attempt was sent on.
    pub account: &'a str,
    pub origin_host: &'a str,
    /// The request path, which names the dialect.
    pub path: &'a str,
    pub status: u16,
    pub request_body: &'a [u8],
    /// The response body, or its summary (head and end, where the usage is).
    pub response_body: &'a [u8],
}

/// What one exchange adds to the counters, read without any lock held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageObservation {
    pub series: UsageSeries,
    pub coverage: UsageCoverage,
    /// The reported count of each type the response carries; a type it does
    /// not carry is absent, never 0.
    pub tokens: Vec<(TokenType, u64)>,
    /// The reasoning tokens reported (a subset of `output`), where reported.
    pub reasoning: Option<u64>,
}

impl UsageObservation {
    /// Read `exchange`. Only wire-reported numbers are kept: for a stream cut
    /// before its final usage event the counts come from the usage pieces it
    /// carried ([`ah_llm_cost::response_usage`]), never from the estimate
    /// [`ah_llm_cost::live_usage::stream_usage`] adds to them; that function
    /// only says the stream was cut.
    pub fn of(exchange: &UsageExchange<'_>) -> Self {
        let provider = UsageProvider::of_host(exchange.origin_host);
        let series = UsageSeries {
            agent: exchange.agent.to_string(),
            provider,
            account: exchange.account.to_string(),
            model: model_label(
                provider,
                &requested_model(exchange.path, exchange.request_body),
            ),
        };
        let absent = Self {
            series: series.clone(),
            coverage: UsageCoverage::Absent,
            tokens: Vec::new(),
            reasoning: None,
        };
        if !(200..300).contains(&exchange.status) {
            return absent;
        }
        let Some(raw) = ah_llm_cost::response_usage(exchange.response_body) else {
            return absent;
        };
        let usage = ah_llm_cost::normalize_usage_as_reported(
            UsageDialect::from_path(exchange.path),
            &raw,
            TokenUsageSource::ProxyResponse,
        );
        let tokens = reported_tokens(&usage);
        if tokens.is_empty() {
            return absent;
        }
        let cut = ah_llm_cost::live_usage::stream_usage(exchange.response_body)
            .is_some_and(|(_, estimated)| estimated);
        Self {
            series,
            coverage: if cut {
                UsageCoverage::Estimated
            } else {
                UsageCoverage::Reported
            },
            tokens,
            reasoning: usage.output_reasoning_tokens.or(usage.output_thoughts_tokens),
        }
    }
}

/// The count of each type `usage` carries, from [`UsageBreakdown`]; a type
/// whose wire fields are all absent is left out.
fn reported_tokens(usage: &TokenUsage) -> Vec<(TokenType, u64)> {
    let breakdown = UsageBreakdown::from_usage(usage);
    let carried = UsageBreakdown::carried(usage);
    [
        (
            TokenType::Input,
            carried.uncached_input,
            breakdown.uncached_input,
        ),
        (
            TokenType::CacheRead,
            carried.cache_read,
            breakdown.cache_read,
        ),
        (
            TokenType::CacheWrite5m,
            carried.cache_write_5m,
            breakdown.cache_write_5m,
        ),
        (
            TokenType::CacheWrite1h,
            carried.cache_write_1h,
            breakdown.cache_write_1h,
        ),
        (
            TokenType::CacheWrite,
            carried.cache_write_default,
            breakdown.cache_write_default,
        ),
        (TokenType::Output, carried.output, breakdown.output),
    ]
    .into_iter()
    .filter(|(_, carried, _)| *carried)
    .map(|(kind, _, count)| (kind, count))
    .collect()
}

#[derive(Debug, Default)]
struct UsageCounts {
    tokens: BTreeMap<(UsageSeries, TokenType), u64>,
    reasoning: BTreeMap<UsageSeries, u64>,
    exchanges: BTreeMap<(UsageSeries, UsageCoverage), u64>,
}

/// The usage counters of one `serve-remote` process (RUM-AREQ1, RUM-AREQ2).
/// They never decrease, and restart at 0 with the proxy (RUM-INV2).
#[derive(Debug, Default)]
pub struct UsageCounters {
    inner: Mutex<UsageCounts>,
}

impl UsageCounters {
    fn counts(&self) -> std::sync::MutexGuard<'_, UsageCounts> {
        self.inner.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// Count one exchange.
    pub fn record(&self, exchange: &UsageExchange<'_>) {
        self.add(UsageObservation::of(exchange));
    }

    /// Add one read exchange to the counters.
    pub fn add(&self, observation: UsageObservation) {
        let mut counts = self.counts();
        for (kind, count) in observation.tokens {
            let total = counts.tokens.entry((observation.series.clone(), kind)).or_insert(0);
            *total = total.saturating_add(count);
        }
        if let Some(reasoning) = observation.reasoning {
            let total = counts.reasoning.entry(observation.series.clone()).or_insert(0);
            *total = total.saturating_add(reasoning);
        }
        let total = counts.exchanges.entry((observation.series, observation.coverage)).or_insert(0);
        *total = total.saturating_add(1);
    }

    /// The counters now, for the admin surface.
    pub fn snapshot(&self) -> UsageSnapshot {
        let counts = self.counts();
        UsageSnapshot {
            tokens: counts
                .tokens
                .iter()
                .map(|((series, kind), n)| (series.clone(), *kind, *n))
                .collect(),
            reasoning: counts.reasoning.iter().map(|(series, n)| (series.clone(), *n)).collect(),
            exchanges: counts
                .exchanges
                .iter()
                .map(|((series, coverage), n)| (series.clone(), *coverage, *n))
                .collect(),
        }
    }
}

/// A copy of [`UsageCounters`], in label order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageSnapshot {
    pub tokens: Vec<(UsageSeries, TokenType, u64)>,
    pub reasoning: Vec<(UsageSeries, u64)>,
    pub exchanges: Vec<(UsageSeries, UsageCoverage, u64)>,
}

/// Render the usage families (RUM-AREQ1, RUM-AREQ2), each described even with
/// no sample.
pub fn render_usage(text: &mut PrometheusText, snapshot: &UsageSnapshot) {
    text.family(
        "usage_tokens_total",
        MetricKind::Counter,
        "Tokens the provider reported for the exchanges relayed, by normalized type: input (neither read \
         from nor written to a cache), cache_read, cache_write_5m, cache_write_1h, cache_write (one \
         lifetime) and output (reasoning included). Only wire-reported numbers.",
        snapshot.tokens.iter().map(|(series, kind, count)| -> Sample<'_> {
            let mut labels = series.labels();
            labels.push(("type", kind.as_str().to_string()));
            (labels, *count as f64)
        }),
    );
    text.family(
        "usage_reasoning_tokens_total",
        MetricKind::Counter,
        "Reasoning tokens the provider reported, a subset of the output type of usage_tokens_total.",
        snapshot.reasoning.iter().map(|(series, count)| (series.labels(), *count as f64)),
    );
    text.family(
        "usage_exchanges_total",
        MetricKind::Counter,
        "Upstream responses relayed or replayed, by whether their usage was reported, estimated (a \
         stream cut before its final usage; only its reported counts are counted) or absent (a non-2xx \
         answer, or no usage object).",
        snapshot.exchanges.iter().map(|(series, coverage, count)| {
            let mut labels = series.labels();
            labels.push(("usage", coverage.as_str().to_string()));
            (labels, *count as f64)
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_of_host_matches_the_domain_not_a_substring() {
        assert_eq!(
            UsageProvider::of_host("api.anthropic.com"),
            UsageProvider::Anthropic
        );
        assert_eq!(
            UsageProvider::of_host("chatgpt.com:443"),
            UsageProvider::OpenAi
        );
        assert_eq!(
            UsageProvider::of_host("cloudcode-pa.googleapis.com"),
            UsageProvider::Gemini
        );
        assert_eq!(UsageProvider::of_host("api.x.ai"), UsageProvider::Xai);
        assert_eq!(
            UsageProvider::of_host("anthropic.com.example"),
            UsageProvider::Other
        );
    }

    #[test]
    fn model_label_is_the_row_of_the_providers_own_section() {
        assert_eq!(
            model_label(UsageProvider::Anthropic, "claude-sonnet-4-5-20250929"),
            "claude-sonnet-4-5"
        );
        assert_eq!(model_label(UsageProvider::Anthropic, "gpt-5"), OTHER_MODEL);
        assert_eq!(model_label(UsageProvider::OpenAi, "gpt-5"), "gpt-5");
        assert_eq!(model_label(UsageProvider::Xai, "gpt-5"), OTHER_MODEL);
        assert_eq!(
            model_label(UsageProvider::Gemini, "not-a-model"),
            OTHER_MODEL
        );
    }

    #[test]
    fn allowed_models_are_the_section_and_other() {
        let anthropic = allowed_models(UsageProvider::Anthropic);
        assert_eq!(anthropic.last().map(String::as_str), Some(OTHER_MODEL));
        assert!(
            anthropic
                .iter()
                .all(|model| model == OTHER_MODEL || model.starts_with("claude"))
        );
        assert!(anthropic.len() > 2);
        assert_eq!(
            allowed_models(UsageProvider::Other),
            vec![OTHER_MODEL.to_string()]
        );
    }

    #[test]
    fn requested_model_reads_the_body_then_a_gemini_path() {
        assert_eq!(
            requested_model("/v1/messages", br#"{"model":"claude-x"}"#),
            "claude-x"
        );
        assert_eq!(
            requested_model("/v1beta/models/gemini-2.5-pro:streamGenerateContent", b"{}"),
            "gemini-2.5-pro"
        );
        assert_eq!(requested_model("/v1/messages", b"not json"), "");
    }
}
