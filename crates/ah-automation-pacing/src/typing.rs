// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Typing-cadence sampler — the M7 deliverable.
//!
//! The model assumes ~5 characters per word (the standard WPM
//! convention) and samples inter-keystroke delays from a log-normal
//! distribution so the tail is heavier on the slow side, matching
//! measured human typing.
//!
//! ```rust
//! use ah_automation_pacing::typing::{Preset, TypingCadence};
//! use rand::rngs::StdRng;
//! use rand::SeedableRng;
//!
//! let cadence = TypingCadence::preset(Preset::Thoughtful);
//! let mut rng = StdRng::seed_from_u64(42);
//! let ms = cadence.sample_inter_keystroke_ms(&mut rng);
//! assert!(ms < 5_000);
//! ```
//!
//! ## Math
//!
//! Given `target_wpm` and the 5-chars-per-word convention, the target
//! mean inter-keystroke delay is
//!
//! ```text
//! mean_ms = 60_000 / (target_wpm * 5)
//! ```
//!
//! The standard deviation is `mean_ms * jitter`. The log-normal
//! parameters `(mu, sigma)` are derived so that the resulting
//! distribution has those moments:
//!
//! ```text
//! sigma^2 = ln(1 + jitter^2)
//! mu      = ln(mean_ms) - sigma^2 / 2
//! delay   = exp(N(mu, sigma))
//! ```
//!
//! That gives
//!
//! ```text
//! E[delay]   = exp(mu + sigma^2 / 2)              = mean_ms
//! Var[delay] = (exp(sigma^2) - 1) * exp(2*mu + sigma^2)
//!            = (exp(sigma^2) - 1) * mean_ms^2
//!            = jitter^2 * mean_ms^2
//! ```
//!
//! Punctuation and inter-word pauses are sampled from independent
//! uniform `(min, max)` ranges that get added on top of the per-
//! keystroke delay by the caller (the typing-glue layer in the JS
//! host or AMPA SDK chooses when to apply them based on the typed
//! character).
//!
//! ## RNG
//!
//! All samplers take any `rand::Rng + ?Sized`. Tests pass a seeded
//! `StdRng` (`SeedableRng::seed_from_u64`) so distributions reproduce
//! bit-for-bit; production callers use `rand::thread_rng()`.

use rand::Rng;
use rand_distr::{Distribution, LogNormal, Uniform};

/// Named presets covering the typing rhythms an automation script is
/// most likely to want. Each variant maps to a fixed
/// [`TypingCadence`] via [`TypingCadence::preset`]. Callers that need
/// to deviate can construct the struct literal directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    /// Slow, deliberate, mid-typo-rate — drafting a thoughtful reply.
    Thoughtful,
    /// Fast and confident — power-user typing into a search box.
    Quick,
    /// Lower wpm, higher jitter, more punctuation pauses — phone-style.
    Texting,
    /// Slowest, very low jitter and typo rate — copy-editing pass.
    Careful,
}

/// Inter-keystroke timing model.
///
/// All fields are public so callers can spread a preset and override
/// a single dimension without going through a builder.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TypingCadence {
    /// Target words per minute. The chars-per-minute the sampler
    /// derives uses the standard 5-chars-per-word convention.
    pub target_wpm: f64,
    /// Standard-deviation-as-fraction-of-target. Must lie in
    /// `0.0..1.0`; values outside that range are clamped at sample
    /// time. `0.0` yields a deterministic delay.
    pub jitter: f64,
    /// Probability that a given character should be preceded by a
    /// transient backspace-and-retype. Read by
    /// [`TypingCadence::should_insert_typo`]; the JS glue layer
    /// decides what character to mistype and when to correct it.
    pub typo_rate: f64,
    /// `(min_ms, max_ms)` range for the extra pause after a
    /// punctuation character (`.`, `,`, `!`, `?`, …). The glue layer
    /// decides which characters count.
    pub punctuation_pause_ms: (u32, u32),
    /// `(min_ms, max_ms)` range for the extra pause between words.
    pub inter_word_pause_ms: (u32, u32),
}

impl TypingCadence {
    /// Pick a preset.
    pub const fn preset(p: Preset) -> Self {
        match p {
            Preset::Thoughtful => Self {
                target_wpm: 55.0,
                jitter: 0.30,
                typo_rate: 0.005,
                punctuation_pause_ms: (150, 400),
                inter_word_pause_ms: (80, 220),
            },
            Preset::Quick => Self {
                target_wpm: 85.0,
                jitter: 0.20,
                typo_rate: 0.002,
                punctuation_pause_ms: (80, 200),
                inter_word_pause_ms: (40, 120),
            },
            Preset::Texting => Self {
                target_wpm: 45.0,
                jitter: 0.40,
                typo_rate: 0.010,
                punctuation_pause_ms: (100, 300),
                inter_word_pause_ms: (120, 350),
            },
            Preset::Careful => Self {
                target_wpm: 40.0,
                jitter: 0.15,
                typo_rate: 0.001,
                punctuation_pause_ms: (200, 500),
                inter_word_pause_ms: (150, 350),
            },
        }
    }

    /// Target mean inter-keystroke delay in milliseconds. Exposed for
    /// tests and for the JS port that mirrors this math; not for use
    /// as a delay directly (the sampler's output has the right
    /// jitter).
    pub fn mean_ms(&self) -> f64 {
        // 60_000 ms/min divided by (target_wpm * 5 chars/word).
        60_000.0 / (self.target_wpm * 5.0)
    }

    fn sanitized_jitter(&self) -> f64 {
        // `LogNormal::new` rejects `sigma == 0`; clamp to a very small
        // value so callers can ask for a deterministic stream without
        // tripping the constructor. We also defensively cap at 0.99
        // because `jitter >= 1.0` blows the tail up to numbers the
        // JS glue can't reasonably consume.
        self.jitter.clamp(1e-6, 0.99)
    }

    /// Sample one inter-keystroke delay in milliseconds.
    ///
    /// Returns a `u32` because the downstream Playwright API takes an
    /// integer millisecond delay. Capped at `60_000` ms to keep a
    /// very-rare extreme tail sample from stalling a script for
    /// minutes — that ceiling is far above any plausible per-key
    /// delay and was picked so the cap fires for `< 1` in `10^9`
    /// samples even on the noisiest preset.
    pub fn sample_inter_keystroke_ms<R: Rng + ?Sized>(&self, rng: &mut R) -> u32 {
        let mean = self.mean_ms();
        let jitter = self.sanitized_jitter();
        // Log-normal parameterised so E[X] = mean, Var[X] = (jitter*mean)^2.
        let sigma_sq = (1.0 + jitter * jitter).ln();
        let sigma = sigma_sq.sqrt();
        let mu = mean.ln() - sigma_sq / 2.0;
        // unwrap: sigma > 0 because jitter is clamped to >= 1e-6,
        // and mu is finite because mean > 0 for any positive WPM.
        let dist = LogNormal::new(mu, sigma).expect("log-normal parameters valid by construction");
        let sample: f64 = dist.sample(rng);
        clamp_ms(sample)
    }

    /// Coin-flip whether the next character should be preceded by a
    /// transient mistype. Caller decides what character to insert and
    /// when to backspace.
    pub fn should_insert_typo<R: Rng + ?Sized>(&self, rng: &mut R) -> bool {
        let rate = self.typo_rate.clamp(0.0, 1.0);
        if rate <= 0.0 {
            return false;
        }
        rng.gen::<f64>() < rate
    }

    /// Sample an extra pause to add after a punctuation character.
    pub fn sample_punctuation_pause_ms<R: Rng + ?Sized>(&self, rng: &mut R) -> u32 {
        sample_uniform_range(rng, self.punctuation_pause_ms)
    }

    /// Sample an extra pause to add between words.
    pub fn sample_inter_word_pause_ms<R: Rng + ?Sized>(&self, rng: &mut R) -> u32 {
        sample_uniform_range(rng, self.inter_word_pause_ms)
    }
}

fn clamp_ms(sample: f64) -> u32 {
    if !sample.is_finite() || sample <= 0.0 {
        // Floor at 1ms — a 0ms delay loses the "human" signal entirely
        // and is also rejected by some keyboard-event sinks.
        1
    } else if sample >= 60_000.0 {
        60_000
    } else {
        sample as u32
    }
}

fn sample_uniform_range<R: Rng + ?Sized>(rng: &mut R, range: (u32, u32)) -> u32 {
    let (lo, hi) = range;
    if hi <= lo {
        return lo;
    }
    // Uniform is half-open `[lo, hi)`; for typical operator-friendly
    // ranges this matches what callers expect from "min/max in ms".
    let dist = Uniform::new(lo, hi);
    dist.sample(rng)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    /// 10k samples is large enough that ±5% sample-mean tolerance is
    /// well outside three standard errors for any of the presets and
    /// will not flake. See the module-level math comment for the
    /// closed-form expectation.
    const N_SAMPLES: usize = 10_000;
    const MEAN_TOLERANCE: f64 = 0.05;
    const STDDEV_TOLERANCE: f64 = 0.15;
    const TYPO_TOLERANCE: f64 = 0.20;

    fn sample_inter_keystroke_vec(cadence: TypingCadence, seed: u64) -> Vec<f64> {
        let mut rng = StdRng::seed_from_u64(seed);
        (0..N_SAMPLES)
            .map(|_| cadence.sample_inter_keystroke_ms(&mut rng) as f64)
            .collect()
    }

    fn mean(values: &[f64]) -> f64 {
        values.iter().copied().sum::<f64>() / values.len() as f64
    }

    fn stddev(values: &[f64], mean: f64) -> f64 {
        let var = values
            .iter()
            .map(|v| {
                let d = v - mean;
                d * d
            })
            .sum::<f64>()
            / values.len() as f64;
        var.sqrt()
    }

    #[test]
    fn typing_cadence_thoughtful_distribution_mean_within_tolerance() {
        let cadence = TypingCadence::preset(Preset::Thoughtful);
        let samples = sample_inter_keystroke_vec(cadence, 0xDEAD_BEEF);
        let observed = mean(&samples);
        let expected = cadence.mean_ms();
        let diff = (observed - expected).abs() / expected;
        assert!(
            diff <= MEAN_TOLERANCE,
            "thoughtful mean {observed:.3} ms diverges from expected {expected:.3} ms by {:.2}% (tolerance {:.0}%)",
            diff * 100.0,
            MEAN_TOLERANCE * 100.0,
        );
    }

    #[test]
    fn typing_cadence_thoughtful_distribution_stddev_within_tolerance() {
        let cadence = TypingCadence::preset(Preset::Thoughtful);
        let samples = sample_inter_keystroke_vec(cadence, 0xC0FFEE);
        let observed_mean = mean(&samples);
        let observed_stddev = stddev(&samples, observed_mean);
        let expected_stddev = cadence.mean_ms() * cadence.jitter;
        let diff = (observed_stddev - expected_stddev).abs() / expected_stddev;
        assert!(
            diff <= STDDEV_TOLERANCE,
            "thoughtful stddev {observed_stddev:.3} ms diverges from expected {expected_stddev:.3} ms by {:.2}% (tolerance {:.0}%)",
            diff * 100.0,
            STDDEV_TOLERANCE * 100.0,
        );
    }

    #[test]
    fn typing_cadence_quick_mean_higher_than_thoughtful() {
        // "Quick" should have a *lower* mean delay than "Thoughtful"
        // because higher WPM → fewer ms/char. The test name preserves
        // the wording from the milestone-spec verification entry even
        // though the comparison direction reads inverted.
        let thoughtful = TypingCadence::preset(Preset::Thoughtful);
        let quick = TypingCadence::preset(Preset::Quick);
        let thoughtful_samples = sample_inter_keystroke_vec(thoughtful, 1);
        let quick_samples = sample_inter_keystroke_vec(quick, 2);
        let thoughtful_mean = mean(&thoughtful_samples);
        let quick_mean = mean(&quick_samples);
        assert!(
            quick_mean < thoughtful_mean,
            "quick preset (mean {quick_mean:.3} ms) should be faster than thoughtful (mean {thoughtful_mean:.3} ms)",
        );
    }

    #[test]
    fn typing_cadence_seeded_repro() {
        let cadence = TypingCadence::preset(Preset::Texting);
        let seed = 0xA5A5_5A5A;
        let first = sample_inter_keystroke_vec(cadence, seed);
        let second = sample_inter_keystroke_vec(cadence, seed);
        assert_eq!(first, second, "same seed must reproduce identical sequence");

        // Different seed must produce a different sequence; otherwise
        // the test above would be vacuous and a bug in the sampler
        // (e.g. accidentally calling thread_rng) would slip through.
        let third = sample_inter_keystroke_vec(cadence, seed.wrapping_add(1));
        assert_ne!(
            first, third,
            "different seed must produce a different sequence",
        );
    }

    #[test]
    fn typo_rate_close_to_target() {
        let cadence = TypingCadence::preset(Preset::Texting);
        let mut rng = StdRng::seed_from_u64(0xFEED_FACE);
        let typo_count = (0..N_SAMPLES).filter(|_| cadence.should_insert_typo(&mut rng)).count();
        let observed = typo_count as f64 / N_SAMPLES as f64;
        let expected = cadence.typo_rate;
        let diff = (observed - expected).abs() / expected;
        assert!(
            diff <= TYPO_TOLERANCE,
            "observed typo rate {observed} diverges from expected {expected} by {:.2}% (tolerance {:.0}%)",
            diff * 100.0,
            TYPO_TOLERANCE * 100.0,
        );
    }

    #[test]
    fn presets_have_expected_constants() {
        // Guard the spec-pinned constants against accidental drift.
        let t = TypingCadence::preset(Preset::Thoughtful);
        assert_eq!(t.target_wpm, 55.0);
        assert_eq!(t.jitter, 0.30);
        assert_eq!(t.typo_rate, 0.005);
        assert_eq!(t.punctuation_pause_ms, (150, 400));
        assert_eq!(t.inter_word_pause_ms, (80, 220));

        let q = TypingCadence::preset(Preset::Quick);
        assert_eq!(q.target_wpm, 85.0);
        assert_eq!(q.jitter, 0.20);
        assert_eq!(q.typo_rate, 0.002);
        assert_eq!(q.punctuation_pause_ms, (80, 200));
        assert_eq!(q.inter_word_pause_ms, (40, 120));

        let x = TypingCadence::preset(Preset::Texting);
        assert_eq!(x.target_wpm, 45.0);
        assert_eq!(x.jitter, 0.40);
        assert_eq!(x.typo_rate, 0.010);
        assert_eq!(x.punctuation_pause_ms, (100, 300));
        assert_eq!(x.inter_word_pause_ms, (120, 350));

        let c = TypingCadence::preset(Preset::Careful);
        assert_eq!(c.target_wpm, 40.0);
        assert_eq!(c.jitter, 0.15);
        assert_eq!(c.typo_rate, 0.001);
        assert_eq!(c.punctuation_pause_ms, (200, 500));
        assert_eq!(c.inter_word_pause_ms, (150, 350));
    }

    #[test]
    fn punctuation_and_word_pauses_stay_in_range() {
        let cadence = TypingCadence::preset(Preset::Thoughtful);
        let mut rng = StdRng::seed_from_u64(0x1234_5678);
        for _ in 0..1_000 {
            let p = cadence.sample_punctuation_pause_ms(&mut rng);
            assert!(p >= cadence.punctuation_pause_ms.0);
            assert!(p < cadence.punctuation_pause_ms.1);
            let w = cadence.sample_inter_word_pause_ms(&mut rng);
            assert!(w >= cadence.inter_word_pause_ms.0);
            assert!(w < cadence.inter_word_pause_ms.1);
        }
    }

    #[test]
    fn zero_jitter_clamps_safely_and_does_not_panic() {
        // The struct literal lets callers ask for jitter = 0; the
        // LogNormal constructor would normally reject sigma = 0, so we
        // clamp upstream. Make sure that path returns something sane.
        let cadence = TypingCadence {
            target_wpm: 60.0,
            jitter: 0.0,
            typo_rate: 0.0,
            punctuation_pause_ms: (10, 20),
            inter_word_pause_ms: (10, 20),
        };
        let mut rng = StdRng::seed_from_u64(7);
        for _ in 0..100 {
            let sample = cadence.sample_inter_keystroke_ms(&mut rng);
            assert!(sample >= 1, "samples must respect the 1ms floor");
            assert!(sample <= 60_000);
        }
        // typo_rate == 0 must never insert typos.
        for _ in 0..1_000 {
            assert!(!cadence.should_insert_typo(&mut rng));
        }
    }
}
