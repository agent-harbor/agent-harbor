// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for the schedule parser + next-fire computation.

use thiserror::Error;

/// Errors returned by [`crate::cron_expr::CronExpression::parse`],
/// [`crate::interval::IntervalSpec::parse`], and
/// [`crate::rrule::RRuleSpec::parse`].
///
/// The variants are intentionally fine-grained so the REST surface
/// can map each to a stable `error.kind` JSON field.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ParseError {
    /// The cron expression carried an alias that the spec rejects
    /// (e.g. `@reboot`).  Only `@yearly` / `@annually` / `@monthly` /
    /// `@weekly` / `@daily` / `@midnight` / `@hourly` are accepted.
    #[error("unsupported cron alias: {0}")]
    UnsupportedAlias(String),

    /// The cron expression includes the 6-field seconds form.
    /// Scheduled Tasks operate at one-minute precision per spec
    /// §"Cron syntax accepted".
    #[error("six-field cron expressions (with seconds) are not supported")]
    UnsupportedSecondsField,

    /// The cron expression failed to parse for any other reason
    /// (bad field, malformed syntax, ...).
    #[error("invalid cron expression: {0}")]
    InvalidCron(String),

    /// The ISO 8601 duration carried a variable-length unit
    /// (`P1M`, `P1Y`) that the scheduler refuses to interpret.
    #[error("ISO 8601 unit not supported (variable length): {0}")]
    UnsupportedIntervalUnit(String),

    /// The ISO 8601 duration failed to parse.
    #[error("invalid ISO 8601 duration: {0}")]
    InvalidInterval(String),

    /// The RRULE includes a component the scheduler refuses to honor
    /// (e.g. `BYSECOND`).
    #[error("unsupported RRULE component: {0}")]
    UnsupportedRRuleComponent(String),

    /// The RRULE failed to parse for any other reason.
    #[error("invalid RRULE: {0}")]
    InvalidRRule(String),

    /// The natural-language input did not match any recognised pattern
    /// (S.7 [`crate::natural::parse_natural`]).  Carries the original
    /// input so the REST/tool surface can echo it back.
    #[error("unrecognised natural-language schedule: {0:?}")]
    UnrecognizedSchedule(String),

    /// A trailing timezone keyword (city name, `UTC`, `GMT`) did not
    /// map to a known IANA zone.  Distinct from
    /// [`ScheduleError::UnknownTimezone`] which only surfaces at
    /// next-fire computation time -- this variant fires synchronously
    /// from [`crate::natural::parse_natural`].
    #[error("unknown timezone in natural-language input: {0}")]
    UnknownTimezone(String),
}

impl ParseError {
    /// Stable `error.kind` tag the REST surface returns when the
    /// parser rejects a schedule.  Matches the JSON variant names so
    /// the client can branch on a single string.
    pub fn kind(&self) -> &'static str {
        match self {
            ParseError::UnsupportedAlias(_) => "UnsupportedAlias",
            ParseError::UnsupportedSecondsField => "UnsupportedSecondsField",
            ParseError::InvalidCron(_) => "InvalidCron",
            ParseError::UnsupportedIntervalUnit(_) => "UnsupportedIntervalUnit",
            ParseError::InvalidInterval(_) => "InvalidInterval",
            ParseError::UnsupportedRRuleComponent(_) => "UnsupportedRRuleComponent",
            ParseError::InvalidRRule(_) => "InvalidRRule",
            ParseError::UnrecognizedSchedule(_) => "UnrecognizedSchedule",
            ParseError::UnknownTimezone(_) => "UnknownTimezone",
        }
    }
}

/// Errors returned by [`crate::next_fire::next_fire`] /
/// [`crate::next_fire::preview_fires`].  Wraps a parse error plus the
/// "exhausted schedule" / "unknown timezone" cases that can only show
/// up at next-fire computation time.
#[derive(Debug, Error)]
pub enum ScheduleError {
    /// Underlying parser rejected the spec.
    #[error("parse error: {0}")]
    Parse(#[from] ParseError),

    /// The configured IANA timezone is not present in the chrono-tz
    /// database (e.g. typo, fictional zone like `Africa/Atlantis`).
    #[error("unknown timezone: {0}")]
    UnknownTimezone(String),

    /// The schedule has no next fire after the cursor (e.g. RRULE
    /// with `UNTIL` in the past, or `COUNT` exhausted).
    #[error("schedule exhausted")]
    Exhausted,

    /// `jitter_secs` exceeds the host cap (spec § "Jitter"; the default
    /// cap is [`crate::next_fire::DEFAULT_JITTER_CAP_SECS`]).
    #[error("jitter_secs {jitter_secs} exceeds the host cap of {cap} seconds")]
    JitterTooLarge {
        /// The requested jitter.
        jitter_secs: u32,
        /// The cap it exceeds.
        cap: u32,
    },

    /// A one-shot (`at`) schedule that cannot be created: its instant is not
    /// in the future, lies beyond the horizon, or it carries jitter (a
    /// one-shot fires at its instant, not near it).
    #[error("invalid one-shot schedule: {0}")]
    InvalidAt(String),
}

impl ScheduleError {
    /// Stable `error.kind` tag for the REST surface.
    pub fn kind(&self) -> &'static str {
        match self {
            ScheduleError::Parse(p) => p.kind(),
            ScheduleError::UnknownTimezone(_) => "UnknownTimezone",
            ScheduleError::Exhausted => "Exhausted",
            ScheduleError::JitterTooLarge { .. } => "JitterTooLarge",
            ScheduleError::InvalidAt(_) => "InvalidAt",
        }
    }
}
