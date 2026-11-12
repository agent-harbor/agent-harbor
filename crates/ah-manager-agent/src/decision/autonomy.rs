// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The autonomy-bias **curve** (Manager-Decision-Making M2).
//!
//! Per `specs/Manager-Agent.md` §"Autonomy bias", how freely the Manager
//! acts is governed by a configurable **autonomy bias** that is
//!
//! 1. **anchored to the developer's authoritative requirements** — read from the
//!    project spec files, never injected as content
//!    ([`AuthoritativeRequirements`](crate::decision::AuthoritativeRequirements));
//!    and
//! 2. **a curve over time** — the *effective* bias for a given decision grows
//!    with the **elapsed time since that feedback request was created** (defer
//!    early, become willing to decide after N hours).
//!
//! # Purity / determinism
//!
//! [`AutonomyCurve::bias_at`] is a **pure function** of the elapsed time it is
//! given — it never reads a wall clock. Callers pass the elapsed duration
//! explicitly (the system measures it once, from the request's recorded
//! `created_at`, at each heartbeat), so both the computation and the tests that
//! assert on it are fully deterministic, exactly as the initiative's
//! TEST-DETERMINISM note requires.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The autonomy-bias curve: a pure, configurable mapping from *elapsed time
/// since a feedback request was created* to an effective autonomy bias in
/// `0.0..=1.0`.
///
/// The curve is a clamped linear ramp with a defer window:
///
/// ```text
/// bias
///  ^
///  |                     ______________  plateau
///  |                    /
///  |                   /
///  |__________________/                  <- ramp over `ramp` seconds
///  | initial (defer)  ^
///  +------------------|----------------------> elapsed
///                   defer_for
/// ```
///
/// - For the first `defer_for`, the effective bias stays at `initial` (defer to
///   the human early).
/// - Over the next `ramp`, it rises linearly from `initial` to `plateau`.
/// - After `defer_for + ramp` it stays at `plateau` (willing to decide).
///
/// Three knobs (`initial`, `plateau`, `defer_for`+`ramp`) express the whole
/// spec-described behavior ("defer for the first hours, then become willing to
/// decide after ~3 hours") while remaining a single closed-form function.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AutonomyCurve {
    /// The bias while still within the defer window (early, low autonomy).
    /// Clamped into `0.0..=1.0`.
    pub initial: f64,
    /// The bias the curve plateaus at once fully ramped (willing to decide).
    /// Clamped into `0.0..=1.0`.
    pub plateau: f64,
    /// How long to hold at `initial` before the ramp begins.
    pub defer_for: Duration,
    /// How long the linear ramp from `initial` to `plateau` takes.
    pub ramp: Duration,
}

impl AutonomyCurve {
    /// The default curve: defer (bias `0.1`) for the first hour, then ramp over
    /// two hours to a willing-to-decide plateau (bias `0.9`) — i.e. by ~3 hours
    /// the Manager is willing to make the product decision and move on, matching
    /// the worked example in `specs/Manager-Agent.md` §Autonomy bias.
    pub fn default_curve() -> Self {
        Self {
            initial: 0.1,
            plateau: 0.9,
            defer_for: Duration::from_secs(60 * 60),
            ramp: Duration::from_secs(2 * 60 * 60),
        }
    }

    /// A **flat** curve that always returns `bias` regardless of elapsed time.
    /// Useful for a fixed-autonomy configuration (and as the neutral `0.5`
    /// placeholder MDM M0 used, now expressed as a degenerate curve).
    pub fn flat(bias: f64) -> Self {
        Self {
            initial: bias,
            plateau: bias,
            defer_for: Duration::ZERO,
            ramp: Duration::ZERO,
        }
    }

    /// The effective autonomy bias for a decision whose feedback request was
    /// created `elapsed` ago.
    ///
    /// Pure: depends only on `self` and `elapsed`. The result is always clamped
    /// into `0.0..=1.0`.
    pub fn bias_at(&self, elapsed: Duration) -> f64 {
        let initial = self.initial.clamp(0.0, 1.0);
        let plateau = self.plateau.clamp(0.0, 1.0);

        let e = elapsed.as_secs_f64();
        let defer = self.defer_for.as_secs_f64();
        let ramp = self.ramp.as_secs_f64();

        let raw = if e <= defer {
            initial
        } else if ramp <= 0.0 || e >= defer + ramp {
            plateau
        } else {
            let t = (e - defer) / ramp; // 0.0..1.0 across the ramp
            initial + (plateau - initial) * t
        };
        raw.clamp(0.0, 1.0)
    }

    /// The first whole millisecond of elapsed time at which [`bias_at`]
    /// reaches `bias`: the delay of the elapsed-time evaluation for a Manager
    /// that acts at that bias (`decision::timing`). `None` when the curve never
    /// reaches it, including for a non-finite bias or curve, or a time beyond
    /// `Duration`'s range.
    ///
    /// [`bias_at`]: Self::bias_at
    pub fn time_to_reach(&self, bias: f64) -> Option<Duration> {
        if !(bias.is_finite() && self.initial.is_finite() && self.plateau.is_finite()) {
            return None;
        }
        let initial = self.initial.clamp(0.0, 1.0);
        let plateau = self.plateau.clamp(0.0, 1.0);
        if initial >= bias {
            return Some(Duration::ZERO);
        }
        if plateau < bias {
            return None;
        }
        // On the ramp: initial + (plateau - initial) * t = bias, with t in
        // (0, 1], so the product cannot overflow the ramp.
        let on_ramp = if self.ramp.is_zero() {
            Duration::ZERO
        } else {
            self.ramp.mul_f64((bias - initial) / (plateau - initial))
        };
        // `bias_at` holds `initial` through the end of the defer window, and
        // the closed form rounds: start at the whole millisecond at or below
        // it and step to the first one that has reached the bias (a step or
        // two at most).
        let mut ms = u64::try_from(self.defer_for.checked_add(on_ramp)?.as_millis()).ok()?;
        for _ in 0..8 {
            if self.bias_at_ms(ms) >= bias {
                return Some(Duration::from_millis(ms));
            }
            ms = ms.checked_add(1)?;
        }
        None
    }

    /// The first point after `elapsed` at which the curve changes shape: the
    /// end of its defer window or the end of its ramp. The evaluation
    /// scheduler re-plans an item that deferred at this point
    /// (`specs/Manager-Agent.md` § The evaluation scheduler, "An evaluation
    /// that defers"). A curve without a ramp steps to its plateau just after
    /// the defer window, so its one change is the millisecond after it. `None`
    /// for a flat curve (`initial` equals `plateau`, after clamping), past the
    /// last change, or beyond `Duration`'s range.
    pub fn next_change_after(&self, elapsed: Duration) -> Option<Duration> {
        let initial = self.initial.clamp(0.0, 1.0);
        let plateau = self.plateau.clamp(0.0, 1.0);
        if !(initial.is_finite() && plateau.is_finite()) || initial == plateau {
            return None;
        }
        let changes = if self.ramp.is_zero() {
            [self.defer_for.checked_add(Duration::from_millis(1)), None]
        } else {
            [Some(self.defer_for), self.defer_for.checked_add(self.ramp)]
        };
        changes.into_iter().flatten().find(|change| *change > elapsed)
    }

    /// The effective bias for `elapsed_ms` milliseconds of elapsed time (the
    /// wire form the per-request decision state carries).
    pub fn bias_at_ms(&self, elapsed_ms: u64) -> f64 {
        self.bias_at(Duration::from_millis(elapsed_ms))
    }
}

impl Default for AutonomyCurve {
    fn default() -> Self {
        Self::default_curve()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-9, "expected {b}, got {a}");
    }

    #[test]
    fn defers_early_then_ramps_to_plateau() {
        let c = AutonomyCurve::default_curve();
        // Within the defer window → initial.
        approx(c.bias_at(Duration::ZERO), 0.1);
        approx(c.bias_at(Duration::from_secs(30 * 60)), 0.1);
        approx(c.bias_at(Duration::from_secs(60 * 60)), 0.1);
        // Midway through the 2h ramp (2h total elapsed = 1h into ramp) → halfway
        // between initial and plateau.
        approx(c.bias_at(Duration::from_secs(2 * 60 * 60)), 0.5);
        // After defer + ramp (3h) → plateau, and it stays there.
        approx(c.bias_at(Duration::from_secs(3 * 60 * 60)), 0.9);
        approx(c.bias_at(Duration::from_secs(10 * 60 * 60)), 0.9);
    }

    #[test]
    fn is_monotonic_non_decreasing() {
        let c = AutonomyCurve::default_curve();
        let mut prev = 0.0;
        for mins in (0..=240).step_by(5) {
            let b = c.bias_at(Duration::from_secs(mins * 60));
            assert!(b + 1e-12 >= prev, "curve dipped at {mins}m: {b} < {prev}");
            prev = b;
        }
    }

    #[test]
    fn flat_curve_is_constant() {
        let c = AutonomyCurve::flat(0.5);
        approx(c.bias_at(Duration::ZERO), 0.5);
        approx(c.bias_at(Duration::from_secs(9_999)), 0.5);
    }

    #[test]
    fn clamps_out_of_range_config() {
        let c = AutonomyCurve {
            initial: -3.0,
            plateau: 5.0,
            defer_for: Duration::ZERO,
            ramp: Duration::from_secs(100),
        };
        approx(c.bias_at(Duration::ZERO), 0.0);
        approx(c.bias_at(Duration::from_secs(1_000)), 1.0);
    }

    #[test]
    fn bias_at_ms_matches_duration() {
        let c = AutonomyCurve::default_curve();
        approx(
            c.bias_at_ms(2 * 60 * 60 * 1000),
            c.bias_at(Duration::from_secs(2 * 60 * 60)),
        );
    }

    #[test]
    fn next_change_is_the_end_of_the_defer_window_then_of_the_ramp() {
        let c = AutonomyCurve::default_curve();
        let hour = Duration::from_secs(60 * 60);
        assert_eq!(c.next_change_after(Duration::ZERO), Some(hour));
        assert_eq!(c.next_change_after(hour), Some(3 * hour), "strictly after");
        assert_eq!(c.next_change_after(2 * hour), Some(3 * hour));
        assert_eq!(c.next_change_after(3 * hour), None, "past the plateau");
        assert_eq!(
            AutonomyCurve::flat(0.5).next_change_after(Duration::ZERO),
            None
        );
        let step = AutonomyCurve {
            ramp: Duration::ZERO,
            ..c
        };
        assert_eq!(
            step.next_change_after(hour),
            Some(hour + Duration::from_millis(1)),
            "a step curve changes just after its defer window"
        );
        assert_eq!(
            step.next_change_after(hour + Duration::from_millis(1)),
            None
        );
    }

    #[test]
    fn zero_ramp_steps_to_plateau_after_defer() {
        let c = AutonomyCurve {
            initial: 0.2,
            plateau: 0.8,
            defer_for: Duration::from_secs(60),
            ramp: Duration::ZERO,
        };
        approx(c.bias_at(Duration::from_secs(60)), 0.2);
        approx(c.bias_at(Duration::from_secs(61)), 0.8);
    }
}
