// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `timestamp` of every Claude Code transcript line is read with
//! [`parse_rfc3339_ms`], and the agent writes those lines: a timestamp it
//! (or anything else that writes into its transcript) makes up is rejected
//! as a parse error. It must never panic the reader (a debug build) or wrap
//! around to another instant (a release build), as a year of ten or more
//! digits once did, and a line whose timestamp is rejected reads as a line
//! without one.
//!
//! No mocks: the parser, and a real `ClaudeTaskLedger` fed raw lines.

use ah_agent_activity::{ClaudeTaskLedger, ParkKind, Signal, line_time_ms, parse_rfc3339_ms};
use serde_json::json;

/// 2026-11-11T20:00:00Z.
const T0: u64 = 1_794_427_200_000;

/// The control: what Claude Code writes still parses, to the millisecond.
#[test]
fn a_timestamp_as_claude_code_writes_it_still_parses() {
    assert_eq!(parse_rfc3339_ms("2026-11-11T20:00:00.000Z"), Some(T0));
    assert_eq!(parse_rfc3339_ms("2026-11-11T20:00:00.123Z"), Some(T0 + 123));
    assert_eq!(parse_rfc3339_ms("2026-11-11T20:00:00Z"), Some(T0));
    assert_eq!(
        parse_rfc3339_ms("2026-11-11T20:00:00.123+00:00"),
        Some(T0 + 123)
    );
    // A fraction of one digit, or of more than three.
    assert_eq!(parse_rfc3339_ms("2026-11-11T20:00:00.5Z"), Some(T0 + 500));
    assert_eq!(
        parse_rfc3339_ms("2026-11-11T20:00:00.123456789Z"),
        Some(T0 + 123)
    );
    assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(
        parse_rfc3339_ms("2024-02-29T00:00:00Z"),
        Some(1_709_164_800_000)
    );
    // The last instant RFC 3339 can write.
    assert_eq!(
        parse_rfc3339_ms("9999-12-31T23:59:59.999Z"),
        Some(253_402_300_799_999)
    );
}

/// A year of ten or more digits overflowed the millisecond count.
#[test]
fn a_year_of_ten_or_more_digits_is_rejected() {
    for year in [
        "1000000000",
        "9999999999",
        "18446744073709551615",
        "99999999999999999999999999",
    ] {
        for time in ["00:00:00Z", "23:59:59.999Z"] {
            let text = format!("{year}-12-31T{time}");
            assert_eq!(parse_rfc3339_ms(&text), None, "{text}");
        }
    }
    // Five digits are past RFC 3339's four already, though the count would fit.
    assert_eq!(parse_rfc3339_ms("10000-01-01T00:00:00Z"), None);
    assert_eq!(parse_rfc3339_ms("584554049-01-01T00:00:00Z"), None);
}

/// The ends of `i64` in each field, the year's included.
#[test]
fn the_ends_of_i64_are_rejected() {
    for year in [i64::MAX, i64::MAX - 1, i64::MIN, i64::MIN + 1] {
        for month_day in ["01-01", "02-28", "03-01", "12-31"] {
            let text = format!("{year}-{month_day}T00:00:00Z");
            assert_eq!(parse_rfc3339_ms(&text), None, "{text}");
        }
    }
    for field in [
        i64::MAX.to_string(),
        i64::MIN.to_string(),
        u64::MAX.to_string(),
    ] {
        for text in [
            format!("2026-{field}-01T00:00:00Z"),
            format!("2026-01-{field}T00:00:00Z"),
            format!("2026-01-01T{field}:00:00Z"),
            format!("2026-01-01T00:{field}:00Z"),
            format!("2026-01-01T00:00:{field}Z"),
        ] {
            assert_eq!(parse_rfc3339_ms(&text), None, "{text}");
        }
    }
}

/// A field outside its range is a parse error, not a date the arithmetic
/// moves into range (a 31st of November is not the 1st of December).
#[test]
fn a_field_outside_its_range_is_rejected() {
    for text in [
        "2026-00-11T20:00:00Z",
        "2026-13-11T20:00:00Z",
        "2026-11-00T20:00:00Z",
        "2026-11-31T20:00:00Z",
        "2026-02-29T20:00:00Z",
        "2100-02-29T20:00:00Z",
        "2026-11-11T24:00:00Z",
        "2026-11-11T20:60:00Z",
        "2026-11-11T20:00:61Z",
    ] {
        assert_eq!(parse_rfc3339_ms(text), None, "{text}");
    }
    // A 29th of February only in a leap year.
    assert!(parse_rfc3339_ms("2000-02-29T00:00:00Z").is_some());
    assert!(parse_rfc3339_ms("2024-02-29T00:00:00Z").is_some());
}

/// Digits only, as RFC 3339 writes them: no sign, no space, no empty or
/// trailing junk in the fraction, and no other offset than UTC.
#[test]
fn a_field_that_is_not_digits_is_rejected() {
    for text in [
        "+2026-11-11T20:00:00Z",
        "2026-+11-11T20:00:00Z",
        "2026-11-+11T20:00:00Z",
        "2026-11-11T+20:00:00Z",
        "2026-11-11T 20:00:00Z",
        "2026-11-11T20:00:00.Z",
        "2026-11-11T20:00:00.12xZ",
        "2026-11-11T20:00:00.123xZ",
        "2026-11-11T20:00:00.-123Z",
        "2026-11-11T20:00:00+01:00",
        "2026-11-11T20:00:00",
        "2026-11-11",
        "",
    ] {
        assert_eq!(parse_rfc3339_ms(text), None, "{text}");
    }
}

/// A transcript line whose timestamp is rejected reads as a line without
/// one: the ledger takes it at the runner's clock and the replay at no time.
#[test]
fn a_line_with_an_impossible_timestamp_reads_as_one_without_a_timestamp() {
    let i64_max_year = format!("{}-12-31T23:59:59.999Z", i64::MAX);
    for stamp in [
        "9999999999-12-31T23:59:59.999Z",
        i64_max_year.as_str(),
        "2026-11-31T20:00:00Z",
    ] {
        let line = json!({
            "type": "system", "subtype": "turn_duration", "durationMs": 1, "timestamp": stamp,
        });
        let mut ledger = ClaudeTaskLedger::default();
        assert_eq!(
            ledger.raw_line_signals(&line.to_string(), T0),
            vec![Signal::ParkedAt {
                kind: ParkKind::TurnEnded,
                at_ms: T0
            }],
            "{stamp}"
        );
        assert_eq!(line_time_ms(&line), 0, "{stamp}");
    }
}
