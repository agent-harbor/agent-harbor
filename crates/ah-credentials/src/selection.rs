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
//! See `specs/Credentials-Management.md` for the standalone problem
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

use crate::account_limits::{AccountLimits, LimitSnapshotSource};
use crate::rotation::RotationState;
use crate::two_factor::{AutonomyLevel, AutonomyPolicy};
use crate::types::{
    Account, AccountStatus, AgentSoftware, HealthTelemetry, RateLimitInfo, supports_usage_reset,
};
use chrono::{DateTime, Duration, Utc};

use crate::admission::{
    AccountGateInput, AdmissionConfig, AdmissionDecision, AdmissionOutcome, ConcurrencyBounds,
    FIVE_HOUR_WINDOW_MS, GateStateRow, GatingWindow, SessionForecast, admission_eta, admit,
    concurrency_bound, join_live_set,
};
pub use crate::selection_admission::{
    ADMISSION_DEFERRED_CAUSE, AccountEvaluation, AdmissionInputs, AdmissionWait, AdmittedSelection,
    LaunchClass, SHIPPED_MAX_CONCURRENT_PER_ACCOUNT, SlotAdmission,
    WEEKLY_ADMISSION_DEFERRED_CAUSE, gate_input_from_limits,
};

/// Per-account runtime input to the policy. Pairs registry state with
/// live daemon load and the account's usage windows. Health telemetry
/// (back-off, expiry, failures) lives on [`Account`] (via
/// `account.telemetry`); this struct bundles what the registry doesn't
/// track.
#[derive(Debug, Clone)]
pub struct AccountCandidate {
    pub account: Account,
    /// The account's usage windows, from a [`LimitSnapshotSource`] (the
    /// account limits store in production; `specs/Account-Limits-Dashboard.md`,
    /// milestone AL9). `weekly` feeds `weekly_pressure`, `new_window_bonus`
    /// and the M11 planner; `rolling_5h` feeds `five_hour_risk`. Empty when
    /// nothing observed the account, which every component reads as "no
    /// telemetry".
    pub limits: AccountLimits,
    /// Number of AH-managed sessions currently using this account.
    /// Should be sourced from the daemon's live session registry; pass
    /// `0` when no daemon is reachable (a single launcher knows its own
    /// session is the only one).
    pub concurrent_sessions: u32,
    /// `N` of the overdue boost for this account alone, in seconds: the
    /// operator's per-account depletion target
    /// (`[credentials.selection.overdue-boost.accounts."<agent>:<name>"]`,
    /// [`crate::OverdueBoostSettings`]). `None` uses the agent's
    /// [`PolicyWeights::overdue_target_seconds`].
    pub overdue_target_seconds: Option<f64>,
}

/// Live per-account session counts, keyed by account name: how many
/// AH-managed sessions currently run (or are launching / resuming) on each
/// account. Sourced from the durable session registry
/// (`ah_local_db::SessionStore::live_account_session_counts`); an account
/// absent from the map has no live session.
pub type LiveSessionCounts = std::collections::HashMap<String, u32>;

/// Pair each account with its live session count from `live` and its usage
/// windows from `limits`, producing the [`AccountCandidate`]s the policy
/// scores. This is the one place launch-time selection turns registry
/// accounts into candidates, so the rolling-cap risk term and the per-account
/// concurrency cap see the real load instead of a hard-coded zero, and the
/// window terms see the account limits store.
pub fn candidates_with_live_counts(
    accounts: &[Account],
    live: &LiveSessionCounts,
    limits: &dyn LimitSnapshotSource,
) -> Vec<AccountCandidate> {
    accounts
        .iter()
        .map(|account| AccountCandidate {
            account: account.clone(),
            limits: limits.account_limits(account),
            concurrent_sessions: live.get(&account.name).copied().unwrap_or(0),
            overdue_target_seconds: None,
        })
        .collect()
}

/// Pick the account a session falls back to when its persisted
/// `associated_account` can no longer be bound (deleted, deactivated or no
/// longer permitted) — the crash-restore / resume fallback of
/// `specs/Credentials-Management.md` § Durable Persistence and Lifecycle
/// Preservation, item 2.
///
/// Only `permitted` account names are considered (the caller has already
/// applied the session's persisted repository LLM policy); among them the
/// scored policy decides with the live per-account load and the usage windows
/// of `limits`. Returns `None` when no permitted account is eligible.
pub fn select_permitted_fallback(
    accounts: &[Account],
    permitted: &[String],
    live: &LiveSessionCounts,
    limits: &dyn LimitSnapshotSource,
    rotation: &RotationState,
    agent: &AgentSoftware,
    now: DateTime<Utc>,
) -> Option<String> {
    let eligible: Vec<Account> = accounts
        .iter()
        .filter(|account| permitted.iter().any(|name| name == &account.name))
        .cloned()
        .collect();
    let candidates = candidates_with_live_counts(&eligible, live, limits);
    select_assignments(
        &candidates,
        1,
        &PolicyWeights::default(),
        rotation,
        agent,
        now,
    )
    .into_iter()
    .next()
    .map(|assignment| assignment.account_name)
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
    /// `B` of the exponential overdue boost: the boost an overdue account
    /// with unspent weekly quota reaches at its reset (`MAS-AREQ7`,
    /// `MAS-INV28`, `specs/Credentials-Management.md` § Expiry-weighted
    /// ordering). Finite. [`PolicyWeights::overdue_scale`] raises a value
    /// below the combined spread of the other score terms to just above it,
    /// so a configured `B` can never stop the boost from dominating.
    pub w_overdue: f64,
    /// `N` of the overdue boost: how far into the weekly window an account
    /// should have been depleted, in seconds. Default 2 days of the 7-day
    /// window. This is the per-agent setting (these weights are the
    /// per-agent weights); an account's own target
    /// ([`AccountCandidate::overdue_target_seconds`]) replaces it for that
    /// account.
    pub overdue_target_seconds: f64,
    /// `τ` of the overdue boost: its time constant, in seconds. Default half
    /// a day, the operator's choice of 2026-11-17 from the `X14` grid
    /// (`specs/Credentials-Management.md` § Expiry-weighted ordering); the
    /// one source of the default, which every site reads.
    pub overdue_tau_seconds: f64,
    /// The unused weekly share below which an account has no quota left to
    /// spend and the boost is neutral: 2 %, as in `SEL-T-504`.
    pub overdue_floor_fraction: f64,
    /// The lowest 5-hour headroom the admission stage accepts, which bounds
    /// `five_hour_risk` for the spread `B` must exceed. The admission stage
    /// (`MAS-AREQ2`) has not shipped; until it does this is the shipped
    /// at-limit fraction, below which an account is treated as at its limit.
    pub admission_min_headroom: f64,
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
            max_concurrent_per_account:
                crate::selection_admission::SHIPPED_MAX_CONCURRENT_PER_ACCOUNT,
            w_overdue: 2_500.0,
            overdue_target_seconds: 2.0 * 86_400.0,
            overdue_tau_seconds: 0.5 * 86_400.0,
            overdue_floor_fraction: 0.02,
            admission_min_headroom: AT_LIMIT_FRACTION,
        }
    }
}

impl PolicyWeights {
    /// The base weights under the operator's configured
    /// `[credentials.selection] max-concurrent-per-account`: the shipped
    /// defaults with that cap, never below 1 (a cap of 0 would exclude every
    /// account). `None` (unset) keeps the shipped cap. The one place both
    /// selection sites (the local launcher and the proxy host) turn the
    /// configured cap into weights (`MAS-INV7`, `MAS-CON1`).
    pub fn with_configured_cap(max_concurrent_per_account: Option<u32>) -> Self {
        let shipped = Self::default();
        Self {
            max_concurrent_per_account: max_concurrent_per_account
                .map_or(shipped.max_concurrent_per_account, |cap| cap.max(1)),
            ..shipped
        }
    }

    /// The combined spread (largest possible total minus smallest) of the
    /// score terms the overdue boost must dominate: `weekly_pressure`,
    /// `new_window_bonus`, `five_hour_risk` at the lowest headroom admission
    /// accepts with the most sessions an admitted account can hold, and
    /// `rotation_jitter` (`SEL-T-523`). `failure_backoff` is not in it: an
    /// account inside its back-off window is a hard exclusion, so only the
    /// small penalties of an account outside it remain.
    pub fn other_terms_spread(&self) -> f64 {
        // `weekly_pressure` is `clamp(log2(p), -2, 5) * w_pressure`.
        let pressure = (5.0 - (-2.0)) * self.w_pressure;
        let fresh = self.w_fresh;
        // `five_hour_risk` is largest at the lowest headroom with the most
        // live sessions an admitted account holds (one below the cap).
        let headroom = self.admission_min_headroom.max(EPS);
        let risk =
            self.w_risk * f64::from(self.max_concurrent_per_account.max(1)) / (headroom * headroom);
        pressure + fresh + risk + self.w_rotation
    }

    /// `B` as the boost uses it: [`PolicyWeights::w_overdue`], never below
    /// the spread of the other terms (so the boost dominates) and always
    /// finite (`MAS-INV10`).
    pub fn overdue_scale(&self) -> f64 {
        let floor = self.other_terms_spread() + 1.0;
        if self.w_overdue.is_finite() {
            self.w_overdue.max(floor)
        } else {
            floor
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
    if candidate.concurrent_sessions >= weights.max_concurrent_per_account {
        return None;
    }
    score_without_cap(candidate, weights, now, preferred_index, candidate_index)
}

/// Whether `account` passes the scored selection's hard exclusions at `now`
/// (the account is active, not in a verification back-off and its credential
/// not expired): the exclusions every score applies before it reads any
/// window. Exposed so that the proxy's selection metrics count the same
/// candidates the selection weighs (OBS-AREQ17, `account_reset_order_bindings_total`);
/// it decides nothing by itself.
///
/// Note: it does not call `HealthTelemetry::should_skip_verification` /
/// `is_known_expired`, because those consult the wall clock and would make
/// the selection non-deterministic in tests; the explicit `now` is used
/// throughout instead.
pub fn passes_hard_exclusions(account: &Account, now: DateTime<Utc>) -> bool {
    if account.status != AccountStatus::Active {
        return false;
    }
    if account.telemetry.next_verify_after.is_some_and(|next_after| now < next_after) {
        return false;
    }
    if account.telemetry.expires_at.is_some_and(|expires_at| now >= expires_at) {
        return false;
    }
    true
}

/// [`score_account`] without its concurrency-cap exclusion: the other hard
/// exclusions, then the score. The admission-aware selection
/// ([`select_assignments_admitted`]) applies the cap itself, because which
/// cap applies depends on the gate's availability for the account
/// (`OD-10`, [`crate::admission::concurrency_bound`]).
fn score_without_cap(
    candidate: &AccountCandidate,
    weights: &PolicyWeights,
    now: DateTime<Utc>,
    preferred_index: Option<usize>,
    candidate_index: usize,
) -> Option<f64> {
    if !passes_hard_exclusions(&candidate.account, now) {
        return None;
    }

    // -------- AL48-SEL (account-limits AL52) --------
    // Everything below reads the candidate's 5-hour state, and only here,
    // after the hard exclusions above: an `absent` state never re-admits an
    // account they exclude (`specs/Credentials-Management.md` § AL48-SEL,
    // clauses 2 and 3). For an `absent` account the superseded `rolling_5h`
    // row is not read (`five_hour_risk` is 0) and the weekly terms bind
    // alone; `present` and `unknown` read exactly as before AL48 (clause 5).
    // The held-limit rule is `AccountLimits::limited_until`, applied by
    // `select_assignments_biased` to the candidates scored here.
    let mut score = 0.0;

    // -------- weekly_pressure --------
    // "How urgent is it to use this account before its window resets?"
    // Requires the window's unused share (from counts, else its usage
    // percentage; [`remaining_fraction`]) and a known reset time. Until a
    // provider adapter populates these, the pressure term is silently 0 —
    // which is the right neutral default for "we don't know".
    score += weekly_pressure_score(candidate.limits.weekly.as_ref(), weights, now);

    // -------- new_window_bonus --------
    // "Was this account's window reset recently? Burning a fresh window
    // early is the highest-EV thing we can do for weekly depletion."
    // Approximated from `reset_at - <typical window length>` once an
    // adapter records the window length; today only zero-contribution.
    score += new_window_bonus_score(candidate.limits.weekly.as_ref(), weights, now);

    // -------- overdue_boost (MAS-AREQ7, MAS-INV28) --------
    // Past its depletion target with quota unspent, an account's boost grows
    // exponentially toward the weekly reset, so the earlier reset wins. It is
    // a score term only: it sits after the hard exclusions above (an
    // excluded account returns `None` before it), and `select_assignments`
    // drops a held account before it ranks, so it only orders the
    // candidates that survived every earlier stage and adds none. The boost
    // reads only the weekly window, so an account with no 5-hour limit
    // (AL48-SEL) is ordered by its weekly reset with no 5-hour window
    // invented for it.
    score += overdue_boost(candidate, weights, now);

    // -------- five_hour_risk (rolling-cap risk) --------
    // Penalises low headroom × current concurrent load. Quadratic in
    // inverse headroom matches the observed shape where the last 10%
    // of the cap is where 429s appear in clusters.
    score -= five_hour_risk_score(candidate, weights);

    // -------- failure_backoff --------
    // Outside the hard back-off window, soft-penalise accounts that have
    // recently misbehaved so the policy prefers a healthy alternative.
    score -= failure_backoff_score(&candidate.account.telemetry, weights);

    // -------- rotation jitter --------
    if Some(candidate_index) == preferred_index {
        score += weights.w_rotation;
    }

    Some(score)
}

/// The exponential overdue boost of `MAS-AREQ7`:
/// `B * (exp(o / τ) - 1) / (exp(O / τ) - 1)`, where `o` is the time past the
/// depletion target (`N` into the weekly window) and `O` the time from the
/// target to the reset. It is `0` (the neutral value of `MAS-INV4`) with no
/// weekly reading, no window length or reset time, before the target, below
/// the unused-share floor, or when the settings leave no window past the
/// target; it never exceeds `B` ([`PolicyWeights::overdue_scale`],
/// `MAS-INV10`), because `o` is capped at `O`.
///
/// For one window length and one `N` an earlier reset means a larger `o` at
/// any instant, so the larger boost goes to the earlier reset and the boost
/// alone yields the reset order. This function only scores a candidate;
/// admission is decided elsewhere (`MAS-INV28`).
pub fn overdue_boost(
    candidate: &AccountCandidate,
    weights: &PolicyWeights,
    now: DateTime<Utc>,
) -> f64 {
    let Some(rl) = candidate.limits.weekly.as_ref() else {
        return 0.0;
    };
    let (Some(unused), Some(reset_at)) = (remaining_fraction(rl), rl.reset_at) else {
        return 0.0;
    };
    let Some(window_secs) = window_total_seconds(rl, reset_at) else {
        return 0.0;
    };
    if unused < weights.overdue_floor_fraction {
        return 0.0;
    }
    let target = candidate.overdue_target_seconds.unwrap_or(weights.overdue_target_seconds);
    let tau = weights.overdue_tau_seconds;
    if !target.is_finite() || !tau.is_finite() || target < 0.0 || tau <= 0.0 {
        return 0.0;
    }
    // `O`: the stretch of the window after the target. None, no boost.
    let until_reset_from_target = window_secs - target;
    if until_reset_from_target <= 0.0 {
        return 0.0;
    }
    let window_start = reset_at - Duration::milliseconds((window_secs * 1000.0) as i64);
    let elapsed = (now - window_start).num_milliseconds() as f64 / 1000.0;
    let past_target = elapsed - target;
    if past_target <= 0.0 {
        return 0.0;
    }
    // Capped at the reset: the boost is `B` there and never more.
    let x = past_target.min(until_reset_from_target) / tau;
    let y = until_reset_from_target / tau;
    // `expm1` keeps the ratio exact for small arguments. A long window on a
    // short time constant would overflow `exp`; there the denominator is
    // dominated by its exponential and the ratio is `exp(x - y)` to within
    // rounding.
    let ratio = if y > 600.0 {
        (x - y).exp()
    } else {
        x.exp_m1() / y.exp_m1()
    };
    weights.overdue_scale() * ratio
}

/// Which key of the load-fallback order put a candidate ahead of the next one
/// ([`rank_load_fallback`]). The proxy host logs it as the decision reason
/// beside the unchanged `load_fallback` reason of the capture-session answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadFallbackDecider {
    /// Only one candidate was ranked, so no key decided.
    Sole,
    /// A candidate the limit book holds as limited ranks after a free one.
    Limited,
    /// The live load differed: the least-loaded account leads.
    Load,
    /// The preference tier differed (a configured tier ranks above the
    /// reset ordering).
    Tier,
    /// The load and the tier tied and the earlier weekly reset decided
    /// (`MAS-AREQ7`).
    WeeklyReset,
    /// Everything tied but the name.
    Name,
}

impl LoadFallbackDecider {
    /// The spelling used in logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sole => "sole_candidate",
            Self::Limited => "limited",
            Self::Load => "load",
            Self::Tier => "preference_tier",
            Self::WeeklyReset => "weekly_reset",
            Self::Name => "name",
        }
    }
}

/// The weekly reset that counts for the load-fallback tie-break: the weekly
/// window's reset time while the account still holds unspent weekly quota
/// (at or above the unused-share floor of the overdue boost). An account with
/// no weekly reading, or with none of its weekly quota left, has none: it is
/// neither favoured by `MAS-AREQ7` (`MAS-INV4`) nor excluded by it.
fn counted_weekly_reset(
    candidate: &AccountCandidate,
    weights: &PolicyWeights,
) -> Option<DateTime<Utc>> {
    let rl = candidate.limits.weekly.as_ref()?;
    let reset_at = rl.reset_at?;
    match remaining_fraction(rl) {
        Some(unused) if unused < weights.overdue_floor_fraction => None,
        _ => Some(reset_at),
    }
}

/// Rank `candidates` for the load fallback (step 5 of
/// `specs/Remote-LLM-Proxy-Account-Selection.md` § Which account a session
/// gets): the accounts the scored selection did not take, each of which is
/// at the cap, backed off or limited, so load never refuses a session.
/// Returns indices into `candidates`, best first, each with the key that put
/// it ahead of the next.
///
/// The order is: not limited (`limited[i]` is false) before limited, the
/// fewest live sessions, the lowest preference tier (`tiers[i]`; a configured
/// tier outranks the reset ordering), the earliest weekly reset, then the
/// name (`MAS-AREQ7`, `specs/Credentials-Management.md` § Expiry-weighted
/// ordering: where no boost applies the fallback breaks the tie by tier, then
/// earliest weekly reset, then name). An account with no counted weekly reset
/// ([`counted_weekly_reset`]) ranks after every one with a reset. The reset
/// is a tie-break only: it never moves an account ahead of a less-loaded
/// one, and it admits and excludes nothing (`MAS-INV28`): the result holds
/// every input index once.
///
/// A missing `limited` or `tiers` entry reads as free and tier 0.
pub fn rank_load_fallback(
    candidates: &[AccountCandidate],
    limited: &[bool],
    tiers: &[usize],
    weights: &PolicyWeights,
) -> Vec<(usize, LoadFallbackDecider)> {
    use std::cmp::Ordering;

    // One comparison reporting the key that decided it, so the order and the
    // reason cannot drift apart.
    let compare = |a: usize, b: usize| -> (Ordering, LoadFallbackDecider) {
        let (ca, cb) = (&candidates[a], &candidates[b]);
        let flag = |i: usize| limited.get(i).copied().unwrap_or(false);
        let tier = |i: usize| tiers.get(i).copied().unwrap_or(0);
        let keys: [(Ordering, LoadFallbackDecider); 5] = [
            (flag(a).cmp(&flag(b)), LoadFallbackDecider::Limited),
            (
                ca.concurrent_sessions.cmp(&cb.concurrent_sessions),
                LoadFallbackDecider::Load,
            ),
            (tier(a).cmp(&tier(b)), LoadFallbackDecider::Tier),
            (
                // `None` (no counted reset) sorts after every `Some`.
                match (
                    counted_weekly_reset(ca, weights),
                    counted_weekly_reset(cb, weights),
                ) {
                    (Some(x), Some(y)) => x.cmp(&y),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => Ordering::Equal,
                },
                LoadFallbackDecider::WeeklyReset,
            ),
            (
                ca.account.name.cmp(&cb.account.name),
                LoadFallbackDecider::Name,
            ),
        ];
        keys.into_iter()
            .find(|(ordering, _)| *ordering != Ordering::Equal)
            .unwrap_or((Ordering::Equal, LoadFallbackDecider::Name))
    };
    let mut order: Vec<usize> = (0..candidates.len()).collect();
    order.sort_by(|a, b| compare(*a, *b).0);
    let mut ranked: Vec<(usize, LoadFallbackDecider)> = Vec::with_capacity(order.len());
    for (position, index) in order.iter().enumerate() {
        let decider = match order.get(position + 1) {
            Some(next) => compare(*index, *next).1,
            // The last one is placed by what separated it from the one before.
            None => match position.checked_sub(1) {
                Some(previous) => compare(order[previous], *index).1,
                None => LoadFallbackDecider::Sole,
            },
        };
        ranked.push((*index, decider));
    }
    ranked
}

/// `weekly_pressure` of the account-wide weekly window `weekly`.
fn weekly_pressure_score(
    weekly: Option<&RateLimitInfo>,
    weights: &PolicyWeights,
    now: DateTime<Utc>,
) -> f64 {
    let Some(rl) = weekly else {
        return 0.0;
    };
    // Need the unused share and reset_at to compute pressure.
    let (Some(remaining_quota_fraction), Some(reset_at)) = (remaining_fraction(rl), rl.reset_at)
    else {
        return 0.0;
    };
    let total_window_secs = window_total_seconds(rl, reset_at).unwrap_or(0.0);
    if total_window_secs <= 0.0 {
        return 0.0;
    }
    let remaining_time_secs = (reset_at - now).num_seconds().max(0) as f64;
    let remaining_time_fraction = (remaining_time_secs / total_window_secs).max(EPS);
    let pressure = remaining_quota_fraction / remaining_time_fraction;
    // A spent quota (pressure 0) is the least pressure there is: `log2(0)` is
    // negative infinity, clamped to the floor like any nearly spent window.
    // It used to return the neutral 0.0 of "no telemetry", so an exhausted
    // account outranked a 90 %-used one and tied with an account nobody had
    // observed (fleet bug FC10).
    let log_pressure = if pressure > 0.0 {
        pressure.log2()
    } else {
        f64::NEG_INFINITY
    };
    log_pressure.clamp(-2.0, 5.0) * weights.w_pressure
}

/// `new_window_bonus` of the account-wide weekly window `weekly`.
fn new_window_bonus_score(
    weekly: Option<&RateLimitInfo>,
    weights: &PolicyWeights,
    now: DateTime<Utc>,
) -> f64 {
    let Some(rl) = weekly else {
        return 0.0;
    };
    let Some(reset_at) = rl.reset_at else {
        return 0.0;
    };
    let Some(total_window_secs) = window_total_seconds(rl, reset_at) else {
        return 0.0;
    };
    if total_window_secs <= 0.0 {
        return 0.0;
    }
    // Window started at reset_at - total_window_secs (single billing window).
    let window_started_at = reset_at - chrono::Duration::seconds(total_window_secs as i64);
    let time_into_window = (now - window_started_at).num_seconds().max(0) as f64;
    if time_into_window >= weights.fresh_window_seconds {
        return 0.0;
    }
    let freshness = 1.0 - (time_into_window / weights.fresh_window_seconds);
    freshness * weights.w_fresh
}

/// `five_hour_risk` of the account-wide rolling 5-hour window.
///
/// 0 when the account's 5-hour limit is `absent` (AL48-SEL, clause 4): an
/// absent limit is not a 0 % window and not a 100 % one, and it has no
/// 5-hour term at all, not even the load term of "no telemetry", so the
/// superseded `rolling_5h` row (a reading taken before verification) is not
/// read.
fn five_hour_risk_score(candidate: &AccountCandidate, weights: &PolicyWeights) -> f64 {
    if candidate.limits.five_hour_superseded() {
        return 0.0;
    }
    let rl = match candidate.limits.five_hour_window() {
        Some(rl) => rl,
        None => {
            // No telemetry → the only risk signal we have is concurrent
            // session count. Light linear penalty so that two accounts
            // with no telemetry but different loads still rank correctly.
            return (candidate.concurrent_sessions as f64) * weights.w_risk * 0.1;
        }
    };
    let Some(headroom_fraction) = remaining_fraction(rl) else {
        return (candidate.concurrent_sessions as f64) * weights.w_risk * 0.1;
    };
    let inv_headroom = 1.0 / headroom_fraction.max(EPS);
    inv_headroom * inv_headroom * (candidate.concurrent_sessions as f64 + 1.0) * weights.w_risk
}

/// The unused share of one window, in `[0, 1]`: the `remaining_quota_fraction`
/// of `weekly_pressure` and the headroom of `five_hour_risk`
/// (`specs/Credentials-Management.md` § Scored selection, "Window inputs").
///
/// A window that reports counts gives `remaining / limit`. A window that
/// reports only a usage percentage (the Claude unified and Codex limit
/// headers, the Claude usage page) gives `1 - usage_percent / 100`. Counts win
/// when both are present, so a reading that carries counts scores exactly as
/// it did before percentages were read. `None` when the window reports
/// neither, which every component reads as "no telemetry".
pub fn remaining_fraction(rl: &RateLimitInfo) -> Option<f64> {
    match (rl.requests_limit, rl.requests_remaining) {
        (Some(limit), Some(remaining)) if limit > 0 => {
            Some((remaining as f64 / limit as f64).clamp(0.0, 1.0))
        }
        _ => rl
            .usage_percent
            .map(|percent| ah_account_limits::unspent_share_from_used_percent(f64::from(percent))),
    }
}

/// The weekly expiry of `limits` at `now` (`MAS-AREQ7`): the reset of the
/// account-wide weekly window, the share of it still unspent
/// ([`remaining_fraction`], the very value the overdue boost's floor tests) and
/// the days to the reset. The proxy's binding metric and every status surface
/// read the account through this one derivation
/// ([`ah_account_limits::weekly_expiry`] holds the served-window form). `None`
/// with no weekly window or no reset time (`MAS-INV4`: neutral).
pub fn weekly_expiry(
    limits: &AccountLimits,
    now: DateTime<Utc>,
) -> Option<ah_account_limits::WeeklyExpiry> {
    let rl = limits.weekly.as_ref()?;
    let reset_at = rl.reset_at?;
    Some(ah_account_limits::WeeklyExpiry::at(
        reset_at.timestamp_millis(),
        remaining_fraction(rl),
        now.timestamp_millis(),
    ))
}

fn failure_backoff_score(telemetry: &HealthTelemetry, weights: &PolicyWeights) -> f64 {
    let failures = telemetry.consecutive_failures as f64;
    failures * failures * weights.w_backoff
}

fn window_total_seconds(rl: &RateLimitInfo, _reset_at: DateTime<Utc>) -> Option<f64> {
    rl.window_seconds.map(|seconds| seconds as f64).filter(|seconds| *seconds > 0.0)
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
    select_assignments_biased(
        candidates,
        slots_needed,
        weights,
        rotation,
        agent,
        now,
        SelectionBias::default(),
    )
}

/// M11: capacity-plan-aware variant of [`select_assignments`]. When
/// `plan.concentrate()` is true, routing is deliberately **distorted** to drive
/// the plan's target account toward its limit (concentrate-to-unlock), so that
/// an expiring reset token becomes cashable. When it is false — because a
/// guardrail (reachability / runway / autonomy) blocked the distortion — this
/// returns **exactly** what [`select_assignments`] would: routing is undistorted.
///
/// See [`plan_concentrate_to_unlock`] for the guardrails and
/// `specs/Credentials-Management.md` §"Weekly-Limit Resets and Capacity
/// Planning".
pub fn select_assignments_with_plan(
    candidates: &[AccountCandidate],
    slots_needed: usize,
    weights: &PolicyWeights,
    rotation: &RotationState,
    agent: &AgentSoftware,
    now: DateTime<Utc>,
    plan: &ConcentrateDecision,
) -> Vec<AccountAssignment> {
    select_assignments_biased(
        candidates,
        slots_needed,
        weights,
        rotation,
        agent,
        now,
        SelectionBias {
            concentrate_target: plan.target.as_deref(),
            preference_tiers: None,
        },
    )
}

/// How [`select_assignments_biased`] departs from the plain scored policy.
#[derive(Clone, Copy, Debug, Default)]
struct SelectionBias<'a> {
    /// M11 concentrate-to-unlock: route to this account regardless of score.
    concentrate_target: Option<&'a str>,
    /// RAR3 `preferred-accounts` tiers, index-aligned with the candidates.
    preference_tiers: Option<&'a [usize]>,
}

fn select_assignments_biased(
    candidates: &[AccountCandidate],
    slots_needed: usize,
    weights: &PolicyWeights,
    rotation: &RotationState,
    agent: &AgentSoftware,
    now: DateTime<Utc>,
    bias: SelectionBias<'_>,
) -> Vec<AccountAssignment> {
    run_selection(
        candidates,
        slots_needed,
        weights,
        rotation,
        agent,
        now,
        bias,
        None,
    )
    .assignments
}

/// The stage-2 state of one candidate during one selection call: its gate
/// inputs (the live set grows as slots are placed on it), the candidate
/// session's forecast on it and its closed-state row.
struct CandidateGate {
    input: AccountGateInput,
    forecast: SessionForecast,
    state: Option<GateStateRow>,
    /// The row the caller supplied, to report only what changed or decided.
    initial_state: Option<GateStateRow>,
    /// Whether the gate decided (admitted or denied) on this account.
    decided: bool,
}

impl CandidateGate {
    fn new(candidate: &AccountCandidate, admission: &AdmissionInputs, n_cap: u32) -> Self {
        let name = candidate.account.name.as_str();
        let (input, default) = gate_input_from_limits(
            &candidate.limits,
            candidate.concurrent_sessions,
            admission.calibrated_capacity.get(name).copied(),
            n_cap,
            admission.config.margin,
        );
        // The caller's forecast (a device's burn hint), else rung 4 of this
        // account, else "no estimate" (the gate is then unavailable; without
        // a capacity it already is, for `NoCapacity`).
        let forecast = admission.candidate.or(default).unwrap_or(SessionForecast {
            burn_p50: 0.0,
            burn_p90: 0.0,
            total_p50: None,
            total_p90: None,
            level: None,
            duration_ms: None,
        });
        let state = admission.gate_states.get(name).copied();
        Self {
            input,
            forecast,
            state,
            initial_state: state,
            decided: false,
        }
    }

    fn decide(&self, now_ms: i64, cfg: &AdmissionConfig) -> AdmissionDecision {
        admit(
            &self.input,
            &self.forecast,
            self.state.as_ref(),
            now_ms,
            cfg,
        )
    }

    /// Store a decision's closed-state row.
    fn record(&mut self, decision: &AdmissionDecision) {
        self.state = decision.next_state;
        self.decided |= !matches!(decision.outcome, AdmissionOutcome::Unavailable { .. });
    }
}

/// The selection pipeline of `MAS-INV1`, shared by every entry point:
///
/// 1. eligibility: the hard exclusions of [`score_account`] (status,
///    back-off, expiry and the concurrency bound) and the held-limit rule
///    (FC10);
/// 2. five-hour admission, when `admission` is given: each slot is tested on
///    every eligible account by [`admit`] before any score is read, and an
///    account the gate denies is not a candidate for that slot. The
///    concurrency bound is [`AdmissionInputs::no_telemetry_cap`] (the
///    configured cap unless the caller lowers it) while the account's gate is
///    unavailable for a window it cannot read, and the configured cap while
///    it decides (as a fail-safe) or the account has no binding window
///    ([`concurrency_bound`], `OD-10`);
/// 3. and 4. the ranking of what is left: the fewest slots of this call, then
///    the preference tier, then the score with the overdue boost.
///
/// A later stage only reorders what an earlier one left (`MAS-INV2`,
/// `MAS-INV28`). Slots are placed one at a time and each placed slot joins
/// its account's live set before the next is tested (`#mas-admission`
/// § Several slots). The gate tests an account at its concurrency bound too:
/// such an account takes no slot, and if the gate denies it, it is a denied
/// account like any other, which no fallback of either site chooses (the
/// manager decision of 2026-11-16, `MAS-INV2`, `MAS-CON3`). When nothing
/// passes and at least one account was denied (at its bound or not), an
/// interactive launch is placed on the denied account with the lowest load
/// (`five_hour_override`), and any other launch waits
/// ([`AdmittedSelection::deferred`]). An account that is only at its bound,
/// and not denied, is left to the caller's shipped fallbacks. Without
/// `admission` the pipeline is the shipped one exactly: no gate, and the
/// configured cap.
#[allow(clippy::too_many_arguments)]
fn run_selection(
    candidates: &[AccountCandidate],
    slots_needed: usize,
    weights: &PolicyWeights,
    rotation: &RotationState,
    agent: &AgentSoftware,
    now: DateTime<Utc>,
    bias: SelectionBias<'_>,
    admission: Option<&AdmissionInputs>,
) -> AdmittedSelection {
    let SelectionBias {
        concentrate_target,
        preference_tiers,
    } = bias;
    let mut out = AdmittedSelection::default();
    if slots_needed == 0 || candidates.is_empty() {
        return out;
    }
    let now_ms = now.timestamp_millis();
    let n_cap = weights.max_concurrent_per_account;
    let cfg = admission.map(|a| a.config).unwrap_or_default();
    let bounds = admission.map(|a| concurrency_bounds_for(a, n_cap));
    // Stage 2's inputs, one per candidate, built from the telemetry before
    // any score is read.
    let mut gates: Vec<Option<CandidateGate>> = candidates
        .iter()
        .map(|candidate| admission.map(|a| CandidateGate::new(candidate, a, n_cap)))
        .collect();
    // The concurrency bound of a candidate under a gate decision.
    let bound_of = |decision: Option<&AdmissionDecision>| -> u32 {
        match (decision, bounds.as_ref()) {
            (Some(decision), Some(bounds)) => concurrency_bound(&decision.outcome, bounds),
            _ => n_cap,
        }
    };

    // Stage 1. Scores are computed in candidate order so `candidate_index`
    // is stable. With the admission stage, an account excluded only by its
    // concurrency bound is kept aside (`at_bound`): it can take no slot, but
    // stage 2 still tests it, so that the gate's denial of an account at its
    // cap is a denial like any other (manager decision 2026-11-16, `MAS-INV2`,
    // `MAS-CON3`): no fallback of either site may then choose it, and it
    // counts for the no-pass rule.
    let preferred_index = Some(rotation.peek_next_index(agent, candidates.len()));
    let mut at_bound: Vec<(usize, f64)> = Vec::new();
    // The bound each candidate past the hard exclusions was held to: reported
    // to the caller ([`AdmittedSelection::bounds`]), never read back here.
    let mut bounds_applied: Vec<(String, u32)> = Vec::new();
    let mut scored: Vec<(usize, f64)> = candidates
        .iter()
        .enumerate()
        .filter_map(|(idx, candidate)| {
            let score = score_without_cap(candidate, weights, now, preferred_index, idx)?;
            let decision = gates[idx].as_ref().map(|gate| gate.decide(now_ms, &cfg));
            let bound = bound_of(decision.as_ref());
            bounds_applied.push((candidate.account.name.clone(), bound));
            if candidate.concurrent_sessions >= bound {
                // An account held at a limit (FC10) is not a candidate for
                // stage 2 either.
                if decision.is_some() && candidates[idx].limits.limited_until(now).is_none() {
                    at_bound.push((idx, score));
                }
                return None;
            }
            // Concentrate-to-unlock: override the normal spread/preserve
            // bias by dominating the score, so the target is routed to
            // even though its near-limit headroom would otherwise sink it.
            let bonus = match concentrate_target {
                Some(name) if name == candidate.account.name => CONCENTRATE_BONUS,
                _ => 0.0,
            };
            Some((idx, score + bonus))
        })
        .collect();
    out.bounds = bounds_applied;
    if scored.is_empty() && at_bound.is_empty() {
        return out;
    }
    // Accounts known to be at a limit (FC10): while any eligible candidate is
    // not, they are no candidates at all, whatever their score, tier or
    // rotation hint. When every eligible candidate is held, the one whose
    // limit lifts first ranks highest, so a caller that must launch anyway
    // waits the least.
    let limited_until =
        |idx: usize| -> Option<DateTime<Utc>> { candidates[idx].limits.limited_until(now) };
    if scored.iter().any(|(idx, _)| limited_until(*idx).is_none()) {
        scored.retain(|(idx, _)| limited_until(*idx).is_none());
    } else {
        for (idx, score) in &mut scored {
            let wait_secs = limited_until(*idx)
                .map(|until| (until - now).num_seconds().max(0) as f64)
                .unwrap_or_default();
            *score = -wait_secs;
        }
    }
    // Sort descending by score; on tie keep insertion order so the
    // rotation-jitter bonus is the only tie-break that matters.
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    // Build assignments, allowing doubling-up only as a last resort and
    // never past the per-account bound. The bound is enforced live across
    // already-issued assignments, so doubling-up never trips the same
    // account twice past its limit.
    let tier_of = |idx: usize| preference_tiers.and_then(|t| t.get(idx).copied()).unwrap_or(0);
    let mut assigned_now: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    for slot in 0..slots_needed {
        // Prefer the eligible account with the LOWEST current assignment
        // count from this call (so N reviewers over M accounts produce a
        // round-robin spread instead of greedy doubling-up on the
        // highest-scoring account); within the same assignment count,
        // pick by descending score.
        //
        // With repository-policy preference tiers (`preferred-accounts`), a
        // lower tier beats any score within the same assignment count: the
        // scored strategy only ranks accounts *within* the best preferred tier
        // that still has room (`Credentials-Management.md` §"Declarative
        // routing rules").
        let mut best: Option<(usize, Option<SlotAdmission>)> = None;
        let mut best_assigned: u32 = u32::MAX;
        let mut best_tier: usize = usize::MAX;
        let mut best_score: f64 = f64::NEG_INFINITY;
        // The accounts stage 2 denies for this slot: (index, load, live,
        // score, the window whose gate denied it). A weekly denial is a
        // stage-2 denial like a 5-hour one (`MAS-INV32`).
        let mut denied: Vec<Denial> = Vec::new();
        // The accounts at their bound come last: none of them can be ranked,
        // and the gate tests them only for its denial.
        for (idx, score) in scored.iter().chain(&at_bound) {
            let cand = &candidates[*idx];
            let name = cand.account.name.as_str();
            let already = assigned_now.get(name).copied().unwrap_or(0);
            let live = cand.concurrent_sessions + already;
            // Stage 2: the gate decides on this slot before the account is
            // ranked; what it denies is never ranked (`MAS-INV2`).
            let decision = match gates[*idx].as_mut() {
                Some(gate) => {
                    let decision = gate.decide(now_ms, &cfg);
                    gate.record(&decision);
                    // The first slot's decisions are the ones the status
                    // surfaces show (`MAS-AREQ9` Observation): the gate's
                    // own, with the live sessions it counted.
                    if slot == 0 {
                        out.evaluations.push(AccountEvaluation {
                            account_name: name.to_string(),
                            live_sessions: live,
                            decision: decision.clone(),
                        });
                    }
                    Some(decision)
                }
                None => None,
            };
            // A denial counts whether or not the account is also at its
            // bound (manager decision 2026-11-16): it goes on the denied
            // list, which no fallback may choose from.
            if let Some(
                decision @ AdmissionDecision {
                    outcome: AdmissionOutcome::Denied { load },
                    ..
                },
            ) = decision.as_ref()
            {
                denied.push((*idx, *load, live, *score, decision.window));
                continue;
            }
            if live >= bound_of(decision.as_ref()) {
                continue;
            }
            let admitted_as = match decision.as_ref().map(|d| (d.outcome, d.window)) {
                Some((AdmissionOutcome::Admitted { load }, window)) => {
                    Some(SlotAdmission::Admitted { load, window })
                }
                Some((AdmissionOutcome::Unavailable { why }, window)) => {
                    Some(SlotAdmission::Unavailable { why, window })
                }
                // A denial was set aside above.
                Some((AdmissionOutcome::Denied { .. }, _)) | None => None,
            };
            // Stages 3 and 4: rank only what stage 2 left.
            let tier = tier_of(*idx);
            let better = already < best_assigned
                || (already == best_assigned
                    && (tier < best_tier || (tier == best_tier && *score > best_score)));
            if best.is_none() || better {
                best = Some((*idx, admitted_as));
                best_assigned = already;
                best_tier = tier;
                best_score = *score;
            }
        }
        if slot == 0 {
            out.denied = denied
                .iter()
                .map(|(idx, load, _, _, _)| (candidates[*idx].account.name.clone(), *load))
                .collect();
            out.denied_windows = denied.iter().map(|denial| denial.4).collect();
        }
        let (picked_idx, admitted_as) = match (best, admission) {
            (Some(picked), _) => picked,
            // No account passed, and the gate denied at least one: the
            // no-pass rule of the launch class (`#mas-admission` § When no
            // account passes).
            (None, Some(admission)) if !denied.is_empty() => {
                if admission.launch_class.is_interactive() {
                    let &(idx, load, live, _, window) = denied
                        .iter()
                        .min_by(|a, b| {
                            a.1.total_cmp(&b.1).then(a.2.cmp(&b.2)).then(b.3.total_cmp(&a.3))
                        })
                        .expect("denied is not empty");
                    let eta_ms = gates[idx].as_ref().and_then(|gate| {
                        admission_eta(
                            &gate.input,
                            &gate.forecast,
                            gate.state.as_ref(),
                            now_ms,
                            &cfg,
                        )
                        .map(|eta| eta.eta_ms)
                    });
                    (
                        idx,
                        Some(SlotAdmission::Overridden {
                            load,
                            overshoot: load - 1.0,
                            live_sessions: live,
                            eta_ms,
                            window,
                        }),
                    )
                } else {
                    out.deferred = earliest_admission(&denied, &gates, candidates, now_ms, &cfg);
                    break;
                }
            }
            // Every account is at its bound (or none is eligible): the
            // shipped behaviour, the caller's fallback decides.
            (None, _) => break,
        };
        let cand = &candidates[picked_idx];
        *assigned_now.entry(cand.account.name.clone()).or_insert(0) += 1;
        // The placed slot joins the live set before the next slot is tested,
        // whatever passed it (`join_live_set`).
        if let Some(gate) = gates[picked_idx].as_mut() {
            join_live_set(&mut gate.input, &gate.forecast);
        }
        out.assignments.push(AccountAssignment {
            slot,
            account_name: cand.account.name.clone(),
        });
        if let Some(admitted_as) = admitted_as {
            out.admissions.push(admitted_as);
        }
    }
    out.gate_states = gates
        .iter()
        .enumerate()
        .filter_map(|(idx, gate)| {
            let gate = gate.as_ref()?;
            (gate.decided || gate.state != gate.initial_state)
                .then(|| (candidates[idx].account.name.clone(), gate.state))
        })
        .collect();
    out
}

/// The two caps of a selection under `admission` whose configured
/// `max-concurrent-per-account` is `n_cap`: the shipped cap (the smaller of
/// `n_cap` and [`AdmissionInputs::no_telemetry_cap`]) while an account's gate
/// is unavailable, and `n_cap` itself, the fail-safe, while it decides. The
/// one place both [`run_selection`] and [`new_binding_bound`] read them, so
/// the scored selection and every other binding path bound alike.
fn concurrency_bounds_for(admission: &AdmissionInputs, n_cap: u32) -> ConcurrencyBounds {
    ConcurrencyBounds {
        no_telemetry_cap: admission.no_telemetry_cap.map_or(n_cap, |cap| cap.min(n_cap)),
        fail_safe_cap: n_cap,
    }
}

/// The concurrency bound of a NEW binding on `candidate`: the most live
/// sessions it may hold before another session is bound to it, under the
/// gate decision the scored selection's first slot takes on it
/// ([`concurrency_bound`]: the configured `max-concurrent-per-account`, 25 on
/// the fleet, while its 5-hour or weekly gate decides; the smaller of that and
/// 2 while the gate is unavailable; `OD-10`, `OD-40`). It is the same decision
/// [`select_assignments_admitted`] takes on the same inputs, so the fail-safe
/// cap of the scored selection is the cap of every other path that binds a
/// new session: the proxy host's affinity and hint bindings and its step-5
/// load fallback, and the local launcher's fallbacks (the manager's direction
/// of 2026-11-17, `specs/Credentials-Management.md` § Five-hour admission,
/// "Every binding path"). A session that is already live on the account is
/// not a new binding and is never measured against it.
///
/// Pure: the candidate's own limits and live count, `admission` and `now`.
pub fn new_binding_bound(
    candidate: &AccountCandidate,
    weights: &PolicyWeights,
    admission: &AdmissionInputs,
    now: DateTime<Utc>,
) -> u32 {
    let n_cap = weights.max_concurrent_per_account;
    let decision = CandidateGate::new(candidate, admission, n_cap)
        .decide(now.timestamp_millis(), &admission.config);
    concurrency_bound(&decision.outcome, &concurrency_bounds_for(admission, n_cap))
}

/// Whether `candidate` may take a NEW binding: its live sessions are below
/// [`new_binding_bound`].
pub fn within_new_binding_bound(
    candidate: &AccountCandidate,
    weights: &PolicyWeights,
    admission: &AdmissionInputs,
    now: DateTime<Utc>,
) -> bool {
    candidate.concurrent_sessions < new_binding_bound(candidate, weights, admission, now)
}

/// The `cause` of a wait because every permitted account is at its
/// concurrency bound (and none was refused by the gate).
pub const CONCURRENCY_CAP_DEFERRED_CAUSE: &str = "concurrency_cap";

/// How long a launch that waits for a concurrency bound is told to wait: one
/// minute, the period at which a waiting request is re-tested
/// (`#mas-admission` § When no account passes). A session ending is not
/// predictable from the readings, so no eta is computed; the next attempt
/// re-reads the live load.
pub const CONCURRENCY_CAP_RETRY_MS: i64 = 60_000;

/// The outcome of `OD-25` for a launch that no account can take within its
/// concurrency bound ([`bound_exhausted_outcome`]).
#[derive(Debug, Clone, PartialEq)]
pub enum BoundExhausted {
    /// An interactive launch is never refused: it goes above the bound of
    /// the account at `index` (of the candidates passed), with the reasoned
    /// override ([`SlotAdmission::CapOverridden`]) and its warning.
    Override {
        /// The index of the account into the candidates passed.
        index: usize,
        /// The override, with the account's live sessions and its bound.
        admission: SlotAdmission,
    },
    /// Any other launch waits ([`CONCURRENCY_CAP_DEFERRED_CAUSE`], retry in
    /// [`CONCURRENCY_CAP_RETRY_MS`]).
    Wait(AdmissionWait),
}

/// What a launch does when every permitted account it could still be bound to
/// is at its concurrency bound ([`new_binding_bound`]) and none of them was
/// refused by the gate: the outcome of `OD-25`, the same at both sites
/// (`MAS-CON1`). `candidates` are those accounts (the caller has already
/// excluded every account the gate refused, `MAS-INV2`), `limited` and
/// `tiers` as for [`rank_load_fallback`], whose order chooses the account (not
/// limited first, fewest live sessions, tier, earliest weekly reset, name).
///
/// - An interactive launch is overridden onto that account, above its bound
///   ([`BoundExhausted::Override`]): the only way past the fail-safe cap,
///   reasoned and with a warning (the manager's answer of 2026-11-17).
/// - Any other launch waits ([`BoundExhausted::Wait`]), naming that account.
///
/// `None` when `candidates` is empty.
pub fn bound_exhausted_outcome(
    candidates: &[AccountCandidate],
    limited: &[bool],
    tiers: &[usize],
    weights: &PolicyWeights,
    admission: &AdmissionInputs,
    now: DateTime<Utc>,
) -> Option<BoundExhausted> {
    let (index, _) = rank_load_fallback(candidates, limited, tiers, weights).into_iter().next()?;
    let candidate = &candidates[index];
    if !admission.launch_class.is_interactive() {
        return Some(BoundExhausted::Wait(AdmissionWait {
            retry_after_ms: CONCURRENCY_CAP_RETRY_MS,
            account_name: candidate.account.name.clone(),
            cause: CONCURRENCY_CAP_DEFERRED_CAUSE,
        }));
    }
    let n_cap = weights.max_concurrent_per_account;
    let decision = CandidateGate::new(candidate, admission, n_cap)
        .decide(now.timestamp_millis(), &admission.config);
    Some(BoundExhausted::Override {
        index,
        admission: SlotAdmission::CapOverridden {
            live_sessions: candidate.concurrent_sessions,
            bound: concurrency_bound(&decision.outcome, &concurrency_bounds_for(admission, n_cap)),
            window: decision.window,
        },
    })
}

/// One account stage 2 denied for a slot: its index, load, live sessions
/// (with this call's slots), score, and the window whose gate denied it.
type Denial = (usize, f64, u32, f64, GatingWindow);

/// The wait of a launch nothing admits: the earliest eta among the accounts
/// the gate denied (`#mas-admission` § When no account passes: "the earliest
/// instant any permitted account would pass"), never below 1 ms, with the
/// cause of the gate (5-hour or weekly) that denied that account. A denied
/// account with no eta (the gate became unavailable on it) waits its binding
/// window, or one 5-hour window.
fn earliest_admission(
    denied: &[Denial],
    gates: &[Option<CandidateGate>],
    candidates: &[AccountCandidate],
    now_ms: i64,
    cfg: &AdmissionConfig,
) -> Option<AdmissionWait> {
    denied
        .iter()
        .filter_map(|&(idx, _, _, _, window)| {
            let gate = gates[idx].as_ref()?;
            let eta_ms = admission_eta(
                &gate.input,
                &gate.forecast,
                gate.state.as_ref(),
                now_ms,
                cfg,
            )
            .map(|eta| eta.eta_ms)
            .unwrap_or_else(|| {
                gate.decide(now_ms, cfg)
                    .binding
                    .map_or(FIVE_HOUR_WINDOW_MS, |binding| binding.time_left_ms)
            });
            Some((eta_ms.max(1), idx, window))
        })
        .min_by(|a, b| {
            a.0.cmp(&b.0)
                .then(candidates[a.1].account.name.cmp(&candidates[b.1].account.name))
        })
        .map(|(retry_after_ms, idx, window)| AdmissionWait {
            retry_after_ms,
            account_name: candidates[idx].account.name.clone(),
            cause: match window {
                GatingWindow::FiveHour => ADMISSION_DEFERRED_CAUSE,
                GatingWindow::Weekly => WEEKLY_ADMISSION_DEFERRED_CAUSE,
            },
        })
}

/// [`select_assignments_with_tiers`] with the five-hour admission stage of
/// `MAS-INV1` (stage 2): the entry point both selection sites call
/// (`MAS-INV7`, `MAS-CON1`). `tiers` are index-aligned with `candidates` as
/// there; `admission` carries the launch class, the calibrated capacities,
/// the closed-state rows and the candidate's forecast; the clock is `now`.
///
/// The gate tests each slot on every eligible account before the scores and
/// the overdue boost rank them, so an account it denies is never chosen by a
/// score, a tier or a boost (`MAS-INV2`, `MAS-INV28`); the only way onto a
/// denied account is the reasoned override of an interactive launch
/// ([`SlotAdmission::Overridden`]). See [`run_selection`] for the stages.
#[allow(clippy::too_many_arguments)]
pub fn select_assignments_admitted(
    candidates: &[AccountCandidate],
    slots_needed: usize,
    weights: &PolicyWeights,
    rotation: &RotationState,
    agent: &AgentSoftware,
    now: DateTime<Utc>,
    tiers: &[usize],
    admission: &AdmissionInputs,
) -> AdmittedSelection {
    run_selection(
        candidates,
        slots_needed,
        weights,
        rotation,
        agent,
        now,
        SelectionBias {
            concentrate_target: None,
            preference_tiers: Some(tiers),
        },
        Some(admission),
    )
}

/// [`select_assignments_admitted`] for the local launcher: `policy` (when
/// given) filters the candidates and supplies the `preferred-accounts` tiers
/// exactly as [`select_assignments_with_repo_policy`] does, and refuses with
/// [`NoPermittedAccountError`] when it permits none.
#[allow(clippy::too_many_arguments)]
pub fn select_assignments_admitted_with_repo_policy(
    candidates: &[AccountCandidate],
    slots_needed: usize,
    weights: &PolicyWeights,
    rotation: &RotationState,
    agent: &AgentSoftware,
    now: DateTime<Utc>,
    policy: Option<&crate::config::EffectiveRepoLlmPolicy>,
    admission: &AdmissionInputs,
) -> Result<AdmittedSelection, NoPermittedAccountError> {
    match policy {
        Some(policy) => {
            let filtered = filter_candidates_by_repo_policy(candidates, policy, agent)?;
            Ok(select_assignments_admitted(
                &filtered.candidates,
                slots_needed,
                weights,
                rotation,
                agent,
                now,
                &filtered.tiers,
                admission,
            ))
        }
        None => Ok(select_assignments_admitted(
            candidates,
            slots_needed,
            weights,
            rotation,
            agent,
            now,
            &[],
            admission,
        )),
    }
}

/// [`reset_ordering_decided_with_tiers`] for the admission-aware selection:
/// whether the overdue boost changed which account
/// [`select_assignments_admitted`] chose, both runs passing the same
/// admission stage, so the comparison is among what the gate admits.
#[allow(clippy::too_many_arguments)]
pub fn reset_ordering_decided_admitted(
    candidates: &[AccountCandidate],
    weights: &PolicyWeights,
    rotation: &RotationState,
    agent: &AgentSoftware,
    now: DateTime<Utc>,
    tiers: &[usize],
    admission: &AdmissionInputs,
    picked: &str,
) -> bool {
    let without_boost = PolicyWeights {
        overdue_target_seconds: f64::INFINITY,
        ..*weights
    };
    // As in `reset_ordering_decided_with_tiers`: an account's own target
    // would keep its boost alive, so the neutral selection drops those too.
    let neutral: Vec<AccountCandidate> = candidates
        .iter()
        .cloned()
        .map(|candidate| AccountCandidate {
            overdue_target_seconds: None,
            ..candidate
        })
        .collect();
    select_assignments_admitted(
        &neutral,
        1,
        &without_boost,
        rotation,
        agent,
        now,
        tiers,
        admission,
    )
    .assignments
    .first()
    .is_some_and(|assignment| assignment.account_name != picked)
}

// ============================================================================
// RAR3 — repository-policy-constrained selection (`RAR-AREQ4`)
// ============================================================================

/// No candidate account may receive the governed repositories' content.
///
/// Selection fails **closed**: it never falls back to an excluded account,
/// to the most-recently-used account outside the policy, or to ambient
/// environment credentials (`Credentials-Management.md` §"Enforcement at Session
/// Start, Runtime Switching, and Auxiliary Calls").
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "{code}: none of the {agent} accounts [{candidates}] is permitted by the session's governed \
     repositories [{repositories}]; permitted accounts: [{permitted}]",
    code = crate::config::DISJOINT_REPOSITORY_LLM_POLICY_CODE,
    candidates = .candidates.join(", "),
    repositories = .governed_repositories.join(", "),
    permitted = .permitted.join(", ")
)]
pub struct NoPermittedAccountError {
    /// The agent the candidates belong to.
    pub agent: String,
    /// The candidate account labels that were refused.
    pub candidates: Vec<String>,
    /// The permitted accounts (`agent:label`), preferred first.
    pub permitted: Vec<String>,
    /// The governed repositories the policy was resolved over.
    pub governed_repositories: Vec<String>,
}

impl NoPermittedAccountError {
    /// The error for `candidates` (account labels) refused by `policy`.
    pub fn new(
        agent: &AgentSoftware,
        candidates: impl IntoIterator<Item = String>,
        policy: &crate::config::EffectiveRepoLlmPolicy,
    ) -> Self {
        Self {
            agent: agent.cli_arg().to_string(),
            candidates: candidates.into_iter().collect(),
            permitted: policy.permitted_accounts.iter().map(|a| a.qualified()).collect(),
            governed_repositories: policy.governed_repositories.clone(),
        }
    }
}

/// The candidates a repository policy permits, with each one's
/// `preferred-accounts` tier (index-aligned with `candidates`).
#[derive(Debug, Clone)]
pub struct PolicyFilteredCandidates {
    /// The permitted candidates, in their original order.
    pub candidates: Vec<AccountCandidate>,
    /// `tiers[i]` is the [`crate::config::EffectiveRepoLlmPolicy::preference_tier`]
    /// of `candidates[i]`.
    pub tiers: Vec<usize>,
}

/// Keep only the candidates `policy` permits — by provider **and** by account
/// ($\text{AllowedProviders}(S) \cap \text{AllowedAccounts}(S)$) — before any
/// strategy runs, and tag each with its `preferred-accounts` tier.
///
/// An empty candidate list stays empty (the caller decides what "no account"
/// means); a non-empty list that the policy filters to nothing is the
/// fail-closed [`NoPermittedAccountError`].
pub fn filter_candidates_by_repo_policy(
    candidates: &[AccountCandidate],
    policy: &crate::config::EffectiveRepoLlmPolicy,
    agent: &AgentSoftware,
) -> Result<PolicyFilteredCandidates, NoPermittedAccountError> {
    let mut kept = Vec::with_capacity(candidates.len());
    let mut tiers = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let view = crate::routing::ConfiguredAccount::from_account(&candidate.account);
        if policy.permits(&view) {
            tiers.push(policy.preference_tier(&view));
            kept.push(candidate.clone());
        }
    }
    if kept.is_empty() && !candidates.is_empty() {
        return Err(NoPermittedAccountError::new(
            agent,
            candidates.iter().map(|c| c.account.name.clone()),
            policy,
        ));
    }
    Ok(PolicyFilteredCandidates {
        candidates: kept,
        tiers,
    })
}

/// [`select_assignments`] constrained by the session's repository policy
/// (`RAR-AREQ4`).
///
/// 1. Candidates the policy does not permit are removed **before** scoring,
///    so no strategy, rotation hint or fallback can reach them.
/// 2. Among the permitted candidates, a lower `preferred-accounts` tier wins;
///    the score decides only within a tier (and the round-robin spread across
///    slots still comes first).
/// 3. When every candidate is refused the result is
///    [`NoPermittedAccountError`]. When permitted candidates exist but are all
///    hard-excluded (back-off, cap) the result is `Ok` with fewer assignments,
///    exactly as for [`select_assignments`]; a caller that falls back must fall
///    back within [`PolicyFilteredCandidates`].
pub fn select_assignments_with_repo_policy(
    candidates: &[AccountCandidate],
    slots_needed: usize,
    weights: &PolicyWeights,
    rotation: &RotationState,
    agent: &AgentSoftware,
    now: DateTime<Utc>,
    policy: &crate::config::EffectiveRepoLlmPolicy,
) -> Result<Vec<AccountAssignment>, NoPermittedAccountError> {
    let filtered = filter_candidates_by_repo_policy(candidates, policy, agent)?;
    Ok(select_assignments_biased(
        &filtered.candidates,
        slots_needed,
        weights,
        rotation,
        agent,
        now,
        SelectionBias {
            concentrate_target: None,
            preference_tiers: Some(&filtered.tiers),
        },
    ))
}

/// The decision reason of `MAS-AREQ7` for the scored selection: did the
/// reset ordering decide which account `picked` is?
///
/// True when `picked` is not the account the same selection chooses with the
/// overdue boost neutral (a target that never arrives, which is the neutral
/// value of `MAS-INV4` for every candidate), so the boost, which is the weekly
/// reset order, changed the outcome. It is false when no boost applied or the
/// other terms, a preference tier or the load would have chosen the same
/// account anyway. `tiers` are index-aligned with `candidates` as in
/// [`select_assignments_with_tiers`]. The local launcher and the proxy host
/// both ask this one function (`MAS-INV7`, `MAS-CON1`); it changes nothing
/// about the selection itself.
pub fn reset_ordering_decided_with_tiers(
    candidates: &[AccountCandidate],
    weights: &PolicyWeights,
    rotation: &RotationState,
    agent: &AgentSoftware,
    now: DateTime<Utc>,
    tiers: &[usize],
    picked: &str,
) -> bool {
    let without_boost = PolicyWeights {
        overdue_target_seconds: f64::INFINITY,
        ..*weights
    };
    // An account's own target would keep its boost alive, so the neutral
    // selection drops those too.
    let neutral: Vec<AccountCandidate> = candidates
        .iter()
        .cloned()
        .map(|candidate| AccountCandidate {
            overdue_target_seconds: None,
            ..candidate
        })
        .collect();
    select_assignments_with_tiers(&neutral, 1, &without_boost, rotation, agent, now, tiers)
        .first()
        .is_some_and(|assignment| assignment.account_name != picked)
}

/// [`reset_ordering_decided_with_tiers`] for the local launcher's entry point
/// ([`select_assignments_with_repo_policy`]): `policy` filters the candidates
/// and supplies the tiers exactly as that entry point does. `false` when the
/// policy permits no candidate (nothing was decided).
pub fn reset_ordering_decided(
    candidates: &[AccountCandidate],
    weights: &PolicyWeights,
    rotation: &RotationState,
    agent: &AgentSoftware,
    now: DateTime<Utc>,
    policy: Option<&crate::config::EffectiveRepoLlmPolicy>,
    picked: &str,
) -> bool {
    match policy {
        Some(policy) => match filter_candidates_by_repo_policy(candidates, policy, agent) {
            Ok(filtered) => reset_ordering_decided_with_tiers(
                &filtered.candidates,
                weights,
                rotation,
                agent,
                now,
                &filtered.tiers,
                picked,
            ),
            Err(_) => false,
        },
        None => reset_ordering_decided_with_tiers(
            candidates,
            weights,
            rotation,
            agent,
            now,
            &[],
            picked,
        ),
    }
}

/// [`select_assignments`] with caller-given preference tiers, index-aligned
/// with `candidates` (lower is preferred): within the round-robin spread a
/// lower tier beats any score, exactly as `preferred-accounts` tiers do in
/// [`select_assignments_with_repo_policy`]. A missing entry is tier 0.
///
/// The remote LLM proxy host ranks a session's policy-preferred accounts
/// first and its own configured default account next
/// (`specs/Remote-LLM-Proxy-Account-Selection.md` § Which account a session
/// gets, step 4); the caller has already filtered the candidates by the
/// session's policy.
pub fn select_assignments_with_tiers(
    candidates: &[AccountCandidate],
    slots_needed: usize,
    weights: &PolicyWeights,
    rotation: &RotationState,
    agent: &AgentSoftware,
    now: DateTime<Utc>,
    tiers: &[usize],
) -> Vec<AccountAssignment> {
    select_assignments_biased(
        candidates,
        slots_needed,
        weights,
        rotation,
        agent,
        now,
        SelectionBias {
            concentrate_target: None,
            preference_tiers: Some(tiers),
        },
    )
}

// ============================================================================
// M11 — Horizon-aware capacity planning (usage-limit resets)
// ============================================================================
//
// Layered on top of `SelectionStrategy::Balanced`. Two joint decisions fall out of
// one objective ("maximize usable capacity over the horizon"):
//
//   1. WHICH account to spend a reset on — [`plan_reset_spend`].
//   2. HOW HARD to lean on it (routing feedback) — [`plan_concentrate_to_unlock`],
//      consumed by [`select_assignments_with_plan`].
//
// See `specs/Credentials-Management.md` §"Weekly-Limit Resets and Capacity
// Planning". Providers without [`supports_usage_reset`] never enter this path.

/// Score bonus large enough to dominate any normal scoring component (including
/// the quadratic low-headroom risk penalty), so a concentrate decision reliably
/// routes traffic to its target.
const CONCENTRATE_BONUS: f64 = 1.0e6;

/// Quota fraction at/below which an account counts as "at its limit" — the only
/// state a reset is cashable against.
const AT_LIMIT_FRACTION: f64 = 0.05;

/// Is this account at (or within a whisker of) its limit? A reset only converts
/// to real extra capacity when spent on an at-limit account.
fn is_at_limit(rl: &RateLimitInfo) -> bool {
    match (rl.requests_remaining, rl.requests_limit) {
        (Some(remaining), Some(limit)) if limit > 0 => {
            (remaining as f64 / limit as f64) <= AT_LIMIT_FRACTION
        }
        // With no cap/remaining telemetry we cannot claim the account is at its
        // limit, so it is not a reset target.
        _ => false,
    }
}

/// Spend-priority for a reset token, as a function of how close it is to its own
/// expiry. Rises monotonically as `now` approaches `token_expires_at`
/// (use-it-or-lose-it): eventually "spend it suboptimally" beats "waste it
/// entirely". Unitless; only meaningful for comparison.
pub fn reset_spend_priority(token_expires_at: DateTime<Utc>, now: DateTime<Utc>) -> f64 {
    let secs_left = (token_expires_at - now).num_seconds().max(0) as f64;
    let days_left = secs_left / 86_400.0;
    // Strictly decreasing in days_left ⇒ strictly increasing as expiry nears.
    1.0 / (days_left + EPS)
}

/// The planner's chosen reset-spend action: which account to reset, its natural
/// window reset time, the token's own expiry, and the current spend-priority.
#[derive(Debug, Clone, PartialEq)]
pub struct ResetSpendPlan {
    /// Account to spend the reset on.
    pub account_name: String,
    /// The account's natural (un-reset) window reset time — the planner prefers
    /// the account **furthest** from this, since resetting it buys the most.
    pub natural_reset_at: DateTime<Utc>,
    /// The soonest-expiring banked reset for this account (the deadline).
    pub token_expires_at: DateTime<Utc>,
    /// Spend-priority from [`reset_spend_priority`] (rises as the token nears
    /// its expiry).
    pub priority: f64,
}

/// Decide which account to spend a usage-limit reset on.
///
/// Considers only candidates whose provider [`supports_usage_reset`], that hold
/// at least one banked reset, are currently at their limit (a reset is only
/// cashable against an at-limit account), and expose both a natural `reset_at`
/// and at least one reset expiry. Among those, prefers the account **furthest
/// from its natural window reset** (resetting one that would naturally reset in
/// 6 days buys ~6 days; one resetting tomorrow buys ~1). Ties break toward the
/// higher spend-priority (nearer token expiry). Returns `None` when nothing is a
/// sound reset target.
pub fn plan_reset_spend(
    candidates: &[AccountCandidate],
    now: DateTime<Utc>,
) -> Option<ResetSpendPlan> {
    candidates
        .iter()
        .filter_map(|candidate| {
            if !supports_usage_reset(&candidate.account.agent) {
                return None;
            }
            // A banked reset resets the weekly window, so that is the window
            // that must be at its limit and whose natural reset is bought out.
            let rl = candidate.limits.weekly.as_ref()?;
            if rl.available_resets == 0 {
                return None;
            }
            if !is_at_limit(rl) {
                return None;
            }
            let natural_reset_at = rl.reset_at?;
            // Use-it-or-lose-it deadline: the soonest-expiring banked reset.
            let token_expires_at = rl.reset_expiries.iter().min().copied()?;
            Some(ResetSpendPlan {
                account_name: candidate.account.name.clone(),
                natural_reset_at,
                token_expires_at,
                priority: reset_spend_priority(token_expires_at, now),
            })
        })
        .max_by(|a, b| {
            a.natural_reset_at.cmp(&b.natural_reset_at).then_with(|| {
                a.priority.partial_cmp(&b.priority).unwrap_or(std::cmp::Ordering::Equal)
            })
        })
}

/// A lightweight demand forecast used to test the concentrate-to-unlock
/// guardrails. Today: the recent consumption rate; alternative planners can
/// supply richer forecasts behind the same guardrail check.
#[derive(Debug, Clone, Copy)]
pub struct DemandForecast {
    /// Recent consumption rate against the target account, in requests/second.
    pub requests_per_second: f64,
}

/// Inputs to the concentrate-to-unlock guardrail check.
#[derive(Debug, Clone)]
pub struct ConcentrateInputs<'a> {
    /// The intended reset target (must carry rate-limit telemetry).
    pub target: &'a AccountCandidate,
    /// The reset token's expiry — the reachability deadline.
    pub token_expires_at: DateTime<Utc>,
    /// Demand forecast for the target.
    pub forecast: DemandForecast,
    /// End of the planning horizon — the reclaimed window must be usable before
    /// this for the reset to be worth cashing.
    pub horizon_end: DateTime<Utc>,
    /// Minimum post-reset runway required to actually spend the reclaimed
    /// window.
    pub min_runway: Duration,
}

/// The routing-feedback decision. `target` is `Some(name)` only when routing
/// SHOULD be distorted to concentrate on that account; `None` means "leave
/// routing undistorted". The individual guardrail outcomes are retained for
/// diagnostics / WebUI surfacing.
#[derive(Debug, Clone, PartialEq)]
pub struct ConcentrateDecision {
    /// The account to concentrate on, or `None` when routing must stay
    /// undistorted.
    pub target: Option<String>,
    /// (reachable) The forecast says the target can hit its limit before the
    /// token expires.
    pub reachable: bool,
    /// (runway) Enough horizon remains after the anticipated reset to spend the
    /// reclaimed window.
    pub runway_ok: bool,
    /// (autonomy-gated) The autonomy dial permits AH to alter its spend pattern
    /// for this account.
    pub autonomy_ok: bool,
}

impl ConcentrateDecision {
    /// Undistorted routing (all guardrails default false).
    pub fn undistorted() -> Self {
        Self {
            target: None,
            reachable: false,
            runway_ok: false,
            autonomy_ok: false,
        }
    }

    /// Should routing be distorted toward the target?
    pub fn concentrate(&self) -> bool {
        self.target.is_some()
    }
}

/// Decide whether an expiring reset should **invert** the selector's normal
/// spread/preserve bias into concentrate-to-unlock for `input.target`.
///
/// Distortion is permitted ONLY when all three guardrails hold:
/// - **reachable**: the demand forecast says the target can realistically hit
///   its limit before the token expires — otherwise the token is lost
///   regardless and routing must not be distorted;
/// - **runway**: enough time remains after the anticipated reset to actually
///   spend the reclaimed window; and
/// - **autonomy-gated**: because this changes AH's spend *pattern*, it rides the
///   unattended-authentication autonomy dial — off (`HumanAlways`) means
///   recommend-only, never auto-distort.
///
/// When any guardrail fails, returns an undistorted decision (`target: None`)
/// with the individual outcomes recorded.
pub fn plan_concentrate_to_unlock(
    input: &ConcentrateInputs,
    autonomy: &AutonomyPolicy,
    now: DateTime<Utc>,
) -> ConcentrateDecision {
    let name = input.target.account.name.clone();
    // The weekly window is the one a banked reset resets (see
    // [`plan_reset_spend`]).
    let remaining = input
        .target
        .limits
        .weekly
        .as_ref()
        .and_then(|rl| rl.requests_remaining)
        .unwrap_or(0) as f64;

    let secs_to_expiry = (input.token_expires_at - now).num_seconds().max(0) as f64;

    // Time for the target to reach its limit at the forecast consumption rate.
    let time_to_limit_secs = if input.forecast.requests_per_second > 0.0 {
        remaining / input.forecast.requests_per_second
    } else {
        f64::INFINITY
    };

    // (reachable) can we drive it to its limit before the token expires?
    let reachable = time_to_limit_secs.is_finite() && time_to_limit_secs <= secs_to_expiry;

    // (runway) after the anticipated reset, is there enough horizon left to
    // spend the reclaimed window? The reset can happen no earlier than when the
    // account hits its limit (now + time_to_limit).
    let runway_ok = if time_to_limit_secs.is_finite() {
        let reset_time = now + Duration::seconds(time_to_limit_secs as i64);
        (input.horizon_end - reset_time) >= input.min_runway
    } else {
        false
    };

    // (autonomy-gated) concentrate changes the spend pattern → dial must allow
    // more than human-always.
    let autonomy_ok = autonomy.level_for(&name) != AutonomyLevel::HumanAlways;

    let distort = reachable && runway_ok && autonomy_ok;
    ConcentrateDecision {
        target: distort.then_some(name),
        reachable,
        runway_ok,
        autonomy_ok,
    }
}

#[cfg(test)]
mod tests {
    /// The configured cap becomes the weights' cap at both selection sites:
    /// unset keeps the shipped 2, 0 is lifted to 1, any other value stands, and
    /// nothing else in the weights moves.
    #[test]
    fn t_with_configured_cap_applies_the_cap_and_nothing_else() {
        let shipped = PolicyWeights::default();
        assert_eq!(shipped.max_concurrent_per_account, 2);
        assert_eq!(
            PolicyWeights::with_configured_cap(None).max_concurrent_per_account,
            2
        );
        assert_eq!(
            PolicyWeights::with_configured_cap(Some(0)).max_concurrent_per_account,
            1
        );
        assert_eq!(
            PolicyWeights::with_configured_cap(Some(25)).max_concurrent_per_account,
            25
        );
        let widened = PolicyWeights::with_configured_cap(Some(25));
        assert_eq!(widened.w_overdue, shipped.w_overdue);
        assert_eq!(widened.overdue_tau_seconds, shipped.overdue_tau_seconds);
        assert_eq!(widened.w_pressure, shipped.w_pressure);
    }

    use super::*;
    use crate::account_limits::InMemoryLimitSnapshots;
    use crate::types::{RateLimitInfo, VerifyResult};
    use ah_account_limits::WindowKind;

    fn active_account(name: &str) -> Account {
        Account::new(name.to_string(), AgentSoftware::Claude)
    }

    fn cand(name: &str, concurrent: u32) -> AccountCandidate {
        AccountCandidate {
            account: active_account(name),
            limits: AccountLimits::default(),
            concurrent_sessions: concurrent,
            overdue_target_seconds: None,
        }
    }

    /// Seed `reading` as both the account-wide weekly and rolling 5-hour
    /// window of `candidate`, through the in-memory [`LimitSnapshotSource`].
    /// Before AL9 one merged `telemetry.rate_limits` snapshot fed every
    /// window term, so seeding both windows with it keeps every pre-AL9
    /// score exactly (`test_al9_rewritten_fixtures_keep_their_scores` pins
    /// them).
    fn seed_both_windows(candidate: &mut AccountCandidate, reading: RateLimitInfo) {
        let (agent, name) = (candidate.account.agent, candidate.account.name.clone());
        let source = InMemoryLimitSnapshots::new()
            .with_window(agent, &name, WindowKind::Weekly, reading.clone())
            .with_window(agent, &name, WindowKind::Rolling5h, reading);
        candidate.limits = source.account_limits(&candidate.account);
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
        seed_both_windows(
            &mut a,
            RateLimitInfo {
                requests_used: Some(10),
                requests_limit: Some(100),
                requests_remaining: Some(90),
                reset_at: Some(now() + chrono::Duration::hours(5)),
                window_seconds: None,
                observed_at: now(),
                usage_percent: Some(10),
                ..Default::default()
            },
        );
        let mut b = cand("b", 1);
        seed_both_windows(
            &mut b,
            RateLimitInfo {
                requests_used: Some(90),
                requests_limit: Some(100),
                requests_remaining: Some(10),
                reset_at: Some(now() + chrono::Duration::hours(5)),
                window_seconds: None,
                observed_at: now(),
                usage_percent: Some(90),
                ..Default::default()
            },
        );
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
        seed_both_windows(
            &mut urgent,
            RateLimitInfo {
                requests_used: Some(10),
                requests_limit: Some(100),
                requests_remaining: Some(90),
                reset_at: Some(now() + chrono::Duration::hours(6)),
                window_seconds: Some(7 * 24 * 60 * 60),
                observed_at: now(),
                usage_percent: Some(10),
                ..Default::default()
            },
        );
        let mut relaxed = cand("relaxed-window", 0);
        seed_both_windows(
            &mut relaxed,
            RateLimitInfo {
                requests_used: Some(10),
                requests_limit: Some(100),
                requests_remaining: Some(90),
                reset_at: Some(now() + chrono::Duration::days(6)),
                window_seconds: Some(7 * 24 * 60 * 60),
                observed_at: now(),
                usage_percent: Some(10),
                ..Default::default()
            },
        );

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

    // ===== M11: capacity planning =====

    /// A Codex account at its limit, holding one banked reset that expires at
    /// `token_expiry`, whose natural window resets at `natural_reset`.
    fn reset_candidate(
        name: &str,
        natural_reset: DateTime<Utc>,
        token_expiry: DateTime<Utc>,
        remaining: u64,
    ) -> AccountCandidate {
        let mut candidate = AccountCandidate {
            account: Account::new(name.to_string(), AgentSoftware::Codex),
            limits: AccountLimits::default(),
            concurrent_sessions: 0,
            overdue_target_seconds: None,
        };
        seed_both_windows(
            &mut candidate,
            RateLimitInfo {
                requests_used: Some(100 - remaining),
                requests_limit: Some(100),
                requests_remaining: Some(remaining),
                reset_at: Some(natural_reset),
                window_seconds: Some(7 * 24 * 60 * 60),
                observed_at: now(),
                usage_percent: Some((100 - remaining) as u8),
                available_resets: 1,
                reset_expiries: vec![token_expiry],
            },
        );
        candidate
    }

    #[test]
    fn test_reset_spend_selects_furthest_from_natural_reset() {
        // Three limited Codex accounts, each holding a reset token; they differ
        // only in how far their NATURAL window reset is. Resetting the one that
        // would naturally reset in 6 days buys ~6 days; the one resetting
        // tomorrow buys ~1. The planner must spend the token on the furthest.
        let token_expiry = now() + Duration::days(10);
        let near = reset_candidate(
            "resets-tomorrow",
            now() + Duration::days(1),
            token_expiry,
            0,
        );
        let mid = reset_candidate("resets-in-3d", now() + Duration::days(3), token_expiry, 0);
        let far = reset_candidate("resets-in-6d", now() + Duration::days(6), token_expiry, 0);

        let plan = plan_reset_spend(&[near, mid, far], now())
            .expect("a reset target must be chosen among limited accounts holding a token");
        assert_eq!(
            plan.account_name, "resets-in-6d",
            "the reset must be spent on the account FURTHEST from its natural reset"
        );

        // Priority escalation (use-it-or-lose-it): as the SAME token nears its
        // expiry, its spend-priority must rise.
        let far_from_expiry = reset_spend_priority(token_expiry, now());
        let near_expiry = reset_spend_priority(token_expiry, token_expiry - Duration::hours(6));
        assert!(
            near_expiry > far_from_expiry,
            "spend-priority must escalate as the token nears expiry: \
             near={near_expiry} far={far_from_expiry}"
        );

        // And the priority carried on the plan tracks the same signal: a token
        // expiring sooner outranks one expiring later, all else equal.
        let soon = reset_candidate(
            "far-natural-soon-token",
            now() + Duration::days(6),
            now() + Duration::days(2),
            0,
        );
        let soon_plan = plan_reset_spend(&[soon], now()).expect("target");
        assert!(
            soon_plan.priority > plan.priority,
            "a nearer token expiry must raise the plan's spend-priority: \
             soon={} later={}",
            soon_plan.priority,
            plan.priority
        );
    }

    #[test]
    fn test_concentrate_to_unlock_respects_guardrails() {
        // One near-limit reset target and one healthy account. Under normal
        // scoring the healthy account wins (the near-limit target carries a
        // large risk penalty). Concentrate-to-unlock deliberately inverts that
        // ONLY when the guardrails permit.
        let token_expiry = now() + Duration::days(2);
        // target: 5 requests from its limit → normally a poor pick.
        let target = reset_candidate("target", now() + Duration::days(6), token_expiry, 5);
        let mut healthy = reset_candidate("healthy", now() + Duration::days(6), token_expiry, 90);
        healthy.account.name = "healthy".to_string();

        let rotation = RotationState::new();
        let weights = PolicyWeights::default();
        let cands = vec![target.clone(), healthy.clone()];

        // Baseline (no capacity plan): the healthy account is chosen.
        let baseline =
            select_assignments(&cands, 1, &weights, &rotation, &AgentSoftware::Codex, now());
        assert_eq!(baseline.len(), 1);
        assert_eq!(
            baseline[0].account_name, "healthy",
            "precondition: undistorted routing prefers the healthy account"
        );

        // Forecast: ~1 request/hour ⇒ 5 remaining reached in ~5h, well inside
        // the 2-day token window (reachable) and leaving ample runway before a
        // 20-day horizon.
        let forecast = DemandForecast {
            requests_per_second: 1.0 / 3600.0,
        };
        let inputs = ConcentrateInputs {
            target: &target,
            token_expires_at: token_expiry,
            forecast,
            horizon_end: now() + Duration::days(20),
            min_runway: Duration::days(1),
        };

        // ---- Case 1: guardrails PERMIT → routing is distorted to the target ----
        let mut autonomy = AutonomyPolicy::new(AutonomyLevel::StoredFactors);
        autonomy.set_account("target", AutonomyLevel::StoredFactors);
        let permit = plan_concentrate_to_unlock(&inputs, &autonomy, now());
        assert!(
            permit.reachable,
            "target must be reachable in this scenario"
        );
        assert!(
            permit.runway_ok,
            "runway must be sufficient in this scenario"
        );
        assert!(permit.autonomy_ok, "autonomy must permit in this scenario");
        assert!(
            permit.concentrate(),
            "all guardrails hold ⇒ concentrate-to-unlock is permitted"
        );
        assert_eq!(permit.target.as_deref(), Some("target"));

        let distorted = select_assignments_with_plan(
            &cands,
            1,
            &weights,
            &rotation,
            &AgentSoftware::Codex,
            now(),
            &permit,
        );
        assert_eq!(distorted.len(), 1);
        assert_eq!(
            distorted[0].account_name, "target",
            "with all guardrails satisfied, routing concentrates on the reset target"
        );
        assert_ne!(
            distorted[0].account_name, baseline[0].account_name,
            "the permitted case must actually distort routing away from the baseline"
        );

        // ---- Case 2a: AUTONOMY blocks → routing stays undistorted ----
        let mut off = AutonomyPolicy::new(AutonomyLevel::StoredFactors);
        off.set_account("target", AutonomyLevel::HumanAlways);
        let blocked = plan_concentrate_to_unlock(&inputs, &off, now());
        assert!(
            blocked.reachable && blocked.runway_ok,
            "reachability + runway still hold; only autonomy differs"
        );
        assert!(!blocked.autonomy_ok, "human-always autonomy must block");
        assert!(
            !blocked.concentrate(),
            "autonomy off ⇒ concentrate-to-unlock must NOT distort routing"
        );
        let undistorted = select_assignments_with_plan(
            &cands,
            1,
            &weights,
            &rotation,
            &AgentSoftware::Codex,
            now(),
            &blocked,
        );
        assert_eq!(
            undistorted, baseline,
            "a blocked concentrate decision must leave routing identical to the baseline"
        );

        // ---- Case 2b: UNREACHABLE forecast blocks even with autonomy on ----
        let unreachable_inputs = ConcentrateInputs {
            forecast: DemandForecast {
                requests_per_second: 0.0,
            },
            ..inputs.clone()
        };
        let unreachable = plan_concentrate_to_unlock(&unreachable_inputs, &autonomy, now());
        assert!(
            !unreachable.reachable,
            "a zero-demand forecast cannot drive the target to its limit"
        );
        assert!(
            !unreachable.concentrate(),
            "unreachable target ⇒ routing must not be distorted regardless of autonomy"
        );
        let still_undistorted = select_assignments_with_plan(
            &cands,
            1,
            &weights,
            &rotation,
            &AgentSoftware::Codex,
            now(),
            &unreachable,
        );
        assert_eq!(
            still_undistorted, baseline,
            "unreachable concentrate must leave routing identical to the baseline"
        );
    }

    // ----- RAR3: repository-policy-constrained selection -----

    fn repo_policy(
        allowed: &[&str],
        preferred: Option<&str>,
    ) -> crate::config::EffectiveRepoLlmPolicy {
        use crate::config::{
            CredentialRoutingConfig, CredentialRoutingRule, GovernedRepo, RepoLlmPolicyConfig,
            RoutingLayer, RoutingRuleMatch, resolve_effective_repo_llm_policy,
        };
        use crate::routing::ConfiguredAccount;
        use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
        let configured: Vec<ConfiguredAccount> = ["a", "b", "c"]
            .iter()
            .map(|name| ConfiguredAccount::from_account(&active_account(name)))
            .collect();
        let repo = GovernedRepo::new("corp").with_layer(
            ScopeRef::new("user", ConfigScopeTier::Configured),
            RepoLlmPolicyConfig {
                allowed_accounts: Some(allowed.iter().map(|a| a.to_string()).collect()),
                ..RepoLlmPolicyConfig::default()
            },
        );
        let routing: Vec<RoutingLayer> = preferred
            .map(|token| {
                RoutingLayer::new(
                    ScopeRef::new("user", ConfigScopeTier::Configured),
                    CredentialRoutingConfig {
                        default_unmatched_policy: None,
                        rules: vec![CredentialRoutingRule {
                            name: "corp".to_string(),
                            matcher: RoutingRuleMatch::default(),
                            allowed_providers: None,
                            allowed_accounts: None,
                            preferred_accounts: Some(vec![token.to_string()]),
                        }],
                    },
                )
            })
            .into_iter()
            .collect();
        resolve_effective_repo_llm_policy(&[repo], &routing, &configured).expect("permits")
    }

    #[test]
    fn repo_policy_filters_before_scoring_and_ranks_preferred_tiers() {
        let weights = PolicyWeights::default();
        let rotation = RotationState::new();
        let agent = AgentSoftware::Claude;
        let all = vec![cand("a", 0), cand("b", 0), cand("c", 0)];
        let pick = |cands: &[AccountCandidate], slots, policy| {
            select_assignments_with_repo_policy(
                cands,
                slots,
                &weights,
                &rotation,
                &agent,
                now(),
                policy,
            )
            .map(|assignments| assignments.into_iter().map(|a| a.account_name).collect::<Vec<_>>())
        };

        // "a" is never assigned, however many slots are asked for.
        let policy = repo_policy(&["b", "c"], None);
        let four = pick(&all, 4, &policy).expect("permitted");
        assert_eq!(four.len(), 4);
        assert!(!four.contains(&"a".to_string()), "{four:?}");

        // The preferred account wins its slot; the spread still comes first.
        let preferring = repo_policy(&["b", "c"], Some("c"));
        assert_eq!(pick(&all, 1, &preferring).expect("permitted"), vec!["c"]);
        assert_eq!(
            pick(&all, 2, &preferring).expect("permitted"),
            vec!["c", "b"]
        );
        // A backed-off preferred account yields to the next tier.
        let mut backed_off = all.clone();
        backed_off[2].account.telemetry.next_verify_after = Some(now() + Duration::hours(1));
        assert_eq!(
            pick(&backed_off, 1, &preferring).expect("permitted"),
            vec!["b"]
        );

        // Every candidate excluded: fail closed, naming what was refused.
        let error = pick(&all[..1], 1, &policy).expect_err("refused");
        assert_eq!(error.candidates, vec!["a"]);
        assert_eq!(error.permitted, vec!["claude:b", "claude:c"]);
        assert!(error.to_string().starts_with("disjoint-repository-llm-policy"));
        // No candidates at all is not a refusal: there is nothing to refuse.
        assert_eq!(pick(&[], 1, &policy).expect("empty"), Vec::<String>::new());
    }

    // ----- AL9: per-window inputs from the account limits store -----

    /// A reading of `remaining` out of 100, `window_seconds` long, resetting at
    /// `reset_at`.
    fn window_reading(
        remaining: u64,
        window_seconds: u32,
        reset_at: DateTime<Utc>,
    ) -> RateLimitInfo {
        RateLimitInfo {
            requests_used: Some(100 - remaining),
            requests_limit: Some(100),
            requests_remaining: Some(remaining),
            reset_at: Some(reset_at),
            window_seconds: Some(window_seconds),
            observed_at: now(),
            usage_percent: Some((100 - remaining) as u8),
            ..Default::default()
        }
    }

    /// `(five_hour_risk, weekly_pressure)` of `candidate`.
    fn window_components(candidate: &AccountCandidate, weights: &PolicyWeights) -> (f64, f64) {
        (
            five_hour_risk_score(candidate, weights),
            weekly_pressure_score(candidate.limits.weekly.as_ref(), weights, now()),
        )
    }

    /// `weekly_pressure` reads only the weekly window and `five_hour_risk`
    /// only the rolling 5-hour window, each seeded through the
    /// [`LimitSnapshotSource`] the store backs in production. Falsified by
    /// feeding both components the same window.
    #[test]
    fn test_score_account_reads_weekly_and_five_hour_windows_separately() {
        let weights = PolicyWeights::default();
        let account = active_account("work-a");
        // 95 % of the 5-hour window used, resetting in 2 hours; 10 % of the
        // weekly window used, resetting in 3 days.
        let five_hour_95 = window_reading(5, 18_000, now() + Duration::hours(2));
        let weekly_10 = window_reading(90, 604_800, now() + Duration::days(3));

        let candidate_for = |source: &InMemoryLimitSnapshots| AccountCandidate {
            account: account.clone(),
            limits: source.account_limits(&account),
            concurrent_sessions: 0,
            overdue_target_seconds: None,
        };
        let seeded = candidate_for(
            &InMemoryLimitSnapshots::new()
                .with_window(
                    account.agent,
                    "work-a",
                    WindowKind::Rolling5h,
                    five_hour_95.clone(),
                )
                .with_window(
                    account.agent,
                    "work-a",
                    WindowKind::Weekly,
                    weekly_10.clone(),
                ),
        );
        assert_eq!(seeded.limits.rolling_5h.as_ref(), Some(&five_hour_95));
        assert_eq!(seeded.limits.weekly.as_ref(), Some(&weekly_10));

        let (risk, pressure) = window_components(&seeded, &weights);
        // risk = (1 / 0.05)^2 * (0 + 1) * w_risk: the 5-hour headroom.
        assert!((risk - 400.0 * weights.w_risk).abs() < 1e-6, "risk={risk}");
        // pressure = log2(0.9 / (3 / 7)) * w_pressure: the weekly window.
        let expected_pressure = (0.9_f64 / (3.0 / 7.0)).log2() * weights.w_pressure;
        assert!(
            (pressure - expected_pressure).abs() < 1e-6,
            "pressure={pressure} expected={expected_pressure}"
        );
        assert!(risk > 100.0, "a nearly spent 5-hour window is a high risk");
        assert!(
            pressure > 0.0,
            "a barely used weekly window is a mild positive pressure"
        );

        // Swap the two windows: the components swap with them.
        let swapped = candidate_for(
            &InMemoryLimitSnapshots::new()
                .with_window(
                    account.agent,
                    "work-a",
                    WindowKind::Rolling5h,
                    weekly_10.clone(),
                )
                .with_window(
                    account.agent,
                    "work-a",
                    WindowKind::Weekly,
                    five_hour_95.clone(),
                ),
        );
        let (swapped_risk, swapped_pressure) = window_components(&swapped, &weights);
        // risk = (1 / 0.9)^2 * w_risk: now the 90 % headroom.
        assert!(
            (swapped_risk - weights.w_risk / 0.81).abs() < 1e-6,
            "risk={swapped_risk}"
        );
        // pressure = clamp(log2(0.05 / 0.4), -2, 5) * w_pressure = -2 * w_pressure.
        assert!(
            (swapped_pressure + 2.0 * weights.w_pressure).abs() < 1e-6,
            "pressure={swapped_pressure}"
        );
        assert!(swapped_risk < risk && swapped_pressure < pressure);

        // A window of another kind or scope feeds neither component.
        let elsewhere = candidate_for(
            &InMemoryLimitSnapshots::new()
                .with_window(
                    account.agent,
                    "work-a",
                    WindowKind::Other,
                    five_hour_95.clone(),
                )
                .with_window(account.agent, "other", WindowKind::Weekly, weekly_10),
        );
        assert_eq!(elsewhere.limits, AccountLimits::default());
        assert_eq!(
            score_account(&elsewhere, &weights, now(), None, 0),
            score_account(&cand("work-a", 0), &weights, now(), None, 0)
        );
    }

    /// The fixtures AL9 rewrote (from `telemetry.rate_limits` to per-window
    /// values seeded through the in-memory [`LimitSnapshotSource`]) keep
    /// every score and plan they had: the values below were computed by the
    /// pre-AL9 code (`agents` @ `f8a120333a`) on the original fixtures.
    #[test]
    fn test_al9_rewritten_fixtures_keep_their_scores() {
        // The pinned scores predate the overdue boost (`MAS-AREQ7`), a score
        // term added after them; a target of 8 days (beyond the 7-day window)
        // leaves it neutral so the pinned values still check every term they
        // were computed from. The boost itself is tested by
        // `test_overdue_boost_orders_by_reset_is_exponential_dominant_and_never_adds_a_candidate`.
        let weights = PolicyWeights {
            overdue_target_seconds: 8.0 * 86_400.0,
            ..PolicyWeights::default()
        };
        let score = |candidate: &AccountCandidate, index| {
            score_account(candidate, &weights, now(), None, index).expect("eligible")
        };

        // rate_limit_remaining_drives_risk_term_when_available
        let mut a = cand("a", 1);
        seed_both_windows(
            &mut a,
            window_like(10, None, now() + chrono::Duration::hours(5)),
        );
        let mut b = cand("b", 1);
        seed_both_windows(
            &mut b,
            window_like(90, None, now() + chrono::Duration::hours(5)),
        );
        assert_eq!(score(&a, 0), -7.407407407407408);
        assert_eq!(score(&b, 1), -600.0);

        // test_select_via_policy_consumes_window_pressure
        let week = Some(7 * 24 * 60 * 60);
        let mut urgent = cand("urgent-window", 0);
        seed_both_windows(
            &mut urgent,
            window_like(10, week, now() + chrono::Duration::hours(6)),
        );
        let mut relaxed = cand("relaxed-window", 0);
        seed_both_windows(
            &mut relaxed,
            window_like(10, week, now() + chrono::Duration::days(6)),
        );
        assert_eq!(score(&urgent, 0), 19.573055439359067);
        assert_eq!(score(&relaxed, 1), -3.3517570642467143);

        // test_concentrate_to_unlock_respects_guardrails
        let token_expiry = now() + Duration::days(2);
        let target = reset_candidate("target", now() + Duration::days(6), token_expiry, 5);
        let healthy = reset_candidate("healthy", now() + Duration::days(6), token_expiry, 90);
        assert_eq!(score(&target, 0), -1210.0);
        assert_eq!(score(&healthy, 1), -3.3517570642467143);

        // With the shipped weights (the boost active) every fixture above
        // scores as pinned, except the one whose weekly window resets in 6 h
        // with 90 % unspent: it is past the 2-day target, so by `MAS-AREQ7`
        // it scores the pinned value plus exactly its boost. The others
        // have no window length or reset more than 5 days away: neutral.
        let shipped = PolicyWeights::default();
        let shipped_score = |candidate: &AccountCandidate, index| {
            score_account(candidate, &shipped, now(), None, index).expect("eligible")
        };
        let boost = overdue_boost(&urgent, &shipped, now());
        assert!(boost > 0.0);
        assert_eq!(shipped_score(&urgent, 0), 19.573055439359067 + boost);
        for (candidate, index, pinned) in [
            (&a, 0, -7.407407407407408),
            (&b, 1, -600.0),
            (&relaxed, 1, -3.3517570642467143),
            (&target, 0, -1210.0),
            (&healthy, 1, -3.3517570642467143),
        ] {
            assert_eq!(overdue_boost(candidate, &shipped, now()), 0.0);
            assert_eq!(shipped_score(candidate, index), pinned);
        }

        // test_reset_spend_selects_furthest_from_natural_reset
        let later = now() + Duration::days(10);
        let plan = plan_reset_spend(
            &[
                reset_candidate("resets-tomorrow", now() + Duration::days(1), later, 0),
                reset_candidate("resets-in-3d", now() + Duration::days(3), later, 0),
                reset_candidate("resets-in-6d", now() + Duration::days(6), later, 0),
            ],
            now(),
        )
        .expect("plan");
        assert_eq!(plan.account_name, "resets-in-6d");
        assert_eq!(plan.natural_reset_at, now() + Duration::days(6));
        assert_eq!(plan.token_expires_at, later);
        assert_eq!(plan.priority, 0.09999999000000101);
        let soon = plan_reset_spend(
            &[reset_candidate(
                "far-natural-soon-token",
                now() + Duration::days(6),
                now() + Duration::days(2),
                0,
            )],
            now(),
        )
        .expect("plan");
        assert_eq!(soon.priority, 0.499999750000125);
    }

    /// A window that reports only its usage percentage, as the Claude unified
    /// and Codex limit headers do: no counts.
    fn percent_only(
        used_percent: u8,
        window_seconds: u32,
        reset_at: DateTime<Utc>,
    ) -> RateLimitInfo {
        RateLimitInfo {
            reset_at: Some(reset_at),
            window_seconds: Some(window_seconds),
            observed_at: now(),
            usage_percent: Some(used_percent),
            ..Default::default()
        }
    }

    /// A candidate of `name` whose only usage window is `reading`, of `kind`.
    fn candidate_with_window(
        name: &str,
        kind: WindowKind,
        reading: RateLimitInfo,
    ) -> AccountCandidate {
        let account = active_account(name);
        let source = InMemoryLimitSnapshots::new().with_window(account.agent, name, kind, reading);
        AccountCandidate {
            limits: source.account_limits(&account),
            account,
            concurrent_sessions: 0,
            overdue_target_seconds: None,
        }
    }

    /// A window that reports only a usage percentage feeds `five_hour_risk`
    /// and `weekly_pressure` with `1 - usage_percent / 100` as its unused
    /// share, so the percentage telemetry most providers send ranks accounts.
    /// Falsified by reading only counts (both accounts would then score the
    /// same and the input order would win).
    #[test]
    fn test_percent_only_windows_rank_accounts() {
        let weights = PolicyWeights::default();
        let rotation = RotationState::new();
        let pick = |candidates: &[AccountCandidate]| {
            select_assignments(
                candidates,
                1,
                &weights,
                &rotation,
                &AgentSoftware::Claude,
                now(),
            )
            .into_iter()
            .map(|assignment| assignment.account_name)
            .collect::<Vec<_>>()
        };

        // 5-hour window: 95 % used ranks below 10 % used, whatever the order.
        let five_hour_reset = now() + Duration::hours(2);
        let spent = candidate_with_window(
            "spent-5h",
            WindowKind::Rolling5h,
            percent_only(95, 18_000, five_hour_reset),
        );
        let roomy = candidate_with_window(
            "roomy-5h",
            WindowKind::Rolling5h,
            percent_only(10, 18_000, five_hour_reset),
        );
        // risk = (1 / headroom)^2 * (0 + 1) * w_risk.
        assert!(
            (five_hour_risk_score(&spent, &weights) - weights.w_risk / (0.05 * 0.05)).abs() < 1e-6
        );
        assert!(
            (five_hour_risk_score(&roomy, &weights) - weights.w_risk / (0.9 * 0.9)).abs() < 1e-6
        );
        assert_eq!(pick(&[spent.clone(), roomy.clone()]), vec!["roomy-5h"]);
        assert_eq!(pick(&[roomy, spent]), vec!["roomy-5h"]);

        // Weekly window, same reset: the account with more of its week left
        // unused carries more pressure to be used before the reset.
        let weekly_reset = now() + Duration::days(3);
        let unused = candidate_with_window(
            "unused-week",
            WindowKind::Weekly,
            percent_only(20, 604_800, weekly_reset),
        );
        let used = candidate_with_window(
            "used-week",
            WindowKind::Weekly,
            percent_only(90, 604_800, weekly_reset),
        );
        // pressure = clamp(log2(unused share / (3 / 7)), -2, 5) * w_pressure.
        let pressure =
            |share: f64| (share / (3.0 / 7.0)).log2().clamp(-2.0, 5.0) * weights.w_pressure;
        let weekly = |candidate: &AccountCandidate| {
            weekly_pressure_score(candidate.limits.weekly.as_ref(), &weights, now())
        };
        assert!(
            (weekly(&unused) - pressure(0.8)).abs() < 1e-6,
            "{}",
            weekly(&unused)
        );
        assert!(
            (weekly(&used) - pressure(0.1)).abs() < 1e-6,
            "{}",
            weekly(&used)
        );
        assert_eq!(pick(&[used.clone(), unused.clone()]), vec!["unused-week"]);
        assert_eq!(pick(&[unused, used]), vec!["unused-week"]);

        // Counts win over a percentage that disagrees with them, so a reading
        // carrying counts scores as it did before percentages were read.
        let counted = candidate_with_window(
            "counted",
            WindowKind::Rolling5h,
            RateLimitInfo {
                requests_limit: Some(100),
                requests_remaining: Some(50),
                ..percent_only(95, 18_000, five_hour_reset)
            },
        );
        assert!((five_hour_risk_score(&counted, &weights) - weights.w_risk * 4.0).abs() < 1e-6);

        // A window with neither counts nor a percentage stays neutral: only
        // the light concurrency penalty of "no telemetry".
        let blind = candidate_with_window(
            "blind",
            WindowKind::Rolling5h,
            RateLimitInfo {
                usage_percent: None,
                ..percent_only(0, 18_000, five_hour_reset)
            },
        );
        assert_eq!(five_hour_risk_score(&blind, &weights), 0.0);
        assert_eq!(
            score_account(&blind, &weights, now(), None, 0),
            score_account(&cand("blind", 0), &weights, now(), None, 0)
        );
    }

    /// The reading of the pre-AL9 fixtures: `used` of 100 used.
    fn window_like(
        used: u64,
        window_seconds: Option<u32>,
        reset_at: DateTime<Utc>,
    ) -> RateLimitInfo {
        RateLimitInfo {
            requests_used: Some(used),
            requests_limit: Some(100),
            requests_remaining: Some(100 - used),
            reset_at: Some(reset_at),
            window_seconds,
            observed_at: now(),
            usage_percent: Some(used as u8),
            ..Default::default()
        }
    }

    // ----- FC10: an account known to be at a limit -----

    /// The weekly reading of an account at its limit, as the Claude unified
    /// headers of a refused request leave it: 100 % used, a reset days ahead,
    /// observed `observed_ago` before [`now`].
    fn weekly_at_limit(reset_in: Duration, observed_ago: Duration) -> RateLimitInfo {
        RateLimitInfo {
            observed_at: now() - observed_ago,
            ..percent_only(100, 604_800, now() + reset_in)
        }
    }

    /// The pick of `select_assignments` for one slot, with the rotation hint
    /// on `preferred` (the candidate the rotation-jitter bonus goes to).
    fn pick_one(candidates: &[AccountCandidate], preferred: usize) -> Option<String> {
        let mut rotation = RotationState::new();
        rotation.set_index(&AgentSoftware::Claude, preferred);
        select_assignments(
            candidates,
            1,
            &PolicyWeights::default(),
            &rotation,
            &AgentSoftware::Claude,
            now(),
        )
        .into_iter()
        .next()
        .map(|assignment| assignment.account_name)
    }

    /// FC10 (`specs/Credentials-Management.md` § Multi-Account Selection
    /// Policy, "Accounts known to be at a limit"): an account whose weekly
    /// window is at its limit with the reset still ahead is never chosen
    /// while an account with no data is a candidate, wherever it sits in the
    /// candidate order and whoever holds the rotation hint. The fleet report:
    /// a reading 12 minutes old, the reset 2 days 22 hours ahead, and every
    /// other account "no data yet". Before the fix the exhausted account
    /// scored exactly like an account with no data (a spent quota gave
    /// `weekly_pressure` 0) and won the tie on the rotation hint, which
    /// `Auto` never advances.
    #[test]
    fn test_an_account_at_its_weekly_limit_yields_to_accounts_with_no_data() {
        let exhausted = candidate_with_window(
            "exhausted",
            WindowKind::Weekly,
            weekly_at_limit(
                Duration::days(2) + Duration::hours(22),
                Duration::minutes(12),
            ),
        );
        let unknown: Vec<AccountCandidate> =
            (1..=3).map(|n| cand(&format!("no-data-{n}"), 0)).collect();
        for position in 0..=unknown.len() {
            let mut candidates = unknown.clone();
            candidates.insert(position, exhausted.clone());
            for preferred in 0..candidates.len() {
                let picked = pick_one(&candidates, preferred);
                assert!(
                    picked.as_deref().is_some_and(|name| name.starts_with("no-data-")),
                    "exhausted at {position}, rotation hint on {preferred}: picked {picked:?}"
                );
            }
        }

        // A spent weekly quota is the least weekly pressure there is, never
        // the neutral "no telemetry" value: it scores below a 90 % used week.
        let weights = PolicyWeights::default();
        let spent = weekly_pressure_score(exhausted.limits.weekly.as_ref(), &weights, now());
        let ninety = weekly_pressure_score(
            Some(&percent_only(
                90,
                604_800,
                now() + Duration::days(2) + Duration::hours(22),
            )),
            &weights,
            now(),
        );
        assert!(
            spent < 0.0 && spent <= ninety,
            "spent {spent}, 90 % {ninety}"
        );
    }

    /// FC10: when every candidate is at a limit, selection still answers (a
    /// launch is not refused for it), and it answers with the account whose
    /// limit lifts first. A limit whose reset has passed holds nothing.
    #[test]
    fn test_when_every_account_is_at_a_limit_the_one_that_resets_first_is_chosen() {
        let late = candidate_with_window(
            "resets-late",
            WindowKind::Weekly,
            weekly_at_limit(Duration::days(5), Duration::minutes(1)),
        );
        let soon = candidate_with_window(
            "resets-soon",
            WindowKind::Weekly,
            weekly_at_limit(Duration::hours(3), Duration::minutes(1)),
        );
        for preferred in 0..2 {
            assert_eq!(
                pick_one(&[late.clone(), soon.clone()], preferred).as_deref(),
                Some("resets-soon")
            );
            assert_eq!(
                pick_one(&[soon.clone(), late.clone()], preferred).as_deref(),
                Some("resets-soon")
            );
        }

        // Reset an hour ago, observed before it: rolled over, a candidate.
        let rolled_over = candidate_with_window(
            "rolled-over",
            WindowKind::Weekly,
            RateLimitInfo {
                observed_at: now() - Duration::days(2),
                ..percent_only(100, 604_800, now() - Duration::hours(1))
            },
        );
        assert_eq!(
            pick_one(&[late, rolled_over], 0).as_deref(),
            Some("rolled-over")
        );
    }

    // ----- AL52: AL48-SEL, an absent 5-hour limit -----

    /// The weekly window every AL52 fixture shares: 30 % used, a week long,
    /// resetting in four days.
    fn al52_weekly() -> RateLimitInfo {
        percent_only(30, 604_800, now() + Duration::days(4))
    }

    /// A candidate of `name` whose windows are `five_hour` (the account-wide
    /// `rolling_5h` row, when given) and `weekly`, with the 5-hour state
    /// `state` (`None` leaves it unseeded: `unknown`), through the in-memory
    /// [`LimitSnapshotSource`].
    fn al52_candidate(
        name: &str,
        five_hour: Option<RateLimitInfo>,
        weekly: Option<RateLimitInfo>,
        state: Option<ah_account_limits::FiveHourLimitState>,
        concurrent: u32,
    ) -> AccountCandidate {
        let account = active_account(name);
        let mut source = InMemoryLimitSnapshots::new();
        if let Some(reading) = five_hour {
            source = source.with_window(account.agent, name, WindowKind::Rolling5h, reading);
        }
        if let Some(reading) = weekly {
            source = source.with_window(account.agent, name, WindowKind::Weekly, reading);
        }
        if let Some(state) = state {
            source = source.with_five_hour_limit(account.agent, name, state);
        }
        AccountCandidate {
            limits: source.account_limits(&account),
            account,
            concurrent_sessions: concurrent,
            overdue_target_seconds: None,
        }
    }

    /// AL48-SEL clause 4 (`specs/Credentials-Management.md` § AL48-SEL): an
    /// absent account's superseded 95 % `rolling_5h` row is not read. Its
    /// `five_hour_risk` is 0, even under load; its score equals the score of
    /// the same account with no 5-hour window and no load; and it ranks above
    /// a present account at 95 % with the same weekly window. Falsified by
    /// `five_hour_risk_score` reading the superseded row.
    #[test]
    fn test_al52_an_absent_five_hour_limit_has_no_five_hour_risk() {
        use ah_account_limits::FiveHourLimitState::{Absent, Present};
        let weights = PolicyWeights::default();
        let stale = percent_only(95, 18_000, now() + Duration::hours(2));
        let absent = al52_candidate(
            "al52-absent",
            Some(stale.clone()),
            Some(al52_weekly()),
            Some(Absent),
            1,
        );
        let present = al52_candidate(
            "al52-present",
            Some(stale),
            Some(al52_weekly()),
            Some(Present),
            1,
        );
        let bare = al52_candidate("al52-absent", None, Some(al52_weekly()), None, 0);

        assert_eq!(five_hour_risk_score(&absent, &weights), 0.0);
        assert!(five_hour_risk_score(&present, &weights) > 0.0);
        let score = |candidate: &AccountCandidate| {
            score_account(candidate, &weights, now(), None, 0).expect("a candidate")
        };
        assert_eq!(score(&absent), score(&bare));
        assert!(
            score(&absent) > score(&present),
            "absent {} present {}",
            score(&absent),
            score(&present)
        );
        // Wherever it sits and whoever holds the rotation hint.
        for preferred in 0..2 {
            assert_eq!(
                pick_one(&[present.clone(), absent.clone()], preferred).as_deref(),
                Some("al52-absent")
            );
            assert_eq!(
                pick_one(&[absent.clone(), present.clone()], preferred).as_deref(),
                Some("al52-absent")
            );
        }
    }

    /// AL48-SEL clause 4: the superseded row is no held limit. An absent
    /// account whose `rolling_5h` row is `limited` (100 %, reset two hours
    /// ahead) is a candidate and is chosen over a free present account; the
    /// same account with its weekly window held is excluded until that
    /// reset, and a candidate again after it. Falsified by `limited_until`
    /// keeping the superseded row.
    #[test]
    fn test_al52_a_superseded_held_five_hour_row_excludes_nothing() {
        use ah_account_limits::FiveHourLimitState::{Absent, Present};
        let held_five_hour = percent_only(100, 18_000, now() + Duration::hours(2));
        let absent = al52_candidate(
            "al52-absent",
            Some(held_five_hour.clone()),
            Some(al52_weekly()),
            Some(Absent),
            0,
        );
        assert_eq!(absent.limits.limited_until(now()), None);
        let other = al52_candidate(
            "al52-other",
            Some(percent_only(50, 18_000, now() + Duration::hours(4))),
            Some(al52_weekly()),
            Some(Present),
            0,
        );
        for preferred in 0..2 {
            assert_eq!(
                pick_one(&[other.clone(), absent.clone()], preferred).as_deref(),
                Some("al52-absent")
            );
        }

        // The same row held on a present account still holds it.
        let present_held = al52_candidate(
            "al52-present-held",
            Some(held_five_hour.clone()),
            Some(al52_weekly()),
            Some(Present),
            0,
        );
        assert_eq!(
            present_held.limits.limited_until(now()),
            Some(now() + Duration::hours(2))
        );

        // A held weekly window holds the absent account until its reset.
        let weekly_reset = now() + Duration::days(2);
        let weekly_held = al52_candidate(
            "al52-absent",
            Some(held_five_hour),
            Some(percent_only(100, 604_800, weekly_reset)),
            Some(Absent),
            0,
        );
        assert_eq!(weekly_held.limits.limited_until(now()), Some(weekly_reset));
        for preferred in 0..2 {
            assert_eq!(
                pick_one(&[weekly_held.clone(), other.clone()], preferred).as_deref(),
                Some("al52-other")
            );
        }
        assert_eq!(
            weekly_held.limits.limited_until(weekly_reset + Duration::minutes(1)),
            None
        );
    }

    /// AL48-SEL clauses 2 and 3: an `absent` state never re-admits an
    /// account that stage 1 or a held limit excludes. Each leg is an absent
    /// account with a superseded `rolling_5h` row and a light weekly window,
    /// the best-looking candidate there is, and is excluded all the same:
    /// registry status `error`, in back-off, an expired credential, the
    /// per-account cap reached (hard exclusions of `score_account`), a held
    /// weekly window, and a reset-backed depleted account before its claim
    /// completed (weekly window still held, banked resets on it: banked
    /// supply is no candidate until a fresh reading shows the restored
    /// window). A free present account at 95 % of its 5-hour window is
    /// chosen in its place.
    ///
    /// Pending leg: rule 0 (`MAS-AREQ6`, the entitlement exclusion,
    /// `not_entitled`) has no code in `ah-credentials` yet, so there is no
    /// entitled-or-not input to set; when it lands, an absent account it
    /// excludes is a leg here (milestone AL52 records the leg as pending).
    ///
    /// Falsified by the AL48-SEL branch placed before the hard exclusions
    /// (an absent account scored whatever its status).
    #[test]
    fn test_al52_an_absent_state_never_readmits_an_excluded_account() {
        use ah_account_limits::FiveHourLimitState::{Absent, Present};
        let weights = PolicyWeights::default();
        let attractive = || {
            al52_candidate(
                "al52-absent",
                Some(percent_only(0, 18_000, now() + Duration::hours(4))),
                Some(percent_only(5, 604_800, now() + Duration::days(1))),
                Some(Absent),
                0,
            )
        };
        assert!(score_account(&attractive(), &weights, now(), None, 0).is_some());

        let mut status_error = attractive();
        status_error.account.status = AccountStatus::Error;
        let mut backoff = attractive();
        backoff.account.telemetry.next_verify_after = Some(now() + Duration::minutes(10));
        let mut expired = attractive();
        expired.account.telemetry.expires_at = Some(now() - Duration::seconds(1));
        let mut at_cap = attractive();
        at_cap.concurrent_sessions = weights.max_concurrent_per_account;
        for (leg, candidate) in [
            ("status error", &status_error),
            ("back-off", &backoff),
            ("expired", &expired),
            ("per-account cap", &at_cap),
        ] {
            assert_eq!(
                score_account(candidate, &weights, now(), None, 0),
                None,
                "{leg}: an absent state re-admitted a hard-excluded account"
            );
        }

        let weekly_held = al52_candidate(
            "al52-absent",
            Some(percent_only(0, 18_000, now() + Duration::hours(4))),
            Some(percent_only(100, 604_800, now() + Duration::days(1))),
            Some(Absent),
            0,
        );
        let mut reset_backed = weekly_held.clone();
        if let Some(weekly) = reset_backed.limits.weekly.as_mut() {
            weekly.available_resets = 2;
        }
        let free_present = al52_candidate(
            "al52-free-present",
            Some(percent_only(95, 18_000, now() + Duration::hours(4))),
            Some(al52_weekly()),
            Some(Present),
            0,
        );
        for (leg, candidate) in [
            ("status error", status_error),
            ("back-off", backoff),
            ("expired", expired),
            ("per-account cap", at_cap),
            ("held weekly window", weekly_held),
            ("reset-backed depleted, claim not completed", reset_backed),
        ] {
            for preferred in 0..2 {
                assert_eq!(
                    pick_one(&[candidate.clone(), free_present.clone()], preferred).as_deref(),
                    Some("al52-free-present"),
                    "{leg}, rotation hint on {preferred}"
                );
            }
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]

        /// AL48-SEL row 1 and clause 5: `unknown` (no evidence, or signals
        /// that disagree, which both read as the one `unknown` state here)
        /// and `present` give exactly the scores and assignments of the
        /// 5-hour state left at its default, whatever the windows, loads and
        /// rotation hint. Falsified by `unknown` read as `absent`.
        #[test]
        fn test_al52_unknown_reads_exactly_as_before_al48(
            accounts in proptest::collection::vec(
                (
                    proptest::option::of((0u8..=100, -3i64..6)),
                    proptest::option::of((0u8..=100, -2i64..8)),
                    0u32..3,
                    proptest::bool::ANY,
                ),
                1..4,
            ),
            slots in 1usize..4,
            preferred in 0usize..4,
        ) {
            use ah_account_limits::FiveHourLimitState::{Present, Unknown};
            let weights = PolicyWeights::default();
            let build = |state_of: &dyn Fn(bool) -> Option<ah_account_limits::FiveHourLimitState>| {
                accounts
                    .iter()
                    .enumerate()
                    .map(|(index, (five_hour, weekly, load, present))| {
                        al52_candidate(
                            &format!("al52-prop-{index}"),
                            five_hour.map(|(used, hours)| {
                                percent_only(used, 18_000, now() + Duration::hours(hours))
                            }),
                            weekly.map(|(used, days)| {
                                percent_only(used, 604_800, now() + Duration::days(days))
                            }),
                            state_of(*present),
                            *load,
                        )
                    })
                    .collect::<Vec<_>>()
            };
            let before = build(&|_| None);
            let stated = build(&|present| Some(if present { Present } else { Unknown }));
            for (index, (old, new)) in before.iter().zip(&stated).enumerate() {
                proptest::prop_assert_eq!(
                    score_account(old, &weights, now(), Some(preferred), index),
                    score_account(new, &weights, now(), Some(preferred), index)
                );
                proptest::prop_assert_eq!(
                    old.limits.limited_until(now()),
                    new.limits.limited_until(now())
                );
            }
            let mut rotation = RotationState::new();
            rotation.set_index(&AgentSoftware::Claude, preferred);
            let assign = |candidates: &[AccountCandidate]| {
                select_assignments(
                    candidates,
                    slots,
                    &weights,
                    &rotation,
                    &AgentSoftware::Claude,
                    now(),
                )
            };
            proptest::prop_assert_eq!(assign(&before), assign(&stated));
        }
    }

    // ----- MAS-AREQ7: the exponential overdue boost (EWS3) -----

    const WEEK_SECONDS: u32 = 604_800;

    /// An invented fixture of `specs/Account-Selection-Test-Strategy.md`
    /// § Expiry-weighted ordering: a Claude account whose weekly window (a
    /// week long) resets in `reset_in` with `left_percent` of its quota
    /// unspent, or has no weekly reading when `reset_in` is `None`; its
    /// 5-hour window has `five_hour_left_percent` unspent and is `present`.
    fn ews_account(
        name: &str,
        reset_in: Option<Duration>,
        left_percent: u8,
        five_hour_left_percent: u8,
    ) -> AccountCandidate {
        use ah_account_limits::FiveHourLimitState::Present;
        al52_candidate(
            name,
            Some(percent_only(
                100 - five_hour_left_percent,
                18_000,
                now() + Duration::hours(2),
            )),
            reset_in
                .map(|reset_in| percent_only(100 - left_percent, WEEK_SECONDS, now() + reset_in)),
            Some(Present),
            0,
        )
    }

    /// `acct-a`: resets in 3 h, 60 % left.
    fn acct_a() -> AccountCandidate {
        ews_account("acct-a", Some(Duration::hours(3)), 60, 80)
    }

    /// `acct-b`: resets in 40 h, 90 % left.
    fn acct_b() -> AccountCandidate {
        ews_account("acct-b", Some(Duration::hours(40)), 90, 80)
    }

    /// `acct-c`: no weekly reading.
    fn acct_c() -> AccountCandidate {
        ews_account("acct-c", None, 0, 80)
    }

    /// `acct-d`: no 5-hour limit (`absent`, with the superseded 95 % row a
    /// reading taken before verification left behind), weekly window
    /// resetting in 20 h with 50 % left.
    fn acct_d() -> AccountCandidate {
        use ah_account_limits::FiveHourLimitState::Absent;
        al52_candidate(
            "acct-d",
            Some(percent_only(95, 18_000, now() + Duration::hours(2))),
            Some(percent_only(50, WEEK_SECONDS, now() + Duration::hours(20))),
            Some(Absent),
            0,
        )
    }

    /// The boost of `candidate` at `now() + shift`.
    fn boost_at(candidate: &AccountCandidate, shift: Duration) -> f64 {
        overdue_boost(candidate, &PolicyWeights::default(), now() + shift)
    }

    /// `B * (exp(o / τ) - 1) / (exp(O / τ) - 1)` from the specification,
    /// written independently of the implementation: `o` and `O` in hours,
    /// `τ` of half a day (the default), the window a week long and the target 2 days in.
    fn specified_boost(scale: f64, hours_to_reset: f64) -> f64 {
        let (window, target, tau) = (168.0, 48.0, 12.0);
        let past_target = (window - hours_to_reset - target).clamp(0.0, window - target);
        scale * ((past_target / tau).exp() - 1.0) / (((window - target) / tau).exp() - 1.0)
    }

    /// SEL-T-515, SEL-T-516, SEL-T-517, SEL-T-521 and SEL-T-523
    /// (`specs/Account-Selection-Test-Strategy.md` § Expiry-weighted
    /// ordering; `MAS-AREQ7`, `MAS-INV28`, `MAS-INV4`, `MAS-INV10`) over the
    /// invented fixtures `acct-a` .. `acct-d`, with no mocks (pure functions
    /// over real candidates):
    ///
    /// * 515: the earlier weekly reset has the larger boost at every
    ///   instant, and the boost is 0 before the target.
    /// * 516: the boost is the specified exponential, 0 at the target, `B` at
    ///   the reset and never more after it, strictly convex, and 0 below the
    ///   2 % floor.
    /// * 523: `B` exceeds the combined spread of the other terms (also with a
    ///   raised concurrency cap), and a boosted account at the worst
    ///   admitted 5-hour headroom still outranks the best account with no
    ///   boost.
    /// * 517: an account admission refused (held at a limit, at the cap,
    ///   inactive, in back-off) is not chosen however large its boost, and
    ///   the boost adds no candidate (a boosted account at the cap does not
    ///   count as a free account that would drop the held ones).
    /// * 521: no weekly reading is neutral (`acct-c` is not taken as the
    ///   earliest reset); `acct-d`, with no 5-hour limit, is neither refused
    ///   nor given a 5-hour window and is ordered by its weekly reset.
    ///
    /// Falsified by MUT-89 (the boost reaching a held account), MUT-90 (the
    /// boost growing with the time left), MUT-92 (a missing reading taken as
    /// the earliest reset) and MUT-93 (the exponent uncapped at the reset, or
    /// `B` under another term's spread).
    #[test]
    fn test_overdue_boost_orders_by_reset_is_exponential_dominant_and_never_adds_a_candidate() {
        use ah_account_limits::FiveHourLimitState::Present;
        let weights = PolicyWeights::default();
        let scale = weights.overdue_scale();
        let close = |actual: f64, expected: f64| {
            assert!(
                (actual - expected).abs() <= 1e-9 * scale,
                "boost {actual}, specified {expected}"
            );
        };
        let (a, b, c, d) = (acct_a(), acct_b(), acct_c(), acct_d());

        // ---- SEL-T-515: the earlier reset has the larger boost ----
        assert!(boost_at(&a, Duration::zero()) > boost_at(&b, Duration::zero()));
        assert!(boost_at(&b, Duration::zero()) > 0.0);
        // At every instant until `acct-a`'s reset (the same window length and
        // target), and at least as large after it.
        for minutes in (0..=180).step_by(15) {
            let shift = Duration::minutes(minutes);
            assert!(
                boost_at(&a, shift) > boost_at(&b, shift),
                "acct-a must lead at +{minutes} min"
            );
        }
        for hours in [4, 12, 30] {
            assert!(boost_at(&a, Duration::hours(hours)) >= boost_at(&b, Duration::hours(hours)));
        }
        // Zero before the target: reset in 6 days is 1 day into the window,
        // reset in 5 days is exactly at the 2-day target.
        let early = |reset_in: Duration| ews_account("early", Some(reset_in), 100, 80);
        assert_eq!(boost_at(&early(Duration::days(6)), Duration::zero()), 0.0);
        assert_eq!(boost_at(&early(Duration::days(5)), Duration::zero()), 0.0);
        assert!(
            boost_at(
                &early(Duration::days(5) - Duration::minutes(1)),
                Duration::zero()
            ) > 0.0
        );

        // ---- SEL-T-516: the specified exponential ----
        close(boost_at(&a, Duration::zero()), specified_boost(scale, 3.0));
        close(boost_at(&b, Duration::zero()), specified_boost(scale, 40.0));
        close(boost_at(&d, Duration::zero()), specified_boost(scale, 20.0));
        // `B` at the reset, and bounded by it after (a stale reading past its
        // reset must not push the boost beyond `B`).
        close(boost_at(&a, Duration::hours(3)), scale);
        for days in [1, 10, 400] {
            let late = boost_at(&a, Duration::hours(3) + Duration::days(days));
            assert!(late <= scale && late.is_finite(), "past the reset: {late}");
        }
        // Strictly convex in the time past the target: equal steps of 12 h
        // add more and more.
        let samples: Vec<f64> = (0..=10)
            .map(|step| boost_at(&early(Duration::days(5)), Duration::hours(12 * step)))
            .collect();
        assert_eq!(samples[0], 0.0);
        for window in samples.windows(3) {
            assert!(
                window[2] - window[1] > window[1] - window[0],
                "not strictly convex: {window:?}"
            );
        }
        // Zero below the floor: 2 % unspent still counts, under 2 % does not.
        let counts = |remaining: u64| {
            let account = active_account("floor");
            let reading = RateLimitInfo {
                requests_limit: Some(100),
                requests_remaining: Some(remaining),
                ..percent_only(0, WEEK_SECONDS, now() + Duration::hours(3))
            };
            let source = InMemoryLimitSnapshots::new().with_window(
                account.agent,
                "floor",
                WindowKind::Weekly,
                reading,
            );
            AccountCandidate {
                limits: source.account_limits(&account),
                account,
                concurrent_sessions: 0,
                overdue_target_seconds: None,
            }
        };
        assert!(boost_at(&counts(2), Duration::zero()) > 0.0);
        assert_eq!(boost_at(&counts(1), Duration::zero()), 0.0);
        assert_eq!(boost_at(&counts(0), Duration::zero()), 0.0);
        // Settings that leave no window past the target, or no time
        // constant, are neutral, never a NaN or an infinity.
        for broken in [
            PolicyWeights {
                overdue_target_seconds: 8.0 * 86_400.0,
                ..weights
            },
            PolicyWeights {
                overdue_tau_seconds: 0.0,
                ..weights
            },
            PolicyWeights {
                overdue_tau_seconds: f64::NAN,
                ..weights
            },
        ] {
            assert_eq!(overdue_boost(&a, &broken, now()), 0.0);
        }
        // A very small time constant must not overflow `exp`.
        let tiny_tau = PolicyWeights {
            overdue_tau_seconds: 1.0,
            ..weights
        };
        let value = overdue_boost(&a, &tiny_tau, now());
        assert!(
            value.is_finite() && (0.0..=scale).contains(&value),
            "{value}"
        );

        // ---- SEL-T-523: B dominates the other terms ----
        assert!(scale.is_finite());
        assert!(scale > weights.other_terms_spread());
        let raised_cap = PolicyWeights {
            max_concurrent_per_account: 8,
            ..weights
        };
        assert!(raised_cap.overdue_scale() > raised_cap.other_terms_spread());
        // A configured B below the spread, or not finite, is raised above it.
        for configured in [0.0, 10.0, f64::NAN, f64::INFINITY] {
            let weak = PolicyWeights {
                w_overdue: configured,
                ..weights
            };
            assert!(weak.overdue_scale().is_finite());
            assert!(weak.overdue_scale() > weak.other_terms_spread());
        }
        // The measured spread of the real terms stays under B: the worst
        // admitted account (lowest headroom, one session below the cap, no
        // pressure) against the best (full headroom, idle, a fresh window and
        // the rotation hint) differ by less than B.
        let at_reset = overdue_boost(&a, &weights, now() + Duration::hours(3));
        let worst = {
            let mut loaded = ews_account(
                "worst",
                Some(Duration::hours(3)),
                60,
                (weights.admission_min_headroom * 100.0) as u8,
            );
            loaded.concurrent_sessions = weights.max_concurrent_per_account - 1;
            loaded
        };
        let best = ews_account(
            "best",
            Some(Duration::seconds(i64::from(WEEK_SECONDS) - 60)),
            100,
            100,
        );
        let score = |candidate: &AccountCandidate, hint: Option<usize>, at: Duration| {
            score_account(candidate, &weights, now() + at, hint, 0).expect("a candidate")
        };
        let worst_score = score(&worst, None, Duration::hours(3));
        let best_score = score(&best, Some(0), Duration::zero());
        assert!(
            worst_score > best_score,
            "the boosted account at the worst admitted headroom ({worst_score}) must still \
             outrank the best unboosted one ({best_score}); boost at the reset {at_reset}"
        );

        // ---- the ranking: the earlier reset wins whatever the rest says ----
        for preferred in 0..2 {
            assert_eq!(
                pick_one(&[b.clone(), a.clone()], preferred).as_deref(),
                Some("acct-a")
            );
            assert_eq!(
                pick_one(&[a.clone(), b.clone()], preferred).as_deref(),
                Some("acct-a")
            );
        }
        // ... even when it carries the higher 5-hour risk (30 % headroom
        // against full headroom), because admission accepts it.
        let a_tight = ews_account("acct-a", Some(Duration::hours(3)), 60, 30);
        let b_roomy = ews_account("acct-b", Some(Duration::hours(40)), 90, 100);
        assert_eq!(pick_one(&[b_roomy, a_tight], 0).as_deref(), Some("acct-a"));

        // ---- SEL-T-517: the boost never adds a candidate ----
        let held_until = |name: &str, hours: i64| {
            al52_candidate(
                name,
                Some(percent_only(100, 18_000, now() + Duration::hours(hours))),
                Some(percent_only(40, WEEK_SECONDS, now() + Duration::hours(3))),
                Some(Present),
                0,
            )
        };
        let a_held = held_until("acct-a", 4);
        assert!(a_held.limits.limited_until(now()).is_some());
        assert!(overdue_boost(&a_held, &weights, now()) > boost_at(&b, Duration::zero()));
        for preferred in 0..2 {
            assert_eq!(
                pick_one(&[a_held.clone(), b.clone()], preferred).as_deref(),
                Some("acct-b")
            );
            assert_eq!(
                pick_one(&[b.clone(), a_held.clone()], preferred).as_deref(),
                Some("acct-b")
            );
        }
        // Every candidate held: the limit that lifts first ranks highest,
        // the boost does not reorder them.
        let b_held = held_until("acct-b", 1);
        assert_eq!(
            pick_one(&[a_held.clone(), b_held.clone()], 0).as_deref(),
            Some("acct-b")
        );
        assert_eq!(
            pick_one(&[b_held.clone(), a_held], 0).as_deref(),
            Some("acct-b")
        );
        // A boosted account at the cap is no candidate, so it does not count
        // as the free account that would drop the held ones: the held
        // `acct-b` is still chosen. Letting the boost past the stage-1 cap
        // check alone (MUT-89) makes `acct-a` that free account, so `acct-b`
        // is dropped and nothing is chosen.
        let mut a_at_cap_free = acct_a();
        a_at_cap_free.concurrent_sessions = weights.max_concurrent_per_account;
        assert!(a_at_cap_free.limits.limited_until(now()).is_none());
        assert!(overdue_boost(&a_at_cap_free, &weights, now()) > 0.0);
        for preferred in 0..2 {
            assert_eq!(
                pick_one(&[a_at_cap_free.clone(), b_held.clone()], preferred).as_deref(),
                Some("acct-b")
            );
        }
        // The hard exclusions come first: at the cap, inactive, in back-off,
        // credential expired. Each is a boosted candidate that is not chosen
        // and not added.
        let mut at_cap = acct_a();
        at_cap.concurrent_sessions = weights.max_concurrent_per_account;
        let mut inactive = acct_a();
        inactive.account.status = AccountStatus::Inactive;
        let mut backing_off = acct_a();
        backing_off.account.telemetry.next_verify_after = Some(now() + Duration::seconds(60));
        let mut expired = acct_a();
        expired.account.telemetry.expires_at = Some(now() - Duration::seconds(1));
        for refused in [at_cap, inactive, backing_off, expired] {
            assert_eq!(score_account(&refused, &weights, now(), None, 0), None);
            assert!(overdue_boost(&refused, &weights, now()) > 0.0);
            let candidates = [refused, b.clone()];
            let assignments = select_assignments(
                &candidates,
                3,
                &weights,
                &RotationState::new(),
                &AgentSoftware::Claude,
                now(),
            );
            // `acct-b` takes every slot the cap leaves it, and nothing else
            // appears.
            assert_eq!(
                assignments.len(),
                weights.max_concurrent_per_account as usize
            );
            assert!(assignments.iter().all(|assignment| assignment.account_name == "acct-b"));
        }

        // ---- SEL-T-521: neutral without a reading ----
        assert_eq!(boost_at(&c, Duration::zero()), 0.0);
        assert_eq!(
            score_account(&c, &weights, now(), None, 0),
            score_account(
                &ews_account("acct-c", None, 0, 80),
                &weights,
                now(),
                None,
                0
            )
        );
        for preferred in 0..2 {
            // `acct-c` is not taken as the earliest reset: `acct-b`, with a
            // real boost, wins, and `acct-c` is still a candidate when it is
            // alone.
            assert_eq!(
                pick_one(&[c.clone(), b.clone()], preferred).as_deref(),
                Some("acct-b")
            );
            assert_eq!(
                pick_one(&[b.clone(), c.clone()], preferred).as_deref(),
                Some("acct-b")
            );
        }
        assert_eq!(
            pick_one(std::slice::from_ref(&c), 0).as_deref(),
            Some("acct-c")
        );
        // A reading without a reset time or a window length is no reading.
        let half = |reading: RateLimitInfo| {
            let account = active_account("half");
            let source = InMemoryLimitSnapshots::new().with_window(
                account.agent,
                "half",
                WindowKind::Weekly,
                reading,
            );
            AccountCandidate {
                limits: source.account_limits(&account),
                account,
                concurrent_sessions: 0,
                overdue_target_seconds: None,
            }
        };
        let no_reset = RateLimitInfo {
            reset_at: None,
            ..percent_only(40, WEEK_SECONDS, now())
        };
        let no_length = RateLimitInfo {
            window_seconds: None,
            ..percent_only(40, WEEK_SECONDS, now() + Duration::hours(3))
        };
        assert_eq!(boost_at(&half(no_reset), Duration::zero()), 0.0);
        assert_eq!(boost_at(&half(no_length), Duration::zero()), 0.0);

        // `acct-d` has no 5-hour limit: it is a candidate (not refused), has
        // no 5-hour term (no window invented, though its superseded row reads
        // 95 % and it is loaded), and is ordered by its weekly reset.
        assert!(score_account(&d, &weights, now(), None, 0).is_some());
        assert_eq!(five_hour_risk_score(&d, &weights), 0.0);
        let mut d_loaded = acct_d();
        d_loaded.concurrent_sessions = 1;
        assert_eq!(five_hour_risk_score(&d_loaded, &weights), 0.0);
        assert!(boost_at(&d, Duration::zero()) > boost_at(&b, Duration::zero()));
        assert!(boost_at(&d, Duration::zero()) < boost_at(&a, Duration::zero()));
        for preferred in 0..2 {
            assert_eq!(
                pick_one(&[b.clone(), d.clone()], preferred).as_deref(),
                Some("acct-d")
            );
            assert_eq!(
                pick_one(&[d.clone(), a.clone()], preferred).as_deref(),
                Some("acct-a")
            );
            assert_eq!(
                pick_one(&[a.clone(), d.clone(), b.clone()], preferred).as_deref(),
                Some("acct-a")
            );
        }
        // The shipped no-telemetry cap still applies to it.
        let mut d_at_cap = acct_d();
        d_at_cap.concurrent_sessions = weights.max_concurrent_per_account;
        assert_eq!(score_account(&d_at_cap, &weights, now(), None, 0), None);
    }

    /// SEL-T-519 (`MAS-AREQ7`, `SEL-P-L22`) at the library: the load-fallback
    /// order is limited last, fewest live sessions, preference tier, earliest
    /// weekly reset, then name, and each entry names the key that put it
    /// ahead of the next. The reset is a tie-break only, an account with no
    /// reading or no unspent quota has no reset that counts, and the result
    /// is a permutation of the input (`MAS-INV28`). Pure functions over real
    /// candidates, no mocks.
    #[test]
    fn test_rank_load_fallback_orders_by_limited_load_tier_reset_then_name() {
        use LoadFallbackDecider::*;
        let weights = PolicyWeights::default();
        let named = |name: &str, reset_h: Option<i64>, left: u8, load: u32| {
            let mut c = ews_account(name, reset_h.map(Duration::hours), left, 80);
            c.concurrent_sessions = load;
            c
        };
        let rank = |cands: &[AccountCandidate], limited: &[bool], tiers: &[usize]| {
            rank_load_fallback(cands, limited, tiers, &weights)
                .into_iter()
                .map(|(i, d)| (cands[i].account.name.clone(), d))
                .collect::<Vec<_>>()
        };
        let order = |ranked: &[(String, LoadFallbackDecider)]| {
            ranked.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>()
        };

        // Reset before name, whatever the names.
        let cands = [
            named("a", Some(90), 50, 1),
            named("b", Some(3), 50, 1),
            named("c", Some(40), 50, 1),
        ];
        let ranked = rank(&cands, &[], &[]);
        assert_eq!(order(&ranked), ["b", "c", "a"]);
        assert_eq!(ranked[0].1, WeeklyReset);

        // Name only when the resets tie (or none counts).
        let cands = [named("y", Some(5), 50, 1), named("x", Some(5), 50, 1)];
        assert_eq!(order(&rank(&cands, &[], &[])), ["x", "y"]);
        assert_eq!(rank(&cands, &[], &[])[0].1, Name);

        // Tier outranks the reset; load outranks the tier; limited is last.
        let cands = [named("a", Some(3), 50, 1), named("b", Some(40), 50, 1)];
        let ranked = rank(&cands, &[], &[1, 0]);
        assert_eq!(
            (order(&ranked), ranked[0].1),
            (vec!["b".to_string(), "a".to_string()], Tier)
        );
        let cands = [named("a", Some(3), 50, 2), named("b", Some(40), 50, 1)];
        let ranked = rank(&cands, &[], &[0, 1]);
        assert_eq!(
            (order(&ranked), ranked[0].1),
            (vec!["b".to_string(), "a".to_string()], Load)
        );
        let cands = [named("a", Some(3), 50, 0), named("b", Some(40), 50, 5)];
        let ranked = rank(&cands, &[true, false], &[]);
        assert_eq!(
            (order(&ranked), ranked[0].1),
            (vec!["b".to_string(), "a".to_string()], Limited)
        );

        // No reading, or under the unspent floor: no counted reset, ranks after.
        let cands = [
            named("a", None, 0, 1),
            named("b", Some(2), 1, 1),
            named("c", Some(60), 50, 1),
        ];
        assert_eq!(order(&rank(&cands, &[], &[])), ["c", "a", "b"]);

        // Permutation, and a single candidate has no deciding key.
        assert_eq!(rank(&cands[..1], &[], &[]), vec![("a".to_string(), Sole)]);
        assert!(rank_load_fallback(&[], &[], &[], &weights).is_empty());
    }
}
