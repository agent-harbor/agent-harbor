// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EWS6: the simulator property runs of `SEL-P-S31` (the expiry preference
//! only reorders) and `SEL-P-L22` (spill in reset order) of
//! `specs/Account-Selection-Test-Strategy.md` § Expiry-weighted ordering
//! (`MAS-INV28`, `MAS-INV4`, `MAS-INV10`; SEL-T-515 to SEL-T-519 and SEL-T-521
//! at the simulation layer).
//!
//! # How it runs
//!
//! Each case is one seed. The seed draws a synthetic trace
//! (`ah_credentials::selection_sim::generate_trace`: 3 to 8 accounts over 3
//! days at a 5-minute step, weekly resets spread over the week, some accounts
//! without a weekly reading, without a 5-hour limit, not active, backed off or
//! joining late, tiers 0 and 1, Poisson arrivals) and the policy settings (`N`
//! in 1 to 3 days, `τ` in 0.5 to 2 days, a configured `B` from far below the
//! other terms' spread to far above it, a cap of 1 to 3, fresh or lagging
//! telemetry). The closed-loop simulator runs the trace through the production
//! selection library and an observer checks every decision. A failure names
//! its seed; `AH_EWS_SIM_SEED=<seed>` replays that one case bit for bit and
//! `AH_EWS_SIM_CASES=<n>` changes the number of cases (default 64).
//!
//! # Test doubles
//!
//! None. The traces are generated, the selection is the production library
//! (`score_account`, `overdue_boost`, `select_assignments`,
//! `select_assignments_with_tiers`, `rank_load_fallback`, composed by
//! `selection_sim::place` the way the proxy host composes steps 4 and 5), and
//! the oracles below are independent re-statements of the spec's rules
//! (the boost formula of `#mas-expiry`, the load-fallback order of step 5),
//! not calls into the code under test.
//!
//! # What the properties check, and what they cannot
//!
//! `SEL-P-S31` is checked as stated. `SEL-P-L22` says a binding goes to the
//! admitted candidate with the earliest weekly reset among those with a boost
//! "in every trace". The design guarantees that only where the boost
//! difference exceeds the other score terms between the two candidates: just
//! past the target the boost is small (it is exponential from 0) and
//! `weekly_pressure`, `new_window_bonus` or `five_hour_risk` can decide. So
//! the run asserts the parts the design guarantees (the boost is ordered by
//! the reset, the earliest reset wins wherever its boost dominates, spill
//! skips refused candidates, the fallback order is tier, reset, name, and
//! with no boost the decision is the boost-neutral one) and reports how often
//! the literal statement held. The milestone file records the gap
//! (EWS6 Notes).

use std::fmt::Write as _;
use std::path::PathBuf;

use ah_credentials::selection_sim::{
    DecisionView, GeneratorConfig, Placement, PlacementKind, SimConfig, SimObserver, SplitMix64,
    Telemetry, generate_trace, place, simulate,
};
use ah_credentials::{
    AccountCandidate, AccountStatus, PolicyWeights, overdue_boost, score_account,
    select_assignments,
};
use chrono::{DateTime, Utc};

const DAY: f64 = 86_400.0;
const DEFAULT_CASES: u64 = 64;
/// Relative tolerance of a floating comparison with the reference boost. The
/// library works in whole milliseconds and this oracle in seconds; the
/// exponential turns a millisecond into up to `1e-3 / τ` relative (about
/// `2e-8` at the shortest `τ`), so the comparison allows `1e-6`.
const TOLERANCE: f64 = 1e-6;

fn log_path(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{name}-{}-{nanos}.log", std::process::id()))
}

/// The seeds to run: `AH_EWS_SIM_SEED` alone, else `0..AH_EWS_SIM_CASES`.
fn seeds() -> Vec<u64> {
    if let Some(seed) = std::env::var("AH_EWS_SIM_SEED").ok().and_then(|v| v.parse().ok()) {
        return vec![seed];
    }
    let cases = std::env::var("AH_EWS_SIM_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_CASES);
    (0..cases).collect()
}

/// The policy settings and telemetry of one case.
fn case_config(seed: u64) -> SimConfig {
    let mut draw = SplitMix64::stream(seed, "policy");
    let configured_b = [1.0, 100.0, 2_500.0, 1.0e5, f64::INFINITY][draw.below(5) as usize];
    let weights = PolicyWeights {
        overdue_target_seconds: draw.uniform(1.0, 3.0) * DAY,
        overdue_tau_seconds: draw.uniform(0.5, 2.0) * DAY,
        w_overdue: configured_b,
        max_concurrent_per_account: 1 + draw.below(3) as u32,
        ..PolicyWeights::default()
    };
    let telemetry = if draw.chance(0.5) {
        Telemetry::UntilUsed
    } else {
        Telemetry::Fresh
    };
    SimConfig {
        telemetry,
        ..SimConfig::new(weights)
    }
}

fn generator() -> GeneratorConfig {
    GeneratorConfig {
        max_tier: 1,
        ..GeneratorConfig::default()
    }
}

fn neutral(weights: &PolicyWeights) -> PolicyWeights {
    PolicyWeights {
        overdue_target_seconds: f64::INFINITY,
        ..*weights
    }
}

// ---------------------------------------------------------------------------
// Independent oracles (the spec's rules, re-stated)
// ---------------------------------------------------------------------------

/// The combined spread of the other score terms `B` must exceed
/// (`specs/Credentials-Management.md#mas-expiry`, "Dominant, finite and
/// bounded"; SEL-T-523): `weekly_pressure` spans 7 × `w_pressure` (its log
/// clamp is [-2, 5]), `new_window_bonus` `w_fresh`, `five_hour_risk` at the
/// lowest admitted headroom with a cap's worth of sessions, and the rotation
/// jitter.
fn reference_spread(w: &PolicyWeights) -> f64 {
    let headroom = w.admission_min_headroom.max(1e-6);
    7.0 * w.w_pressure
        + w.w_fresh
        + w.w_risk * f64::from(w.max_concurrent_per_account.max(1)) / (headroom * headroom)
        + w.w_rotation
}

/// `B`: the configured scale, raised above the spread, finite.
fn reference_scale(w: &PolicyWeights) -> f64 {
    let floor = reference_spread(w) + 1.0;
    if w.w_overdue.is_finite() {
        w.w_overdue.max(floor)
    } else {
        floor
    }
}

/// Why the boost of `c` is neutral, if it is: no weekly reading, below the
/// floor, or before the target (`MAS-INV28`, `MAS-INV4`).
fn neutral_reason(
    c: &AccountCandidate,
    w: &PolicyWeights,
    now: DateTime<Utc>,
) -> Option<&'static str> {
    let Some(weekly) = c.limits.weekly.as_ref() else {
        return Some("no weekly reading");
    };
    let (Some(percent), Some(reset), Some(window)) =
        (weekly.usage_percent, weekly.reset_at, weekly.window_seconds)
    else {
        return Some("no weekly reading");
    };
    if 1.0 - f64::from(percent) / 100.0 < w.overdue_floor_fraction {
        return Some("below the floor");
    }
    let start = reset.timestamp_millis() as f64 / 1000.0 - f64::from(window);
    let elapsed = now.timestamp_millis() as f64 / 1000.0 - start;
    // Not past the target (an infinite target never arrives).
    if elapsed.partial_cmp(&w.overdue_target_seconds) != Some(std::cmp::Ordering::Greater) {
        return Some("before the target");
    }
    None
}

/// The boost as the spec writes it: `B (exp(o/τ) - 1) / (exp(O/τ) - 1)`, `o`
/// the time past the target capped at the reset, `O` the time from the target
/// to the reset (SEL-T-516).
fn reference_boost(c: &AccountCandidate, w: &PolicyWeights, now: DateTime<Utc>) -> f64 {
    if neutral_reason(c, w, now).is_some() {
        return 0.0;
    }
    let weekly = c.limits.weekly.as_ref().expect("a reading");
    let window = f64::from(weekly.window_seconds.expect("a window"));
    let reset = weekly.reset_at.expect("a reset").timestamp_millis() as f64 / 1000.0;
    let (target, tau) = (w.overdue_target_seconds, w.overdue_tau_seconds);
    let span = window - target;
    if span <= 0.0 || tau <= 0.0 {
        return 0.0;
    }
    let past = now.timestamp_millis() as f64 / 1000.0 - (reset - window) - target;
    let (x, y) = (past.min(span) / tau, span / tau);
    let ratio = if y > 600.0 {
        (x - y).exp()
    } else {
        x.exp_m1() / y.exp_m1()
    };
    reference_scale(w) * ratio
}

fn reset_seconds(c: &AccountCandidate) -> Option<f64> {
    c.limits
        .weekly
        .as_ref()
        .and_then(|weekly| weekly.reset_at)
        .map(|reset| reset.timestamp_millis() as f64 / 1000.0)
}

/// The reset the load fallback counts: the weekly reset while the account
/// holds unspent quota at or above the floor (an unknown share counts).
fn counted_reset(c: &AccountCandidate, w: &PolicyWeights) -> Option<f64> {
    let weekly = c.limits.weekly.as_ref()?;
    let reset = weekly.reset_at?.timestamp_millis() as f64 / 1000.0;
    match weekly.usage_percent {
        Some(percent) if 1.0 - f64::from(percent) / 100.0 < w.overdue_floor_fraction => None,
        _ => Some(reset),
    }
}

/// Step 5's order (`specs/Credentials-Management.md#mas-expiry`, "Where no
/// boost applies"; `specs/Remote-LLM-Proxy-Account-Selection.md` step 5):
/// free before held, least loaded, tier, earliest counted reset (none last),
/// name. The first an alternates-only switch may take.
fn reference_fallback(view: &DecisionView<'_>) -> Option<usize> {
    let mut eligible = view.eligible();
    let key = |i: &usize| {
        let c = &view.candidates[*i];
        (
            view.limited[*i],
            c.concurrent_sessions,
            view.tiers[*i],
            counted_reset(c, view.weights).map_or((1, 0), |r| (0, (r * 1000.0) as i64)),
            c.account.name.clone(),
        )
    };
    eligible.sort_by_key(key);
    eligible.into_iter().find(|i| !(view.alternates_only() && view.limited[*i]))
}

fn passes_hard_exclusions(
    c: &AccountCandidate,
    w: &PolicyWeights,
    now: DateTime<Utc>,
    i: usize,
) -> bool {
    score_account(c, &neutral(w), now, None, i).is_some()
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= TOLERANCE * a.abs().max(b.abs()).max(1.0)
}

fn describe(view: &DecisionView<'_>, placement: Option<&Placement>) -> String {
    let mut text = format!(
        "at {} ({:?}, exclude {:?}), placement {:?}\n",
        view.now, view.purpose, view.exclude, placement
    );
    for (i, c) in view.candidates.iter().enumerate() {
        let _ = writeln!(
            text,
            "  [{i}] {} {:?} tier {} limited {} live {} weekly {:?} 5h {:?} backoff {:?} boost {:.4} ref {:.4}",
            c.account.name,
            c.account.status,
            view.tiers[i],
            view.limited[i],
            c.concurrent_sessions,
            c.limits.weekly.as_ref().map(|w| (w.usage_percent, w.reset_at)),
            c.limits.rolling_5h.as_ref().map(|w| (w.usage_percent, w.reset_at)),
            c.account.telemetry.next_verify_after,
            overdue_boost(c, view.weights, view.now),
            reference_boost(c, view.weights, view.now),
        );
    }
    text
}

/// Collects the violations of one case and the counts that show the checks
/// were exercised.
#[derive(Default)]
struct Checks {
    violations: Vec<String>,
    decisions: u64,
    scored: u64,
    fallback: u64,
    boost_applied: u64,
    neutral_compared: u64,
    stale_readings: u64,
    low_configured_b: u64,
    dominance_checked: u64,
    monotone_pairs: u64,
    literal_l22_counted: u64,
    literal_l22_held: u64,
    first_literal_l22_miss: Option<String>,
    local_checked: u64,
    neutral_candidates: u64,
    held_with_boost: u64,
}

impl Checks {
    fn fail(&mut self, rule: &str, view: &DecisionView<'_>, placement: Option<&Placement>) {
        if self.violations.len() < 3 {
            self.violations.push(format!("{rule}\n{}", describe(view, placement)));
        }
    }

    fn merge(&mut self, other: &Checks) {
        self.decisions += other.decisions;
        self.scored += other.scored;
        self.fallback += other.fallback;
        self.boost_applied += other.boost_applied;
        self.neutral_compared += other.neutral_compared;
        self.stale_readings += other.stale_readings;
        self.low_configured_b += other.low_configured_b;
        self.dominance_checked += other.dominance_checked;
        self.monotone_pairs += other.monotone_pairs;
        self.literal_l22_counted += other.literal_l22_counted;
        self.literal_l22_held += other.literal_l22_held;
        self.local_checked += other.local_checked;
        self.neutral_candidates += other.neutral_candidates;
        self.held_with_boost += other.held_with_boost;
        if self.first_literal_l22_miss.is_none() {
            self.first_literal_l22_miss.clone_from(&other.first_literal_l22_miss);
        }
    }

    fn summary(&self) -> String {
        format!(
            "decisions {} (scored {}, fallback {}), a boost applied in {}, compared with the boost-neutral \
             decision {}, neutral candidates {}, stale readings {}, decisions with a configured B below the \
             spread {}, held candidates with a boost {}, dominance checks {}, monotone pairs {}, local-site checks {}, \
             literal L22 held {}/{}",
            self.decisions,
            self.scored,
            self.fallback,
            self.boost_applied,
            self.neutral_compared,
            self.neutral_candidates,
            self.stale_readings,
            self.low_configured_b,
            self.held_with_boost,
            self.dominance_checked,
            self.monotone_pairs,
            self.local_checked,
            self.literal_l22_held,
            self.literal_l22_counted,
        )
    }
}

/// `SEL-P-S31` at one decision.
struct S31(Checks);

impl SimObserver for S31 {
    fn on_decision(&mut self, view: &DecisionView<'_>, placement: Option<&Placement>) {
        let checks = &mut self.0;
        checks.decisions += 1;
        let (w, now) = (view.weights, view.now);
        let neutral_w = neutral(w);
        let eligible = view.eligible();
        let pool = view.scored_pool();

        // B is finite and above the other terms' spread, whatever is configured.
        let scale = w.overdue_scale();
        if !(scale.is_finite() && scale > reference_spread(w)) {
            checks.fail(
                "B is not finite or not above the other terms' spread",
                view,
                placement,
            );
        }
        if w.w_overdue <= reference_spread(w) {
            checks.low_configured_b += 1;
        }

        for i in &eligible {
            let c = &view.candidates[*i];
            let boost = overdue_boost(c, w, now);
            // Bounded by B, never negative, finite (MAS-INV10).
            if !(boost.is_finite()
                && boost >= 0.0
                && boost <= reference_scale(w) * (1.0 + TOLERANCE))
            {
                checks.fail("the boost is not in [0, B]", view, placement);
            }
            // The boost as specified (SEL-T-516).
            if !close(boost, reference_boost(c, w, now)) {
                checks.fail(
                    "the boost is not B (exp(o/τ) - 1) / (exp(O/τ) - 1)",
                    view,
                    placement,
                );
            }
            // Neutral with no weekly reading, before the target, below the floor.
            if neutral_reason(c, w, now).is_some() {
                checks.neutral_candidates += 1;
                if boost != 0.0 {
                    checks.fail("the boost is not neutral", view, placement);
                }
            }
            if reset_seconds(c).is_some_and(|reset| reset <= now.timestamp_millis() as f64 / 1000.0)
            {
                checks.stale_readings += 1;
            }
            if view.limited[*i] && boost > 0.0 {
                checks.held_with_boost += 1;
            }
            // The candidate set after the boost is the set after the hard
            // exclusions: the boost adds none and removes none.
            let with = score_account(c, w, now, None, *i).is_some();
            let without = score_account(c, &neutral_w, now, None, *i).is_some();
            if with != without {
                checks.fail("the boost changed the candidate set", view, placement);
            }
        }

        if let Some(p) = placement {
            match p.kind {
                PlacementKind::Scored => checks.scored += 1,
                PlacementKind::LoadFallback(_) => checks.fallback += 1,
                // These runs have no admission stage, so nothing overrides it.
                PlacementKind::FiveHourOverride => {
                    checks.fail("an override without the admission stage", view, placement)
                }
            }
            if !eligible.contains(&p.account) {
                checks.fail("bound an account that is not eligible", view, placement);
            }
            let c = &view.candidates[p.account];
            if c.account.status != AccountStatus::Active {
                checks.fail("bound an account that is not active", view, placement);
            }
            if p.kind == PlacementKind::Scored
                && (!pool.contains(&p.account) || !passes_hard_exclusions(c, w, now, p.account))
            {
                checks.fail(
                    "the scored selection bound a refused account",
                    view,
                    placement,
                );
            }
            // A held account is never bound while a free one exists, and a
            // switch never moves to one.
            let any_free = eligible.iter().any(|i| !view.limited[*i]);
            if view.limited[p.account] && (any_free || view.alternates_only()) {
                checks.fail("bound a held account (a refusal lifted)", view, placement);
            }
        }

        // With every candidate neutral the decision is the boost-neutral one.
        let any_boost = pool.iter().any(|i| reference_boost(&view.candidates[*i], w, now) > 0.0);
        if any_boost {
            checks.boost_applied += 1;
        } else {
            checks.neutral_compared += 1;
            let neutral_view = DecisionView {
                weights: &neutral_w,
                ..*view
            };
            if place(&neutral_view).as_ref() != placement {
                checks.fail(
                    "no boost applies but the decision differs from the boost-neutral one",
                    view,
                    placement,
                );
            }
        }

        // The local launcher's entry point never binds a held account while a
        // scoreable free one exists, however large its boost.
        let local: Vec<AccountCandidate> =
            eligible.iter().map(|i| view.candidates[*i].clone()).collect();
        let free_scoreable = eligible
            .iter()
            .any(|i| !view.limited[*i] && passes_hard_exclusions(&view.candidates[*i], w, now, *i));
        if free_scoreable {
            checks.local_checked += 1;
            if let Some(pick) =
                select_assignments(&local, 1, w, view.rotation, view.agent, now).first()
            {
                let position = local
                    .iter()
                    .position(|c| c.account.name == pick.account_name)
                    .expect("a candidate");
                let index = eligible[position];
                if view.limited[index]
                    || !passes_hard_exclusions(&view.candidates[index], w, now, index)
                {
                    checks.fail(
                        "the local entry point bound a refused account",
                        view,
                        placement,
                    );
                }
            } else {
                checks.fail(
                    "the local entry point bound nothing although a candidate is free",
                    view,
                    placement,
                );
            }
        }
    }
}

/// `SEL-P-L22` at one decision.
struct L22(Checks);

impl SimObserver for L22 {
    fn on_decision(&mut self, view: &DecisionView<'_>, placement: Option<&Placement>) {
        let checks = &mut self.0;
        checks.decisions += 1;
        let (w, now) = (view.weights, view.now);
        let neutral_w = neutral(w);
        let pool = view.scored_pool();
        let pool_candidates: Vec<&AccountCandidate> =
            pool.iter().map(|i| &view.candidates[*i]).collect();
        let preferred = Some(view.rotation.peek_next_index(view.agent, pool.len()));
        // The admitted pool (positions into `pool`) and its best tier: a
        // configured tier ranks above the boost.
        let admitted: Vec<usize> = (0..pool.len())
            .filter(|j| passes_hard_exclusions(pool_candidates[*j], w, now, *j))
            .collect();
        let Some(placement) = placement else {
            // An eligible account the decision may take: any, or a free one
            // for a runtime switch.
            if view.eligible().iter().any(|i| !view.alternates_only() || !view.limited[*i]) {
                checks.fail("no account bound although one is eligible", view, None);
            }
            return;
        };

        match placement.kind {
            // These runs have no admission stage, so nothing overrides it.
            PlacementKind::FiveHourOverride => {
                checks.fail(
                    "an override without the admission stage",
                    view,
                    Some(placement),
                );
            }
            PlacementKind::LoadFallback(_) => {
                checks.fallback += 1;
                // The fallback binds only when the scored selection has no
                // candidate.
                if !admitted.is_empty() {
                    checks.fail(
                        "the load fallback bound although a scored candidate exists",
                        view,
                        Some(placement),
                    );
                }
                if reference_fallback(view) != Some(placement.account) {
                    checks.fail(
                        "the load fallback is not least loaded, then tier, then earliest reset, then name",
                        view,
                        Some(placement),
                    );
                }
            }
            PlacementKind::Scored => {
                checks.scored += 1;
                let best_tier = admitted.iter().map(|j| view.tiers[pool[*j]]).min();
                let group: Vec<usize> = admitted
                    .iter()
                    .copied()
                    .filter(|j| Some(view.tiers[pool[*j]]) == best_tier)
                    .collect();
                let reference: Vec<f64> =
                    group.iter().map(|j| reference_boost(pool_candidates[*j], w, now)).collect();
                // Earlier reset, larger boost (one window length, one N).
                let mut boosted: Vec<(f64, f64)> = group
                    .iter()
                    .zip(&reference)
                    .filter(|(_, r)| **r > 0.0)
                    .filter_map(|(j, _)| {
                        let c = pool_candidates[*j];
                        Some((reset_seconds(c)?, overdue_boost(c, w, now)))
                    })
                    .collect();
                boosted.sort_by(|a, b| a.0.total_cmp(&b.0));
                for pair in boosted.windows(2) {
                    checks.monotone_pairs += 1;
                    if pair[1].1 > pair[0].1 * (1.0 + TOLERANCE) + TOLERANCE {
                        checks.fail("a later reset has the larger boost", view, Some(placement));
                    }
                }
                let Some(earliest) = boosted.first().map(|(reset, _)| *reset) else {
                    return;
                };
                checks.boost_applied += 1;
                let leaders: Vec<usize> = group
                    .iter()
                    .zip(&reference)
                    .filter(|(j, r)| {
                        **r > 0.0 && reset_seconds(pool_candidates[**j]) == Some(earliest)
                    })
                    .map(|(j, _)| pool[*j])
                    .collect();
                checks.literal_l22_counted += 1;
                if leaders.contains(&placement.account) {
                    checks.literal_l22_held += 1;
                } else if checks.first_literal_l22_miss.is_none() {
                    checks.first_literal_l22_miss = Some(describe(view, Some(placement)));
                }
                // Where the earliest reset's boost exceeds every other
                // candidate's total by more than the other terms between
                // them, the earliest reset is bound.
                let total = |j: usize, r: f64| {
                    score_account(pool_candidates[j], &neutral_w, now, preferred, j)
                        .unwrap_or(f64::NEG_INFINITY)
                        + r
                };
                let leader_best = group
                    .iter()
                    .zip(&reference)
                    .filter(|(j, _)| leaders.contains(&pool[**j]))
                    .map(|(j, r)| total(*j, *r))
                    .fold(f64::NEG_INFINITY, f64::max);
                let others_best = group
                    .iter()
                    .zip(&reference)
                    .filter(|(j, _)| !leaders.contains(&pool[**j]))
                    .map(|(j, r)| total(*j, *r))
                    .fold(f64::NEG_INFINITY, f64::max);
                if leader_best > others_best + 1e-6 * leader_best.abs().max(1.0) {
                    checks.dominance_checked += 1;
                    if !leaders.contains(&placement.account) {
                        checks.fail(
                            "the earliest reset dominates but another account is bound",
                            view,
                            Some(placement),
                        );
                    }
                }
            }
        }
    }
}

fn run_property<O: SimObserver>(
    name: &str,
    observer: impl Fn() -> O,
    checks_of: impl Fn(&O) -> &Checks,
) -> Checks {
    let log = log_path(name);
    let mut text = String::new();
    let mut total = Checks::default();
    let generator = generator();
    for seed in seeds() {
        let trace = generate_trace(seed, &generator);
        let config = case_config(seed);
        let mut case = observer();
        let outcome = simulate(&trace, &config, &mut case);
        let checks = checks_of(&case);
        let _ = writeln!(
            text,
            "seed {seed}: {} accounts, {} sessions, cap {}, N {:.2} d, tau {:.2} d, B {}, {:?}; {}; arrivals {} rebinds {}",
            trace.accounts.len(),
            trace.sessions.len(),
            config.weights.max_concurrent_per_account,
            config.weights.overdue_target_seconds / DAY,
            config.weights.overdue_tau_seconds / DAY,
            config.weights.w_overdue,
            config.telemetry,
            checks.summary(),
            outcome.arrivals,
            outcome.rebinds,
        );
        if !checks.violations.is_empty() {
            let _ = writeln!(
                text,
                "VIOLATIONS of seed {seed}:\n{}",
                checks.violations.join("\n")
            );
            std::fs::write(&log, &text).expect("write the log");
            panic!(
                "{name}: seed {seed} violates the property (replay it with AH_EWS_SIM_SEED={seed}):\n{}\nlog {}",
                checks.violations[0],
                log.display()
            );
        }
        total.merge(checks);
    }
    let _ = writeln!(text, "total: {}", total.summary());
    if let Some(miss) = &total.first_literal_l22_miss {
        let _ = writeln!(
            text,
            "first decision where the literal L22 did not hold:\n{miss}"
        );
    }
    std::fs::write(&log, &text).expect("write the log");
    total
}

/// `SEL-P-S31`: in every generated trace the boost only reorders — the
/// candidate set with the boost is the set after the hard exclusions, no
/// held, capped, backed-off or inactive account is bound by it, it is the
/// specified formula, finite, at most `B`, neutral with no weekly reading,
/// before the target and below the floor, and with no boost the decision is
/// the boost-neutral one (`MAS-INV28`, `MAS-INV4`, `MAS-INV10`; MUT-89,
/// MUT-92, MUT-93).
#[test]
fn test_sel_p_s31_the_expiry_preference_only_reorders() {
    let total = run_property("ews6-sel-p-s31", || S31(Checks::default()), |o| &o.0);
    // The checks were exercised, not vacuous (a single replayed seed is
    // exempt: it may be any case).
    if seeds().len() > 1 {
        assert!(
            total.decisions > 1_000,
            "too few decisions: {}",
            total.summary()
        );
        assert!(
            total.boost_applied > 100,
            "too few boosted decisions: {}",
            total.summary()
        );
        assert!(
            total.neutral_compared > 50,
            "too few neutral decisions: {}",
            total.summary()
        );
        assert!(
            total.neutral_candidates > 100,
            "too few neutral candidates: {}",
            total.summary()
        );
        assert!(
            total.stale_readings > 10,
            "too few stale readings: {}",
            total.summary()
        );
        assert!(
            total.low_configured_b > 100,
            "too few cases with a low configured B: {}",
            total.summary()
        );
        assert!(
            total.local_checked > 1_000,
            "too few local-site checks: {}",
            total.summary()
        );
        assert!(
            total.held_with_boost > 50,
            "too few held candidates with a boost: {}",
            total.summary()
        );
        assert!(
            total.fallback > 100,
            "too few load-fallback decisions: {}",
            total.summary()
        );
    }
}

/// `SEL-P-L22`: in every generated trace the boost is ordered by the weekly
/// reset, the earliest reset is bound wherever its boost dominates, a refused
/// candidate is skipped for the next, and the load fallback (only when no
/// scored candidate exists) is least loaded, then tier, then earliest reset,
/// then name (MUT-90, MUT-91). The local and proxy sites' agreement is
/// checked over the same traces in
/// `crates/llm-api-proxy/tests/remote_account_selection_expiry_sim.rs`.
#[test]
fn test_sel_p_l22_spill_in_reset_order() {
    let total = run_property("ews6-sel-p-l22", || L22(Checks::default()), |o| &o.0);
    if seeds().len() > 1 {
        assert!(
            total.scored > 1_000,
            "too few scored decisions: {}",
            total.summary()
        );
        assert!(
            total.fallback > 100,
            "too few load-fallback decisions: {}",
            total.summary()
        );
        assert!(
            total.dominance_checked > 500,
            "too few dominance checks: {}",
            total.summary()
        );
        assert!(
            total.monotone_pairs > 500,
            "too few monotone pairs: {}",
            total.summary()
        );
    }
}
