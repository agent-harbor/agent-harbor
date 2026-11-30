// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EWS6: experiment `X14` and SEL-T-522 (`expiry_backtest`) — the recorded
//! weekly series replayed through the closed-loop simulator with and without
//! the exponential overdue boost, against the measures of `MAS-AREQ7`
//! (`specs/Credentials-Management.md#mas-areq7`, § Expiry-weighted ordering,
//! `X14`; `specs/Account-Selection-Test-Strategy.md` SEL-T-522, `FM-23`).
//! EWS9: experiment `X15` and SEL-T-131 (`test_x15_weekly_admission_backtest`)
//! — the same replay with the weekly gate deciding the accounts that report
//! no 5-hour window, against the measures of `MAS-AREQ9`
//! (`#mas-areq9`, § Weekly-window admission).
//!
//! # Inputs and test doubles
//!
//! The recorded, sanitized EWS2 fixture of the proxy's `ah_llm_proxy_account_*`
//! gauges (2026-11-02 08:50 to 2026-11-14 09:00 UTC, found through
//! `ah_credentials::replay::recorded_fixture_path()`), read by the production
//! reader (`ah_credentials::replay`), and the in-repo simulator
//! (`ah_credentials::selection_sim`), which calls the production selection
//! library for every binding: with the admission stage
//! `select_assignments_admitted` then `rank_load_fallback` over what the gate
//! did not deny (the proxy host's `candidate_order_admitted`), without it
//! `select_assignments_with_tiers` then `rank_load_fallback`. Nothing else is
//! substituted: there is no mock, stub or fake. The
//! simulator is not a test double of the selector; it replaces the fleet and
//! the provider, which a backtest has to, because the recording shows what the
//! shipped policy did and "with the boost" is a counterfactual.
//!
//! # Modelling assumptions
//!
//! Stated in full on `Trace::from_recording` and `selection_sim`; in short:
//!
//! * The fleet is the recording's 29 Claude accounts, each in the fleet from
//!   its first to its last sample, all active, tier 0, no default account.
//! * Weekly resets are the recorded ones; the used share starts at each
//!   account's first recorded reading and is simulated from there.
//! * Demand is the recorded live-session gauge: each rise is an arrival, each
//!   fall ends the oldest sessions of that account (first in, first out); the
//!   arrival and departure times carry over, the accounts do not — every
//!   arrival is bound again by the simulated selection.
//! * Every live session of an account spends the same share of its weekly and
//!   5-hour windows per hour: the account's recorded positive increments over
//!   its recorded live session-hours (all recorded spending is attributed to
//!   proxy sessions; outside spending is folded in). The 5-hour window opens at
//!   the first spend and closes 5 hours later; an account with no 5-hour rate
//!   has no 5-hour limit modelled.
//! * A window at its limit holds the account until it resets (the proxy's
//!   limit book after a 429) and the runtime switch moves its sessions to an
//!   alternate when one exists; otherwise they stall.
//! * The fleet's configuration (the manager's decision of 2026-11-15, EWS8):
//!   `max-concurrent-per-account` 25 and the five-hour admission stage on
//!   (`MAS-AREQ2`, `#mas-admission`), as the proxy host runs it: the gate
//!   reads each account's simulated `rolling_5h` reading in percentage points
//!   (`C-hat` = 100, the operator's ruling of 2026-11-15), the live sessions
//!   at the rung-4 burn, the closed-state rows kept between openings and the
//!   simulated clock; 25 is the fail-safe while the gate decides, and the
//!   shipped cap of 2 applies while it is unavailable (a reading older than
//!   `telemetry-max-age`, 15 minutes). An account with no 5-hour window is
//!   gated on its weekly window by the weekly gate (`MAS-AREQ9`,
//!   `#mas-weekly-admission`; the library derives it, the `selection_sim`
//!   module documentation says how), at the same caps.
//! * The selector's readings follow the proxy host's cadence
//!   (`Telemetry::UntilUsed`): an account's readings refresh in a step after
//!   it served a session, and an idle account keeps its last one, which the
//!   recording shows (an idle account's `rolling_5h` gauge changed in 3 of
//!   25,583 steps). So an idle account is `Unavailable` to the gate (the
//!   shipped cap) once its reading is older than 15 minutes.
//! * Launch classes: the recording carries none, and an opening that does
//!   not state one is interactive (`LaunchClass`, the capture-session
//!   request's default), so an arrival nothing admits is placed by the
//!   `five_hour_override` on the lowest load. The grid also reports the other
//!   reading, every arrival scheduled (it waits `retry_after_ms` and asks
//!   again).
//! * The earlier configuration is kept in the grid for comparison: no
//!   admission stage, the per-account cap of 2 (the shipped default) with the
//!   load fallback when every account is at the cap, and fresh telemetry
//!   (the selector sees the simulated windows at every step); and the same
//!   with the cap lifted to 1,000.
//!
//! # Measures
//!
//! (a) Of the new-session bindings where two or more admitted candidates (not
//! held, not backed off, and not denied by the admission gate for that
//! opening: `MAS-AREQ7` counts the candidates for which admission passed)
//! hold at least 10% unspent weekly quota and their resets differ by at
//! least 6 hours, the share bound to the earliest reset. The share with the
//! denied candidates counted too is reported beside it.
//! The share with the bindings missed at the cap left out of the denominator
//! is reported too (report only; it asserts nothing).
//! (b) Of the baseline's 47 completed windows (observed at least a day,
//! EWS2), the windows the run ends with more than 5% unspent and never
//! limited: at most half the recording's 4, so at most 2 (the manager's
//! correction of 2026-11-16). The count is the measure (the manager's answer
//! of 2026-11-17). Reported beside it, not asserted: the unspent share summed
//! at the resets over the recorded 0.84 account-weeks, `FM-23`, and the
//! windows below 100% and never limited (7 in the recording). (c) Of the 5-hour
//! windows with at least one binding, the share in which the account reached
//! its 5-hour limit: within the bound of `MAS-AREQ2`, β = 2%. (d) Live
//! sessions per account-hour of accounts with unspent quota (under 98% used)
//! and under one day to the reset, over those with four to seven days left: at
//! least 2.
//!
//! The thresholds are the spec's and are not tuned here. A missed measure is
//! reported in the milestone file, where the operator decides
//! (`milestones/2026-11-14-Expiry-Weighted-Selection.milestones.org`, EWS6).
//!
//! # Where the verification test is
//!
//! The SEL-T-522 verification, `test_expiry_backtest_meets_the_areq7_measures`,
//! asserts the four thresholds for the shipped defaults of the boost in the
//! fleet's configuration (cap 25, admission on). It is red on this recording.
//! At the cap of 2 without admission the load fallback bound about 95% of the
//! arrivals, so the boost ordered almost none of them (EWS6 Notes of
//! 2026-11-15); in the fleet's configuration (a), (b) and (d) are still missed
//! and (c) is met (EWS6 Notes of 2026-11-16, which name the cause). A red test
//! on `agents` would fail every developer's package gate, and weakening it or
//! marking it `#[ignore]` would hide the miss. So it lives on the branch
//! `ews6-areq7-verification`, one commit on top of this file; its thresholds
//! are the operator's. Until it passes, the grid test asserts what this
//! recording shows whatever the thresholds: every run replays it, the
//! boost-neutral run reproduces the recorded load spread, the boost does not
//! worsen any measure at the cap of 2, and it moves bindings to the earliest
//! reset once the cap no longer decides.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use ah_credentials::admission::{DEFAULT_WEEKLY_RESERVE_FRACTION, WeeklyAdmissionConfig};
use ah_credentials::replay::{
    Baseline, BaselineDefinition, FIVE_HOUR_WINDOW, RECORDED_FIXTURE_ENV, RESET_TOLERANCE_SECONDS,
    Recording, compute_baseline, recorded_fixture_path,
};
use ah_credentials::selection_sim::{
    FiveHourModel, OrderingTally, RecordedTrace, RecordedTraceOptions, SimConfig, SimOutcome,
    Telemetry, Trace, WeeklyGateTally, simulate,
};
use ah_credentials::{LaunchClass, PolicyWeights};

const DAY: f64 = 86_400.0;
/// Measure (a): the share of counted bindings at the earliest reset.
const ORDERING_SHARE: f64 = 0.90;
/// Measure (b): at most this share of the baseline's count
/// ([`BASELINE_UNSPENT_NEVER_LIMITED`]). `FM-23`, the summed unspent share,
/// is reported against the same 0.5 and not asserted (the manager's answer
/// of 2026-11-17).
const UNSPENT_SHARE_OF_BASELINE: f64 = 0.5;
/// Measure (b), counted (`MAS-AREQ7`; the manager's correction of
/// 2026-11-16): the baseline's completed windows that ended with more than
/// [`UNSPENT_MARGIN`] unspent and were never limited. 4 of 47 on the EWS2
/// recording, so the measure allows at most 2. ("7 of 47", the figure the
/// baseline text also gives, counts every never-limited window below 100%,
/// three of which had only 4%, 3% and 1% unspent.)
const BASELINE_UNSPENT_NEVER_LIMITED: usize = 4;
/// The never-limited windows below 100%, all of them: reported beside it.
const BASELINE_BELOW_FULL_NEVER_LIMITED: usize = 7;
/// "More than 5% unspent".
const UNSPENT_MARGIN: f64 = 0.05;
/// Measure (c): `MAS-AREQ2`'s β.
const FIVE_HOUR_BOUND: f64 = 0.02;
/// Measure (d): the near-over-far load ratio.
const LOAD_RATIO: f64 = 2.0;

// Tolerances of the grid test. The simulator is deterministic, so these are
// not for flakiness: they are the spread between grid points that differ only
// in `N` and `τ` when the boost cannot act (the cap of 2 decides about 95% of
// the bindings), several times what the 2026-11-15 grid showed (0.002 in (a),
// 0.003 in (b), 0.007 in (d)).
/// The boost-neutral load ratio against the recorded one, relative.
const RECORDED_RATIO_TOLERANCE: f64 = 0.10;
/// At the shipped cap: how far (a) may fall below the boost-neutral run.
const CAPPED_SHARE_SPREAD: f64 = 0.01;
/// At the shipped cap: how far the unspent quota may rise above the
/// boost-neutral run's, relative.
const CAPPED_UNSPENT_SPREAD: f64 = 0.02;
/// At the shipped cap: how far (d) may fall below the boost-neutral run.
const CAPPED_RATIO_SPREAD: f64 = 0.05;
/// With the cap lifted: how much more of measure (a) the boost must reach
/// than the boost-neutral run (0.054 against 0.54 to 0.86 on 2026-11-15).
const UNCAPPED_ORDERING_GAIN: f64 = 0.30;

fn log_path(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{name}-{}-{nanos}.log", std::process::id()))
}

/// The recording, its trace and the baseline the measures compare with.
struct Backtest {
    trace: RecordedTrace,
    /// The baseline of the spec's 47 windows (observed at least a day).
    baseline: Baseline,
    /// The recorded load ratio under the simulator's (d) definition (under
    /// 98% used), for comparison.
    recorded_ratio_measure_definition: Option<f64>,
}

fn load_backtest() -> Backtest {
    let path = recorded_fixture_path();
    assert!(
        path.is_file(),
        "the recorded EWS2 fixture is missing at {}: set {RECORDED_FIXTURE_ENV} to the sanitized \
         fixture or commit it at that path",
        path.display()
    );
    let recording = Recording::open(&path).expect("the recorded fixture reads");
    let baseline = compute_baseline(
        &recording,
        &BaselineDefinition {
            min_observed_seconds: 86_400,
            ..BaselineDefinition::default()
        },
    );
    let recorded_ratio_measure_definition = compute_baseline(
        &recording,
        &BaselineDefinition {
            min_observed_seconds: 86_400,
            load_max_utilization: 0.98,
            ..BaselineDefinition::default()
        },
    )
    .load_ratio();
    // The counted baseline of measure (b) is the recording's own.
    let never_limited = |margin: f64| {
        baseline
            .completed
            .iter()
            .filter(|w| !w.limited && 1.0 - w.end_utilization > margin)
            .count()
    };
    assert_eq!(
        (never_limited(UNSPENT_MARGIN), never_limited(0.0)),
        (
            BASELINE_UNSPENT_NEVER_LIMITED,
            BASELINE_BELOW_FULL_NEVER_LIMITED
        ),
        "the recording's never-limited windows (over 5% unspent, below 100%)"
    );
    let trace = Trace::from_recording(&recording, &RecordedTraceOptions::default())
        .expect("a trace from the recording");
    Backtest {
        trace,
        baseline,
        recorded_ratio_measure_definition,
    }
}

/// One grid point's measures.
#[derive(Debug, Clone)]
struct Measures {
    label: String,
    outcome: SimOutcome,
    /// (a), and with the candidates the gate denied counted as admitted.
    ordering_share: Option<f64>,
    ordering_share_counting_denied: Option<f64>,
    /// (a) with the bindings missed at the cap (every earliest-reset
    /// candidate at its concurrency bound) left out of the denominator:
    /// report only, the reading the 2026-11-15 review noted.
    ordering_share_without_cap_blocked: Option<f64>,
    /// FM-23 (reported beside (b)): unspent account-weeks, and over the
    /// baseline.
    unspent: f64,
    fm23: f64,
    matched_windows: usize,
    /// (b) counted: of the baseline's completed windows, those the run ended
    /// with more than 5% unspent and never limited, and those it ended below
    /// 100% (a simulated window that reached 100% held its account: it was
    /// limited; the used share only grows within a window).
    unspent_never_limited: usize,
    below_full_never_limited: usize,
    /// The unspent share over the boost-neutral run's under the same cap
    /// (the simulator's own counterfactual baseline).
    vs_neutral: Option<f64>,
    /// (c)
    five_hour_rate: Option<f64>,
    /// (d), and under the baseline's definition.
    load_ratio: Option<f64>,
    load_ratio_baseline_definition: Option<f64>,
    seconds: f64,
}

impl Measures {
    fn meets(&self) -> [bool; 4] {
        [
            self.ordering_share.is_some_and(|share| share >= ORDERING_SHARE),
            // (b) is the count (the manager's correction of 2026-11-16 and
            // answer of 2026-11-17); FM-23 is reported, not asserted.
            self.unspent_never_limited as f64
                <= BASELINE_UNSPENT_NEVER_LIMITED as f64 * UNSPENT_SHARE_OF_BASELINE,
            self.five_hour_rate.is_some_and(|rate| rate <= FIVE_HOUR_BOUND),
            self.load_ratio.is_some_and(|ratio| ratio >= LOAD_RATIO),
        ]
    }

    fn row(&self) -> String {
        let o = &self.outcome;
        let f = |value: Option<f64>| value.map_or("n/a".to_string(), |v| format!("{v:.3}"));
        let mark = |ok: bool| if ok { "met" } else { "MISSED" };
        let [a, b, c, d] = self.meets();
        format!(
            "| {:<36} | {} ({}; {}/{} at earliest, {} within 6 h, {} missed at the cap, {} missed otherwise; \
             counting denied candidates {}, {}/{}; without the cap-blocked {}, report only) \
             | {}: {} windows over 5% unspent and never limited (at most {}); reported: FM-23 {:.3} (0.5 would \
             halve the baseline), {} below 100% and never limited (baseline {}); {:.3} account-weeks, {} of the boost-neutral run | {} ({}; {}/{} windows, {} of them with an override) \
             | {} ({}; baseline definition {}) \
             | bindings {} scored {} (admitted {}, unavailable {}) override {} fallback {} unbound {}, deferrals {} \
             (arrivals that waited {}, abandoned {}, waited {:.1} h), rebinds {}, weekly limits {}, stalled session-h {:.0} | {:.1} s |",
            self.label,
            f(self.ordering_share),
            mark(a),
            o.ordering.earliest,
            o.ordering.counted,
            o.ordering.within_gap,
            o.ordering.missed_at_cap,
            o.ordering.missed_other,
            f(self.ordering_share_counting_denied),
            o.ordering_counting_denied.earliest,
            o.ordering_counting_denied.counted,
            f(self.ordering_share_without_cap_blocked),
            mark(b),
            self.unspent_never_limited,
            BASELINE_UNSPENT_NEVER_LIMITED as f64 * UNSPENT_SHARE_OF_BASELINE,
            self.fm23,
            self.below_full_never_limited,
            BASELINE_BELOW_FULL_NEVER_LIMITED,
            self.unspent,
            f(self.vs_neutral),
            f(self.five_hour_rate),
            mark(c),
            o.five_hour.limited_with_binding,
            o.five_hour.windows_with_binding,
            o.five_hour.limited_with_override,
            f(self.load_ratio),
            mark(d),
            f(self.load_ratio_baseline_definition),
            o.arrivals,
            o.scored,
            o.admitted,
            o.unavailable,
            o.overridden,
            o.load_fallback,
            o.unbound,
            o.deferrals,
            o.waited,
            o.abandoned,
            o.waited_seconds / 3600.0,
            o.rebinds,
            o.weekly_limit_hits,
            o.stalled_session_steps as f64 * o.step_seconds as f64 / 3600.0,
            self.seconds,
        )
    }
}

/// A run without the admission stage, at the cap of `weights`, with fresh
/// telemetry (the configuration of the 2026-11-15 grid).
fn measure(backtest: &Backtest, label: &str, weights: PolicyWeights) -> Measures {
    measure_with(backtest, label, &SimConfig::new(weights))
}

/// `max-concurrent-per-account` on the fleet (the manager's decision of
/// 2026-11-15): the fail-safe while the admission gate decides.
const FLEET_CAP: u32 = 25;

/// The fleet's configuration with the boost of `weights`: the cap of
/// [`FLEET_CAP`], the admission stage on with every opening of `class`, and
/// the proxy host's reading cadence.
fn fleet(weights: PolicyWeights, class: LaunchClass) -> SimConfig {
    SimConfig {
        telemetry: Telemetry::UntilUsed,
        admission: Some(class),
        ..SimConfig::new(PolicyWeights {
            max_concurrent_per_account: FLEET_CAP,
            ..weights
        })
    }
}

fn measure_with(backtest: &Backtest, label: &str, config: &SimConfig) -> Measures {
    measure_on(backtest, &backtest.trace.trace, label, config)
}

/// A run of `trace` (the recorded trace, or a variant of it) against the
/// baseline of `backtest`.
fn measure_on(backtest: &Backtest, trace: &Trace, label: &str, config: &SimConfig) -> Measures {
    let started = Instant::now();
    let outcome = simulate(trace, config, &mut ());
    let unspent = outcome.unspent_at_reset(&backtest.baseline.completed);
    let ends: Vec<f64> = backtest
        .baseline
        .completed
        .iter()
        .filter_map(|window| {
            outcome
                .ended_windows
                .iter()
                .find(|ended| {
                    ended.account == window.account
                        && (ended.reset_at - window.reset_at).abs() <= RESET_TOLERANCE_SECONDS
                })
                .map(|ended| ended.end_used)
        })
        .collect();
    let never_limited = |margin: f64| ends.iter().filter(|used| 1.0 - **used > margin).count();
    Measures {
        unspent_never_limited: never_limited(UNSPENT_MARGIN),
        below_full_never_limited: never_limited(0.0),
        label: label.to_string(),
        ordering_share: outcome.ordering.share(),
        ordering_share_counting_denied: outcome.ordering_counting_denied.share(),
        ordering_share_without_cap_blocked: without_cap_blocked(&outcome.ordering),
        unspent: unspent.unspent,
        fm23: unspent.unspent / backtest.baseline.unspent_account_weeks,
        matched_windows: unspent.matched,
        vs_neutral: None,
        five_hour_rate: outcome.five_hour.limit_rate(),
        load_ratio: outcome.load_ratio(),
        load_ratio_baseline_definition: outcome.load_ratio_baseline_definition(),
        outcome,
        seconds: started.elapsed().as_secs_f64(),
    }
}

/// Measure (a) with the bindings missed at the cap left out of the
/// denominator (report only): of the counted bindings whose earliest-reset
/// candidate was not entirely at its concurrency bound, the share bound to
/// the earliest reset. `None` when every counted binding was cap-blocked.
fn without_cap_blocked(tally: &OrderingTally) -> Option<f64> {
    let open = tally.counted.saturating_sub(tally.missed_at_cap);
    (open > 0).then(|| tally.earliest as f64 / open as f64)
}

/// The boost neutral: a depletion target that never arrives, the neutral
/// value of `MAS-INV4` for every candidate (as `reset_ordering_decided` asks).
fn boost_neutral() -> PolicyWeights {
    PolicyWeights {
        overdue_target_seconds: f64::INFINITY,
        ..PolicyWeights::default()
    }
}

fn with_target(days: f64, tau_days: f64) -> PolicyWeights {
    PolicyWeights {
        overdue_target_seconds: days * DAY,
        overdue_tau_seconds: tau_days * DAY,
        ..PolicyWeights::default()
    }
}

/// The `X14` grid's target `N` and time constant `τ`, in days.
const GRID_TARGETS_DAYS: [f64; 3] = [1.0, 2.0, 3.0];
const GRID_TAUS_DAYS: [f64; 3] = [0.5, 1.0, 2.0];

/// The label of the shipped defaults of the boost, `N 2 d, tau 0.5 d` today,
/// read from [`PolicyWeights::default`] so the grid follows the default.
fn shipped_label() -> String {
    let shipped = PolicyWeights::default();
    format!(
        "N {} d, tau {} d",
        shipped.overdue_target_seconds / DAY,
        shipped.overdue_tau_seconds / DAY
    )
}

/// The offset of the shipped defaults within one block of the grid (after
/// that block's boost-neutral run): the shipped `N` and `τ` must be grid
/// points, so the grid always reports the shipped configuration.
fn shipped_grid_offset() -> usize {
    let shipped = PolicyWeights::default();
    let position = |values: &[f64], seconds: f64| {
        values
            .iter()
            .position(|v| (v * DAY - seconds).abs() < 1e-6)
            .expect("the shipped default is a grid point")
    };
    let n = position(&GRID_TARGETS_DAYS, shipped.overdue_target_seconds);
    let tau = position(&GRID_TAUS_DAYS, shipped.overdue_tau_seconds);
    1 + n * GRID_TAUS_DAYS.len() + tau
}

fn header(backtest: &Backtest) -> String {
    let mut text = String::new();
    let trace = &backtest.trace;
    let _ = writeln!(
        text,
        "trace: {} accounts, {} sessions ({} live at the start, {} arrivals), steps {} s, {} to {}",
        trace.trace.accounts.len(),
        trace.trace.sessions.len(),
        trace.initial_sessions,
        trace.arrivals,
        trace.trace.step_seconds,
        trace.trace.start,
        trace.trace.end
    );
    let _ = writeln!(
        text,
        "baseline: {} completed windows, {:.4} account-weeks unspent; recorded load ratio {:?} \
         (under 50% used), {:?} (under 98% used); median weekly rate {:.5} per session-hour",
        backtest.baseline.completed.len(),
        backtest.baseline.unspent_account_weeks,
        backtest.baseline.load_ratio(),
        backtest.recorded_ratio_measure_definition,
        trace.median_weekly_rate
    );
    for fit in &trace.fits {
        let _ = writeln!(text, "fit {fit:?}");
    }
    let _ = writeln!(
        text,
        "| run | (a) earliest-reset share | (b) unspent at reset | (c) 5-hour limit rate | (d) load ratio | counts | time |"
    );
    text
}

fn write_log(name: &str, text: &str) -> PathBuf {
    let path = log_path(name);
    let mut file = std::fs::File::create(&path).expect("create the test log");
    file.write_all(text.as_bytes()).expect("write the test log");
    path
}

/// `value < floor`, with a NaN on either side counted as below (a measure
/// that could not be computed never passes a comparison).
fn below(value: f64, floor: f64) -> bool {
    value.is_nan() || floor.is_nan() || value < floor
}

fn assert_backtest_sane(m: &Measures, backtest: &Backtest, log: &Path) {
    assert_eq!(
        m.matched_windows,
        backtest.baseline.completed.len(),
        "{}: every completed window of the baseline ends in the run; log {}",
        m.label,
        log.display()
    );
    assert_eq!(
        m.outcome.arrivals as usize,
        backtest.trace.arrivals,
        "{}: every arrival asks for an account; log {}",
        m.label,
        log.display()
    );
    assert_eq!(
        m.outcome.unbound,
        0,
        "{}: the fleet always has an active account; log {}",
        m.label,
        log.display()
    );
}

/// `X14`: the grid of `N` in {1, 2, 3} days and `τ` in {0.5, 1, 2} days, and
/// the boost neutral, in three configurations: at the shipped cap of 2 and
/// with the cap lifted, both without the admission stage (the 2026-11-15
/// grid), and in the fleet's configuration (the cap of 25 with the admission
/// stage on); for the boost neutral and the shipped defaults also the fleet's
/// configuration with fresh telemetry and with scheduled openings; and, report
/// only, the fleet's configuration over the whole grid with a 5-hour reading
/// given to the accounts that have none. Reported to
/// the log (the table goes into the milestone file). The `MAS-AREQ7`
/// thresholds for the shipped defaults are asserted by the verification test
/// on the branch `ews6-areq7-verification` (module documentation). This test
/// asserts what holds on this recording whatever the thresholds:
///
/// * every run replays the whole recording (all arrivals bound, all 47
///   completed windows ended) and computes measures (a), (c) and (d);
/// * the boost-neutral run at the shipped cap reproduces the recorded load
///   spread across days-to-reset (the baseline's (d) definition) within
///   [`RECORDED_RATIO_TOLERANCE`], so the replay is calibrated where it can
///   be checked against the recording;
/// * at the shipped cap no grid point does worse than the boost-neutral run on
///   (a), (b) or (d) beyond the run-to-run spread;
/// * with the cap lifted, where the scored selection decides every binding,
///   every grid point binds at least [`UNCAPPED_ORDERING_GAIN`] more of the
///   counted bindings to the earliest reset than the boost-neutral run, and
///   meets (b) and (d). This is the falsifying direction: with the boost
///   neutral (`overdue_boost` returning 0) the test is red;
/// * with the admission stage, the gate admitted at least one binding of
///   every run.
#[test]
fn test_x14_grid_reports_the_measures_for_each_target_and_time_constant() {
    let backtest = load_backtest();
    // The shipped defaults, followed wherever the grid names them.
    let (shipped, offset) = (shipped_label(), shipped_grid_offset());
    let mut runs = vec![measure(&backtest, "boost neutral", boost_neutral())];
    for days in GRID_TARGETS_DAYS {
        for tau in GRID_TAUS_DAYS {
            runs.push(measure(
                &backtest,
                &format!("N {days} d, tau {tau} d"),
                with_target(days, tau),
            ));
        }
    }
    // Report-only sensitivity, not the shipped configuration: the cap lifted
    // to 1,000 (no admission stage exists to replace it), so the scored
    // selection decides every binding, over the same grid.
    let uncapped = |weights: PolicyWeights| PolicyWeights {
        max_concurrent_per_account: 1_000,
        ..weights
    };
    runs.push(measure(
        &backtest,
        "no cap, boost neutral",
        uncapped(boost_neutral()),
    ));
    for days in GRID_TARGETS_DAYS {
        for tau in GRID_TAUS_DAYS {
            runs.push(measure(
                &backtest,
                &format!("no cap, N {days} d, tau {tau} d"),
                uncapped(with_target(days, tau)),
            ));
        }
    }
    // The fleet's configuration (EWS8, the manager's decision of 2026-11-15):
    // the cap of 25 and the admission stage on, interactive openings, the
    // proxy host's reading cadence, over the same grid (runs[20..30]).
    let interactive = |weights: PolicyWeights| fleet(weights, LaunchClass::Interactive);
    runs.push(measure_with(
        &backtest,
        "admission, cap 25, boost neutral",
        &interactive(boost_neutral()),
    ));
    for days in GRID_TARGETS_DAYS {
        for tau in GRID_TAUS_DAYS {
            runs.push(measure_with(
                &backtest,
                &format!("admission, cap 25, N {days} d, tau {tau} d"),
                &interactive(with_target(days, tau)),
            ));
        }
    }
    // Two readings of the fleet's configuration, for the boost neutral and
    // the shipped defaults: fresh telemetry instead of the proxy's cadence
    // (runs[30..32]), and every opening scheduled, so that an arrival nothing
    // admits waits instead of being overridden (runs[32..34]).
    for (label, telemetry, class) in [
        (
            "fresh telemetry",
            Telemetry::Fresh,
            LaunchClass::Interactive,
        ),
        ("scheduled", Telemetry::UntilUsed, LaunchClass::Scheduled),
    ] {
        for (name, weights) in [
            ("boost neutral", boost_neutral()),
            (shipped.as_str(), PolicyWeights::default()),
        ] {
            runs.push(measure_with(
                &backtest,
                &format!("admission, cap 25, {label}, {name}"),
                &SimConfig {
                    telemetry,
                    ..fleet(weights, class)
                },
            ));
        }
    }
    // Report-only sensitivity, not the recording: the accounts the trace
    // gives no 5-hour window (no `rolling_5h` rate in the recording, so no
    // reading reaches the gate, which is then unavailable and holds them at
    // the shipped cap of 2) get one that never fills, so the gate decides on
    // every account, over the whole grid (runs[34..44]; the boost neutral
    // and every N and τ, since 2026-11-17). `AL48-SEL` forbids inventing a
    // 5-hour limit; these rows only show what that cap costs the boost. A
    // window that never fills is what the gate's "not applicable" reading of
    // an account with no 5-hour limit (`AL48-SEL` clause 4) would give: the
    // fail-safe cap alone bounds it.
    let mut gated = backtest.trace.trace.clone();
    let invented = gated
        .accounts
        .iter_mut()
        .filter(|account| account.five_hour.is_none())
        .map(|account| {
            account.five_hour = Some(FiveHourModel {
                burn_per_session_hour: 0.0,
                initial: None,
            });
        })
        .count();
    let gated_label = |name: &str| {
        format!("admission, cap 25, {invented} accounts given a 5-hour reading, {name}")
    };
    runs.push(measure_on(
        &backtest,
        &gated,
        &gated_label("boost neutral"),
        &interactive(boost_neutral()),
    ));
    for days in GRID_TARGETS_DAYS {
        for tau in GRID_TAUS_DAYS {
            runs.push(measure_on(
                &backtest,
                &gated,
                &gated_label(&format!("N {days} d, tau {tau} d")),
                &interactive(with_target(days, tau)),
            ));
        }
    }
    // The operator's input of 2026-11-17 (EWS6 and EWS8 Notes of that day):
    // the accounts with no 5-hour window of their own (probably verified
    // accounts with no 5-hour limit) are gated on their weekly window, which
    // the library derives from their readings since EWS9 (`MAS-INV31`; the
    // `selection_sim` module documentation), at a fail-safe cap of 25, 50 and
    // 100. The cap is the one configured `max-concurrent-per-account`, so it
    // is the fail-safe of the other accounts too. The boost neutral and the
    // shipped defaults at each cap (runs[44..50]). Experiment `X15`
    // (`test_x15_weekly_admission_backtest`) reports the `MAS-AREQ9`
    // measures of these accounts.
    let weekly_gated: Vec<String> = backtest
        .trace
        .trace
        .accounts
        .iter()
        .filter(|account| account.five_hour.is_none())
        .map(|account| account.name.clone())
        .collect();
    for cap in [25, 50, 100] {
        for (name, weights) in [
            ("boost neutral", boost_neutral()),
            (shipped.as_str(), PolicyWeights::default()),
        ] {
            let mut config = interactive(weights);
            config.weights.max_concurrent_per_account = cap;
            runs.push(measure_with(
                &backtest,
                &format!(
                    "admission, cap {cap}, {} accounts gated on the weekly window, {name}",
                    weekly_gated.len()
                ),
                &config,
            ));
        }
    }
    // The control (runs[50]): the shipped defaults without the admission
    // stage (the cap of 25 as a plain cap, the proxy's reading cadence).
    runs.push(measure_with(
        &backtest,
        &format!("control: no admission, cap 25, {shipped}"),
        &SimConfig {
            telemetry: Telemetry::UntilUsed,
            ..SimConfig::new(PolicyWeights {
                max_concurrent_per_account: FLEET_CAP,
                ..PolicyWeights::default()
            })
        },
    ));
    // The unspent share against the boost-neutral run of the same
    // configuration: the first run of each block.
    let neutral_of = |index: usize| match index {
        0..10 => 0,
        10..20 => 10,
        20..30 => 20,
        30..34 => index - index % 2,
        34..44 => 34,
        _ => index - index % 2,
    };
    let unspent: Vec<f64> = runs.iter().map(|run| run.unspent).collect();
    for (index, run) in runs.iter_mut().enumerate() {
        run.vs_neutral = Some(run.unspent / unspent[neutral_of(index)]);
    }
    let mut text = header(&backtest);
    for run in &runs {
        let _ = writeln!(text, "{}", run.row());
    }
    // Per account: what the recording shows and what the runs did.
    // The weekly-gated runs: what the weekly-gated accounts themselves did
    // (the operator's risk: so many sessions that none completes before the
    // weekly limit).
    for run in &runs[44..] {
        let mut weekly_limits = 0;
        let mut bindings = 0;
        let mut served = 0.0;
        let mut bound = 0.0;
        for (account, totals) in backtest.trace.trace.accounts.iter().zip(&run.outcome.accounts) {
            if weekly_gated.contains(&account.name) {
                weekly_limits += totals.weekly_limits;
                bindings += totals.bindings;
                served += totals.served_session_hours;
                bound += totals.session_hours;
            }
        }
        let _ = writeln!(
            text,
            "weekly-gated accounts, {}: {weekly_limits} weekly limits, {bindings} bindings, {served:.0} \
             session-h served of {bound:.0} bound; fleet: {} weekly limits, {:.0} stalled session-h, {} rebinds",
            run.label,
            run.outcome.weekly_limit_hits,
            run.outcome.stalled_session_steps as f64 * run.outcome.step_seconds as f64 / 3600.0,
            run.outcome.rebinds,
        );
    }
    for run in [&runs[0], &runs[offset], &runs[20], &runs[20 + offset]] {
        let _ = writeln!(text, "per account, {}:", run.label);
        for (fit, totals) in backtest.trace.fits.iter().zip(&run.outcome.accounts) {
            let _ = writeln!(
                text,
                "  {} recorded {:.2} weekly over {:.0} session-h; run {:.2} weekly over {:.0} session-h served \
                 ({:.0} bound), {} weekly limits, {} 5-hour limits, {} bindings",
                fit.account,
                fit.weekly_increments,
                fit.weekly_session_hours,
                totals.weekly_spent,
                totals.served_session_hours,
                totals.session_hours,
                totals.weekly_limits,
                totals.five_hour_limits,
                totals.bindings
            );
        }
    }
    // Per completed window: the recorded end and each run's.
    let _ = writeln!(
        text,
        "completed windows (account, reset, recorded end, neutral end, shipped end; with admission at cap 25: neutral end, shipped end):"
    );
    for window in &backtest.baseline.completed {
        let end_of = |run: &Measures| {
            run.outcome
                .ended_windows
                .iter()
                .find(|ended| {
                    ended.account == window.account
                        && (ended.reset_at - window.reset_at).abs() <= 300.0
                })
                .map(|ended| ended.end_used)
        };
        let _ = writeln!(
            text,
            "  {} {:.0} {:.2} {:?} {:?}; {:?} {:?}",
            window.account,
            window.reset_at,
            window.end_utilization,
            end_of(&runs[0]),
            end_of(&runs[offset]),
            end_of(&runs[20]),
            end_of(&runs[20 + offset])
        );
    }
    let log = write_log("ews6-x14-grid", &text);
    for run in &runs {
        assert_backtest_sane(run, &backtest, &log);
    }

    let mut failures: Vec<String> = Vec::new();
    for run in &runs {
        if run.ordering_share.is_none() || run.five_hour_rate.is_none() || run.load_ratio.is_none()
        {
            failures.push(format!("{}: a measure was not computed", run.label));
        }
    }

    // Calibration: the boost-neutral run at the shipped cap against the
    // recording, both under the baseline's (d) definition.
    let (neutral, uncapped_neutral) = (&runs[0], &runs[10]);
    match (
        neutral.load_ratio_baseline_definition,
        backtest.baseline.load_ratio(),
    ) {
        (Some(simulated), Some(recorded))
            if (simulated - recorded).abs() <= RECORDED_RATIO_TOLERANCE * recorded => {}
        (simulated, recorded) => failures.push(format!(
            "the boost-neutral run's load ratio {simulated:?} is not within {RECORDED_RATIO_TOLERANCE} \
             of the recorded {recorded:?} (baseline definition)"
        )),
    }

    // At the shipped cap the boost never makes a measure worse.
    let share = |run: &Measures| run.ordering_share.unwrap_or(f64::NAN);
    let ratio = |run: &Measures| run.load_ratio.unwrap_or(f64::NAN);
    for run in &runs[1..10] {
        if below(share(run), share(neutral) - CAPPED_SHARE_SPREAD) {
            failures.push(format!(
                "{}: (a) {:.3} is below the boost-neutral {:.3}",
                run.label,
                share(run),
                share(neutral)
            ));
        }
        if below(
            1.0 + CAPPED_UNSPENT_SPREAD,
            run.vs_neutral.unwrap_or(f64::NAN),
        ) {
            failures.push(format!(
                "{}: (b) leaves {:?} of the boost-neutral run's unspent quota",
                run.label, run.vs_neutral
            ));
        }
        if below(ratio(run), ratio(neutral) - CAPPED_RATIO_SPREAD) {
            failures.push(format!(
                "{}: (d) {:.3} is below the boost-neutral {:.3}",
                run.label,
                ratio(run),
                ratio(neutral)
            ));
        }
    }

    // With the cap lifted the boost orders the bindings.
    for run in &runs[11..20] {
        if below(share(run), share(uncapped_neutral) + UNCAPPED_ORDERING_GAIN) {
            failures.push(format!(
                "{}: (a) {:.3} is not {UNCAPPED_ORDERING_GAIN} above the boost-neutral {:.3}",
                run.label,
                share(run),
                share(uncapped_neutral)
            ));
        }
        let [_, b, _, d] = run.meets();
        if !(b && d) {
            failures.push(format!(
                "{}: misses (b) or (d) with the cap lifted ({} windows over 5% unspent and never \
                 limited, FM-23 {:.3}, load ratio {:.3})",
                run.label,
                run.unspent_never_limited,
                run.fm23,
                ratio(run)
            ));
        }
    }
    // With the admission stage the gate decides bindings: at least one
    // scored binding of every run was admitted by it (the stage is not
    // vacuously unavailable).
    // (The control run at the end runs without it.)
    for run in runs[20..50].iter() {
        if run.outcome.admitted == 0 {
            failures.push(format!(
                "{}: the admission gate admitted no binding",
                run.label
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "X14 grid: {}; log {}",
        failures.join("; "),
        log.display()
    );
}

// ============================================================================
// X15 (SEL-T-131): the weekly gate over the recorded series
// ============================================================================

/// `X15`'s fail-safe caps: the configured `max-concurrent-per-account`, the
/// one cap of the agent (`OD-40`), so the 5-hour-limited accounts take it
/// too.
const X15_CAPS: [u32; 3] = [25, 50, 100];
/// `X15`'s weekly reserves `R0`, as a share of the weekly capacity (`OD-37`).
const X15_RESERVES: [f64; 3] = [0.05, 0.10, 0.20];
/// The shipped point: the fleet's cap of 25 (`OD-40`) and the reserve of
/// [`DEFAULT_WEEKLY_RESERVE_FRACTION`].
const X15_SHIPPED_CAP: u32 = FLEET_CAP;
/// `OD-36` (proposed, pending the operator), measure (a): interrupted sessions
/// per account-week at most half the baseline's.
const OD36_INTERRUPTED_SHARE_OF_BASELINE: f64 = 0.5;
/// `OD-36` (proposed, pending the operator), measure (b).
const OD36_COMPLETED_SHARE: f64 = 0.95;
/// The vacuity guard of SEL-T-131 (the milestone's EWS9 Verification), at
/// every grid point: arrival decisions with a weekly-gated candidate, and the
/// weekly gate's refusals and admissions.
const X15_MIN_DECISIONS: u64 = 1_000;
const X15_MIN_REFUSALS: u64 = 100;
const X15_MIN_ADMISSIONS: u64 = 100;

/// One `X15` run: its configuration and its measures.
struct X15Run {
    label: String,
    cap: u32,
    /// `R0` of a grid point; `None` for a baseline run.
    reserve: Option<f64>,
    measures: Measures,
}

impl X15Run {
    fn weekly(&self) -> &WeeklyGateTally {
        &self.measures.outcome.weekly
    }

    /// One table row: the `MAS-AREQ9` measures and the counts behind them,
    /// then the `MAS-AREQ7` measures (a), (b), (d) and the `MAS-AREQ2`
    /// 5-hour limit rate of the accounts that have one.
    fn row(&self, baseline: Option<&X15Run>) -> String {
        let w = self.weekly();
        let m = &self.measures;
        let f = |value: Option<f64>| value.map_or("n/a".to_string(), |v| format!("{v:.3}"));
        let against = baseline
            .and_then(|b| {
                Some(
                    w.interrupted_per_account_week()?
                        / b.weekly().interrupted_per_account_week()?,
                )
            })
            .map_or("n/a".to_string(), |ratio| format!("{ratio:.3}"));
        format!(
            "| {} | (a) {} interrupted/acct-wk ({} sessions at {} limits over {:.2} acct-wk; {} of the baseline) \
             | (b) {} ({} of {} bound ended before the limit) | (c) {} of {} refuse-all \
             | gate: {} decisions with a candidate, {} admitted, {} refusals in {} decisions, {} unavailable, \
             {} overrides; oracle decided {}, refusals with headroom {}, admissions without {} \
             | AREQ7 (a) {} (b) {} windows (d) {} | AREQ2 5-hour rate {} ({}/{}) |",
            self.label,
            f(w.interrupted_per_account_week()),
            w.interrupted,
            w.limit_hits,
            w.account_weeks,
            against,
            f(w.completed_share()),
            w.bound_sessions - w.bound_interrupted,
            w.bound_sessions,
            w.refuse_all_with_headroom,
            w.refuse_all,
            w.decisions_with_candidate,
            w.admitted,
            w.refusals,
            w.refusal_decisions,
            w.unavailable,
            w.overridden,
            w.oracle_decided,
            w.refusals_with_headroom,
            w.admitted_without_headroom,
            f(m.ordering_share),
            m.unspent_never_limited,
            f(m.load_ratio),
            f(m.five_hour_rate),
            m.outcome.five_hour.limited_with_binding,
            m.outcome.five_hour.windows_with_binding,
        )
    }
}

/// The fleet's configuration ([`fleet`]: admission on, interactive openings,
/// the proxy's reading cadence, the shipped boost) at the fail-safe `cap`
/// with the weekly settings `weekly`.
fn x15_config(cap: u32, weekly: WeeklyAdmissionConfig) -> SimConfig {
    let mut config = fleet(PolicyWeights::default(), LaunchClass::Interactive);
    config.weights.max_concurrent_per_account = cap;
    config.weekly = weekly;
    config
}

/// The baseline of `MAS-AREQ9` (_Baseline_ of the spec): the behavior before
/// the weekly gate, the interim rule of `OD-40` (EWS8 step 3), which gave
/// such an account the configured cap with no weekly test while its weekly
/// reading was fresh, and the shipped cap of 2 otherwise. Through the
/// production library that is the weekly gate with no reserve (`R0` = 0 and
/// no floor): it then refuses only when the live sessions' rung-4 burn over
/// `min(2 h, T_r)` exceeds the remainder, which for `n_cap` sessions is
/// `2 (1 - mu) C-hat_w / 168`, about one point of the weekly window at any
/// cap, so it differs from the interim rule only in the last point before
/// the limit (where that rule's sessions hit the limit within the hour).
fn x15_baseline_weekly() -> WeeklyAdmissionConfig {
    WeeklyAdmissionConfig {
        reserve_fraction: 0.0,
        live_burn_floor_ms: 0,
        ..WeeklyAdmissionConfig::default()
    }
}

/// The weekly gate off (report only): the shipped cap of 2 for every such
/// account, `E29`'s fallback and the state before `OD-40`, reached through
/// the library's own fallback (an invalid weekly setting makes the weekly
/// gate `Unavailable { InvalidConfig }`, `MAS-INV4`).
fn x15_gate_off_weekly() -> WeeklyAdmissionConfig {
    WeeklyAdmissionConfig {
        reserve_fraction: f64::NAN,
        ..WeeklyAdmissionConfig::default()
    }
}

/// SEL-T-131, experiment `X15` (`specs/Credentials-Management.md` §
/// Experiments, `MAS-AREQ9`): the recorded series replayed through the
/// simulator with the weekly gate deciding the accounts that report no
/// 5-hour window, at the fail-safe caps of [`X15_CAPS`] and the reserves of
/// [`X15_RESERVES`], against the baseline at each cap ([`x15_baseline_weekly`])
/// and, report only, with the gate off ([`x15_gate_off_weekly`]). Every
/// binding is the production library's (`place_admitted`); nothing of the
/// gate is reimplemented in the run. The table of every measure per run goes
/// to the test log under `CARGO_TARGET_TMPDIR`, `ews9-x15-*.log` (the
/// milestone's EWS9 Notes carry it).
///
/// Asserted at every grid point:
///
/// * the run replays the whole recording ([`assert_backtest_sane`]);
/// * the vacuity guard: at least [`X15_MIN_DECISIONS`] arrival decisions with
///   a weekly-gated candidate, [`X15_MIN_REFUSALS`] refusals and
///   [`X15_MIN_ADMISSIONS`] admissions by the weekly gate;
/// * measure (c) of `MAS-AREQ9`: no decision at which the weekly gate refused
///   every weekly-gated candidate while one had headroom by the rule at the
///   estimator's quantile (the independent `weekly_rule_headroom`), and no
///   single refusal or admission that disagrees with that rule;
/// * no binding on an account the gate denied except by the reasoned
///   override, and none on a weekly-gated account at its bound (the cap while
///   the gate decides, the smaller of it and 2 while it is unavailable).
///
/// The numbers of `OD-36` are proposals pending the operator; they are
/// reported at every run and asserted at the shipped point (cap 25, reserve
/// 10%), where each held when this test was written (2026-11-26, EWS9 Notes):
/// (a) interrupted sessions per account-week at most
/// [`OD36_INTERRUPTED_SHARE_OF_BASELINE`] of the baseline's at the same cap,
/// (b) at least [`OD36_COMPLETED_SHARE`] of the sessions bound to such
/// accounts end before the weekly limit, (c) zero refuse-all bindings with
/// headroom (asserted at every grid point above).
#[test]
fn test_x15_weekly_admission_backtest() {
    let backtest = load_backtest();
    let gated: Vec<&str> = backtest
        .trace
        .trace
        .accounts
        .iter()
        .filter(|account| account.weekly_gated())
        .map(|account| account.name.as_str())
        .collect();
    // How the replay decides which accounts have no 5-hour limit: the series
    // carries no 5-hour marker, so an account the trace fits no 5-hour rate
    // to has no `rolling_5h` row in the replay (`Trace::from_recording`).
    // Of those, the ones with no recorded `rolling_5h` reading at all.
    let recording = Recording::open(&recorded_fixture_path()).expect("the recorded fixture reads");
    let no_five_hour_series = gated
        .iter()
        .filter(|account| {
            recording
                .window_readings(account, "claude", FIVE_HOUR_WINDOW, "")
                .iter()
                .all(|reading| reading.utilization.is_none())
        })
        .count();
    let mut runs: Vec<X15Run> = Vec::new();
    for cap in X15_CAPS {
        runs.push(X15Run {
            label: format!("baseline (no weekly test), cap {cap}"),
            cap,
            reserve: None,
            measures: measure_with(
                &backtest,
                &format!("x15 baseline cap {cap}"),
                &x15_config(cap, x15_baseline_weekly()),
            ),
        });
        for reserve in X15_RESERVES {
            runs.push(X15Run {
                label: format!("weekly gate, cap {cap}, R0 {:.0}%", reserve * 100.0),
                cap,
                reserve: Some(reserve),
                measures: measure_with(
                    &backtest,
                    &format!("x15 cap {cap} reserve {reserve}"),
                    &x15_config(
                        cap,
                        WeeklyAdmissionConfig {
                            reserve_fraction: reserve,
                            ..WeeklyAdmissionConfig::default()
                        },
                    ),
                ),
            });
        }
    }
    runs.push(X15Run {
        label: format!("weekly gate off (shipped cap 2), cap {X15_SHIPPED_CAP}"),
        cap: X15_SHIPPED_CAP,
        reserve: None,
        measures: measure_with(
            &backtest,
            "x15 gate off",
            &x15_config(X15_SHIPPED_CAP, x15_gate_off_weekly()),
        ),
    });

    let mut text = header(&backtest);
    let _ = writeln!(
        text,
        "X15: {} of {} accounts are weekly-gated (no 5-hour rate in the recording, a weekly window); \
         {} of them have no recorded rolling_5h utilization reading at all",
        gated.len(),
        backtest.trace.trace.accounts.len(),
        no_five_hour_series
    );
    let baseline_of = |cap: u32| {
        runs.iter().find(|run| {
            run.cap == cap && run.reserve.is_none() && run.label.starts_with("baseline")
        })
    };
    for run in &runs {
        let _ = writeln!(text, "{}", run.row(baseline_of(run.cap)));
    }
    // The table is the test log (the repository's lints keep tests off
    // stderr, `specs/Logging-Guidelines.md`); a failure names its path.
    let log = write_log("ews9-x15", &text);

    let mut failures: Vec<String> = Vec::new();
    for run in &runs {
        assert_backtest_sane(&run.measures, &backtest, &log);
        let w = run.weekly();
        if w.denied_bound_without_override > 0 || w.bound_above_bound > 0 {
            failures.push(format!(
                "{}: {} bindings on a denied account without the override, {} on a weekly-gated \
                 account at its bound",
                run.label, w.denied_bound_without_override, w.bound_above_bound
            ));
        }
        if run.reserve.is_none() {
            continue;
        }
        if w.decisions_with_candidate < X15_MIN_DECISIONS
            || w.refusals < X15_MIN_REFUSALS
            || w.admitted < X15_MIN_ADMISSIONS
        {
            failures.push(format!(
                "{}: vacuous: {} decisions with a weekly-gated candidate (at least \
                 {X15_MIN_DECISIONS}), {} weekly refusals (at least {X15_MIN_REFUSALS}), {} weekly \
                 admissions (at least {X15_MIN_ADMISSIONS})",
                run.label, w.decisions_with_candidate, w.refusals, w.admitted
            ));
        }
        if w.refuse_all_with_headroom > 0
            || w.refusals_with_headroom > 0
            || w.admitted_without_headroom > 0
        {
            failures.push(format!(
                "{}: (c) {} refuse-all decisions with headroom; {} refusals with headroom and {} \
                 admissions without it by the weekly rule",
                run.label,
                w.refuse_all_with_headroom,
                w.refusals_with_headroom,
                w.admitted_without_headroom
            ));
        }
    }
    // `OD-36` at the shipped point.
    let shipped = runs
        .iter()
        .find(|run| {
            run.cap == X15_SHIPPED_CAP
                && run.reserve.is_some_and(|r| (r - DEFAULT_WEEKLY_RESERVE_FRACTION).abs() < 1e-12)
        })
        .expect("the shipped point is a grid point");
    let baseline = baseline_of(X15_SHIPPED_CAP).expect("the baseline at the shipped cap");
    match (
        shipped.weekly().interrupted_per_account_week(),
        baseline.weekly().interrupted_per_account_week(),
    ) {
        (Some(run), Some(base)) if base > 0.0 => {
            if below(OD36_INTERRUPTED_SHARE_OF_BASELINE * base, run) {
                failures.push(format!(
                    "{}: OD-36 (a): {run:.3} interrupted sessions per account-week, more than \
                     {OD36_INTERRUPTED_SHARE_OF_BASELINE} of the baseline's {base:.3}",
                    shipped.label
                ));
            }
        }
        (run, base) => failures.push(format!(
            "{}: OD-36 (a) not computed: {run:?} against a baseline of {base:?} (the baseline must \
             interrupt sessions for the measure to mean anything)",
            shipped.label
        )),
    }
    if below(
        shipped.weekly().completed_share().unwrap_or(f64::NAN),
        OD36_COMPLETED_SHARE,
    ) {
        failures.push(format!(
            "{}: OD-36 (b): {:?} of the sessions bound to weekly-gated accounts ended before the \
             weekly limit, below {OD36_COMPLETED_SHARE}",
            shipped.label,
            shipped.weekly().completed_share()
        ));
    }
    assert!(
        failures.is_empty(),
        "X15: {}; log {}",
        failures.join("; "),
        log.display()
    );
}
