// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hierarchical spend policy as configuration: the `[spend]` section and its
//! `[spend.departments.<dept>]` and `[org.roles.<role>.budget]` children.
//!
//! The authored shape is specified in
//! [`specs/Spend-Circuit-Breakers.md`] §"Declarative Budget Configuration".
//! This module carries only the typed, validated shapes. Layer merging
//! (monotonic tightening across System, Org DB, Team DB, Repo, User and CLI
//! scopes) lives in `ah-org-context`, which consumes the normalised
//! [`SpendCeilings`] produced here.
//!
//! Every struct is `#[serde(deny_unknown_fields)]`. A misspelled key such as
//! `per_campain_usd` or `daily_usdd` is a parse error, never a silently uncapped
//! policy: a cap that was never read is not a cap.
//!
//! USD caps are authored as floating-point dollars and normalised once, here,
//! to integer microdollars ([`usd_to_microdollars`]), so every later comparison
//! is exact integer arithmetic.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Microdollars per US dollar. A USD cap is stored as
/// `round(usd * MICRODOLLARS_PER_USD)`.
pub const MICRODOLLARS_PER_USD: f64 = 1_000_000.0;

/// Why a spend policy section was refused. Carries the offending key so the
/// refusal names the cap, not just that one exists.
#[derive(Debug, Clone, PartialEq)]
pub enum SpendPolicyError {
    /// A USD cap was negative, non-finite, or too large for the microdollar range.
    InvalidUsd { key: String, value: f64 },
    /// A percentage was outside `0..=100`.
    PercentOutOfRange { key: String, value: u32 },
    /// The soft warning threshold was set above the hard limit, so the warning
    /// could never fire before the breaker trips.
    SoftAboveHard { soft: u8, hard: u8 },
}

/// Convert an authored USD amount to integer microdollars.
///
/// Refuses negative, non-finite, and out-of-range values rather than clamping
/// them: a negative or NaN cap must never be read as "no cap".
pub fn usd_to_microdollars(key: &str, usd: f64) -> Result<u64, SpendPolicyError> {
    // `u64::MAX` microdollars is about 1.8e13 USD; anything at or above that
    // would not round-trip through `f64` exactly, so refuse it.
    const LIMIT: f64 = 18_000_000_000_000.0;
    if !usd.is_finite() || !(0.0..LIMIT).contains(&usd) {
        return Err(SpendPolicyError::InvalidUsd {
            key: key.to_string(),
            value: usd,
        });
    }
    Ok((usd * MICRODOLLARS_PER_USD).round() as u64)
}

/// Validate an authored percentage (`0..=100`).
fn percent(key: &str, value: Option<u8>) -> Result<Option<u8>, SpendPolicyError> {
    match value {
        Some(v) if v > 100 => Err(SpendPolicyError::PercentOutOfRange {
            key: key.to_string(),
            value: v as u32,
        }),
        other => Ok(other),
    }
}

// The two enumerated modes are shared with the ledger and the enforcer, so
// they are defined in `ah-domain-types` and re-exported here under the names
// the configuration has always used.
pub use ah_domain_types::spend::{SubscriptionAccountingMode, UnpricedModelPolicy};

/// One rolling window's authored caps, shared by every scope that can carry
/// them. Each field is optional: an absent key means "this layer does not set
/// it", which is distinct from a zero cap.
///
/// Kept as explicit fields (not `#[serde(flatten)]`) because serde does not
/// support `deny_unknown_fields` together with flatten, and unknown keys must
/// stay fail-closed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct SpendPolicyConfig {
    /// Calendar-day USD cap.
    pub daily_usd: Option<f64>,
    /// Calendar-week USD cap.
    pub weekly_usd: Option<f64>,
    /// Calendar-month USD cap.
    pub monthly_usd: Option<f64>,
    /// Lifecycle USD cap per campaign (task).
    pub per_campaign_usd: Option<f64>,
    /// Lifecycle USD cap per branch (session).
    pub per_branch_usd: Option<f64>,
    /// Calendar-day token cap.
    pub daily_tokens: Option<u64>,
    /// Calendar-week token cap.
    pub weekly_tokens: Option<u64>,
    /// Calendar-month token cap.
    pub monthly_tokens: Option<u64>,
    /// Per-campaign token cap.
    pub per_campaign_tokens: Option<u64>,
    /// Per-branch token cap.
    pub per_branch_tokens: Option<u64>,
    /// Utilization percentage at which the first `SpendWarning` fires (0-100).
    pub soft_warn_percent: Option<u8>,
    /// Utilization percentage at which the circuit breaker trips (0-100).
    pub hard_limit_percent: Option<u8>,
    /// How subscription traffic counts toward USD caps.
    pub subscription_accounting: Option<SubscriptionAccountingMode>,
    /// Optional cap on a subscription account's primary rate-limit window (0-100).
    pub subscription_window_max_percent: Option<u8>,
    /// Policy for models absent from the price table under a USD cap.
    pub unpriced_model_policy: Option<UnpricedModelPolicy>,
    /// Seconds a session paused by budget keeps its idle agent process before
    /// the process is retired (`[spend]` only; default 5400 in
    /// `ah-org-context`; 0 retires it at once).
    pub paused_process_retire_after_secs: Option<u64>,
    /// Seconds a trip page of a workspace spend circuit breaker waits for an
    /// acknowledgement before the next reachable person of the workspace's
    /// `spend.approve` escalation chain is paged (`[spend]` only; default
    /// 1800 in `ah-org-context`; 0 escalates at the escalator's next pass).
    pub breaker_escalation_after_secs: Option<u64>,
    /// `[spend.departments.<dept>]` budgets, keyed by team slug.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub departments: BTreeMap<String, DepartmentBudgetConfig>,
    /// `[spend.manager_own]`: the caps of the Manager's own budget, which
    /// Manager turns that evaluate no session are charged to, per user
    /// (`specs/Spend-Circuit-Breakers.md` § "The Manager's own budget"). When
    /// unset, [`MANAGER_OWN_DEFAULT_DAILY_USD`] and
    /// [`MANAGER_OWN_DEFAULT_MONTHLY_USD`] apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager_own: Option<ManagerOwnBudgetConfig>,
}

/// The Manager's own budget's daily USD cap when no layer sets one ($5.00;
/// the operator, 2026-12-14, q9).
pub const MANAGER_OWN_DEFAULT_DAILY_USD: f64 = 5.0;

/// The Manager's own budget's monthly USD cap when no layer sets one
/// ($50.00; the operator, 2026-12-14, q9).
pub const MANAGER_OWN_DEFAULT_MONTHLY_USD: f64 = 50.0;

/// `[spend.manager_own]`: the calendar caps of the Manager's own budget, one
/// per user, separate from every campaign. It has no campaign or branch of
/// its own, so it takes no `per_campaign_*` or `per_branch_*` key, and no
/// `hard_limit_percent` (`specs/Spend-Circuit-Breakers.md` § "The Manager's
/// own budget", item 3).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct ManagerOwnBudgetConfig {
    /// Calendar-day USD cap.
    pub daily_usd: Option<f64>,
    /// Calendar-week USD cap.
    pub weekly_usd: Option<f64>,
    /// Calendar-month USD cap.
    pub monthly_usd: Option<f64>,
    /// Calendar-day token cap.
    pub daily_tokens: Option<u64>,
    /// Calendar-week token cap.
    pub weekly_tokens: Option<u64>,
    /// Calendar-month token cap.
    pub monthly_tokens: Option<u64>,
    /// Soft warning threshold for the budget (0-100).
    pub soft_warn_percent: Option<u8>,
}

/// `[spend.departments.<dept>]`: caps for one department (team slug).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct DepartmentBudgetConfig {
    /// Calendar-day USD cap.
    pub daily_usd: Option<f64>,
    /// Calendar-week USD cap.
    pub weekly_usd: Option<f64>,
    /// Calendar-month USD cap.
    pub monthly_usd: Option<f64>,
    /// Lifecycle USD cap per campaign.
    pub per_campaign_usd: Option<f64>,
    /// Lifecycle USD cap per branch.
    pub per_branch_usd: Option<f64>,
    /// Calendar-day token cap.
    pub daily_tokens: Option<u64>,
    /// Calendar-week token cap.
    pub weekly_tokens: Option<u64>,
    /// Calendar-month token cap.
    pub monthly_tokens: Option<u64>,
    /// Per-campaign token cap.
    pub per_campaign_tokens: Option<u64>,
    /// Per-branch token cap.
    pub per_branch_tokens: Option<u64>,
    /// Soft warning threshold for this department (0-100).
    pub soft_warn_percent: Option<u8>,
    /// Hard limit for this department (0-100).
    pub hard_limit_percent: Option<u8>,
}

/// `[org.roles.<role>.budget]`: caps for one role. Merged with the role's
/// `[[org.roles]]` entry by `ah-config-types::org`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct RoleBudgetConfig {
    /// Calendar-day USD cap.
    pub daily_usd: Option<f64>,
    /// Calendar-week USD cap.
    pub weekly_usd: Option<f64>,
    /// Calendar-month USD cap.
    pub monthly_usd: Option<f64>,
    /// Lifecycle USD cap per campaign.
    pub per_campaign_usd: Option<f64>,
    /// Lifecycle USD cap per branch.
    pub per_branch_usd: Option<f64>,
    /// Calendar-day token cap.
    pub daily_tokens: Option<u64>,
    /// Calendar-week token cap.
    pub weekly_tokens: Option<u64>,
    /// Calendar-month token cap.
    pub monthly_tokens: Option<u64>,
    /// Per-campaign token cap.
    pub per_campaign_tokens: Option<u64>,
    /// Per-branch token cap.
    pub per_branch_tokens: Option<u64>,
    /// Soft warning threshold for this role (0-100).
    pub soft_warn_percent: Option<u8>,
    /// Hard limit for this role (0-100).
    pub hard_limit_percent: Option<u8>,
}

/// A normalised cap for one window: USD in integer microdollars and/or tokens.
/// `None` on either unit means that unit is not capped at this layer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct WindowCeiling {
    /// USD cap in microdollars.
    pub usd_microdollars: Option<u64>,
    /// Token cap.
    pub tokens: Option<u64>,
}

/// Normalised ceilings for one layer. Every field is `None` when the layer does
/// not set it; this is the input to the monotonic merge in `ah-org-context`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SpendCeilings {
    /// Calendar-day cap.
    pub daily: WindowCeiling,
    /// Calendar-week cap.
    pub weekly: WindowCeiling,
    /// Calendar-month cap.
    pub monthly: WindowCeiling,
    /// Per-campaign cap.
    pub per_campaign: WindowCeiling,
    /// Per-branch cap.
    pub per_branch: WindowCeiling,
    /// Soft warning threshold (0-100).
    pub soft_warn_percent: Option<u8>,
    /// Hard limit (0-100).
    pub hard_limit_percent: Option<u8>,
    /// Subscription window utilization cap (0-100).
    pub subscription_window_max_percent: Option<u8>,
    /// How subscription traffic counts toward USD caps (`[spend]` only).
    pub subscription_accounting: Option<SubscriptionAccountingMode>,
    /// Policy for unpriced models under a USD cap (`[spend]` only).
    pub unpriced_model_policy: Option<UnpricedModelPolicy>,
    /// The paused-process retirement grace, seconds (`[spend]` only).
    pub paused_process_retire_after_secs: Option<u64>,
    /// The trip page escalation timeout, seconds (`[spend]` only).
    pub breaker_escalation_after_secs: Option<u64>,
}

/// Normalise one window's authored USD and token caps.
fn window(
    prefix: &str,
    usd: Option<f64>,
    tokens: Option<u64>,
) -> Result<WindowCeiling, SpendPolicyError> {
    Ok(WindowCeiling {
        usd_microdollars: usd
            .map(|v| usd_to_microdollars(&format!("{prefix}_usd"), v))
            .transpose()?,
        tokens,
    })
}

/// Validate the threshold pair: each in range, and soft not above hard.
fn thresholds(
    soft: Option<u8>,
    hard: Option<u8>,
) -> Result<(Option<u8>, Option<u8>), SpendPolicyError> {
    let soft = percent("soft_warn_percent", soft)?;
    let hard = percent("hard_limit_percent", hard)?;
    if let (Some(s), Some(h)) = (soft, hard) {
        if s > h {
            return Err(SpendPolicyError::SoftAboveHard { soft: s, hard: h });
        }
    }
    Ok((soft, hard))
}

impl SpendPolicyConfig {
    /// Normalise this `[spend]` layer's caps. Department children are not
    /// included; read them from [`Self::departments`].
    pub fn ceilings(&self) -> Result<SpendCeilings, SpendPolicyError> {
        let (soft_warn_percent, hard_limit_percent) =
            thresholds(self.soft_warn_percent, self.hard_limit_percent)?;
        Ok(SpendCeilings {
            daily: window("daily", self.daily_usd, self.daily_tokens)?,
            weekly: window("weekly", self.weekly_usd, self.weekly_tokens)?,
            monthly: window("monthly", self.monthly_usd, self.monthly_tokens)?,
            per_campaign: window(
                "per_campaign",
                self.per_campaign_usd,
                self.per_campaign_tokens,
            )?,
            per_branch: window("per_branch", self.per_branch_usd, self.per_branch_tokens)?,
            soft_warn_percent,
            hard_limit_percent,
            subscription_window_max_percent: percent(
                "subscription_window_max_percent",
                self.subscription_window_max_percent,
            )?,
            subscription_accounting: self.subscription_accounting,
            unpriced_model_policy: self.unpriced_model_policy,
            paused_process_retire_after_secs: self.paused_process_retire_after_secs,
            breaker_escalation_after_secs: self.breaker_escalation_after_secs,
        })
    }
}

impl DepartmentBudgetConfig {
    /// Normalise this department's caps.
    pub fn ceilings(&self) -> Result<SpendCeilings, SpendPolicyError> {
        let (soft_warn_percent, hard_limit_percent) =
            thresholds(self.soft_warn_percent, self.hard_limit_percent)?;
        Ok(SpendCeilings {
            daily: window("daily", self.daily_usd, self.daily_tokens)?,
            weekly: window("weekly", self.weekly_usd, self.weekly_tokens)?,
            monthly: window("monthly", self.monthly_usd, self.monthly_tokens)?,
            per_campaign: window(
                "per_campaign",
                self.per_campaign_usd,
                self.per_campaign_tokens,
            )?,
            per_branch: window("per_branch", self.per_branch_usd, self.per_branch_tokens)?,
            soft_warn_percent,
            hard_limit_percent,
            subscription_window_max_percent: None,
            subscription_accounting: None,
            unpriced_model_policy: None,
            paused_process_retire_after_secs: None,
            breaker_escalation_after_secs: None,
        })
    }
}

impl ManagerOwnBudgetConfig {
    /// Normalise the budget's caps: its calendar windows and its warning
    /// threshold; no campaign or branch window.
    pub fn ceilings(&self) -> Result<SpendCeilings, SpendPolicyError> {
        Ok(SpendCeilings {
            daily: window("daily", self.daily_usd, self.daily_tokens)?,
            weekly: window("weekly", self.weekly_usd, self.weekly_tokens)?,
            monthly: window("monthly", self.monthly_usd, self.monthly_tokens)?,
            soft_warn_percent: percent("soft_warn_percent", self.soft_warn_percent)?,
            ..SpendCeilings::default()
        })
    }
}

impl RoleBudgetConfig {
    /// Normalise this role's caps.
    pub fn ceilings(&self) -> Result<SpendCeilings, SpendPolicyError> {
        let (soft_warn_percent, hard_limit_percent) =
            thresholds(self.soft_warn_percent, self.hard_limit_percent)?;
        Ok(SpendCeilings {
            daily: window("daily", self.daily_usd, self.daily_tokens)?,
            weekly: window("weekly", self.weekly_usd, self.weekly_tokens)?,
            monthly: window("monthly", self.monthly_usd, self.monthly_tokens)?,
            per_campaign: window(
                "per_campaign",
                self.per_campaign_usd,
                self.per_campaign_tokens,
            )?,
            per_branch: window("per_branch", self.per_branch_usd, self.per_branch_tokens)?,
            soft_warn_percent,
            hard_limit_percent,
            subscription_window_max_percent: None,
            subscription_accounting: None,
            unpriced_model_policy: None,
            paused_process_retire_after_secs: None,
            breaker_escalation_after_secs: None,
        })
    }
}

// Written by hand rather than with `thiserror`: `ah-config-types` is a dependency
// of the platform workspace, and a new dependency here would change that
// workspace's lock file, which `--locked` builds refuse to update.
impl std::fmt::Display for SpendPolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SpendPolicyError::InvalidUsd { key, value } => write!(
                f,
                "`{key}` must be a finite, non-negative USD amount that fits in microdollars (got {value})"
            ),
            SpendPolicyError::PercentOutOfRange { key, value } => {
                write!(f, "`{key}` must be between 0 and 100 (got {value})")
            }
            SpendPolicyError::SoftAboveHard { soft, hard } => write!(
                f,
                "`soft_warn_percent` ({soft}) must not exceed `hard_limit_percent` ({hard})"
            ),
        }
    }
}

impl std::error::Error for SpendPolicyError {}
