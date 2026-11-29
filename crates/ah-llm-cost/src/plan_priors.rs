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

/// The hypotheses of how a provider meters its accounts
/// (`ah_account_limits::meter_weights::Hypothesis::id`;
/// `specs/Credentials-Management.md` § Plan cost, "Mix rescale, the
/// hypotheses"). This crate does not depend on that one, so the ids are
/// listed here, and a test holds them to `Hypothesis::ALL`.
pub const METER_HYPOTHESES: &[&str] = &["H1", "H2", "H3", "H3c", "H4"];
/// The hypotheses under which every account of the provider shares the
/// weights (`Hypothesis::weights_shared_by_provider`): the only ones one
/// `[[meter_weights]]` entry per provider and window can state.
pub const RECORDABLE_METER_HYPOTHESES: &[&str] = &["H1", "H2", "H4"];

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
    #[error("meter_weights entry {index} ({provider}/{window}): {reason}")]
    InvalidMeterWeights {
        index: usize,
        provider: String,
        window: String,
        reason: String,
    },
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
    /// The share of the input the sources measured that was read from the
    /// cache, 0 to 1: the numeric form of `cache_mix`, which the mix rescale
    /// reads (`crate::mix_rescale`). `None` when the sources state no share;
    /// such a row's prior cannot be rescaled and stays `unrescaled`.
    #[serde(default)]
    pub cache_share: Option<f64>,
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

/// One fitted weight of a [`MeterWeights`] entry, relative to uncached input.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct MeterKindWeight {
    pub weight: f64,
    /// The half-width of the fit's 90% bootstrap interval.
    pub spread: f64,
}

/// One dated set of the window meter's weights per token kind for one
/// provider's window kind (`[[meter_weights]]`), as the fit of
/// `ah_account_limits::meter_weights` gave them from the fleet's own series
/// under the hypothesis the evidence supports
/// (`specs/Credentials-Management.md` § Plan cost, "Mix rescale"). Like a
/// prior row, a new fit is a new entry with a later `effective_from`, never
/// an edit. A kind the fit's data never served has no weight.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct MeterWeights {
    /// The `provider` of the prior rows the weights rescale.
    pub provider: String,
    /// `rolling_5h` or `weekly`.
    pub window: String,
    /// The day the weights took effect, `YYYY-MM-DD`.
    pub effective_from: String,
    /// The hypothesis the evidence supports ([`METER_HYPOTHESES`]): `H1`,
    /// `H2` or `H4` ([`RECORDABLE_METER_HYPOTHESES`]), the hypotheses under which every account of the provider shares
    /// the weights, which is what one entry per provider and window states.
    /// The loader refuses an entry without one or naming another, so no
    /// weights reach the rescale without a recorded hypothesis.
    #[serde(default)]
    pub hypothesis: String,
    /// The comparison that supports the hypothesis, as the fit reported it
    /// (`PoolReport::evidence`: each hypothesis' ΔBIC and held-out error,
    /// and the verdict). Refused when empty.
    #[serde(default)]
    pub evidence: String,
    /// What the fit read: the recorded-series fixture and its time range.
    pub fitted_from: String,
    /// Accounts and usable increments behind the fit.
    pub accounts: u32,
    pub increments: u32,
    /// The reference kind: weight 1, spread 0.
    pub input: MeterKindWeight,
    #[serde(default)]
    pub output: Option<MeterKindWeight>,
    #[serde(default)]
    pub cache_read: Option<MeterKindWeight>,
    #[serde(default)]
    pub cache_creation: Option<MeterKindWeight>,
}

impl MeterWeights {
    /// The day the weights took effect.
    pub fn effective_day(&self) -> Option<NaiveDate> {
        NaiveDate::parse_from_str(&self.effective_from, "%Y-%m-%d").ok()
    }

    fn kinds(&self) -> [(&'static str, Option<&MeterKindWeight>); 4] {
        [
            ("input", Some(&self.input)),
            ("output", self.output.as_ref()),
            ("cache_read", self.cache_read.as_ref()),
            ("cache_creation", self.cache_creation.as_ref()),
        ]
    }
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
    #[serde(default)]
    meter_weights: Vec<MeterWeights>,
}

/// The loaded priors: the rows in file order, their version and the weights.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanPriors {
    version: String,
    researched: String,
    sources: BTreeMap<String, String>,
    rows: Vec<PlanPriorRow>,
    weights: BTreeMap<String, BTreeMap<String, WeightEntry>>,
    meter_weights: Vec<MeterWeights>,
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
            if row.cache_share.is_some_and(|share| !(0.0..=1.0).contains(&share)) {
                return Err(invalid("cache_share must be between 0 and 1"));
            }
        }
        for (index, entry) in raw.meter_weights.iter().enumerate() {
            let invalid = |reason: &str| PlanPriorsError::InvalidMeterWeights {
                index,
                provider: entry.provider.clone(),
                window: entry.window.clone(),
                reason: reason.to_string(),
            };
            if !PRIOR_WINDOWS.contains(&entry.window.as_str()) {
                return Err(invalid("window must be rolling_5h or weekly"));
            }
            if entry.effective_day().is_none() {
                return Err(invalid("effective_from is not a date (YYYY-MM-DD)"));
            }
            let hypothesis = entry.hypothesis.trim();
            if !METER_HYPOTHESES.contains(&hypothesis) {
                return Err(invalid(
                    "hypothesis must name the hypothesis the evidence supports (H1, H2 or H4)",
                ));
            }
            if !RECORDABLE_METER_HYPOTHESES.contains(&hypothesis) {
                return Err(invalid(&format!(
                    "under {hypothesis} the weights differ between the provider's accounts; the \
                     rescale is specified only for weights the provider's accounts share (H1, H2, H4)"
                )));
            }
            if entry.evidence.trim().is_empty() {
                return Err(invalid(
                    "evidence must state the comparison that supports the hypothesis",
                ));
            }
            if entry.input.weight != 1.0 || entry.input.spread != 0.0 {
                return Err(invalid("input is the reference kind: weight 1, spread 0"));
            }
            for (kind, weight) in entry.kinds() {
                let Some(weight) = weight else { continue };
                let valid = weight.weight.is_finite()
                    && weight.weight >= 0.0
                    && weight.spread.is_finite()
                    && weight.spread >= 0.0;
                if !valid {
                    return Err(invalid(&format!(
                        "{kind}: weight and spread must be finite and not negative"
                    )));
                }
            }
        }
        Ok(Self {
            version: raw.version,
            researched: raw.researched,
            sources: raw.sources,
            rows: raw.prior,
            weights: raw.weights,
            meter_weights: raw.meter_weights,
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

    /// The meter weights in force for `provider`'s `window` kind on `on`: the
    /// entry with the latest `effective_from` on or before that day. `None`
    /// when no fit has been recorded, so the prior is not rescaled.
    pub fn meter_weights_in_force(
        &self,
        provider: &str,
        window: &str,
        on: NaiveDate,
    ) -> Option<&MeterWeights> {
        self.meter_weights
            .iter()
            .filter(|entry| entry.provider == provider && entry.window == window)
            .filter_map(|entry| {
                entry.effective_day().filter(|day| *day <= on).map(|day| (day, entry))
            })
            .max_by_key(|(day, _)| *day)
            .map(|(_, entry)| entry)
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

/// Whether the operator has confirmed a plan-tier mapping
/// (`specs/Credentials-Management.md` § Plan cost, "Plan rows by plan tier").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MappingStatus {
    /// The operator decided or confirmed the mapping.
    Confirmed,
    /// Mapped without asking: by the provider's own naming of the plan
    /// (operator decision of 2026-11-23), or the default for an ambiguous
    /// label. Every surface marks it as assumed until the operator confirms
    /// it, which moves the entry to [`MappingStatus::Confirmed`].
    Assumed,
}

/// One recorded plan tier and the prior row it is priced by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanMapping {
    /// The account's limit provider (`AccountLimits::limit_provider`):
    /// `anthropic`, `openai-chatgpt`, ...
    pub limit_provider: &'static str,
    /// The recorded `plan_tier` label.
    pub label: &'static str,
    /// The `provider` of the prior rows.
    pub provider: &'static str,
    /// The `plan` of the prior rows.
    pub plan: &'static str,
    pub status: MappingStatus,
    /// The evidence the mapping rests on, as the spec records it.
    pub source: &'static str,
}

/// The source of the Claude mappings the operator decided on 2026-11-15.
const CLAUDE_RULE: &str = "operator decision, 2026-11-15";
/// The source of the bare `max` default.
const CLAUDE_BARE_MAX: &str =
    "operator decision, 2026-11-15: a bare max with no other evidence is priced as Claude Max";
/// The source of the ChatGPT mappings. The usage API answers with a bare
/// `plan_type`; what ties each value to a priced plan is the name OpenAI's own
/// Codex client displays for it (`codex-rs/tui/src/subscription.rs` of
/// openai/codex at f69c660a83, 2026-11-05: `plus` "Plus", `prolite` "Pro 100",
/// `pro` "Pro 200", `promax` "Pro 500"; <https://github.com/openai/codex>).
/// That is the provider's client, not its plan page or its API, so it is
/// weaker evidence than § Plan cost asks for to map a label without asking:
/// these mappings stay [`MappingStatus::Assumed`] until the operator confirms
/// them.
const CODEX_CLIENT: &str = "OpenAI's Codex client's display name for the usage API's plan_type (openai/codex codex-rs/tui/src/subscription.rs, f69c660a83), not the plan page or the API: assumed until the operator confirms it";

/// Every recorded plan tier that is priced, and its prior row
/// (`specs/Credentials-Management.md` § Plan cost, "Claude plan rows ... and
/// plan tiers mapped by evidence",
/// which lists the same entries with their sources). A label not listed is
/// unpriced. A new label is added here when the provider's own plan page or
/// API names the plan unambiguously, as [`MappingStatus::Assumed`] with its
/// source (operator decision of 2026-11-23).
pub const PLAN_MAPPINGS: &[PlanMapping] = &[
    PlanMapping {
        limit_provider: "anthropic",
        label: "pro",
        provider: "anthropic",
        plan: "claude-pro",
        status: MappingStatus::Confirmed,
        source: CLAUDE_RULE,
    },
    PlanMapping {
        limit_provider: "anthropic",
        label: "max_5x",
        provider: "anthropic",
        plan: "claude-max",
        status: MappingStatus::Confirmed,
        source: CLAUDE_RULE,
    },
    PlanMapping {
        limit_provider: "anthropic",
        label: "default_claude_max_5x",
        provider: "anthropic",
        plan: "claude-max",
        status: MappingStatus::Confirmed,
        source: CLAUDE_RULE,
    },
    PlanMapping {
        limit_provider: "anthropic",
        label: "max_20x",
        provider: "anthropic",
        plan: "claude-ultra",
        status: MappingStatus::Confirmed,
        source: CLAUDE_RULE,
    },
    PlanMapping {
        limit_provider: "anthropic",
        label: "default_claude_max_20x",
        provider: "anthropic",
        plan: "claude-ultra",
        status: MappingStatus::Confirmed,
        source: CLAUDE_RULE,
    },
    PlanMapping {
        limit_provider: "anthropic",
        label: "ultra",
        provider: "anthropic",
        plan: "claude-ultra",
        status: MappingStatus::Confirmed,
        source: CLAUDE_RULE,
    },
    // A bare `max` spans both Max plans: priced as Claude Max, and assumed.
    PlanMapping {
        limit_provider: "anthropic",
        label: "max",
        provider: "anthropic",
        plan: "claude-max",
        status: MappingStatus::Assumed,
        source: CLAUDE_BARE_MAX,
    },
    PlanMapping {
        limit_provider: "openai-chatgpt",
        label: "plus",
        provider: "openai",
        plan: "chatgpt-plus",
        status: MappingStatus::Assumed,
        source: CODEX_CLIENT,
    },
    PlanMapping {
        limit_provider: "openai-chatgpt",
        label: "prolite",
        provider: "openai",
        plan: "chatgpt-pro-100",
        status: MappingStatus::Assumed,
        source: CODEX_CLIENT,
    },
    PlanMapping {
        limit_provider: "openai-chatgpt",
        label: "pro",
        provider: "openai",
        plan: "chatgpt-pro-200",
        status: MappingStatus::Assumed,
        source: CODEX_CLIENT,
    },
    PlanMapping {
        limit_provider: "openai-chatgpt",
        label: "promax",
        provider: "openai",
        plan: "chatgpt-pro-500",
        status: MappingStatus::Assumed,
        source: CODEX_CLIENT,
    },
];

/// The prior row an account's recorded plan tier is priced by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanChoice {
    /// The rows' `provider`.
    pub provider: &'static str,
    /// The rows' `plan`, `claude-max` or `chatgpt-plus`, say.
    pub plan: &'static str,
    /// The mapping is assumed, not confirmed by the operator. Every surface
    /// marks it (`assumed tier`).
    pub assumed_tier: bool,
    /// The evidence the mapping rests on.
    pub source: &'static str,
}

/// The prior row for an account of `limit_provider` whose recorded plan tier
/// is `plan_tier`, by [`PLAN_MAPPINGS`]; `None` for an unpriced label.
pub fn plan_for(limit_provider: &str, plan_tier: &str) -> Option<PlanChoice> {
    let (provider, label) = (limit_provider.trim(), plan_tier.trim());
    PLAN_MAPPINGS
        .iter()
        .find(|mapping| mapping.limit_provider == provider && mapping.label == label)
        .map(|mapping| PlanChoice {
            provider: mapping.provider,
            plan: mapping.plan,
            assumed_tier: mapping.status == MappingStatus::Assumed,
            source: mapping.source,
        })
}

/// The speed mode of a series the oracle prices.
pub const STANDARD_MODE: &str = "standard";
/// The fast speed mode.
pub const FAST_MODE: &str = "fast";

/// One series of a plan with a prior: a model class in a speed mode, and the
/// prior's percentiles (low, median, high) of `K`, API-equivalent USD.
#[derive(Debug, Clone, PartialEq)]
pub struct SeriesPrior {
    pub class: String,
    pub mode: &'static str,
    pub prior: (f64, f64, f64),
    /// The prior is derived from another series' row by `[weights]`, not
    /// written as a row of its own.
    pub derived: bool,
    /// The cache share of the row the prior comes from
    /// ([`PlanPriorRow::cache_share`]), which the mix rescale starts from.
    pub cache_share: Option<f64>,
}

/// The family of a `[weights]` key: `opus-5.5` is `opus`, `sonnet-5.5` is
/// `sonnet`, the class names `crate::plan_worth::model_class` gives.
fn weight_family(key: &str) -> &str {
    let bytes = key.as_bytes();
    (1..bytes.len())
        .find(|&at| bytes[at - 1] == b'-' && bytes[at].is_ascii_digit())
        .map_or(key, |at| &key[..at - 1])
}

/// Every series of `(provider, plan)` that has a prior for `window` on `on`
/// (`specs/Credentials-Management.md` § Plan cost, "Series"):
///
/// - each row in force, in the standard mode;
/// - each class whose `[weights]` entry says its value per limit is that of
///   another class (`value_per_limit_as`), with that class's row: Claude
///   Sonnet takes the Opus row (the same API-equivalent per window);
/// - the fast mode of each of those, where the provider's `[weights]` give
///   a speed multiplier and the price table prices none of the provider's
///   models in fast mode: a fast request then costs what a standard one
///   costs in API-equivalent dollars and uses `fast` times the window, so
///   its prior is the standard one over `fast` (ChatGPT plans, 2.5).
///
/// A class whose `[weights]` entry is a `limit_per_token` needs the price
/// ratio of two models the class names do not fix, and has no series here.
pub fn prior_series(
    priors: &PlanPriors,
    table: &crate::PriceTable,
    provider: &str,
    plan: &str,
    window: &str,
    on: NaiveDate,
) -> Vec<SeriesPrior> {
    let mut series: Vec<SeriesPrior> = Vec::new();
    let rows: Vec<&PlanPriorRow> = priors
        .rows()
        .iter()
        .filter(|row| row.provider == provider && row.plan == plan && row.window == window)
        .filter_map(|row| priors.row_in_force(provider, plan, &row.model_class, window, on))
        .collect();
    for row in rows {
        if series.iter().any(|known| known.class == row.model_class) {
            continue;
        }
        series.push(SeriesPrior {
            class: row.model_class.clone(),
            mode: STANDARD_MODE,
            prior: (row.low, row.median, row.high),
            derived: false,
            cache_share: row.cache_share,
        });
    }
    if let Some(weights) = priors.weights.get(provider) {
        for (key, entry) in weights {
            let WeightEntry::Alias { value_per_limit_as } = entry else {
                continue;
            };
            let class = weight_family(key);
            let target = weight_family(value_per_limit_as);
            if series.iter().any(|known| known.class == class) {
                continue;
            }
            let Some((prior, cache_share)) = series
                .iter()
                .find(|known| known.class == target && known.mode == STANDARD_MODE)
                .map(|known| (known.prior, known.cache_share))
            else {
                continue;
            };
            series.push(SeriesPrior {
                class: class.to_string(),
                mode: STANDARD_MODE,
                prior,
                derived: true,
                cache_share,
            });
        }
        let fast_unpriced = table
            .providers
            .iter()
            .filter(|prices| prices.id == provider)
            .all(|prices| prices.models.iter().all(|model| model.fast.is_none()));
        let speed = weights.values().find_map(|entry| match entry {
            WeightEntry::Speed { fast, .. } => Some(*fast),
            _ => None,
        });
        if let Some(fast) = speed.filter(|fast| *fast > 0.0 && fast_unpriced) {
            let standard: Vec<SeriesPrior> = series.clone();
            for known in standard {
                let (low, median, high) = known.prior;
                series.push(SeriesPrior {
                    class: known.class,
                    mode: FAST_MODE,
                    prior: (low / fast, median / fast, high / fast),
                    derived: true,
                    cache_share: known.cache_share,
                });
            }
        }
    }
    series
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
