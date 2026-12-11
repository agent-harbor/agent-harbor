// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The documented cost formula of `ah_starting_point::cost::compute_cost`.
//!
//! The module rustdoc fixes the formula exactly: each dimension is
//! normalised against a reference maximum (600 s, 10 GiB) and clamped to
//! `[0, 1]`, the predictability score is 0.0 / 0.3 / 1.0 by kind, and the
//! weights are normalised to sum to 1.0. The unit tests in `src/cost.rs`
//! check only orderings (cheaper < dearer), so a wrong reference constant
//! still ranks inputs the same way; these tests pin the absolute values.

use std::time::Duration;

use ah_domain_types::starting_point::StartingPointKind;
use ah_starting_point::cost::{CostInput, CostWeights, compute_cost};

const GIB: u64 = 1024 * 1024 * 1024;

/// A cost input whose only non-zero dimension is the one under test.
fn input(kind: StartingPointKind, disk_usage_bytes: u64, creation: Duration) -> CostInput {
    CostInput {
        kind,
        disk_usage_bytes,
        creation_duration: creation,
        last_used_at: None,
        use_count: 0,
    }
}

fn weights(time: f64, space: f64, predictability: f64) -> CostWeights {
    CostWeights {
        time,
        space,
        predictability,
    }
}

#[track_caller]
fn assert_cost(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-9,
        "cost {actual} differs from the documented {expected}"
    );
}

/// `space_score = min(disk_usage_bytes / 10 GiB, 1.0)`: with only the space
/// weight set, half the 10 GiB reference costs 0.5, the reference itself
/// 1.0, and anything above it is clamped to 1.0.
///
/// Kills: `src/cost.rs:62:40: replace * with +` (reference becomes ~1 GiB)
/// Kills: `src/cost.rs:62:58: replace * with +` (reference becomes ~10 MiB)
#[test]
fn space_score_is_normalised_against_ten_gibibytes_and_clamped() {
    let space_only = weights(0.0, 1.0, 0.0);
    let cost_of = |bytes: u64| {
        compute_cost(
            &input(StartingPointKind::CleanClone, bytes, Duration::ZERO),
            &space_only,
        )
    };

    assert_cost(cost_of(0), 0.0);
    assert_cost(cost_of(5 * GIB), 0.5);
    assert_cost(cost_of(10 * GIB), 1.0);
    assert_cost(cost_of(40 * GIB), 1.0);
}

/// `time_score = min(creation_duration_secs / 600.0, 1.0)`: with only the
/// time weight set, five minutes costs 0.5, ten minutes 1.0, and longer
/// creations are clamped to 1.0.
///
/// Kills: `src/cost.rs:198:61: replace / with * in compute_cost` (also caught by the unit tests)
/// Kills: `src/cost.rs:182:5: replace compute_cost -> f64 with 1.0` (also caught by the unit tests)
#[test]
fn time_score_is_normalised_against_ten_minutes_and_clamped() {
    let time_only = weights(1.0, 0.0, 0.0);
    let cost_of = |secs: u64| {
        compute_cost(
            &input(StartingPointKind::CleanClone, 0, Duration::from_secs(secs)),
            &time_only,
        )
    };

    assert_cost(cost_of(0), 0.0);
    assert_cost(cost_of(300), 0.5);
    assert_cost(cost_of(600), 1.0);
    assert_cost(cost_of(3_600), 1.0);
}

/// The predictability score is fixed per kind: `CleanClone` 0.0,
/// `CleanBuild` 0.3, `Dirty` 1.0.
///
/// Kills: `src/cost.rs:213:58: replace * with + in compute_cost` (also caught by the unit tests)
/// Kills: `src/cost.rs:182:5: replace compute_cost -> f64 with 1.0` (also caught by the unit tests)
#[test]
fn predictability_score_is_fixed_per_kind() {
    let predictability_only = weights(0.0, 0.0, 1.0);
    let cost_of = |kind| compute_cost(&input(kind, 0, Duration::ZERO), &predictability_only);

    assert_cost(cost_of(StartingPointKind::CleanClone), 0.0);
    assert_cost(cost_of(StartingPointKind::CleanBuild), 0.3);
    assert_cost(cost_of(StartingPointKind::Dirty), 1.0);
}

/// The dimensions are combined as a weighted sum with the weights
/// normalised to sum to 1.0: weights `{time 1, space 1, predictability 2}`
/// on (0.5, 0.25, 1.0) give `(0.5 + 0.25 + 2 * 1.0) / 4`.
///
/// Kills: `src/cost.rs:182:51: replace + with - in compute_cost` (also caught by the unit tests)
/// Kills: `src/cost.rs:192:33: replace / with * in compute_cost` (also caught by the unit tests)
#[test]
fn dimensions_combine_as_a_normalised_weighted_sum() {
    let mixed = input(
        StartingPointKind::Dirty,
        10 * GIB / 4,
        Duration::from_secs(300),
    );

    assert_cost(
        compute_cost(&mixed, &weights(1.0, 1.0, 2.0)),
        (0.5 + 0.25 + 2.0) / 4.0,
    );
}

/// "If all weights are zero (or negative), the function returns 0.0."
///
/// Kills: `src/cost.rs:183:19: replace <= with > in compute_cost` (also caught by the unit tests)
#[test]
fn non_positive_weight_sums_cost_nothing() {
    let dearest = input(
        StartingPointKind::Dirty,
        40 * GIB,
        Duration::from_secs(3_600),
    );

    assert_cost(compute_cost(&dearest, &weights(-1.0, -1.0, -1.0)), 0.0);
    assert_cost(compute_cost(&dearest, &weights(0.0, 0.0, 0.0)), 0.0);
}
