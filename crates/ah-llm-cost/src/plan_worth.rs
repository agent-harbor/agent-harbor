// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The served requests the plan-cost oracle reads (`specs/Credentials-Management.md`
//! § Plan cost; `specs/Account-Limits-Dashboard.md` AL-AREQ12).
//!
//! Each usage record of an account becomes one [`ServedRequest`]: its
//! API-equivalent USD from [`crate::session_cost::request_cost`] (the same
//! figure the cost meter shows), its model class and its speed mode. This
//! module holds no fit and no prior; the estimate is `ah_account_limits::plan_cost`,
//! and the join with the stored window readings is the server's.

use ah_domain_types::model_defaults::identifiers;

use crate::live_usage::UsageRecord;
use crate::mix_rescale::{RequestMix, request_mix};
use crate::prices::{PriceTable, PricingModifiers};
use crate::session_cost::request_cost;

/// The class of a request whose model belongs to no class the priors describe.
/// Its traffic still moves the window, so the fit must see it: an increment
/// that shares it with a described class is excluded as mixed
/// (`specs/Credentials-Management.md` § Plan cost, "Class and mode weighting").
pub const OTHER_CLASS: &str = "other";

/// The class of the priors' rows for a model id, or `None` when the model
/// belongs to no class the priors describe.
///
/// The mapping is by the family name in the id, as the price table's rows are
/// named by family: `opus` (Claude Opus), `sonnet` (Claude Sonnet, whose prior
/// is derived from the Opus row, `crate::plan_priors::prior_series`), `sol`
/// (GPT-6 Sol), `gemini-pro` (Gemini Pro), `grok-build` (Grok Build).
pub fn model_class(model: &str) -> Option<&'static str> {
    let model = model.to_ascii_lowercase();
    if model.contains(identifiers::OPUS) {
        Some(identifiers::OPUS)
    } else if model.contains(identifiers::SONNET) {
        Some(identifiers::SONNET)
    } else if model.contains(identifiers::GPT_6_SOL) || model.starts_with("sol") {
        Some("sol")
    } else if model.contains("gemini") && model.contains("pro") {
        Some("gemini-pro")
    } else if model.contains(identifiers::GROK_BUILD) {
        Some(identifiers::GROK_BUILD)
    } else {
        None
    }
}

/// The speed mode of a request's usage: `fast` when it reports the fast
/// speed, else `standard` (`crate::plan_priors::FAST_MODE`, `STANDARD_MODE`).
pub fn speed_mode(usage: &ah_domain_types::TokenUsage) -> &'static str {
    if PricingModifiers::from_usage(usage).fast {
        crate::plan_priors::FAST_MODE
    } else {
        crate::plan_priors::STANDARD_MODE
    }
}

/// One served request, priced and classed, for one account.
#[derive(Debug, Clone, PartialEq)]
pub struct ServedRequest {
    /// The account that served it (`<agent>:<name>`).
    pub account: String,
    /// When it completed, Unix milliseconds.
    pub at_ms: u64,
    /// API-equivalent USD of the request.
    pub usd: f64,
    /// The model class (see [`model_class`]), or [`OTHER_CLASS`].
    pub class: &'static str,
    /// `fast` or `standard`.
    pub mode: &'static str,
    /// Its tokens by kind and their rates, which the prior's mix rescale
    /// reads (`crate::mix_rescale`); `None` when the table has no rates for it.
    pub mix: Option<RequestMix>,
}

/// The served request of one usage record: `None` when the record names no
/// account, has no usage, or the price table does not price it (an unpriced
/// request has no API-equivalent figure to fit). A model in no described class
/// is kept as [`OTHER_CLASS`], so its window movement is not read as drain.
pub fn served_request(record: &UsageRecord, table: &PriceTable) -> Option<ServedRequest> {
    let account = record.account.clone()?;
    let class = model_class(&record.model).unwrap_or(OTHER_CLASS);
    let usage = record.usage.as_ref()?;
    let usd = request_cost(record, table).api_equivalent?;
    let mode = speed_mode(usage);
    Some(ServedRequest {
        account,
        at_ms: record.completed_at_ms,
        usd,
        class,
        mode,
        mix: request_mix(record, table),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_cost::{PlanRealCost, plan_real_cost};

    #[test]
    fn plan_real_cost_is_the_share_of_a_window_times_the_price_per_window() {
        let plan = PlanRealCost {
            k_usd: 800.0,
            price_per_window_usd: 100.0 / (30.45 / 7.0),
        };
        let cost = plan_real_cost(8.0, plan).unwrap();
        assert!((cost - 0.01 * plan.price_per_window_usd).abs() < 1e-12);
        assert_eq!(
            plan_real_cost(
                1.0,
                PlanRealCost {
                    k_usd: 0.0,
                    price_per_window_usd: 1.0
                }
            ),
            None
        );
        assert_eq!(plan_real_cost(f64::NAN, plan), None);
    }

    #[test]
    fn model_families_map_to_the_prior_classes() {
        assert_eq!(model_class("claude-opus-5-5-20261001"), Some("opus"));
        assert_eq!(model_class("gpt-6-sol"), Some("sol"));
        assert_eq!(model_class("gemini-3.1-pro-preview"), Some("gemini-pro"));
        assert_eq!(model_class("grok-build-0.1"), Some("grok-build"));
        assert_eq!(model_class("claude-sonnet-5-5"), Some("sonnet"));
        assert_eq!(model_class("claude-haiku-4-5"), None);
    }
}
