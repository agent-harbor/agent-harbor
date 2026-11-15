// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What an account's weekly window says about the expiry-weighted ordering
//! (`MAS-AREQ7`, `specs/Credentials-Management.md` § Expiry-weighted ordering,
//! the requirement's "Observation": the weekly reset, the unspent share and,
//! for a binding, whether the reset ordering decided it).
//!
//! One derivation serves every surface, so none of them can disagree:
//!
//! * [`weekly_expiry`] reads the account-wide `weekly` window: its reset, the
//!   share of the quota still unspent and the days to the reset, bucketed by
//!   [`days_to_reset_bucket`]. The proxy's binding metric labels a binding with
//!   that bucket, the account-limits REST answer serves the numbers and the
//!   CLI and the WebUI show them. It reads the **weekly** window only: the
//!   5-hour window's reset says nothing about quota that expires at the week's
//!   end.
//! * [`LatestBinding`] is an account's latest binding as a status surface shows
//!   it: the decision reason and whether the reset ordering decided it. It is
//!   recorded by the proxy host in its own store, not sent on any API
//!   (`ah_credentials::account_bindings`), so no wire payload changes.

use crate::model::WindowKind;
use crate::pacing::PacingWindow;

/// The `days_to_reset` bucket of a window with no usable reset: no weekly
/// reading, no reset time, or a reset already behind the clock (a stale
/// reading of a window that has since rolled over). `MAS-INV4`: neither
/// favoured nor excluded.
pub const DAYS_UNKNOWN: &str = "unknown";

/// The buckets of [`days_to_reset_bucket`], in order, `unknown` last. A closed
/// set: it is a metric label.
pub const DAYS_TO_RESET_BUCKETS: [&str; 5] = ["0-1", "1-2", "2-4", "4-7", "unknown"];

const DAY_SECONDS: f64 = 86_400.0;

/// The bucket of `days` to a weekly reset: under one day, one to two, two to
/// four, four to seven (the ranges of `MAS-AREQ7`'s measure (d): under one
/// day against four to seven), and [`DAYS_UNKNOWN`] for no reset or one not
/// ahead. A reset beyond seven days (a clock skew; a weekly window is no
/// longer) belongs to the last bucket.
pub fn days_to_reset_bucket(days: Option<f64>) -> &'static str {
    match days {
        Some(days) if days.is_finite() && days > 0.0 => {
            if days < 1.0 {
                DAYS_TO_RESET_BUCKETS[0]
            } else if days < 2.0 {
                DAYS_TO_RESET_BUCKETS[1]
            } else if days < 4.0 {
                DAYS_TO_RESET_BUCKETS[2]
            } else {
                DAYS_TO_RESET_BUCKETS[3]
            }
        }
        _ => DAYS_UNKNOWN,
    }
}

/// The unspent share (0 to 1) of a window that reports a used percentage.
/// The one formula of the selection's `remaining_fraction` and of the status
/// surfaces.
pub fn unspent_share_from_used_percent(used_percent: f64) -> f64 {
    (1.0 - used_percent / 100.0).clamp(0.0, 1.0)
}

/// An account's weekly window as the expiry-weighted ordering reads it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeeklyExpiry {
    /// When the weekly window resets (Unix milliseconds).
    pub reset_at_ms: i64,
    /// The share of the weekly quota not yet spent, 0 to 1, when the reading
    /// states a usage.
    pub unspent_share: Option<f64>,
    /// Days from `now` to the reset; `None` when the reset is not ahead.
    pub days_to_reset: Option<f64>,
}

impl WeeklyExpiry {
    /// The reading of a weekly window that resets at `reset_at_ms` and has
    /// `unspent_share` of its quota left, at `now_ms`.
    pub fn at(reset_at_ms: i64, unspent_share: Option<f64>, now_ms: i64) -> Self {
        let seconds = (reset_at_ms - now_ms) as f64 / 1000.0;
        Self {
            reset_at_ms,
            unspent_share,
            days_to_reset: (seconds > 0.0).then(|| seconds / DAY_SECONDS),
        }
    }

    /// The [`days_to_reset_bucket`] of this reading.
    pub fn bucket(&self) -> &'static str {
        days_to_reset_bucket(self.days_to_reset)
    }
}

/// The weekly expiry of an account from its served windows at `now_ms`:
/// its account-wide `weekly` window with a reset time. `None` with no such
/// window, so a missing reading stays neutral (`MAS-INV4`).
pub fn weekly_expiry(windows: &[PacingWindow<'_>], now_ms: i64) -> Option<WeeklyExpiry> {
    let weekly = windows
        .iter()
        .find(|window| window.kind == WindowKind::Weekly && window.scope.is_empty())?;
    Some(WeeklyExpiry::at(
        weekly.reset_at_ms?,
        weekly.used_percent.map(unspent_share_from_used_percent),
        now_ms,
    ))
}

/// An account's latest binding as a surface shows it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LatestBinding {
    /// The decision reason (`policy`, `load_fallback`, `only_account`, …).
    pub reason: String,
    /// Whether the weekly reset ordering decided the binding.
    pub reset_ordering_decided: bool,
    /// When it was made (Unix milliseconds).
    pub at_ms: i64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::WindowStatus;

    const NOW: i64 = 1_800_000_000_000;
    const DAY_MS: i64 = 86_400_000;

    fn weekly(reset_in_ms: i64, used_percent: Option<f64>) -> PacingWindow<'static> {
        PacingWindow {
            kind: WindowKind::Weekly,
            scope: "",
            used_percent,
            status: WindowStatus::Ok,
            reset_at_ms: Some(NOW + reset_in_ms),
            window_seconds: Some(7 * 86_400),
        }
    }

    /// The buckets are the ranges of `MAS-AREQ7`'s measure (d), a reset not
    /// ahead has none, and the edge of a range belongs to the later one.
    #[test]
    fn t_days_to_reset_buckets_by_range() {
        for (days, bucket) in [
            (0.01, "0-1"),
            (0.99, "0-1"),
            (1.0, "1-2"),
            (1.99, "1-2"),
            (2.0, "2-4"),
            (3.99, "2-4"),
            (4.0, "4-7"),
            (6.9, "4-7"),
            (9.0, "4-7"),
        ] {
            assert_eq!(days_to_reset_bucket(Some(days)), bucket, "{days}");
        }
        for days in [
            None,
            Some(0.0),
            Some(-3.0),
            Some(f64::NAN),
            Some(f64::INFINITY),
        ] {
            assert_eq!(days_to_reset_bucket(days), DAYS_UNKNOWN, "{days:?}");
        }
        assert_eq!(DAYS_TO_RESET_BUCKETS.last(), Some(&DAYS_UNKNOWN));
    }

    /// The weekly expiry reads the account-wide weekly window only, with its
    /// unspent share from the used percentage, and is `None` without one.
    #[test]
    fn t_weekly_expiry_reads_the_weekly_window_only() {
        let five_hour = PacingWindow {
            kind: WindowKind::Rolling5h,
            reset_at_ms: Some(NOW + 3_600_000),
            ..weekly(0, Some(80.0))
        };
        let scoped = PacingWindow {
            scope: "opus",
            ..weekly(2 * DAY_MS, Some(10.0))
        };
        let windows = [
            five_hour,
            scoped,
            weekly(3 * DAY_MS + DAY_MS / 2, Some(30.0)),
        ];
        let read = weekly_expiry(&windows, NOW).expect("a weekly window");
        assert_eq!(read.reset_at_ms, NOW + 3 * DAY_MS + DAY_MS / 2);
        assert_eq!(read.unspent_share, Some(0.7));
        assert_eq!(read.days_to_reset, Some(3.5));
        assert_eq!(read.bucket(), "2-4");
        assert!(weekly_expiry(&[five_hour, scoped], NOW).is_none());
        // A reset behind the clock is a stale reading: no days, the unknown bucket.
        let stale = weekly_expiry(&[weekly(-DAY_MS, Some(0.0))], NOW).expect("stale");
        assert_eq!((stale.days_to_reset, stale.bucket()), (None, DAYS_UNKNOWN));
        // A window with no reset time reads as none.
        let no_reset = PacingWindow {
            reset_at_ms: None,
            ..weekly(0, Some(10.0))
        };
        assert!(weekly_expiry(&[no_reset], NOW).is_none());
        // Out-of-range usage is clamped.
        assert_eq!(unspent_share_from_used_percent(140.0), 0.0);
        assert_eq!(unspent_share_from_used_percent(-5.0), 1.0);
    }

    /// The vectors the WebUI view model is checked against too
    /// (`webui/app/src/viewmodel/__tests__/account-limits-vm.test.ts`).
    const SHARED_VECTORS: &str = include_str!("../tests/fixtures/expiry/vectors.json");

    #[test]
    fn t_the_shared_vectors_hold_for_the_server_rule() {
        let fixture: serde_json::Value = serde_json::from_str(SHARED_VECTORS).expect("vectors");
        let now_ms = fixture["now_ms"].as_i64().expect("now_ms");
        let vectors = fixture["vectors"].as_array().expect("vectors");
        assert!(vectors.len() >= 10, "the fixture lost its vectors");
        for vector in vectors {
            let name = vector["name"].as_str().expect("name");
            let windows: Vec<PacingWindow<'_>> = vector["windows"]
                .as_array()
                .expect("windows")
                .iter()
                .map(|row| PacingWindow {
                    kind: WindowKind::parse(row["window_kind"].as_str().expect("kind"))
                        .expect("a known kind"),
                    scope: row["scope"].as_str().expect("scope"),
                    used_percent: row["used_percent"].as_f64(),
                    status: WindowStatus::parse(row["status"].as_str().expect("status"))
                        .expect("a known status"),
                    reset_at_ms: row["reset_at_ms"].as_i64(),
                    window_seconds: row["window_seconds"].as_i64(),
                })
                .collect();
            let read = weekly_expiry(&windows, now_ms);
            let expected = &vector["expected"];
            if expected.is_null() {
                assert!(
                    read.is_none(),
                    "{name}: expected no weekly expiry, got {read:?}"
                );
                continue;
            }
            let read = read.unwrap_or_else(|| panic!("{name}: no weekly expiry"));
            assert_eq!(
                Some(read.reset_at_ms),
                expected["reset_at_ms"].as_i64(),
                "{name}: reset"
            );
            let close = |actual: Option<f64>, expected: &serde_json::Value, field: &str| match (
                actual,
                expected.as_f64(),
            ) {
                (None, None) => {}
                (Some(actual), Some(expected)) => {
                    assert!(
                        (actual - expected).abs() < 1e-9,
                        "{name}: {field} {actual} != {expected}"
                    )
                }
                (actual, _) => panic!("{name}: {field} {actual:?} != {expected}"),
            };
            close(
                read.unspent_share,
                &expected["unspent_share"],
                "unspent_share",
            );
            close(
                read.days_to_reset,
                &expected["days_to_reset"],
                "days_to_reset",
            );
            assert_eq!(
                Some(read.bucket()),
                expected["bucket"].as_str(),
                "{name}: bucket"
            );
        }
    }
}
