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
//! Cron and RRULE candidates are generated on the naive wall clock of the
//! configured timezone and resolved to instants afterwards
//! ([`crate::cron_expr`] and [`crate::rrule`] document the rules):
//!
//! - **Spring-forward** (the wall clock skips an hour): a schedule that
//!   matches a wall-clock time inside the gap fires ONCE, at the first valid
//!   wall-clock time after the gap.
//! - **Fall-back** (the wall clock repeats an hour): a schedule that matches
//!   the repeated wall-clock time fires ONCE, at the first match.
//!
//! # Anchors and jitter
//!
//! Two inputs beyond the spec and the cursor shape a schedule's fires:
//!
//! - the **anchor** of an RRULE (its `DTSTART`, from which `COUNT` and
//!   `INTERVAL` count). A scheduled task is anchored at its creation; a
//!   schedule with no task (a `validate-schedule` preview) at the preview's
//!   cursor.
//! - **jitter** (spec § "Jitter"): a non-zero `jitter_secs` moves each fire
//!   by a deterministic offset in `[-jitter_secs/2, +jitter_secs/2]` keyed by
//!   the task's ID and the fire's base instant ([`crate::jitter`]).
//!
//! [`next_fire_for_task`] and the `*_for_task` previews apply both, and every
//! `next_fire_at` a scheduled task stores must be computed through them
//! ([`scheduled_next_fire_at`] for a row's state), so the REST surface, the
//! manager-agent tools and the runner cannot disagree. [`next_fire`] and
//! [`preview_fires`] compute unjittered fires anchored at their cursor.

use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;

use ah_domain_types::scheduled_task::{
    ScheduleSpec, ScheduleTrigger, ScheduledTask, ScheduledTaskStatus,
};

use crate::cron_expr::CronExpression;
use crate::error::ScheduleError;
use crate::interval::IntervalSpec;
use crate::jitter::apply_jitter;
use crate::rrule::{RRuleSpec, rrule_dtstart};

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

/// How many base fires [`next_fire_for_task`] examines for one whose
/// jittered instant lies after the cursor. Only bases within
/// `jitter_secs / 2` of the cursor can jitter to or before it, so a handful
/// suffices unless the schedule fires far more often than its jitter span.
const JITTER_SEARCH_CAP: usize = 10_000;

/// The default host cap on `jitter_secs` (spec § "Jitter": larger values are
/// rejected at the REST layer). No configuration key overrides it yet.
pub const DEFAULT_JITTER_CAP_SECS: u32 = 3600;

/// Cap honored by [`preview_fires_until`].
pub const fn preview_fires_until_cap() -> u32 {
    PREVIEW_FIRES_UNTIL_CAP
}

/// Cap honored by [`preview_fires`].  Exported so REST handlers can
/// expose it.
pub const fn preview_fires_cap() -> u32 {
    PREVIEW_FIRES_CAP
}

/// Who a schedule's fires belong to: the identity jitter is keyed by and the
/// anchor an RRULE counts from. [`FireOwner::of`] reads both from a task.
#[derive(Debug, Clone, Copy)]
pub struct FireOwner<'a> {
    /// The scheduled task's ID (the jitter key).
    pub task_id: &'a str,
    /// The instant the schedule is anchored at (the task's creation).
    pub anchor: DateTime<Utc>,
}

impl<'a> FireOwner<'a> {
    /// The owner of `task`'s fires.
    pub fn of(task: &'a ScheduledTask) -> Self {
        Self {
            task_id: &task.id,
            anchor: task.created_at,
        }
    }
}

/// Compute the next unjittered fire strictly after `after` (UTC), with an
/// RRULE anchored at `anchor`.
///
/// The configured `spec.timezone` is loaded from the chrono-tz
/// database; cron / RRULE wall-clock fields are interpreted in that
/// timezone and the result is converted back to UTC.
pub fn base_next_fire(
    spec: &ScheduleSpec,
    anchor: DateTime<Utc>,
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
            r.next_after(after_tz, tz, rrule_dtstart(anchor))
                .map(|dt| dt.with_timezone(&Utc))
                .ok_or(ScheduleError::Exhausted)
        }
        // One-shot: the instant itself while it lies ahead of the cursor,
        // nothing once it has passed. An instant is absolute, so the
        // timezone plays no part.
        ScheduleTrigger::At { at } => {
            if *at > after {
                Ok(*at)
            } else {
                Err(ScheduleError::Exhausted)
            }
        }
    }
}

/// Compute the next unjittered fire strictly after `after` (UTC) for a
/// schedule with no task of its own; an RRULE is anchored at `after`.
pub fn next_fire(
    spec: &ScheduleSpec,
    after: DateTime<Utc>,
) -> Result<DateTime<Utc>, ScheduleError> {
    base_next_fire(spec, after, after)
}

/// Compute the next fire strictly after `after` of a schedule owned by
/// `owner`: the base fire anchored at the owner's anchor, moved by the
/// owner's jitter.
///
/// With jitter, fires are the jittered instants of the base fires; the next
/// one is the first base fire (in base order) whose jittered instant lies
/// strictly after `after`. A base fire at or before `after - jitter_secs/2`
/// cannot jitter past `after`, so the search starts there.
pub fn next_fire_for_owner(
    spec: &ScheduleSpec,
    owner: FireOwner<'_>,
    after: DateTime<Utc>,
) -> Result<DateTime<Utc>, ScheduleError> {
    if spec.jitter_secs == 0 {
        return base_next_fire(spec, owner.anchor, after);
    }
    let half = Duration::seconds(i64::from(spec.jitter_secs / 2));
    let mut cursor = after - half;
    for _ in 0..JITTER_SEARCH_CAP {
        let base = base_next_fire(spec, owner.anchor, cursor)?;
        let fire = apply_jitter(owner.task_id, base, spec.jitter_secs);
        if fire > after {
            return Ok(fire);
        }
        cursor = base;
    }
    Err(ScheduleError::Exhausted)
}

/// [`next_fire_for_owner`] for `task`'s own schedule.
pub fn next_fire_for_task(
    task: &ScheduledTask,
    after: DateTime<Utc>,
) -> Result<DateTime<Utc>, ScheduleError> {
    next_fire_for_owner(&task.schedule, FireOwner::of(task), after)
}

/// The `next_fire_at` a scheduled task in its current state should carry at
/// `now`: `None` unless it is `Enabled`, else its next fire after `now` (or
/// after `paused_until` while that lies ahead, so a hold does not release a
/// stale fire). An exhausted schedule has none. Every write of
/// `next_fire_at` (create, `PATCH`, `resume`, the scheduler's resume at
/// `paused_until`) goes through here.
pub fn scheduled_next_fire_at(
    task: &ScheduledTask,
    now: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, ScheduleError> {
    if task.status != ScheduledTaskStatus::Enabled {
        return Ok(None);
    }
    let from = task.paused_until.filter(|until| *until > now).unwrap_or(now);
    match next_fire_for_task(task, from) {
        Ok(fire) => Ok(Some(fire)),
        Err(ScheduleError::Exhausted) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Refuse a `jitter_secs` above `cap` (spec § "Jitter").
pub fn check_jitter(spec: &ScheduleSpec, cap: u32) -> Result<(), ScheduleError> {
    if spec.jitter_secs > cap {
        return Err(ScheduleError::JitterTooLarge {
            jitter_secs: spec.jitter_secs,
            cap,
        });
    }
    Ok(())
}

/// The furthest ahead a one-shot (`at`) instant may lie. A follow-up or a
/// reminder is days or weeks away; a decade-away instant is a typo, and an
/// unbounded horizon lets a caller park rows nothing will ever look at.
pub const MAX_AT_HORIZON_DAYS: i64 = 3650;

/// Refuse a one-shot (`at`) schedule that cannot be created at `now`: an
/// instant that is not in the future (it would never fire, since a past
/// instant has no next fire), one beyond [`MAX_AT_HORIZON_DAYS`], or jitter
/// (the instant is the fire, not a point near it). Other triggers pass.
///
/// Creation and every edit of a schedule call this; a task already created
/// is not re-checked, so an `at` task whose instant passes while the host is
/// down still fires through the misfire policy.
pub fn check_one_shot(spec: &ScheduleSpec, now: DateTime<Utc>) -> Result<(), ScheduleError> {
    let ScheduleTrigger::At { at } = &spec.trigger else {
        return Ok(());
    };
    if spec.jitter_secs != 0 {
        return Err(ScheduleError::InvalidAt(
            "jitter_secs must be 0: a one-shot fires at its instant".to_string(),
        ));
    }
    if *at <= now {
        return Err(ScheduleError::InvalidAt(format!(
            "the instant {} is not in the future",
            at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        )));
    }
    if *at > now + Duration::days(MAX_AT_HORIZON_DAYS) {
        return Err(ScheduleError::InvalidAt(format!(
            "the instant lies more than {MAX_AT_HORIZON_DAYS} days ahead"
        )));
    }
    Ok(())
}

/// Enumerate up to `count` successive fires after `after` with `next`.
fn collect_fires(
    after: DateTime<Utc>,
    count: u32,
    mut next: impl FnMut(DateTime<Utc>) -> Result<DateTime<Utc>, ScheduleError>,
) -> Result<Vec<DateTime<Utc>>, ScheduleError> {
    let capped = count.min(PREVIEW_FIRES_CAP) as usize;
    let mut out = Vec::with_capacity(capped);
    let mut cursor = after;
    while out.len() < capped {
        match next(cursor) {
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

/// Enumerate every fire in `(from, until]` with `next`, capped at
/// [`preview_fires_until_cap`].
fn collect_fires_until(
    from: DateTime<Utc>,
    until: DateTime<Utc>,
    mut next: impl FnMut(DateTime<Utc>) -> Result<DateTime<Utc>, ScheduleError>,
) -> Result<Vec<DateTime<Utc>>, ScheduleError> {
    if from >= until {
        return Ok(Vec::new());
    }
    let cap = PREVIEW_FIRES_UNTIL_CAP as usize;
    let mut out = Vec::new();
    let mut cursor = from;
    while out.len() < cap {
        match next(cursor) {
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

/// Compute up to `count` upcoming unjittered fires strictly after `after`,
/// for a schedule with no task of its own (an RRULE is anchored at `after`).
/// Capped at [`preview_fires_cap`] to bound work.
///
/// Used by the REST `validate-schedule` endpoint.
pub fn preview_fires(
    spec: &ScheduleSpec,
    after: DateTime<Utc>,
    count: u32,
) -> Result<Vec<DateTime<Utc>>, ScheduleError> {
    collect_fires(after, count, |cursor| base_next_fire(spec, after, cursor))
}

/// Compute up to `count` upcoming fires of `task` strictly after `after`,
/// anchored and jittered as the scheduler fires them. Capped at
/// [`preview_fires_cap`].
///
/// Used by the REST `next-fires` endpoint and the manager-agent `show` tool.
pub fn preview_fires_for_task(
    task: &ScheduledTask,
    after: DateTime<Utc>,
    count: u32,
) -> Result<Vec<DateTime<Utc>>, ScheduleError> {
    collect_fires(after, count, |cursor| next_fire_for_task(task, cursor))
}

/// Enumerate every unjittered fire in `(from, until]` for a schedule with no
/// task of its own (an RRULE is anchored at `from`).
///
/// Capped at [`preview_fires_until_cap`] to bound work on pathological
/// host-downtime-vs-high-cadence combinations. Returns an empty Vec when
/// `from >= until`.
pub fn preview_fires_until(
    spec: &ScheduleSpec,
    from: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Result<Vec<DateTime<Utc>>, ScheduleError> {
    collect_fires_until(from, until, |cursor| base_next_fire(spec, from, cursor))
}

/// Enumerate every fire of `task` in `(from, until]`, anchored and jittered
/// as the scheduler fires them.
///
/// Used by the S.5 misfire reconciler to compute the set of fires the
/// host missed while it was down.  `from` is the most recent
/// `next_fire_at` recorded on the task row; `until` is `now`. Capped at
/// [`preview_fires_until_cap`]: when the cap is hit the result is truncated
/// and the reconciler treats it as a soft warning -- it still has enough
/// fires to apply RunOnce semantics (the most recent missed fire) or to seed
/// the catch-up queue under RunAll.
pub fn preview_fires_for_task_until(
    task: &ScheduledTask,
    from: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Result<Vec<DateTime<Utc>>, ScheduleError> {
    collect_fires_until(from, until, |cursor| next_fire_for_task(task, cursor))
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
        // that date fires once, at the first valid wall-clock time
        // after the gap: 03:00 EDT == 07:00 UTC.
        let spec = cron_spec("0 2 * * *", "America/New_York");
        // Cursor: 2026-03-08 00:00 EST = 2026-03-08 05:00 UTC.
        let cursor = Utc.with_ymd_and_hms(2026, 3, 8, 5, 0, 0).unwrap();
        let fire = next_fire(&spec, cursor).unwrap();
        assert_eq!(fire, Utc.with_ymd_and_hms(2026, 3, 8, 7, 0, 0).unwrap());
        // And the day after fires at 02:00 EDT again (06:00 UTC).
        let next = next_fire(&spec, fire).unwrap();
        assert_eq!(next, Utc.with_ymd_and_hms(2026, 3, 9, 6, 0, 0).unwrap());
    }

    /// Regression for issue
    /// `2026-10-11-cron-and-rrule-schedules-fire-on-different-days-than-specified`:
    /// a time inside a spring-forward gap fired the next day (the `cron`
    /// crate skips nonexistent local times). Europe/Berlin skips 02:00-03:00
    /// on 2026-03-29; `30 2 * * *` fires once that day, at 03:00 CEST.
    #[test]
    fn cron_time_in_a_berlin_spring_forward_gap_fires_after_the_gap() {
        let spec = cron_spec("30 2 * * *", "Europe/Berlin");
        // 2026-03-29 00:00 CET = 2026-03-28 23:00 UTC.
        let cursor = Utc.with_ymd_and_hms(2026, 3, 28, 23, 0, 0).unwrap();
        let fire = next_fire(&spec, cursor).unwrap();
        // 03:00 CEST = 01:00 UTC.
        assert_eq!(fire, Utc.with_ymd_and_hms(2026, 3, 29, 1, 0, 0).unwrap());
        // Once: the next fire is the following day's 02:30 CEST.
        let next = next_fire(&spec, fire).unwrap();
        assert_eq!(next, Utc.with_ymd_and_hms(2026, 3, 30, 0, 30, 0).unwrap());
    }

    /// Regression for the same issue: with both day fields restricted, POSIX
    /// cron fires on a day matching EITHER field. `0 9 1 * MON` fires on
    /// every Monday and on every 1st (Europe/Berlin), not only on a 1st that
    /// is a Monday.
    #[test]
    fn cron_day_of_month_and_day_of_week_combine_with_or() {
        let spec = cron_spec("0 9 1 * MON", "Europe/Berlin");
        // Thursday 2026-10-01 10:00 CEST (08:00 UTC): after the 1st's fire.
        let cursor = Utc.with_ymd_and_hms(2026, 10, 1, 8, 0, 0).unwrap();
        let fires = preview_fires(&spec, cursor, 6).unwrap();
        let local: Vec<String> = fires
            .iter()
            .map(|f| {
                f.with_timezone(&chrono_tz::Europe::Berlin)
                    .format("%a %Y-%m-%d %H:%M")
                    .to_string()
            })
            .collect();
        assert_eq!(
            local,
            vec![
                "Mon 2026-10-05 09:00",
                "Mon 2026-10-12 09:00",
                "Mon 2026-10-19 09:00",
                "Mon 2026-10-26 09:00",
                // The 1st, a Sunday, after the fall-back (CET).
                "Sun 2026-11-01 09:00",
                "Mon 2026-11-02 09:00",
            ],
        );
        // A restricted day field paired with `*` keeps the AND reading.
        let weekdays = cron_spec("0 9 * * MON", "UTC");
        let fire = next_fire(&weekdays, cursor).unwrap();
        assert_eq!(fire.weekday(), chrono::Weekday::Mon);
        let firsts = cron_spec("0 9 1 * *", "UTC");
        let fire = next_fire(&firsts, cursor + chrono::Duration::hours(2)).unwrap();
        assert_eq!(fire, Utc.with_ymd_and_hms(2026, 11, 1, 9, 0, 0).unwrap());
    }

    /// Regression for the same issue: RRULE `INTERVAL` alternates from the
    /// task's creation (its anchor), not from 1970, and `COUNT` counts fires.
    #[test]
    fn rrule_interval_and_count_count_from_the_task_anchor() {
        let spec = ScheduleSpec {
            trigger: ScheduleTrigger::RRule {
                rule: "FREQ=DAILY;INTERVAL=2;COUNT=3;BYHOUR=9;BYMINUTE=0".into(),
            },
            timezone: "Europe/Berlin".into(),
            jitter_secs: 0,
            natural_language_hint: None,
        };
        let created = |day: u32| ScheduledTask {
            created_at: Utc.with_ymd_and_hms(2026, 6, day, 12, 0, 0).unwrap(),
            ..task_with(spec.clone())
        };
        for day in [10, 11] {
            let task = created(day);
            let fires = preview_fires_for_task(&task, task.created_at, 10).unwrap();
            let days: Vec<u32> = fires
                .iter()
                .map(|f| f.with_timezone(&chrono_tz::Europe::Berlin).day())
                .collect();
            // Every other day from the day after creation (the creation
            // day's 09:00 precedes the anchor), three fires in all.
            assert_eq!(
                days,
                vec![day + 2, day + 4, day + 6],
                "task created on June {day}: {fires:?}"
            );
            for fire in &fires {
                assert_eq!(fire.with_timezone(&chrono_tz::Europe::Berlin).hour(), 9);
            }
        }
    }

    fn task_with(schedule: ScheduleSpec) -> ScheduledTask {
        use ah_domain_types::scheduled_task::{
            ConcurrencyPolicy, HistoryRetention, MisfirePolicy, ScheduledTaskSpec,
        };
        let now = Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap();
        ScheduledTask {
            id: "0199a6c0-1b2f-7d40-8e7a-5c9d0f1e2a33".into(),
            org_id: "org".into(),
            name: "t".into(),
            description: None,
            status: ScheduledTaskStatus::Enabled,
            paused_until: None,
            schedule,
            target: ScheduledTaskSpec::Task {
                task_payload_json: serde_json::json!({}),
            },
            concurrency_policy: ConcurrencyPolicy::Allow,
            misfire_policy: MisfirePolicy::RunOnce,
            history_retention: HistoryRetention::default(),
            next_fire_at: None,
            last_fire_at: None,
            last_run_state: None,
            consecutive_failure_count: 0,
            timeout_secs: None,
            notify_on_failure: false,
            created_at: now,
            updated_at: now,
            workspace_uid: None,
            repository_id: None,
            owner: None,
            retired_at: None,
        }
    }

    /// Regression for issue `2026-10-11-scheduled-task-jitter-is-never-applied`:
    /// two tasks with the same cron and `jitter_secs = 600` get distinct,
    /// in-range, reproducible fires, and the jittered sequence never repeats
    /// or goes backwards.
    #[test]
    fn jitter_moves_task_fires_within_range_deterministically() {
        let spec = ScheduleSpec {
            jitter_secs: 600,
            ..cron_spec("0 * * * *", "UTC")
        };
        let a = ScheduledTask {
            id: "task-a".into(),
            ..task_with(spec.clone())
        };
        let b = ScheduledTask {
            id: "task-b".into(),
            ..task_with(spec.clone())
        };
        let cursor = Utc.with_ymd_and_hms(2026, 6, 11, 12, 30, 0).unwrap();
        let fa = preview_fires_for_task(&a, cursor, 24).unwrap();
        let fb = preview_fires_for_task(&b, cursor, 24).unwrap();
        assert_ne!(fa, fb, "different tasks share every jittered fire");
        for fires in [&fa, &fb] {
            for (i, fire) in fires.iter().enumerate() {
                let base = Utc.with_ymd_and_hms(2026, 6, 11, 13, 0, 0).unwrap()
                    + chrono::Duration::hours(i as i64);
                let offset = (*fire - base).num_seconds();
                assert!(offset.abs() <= 300, "fire {fire} is {offset}s from {base}");
            }
            for w in fires.windows(2) {
                assert!(w[0] < w[1], "non-monotonic jittered fires: {fires:?}");
            }
        }
        assert_eq!(fa, preview_fires_for_task(&a, cursor, 24).unwrap());
        // Unjittered previews are unaffected, and jitter 0 is the base.
        let unjittered = ScheduledTask {
            schedule: cron_spec("0 * * * *", "UTC"),
            ..a.clone()
        };
        assert_eq!(
            next_fire_for_task(&unjittered, cursor).unwrap(),
            Utc.with_ymd_and_hms(2026, 6, 11, 13, 0, 0).unwrap()
        );
    }

    #[test]
    fn scheduled_next_fire_at_follows_the_row_state() {
        let now = Utc.with_ymd_and_hms(2026, 6, 11, 12, 30, 0).unwrap();
        let task = task_with(cron_spec("0 * * * *", "UTC"));
        assert_eq!(
            scheduled_next_fire_at(&task, now).unwrap(),
            Some(Utc.with_ymd_and_hms(2026, 6, 11, 13, 0, 0).unwrap())
        );
        for status in [ScheduledTaskStatus::Paused, ScheduledTaskStatus::Disabled] {
            let held = ScheduledTask {
                status,
                ..task.clone()
            };
            assert_eq!(scheduled_next_fire_at(&held, now).unwrap(), None);
        }
        // An enabled task held until a future instant fires after it.
        let held = ScheduledTask {
            paused_until: Some(Utc.with_ymd_and_hms(2026, 6, 11, 15, 10, 0).unwrap()),
            ..task.clone()
        };
        assert_eq!(
            scheduled_next_fire_at(&held, now).unwrap(),
            Some(Utc.with_ymd_and_hms(2026, 6, 11, 16, 0, 0).unwrap())
        );
        let big = ScheduleSpec {
            jitter_secs: DEFAULT_JITTER_CAP_SECS + 1,
            ..cron_spec("0 * * * *", "UTC")
        };
        assert_eq!(
            check_jitter(&big, DEFAULT_JITTER_CAP_SECS).unwrap_err().kind(),
            "JitterTooLarge"
        );
        assert!(check_jitter(&task.schedule, DEFAULT_JITTER_CAP_SECS).is_ok());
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

    // ---------------------------------------------------------------
    // One-shot (`at`) trigger
    // ---------------------------------------------------------------

    fn at_spec(at: DateTime<Utc>) -> ScheduleSpec {
        ScheduleSpec {
            trigger: ScheduleTrigger::At { at },
            timezone: "UTC".to_string(),
            jitter_secs: 0,
            natural_language_hint: None,
        }
    }

    #[test]
    fn at_fires_at_its_instant_and_never_after() {
        let at = Utc.with_ymd_and_hms(2026, 12, 1, 8, 0, 0).unwrap();
        let spec = at_spec(at);
        let before = at - Duration::seconds(1);
        assert_eq!(next_fire(&spec, before).unwrap(), at);
        // Strictly after the cursor: the instant itself has fired.
        assert!(matches!(
            next_fire(&spec, at),
            Err(ScheduleError::Exhausted)
        ));
        assert!(matches!(
            next_fire(&spec, at + Duration::days(1)),
            Err(ScheduleError::Exhausted)
        ));
        assert_eq!(preview_fires(&spec, before, 5).unwrap(), vec![at]);
    }

    #[test]
    fn at_ignores_the_timezone_of_the_schedule() {
        let at = Utc.with_ymd_and_hms(2026, 12, 1, 8, 0, 0).unwrap();
        let mut spec = at_spec(at);
        spec.timezone = "Pacific/Kiritimati".to_string();
        assert_eq!(next_fire(&spec, at - Duration::hours(1)).unwrap(), at);
    }

    #[test]
    fn one_shots_in_the_past_beyond_the_horizon_or_with_jitter_are_refused() {
        let now = Utc.with_ymd_and_hms(2026, 11, 14, 12, 0, 0).unwrap();
        assert!(check_one_shot(&at_spec(now + Duration::minutes(1)), now).is_ok());
        for bad in [
            now,
            now - Duration::days(1),
            now + Duration::days(MAX_AT_HORIZON_DAYS + 1),
        ] {
            let error = check_one_shot(&at_spec(bad), now).expect_err("must be refused");
            assert_eq!(error.kind(), "InvalidAt", "{bad}");
        }
        let mut jittered = at_spec(now + Duration::hours(1));
        jittered.jitter_secs = 30;
        assert_eq!(
            check_one_shot(&jittered, now).unwrap_err().kind(),
            "InvalidAt"
        );
        // Other triggers are not one-shots and pass.
        assert!(check_one_shot(&cron_spec("0 * * * *", "UTC"), now).is_ok());
    }

    #[test]
    fn an_enabled_one_shot_has_its_instant_as_its_next_fire_until_it_passes() {
        let at = Utc.with_ymd_and_hms(2026, 12, 1, 8, 0, 0).unwrap();
        let created = at - Duration::days(2);
        let task = ScheduledTask {
            id: "t".to_string(),
            org_id: "o".to_string(),
            name: "n".to_string(),
            description: None,
            status: ScheduledTaskStatus::Enabled,
            paused_until: None,
            schedule: at_spec(at),
            target: ah_domain_types::scheduled_task::ScheduledTaskSpec::Task {
                task_payload_json: serde_json::json!({}),
            },
            concurrency_policy: ah_domain_types::scheduled_task::ConcurrencyPolicy::Allow,
            misfire_policy: ah_domain_types::scheduled_task::MisfirePolicy::RunOnce,
            history_retention: Default::default(),
            next_fire_at: None,
            last_fire_at: None,
            last_run_state: None,
            consecutive_failure_count: 0,
            timeout_secs: None,
            notify_on_failure: false,
            created_at: created,
            updated_at: created,
            workspace_uid: None,
            repository_id: None,
            owner: None,
            retired_at: None,
        };
        assert_eq!(scheduled_next_fire_at(&task, created).unwrap(), Some(at));
        assert_eq!(scheduled_next_fire_at(&task, at).unwrap(), None);
    }
}
