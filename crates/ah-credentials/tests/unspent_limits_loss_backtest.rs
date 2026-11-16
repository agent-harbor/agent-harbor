// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LOSS-T-13 (milestone LSM5): the Unspent Limits Loss backtest reproduces the
//! recorded baseline of `specs/Loss-Metrics.md` (LOSS-AREQ1 Measure, LD-1,
//! LD-7).
//!
//! Test doubles: none. The input is the recorded, sanitized EWS2 fixture
//! (`ah_credentials::replay::recorded_fixture_path()`), read by the production
//! reader and run through the production detector
//! (`ah_credentials::unspent_loss::detect_windows`) by
//! `ah_credentials::loss_backtest::replay_ull`. The fixture is also read by
//! `compute_baseline`, the EWS2 baseline's own definition, whose counts
//! (47 completed, 40 limited) are the recording's. The test fails when the
//! fixture is missing; it never passes on missing data.
//!
//! The recorded baseline, at the operator-approved 5% threshold (LD-1): 4 of 47
//! completed weekly windows were loss windows (0.31, 0.22, 0.15 and 0.08
//! unspent, 0.76 account-weeks). The EWS2 baseline's 7 counts the windows that
//! ended below 100% and were never limited at any unspent share (those four
//! plus 0.04, 0.03 and 0.01, 0.84 account-weeks); it is asserted second, as the
//! count at threshold 0 (LD-7).

use ah_credentials::loss_backtest::{BacktestDefinition, FaultEvidence, replay_ull};
use ah_credentials::replay::{
    BaselineDefinition, RECORDED_FIXTURE_ENV, Recording, compute_baseline, recorded_fixture_path,
};
use ah_credentials::unspent_loss::{LOSS_THRESHOLD, Outcome};

/// Tolerance of the per-window shares (the EWS2 baseline's, and LOSS-AREQ1's).
const SHARE_TOLERANCE: f64 = 0.005;

fn assert_shares(what: &str, got: &[f64], want: &[f64]) {
    assert_eq!(got.len(), want.len(), "{what}: {got:?} vs {want:?}");
    for (got, want) in got.iter().zip(want) {
        assert!(
            (got - want).abs() <= SHARE_TOLERANCE,
            "{what}: share {got} is not {want} +- {SHARE_TOLERANCE} ({got:?} vs {want:?})"
        );
    }
}

/// LOSS-T-13: 47 completed weekly windows, 4 loss windows at the 5% threshold
/// with the recorded shares, 7 windows below 100% and never limited at any
/// unspent share, with and without the unreachable windows.
#[test]
fn test_ull_backtest_reproduces_the_recorded_baseline() {
    let path = recorded_fixture_path();
    assert!(
        path.is_file(),
        "the recorded EWS2 fixture is missing at {}: set {RECORDED_FIXTURE_ENV} to the sanitized \
         fixture or commit it at that path",
        path.display()
    );
    let recording = Recording::open(&path).expect("the recorded fixture reads");
    let definition = BacktestDefinition::default();
    assert_eq!(LOSS_THRESHOLD, 0.05, "LD-1: the threshold is 5%");

    // The recording's own baseline (the EWS2 definition, windows observed at
    // least a day): 47 completed, 40 limited, 7 below 100% and never limited.
    let recorded = compute_baseline(
        &recording,
        &BaselineDefinition {
            min_observed_seconds: definition.min_observed_seconds,
            ..BaselineDefinition::default()
        },
    );
    assert_eq!(recorded.completed.len(), 47, "recorded: completed windows");
    assert_eq!(recorded.full_and_limited, 40, "recorded: limited windows");
    assert_eq!(
        recorded.below_never_limited, 7,
        "recorded: below 100%, never limited"
    );

    let report = replay_ull(&recording, &definition, FaultEvidence::None).expect("the replay runs");
    let counts = report.counts();

    // Vacuity guard: all 47 windows are visited, each observed at least a day.
    assert_eq!(
        counts.completed, 47,
        "the detector visits all 47 weekly windows"
    );
    assert_eq!(report.windows.len(), 47);
    assert!(
        report
            .windows
            .iter()
            .all(|w| w.observed_seconds >= definition.min_observed_seconds),
        "every visited window was observed for the minimum"
    );

    // The detector's split of the baseline's 40 limited windows: 39 limited
    // and 1 unknown. acct-011 has a limit recorded but its last reading is 54
    // hours before its end; the detector applies the six-hour freshness rule
    // (LOSS-AREQ1, LOSS-INV1) before the limit check, so it reports `unknown`
    // where the baseline says limited. Neither is a loss, so ULL is unchanged.
    // Decided by the manager 2026-11-16: the spec settles it (LOSS-T-3,
    // LOSS-INV1: no reading in the last six hours is unknown regardless of a
    // recorded limit), so the detector stays as is and the two counts are
    // pinned separately: the recording's 40 above, the detector's 39 + 1 here.
    let count = |outcome| report.windows.iter().filter(|w| w.ended.outcome == outcome).count();
    assert_eq!(count(Outcome::Limited), 39, "detector: limited");
    assert_eq!(count(Outcome::Unknown), 1, "detector: unknown (acct-011)");
    assert_eq!(
        count(Outcome::Limited) + count(Outcome::Unknown),
        recorded.full_and_limited,
        "the 39 + 1 are the baseline's 40 limited windows"
    );
    let unknown: Vec<_> =
        report.windows.iter().filter(|w| w.ended.outcome == Outcome::Unknown).collect();
    assert_eq!(unknown[0].ended.account, "acct-011");

    // 4 loss windows at the 5% threshold, shares 0.31, 0.22, 0.15, 0.08.
    assert_eq!(counts.loss, 4, "loss windows at the 5% threshold");
    assert_eq!(counts.unreachable, 0, "the recording has no fault evidence");
    let loss_shares: Vec<f64> = {
        let mut shares: Vec<f64> = report
            .windows
            .iter()
            .filter(|w| w.ended.outcome == Outcome::Loss)
            .filter_map(|w| w.ended.unspent)
            .collect();
        shares.sort_by(|a, b| b.total_cmp(a));
        shares
    };
    assert_shares("loss windows", &loss_shares, &[0.31, 0.22, 0.15, 0.08]);
    assert!((report.loss_account_weeks() - 0.76).abs() <= SHARE_TOLERANCE);
    assert_eq!(report.never_limited_unspent_above(LOSS_THRESHOLD).len(), 4);

    // With and without the windows of accounts unreachable at the rollover:
    // equal here, the fixture has no standing and no fault. The health gauge
    // as evidence changes nothing either (it never reads 0).
    let without = report.without_unreachable();
    assert_eq!(
        (without.completed, without.loss),
        (47, 4),
        "without unreachable"
    );
    let gauge = replay_ull(&recording, &definition, FaultEvidence::HealthGauge)
        .expect("the replay with the health gauge runs");
    assert_eq!(gauge.counts(), counts, "with the health gauge as evidence");
    assert_eq!(gauge.without_unreachable(), without);

    // Second assertion (LD-7): at threshold 0, any unspent share, the windows
    // never limited and below 100% are the baseline's 7.
    let any_unspent = report.never_limited_unspent_above(0.0);
    assert_eq!(
        any_unspent.len(),
        7,
        "never limited and below 100% at any unspent share"
    );
    assert_eq!(any_unspent.len(), recorded.below_never_limited);
    assert_shares(
        "any unspent",
        &any_unspent,
        &[0.31, 0.22, 0.15, 0.08, 0.04, 0.03, 0.01],
    );
    assert!((any_unspent.iter().sum::<f64>() - 0.84).abs() <= SHARE_TOLERANCE);
    assert!((recorded.unspent_account_weeks - 0.84).abs() <= SHARE_TOLERANCE);
}
