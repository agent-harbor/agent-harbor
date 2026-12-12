// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remedy core (`specs/Fleet-Balance/Remedies.md`; milestone FBAL-M4 of
//! `milestones/2026-11-18-Fleet-Balance-Feed.milestones.org`), as pure
//! computation over the contract's
//! [`Remedy`](ah_rest_api_contract::fleet_remedies::Remedy) record.
//!
//! It lives in this crate, beside the balance model, because every rule here
//! reads the model's vocabulary (pools, binding resources, deficits, the
//! [`NearLimit`](ah_rest_api_contract::fleet_balance::NearLimit) state) and
//! shares its discipline: no I/O, no randomness, the clock a parameter. A
//! separate crate would add a workspace member for a few hundred lines with
//! the same dependencies. Persistence, REST and delivery are the server's.
//!
//! * [`lifecycle`]: § Lifecycle as one pure transition function;
//! * [`kind`]: the [`RemedyKind`](kind::RemedyKind) trait each catalogue
//!   action implements, a new record's construction, autonomy, § Lifecycle
//!   Verification and when an action may be offered again;
//! * [`ranking`]: § Ranking and the top `offer-count`, with ranking out;
//! * [`near_limit`]: § Near the practical limit, condition 4 over every
//!   pool's remedies.
//!
//! No remedy kind is implemented here: each is a later plan (FBAL-M4,
//! "It does not create remedies by itself").

pub mod kind;
pub mod lifecycle;
pub mod near_limit;
pub mod ranking;

use chrono::Duration;

use crate::ModelError;

/// The remedy settings (Remedies.md § Lifecycle, § Ranking, § Delivery,
/// § Near the practical limit).
///
/// Defaults are in code for now, the spec's; the matching `[fleet-balance]`
/// configuration keys come later (agent-upgrades 2026-12-09, question E).
#[derive(Debug, Clone, PartialEq)]
pub struct RemedyConfig {
    /// `fleet.balance.verify-window` (default 2 hours).
    pub verify_window: Duration,
    /// The verify window of campaigns (default 24 hours).
    pub verify_window_campaign: Duration,
    /// The verify window of operator remedies (default 7 days), "whose
    /// effect shows only as new sessions meet the codified policies".
    pub verify_window_operator: Duration,
    /// `fleet.balance.remedies.offer-count` (default 3).
    pub offer_count: usize,
    /// `fleet.balance.remedies.snooze` (default 24 hours): how long a
    /// dismissal suppresses the same action for the same pool.
    pub snooze: Duration,
    /// `fleet.balance.operator.near-limit-autonomy` (default `0.8`).
    pub near_limit_autonomy: f64,
    /// The fewest answered items condition 2 judges on (Remedies.md: "over
    /// at least 20 of them"; not a configuration key).
    pub near_limit_min_answered: u32,
    /// `fleet.balance.operator.healthy-active-hours` (default `25` per 7
    /// days, scaled to the span).
    pub healthy_active_hours: f64,
}

impl Default for RemedyConfig {
    fn default() -> Self {
        Self {
            verify_window: Duration::hours(2),
            verify_window_campaign: Duration::hours(24),
            verify_window_operator: Duration::days(7),
            offer_count: 3,
            snooze: Duration::hours(24),
            near_limit_autonomy: 0.8,
            near_limit_min_answered: 20,
            healthy_active_hours: 25.0,
        }
    }
}

impl RemedyConfig {
    /// Refuses settings the rules cannot use: a window or snooze that is not
    /// positive, an autonomy share outside `[0, 1]`, or a negative or
    /// non-finite number of hours. An `offer-count` of 0 is allowed: it
    /// offers nothing.
    pub fn validate(&self) -> Result<(), ModelError> {
        let bad = |key: &'static str, detail: String| Err(ModelError::Config { key, detail });
        for (key, value) in [
            ("fleet.balance.verify-window", self.verify_window),
            ("verify window of campaigns", self.verify_window_campaign),
            (
                "verify window of operator remedies",
                self.verify_window_operator,
            ),
            ("fleet.balance.remedies.snooze", self.snooze),
        ] {
            if value <= Duration::zero() {
                return bad(key, format!("{value} must be positive"));
            }
        }
        if !(0.0..=1.0).contains(&self.near_limit_autonomy) {
            return bad(
                "fleet.balance.operator.near-limit-autonomy",
                format!("{} is not a fraction in [0, 1]", self.near_limit_autonomy),
            );
        }
        if !(self.healthy_active_hours.is_finite() && self.healthy_active_hours >= 0.0) {
            return bad(
                "fleet.balance.operator.healthy-active-hours",
                format!("{} is not a non-negative number", self.healthy_active_hours),
            );
        }
        Ok(())
    }
}
