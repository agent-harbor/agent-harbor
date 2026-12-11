// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Usage readings: an account's `five_hour` and `seven_day` windows at one
//! moment (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Usage readings",
//! § "Calibrating the session share"; CLD-AREQ5, CLD-AREQ10).
//!
//! Everything here is pure: no I/O, and the clock is a parameter.
//!
//! * [`reading_from_rate_limit_info`] makes a reading of a
//!   `rate_limit_event`'s `rate_limit_info.unifiedWindows`;
//! * [`newer_reading`] picks the account's reading of two sources;
//! * [`staleness`] says whether a reading may decide anything (fresh for
//!   [`FRESH_FOR_MS`], every window present and not rolled over);
//! * [`window_has_headroom`] and [`waiting_on_limit`] are the policy's two
//!   tests of a window;
//! * [`calibrate_session_share`] refines an account's session share from
//!   the readings its launches were decided by.

use ah_domain_types::cloud_account::{CloudAccountUsageRecord, CloudUsageWindow};
use serde_json::Value;

use crate::watch::epoch_ms;

/// How long a reading is fresh: 15 minutes (CLD-AREQ10).
pub const FRESH_FOR_MS: i64 = 15 * 60 * 1000;
/// The `unifiedWindows` key of the five-hour window.
pub const FIVE_HOUR: &str = "five_hour";
/// The `unifiedWindows` key of the weekly window.
pub const SEVEN_DAY: &str = "seven_day";
/// The rate-limit status that stops a turn.
pub const REJECTED: &str = "rejected";
/// The default floor of headroom a window keeps.
pub const DEFAULT_HEADROOM_FLOOR: f64 = 0.05;
/// The default share of the `seven_day` window one session is expected to
/// use (an estimate from the manual run; spec § `ah cloud preflight`).
pub const DEFAULT_SESSION_SHARE: f64 = 0.003;
/// The fewest samples a calibrated session share needs.
pub const MIN_CALIBRATION_SAMPLES: usize = 3;
/// The calibrated session share is clamped to this range.
pub const SESSION_SHARE_CLAMP: (f64, f64) = (0.0005, 0.05);
/// Two readings belong to one `seven_day` window when their `resetsAt`
/// differ by at most this much.
pub const SAME_WINDOW_TOLERANCE_MS: i64 = 60 * 1000;

/// One window of a `unifiedWindows` object: `utilization`, `resetsAt`
/// (seconds or milliseconds) and `status`. `None` without a numeric
/// utilization.
pub fn window_of(value: &Value) -> Option<CloudUsageWindow> {
    let utilization = value.get("utilization").and_then(Value::as_f64)?;
    Some(CloudUsageWindow {
        utilization,
        resets_at_ms: value.get("resetsAt").and_then(epoch_ms),
        status: value.get("status").and_then(Value::as_str).unwrap_or_default().to_owned(),
    })
}

/// The reading a `rate_limit_info` gives, observed at `observed_at_ms` on
/// `host` from `source` (`session:<id>`). `None` when it names neither
/// window.
pub fn reading_from_rate_limit_info(
    info: &Value,
    account: &str,
    host: &str,
    observed_at_ms: i64,
    source: &str,
) -> Option<CloudAccountUsageRecord> {
    let windows = info.get("unifiedWindows")?;
    let five_hour = windows.get(FIVE_HOUR).and_then(window_of);
    let seven_day = windows.get(SEVEN_DAY).and_then(window_of);
    if five_hour.is_none() && seven_day.is_none() {
        return None;
    }
    Some(CloudAccountUsageRecord {
        account: account.to_owned(),
        host: host.to_owned(),
        observed_at_ms,
        source: source.to_owned(),
        five_hour,
        seven_day,
    })
}

/// The newer of two readings (by `observed_at_ms`; `a` on a tie).
pub fn newer_reading(
    a: Option<CloudAccountUsageRecord>,
    b: Option<CloudAccountUsageRecord>,
) -> Option<CloudAccountUsageRecord> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if b.observed_at_ms > a.observed_at_ms {
            b
        } else {
            a
        }),
        (a, b) => a.or(b),
    }
}

/// Why a reading may not decide anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Staleness {
    /// No reading.
    Missing,
    /// Older than [`FRESH_FOR_MS`].
    TooOld,
    /// The named window is absent.
    NoWindow(&'static str),
    /// The named window's `resetsAt` has passed (it rolled over since).
    RolledOver(&'static str),
}

impl Staleness {
    /// One line for a check's detail or a refusal.
    pub fn describe(self) -> String {
        match self {
            Self::Missing => "no usage reading".to_owned(),
            Self::TooOld => "the usage reading is older than 15 minutes".to_owned(),
            Self::NoWindow(w) => format!("the usage reading has no {w} window"),
            Self::RolledOver(w) => format!("the {w} window reset after the reading"),
        }
    }
}

/// `None` when `reading` may decide at `now_ms`, else why not.
pub fn staleness(reading: Option<&CloudAccountUsageRecord>, now_ms: i64) -> Option<Staleness> {
    let Some(reading) = reading else {
        return Some(Staleness::Missing);
    };
    if now_ms - reading.observed_at_ms > FRESH_FOR_MS {
        return Some(Staleness::TooOld);
    }
    // An account without a five-hour cap has no `five_hour` window (absent,
    // or null in `/api/oauth/usage`; 18 of 28 accounts on 2026-12-10): that
    // is no limit, not a missing reading. The weekly window is always there.
    let Some(seven) = &reading.seven_day else {
        return Some(Staleness::NoWindow(SEVEN_DAY));
    };
    for (name, window) in [
        (FIVE_HOUR, reading.five_hour.as_ref()),
        (SEVEN_DAY, Some(seven)),
    ] {
        if window.is_some_and(|w| w.resets_at_ms.is_some_and(|reset| reset <= now_ms)) {
            return Some(Staleness::RolledOver(name));
        }
    }
    None
}

/// Utilization differences smaller than this are equality: readings carry
/// a few decimals, and `1 − 0.95` is a hair above `0.05` in binary floating
/// point.
pub const UTILIZATION_EPSILON: f64 = 1e-9;

/// Whether headroom `1 − used` stays above `floor` (by more than
/// [`UTILIZATION_EPSILON`]).
pub fn above_floor(used: f64, floor: f64) -> bool {
    1.0 - used - floor > UTILIZATION_EPSILON
}

/// Whether `window` has headroom above `floor`: `1 − utilization > floor`
/// and its status is not `rejected`.
pub fn window_has_headroom(window: &CloudUsageWindow, floor: f64) -> bool {
    window.status != REJECTED && above_floor(window.utilization, floor)
}

/// Whether the account is waiting on its limit at `now_ms`: its reading has
/// a `rejected` window whose `resetsAt` has not passed (or is unknown), or
/// the registry holds one of its sessions in `waiting-limit` observed at or
/// after the reading (`waiting_limit_observed_ms`: the newest such
/// observation).
pub fn waiting_on_limit(
    reading: Option<&CloudAccountUsageRecord>,
    waiting_limit_observed_ms: Option<i64>,
    now_ms: i64,
) -> bool {
    let rejected = reading.is_some_and(|r| {
        [&r.five_hour, &r.seven_day]
            .into_iter()
            .flatten()
            .any(|w| w.status == REJECTED && w.resets_at_ms.is_none_or(|reset| reset > now_ms))
    });
    let session_says = match (waiting_limit_observed_ms, reading) {
        (Some(observed), Some(r)) => observed >= r.observed_at_ms,
        (Some(_), None) => true,
        (None, _) => false,
    };
    rejected || session_says
}

/// The `seven_day` reading one launch was decided by.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LaunchUsage {
    /// When that reading was observed.
    pub observed_at_ms: i64,
    /// Its `seven_day` utilization.
    pub utilization: f64,
    /// Its `seven_day` `resetsAt`.
    pub resets_at_ms: i64,
}

/// The session share a decision uses, and where it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionShare {
    /// The share of the `seven_day` window per session.
    pub value: f64,
    /// `configured`, or `calibrated from <n> samples`.
    pub source: String,
}

/// The account's session share (spec § Calibrating the session share).
/// `launches` are the account's launches in the order they started, each
/// with the reading it was decided by. They are grouped by that reading;
/// between two consecutive readings of one `seven_day` window, the sample
/// is the rise in utilization divided by the launches made on the earlier
/// reading. With at least [`MIN_CALIBRATION_SAMPLES`] samples the share is
/// their median clamped to [`SESSION_SHARE_CLAMP`]; otherwise `configured`.
pub fn calibrate_session_share(launches: &[LaunchUsage], configured: f64) -> SessionShare {
    // Groups of consecutive launches on one reading: (reading, launches).
    let mut groups: Vec<(LaunchUsage, usize)> = Vec::new();
    for launch in launches {
        match groups.last_mut() {
            Some((reading, count)) if reading.observed_at_ms == launch.observed_at_ms => {
                *count += 1;
            }
            _ => groups.push((*launch, 1)),
        }
    }
    let mut samples: Vec<f64> = groups
        .windows(2)
        .filter_map(|pair| {
            let ((earlier, launched), (later, _)) = (pair[0], pair[1]);
            let same_window =
                (later.resets_at_ms - earlier.resets_at_ms).abs() <= SAME_WINDOW_TOLERANCE_MS;
            let rise = later.utilization - earlier.utilization;
            (same_window && later.observed_at_ms > earlier.observed_at_ms && rise > 0.0)
                .then(|| rise / launched as f64)
        })
        .filter(|s| s.is_finite())
        .collect();
    if samples.len() < MIN_CALIBRATION_SAMPLES {
        return SessionShare {
            value: configured,
            source: "configured".to_owned(),
        };
    }
    samples.sort_by(f64::total_cmp);
    let mid = samples.len() / 2;
    let median = if samples.len().is_multiple_of(2) {
        (samples[mid - 1] + samples[mid]) / 2.0
    } else {
        samples[mid]
    };
    SessionShare {
        value: median.clamp(SESSION_SHARE_CLAMP.0, SESSION_SHARE_CLAMP.1),
        source: format!("calibrated from {} samples", samples.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: i64 = 1_800_000_000_000;

    fn window(utilization: f64, reset: i64, status: &str) -> Option<CloudUsageWindow> {
        Some(CloudUsageWindow {
            utilization,
            resets_at_ms: Some(reset),
            status: status.into(),
        })
    }

    fn reading(observed: i64) -> CloudAccountUsageRecord {
        CloudAccountUsageRecord {
            account: "a".into(),
            host: "h".into(),
            observed_at_ms: observed,
            source: "session:session_1".into(),
            five_hour: window(0.2, NOW + 3_600_000, "allowed"),
            seven_day: window(0.5, NOW + 86_400_000, "allowed"),
        }
    }

    #[test]
    fn a_rate_limit_info_gives_both_windows_in_milliseconds() {
        let info = json!({"status": "allowed", "unifiedWindows": {
            "five_hour": {"utilization": 0.12, "resetsAt": 1_800_003_600_i64, "status": "allowed"},
            "seven_day": {"utilization": 0.88, "resetsAt": "1800086400", "status": "allowed_warning"},
            "seven_day_overage_included": {"utilization": 0.1}}});
        let r = reading_from_rate_limit_info(&info, "a", "h", 5, "session:s").unwrap();
        assert_eq!(r.five_hour.unwrap().resets_at_ms, Some(1_800_003_600_000));
        let seven = r.seven_day.unwrap();
        assert_eq!(seven.utilization, 0.88);
        assert_eq!(seven.status, "allowed_warning");
        assert_eq!(
            reading_from_rate_limit_info(&json!({"status": "allowed"}), "a", "h", 5, "s"),
            None
        );
    }

    #[test]
    fn staleness_never_lets_an_old_or_rolled_over_reading_decide() {
        assert_eq!(staleness(None, NOW), Some(Staleness::Missing));
        assert_eq!(staleness(Some(&reading(NOW - FRESH_FOR_MS)), NOW), None);
        assert_eq!(
            staleness(Some(&reading(NOW - FRESH_FOR_MS - 1)), NOW),
            Some(Staleness::TooOld)
        );
        let mut r = reading(NOW);
        r.five_hour = None;
        assert_eq!(
            staleness(Some(&r), NOW),
            None,
            "no five-hour window is no five-hour cap"
        );
        let mut r = reading(NOW);
        r.seven_day = None;
        assert_eq!(
            staleness(Some(&r), NOW),
            Some(Staleness::NoWindow(SEVEN_DAY))
        );
        let mut r = reading(NOW);
        r.seven_day = window(0.1, NOW, "allowed");
        assert_eq!(
            staleness(Some(&r), NOW),
            Some(Staleness::RolledOver(SEVEN_DAY))
        );
    }

    #[test]
    fn headroom_and_waiting_on_the_limit() {
        assert!(window_has_headroom(
            &window(0.9, 0, "allowed").unwrap(),
            0.05
        ));
        assert!(!window_has_headroom(
            &window(0.95, 0, "allowed").unwrap(),
            0.05
        ));
        assert!(!window_has_headroom(
            &window(0.1, 0, REJECTED).unwrap(),
            0.05
        ));
        let mut r = reading(NOW - 10);
        assert!(!waiting_on_limit(Some(&r), None, NOW));
        assert!(waiting_on_limit(Some(&r), Some(NOW - 10), NOW));
        assert!(
            !waiting_on_limit(Some(&r), Some(NOW - 11), NOW),
            "an older session state yields to the reading"
        );
        r.five_hour = window(1.0, NOW + 1, REJECTED);
        assert!(waiting_on_limit(Some(&r), None, NOW));
        r.five_hour = window(1.0, NOW, REJECTED);
        assert!(
            !waiting_on_limit(Some(&r), None, NOW),
            "a rejected window that reset no longer waits"
        );
        assert!(waiting_on_limit(None, Some(1), NOW));
    }

    fn launch(observed: i64, utilization: f64) -> LaunchUsage {
        LaunchUsage {
            observed_at_ms: observed,
            utilization,
            resets_at_ms: NOW,
        }
    }

    #[test]
    fn calibration_is_the_median_per_launch_rise_clamped() {
        // Two launches on reading 1 (0.10), one on 2 (0.12), one on 3 (0.13),
        // one on 4 (0.20): samples 0.01, 0.01, 0.07 → median 0.01.
        let launches = [
            launch(1, 0.10),
            launch(1, 0.10),
            launch(2, 0.12),
            launch(3, 0.13),
            launch(4, 0.20),
        ];
        let share = calibrate_session_share(&launches, 0.003);
        assert!((share.value - 0.01).abs() < 1e-9, "{share:?}");
        assert_eq!(share.source, "calibrated from 3 samples");
        // Too few samples, or only falling readings: the configured value.
        assert_eq!(
            calibrate_session_share(&launches[..3], 0.003).source,
            "configured"
        );
        let falling = [
            launch(1, 0.5),
            launch(2, 0.4),
            launch(3, 0.3),
            launch(4, 0.2),
        ];
        assert_eq!(calibrate_session_share(&falling, 0.003).value, 0.003);
        // A new weekly window between two readings gives no sample.
        let mut other_window = launches;
        other_window[4].resets_at_ms = NOW + 7 * 86_400_000;
        assert_eq!(
            calibrate_session_share(&other_window, 0.003).source,
            "configured"
        );
        // Clamped above.
        let steep = [
            launch(1, 0.0),
            launch(2, 0.5),
            launch(3, 0.9),
            launch(4, 1.0),
        ];
        assert_eq!(
            calibrate_session_share(&steep, 0.003).value,
            SESSION_SHARE_CLAMP.1
        );
    }
}
