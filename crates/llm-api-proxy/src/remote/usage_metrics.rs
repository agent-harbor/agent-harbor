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
//! volume (RUM-AREQ5). The rare series, `usage_unpriced_exchanges_total` and
//! the `source="provider_reported"` dollars, are exported at 0 for every
//! account the proxy serves and every allow-listed model of its provider
//! ([`UsageCounters::seed_accounts`]), because `increase()` never sees a
//! series' first sample and a rare counter could lose all it counted. Every
//! family is described even with no sample.
//!
//! # Dollars (RUM-AREQ3)
//!
//! Each priced exchange adds its API-equivalent list price, computed by
//! [`ah_llm_cost::session_cost::api_equivalent_cost`], the function the
//! session viewer's `request_cost` uses, with the builtin price table and the
//! UTC day of the response. An exchange with usage that cannot be priced is
//! counted apart and adds no dollar. The dollars are never a subscription or
//! plan-worth figure, and no series carries both tokens and dollars.
//!
//! # Unpriced models in the log (spec § Design: unpriced models in the log)
//!
//! The unpriced counter's `model` is `other` for a name the table lacks, so
//! the first unpriced exchange of each model name is also logged once
//! (`llm_proxy_model_unpriced`) with the name, bounded by
//! [`bounded_model_name`], and the provider. At most
//! [`MAX_UNPRICED_MODELS_LOGGED`] names are logged per process, then one
//! `llm_proxy_unpriced_models_capped`; a client cannot grow the set or the
//! log beyond that.
//!
//! # Tokens per account (`account_tokens_total`, M6c)
//!
//! `ah_llm_proxy_account_tokens_total{agent,account,plan,direction}` counts
//! the tokens of each request the proxy served, once per request, from its
//! usage record (the remote proxy's `LlmRequest` event, LRC-AREQ1): the
//! figures the plan-cost oracle prices, under the account the record names
//! (the one its last attempt was sent on). `direction` is the window meter's
//! token kind (`ah_account_limits::meter_weights::TokenKind`: `input`,
//! `output`, `cache_read`, `cache_creation`, every cache lifetime together).
//! `plan` is the priced plan the account's recorded plan tier maps to
//! (`ah_llm_cost::plan_priors::plan_for`, the mapping the plan-worth listing
//! uses: `claude-max`, `chatgpt-plus`, …), or [`UNMAPPED_PLAN`] for a tier
//! that maps to none or an account with no tier, so the label's values are a
//! closed set and no raw tier string reaches a label. The plans are resolved
//! from this host's registry when the proxy starts and again at each scrape
//! ([`UsageCounters::set_plans`]); a request is counted under the plan its
//! account had then, and an account whose credential could not be read keeps
//! the plan it had. The plan is a
//! function of the account, so an account has four series, and four more
//! only for a plan it changed to while the proxy ran (the new plan's start
//! at 0; the old ones keep their last value). It is counted where the record
//! is made ([`UsageCounters::record_served`]), not where it is posted, so a
//! record the hub is sent again is not counted again, and a fault the proxy
//! replayed is not a request of its own. Its consumer is the fit of the
//! meter's weight per token kind under each hypothesis
//! (`specs/Credentials-Management.md` § Plan cost, "Mix rescale"): the
//! per-account series serve the hypotheses with a scale or weights per
//! account, the `plan` label those that share them by plan. Every account
//! the proxy serves has its four series at 0 from the first scrape, so
//! `increase()` sees an account's first request.

use std::collections::BTreeMap;
use std::sync::Mutex;

use ah_account_limits::meter_weights::TokenKind;
use ah_domain_types::{AgentSoftware, TokenUsage, TokenUsageSource};
use ah_llm_cost::session_cost::ApiCostSource;
use ah_llm_cost::{PriceTable, UsageBreakdown, UsageDialect};
use chrono::NaiveDate;

use crate::admin::{MetricKind, PrometheusText, Sample};

/// The `plan` of `account_tokens_total` for an account whose recorded plan
/// tier maps to no priced plan, or that has none.
pub const UNMAPPED_PLAN: &str = "unmapped";

/// The `plan` label of an account of `limit_provider` (`anthropic`,
/// `openai-chatgpt`, …) whose recorded plan tier is `plan_tier`: the priced
/// plan [`ah_llm_cost::plan_priors::plan_for`] maps it to, else
/// [`UNMAPPED_PLAN`].
pub fn plan_label(limit_provider: &str, plan_tier: Option<&str>) -> &'static str {
    plan_tier
        .and_then(|tier| ah_llm_cost::plan_priors::plan_for(limit_provider, tier))
        .map_or(UNMAPPED_PLAN, |choice| choice.plan)
}

/// One served account's plan as this host records it, the input of
/// [`UsageCounters::set_plans`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountPlanTier {
    pub agent: AgentSoftware,
    pub account: String,
    /// Who enforces its limits (`ah_account_limits::LimitProvider::as_str`).
    pub limit_provider: String,
    /// Its recorded plan tier (`ah_credentials::account_limits::account_plan_tier`).
    pub plan_tier: Option<String>,
}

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

    /// The provider an account of `agent` is served by, for the zero-born
    /// rare series; `None` for an agent that speaks to more than one provider
    /// (its series are created at its first exchange).
    pub fn of_agent(agent: AgentSoftware) -> Option<Self> {
        match agent {
            AgentSoftware::Claude => Some(Self::Anthropic),
            AgentSoftware::Codex => Some(Self::OpenAi),
            AgentSoftware::Gemini | AgentSoftware::AntiGravity | AgentSoftware::Antigravity => {
                Some(Self::Gemini)
            }
            AgentSoftware::Grok => Some(Self::Xai),
            _ => None,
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

/// The most characters of a model name kept for the unpriced-model log
/// (spec § Unpriced models in the log); a longer name keeps these and ends in `...`.
pub const MAX_UNPRICED_MODEL_NAME_CHARS: usize = 128;

/// The most distinct unpriced model names one process logs (spec § Unpriced models in the log).
pub const MAX_UNPRICED_MODELS_LOGGED: usize = 32;

/// `model` as the unpriced-model log may hold it: every character outside
/// printable ASCII (a control character, a line break, any non-ASCII) is
/// `?`, so the name cannot forge or break a log line, and only its first
/// [`MAX_UNPRICED_MODEL_NAME_CHARS`] characters are kept.
pub fn bounded_model_name(model: &str) -> String {
    let mut chars = model.chars();
    let mut bounded: String = chars
        .by_ref()
        .take(MAX_UNPRICED_MODEL_NAME_CHARS)
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '?'
            }
        })
        .collect();
    if chars.next().is_some() {
        bounded.push_str("...");
    }
    bounded
}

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

/// Where an exchange's dollars come from, the `source` label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CostSource {
    /// The provider's own `usage.cost`, verbatim.
    ProviderReported,
    /// The builtin price table times the reported usage.
    PriceTable,
}

impl CostSource {
    /// Every source, the closed `source` label set.
    pub const ALL: [Self; 2] = [Self::ProviderReported, Self::PriceTable];

    /// The `source` label value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProviderReported => "provider_reported",
            Self::PriceTable => "price_table",
        }
    }
}

/// The list price of one exchange (RUM-AREQ3).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ExchangePrice {
    /// No usage was counted, so there is nothing to price.
    NoUsage,
    /// Priced at `usd`.
    Priced { usd: f64, source: CostSource },
    /// Usage the price table cannot price (a model it does not have).
    Unpriced,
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
#[derive(Debug, Clone, PartialEq)]
pub struct UsageObservation {
    pub series: UsageSeries,
    pub coverage: UsageCoverage,
    /// The reported count of each type the response carries; a type it does
    /// not carry is absent, never 0.
    pub tokens: Vec<(TokenType, u64)>,
    /// The reasoning tokens reported (a subset of `output`), where reported.
    pub reasoning: Option<u64>,
    pub price: ExchangePrice,
    /// For an unpriced exchange, the requested model's name, bounded
    /// ([`bounded_model_name`]), for the once-per-name log (spec § Unpriced models in the log).
    pub unpriced_model: Option<String>,
}

impl UsageObservation {
    /// Read `exchange`. Only wire-reported numbers are kept: for a stream cut
    /// before its final usage event the counts come from the usage pieces it
    /// carried ([`ah_llm_cost::response_usage`]), never from the estimate
    /// [`ah_llm_cost::live_usage::stream_usage`] adds to them; that function
    /// only says the stream was cut.
    ///
    /// `day` is the UTC day of the response, the price table's billing day.
    pub fn of(exchange: &UsageExchange<'_>, day: NaiveDate) -> Self {
        let provider = UsageProvider::of_host(exchange.origin_host);
        let model = requested_model(exchange.path, exchange.request_body);
        let series = UsageSeries {
            agent: exchange.agent.to_string(),
            provider,
            account: exchange.account.to_string(),
            model: model_label(provider, &model),
        };
        let absent = Self {
            series: series.clone(),
            coverage: UsageCoverage::Absent,
            tokens: Vec::new(),
            reasoning: None,
            price: ExchangePrice::NoUsage,
            unpriced_model: None,
        };
        if !(200..300).contains(&exchange.status) {
            return absent;
        }
        let Some(raw) = ah_llm_cost::response_usage(exchange.response_body) else {
            return absent;
        };
        let dialect = UsageDialect::from_path(exchange.path);
        let usage = ah_llm_cost::normalize_usage_as_reported(
            dialect,
            &raw,
            TokenUsageSource::ProxyResponse,
        );
        let tokens = reported_tokens(&usage);
        if tokens.is_empty() {
            return absent;
        }
        // `stream_usage` knows Anthropic's stream; a Gemini answer says it
        // ended by a candidate's `finishReason` in its last chunk.
        let cut = ah_llm_cost::live_usage::stream_usage(exchange.response_body)
            .is_some_and(|(_, estimated)| estimated)
            || (dialect == UsageDialect::GeminiGenerateContent
                && gemini_answer_cut(exchange.response_body));
        let price = price_of(&model, &usage, day);
        Self {
            series,
            coverage: if cut {
                UsageCoverage::Estimated
            } else {
                UsageCoverage::Reported
            },
            tokens,
            reasoning: usage.output_reasoning_tokens.or(usage.output_thoughts_tokens),
            unpriced_model: matches!(price, ExchangePrice::Unpriced)
                .then(|| bounded_model_name(&model)),
            price,
        }
    }
}

/// Whether a Gemini answer (a document, a JSON array of chunks, or an SSE
/// stream of them, each possibly in the Cloud Code `response` envelope) was
/// cut before its end: its last chunk has no candidate with a `finishReason`
/// (<https://ai.google.dev/api/generate-content#v1beta.GenerateContentResponse>),
/// and it is not a prompt the API blocked (`promptFeedback.blockReason`,
/// which ends the answer with no candidate).
fn gemini_answer_cut(body: &[u8]) -> bool {
    let chunks: Vec<serde_json::Value> = match ah_llm_cost::read_json::<serde_json::Value>(body) {
        Ok(serde_json::Value::Array(items)) => items,
        Ok(document) => vec![document],
        Err(_) => String::from_utf8_lossy(body)
            .lines()
            .filter_map(|line| line.trim_start().strip_prefix("data:"))
            .map(str::trim)
            .filter(|data| !data.is_empty() && *data != "[DONE]")
            .filter_map(|data| ah_llm_cost::read_json(data.as_bytes()).ok())
            .collect(),
    };
    let Some(last) = chunks.last() else {
        return false;
    };
    let last = last.get("response").unwrap_or(last);
    if last.pointer("/promptFeedback/blockReason").is_some() {
        return false;
    }
    !last
        .get("candidates")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|candidates| {
            candidates.iter().any(|candidate| candidate.get("finishReason").is_some())
        })
}

/// The list price of `usage` reported for `model` on `day`, by the session
/// viewer's own computation; unpriced without a builtin table.
fn price_of(model: &str, usage: &TokenUsage, day: NaiveDate) -> ExchangePrice {
    let Some(table) = PriceTable::builtin_shared() else {
        return ExchangePrice::Unpriced;
    };
    match ah_llm_cost::session_cost::api_equivalent_cost(model, usage, Some(day), table) {
        (Some(usd), _, source) => ExchangePrice::Priced {
            usd,
            source: match source {
                ApiCostSource::ProviderReported => CostSource::ProviderReported,
                ApiCostSource::PriceTable => CostSource::PriceTable,
            },
        },
        (None, _, _) => ExchangePrice::Unpriced,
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
    dollars: BTreeMap<(UsageSeries, CostSource), f64>,
    unpriced: BTreeMap<UsageSeries, u64>,
    /// The latest rate-limit reading of each (agent, account, resource).
    ratelimits: BTreeMap<(String, String, RateLimitResource), RateLimitReading>,
    /// The (agent, provider, account) whose rare series exist at 0 for every
    /// allow-listed model; a seeded key is never taken back.
    seeded: std::collections::BTreeSet<(String, UsageProvider, String)>,
    /// The tokens of the served requests by (agent, account, plan, kind):
    /// `account_tokens_total`.
    account_tokens: BTreeMap<(String, String, &'static str, TokenKind), u64>,
    /// The `plan` label of each (agent, account), as last resolved.
    plans: BTreeMap<(String, String), &'static str>,
    /// The bounded unpriced model names already logged (spec § Unpriced models in the log), at most
    /// [`MAX_UNPRICED_MODELS_LOGGED`].
    unpriced_logged: std::collections::BTreeSet<String>,
    /// Whether the cap's one event was logged; no name is logged after it.
    unpriced_capped: bool,
}

/// What one unpriced exchange logs, decided under the lock and logged after
/// it is released (spec § Unpriced models in the log).
enum UnpricedLog {
    Name(String),
    Capped,
}

impl UsageCounts {
    /// Whether the unpriced exchange of `model` (bounded) is the first of its
    /// name: a new name is remembered while fewer than the cap are, and the
    /// first new name past the cap logs the cap once.
    fn unpriced_log(&mut self, model: &str) -> Option<UnpricedLog> {
        if self.unpriced_capped || self.unpriced_logged.contains(model) {
            return None;
        }
        if self.unpriced_logged.len() >= MAX_UNPRICED_MODELS_LOGGED {
            self.unpriced_capped = true;
            return Some(UnpricedLog::Capped);
        }
        self.unpriced_logged.insert(model.to_string());
        Some(UnpricedLog::Name(model.to_string()))
    }
}

impl UsageCounts {
    /// The `plan` label `agent`'s `account` is counted under now.
    fn plan_of(&self, agent: &str, account: &str) -> &'static str {
        self.plans
            .get(&(agent.to_string(), account.to_string()))
            .copied()
            .unwrap_or(UNMAPPED_PLAN)
    }

    /// Create the four `account_tokens_total` series of `agent`'s
    /// `account` under its plan at 0, where they do not exist yet.
    fn seed_account_tokens(&mut self, agent: &str, account: &str) {
        if agent.is_empty() || account.is_empty() {
            return;
        }
        let plan = self.plan_of(agent, account);
        for kind in TokenKind::ALL {
            self.account_tokens
                .entry((agent.to_string(), account.to_string(), plan, kind))
                .or_insert(0);
        }
    }

    /// Create the rare series of `agent`'s `account` on `provider` at 0, for
    /// every allow-listed model of the provider and `other`, once.
    fn seed(&mut self, agent: &str, provider: UsageProvider, account: &str) {
        if agent.is_empty()
            || account.is_empty()
            || !self.seeded.insert((agent.to_string(), provider, account.to_string()))
        {
            return;
        }
        for model in allowed_models(provider) {
            let series = UsageSeries {
                agent: agent.to_string(),
                provider,
                account: account.to_string(),
                model,
            };
            self.unpriced.entry(series.clone()).or_insert(0);
            self.dollars.entry((series, CostSource::ProviderReported)).or_insert(0.0);
        }
    }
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
        self.record_on(exchange, chrono::Utc::now().date_naive());
    }

    /// Count one exchange answered on `day` (UTC), the price table's billing
    /// day: [`Self::record`] with the day given, for a test that crosses a
    /// price's `valid_until`.
    pub fn record_on(&self, exchange: &UsageExchange<'_>, day: NaiveDate) {
        self.add(UsageObservation::of(exchange, day));
    }

    /// Export the rare series of `accounts` at 0 from now on, each under the
    /// provider its agent is served by ([`UsageProvider::of_agent`]); an
    /// agent of several providers is seeded at its first exchange instead.
    pub fn seed_accounts(&self, accounts: impl IntoIterator<Item = (AgentSoftware, String)>) {
        let mut counts = self.counts();
        for (agent, account) in accounts {
            counts.seed_account_tokens(agent.cli_arg(), &account);
            if let Some(provider) = UsageProvider::of_agent(agent) {
                counts.seed(agent.cli_arg(), provider, &account);
            }
        }
    }

    /// Take each served account's plan, as this host records it now, for the
    /// `plan` label of `account_tokens_total`, and create its four series
    /// under that plan at 0. An account not listed keeps the plan it had (its
    /// tier could not be read this time), and one never listed is counted as
    /// [`UNMAPPED_PLAN`].
    pub fn set_plans(&self, plans: impl IntoIterator<Item = AccountPlanTier>) {
        let mut counts = self.counts();
        for plan in plans {
            let agent = plan.agent.cli_arg();
            if plan.account.is_empty() {
                continue;
            }
            let label = plan_label(&plan.limit_provider, plan.plan_tier.as_deref());
            counts.plans.insert((agent.to_string(), plan.account.clone()), label);
            counts.seed_account_tokens(agent, &plan.account);
        }
    }

    /// Keep the rate-limit readings of one response of `agent`'s `account`
    /// (RUM-AREQ4); a response without the API-key headers changes nothing.
    pub fn observe_rate_limits(
        &self,
        agent: &str,
        account: &str,
        headers: &[(String, String)],
        now: chrono::DateTime<chrono::Utc>,
    ) {
        let readings = rate_limit_readings(headers, now);
        if readings.is_empty() {
            return;
        }
        let mut counts = self.counts();
        for (resource, reading) in readings {
            // The latest response's reading replaces the resource's whole
            // reading, so the three gauges always come from one response.
            counts
                .ratelimits
                .insert((agent.to_string(), account.to_string(), resource), reading);
        }
    }

    /// Count the tokens of one request the proxy served, from its usage
    /// record (`account_tokens_total`): once per request, under the account
    /// the record names. A record with no usage counts nothing.
    pub fn record_served(&self, agent: &str, account: &str, usage: Option<&TokenUsage>) {
        let Some(usage) = usage else {
            return;
        };
        if agent.is_empty() || account.is_empty() {
            return;
        }
        let tokens = UsageBreakdown::from_usage(usage);
        let mut counts = self.counts();
        counts.seed_account_tokens(agent, account);
        let plan = counts.plan_of(agent, account);
        for (kind, count) in [
            (TokenKind::Input, tokens.uncached_input),
            (TokenKind::Output, tokens.output),
            (TokenKind::CacheRead, tokens.cache_read),
            (TokenKind::CacheCreation, tokens.cache_write()),
        ] {
            let total = counts
                .account_tokens
                .entry((agent.to_string(), account.to_string(), plan, kind))
                .or_insert(0);
            *total = total.saturating_add(count);
        }
    }

    /// Add one read exchange to the counters.
    pub fn add(&self, observation: UsageObservation) {
        let provider = observation.series.provider;
        let unpriced_log = self.count(observation);
        // Logged with the counters' lock released.
        match unpriced_log {
            Some(UnpricedLog::Name(model)) => {
                crate::log_events::log_model_unpriced(&model, provider.as_str());
            }
            Some(UnpricedLog::Capped) => {
                crate::log_events::log_unpriced_models_capped(MAX_UNPRICED_MODELS_LOGGED);
            }
            None => {}
        }
    }

    /// Add `observation` under the lock; what its unpriced exchange logs.
    fn count(&self, observation: UsageObservation) -> Option<UnpricedLog> {
        let mut counts = self.counts();
        let mut unpriced_log = None;
        // A pair first seen now gets its rare series at 0 too, so the next
        // unpriced exchange of another of its models is not lost.
        counts.seed(
            &observation.series.agent,
            observation.series.provider,
            &observation.series.account,
        );
        match observation.price {
            ExchangePrice::NoUsage => {}
            ExchangePrice::Priced { usd, source } => {
                // A counter never decreases (RUM-INV2) and never becomes
                // infinite: a sum that would leave the finite range is not
                // added (a provider's `usage.cost` is any finite figure).
                let total =
                    counts.dollars.entry((observation.series.clone(), source)).or_insert(0.0);
                let next = *total + usd;
                if next.is_finite() {
                    *total = next;
                }
            }
            ExchangePrice::Unpriced => {
                let total = counts.unpriced.entry(observation.series.clone()).or_insert(0);
                *total = total.saturating_add(1);
                if let Some(model) = observation.unpriced_model.as_deref() {
                    unpriced_log = counts.unpriced_log(model);
                }
            }
        }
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
        unpriced_log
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
            dollars: counts
                .dollars
                .iter()
                .map(|((series, source), usd)| (series.clone(), *source, *usd))
                .collect(),
            unpriced: counts.unpriced.iter().map(|(series, n)| (series.clone(), *n)).collect(),
            account_tokens: counts
                .account_tokens
                .iter()
                .map(|((agent, account, plan, kind), n)| {
                    (agent.clone(), account.clone(), *plan, *kind, *n)
                })
                .collect(),
            ratelimits: counts
                .ratelimits
                .iter()
                .map(|((agent, account, resource), reading)| {
                    (agent.clone(), account.clone(), *resource, *reading)
                })
                .collect(),
        }
    }
}

/// A copy of [`UsageCounters`], in label order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageSnapshot {
    pub tokens: Vec<(UsageSeries, TokenType, u64)>,
    pub reasoning: Vec<(UsageSeries, u64)>,
    pub exchanges: Vec<(UsageSeries, UsageCoverage, u64)>,
    pub dollars: Vec<(UsageSeries, CostSource, f64)>,
    pub unpriced: Vec<(UsageSeries, u64)>,
    /// (agent, account, plan, kind) and the tokens of the served requests.
    pub account_tokens: Vec<(String, String, &'static str, TokenKind, u64)>,
    /// (agent, account, resource) and its latest reading (RUM-AREQ4).
    pub ratelimits: Vec<(String, String, RateLimitResource, RateLimitReading)>,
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
    text.family(
        "usage_list_price_cost_usd_total",
        MetricKind::Counter,
        "API-equivalent list price of the exchanges relayed, USD: the provider's own usage.cost \
         (provider_reported) or the builtin price table (price_table), as the session viewer \
         computes it. Never a subscription or plan-worth figure.",
        snapshot.dollars.iter().map(|(series, source, usd)| {
            let mut labels = series.labels();
            labels.push(("source", source.as_str().to_string()));
            (labels, *usd)
        }),
    );
    text.family(
        "usage_unpriced_exchanges_total",
        MetricKind::Counter,
        "Exchanges with usage that no price could be found for (a model the price table does not \
         have); they add nothing to usage_list_price_cost_usd_total.",
        snapshot.unpriced.iter().map(|(series, count)| (series.labels(), *count as f64)),
    );
    text.family(
        "account_tokens_total",
        MetricKind::Counter,
        "Tokens of the requests served on the account, counted once per request from its usage \
         record, by the window meter's kind: input (neither read from nor written to a cache), \
         output, cache_read and cache_creation (every cache lifetime); plan is the priced plan \
         the account's plan tier maps to, or unmapped.",
        snapshot
            .account_tokens
            .iter()
            .map(|(agent, account, plan, kind, count)| -> Sample<'_> {
                (
                    vec![
                        ("agent", agent.clone()),
                        ("account", account.clone()),
                        ("plan", plan.to_string()),
                        ("direction", kind.as_str().to_string()),
                    ],
                    *count as f64,
                )
            }),
    );
    // RUM-AREQ4: the headroom an API-key account's provider reports. Labels
    // agent, account, resource; empty on a fleet of subscription accounts.
    let gauge = |field: fn(&RateLimitReading) -> Option<f64>| {
        snapshot
            .ratelimits
            .iter()
            .filter_map(move |(agent, account, resource, reading)| {
                let value = field(reading)?;
                Some((
                    vec![
                        ("agent", agent.clone()),
                        ("account", account.clone()),
                        ("resource", resource.as_str().to_string()),
                    ],
                    value,
                ))
            })
    };
    text.family(
        "account_ratelimit_limit",
        MetricKind::Gauge,
        "The rate limit an API-key account's provider reports per resource (requests, tokens, \
         input_tokens, output_tokens), from its latest response.",
        gauge(|reading| reading.limit),
    );
    text.family(
        "account_ratelimit_remaining",
        MetricKind::Gauge,
        "What remains of that rate limit, from the account's latest response.",
        gauge(|reading| reading.remaining),
    );
    text.family(
        "account_ratelimit_reset_timestamp_seconds",
        MetricKind::Gauge,
        "When that rate limit resets, Unix seconds (an RFC 3339 reset as given, a duration from the \
         response's arrival).",
        gauge(|reading| reading.reset_timestamp_seconds),
    );
}

// --- Rate-limit headroom (RUM-AREQ4) ---

/// A resource an API-key account's rate limit counts, the `resource` label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RateLimitResource {
    Requests,
    Tokens,
    InputTokens,
    OutputTokens,
}

impl RateLimitResource {
    /// Every resource, the closed `resource` label set.
    pub const ALL: [Self; 4] = [
        Self::Requests,
        Self::Tokens,
        Self::InputTokens,
        Self::OutputTokens,
    ];

    /// The `resource` label value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Requests => "requests",
            Self::Tokens => "tokens",
            Self::InputTokens => "input_tokens",
            Self::OutputTokens => "output_tokens",
        }
    }

    /// The resource's word in a header name (`input-tokens`).
    fn header_word(self) -> &'static str {
        match self {
            Self::Requests => "requests",
            Self::Tokens => "tokens",
            Self::InputTokens => "input-tokens",
            Self::OutputTokens => "output-tokens",
        }
    }
}

/// One resource's reading from the latest response that carried any of its
/// headers; a field that response did not carry is not exported.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RateLimitReading {
    pub limit: Option<f64>,
    pub remaining: Option<f64>,
    /// When the limit resets, Unix seconds.
    pub reset_timestamp_seconds: Option<f64>,
}

/// The rate-limit readings of one response's headers, per resource:
/// Anthropic's API-key `anthropic-ratelimit-<resource>-{limit,remaining,reset}`
/// (<https://docs.anthropic.com/en/api/rate-limits#response-headers>, reset in
/// RFC 3339) and OpenAI's `x-ratelimit-{limit,remaining,reset}-<resource>`
/// (<https://platform.openai.com/docs/guides/rate-limits#rate-limits-in-headers>,
/// reset as a duration such as `6m0s`, read from `now`). A subscription's
/// `anthropic-ratelimit-unified-*` windows are not these headers and set
/// nothing. A value that does not parse is ignored.
pub fn rate_limit_readings(
    headers: &[(String, String)],
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<(RateLimitResource, RateLimitReading)> {
    let value = |name: &str| {
        headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
    };
    let number = |name: &str| {
        value(name).and_then(|text| text.parse::<f64>().ok()).filter(|n| n.is_finite())
    };
    RateLimitResource::ALL
        .into_iter()
        .filter_map(|resource| {
            let word = resource.header_word();
            let anthropic = |field: &str| format!("anthropic-ratelimit-{word}-{field}");
            let openai = |field: &str| format!("x-ratelimit-{field}-{word}");
            let reading = RateLimitReading {
                limit: number(&anthropic("limit")).or_else(|| number(&openai("limit"))),
                remaining: number(&anthropic("remaining")).or_else(|| number(&openai("remaining"))),
                reset_timestamp_seconds: value(&anthropic("reset"))
                    .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
                    .map(|reset| reset.timestamp() as f64)
                    .or_else(|| {
                        value(&openai("reset"))
                            .and_then(parse_duration_secs)
                            .map(|secs| now.timestamp_millis() as f64 / 1000.0 + secs)
                    }),
            };
            (reading != RateLimitReading::default()).then_some((resource, reading))
        })
        .collect()
}

/// A Go-style duration (`1s`, `6m0s`, `1h2m3.5s`, `120ms`), in seconds;
/// `None` for anything else.
fn parse_duration_secs(text: &str) -> Option<f64> {
    let mut rest = text.trim();
    if rest.is_empty() {
        return None;
    }
    let mut total = 0.0;
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len());
        let amount: f64 = rest[..digits].parse().ok()?;
        rest = &rest[digits..];
        let (scale, unit_len) = [
            ("ms", 1e-3),
            ("us", 1e-6),
            ("µs", 1e-6),
            ("ns", 1e-9),
            ("h", 3600.0),
            ("m", 60.0),
            ("s", 1.0),
        ]
        .into_iter()
        .find(|(unit, _)| rest.starts_with(unit))
        .map(|(unit, scale)| (scale, unit.len()))?;
        total += amount * scale;
        rest = &rest[unit_len..];
    }
    total.is_finite().then_some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_parse_as_go_writes_them() {
        assert_eq!(parse_duration_secs("1s"), Some(1.0));
        assert_eq!(parse_duration_secs("6m0s"), Some(360.0));
        assert_eq!(parse_duration_secs("1h2m3.5s"), Some(3723.5));
        assert_eq!(parse_duration_secs("120ms"), Some(0.12));
        assert_eq!(parse_duration_secs("soon"), None);
        assert_eq!(parse_duration_secs("5"), None);
    }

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

    /// The last chunk ends the answer also when it holds a value nested past
    /// the parser's limit.
    #[test]
    fn a_deeply_nested_last_chunk_ends_a_gemini_answer() {
        let deep = format!("{}{}", "[".repeat(300), "]".repeat(300));
        let first = r#"{"candidates":[{"content":{}}]}"#;
        let last = format!(r#"{{"candidates":[{{"finishReason":"STOP","deep":{deep}}}]}}"#);
        assert!(gemini_answer_cut(format!("data: {first}\n\n").as_bytes()));
        for body in [
            format!("data: {first}\n\ndata: {last}\n\n"),
            format!("[{first},{last}]"),
        ] {
            assert!(!gemini_answer_cut(body.as_bytes()), "{body}");
        }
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
