// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Idle pacing helper for AH automation — the M9 deliverable.
//!
//! The [`wait_for_natural_send_window`] primitive returns when the
//! current time falls inside a configured active-hours window AND a
//! randomized cool-down past the last outbound has elapsed
//! (proportional to the `density` parameter). Useful for
//! marketing-style agents, AMPA UI-automation adapters, and any
//! scheduled posting workflow that wants to look like a human.
//!
//! ```rust,no_run
//! use ah_automation_pacing::pacing::{ActiveWindow, Density, SendWindowScheduler, wait_for_natural_send_window};
//! use chrono::NaiveTime;
//! use chrono_tz::UTC;
//! use rand::rngs::StdRng;
//! use rand::SeedableRng;
//!
//! # async fn demo() {
//! let window = ActiveWindow {
//!     start: NaiveTime::from_hms_opt(8, 0, 0).unwrap(),
//!     end: NaiveTime::from_hms_opt(22, 0, 0).unwrap(),
//!     timezone: UTC,
//! };
//! let scheduler = SendWindowScheduler::new(window, Density::Normal, 30);
//! let mut rng = StdRng::seed_from_u64(0);
//! let awaited_at = wait_for_natural_send_window(&scheduler, &mut rng).await;
//! drop(awaited_at);
//! # }
//! ```
//!
//! ## Cool-down sampling
//!
//! Inter-send gaps are drawn from an exponential distribution so the
//! sequence looks like a Poisson process — the timing pattern human
//! observers (and bot-detection heuristics) expect from "naturally
//! distributed" activity. The rate parameter (sends per second) is
//! derived from `density` and the active-window length:
//!
//! - [`Density::Low`]    → expected gap ≈ `window_secs / 5`  (~5 sends per window)
//! - [`Density::Normal`] → expected gap ≈ `window_secs / 15`
//! - [`Density::High`]   → expected gap ≈ `window_secs / 40`
//!
//! The `min_gap_secs` parameter is a hard floor on the inter-send gap,
//! regardless of density. Samples below it are resampled (a rejection
//! loop with a bounded retry budget, after which the floor is returned
//! verbatim).

use chrono::{DateTime, Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use rand::Rng;
use rand_distr::{Distribution, Exp};

/// Active-hours window of acceptable times-of-day in a fixed
/// timezone. Wrap-around windows are supported by encoding
/// `end < start` to mean "the window spans midnight" (e.g. 22:00–06:00
/// next-day).
#[derive(Debug, Clone)]
pub struct ActiveWindow {
    /// Inclusive start time-of-day.
    pub start: NaiveTime,
    /// Exclusive end time-of-day.
    pub end: NaiveTime,
    /// Timezone the start/end times are expressed in.
    pub timezone: Tz,
}

/// How dense the activity should appear within the active window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Density {
    /// ~5 sends per window — sparse, "occasional poster".
    Low,
    /// ~15 sends per window — steady activity.
    Normal,
    /// ~40 sends per window — chatty, "engaged user".
    High,
}

impl Density {
    /// Expected number of sends per active-window period. The
    /// exponential-distribution rate is `sends_per_window / window_secs`.
    pub const fn sends_per_window(self) -> u32 {
        match self {
            Density::Low => 5,
            Density::Normal => 15,
            Density::High => 40,
        }
    }
}

impl ActiveWindow {
    /// True iff `now` falls inside the window when projected into the
    /// configured timezone. Wrap-around (`end < start`) is interpreted
    /// as a window that crosses midnight.
    pub fn is_within(&self, now: DateTime<Utc>) -> bool {
        let local = now.with_timezone(&self.timezone).time();
        if self.start == self.end {
            // Degenerate: zero-length window. Treat as "always out".
            return false;
        }
        if self.start < self.end {
            // Same-day window: [start, end).
            local >= self.start && local < self.end
        } else {
            // Wrap-around window: spans midnight. In window iff
            // local is at-or-after start OR before end.
            local >= self.start || local < self.end
        }
    }

    /// Seconds until the next moment that is inside the window.
    /// Returns 0 when `now` is already in window.
    pub fn secs_until_in_window(&self, now: DateTime<Utc>) -> u64 {
        if self.is_within(now) {
            return 0;
        }
        let target = self.next_window_start(now);
        let delta = (target - now).num_seconds();
        delta.max(0) as u64
    }

    /// First `DateTime<Utc>` at-or-after `now` that lies inside the
    /// window. If `now` is already in window, returns `now`.
    pub fn next_in_window(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        if self.is_within(now) {
            now
        } else {
            self.next_window_start(now)
        }
    }

    /// Compute the next `DateTime<Utc>` that marks the *start* of the
    /// window when `now` is currently outside it. Used as a building
    /// block by [`Self::secs_until_in_window`] and the scheduler when
    /// it needs to advance into the next window.
    fn next_window_start(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        // We search forward at most ~2 calendar days of candidates;
        // wrap-around windows can place "today's start" on the
        // previous local calendar day, so we look back one day too.
        let local_now = now.with_timezone(&self.timezone);
        let mut day = local_now.date_naive() - Duration::days(1);
        for _ in 0..4 {
            if let Some(candidate) = make_window_start(&self.timezone, day, self.start, self.end) {
                if candidate > now {
                    return candidate;
                }
            }
            day += Duration::days(1);
        }
        // Fallback: 24h from now. Reaching this branch implies the
        // timezone has rejected four consecutive calendar days, which
        // does not happen for any real IANA zone.
        now + Duration::hours(24)
    }
}

/// Resolve a `(local_date, local_start_time)` pair to the UTC instant
/// at which the active window *opens*. Returns `None` if the local
/// date+time falls in a DST gap (the timezone reports `None` /
/// ambiguous), so the caller falls through to the next candidate day.
fn make_window_start(
    tz: &Tz,
    local_date: NaiveDate,
    start: NaiveTime,
    end: NaiveTime,
) -> Option<DateTime<Utc>> {
    // For wrap-around windows we still anchor "start" to the local
    // day's start time-of-day. There is nothing special about
    // wrap-around at this step — `end` is only consulted by
    // `is_within`.
    let _ = end;
    let local = local_date.and_time(start);
    let dt = tz.from_local_datetime(&local).single()?;
    Some(dt.with_timezone(&Utc))
}

/// Scheduler that converts an [`ActiveWindow`] + [`Density`] +
/// `min_gap_secs` + the recent-outbound history into a "when can we
/// next send" decision.
pub struct SendWindowScheduler {
    pub active_window: ActiveWindow,
    pub density: Density,
    pub min_gap_secs: u32,
    /// Sorted ascending. `add_recent_outbound` preserves this invariant.
    pub recent_outbound_ts: Vec<DateTime<Utc>>,
}

impl SendWindowScheduler {
    /// Construct a scheduler with no recent-outbound history.
    pub fn new(active_window: ActiveWindow, density: Density, min_gap_secs: u32) -> Self {
        Self {
            active_window,
            density,
            min_gap_secs,
            recent_outbound_ts: Vec::new(),
        }
    }

    /// Append a timestamp to the recent-outbound history. Maintains
    /// the sorted-ascending invariant by inserting at the correct
    /// position when the input is out of order.
    pub fn add_recent_outbound(&mut self, ts: DateTime<Utc>) {
        match self.recent_outbound_ts.binary_search(&ts) {
            Ok(idx) | Err(idx) => self.recent_outbound_ts.insert(idx, ts),
        }
    }

    /// Returns the next acceptable send time at-or-after `now`.
    ///
    /// 1. If `now` is outside the active window, advance to the
    ///    window start.
    /// 2. Sample a cool-down past the most-recent outbound from an
    ///    exponential distribution parameterised by `density` and the
    ///    window length. Enforce the `min_gap_secs` floor.
    /// 3. Clamp into the active window — if the chosen instant lands
    ///    past the window end, advance to the next window's start +
    ///    the same cool-down.
    pub fn next_send_at<R: Rng + ?Sized>(&self, now: DateTime<Utc>, rng: &mut R) -> DateTime<Utc> {
        let cool_down = self.sample_cool_down_secs(rng);

        // Anchor: the later of `now` and `last_outbound + cool_down`.
        let last_outbound = self.recent_outbound_ts.last().copied();
        let candidate_from_history =
            last_outbound.map(|ts| ts + Duration::seconds(cool_down as i64));
        let candidate = match candidate_from_history {
            Some(t) if t > now => t,
            _ => now,
        };

        // Walk forward through window candidates until the chosen
        // instant lies inside an open window AND past `now`. The loop
        // bound matches `next_window_start`'s 4-day search horizon.
        let mut anchor = candidate;
        for _ in 0..8 {
            if self.active_window.is_within(anchor) {
                return anchor;
            }
            let next_open = self.active_window.next_window_start(anchor);
            // Once we step into the next window, the cool-down has
            // unambiguously elapsed (the window itself is bigger than
            // any sane cool-down in normal operation; if it isn't, the
            // user has misconfigured density and we still produce a
            // monotonic answer).
            anchor = next_open;
        }
        anchor
    }

    fn sample_cool_down_secs<R: Rng + ?Sized>(&self, rng: &mut R) -> u64 {
        let window_secs = self.active_window_length_secs().max(1);
        let sends_per_window = self.density.sends_per_window() as f64;
        // Rate of the exponential is sends_per_window / window_secs
        // sends per second; the mean of the resulting distribution is
        // window_secs / sends_per_window seconds.
        let rate = sends_per_window / window_secs as f64;
        // `Exp::new` rejects non-positive lambda; the construction
        // above guarantees lambda > 0 because both numerator and
        // denominator are strictly positive constants.
        let dist = Exp::new(rate).expect("exponential rate strictly positive by construction");

        let min_gap = self.min_gap_secs as u64;
        // Rejection-resample up to 64 times so that pathological
        // configurations (e.g. very short windows + very high density
        // making most samples land below `min_gap_secs`) do not stall
        // the test suite. After the budget we fall back to the floor.
        for _ in 0..64 {
            let raw = dist.sample(rng);
            if !raw.is_finite() || raw < 0.0 {
                continue;
            }
            let secs = raw.round() as u64;
            if secs >= min_gap {
                return secs.min(u64::from(u32::MAX));
            }
        }
        min_gap
    }

    /// Length of the active window in seconds (always positive).
    /// Wrap-around windows count from start to end + 24h.
    fn active_window_length_secs(&self) -> u64 {
        let start = self.active_window.start;
        let end = self.active_window.end;
        let start_secs = naive_time_to_secs(start);
        let end_secs = naive_time_to_secs(end);
        let raw = if end_secs > start_secs {
            end_secs - start_secs
        } else {
            // Wrap-around: 24h - start + end.
            24 * 3600 + end_secs - start_secs
        };
        raw.max(1)
    }
}

fn naive_time_to_secs(t: NaiveTime) -> u64 {
    u64::from(t.hour() * 3600 + t.minute() * 60 + t.second())
}

// chrono trait bring-in for hour()/minute()/second().
use chrono::Timelike;

/// Sleeps until [`SendWindowScheduler::next_send_at`] (with `now =
/// Utc::now()`). Returns the timestamp that was awaited.
///
/// Production callers will block on this; tests can drive it under
/// `tokio::time::pause` to keep wall-clock waits out of CI.
pub async fn wait_for_natural_send_window<R>(
    scheduler: &SendWindowScheduler,
    rng: &mut R,
) -> DateTime<Utc>
where
    R: Rng + Send + ?Sized,
{
    let now = Utc::now();
    let target = scheduler.next_send_at(now, rng);
    let delta = target - now;
    let to_sleep = delta.to_std().unwrap_or_default();
    tokio::time::sleep(to_sleep).await;
    target
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use chrono_tz::Europe::Berlin;
    use chrono_tz::UTC as TzUtc;
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    fn utc(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(year, month, day, hour, minute, second).unwrap()
    }

    fn berlin_business_hours() -> ActiveWindow {
        ActiveWindow {
            start: NaiveTime::from_hms_opt(8, 0, 0).unwrap(),
            end: NaiveTime::from_hms_opt(22, 0, 0).unwrap(),
            timezone: Berlin,
        }
    }

    fn utc_overnight() -> ActiveWindow {
        ActiveWindow {
            start: NaiveTime::from_hms_opt(22, 0, 0).unwrap(),
            end: NaiveTime::from_hms_opt(6, 0, 0).unwrap(),
            timezone: TzUtc,
        }
    }

    #[test]
    fn active_window_respects_timezone() {
        let window = berlin_business_hours();
        // 2026-06-09 03:00 UTC == 05:00 Berlin (CEST, UTC+2) — outside the window.
        let before = utc(2026, 6, 9, 3, 0, 0);
        assert!(
            !window.is_within(before),
            "05:00 Berlin is before the 08:00 start"
        );
        // 2026-06-09 10:00 UTC == 12:00 Berlin — inside the window.
        let inside = utc(2026, 6, 9, 10, 0, 0);
        assert!(
            window.is_within(inside),
            "12:00 Berlin is inside the window"
        );
    }

    #[test]
    fn active_window_wraparound_handles_midnight_correctly() {
        let window = utc_overnight();
        let in_window_evening = utc(2026, 6, 9, 23, 0, 0);
        assert!(
            window.is_within(in_window_evening),
            "23:00 UTC inside 22:00..06:00 wrap window"
        );
        let out_of_window = utc(2026, 6, 9, 10, 0, 0);
        assert!(
            !window.is_within(out_of_window),
            "10:00 UTC outside 22:00..06:00 wrap window"
        );
        let in_window_morning = utc(2026, 6, 9, 5, 0, 0);
        assert!(
            window.is_within(in_window_morning),
            "05:00 UTC inside 22:00..06:00 wrap window"
        );
    }

    /// 10 send slots with `Density::Low` must spread across at least
    /// 50% of the 14-hour active window. Locked in as a `const` so the
    /// invariant is not weakened during refactors.
    #[test]
    fn density_low_spreads_sends() {
        const N_SENDS: usize = 10;
        const MIN_SPREAD_FRACTION: f64 = 0.50;

        let window = berlin_business_hours();
        let mut scheduler = SendWindowScheduler::new(window.clone(), Density::Low, 0);
        let mut rng = StdRng::seed_from_u64(0xD3AD_BEEF);

        // Start at the window open — 06:00 UTC == 08:00 Berlin.
        let start = utc(2026, 6, 8, 6, 0, 0);
        scheduler.add_recent_outbound(start);

        let mut now = start;
        let mut first: Option<DateTime<Utc>> = None;
        let mut last: Option<DateTime<Utc>> = None;
        for _ in 0..N_SENDS {
            let send_at = scheduler.next_send_at(now, &mut rng);
            scheduler.add_recent_outbound(send_at);
            if first.is_none() {
                first = Some(send_at);
            }
            last = Some(send_at);
            now = send_at;
        }
        let total = (last.unwrap() - first.unwrap()).num_seconds() as f64;
        let window_secs = 14.0 * 3600.0;
        let fraction = total / window_secs;
        assert!(
            fraction >= MIN_SPREAD_FRACTION,
            "low density spread fraction {fraction:.3} < required {MIN_SPREAD_FRACTION}; \
             total = {total:.0} s, window = {window_secs:.0} s",
        );
    }

    /// `Density::High` concentrates sends. Locked tolerance: the total
    /// time-from-first-to-last must be < 30% of the active window.
    #[test]
    fn density_high_concentrates_sends() {
        const N_SENDS: usize = 10;
        const MAX_SPREAD_FRACTION: f64 = 0.30;

        let window = berlin_business_hours();
        let mut scheduler = SendWindowScheduler::new(window, Density::High, 0);
        let mut rng = StdRng::seed_from_u64(0xC0FF_EE00);
        let start = utc(2026, 6, 8, 6, 0, 0);
        scheduler.add_recent_outbound(start);

        let mut now = start;
        let mut first: Option<DateTime<Utc>> = None;
        let mut last: Option<DateTime<Utc>> = None;
        for _ in 0..N_SENDS {
            let send_at = scheduler.next_send_at(now, &mut rng);
            scheduler.add_recent_outbound(send_at);
            if first.is_none() {
                first = Some(send_at);
            }
            last = Some(send_at);
            now = send_at;
        }
        let total = (last.unwrap() - first.unwrap()).num_seconds() as f64;
        let window_secs = 14.0 * 3600.0;
        let fraction = total / window_secs;
        assert!(
            fraction < MAX_SPREAD_FRACTION,
            "high density spread fraction {fraction:.3} >= cap {MAX_SPREAD_FRACTION}; \
             total = {total:.0} s, window = {window_secs:.0} s",
        );
    }

    #[test]
    fn min_gap_secs_enforced() {
        const N_SENDS: usize = 1_000;
        const MIN_GAP_SECS: u32 = 60;

        let window = berlin_business_hours();
        let mut scheduler = SendWindowScheduler::new(window, Density::High, MIN_GAP_SECS);
        let mut rng = StdRng::seed_from_u64(0xA5A5_5A5A);
        let start = utc(2026, 6, 8, 6, 0, 0);
        scheduler.add_recent_outbound(start);

        let mut prev = start;
        for i in 0..N_SENDS {
            let send_at = scheduler.next_send_at(prev, &mut rng);
            let gap = (send_at - prev).num_seconds();
            assert!(
                gap >= MIN_GAP_SECS as i64,
                "send {i} produced gap {gap}s < min_gap_secs {MIN_GAP_SECS}",
            );
            scheduler.add_recent_outbound(send_at);
            prev = send_at;
        }
    }

    #[test]
    fn next_send_at_advances_to_next_window_when_outside() {
        let window = berlin_business_hours();
        let scheduler = SendWindowScheduler::new(window.clone(), Density::Normal, 0);
        let mut rng = StdRng::seed_from_u64(0x1234_5678);
        // 21:00 UTC == 23:00 Berlin, past the 22:00 end.
        let after_window = utc(2026, 6, 9, 21, 0, 0);
        let next = scheduler.next_send_at(after_window, &mut rng);

        assert!(
            next > after_window,
            "next_send_at must move strictly forward"
        );
        // The chosen instant must land inside the active window.
        assert!(
            window.is_within(next),
            "advanced send time must be inside the active window"
        );
        // And it must be in tomorrow's Berlin window (i.e., past midnight Berlin).
        let next_local = next.with_timezone(&Berlin);
        let after_window_local = after_window.with_timezone(&Berlin);
        assert!(
            next_local.date_naive() > after_window_local.date_naive(),
            "next window start must be on a later Berlin calendar day; got {next_local} from {after_window_local}",
        );
    }

    #[tokio::test(start_paused = true)]
    async fn wait_for_natural_send_window_returns_immediately_in_window_with_no_recent_outbound() {
        // start_paused: tokio's clock starts paused; advance happens
        // automatically when the runtime detects no other progress is
        // possible. The combination yields wall-clock-free timing.
        let window = ActiveWindow {
            start: NaiveTime::from_hms_opt(0, 0, 0).unwrap(),
            end: NaiveTime::from_hms_opt(23, 59, 59).unwrap(),
            timezone: TzUtc,
        };
        let scheduler = SendWindowScheduler::new(window, Density::High, 0);
        let mut rng = StdRng::seed_from_u64(7);

        let started = std::time::Instant::now();
        let awaited_at = wait_for_natural_send_window(&scheduler, &mut rng).await;
        let elapsed_real = started.elapsed();

        // With no recent outbound and an effectively-always-open
        // window, the gap should be small: cool-down past *now* only
        // applies when there is an outbound to anchor on. The chosen
        // instant must be >= now.
        let now_after = Utc::now();
        let drift = (now_after - awaited_at).num_seconds().abs();
        assert!(
            drift < 5,
            "awaited_at drifted from real-clock now by {drift} seconds"
        );
        // The auto-advancing paused clock should make this nearly instant.
        assert!(
            elapsed_real.as_secs() < 5,
            "wait took {elapsed_real:?}; expected sub-5s under tokio::time::pause",
        );
    }

    #[test]
    fn recent_outbound_ts_affects_cool_down() {
        let window = ActiveWindow {
            start: NaiveTime::from_hms_opt(0, 0, 0).unwrap(),
            end: NaiveTime::from_hms_opt(23, 59, 59).unwrap(),
            timezone: TzUtc,
        };
        let now = utc(2026, 6, 9, 12, 0, 0);

        let mut rng_a = StdRng::seed_from_u64(0xFEED_FACE);
        let mut rng_b = StdRng::seed_from_u64(0xFEED_FACE);

        // Scheduler with no recent outbound: cool-down past `last` is
        // not applied — the anchor is `now`, so the result is `now`.
        let empty = SendWindowScheduler::new(window.clone(), Density::Normal, 0);
        let from_empty = empty.next_send_at(now, &mut rng_a);

        // Scheduler with a recent outbound at `now`: the cool-down
        // pushes the send into the future.
        let mut recent = SendWindowScheduler::new(window, Density::Normal, 0);
        recent.add_recent_outbound(now);
        let from_recent = recent.next_send_at(now, &mut rng_b);

        assert!(
            from_recent > from_empty,
            "recent outbound at `now` should delay the next send (got {from_recent} <= {from_empty})",
        );
    }

    #[test]
    fn add_recent_outbound_preserves_sort() {
        let window = berlin_business_hours();
        let mut scheduler = SendWindowScheduler::new(window, Density::Normal, 0);
        scheduler.add_recent_outbound(utc(2026, 6, 9, 12, 0, 0));
        scheduler.add_recent_outbound(utc(2026, 6, 9, 8, 0, 0));
        scheduler.add_recent_outbound(utc(2026, 6, 9, 18, 0, 0));
        scheduler.add_recent_outbound(utc(2026, 6, 9, 14, 0, 0));
        let ts = &scheduler.recent_outbound_ts;
        for pair in ts.windows(2) {
            assert!(
                pair[0] <= pair[1],
                "recent_outbound_ts must stay sorted ascending"
            );
        }
        assert_eq!(ts.len(), 4);
    }

    #[test]
    fn density_sends_per_window_constants() {
        assert_eq!(Density::Low.sends_per_window(), 5);
        assert_eq!(Density::Normal.sends_per_window(), 15);
        assert_eq!(Density::High.sends_per_window(), 40);
    }

    #[test]
    fn secs_until_in_window_zero_when_in_window() {
        let window = berlin_business_hours();
        let inside = utc(2026, 6, 9, 10, 0, 0);
        assert_eq!(window.secs_until_in_window(inside), 0);
    }

    #[test]
    fn secs_until_in_window_advances_when_outside() {
        let window = berlin_business_hours();
        // 03:00 UTC == 05:00 Berlin — 3h until 08:00 Berlin == 06:00 UTC.
        let outside = utc(2026, 6, 9, 3, 0, 0);
        let secs = window.secs_until_in_window(outside);
        assert_eq!(secs, 3 * 3600);
    }
}
