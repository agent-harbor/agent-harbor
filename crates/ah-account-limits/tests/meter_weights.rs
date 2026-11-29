// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The window meter's weight per token kind, fitted under every hypothesis
//! from synthetic fleets (`ah_account_limits::meter_weights`; milestone M6c
//! verification, `specs/Credentials-Management.md` § Plan cost, "Mix
//! rescale").
//!
//! Mocks: none. The fleets are synthetic because the real weights, and the
//! real way a provider groups its accounts, are what the fit is for: no source
//! states them, so only a fleet generated under a known hypothesis with known
//! weights can show that the report recovers both. Each account has a plan, a
//! capacity (scale), a base mix of its own, a per-hour variation of that mix,
//! idle hours, a background drain and either a small reading noise or
//! whole-percent readings. The variation and the noise come from a fixed
//! linear congruential sequence, so every run sees the same fleets.

use ah_account_limits::meter_weights::{
    self, FitOptions, FitRefusal, Hypothesis, KindTokens, MIN_SEPARATION, MeterIncrement, Standing,
    TokenKind, Undecided, Verdict,
};

const HOUR_MS: i64 = 3_600_000;
const T0_MS: i64 = 1_800_000_000_000 - 1_800_000_000_000 % (24 * HOUR_MS);
/// The weights the fleets' meter applies, relative to uncached input, where
/// the provider shares them: output costs five inputs, a cache read a
/// twenty-fifth of one, a cache write a quarter more than one.
const TRUE_WEIGHTS: KindTokens = [1.0, 5.0, 0.04, 1.25];
/// Peak-to-peak reading noise of the exact readings, percentage points.
const NOISE_PCT: f64 = 0.01;
/// Three weeks of hours.
const HOURS: i64 = 21 * 24;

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

/// One synthetic account.
#[derive(Clone)]
struct Account {
    name: &'static str,
    plan: Option<&'static str>,
    /// Percentage points per input-equivalent token.
    scale: f64,
    /// Tokens per served hour by kind, before the hourly variation.
    base: KindTokens,
    drain_pct_per_hour: f64,
    /// The weights its meter applies.
    weights: KindTokens,
}

/// Six accounts, three on each of two plans, with different mixes and
/// capacities (each its own: H1): a cache-heavy one, an output-heavy one, one
/// that writes the cache a lot, and three in between; two carry a drain.
fn h1_fleet() -> Vec<Account> {
    let account = |name, plan, scale, base, drain| Account {
        name,
        plan: Some(plan),
        scale,
        base,
        drain_pct_per_hour: drain,
        weights: TRUE_WEIGHTS,
    };
    vec![
        account(
            "acct-1",
            "plan-a",
            4.0e-6,
            [40_000.0, 15_000.0, 3_000_000.0, 60_000.0],
            0.0,
        ),
        account(
            "acct-2",
            "plan-a",
            6.0e-6,
            [80_000.0, 60_000.0, 900_000.0, 40_000.0],
            0.04,
        ),
        account(
            "acct-3",
            "plan-a",
            3.0e-6,
            [30_000.0, 20_000.0, 1_500_000.0, 250_000.0],
            0.0,
        ),
        account(
            "acct-4",
            "plan-b",
            5.0e-6,
            [60_000.0, 30_000.0, 2_000_000.0, 90_000.0],
            0.08,
        ),
        account(
            "acct-5",
            "plan-b",
            7.0e-6,
            [50_000.0, 25_000.0, 1_200_000.0, 120_000.0],
            0.0,
        ),
        account(
            "acct-6",
            "plan-b",
            4.5e-6,
            [100_000.0, 40_000.0, 2_500_000.0, 70_000.0],
            0.0,
        ),
    ]
}

/// [`h1_fleet`] with each plan's accounts sharing the plan's scale (H2).
fn h2_fleet() -> Vec<Account> {
    h1_fleet()
        .into_iter()
        .map(|account| Account {
            scale: if account.plan == Some("plan-a") {
                4.0e-6
            } else {
                6.0e-6
            },
            ..account
        })
        .collect()
}

/// [`h1_fleet`] with weights of each account's own (H3): within each plan the
/// output and cache-read weights differ.
fn h3_fleet() -> Vec<Account> {
    let own = [
        [1.0, 5.0, 0.04, 1.25],
        [1.0, 3.0, 0.10, 1.25],
        [1.0, 7.0, 0.02, 1.0],
        [1.0, 4.0, 0.06, 1.5],
        [1.0, 6.0, 0.08, 1.25],
        [1.0, 2.5, 0.03, 0.8],
    ];
    h1_fleet()
        .into_iter()
        .zip(own)
        .map(|(account, weights)| Account { weights, ..account })
        .collect()
}

/// [`h1_fleet`] with weights per plan (H3c): `plan-b` weighs output and
/// cache reads differently from `plan-a`.
fn h3c_fleet() -> Vec<Account> {
    h1_fleet()
        .into_iter()
        .map(|account| Account {
            weights: if account.plan == Some("plan-a") {
                TRUE_WEIGHTS
            } else {
                [1.0, 3.0, 0.1, 1.0]
            },
            ..account
        })
        .collect()
}

/// How the per-hour mix varies around an account's base mix.
#[derive(Clone, Copy, PartialEq)]
enum Variation {
    /// Each kind independently, by a factor of e^(±0.6).
    PerKind,
    /// Every kind by the same factor: the volume varies, the mix never does.
    VolumeOnly,
    /// As `VolumeOnly`, with each kind also counted with up to ±1% noise.
    VolumeWithCountingNoise,
}

/// How the window is read.
#[derive(Clone, Copy, PartialEq)]
enum Readings {
    /// The movement as metered, plus [`NOISE_PCT`] of noise.
    Exact,
    /// The utilization in whole percent (the reading floored), from a
    /// fractional start of the account's own.
    WholePercent,
}

/// A fleet's hourly increments.
struct Generate {
    accounts: Vec<Account>,
    hours: i64,
    variation: Variation,
    readings: Readings,
    /// Every account's base mix is the first account's.
    same_mix: bool,
    /// The tokens of every served hour, times this.
    volume: f64,
    /// Each account's scale changes by up to ±this share from one UTC day to
    /// the next (H4); 0 for a constant scale.
    daily_swing: f64,
    seed: u64,
}

impl Generate {
    fn new(accounts: Vec<Account>, seed: u64) -> Self {
        Self {
            accounts,
            hours: HOURS,
            variation: Variation::PerKind,
            readings: Readings::Exact,
            same_mix: false,
            volume: 1.0,
            daily_swing: 0.0,
            seed,
        }
    }

    /// One hour in four idle, the others served; the movement is the meter's
    /// (scale × weighted tokens) plus the drain, read as `readings` says.
    fn increments(&self) -> Vec<MeterIncrement> {
        let mut random = Lcg(self.seed);
        let mut out = Vec::new();
        for account in &self.accounts {
            let base = if self.same_mix {
                self.accounts[0].base
            } else {
                account.base
            };
            let mut utilization = 0.5 + 0.5 * random.next_unit().abs();
            let mut day_factor = 1.0;
            for hour in 0..self.hours {
                if hour % 24 == 0 {
                    day_factor = 1.0 + self.daily_swing * random.next_unit();
                }
                let idle = hour % 4 == 3;
                let volume = self.volume * (0.6 * random.next_unit()).exp();
                let mut tokens = [0.0; 4];
                if !idle {
                    for (kind, count) in tokens.iter_mut().enumerate() {
                        let factor = match self.variation {
                            Variation::PerKind => self.volume * (0.6 * random.next_unit()).exp(),
                            Variation::VolumeOnly => volume,
                            Variation::VolumeWithCountingNoise => {
                                volume * (1.0 + 0.01 * random.next_unit())
                            }
                        };
                        *count = (base[kind] * factor).round();
                    }
                }
                let meter: f64 = tokens.iter().zip(account.weights).map(|(t, w)| t * w).sum();
                let moved = account.scale * day_factor * meter + account.drain_pct_per_hour;
                let movement = match self.readings {
                    Readings::Exact => moved + NOISE_PCT / 2.0 * random.next_unit(),
                    Readings::WholePercent => {
                        let before = utilization.floor();
                        utilization += moved;
                        utilization.floor() - before
                    }
                };
                out.push(MeterIncrement {
                    account: account.name.to_string(),
                    plan: account.plan.map(str::to_string),
                    start_ms: T0_MS + hour * HOUR_MS,
                    end_ms: T0_MS + (hour + 1) * HOUR_MS,
                    movement_pct: movement,
                    tokens,
                });
            }
        }
        out
    }
}

fn report(increments: &[MeterIncrement]) -> meter_weights::PoolReport {
    meter_weights::report(increments, FitOptions::default()).expect("the pool has enough data")
}

/// Every weight of a provider-wide fit is within `times` its spread of
/// `truth`, and every spread under a tenth of its weight.
fn assert_recovered(fit: &meter_weights::HypothesisFit, truth: KindTokens, times: f64) {
    for kind in TokenKind::ALL {
        let fitted = fit.weight(kind).expect("every kind was served");
        let expected = truth[kind.index()];
        assert!(
            (fitted.weight - expected).abs() <= times * fitted.spread.max(1e-9),
            "{:?} {}: fitted {} ± {}, true {expected}",
            fit.hypothesis,
            kind.as_str(),
            fitted.weight,
            fitted.spread
        );
    }
}

fn rejected(report: &meter_weights::PoolReport, hypothesis: Hypothesis) -> bool {
    matches!(
        report.result(hypothesis).standing,
        Standing::Rejected { .. }
    )
}

/// A fleet generated under H1 supports H1 and rejects every other
/// hypothesis; the weights are each within their 90% spread, the spread is
/// tight enough to mean something, each account's scale and drain come out
/// as generated, and every increment, idle ones included, is in the fit.
#[test]
fn an_h1_fleet_supports_h1_and_its_weights_are_recovered() {
    let fleet = h1_fleet();
    let report = report(&Generate::new(fleet.clone(), 7).increments());
    assert_eq!(
        report.verdict,
        Verdict::Supported(Hypothesis::AccountScale),
        "{}",
        report.evidence()
    );
    for hypothesis in Hypothesis::ALL {
        if hypothesis != Hypothesis::AccountScale {
            assert!(
                rejected(&report, hypothesis),
                "{hypothesis:?}: {}",
                report.evidence()
            );
        }
    }
    let fit = report.result(Hypothesis::AccountScale).fit.as_ref().unwrap();
    assert_recovered(fit, TRUE_WEIGHTS, 1.0);
    for kind in [
        TokenKind::Output,
        TokenKind::CacheRead,
        TokenKind::CacheCreation,
    ] {
        let fitted = fit.weight(kind).unwrap();
        assert!(
            fitted.spread < 0.1 * TRUE_WEIGHTS[kind.index()],
            "{}: {fitted:?}",
            kind.as_str()
        );
    }
    assert!(fit.separation >= MIN_SEPARATION, "{}", fit.separation);
    assert_eq!(fit.bootstrap.used, meter_weights::BOOTSTRAP_REPLICAS);
    for (account, (scale, drain)) in fleet.iter().zip(fit.scales.iter().zip(&fit.drains)) {
        let truth = account.scale * 1e6;
        assert!(
            (scale.pct_per_million - truth).abs() / truth < 0.02,
            "{}: scale {} vs {truth}",
            account.name,
            scale.pct_per_million
        );
        assert!(
            (drain.pct_per_hour - account.drain_pct_per_hour).abs() < NOISE_PCT,
            "{}: drain {} vs {}",
            account.name,
            drain.pct_per_hour,
            account.drain_pct_per_hour
        );
    }
    assert_eq!(fit.increments, fleet.len() * HOURS as usize);
    assert!(report.draft_entry("anthropic", "weekly", "2026-12-01", "synthetic").is_some());
}

/// A fleet whose accounts share their plan's scale (H2) supports H2: H1 fits
/// it as well but spends a scale per account the data do not need.
#[test]
fn an_h2_fleet_supports_h2() {
    let report = report(&Generate::new(h2_fleet(), 31).increments());
    assert_eq!(
        report.verdict,
        Verdict::Supported(Hypothesis::PlanScale),
        "{}",
        report.evidence()
    );
    assert!(
        rejected(&report, Hypothesis::AccountScale),
        "{}",
        report.evidence()
    );
    let fit = report.result(Hypothesis::PlanScale).fit.as_ref().unwrap();
    assert_recovered(fit, TRUE_WEIGHTS, 1.0);
    assert_eq!(fit.scales.len(), 2);
}

/// Negative control: a fleet whose accounts weigh the kinds differently (H3)
/// is not accepted by H1, nor by the hypotheses that share weights more
/// widely; H3 is supported. Vacuity guard: the fleets differ enough that
/// H1's held-out error is measurably worse than H3's.
#[test]
fn an_h3_fleet_is_not_accepted_by_h1_and_supports_h3() {
    let report = report(&Generate::new(h3_fleet(), 37).increments());
    assert_eq!(
        report.verdict,
        Verdict::Supported(Hypothesis::AccountWeights),
        "{}",
        report.evidence()
    );
    for hypothesis in [
        Hypothesis::AccountScale,
        Hypothesis::PlanScale,
        Hypothesis::CohortWeights,
        Hypothesis::DailyScale,
    ] {
        assert!(
            rejected(&report, hypothesis),
            "{hypothesis:?}: {}",
            report.evidence()
        );
    }
    let h1 = report.result(Hypothesis::AccountScale);
    let z = h1.held_out_z.expect("both have a held-out error");
    assert!(
        z > meter_weights::HELD_OUT_Z,
        "H1's held-out error is not measurably worse: z {z}"
    );
    let h3 = report.result(Hypothesis::AccountWeights).fit.as_ref().unwrap();
    assert!(
        h3.weight(TokenKind::Output).is_none(),
        "H3's weights are not the provider's"
    );
    assert!(report.draft_entry("anthropic", "weekly", "2026-12-01", "synthetic").is_none());
    for (group, truth) in h3.weights.iter().zip(h3_fleet().iter().map(|account| account.weights)) {
        let output = group.weights[TokenKind::Output.index()].unwrap();
        assert!(
            (output.weight - truth[1]).abs() <= 2.0 * output.spread,
            "{}: {output:?} vs {}",
            group.group,
            truth[1]
        );
    }
}

/// A fleet whose plans weigh the kinds differently (H3c) supports H3c.
#[test]
fn an_h3c_fleet_supports_h3c() {
    let report = report(&Generate::new(h3c_fleet(), 41).increments());
    assert_eq!(
        report.verdict,
        Verdict::Supported(Hypothesis::CohortWeights),
        "{}",
        report.evidence()
    );
    let z = report.result(Hypothesis::AccountScale).held_out_z.unwrap();
    assert!(
        z > meter_weights::HELD_OUT_Z,
        "H1's held-out error is not measurably worse: z {z}"
    );
}

/// A fleet whose accounts' capacity changes from day to day (H4) supports H4,
/// and H1's held-out error is measurably worse.
#[test]
fn an_h4_fleet_supports_h4() {
    let mut generate = Generate::new(h1_fleet(), 43);
    generate.daily_swing = 0.3;
    let report = report(&generate.increments());
    assert_eq!(
        report.verdict,
        Verdict::Supported(Hypothesis::DailyScale),
        "{}",
        report.evidence()
    );
    let z = report.result(Hypothesis::AccountScale).held_out_z.unwrap();
    assert!(
        z > meter_weights::HELD_OUT_Z,
        "H1's held-out error is not measurably worse: z {z}"
    );
    let fit = report.result(Hypothesis::DailyScale).fit.as_ref().unwrap();
    assert_recovered(fit, TRUE_WEIGHTS, 2.0);
}

/// Where the data cannot tell hypotheses apart, the report says so: with
/// each account on a plan of its own, a scale per plan is a scale per
/// account, so H1 and H2 are the same model, and neither is supported.
#[test]
fn one_plan_per_account_cannot_distinguish_h1_from_h2() {
    let plans = ["p1", "p2", "p3", "p4", "p5", "p6"];
    let fleet: Vec<Account> = h1_fleet()
        .into_iter()
        .zip(plans)
        .map(|(account, plan)| Account {
            plan: Some(plan),
            ..account
        })
        .collect();
    let report = report(&Generate::new(fleet.clone(), 47).increments());
    let delta = |hypothesis| match report.result(hypothesis).standing {
        Standing::NotRejected { delta_bic } => delta_bic,
        ref other => panic!("{hypothesis:?}: {other:?}: {}", report.evidence()),
    };
    assert!(
        (delta(Hypothesis::AccountScale) - delta(Hypothesis::PlanScale)).abs() < 1e-6,
        "{}",
        report.evidence()
    );
    match &report.verdict {
        Verdict::CannotDistinguish { hypotheses, .. } => assert!(
            hypotheses.contains(&Hypothesis::AccountScale)
                && hypotheses.contains(&Hypothesis::PlanScale),
            "{hypotheses:?}"
        ),
        other => panic!("{other:?}: {}", report.evidence()),
    }
    assert!(report.draft_entry("anthropic", "weekly", "2026-12-01", "synthetic").is_none());
}

/// An account with no mapped plan is a group of its own wherever a
/// hypothesis groups by plan.
#[test]
fn an_unmapped_account_is_its_own_plan_group() {
    let mut fleet = h2_fleet();
    fleet[5].plan = None;
    fleet[5].scale = 9.0e-6;
    let report = report(&Generate::new(fleet.clone(), 53).increments());
    let fit = report.result(Hypothesis::PlanScale).fit.as_ref().unwrap();
    let groups: Vec<&str> = fit.scales.iter().map(|scale| scale.group.as_str()).collect();
    assert_eq!(
        groups,
        ["plan plan-a", "plan plan-b", "acct-6"],
        "{groups:?}"
    );
    assert_eq!(
        report.verdict,
        Verdict::Supported(Hypothesis::PlanScale),
        "{}",
        report.evidence()
    );
}

/// Negative control: when every increment of every account has one mix,
/// only the volume varying, the kinds cannot be told from the scales, and
/// every hypothesis is refused as not separable at its converged fit, not
/// reported. Counting noise of 1% does not make the mix informative.
#[test]
fn a_fit_on_one_mix_only_is_not_separable() {
    for variation in [Variation::VolumeOnly, Variation::VolumeWithCountingNoise] {
        let mut generate = Generate::new(h1_fleet(), 11);
        generate.variation = variation;
        generate.same_mix = true;
        let report = report(&generate.increments());
        for result in &report.results {
            assert!(
                matches!(result.fit, Err(FitRefusal::NotSeparable { .. })),
                "{:?}: {:?}",
                result.hypothesis,
                result.fit
            );
        }
        assert!(matches!(
            report.verdict,
            Verdict::CannotDistinguish {
                reason: Undecided::NotFitted,
                ..
            }
        ));
    }
}

/// Accounts whose mixes differ from each other but never vary between their
/// own increments cannot separate the kinds when each has a scale of its own
/// (H1 refused), but can when the accounts of a plan share one (H2 fitted on
/// an H2 fleet): the comparison across accounts the operator's decision of
/// 2026-11-23 named needs a shared scale.
#[test]
fn constant_mixes_separate_the_kinds_only_under_a_shared_plan_scale() {
    let mut generate = Generate::new(h2_fleet(), 13);
    generate.variation = Variation::VolumeOnly;
    let increments = generate.increments();
    let h1 = meter_weights::fit(&increments, Hypothesis::AccountScale, FitOptions::default());
    assert!(matches!(h1, Err(FitRefusal::NotSeparable { .. })), "{h1:?}");
    let h2 = meter_weights::fit(&increments, Hypothesis::PlanScale, FitOptions::default())
        .expect("a plan's accounts with different mixes separate the kinds");
    assert_recovered(&h2, TRUE_WEIGHTS, 2.0);
}

/// Negative control: a fit stopped before it converges is refused as not
/// converged, not as not separable: the same data converge, separably, with
/// the default iterations.
#[test]
fn a_fit_that_does_not_converge_is_reported_as_such() {
    let increments = Generate::new(h1_fleet(), 7).increments();
    let stopped = FitOptions {
        max_iterations: 1,
        ..FitOptions::default()
    };
    for hypothesis in Hypothesis::ALL {
        assert_eq!(
            meter_weights::fit(&increments, hypothesis, stopped),
            Err(FitRefusal::DidNotConverge { iterations: 1 }),
            "{hypothesis:?}"
        );
    }
    let fit = meter_weights::fit(&increments, Hypothesis::AccountScale, FitOptions::default())
        .expect("converges");
    assert!(fit.separation >= MIN_SEPARATION, "{}", fit.separation);
}

/// Whole-percent readings of a lightly used fleet: most served hours read no
/// movement at all. Every one of them is kept, and the weights are recovered
/// within twice their spread (a check of the bias, not of the spread's
/// calibration, which the H1 test holds to the 90% half-width: a 90% band
/// misses one weight in ten by chance). Negative control: the same fit with
/// the still increments dropped, the rule of the plan-cost estimator, misses
/// the meter.
#[test]
fn whole_percent_readings_keep_still_increments_and_recover_the_weights() {
    let fleet = h1_fleet();
    let mut generate = Generate::new(fleet.clone(), 59);
    generate.readings = Readings::WholePercent;
    generate.volume = 0.25;
    generate.hours = 6 * 7 * 24;
    let increments = generate.increments();
    let served: Vec<&MeterIncrement> = increments
        .iter()
        .filter(|increment| increment.tokens.iter().any(|t| *t > 0.0))
        .collect();
    let still = served.iter().filter(|increment| increment.movement_pct == 0.0).count();
    // Vacuity guard: still increments are a large share of the served ones.
    assert!(
        still * 3 > served.len(),
        "{still} still of {}",
        served.len()
    );
    // The report notices the whole-percent readings (no bootstrap is needed
    // for that); the weights are H1's fit, with its full bootstrap.
    let unbootstrapped = FitOptions {
        bootstrap_replicas: 0,
        ..FitOptions::default()
    };
    assert!(meter_weights::report(&increments, unbootstrapped).unwrap().whole_percent);
    let exact = Generate::new(fleet.clone(), 7).increments();
    assert!(!meter_weights::report(&exact, unbootstrapped).unwrap().whole_percent);
    let fit = meter_weights::fit(&increments, Hypothesis::AccountScale, FitOptions::default())
        .expect("fitted");
    assert_eq!(fit.increments, increments.len(), "every increment is kept");
    assert_recovered(&fit, TRUE_WEIGHTS, 2.0);

    let moved: Vec<MeterIncrement> = increments
        .iter()
        .filter(|increment| {
            increment.tokens.iter().all(|t| *t == 0.0) || increment.movement_pct > 0.0
        })
        .cloned()
        .collect();
    let biased = meter_weights::fit(&moved, Hypothesis::AccountScale, FitOptions::default())
        .expect("fitted");
    let missed = TokenKind::ALL.into_iter().any(|kind| {
        let fitted = biased.weight(kind).unwrap();
        (fitted.weight - TRUE_WEIGHTS[kind.index()]).abs() > 2.0 * fitted.spread
    });
    let scales_off = biased
        .scales
        .iter()
        .zip(&fleet)
        .any(|(scale, account)| scale.pct_per_million / (account.scale * 1e6) > 1.1);
    assert!(
        missed || scales_off,
        "dropping the still increments biases the fit: {biased:?}"
    );
}

/// A bootstrap refit whose separation falls below the threshold is a failed
/// refit, counted and left out of the spread: with the threshold just under
/// the fit's own separation, refits scatter on both sides of it, and the fit
/// is refused as unstable with the failures counted; with it at half the
/// separation none fails.
#[test]
fn a_bootstrap_refit_below_the_separation_threshold_is_counted() {
    let increments = Generate::new(h1_fleet(), 7).increments();
    let fit = meter_weights::fit(&increments, Hypothesis::AccountScale, FitOptions::default())
        .expect("fitted");
    let tight = FitOptions {
        min_separation: fit.separation * 0.999,
        ..FitOptions::default()
    };
    match meter_weights::fit(&increments, Hypothesis::AccountScale, tight) {
        Err(FitRefusal::Unstable {
            not_separable,
            used,
            replicas,
            ..
        }) => {
            assert!(
                not_separable > 0 && used + not_separable <= replicas,
                "{not_separable} {used}"
            );
        }
        other => panic!("refits below the threshold were not counted: {other:?}"),
    }
    let loose = FitOptions {
        min_separation: fit.separation * 0.5,
        ..FitOptions::default()
    };
    let fit = meter_weights::fit(&increments, Hypothesis::AccountScale, loose).expect("fitted");
    assert_eq!(fit.bootstrap.not_separable, 0);
    assert_eq!(fit.bootstrap.used, fit.bootstrap.replicas);
}

/// The minimum data: one account, or too few served increments, is refused;
/// an account with too few served increments is left out and counted.
#[test]
fn too_little_data_is_refused() {
    let fleet = h1_fleet();
    let one = meter_weights::report(
        &Generate::new(fleet[..1].to_vec(), 3).increments(),
        FitOptions::default(),
    );
    assert_eq!(one, Err(FitRefusal::TooFewAccounts { have: 1, need: 2 }));
    // Two accounts of 12 hours each: 9 served hours apiece.
    let mut short = Generate::new(fleet[..2].to_vec(), 3);
    short.hours = 12;
    assert_eq!(
        meter_weights::report(&short.increments(), FitOptions::default()),
        Err(FitRefusal::TooFewIncrements { have: 18, need: 30 })
    );
    // A third account with only 4 hours (3 served) is thin.
    let mut data = Generate::new(fleet[..2].to_vec(), 3).increments();
    let mut thin = Generate::new(fleet[2..3].to_vec(), 5);
    thin.hours = 4;
    data.extend(thin.increments());
    let fit = meter_weights::fit(&data, Hypothesis::AccountScale, FitOptions::default())
        .expect("two full accounts suffice");
    assert_eq!(fit.drains.len(), 2);
}

/// A kind no account was served (OpenAI reports no cache write) has no
/// weight, and the others are still fitted.
#[test]
fn a_kind_never_served_has_no_weight() {
    let fleet = h1_fleet();
    let mut data = Generate::new(fleet.clone(), 19).increments();
    for increment in &mut data {
        let creation = increment.tokens[TokenKind::CacheCreation.index()];
        increment.tokens[TokenKind::CacheCreation.index()] = 0.0;
        // The movement the removed writes made goes with them.
        let scale = fleet.iter().find(|account| account.name == increment.account).unwrap().scale;
        increment.movement_pct -= scale * creation * TRUE_WEIGHTS[TokenKind::CacheCreation.index()];
    }
    let fit =
        meter_weights::fit(&data, Hypothesis::AccountScale, FitOptions::default()).expect("fitted");
    assert!(fit.weight(TokenKind::CacheCreation).is_none());
    // Within twice the spread, as in the whole-percent test.
    let output = fit.weight(TokenKind::Output).unwrap();
    assert!(
        (output.weight - 5.0).abs() <= 2.0 * output.spread,
        "{output:?}"
    );
}

/// Negative control: a meter on which a cache read lowers the window (a
/// weight below zero) is not one the model describes, and the fit is refused,
/// not reported with a negative weight.
#[test]
fn a_negative_weight_is_refused() {
    const NEGATIVE: f64 = -0.01;
    let fleet: Vec<Account> = h1_fleet()
        .into_iter()
        .map(|account| Account {
            weights: [1.0, 5.0, NEGATIVE, 1.25],
            ..account
        })
        .collect();
    let data = Generate::new(fleet.clone(), 23).increments();
    // Vacuity guard: every served hour still moves the window, so the
    // refusal is the weight's, not a lack of movement.
    assert!(
        data.iter()
            .filter(|increment| increment.tokens.iter().any(|count| *count > 0.0))
            .all(|increment| increment.movement_pct > 0.0)
    );
    let result = meter_weights::fit(&data, Hypothesis::AccountScale, FitOptions::default());
    assert!(
        matches!(
            &result,
            Err(FitRefusal::NegativeWeight { kind: "cache_read", weight, .. }) if (weight - NEGATIVE).abs() < 0.005
        ),
        "{result:?}"
    );
}

/// A pool that was never served uncached input has no reference kind, and is
/// refused.
#[test]
fn a_pool_without_uncached_input_is_refused() {
    let mut data = Generate::new(h1_fleet(), 29).increments();
    for increment in &mut data {
        increment.tokens[TokenKind::Input.index()] = 0.0;
    }
    assert!(matches!(
        meter_weights::report(&data, FitOptions::default()),
        Err(FitRefusal::NoInputServed { .. })
    ));
}
