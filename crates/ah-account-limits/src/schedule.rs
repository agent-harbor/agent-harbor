// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The refresh scheduler's arithmetic (`specs/Account-Limits-Dashboard.md`
//! § Refresh scheduler; milestone AL10): the adaptive interval (rules 1-4
//! and 6), the backoff after a throttled or failed call, and `Retry-After`.
//!
//! Everything here is pure over the caller's clock, so the scheduler in the
//! daemon (`ah_rest_server::account_limits::scheduler`) and its tests agree
//! on every value. Rule 5 (skip a call that fresh passive observations make
//! redundant) needs the store and lives in the scheduler.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::freshness::view_window;
use crate::model::{WindowStatus, WindowValues};

/// One minute in milliseconds.
pub const MINUTE_MS: i64 = 60_000;
/// One hour in milliseconds.
pub const HOUR_MS: i64 = 60 * MINUTE_MS;

/// Rule 2: the interval while any window is at least 90 % used or warning.
pub const NEAR_LIMIT_INTERVAL_MS: i64 = 5 * MINUTE_MS;
/// Rule 2: the interval while any window is at least 75 % used.
pub const HIGH_USAGE_INTERVAL_MS: i64 = 10 * MINUTE_MS;
/// Rule 2: the used share at or above which [`NEAR_LIMIT_INTERVAL_MS`] applies.
pub const NEAR_LIMIT_PERCENT: f64 = 90.0;
/// Rule 2: the used share at or above which [`HIGH_USAGE_INTERVAL_MS`] applies.
pub const HIGH_USAGE_PERCENT: f64 = 75.0;
/// Rule 3: how long after a reset the confirming collection is scheduled.
pub const RESET_FOLLOW_UP_MS: i64 = 30_000;
/// Rule 4: the interval of an idle account.
pub const IDLE_INTERVAL_MS: i64 = 2 * HOUR_MS;
/// Rule 4: an account with no session for this long is idle.
pub const IDLE_SESSION_GAP_MS: i64 = 24 * HOUR_MS;
/// Rule 4: an idle account is lengthened only while every window is below
/// this used share.
pub const IDLE_MAX_PERCENT: f64 = 50.0;
/// Rule 6: the uniform jitter, as a fraction of the interval (±20 %).
pub const JITTER_FRACTION: f64 = 0.2;

/// The first delay of the exponential backoff (spec § Throttling and
/// backoff): 5 minutes, doubling.
pub const BACKOFF_BASE_MS: i64 = 5 * MINUTE_MS;
/// The longest exponential backoff: 6 hours.
pub const BACKOFF_CAP_MS: i64 = 6 * HOUR_MS;
/// How long a collector whose response drifted is left alone: 6 hours.
pub const DRIFT_BACKOFF_MS: i64 = 6 * HOUR_MS;

/// At most this many calls per minute per limit-provider host and device.
pub const HOST_CALLS_PER_MINUTE: usize = 6;

/// The configured interval bounds (`credentials.account-limits.base-interval`,
/// `min-interval`, `max-interval`), in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntervalBounds {
    /// Rule 1's starting interval.
    pub base_ms: i64,
    /// Rule 6's lower clamp.
    pub min_ms: i64,
    /// Rule 6's upper clamp.
    pub max_ms: i64,
}

impl IntervalBounds {
    /// The spec's defaults: 30 minutes, clamped to 2 minutes .. 4 hours.
    pub const DEFAULT: IntervalBounds = IntervalBounds {
        base_ms: 30 * MINUTE_MS,
        min_ms: 2 * MINUTE_MS,
        max_ms: 4 * HOUR_MS,
    };

    /// `interval_ms` clamped to `[min_ms, max_ms]`. The bounds are ordered
    /// first, so a misconfigured `min > max` still yields an interval inside
    /// both values rather than panicking.
    pub fn clamp(self, interval_ms: i64) -> i64 {
        let low = self.min_ms.min(self.max_ms);
        let high = self.max_ms.max(self.min_ms);
        interval_ms.clamp(low, high)
    }
}

/// Which rule set the interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntervalReason {
    /// Rule 1: the base interval.
    Base,
    /// Rule 2: a window at 75 % or more.
    HighUsage,
    /// Rule 2: a window at 90 % or more, or warning.
    NearLimit,
    /// Rule 4: an idle account below 50 %.
    Idle,
    /// Rule 3: a window resets within the interval; collect 30 s after it.
    ResetFollowUp,
}

/// When an account's next collection is due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NextCollection {
    /// The due time, Unix milliseconds.
    pub due_at_ms: i64,
    /// `due_at_ms - now_ms`: the interval the freshness budget is computed
    /// from (it is persisted as `next_due_at_ms - last_attempt_at_ms`).
    pub interval_ms: i64,
    /// Which rule decided it.
    pub reason: IntervalReason,
}

/// The adaptive interval of one account (spec § Refresh scheduler, rules 1-4
/// and 6), at `now_ms`:
///
/// * `windows`: the account's merged latest windows, from every source and
///   device, read through [`view_window`] (a rolled-over window counts as its
///   presumed 0 %);
/// * `last_session_at_ms`: when a session last used the account (running
///   sessions count as `now_ms`), `None` when none is known;
/// * `expected_interval_ms`: the account's current interval, for the
///   freshness classification of the windows;
/// * `jitter`: a uniform draw in `[-1, 1]`, scaled to ±20 % of the interval.
///
/// Rule 3 (a reset within the interval) schedules exactly 30 s after the
/// earliest such reset, not jittered, but never sooner than `min-interval`
/// from now. Rule 4 lengthens only an interval rules 2 did not shorten.
pub fn next_collection(
    windows: &[WindowValues],
    bounds: IntervalBounds,
    now_ms: i64,
    last_session_at_ms: Option<i64>,
    expected_interval_ms: Option<i64>,
    jitter: f64,
) -> NextCollection {
    let views: Vec<(Option<f64>, WindowStatus, Option<i64>)> = windows
        .iter()
        .map(|window| {
            let view = view_window(window, now_ms, expected_interval_ms);
            (view.used_percent, view.status, window.reset_at_ms)
        })
        .collect();
    let used_at_least = |threshold: f64| {
        views.iter().any(|(used, _, _)| used.is_some_and(|used| used >= threshold))
    };

    // Rule 1.
    let mut interval_ms = bounds.base_ms;
    let mut reason = IntervalReason::Base;
    // Rule 2.
    if used_at_least(NEAR_LIMIT_PERCENT)
        || views.iter().any(|(_, status, _)| *status == WindowStatus::Warning)
    {
        interval_ms = interval_ms.min(NEAR_LIMIT_INTERVAL_MS);
        reason = IntervalReason::NearLimit;
    } else if used_at_least(HIGH_USAGE_PERCENT) {
        interval_ms = interval_ms.min(HIGH_USAGE_INTERVAL_MS);
        reason = IntervalReason::HighUsage;
    }
    // Rule 4. A window with no used share counts as below 50 % unless its
    // status says otherwise.
    let idle = last_session_at_ms.is_none_or(|at| now_ms.saturating_sub(at) >= IDLE_SESSION_GAP_MS);
    let all_below_half = views.iter().all(|(used, status, _)| {
        used.is_none_or(|used| used < IDLE_MAX_PERCENT)
            && matches!(status, WindowStatus::Ok | WindowStatus::Unknown)
    });
    if reason == IntervalReason::Base && idle && all_below_half {
        interval_ms = interval_ms.max(IDLE_INTERVAL_MS);
        reason = IntervalReason::Idle;
    }
    // Rule 6, the clamp.
    interval_ms = bounds.clamp(interval_ms);

    // Rule 3.
    let horizon = now_ms.saturating_add(interval_ms);
    let earliest_reset = views
        .iter()
        .filter_map(|(_, _, reset)| *reset)
        .filter(|reset| *reset > now_ms && *reset <= horizon)
        .min();
    if let Some(reset_at_ms) = earliest_reset {
        let due_at_ms = reset_at_ms
            .saturating_add(RESET_FOLLOW_UP_MS)
            .max(now_ms.saturating_add(bounds.min_ms.min(bounds.max_ms)));
        return NextCollection {
            due_at_ms,
            interval_ms: due_at_ms - now_ms,
            reason: IntervalReason::ResetFollowUp,
        };
    }

    // Rule 6, the jitter.
    let jittered = jitter_interval(interval_ms, jitter);
    NextCollection {
        due_at_ms: now_ms.saturating_add(jittered),
        interval_ms: jittered,
        reason,
    }
}

/// `interval_ms` scaled by `1 + 0.2 * jitter`, with `jitter` clamped to
/// `[-1, 1]` (a non-finite draw is no jitter). Never below one second.
pub fn jitter_interval(interval_ms: i64, jitter: f64) -> i64 {
    let jitter = if jitter.is_finite() {
        jitter.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let scaled = interval_ms as f64 * (1.0 + JITTER_FRACTION * jitter);
    (scaled.round() as i64).max(1_000)
}

/// The exponential backoff after `consecutive_failures` throttled or failed
/// calls without a `Retry-After`: 5 minutes, doubling, capped at 6 hours.
/// `0` failures is no backoff.
pub fn exponential_backoff_ms(consecutive_failures: u32) -> i64 {
    if consecutive_failures == 0 {
        return 0;
    }
    let doublings = (consecutive_failures - 1).min(32);
    BACKOFF_BASE_MS.saturating_mul(1_i64 << doublings).min(BACKOFF_CAP_MS)
}

/// The delay a `Retry-After` value asks for at `now_ms`: delay-seconds or an
/// HTTP-date (RFC 9110 §10.2.3,
/// <https://www.rfc-editor.org/rfc/rfc9110#field.retry-after>). A date in the
/// past is no delay; an unparseable value is `None`.
pub fn parse_retry_after(value: &str, now_ms: i64) -> Option<Duration> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return value.parse::<u64>().ok().map(Duration::from_secs);
    }
    // The caller's clock is the reference, never the system's, so the result
    // is deterministic under an injected clock.
    let at: SystemTime = httpdate::parse_http_date(value).ok()?;
    let at_ms = i64::try_from(at.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()?;
    let delay_ms = u64::try_from(at_ms.saturating_sub(now_ms)).unwrap_or(0);
    Some(Duration::from_millis(delay_ms))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{LimitProvider, LimitSource, ObservationId, WindowKind};

    const NOW: i64 = 1_800_000_000_000;

    fn window(used: f64, reset_at_ms: Option<i64>) -> WindowValues {
        WindowValues {
            account_id: "claude:work-a".into(),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: WindowKind::Rolling5h,
            scope: String::new(),
            label: None,
            used_percent: Some(used),
            used: None,
            limit_value: None,
            unit: None,
            status: WindowStatus::Ok,
            reset_at_ms,
            window_seconds: None,
            observed_at_ms: NOW - MINUTE_MS,
            source: LimitSource::ProviderApi,
            source_detail: None,
            device_id: "dev-a".into(),
            observation_id: ObservationId::derived(NOW, b"w"),
        }
    }

    fn next(windows: &[WindowValues], session: Option<i64>, jitter: f64) -> NextCollection {
        next_collection(windows, IntervalBounds::DEFAULT, NOW, session, None, jitter)
    }

    #[test]
    fn thresholds_and_jitter_bounds() {
        let active = Some(NOW - HOUR_MS);
        let far = Some(NOW + 3 * HOUR_MS);
        assert_eq!(
            next(&[window(50.0, far)], active, 0.0).interval_ms,
            30 * MINUTE_MS
        );
        assert_eq!(
            next(&[window(80.0, far)], active, 0.0).interval_ms,
            10 * MINUTE_MS
        );
        assert_eq!(
            next(&[window(92.0, far)], active, 0.0).interval_ms,
            5 * MINUTE_MS
        );
        assert_eq!(
            next(&[window(92.0, far)], active, 1.0).interval_ms,
            6 * MINUTE_MS
        );
        assert_eq!(
            next(&[window(92.0, far)], active, -1.0).interval_ms,
            4 * MINUTE_MS
        );
        assert_eq!(
            next(&[window(92.0, far)], active, 7.0).interval_ms,
            6 * MINUTE_MS
        );
        let mut warning = window(10.0, far);
        warning.status = WindowStatus::Warning;
        assert_eq!(
            next(&[warning], active, 0.0).reason,
            IntervalReason::NearLimit
        );
    }

    #[test]
    fn reset_inside_the_interval_is_followed_up_exactly() {
        let reset = NOW + 20 * MINUTE_MS;
        let decided = next(&[window(50.0, Some(reset))], Some(NOW), 1.0);
        assert_eq!(decided.reason, IntervalReason::ResetFollowUp);
        assert_eq!(decided.due_at_ms, reset + RESET_FOLLOW_UP_MS);
        // A reset sooner than min-interval is followed up no sooner than it.
        let soon = next(&[window(50.0, Some(NOW + 10_000))], Some(NOW), 0.0);
        assert_eq!(soon.due_at_ms, NOW + 2 * MINUTE_MS);
    }

    #[test]
    fn idle_accounts_are_lengthened_only_below_half() {
        let far = Some(NOW + 3 * 24 * HOUR_MS);
        let idle = next(&[window(30.0, far)], Some(NOW - 25 * HOUR_MS), 0.0);
        assert_eq!(
            (idle.interval_ms, idle.reason),
            (2 * HOUR_MS, IntervalReason::Idle)
        );
        assert_eq!(
            next(&[window(30.0, far)], None, 0.0).interval_ms,
            2 * HOUR_MS
        );
        assert_eq!(
            next(&[window(60.0, far)], None, 0.0).interval_ms,
            30 * MINUTE_MS
        );
        assert_eq!(
            next(&[window(30.0, far)], Some(NOW - HOUR_MS), 0.0).interval_ms,
            30 * MINUTE_MS
        );
    }

    #[test]
    fn clamp_applies_the_configured_bounds() {
        let bounds = IntervalBounds {
            base_ms: 30 * MINUTE_MS,
            min_ms: 8 * MINUTE_MS,
            max_ms: HOUR_MS,
        };
        let far = Some(NOW + 3 * 24 * HOUR_MS);
        let near = next_collection(&[window(95.0, far)], bounds, NOW, Some(NOW), None, 0.0);
        assert_eq!(near.interval_ms, 8 * MINUTE_MS);
        let idle = next_collection(&[window(1.0, far)], bounds, NOW, None, None, 0.0);
        assert_eq!(idle.interval_ms, HOUR_MS);
    }

    #[test]
    fn backoff_doubles_from_five_minutes_to_six_hours() {
        assert_eq!(exponential_backoff_ms(0), 0);
        assert_eq!(exponential_backoff_ms(1), 5 * MINUTE_MS);
        assert_eq!(exponential_backoff_ms(2), 10 * MINUTE_MS);
        assert_eq!(exponential_backoff_ms(4), 40 * MINUTE_MS);
        assert_eq!(exponential_backoff_ms(7), 320 * MINUTE_MS);
        assert_eq!(exponential_backoff_ms(8), 6 * HOUR_MS);
        assert_eq!(exponential_backoff_ms(u32::MAX), 6 * HOUR_MS);
    }

    #[test]
    fn retry_after_reads_seconds_and_http_dates() {
        assert_eq!(
            parse_retry_after("120", NOW),
            Some(Duration::from_secs(120))
        );
        assert_eq!(parse_retry_after(" 7 ", NOW), Some(Duration::from_secs(7)));
        // 1994-11-06T08:49:37Z is 784111777 s after the epoch.
        let date_ms = 784_111_777_000;
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:37 GMT", date_ms - 90_000),
            Some(Duration::from_secs(90))
        );
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:37 GMT", date_ms + 1),
            Some(Duration::ZERO)
        );
        assert_eq!(parse_retry_after("soon", NOW), None);
        assert_eq!(parse_retry_after("-5", NOW), None);
    }
}
