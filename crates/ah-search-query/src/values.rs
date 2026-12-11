// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filter values: the shared language's value syntax (`parseValues` of
//! `webui/shared/src/lib/filter-language.ts`), dates and pull requests.

use chrono::{Datelike, Days, Months, NaiveDate};
use serde::Serialize;

use crate::ErrorCode;
use crate::lex::is_js_whitespace;

/// Why a value text is refused: its code, a message, and the byte offset in
/// the value text of an unclosed quote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ValueError {
    pub code: ErrorCode,
    pub message: String,
    pub quote_offset: Option<usize>,
}

fn value_error(code: ErrorCode, message: String) -> ValueError {
    ValueError {
        code,
        message,
        quote_offset: None,
    }
}

/// Parses the value text of a filter (after `key:`) into its comma
/// alternatives. An alternative is a run of characters other than `,` and
/// `"`, or a double-quoted string with `\"` and `\\` escapes. A value cannot
/// contain a comma, even quoted, and no alternative may be empty.
pub(crate) fn parse_values(key: &str, text: &str) -> Result<Vec<String>, ValueError> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let length = chars.len();
    let mut values = Vec::new();
    let mut i = 0;
    loop {
        let mut value = String::new();
        if chars.get(i).map(|&(_, c)| c) == Some('"') {
            let open = chars[i].0;
            i += 1;
            let mut closed = false;
            while i < length {
                let ch = chars[i].1;
                if ch == '\\' && i + 1 < length {
                    value.push(chars[i + 1].1);
                    i += 2;
                    continue;
                }
                i += 1;
                if ch == '"' {
                    closed = true;
                    break;
                }
                value.push(ch);
            }
            if !closed {
                return Err(ValueError {
                    code: ErrorCode::UnterminatedQuote,
                    message: format!("Unclosed quote in {key}:"),
                    quote_offset: Some(open),
                });
            }
            if i < length && chars[i].1 != ',' {
                return Err(value_error(
                    ErrorCode::InvalidValue,
                    format!("Unexpected text after the closing quote in {key}:"),
                ));
            }
            if value.contains(',') {
                return Err(value_error(
                    ErrorCode::InvalidValue,
                    format!("A {key} value cannot contain a comma"),
                ));
            }
        } else {
            while i < length && chars[i].1 != ',' {
                if chars[i].1 == '"' {
                    return Err(value_error(
                        ErrorCode::InvalidValue,
                        format!("Quote a {key} value as a whole: {key}:\"…\""),
                    ));
                }
                value.push(chars[i].1);
                i += 1;
            }
        }
        if value.trim_matches(is_js_whitespace).is_empty() {
            return Err(value_error(
                ErrorCode::MissingValue,
                format!("Empty {key} value"),
            ));
        }
        values.push(value);
        if i >= length {
            return Ok(values);
        }
        // chars[i] is a comma: another alternative follows.
        i += 1;
        if i >= length {
            return Err(value_error(
                ErrorCode::MissingValue,
                format!("Empty {key} value after the comma"),
            ));
        }
    }
}

/// The unit of a relative date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RelativeUnit {
    /// `d`
    Days,
    /// `w`
    Weeks,
    /// `m`
    Months,
    /// `y`
    Years,
}

/// A date value: a calendar day, or an age before the asker's today.
///
/// It names a local day; the bound is the first instant of that day in the
/// asker's time zone, which the caller applies (the history language's
/// rule, `specs/Encrypted-Chat-History-Database.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DateValue {
    /// `YYYY-MM-DD`.
    Day(NaiveDate),
    /// `Nd`, `Nw`, `Nm`, `Ny`.
    Ago {
        /// N, up to four digits.
        amount: u32,
        /// The unit.
        unit: RelativeUnit,
    },
}

/// The earliest and latest years a date may name.
const MIN_YEAR: i32 = 1970;
const MAX_YEAR: i32 = 9999;

impl DateValue {
    /// Parses `YYYY-MM-DD` (a real calendar day from 1970 to 9999) or
    /// `Nd`, `Nw`, `Nm`, `Ny` (N of one to four digits, the unit in either
    /// case).
    pub fn parse(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.len() == 10
            && bytes[4] == b'-'
            && bytes[7] == b'-'
            && bytes.iter().enumerate().all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit())
        {
            let day = NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
            return (MIN_YEAR..=MAX_YEAR).contains(&day.year()).then_some(Self::Day(day));
        }
        let unit = text.chars().last()?;
        let digits = &text[..text.len() - unit.len_utf8()];
        if digits.is_empty() || digits.len() > 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let unit = match unit.to_ascii_lowercase() {
            'd' => RelativeUnit::Days,
            'w' => RelativeUnit::Weeks,
            'm' => RelativeUnit::Months,
            'y' => RelativeUnit::Years,
            _ => return None,
        };
        Some(Self::Ago {
            amount: digits.parse().ok()?,
            unit,
        })
    }

    /// The day the value names when the asker's local date is `today`:
    /// months and years clamp the day (Mar 31 − `1m` is Feb 28). `None`
    /// when the day falls outside 1970 to 9999.
    pub fn day(self, today: NaiveDate) -> Option<NaiveDate> {
        let day = match self {
            Self::Day(day) => day,
            Self::Ago { amount, unit } => match unit {
                RelativeUnit::Days => today.checked_sub_days(Days::new(u64::from(amount)))?,
                RelativeUnit::Weeks => today.checked_sub_days(Days::new(u64::from(amount) * 7))?,
                RelativeUnit::Months => today.checked_sub_months(Months::new(amount))?,
                RelativeUnit::Years => {
                    today.checked_sub_months(Months::new(amount.checked_mul(12)?))?
                }
            },
        };
        (MIN_YEAR..=MAX_YEAR).contains(&day.year()).then_some(day)
    }

    /// The canonical query text: `2026-10-01`, or `7d` (no leading zeros,
    /// unit lower case).
    pub fn canonical(self) -> String {
        match self {
            Self::Day(day) => day.format("%Y-%m-%d").to_string(),
            Self::Ago { amount, unit } => {
                let unit = match unit {
                    RelativeUnit::Days => 'd',
                    RelativeUnit::Weeks => 'w',
                    RelativeUnit::Months => 'm',
                    RelativeUnit::Years => 'y',
                };
                format!("{amount}{unit}")
            }
        }
    }
}

/// Whether `text` names a pull request: `123`, `owner/repo#123`, or an
/// `http(s)://…/pull/123` URL.
pub(crate) fn is_pull_request(text: &str) -> bool {
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let name = |s: &str| {
        !s.is_empty()
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    };
    if number(text) {
        return true;
    }
    if let Some((repo, pr)) = text.split_once('#') {
        if let Some((owner, name_part)) = repo.split_once('/') {
            return name(owner) && name(name_part) && number(pr);
        }
        return false;
    }
    let Some(rest) = text.strip_prefix("https://").or_else(|| text.strip_prefix("http://")) else {
        return false;
    };
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    !rest.chars().any(char::is_whitespace)
        && rest
            .rsplit_once("/pull/")
            .is_some_and(|(host_path, pr)| !host_path.is_empty() && number(pr))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ymd(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).expect("date")
    }

    #[test]
    fn values_split_at_commas_with_quotes() {
        assert_eq!(parse_values("k", "a,b"), Ok(vec!["a".into(), "b".into()]));
        assert_eq!(
            parse_values("k", r#""Profile 3",x"#),
            Ok(vec!["Profile 3".into(), "x".into()])
        );
        assert_eq!(
            parse_values("k", r#""a \" b""#),
            Ok(vec![r#"a " b"#.into()])
        );
        assert_eq!(
            parse_values("k", "host:with:colons"),
            Ok(vec!["host:with:colons".into()])
        );
    }

    #[test]
    fn bad_values_are_refused() {
        let code = |text: &str| parse_values("k", text).expect_err(text).code;
        assert_eq!(code("a,"), ErrorCode::MissingValue);
        assert_eq!(code(",a"), ErrorCode::MissingValue);
        assert_eq!(code(r#""  ""#), ErrorCode::MissingValue);
        assert_eq!(code(r#""a,b""#), ErrorCode::InvalidValue);
        assert_eq!(code(r#""a"b"#), ErrorCode::InvalidValue);
        assert_eq!(code(r#"a"b""#), ErrorCode::InvalidValue);
        let error = parse_values("k", r#"a,"open"#).expect_err("unclosed");
        assert_eq!(
            (error.code, error.quote_offset),
            (ErrorCode::UnterminatedQuote, Some(2))
        );
    }

    #[test]
    fn dates_parse_absolute_and_relative() {
        assert_eq!(
            DateValue::parse("2026-10-01"),
            Some(DateValue::Day(ymd(2026, 10, 1)))
        );
        assert_eq!(
            DateValue::parse("7d"),
            Some(DateValue::Ago {
                amount: 7,
                unit: RelativeUnit::Days
            })
        );
        assert_eq!(
            DateValue::parse("0012W"),
            Some(DateValue::Ago {
                amount: 12,
                unit: RelativeUnit::Weeks
            })
        );
        for bad in [
            "2026-02-30",
            "1969-12-31",
            "2026-1-01",
            "12345d",
            "d",
            "7h",
            "7",
            "",
            "७d",
            "7é",
        ] {
            assert_eq!(DateValue::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn relative_dates_resolve_with_calendar_clamping() {
        let today = ymd(2026, 3, 31);
        let day = |text: &str| DateValue::parse(text).and_then(|v| v.day(today));
        assert_eq!(day("1d"), Some(ymd(2026, 3, 30)));
        assert_eq!(day("31d"), Some(ymd(2026, 2, 28)));
        assert_eq!(day("2w"), Some(ymd(2026, 3, 17)));
        assert_eq!(day("1m"), Some(ymd(2026, 2, 28)));
        assert_eq!(day("1y"), Some(ymd(2025, 3, 31)));
        assert_eq!(day("0d"), Some(today));
        assert_eq!(day("9999y"), None);
        assert_eq!(
            DateValue::parse("0012W").map(DateValue::canonical),
            Some("12w".into())
        );
        assert_eq!(
            DateValue::parse("2026-10-01").map(DateValue::canonical),
            Some("2026-10-01".into())
        );
    }

    #[test]
    fn pull_requests() {
        for good in [
            "123",
            "agent-harbor/agent-harbor#42",
            "https://github.com/agent-harbor/agent-harbor/pull/42",
            "http://forge.example/o/r/pull/7/",
        ] {
            assert!(is_pull_request(good), "{good}");
        }
        for bad in [
            "",
            "#12",
            "o/r#",
            "o#1",
            "abc",
            "https://github.com/o/r/issues/4",
            "https:///pull/x",
        ] {
            assert!(!is_pull_request(bad), "{bad}");
        }
    }
}
