// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Natural-language schedule parser (Phase S.7).
//!
//! Translates a small grammar of human-friendly schedule descriptions
//! into a [`ScheduleSpec`] without round-tripping through an LLM.
//! Used by the [`crate::cron_expr`] / [`crate::interval`] machinery
//! the same way the cron parser is used: the result is a structured
//! spec the runtime can persist + compute fires from.
//!
//! # Recognised forms
//!
//! Case-insensitive, whitespace-tolerant.  Trailing timezone is
//! optional; if omitted the result is UTC.
//!
//! - Preset aliases: `@hourly`, `@daily`, `@weekly`, `@monthly`,
//!   `@yearly` (and `@annually` / `@midnight` per the cron alias set).
//! - `every hour` → cron `0 * * * *`.
//! - `every day at <time>` → cron `<min> <hour> * * *`.
//! - `every weekday at <time>` → cron `<min> <hour> * * 1-5`.
//! - `every <DOW>[, and <DOW>...] at <time>` → cron `<min> <hour> * * <list>`.
//! - `every <N> minutes|hours|days|seconds` → interval `PT<N><unit>`.
//!
//! # Timezone keyword extraction
//!
//! The trailing token(s) may be either a literal `UTC`/`GMT` or one of
//! the documented city names:
//!
//! | Keyword     | IANA zone           |
//! |-------------|---------------------|
//! | Berlin      | Europe/Berlin       |
//! | London      | Europe/London       |
//! | New York    | America/New_York    |
//! | Los Angeles | America/Los_Angeles |
//! | Tokyo       | Asia/Tokyo          |
//! | Sydney      | Australia/Sydney    |
//! | Mumbai      | Asia/Kolkata        |
//! | Sao Paulo   | America/Sao_Paulo   |
//!
//! Unknown trailing keyword (after the inner shape has been
//! recognised) → [`ParseError::UnknownTimezone`].  Unparseable shape
//! → [`ParseError::UnrecognizedSchedule`].

use ah_domain_types::scheduled_task::{ScheduleSpec, ScheduleTrigger};

use crate::error::ParseError;

// ---------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------

/// Parse a natural-language schedule description per the grammar in
/// the module docs.  Returns a fully populated [`ScheduleSpec`] with
/// `jitter_secs = 0` and `natural_language_hint` set to the original
/// input (so the round-trip survives storage + display).
pub fn parse_natural(input: &str) -> Result<ScheduleSpec, ParseError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ParseError::UnrecognizedSchedule(input.to_string()));
    }

    // Preset aliases: identical to the cron alias set so the natural
    // and cron-form expose the same semantics for the documented
    // shortcuts.
    if let Some(alias_spec) = try_parse_preset_alias(trimmed) {
        return Ok(with_hint(alias_spec, input));
    }

    // Strip the trailing timezone keyword if present so the inner
    // grammar deals only with the "shape" part.
    let (shape, timezone) = split_trailing_timezone(trimmed)?;
    let lower = shape.to_ascii_lowercase();

    // "every N <unit>" → interval
    if let Some(trigger) = try_parse_interval(&lower) {
        return Ok(with_hint(
            ScheduleSpec {
                trigger,
                timezone,
                jitter_secs: 0,
                natural_language_hint: None,
            },
            input,
        ));
    }

    // "every hour"  -- bare unit (no count)
    if lower == "every hour" {
        return Ok(with_hint(
            ScheduleSpec {
                trigger: ScheduleTrigger::Cron {
                    expression: "0 * * * *".into(),
                },
                timezone,
                jitter_secs: 0,
                natural_language_hint: None,
            },
            input,
        ));
    }
    if lower == "every minute" {
        return Ok(with_hint(
            ScheduleSpec {
                trigger: ScheduleTrigger::Cron {
                    expression: "* * * * *".into(),
                },
                timezone,
                jitter_secs: 0,
                natural_language_hint: None,
            },
            input,
        ));
    }

    // "every weekday at <time>" / "every <DOW>[ and <DOW>...] at <time>"
    // / "every day at <time>"
    if let Some(trigger) = try_parse_every_at(&lower)? {
        return Ok(with_hint(
            ScheduleSpec {
                trigger,
                timezone,
                jitter_secs: 0,
                natural_language_hint: None,
            },
            input,
        ));
    }

    Err(ParseError::UnrecognizedSchedule(input.to_string()))
}

fn with_hint(mut spec: ScheduleSpec, original: &str) -> ScheduleSpec {
    spec.natural_language_hint = Some(original.trim().to_string());
    spec
}

// ---------------------------------------------------------------------
// Preset aliases
// ---------------------------------------------------------------------

fn try_parse_preset_alias(input: &str) -> Option<ScheduleSpec> {
    // Accept either `@daily` or the bare word `daily`.  Trailing
    // timezone is NOT honored for aliases per the spec: each alias is
    // anchored at UTC midnight / top-of-hour.
    let alias = input.strip_prefix('@').unwrap_or(input).to_ascii_lowercase();
    let expression = match alias.as_str() {
        "hourly" => "0 * * * *",
        "daily" | "midnight" => "0 0 * * *",
        "weekly" => "0 0 * * 0",
        "monthly" => "0 0 1 * *",
        "yearly" | "annually" => "0 0 1 1 *",
        _ => return None,
    };
    Some(ScheduleSpec {
        trigger: ScheduleTrigger::Cron {
            expression: expression.to_string(),
        },
        timezone: "UTC".to_string(),
        jitter_secs: 0,
        natural_language_hint: None,
    })
}

// ---------------------------------------------------------------------
// Interval: "every N minutes|hours|days|seconds"
// ---------------------------------------------------------------------

fn try_parse_interval(lower_shape: &str) -> Option<ScheduleTrigger> {
    // Accept "every 2 hours", "every 30 minutes", "every 1 day".
    let rest = lower_shape.strip_prefix("every ")?;
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() != 2 {
        return None;
    }
    let n: u64 = parts[0].parse().ok()?;
    if n == 0 {
        return None;
    }
    let unit_secs = match parts[1].trim_end_matches('s') {
        "second" => 1,
        "minute" => 60,
        "hour" => 3_600,
        "day" => 86_400,
        "week" => 7 * 86_400,
        _ => return None,
    };
    Some(ScheduleTrigger::Interval {
        every_secs: n * unit_secs,
        anchor_at: None,
    })
}

// ---------------------------------------------------------------------
// "every <subject> at <time>"
// ---------------------------------------------------------------------

/// Returns `Ok(Some(_))` on a valid "every X at <time>" form,
/// `Ok(None)` when the shape doesn't match this branch at all,
/// `Err(...)` when it matches but the inner fields fail to parse.
fn try_parse_every_at(lower_shape: &str) -> Result<Option<ScheduleTrigger>, ParseError> {
    let rest = match lower_shape.strip_prefix("every ") {
        Some(r) => r,
        None => return Ok(None),
    };
    // Split on the ` at ` separator.  The day-of-week subject can
    // contain spaces ("monday and wednesday"), so a single split on
    // the last ` at ` is the cleanest mapping.
    let (subject, time_part) = match rest.rsplit_once(" at ") {
        Some(pair) => pair,
        None => return Ok(None),
    };

    let (minute, hour) = parse_time_of_day(time_part.trim())
        .ok_or_else(|| ParseError::UnrecognizedSchedule(lower_shape.to_string()))?;

    let dow = parse_dow_subject(subject.trim())
        .ok_or_else(|| ParseError::UnrecognizedSchedule(lower_shape.to_string()))?;

    let expression = match dow {
        DowSubject::Daily => format!("{minute} {hour} * * *"),
        DowSubject::Weekday => format!("{minute} {hour} * * 1-5"),
        DowSubject::List(days) => {
            let s = days.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(",");
            format!("{minute} {hour} * * {s}")
        }
    };

    Ok(Some(ScheduleTrigger::Cron { expression }))
}

// ---------------------------------------------------------------------
// Day-of-week subject
// ---------------------------------------------------------------------

enum DowSubject {
    /// `every day`.
    Daily,
    /// `every weekday`.
    Weekday,
    /// `every monday`, `every monday and wednesday`, ...
    List(Vec<u32>),
}

fn parse_dow_subject(s: &str) -> Option<DowSubject> {
    let lower = s.trim().to_ascii_lowercase();
    if lower == "day" {
        return Some(DowSubject::Daily);
    }
    if lower == "weekday" || lower == "weekdays" {
        return Some(DowSubject::Weekday);
    }

    // Single day or "X and Y" / "X, Y, Z and W".  Strip commas, split
    // on whitespace, and treat `and` as a no-op connector.
    let cleaned = lower.replace(',', " ");
    let mut days: Vec<u32> = Vec::new();
    for token in cleaned.split_whitespace() {
        if token == "and" || token.is_empty() {
            continue;
        }
        let day = dow_name_to_number(token)?;
        if !days.contains(&day) {
            days.push(day);
        }
    }
    if days.is_empty() {
        return None;
    }
    days.sort();
    Some(DowSubject::List(days))
}

/// Translate a day-of-week name to its POSIX cron ordinal
/// (Sunday = 0, Monday = 1, ..., Saturday = 6).
fn dow_name_to_number(name: &str) -> Option<u32> {
    match name {
        "sun" | "sunday" => Some(0),
        "mon" | "monday" => Some(1),
        "tue" | "tues" | "tuesday" => Some(2),
        "wed" | "weds" | "wednesday" => Some(3),
        "thu" | "thur" | "thurs" | "thursday" => Some(4),
        "fri" | "friday" => Some(5),
        "sat" | "saturday" => Some(6),
        _ => None,
    }
}

// ---------------------------------------------------------------------
// Time-of-day parsing: 9am / 9pm / 14:30 / 09:00
// ---------------------------------------------------------------------

/// Returns `(minute, hour)` as 0-padded cron field strings, e.g.
/// `("00", "9")` for `9am`, `("30", "14")` for `14:30`.
fn parse_time_of_day(input: &str) -> Option<(String, String)> {
    let s = input.trim().to_ascii_lowercase();

    // 12h with am/pm suffix.
    if let Some(rest) = s.strip_suffix("am") {
        let (h, m) = parse_hh_mm(rest.trim())?;
        let hour = match h {
            12 => 0, // 12am = midnight
            1..=11 => h,
            _ => return None,
        };
        return Some((format!("{m}"), format!("{hour}")));
    }
    if let Some(rest) = s.strip_suffix("pm") {
        let (h, m) = parse_hh_mm(rest.trim())?;
        let hour = match h {
            12 => 12, // 12pm = noon
            1..=11 => h + 12,
            _ => return None,
        };
        return Some((format!("{m}"), format!("{hour}")));
    }

    // 24h: HH:MM.
    let (h, m) = parse_hh_mm(&s)?;
    if h > 23 || m > 59 {
        return None;
    }
    Some((format!("{m}"), format!("{h}")))
}

fn parse_hh_mm(input: &str) -> Option<(u32, u32)> {
    let s = input.trim();
    if let Some((hh, mm)) = s.split_once(':') {
        let h: u32 = hh.trim().parse().ok()?;
        let m: u32 = mm.trim().parse().ok()?;
        Some((h, m))
    } else {
        let h: u32 = s.parse().ok()?;
        Some((h, 0))
    }
}

// ---------------------------------------------------------------------
// Trailing-timezone extraction
// ---------------------------------------------------------------------

/// Recognise a trailing timezone keyword and split the input into
/// `(shape_without_tz, tz_name)`.  Returns the original input + `"UTC"`
/// when no timezone keyword is present at the end.
///
/// City keywords (case-insensitive) are matched longest-first so
/// `"New York"` wins against `"York"`.  Unrecognised trailing tokens
/// after a recognised shape become [`ParseError::UnknownTimezone`] --
/// but only when the parsing strategy later decides the input is
/// SUPPOSED to have a trailing TZ.  We can't tell at this layer
/// whether the residue is a city name or just trailing garbage, so
/// the policy adopted here is: only strip when the trailing tokens
/// exactly match a known keyword.  Anything else passes through and
/// the inner grammar will reject it.
fn split_trailing_timezone(input: &str) -> Result<(String, String), ParseError> {
    // Try the longest keyword match first.
    for (keyword, tz) in TZ_KEYWORDS {
        if let Some(stripped) = strip_trailing_keyword(input, keyword) {
            return Ok((stripped, (*tz).to_string()));
        }
    }
    // Heuristic for unknown trailing keyword: if the input ends with a
    // capitalised single token AND the inner shape parses cleanly
    // WITHOUT that token, surface UnknownTimezone.  We attempt this by
    // looking at the last whitespace-separated word; if it starts
    // uppercase and is not a number, time-of-day, or known
    // English word that appears in the grammar (`at`, `am`, `pm`,
    // `weekday`, ...), treat it as a candidate timezone.
    if let Some((head, tail)) = input.rsplit_once(' ') {
        if looks_like_potential_tz_token(tail) {
            // The head must successfully parse as a shape WITHOUT
            // timezone for us to flag the tail as an unknown timezone.
            // Cheap check: the head ends in a recognisable shape
            // terminator (time, "hour", "day", "minutes", ...).
            if head_looks_like_shape(head) {
                return Err(ParseError::UnknownTimezone(tail.to_string()));
            }
        }
    }
    Ok((input.to_string(), "UTC".to_string()))
}

/// List of recognised trailing-timezone keywords.  Order matters:
/// multi-word keywords MUST appear before any single-word prefix of
/// themselves so the longest-match wins.
const TZ_KEYWORDS: &[(&str, &str)] = &[
    ("new york", "America/New_York"),
    ("los angeles", "America/Los_Angeles"),
    ("sao paulo", "America/Sao_Paulo"),
    ("são paulo", "America/Sao_Paulo"),
    ("berlin", "Europe/Berlin"),
    ("london", "Europe/London"),
    ("tokyo", "Asia/Tokyo"),
    ("sydney", "Australia/Sydney"),
    ("mumbai", "Asia/Kolkata"),
    ("utc", "UTC"),
    ("gmt", "UTC"),
];

/// Strip the keyword from the end of `input` if present (case-insensitive),
/// return the stripped head with any trailing whitespace removed.
fn strip_trailing_keyword(input: &str, keyword: &str) -> Option<String> {
    let lower = input.to_ascii_lowercase();
    let needle = keyword.to_ascii_lowercase();
    if !lower.ends_with(&needle) {
        return None;
    }
    // Ensure the match is on a word boundary -- e.g. don't strip
    // "berlin" out of "interberlin" (degenerate but cheap to guard).
    let cut = input.len() - keyword.len();
    if cut > 0 {
        let prev = input.as_bytes()[cut - 1];
        if !prev.is_ascii_whitespace() {
            return None;
        }
    }
    Some(input[..cut].trim_end().to_string())
}

fn looks_like_potential_tz_token(token: &str) -> bool {
    let t = token.trim();
    if t.is_empty() {
        return false;
    }
    // Reserved grammar words that are valid trailing tokens but are
    // NOT timezones.  These mostly never appear at the very end of a
    // recognised shape; this is a conservative blocklist.
    let lower = t.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "hour"
            | "hours"
            | "day"
            | "days"
            | "minute"
            | "minutes"
            | "second"
            | "seconds"
            | "weekday"
            | "weekdays"
            | "am"
            | "pm"
    ) {
        return false;
    }
    // Numbers / time forms aren't TZ tokens.
    if t.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) {
        return false;
    }
    // Treat any other trailing word as a potential TZ candidate.  The
    // shape parser will further validate the head; if the head parses,
    // we surface UnknownTimezone for this token.
    true
}

fn head_looks_like_shape(head: &str) -> bool {
    // Cheap inspection: the head should end in a "weekday | day |
    // 9am | 14:30 | <DOW-name>" terminator.
    let lower = head.to_ascii_lowercase();
    if lower.ends_with(" weekday") || lower.ends_with(" weekdays") || lower.ends_with(" day") {
        return true;
    }
    let tail = lower.split_whitespace().last().unwrap_or("");
    if tail.ends_with("am") || tail.ends_with("pm") || tail.contains(':') {
        return true;
    }
    if dow_name_to_number(tail).is_some() {
        return true;
    }
    // Last digit-only token ⇒ likely an interval / hour.
    if tail.chars().all(|c| c.is_ascii_digit()) && !tail.is_empty() {
        return true;
    }
    false
}

// ---------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn cron_expr(spec: &ScheduleSpec) -> &str {
        match &spec.trigger {
            ScheduleTrigger::Cron { expression } => expression.as_str(),
            other => panic!("expected cron, got {other:?}"),
        }
    }

    fn interval_secs(spec: &ScheduleSpec) -> u64 {
        match &spec.trigger {
            ScheduleTrigger::Interval { every_secs, .. } => *every_secs,
            other => panic!("expected interval, got {other:?}"),
        }
    }

    #[test]
    fn parses_every_hour() {
        let spec = parse_natural("every hour").unwrap();
        assert_eq!(cron_expr(&spec), "0 * * * *");
        assert_eq!(spec.timezone, "UTC");
        assert_eq!(spec.natural_language_hint.as_deref(), Some("every hour"));
    }

    #[test]
    fn parses_every_weekday_at_9am_berlin() {
        let spec = parse_natural("every weekday at 9am Berlin").unwrap();
        assert_eq!(cron_expr(&spec), "0 9 * * 1-5");
        assert_eq!(spec.timezone, "Europe/Berlin");
    }

    #[test]
    fn parses_every_2_hours() {
        let spec = parse_natural("every 2 hours").unwrap();
        assert_eq!(interval_secs(&spec), 7200);
        assert_eq!(spec.timezone, "UTC");
    }

    #[test]
    fn parses_every_monday_at_9am() {
        let spec = parse_natural("every Monday at 9am").unwrap();
        assert_eq!(cron_expr(&spec), "0 9 * * 1");
    }

    #[test]
    fn parses_every_monday_at_14_30_new_york() {
        let spec = parse_natural("every Monday at 14:30 New York").unwrap();
        assert_eq!(cron_expr(&spec), "30 14 * * 1");
        assert_eq!(spec.timezone, "America/New_York");
    }

    #[test]
    fn parses_every_30_minutes() {
        let spec = parse_natural("every 30 minutes").unwrap();
        assert_eq!(interval_secs(&spec), 1800);
    }

    #[test]
    fn parses_every_day_at_8am() {
        let spec = parse_natural("every day at 8am").unwrap();
        assert_eq!(cron_expr(&spec), "0 8 * * *");
    }

    #[test]
    fn parses_alias_daily() {
        let spec = parse_natural("@daily").unwrap();
        assert_eq!(cron_expr(&spec), "0 0 * * *");
    }

    #[test]
    fn parses_alias_hourly() {
        let spec = parse_natural("@hourly").unwrap();
        assert_eq!(cron_expr(&spec), "0 * * * *");
    }

    #[test]
    fn parses_alias_weekly_monthly_yearly() {
        assert_eq!(cron_expr(&parse_natural("@weekly").unwrap()), "0 0 * * 0");
        assert_eq!(cron_expr(&parse_natural("@monthly").unwrap()), "0 0 1 * *");
        assert_eq!(cron_expr(&parse_natural("@yearly").unwrap()), "0 0 1 1 *");
    }

    #[test]
    fn parses_multiple_dow_with_and() {
        let spec = parse_natural("every Monday and Wednesday at 9am").unwrap();
        assert_eq!(cron_expr(&spec), "0 9 * * 1,3");
    }

    #[test]
    fn parses_multiple_dow_with_comma_list() {
        let spec = parse_natural("every Monday, Wednesday and Friday at 9am").unwrap();
        assert_eq!(cron_expr(&spec), "0 9 * * 1,3,5");
    }

    #[test]
    fn parses_9pm() {
        let spec = parse_natural("every day at 9pm").unwrap();
        assert_eq!(cron_expr(&spec), "0 21 * * *");
    }

    #[test]
    fn parses_12am_and_12pm() {
        // 12am = midnight; 12pm = noon.
        assert_eq!(
            cron_expr(&parse_natural("every day at 12am").unwrap()),
            "0 0 * * *"
        );
        assert_eq!(
            cron_expr(&parse_natural("every day at 12pm").unwrap()),
            "0 12 * * *"
        );
    }

    #[test]
    fn parses_24h_form() {
        let spec = parse_natural("every day at 09:00").unwrap();
        assert_eq!(cron_expr(&spec), "0 9 * * *");
    }

    #[test]
    fn parses_trailing_utc_keyword() {
        let spec = parse_natural("every day at 8am UTC").unwrap();
        assert_eq!(cron_expr(&spec), "0 8 * * *");
        assert_eq!(spec.timezone, "UTC");
    }

    #[test]
    fn parses_trailing_gmt_keyword() {
        let spec = parse_natural("every day at 8am GMT").unwrap();
        assert_eq!(spec.timezone, "UTC");
    }

    #[test]
    fn unrecognised_returns_error() {
        let err = parse_natural("dance the polka").unwrap_err();
        assert!(matches!(err, ParseError::UnrecognizedSchedule(_)));
        assert_eq!(err.kind(), "UnrecognizedSchedule");
    }

    #[test]
    fn empty_returns_error() {
        let err = parse_natural("   ").unwrap_err();
        assert!(matches!(err, ParseError::UnrecognizedSchedule(_)));
    }

    #[test]
    fn unknown_timezone_returns_error() {
        // The shape is valid; the trailing word is a credible TZ
        // candidate (capitalised, non-numeric) that doesn't map.
        let err = parse_natural("every day at 8am Atlantis").unwrap_err();
        assert!(matches!(err, ParseError::UnknownTimezone(_)));
        assert_eq!(err.kind(), "UnknownTimezone");
    }

    #[test]
    fn case_insensitive() {
        let spec = parse_natural("EVERY MONDAY AT 9AM BERLIN").unwrap();
        assert_eq!(cron_expr(&spec), "0 9 * * 1");
        assert_eq!(spec.timezone, "Europe/Berlin");
    }

    #[test]
    fn whitespace_tolerant() {
        let spec = parse_natural("  every   weekday   at   9am   Berlin  ").unwrap();
        assert_eq!(cron_expr(&spec), "0 9 * * 1-5");
        assert_eq!(spec.timezone, "Europe/Berlin");
    }

    #[test]
    fn natural_hint_preserved_on_success() {
        let spec = parse_natural("every weekday at 9am Berlin").unwrap();
        assert_eq!(
            spec.natural_language_hint.as_deref(),
            Some("every weekday at 9am Berlin")
        );
    }
}
