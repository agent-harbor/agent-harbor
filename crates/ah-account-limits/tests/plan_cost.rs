// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the plan-cost capacity estimate (`ah_account_limits::plan_cost`),
//! milestone M6 verification.
//!
//! Mocks: none. The fixture is a synthetic weekly window whose true `K` is set
//! by the test, because a real account's `K` is what the probe P10 measures and
//! is not known in advance. The fixture's `used_percent` is what the provider
//! would report for that `K`: served dollars over `K`, plus an injected
//! background drain, plus a small deterministic reading noise standing in for
//! the provider's rounding. The noise is a fixed linear congruential sequence,
//! so every run sees the same readings.

use ah_account_limits::plan_cost::{
    self, FitOptions, Measurement, PlanState, Prior, ServedUsage, WindowReading,
};

const T0_MS: i64 = 1_800_000_000_000;
const HOUR_MS: i64 = 3_600_000;
const WEEK_HOURS: i64 = 168;
const HOURS: i64 = 24 * 28;
/// Injected background drain, percentage points per hour (usage outside Agent
/// Harbor). Idle hours carry it alone; active hours carry it on top of served
/// traffic, about a fifth of their movement.
const DRAIN_PCT_PER_HOUR: f64 = 0.05;
/// Peak-to-peak reading noise, percentage points.
const NOISE_PCT: f64 = 0.02;
const TRUE_K_OPUS: f64 = 800.0;
const TRUE_K_SOL: f64 = 300.0;

/// A small deterministic generator in [-1, 1).
struct Lcg(u64);

impl Lcg {
    fn next_unit(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
    }
}

/// The class served at an hour: opus on even days, sol on odd days, between
/// 08:00 and 15:59 only. Hours outside that are idle.
fn active_class(hour: i64) -> Option<&'static str> {
    let day = hour / 24;
    let hour_of_day = hour % 24;
    if (8..16).contains(&hour_of_day) {
        Some(if day % 2 == 0 { "opus" } else { "sol" })
    } else {
        None
    }
}

/// The true `K` of a class at an hour. With `sol_step`, sol's `K` halves on day
/// 15 (a provider changing a plan's limits), which the step test looks for.
fn true_k(class: &str, hour: i64, sol_step: bool) -> f64 {
    match class {
        "opus" => TRUE_K_OPUS,
        _ if sol_step && hour >= 15 * 24 => TRUE_K_SOL / 2.0,
        _ => TRUE_K_SOL,
    }
}

struct Fixture {
    readings: Vec<WindowReading>,
    served: Vec<ServedUsage>,
}

/// Builds the readings and served usage of the four-week fixture. Readings are
/// hourly; a request is served in each active hour, its size varying
/// deterministically between 1 and 3 USD.
fn fixture(seed: u64, sol_step: bool) -> Fixture {
    let mut noise = Lcg(seed);
    let mut served = Vec::new();
    let mut readings = Vec::new();
    let mut used = 0.0_f64;
    for hour in 0..=HOURS {
        let at_ms = T0_MS + hour * HOUR_MS;
        let week = hour / WEEK_HOURS;
        let reset_at_ms = Some(T0_MS + (week + 1) * WEEK_HOURS * HOUR_MS);
        if hour > 0 && hour % WEEK_HOURS == 0 {
            used = 0.0;
        }
        if hour > 0 {
            used += DRAIN_PCT_PER_HOUR;
            if let Some(class) = active_class(hour) {
                let usd = 1.0 + ((hour * 7) % 5) as f64 * 0.5;
                used += usd / true_k(class, hour, sol_step) * 100.0;
                served.push(ServedUsage {
                    at_ms,
                    usd,
                    class: class.to_string(),
                    mode: "standard".to_string(),
                });
            }
        }
        readings.push(WindowReading {
            at_ms,
            used_percent: used + noise.next_unit() * NOISE_PCT,
            reset_at_ms,
        });
    }
    Fixture { readings, served }
}

fn class_k_estimate(
    fixture: &Fixture,
    class: &str,
    options: FitOptions,
) -> plan_cost::CapacityEstimate {
    plan_cost::estimate_with(
        None,
        &fixture.readings,
        &fixture.served,
        class,
        "standard",
        options,
    )
    .expect("the fixture has enough measurement to estimate K")
}

fn measurement_of(estimate: &plan_cost::CapacityEstimate) -> Measurement {
    estimate.measurement.expect("a measurement term")
}

/// The fixture's windows with a truth to recover: K within its stated spread
/// for each model class, after the injected drain is excluded.
#[test]
fn recovers_k_within_its_spread_for_each_class() {
    let fixture = fixture(7, false);
    for (class, truth) in [("opus", TRUE_K_OPUS), ("sol", TRUE_K_SOL)] {
        let estimate = class_k_estimate(&fixture, class, FitOptions::default());
        let m = measurement_of(&estimate);
        assert!(
            (m.k_usd - truth).abs() <= m.spread_usd,
            "{class}: estimated {:.1} USD, truth {truth} USD, spread {:.1} USD",
            m.k_usd,
            m.spread_usd
        );
        let drain = estimate.drain_pct_per_hour.expect("idle hours give a drain rate");
        assert!(
            (drain - DRAIN_PCT_PER_HOUR).abs() < 0.01,
            "drain {drain} %/h, injected {DRAIN_PCT_PER_HOUR} %/h"
        );
        assert!(
            estimate.exclusions.reset >= 2,
            "week boundaries are excluded and counted"
        );
        assert_eq!(
            estimate.exclusions.mixed, 0,
            "one class per hour in this fixture"
        );
        assert_eq!(estimate.state, PlanState::Measured);
        assert!(
            estimate.steps.is_empty(),
            "no step in a constant K: {:?}",
            estimate.steps
        );
    }
}

/// Vacuity guard: the classes' true capacities differ, so a fit that returned
/// one number for every class could not pass the test above.
#[test]
fn vacuity_guard_the_true_k_differs_between_model_classes() {
    // The two true values are constants, so the guard is checked at compile time.
    const _: () = assert!(TRUE_K_OPUS / TRUE_K_SOL > 2.0);
    let fixture = fixture(7, false);
    let opus = measurement_of(&class_k_estimate(&fixture, "opus", FitOptions::default()));
    let sol = measurement_of(&class_k_estimate(&fixture, "sol", FitOptions::default()));
    assert!(
        (opus.k_usd - sol.k_usd).abs() > opus.spread_usd + sol.spread_usd,
        "the two classes' estimates must be told apart by their spreads"
    );
}

/// Negative control: with drain neither excluded nor subtracted, the fit
/// misses K by more than its spread. The drain is what the exclusion is for.
#[test]
fn negative_control_without_drain_exclusion_misses_k_by_more_than_the_spread() {
    let fixture = fixture(7, false);
    let options = FitOptions {
        exclude_drain: false,
    };
    let opus = measurement_of(&class_k_estimate(&fixture, "opus", options));
    assert!(
        (opus.k_usd - TRUE_K_OPUS).abs() > opus.spread_usd,
        "without drain handling the estimate {:.1} must miss {TRUE_K_OPUS} by more than {:.1}",
        opus.k_usd,
        opus.spread_usd
    );
}

/// A prior alone is the state `prior`, and its interval is the prior's own
/// 5th and 95th percentiles.
#[test]
fn prior_alone_gives_state_prior_and_the_prior_interval() {
    let prior = Prior {
        low: 125.0,
        median: 155.0,
        high: 271.0,
    };
    let estimate = plan_cost::estimate(Some(prior), &[], &[], "opus", "standard")
        .expect("a prior is an estimate");
    assert_eq!(estimate.state, PlanState::Prior);
    assert!((estimate.k_usd - 155.0).abs() < 1e-9);
    // The interval is symmetric in log space about the median, with sigma from
    // the log of the 5th and 95th percentiles: e^{ln 155 +- 1.645 sigma0}.
    let sigma0 = (271.0_f64.ln() - 125.0_f64.ln()) / (2.0 * plan_cost::Z90);
    let expected = (
        (155.0_f64.ln() - plan_cost::Z90 * sigma0).exp(),
        (155.0_f64.ln() + plan_cost::Z90 * sigma0).exp(),
    );
    assert!((estimate.interval_90.0 - expected.0).abs() < 1e-6);
    assert!((estimate.interval_90.1 - expected.1).abs() < 1e-6);
    assert!(estimate.measurement.is_none());
}

/// With no prior and no measurement there is no estimate at all.
#[test]
fn no_prior_and_no_measurement_is_no_estimate() {
    assert!(plan_cost::estimate(None, &[], &[], "opus", "standard").is_none());
}

/// A measurement against a prior far from it: the measurement carries the
/// weight, the state is `measured`, and the point estimate is the measurement.
#[test]
fn a_measurement_far_from_the_prior_takes_the_weight() {
    let fixture = fixture(7, false);
    let prior = Prior {
        low: 125.0,
        median: 155.0,
        high: 271.0,
    };
    let estimate = plan_cost::estimate(
        Some(prior),
        &fixture.readings,
        &fixture.served,
        "opus",
        "standard",
    )
    .unwrap();
    assert_eq!(estimate.state, PlanState::Measured);
    let m = measurement_of(&estimate);
    assert!((estimate.k_usd / m.k_usd - 1.0).abs() < 0.05);
    let (low, high) = estimate.interval_90;
    assert!(low < estimate.k_usd && estimate.k_usd < high);
}

/// A plan's limit that halves mid-fixture is a step: the test finds it, records
/// its two levels, and the estimate follows the new level.
#[test]
fn a_step_in_k_is_detected_and_the_estimate_follows_it() {
    let fixture = fixture(7, true);
    let estimate = class_k_estimate(&fixture, "sol", FitOptions::default());
    assert_eq!(estimate.steps.len(), 1, "steps: {:?}", estimate.steps);
    let step = estimate.steps[0];
    assert!(
        (step.from_usd / TRUE_K_SOL - 1.0).abs() < 0.1,
        "from {}",
        step.from_usd
    );
    assert!(
        (step.to_usd / (TRUE_K_SOL / 2.0) - 1.0).abs() < 0.1,
        "to {}",
        step.to_usd
    );
    let at_day_15 = T0_MS + 15 * 24 * HOUR_MS;
    assert!(step.at_ms >= at_day_15 && step.at_ms < at_day_15 + 2 * 24 * HOUR_MS);
    let m = measurement_of(&estimate);
    assert!((m.k_usd - TRUE_K_SOL / 2.0).abs() <= m.spread_usd);
}

/// Plan cost of a request: API-equivalent over K, times the plan's price per
/// window. A request worth 1% of a window of a $100 weekly plan costs $0.23.
#[test]
fn plan_cost_of_a_request_is_its_share_of_a_window_priced_per_window() {
    let windows_per_month = 30.45 / 7.0;
    let cost = plan_cost::plan_cost_usd(8.0, 800.0, 100.0, windows_per_month).unwrap();
    assert!((cost - 8.0 / 800.0 * 100.0 / windows_per_month).abs() < 1e-12);
    assert_eq!(
        plan_cost::plan_cost_usd(1.0, 0.0, 100.0, windows_per_month),
        None
    );
}

/// Probe P10's comparison (`plan_cost::p10_residual`) on one day of the
/// synthetic fixture. This checks the harness only: it runs on the fixture, not
/// on a live account, and the live probe is not run (the probe table is on hold).
/// The residual per hour recovers the injected drain.
#[test]
fn p10_harness_recovers_the_injected_drain_for_one_day() {
    let fixture = fixture(7, false);
    let day_start = T0_MS + 4 * 24 * HOUR_MS;
    let day_end = day_start + 24 * HOUR_MS;
    let readings: Vec<WindowReading> = fixture
        .readings
        .iter()
        .filter(|reading| reading.at_ms >= day_start && reading.at_ms <= day_end)
        .cloned()
        .collect();
    let served: Vec<ServedUsage> = fixture
        .served
        .iter()
        .filter(|usage| usage.at_ms > day_start && usage.at_ms <= day_end)
        .cloned()
        .collect();
    let residual = plan_cost::p10_residual(&readings, &served, TRUE_K_OPUS)
        .expect("a day of readings gives a comparison");
    assert_eq!(residual.increments, 24, "hourly readings over one day");
    assert!(
        (residual.residual_pct_per_hour - DRAIN_PCT_PER_HOUR).abs() < 0.01,
        "residual {} %/h, injected {DRAIN_PCT_PER_HOUR} %/h",
        residual.residual_pct_per_hour
    );
    assert!(plan_cost::p10_residual(&readings, &served, 0.0).is_none());
}
