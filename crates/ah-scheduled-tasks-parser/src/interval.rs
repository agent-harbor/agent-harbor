// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ISO 8601 duration parser + next-fire iterator (Phase S.3).
//!
//! Accepts:
//! - `PT*H*M*S` plus the day-level forms (`P1D`, `P7D`).
//!
//! Rejects:
//! - `P1M` / `P1Y` (variable length: months and years cannot be
//!   resolved without an anchor, and the scheduler refuses to choose
//!   one).  See [`ParseError::UnsupportedIntervalUnit`].

use chrono::{DateTime, Duration, Utc};
use iso8601_duration::Duration as IsoDuration;

use crate::error::ParseError;

/// A parsed interval schedule.  See module docs.
#[derive(Debug, Clone)]
pub struct IntervalSpec {
    /// The parsed duration as a fixed [`chrono::Duration`].  Months
    /// and years are explicitly rejected because they cannot be
    /// resolved to a fixed-length offset without an anchor.
    pub duration: Duration,
    /// Optional anchor that pins the cadence.  `None` means the
    /// scheduler computes fires from the row's `created_at`.
    pub anchor_at: Option<DateTime<Utc>>,
}

impl IntervalSpec {
    /// Parse an ISO 8601 duration into a fixed [`chrono::Duration`].
    ///
    /// `anchor_at` is passed through verbatim (the constructor is
    /// where the next-fire computation needs it).
    pub fn parse(raw: &str, anchor_at: Option<DateTime<Utc>>) -> Result<Self, ParseError> {
        let trimmed = raw.trim();
        let parsed = IsoDuration::parse(trimmed)
            .map_err(|e| ParseError::InvalidInterval(format!("{raw:?}: {e:?}")))?;

        // Reject variable-length units (years and months).
        if parsed.year != 0.0 {
            return Err(ParseError::UnsupportedIntervalUnit("years (Y)".into()));
        }
        if parsed.month != 0.0 {
            return Err(ParseError::UnsupportedIntervalUnit("months (M)".into()));
        }

        // Convert the fixed-length pieces into a chrono::Duration.
        // The crate represents each field as f32; the multiplication
        // is done in i64 seconds to avoid drift.
        let total_secs = (parsed.day as f64) * 86_400.0
            + (parsed.hour as f64) * 3_600.0
            + (parsed.minute as f64) * 60.0
            + (parsed.second as f64);
        if total_secs <= 0.0 {
            return Err(ParseError::InvalidInterval(format!(
                "duration must be positive: {raw:?}"
            )));
        }
        let duration = Duration::milliseconds((total_secs * 1_000.0).round() as i64);
        Ok(Self {
            duration,
            anchor_at,
        })
    }

    /// Compute the next fire strictly after `after`.
    ///
    /// When `anchor_at` is set: the cadence is pinned to that anchor
    /// and the next fire is `anchor_at + N * duration` for the
    /// smallest `N >= 0` placing the result strictly after `after`.
    /// When the anchor itself is strictly after `after`, the anchor
    /// itself is the next fire (`N = 0`).
    ///
    /// Without `anchor_at`: the cadence is referenced to the Unix
    /// epoch and the next fire is the next epoch-aligned step
    /// strictly after `after`.
    pub fn next_after(&self, after: DateTime<Utc>) -> DateTime<Utc> {
        let step_secs = self.duration.num_seconds();
        debug_assert!(step_secs > 0, "parse() rejects non-positive durations");

        match self.anchor_at {
            Some(anchor) => {
                if anchor > after {
                    return anchor;
                }
                let delta_secs = (after - anchor).num_seconds();
                let next_n = delta_secs / step_secs + 1;
                anchor + Duration::seconds(step_secs * next_n)
            }
            None => {
                // Round `after` up to the next multiple of step_secs
                // since the Unix epoch, strict ">" semantics.
                let after_secs = after.timestamp();
                let n = after_secs / step_secs + 1;
                DateTime::<Utc>::from_timestamp(n * step_secs, 0).unwrap_or(after)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn t(year: i32, month: u32, day: u32, hour: u32, min: u32, sec: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(year, month, day, hour, min, sec).unwrap()
    }

    #[test]
    fn parses_pt2h_and_steps() {
        let spec = IntervalSpec::parse("PT2H", None).unwrap();
        assert_eq!(spec.duration.num_seconds(), 7200);
        let next = spec.next_after(t(2026, 1, 1, 0, 0, 0));
        assert_eq!(next, t(2026, 1, 1, 2, 0, 0));
    }

    #[test]
    fn parses_pt30m_pt15s_p1d_p7d() {
        assert_eq!(
            IntervalSpec::parse("PT30M", None).unwrap().duration.num_seconds(),
            1800
        );
        assert_eq!(
            IntervalSpec::parse("PT15S", None).unwrap().duration.num_seconds(),
            15
        );
        assert_eq!(
            IntervalSpec::parse("P1D", None).unwrap().duration.num_seconds(),
            86_400
        );
        assert_eq!(
            IntervalSpec::parse("P7D", None).unwrap().duration.num_seconds(),
            7 * 86_400
        );
    }

    #[test]
    fn rejects_month_and_year_units() {
        let err = IntervalSpec::parse("P1M", None).unwrap_err();
        assert!(matches!(err, ParseError::UnsupportedIntervalUnit(_)));
        let err = IntervalSpec::parse("P1Y", None).unwrap_err();
        assert!(matches!(err, ParseError::UnsupportedIntervalUnit(_)));
    }

    #[test]
    fn anchor_pinned_cadence() {
        let anchor = t(2026, 1, 1, 0, 0, 0);
        let spec = IntervalSpec::parse("PT2H", Some(anchor)).unwrap();
        // Anchor itself is the next fire when `after < anchor`.
        let next = spec.next_after(t(2025, 12, 31, 0, 0, 0));
        assert_eq!(next, anchor);
        // After is exactly on a boundary → step forward by one.
        let next = spec.next_after(t(2026, 1, 1, 2, 0, 0));
        assert_eq!(next, t(2026, 1, 1, 4, 0, 0));
        // After is between boundaries → next boundary.
        let next = spec.next_after(t(2026, 1, 1, 2, 30, 0));
        assert_eq!(next, t(2026, 1, 1, 4, 0, 0));
    }

    #[test]
    fn anchorless_cadence_aligns_to_epoch() {
        let spec = IntervalSpec::parse("PT1H", None).unwrap();
        // Strict ">": exactly-on-boundary returns the next one.
        let next = spec.next_after(t(2026, 6, 11, 12, 0, 0));
        assert_eq!(next, t(2026, 6, 11, 13, 0, 0));
    }

    #[test]
    fn rejects_zero_duration() {
        let err = IntervalSpec::parse("PT0S", None).unwrap_err();
        assert!(matches!(err, ParseError::InvalidInterval(_)));
    }

    #[test]
    fn rejects_garbage() {
        let err = IntervalSpec::parse("nonsense", None).unwrap_err();
        assert!(matches!(err, ParseError::InvalidInterval(_)));
    }
}
