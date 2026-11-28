// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The window meter's weight per token kind, fitted from a synthetic fleet
//! (`ah_account_limits::meter_weights`; milestone M6c verification,
//! `specs/Credentials-Management.md` § Plan cost, "Mix rescale").
//!
//! Mocks: none. The fleet is synthetic because the real weights are what the
//! fit is for: no source states them, so only a fleet whose weights the test
//! sets can show that the fit recovers them. Each account has its own
//! capacity (scale), a base mix of its own, a per-hour variation of that mix,
//! idle hours, a background drain and a small reading noise. The variation
//! and the noise come from a fixed linear congruential sequence, so every run
//! sees the same fleet.

use ah_account_limits::meter_weights::{
    self, FitRefusal, KindTokens, MIN_SEPARATION, MeterIncrement, TokenKind,
};

const HOUR_MS: i64 = 3_600_000;
const T0_MS: i64 = 1_800_000_000_000;
/// The weights the fleet's meter applies, relative to uncached input: output
/// costs five inputs, a cache read a twenty-fifth of one, a cache write a
/// quarter more than one.
const TRUE_WEIGHTS: KindTokens = [1.0, 5.0, 0.04, 1.25];
/// Peak-to-peak reading noise, percentage points.
const NOISE_PCT: f64 = 0.01;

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

/// One synthetic account: its capacity, its tokens per served hour by kind,
/// and its background drain.
struct Account {
    name: &'static str,
    /// Percentage points per input-equivalent token.
    scale: f64,
    base: KindTokens,
    drain_pct_per_hour: f64,
}

/// Six accounts of one provider with different mixes and capacities: a
/// cache-heavy one, an output-heavy one, one that writes the cache a lot, and
/// three in between; two carry a drain.
fn fleet() -> Vec<Account> {
    vec![
        Account {
            name: "acct-1",
            scale: 4.0e-6,
            base: [40_000.0, 15_000.0, 3_000_000.0, 60_000.0],
            drain_pct_per_hour: 0.0,
        },
        Account {
            name: "acct-2",
            scale: 6.0e-6,
            base: [80_000.0, 60_000.0, 900_000.0, 40_000.0],
            drain_pct_per_hour: 0.04,
        },
        Account {
            name: "acct-3",
            scale: 3.0e-6,
            base: [30_000.0, 20_000.0, 1_500_000.0, 250_000.0],
            drain_pct_per_hour: 0.0,
        },
        Account {
            name: "acct-4",
            scale: 5.0e-6,
            base: [60_000.0, 30_000.0, 2_000_000.0, 90_000.0],
            drain_pct_per_hour: 0.08,
        },
        Account {
            name: "acct-5",
            scale: 7.0e-6,
            base: [50_000.0, 25_000.0, 1_200_000.0, 120_000.0],
            drain_pct_per_hour: 0.0,
        },
        Account {
            name: "acct-6",
            scale: 4.5e-6,
            base: [100_000.0, 40_000.0, 2_500_000.0, 70_000.0],
            drain_pct_per_hour: 0.0,
        },
    ]
}

/// The synthetic capacity of the fleet's account `name`.
fn scale_of(name: &str) -> f64 {
    fleet()
        .into_iter()
        .find(|account| account.name == name)
        .map(|account| account.scale)
        .expect("an account of the fleet")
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

/// `hours` hourly increments of each account: one hour in four idle, the
/// others served; the movement is the meter's (scale × weighted tokens) plus
/// the drain plus reading noise. With `same_mix` every account has the first
/// account's base mix.
fn increments(
    accounts: &[Account],
    hours: i64,
    variation: Variation,
    same_mix: bool,
    seed: u64,
) -> Vec<MeterIncrement> {
    let mut random = Lcg(seed);
    let mut out = Vec::new();
    for account in accounts {
        let base = if same_mix {
            accounts[0].base
        } else {
            account.base
        };
        for hour in 0..hours {
            let idle = hour % 4 == 3;
            let volume = (0.6 * random.next_unit()).exp();
            let mut tokens = [0.0; 4];
            if !idle {
                for (kind, count) in tokens.iter_mut().enumerate() {
                    let factor = match variation {
                        Variation::PerKind => (0.6 * random.next_unit()).exp(),
                        Variation::VolumeOnly => volume,
                        Variation::VolumeWithCountingNoise => {
                            volume * (1.0 + 0.01 * random.next_unit())
                        }
                    };
                    *count = (base[kind] * factor).round();
                }
            }
            let meter: f64 = tokens.iter().zip(TRUE_WEIGHTS).map(|(t, w)| t * w).sum();
            let movement = account.scale * meter
                + account.drain_pct_per_hour
                + NOISE_PCT / 2.0 * random.next_unit();
            out.push(MeterIncrement {
                account: account.name.to_string(),
                start_ms: T0_MS + hour * HOUR_MS,
                end_ms: T0_MS + (hour + 1) * HOUR_MS,
                movement_pct: movement,
                tokens,
            });
        }
    }
    out
}

/// The fit recovers each kind's weight within its stated spread (the 90%
/// bootstrap half-width), the spread is tight enough to mean something, and
/// each account's scale and drain come out as injected.
#[test]
fn the_fit_recovers_each_kinds_weight_within_its_spread() {
    let fleet = fleet();
    let fit = meter_weights::fit(&increments(&fleet, 21 * 24, Variation::PerKind, false, 7))
        .expect("a fleet with varied mixes is fitted");
    for kind in TokenKind::ALL {
        let truth = TRUE_WEIGHTS[kind.index()];
        let fitted = fit.weight(kind).expect("every kind was served");
        assert!(
            (fitted.weight - truth).abs() <= fitted.spread.max(1e-9),
            "{}: fitted {} ± {}, true {truth}",
            kind.as_str(),
            fitted.weight,
            fitted.spread
        );
        if kind != TokenKind::Input {
            assert!(
                fitted.spread < 0.1 * truth,
                "{}: the spread {} is not informative",
                kind.as_str(),
                fitted.spread
            );
        }
    }
    assert_eq!(fit.weight(TokenKind::Input).unwrap().weight, 1.0);
    assert!(fit.separation >= MIN_SEPARATION, "{}", fit.separation);
    assert_eq!(fit.replicas, meter_weights::BOOTSTRAP_REPLICAS);
    for (account, scale) in fleet.iter().zip(&fit.accounts) {
        assert_eq!(account.name, scale.account);
        let truth = account.scale * 1e6;
        assert!(
            (scale.pct_per_million - truth).abs() / truth < 0.02,
            "{}: scale {} vs {truth}",
            account.name,
            scale.pct_per_million
        );
        let drain = scale.drain_pct_per_hour.expect("idle hours estimate the drain");
        assert!(
            (drain - account.drain_pct_per_hour).abs() < NOISE_PCT,
            "{}: drain {drain} vs {}",
            account.name,
            account.drain_pct_per_hour
        );
    }
    // Every fourth hour is idle and estimates the drain; none is fitted.
    assert_eq!(fit.exclusions.idle, fleet.len() * 21 * 6);
    assert_eq!(fit.increments, fleet.len() * 21 * 18);
}

/// Vacuity guard: the fleet's mixes differ enough that a fit ignoring the
/// kinds (every token counted as an input) misses the meter by far more than
/// the reading noise, while the fit by kind is within it.
#[test]
fn a_fit_that_ignores_the_kinds_misses_the_meter() {
    let data = increments(&fleet(), 21 * 24, Variation::PerKind, false, 7);
    let by_kind = meter_weights::fit(&data).expect("fitted");
    let blind: Vec<MeterIncrement> = data
        .iter()
        .map(|increment| MeterIncrement {
            tokens: [increment.tokens.iter().sum(), 0.0, 0.0, 0.0],
            ..increment.clone()
        })
        .collect();
    let blind = meter_weights::fit(&blind).expect("a one-kind fit has nothing to separate");
    assert!(blind.weight(TokenKind::Output).is_none());
    assert!(
        by_kind.rms_residual_pct < NOISE_PCT,
        "{}",
        by_kind.rms_residual_pct
    );
    assert!(
        blind.rms_residual_pct > 10.0 * by_kind.rms_residual_pct,
        "kind-blind {} vs by kind {}",
        blind.rms_residual_pct,
        by_kind.rms_residual_pct
    );
}

/// Negative control: when every increment of every account has one mix, only
/// the volume varying, the kinds cannot be told apart, and the fit is refused,
/// not reported. Counting noise of 1% does not make the mix informative.
#[test]
fn a_fit_on_one_mix_only_is_refused() {
    for variation in [Variation::VolumeOnly, Variation::VolumeWithCountingNoise] {
        let result = meter_weights::fit(&increments(&fleet(), 21 * 24, variation, true, 11));
        assert!(
            matches!(result, Err(FitRefusal::NotSeparable { .. })),
            "{result:?}"
        );
    }
}

/// Negative control: accounts whose mixes differ from each other but never
/// vary between their own increments cannot separate the kinds either, since
/// each account's capacity is its own; the fit is refused.
#[test]
fn accounts_that_differ_only_by_their_constant_mix_are_refused() {
    let result = meter_weights::fit(&increments(
        &fleet(),
        21 * 24,
        Variation::VolumeOnly,
        false,
        13,
    ));
    assert!(
        matches!(result, Err(FitRefusal::NotSeparable { .. })),
        "{result:?}"
    );
}

/// The minimum data: one account, or too few usable increments, is refused;
/// an account with too few usable increments is left out and counted.
#[test]
fn too_little_data_is_refused() {
    let fleet = fleet();
    let one = meter_weights::fit(&increments(
        &fleet[..1],
        21 * 24,
        Variation::PerKind,
        false,
        3,
    ));
    assert_eq!(one, Err(FitRefusal::TooFewAccounts { have: 1, need: 2 }));
    // Two accounts of 12 hours each: 9 served hours apiece.
    let short = meter_weights::fit(&increments(&fleet[..2], 12, Variation::PerKind, false, 3));
    assert_eq!(
        short,
        Err(FitRefusal::TooFewIncrements { have: 18, need: 30 })
    );
    // A third account with only 4 hours (3 served) is thin.
    let mut data = increments(&fleet[..2], 21 * 24, Variation::PerKind, false, 3);
    data.extend(increments(&fleet[2..3], 4, Variation::PerKind, false, 5));
    let fit = meter_weights::fit(&data).expect("two full accounts suffice");
    assert_eq!(fit.exclusions.thin_accounts, 1);
    assert_eq!(fit.accounts.len(), 2);
}

/// Drain: increments whose movement is mostly drain are dropped and counted,
/// and the weights still come out within twice their spread (the check here is
/// the drain's, not the spread's calibration, which the first test holds to
/// the 90% half-width: a 90% band misses one weight in ten by chance).
#[test]
fn drain_dominated_increments_are_dropped() {
    let fleet = fleet();
    // acct-2 serves a hundredth of its usual traffic one hour in five, so the
    // drain is most of those hours' movement.
    let mut data = increments(&fleet, 21 * 24, Variation::PerKind, false, 17);
    for (index, increment) in data.iter_mut().enumerate() {
        if increment.account == "acct-2" && index % 5 == 0 && increment.tokens[0] > 0.0 {
            let meter: f64 = increment.tokens.iter().zip(TRUE_WEIGHTS).map(|(t, w)| t * w).sum();
            increment.tokens.iter_mut().for_each(|count| *count = (*count / 100.0).round());
            increment.movement_pct -= fleet[1].scale * meter * 0.99;
        }
    }
    let fit = meter_weights::fit(&data).expect("fitted");
    assert!(fit.exclusions.drain_dominated > 0, "{:?}", fit.exclusions);
    for kind in TokenKind::ALL {
        let truth = TRUE_WEIGHTS[kind.index()];
        let fitted = fit.weight(kind).unwrap();
        assert!(
            (fitted.weight - truth).abs() <= 2.0 * fitted.spread,
            "{}: {} ± {} vs {truth}",
            kind.as_str(),
            fitted.weight,
            fitted.spread
        );
    }
}

/// A kind no account was served (OpenAI reports no cache write) has no
/// weight, and the others are still fitted.
#[test]
fn a_kind_never_served_has_no_weight() {
    let mut data = increments(&fleet(), 21 * 24, Variation::PerKind, false, 19);
    for increment in &mut data {
        let creation = increment.tokens[TokenKind::CacheCreation.index()];
        increment.tokens[TokenKind::CacheCreation.index()] = 0.0;
        // The movement the removed writes made goes with them.
        let removed = creation * TRUE_WEIGHTS[TokenKind::CacheCreation.index()];
        increment.movement_pct -= scale_of(&increment.account) * removed;
    }
    let fit = meter_weights::fit(&data).expect("fitted");
    assert!(fit.weight(TokenKind::CacheCreation).is_none());
    // Within twice the spread, as in the drain test.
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
    let mut data = increments(&fleet(), 21 * 24, Variation::PerKind, false, 23);
    for increment in &mut data {
        let reads = increment.tokens[TokenKind::CacheRead.index()];
        let shift = NEGATIVE - TRUE_WEIGHTS[TokenKind::CacheRead.index()];
        increment.movement_pct += scale_of(&increment.account) * shift * reads;
    }
    // Vacuity guard: every served hour still moves the window, so the
    // refusal is the weight's, not a lack of usable increments.
    assert!(
        data.iter()
            .filter(|increment| increment.tokens.iter().any(|count| *count > 0.0))
            .all(|increment| increment.movement_pct > 0.0)
    );
    let result = meter_weights::fit(&data);
    assert!(
        matches!(
            result,
            Err(FitRefusal::NegativeWeight { kind: "cache_read", weight }) if (weight - NEGATIVE).abs() < 0.005
        ),
        "{result:?}"
    );
}

/// A pool that was never served uncached input has no reference kind, and is
/// refused.
#[test]
fn a_pool_without_uncached_input_is_refused() {
    let mut data = increments(&fleet(), 21 * 24, Variation::PerKind, false, 29);
    for increment in &mut data {
        increment.tokens[TokenKind::Input.index()] = 0.0;
    }
    assert_eq!(meter_weights::fit(&data), Err(FitRefusal::NoInputServed));
}
