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
}

impl CostBreakdown {
    pub fn total(&self) -> f64 {
        self.uncached_input
            + self.cache_read
            + self.cache_write_5m
            + self.cache_write_1h
            + self.cache_write_default
            + self.output
    }

    pub fn add(&mut self, other: &Self) {
        self.uncached_input += other.uncached_input;
        self.cache_read += other.cache_read;
        self.cache_write_5m += other.cache_write_5m;
        self.cache_write_1h += other.cache_write_1h;
        self.cache_write_default += other.cache_write_default;
        self.output += other.output;
    }
}

const PER_MILLION: f64 = 1_000_000.0;

/// Strip the provider decorations a model id arrives with: a routing prefix
/// (`anthropic/…`, `models/…`, Bedrock's `anthropic.`), a Vertex `@date`
/// snapshot, or a `-YYYYMMDD` dated snapshot.
pub(crate) fn base_model_id(model: &str) -> String {
    let mut id = model.trim().to_ascii_lowercase();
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

    /// The rates for one request of `prompt_tokens` input tokens.
    pub fn rates(
        &self,
        model: &str,
        prompt_tokens: u64,
        on: Option<NaiveDate>,
    ) -> Option<ResolvedRates> {
        let (provider, row) = self.find(model, on)?;
        if row.max_prompt_tokens.is_some_and(|max| prompt_tokens > max) {
            return None;
        }
        let (input, output, long_context) = match &row.long_context {
            Some(long) if prompt_tokens > long.threshold_tokens => (long.input, long.output, true),
            _ => (row.input, row.output, false),
        };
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
        let rates = self.rates(model, tokens.prompt(), on)?;
        let price = |count: u64, rate: f64| count as f64 * rate / PER_MILLION;
        let cost = CostBreakdown {
            uncached_input: price(tokens.uncached_input, rates.input),
            cache_read: price(tokens.cache_read, rates.cache_read),
            cache_write_5m: price(tokens.cache_write_5m, rates.cache_write_5m),
            cache_write_1h: price(tokens.cache_write_1h, rates.cache_write_1h),
            cache_write_default: price(tokens.cache_write_default, rates.cache_write_default),
            output: price(tokens.output, rates.output),
        };
        Some((rates, cost))
    }
}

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
        // Published (Standard): gpt-5.6-sol cached $0.40, cache writes $5.00;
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
        // gpt-5.5 is published only "<272K context length"; its long-context
        // rate is not in the table, so a longer prompt must not be billed at
        // the short-prompt rate.
        let table = PriceTable::builtin().expect("table");
        assert!(table.rates("gpt-5.5", 272_000, None).is_some());
        assert!(table.rates("gpt-5.5", 272_001, None).is_none());
        let tokens = UsageBreakdown {
            uncached_input: 200_000,
            cache_read: 100_000,
            ..Default::default()
        };
        assert!(table.cost("gpt-5.5", &tokens, None).is_none());
        // The model itself is still priced (admission does not refuse it).
        assert!(table.prices("gpt-5.5", None));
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
}
