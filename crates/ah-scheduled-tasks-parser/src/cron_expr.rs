// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cron-expression parser + next-fire iterator (Phase S.3).
//!
//! Accepts the 5-field POSIX cron form documented in
//! `specs/Scheduled-Tasks.md`:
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
//! # Evaluation rules (spec § "Cron syntax accepted", § "Timezone semantics")
//!
//! The `cron = "0.16"` crate parses the fields, but two of its evaluation
//! rules differ from the spec, so evaluation is done here:
//!
//! - **Day-of-month OR day-of-week.** When both fields are restricted, POSIX
//!   cron fires on a day that matches *either* field
//!   (<https://pubs.opengroup.org/onlinepubs/9799919799/utilities/crontab.html>:
//!   "the command shall be executed when either of these fields matches the
//!   current time"). The crate requires both. The expression is therefore
//!   split into two schedules, one per restricted day field, and the earlier
//!   candidate of the two wins. A field counts as unrestricted when it starts
//!   with `*` (as in Vixie cron, so `*/2` keeps the AND reading) or is `?`.
//! - **Wall-clock evaluation.** Candidates are generated on the naive local
//!   wall clock of the configured timezone and only then resolved to an
//!   instant. A wall-clock time inside a spring-forward gap does not exist;
//!   the crate skips it, while the spec fires it once, at the first valid
//!   wall-clock time after the gap ([`resolve_wall_clock`]). A wall-clock time
//!   a fall-back repeats resolves to its first (earlier) instant, so it fires
//!   once.
//!
//! # Choice of normalisation
//!
//! The underlying crate expects 6 or 7 fields (seconds, ..., [year]). We
//! normalise our 5-field input by prepending `"0"` for the seconds field
//! before feeding the crate. `@reboot` and the disallowed 6-field seconds
//! form are caught by a pre-scan before the crate ever sees them.

use std::str::FromStr;

use chrono::{DateTime, Duration, NaiveDateTime, TimeZone, Timelike, Utc};
use cron::Schedule;

use crate::error::ParseError;

/// How many generated wall-clock candidates [`CronExpression::next_after`]
/// examines before giving up. Candidates are skipped only when they resolve
/// at or before the cursor (a fall-back's repeated hour, the duplicates a
/// gap maps forward), which is a bounded handful per transition; the cap only
/// guards against a pathological loop.
const MAX_CANDIDATES: usize = 10_000;

/// A parsed cron expression that can yield successive fire times in
/// a configured timezone.
#[derive(Debug, Clone)]
pub struct CronExpression {
    /// One schedule, or two when both day fields are restricted (their
    /// union is the POSIX day set).
    schedules: Vec<Schedule>,
    raw: String,
}

impl CronExpression {
    /// Parse a cron expression per the spec rules.  See module docs.
    pub fn parse(raw: &str) -> Result<Self, ParseError> {
        let schedules = normalise(raw)?
            .iter()
            .map(|canonical| {
                Schedule::from_str(canonical)
                    .map_err(|e| ParseError::InvalidCron(format!("{raw:?}: {e}")))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            schedules,
            raw: raw.to_string(),
        })
    }

    /// Yield the next fire strictly after `after`, evaluating the fields on
    /// the wall clock of `after`'s timezone (see the module docs for the
    /// day-field and DST rules). Returns `None` if the schedule is exhausted
    /// (the `cron` crate's year bounds make this very rare for 5-field
    /// expressions).
    pub fn next_after<Tz>(&self, after: DateTime<Tz>) -> Option<DateTime<Tz>>
    where
        Tz: TimeZone,
    {
        let tz = after.timezone();
        let mut cursor = after.naive_local();
        for _ in 0..MAX_CANDIDATES {
            let candidate = self.next_wall_clock_after(cursor)?;
            if let Some(fire) = resolve_wall_clock(&tz, candidate) {
                if fire > after {
                    return Some(fire);
                }
            }
            cursor = candidate;
        }
        None
    }

    /// The earliest wall-clock time strictly after `cursor` that any of the
    /// schedules matches. The schedules are evaluated on a timezone-free
    /// timeline (UTC standing in for "naive"), so no local time is skipped.
    fn next_wall_clock_after(&self, cursor: NaiveDateTime) -> Option<NaiveDateTime> {
        let cursor = Utc.from_utc_datetime(&cursor);
        self.schedules
            .iter()
            .filter_map(|schedule| schedule.after(&cursor).next())
            .min()
            .map(|fire| fire.naive_utc())
    }

    /// Surface the original input for diagnostic logging.
    pub fn raw(&self) -> &str {
        &self.raw
    }
}

/// Resolve a wall-clock time in `tz` to an instant, per the spec's DST
/// rules (§ "Timezone semantics" → DST handling):
///
/// - a time that exists once resolves to it;
/// - a time a fall-back repeats resolves to its first (earlier) instant;
/// - a time inside a spring-forward gap resolves to the first valid
///   wall-clock time after the gap (found by stepping forward a minute at a
///   time — gaps begin and end on whole minutes in every zone the IANA
///   database defines today; 48 hours bounds the search).
pub(crate) fn resolve_wall_clock<Tz: TimeZone>(
    tz: &Tz,
    wall_clock: NaiveDateTime,
) -> Option<DateTime<Tz>> {
    let mut probe = wall_clock;
    for _ in 0..=(48 * 60) {
        match tz.from_local_datetime(&probe) {
            chrono::LocalResult::Single(fire) => return Some(fire),
            chrono::LocalResult::Ambiguous(first, _) => return Some(first),
            chrono::LocalResult::None => {
                // Round down to the minute on the first step so a gap end on
                // a whole minute is found exactly.
                probe =
                    probe.checked_add_signed(Duration::minutes(1))?.with_second(0).unwrap_or(probe);
            }
        }
    }
    None
}

/// Convert a 5-field POSIX cron + the accepted aliases to the
/// 6-field form(s) the `cron` crate expects, rejecting `@reboot` and
/// the 6-field seconds form along the way.
///
/// Returns two expressions when both the day-of-month and the
/// day-of-week field are restricted: the crate ANDs the two fields, and
/// the union of the two single-field schedules is the POSIX OR.
///
/// The `cron = "0.16"` crate uses day-of-week ordinals where Sunday
/// is `1` and Saturday is `7`.  POSIX (and GitHub Actions, the
/// flavour the spec calls for) uses Sunday `0` / `7` and Monday
/// `1`.  We translate the POSIX day-of-week field to the crate's
/// ordinals before handing it off.
fn normalise(raw: &str) -> Result<Vec<String>, ParseError> {
    let trimmed = raw.trim();

    // Aliases expand to their canonical 5-field form (the crontab(5)
    // definitions) and continue through the 5-field path.  `@reboot` is
    // caught explicitly so it never reaches the crate.
    if let Some(alias) = trimmed.strip_prefix('@') {
        // Take the first whitespace-delimited token so e.g.
        // `@daily ` with stray whitespace round-trips.
        let alias = alias.split_whitespace().next().unwrap_or("");
        let lower = alias.to_ascii_lowercase();
        let expanded = match lower.as_str() {
            "reboot" => return Err(ParseError::UnsupportedAlias("@reboot".into())),
            "yearly" | "annually" => "0 0 1 1 *",
            "monthly" => "0 0 1 * *",
            "weekly" => "0 0 * * 0",
            "daily" | "midnight" => "0 0 * * *",
            "hourly" => "0 * * * *",
            _ => return Err(ParseError::UnsupportedAlias(format!("@{alias}"))),
        };
        return normalise(expanded);
    }

    // Field counting.  Whitespace-delimited; the spec lists 5 fields
    // (POSIX) + tolerates 6 with a year column (Quartz).
    let field_count = trimmed.split_whitespace().count();
    let five_fields = match field_count {
        5 => trimmed.to_string(),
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
            if !looks_like_year(last) {
                return Err(ParseError::UnsupportedSecondsField);
            }
            tracing::warn!(
                expression = %trimmed,
                "Quartz-style year column dropped from cron expression",
            );
            parts[..parts.len() - 1].join(" ")
        }
        7 => {
            // Strict Quartz form with both seconds AND year.  We
            // reject the seconds field per spec; even if the user
            // also tacked on a year, we cannot honor it.
            return Err(ParseError::UnsupportedSecondsField);
        }
        _ => {
            return Err(ParseError::InvalidCron(format!(
                "expected 5 fields (got {field_count})"
            )));
        }
    };
    let translated = translate_posix_dow(&five_fields)?;
    let fields: Vec<&str> = translated.split_whitespace().collect();
    let (dom, dow) = (fields[2], fields[4]);
    if day_field_restricted(dom) && day_field_restricted(dow) {
        Ok(vec![
            format!("0 {} {} {} {} *", fields[0], fields[1], dom, fields[3]),
            format!("0 {} {} * {} {}", fields[0], fields[1], fields[3], dow),
        ])
    } else {
        Ok(vec![format!("0 {translated}")])
    }
}

/// Whether a day field restricts the day set. As in Vixie cron, a field
/// starting with `*` (including a step such as `*/2`) and `?` do not, so
/// pairing them with the other day field keeps the AND reading.
fn day_field_restricted(field: &str) -> bool {
    !(field.starts_with('*') || field == "?")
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
