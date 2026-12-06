// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The measurement of `K` on a window read in whole percent, milestone M6d
//! (`specs/Credentials-Management.md` § Plan cost, _Background drain_: "An
//! increment of the fit with no movement is not dropped: it is joined to the
//! increments after it until the reading moves").
//!
//! Mocks: none. The fixture is a synthetic weekly window of one class with a
//! true `K` the test sets, read as a provider that reports whole percent
//! would: the true usage floored to the point below. At $1 an hour against
//! `K` = $1,000 the reading moves one point per ten hours, so nine readings in
//! ten are still. Dropping the still increments keeps only the hours that
//! crossed a point, each $1 for a point, and reads `K` = $100.

use ah_account_limits::plan_cost::{self, ServedUsage, WindowReading};

const T0_MS: i64 = 1_800_000_000_000;
const HOUR_MS: i64 = 3_600_000;
const WEEK_MS: i64 = 168 * HOUR_MS;
const HOURS: i64 = 160;
const USD_PER_HOUR: f64 = 1.0;
const TRUE_K: f64 = 1_000.0;
/// Hours per whole point at the fixture's rate: `K / 100 / USD_PER_HOUR`.
const HOURS_PER_POINT: i64 = 10;

struct Fixture {
    readings: Vec<WindowReading>,
    served: Vec<ServedUsage>,
}

/// Hourly readings of one weekly window over 160 hours, one $1 request served
/// in each hour, the reading floored to whole percent. The floor is computed
/// in integers (`hour / 10`), so no floating-point rounding decides a point.
fn fixture() -> Fixture {
    let reset_at_ms = Some(T0_MS + WEEK_MS);
    let readings = (0..=HOURS)
        .map(|hour| WindowReading {
            at_ms: T0_MS + hour * HOUR_MS,
            used_percent: (hour / HOURS_PER_POINT) as f64,
            reset_at_ms,
        })
        .collect();
    let served = (1..=HOURS)
        .map(|hour| ServedUsage {
            at_ms: T0_MS + hour * HOUR_MS,
            usd: USD_PER_HOUR,
            class: "opus".to_string(),
            mode: "standard".to_string(),
        })
        .collect();
    Fixture { readings, served }
}

#[test]
fn k_on_a_whole_percent_window_keeps_the_still_increments() {
    let fixture = fixture();

    // Anti-vacuity: the window moves 16 times, and most readings are still.
    let movements = fixture
        .readings
        .windows(2)
        .filter(|pair| pair[1].used_percent > pair[0].used_percent)
        .count();
    assert_eq!(movements, 16, "the fixture moves once per point");
    assert_eq!(
        fixture.readings.len() - 1 - movements,
        144,
        "nine still readings between each movement"
    );
    // The truth the floor hides: the served dollars over K are the points.
    let served_usd: f64 = fixture.served.iter().map(|usage| usage.usd).sum();
    assert_eq!(served_usd / TRUE_K * 100.0, 16.0);

    let estimate =
        plan_cost::estimate(None, &fixture.readings, &fixture.served, "opus", "standard")
            .expect("16 spans are a measurement");
    let measurement = estimate.measurement.expect("a measurement term");
    assert!(
        (measurement.k_usd - TRUE_K).abs() <= 0.2 * TRUE_K,
        "K reads {:.0} USD against a true {TRUE_K:.0} USD (dropping the still \
         increments reads {:.0})",
        measurement.k_usd,
        TRUE_K / HOURS_PER_POINT as f64,
    );
    assert_eq!(measurement.increments, 16, "one span per movement");
    assert_eq!(
        estimate.exclusions.joined, 144,
        "every still increment joined"
    );
    assert_eq!(estimate.exclusions.still_at_reset, 0);
    assert_eq!(
        estimate.drain_pct_per_hour, None,
        "every hour was served, so no idle increment gives a drain rate"
    );
}

/// A run of still increments that a reset ends is left out and counted; the
/// next window's spans start afresh after the reset.
#[test]
fn a_still_run_a_reset_ends_is_counted_and_left_out() {
    let week1 = Some(T0_MS + WEEK_MS);
    let week2 = Some(T0_MS + 2 * WEEK_MS);
    // Hours 0..=4 in the first window, still at 3%; the reset falls before
    // hour 5; then the second window moves once per hour for six hours.
    let mut readings: Vec<WindowReading> = (0..=4)
        .map(|hour| WindowReading {
            at_ms: T0_MS + hour * HOUR_MS,
            used_percent: 3.0,
            reset_at_ms: week1,
        })
        .collect();
    readings.extend((5..=11).map(|hour| WindowReading {
        at_ms: T0_MS + hour * HOUR_MS,
        used_percent: (hour - 5) as f64,
        reset_at_ms: week2,
    }));
    let served: Vec<ServedUsage> = (1..=11)
        .map(|hour| ServedUsage {
            at_ms: T0_MS + hour * HOUR_MS,
            usd: 10.0,
            class: "opus".to_string(),
            mode: "standard".to_string(),
        })
        .collect();
    let estimate = plan_cost::estimate(None, &readings, &served, "opus", "standard")
        .expect("six moving increments are a measurement");
    assert_eq!(estimate.exclusions.reset, 1);
    assert_eq!(estimate.exclusions.still_at_reset, 1);
    assert_eq!(
        estimate.exclusions.joined, 0,
        "the still run joined nothing"
    );
    let measurement = estimate.measurement.expect("a measurement term");
    assert_eq!(measurement.increments, 6);
    // $10 a point: K = $1,000, unaffected by the still run's $40.
    assert!((measurement.k_usd - 1_000.0).abs() < 1e-6);
}
