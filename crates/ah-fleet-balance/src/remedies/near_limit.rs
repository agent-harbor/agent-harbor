// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remedies.md § Near the practical limit: the operator block's
//! `near_limit` state from its four conditions ([`near_limit`]), and
//! condition 4 over the remedies of every pool
//! ([`reasonable_remedies_exhausted`]).
//!
//! Not served yet: conditions 1 to 3 need the operator signals (G7/G8),
//! which the server does not have, so the snapshot's `near_limit` stays
//! absent and the presentations compute their own (agent-upgrades
//! 2026-12-09, question C). This module is the model the server will feed
//! once they exist.

use std::collections::BTreeMap;

use ah_rest_api_contract::fleet_balance::NearLimit;
use ah_rest_api_contract::fleet_remedies::{Remedy, RemedyCategory, RemedyStatus};

use chrono::{DateTime, Duration, Utc};

use super::RemedyConfig;

/// `backlog.unblock` asks the operator to answer faster; it never counts
/// against condition 4.
const BACKLOG_UNBLOCK: &str = "backlog.unblock";

/// `operator.away_work` counts as a remedy "of another kind", not as a
/// steering reduction.
const OPERATOR_AWAY_WORK: &str = "operator.away_work";

/// The operator's numbers over the activity span, for conditions 1 to 3.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OperatorNumbers {
    /// Condition 1: the operator binds the pool `any`, alone or with
    /// another capacity.
    pub binds_any: bool,
    /// Condition 2: blocked items answered by the fleet manager or an
    /// automatic answer ("resolved without you").
    pub answered_without_operator: u32,
    /// Condition 2: all answered blocked items.
    pub answered: u32,
    /// Condition 3: the operator's active hours over the span.
    pub active_hours: f64,
    /// The activity span (Fleet-Summary.md, The dialog; 7 days by default).
    pub span: Duration,
}

/// A remedy and what condition 4 needs to know about it beyond its record.
#[derive(Debug, Clone, Copy)]
pub struct StandingRemedy<'a> {
    /// The record, from any pool.
    pub remedy: &'a Remedy,
    /// Whether a standing "Don't suggest this again" rule covers its action
    /// and pool.
    pub standing_rule: bool,
    /// How long a dismissal of its action snoozes it: the action's own
    /// snooze ([`super::kind::RemedyKind::snooze`]), not the default.
    pub snooze: Duration,
}

/// Condition 4 (amended 2026-11-25; "any pool" 2026-11-30, approved by the
/// operator 2026-12-10): the reasonable remedies are exhausted, counting the
/// remedies of **every** pool.
///
/// - No remedy of another kind is open: no open `inference.*`, `compute.*`
///   or `backlog.*` remedy but `backlog.unblock`, and no open
///   `operator.away_work`. Open is every status that is not terminal.
/// - No steering reduction is unaddressed ([`steering_unaddressed`]), judged
///   on the latest record of each `operator.*` action (but `away_work`) and
///   pool.
/// - `release.*` never counts (§ Near the practical limit, "Release
///   remedies stand apart").
///
/// TODO(FBAL-M4-WSCAP):
/// Remedies.md says a remedy "kept from the offers only by the workspace's
/// cap (§ Ranking principles) does not count". No mechanism marks such a
/// remedy yet (the workspace cap on a capacity has no configuration or
/// model), so every open remedy counts until one does, which errs towards
/// `remedies-left`.
pub fn reasonable_remedies_exhausted(remedies: &[StandingRemedy<'_>], now: DateTime<Utc>) -> bool {
    let other_kind_open = remedies.iter().any(|standing| {
        let remedy = standing.remedy;
        match remedy.kind {
            RemedyCategory::Release => false,
            RemedyCategory::Operator => {
                remedy.action == OPERATOR_AWAY_WORK && remedy.status.is_open()
            }
            RemedyCategory::Backlog if remedy.action == BACKLOG_UNBLOCK => false,
            RemedyCategory::Inference | RemedyCategory::Compute | RemedyCategory::Backlog => {
                remedy.status.is_open()
            }
        }
    });
    if other_kind_open {
        return false;
    }
    // The latest record of each steering reduction and pool: an older
    // failed one is superseded by a newer one that was done.
    let mut latest: BTreeMap<(&str, &str), &StandingRemedy<'_>> = BTreeMap::new();
    for standing in remedies {
        let remedy = standing.remedy;
        if remedy.kind != RemedyCategory::Operator || remedy.action == OPERATOR_AWAY_WORK {
            continue;
        }
        let key = (remedy.pool.as_str(), remedy.action.as_str());
        let newer = latest.get(&key).is_none_or(|current| {
            (remedy.updated_at, &remedy.id) > (current.remedy.updated_at, &current.remedy.id)
        });
        if newer {
            latest.insert(key, standing);
        }
    }
    !latest.values().any(|standing| steering_unaddressed(standing, now))
}

/// Whether a steering reduction is unaddressed (Remedies.md § Near the
/// practical limit, condition 4). The spec names the addressed ends, `done`,
/// `verified`, `unverified` and a standing rule, and the unaddressed ones,
/// `proposed`, `offered` and snoozed by a dismissal. Every other status
/// counts as unaddressed too (agent-upgrades 2026-12-10: `failed`, `expired`
/// and `inconclusive` are not addressed, and an accepted remedy still in
/// flight has not addressed anything yet), except a dismissal whose snooze
/// is over: it is neither, since the action is then proposed again under a
/// new record. Provisional (agent-upgrades 2026-12-09; awaiting the
/// operator).
fn steering_unaddressed(standing: &StandingRemedy<'_>, now: DateTime<Utc>) -> bool {
    if standing.standing_rule {
        return false;
    }
    let remedy = standing.remedy;
    match remedy.status {
        RemedyStatus::Done | RemedyStatus::Verified | RemedyStatus::Unverified => false,
        RemedyStatus::Dismissed => now < remedy.updated_at + standing.snooze,
        RemedyStatus::Proposed
        | RemedyStatus::Offered
        | RemedyStatus::Accepted
        | RemedyStatus::InProgress
        | RemedyStatus::WaitingOnPerson
        | RemedyStatus::Inconclusive
        | RemedyStatus::Failed
        | RemedyStatus::Expired => true,
    }
}

/// The `near_limit` state (Remedies.md § Near the practical limit):
/// `near-practical-limit` when all four conditions hold, `remedies-left`
/// when 1 to 3 hold and 4 does not, otherwise `normal` (also for an empty
/// span).
pub fn near_limit(
    operator: &OperatorNumbers,
    remedies: &[StandingRemedy<'_>],
    config: &RemedyConfig,
    now: DateTime<Utc>,
) -> NearLimit {
    // A span with no length measured nothing; the conditions cannot hold.
    if operator.span <= Duration::zero() {
        return NearLimit::Normal;
    }
    let resolved_without_you_is_high = operator.answered >= config.near_limit_min_answered
        && f64::from(operator.answered_without_operator)
            >= config.near_limit_autonomy * f64::from(operator.answered);
    let span_hours = operator.span.num_seconds() as f64 / 3600.0;
    let full_load_hours = config.healthy_active_hours * span_hours / (7.0 * 24.0);
    let full_load = operator.active_hours >= full_load_hours;
    if !(operator.binds_any && resolved_without_you_is_high && full_load) {
        return NearLimit::Normal;
    }
    if reasonable_remedies_exhausted(remedies, now) {
        NearLimit::NearPracticalLimit
    } else {
        NearLimit::RemediesLeft
    }
}
