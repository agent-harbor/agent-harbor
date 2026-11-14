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
//!
//! # Anchoring (`DTSTART`)
//!
//! RFC 5545 counts `COUNT` and steps `INTERVAL` from the rule's `DTSTART`
//! (<https://www.rfc-editor.org/rfc/rfc5545#section-3.3.10>), and takes the
//! time-of-day fields a rule leaves unset from it. The scheduler persists no
//! `DTSTART` of its own, so the caller supplies one: for a scheduled task it
//! is the task's creation instant (`created_at`), so `COUNT=3` is three fires
//! and `INTERVAL=2` alternates from the schedule's creation, not from 1970.
//! [`rrule_dtstart`] rounds it up to the next whole minute, so the anchor
//! itself is a fire strictly after the creation instant and counts towards
//! `COUNT` (a `DTSTART` in the past would consume one occurrence before the
//! first fire).
//!
//! # Wall clock and DST
//!
//! Occurrences are generated on the naive local wall clock of the configured
//! timezone and then resolved to instants exactly like cron candidates
//! ([`crate::cron_expr`]): a time inside a spring-forward gap fires at the
//! first valid wall-clock time after the gap, a repeated fall-back time at
//! its first instant. A UTC `UNTIL` is converted to the same wall clock, so
//! the bound keeps its meaning.

use chrono::{DateTime, Duration, NaiveDateTime, TimeZone, Timelike, Utc};
use chrono_tz::Tz as ChronoTz;

use crate::cron_expr::resolve_wall_clock;
use crate::error::ParseError;

/// The `DTSTART` an RRULE anchored at `anchor` uses: `anchor` rounded up to
/// the next whole minute (strictly after it). See the module docs.
pub fn rrule_dtstart(anchor: DateTime<Utc>) -> DateTime<Utc> {
    let floor = anchor.with_second(0).and_then(|t| t.with_nanosecond(0)).unwrap_or(anchor);
    floor + Duration::minutes(1)
}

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
        // We delay actual parsing to next-fire time so we can bind the
        // caller's DTSTART. Validate the body parses against an arbitrary
        // DTSTART for early error detection.
        let dtstart = chrono::Utc::now();
        let rrule_set_str = format!("DTSTART:{}Z\nRRULE:{body}", dtstart.format("%Y%m%dT%H%M%S"));
        let _: rrule::RRuleSet = rrule_set_str
            .parse()
            .map_err(|e: rrule::RRuleError| ParseError::InvalidRRule(e.to_string()))?;
        Ok(Self {
            raw: body.to_string(),
        })
    }

    /// Compute the next fire strictly after `after`, with the rule's
    /// wall-clock fields read in `tz` and its `DTSTART` at `dtstart` (see
    /// the module docs; [`rrule_dtstart`] derives it from an anchor).
    /// Returns `None` if the RRULE is exhausted (UNTIL exceeded / COUNT
    /// consumed before any occurrence after the cursor).
    pub fn next_after(
        &self,
        after: DateTime<ChronoTz>,
        tz: ChronoTz,
        dtstart: DateTime<Utc>,
    ) -> Option<DateTime<ChronoTz>> {
        // The occurrences are generated on the wall clock, with UTC standing
        // in for "naive": no local time is skipped, and each candidate is
        // resolved in `tz` afterwards.
        let wall_dtstart = dtstart.with_timezone(&tz).naive_local();
        let set_str = format!(
            "DTSTART:{}Z\nRRULE:{}",
            wall_dtstart.format("%Y%m%dT%H%M%S"),
            wall_clock_until(&self.raw, tz),
        );
        let set: rrule::RRuleSet = set_str.parse().ok()?;
        let cursor = after.naive_local();
        for occurrence in &set {
            let wall: NaiveDateTime = occurrence.naive_utc();
            if wall <= cursor {
                continue;
            }
            if let Some(fire) = resolve_wall_clock(&tz, wall) {
                if fire > after {
                    return Some(fire);
                }
            }
        }
        None
    }

    /// Surface the original RRULE body for diagnostic logging.
    pub fn raw(&self) -> &str {
        &self.raw
    }
}

/// Rewrite a UTC `UNTIL=…Z` to the wall clock of `tz` (still spelled as a
/// UTC value, matching the wall-clock `DTSTART`), so the bound keeps its
/// instant when the occurrences are generated on the wall clock. Any other
/// `UNTIL` form (a date, a floating time) is already a wall-clock value.
fn wall_clock_until(body: &str, tz: ChronoTz) -> String {
    body.split(';')
        .map(|pair| {
            let Some((key, value)) = pair.split_once('=') else {
                return pair.to_string();
            };
            if !key.trim().eq_ignore_ascii_case("UNTIL") {
                return pair.to_string();
            }
            let Some(utc) = value
                .trim()
                .strip_suffix('Z')
                .and_then(|v| NaiveDateTime::parse_from_str(v, "%Y%m%dT%H%M%S").ok())
            else {
                return pair.to_string();
            };
            let wall = Utc.from_utc_datetime(&utc).with_timezone(&tz).naive_local();
            format!("{key}={}Z", wall.format("%Y%m%dT%H%M%S"))
        })
        .collect::<Vec<_>>()
        .join(";")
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
        let next = r.next_after(cursor, UTC, cursor.with_timezone(&chrono::Utc)).expect("fire");
        assert_eq!(next.weekday(), chrono::Weekday::Mon);
    }

    #[test]
    fn parses_first_monday_each_month() {
        let r = RRuleSpec::parse("FREQ=MONTHLY;BYDAY=1MO").expect("parse");
        let cursor = UTC.with_ymd_and_hms(2026, 6, 11, 12, 0, 0).unwrap();
        let next = r.next_after(cursor, UTC, cursor.with_timezone(&chrono::Utc)).expect("fire");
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
        // COUNT is the number of fires counted from DTSTART: three fires,
        // then none (issue 2026-10-11-cron-and-rrule-schedules-fire-on-
        // different-days-than-specified: the old 1970 DTSTART exhausted
        // the count before any real fire).
        let r = RRuleSpec::parse("FREQ=DAILY;COUNT=3").expect("parse");
        let created = chrono::Utc.with_ymd_and_hms(2026, 6, 11, 12, 0, 30).unwrap();
        let dtstart = rrule_dtstart(created);
        let mut cursor = created.with_timezone(&UTC);
        let mut fires = Vec::new();
        while let Some(next) = r.next_after(cursor, UTC, dtstart) {
            fires.push(next);
            cursor = next;
            assert!(fires.len() <= 3, "COUNT=3 produced more fires: {fires:?}");
        }
        assert_eq!(
            fires,
            vec![
                UTC.with_ymd_and_hms(2026, 6, 11, 12, 1, 0).unwrap(),
                UTC.with_ymd_and_hms(2026, 6, 12, 12, 1, 0).unwrap(),
                UTC.with_ymd_and_hms(2026, 6, 13, 12, 1, 0).unwrap(),
            ]
        );
    }

    #[test]
    fn parses_rrule_prefix() {
        let r = RRuleSpec::parse("RRULE:FREQ=WEEKLY;BYDAY=FR").expect("parse");
        let cursor = UTC.with_ymd_and_hms(2026, 6, 11, 12, 0, 0).unwrap();
        let next = r.next_after(cursor, UTC, cursor.with_timezone(&chrono::Utc)).expect("fire");
        assert_eq!(next.weekday(), chrono::Weekday::Fri);
    }

    use chrono::Datelike;
}
