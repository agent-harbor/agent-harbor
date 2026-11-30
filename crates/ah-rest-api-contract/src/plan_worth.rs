// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire contract of the plan-worth listing,
//! `GET /api/v1/account-limits/plan-worth` (`specs/Account-Limits-Dashboard.md`
//! AL-AREQ12; `specs/REST-Service/API.md` § "Plan worth";
//! `specs/Credentials-Management.md` § Plan cost; milestones M6 and M6b of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! One row per account, model class and speed mode that the plan-cost oracle
//! prices: a series with a prior or with window observations. The server
//! computes the rows with `ah_account_limits::plan_cost`; this module only
//! names the wire shape. Field names are snake_case, as the route has served
//! them since M6; the fields M6b added are read with defaults from a server
//! that predates them.

use serde::{Deserialize, Serialize};

fn standard_mode() -> String {
    "standard".to_string()
}

/// One plan-worth row: one account's plan for one model class in one speed
/// mode, with its estimate of `K`, its basis and the month's worth.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanWorthRow {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The account's registry name, which a usage record may name it by
    /// (empty from a server that predates it).
    #[serde(default)]
    pub account_name: String,
    /// The prior rows' provider, `anthropic`, `openai`, ... (empty from a
    /// server that predates it).
    #[serde(default)]
    pub provider: String,
    /// The prior rows' plan, `claude-max` or `chatgpt-plus`, say.
    pub plan: String,
    /// The plan-tier mapping is assumed, not confirmed by the operator: a
    /// bare `max` priced as Claude Max, or a label mapped by the provider's
    /// own naming of the plan. Every surface marks it.
    pub assumed_tier: bool,
    /// The evidence the plan-tier mapping rests on.
    #[serde(default)]
    pub mapping_source: String,
    /// `opus`, `sonnet`, `sol`, ...
    pub model_class: String,
    /// `standard` or `fast`.
    #[serde(default = "standard_mode")]
    pub mode: String,
    /// The window the worth is for (`weekly`).
    pub window: String,
    pub plan_price_usd_month: f64,
    /// The point estimate `K`, API-equivalent USD of one full window.
    pub k_usd: f64,
    /// The 90% interval of `K`.
    pub k_interval_90_usd: (f64, f64),
    /// `prior`, `blended` or `measured`.
    pub state: String,
    /// The prior is used without the rescale to the account's cache mix,
    /// which milestone M6c fits: true on a `prior`-state row.
    #[serde(default)]
    pub unrescaled: bool,
    /// The series' prior is derived from another series' row by the priors'
    /// `[weights]` (Claude Sonnet from the Opus row, a ChatGPT plan's fast
    /// mode), not written as a row of its own; false also when the series
    /// has no prior.
    #[serde(default)]
    pub prior_derived: bool,
    /// Usable window observations behind the measurement.
    pub observations: usize,
    /// `K` times the windows of the kind in a month: what a month of the plan
    /// is worth, API-equivalent USD.
    pub worth_month_usd: f64,
    /// `worth_month_usd` per dollar of the plan's price.
    pub worth_per_dollar: Option<f64>,
}

/// The plan-worth listing: every priced series of every account, with the
/// time it was computed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanWorthList {
    pub now_ms: i64,
    pub rows: Vec<PlanWorthRow>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A row from a server that predates M6b reads with the defaults: the
    /// standard mode, no provider, not unrescaled.
    #[test]
    fn a_row_without_the_m6b_fields_reads_with_defaults() {
        let row: PlanWorthRow = serde_json::from_value(serde_json::json!({
            "account_id": "claude:work", "plan": "claude-max", "assumed_tier": true,
            "model_class": "opus", "window": "weekly", "plan_price_usd_month": 100.0,
            "k_usd": 775.0, "k_interval_90_usd": [520.0, 1316.0], "state": "prior",
            "observations": 0, "worth_month_usd": 3371.0, "worth_per_dollar": 33.7,
        }))
        .expect("an M6 row");
        assert_eq!(row.mode, "standard");
        assert_eq!((row.provider.as_str(), row.account_name.as_str()), ("", ""));
        assert!(!row.unrescaled && !row.prior_derived);
        assert_eq!(row.k_interval_90_usd, (520.0, 1316.0));
    }
}
