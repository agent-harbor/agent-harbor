// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RRULE-subset parser + next-fire iterator (Phase S.3).
//!
//! Accepts the documented subset of RFC 5545 RRULE that Temporal,
//! Prefect, and Airflow all expose as portable recurrence rules:
//!
//! - `FREQ` ∈ {`MINUTELY`, `HOURLY`, `DAILY`, `WEEKLY`, `MONTHLY`,
//!   `YEARLY`}.
//! - `INTERVAL` (integer ≥ 1, default 1).
//! - `BYDAY`, `BYHOUR`, `BYMINUTE`, `BYMONTH`, `BYMONTHDAY`.
//! - `UNTIL` (inclusive end) and `COUNT` (max fires).
//!
//! Rejects:
//! - `BYSECOND` → [`ParseError::UnsupportedRRuleComponent`].
//!
//! The accepted-component list is enforced by a pre-scan because the
//! `rrule = "0.14"` crate accepts `BYSECOND` directly.

use chrono::{DateTime, TimeZone};
use chrono_tz::Tz as ChronoTz;

use crate::error::ParseError;

/// A parsed RRULE schedule.
#[derive(Debug, Clone)]
pub struct RRuleSpec {
    /// Raw RRULE body (without the `RRULE:` prefix), validated for
    /// component allowlist and parsed-but-not-yet-bound RRULE.
    raw: String,
}

impl RRuleSpec {
    /// Parse an RRULE per the spec subset.  The input may include or
    /// omit the leading `RRULE:` prefix; both are accepted because
    /// callers paste from a variety of sources.
    pub fn parse(raw: &str) -> Result<Self, ParseError> {
        let trimmed = raw.trim();
        let body = trimmed.strip_prefix("RRULE:").unwrap_or(trimmed).trim();
        validate_components(body)?;
        // We delay actual parsing to next-fire time so we can bind a
        // dtstart that matches the requested cursor's timezone.
        // Validate the body parses against an arbitrary dtstart for
        // early error detection.
        let dtstart = chrono::Utc::now().with_timezone(&chrono_tz::UTC);
        let rrule_set_str = format!(
            "DTSTART;TZID=UTC:{}\nRRULE:{body}",
            dtstart.format("%Y%m%dT%H%M%S")
        );
        let _: rrule::RRuleSet = rrule_set_str
            .parse()
            .map_err(|e: rrule::RRuleError| ParseError::InvalidRRule(e.to_string()))?;
        Ok(Self {
            raw: body.to_string(),
        })
    }

    /// Compute the next fire strictly after `after` in `tz`.
    /// Returns `None` if the RRULE is exhausted (UNTIL exceeded /
    /// COUNT consumed before any match after the cursor).
    pub fn next_after(
        &self,
        after: DateTime<ChronoTz>,
        tz: ChronoTz,
    ) -> Option<DateTime<ChronoTz>> {
        // Bind a DTSTART that lets the RRULE crate compute candidates
        // around the cursor.  We use a fixed early DTSTART (year
        // 1970-01-01 00:00 in the configured timezone) and ask the
        // crate to filter ">= after"; the `.after()` filter is
        // INCLUSIVE so we step `after` forward by 1 second to enforce
        // the strict-> semantics the scheduler needs.
        let dtstart_naive =
            chrono::NaiveDateTime::parse_from_str("1970-01-01T00:00:00", "%Y-%m-%dT%H:%M:%S")
                .ok()?;
        let dtstart_tz = match tz.from_local_datetime(&dtstart_naive) {
            chrono::offset::LocalResult::Single(dt) => dt,
            chrono::offset::LocalResult::Ambiguous(dt, _) => dt,
            chrono::offset::LocalResult::None => return None,
        };
        let set_str = format!(
            "DTSTART;TZID={}:{}\nRRULE:{}",
            tz.name(),
            dtstart_naive.format("%Y%m%dT%H%M%S"),
            self.raw,
        );
        let set: rrule::RRuleSet = set_str.parse().ok()?;

        // Convert chrono_tz::Tz cursor → rrule::Tz cursor (the rrule
        // crate wraps chrono_tz::Tz in its own enum so it can also
        // represent `Local`).
        let rrule_cursor: DateTime<rrule::Tz> =
            (after + chrono::Duration::seconds(1)).with_timezone(&rrule::Tz::Tz(tz));
        let set = set.after(rrule_cursor);
        // .all(limit) returns the first N occurrences AFTER `after`.
        // Cap at 1 to find just the next one.
        let result = set.all(1);
        let _ = dtstart_tz; // sanity-checks that the configured tz can
        // resolve the dtstart wall-clock string.
        // Convert rrule::Tz back to chrono_tz::Tz.
        result.dates.into_iter().next().map(|dt| dt.with_timezone(&tz))
    }

    /// Surface the original RRULE body for diagnostic logging.
    pub fn raw(&self) -> &str {
        &self.raw
    }
}

/// Reject components outside the spec's allowlist.  The `rrule`
/// crate accepts `BYSECOND` directly; we pre-scan the body for the
/// disallowed tokens before handing it over.
fn validate_components(body: &str) -> Result<(), ParseError> {
    // Allowlist per spec §"RRULE syntax (subset)".
    const ALLOWED: &[&str] = &[
        "FREQ",
        "INTERVAL",
        "BYDAY",
        "BYHOUR",
        "BYMINUTE",
        "BYMONTH",
        "BYMONTHDAY",
        "UNTIL",
        "COUNT",
        "WKST",
    ];
    for pair in body.split(';') {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        let (key, _) = pair
            .split_once('=')
            .ok_or_else(|| ParseError::InvalidRRule(format!("malformed RRULE pair: {pair:?}")))?;
        let key_upper = key.trim().to_ascii_uppercase();
        if key_upper == "BYSECOND" {
            return Err(ParseError::UnsupportedRRuleComponent("BYSECOND".into()));
        }
        if !ALLOWED.contains(&key_upper.as_str()) {
            return Err(ParseError::UnsupportedRRuleComponent(key_upper));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use chrono_tz::UTC;

    #[test]
    fn parses_weekly_monday() {
        let r = RRuleSpec::parse("FREQ=WEEKLY;BYDAY=MO").expect("parse");
        let cursor = UTC.with_ymd_and_hms(2026, 6, 11, 12, 0, 0).unwrap();
        let next = r.next_after(cursor, UTC).expect("fire");
        assert_eq!(next.weekday(), chrono::Weekday::Mon);
    }

    #[test]
    fn parses_first_monday_each_month() {
        let r = RRuleSpec::parse("FREQ=MONTHLY;BYDAY=1MO").expect("parse");
        let cursor = UTC.with_ymd_and_hms(2026, 6, 11, 12, 0, 0).unwrap();
        let next = r.next_after(cursor, UTC).expect("fire");
        // First Monday of July 2026 is 2026-07-06.
        assert_eq!(next.weekday(), chrono::Weekday::Mon);
        // Day must be the first occurrence (≤ 7).
        use chrono::Datelike;
        assert!(next.day() <= 7);
    }

    #[test]
    fn rejects_bysecond() {
        let err = RRuleSpec::parse("FREQ=MINUTELY;BYSECOND=30").unwrap_err();
        assert!(matches!(err, ParseError::UnsupportedRRuleComponent(c) if c == "BYSECOND"));
    }

    #[test]
    fn rejects_unknown_component() {
        let err = RRuleSpec::parse("FREQ=DAILY;ZZZ=1").unwrap_err();
        assert!(matches!(err, ParseError::UnsupportedRRuleComponent(_)));
    }

    #[test]
    fn count_caps_total() {
        let r = RRuleSpec::parse("FREQ=DAILY;COUNT=3").expect("parse");
        // After the COUNT is consumed there is no next fire.
        let cursor = UTC.with_ymd_and_hms(2030, 1, 1, 0, 0, 0).unwrap();
        let next = r.next_after(cursor, UTC);
        // The DTSTART we use internally is 1970-01-01 so COUNT=3
        // means days 1, 2, 3 of January 1970 — all behind the cursor.
        assert!(
            next.is_none(),
            "COUNT exhausted should return None; got {next:?}"
        );
    }

    #[test]
    fn parses_rrule_prefix() {
        let r = RRuleSpec::parse("RRULE:FREQ=WEEKLY;BYDAY=FR").expect("parse");
        let cursor = UTC.with_ymd_and_hms(2026, 6, 11, 12, 0, 0).unwrap();
        let next = r.next_after(cursor, UTC).expect("fire");
        assert_eq!(next.weekday(), chrono::Weekday::Fri);
    }

    use chrono::Datelike;
}
