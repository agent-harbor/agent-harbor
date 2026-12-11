// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `%LOCALAPPDATA%\Agent Harbor\updates\last-result.json`, which the
//! relaunched app reads to show "Updated to <ver>" or the failure with its
//! log (bpp-windows-updater-question.md §3.4 step 8), and the UTC times the
//! helper writes.

use serde::{Deserialize, Serialize};

/// The result of the last `apply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastResult {
    /// The version `apply` was asked to install.
    pub version: String,
    /// The helper's exit status (`HelperStatus::code`).
    pub status: i32,
    /// `msiexec`'s exit code, when it ran.
    pub msiexec_exit_code: Option<u32>,
    /// Whether a restart finishes the update (3010).
    pub restart_required: bool,
    /// The `msiexec` log when it ran, otherwise the helper's own log.
    pub log: String,
    /// The message for the user; `None` on a plain success.
    pub reason: Option<String>,
    /// When `apply` finished, RFC 3339 UTC.
    pub finished_at: String,
}

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian
/// (Howard Hinnant's `civil_from_days`).
/// <https://howardhinnant.github.io/date_algorithms.html#civil_from_days>
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn split(unix_seconds: i64) -> (i64, u32, u32, i64, i64, i64) {
    let (y, mo, d) = civil_from_days(unix_seconds.div_euclid(86_400));
    let s = unix_seconds.rem_euclid(86_400);
    (y, mo, d, s / 3600, (s % 3600) / 60, s % 60)
}

/// `2026-11-26T10:15:00Z`.
pub fn rfc3339_utc(unix_seconds: i64) -> String {
    let (y, mo, d, h, mi, s) = split(unix_seconds);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// `20261126T101500Z`, for log file names.
pub fn file_stamp_utc(unix_seconds: i64) -> String {
    let (y, mo, d, h, mi, s) = split(unix_seconds);
    format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}Z")
}

/// Now, in seconds since the Unix epoch.
pub fn now_unix_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_result_json_is_camel_case_with_nullable_fields() {
        let r = LastResult {
            version: "0.7.1".into(),
            status: 13,
            msiexec_exit_code: Some(1603),
            restart_required: false,
            log: "C:\\l.log".into(),
            reason: Some("why".into()),
            finished_at: "2026-11-26T10:15:00Z".into(),
        };
        let v: serde_json::Value = serde_json::to_value(&r).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "version": "0.7.1",
                "status": 13,
                "msiexecExitCode": 1603,
                "restartRequired": false,
                "log": "C:\\l.log",
                "reason": "why",
                "finishedAt": "2026-11-26T10:15:00Z"
            })
        );
        let none = LastResult {
            msiexec_exit_code: None,
            reason: None,
            ..r
        };
        let v = serde_json::to_value(&none).unwrap();
        assert!(v["msiexecExitCode"].is_null());
        assert!(v["reason"].is_null());
        let back: LastResult = serde_json::from_value(v).unwrap();
        assert_eq!(back, none);
    }

    #[test]
    fn utc_formatting() {
        assert_eq!(rfc3339_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339_utc(1_795_688_100), "2026-11-26T10:15:00Z");
        assert_eq!(file_stamp_utc(1_795_688_100), "20261126T101500Z");
        assert_eq!(rfc3339_utc(-1), "1969-12-31T23:59:59Z");
    }
}
