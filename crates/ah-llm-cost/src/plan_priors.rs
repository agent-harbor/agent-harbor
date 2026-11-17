// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The versioned subscription-plan capacity priors
//! (`specs/Credentials-Management.md` § "Plan cost and the dollar capacity K",
//! anchor `mas-plan-cost`; data in `data/plan-capacity-priors.toml`).
//!
//! A row gives the API-equivalent USD that one full window of a plan holds for
//! one `(provider, plan, model class, window)`, given as the `low` / `median` /
//! `high` percentiles. Rows are dated: a plan rename or a
//! limit change is a new row with a later `effective_from`, never an edit, so
//! a measurement is always compared with the prior in force on its day.
//!
//! This module only loads and selects rows. The measurement and the update
//! rule live in `ah_account_limits::plan_cost`, which takes the numbers a row
//! gives it and nothing else, so that crate need not depend on this one.

use std::collections::BTreeMap;

use chrono::NaiveDate;
use serde::Deserialize;

/// The priors compiled into the binary.
pub const BUILTIN_PLAN_PRIORS: &str = include_str!("../data/plan-capacity-priors.toml");

/// The window kinds the priors are written for. A row with any other kind is
/// refused at load time, so a typo cannot silently create a window nobody reads.
pub const PRIOR_WINDOWS: &[&str] = &["rolling_5h", "weekly"];

/// The mean number of days in a month, as `weekly: 4.35` implies
/// (30.45 / 7). Used to turn a window's price into a month's worth.
pub const MONTH_DAYS: f64 = 30.45;

/// Why the priors file was refused.
#[derive(Debug, thiserror::Error)]
pub enum PlanPriorsError {
    #[error("plan-capacity-priors.toml does not parse: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("prior row {index} ({plan}/{window}): {reason}")]
    InvalidRow {
        index: usize,
        plan: String,
        window: String,
        reason: String,
    },
    #[error("prior row {index}: effective_from {value:?} is not a date (YYYY-MM-DD)")]
    BadDate { index: usize, value: String },
}

/// One dated prior row, as written in the file.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PlanPriorRow {
    pub provider: String,
    pub plan: String,
    /// The plan's price per month, USD. The default for an account whose
    /// own `plan_price_usd_month` is unset.
    pub plan_price_usd_month: f64,
    pub model_class: String,
    /// `rolling_5h` or `weekly`.
    pub window: String,
    /// The 5th, 50th and 95th percentiles of K, API-equivalent USD.
    pub low: f64,
    pub median: f64,
    pub high: f64,
    /// `reported` (a source measured it) or `inferred`.
    pub basis: String,
    pub confidence: String,
    /// Accounts behind a reported figure, when a source states it.
    #[serde(default)]
    pub n: Option<u32>,
    pub cache_mix: String,
    pub model_mix: String,
    /// The day the row took effect, `YYYY-MM-DD`, as written.
    pub effective_from: String,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub note: String,
}

impl PlanPriorRow {
    /// The day the row took effect.
    pub fn effective_day(&self) -> Option<NaiveDate> {
        NaiveDate::parse_from_str(&self.effective_from, "%Y-%m-%d").ok()
    }
}

/// One entry of `[weights.<provider>]`. The file mixes three shapes, so the
/// entry is untagged; a shape that matches none is a parse error.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum WeightEntry {
    /// How much of a window one token of the class uses, relative to the
    /// row's class; `cap` limits the class's share of the window.
    Limit {
        limit_per_token: f64,
        #[serde(default)]
        cap: Option<f64>,
    },
    /// A class whose value per limit is that of another class.
    Alias { value_per_limit_as: String },
    /// Included-usage multipliers of the speed modes.
    Speed { fast: f64, ultrafast: f64 },
}

#[derive(Debug, Deserialize)]
struct RawFile {
    version: String,
    researched: String,
    #[serde(default)]
    sources: BTreeMap<String, String>,
    #[serde(default)]
    prior: Vec<PlanPriorRow>,
    #[serde(default)]
    weights: BTreeMap<String, BTreeMap<String, WeightEntry>>,
}

/// The loaded priors: the rows in file order, their version and the weights.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanPriors {
    version: String,
    researched: String,
    sources: BTreeMap<String, String>,
    rows: Vec<PlanPriorRow>,
    weights: BTreeMap<String, BTreeMap<String, WeightEntry>>,
}

impl PlanPriors {
    /// The priors compiled into the binary, validated.
    pub fn builtin() -> Result<Self, PlanPriorsError> {
        Self::from_toml_str(BUILTIN_PLAN_PRIORS)
    }

    /// Parses and validates a priors file. Every row must have
    /// `0 < low <= median <= high`, a known window kind and a date.
    pub fn from_toml_str(source: &str) -> Result<Self, PlanPriorsError> {
        let raw: RawFile = toml::from_str(source)?;
        for (index, row) in raw.prior.iter().enumerate() {
            let invalid = |reason: &str| PlanPriorsError::InvalidRow {
                index,
                plan: row.plan.clone(),
                window: row.window.clone(),
                reason: reason.to_string(),
            };
            if !(row.low > 0.0 && row.low <= row.median && row.median <= row.high) {
                return Err(invalid(
                    "percentiles must satisfy 0 < low <= median <= high",
                ));
            }
            if !PRIOR_WINDOWS.contains(&row.window.as_str()) {
                return Err(invalid("window must be rolling_5h or weekly"));
            }
            if row.plan_price_usd_month.is_nan() || row.plan_price_usd_month < 0.0 {
                return Err(invalid("plan_price_usd_month must not be negative"));
            }
            if row.effective_day().is_none() {
                return Err(PlanPriorsError::BadDate {
                    index,
                    value: row.effective_from.clone(),
                });
            }
        }
        Ok(Self {
            version: raw.version,
            researched: raw.researched,
            sources: raw.sources,
            rows: raw.prior,
            weights: raw.weights,
        })
    }

    /// The file's version string (`version = "2026-11-04.1"`).
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The date the file was researched.
    pub fn researched(&self) -> &str {
        &self.researched
    }

    /// Source keys to URLs, as the file names them.
    pub fn sources(&self) -> &BTreeMap<String, String> {
        &self.sources
    }

    /// Every row, in file order.
    pub fn rows(&self) -> &[PlanPriorRow] {
        &self.rows
    }

    /// The weight of `class` under `provider`, when the file gives one.
    pub fn weight(&self, provider: &str, class: &str) -> Option<&WeightEntry> {
        self.weights.get(provider)?.get(class)
    }

    /// The row in force for `(provider, plan, model_class, window)` on `on`:
    /// the latest row whose `effective_from` is on or before that day. `None`
    /// when no row has taken effect yet, or none exists for the key; the
    /// caller then derives a prior from [`Self::weight`] or has none.
    pub fn row_in_force(
        &self,
        provider: &str,
        plan: &str,
        model_class: &str,
        window: &str,
        on: NaiveDate,
    ) -> Option<&PlanPriorRow> {
        self.rows
            .iter()
            .filter(|row| {
                row.provider == provider
                    && row.plan == plan
                    && row.model_class == model_class
                    && row.window == window
            })
            .filter_map(|row| row.effective_day().filter(|day| *day <= on).map(|day| (day, row)))
            .max_by_key(|(day, _)| *day)
            .map(|(_, row)| row)
    }
}

/// The Claude plan row an account's recorded plan tier is priced by, and
/// whether that row is an assumption (operator decision, 2026-11-15, relayed
/// by the manager; `specs/Credentials-Management.md` § Plan cost).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaudePlanChoice {
    /// The row's `plan`: `claude-pro`, `claude-max` or `claude-ultra`.
    pub plan: &'static str,
    /// `true` only for a bare `max` with no other evidence, which the rule
    /// prices as Claude Max by default. Every surface marks it as an assumed
    /// tier.
    pub assumed_tier: bool,
}

/// The Claude plan row for a recorded plan tier. The spellings are those of
/// `ah_account_limits`' `ClaudePlanTier`: `pro`; `max_5x` and
/// `default_claude_max_5x` (Max); `max_20x`, `default_claude_max_20x` and
/// `ultra` (Ultra). A bare `max` spans both Max plans, so it is priced as
/// Claude Max and marked as an assumed tier. Any other label is unpriced
/// (`None`), until the operator decides its row.
pub fn claude_plan_for(plan_tier: &str) -> Option<ClaudePlanChoice> {
    let plan_row = |plan, assumed_tier| Some(ClaudePlanChoice { plan, assumed_tier });
    match plan_tier.trim() {
        "pro" => plan_row("claude-pro", false),
        "max_5x" | "default_claude_max_5x" => plan_row("claude-max", false),
        "max_20x" | "default_claude_max_20x" | "ultra" => plan_row("claude-ultra", false),
        "max" => plan_row("claude-max", true),
        _ => None,
    }
}

/// The plan's price per month an account is priced at: the account's own
/// `plan_price_usd_month` when it is set, else the prior row's price.
pub fn plan_price_usd_month(account_price: Option<f64>, row: Option<&PlanPriorRow>) -> Option<f64> {
    account_price.or_else(|| row.map(|row| row.plan_price_usd_month))
}

/// How many windows of `window` kind fit in a month: `weekly` is 4.35.
/// `None` for a kind without a fixed length.
pub fn windows_per_month(window: &str) -> Option<f64> {
    match window {
        "weekly" => Some(MONTH_DAYS / 7.0),
        "rolling_5h" => Some(MONTH_DAYS * 24.0 / 5.0),
        _ => None,
    }
}

/// The prior of a class with no row of its own, derived from the row of
/// `row_class` by the file's `[weights]` (`specs/Credentials-Management.md`
/// § Plan cost): `K_class = K_row x (price of class / price of row class) /
/// limit_per_token`. `price_ratio` is that price quotient, which the caller
/// computes from the price table; the three percentiles scale alike.
pub fn derived_prior(
    row: &PlanPriorRow,
    limit_per_token: f64,
    price_ratio: f64,
) -> Option<(f64, f64, f64)> {
    if !(limit_per_token > 0.0 && price_ratio > 0.0) {
        return None;
    }
    let scale = price_ratio / limit_per_token;
    Some((row.low * scale, row.median * scale, row.high * scale))
}

#[cfg(test)]
#[path = "plan_priors_tests.rs"]
mod tests;
