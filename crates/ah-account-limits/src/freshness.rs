// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Staleness, presumed resets and availability (`specs/Account-Limits-Dashboard.md`
//! § Staleness and presumed resets, § Availability).
//!
//! Everything here is computed when a surface reads a row, from the row and
//! the reader's clock; nothing is stored. The functions are pure so the
//! REST server, the CLI and the WebUI's view model agree on every value.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::model::{SignedInState, WindowStatus, WindowValues};

/// The shortest freshness budget, and the whole budget for an account no
/// scheduler covers: 15 minutes.
pub const MIN_FRESHNESS_BUDGET_MS: i64 = 15 * 60_000;

/// How a window row reads at a given moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Freshness {
    /// `limited` with a reset time still ahead: the limit holds until then,
    /// however old the observation is.
    Held,
    /// The reset time passed after the observation: the provider has reset
    /// the window since it was last read. Shown as presumed 0 %, status
    /// unknown, "reset at <time>; not observed since".
    RolledOver,
    /// Neither of the above, and younger than the freshness budget.
    Fresh,
    /// Neither of the above, and older than the freshness budget.
    Stale,
}

/// The freshness budget of an account's rows (spec § Staleness): the longer
/// of 15 minutes and twice the interval at which the account is expected to
/// be observed again. `expected_interval_ms` is the scheduler's current
/// computed interval for the account (`next_due_at_ms - last_attempt_at_ms`),
/// or `None` when no scheduler covers it, in which case the budget is 15
/// minutes for every source.
pub fn freshness_budget_ms(expected_interval_ms: Option<i64>) -> i64 {
    match expected_interval_ms {
        Some(interval) if interval > 0 => interval.saturating_mul(2).max(MIN_FRESHNESS_BUDGET_MS),
        _ => MIN_FRESHNESS_BUDGET_MS,
    }
}

/// Classify one window row at `now_ms`. Held is checked first, so a reported
/// limit never reads as stale while its reset is ahead.
pub fn classify_freshness(
    window: &WindowValues,
    now_ms: i64,
    expected_interval_ms: Option<i64>,
) -> Freshness {
    if let Some(reset_at_ms) = window.reset_at_ms {
        if window.status == WindowStatus::Limited && reset_at_ms > now_ms {
            return Freshness::Held;
        }
        if reset_at_ms <= now_ms && window.observed_at_ms < reset_at_ms {
            return Freshness::RolledOver;
        }
    }
    let age_ms = now_ms.saturating_sub(window.observed_at_ms);
    if age_ms <= freshness_budget_ms(expected_interval_ms) {
        Freshness::Fresh
    } else {
        Freshness::Stale
    }
}

/// A window as a surface shows it at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowView {
    /// The classification.
    pub freshness: Freshness,
    /// `used_percent` to show: presumed 0 for a rolled-over window, else the
    /// stored value.
    pub used_percent: Option<f64>,
    /// `status` to show: `unknown` for a rolled-over window, else the stored
    /// value.
    pub status: WindowStatus,
}

/// How `window` reads at `now_ms`.
pub fn view_window(
    window: &WindowValues,
    now_ms: i64,
    expected_interval_ms: Option<i64>,
) -> WindowView {
    let freshness = classify_freshness(window, now_ms, expected_interval_ms);
    match freshness {
        Freshness::RolledOver => WindowView {
            freshness,
            used_percent: Some(0.0),
            status: WindowStatus::Unknown,
        },
        _ => WindowView {
            freshness,
            used_percent: window.used_percent,
            status: window.status,
        },
    }
}

/// Whether an account can be used now (spec § Availability).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AvailabilityState {
    /// Available now.
    Now,
    /// Available at `available_at_ms`.
    At,
    /// Not known; `reason` says why.
    Unknown,
}

/// Why availability is unknown, or that "now" rests on stale readings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AvailabilityReason {
    /// The credential is signed out.
    SignedOut,
    /// The credential is refused.
    Invalid,
    /// The account has no window at all.
    NoSource,
    /// The latest reading of a window says it is limited but gives no reset
    /// time (for example a 429 without reset headers).
    LimitedResetUnknown,
    /// Available as last seen, but every window is stale.
    Stale,
}

/// The availability of one account at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Availability {
    /// The state.
    pub state: AvailabilityState,
    /// For `At`: when the account becomes available.
    pub available_at_ms: Option<i64>,
    /// Why the state is `Unknown`, or `Stale` for a stale `Now`.
    pub reason: Option<AvailabilityReason>,
    /// Whether the state rests on stale readings only.
    pub stale: bool,
}

/// The availability of an account from its latest window rows and its
/// signed-in state, at `now_ms` (spec § Availability):
///
/// * `unknown` when the credential is signed out or invalid, or the account
///   has no window (`no_source`);
/// * `at` the latest reset among the held windows, when any window is held
///   (a held limit does not age, so `stale` is false);
/// * `unknown` with `limited_reset_unknown` when a window's latest reading
///   is `limited` with no reset time: the account is limited, until an
///   unknown time;
/// * otherwise `now`, `stale` when every window is stale.
pub fn availability(
    windows: &[WindowValues],
    signed_in: SignedInState,
    now_ms: i64,
    expected_interval_ms: Option<i64>,
) -> Availability {
    let unknown = |reason, stale| Availability {
        state: AvailabilityState::Unknown,
        available_at_ms: None,
        reason: Some(reason),
        stale,
    };
    match signed_in {
        SignedInState::SignedOut => return unknown(AvailabilityReason::SignedOut, false),
        SignedInState::Invalid => return unknown(AvailabilityReason::Invalid, false),
        SignedInState::SignedIn | SignedInState::Unknown => {}
    }
    if windows.is_empty() {
        return unknown(AvailabilityReason::NoSource, false);
    }

    let classified: Vec<(&WindowValues, Freshness)> = windows
        .iter()
        .map(|window| {
            (
                window,
                classify_freshness(window, now_ms, expected_interval_ms),
            )
        })
        .collect();

    if let Some(available_at_ms) =
        latest_held_window(windows, now_ms).and_then(|window| window.reset_at_ms)
    {
        return Availability {
            state: AvailabilityState::At,
            available_at_ms: Some(available_at_ms),
            reason: None,
            stale: false,
        };
    }

    if let Some((_, freshness)) = classified
        .iter()
        .find(|(window, _)| window.status == WindowStatus::Limited && window.reset_at_ms.is_none())
    {
        return unknown(
            AvailabilityReason::LimitedResetUnknown,
            *freshness == Freshness::Stale,
        );
    }

    let stale = classified.iter().all(|(_, freshness)| *freshness == Freshness::Stale);
    Availability {
        state: AvailabilityState::Now,
        available_at_ms: None,
        reason: stale.then_some(AvailabilityReason::Stale),
        stale,
    }
}

/// The held window whose limit lasts longest: among an account's windows
/// that are `limited` with a reset still ahead of `now_ms`, the one with the
/// latest reset (ties to the first). `None` when no window is held.
///
/// This is the one rule for "until when is this account limited": the
/// account is usable again only once every exhausted window has reset
/// (`specs/Credentials-Management.md` § Extracting the Limit Reset Timestamp
/// Across Session and Weekly Windows, "the latest reset timestamp among the
/// exhausted windows"). [`availability`] reports its reset, and the proxy's
/// cached reset fallback (milestone AL9) reads its values, so the two always
/// name the same window.
pub fn latest_held_window(windows: &[WindowValues], now_ms: i64) -> Option<&WindowValues> {
    windows
        .iter()
        .filter(|window| classify_freshness(window, now_ms, None) == Freshness::Held)
        .fold(None, |latest: Option<&WindowValues>, window| match latest {
            Some(current) if current.reset_at_ms >= window.reset_at_ms => Some(current),
            _ => Some(window),
        })
}

/// The highest `used_percent` among an account's windows as shown at
/// `now_ms` (a rolled-over window counts as presumed 0), or `None` when no
/// window reports a percentage.
pub fn peak_used_percent(
    windows: &[WindowValues],
    now_ms: i64,
    expected_interval_ms: Option<i64>,
) -> Option<f64> {
    windows
        .iter()
        .filter_map(|window| view_window(window, now_ms, expected_interval_ms).used_percent)
        .max_by(f64::total_cmp)
}

/// One account as the availability sort orders it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AvailabilityEntry {
    /// `<agent>:<name>`, the final tie-breaker.
    pub account_id: String,
    /// The account's availability.
    pub availability: Availability,
    /// [`peak_used_percent`]; `None` sorts as 0.
    pub peak_used_percent: Option<f64>,
}

/// The sort group of an entry (spec § Availability, "Sort by soonest
/// availability"): 0 available now and not stale, 1 available now but stale,
/// 2 available at a known time, 3 unknown.
fn availability_group(entry: &AvailabilityEntry) -> u8 {
    match entry.availability.state {
        AvailabilityState::Now if !entry.availability.stale => 0,
        AvailabilityState::Now => 1,
        AvailabilityState::At => 2,
        AvailabilityState::Unknown => 3,
    }
}

/// The "sort by soonest availability" order: available-now accounts that
/// are not stale, lowest peak usage first; then available-now accounts that
/// are stale, in the same order; then accounts available at a known time,
/// earliest first; then accounts whose availability is unknown. Ties fall to
/// the account id, so the order is total.
pub fn availability_order(a: &AvailabilityEntry, b: &AvailabilityEntry) -> Ordering {
    let group = availability_group(a).cmp(&availability_group(b));
    let within = match availability_group(a) {
        0 | 1 => a
            .peak_used_percent
            .unwrap_or(0.0)
            .total_cmp(&b.peak_used_percent.unwrap_or(0.0)),
        2 => a.availability.available_at_ms.cmp(&b.availability.available_at_ms),
        _ => Ordering::Equal,
    };
    group.then(within).then_with(|| a.account_id.cmp(&b.account_id))
}

/// Sort `entries` by [`availability_order`].
pub fn sort_by_availability(entries: &mut [AvailabilityEntry]) {
    entries.sort_by(availability_order);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{LimitProvider, LimitSource, ObservationId, WindowKind};

    const MINUTE_MS: i64 = 60_000;
    const HOUR_MS: i64 = 60 * MINUTE_MS;
    const DAY_MS: i64 = 24 * HOUR_MS;
    const NOW: i64 = 1_800_000_000_000;

    fn window(
        account: &str,
        kind: WindowKind,
        status: WindowStatus,
        used_percent: Option<f64>,
        reset_at_ms: Option<i64>,
        observed_at_ms: i64,
    ) -> WindowValues {
        WindowValues {
            account_id: account.into(),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: kind,
            scope: String::new(),
            label: None,
            used_percent,
            used: None,
            limit_value: None,
            unit: None,
            status,
            reset_at_ms,
            window_seconds: None,
            observed_at_ms,
            source: LimitSource::ProxyHeader,
            source_detail: None,
            device_id: "dev-a".into(),
            observation_id: ObservationId::derived(observed_at_ms, account.as_bytes()),
        }
    }

    #[test]
    fn test_freshness_held_rolled_over_fresh_and_stale() {
        // Limited, reset ahead, observed three days ago: held, not stale.
        let held = window(
            "claude:work-a",
            WindowKind::Weekly,
            WindowStatus::Limited,
            Some(100.0),
            Some(NOW + DAY_MS),
            NOW - 3 * DAY_MS,
        );
        assert_eq!(classify_freshness(&held, NOW, None), Freshness::Held);
        assert_eq!(
            classify_freshness(&held, NOW, Some(2 * HOUR_MS)),
            Freshness::Held
        );

        // The reset passed after the observation: rolled over, presumed 0 %
        // and status unknown.
        let rolled = window(
            "claude:work-a",
            WindowKind::Rolling5h,
            WindowStatus::Limited,
            Some(100.0),
            Some(NOW - HOUR_MS),
            NOW - 3 * HOUR_MS,
        );
        assert_eq!(
            classify_freshness(&rolled, NOW, None),
            Freshness::RolledOver
        );
        let view = view_window(&rolled, NOW, None);
        assert_eq!(view.used_percent, Some(0.0));
        assert_eq!(view.status, WindowStatus::Unknown);

        // Ok, observed 20 minutes ago: stale with no scheduler (15 min
        // budget), fresh at a 2 h computed interval (4 h budget).
        let ok = window(
            "claude:work-a",
            WindowKind::Rolling5h,
            WindowStatus::Ok,
            Some(30.0),
            Some(NOW + 2 * HOUR_MS),
            NOW - 20 * MINUTE_MS,
        );
        assert_eq!(classify_freshness(&ok, NOW, None), Freshness::Stale);
        assert_eq!(
            classify_freshness(&ok, NOW, Some(2 * HOUR_MS)),
            Freshness::Fresh
        );
        assert_eq!(view_window(&ok, NOW, None).used_percent, Some(30.0));

        // The budget is never below 15 minutes.
        assert_eq!(
            freshness_budget_ms(Some(MINUTE_MS)),
            MIN_FRESHNESS_BUDGET_MS
        );
        assert_eq!(freshness_budget_ms(Some(0)), MIN_FRESHNESS_BUDGET_MS);
        assert_eq!(freshness_budget_ms(Some(2 * HOUR_MS)), 4 * HOUR_MS);
        let boundary = window(
            "claude:work-a",
            WindowKind::Daily,
            WindowStatus::Ok,
            None,
            None,
            NOW - MIN_FRESHNESS_BUDGET_MS,
        );
        assert_eq!(classify_freshness(&boundary, NOW, None), Freshness::Fresh);
    }

    #[test]
    fn availability_follows_the_spec_rules() {
        let signed_in = SignedInState::SignedIn;
        assert_eq!(
            availability(&[], signed_in, NOW, None).reason,
            Some(AvailabilityReason::NoSource)
        );
        let fresh_ok = window(
            "claude:work-a",
            WindowKind::Rolling5h,
            WindowStatus::Ok,
            Some(10.0),
            Some(NOW + HOUR_MS),
            NOW - MINUTE_MS,
        );
        for (state, reason) in [
            (SignedInState::SignedOut, AvailabilityReason::SignedOut),
            (SignedInState::Invalid, AvailabilityReason::Invalid),
        ] {
            let result = availability(std::slice::from_ref(&fresh_ok), state, NOW, None);
            assert_eq!(result.state, AvailabilityState::Unknown);
            assert_eq!(result.reason, Some(reason));
        }

        let now = availability(std::slice::from_ref(&fresh_ok), signed_in, NOW, None);
        assert_eq!(now.state, AvailabilityState::Now);
        assert!(!now.stale);

        // Two held windows: available at the later reset.
        let held_5h = window(
            "claude:work-a",
            WindowKind::Rolling5h,
            WindowStatus::Limited,
            Some(100.0),
            Some(NOW + HOUR_MS),
            NOW - 2 * DAY_MS,
        );
        let held_weekly = window(
            "claude:work-a",
            WindowKind::Weekly,
            WindowStatus::Limited,
            Some(100.0),
            Some(NOW + DAY_MS),
            NOW - 2 * DAY_MS,
        );
        let at = availability(
            &[fresh_ok.clone(), held_5h, held_weekly],
            signed_in,
            NOW,
            None,
        );
        assert_eq!(at.state, AvailabilityState::At);
        assert_eq!(at.available_at_ms, Some(NOW + DAY_MS));
        assert!(!at.stale);

        // Limited with no reset time: unknown, not available now.
        let limited_no_reset = window(
            "claude:work-a",
            WindowKind::Rolling5h,
            WindowStatus::Limited,
            None,
            None,
            NOW - MINUTE_MS,
        );
        let result = availability(&[limited_no_reset], signed_in, NOW, None);
        assert_eq!(result.state, AvailabilityState::Unknown);
        assert_eq!(result.reason, Some(AvailabilityReason::LimitedResetUnknown));

        // Every window stale: now, but stale.
        let stale_ok = window(
            "claude:work-a",
            WindowKind::Weekly,
            WindowStatus::Ok,
            Some(20.0),
            Some(NOW + DAY_MS),
            NOW - HOUR_MS,
        );
        let stale = availability(std::slice::from_ref(&stale_ok), signed_in, NOW, None);
        assert_eq!(stale.state, AvailabilityState::Now);
        assert!(stale.stale);
        assert_eq!(stale.reason, Some(AvailabilityReason::Stale));
        // One fresh window is enough to clear the stale flag.
        assert!(!availability(&[stale_ok, fresh_ok], signed_in, NOW, None).stale);
    }

    #[test]
    fn test_availability_sort_orders_fresh_now_stale_now_soonest_then_unknown() {
        let entry = |account: &str, windows: &[WindowValues], signed_in| AvailabilityEntry {
            account_id: account.into(),
            availability: availability(windows, signed_in, NOW, None),
            peak_used_percent: peak_used_percent(windows, NOW, None),
        };
        let fresh = |account: &str, used| {
            window(
                account,
                WindowKind::Rolling5h,
                WindowStatus::Ok,
                Some(used),
                Some(NOW + HOUR_MS),
                NOW - MINUTE_MS,
            )
        };
        let stale = |account: &str, used| {
            window(
                account,
                WindowKind::Weekly,
                WindowStatus::Ok,
                Some(used),
                Some(NOW + DAY_MS),
                NOW - 2 * HOUR_MS,
            )
        };
        let held = |account: &str, reset| {
            window(
                account,
                WindowKind::Rolling5h,
                WindowStatus::Limited,
                Some(100.0),
                Some(reset),
                NOW - MINUTE_MS,
            )
        };
        let signed_in = SignedInState::SignedIn;
        let mut entries = vec![
            entry("claude:unknown-no-source", &[], signed_in),
            entry(
                "claude:held-late",
                &[held("claude:held-late", NOW + 3 * HOUR_MS)],
                signed_in,
            ),
            entry(
                "claude:stale-high",
                &[stale("claude:stale-high", 70.0)],
                signed_in,
            ),
            entry(
                "claude:signed-out",
                &[fresh("claude:signed-out", 1.0)],
                SignedInState::SignedOut,
            ),
            entry(
                "claude:fresh-high",
                &[fresh("claude:fresh-high", 80.0)],
                signed_in,
            ),
            entry(
                "claude:held-soon",
                &[held("claude:held-soon", NOW + HOUR_MS)],
                signed_in,
            ),
            entry(
                "claude:stale-low",
                &[stale("claude:stale-low", 5.0)],
                signed_in,
            ),
            entry(
                "claude:fresh-low",
                &[
                    fresh("claude:fresh-low", 10.0),
                    stale("claude:fresh-low", 30.0),
                ],
                signed_in,
            ),
        ];
        sort_by_availability(&mut entries);
        let order: Vec<&str> = entries.iter().map(|e| e.account_id.as_str()).collect();
        assert_eq!(
            order,
            [
                "claude:fresh-low",
                "claude:fresh-high",
                "claude:stale-low",
                "claude:stale-high",
                "claude:held-soon",
                "claude:held-late",
                "claude:signed-out",
                "claude:unknown-no-source",
            ]
        );
    }

    #[test]
    fn peak_usage_counts_rolled_over_windows_as_zero() {
        let rolled = window(
            "claude:work-a",
            WindowKind::Rolling5h,
            WindowStatus::Limited,
            Some(100.0),
            Some(NOW - MINUTE_MS),
            NOW - HOUR_MS,
        );
        let weekly = window(
            "claude:work-a",
            WindowKind::Weekly,
            WindowStatus::Ok,
            Some(42.0),
            Some(NOW + DAY_MS),
            NOW - MINUTE_MS,
        );
        assert_eq!(
            peak_used_percent(&[rolled.clone(), weekly], NOW, None),
            Some(42.0)
        );
        assert_eq!(peak_used_percent(&[rolled], NOW, None), Some(0.0));
        assert_eq!(peak_used_percent(&[], NOW, None), None);
    }

    #[test]
    fn test_latest_held_window_is_the_one_availability_reports() {
        let five_hour = window(
            "claude:work-a",
            WindowKind::Rolling5h,
            WindowStatus::Limited,
            Some(100.0),
            Some(NOW + 20 * MINUTE_MS),
            NOW - MINUTE_MS,
        );
        let weekly_ok = window(
            "claude:work-a",
            WindowKind::Weekly,
            WindowStatus::Ok,
            Some(40.0),
            Some(NOW + 5 * DAY_MS),
            NOW - MINUTE_MS,
        );
        // Only the limited window is held, however far the ok window's reset is.
        let windows = [weekly_ok.clone(), five_hour.clone()];
        assert_eq!(latest_held_window(&windows, NOW), Some(&five_hour));
        assert_eq!(
            availability(&windows, SignedInState::SignedIn, NOW, None).available_at_ms,
            five_hour.reset_at_ms
        );

        // Two held windows: the later reset wins.
        let weekly_limited = WindowValues {
            status: WindowStatus::Limited,
            ..weekly_ok.clone()
        };
        let both = [five_hour.clone(), weekly_limited.clone()];
        assert_eq!(latest_held_window(&both, NOW), Some(&weekly_limited));

        // A limited window whose reset passed is not held.
        assert_eq!(
            latest_held_window(std::slice::from_ref(&five_hour), NOW + HOUR_MS),
            None
        );
        assert_eq!(latest_held_window(&[weekly_ok], NOW), None);
        assert_eq!(latest_held_window(&[], NOW), None);
    }
}
