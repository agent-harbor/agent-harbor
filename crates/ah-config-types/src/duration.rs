// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The configuration **duration syntax**: `45s`, `30m`, `2h`, `1d`, and a bare
//! number of seconds (`specs/Configuration.md` §"`[notifications]` Section").
//!
//! It is the syntax of every interval a person types into configuration, and
//! of the Extension `duration` option type (`specs/Extensions.md` §"Options &
//! Schema-Driven Dialogs"). Only the syntax lives here: whether zero, or a
//! value that is not a whole number of minutes, is acceptable is the caller's
//! rule (a scheduler interval has a one-minute floor; a timeout may not).
//!
//! The grammar is deliberately small and strict: ASCII digits, then at most
//! one unit letter, with surrounding whitespace ignored. `1h30m`, `1.5h`,
//! `-5m`, `30 m` and `30x` are refused, so a typo is reported where it is
//! written instead of being read as some other interval.

use std::time::Duration;

/// Why a value is not in the configuration duration syntax.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DurationSyntaxError {
    /// The value is empty (or only whitespace).
    Empty,
    /// The value is not digits followed by at most one of `s`, `m`, `h`, `d`.
    Malformed,
    /// The value is well-formed but does not fit in 64-bit seconds.
    Overflow,
}

impl std::fmt::Display for DurationSyntaxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DurationSyntaxError::Empty => f.write_str("a duration must not be empty"),
            DurationSyntaxError::Malformed => f.write_str(
                "a duration is a whole number followed by s, m, h or d (45s, 30m, 2h, 1d); a \
                 bare number is seconds",
            ),
            DurationSyntaxError::Overflow => f.write_str("the duration is too large"),
        }
    }
}

impl std::error::Error for DurationSyntaxError {}

/// Parse `raw` in the configuration duration syntax.
///
/// ```
/// use ah_config_types::duration::parse_config_duration;
/// use std::time::Duration;
/// assert_eq!(parse_config_duration("30m"), Ok(Duration::from_secs(1800)));
/// assert_eq!(parse_config_duration("90"), Ok(Duration::from_secs(90)));
/// assert!(parse_config_duration("30x").is_err());
/// ```
pub fn parse_config_duration(raw: &str) -> Result<Duration, DurationSyntaxError> {
    let value = raw.trim();
    if value.is_empty() {
        return Err(DurationSyntaxError::Empty);
    }
    let digits_end = value.find(|c: char| !c.is_ascii_digit()).unwrap_or(value.len());
    let (number, unit) = value.split_at(digits_end);
    if number.is_empty() {
        return Err(DurationSyntaxError::Malformed);
    }
    let multiplier: u64 = match unit {
        "" | "s" => 1,
        "m" => 60,
        "h" => 60 * 60,
        "d" => 24 * 60 * 60,
        _ => return Err(DurationSyntaxError::Malformed),
    };
    // `u64::from_str` accepts only digits here (the split guarantees it), so the
    // one failure left is a number too large for the type.
    let amount: u64 = number.parse().map_err(|_| DurationSyntaxError::Overflow)?;
    let seconds = amount.checked_mul(multiplier).ok_or(DurationSyntaxError::Overflow)?;
    Ok(Duration::from_secs(seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_every_unit_and_bare_seconds_parse() {
        for (raw, seconds) in [
            ("45s", 45),
            ("30m", 1_800),
            ("2h", 7_200),
            ("1d", 86_400),
            ("90", 90),
            ("0", 0),
            ("  15m  ", 900),
        ] {
            assert_eq!(
                parse_config_duration(raw),
                Ok(Duration::from_secs(seconds)),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn test_malformed_values_are_refused() {
        for raw in [
            "30x", "soon", "1h30m", "1.5h", "-5m", "30 m", "m", "h1", "+5", "5mm", "٣m",
        ] {
            assert_eq!(
                parse_config_duration(raw),
                Err(DurationSyntaxError::Malformed),
                "{raw:?}"
            );
        }
        assert_eq!(parse_config_duration(""), Err(DurationSyntaxError::Empty));
        assert_eq!(
            parse_config_duration("   "),
            Err(DurationSyntaxError::Empty)
        );
    }

    #[test]
    fn test_overflow_is_refused_not_saturated() {
        assert_eq!(
            parse_config_duration("99999999999999999999"),
            Err(DurationSyntaxError::Overflow)
        );
        assert_eq!(
            parse_config_duration(&format!("{}d", u64::MAX / 2)),
            Err(DurationSyntaxError::Overflow)
        );
    }
}
