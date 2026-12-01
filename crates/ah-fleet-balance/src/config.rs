// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The configuration the model reads: the `fleet.balance.*` keys of
//! `specs/Fleet-Balance/Balance-Model.md`, the two `fleet.capacity.*`
//! thresholds the compute supply shares with Signal 1
//! (`specs/Fleet-Capacity.md`), and `[fleet.balance.operator]` of
//! `specs/Fleet-Balance/Operator-Capacity.md`. Defaults are the specs'.
//!
//! The model does not read configuration files; the server resolves the keys
//! and passes a [`BalanceConfig`].

use chrono::Duration;

use crate::ModelError;

/// One gibibyte, the unit of the memory prior.
pub const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// Every setting the model reads.
#[derive(Debug, Clone, PartialEq)]
pub struct BalanceConfig {
    /// `fleet.balance.horizon` (`H`, default `5h`).
    pub horizon: Duration,
    /// `fleet.balance.sample-interval` (default `5m`), reported in the
    /// snapshot as `sample_interval_seconds`.
    pub sample_interval: Duration,
    /// `fleet.balance.tolerance` (default `0.25`).
    pub tolerance: f64,
    /// `fleet.balance.unknown-limit` (default `0.30`, i.e. 30%).
    pub unknown_limit: f64,
    /// `fleet.balance.window` (default `30m`): how long a new state must hold
    /// before it is reported, and the idle span after which a rented executor
    /// is perishable.
    pub window: Duration,
    /// `fleet.capacity.min-headroom` (default `0.30`): the share of the cores
    /// Signal 1's headroom rule leaves free.
    pub min_headroom: f64,
    /// `fleet.capacity.full-memory` (default `0.1`): the available-memory
    /// fraction under which Signal 1 is `full`; the compute supply's memory
    /// floor.
    pub full_memory: f64,
    /// The footprint fallbacks of the compute supply.
    pub footprint: FootprintConfig,
    /// `[fleet.balance.operator]`.
    pub operator: OperatorConfig,
}

/// The footprint fallbacks (Balance-Model.md, Compute supply `C`).
#[derive(Debug, Clone, PartialEq)]
pub struct FootprintConfig {
    /// Observed sessions below which an executor's own median is replaced by
    /// the fleet median, and the fleet median by the priors (default 5).
    pub min_observed_sessions: u32,
    /// The prior busy cores one session adds (default `1.0`).
    pub prior_cpu_per_session: f64,
    /// The prior memory one session adds, in bytes (default 4 GiB).
    pub prior_memory_per_session_bytes: f64,
}

/// `[fleet.balance.operator]` (Operator-Capacity.md, Configuration;
/// Balance-Model.md, Operator supply `O`).
#[derive(Debug, Clone, PartialEq)]
pub struct OperatorConfig {
    /// `target-response` (default `15m`).
    pub target_response: Duration,
    /// `attention-per-present-hour` prior, minutes (default 40).
    pub attention_per_present_hour_minutes: f64,
    /// `attention-per-session-hour` prior, minutes (default 3).
    pub attention_per_session_hour_minutes: f64,
    /// `min-observed-hours` (default 10): present hours before measured
    /// values replace the priors.
    pub min_observed_hours: f64,
    /// `fleet.balance.operator.max-sessions` (default 1000).
    pub max_sessions: f64,
}

impl Default for BalanceConfig {
    fn default() -> Self {
        Self {
            horizon: Duration::hours(5),
            sample_interval: Duration::minutes(5),
            tolerance: 0.25,
            unknown_limit: 0.30,
            window: Duration::minutes(30),
            min_headroom: 0.30,
            full_memory: 0.1,
            footprint: FootprintConfig::default(),
            operator: OperatorConfig::default(),
        }
    }
}

impl Default for FootprintConfig {
    fn default() -> Self {
        Self {
            min_observed_sessions: 5,
            prior_cpu_per_session: 1.0,
            prior_memory_per_session_bytes: 4.0 * GIB,
        }
    }
}

impl Default for OperatorConfig {
    fn default() -> Self {
        Self {
            target_response: Duration::minutes(15),
            attention_per_present_hour_minutes: 40.0,
            attention_per_session_hour_minutes: 3.0,
            min_observed_hours: 10.0,
            max_sessions: 1000.0,
        }
    }
}

impl BalanceConfig {
    /// The horizon in hours.
    pub fn horizon_hours(&self) -> f64 {
        hours(self.horizon)
    }

    /// Refuses a configuration the formulas cannot use: a non-positive
    /// horizon or sample interval, a negative window, a fraction outside
    /// `[0, 1]`, a negative tolerance, or a prior that is not positive.
    pub fn validate(&self) -> Result<(), ModelError> {
        let bad = |key: &'static str, detail: String| Err(ModelError::Config { key, detail });
        if self.horizon <= Duration::zero() {
            return bad(
                "fleet.balance.horizon",
                format!("{} must be positive", self.horizon),
            );
        }
        if self.sample_interval <= Duration::zero()
            || u32::try_from(self.sample_interval.num_seconds()).is_err()
        {
            return bad(
                "fleet.balance.sample-interval",
                format!("{} must be positive", self.sample_interval),
            );
        }
        if self.window < Duration::zero() {
            return bad(
                "fleet.balance.window",
                format!("{} is negative", self.window),
            );
        }
        for (key, value) in [
            ("fleet.balance.unknown-limit", self.unknown_limit),
            ("fleet.capacity.min-headroom", self.min_headroom),
            ("fleet.capacity.full-memory", self.full_memory),
        ] {
            if !(0.0..=1.0).contains(&value) {
                return bad(key, format!("{value} is not a fraction in [0, 1]"));
            }
        }
        if !(self.tolerance.is_finite() && self.tolerance >= 0.0) {
            return bad(
                "fleet.balance.tolerance",
                format!("{} is not a non-negative number", self.tolerance),
            );
        }
        for (key, value) in [
            (
                "prior cpu per session",
                self.footprint.prior_cpu_per_session,
            ),
            (
                "prior memory per session",
                self.footprint.prior_memory_per_session_bytes,
            ),
            (
                "fleet.balance.operator.attention-per-session-hour",
                self.operator.attention_per_session_hour_minutes,
            ),
            (
                "fleet.balance.operator.attention-per-present-hour",
                self.operator.attention_per_present_hour_minutes,
            ),
            (
                "fleet.balance.operator.max-sessions",
                self.operator.max_sessions,
            ),
        ] {
            if !(value.is_finite() && value > 0.0) {
                return bad(key, format!("{value} must be a positive number"));
            }
        }
        if !(self.operator.min_observed_hours.is_finite()
            && self.operator.min_observed_hours >= 0.0)
        {
            return bad(
                "fleet.balance.operator.min-observed-hours",
                format!("{} is negative", self.operator.min_observed_hours),
            );
        }
        if self.operator.target_response <= Duration::zero() {
            return bad(
                "fleet.balance.operator.target-response",
                format!("{} must be positive", self.operator.target_response),
            );
        }
        Ok(())
    }
}

/// A duration in fractional hours.
pub(crate) fn hours(duration: Duration) -> f64 {
    seconds(duration) / 3600.0
}

/// A duration in fractional seconds (millisecond resolution, which is finer
/// than any measure the model reads).
pub(crate) fn seconds(duration: Duration) -> f64 {
    duration.num_milliseconds() as f64 / 1000.0
}
