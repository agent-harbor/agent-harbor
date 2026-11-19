// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The runway to rotation: how long until an account's window needs rotating,
//! at the rate the whole fleet is using it now (`specs/Account-Limits-
//! Dashboard.md` AL-AREQ13 and § Runway; `specs/Session-Viewer-Status-Bar.md`
//! SVSB-AREQ7).
//!
//! The ETA of [`crate::pacing`] extends the burn since the window opened; the
//! runway extends the burn of the **last 30 minutes**, so it follows a change
//! of pace at once, and it reads the observations of **every device** (the
//! hub's `account_limit_observations`, merged), not one session's: another
//! device's session starting on the same account shortens it.
//!
//! The functions are pure (no I/O, no clock but `now_ms`), so the server, the
//! CLI and the tests evaluate one rule; clients render what the server
//! serves and hold no rate rule of their own.
//!
//! ```text
//! rate     = decayed mean of delta(used_percent) / delta(t) over the
//!            observations of the last 30 minutes (half-life 10 minutes;
//!            a window that reset restarts it)
//! point    = 100 %  (the proxy switches accounts on the limit's 429)
//! runway   = (point - u) / rate
//! ```
//!
//! **The decayed mean.** For consecutive observations `a`, `b` of one window
//! (oldest first) with `dt = b.t - a.t > 0` and `du = b.u - a.u`, the pair
//! weighs `w = 0.5 ^ ((now - b.t) / half_life)`, and
//!
//! ```text
//! rate = sum(w * du) / sum(w * dt)
//! ```
//!
//! which is the time-weighted slope with recent movement counting more; with
//! one constant slope it is that slope whatever the weights are.

use serde::{Deserialize, Serialize};

use crate::five_hour_limit::FiveHourLimitState;
use crate::model::WindowKind;
use crate::pacing::{PacingWindow, binding_windows, is_depleted};

/// How far back the burn rate reads observations: 30 minutes.
pub const RUNWAY_LOOKBACK_MS: i64 = 30 * 60 * 1_000;

/// The half-life of an observation's weight: 10 minutes.
pub const RUNWAY_HALF_LIFE_MS: i64 = 10 * 60 * 1_000;

/// The share at which the proxy switches accounts: the limit's `429`
/// (`specs/Remote-LLM-Proxy-Account-Selection.md` § Runtime switching and
/// wait-out).
pub const RUNWAY_POINT_PERCENT: f64 = 100.0;

/// One observation of a window, as the burn rate reads it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BurnSample {
    /// Skew-corrected observation time, Unix milliseconds.
    pub at_ms: i64,
    /// Used share, 0-100.
    pub used_percent: f64,
    /// The reset time the observation named, when it did: an observation made
    /// at or after the previous one's reset time starts a new window.
    pub reset_at_ms: Option<i64>,
}

/// The burn rate of one window in percentage points per millisecond, from its
/// observations at `now_ms` (see the module documentation).
///
/// `None` when the rate is not known: fewer than two observations in the last
/// 30 minutes of the current window (a reset restarts it), or none of them
/// at distinct times. `Some(0.0)` when the window did not move.
pub fn burn_rate_pct_per_ms(samples: &[BurnSample], now_ms: i64) -> Option<f64> {
    let mut recent: Vec<BurnSample> = samples
        .iter()
        .copied()
        .filter(|sample| {
            sample.used_percent.is_finite()
                && sample.at_ms <= now_ms
                && now_ms.saturating_sub(sample.at_ms) <= RUNWAY_LOOKBACK_MS
        })
        .collect();
    recent.sort_by_key(|sample| sample.at_ms);
    // A window that reset restarts the rate: the last reset between two
    // consecutive observations cuts everything before it. A drop of the used
    // share is a reset, and so is an observation made after the previous
    // one's reset time.
    let restart = recent
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| {
            let (previous, current) = (&pair[0], &pair[1]);
            current.used_percent < previous.used_percent
                || previous.reset_at_ms.is_some_and(|reset| current.at_ms >= reset)
        })
        .map(|(index, _)| index + 1)
        .next_back()
        .unwrap_or(0);
    let current_window = &recent[restart..];
    let (mut moved, mut elapsed) = (0.0_f64, 0.0_f64);
    for pair in current_window.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let dt = (b.at_ms - a.at_ms) as f64;
        if dt <= 0.0 {
            continue;
        }
        let age = now_ms.saturating_sub(b.at_ms) as f64;
        let weight = 0.5_f64.powf(age / RUNWAY_HALF_LIFE_MS as f64);
        moved += weight * (b.used_percent - a.used_percent);
        elapsed += weight * dt;
    }
    (elapsed > 0.0).then(|| moved / elapsed)
}

/// How a window's runway reads, in classes; the states mirror the ETA's
/// ([`crate::pacing::LimitEtaState`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunwayState {
    /// At the fleet's current rate the window reaches the limit before it
    /// resets, at [`Runway::at_ms`].
    ExhaustsAt,
    /// The window resets first.
    NotBeforeReset,
    /// The window is depleted: limited until [`Runway::at_ms`], its reset,
    /// when known.
    Limited,
    /// No movement in the last 30 minutes: nothing to project.
    Idle,
    /// Fewer than two observations in the last 30 minutes, or no share.
    Unknown,
}

impl RunwayState {
    /// The served spelling (`exhausts_at`, `not_before_reset`, `limited`,
    /// `idle`, `unknown`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExhaustsAt => "exhausts_at",
            Self::NotBeforeReset => "not_before_reset",
            Self::Limited => "limited",
            Self::Idle => "idle",
            Self::Unknown => "unknown",
        }
    }
}

/// A window's runway at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Runway {
    /// The class.
    pub state: RunwayState,
    /// For `exhausts_at`, the projected exhaustion; for `limited`, the reset
    /// the limit holds until (`None` when none is known). Unix milliseconds.
    pub at_ms: Option<i64>,
    /// The fleet's burn rate of the window in percentage points per hour,
    /// when it is known (`0.0` for `idle`).
    pub rate_pct_per_hour: Option<f64>,
}

const MS_PER_HOUR: f64 = 3_600_000.0;

/// The runway of `window` at `now_ms` from the observations of the window
/// (`samples`, every device, any order).
pub fn window_runway(window: &PacingWindow<'_>, samples: &[BurnSample], now_ms: i64) -> Runway {
    let rate = burn_rate_pct_per_ms(samples, now_ms);
    let rate_pct_per_hour = rate.map(|rate| rate * MS_PER_HOUR);
    let runway = |state, at_ms| Runway {
        state,
        at_ms,
        rate_pct_per_hour,
    };
    if is_depleted(window) {
        return runway(RunwayState::Limited, window.reset_at_ms);
    }
    let used = window.used_percent.filter(|used| used.is_finite());
    let (Some(used), Some(rate)) = (used, rate) else {
        return runway(RunwayState::Unknown, None);
    };
    if rate <= 0.0 {
        return Runway {
            state: RunwayState::Idle,
            at_ms: None,
            rate_pct_per_hour: Some(0.0),
        };
    }
    let remaining_ms = ((RUNWAY_POINT_PERCENT - used.max(0.0)) / rate).round();
    // An `f64` to `i64` cast saturates.
    let exhausts_at_ms = now_ms.saturating_add(remaining_ms as i64);
    match window.reset_at_ms {
        Some(reset_at_ms) if exhausts_at_ms >= reset_at_ms => {
            runway(RunwayState::NotBeforeReset, None)
        }
        _ => runway(RunwayState::ExhaustsAt, Some(exhausts_at_ms)),
    }
}

/// The observations of each account-wide window the runway reads.
#[derive(Debug, Clone, Copy, Default)]
pub struct RunwaySamples<'a> {
    /// The account-wide `rolling_5h` window's.
    pub rolling_5h: &'a [BurnSample],
    /// The account-wide `weekly` window's.
    pub weekly: &'a [BurnSample],
}

/// The runways of an account's account-wide `rolling_5h` and `weekly`
/// windows, and which one binds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Runways {
    /// The account-wide `rolling_5h` window's.
    pub rolling_5h: Option<Runway>,
    /// The account-wide `weekly` window's.
    pub weekly: Option<Runway>,
    /// The window with the earliest `exhausts_at`; `None` when no window
    /// exhausts before its reset.
    pub binding: Option<WindowKind>,
}

/// [`Runways`] of `windows` (as served) at `now_ms`, given the state of the
/// account's 5-hour limit: an absent limit has no 5-hour runway (milestone
/// AL48). `None` for a window the account does not report.
pub fn runways_with(
    windows: &[PacingWindow<'_>],
    samples: RunwaySamples<'_>,
    now_ms: i64,
    five_hour_limit: FiveHourLimitState,
) -> Runways {
    let windows = binding_windows(windows, five_hour_limit);
    let of = |kind: WindowKind, samples: &[BurnSample]| {
        windows
            .iter()
            .find(|window| window.kind == kind && window.scope.is_empty())
            .map(|window| window_runway(window, samples, now_ms))
    };
    let rolling_5h = of(WindowKind::Rolling5h, samples.rolling_5h);
    let weekly = of(WindowKind::Weekly, samples.weekly);
    let exhausting = |runway: &Option<Runway>| {
        runway
            .filter(|runway| runway.state == RunwayState::ExhaustsAt)
            .and_then(|runway| runway.at_ms)
    };
    let binding = match (exhausting(&rolling_5h), exhausting(&weekly)) {
        (Some(five_hour), Some(week)) => Some(if week < five_hour {
            WindowKind::Weekly
        } else {
            WindowKind::Rolling5h
        }),
        (Some(_), None) => Some(WindowKind::Rolling5h),
        (None, Some(_)) => Some(WindowKind::Weekly),
        (None, None) => None,
    };
    Runways {
        rolling_5h,
        weekly,
        binding,
    }
}

#[cfg(test)]
mod tests {
    //! Independently computed literals: each expected figure is worked out by
    //! hand in the test, never by calling the rule under test.

    use super::*;
    use crate::model::WindowStatus;

    const MIN: i64 = 60_000;
    const NOW: i64 = 1_800_000_000_000;

    fn sample(minutes_ago: i64, used: f64) -> BurnSample {
        BurnSample {
            at_ms: NOW - minutes_ago * MIN,
            used_percent: used,
            reset_at_ms: None,
        }
    }

    fn window(used: f64, reset_in_minutes: Option<i64>) -> PacingWindow<'static> {
        PacingWindow {
            kind: WindowKind::Rolling5h,
            scope: "",
            used_percent: Some(used),
            status: WindowStatus::Ok,
            reset_at_ms: reset_in_minutes.map(|minutes| NOW + minutes * MIN),
            window_seconds: None,
        }
    }

    #[test]
    fn a_constant_slope_is_the_rate_whatever_the_weights() {
        // 10 % at 20 min ago, 20 % at 10 min ago, 30 % now: 10 points per 10
        // minutes = 1 point per minute = 60 points per hour.
        let samples = [sample(20, 10.0), sample(10, 20.0), sample(0, 30.0)];
        let rate = burn_rate_pct_per_ms(&samples, NOW).expect("a rate");
        assert!((rate * MS_PER_HOUR - 60.0).abs() < 1e-9, "{rate}");
    }

    #[test]
    fn recent_movement_counts_more_than_old() {
        // 0 % at 30 min ago, 0 % at 10 min ago (idle for 20 min), then 10 %
        // now:
        // pair 1: du 0, dt 20 min, weight 0.5^(10/10) = 0.5;
        // pair 2: du 10, dt 10 min, weight 0.5^0 = 1.
        // rate = (0.5*0 + 1*10) / (0.5*20 + 1*10) = 10 / 20 = 0.5 per minute;
        // an unweighted mean would read 10 / 30.
        let samples = [sample(30, 0.0), sample(10, 0.0), sample(0, 10.0)];
        let expected_per_minute = 0.5;
        let rate = burn_rate_pct_per_ms(&samples, NOW).expect("a rate");
        assert!((rate * MIN as f64 - expected_per_minute).abs() < 1e-12);
    }

    #[test]
    fn a_window_that_reset_restarts_the_rate() {
        // 60 % at 25 min ago, 90 % at 15 min ago, then the window reset: 2 %
        // at 5 min ago and 4 % now. Only the new window counts: 2 points in
        // 5 minutes = 0.4 per minute = 24 per hour. Read across the reset the
        // rate would have been negative.
        let samples = [
            sample(25, 60.0),
            sample(15, 90.0),
            sample(5, 2.0),
            sample(0, 4.0),
        ];
        let rate = burn_rate_pct_per_ms(&samples, NOW).expect("a rate");
        assert!((rate * MS_PER_HOUR - 24.0).abs() < 1e-9, "{rate}");
    }

    #[test]
    fn an_observation_after_the_previous_ones_reset_time_starts_a_window() {
        let mut before = sample(20, 50.0);
        before.reset_at_ms = Some(NOW - 12 * MIN);
        // Used did not drop (a provider that kept reporting 50 right after the
        // reset), but the reset time passed: only the pair after counts.
        let samples = [before, sample(10, 50.0), sample(0, 51.0)];
        let rate = burn_rate_pct_per_ms(&samples, NOW).expect("a rate");
        // 1 point in 10 minutes = 6 per hour.
        assert!((rate * MS_PER_HOUR - 6.0).abs() < 1e-9, "{rate}");
    }

    #[test]
    fn observations_older_than_thirty_minutes_and_future_ones_are_ignored() {
        let samples = [sample(45, 0.0), sample(31, 5.0), sample(-5, 99.0)];
        assert_eq!(burn_rate_pct_per_ms(&samples, NOW), None);
        // The 30-minute edge is inside.
        let samples = [sample(30, 0.0), sample(0, 15.0)];
        let rate = burn_rate_pct_per_ms(&samples, NOW).expect("a rate");
        assert!((rate * MS_PER_HOUR - 30.0).abs() < 1e-9);
    }

    #[test]
    fn fewer_than_two_observations_is_unknown() {
        assert_eq!(burn_rate_pct_per_ms(&[], NOW), None);
        assert_eq!(burn_rate_pct_per_ms(&[sample(1, 10.0)], NOW), None);
        // Two observations of the same millisecond have no elapsed time.
        assert_eq!(
            burn_rate_pct_per_ms(&[sample(1, 10.0), sample(1, 12.0)], NOW),
            None
        );
    }

    #[test]
    fn the_runway_is_the_remaining_share_over_the_rate() {
        // 60 points per hour (one per minute) at 40 % used: 60 more points
        // take 60 minutes; the window resets in 180 minutes.
        let samples = [sample(10, 30.0), sample(0, 40.0)];
        let runway = window_runway(&window(40.0, Some(180)), &samples, NOW);
        assert_eq!(runway.state, RunwayState::ExhaustsAt);
        assert_eq!(runway.at_ms, Some(NOW + 60 * MIN));
        assert!((runway.rate_pct_per_hour.expect("rate") - 60.0).abs() < 1e-9);
    }

    #[test]
    fn a_window_that_resets_first_is_not_before_reset() {
        let samples = [sample(10, 30.0), sample(0, 40.0)];
        // Exhausts in 60 minutes, resets in 45.
        let runway = window_runway(&window(40.0, Some(45)), &samples, NOW);
        assert_eq!(runway.state, RunwayState::NotBeforeReset);
        assert_eq!(runway.at_ms, None);
    }

    #[test]
    fn idle_unknown_and_limited_states() {
        let idle = [sample(20, 40.0), sample(0, 40.0)];
        let runway = window_runway(&window(40.0, Some(180)), &idle, NOW);
        assert_eq!(runway.state, RunwayState::Idle);
        assert_eq!(runway.rate_pct_per_hour, Some(0.0));

        let runway = window_runway(&window(40.0, Some(180)), &[sample(1, 40.0)], NOW);
        assert_eq!(runway.state, RunwayState::Unknown);
        assert_eq!(runway.rate_pct_per_hour, None);

        let depleted = window(100.0, Some(90));
        let runway = window_runway(&depleted, &[sample(10, 90.0), sample(0, 100.0)], NOW);
        assert_eq!(runway.state, RunwayState::Limited);
        assert_eq!(runway.at_ms, Some(NOW + 90 * MIN));
    }

    #[test]
    fn the_binding_window_is_the_one_exhausting_first() {
        let five_hour = PacingWindow {
            kind: WindowKind::Rolling5h,
            ..window(40.0, Some(240))
        };
        let weekly = PacingWindow {
            kind: WindowKind::Weekly,
            ..window(96.0, Some(6 * 24 * 60))
        };
        // 5-hour: 1 point/min at 40 % exhausts in 60 minutes.
        let five = [sample(10, 30.0), sample(0, 40.0)];
        // Weekly: 0.2 point/min at 96 % exhausts in 20 minutes.
        let week = [sample(10, 94.0), sample(0, 96.0)];
        let runways = runways_with(
            &[five_hour, weekly],
            RunwaySamples {
                rolling_5h: &five,
                weekly: &week,
            },
            NOW,
            FiveHourLimitState::Unknown,
        );
        assert_eq!(
            runways.weekly.and_then(|runway| runway.at_ms),
            Some(NOW + 20 * MIN)
        );
        assert_eq!(
            runways.rolling_5h.and_then(|runway| runway.at_ms),
            Some(NOW + 60 * MIN)
        );
        assert_eq!(runways.binding, Some(WindowKind::Weekly));
    }

    #[test]
    fn an_absent_five_hour_limit_has_no_five_hour_runway() {
        let five_hour = window(40.0, Some(240));
        let five = [sample(10, 30.0), sample(0, 40.0)];
        let runways = runways_with(
            &[five_hour],
            RunwaySamples {
                rolling_5h: &five,
                weekly: &[],
            },
            NOW,
            FiveHourLimitState::Absent,
        );
        assert_eq!(runways.rolling_5h, None);
        assert_eq!(runways.binding, None);
    }
}
