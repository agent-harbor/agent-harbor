// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cron-expression parser + next-fire iterator (Phase S.3).
//!
//! Accepts the 5-field POSIX cron form documented in
//! `specs/Public/Scheduled-Tasks.md`:
//!
//! - 5 fields: `minute hour day-of-month month day-of-week`.
//! - Aliases: `@yearly` / `@annually` / `@monthly` / `@weekly` /
//!   `@daily` / `@midnight` / `@hourly`.
//! - Steps (`*/15`, `0-30/10`), ranges (`0-30`), lists (`1,15,30`).
//!
//! Rejects:
//! - `@reboot` (no defined meaning in the AH scheduler).
//! - The 6-field seconds form (Scheduled Tasks operate at one-minute
//!   precision per the non-goals).
//!
//! Tolerates:
//! - 6-field expressions with a Quartz-style trailing year column.
//!   The year column is silently dropped + a warning is logged.
//!
//! # Choice of normalisation
//!
//! The underlying `cron = "0.16"` crate expects 6 or 7 fields
//! (seconds, ..., [year]).  We normalise our 5-field input by
//! prepending `"0"` for the seconds field before feeding the crate.
//! `@reboot` and the disallowed 6-field seconds form are caught by a
//! pre-scan before the crate ever sees them.

use std::str::FromStr;

use chrono::{DateTime, TimeZone};
use cron::Schedule;

use crate::error::ParseError;

/// A parsed cron expression that can yield successive fire times in
/// a configured timezone.
#[derive(Debug, Clone)]
pub struct CronExpression {
    parsed: Schedule,
    raw: String,
}

impl CronExpression {
    /// Parse a cron expression per the spec rules.  See module docs.
    pub fn parse(raw: &str) -> Result<Self, ParseError> {
        let canonical = normalise(raw)?;
        let parsed = Schedule::from_str(&canonical)
            .map_err(|e| ParseError::InvalidCron(format!("{raw:?}: {e}")))?;
        Ok(Self {
            parsed,
            raw: raw.to_string(),
        })
    }

    /// Yield the next fire after `after` in the supplied timezone.
    /// Returns `None` if the schedule is exhausted (the `cron` crate
    /// uses year bounds that effectively make this very rare for
    /// 5-field expressions).
    pub fn next_after<Tz>(&self, after: DateTime<Tz>) -> Option<DateTime<Tz>>
    where
        Tz: TimeZone,
    {
        let mut iter = self.parsed.after(&after);
        iter.next()
    }

    /// Surface the original input for diagnostic logging.
    pub fn raw(&self) -> &str {
        &self.raw
    }
}

/// Convert a 5-field POSIX cron + the accepted aliases to the
/// 6-field form the `cron` crate expects, rejecting `@reboot` and
/// the 6-field seconds form along the way.
///
/// The `cron = "0.16"` crate uses day-of-week ordinals where Sunday
/// is `1` and Saturday is `7`.  POSIX (and GitHub Actions, the
/// flavour the spec calls for) uses Sunday `0` / `7` and Monday
/// `1`.  We translate the POSIX day-of-week field to the crate's
/// ordinals before handing it off.
fn normalise(raw: &str) -> Result<String, ParseError> {
    let trimmed = raw.trim();

    // Aliases.  Catch `@reboot` explicitly so it never reaches the
    // crate (which would surface a generic parse error).
    if let Some(alias) = trimmed.strip_prefix('@') {
        // Take the first whitespace-delimited token so e.g.
        // `@daily ` with stray whitespace round-trips.
        let alias = alias.split_whitespace().next().unwrap_or("");
        let lower = alias.to_ascii_lowercase();
        match lower.as_str() {
            "reboot" => return Err(ParseError::UnsupportedAlias("@reboot".into())),
            // `cron = "0.16"`'s shorthand parser only knows
            // `@yearly`, `@monthly`, `@weekly`, `@daily`, `@hourly`.
            // Accept the rest by expanding to the equivalent
            // 5-field form here (and then fall through to the
            // 5-field branch below).
            "yearly" | "monthly" | "weekly" | "daily" | "hourly" => {
                return Ok(format!("@{lower}"));
            }
            "annually" => {
                // Synonymous with @yearly per the spec.
                return Ok("@yearly".to_string());
            }
            "midnight" => {
                // Not a `cron` crate alias; expand to its equivalent
                // 5-field expression and continue through the
                // normalisation path.
                return normalise("0 0 * * *");
            }
            _ => {
                return Err(ParseError::UnsupportedAlias(format!("@{alias}")));
            }
        }
    }

    // Field counting.  Whitespace-delimited; the spec lists 5 fields
    // (POSIX) + tolerates 6 with a year column (Quartz).
    let field_count = trimmed.split_whitespace().count();
    match field_count {
        5 => {
            let translated = translate_posix_dow(trimmed)?;
            Ok(format!("0 {translated}"))
        }
        6 => {
            // Two possibilities at 6 fields:
            //   a) Quartz-style cron with year column (tolerated; drop
            //      the year, log a warning).
            //   b) POSIX cron with seconds prepended (rejected).
            //
            // We look at the LAST field: a 4-digit number / range /
            // list / step over 4-digit years is (a); anything else
            // means (b).
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            let last = parts[parts.len() - 1];
            if looks_like_year(last) {
                tracing::warn!(
                    expression = %trimmed,
                    "Quartz-style year column dropped from cron expression",
                );
                let canonical = parts[..parts.len() - 1].join(" ");
                let translated = translate_posix_dow(&canonical)?;
                Ok(format!("0 {translated}"))
            } else {
                Err(ParseError::UnsupportedSecondsField)
            }
        }
        7 => {
            // Strict Quartz form with both seconds AND year.  We
            // reject the seconds field per spec; even if the user
            // also tacked on a year, we cannot honor it.
            Err(ParseError::UnsupportedSecondsField)
        }
        _ => Err(ParseError::InvalidCron(format!(
            "expected 5 fields (got {field_count})"
        ))),
    }
}

/// Translate POSIX day-of-week (Sunday = 0 or 7, Monday = 1, ...,
/// Saturday = 6) to the `cron` crate's ordinals (Sunday = 1, Monday
/// = 2, ..., Saturday = 7).  Day-of-week names (MON, TUE, ...) pass
/// through unchanged because the crate's name map is case-insensitive
/// and aligned with our convention.
fn translate_posix_dow(five_fields: &str) -> Result<String, ParseError> {
    let parts: Vec<&str> = five_fields.split_whitespace().collect();
    if parts.len() != 5 {
        return Err(ParseError::InvalidCron(format!(
            "expected 5 fields, got {}",
            parts.len()
        )));
    }
    let dow = parts[4];
    let new_dow = translate_dow_field(dow);
    Ok(format!(
        "{} {} {} {} {}",
        parts[0], parts[1], parts[2], parts[3], new_dow
    ))
}

/// Apply the POSIX → cron-crate translation to every numeric ordinal
/// in a day-of-week field.  Names (`MON`/`SUN`/...) are passed
/// through untouched.
fn translate_dow_field(field: &str) -> String {
    let mut out = String::with_capacity(field.len() + 4);
    let mut buf = String::new();
    let flush = |buf: &mut String, out: &mut String| {
        if buf.is_empty() {
            return;
        }
        // Translate purely-numeric tokens; pass names through.
        if buf.chars().all(|c| c.is_ascii_digit()) {
            let n: u32 = buf.parse().unwrap();
            // POSIX: 0 = Sun, 1..=6 Mon..Sat, 7 = Sun.
            // Crate: 1 = Sun, 2..=6 Mon..Fri, 7 = Sat.
            let translated = match n {
                0 | 7 => 1, // Sunday
                1..=6 => n + 1,
                _ => n, // pass through; crate will reject
            };
            out.push_str(&translated.to_string());
        } else {
            out.push_str(buf);
        }
        buf.clear();
    };
    for c in field.chars() {
        if c.is_ascii_alphanumeric() {
            buf.push(c);
        } else {
            flush(&mut buf, &mut out);
            out.push(c);
        }
    }
    flush(&mut buf, &mut out);
    out
}

/// Heuristic for the Quartz year column.  We MUST distinguish a
/// 6-field Quartz expression (`<min> <hr> <dom> <mon> <dow> <year>`)
/// from the rejected 6-field seconds form (`<sec> <min> <hr> <dom>
/// <mon> <dow>`).  The unambiguous signature of a year column is a
/// 4-digit numeric value (or a range / list / step over 4-digit
/// numerics).  `*` at the year position is ambiguous because it
/// could equally mean "every year" or "every day of week"; in that
/// case we conservatively decline to treat it as a year so the
/// seconds-form rejection still bites.
fn looks_like_year(s: &str) -> bool {
    // Split on the cron meta-characters to isolate the numeric parts.
    let parts: Vec<&str> = s.split([',', '-', '/']).collect();
    parts.iter().all(|p| {
        let p = p.trim();
        if p.is_empty() {
            return false;
        }
        p.len() == 4 && p.chars().all(|c| c.is_ascii_digit())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn anchor() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 6, 11, 12, 0, 0).unwrap()
    }

    #[test]
    fn parses_five_field_posix() {
        let c = CronExpression::parse("0 9 * * 1-5").expect("parse");
        let next = c.next_after(anchor()).expect("fire");
        // 2026-06-11 was a Thursday; first weekday 09:00 UTC after
        // 12:00 same day is Friday 2026-06-12 09:00.
        assert_eq!(next, Utc.with_ymd_and_hms(2026, 6, 12, 9, 0, 0).unwrap());
    }

    #[test]
    fn parses_aliases() {
        for alias in [
            "@yearly",
            "@annually",
            "@monthly",
            "@weekly",
            "@daily",
            "@hourly",
            "@midnight",
        ] {
            CronExpression::parse(alias).unwrap_or_else(|e| panic!("{alias}: {e}"));
        }
    }

    #[test]
    fn rejects_at_reboot() {
        let err = CronExpression::parse("@reboot").unwrap_err();
        assert!(matches!(err, ParseError::UnsupportedAlias(_)));
        assert_eq!(err.kind(), "UnsupportedAlias");
    }

    #[test]
    fn rejects_six_field_seconds() {
        // 6 fields where the last is NOT a year — interpreted as the
        // seconds form and rejected.
        let err = CronExpression::parse("0 0 9 * * *").unwrap_err();
        assert!(matches!(err, ParseError::UnsupportedSecondsField));
    }

    #[test]
    fn rejects_seven_field_quartz() {
        // 7 fields: seconds + 5 standard + year — has seconds, reject.
        let err = CronExpression::parse("0 0 9 * * * 2026").unwrap_err();
        assert!(matches!(err, ParseError::UnsupportedSecondsField));
    }

    #[test]
    fn tolerates_quartz_year_column() {
        // 6 fields with a 4-digit year as the last field → drop the
        // year, log a warning, parse the rest.
        let c = CronExpression::parse("0 0 * * * 2026").expect("parse");
        let next = c.next_after(anchor()).expect("fire");
        assert_eq!(next.hour(), 0);
    }

    #[test]
    fn supports_steps_ranges_lists() {
        let _ = CronExpression::parse("*/5 * * * *").unwrap();
        let _ = CronExpression::parse("0-30 * * * *").unwrap();
        let _ = CronExpression::parse("1,15,30 * * * *").unwrap();
        let _ = CronExpression::parse("0-30/10 * * * *").unwrap();
    }

    #[test]
    fn malformed_returns_invalid_cron() {
        let err = CronExpression::parse("not a cron").unwrap_err();
        match err {
            ParseError::InvalidCron(_) | ParseError::UnsupportedSecondsField => {}
            other => panic!("unexpected error: {other:?}"),
        }
    }

    // chrono is brought in for hour() in tests.
    use chrono::Timelike;
}
