// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fleet balance model (`specs/Fleet-Balance/Balance-Model.md`; milestone
//! FBAL-M1 of `milestones/2026-11-18-Fleet-Balance-Feed.milestones.org`).
//!
//! The model expresses compute, inference, backlog and operator capacity in
//! one unit, **sustainable sessions**, for each capacity pool, names the
//! binding resource and the state, sizes the deficit, and lists the
//! perishable surplus. Its output is the REST contract's
//! [`FleetBalanceSnapshot`](ah_rest_api_contract::fleet_balance::FleetBalanceSnapshot).
//!
//! It is pure computation: no I/O, no async runtime, no network, and the
//! clock is a parameter ([`BalanceModel::snapshot`] takes `now`). Its inputs
//! ([`inputs`]) are the verdicts and measurements of `specs/Fleet-Capacity.md`
//! Signals 1 to 3 and the operator signals of
//! `specs/Fleet-Balance/Operator-Capacity.md`, as plain values the server
//! gathers. The only state it keeps is the per-pool state hysteresis.
//!
//! * [`compute`]: `C`, the footprint fallbacks and the replaceable
//!   [`compute::spare_sessions`] (Fleet-Balance.md, Open Question 4);
//! * [`inference`]: `I` and the quota resetting unused;
//! * [`operator`]: `O`, its latency cap and `max-sessions`;
//! * [`state`]: the binding resource, the state, the deficit and the
//!   `fleet.balance.window` hysteresis;
//! * [`host_room`]: Signal 1's host-room verdict
//!   (`specs/Fleet-Capacity.md`; milestone FM8);
//! * [`pools`]: requirement classes and their pool identifiers;
//! * [`BalanceModel`]: the snapshot from all of them;
//! * [`remedies`]: the remedy lifecycle, verification, ranking and the
//!   `near_limit` state (Remedies.md; FBAL-M4).
//!
//! **Rounding.** Every supply is reported to two decimals, as the approved
//! fixtures are, and the throughput, state and deficit are computed from the
//! reported supplies, so a client checking the snapshot's arithmetic
//! (`crates/ah-rest-api-contract/tests/fleet_balance_fixtures.rs`) agrees
//! with it. The total's supplies are the sums of the pools' reported
//! supplies (Snapshot additions, `total`), so `total.operator` is `O` to
//! within the pools' rounding.

mod balance;
pub mod compute;
pub mod config;
pub mod host_room;
pub mod inference;
pub mod inputs;
pub mod operator;
pub mod pools;
pub mod remedies;
pub mod state;

pub use balance::BalanceModel;
pub use config::BalanceConfig;

/// Why a snapshot could not be computed.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ModelError {
    /// A configuration value the formulas cannot use.
    #[error("invalid configuration {key}: {detail}")]
    Config {
        /// The configuration key.
        key: &'static str,
        /// What is wrong with it.
        detail: String,
    },
    /// An input the formulas cannot use.
    #[error("invalid input {field}: {detail}")]
    Input {
        /// The input field.
        field: String,
        /// What is wrong with it.
        detail: String,
    },
}

impl ModelError {
    pub(crate) fn input(field: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::Input {
            field: field.into(),
            detail: detail.into(),
        }
    }
}

/// Rounds a supply to the two decimals the snapshot reports. Infinite and
/// NaN values cannot occur in a reported supply (each is bounded by a cap or
/// a count) and are mapped to 0 rather than serialized as `null`.
pub(crate) fn round2(value: f64) -> f64 {
    if value.is_finite() {
        let rounded = (value * 100.0).round() / 100.0;
        // Avoid reporting -0.0.
        if rounded == 0.0 { 0.0 } else { rounded }
    } else {
        0.0
    }
}
