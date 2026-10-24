// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Text helpers shared by the screen parsers: trimming a TUI frame, and the
//! clock and date spellings the agents print. Every parser here returns
//! `None` on anything it does not know; the caller turns that into a field
//! class.

use crate::headers::{days_from_civil, days_in_month};

const DAY_MS: i64 = 86_400_000;
const MINUTE_MS: i64 = 60_000;

/// A screen line without the box-drawing frame a TUI draws around a panel
/// (`│ … │`, `╭─…─╮`) and without surrounding whitespace.
pub(crate) fn trim_frame(line: &str) -> &str {
    const FRAME: &[char] = &['│', '┃', '║', '|', '╭', '╮', '╰', '╯', '┌', '┐', '└', '┘'];
    line.trim().trim_start_matches(FRAME).trim_end_matches(FRAME).trim()
}

/// The UTC spellings a JavaScript `Intl` time zone or a C library may print
/// under `TZ=UTC`.
pub(crate) fn is_utc_zone_name(name: &str) -> bool {
    matches!(name, "UTC" | "Etc/UTC" | "GMT" | "Etc/GMT" | "UTC+0" | "Z")
}

/// `Jan` … `Dec` (English abbreviations, as `en-US` and chrono's `%b` print
/// them).
pub(crate) fn month_number(abbreviation: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    MONTHS
        .iter()
        .position(|month| *month == abbreviation)
        .map(|index| index as i64 + 1)
}

/// A 12-hour clock as JavaScript's `en-US` prints it, with or without
/// minutes and with the meridiem joined or spaced, in either case: `3pm`,
/// `3:30pm`, `3 PM`, `3:30 PM` (the space may be U+202F). Returns
/// `(hour 0-23, minute)`.
pub(crate) fn parse_clock_12h(text: &str) -> Option<(i64, i64)> {
    let text = text.trim().replace(['\u{202f}', '\u{a0}'], " ");
    let lower = text.to_ascii_lowercase();
    let (clock, pm) = if let Some(clock) = lower.strip_suffix("pm") {
        (clock.trim_end(), true)
    } else if let Some(clock) = lower.strip_suffix("am") {
        (clock.trim_end(), false)
    } else {
        return None;
    };
    let (hour, minute) = match clock.split_once(':') {
        Some((hour, minute)) if minute.len() == 2 => (hour, minute),
        Some(_) => return None,
        None => (clock, "00"),
    };
    let hour: i64 = digits(hour)?;
    let minute: i64 = digits(minute)?;
    if !(1..=12).contains(&hour) || minute > 59 {
        return None;
    }
    let hour = match (hour, pm) {
        (12, false) => 0,
        (12, true) => 12,
        (hour, true) => hour + 12,
        (hour, false) => hour,
    };
    Some((hour, minute))
}

/// A 24-hour `HH:MM` clock (chrono's `%H:%M`).
pub(crate) fn parse_clock_24h(text: &str) -> Option<(i64, i64)> {
    let (hour, minute) = text.trim().split_once(':')?;
    if hour.len() != 2 || minute.len() != 2 {
        return None;
    }
    let (hour, minute) = (digits(hour)?, digits(minute)?);
    (hour <= 23 && minute <= 59).then_some((hour, minute))
}

/// Either clock: Codex prints `%H:%M` or `%-I:%M %p` by locale.
pub(crate) fn parse_clock(text: &str) -> Option<(i64, i64)> {
    parse_clock_24h(text).or_else(|| parse_clock_12h(text))
}

/// A duration as Gemini CLI's `formatResetTime` prints it: `1h 30m`, `2h`,
/// `45m`. Milliseconds.
pub(crate) fn parse_hours_minutes(text: &str) -> Option<i64> {
    let mut total = 0i64;
    let mut any = false;
    for part in text.split_whitespace() {
        if let Some(hours) = part.strip_suffix('h') {
            total = total.checked_add(digits(hours)?.checked_mul(60)?)?;
        } else if let Some(minutes) = part.strip_suffix('m') {
            total = total.checked_add(digits(minutes)?)?;
        } else {
            return None;
        }
        any = true;
    }
    any.then(|| total.checked_mul(MINUTE_MS)).flatten()
}

fn digits(text: &str) -> Option<i64> {
    (!text.is_empty() && text.len() <= 4 && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

/// The local civil date of `now_ms` at `offset_minutes`, as
/// `(year, month, day)` (Howard Hinnant's `civil_from_days`,
/// <https://howardhinnant.github.io/date_algorithms.html#civil_from_days>).
pub(crate) fn local_date(now_ms: i64, offset_minutes: i32) -> (i64, i64, i64) {
    let local_ms = now_ms + i64::from(offset_minutes) * MINUTE_MS;
    let days = local_ms.div_euclid(DAY_MS);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Unix milliseconds of a local civil time at `offset_minutes`, or `None`
/// for an impossible date.
pub(crate) fn local_time_ms(
    (year, month, day): (i64, i64, i64),
    (hour, minute): (i64, i64),
    offset_minutes: i32,
) -> Option<i64> {
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(
        days * DAY_MS + hour * 3_600_000 + minute * MINUTE_MS
            - i64::from(offset_minutes) * MINUTE_MS,
    )
}

/// The next occurrence of a local clock time at or after the capture (less a
/// minute of tolerance): today's, else tomorrow's.
pub(crate) fn next_clock_time(clock: (i64, i64), now_ms: i64, offset_minutes: i32) -> Option<i64> {
    let today = local_time_ms(local_date(now_ms, offset_minutes), clock, offset_minutes)?;
    Some(if today + MINUTE_MS < now_ms {
        today + DAY_MS
    } else {
        today
    })
}

/// A local date and clock time with no year: this year's, else next year's
/// when this year's lies more than 30 days before the capture.
pub(crate) fn next_dated_time(
    (month, day): (i64, i64),
    clock: (i64, i64),
    now_ms: i64,
    offset_minutes: i32,
) -> Option<i64> {
    let (year, _, _) = local_date(now_ms, offset_minutes);
    let this_year = local_time_ms((year, month, day), clock, offset_minutes);
    match this_year {
        Some(at) if at + 30 * DAY_MS >= now_ms => Some(at),
        _ => local_time_ms((year + 1, month, day), clock, offset_minutes),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-10-24T10:00:00Z.
    const NOW_MS: i64 = 1_792_836_000_000;

    #[test]
    fn clocks_parse_both_spellings() {
        assert_eq!(parse_clock_12h("3pm"), Some((15, 0)));
        assert_eq!(parse_clock_12h("3:30pm"), Some((15, 30)));
        assert_eq!(parse_clock_12h("12 AM"), Some((0, 0)));
        assert_eq!(parse_clock_12h("12:05\u{202f}PM"), Some((12, 5)));
        assert_eq!(parse_clock_12h("13pm"), None);
        assert_eq!(parse_clock_24h("09:25"), Some((9, 25)));
        assert_eq!(parse_clock_24h("9:25"), None);
        assert_eq!(parse_clock("9:25 AM"), Some((9, 25)));
        assert_eq!(parse_hours_minutes("1h 30m"), Some(90 * MINUTE_MS));
        assert_eq!(parse_hours_minutes("45m"), Some(45 * MINUTE_MS));
        assert_eq!(parse_hours_minutes("soon"), None);
    }

    #[test]
    fn local_dates_round_trip() {
        assert_eq!(local_date(NOW_MS, 0), (2026, 10, 24));
        assert_eq!(local_date(NOW_MS, 15 * 60), (2026, 10, 25));
        assert_eq!(
            local_time_ms((2026, 10, 24), (10, 0), 0),
            Some(NOW_MS),
            "2026-10-24T10:00Z"
        );
        assert_eq!(local_time_ms((2026, 2, 30), (0, 0), 0), None);
        // A clock time already past today is tomorrow's.
        assert_eq!(
            next_clock_time((9, 0), NOW_MS, 0),
            Some(NOW_MS + 23 * 3_600_000)
        );
        assert_eq!(
            next_clock_time((11, 0), NOW_MS, 0),
            Some(NOW_MS + 3_600_000)
        );
        // A date long past is next year's.
        let jan = next_dated_time((1, 2), (0, 0), NOW_MS, 0).expect("date");
        assert_eq!(local_date(jan, 0), (2027, 1, 2));
        let oct = next_dated_time((10, 20), (0, 0), NOW_MS, 0).expect("date");
        assert_eq!(local_date(oct, 0), (2026, 10, 20));
    }
}
