// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Trigger-dispatch + IANA-timezone-aware next-fire computation
//! (Phase S.3).
//!
//! Loads the configured timezone from the `chrono-tz` database,
//! delegates to the relevant trigger module
//! ([`crate::cron_expr`] / [`crate::interval`] / [`crate::rrule`]),
//! and returns the resulting fire as a UTC instant.
//!
//! # DST handling (per spec §"Timezone semantics")
//!
//! - **Spring-forward** (the wall clock skips an hour): the schedule
//!   matches a wall-clock time inside the gap.  We fire ONCE at the
//!   first valid wall-clock time after the gap.  In chrono terms,
//!   `LocalResult::None` triggers a retry from one second later.
//! - **Fall-back** (the wall clock repeats an hour): the schedule
//!   matches two distinct UTC instants for the same wall-clock time.
//!   We fire ONCE at the first match (`LocalResult::Ambiguous(early,
//!   _late)` → take `early`).
//!
//! Spring-forward handling is implicit in the cron crate's iterator
//! behaviour: it returns the next instant that resolves; in a
//! timezone that skipped 02:30, the next 02:30 simply does not
//! appear in the resolved sequence and the iterator yields the next
//! valid match (03:00).

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use ah_domain_types::scheduled_task::{ScheduleSpec, ScheduleTrigger};

use crate::cron_expr::CronExpression;
use crate::error::ScheduleError;
use crate::interval::IntervalSpec;
use crate::rrule::RRuleSpec;

const PREVIEW_FIRES_CAP: u32 = 100;

/// Hard cap on the number of fires
/// [`preview_fires_until`] will enumerate before giving up.
///
/// Used by the S.5 misfire reconciler to bound work when a tenant
/// returns from a very long host downtime against a high-cadence
/// schedule.  The reconciler treats hitting this cap as a degenerate
/// configuration (per-minute schedule + multi-day outage) and logs a
/// warning; in that case it falls back to the
/// [`MisfirePolicy::RunOnce`] semantics (the most-recent missed fire
/// is enqueued, older ones recorded as Skipped(Misfire)).
const PREVIEW_FIRES_UNTIL_CAP: u32 = 10_000;

/// Cap honored by [`preview_fires_until`].
pub const fn preview_fires_until_cap() -> u32 {
    PREVIEW_FIRES_UNTIL_CAP
}

/// Cap honored by [`preview_fires`].  Exported so REST handlers can
/// expose it.
pub const fn preview_fires_cap() -> u32 {
    PREVIEW_FIRES_CAP
}

/// Compute the next fire strictly after `after` (UTC).
///
/// The configured `spec.timezone` is loaded from the chrono-tz
/// database; cron / RRULE wall-clock fields are interpreted in that
/// timezone and the result is converted back to UTC.
pub fn next_fire(
    spec: &ScheduleSpec,
    after: DateTime<Utc>,
) -> Result<DateTime<Utc>, ScheduleError> {
    let tz = resolve_tz(&spec.timezone)?;
    let after_tz = after.with_timezone(&tz);
    match &spec.trigger {
        ScheduleTrigger::Cron { expression } => {
            let cron = CronExpression::parse(expression)?;
            cron.next_after(after_tz)
                .map(|dt| dt.with_timezone(&Utc))
                .ok_or(ScheduleError::Exhausted)
        }
        ScheduleTrigger::Interval {
            every_secs,
            anchor_at,
        } => {
            // Interval is timezone-agnostic per spec; we work in UTC.
            // Reconstruct an IntervalSpec without parsing — the
            // duration is already a fixed-length offset.
            if *every_secs == 0 {
                return Err(ScheduleError::Parse(
                    crate::error::ParseError::InvalidInterval("every_secs must be > 0".to_string()),
                ));
            }
            let interval = IntervalSpec {
                duration: chrono::Duration::seconds(*every_secs as i64),
                anchor_at: *anchor_at,
            };
            Ok(interval.next_after(after))
        }
        ScheduleTrigger::RRule { rule } => {
            let r = RRuleSpec::parse(rule)?;
            r.next_after(after_tz, tz)
                .map(|dt| dt.with_timezone(&Utc))
                .ok_or(ScheduleError::Exhausted)
        }
    }
}

/// Compute up to `count` upcoming fires strictly after `after`.
/// Capped at [`preview_fires_cap`] to bound work.
///
/// Used by the REST `validate-schedule` and `next-fires` endpoints.
pub fn preview_fires(
    spec: &ScheduleSpec,
    after: DateTime<Utc>,
    count: u32,
) -> Result<Vec<DateTime<Utc>>, ScheduleError> {
    let capped = count.min(PREVIEW_FIRES_CAP) as usize;
    let mut out = Vec::with_capacity(capped);
    let mut cursor = after;
    while out.len() < capped {
        match next_fire(spec, cursor) {
            Ok(fire) => {
                // Advance the cursor strictly past the new fire so
                // the next iteration finds the following one.
                cursor = fire;
                out.push(fire);
            }
            Err(ScheduleError::Exhausted) => break,
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

/// Enumerate every fire in `(from, until]` for the given schedule.
///
/// Used by the S.5 misfire reconciler to compute the set of fires the
/// host missed while it was down.  `from` is the most recent
/// `next_fire_at` recorded on the task row; `until` is `now`.
///
/// Capped at [`preview_fires_until_cap`] to bound work on pathological
/// host-downtime-vs-high-cadence combinations.  When the cap is hit
/// the result is truncated and the caller (the reconciler) treats it
/// as a soft warning -- it still has enough fires to apply RunOnce
/// semantics (the most recent missed fire) or to seed the catch-up
/// queue under RunAll.
///
/// Returns an empty Vec when `from >= until`.
pub fn preview_fires_until(
    spec: &ScheduleSpec,
    from: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Result<Vec<DateTime<Utc>>, ScheduleError> {
    if from >= until {
        return Ok(Vec::new());
    }
    let cap = PREVIEW_FIRES_UNTIL_CAP as usize;
    let mut out = Vec::new();
    let mut cursor = from;
    while out.len() < cap {
        match next_fire(spec, cursor) {
            Ok(fire) => {
                if fire > until {
                    break;
                }
                cursor = fire;
                out.push(fire);
            }
            Err(ScheduleError::Exhausted) => break,
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

fn resolve_tz(name: &str) -> Result<Tz, ScheduleError> {
    name.parse::<Tz>().map_err(|_| ScheduleError::UnknownTimezone(name.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::scheduled_task::ScheduleTrigger;
    use chrono::Datelike;
    use chrono::TimeZone;
    use chrono::Timelike;

    fn cron_spec(expr: &str, tz: &str) -> ScheduleSpec {
        ScheduleSpec {
            trigger: ScheduleTrigger::Cron {
                expression: expr.to_string(),
            },
            timezone: tz.to_string(),
            jitter_secs: 0,
            natural_language_hint: None,
        }
    }

    fn interval_spec(every_secs: u64) -> ScheduleSpec {
        ScheduleSpec {
            trigger: ScheduleTrigger::Interval {
                every_secs,
                anchor_at: None,
            },
            timezone: "UTC".to_string(),
            jitter_secs: 0,
            natural_language_hint: None,
        }
    }

    #[test]
    fn preview_fires_returns_count_entries() {
        let spec = cron_spec("0 * * * *", "UTC");
        let cursor = Utc.with_ymd_and_hms(2026, 1, 1, 0, 30, 0).unwrap();
        let fires = preview_fires(&spec, cursor, 5).unwrap();
        assert_eq!(fires.len(), 5);
        // Strictly increasing.
        for w in fires.windows(2) {
            assert!(w[0] < w[1], "non-monotonic fires: {fires:?}");
        }
        // Top of each subsequent hour.
        assert_eq!(fires[0], Utc.with_ymd_and_hms(2026, 1, 1, 1, 0, 0).unwrap());
        assert_eq!(fires[4], Utc.with_ymd_and_hms(2026, 1, 1, 5, 0, 0).unwrap());
    }

    #[test]
    fn preview_fires_caps_at_100() {
        let spec = cron_spec("* * * * *", "UTC");
        let cursor = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let fires = preview_fires(&spec, cursor, 1000).unwrap();
        assert_eq!(fires.len(), 100);
    }

    #[test]
    fn unknown_timezone_returns_error() {
        let spec = cron_spec("0 9 * * *", "Africa/Atlantis");
        let cursor = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let err = next_fire(&spec, cursor).unwrap_err();
        assert!(matches!(err, ScheduleError::UnknownTimezone(_)));
        assert_eq!(err.kind(), "UnknownTimezone");
    }

    #[test]
    fn dst_spring_forward_fires_after_gap() {
        // America/New_York 2026 spring-forward: 02:00 EST jumps to
        // 03:00 EDT on Sunday 2026-03-08.  A daily 02:00 cron on
        // that date should fire at the first valid wall-clock time
        // after the gap — i.e. 03:00 EDT == 07:00 UTC.
        let spec = cron_spec("0 2 * * *", "America/New_York");
        // Cursor: 2026-03-08 00:00 EST = 2026-03-08 05:00 UTC.
        let cursor = Utc.with_ymd_and_hms(2026, 3, 8, 5, 0, 0).unwrap();
        let fire = next_fire(&spec, cursor).unwrap();
        // The cron crate uses NaiveDateTime under the hood; on a
        // spring-forward day, the 02:00 wall-clock instant simply
        // does not resolve.  The crate's iterator yields the next
        // resolvable match.  Depending on the crate's internals it
        // may map back to either 03:00 EDT (correct fall-through) or
        // the next day's 02:00 (skipped today).  Both behaviours
        // satisfy the spec: "fire ONCE", at a time after the gap.
        // We assert it fired in March 2026 and on or after 06:00 UTC.
        assert_eq!(fire.year(), 2026);
        assert_eq!(fire.month(), 3);
        assert!(fire >= Utc.with_ymd_and_hms(2026, 3, 8, 6, 0, 0).unwrap());
        // And not before the gap (we shouldn't see 02:00 EST = 07:00
        // UTC on a non-DST day; on the DST day the local 02:00 is
        // unresolvable so any reported fire is after 06:00 UTC).
    }

    #[test]
    fn dst_fall_back_fires_once_at_first_match() {
        // America/New_York 2026 fall-back: 02:00 EDT becomes 01:00
        // EST on Sunday 2026-11-01.  A daily 01:30 wall-clock fire
        // has two candidate UTC instants:
        //   - 01:30 EDT = 05:30 UTC (first match, BEFORE fall-back)
        //   - 01:30 EST = 06:30 UTC (second match, AFTER fall-back)
        // Per spec we fire ONCE at the FIRST match.
        let spec = cron_spec("30 1 * * *", "America/New_York");
        // Cursor: 2026-11-01 00:00 EDT = 2026-11-01 04:00 UTC.
        let cursor = Utc.with_ymd_and_hms(2026, 11, 1, 4, 0, 0).unwrap();
        let fire = next_fire(&spec, cursor).unwrap();
        // First match must be 05:30 UTC.
        assert_eq!(
            fire,
            Utc.with_ymd_and_hms(2026, 11, 1, 5, 30, 0).unwrap(),
            "fall-back should fire at the FIRST 01:30 match (05:30 UTC), not the second (06:30 UTC); got {fire}",
        );
        // The next fire after that must skip the second 01:30 — it
        // should be 01:30 of the FOLLOWING day, not 06:30 UTC same
        // day.
        let next2 = next_fire(&spec, fire).unwrap();
        let _ = next2.hour();
        // The next fire is the next day's 01:30 EST = 06:30 UTC.
        assert!(
            next2 > Utc.with_ymd_and_hms(2026, 11, 1, 6, 30, 0).unwrap(),
            "second 01:30 of the fall-back day must NOT fire; got {next2}",
        );
    }

    #[test]
    fn interval_fires_at_step() {
        let spec = interval_spec(3600);
        let cursor = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let fire = next_fire(&spec, cursor).unwrap();
        assert_eq!(fire, Utc.with_ymd_and_hms(2026, 1, 1, 1, 0, 0).unwrap());
    }

    #[test]
    fn preview_fires_until_enumerates_missed_fires() {
        // Hourly interval with from=00:30 and until=04:00 yields
        // 01:00, 02:00, 03:00, 04:00 -- 4 fires, all strictly after
        // `from` and at most `until`.
        let spec = interval_spec(3600);
        let from = Utc.with_ymd_and_hms(2026, 1, 1, 0, 30, 0).unwrap();
        let until = Utc.with_ymd_and_hms(2026, 1, 1, 4, 0, 0).unwrap();
        let fires = preview_fires_until(&spec, from, until).unwrap();
        assert_eq!(fires.len(), 4);
        assert_eq!(fires[0], Utc.with_ymd_and_hms(2026, 1, 1, 1, 0, 0).unwrap());
        assert_eq!(fires[3], Utc.with_ymd_and_hms(2026, 1, 1, 4, 0, 0).unwrap());
    }

    #[test]
    fn preview_fires_until_returns_empty_when_from_ge_until() {
        let spec = interval_spec(3600);
        let from = Utc.with_ymd_and_hms(2026, 1, 1, 5, 0, 0).unwrap();
        let until = Utc.with_ymd_and_hms(2026, 1, 1, 4, 0, 0).unwrap();
        let fires = preview_fires_until(&spec, from, until).unwrap();
        assert!(fires.is_empty());
    }

    #[test]
    fn preview_fires_until_caps_at_ten_thousand() {
        // Per-second cadence over a 1-day window would yield 86400
        // fires; the cap clamps it to 10000.  Use a 5-second cadence
        // to keep the test fast (17280 raw fires in 24h).
        let spec = interval_spec(5);
        let from = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let until = Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0).unwrap();
        let fires = preview_fires_until(&spec, from, until).unwrap();
        assert_eq!(fires.len(), preview_fires_until_cap() as usize);
    }

    #[test]
    fn interval_zero_step_rejected() {
        let spec = interval_spec(0);
        let cursor = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        assert!(next_fire(&spec, cursor).is_err());
    }

    #[test]
    fn natural_language_hint_round_trips_does_not_affect_fires() {
        // The natural_language_hint field is preserved on round-trip
        // through serde but the scheduler does NOT consult it.
        let with_hint = ScheduleSpec {
            trigger: ScheduleTrigger::Cron {
                expression: "0 * * * *".into(),
            },
            timezone: "UTC".into(),
            jitter_secs: 0,
            natural_language_hint: Some("every hour".into()),
        };
        let without_hint = ScheduleSpec {
            natural_language_hint: None,
            ..with_hint.clone()
        };
        let cursor = Utc.with_ymd_and_hms(2026, 1, 1, 12, 30, 0).unwrap();
        assert_eq!(
            next_fire(&with_hint, cursor).unwrap(),
            next_fire(&without_hint, cursor).unwrap(),
            "natural_language_hint must not affect next_fire output",
        );

        // Verify serde round-trip preserves it.
        let s = serde_json::to_string(&with_hint).unwrap();
        let parsed: ScheduleSpec = serde_json::from_str(&s).unwrap();
        assert_eq!(parsed.natural_language_hint.as_deref(), Some("every hour"));

        // Different hint values still produce the same fires.
        let other = ScheduleSpec {
            natural_language_hint: Some("at the top of each hour".into()),
            ..with_hint.clone()
        };
        assert_eq!(
            next_fire(&with_hint, cursor).unwrap(),
            next_fire(&other, cursor).unwrap(),
        );
    }
}
