// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[fleet-balance]`: the settings of the fleet balance model
//! (`specs/Fleet-Balance/Balance-Model.md`, Inference supply `I`, "Decided
//! 2026-11-27").
//!
//! ```toml
//! [fleet-balance]
//! burn-prior.five-hour = 0.10   # window fraction per session-hour
//! burn-prior.weekly = 0.02
//! ```
//!
//! The burn priors are `burn_per_session_w` **until it is measured**: the
//! fraction of a window one session uses per hour, for the account's
//! `rolling_5h` and `weekly` windows. They are read from the host's own
//! layers by the daemon, whose server computes the balance
//! (`ah-cli`'s `daemon::serve::configured_fleet_balance_priors`), as `[inbox]`
//! is. A number that is not positive and finite (`0`, `-0.1`) is reported
//! naming its key, and that key's default applies. The section is in the
//! configuration schema (`config_core::SchemaRoot`, closed by
//! `deny_unknown_fields`), so an unknown key (`burn-prior.fivehour`) or a
//! value that is not a number fails the schema validation of the whole
//! configuration load, as in any other closed section, rather than being
//! reported and skipped.
//!
//! The section is its own top-level table because `fleet` is already the
//! `[[fleet]]` array of tables (`specs/Configuration.md`), which TOML cannot
//! also make a table.

use serde::{Deserialize, Serialize};

/// The default `burn-prior.five-hour`: one session alone uses a 5-hour
/// window in 10 hours. A prior until measured.
pub const DEFAULT_BURN_PRIOR_FIVE_HOUR: f64 = 0.10;

/// The default `burn-prior.weekly`: one session alone uses a weekly window
/// in 50 hours. A prior until measured.
pub const DEFAULT_BURN_PRIOR_WEEKLY: f64 = 0.02;

/// `[fleet-balance]` section.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct FleetBalanceConfig {
    /// `burn-prior.*`: the burn priors per window kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burn_prior: Option<BurnPriorConfig>,
}

/// `[fleet-balance.burn-prior]`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct BurnPriorConfig {
    /// The prior of a `rolling_5h` window, in window fractions per
    /// session-hour ([`DEFAULT_BURN_PRIOR_FIVE_HOUR`] when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour: Option<f64>,
    /// The prior of a `weekly` window ([`DEFAULT_BURN_PRIOR_WEEKLY`] when
    /// unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly: Option<f64>,
}

/// The burn priors a configuration resolves to, with the keys whose value
/// could not be used.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedBurnPriors {
    /// `burn-prior.five-hour`.
    pub five_hour: f64,
    /// `burn-prior.weekly`.
    pub weekly: f64,
    /// One message per refused value, naming its key; its default applies.
    pub refused: Vec<String>,
}

impl FleetBalanceConfig {
    /// The `[fleet-balance]` section of a resolved configuration document;
    /// the default section when it has none.
    pub fn from_resolved(resolved: &serde_json::Value) -> Result<Self, String> {
        match resolved.get("fleet-balance") {
            None | Some(serde_json::Value::Null) => Ok(Self::default()),
            Some(section) => serde_json::from_value(section.clone())
                .map_err(|e| format!("invalid [fleet-balance] section: {e}")),
        }
    }

    /// The burn priors: each configured value that is a positive, finite
    /// number, else its default (and a message for a value that is not).
    pub fn burn_priors(&self) -> ResolvedBurnPriors {
        let configured = self.burn_prior.clone().unwrap_or_default();
        let mut refused = Vec::new();
        let mut pick = |key: &str, value: Option<f64>, default: f64| match value {
            None => default,
            Some(v) if v.is_finite() && v > 0.0 => v,
            Some(v) => {
                refused.push(format!(
                    "[fleet-balance] {key} = {v} is not a positive number; using {default}"
                ));
                default
            }
        };
        let five_hour = pick(
            "burn-prior.five-hour",
            configured.five_hour,
            DEFAULT_BURN_PRIOR_FIVE_HOUR,
        );
        let weekly = pick(
            "burn-prior.weekly",
            configured.weekly,
            DEFAULT_BURN_PRIOR_WEEKLY,
        );
        ResolvedBurnPriors {
            five_hour,
            weekly,
            refused,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn priors_of(document: serde_json::Value) -> Result<ResolvedBurnPriors, String> {
        FleetBalanceConfig::from_resolved(&document).map(|section| section.burn_priors())
    }

    #[test]
    fn test_no_section_gives_the_decided_defaults() {
        let priors = priors_of(serde_json::json!({})).expect("no section");
        assert_eq!((priors.five_hour, priors.weekly), (0.10, 0.02));
        assert!(priors.refused.is_empty());
    }

    #[test]
    fn test_a_configured_prior_overrides_its_default_only() {
        let priors = priors_of(serde_json::json!({
            "fleet-balance": { "burn-prior": { "five-hour": 0.25 } }
        }))
        .expect("section");
        assert_eq!((priors.five_hour, priors.weekly), (0.25, 0.02));
        assert!(priors.refused.is_empty());
    }

    #[test]
    fn test_a_malformed_prior_is_reported_and_its_default_applies() {
        let priors = priors_of(serde_json::json!({
            "fleet-balance": { "burn-prior": { "five-hour": -1.0, "weekly": 0.0 } }
        }))
        .expect("section");
        assert_eq!((priors.five_hour, priors.weekly), (0.10, 0.02));
        assert_eq!(priors.refused.len(), 2, "{:?}", priors.refused);
        assert!(
            priors.refused[0].contains("burn-prior.five-hour"),
            "{:?}",
            priors.refused
        );
        assert!(
            priors.refused[1].contains("burn-prior.weekly"),
            "{:?}",
            priors.refused
        );
        // A value of the wrong type, or an unknown key, is an error the
        // reader reports before falling back to the defaults.
        let error = priors_of(serde_json::json!({
            "fleet-balance": { "burn-prior": { "five-hour": "fast" } }
        }))
        .expect_err("a string is not a prior");
        assert!(error.contains("[fleet-balance]"), "{error}");
        let error = priors_of(serde_json::json!({
            "fleet-balance": { "burn-prior": { "five_hour": 0.2 } }
        }))
        .expect_err("the key is kebab-case");
        assert!(error.contains("five_hour"), "{error}");
    }
}
