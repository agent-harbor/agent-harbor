// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The versioned price table and per-request cost.
//!
//! The data lives in `data/price-table.toml` (compiled in with
//! [`PriceTable::builtin`]); its header documents the format and every row's
//! source. A deployment may load a newer table from a file with
//! [`PriceTable::from_toml_str`].

use std::collections::BTreeMap;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::raw_usage::PricedMember;
use crate::usage::UsageBreakdown;

/// The table shipped with this build.
pub const BUILTIN_PRICE_TABLE: &str = include_str!("../data/price-table.toml");

/// The only `schema_version` this code reads.
pub const PRICE_TABLE_SCHEMA_VERSION: u32 = 1;

/// Errors loading a price table.
#[derive(Debug, thiserror::Error)]
pub enum PriceTableError {
    #[error("price table is not valid TOML: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("price table schema_version {found} is not supported (expected {expected})")]
    Schema { found: u32, expected: u32 },
    #[error("price table row {provider}/{model} is invalid: {reason}")]
    InvalidRow {
        provider: String,
        model: String,
        reason: String,
    },
}

/// Long-context replacement rates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LongContextRates {
    pub threshold_tokens: u64,
    pub input: f64,
    pub output: f64,
}

/// A model's fast-mode base rates, USD per million tokens. Fast mode replaces
/// the model's base rates for the whole prompt (no long-context tier
/// applies), and the row's prompt-caching multipliers apply on top of them
/// (Anthropic's "Fast mode pricing").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FastRates {
    pub input: f64,
    pub output: f64,
}

/// One model's prices, USD per million tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelPrice {
    pub id: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub input: f64,
    pub output: f64,
    #[serde(default)]
    pub cache_read_multiplier: Option<f64>,
    #[serde(default)]
    pub cache_write_multipliers: Option<BTreeMap<String, f64>>,
    #[serde(default)]
    pub long_context: Option<LongContextRates>,
    /// The longest prompt (every input token, cached or not) this row prices.
    /// Set where the provider publishes a price only for prompts up to a
    /// length (OpenAI's "<272K context length" rows) and its rate beyond that
    /// is not in the table: a longer request is unpriced rather than billed at
    /// the short-prompt rate.
    #[serde(default)]
    pub max_prompt_tokens: Option<u64>,
    /// Last day this row applies (inclusive).
    #[serde(default)]
    pub valid_until: Option<NaiveDate>,
    /// The model's context window in tokens, the measure of its context
    /// occupancy (`specs/LLM-Request-Capture.md` LRC-AREQ3); `None` where the
    /// provider block cites no source for it ([`crate::occupancy`] then uses
    /// its default).
    #[serde(default)]
    pub context_window: Option<u64>,
    /// Fast-mode rates, where the provider prices the model's fast mode
    /// (a response whose usage reports `speed = "fast"`). A fast request of
    /// a model without them is priced at its standard rates, as Claude
    /// Code's pricer does (`specs/LLM-Request-Capture.md` § Pricing parity).
    #[serde(default)]
    pub fast: Option<FastRates>,
}

/// One provider's rows and default multipliers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderPrices {
    pub id: String,
    pub source: String,
    pub retrieved: NaiveDate,
    /// How the rows were checked. The built-in table holds only `"table"`
    /// providers: every row checked against the provider's own pricing table.
    pub verified: String,
    pub cache_read_multiplier: f64,
    pub cache_write_multipliers: BTreeMap<String, f64>,
    /// USD per server-side web search (Anthropic's `server_tool_use
    /// .web_search_requests`), billed on top of the tokens; `None` where the
    /// table does not price the provider's searches.
    #[serde(default)]
    pub web_search_usd_per_request: Option<f64>,
    /// Multipliers on every token category by the response's
    /// `inference_geo` (Anthropic's data-residency pricing: `us` 1.1x). A
    /// geography not listed costs the standard rates.
    #[serde(default)]
    pub inference_geo_multipliers: BTreeMap<String, f64>,
    #[serde(default, rename = "model")]
    pub models: Vec<ModelPrice>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

/// A whole versioned price table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PriceTable {
    pub schema_version: u32,
    pub version: String,
    pub currency: String,
    pub unit: String,
    #[serde(rename = "provider")]
    pub providers: Vec<ProviderPrices>,
}

/// The rates that apply to one request, after model matching, long-context
/// selection and multiplier resolution. USD per million tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedRates {
    pub provider: String,
    pub model: String,
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write_5m: f64,
    pub cache_write_1h: f64,
    pub cache_write_default: f64,
    pub long_context: bool,
    /// Whether the fast-mode rates were used.
    #[serde(default)]
    pub fast: bool,
    /// The `inference_geo` multiplier applied to every token rate (1.0 for
    /// the standard geography).
    #[serde(default = "unit_multiplier")]
    pub geo_multiplier: f64,
    /// USD per web search (0 when the provider's are not priced).
    #[serde(default)]
    pub web_search: f64,
}

fn unit_multiplier() -> f64 {
    1.0
}

/// A request's cost, USD, by billing category.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CostBreakdown {
    pub uncached_input: f64,
    pub cache_read: f64,
    pub cache_write_5m: f64,
    pub cache_write_1h: f64,
    pub cache_write_default: f64,
    pub output: f64,
    /// Server-side web searches (Anthropic bills them per search, beside the
    /// tokens).
    #[serde(default)]
    pub web_search: f64,
}

impl CostBreakdown {
    pub fn total(&self) -> f64 {
        self.uncached_input
            + self.cache_read
            + self.cache_write_5m
            + self.cache_write_1h
            + self.cache_write_default
            + self.output
            + self.web_search
    }

    /// The total as integer microdollars (`1 USD = 1_000_000`), the unit the
    /// spend ledger stores and compares against ceilings
    /// (`specs/Spend-Circuit-Breakers.md` §"Precision and Accounting Rules",
    /// item 1). Rounded to the nearest microdollar once, from the `f64`
    /// total of one request, so per-turn rounding never accumulates beyond
    /// half a microdollar a turn. A total that is not finite or is negative
    /// (a hand-built breakdown; the price table refuses such rates) is
    /// `None`, and so is one beyond `u64` microdollars.
    pub fn total_microdollars(&self) -> Option<u64> {
        let microdollars = (self.total() * MICRODOLLARS_PER_USD).round();
        // `u64::MAX as f64` rounds up to 2^64, so the bound is exclusive.
        (microdollars.is_finite() && (0.0..u64::MAX as f64).contains(&microdollars))
            .then_some(microdollars as u64)
    }

    pub fn add(&mut self, other: &Self) {
        self.uncached_input += other.uncached_input;
        self.cache_read += other.cache_read;
        self.cache_write_5m += other.cache_write_5m;
        self.cache_write_1h += other.cache_write_1h;
        self.cache_write_default += other.cache_write_default;
        self.output += other.output;
        self.web_search += other.web_search;
    }
}

/// What a response's usage says about how the request was billed, beyond
/// its token counts: the multipliers' inputs of `specs/LLM-Request-Capture.md`
/// § Pricing parity. Read from the provider's usage object as reported
/// ([`PricingModifiers::from_usage`]); the default is a standard request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PricingModifiers {
    /// Anthropic `usage.inference_geo` (`"us"`, `"global"`), lower-cased.
    pub inference_geo: Option<String>,
    /// Anthropic `usage.speed == "fast"`.
    pub fast: bool,
    /// Server-side web searches (`usage.server_tool_use.web_search_requests`).
    pub web_search_requests: u64,
}

impl PricingModifiers {
    /// The modifiers of one typed usage record: `inference_geo` and `speed`
    /// from the provider's usage object kept in `raw_provider_usage_json`
    /// (whole, or reduced to at least the members read here,
    /// [`crate::raw_usage::PricedMember`]; Anthropic reports them there, beside the
    /// counts; <https://platform.claude.com/docs/en/build-with-claude/fast-mode>,
    /// <https://platform.claude.com/docs/en/manage-claude/data-residency>),
    /// the search count from its typed field.
    pub fn from_usage(usage: &ah_domain_types::TokenUsage) -> Self {
        let raw = usage
            .raw_provider_usage_json
            .as_deref()
            .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok());
        let raw = raw.as_ref().map(|value| crate::usage_object(value).unwrap_or(value));
        let text = |member: PricedMember| {
            raw.and_then(|usage| member.of(usage))
                .and_then(serde_json::Value::as_str)
                .map(|value| value.trim().to_ascii_lowercase())
                .filter(|value| !value.is_empty())
        };
        Self {
            inference_geo: text(PricedMember::InferenceGeo),
            fast: text(PricedMember::Speed).as_deref() == Some("fast"),
            web_search_requests: usage.server_web_search_requests.unwrap_or(0),
        }
    }
}

/// The API-equivalent dollars a provider reported for one request itself
/// (OpenRouter's `usage.cost`,
/// <https://openrouter.ai/docs/use-cases/usage-accounting>), which
/// `specs/LLM-Request-Capture.md` § What can be trusted uses verbatim in
/// place of the price table. `None` when the usage carries none (Anthropic
/// and OpenAI return no dollar amount).
pub fn reported_cost_usd(usage: &ah_domain_types::TokenUsage) -> Option<f64> {
    let raw = serde_json::from_str::<serde_json::Value>(usage.raw_provider_usage_json.as_deref()?)
        .ok()?;
    let usage = crate::usage_object(&raw).unwrap_or(&raw);
    PricedMember::Cost
        .of(usage)
        .and_then(serde_json::Value::as_f64)
        .filter(|cost| cost.is_finite() && *cost >= 0.0)
}

const PER_MILLION: f64 = 1_000_000.0;

/// Microdollars per US dollar: the spend ledger's integer unit.
pub const MICRODOLLARS_PER_USD: f64 = 1_000_000.0;

/// Strip the provider decorations a model id arrives with: a routing prefix
/// (`anthropic/…`, `models/…`, Bedrock's `anthropic.`), a Vertex `@date`
/// snapshot, or a `-YYYYMMDD` dated snapshot.
pub(crate) fn base_model_id(model: &str) -> String {
    let mut id = model.trim().to_ascii_lowercase();
    // Claude Code's `[1m]` names the model's 1M-token context variant, billed
    // at the model's own rates (`specs/LLM-Request-Capture.md` LRC-AREQ3).
    if let Some(head) = id.strip_suffix(crate::occupancy::ONE_MILLION_VARIANT_SUFFIX) {
        id = head.to_string();
    }
    if let Some((_, rest)) = id.rsplit_once('/') {
        id = rest.to_string();
    }
    if let Some(rest) = id.strip_prefix("anthropic.") {
        id = rest.to_string();
    }
    if let Some((head, _)) = id.split_once('@') {
        id = head.to_string();
    }
    // `-YYYYMMDD`, or Bedrock's `-YYYYMMDD-v1:0`.
    let date_suffix = |candidate: &str| -> Option<usize> {
        let index = candidate.rfind('-')?;
        let tail = &candidate[index + 1..];
        (tail.len() == 8 && tail.chars().all(|c| c.is_ascii_digit())).then_some(index)
    };
    if let Some((head, _)) = id.split_once("-v1:") {
        id = head.to_string();
    }
    if let Some(index) = date_suffix(&id) {
        id.truncate(index);
    }
    id
}

impl PriceTable {
    /// The table compiled into this build.
    pub fn builtin() -> Result<Self, PriceTableError> {
        Self::from_toml_str(BUILTIN_PRICE_TABLE)
    }

    /// The built-in table, parsed once for the process, for a hot path (a
    /// proxy deciding each request's window) that must not re-parse the TOML
    /// per request. The data is immutable and compiled in, so the sharing is
    /// not state; `None` when the compiled-in table does not parse, which a
    /// test of the table rules out.
    pub fn builtin_shared() -> Option<&'static Self> {
        static TABLE: std::sync::OnceLock<Option<PriceTable>> = std::sync::OnceLock::new();
        TABLE.get_or_init(|| Self::builtin().ok()).as_ref()
    }

    /// Parse and validate a table.
    pub fn from_toml_str(source: &str) -> Result<Self, PriceTableError> {
        let table: Self = toml::from_str(source)?;
        if table.schema_version != PRICE_TABLE_SCHEMA_VERSION {
            return Err(PriceTableError::Schema {
                found: table.schema_version,
                expected: PRICE_TABLE_SCHEMA_VERSION,
            });
        }
        for provider in &table.providers {
            let finite_non_negative = |value: f64| value.is_finite() && value >= 0.0;
            if provider.web_search_usd_per_request.is_some_and(|v| !finite_non_negative(v))
                || provider.inference_geo_multipliers.values().any(|v| !finite_non_negative(*v))
            {
                return Err(PriceTableError::InvalidRow {
                    provider: provider.id.clone(),
                    model: String::new(),
                    reason: "web search price and geo multipliers must be finite and non-negative"
                        .to_string(),
                });
            }
            for model in &provider.models {
                let invalid = |reason: &str| PriceTableError::InvalidRow {
                    provider: provider.id.clone(),
                    model: model.id.clone(),
                    reason: reason.to_string(),
                };
                let finite_non_negative = |value: f64| value.is_finite() && value >= 0.0;
                if !finite_non_negative(model.input) || !finite_non_negative(model.output) {
                    return Err(invalid("input and output must be finite and non-negative"));
                }
                if model.cache_read_multiplier.is_some_and(|m| !finite_non_negative(m))
                    || model
                        .cache_write_multipliers
                        .as_ref()
                        .is_some_and(|m| m.values().any(|v| !finite_non_negative(*v)))
                {
                    return Err(invalid("multipliers must be finite and non-negative"));
                }
                if model.fast.as_ref().is_some_and(|fast| {
                    !finite_non_negative(fast.input) || !finite_non_negative(fast.output)
                }) {
                    return Err(invalid("fast rates must be finite and non-negative"));
                }
                if model.context_window == Some(0) {
                    return Err(invalid("context_window must be positive"));
                }
            }
        }
        Ok(table)
    }

    /// The row pricing `model` on `on` (or any date, when `None`).
    pub fn find(
        &self,
        model: &str,
        on: Option<NaiveDate>,
    ) -> Option<(&ProviderPrices, &ModelPrice)> {
        let wanted = base_model_id(model);
        if wanted.is_empty() {
            return None;
        }
        self.providers.iter().find_map(|provider| {
            provider
                .models
                .iter()
                .find(|row| {
                    (row.id == wanted || row.aliases.contains(&wanted))
                        && match (row.valid_until, on) {
                            (Some(until), Some(day)) => day <= until,
                            _ => true,
                        }
                })
                .map(|row| (provider, row))
        })
    }

    /// Whether `model` is priced on `on`.
    pub fn prices(&self, model: &str, on: Option<NaiveDate>) -> bool {
        self.find(model, on).is_some()
    }

    /// The rates for one standard request of `prompt_tokens` input tokens.
    pub fn rates(
        &self,
        model: &str,
        prompt_tokens: u64,
        on: Option<NaiveDate>,
    ) -> Option<ResolvedRates> {
        self.rates_with(model, prompt_tokens, &PricingModifiers::default(), on)
    }

    /// The rates for one request of `prompt_tokens` input tokens billed with
    /// `modifiers` (`specs/LLM-Request-Capture.md` § Pricing parity, the
    /// order Claude Code's pricer applies them in):
    ///
    /// - fast mode replaces the base rates with the row's fast rates for
    ///   the whole prompt (no long-context tier); a row without them keeps
    ///   its standard rates;
    /// - otherwise the long-context tier replaces them above its threshold
    ///   (strictly more prompt tokens than `threshold_tokens`);
    /// - the cache multipliers apply to whichever base rates were chosen;
    /// - the `inference_geo` multiplier applies to every token rate, the
    ///   long-context and fast ones included, but not to web searches.
    pub fn rates_with(
        &self,
        model: &str,
        prompt_tokens: u64,
        modifiers: &PricingModifiers,
        on: Option<NaiveDate>,
    ) -> Option<ResolvedRates> {
        let (provider, row) = self.find(model, on)?;
        if row.max_prompt_tokens.is_some_and(|max| prompt_tokens > max) {
            return None;
        }
        let fast = row.fast.as_ref().filter(|_| modifiers.fast);
        let (input, output, long_context) = match (fast, &row.long_context) {
            (Some(fast), _) => (fast.input, fast.output, false),
            (None, Some(long)) if prompt_tokens > long.threshold_tokens => {
                (long.input, long.output, true)
            }
            _ => (row.input, row.output, false),
        };
        let geo = modifiers
            .inference_geo
            .as_deref()
            .and_then(|geo| provider.inference_geo_multipliers.get(geo).copied())
            .unwrap_or(1.0);
        let (input, output) = (input * geo, output * geo);
        let read_multiplier = row.cache_read_multiplier.unwrap_or(provider.cache_read_multiplier);
        let write_multiplier = |tier: &str| -> f64 {
            row.cache_write_multipliers
                .as_ref()
                .and_then(|m| m.get(tier).copied())
                .or_else(|| provider.cache_write_multipliers.get(tier).copied())
                // A tier the provider does not have (an OpenAI request never
                // reports a 1-hour write) falls back to its default write,
                // then to base input: never to zero.
                .or_else(|| {
                    row.cache_write_multipliers.as_ref().and_then(|m| m.get("default").copied())
                })
                .or_else(|| provider.cache_write_multipliers.get("default").copied())
                .unwrap_or(1.0)
        };
        Some(ResolvedRates {
            provider: provider.id.clone(),
            model: row.id.clone(),
            input,
            output,
            cache_read: input * read_multiplier,
            cache_write_5m: input * write_multiplier("5m"),
            cache_write_1h: input * write_multiplier("1h"),
            cache_write_default: input * write_multiplier("default"),
            long_context,
            fast: fast.is_some(),
            geo_multiplier: geo,
            web_search: provider.web_search_usd_per_request.unwrap_or(0.0),
        })
    }

    /// Price one request's tokens; `None` when the model is not in the table,
    /// or the request's prompt is longer than its row prices.
    pub fn cost(
        &self,
        model: &str,
        tokens: &UsageBreakdown,
        on: Option<NaiveDate>,
    ) -> Option<(ResolvedRates, CostBreakdown)> {
        self.cost_with(model, tokens, &PricingModifiers::default(), on)
    }

    /// [`Self::cost`] of a request billed with `modifiers`
    /// ([`Self::rates_with`]): the web searches are added at the provider's
    /// per-search price.
    pub fn cost_with(
        &self,
        model: &str,
        tokens: &UsageBreakdown,
        modifiers: &PricingModifiers,
        on: Option<NaiveDate>,
    ) -> Option<(ResolvedRates, CostBreakdown)> {
        let rates = self.rates_with(model, tokens.prompt(), modifiers, on)?;
        let price = |count: u64, rate: f64| count as f64 * rate / PER_MILLION;
        let cost = CostBreakdown {
            uncached_input: price(tokens.uncached_input, rates.input),
            cache_read: price(tokens.cache_read, rates.cache_read),
            cache_write_5m: price(tokens.cache_write_5m, rates.cache_write_5m),
            cache_write_1h: price(tokens.cache_write_1h, rates.cache_write_1h),
            cache_write_default: price(tokens.cache_write_default, rates.cache_write_default),
            output: price(tokens.output, rates.output),
            web_search: modifiers.web_search_requests as f64 * rates.web_search,
        };
        Some((rates, cost))
    }

    /// [`Self::cost`]'s total as integer microdollars
    /// ([`CostBreakdown::total_microdollars`]); `None` when the request is
    /// unpriced.
    pub fn cost_microdollars(
        &self,
        model: &str,
        tokens: &UsageBreakdown,
        on: Option<NaiveDate>,
    ) -> Option<u64> {
        self.cost(model, tokens, on).and_then(|(_, cost)| cost.total_microdollars())
    }
}

// The spend enforcer test below runs against real stores: an on-disk SQLite
// database migrated by `ah-local-db`, its `SpendLedgerStore` and its
// `AccountLimitStore`, and the built-in price table. No mock, stub or fake
// stands in for any of them.
#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn the_builtin_table_loads() {
        let table = PriceTable::builtin().expect("builtin table");
        assert_eq!(table.schema_version, 1);
        assert!(table.providers.iter().all(|p| !p.source.is_empty()));
        // No shipped row may rest on anything weaker than the provider's own
        // pricing table.
        for provider in &table.providers {
            assert_eq!(provider.verified, "table", "{}", provider.id);
        }
    }

    #[test]
    fn multipliers_reproduce_the_published_cache_prices() {
        let table = PriceTable::builtin().expect("table");
        // Published: Opus 5.5 5m $5, 1h $8, hits $0.20.
        let rates = table.rates("claude-opus-5-5", 1000, None).expect("priced");
        assert!(close(rates.cache_write_5m, 5.0));
        assert!(close(rates.cache_write_1h, 8.0));
        assert!(close(rates.cache_read, 0.20));
        // Published (Standard) through 2026-12-28, the first gpt-5.6-sol row
        // (an undated request reads it): cached $0.40, cache writes $5.00;
        // over 272K input tokens $8 input, $0.80 cached, $10 writes.
        let rates = table.rates("gpt-5.6-sol", 1000, None).expect("priced");
        assert!(close(rates.cache_read, 0.40));
        assert!(close(rates.cache_write_default, 5.00));
        let rates = table.rates("gpt-5.6-sol", 300_000, None).expect("priced");
        assert!(rates.long_context);
        assert!(close(rates.cache_read, 0.80));
        assert!(close(rates.cache_write_default, 10.00));
        // Published: gpt-6.1-sol cached $0.10 (0.05x), writes $2.50 (1.25x).
        let rates = table.rates("gpt-6.1-sol", 1000, None).expect("priced");
        assert!(close(rates.cache_read, 0.10));
        assert!(close(rates.cache_write_default, 2.50));
        // Published: gpt-4.1 cached $0.50; no cache-write charge.
        let rates = table.rates("gpt-4.1", 1000, None).expect("priced");
        assert!(close(rates.cache_read, 0.50));
        assert!(close(rates.cache_write_default, 2.00));
        // Published: gemini-2.5-pro over 200k tokens $2.50 in, caching $0.25.
        let rates = table.rates("gemini-2.5-pro", 250_000, None).expect("priced");
        assert!(close(rates.input, 2.50));
        assert!(close(rates.cache_read, 0.25));
        // Published: Haiku 5.5 over 100k: $0.50 in, 5m write $0.625.
        let rates = table.rates("claude-haiku-5-5", 150_000, None).expect("priced");
        assert!(rates.long_context);
        assert!(close(rates.cache_write_5m, 0.625));
    }

    /// The rows added 2026-12-28 give the figures the pricing page publishes
    /// (https://platform.claude.com/docs/en/about-claude/pricing, "Model
    /// pricing" and "Fast mode pricing", retrieved 2026-12-28), column by
    /// column, so a row typed with a neighbour's rate fails here.
    #[test]
    fn the_newest_claude_models_reproduce_the_published_prices() {
        let table = PriceTable::builtin().expect("table");
        /// One model's row of the page: $ per million tokens.
        struct Published {
            id: &'static str,
            input: f64,
            write_5m: f64,
            write_1h: f64,
            hit: f64,
            output: f64,
            /// Fast-mode input and output, where the page lists them.
            fast: Option<(f64, f64)>,
        }
        let fable = |id| Published {
            id,
            input: 8.0,
            write_5m: 10.0,
            write_1h: 16.0,
            hit: 0.20,
            output: 40.0,
            fast: Some((16.0, 80.0)),
        };
        let published = [
            fable("claude-fable-5-2"),
            fable("claude-mythos-5-2"),
            Published {
                id: "claude-opus-5-6",
                input: 4.0,
                write_5m: 5.0,
                write_1h: 8.0,
                hit: 0.20,
                output: 20.0,
                fast: Some((8.0, 40.0)),
            },
            Published {
                id: "claude-sonnet-5-6",
                input: 2.0,
                write_5m: 2.50,
                write_1h: 4.0,
                hit: 0.10,
                output: 10.0,
                fast: None,
            },
        ];
        for Published {
            id,
            input,
            write_5m,
            write_1h,
            hit,
            output,
            fast,
        } in published
        {
            let rates = table.rates(id, 1000, None).unwrap_or_else(|| panic!("{id} priced"));
            assert_eq!(rates.provider, "anthropic", "{id}");
            assert!(close(rates.input, input), "{id} input {}", rates.input);
            assert!(
                close(rates.cache_write_5m, write_5m),
                "{id} 5m {}",
                rates.cache_write_5m
            );
            assert!(
                close(rates.cache_write_1h, write_1h),
                "{id} 1h {}",
                rates.cache_write_1h
            );
            assert!(
                close(rates.cache_read, hit),
                "{id} hit {}",
                rates.cache_read
            );
            assert!(close(rates.output, output), "{id} output {}", rates.output);
            assert!(!rates.long_context, "{id}: one rate across the 1M window");
            let fast_modifiers = PricingModifiers {
                fast: true,
                ..PricingModifiers::default()
            };
            let fast_rates = table
                .rates_with(id, 1000, &fast_modifiers, None)
                .unwrap_or_else(|| panic!("{id} priced fast"));
            let (fast_input, fast_output) = fast.unwrap_or((input, output));
            assert!(
                close(fast_rates.input, fast_input),
                "{id} fast input {}",
                fast_rates.input
            );
            assert!(
                close(fast_rates.output, fast_output),
                "{id} fast output {}",
                fast_rates.output
            );
            // Past the old 200K default, so a missing window fails.
            let (_, row) = table.find(id, None).unwrap_or_else(|| panic!("{id} row"));
            assert_eq!(row.context_window, Some(1_000_000), "{id} context window");
        }
    }

    /// The OpenAI and Gemini rows added or changed 2026-12-29 give the figures
    /// of the providers' pricing pages, retrieved that day
    /// (https://developers.openai.com/api/docs/pricing, Standard, Short and
    /// Long; https://ai.google.dev/gemini-api/docs/pricing, Paid Tier,
    /// Standard), each on the days it applies: a price that changes on a date
    /// is checked on the day before and on the day itself.
    #[test]
    fn the_newest_openai_and_gemini_models_reproduce_the_published_prices() {
        let table = PriceTable::builtin().expect("table");
        let day = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).expect("date");
        let read = day(2026, 12, 29);
        let (dec28, dec31, jan1) = (day(2026, 12, 28), day(2026, 12, 31), day(2027, 1, 1));
        let (jan11, jan12) = (day(2027, 1, 11), day(2027, 1, 12));
        let (short, long) = (272_000, 272_001);
        // Past Gemini's old 200K long-context threshold: one rate to 1M.
        let big = 900_000;
        // (model, day, prompt tokens, [input, cached input, cache write, output])
        let published = [
            ("gpt-6.3-astra", read, short, [8.0, 0.40, 10.0, 40.0]),
            ("gpt-6.3-astra", read, long, [16.0, 0.80, 20.0, 60.0]),
            ("gpt-6.2-astra", read, short, [8.0, 0.40, 10.0, 40.0]),
            ("gpt-6.2-astra", read, long, [16.0, 0.80, 20.0, 60.0]),
            ("gpt-6.2-sol", read, short, [2.0, 0.10, 2.50, 10.0]),
            ("gpt-6.2-sol", read, long, [4.0, 0.20, 5.0, 15.0]),
            ("gpt-6.1-terra", read, short, [1.0, 0.05, 1.25, 5.0]),
            ("gpt-6.1-terra", read, long, [2.0, 0.10, 2.50, 7.50]),
            ("gpt-6-sol", read, short, [2.0, 0.20, 2.50, 10.0]),
            ("gpt-6-sol", read, long, [4.0, 0.40, 5.0, 15.0]),
            // The promotional price through 2026-12-28, the page's from 12-29.
            ("gpt-5.6-sol", dec28, short, [4.0, 0.40, 5.0, 20.0]),
            ("gpt-5.6-sol", dec28, long, [8.0, 0.80, 10.0, 30.0]),
            ("gpt-5.6-sol", read, short, [5.0, 0.50, 6.25, 30.0]),
            ("gpt-5.6-sol", read, long, [10.0, 1.0, 12.50, 45.0]),
            ("gpt-5.6-terra", read, short, [2.0, 0.20, 2.50, 12.0]),
            ("gpt-5.6-terra", read, long, [4.0, 0.40, 5.0, 18.0]),
            ("gpt-5.6-luna", read, short, [0.20, 0.02, 0.25, 1.20]),
            ("gpt-5.6-luna", read, long, [0.40, 0.04, 0.50, 1.80]),
            // No cache-write charge: a write costs the input rate.
            ("gpt-5.5", read, short, [5.0, 0.50, 5.0, 30.0]),
            ("gpt-5.5", read, long, [10.0, 1.0, 10.0, 45.0]),
            ("gpt-5.4", read, short, [2.50, 0.25, 2.50, 15.0]),
            ("gpt-5.4", read, long, [5.0, 0.50, 5.0, 22.50]),
            // Gemini 4: one rate across the 1M window; cache writes are free
            // through 2027-01-11 and cost 1.25x input from 2027-01-12.
            ("gemini-4-neon", jan11, big, [3.0, 0.15, 3.0, 15.0]),
            ("gemini-4-neon", jan12, big, [3.0, 0.15, 3.75, 15.0]),
            ("gemini-4-carbon", jan11, big, [4.0, 0.20, 4.0, 20.0]),
            ("gemini-4-carbon", jan12, big, [4.0, 0.20, 5.0, 20.0]),
            ("gemini-4-hydrogen", jan11, big, [1.5, 0.075, 1.5, 7.5]),
            ("gemini-4-hydrogen", jan12, big, [1.5, 0.075, 1.875, 7.5]),
            ("gemini-helium", jan11, big, [1.5, 0.075, 1.5, 7.5]),
            ("gemini-helium", jan12, big, [1.5, 0.075, 1.875, 7.5]),
            // Gemini 3.8 and 3.6 Flash: the new prices from 2027-01-01.
            ("gemini-3.8-flash", dec31, short, [0.75, 0.075, 0.75, 3.75]),
            ("gemini-3.8-flash", jan1, short, [1.50, 0.15, 1.50, 7.50]),
            ("gemini-3.6-flash", dec31, short, [0.75, 0.075, 0.75, 3.75]),
            ("gemini-3.6-flash", jan1, short, [1.50, 0.15, 1.50, 7.50]),
        ];
        for (id, on, prompt, expected) in published {
            let rates = table
                .rates(id, prompt, Some(on))
                .unwrap_or_else(|| panic!("{id} priced on {on} at {prompt} tokens"));
            let got = [
                rates.input,
                rates.cache_read,
                rates.cache_write_default,
                rates.output,
            ];
            assert!(
                got.iter().zip(expected).all(|(got, want)| close(*got, want)),
                "{id} on {on} at {prompt} tokens: {got:?}, published {expected:?}"
            );
        }
    }

    #[test]
    fn snapshot_and_platform_spellings_match_and_aliases_do_not() {
        let table = PriceTable::builtin().expect("table");
        for spelling in [
            "claude-opus-4-5-20251101",
            "claude-opus-4-5@20251101",
            "anthropic.claude-opus-4-5-20251101-v1:0",
            "anthropic/claude-opus-4-5",
        ] {
            assert!(table.prices(spelling, None), "{spelling}");
        }
        // An agent alias resolves differently per agent version: unpriced.
        for alias in ["sonnet", "opus", "gpt-5.7", "claude-opus-9", ""] {
            assert!(!table.prices(alias, None), "{alias}");
        }
        // `gpt-5` must not price `gpt-5.5-pro` by prefix.
        assert!(!table.prices("gpt-5.5-pro", None));
    }

    #[test]
    fn a_prompt_longer_than_the_row_prices_is_unpriced() {
        // A row published only "<272K context length", whose long-context
        // rate is not in the table: a longer prompt must not be billed at the
        // short-prompt rate. (No built-in row needs this since 2026-12-29,
        // when the page gave every such row its long-context rate.)
        let table = PriceTable::from_toml_str(
            r#"schema_version = 1
version = "t"
currency = "USD"
unit = "per_million_tokens"
[[provider]]
id = "x"
source = "s"
retrieved = "2026-10-12"
verified = "table"
cache_read_multiplier = 0.1
cache_write_multipliers = { "default" = 1.0 }
[[provider.model]]
id = "m"
input = 5.0
output = 30.0
max_prompt_tokens = 272000
"#,
        )
        .expect("table");
        assert!(table.rates("m", 272_000, None).is_some());
        assert!(table.rates("m", 272_001, None).is_none());
        let tokens = UsageBreakdown {
            uncached_input: 200_000,
            cache_read: 100_000,
            ..Default::default()
        };
        assert!(table.cost("m", &tokens, None).is_none());
        // The model itself is still priced (admission does not refuse it).
        assert!(table.prices("m", None));
    }

    #[test]
    fn valid_until_unprices_after_the_date() {
        let table = PriceTable::from_toml_str(
            r#"schema_version = 1
version = "t"
currency = "USD"
unit = "per_million_tokens"
[[provider]]
id = "x"
source = "s"
retrieved = "2026-10-12"
verified = "table"
cache_read_multiplier = 0.1
cache_write_multipliers = { "default" = 1.0 }
[[provider.model]]
id = "m"
input = 1.0
output = 2.0
valid_until = "2026-12-31"
"#,
        )
        .expect("table");
        let day = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok();
        assert!(table.prices("m", day("2026-12-31")));
        assert!(!table.prices("m", day("2027-01-01")));
    }

    /// A subscription account's window utilization of 0-100, as the account
    /// limits store records a proxy's header reading of a 5-hour window.
    fn five_hour_reading(
        account_id: &str,
        used_percent: f64,
        observed_at_ms: i64,
    ) -> ah_account_limits::WindowObservation {
        use ah_account_limits::{
            LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
            WindowStatus, WindowValues,
        };
        WindowObservation {
            values: WindowValues {
                account_id: account_id.into(),
                agent: "claude".into(),
                limit_provider: LimitProvider::Anthropic,
                window_kind: WindowKind::Rolling5h,
                scope: String::new(),
                label: Some("Current session".into()),
                used_percent: Some(used_percent),
                used: None,
                limit_value: None,
                unit: None,
                status: if used_percent >= 80.0 {
                    WindowStatus::Warning
                } else {
                    WindowStatus::Ok
                },
                // The window resets three hours after the turn, so it has not
                // rolled over when the gate reads it.
                reset_at_ms: Some(TURN_AT_MS + 3 * 3_600_000),
                window_seconds: Some(18_000),
                observed_at_ms,
                source: LimitSource::ProxyHeader,
                source_detail: Some("anthropic-ratelimit-unified".into()),
                device_id: "dev-workstation-a".into(),
                observation_id: ObservationId::generate(observed_at_ms),
            },
            observed_at_raw_ms: observed_at_ms,
            reset_basis: ResetBasis::Absolute,
        }
    }

    /// 2026-11-07T10:00:00Z.
    const TURN_AT_MS: i64 = 1_794_045_600_000;

    /// Subscription turns are held to both the API-equivalent USD caps
    /// (priced by the table) and the account's live window utilization (from
    /// the account limits store) under `subscription_accounting = "both"`;
    /// an unpriced model is refused under a USD cap with
    /// `unpriced_model_policy = "refuse"`.
    ///
    /// @tag spend-circuit-breakers
    /// @spec specs/Spend-Circuit-Breakers.md#precision-and-accounting-rules-cratesah-llm-cost
    #[tokio::test]
    async fn test_spend_enforcer_evaluates_subscription_quota_and_unpriced_models() {
        use crate::spend::{
            ScopeSpend, SpendEnforcer, SpendEnforcerPolicy, SpendLimit, SpendNotice, SpendRefusal,
            SubscriptionAccountingMode, SubscriptionWindowReading, TurnAdmission, TurnRequest,
            UnpricedModelPolicy,
        };
        use ah_domain_types::spend::{SpendScopeKind, SpendTurnUsage, SpendWindowKind};
        use ah_local_db::{
            AccountLimitStore, Database, PoolConfig, SpendLedgerStore, SpendRecordOutcome,
            SpendTurn, SpendTurnScopes,
        };

        const ORG: &str = "org-spend-enforcer";
        const ACCOUNT: &str = "claude:work";
        let table = PriceTable::builtin().expect("table");
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Database::open_sqlite_path(&dir.path().join("spend.db"), &PoolConfig::default())
            .await
            .expect("open and migrate SQLite");

        // One settled subscription turn, valued at API-equivalent prices:
        // $0.51 (see `ah-local-db`'s ledger test for the arithmetic).
        let usage = UsageBreakdown {
            uncached_input: 10_000,
            cache_read: 200_000,
            cache_write_5m: 30_000,
            cache_write_1h: 20_000,
            cache_write_default: 0,
            output: 6_000,
        };
        let cost = table.cost_microdollars("claude-opus-5-5", &usage, None);
        assert_eq!(cost, Some(510_000));
        let scopes = SpendTurnScopes {
            org_id: ORG.into(),
            team_id: None,
            campaign_id: Some("campaign-1".into()),
            session_id: "session-1".into(),
            role: "implementer".into(),
        };
        let ledger = SpendLedgerStore::new(db.pool());
        let recorded = ledger
            .record_turn(&SpendTurn {
                scopes: scopes.clone(),
                request_id: "req-1".into(),
                provider: "anthropic".into(),
                model: "claude-opus-5-5".into(),
                credential_account: Some(ACCOUNT.into()),
                usage: SpendTurnUsage::from(usage),
                cost_microdollars: cost,
                recorded_at_ms: TURN_AT_MS,
            })
            .await
            .expect("record turn");
        assert!(matches!(recorded, SpendRecordOutcome::Recorded { .. }));
        let spend: Vec<ScopeSpend> = ledger
            .turn_rollups(&scopes, TURN_AT_MS)
            .await
            .expect("read rollups")
            .into_iter()
            .map(|row| ScopeSpend {
                scope_kind: row.key.scope_kind,
                scope_id: row.key.scope_id,
                window: row.key.window_kind,
                spent_microdollars: row.spent_microdollars,
                spent_tokens: row.spent_tokens,
            })
            .collect();

        // A $10 daily org cap: $0.51 is well under it.
        let org_daily = SpendLimit {
            scope_kind: SpendScopeKind::Org,
            scope_id: ORG.into(),
            window: SpendWindowKind::Daily,
            usd_microdollars: Some(10_000_000),
            tokens: None,
            soft_warn_percent: 80,
            hard_limit_percent: 100,
        };
        let org_daily_spent = spend
            .iter()
            .find(|row| {
                row.scope_kind == SpendScopeKind::Org && row.window == SpendWindowKind::Daily
            })
            .expect("the org's daily rollup")
            .spent_microdollars;
        assert_eq!(org_daily_spent, 510_000);
        assert!(org_daily_spent < org_daily.usd_microdollars.unwrap());

        let enforcer = |accounting: SubscriptionAccountingMode, limits: Vec<SpendLimit>| {
            SpendEnforcer::new(
                &table,
                SpendEnforcerPolicy {
                    subscription_accounting: accounting,
                    unpriced_model_policy: UnpricedModelPolicy::Refuse,
                    subscription_window_max_percent: Some(90),
                },
                limits,
            )
        };
        let accounts = AccountLimitStore::new(db.pool());
        let live_reading = |used_percent: Option<f64>| SubscriptionWindowReading {
            account_id: ACCOUNT.into(),
            used_percent,
        };

        // The account is at 92% of its 5-hour window.
        accounts
            .record_observation(
                ORG,
                &five_hour_reading(ACCOUNT, 92.0, TURN_AT_MS - 60_000),
                None,
                TURN_AT_MS,
            )
            .await
            .expect("record 92% reading");
        let used = accounts
            .subscription_window_used_percent(ORG, ACCOUNT, TURN_AT_MS)
            .await
            .expect("read utilization");
        assert_eq!(used, Some(92.0));
        let at_92 = live_reading(used);
        let subscription_turn = TurnRequest {
            model: "claude-opus-5-5",
            prompt_tokens: 260_000,
            on: None,
            subscription: Some(&at_92),
        };

        // Vacuity guard: under "both", 92% trips the 90% window cap although
        // USD spend is under its limit.
        let both = enforcer(SubscriptionAccountingMode::Both, vec![org_daily.clone()]);
        let decision = both.check_turn_admission(&subscription_turn, &spend);
        assert_eq!(
            decision,
            TurnAdmission::Refused {
                refusal: SpendRefusal::SubscriptionWindowExhausted {
                    account_id: ACCOUNT.into(),
                    used_percent: 92.0,
                    max_percent: 90,
                },
            }
        );
        assert_eq!(
            decision.refusal().map(SpendRefusal::code),
            Some("budget_exhausted")
        );
        // "quota_only" holds the turn to the window as well; "api_equivalent"
        // does not read it at all.
        assert!(
            !enforcer(
                SubscriptionAccountingMode::QuotaOnly,
                vec![org_daily.clone()]
            )
            .check_turn_admission(&subscription_turn, &spend)
            .is_admitted()
        );
        assert!(
            enforcer(
                SubscriptionAccountingMode::ApiEquivalent,
                vec![org_daily.clone()]
            )
            .check_turn_admission(&subscription_turn, &spend)
            .is_admitted()
        );

        // Negative control: the same account at 50% and under the USD cap is
        // admitted, with nothing to warn about.
        accounts
            .record_observation(
                ORG,
                &five_hour_reading(ACCOUNT, 50.0, TURN_AT_MS - 30_000),
                None,
                TURN_AT_MS,
            )
            .await
            .expect("record 50% reading");
        let used = accounts
            .subscription_window_used_percent(ORG, ACCOUNT, TURN_AT_MS)
            .await
            .expect("read utilization");
        assert_eq!(used, Some(50.0));
        let at_50 = live_reading(used);
        assert_eq!(
            both.check_turn_admission(
                &TurnRequest {
                    subscription: Some(&at_50),
                    ..subscription_turn
                },
                &spend
            ),
            TurnAdmission::Admitted { notices: vec![] }
        );
        // An account the store has no reading for is admitted and flagged,
        // never given an estimated percentage.
        let unknown = live_reading(None);
        assert_eq!(
            both.check_turn_admission(
                &TurnRequest {
                    subscription: Some(&unknown),
                    ..subscription_turn
                },
                &spend
            ),
            TurnAdmission::Admitted {
                notices: vec![SpendNotice::SubscriptionWindowUnknown {
                    account_id: ACCOUNT.into(),
                }],
            }
        );

        // The USD dimension is live for the subscription turn under "both":
        // a cap at the $0.51 already spent trips it, though the window is at
        // 50%.
        let at_spend = SpendLimit {
            usd_microdollars: Some(510_000),
            ..org_daily.clone()
        };
        let tripped = enforcer(SubscriptionAccountingMode::Both, vec![at_spend.clone()])
            .check_turn_admission(
                &TurnRequest {
                    subscription: Some(&at_50),
                    ..subscription_turn
                },
                &spend,
            );
        assert!(
            matches!(
                tripped.refusal(),
                Some(SpendRefusal::BudgetExhausted(utilization))
                    if utilization.spent == 510_000 && utilization.limit == 510_000
            ),
            "{tripped:?}"
        );
        // ... and ignored under "quota_only".
        assert!(
            enforcer(SubscriptionAccountingMode::QuotaOnly, vec![at_spend])
                .check_turn_admission(
                    &TurnRequest {
                        subscription: Some(&at_50),
                        ..subscription_turn
                    },
                    &spend,
                )
                .is_admitted()
        );

        // An unpriced model under a USD cap is refused before the upstream
        // send under "refuse", whether the turn is API-billed or
        // subscription-backed under "both".
        assert!(!table.prices("claude-opus-9", None));
        let unpriced = TurnRequest {
            model: "claude-opus-9",
            prompt_tokens: 1_000,
            on: None,
            subscription: None,
        };
        let refused = both.check_turn_admission(&unpriced, &spend);
        assert_eq!(
            refused,
            TurnAdmission::Refused {
                refusal: SpendRefusal::UnpricedModelUnderUsdBudget {
                    model: "claude-opus-9".into(),
                    scope_kind: SpendScopeKind::Org,
                    scope_id: ORG.into(),
                },
            }
        );
        assert_eq!(
            refused.refusal().map(SpendRefusal::code),
            Some("unpriced_model_under_usd_budget")
        );
        assert!(
            !both
                .check_turn_admission(
                    &TurnRequest {
                        subscription: Some(&at_50),
                        ..unpriced
                    },
                    &spend
                )
                .is_admitted()
        );
        // With no USD cap in force there is nothing to price against.
        let tokens_only = SpendLimit {
            usd_microdollars: None,
            tokens: Some(1_000_000),
            ..org_daily.clone()
        };
        assert!(
            enforcer(SubscriptionAccountingMode::Both, vec![tokens_only.clone()])
                .check_turn_admission(&unpriced, &spend)
                .is_admitted()
        );
        // "allow_if_token_capped" admits it only when the USD-capped scope
        // also carries a finite token cap.
        let allow_if_token_capped = |limits: Vec<SpendLimit>| {
            SpendEnforcer::new(
                &table,
                SpendEnforcerPolicy {
                    subscription_accounting: SubscriptionAccountingMode::Both,
                    unpriced_model_policy: UnpricedModelPolicy::AllowIfTokenCapped,
                    subscription_window_max_percent: Some(90),
                },
                limits,
            )
        };
        assert!(
            !allow_if_token_capped(vec![org_daily.clone()])
                .check_turn_admission(&unpriced, &spend)
                .is_admitted()
        );
        assert!(
            allow_if_token_capped(vec![
                org_daily.clone(),
                SpendLimit {
                    window: SpendWindowKind::Monthly,
                    ..tokens_only
                },
            ])
            .check_turn_admission(&unpriced, &spend)
            .is_admitted()
        );
    }
}
