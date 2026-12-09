// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:words Hinnant

//! The calendar date a world-data fact was last checked (`as-of`).
//!
//! World-data files write it as a TOML local date (`as-of = 2026-12-08`,
//! <https://toml.io/en/v1.0.0#local-date>). The freshness check needs only
//! whole days between two dates, so this is a plain proleptic Gregorian date
//! with a day count, not a time-zone-aware timestamp.

use std::fmt;

/// A proleptic Gregorian calendar date.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FactDate {
    year: u16,
    month: u8,
    day: u8,
}

impl FactDate {
    /// The date `year-month-day`, or `None` when it is not a calendar date.
    pub fn new(year: u16, month: u8, day: u8) -> Option<Self> {
        let valid = (1..=12).contains(&month) && day >= 1 && day <= days_in_month(year, month);
        valid.then_some(Self { year, month, day })
    }

    /// Parse `YYYY-MM-DD`.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('-');
        let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() || year.len() != 4 || month.len() != 2 || day.len() != 2 {
            return None;
        }
        Self::new(year.parse().ok()?, month.parse().ok()?, day.parse().ok()?)
    }

    /// A TOML value that must be a local date (no time, no offset).
    pub fn from_toml(value: &toml::value::Datetime) -> Option<Self> {
        if value.time.is_some() || value.offset.is_some() {
            return None;
        }
        let date = value.date?;
        Self::new(date.year, date.month, date.day)
    }

    /// The year.
    pub fn year(self) -> u16 {
        self.year
    }

    /// The month, 1-12.
    pub fn month(self) -> u8 {
        self.month
    }

    /// The day of the month, 1-31.
    pub fn day(self) -> u8 {
        self.day
    }

    /// Days since 1970-01-01 (negative before it), by Howard Hinnant's
    /// `days_from_civil` (<https://howardhinnant.github.io/date_algorithms.html#days_from_civil>).
    pub fn days_since_unix_epoch(self) -> i64 {
        let month = i64::from(self.month);
        let year = i64::from(self.year) - i64::from(month <= 2);
        let era = year.div_euclid(400);
        let year_of_era = year - era * 400;
        let shifted_month = (month + 9) % 12;
        let day_of_year = (153 * shifted_month + 2) / 5 + i64::from(self.day) - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        era * 146_097 + day_of_era - 719_468
    }

    /// Whole days from `self` to `later` (negative when `later` is earlier).
    pub fn days_until(self, later: FactDate) -> i64 {
        later.days_since_unix_epoch() - self.days_since_unix_epoch()
    }
}

impl fmt::Display for FactDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    //! Literal dates; nothing is mocked.
    use super::*;

    #[test]
    fn dates_parse_and_count_days() {
        let epoch = FactDate::parse("1970-01-01").expect("epoch");
        assert_eq!(epoch.days_since_unix_epoch(), 0);
        let checked = FactDate::parse("2026-12-08").expect("date");
        assert_eq!(checked.to_string(), "2026-12-08");
        assert_eq!(
            checked.days_until(FactDate::parse("2027-01-07").expect("date")),
            30
        );
        assert_eq!(
            FactDate::parse("2024-02-28")
                .expect("date")
                .days_until(FactDate::parse("2024-03-01").expect("date")),
            2
        );
        for bad in [
            "2026-13-01",
            "2026-02-29",
            "2026-1-01",
            "26-01-01",
            "2026-01-01-01",
            "",
        ] {
            assert!(FactDate::parse(bad).is_none(), "{bad}");
        }
    }
}
