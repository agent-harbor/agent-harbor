// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Account selection policy.
//!
//! Single pure function that ranks candidate accounts for a session launch.
//! Callers (the launcher arg builder, `ah review codebase`, the daemon's
//! REST session-create handler) bundle whatever they know about each
//! candidate into an [`AccountCandidate`] and ask [`select_assignments`]
//! for an ordered list of slot → account assignments.
//!
//! See `specs/Public/Credentials-Management.md` for the standalone problem
//! statement and the rationale for the current scoring formula.
//!
//! ## Design goals
//!
//! 1. **Deplete every account by the end of its provider-billed window.**
//!    Quota that resets unused is wasted money. As an account's window
//!    nears its end with quota still on the table, its score climbs hard.
//! 2. **Grab freshly-rolled windows.** Every idle minute right after a
//!    window resets is wasted capacity. Fresh-window accounts get a
//!    short-lived bonus.
//! 3. **Don't trip the rolling per-account cap.** Hard concurrency cap
//!    per account; soft penalty as a session's rolling-window headroom
//!    shrinks.
//! 4. **Back off on observed failures.** Honour `consecutive_failures`
//!    and the `next_verify_after` back-off computed by the health probe.
//! 5. **Degrade gracefully.** Every scoring component checks "do I have
//!    the inputs I need?" and contributes zero if not. With no telemetry
//!    adapter wired up for an agent, the policy reduces to "round-robin
//!    across active accounts, capped at N concurrent per account, with
//!    health-probe back-off". Each adapter that lands strengthens the
//!    policy for its agent without touching the framework.

use crate::rotation::RotationState;
use crate::types::{Account, AccountStatus, AgentSoftware, RateLimitInfo};
use chrono::{DateTime, Utc};

/// Per-account runtime input to the policy. Pairs registry state with
/// live daemon load. Telemetry already lives on [`Account`] (via
/// `account.telemetry`); this struct exists to bundle the daemon-side
/// data the registry doesn't track.
#[derive(Debug, Clone)]
pub struct AccountCandidate {
    pub account: Account,
    /// Number of AH-managed sessions currently using this account.
    /// Should be sourced from the daemon's live session registry; pass
    /// `0` when no daemon is reachable (a single launcher knows its own
    /// session is the only one).
    pub concurrent_sessions: u32,
}

/// Tunable weights for the scoring formula. Defaults are the agent-agnostic
/// fallback used when no per-agent override has been configured in
/// `accounts.toml`. The exact numbers are part of the policy and are
/// expected to evolve; see the spec for rationale.
#[derive(Debug, Clone, Copy)]
pub struct PolicyWeights {
    /// Linear coefficient on `clamp(log2(pressure), -2, 5)`.
    /// Larger → "depletion before window reset" matters more.
    pub w_pressure: f64,
    /// Linear coefficient on the fresh-window bonus (decays to 0 over
    /// `fresh_window_seconds`).
    pub w_fresh: f64,
    /// Linear coefficient on the 5-hour rolling-cap risk term.
    pub w_risk: f64,
    /// Linear coefficient on the failure back-off penalty.
    pub w_backoff: f64,
    /// Magnitude of the rotation-jitter tie-breaker. Must be small
    /// compared to the other weights so it only ever wins ties.
    pub w_rotation: f64,
    /// Duration after a window reset during which the fresh-window
    /// bonus applies (linear decay to zero). Default = 1 hour.
    pub fresh_window_seconds: f64,
    /// Hard cap on concurrent sessions per account. An account at or
    /// above this count is excluded from selection.
    pub max_concurrent_per_account: u32,
}

impl Default for PolicyWeights {
    fn default() -> Self {
        Self {
            w_pressure: 5.0,
            w_fresh: 10.0,
            w_risk: 3.0,
            w_backoff: 4.0,
            w_rotation: 0.01,
            fresh_window_seconds: 3600.0,
            max_concurrent_per_account: 2,
        }
    }
}

/// Outcome of [`select_assignments`]: one assignment per requested slot.
/// `slot` is the caller-meaningful index (e.g. reviewer index for
/// `ah review codebase`); `account_name` is the chosen account's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountAssignment {
    pub slot: usize,
    pub account_name: String,
}

/// Score one candidate. Higher = stronger. Returns `None` for a hard
/// exclusion (Inactive/Expired/back-off/concurrency-cap). The returned
/// score is unitless and only meaningful relative to the same call's
/// other candidates.
///
/// `preferred_index` is the rotation hint from [`RotationState`]:
/// callers compute `RotationState.peek_next_index(agent, candidate_count)`
/// once and pass the result; the function adds a small bonus for the
/// candidate at that index so equally-scored candidates rotate
/// deterministically.
pub fn score_account(
    candidate: &AccountCandidate,
    weights: &PolicyWeights,
    now: DateTime<Utc>,
    preferred_index: Option<usize>,
    candidate_index: usize,
) -> Option<f64> {
    // -------- Hard exclusions --------
    // Note: we DON'T call `HealthTelemetry::should_skip_verification` /
    // `is_known_expired` here because those consult the wall clock and
    // would make this function non-deterministic in tests. Use the
    // explicit `now` parameter throughout instead.
    if candidate.account.status != AccountStatus::Active {
        return None;
    }
    if candidate.concurrent_sessions >= weights.max_concurrent_per_account {
        return None;
    }
    if let Some(next_after) = candidate.account.telemetry.next_verify_after {
        if now < next_after {
            return None;
        }
    }
    if let Some(expires_at) = candidate.account.telemetry.expires_at {
        if now >= expires_at {
            return None;
        }
    }

    let mut score = score_observed(&ObservedCapacity::from_candidate(candidate), weights, now);

    // -------- rotation jitter --------
    if Some(candidate_index) == preferred_index {
        score += weights.w_rotation;
    }

    Some(score)
}

/// The inputs every scoring term needs, independent of where they came from.
///
/// [`score_account`] derives these from a registry [`Account`]. Callers that
/// observe capacity themselves, such as the credential pool reading provider
/// rate-limit headers off live traffic, supply them directly to
/// [`score_observed`] instead of fabricating a registry account.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ObservedCapacity {
    /// Remaining share of the current window, in `[0, 1]`, when known.
    pub remaining_fraction: Option<f64>,
    /// When the current window resets, when known.
    pub reset_at: Option<DateTime<Utc>>,
    /// Length of the window that `reset_at` ends, when known.
    pub window_seconds: Option<u32>,
    /// Requests or sessions currently using the account.
    pub concurrent_sessions: u32,
    /// Consecutive failures attributed to the account itself.
    pub consecutive_failures: u32,
}

impl ObservedCapacity {
    fn from_candidate(candidate: &AccountCandidate) -> Self {
        let telemetry = &candidate.account.telemetry;
        let rl = telemetry.rate_limits.as_ref();
        Self {
            remaining_fraction: rl.and_then(remaining_fraction),
            reset_at: rl.and_then(|rl| rl.reset_at),
            window_seconds: rl.and_then(|rl| rl.window_seconds),
            concurrent_sessions: candidate.concurrent_sessions,
            consecutive_failures: telemetry.consecutive_failures,
        }
    }
}

/// Remaining share of an account's window from whichever telemetry its
/// provider supplies.
///
/// Anthropic reports request counts; the ChatGPT Codex backend reports only a
/// consumed percentage (`x-codex-primary-used-percent`). Every term below used
/// to require counts, so for Codex accounts they silently contributed nothing
/// and selection degraded to round-robin even with telemetry flowing. Counts
/// still win when present, keeping count-based scoring exactly as before.
fn remaining_fraction(rl: &RateLimitInfo) -> Option<f64> {
    match (rl.requests_limit, rl.requests_remaining) {
        (Some(limit), Some(remaining)) if limit > 0 => {
            Some((remaining as f64 / limit as f64).clamp(0.0, 1.0))
        }
        _ => rl.usage_percent.map(|used| (1.0 - f64::from(used) / 100.0).clamp(0.0, 1.0)),
    }
}

/// Score an account from directly observed capacity. Higher is better.
///
/// This is the whole soft policy, without the registry-specific hard exclusions
/// (inactive status, back-off windows, credential expiry, the concurrency cap)
/// and without rotation jitter; callers apply those in their own terms.
pub fn score_observed(
    capacity: &ObservedCapacity,
    weights: &PolicyWeights,
    now: DateTime<Utc>,
) -> f64 {
    // "How urgent is it to use this account before its window resets?"
    weekly_pressure_score(capacity, weights, now)
        // "Was this window reset recently? Burning a fresh window early is the
        // highest-value thing for depletion."
        + new_window_bonus_score(capacity, weights, now)
        // Low headroom under concurrent load is where limit errors cluster.
        - five_hour_risk_score(capacity, weights)
        // Prefer healthy alternatives to accounts that recently misbehaved.
        - failure_backoff_score(capacity, weights)
}

fn weekly_pressure_score(
    capacity: &ObservedCapacity,
    weights: &PolicyWeights,
    now: DateTime<Utc>,
) -> f64 {
    // Requires remaining share, a reset time, and the window it ends. Until an
    // adapter supplies all three, the neutral "we don't know" is zero.
    let (Some(remaining_quota_fraction), Some(reset_at), Some(total_window_secs)) = (
        capacity.remaining_fraction,
        capacity.reset_at,
        window_total_seconds(capacity),
    ) else {
        return 0.0;
    };
    let remaining_time_secs = (reset_at - now).num_seconds().max(0) as f64;
    let remaining_time_fraction = (remaining_time_secs / total_window_secs).max(EPS);
    let pressure = remaining_quota_fraction / remaining_time_fraction;
    if pressure <= 0.0 {
        return 0.0;
    }
    pressure.log2().clamp(-2.0, 5.0) * weights.w_pressure
}

fn new_window_bonus_score(
    capacity: &ObservedCapacity,
    weights: &PolicyWeights,
    now: DateTime<Utc>,
) -> f64 {
    let (Some(reset_at), Some(total_window_secs)) =
        (capacity.reset_at, window_total_seconds(capacity))
    else {
        return 0.0;
    };
    // Window started at reset_at - total_window_secs (single billing window).
    let window_started_at = reset_at - chrono::Duration::seconds(total_window_secs as i64);
    let time_into_window = (now - window_started_at).num_seconds().max(0) as f64;
    if time_into_window >= weights.fresh_window_seconds {
        return 0.0;
    }
    (1.0 - time_into_window / weights.fresh_window_seconds) * weights.w_fresh
}

fn five_hour_risk_score(capacity: &ObservedCapacity, weights: &PolicyWeights) -> f64 {
    let Some(headroom_fraction) = capacity.remaining_fraction else {
        // No headroom signal: the only risk visible is concurrent load. A light
        // linear penalty still ranks two unobserved accounts by their load.
        return f64::from(capacity.concurrent_sessions) * weights.w_risk * 0.1;
    };
    // Quadratic in inverse headroom: the last tenth of a cap is where limit
    // errors arrive in clusters.
    let inv_headroom = 1.0 / headroom_fraction.max(EPS);
    inv_headroom * inv_headroom * (f64::from(capacity.concurrent_sessions) + 1.0) * weights.w_risk
}

fn failure_backoff_score(capacity: &ObservedCapacity, weights: &PolicyWeights) -> f64 {
    let failures = f64::from(capacity.consecutive_failures);
    failures * failures * weights.w_backoff
}

fn window_total_seconds(capacity: &ObservedCapacity) -> Option<f64> {
    capacity.window_seconds.map(f64::from).filter(|seconds| *seconds > 0.0)
}

const EPS: f64 = 1e-6;

/// Build an N-slot assignment for `slots_needed` sessions across the
/// provided candidates. Returns:
///
/// - At most one assignment per slot, in slot order (0..slots_needed).
/// - Each assignment names an Active, non-back-off, non-expired account
///   that is below the per-account concurrency cap.
/// - When `slots_needed > eligible_candidate_count`, multiple slots will
///   double up on the same account in round-robin order so long as no
///   account exceeds the cap. If even doubling-up would overflow the
///   cap, the returned vector is shorter than `slots_needed` and the
///   caller MUST treat the missing slots as "no eligible account".
/// - When `slots_needed == 0`, returns an empty vector.
///
/// The function is pure: no I/O, no clock except the `now` parameter,
/// no RNG. `RotationState` is consulted (read-only) to seed the
/// round-robin tie-break and starting index; advancing/saving the
/// state is the caller's responsibility (typically after the launch
/// actually succeeds, so we don't burn an index on a failed launch).
pub fn select_assignments(
    candidates: &[AccountCandidate],
    slots_needed: usize,
    weights: &PolicyWeights,
    rotation: &RotationState,
    agent: &AgentSoftware,
    now: DateTime<Utc>,
) -> Vec<AccountAssignment> {
    if slots_needed == 0 || candidates.is_empty() {
        return Vec::new();
    }

    // Compute scores in candidate order so `candidate_index` is stable.
    let preferred_index = Some(rotation.peek_next_index(agent, candidates.len()));
    let mut scored: Vec<(usize, f64)> = candidates
        .iter()
        .enumerate()
        .filter_map(|(idx, candidate)| {
            score_account(candidate, weights, now, preferred_index, idx).map(|score| (idx, score))
        })
        .collect();
    if scored.is_empty() {
        return Vec::new();
    }
    // Sort descending by score; on tie keep insertion order so the
    // rotation-jitter bonus is the only tie-break that matters.
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    // Build assignments, allowing doubling-up only as a last resort and
    // never past the per-account cap. The cap is enforced live across
    // already-issued assignments, so doubling-up never trips the same
    // account twice past its limit.
    let mut assignments: Vec<AccountAssignment> = Vec::with_capacity(slots_needed);
    let mut assigned_now: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    for slot in 0..slots_needed {
        // Prefer the eligible account with the LOWEST current assignment
        // count from this call (so N reviewers over M accounts produce a
        // round-robin spread instead of greedy doubling-up on the
        // highest-scoring account); within the same assignment count,
        // pick by descending score.
        let mut best_idx: Option<usize> = None;
        let mut best_assigned: u32 = u32::MAX;
        let mut best_score: f64 = f64::NEG_INFINITY;
        for (idx, score) in &scored {
            let cand = &candidates[*idx];
            let name = cand.account.name.as_str();
            let already = assigned_now.get(name).copied().unwrap_or(0);
            let live = cand.concurrent_sessions + already;
            if live >= weights.max_concurrent_per_account {
                continue;
            }
            let better =
                already < best_assigned || (already == best_assigned && *score > best_score);
            if best_idx.is_none() || better {
                best_idx = Some(*idx);
                best_assigned = already;
                best_score = *score;
            }
        }
        let Some(picked_idx) = best_idx else {
            // No remaining account can take another slot without
            // exceeding the cap; stop early.
            break;
        };
        let cand = &candidates[picked_idx];
        let entry = assigned_now.entry(cand.account.name.clone()).or_insert(0);
        *entry += 1;
        assignments.push(AccountAssignment {
            slot,
            account_name: cand.account.name.clone(),
        });
    }
    assignments
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{RateLimitInfo, VerifyResult};

    fn active_account(name: &str) -> Account {
        Account::new(name.to_string(), AgentSoftware::Claude)
    }

    fn cand(name: &str, concurrent: u32) -> AccountCandidate {
        AccountCandidate {
            account: active_account(name),
            concurrent_sessions: concurrent,
        }
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-05-31T12:00:00Z").unwrap().into()
    }

    // ----- Hard exclusions -----

    #[test]
    fn inactive_account_is_excluded() {
        let mut c = cand("a", 0);
        c.account.status = AccountStatus::Inactive;
        assert_eq!(
            score_account(&c, &PolicyWeights::default(), now(), None, 0),
            None
        );
    }

    #[test]
    fn account_at_concurrency_cap_is_excluded() {
        let weights = PolicyWeights {
            max_concurrent_per_account: 2,
            ..Default::default()
        };
        let c = cand("a", 2);
        assert_eq!(score_account(&c, &weights, now(), None, 0), None);
    }

    #[test]
    fn account_in_failure_backoff_window_is_excluded() {
        let mut c = cand("a", 0);
        c.account.telemetry.next_verify_after = Some(now() + chrono::Duration::seconds(60));
        assert_eq!(
            score_account(&c, &PolicyWeights::default(), now(), None, 0),
            None
        );
    }

    #[test]
    fn known_expired_account_is_excluded() {
        let mut c = cand("a", 0);
        c.account.telemetry.expires_at = Some(now() - chrono::Duration::seconds(1));
        assert_eq!(
            score_account(&c, &PolicyWeights::default(), now(), None, 0),
            None
        );
    }

    // ----- Soft scoring -----

    #[test]
    fn no_telemetry_means_only_concurrency_and_rotation_jitter_matter() {
        let weights = PolicyWeights::default();
        // Two healthy accounts, both with zero concurrency and no telemetry.
        let a = cand("a", 0);
        let b = cand("b", 1); // higher load → lower score via the no-telemetry risk term
        let sa = score_account(&a, &weights, now(), None, 0).unwrap();
        let sb = score_account(&b, &weights, now(), None, 1).unwrap();
        assert!(
            sa > sb,
            "the less-loaded account should outrank: a={sa} b={sb}"
        );
    }

    #[test]
    fn rotation_jitter_breaks_ties_for_equally_scored_accounts() {
        let weights = PolicyWeights::default();
        let a = cand("a", 0);
        let b = cand("b", 0);
        // a is preferred (index 0)
        let sa = score_account(&a, &weights, now(), Some(0), 0).unwrap();
        let sb = score_account(&b, &weights, now(), Some(0), 1).unwrap();
        assert!(
            sa > sb,
            "rotation-preferred candidate must win the tie: a={sa} b={sb}"
        );
    }

    #[test]
    fn consecutive_failures_lower_the_score_quadratically() {
        let weights = PolicyWeights::default();
        let a = cand("a", 0);
        let mut b = cand("b", 0);
        b.account.telemetry.consecutive_failures = 3;
        let sa = score_account(&a, &weights, now(), None, 0).unwrap();
        let sb = score_account(&b, &weights, now(), None, 1).unwrap();
        assert!(
            sa > sb + 30.0,
            "3 consecutive failures should impose a noticeable penalty: a={sa} b={sb}"
        );
    }

    // ----- Multi-slot assignment -----

    #[test]
    fn select_returns_one_assignment_per_slot_when_supply_matches_demand() {
        let cands = vec![cand("a", 0), cand("b", 0), cand("c", 0)];
        let rotation = RotationState::new();
        let weights = PolicyWeights::default();
        let result = select_assignments(
            &cands,
            3,
            &weights,
            &rotation,
            &AgentSoftware::Claude,
            now(),
        );
        assert_eq!(result.len(), 3);
        let mut names: Vec<&str> = result.iter().map(|a| a.account_name.as_str()).collect();
        names.sort();
        assert_eq!(names, vec!["a", "b", "c"]);
    }

    #[test]
    fn select_doubles_up_to_the_cap_when_slots_exceed_account_count() {
        let weights = PolicyWeights {
            max_concurrent_per_account: 2,
            ..Default::default()
        };
        let cands = vec![cand("a", 0), cand("b", 0)];
        let rotation = RotationState::new();
        // 4 slots, 2 accounts at cap=2 → exactly 4 assignments, 2 per account.
        let result = select_assignments(
            &cands,
            4,
            &weights,
            &rotation,
            &AgentSoftware::Claude,
            now(),
        );
        assert_eq!(result.len(), 4);
        let a_count = result.iter().filter(|x| x.account_name == "a").count();
        let b_count = result.iter().filter(|x| x.account_name == "b").count();
        assert_eq!(a_count, 2);
        assert_eq!(b_count, 2);
    }

    #[test]
    fn select_stops_early_when_doubling_up_would_exceed_the_cap() {
        let weights = PolicyWeights {
            max_concurrent_per_account: 1,
            ..Default::default()
        };
        let cands = vec![cand("a", 0), cand("b", 0)];
        let rotation = RotationState::new();
        // 5 slots, cap=1, only 2 accounts → max 2 assignments.
        let result = select_assignments(
            &cands,
            5,
            &weights,
            &rotation,
            &AgentSoftware::Claude,
            now(),
        );
        assert_eq!(result.len(), 2);
    }

    #[test]
    fn select_respects_pre_existing_concurrency_against_the_cap() {
        let weights = PolicyWeights {
            max_concurrent_per_account: 2,
            ..Default::default()
        };
        // `a` already has 2 live sessions → excluded entirely.
        // `b` has none → can take both slots up to cap=2.
        let cands = vec![cand("a", 2), cand("b", 0)];
        let rotation = RotationState::new();
        let result = select_assignments(
            &cands,
            2,
            &weights,
            &rotation,
            &AgentSoftware::Claude,
            now(),
        );
        assert_eq!(result.len(), 2);
        assert!(result.iter().all(|x| x.account_name == "b"));
    }

    #[test]
    fn select_returns_empty_when_no_account_is_eligible() {
        let weights = PolicyWeights::default();
        let mut a = cand("a", 0);
        a.account.status = AccountStatus::Inactive;
        let mut b = cand("b", 0);
        b.account.telemetry.expires_at = Some(now() - chrono::Duration::seconds(1));
        let cands = vec![a, b];
        let rotation = RotationState::new();
        let result = select_assignments(
            &cands,
            3,
            &weights,
            &rotation,
            &AgentSoftware::Claude,
            now(),
        );
        assert!(result.is_empty());
    }

    #[test]
    fn select_returns_empty_for_zero_slots() {
        let cands = vec![cand("a", 0)];
        let rotation = RotationState::new();
        let weights = PolicyWeights::default();
        let result = select_assignments(
            &cands,
            0,
            &weights,
            &rotation,
            &AgentSoftware::Claude,
            now(),
        );
        assert!(result.is_empty());
    }

    // ----- Rotation seeds the starting account when scores are equal -----

    #[test]
    fn select_starts_rotation_at_the_index_recorded_by_state() {
        // Three equally-scored accounts, rotation says start at index 2.
        let weights = PolicyWeights::default();
        let cands = vec![cand("a", 0), cand("b", 0), cand("c", 0)];
        let mut rotation = RotationState::new();
        rotation.set_index(&AgentSoftware::Claude, 2);
        let result = select_assignments(
            &cands,
            3,
            &weights,
            &rotation,
            &AgentSoftware::Claude,
            now(),
        );
        assert_eq!(result.len(), 3);
        // The rotation jitter gives candidate c (index 2) the highest score,
        // so slot 0 maps to "c".
        assert_eq!(result[0].account_name, "c");
    }

    // ----- Future-proofing: with telemetry, scoring still produces sensible numbers -----

    #[test]
    fn rate_limit_remaining_drives_risk_term_when_available() {
        let weights = PolicyWeights::default();
        let mut a = cand("a", 1);
        a.account.telemetry.rate_limits = Some(RateLimitInfo {
            requests_used: Some(10),
            requests_limit: Some(100),
            requests_remaining: Some(90),
            reset_at: Some(now() + chrono::Duration::hours(5)),
            window_seconds: None,
            observed_at: now(),
            usage_percent: Some(10),
        });
        let mut b = cand("b", 1);
        b.account.telemetry.rate_limits = Some(RateLimitInfo {
            requests_used: Some(90),
            requests_limit: Some(100),
            requests_remaining: Some(10),
            reset_at: Some(now() + chrono::Duration::hours(5)),
            window_seconds: None,
            observed_at: now(),
            usage_percent: Some(90),
        });
        let sa = score_account(&a, &weights, now(), None, 0).unwrap();
        let sb = score_account(&b, &weights, now(), None, 1).unwrap();
        // b has 10% headroom, a has 90% → b's risk penalty must be much
        // larger, so a outranks b.
        assert!(
            sa > sb,
            "low-headroom account must rank below high-headroom: a={sa} b={sb}"
        );
    }

    #[test]
    fn test_select_via_policy_consumes_window_pressure() {
        let weights = PolicyWeights::default();
        let mut urgent = cand("urgent-window", 0);
        urgent.account.telemetry.rate_limits = Some(RateLimitInfo {
            requests_used: Some(10),
            requests_limit: Some(100),
            requests_remaining: Some(90),
            reset_at: Some(now() + chrono::Duration::hours(6)),
            window_seconds: Some(7 * 24 * 60 * 60),
            observed_at: now(),
            usage_percent: Some(10),
        });
        let mut relaxed = cand("relaxed-window", 0);
        relaxed.account.telemetry.rate_limits = Some(RateLimitInfo {
            requests_used: Some(10),
            requests_limit: Some(100),
            requests_remaining: Some(90),
            reset_at: Some(now() + chrono::Duration::days(6)),
            window_seconds: Some(7 * 24 * 60 * 60),
            observed_at: now(),
            usage_percent: Some(10),
        });

        let urgent_score = score_account(&urgent, &weights, now(), None, 0).unwrap();
        let relaxed_score = score_account(&relaxed, &weights, now(), None, 1).unwrap();
        assert!(
            urgent_score > relaxed_score,
            "the account with the same remaining quota but less time left should rank higher \
             so quota is depleted before reset: urgent={urgent_score} relaxed={relaxed_score}"
        );

        let rotation = RotationState::new();
        let assignments = select_assignments(
            &[relaxed, urgent],
            1,
            &weights,
            &rotation,
            &AgentSoftware::Claude,
            now(),
        );
        assert_eq!(
            assignments,
            vec![AccountAssignment {
                slot: 0,
                account_name: "urgent-window".to_string(),
            }],
            "Auto selection should consume explicit window pressure, not input order"
        );
    }

    /// Codex reports only a consumed percentage, never request counts.
    fn percent_only(used: u8, resets_in: chrono::Duration) -> RateLimitInfo {
        RateLimitInfo {
            requests_used: None,
            requests_limit: None,
            requests_remaining: None,
            reset_at: Some(now() + resets_in),
            window_seconds: Some(7 * 24 * 60 * 60),
            observed_at: now(),
            usage_percent: Some(used),
        }
    }

    #[test]
    fn percentage_only_telemetry_drives_window_pressure() {
        // Regression: every soft term used to require request counts, so Codex
        // accounts contributed nothing and selection fell back to input order.
        let weights = PolicyWeights::default();
        // Waste means a lot left and little time to use it. 70% of a weekly
        // allowance with a day to go will mostly expire unused at any normal
        // pace, so it must be spent before 90% that has six more days.
        let mut expiring = cand("resets-tomorrow", 0);
        expiring.account.telemetry.rate_limits = Some(percent_only(30, chrono::Duration::days(1)));
        let mut fresh = cand("resets-in-six-days", 0);
        fresh.account.telemetry.rate_limits = Some(percent_only(10, chrono::Duration::days(6)));

        let expiring_score = score_account(&expiring, &weights, now(), None, 0).unwrap();
        let fresh_score = score_account(&fresh, &weights, now(), None, 1).unwrap();
        assert!(
            expiring_score > fresh_score,
            "70% left that expires tomorrow must be spent before 90% left for six more days: \
             expiring={expiring_score} fresh={fresh_score}"
        );

        // By contrast 20% left with a day to go is roughly on pace and near its
        // cap, so the policy rightly does not chase it: that is not waste.
        let mut on_pace = cand("on-pace", 0);
        on_pace.account.telemetry.rate_limits = Some(percent_only(80, chrono::Duration::days(1)));
        assert!(score_account(&on_pace, &weights, now(), None, 0).unwrap() < fresh_score);

        assert_eq!(
            select_assignments(
                &[fresh, expiring],
                1,
                &weights,
                &RotationState::new(),
                &AgentSoftware::Codex,
                now(),
            ),
            vec![AccountAssignment {
                slot: 0,
                account_name: "resets-tomorrow".to_string(),
            }],
        );
    }

    #[test]
    fn percentage_only_telemetry_drives_headroom_risk() {
        let weights = PolicyWeights::default();
        let low = ObservedCapacity {
            remaining_fraction: Some(0.05),
            concurrent_sessions: 1,
            ..Default::default()
        };
        let ample = ObservedCapacity {
            remaining_fraction: Some(0.9),
            concurrent_sessions: 1,
            ..Default::default()
        };
        assert!(score_observed(&low, &weights, now()) < score_observed(&ample, &weights, now()));

        let mut near_cap = cand("near-cap", 1);
        near_cap.account.telemetry.rate_limits = Some(percent_only(95, chrono::Duration::days(3)));
        let mut unobserved = cand("unobserved", 1);
        unobserved.account.telemetry.rate_limits = None;
        assert!(
            score_account(&near_cap, &weights, now(), None, 0).unwrap()
                < score_account(&unobserved, &weights, now(), None, 1).unwrap(),
            "an account at 95% of its cap under load is riskier than one with no signal"
        );
    }

    #[test]
    fn request_counts_take_precedence_over_percentage() {
        // Both supplied and disagreeing: counts are the more precise source and
        // must keep scoring exactly as it was before percentages were read.
        let rl = RateLimitInfo {
            requests_used: Some(10),
            requests_limit: Some(100),
            requests_remaining: Some(90),
            reset_at: None,
            window_seconds: None,
            observed_at: now(),
            usage_percent: Some(99),
        };
        assert_eq!(remaining_fraction(&rl), Some(0.9));
        let percent_only = RateLimitInfo {
            requests_limit: None,
            requests_remaining: None,
            ..rl.clone()
        };
        assert_eq!(percent_only.usage_percent, Some(99));
        assert!((remaining_fraction(&percent_only).unwrap() - 0.01).abs() < 1e-9);
        let nothing = RateLimitInfo {
            usage_percent: None,
            ..percent_only
        };
        assert_eq!(remaining_fraction(&nothing), None);
    }

    // Sanity that VerifyResult is wired through HealthTelemetry without
    // accidentally being read by the policy (we only consult counter +
    // back-off time, not the enum value itself).
    #[test]
    fn verify_result_does_not_directly_influence_score() {
        let weights = PolicyWeights::default();
        let mut a = cand("a", 0);
        a.account.telemetry.last_verify_result = Some(VerifyResult::Success);
        let mut b = cand("b", 0);
        b.account.telemetry.last_verify_result = Some(VerifyResult::Error);
        // Without consecutive_failures or back-off, the verify-result enum
        // alone does not change the score.
        let sa = score_account(&a, &weights, now(), None, 0).unwrap();
        let sb = score_account(&b, &weights, now(), None, 1).unwrap();
        assert_eq!(sa, sb);
    }
}
