// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EWS6: experiment `X14` and SEL-T-522 (`expiry_backtest`) — the recorded
//! weekly series replayed through the closed-loop simulator with and without
//! the exponential overdue boost, against the measures of `MAS-AREQ7`
//! (`specs/Credentials-Management.md#mas-areq7`, § Expiry-weighted ordering,
//! `X14`; `specs/Account-Selection-Test-Strategy.md` SEL-T-522, `FM-23`).
//!
//! # Inputs and test doubles
//!
//! The recorded, sanitized EWS2 fixture of the proxy's `ah_llm_proxy_account_*`
//! gauges (2026-11-02 08:50 to 2026-11-14 09:00 UTC, found through
//! `ah_credentials::replay::recorded_fixture_path()`), read by the production
//! reader (`ah_credentials::replay`), and the in-repo simulator
//! (`ah_credentials::selection_sim`), which calls the production selection
//! library (`select_assignments_with_tiers`, `rank_load_fallback`) for every
//! binding. Nothing else is substituted: there is no mock, stub or fake. The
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
//! * The selector sees the simulated windows at every step (fresh telemetry).
//! * There is no admission stage (`MAS-AREQ2` is not part of this campaign):
//!   the shipped hard exclusions and the per-account cap of 2 apply, and the
//!   load fallback binds when every account is at the cap, as at the proxy.
//!
//! # Measures
//!
//! (a) Of the new-session bindings where two or more admitted candidates (not
//! held, not backed off) hold at least 10% unspent weekly quota and their
//! resets differ by at least 6 hours, the share bound to the earliest reset.
//! (b) The unspent weekly share at the reset of the baseline's 47 completed
//! windows (observed at least a day, EWS2), over the recorded 0.84
//! account-weeks: at most 0.5. That quotient is `FM-23`. (c) Of the 5-hour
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
//! asserts the four thresholds for the shipped defaults. It is red on this
//! recording: at the shipped cap of 2 the load fallback binds about 95% of
//! the arrivals, so the boost orders almost none of them (EWS6 Notes). A red
//! test on `agents` would fail every developer's package gate, and weakening
//! it or marking it `#[ignore]` would hide the miss. So it lives, unchanged,
//! on the branch `ews6-areq7-verification`: this commit adds it back.
//! It passes when the admission stage (`MAS-AREQ2`, `OD-10`) replaces the
//! fixed cap, or when the operator changes the measures. Until then the test
//! below asserts what this recording can show: every run replays it, the
//! boost-neutral run reproduces the recorded load spread, the boost does not
//! worsen any measure at the shipped cap, and it moves bindings to the
//! earliest reset once the cap no longer decides.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use ah_credentials::PolicyWeights;
use ah_credentials::replay::{
    Baseline, BaselineDefinition, RECORDED_FIXTURE_ENV, Recording, compute_baseline,
    recorded_fixture_path,
};
use ah_credentials::selection_sim::{
    RecordedTrace, RecordedTraceOptions, SimConfig, SimOutcome, Trace, simulate,
};

const DAY: f64 = 86_400.0;
/// Measure (a): the share of counted bindings at the earliest reset.
const ORDERING_SHARE: f64 = 0.90;
/// Measure (b): unspent at most this share of the baseline.
const UNSPENT_SHARE_OF_BASELINE: f64 = 0.5;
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
    /// (a)
    ordering_share: Option<f64>,
    /// (b) and FM-23: unspent account-weeks, and over the baseline.
    unspent: f64,
    fm23: f64,
    matched_windows: usize,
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
            self.fm23 <= UNSPENT_SHARE_OF_BASELINE,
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
            "| {:<28} | {} ({}; {}/{} at earliest, {} within 6 h, {} missed at the cap, {} missed otherwise) \
             | {:.3} account-weeks, FM-23 {:.3} ({}), {} of the boost-neutral run | {} ({}; {}/{} windows) | {} ({}; baseline definition {}) \
             | bindings {} scored {} fallback {} unbound {}, rebinds {}, weekly limits {}, stalled session-h {:.0} | {:.1} s |",
            self.label,
            f(self.ordering_share),
            mark(a),
            o.ordering.earliest,
            o.ordering.counted,
            o.ordering.within_gap,
            o.ordering.missed_at_cap,
            o.ordering.missed_other,
            self.unspent,
            self.fm23,
            mark(b),
            f(self.vs_neutral),
            f(self.five_hour_rate),
            mark(c),
            o.five_hour.limited_with_binding,
            o.five_hour.windows_with_binding,
            f(self.load_ratio),
            mark(d),
            f(self.load_ratio_baseline_definition),
            o.arrivals,
            o.scored,
            o.load_fallback,
            o.unbound,
            o.rebinds,
            o.weekly_limit_hits,
            o.stalled_session_steps as f64 * o.step_seconds as f64 / 3600.0,
            self.seconds,
        )
    }
}

fn measure(backtest: &Backtest, label: &str, weights: PolicyWeights) -> Measures {
    let started = Instant::now();
    let outcome = simulate(&backtest.trace.trace, &SimConfig::new(weights), &mut ());
    let unspent = outcome.unspent_at_reset(&backtest.baseline.completed);
    Measures {
        label: label.to_string(),
        ordering_share: outcome.ordering.share(),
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

/// EWS6 verification (SEL-T-522): with the shipped defaults (`N` 2 days, `τ`
/// 1 day, the dominant `B`) the backtest meets the four measures of
/// `MAS-AREQ7`, and with the boost neutral it does not meet (a) and (d) (the
/// falsifying direction: the measures discriminate).
#[test]
fn test_expiry_backtest_meets_the_areq7_measures() {
    let backtest = load_backtest();
    let mut shipped = measure(
        &backtest,
        "shipped (N 2 d, tau 1 d)",
        PolicyWeights::default(),
    );
    let mut neutral = measure(&backtest, "boost neutral", boost_neutral());
    shipped.vs_neutral = Some(shipped.unspent / neutral.unspent);
    neutral.vs_neutral = Some(1.0);
    let mut text = header(&backtest);
    let _ = writeln!(text, "{}", neutral.row());
    let _ = writeln!(text, "{}", shipped.row());
    let log = write_log("ews6-backtest", &text);
    assert_backtest_sane(&shipped, &backtest, &log);
    assert_backtest_sane(&neutral, &backtest, &log);

    let [a, b, c, d] = neutral.meets();
    assert!(
        !(a && d),
        "the boost-neutral run meets (a) and (d), so the measures do not discriminate: {}; log {}",
        neutral.row(),
        log.display()
    );
    let _ = (b, c);

    let [a, b, c, d] = shipped.meets();
    let missed: Vec<&str> = [(a, "(a)"), (b, "(b)"), (c, "(c)"), (d, "(d)")]
        .into_iter()
        .filter(|(ok, _)| !ok)
        .map(|(_, name)| name)
        .collect();
    assert!(
        missed.is_empty(),
        "the shipped defaults miss MAS-AREQ7 measure(s) {}: {}; log {}",
        missed.join(", "),
        shipped.row(),
        log.display()
    );
}

/// `X14`: the grid of `N` in {1, 2, 3} days and `τ` in {0.5, 1, 2} days, and
/// the boost neutral, at the shipped cap and with the cap lifted, reported to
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
///   neutral (`overdue_boost` returning 0) the test is red.
#[test]
fn test_x14_grid_reports_the_measures_for_each_target_and_time_constant() {
    let backtest = load_backtest();
    let mut runs = vec![measure(&backtest, "boost neutral", boost_neutral())];
    for days in [1.0, 2.0, 3.0] {
        for tau in [0.5, 1.0, 2.0] {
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
    for days in [1.0, 2.0, 3.0] {
        for tau in [0.5, 1.0, 2.0] {
            runs.push(measure(
                &backtest,
                &format!("no cap, N {days} d, tau {tau} d"),
                uncapped(with_target(days, tau)),
            ));
        }
    }
    // The unspent share against the boost-neutral run under the same cap:
    // runs[0] for the shipped cap, runs[10] with the cap lifted.
    let (capped, uncapped_neutral) = (runs[0].unspent, runs[10].unspent);
    for (index, run) in runs.iter_mut().enumerate() {
        run.vs_neutral = Some(run.unspent / if index < 10 { capped } else { uncapped_neutral });
    }
    let mut text = header(&backtest);
    for run in &runs {
        let _ = writeln!(text, "{}", run.row());
    }
    // Per account: what the recording shows and what the runs did.
    for run in [&runs[0], &runs[5]] {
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
        "completed windows (account, reset, recorded end, neutral end, shipped end):"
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
            "  {} {:.0} {:.2} {:?} {:?}",
            window.account,
            window.reset_at,
            window.end_utilization,
            end_of(&runs[0]),
            end_of(&runs[5])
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
    for run in &runs[11..] {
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
                "{}: misses (b) or (d) with the cap lifted (FM-23 {:.3}, load ratio {:.3})",
                run.label,
                run.fm23,
                ratio(run)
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
