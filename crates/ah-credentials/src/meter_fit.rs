// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fleet data of the window meter's weight fit
//! (`specs/Credentials-Management.md` § Plan cost, "Mix rescale"; milestone
//! M6c): the increments `ah_account_limits::meter_weights::report` fits,
//! read from a recorded-series fixture of the remote proxy's Prometheus
//! series (`crate::replay`, produced by `scripts/ews-proxy-series-fixture.py`).
//!
//! For each account of a pool (one provider's accounts, one window kind of
//! scope `""`), the fit reads two series sampled on one grid: the window's
//! `account_window_utilization_ratio` with its reset, and the four
//! `account_tokens_total` counters of each `plan` the account was counted
//! under. Points are taken every `stride_seconds` (an hour by default); an
//! increment is the span between two consecutive points, its movement the
//! utilization's change in percentage points (0 when the readings did not
//! move: whole-percent readings make many such "still" increments, and they
//! are kept) and its tokens each kind's increase summed over the plans. Its
//! plan is the one plan whose counters moved, or for an idle increment the
//! plan of the account's newest series; `unmapped` and a series without the
//! label give no plan. An increment is dropped, and counted, when the window
//! rolled over between its points (the reset changed or the utilization
//! fell), when a counter fell (the proxy restarted), when its points are more
//! than [`MAX_GAP_STRIDES`] strides apart (the series had a gap), or when the
//! counters of two plans moved in it (the account changed plan within it). A
//! series has the value 0 before its first sample (the proxy creates it at 0
//! when the account first gets that plan). An account with no token series
//! has no increments: its proxy did not export the counter yet.

use std::collections::{BTreeMap, BTreeSet};

use ah_account_limits::meter_weights::{MeterIncrement, TokenKind};

use crate::replay::{RESET_TOLERANCE_SECONDS, Recording};

/// The default spacing of an increment's points.
pub const DEFAULT_STRIDE_SECONDS: i64 = 3_600;
/// Points further apart than this many strides do not form an increment.
pub const MAX_GAP_STRIDES: i64 = 4;

/// The provider an account of `agent` (the `agent` label) is served by, the
/// `provider` of the prior rows; `None` for an agent served by several.
pub fn provider_of_agent(agent: &str) -> Option<&'static str> {
    match agent {
        "claude" => Some("anthropic"),
        "codex" => Some("openai"),
        "gemini" | "agy" | "antigravity" => Some("google"),
        "grok" => Some("xai"),
        _ => None,
    }
}

/// The `plan` of a counter whose account's tier maps to no priced plan
/// (`llm_api_proxy`'s `UNMAPPED_PLAN`): the fit gives it no plan.
pub const UNMAPPED_PLAN: &str = "unmapped";

/// The four counters of one plan at `at`, by [`TokenKind::index`]: a kind
/// with no series 0, a series before its first sample 0, a sampled series its
/// sample; `None` when a series that has begun has no sample at `at`.
fn counters_at(series: &[Option<&BTreeMap<i64, f64>>], at: i64) -> Option<[f64; 4]> {
    let mut values = [0.0; 4];
    for (slot, samples) in values.iter_mut().zip(series) {
        let Some(samples) = samples else { continue };
        *slot = match samples.get(&at) {
            Some(value) => *value,
            None if samples.keys().next().is_some_and(|first| at < *first) => 0.0,
            None => return None,
        };
    }
    Some(values)
}

/// One plan's `account_tokens_total` series by token kind, in
/// [`TokenKind::ALL`] order, as [`Recording::token_series`] gives them: `None`
/// for a kind with no series.
type KindSeries<'a> = Vec<Option<&'a BTreeMap<i64, f64>>>;

/// Why increments were not formed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IncrementExclusions {
    /// The window rolled over between the points.
    pub reset: usize,
    /// A token counter fell between the points (a proxy restart).
    pub counter_reset: usize,
    /// The points were more than [`MAX_GAP_STRIDES`] strides apart.
    pub gap: usize,
    /// The counters of two plans moved between the points.
    pub plan_change: usize,
    /// Accounts with a window series but no token series.
    pub accounts_without_tokens: usize,
}

/// One pool's increments and what was left out.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PoolIncrements {
    pub increments: Vec<MeterIncrement>,
    pub exclusions: IncrementExclusions,
}

/// The pools the recording holds: every `(provider, window)` that has at
/// least one account of that provider with a window series of scope `""`.
pub fn pools(recording: &Recording) -> BTreeSet<(&'static str, String)> {
    recording
        .series()
        .filter(|(key, _)| key.metric.is_window_metric() && key.scope.is_empty())
        .filter_map(|(key, _)| Some((provider_of_agent(&key.agent)?, key.window.clone())))
        .collect()
}

/// The increments of `provider`'s accounts for `window` (scope `""`), with
/// points every `stride_seconds`. Each increment names its account as
/// `agent:account`, the fit's unit of capacity.
pub fn pool_increments(
    recording: &Recording,
    provider: &str,
    window: &str,
    stride_seconds: i64,
) -> PoolIncrements {
    let stride = stride_seconds.max(recording.step_seconds()).max(1);
    let accounts: BTreeSet<(String, String)> = recording
        .accounts_with_window(window, "")
        .into_iter()
        .filter(|(_, agent)| provider_of_agent(agent) == Some(provider))
        .collect();
    let directions: Vec<&str> = TokenKind::ALL.iter().map(|kind| kind.as_str()).collect();
    let mut pool = PoolIncrements::default();
    for (account, agent) in accounts {
        let by_plan = recording.token_series(&account, &agent, &directions);
        if by_plan.is_empty() {
            pool.exclusions.accounts_without_tokens += 1;
            continue;
        }
        let plans: Vec<(&str, &KindSeries<'_>)> =
            by_plan.iter().map(|(plan, series)| (*plan, series)).collect();
        // When each plan's counters were first sampled: before it, a counter
        // is 0, since the proxy creates the series at 0.
        let births: Vec<i64> = plans
            .iter()
            .map(|(_, series)| {
                series
                    .iter()
                    .flatten()
                    .filter_map(|samples| samples.keys().next().copied())
                    .min()
                    .unwrap_or(i64::MAX)
            })
            .collect();
        // The points: a current reading with a utilization whose every
        // counter has a value at the same time, at least a stride apart.
        let mut points: Vec<(i64, f64, f64, Vec<[f64; 4]>)> = Vec::new();
        for reading in recording.window_readings(&account, &agent, window, "") {
            let (Some(utilization), Some(reset)) = (reading.utilization, reading.reset_at) else {
                continue;
            };
            if !reading.is_current() {
                continue;
            }
            if points.last().is_some_and(|(at, ..)| reading.at - at < stride) {
                continue;
            }
            let counters: Option<Vec<[f64; 4]>> =
                plans.iter().map(|(_, series)| counters_at(series, reading.at)).collect();
            if let Some(counters) = counters {
                points.push((reading.at, utilization, reset, counters));
            }
        }
        for pair in points.windows(2) {
            let ((start, u0, reset0, t0), (end, u1, reset1, t1)) = (&pair[0], &pair[1]);
            if (reset1 - reset0).abs() > RESET_TOLERANCE_SECONDS || u1 < u0 {
                pool.exclusions.reset += 1;
                continue;
            }
            let fell = t0
                .iter()
                .zip(t1)
                .any(|(before, after)| before.iter().zip(after).any(|(b, a)| a < b));
            if fell {
                pool.exclusions.counter_reset += 1;
                continue;
            }
            if end - start > MAX_GAP_STRIDES * stride {
                pool.exclusions.gap += 1;
                continue;
            }
            let mut tokens = [0.0; 4];
            let mut moved = Vec::new();
            for (at, (before, after)) in t0.iter().zip(t1).enumerate() {
                let mut plan_moved = false;
                for (slot, (b, a)) in tokens.iter_mut().zip(before.iter().zip(after)) {
                    *slot += a - b;
                    plan_moved |= a > b;
                }
                if plan_moved {
                    moved.push(at);
                }
            }
            let plan_at = match moved.as_slice() {
                [one] => *one,
                [] => {
                    // Idle: the account's plan is that of its newest series.
                    (0..plans.len())
                        .filter(|at| births[*at] <= *start)
                        .max_by_key(|at| births[*at])
                        .unwrap_or(0)
                }
                _ => {
                    pool.exclusions.plan_change += 1;
                    continue;
                }
            };
            let plan = plans[plan_at].0;
            pool.increments.push(MeterIncrement {
                account: format!("{agent}:{account}"),
                plan: (!plan.is_empty() && plan != UNMAPPED_PLAN).then(|| plan.to_string()),
                start_ms: start * 1000,
                end_ms: end * 1000,
                movement_pct: (u1 - u0) * 100.0,
                tokens,
            });
        }
    }
    pool
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::{Metric, SeriesKey};

    const T0: i64 = 1_800_000_000;
    const HOUR: i64 = 3_600;

    /// How a synthetic recording departs from a steady one.
    #[derive(Default)]
    struct Shape {
        /// The proxy restarts at the start of this hour: every counter
        /// starts again from 0.
        restart_at_hour: Option<i64>,
        /// The window rolls over at the start of this hour: a new reset
        /// instant a week later, and the utilization starts again from 0.
        rollover_at_hour: Option<i64>,
        /// No sample is recorded after the start of the first hour and before
        /// the start of the second (a scrape gap).
        missing_hours: Option<(i64, i64)>,
    }

    /// A recording of one Claude account's weekly window and its counters,
    /// sampled every 5 minutes for `hours`, with the given per-hour movement
    /// and tokens.
    fn recording(hours: i64, restart_at_hour: Option<i64>) -> Recording {
        shaped_recording(
            hours,
            &Shape {
                restart_at_hour,
                ..Shape::default()
            },
        )
    }

    /// [`recording`], departing from a steady one as `shape` says.
    fn shaped_recording(hours: i64, shape: &Shape) -> Recording {
        let mut recording = Recording::new(300);
        let mut tokens = [0.0_f64; 4];
        for step in 0..=(hours * 12) {
            let at = T0 + step * 300;
            let hour = step / 12;
            let rolled = shape.rollover_at_hour.is_some_and(|rollover| hour >= rollover);
            let reset = (T0 + 7 * 24 * HOUR + if rolled { 7 * 24 * HOUR } else { 0 }) as f64;
            let hours_into_window = match shape.rollover_at_hour {
                Some(rollover) if rolled => hour - rollover,
                _ => hour,
            };
            let utilization = 0.01 * hours_into_window as f64 + 0.0001 * (step % 12) as f64;
            if shape.restart_at_hour.is_some_and(|restart| step == restart * 12) {
                tokens = [0.0; 4];
            }
            let missing =
                shape.missing_hours.is_some_and(|(from, to)| step > from * 12 && step < to * 12);
            if missing {
                // The counters still count while nothing is scraped.
                for (index, count) in tokens.iter_mut().enumerate() {
                    *count += (index as f64 + 1.0) * 10.0;
                }
                continue;
            }
            recording
                .insert(
                    SeriesKey::window(
                        Metric::WindowUtilizationRatio,
                        "acct-1",
                        "claude",
                        "weekly",
                        "",
                    ),
                    at,
                    utilization,
                )
                .unwrap();
            recording
                .insert(
                    SeriesKey::window(
                        Metric::WindowResetTimestampSeconds,
                        "acct-1",
                        "claude",
                        "weekly",
                        "",
                    ),
                    at,
                    reset,
                )
                .unwrap();
            for (index, kind) in TokenKind::ALL.iter().enumerate() {
                recording
                    .insert(
                        SeriesKey::tokens("acct-1", "claude", kind.as_str()),
                        at,
                        tokens[index],
                    )
                    .unwrap();
                tokens[index] += (index as f64 + 1.0) * 10.0;
            }
        }
        recording
    }

    #[test]
    fn hourly_points_make_increments_of_movement_and_counter_increases() {
        let pool = pool_increments(
            &recording(4, None),
            "anthropic",
            "weekly",
            DEFAULT_STRIDE_SECONDS,
        );
        assert_eq!(pool.increments.len(), 4);
        let first = &pool.increments[0];
        assert_eq!(first.account, "claude:acct-1");
        assert_eq!(first.end_ms - first.start_ms, HOUR * 1000);
        assert!(
            (first.movement_pct - 1.0).abs() < 1e-9,
            "{}",
            first.movement_pct
        );
        // Twelve 5-minute steps of 10, 20, 30 and 40 tokens.
        assert_eq!(first.tokens, [120.0, 240.0, 360.0, 480.0]);
        assert_eq!(pool.exclusions, IncrementExclusions::default());
        assert!(
            pool_increments(&recording(4, None), "openai", "weekly", HOUR)
                .increments
                .is_empty()
        );
    }

    /// An account that changes plan: each increment carries the plan whose
    /// counters moved in it, an idle one the plan of the newest series; the
    /// increment in which both plans' counters moved is dropped and counted,
    /// a series is 0 before its first sample, and `unmapped` gives no plan.
    #[test]
    fn each_increment_carries_the_plan_its_tokens_were_counted_under() {
        let mut recording = Recording::new(HOUR);
        let max = [0.0, 10.0, 20.0, 30.0, 35.0, 35.0, 35.0];
        let ultra = [
            None,
            None,
            None,
            Some(0.0),
            Some(7.0),
            Some(14.0),
            Some(14.0),
        ];
        for hour in 0..=6_i64 {
            let at = T0 + hour * HOUR;
            let window = |metric| SeriesKey::window(metric, "acct-1", "claude", "weekly", "");
            recording
                .insert(
                    window(Metric::WindowUtilizationRatio),
                    at,
                    0.01 * hour as f64,
                )
                .unwrap();
            recording
                .insert(
                    window(Metric::WindowResetTimestampSeconds),
                    at,
                    (T0 + 7 * 24 * HOUR) as f64,
                )
                .unwrap();
            let max_key = SeriesKey::tokens_on_plan("acct-1", "claude", "claude-max", "input");
            recording.insert(max_key, at, max[hour as usize]).unwrap();
            if let Some(value) = ultra[hour as usize] {
                let key = SeriesKey::tokens_on_plan("acct-1", "claude", "claude-ultra", "input");
                recording.insert(key, at, value).unwrap();
            }
        }
        let pool = pool_increments(&recording, "anthropic", "weekly", HOUR);
        let plans: Vec<(i64, Option<&str>, f64)> = pool
            .increments
            .iter()
            .map(|increment| {
                (
                    (increment.start_ms / 1000 - T0) / HOUR,
                    increment.plan.as_deref(),
                    increment.tokens[TokenKind::Input.index()],
                )
            })
            .collect();
        assert_eq!(
            plans,
            [
                (0, Some("claude-max"), 10.0),
                (1, Some("claude-max"), 10.0),
                (2, Some("claude-max"), 10.0),
                (4, Some("claude-ultra"), 7.0),
                (5, Some("claude-ultra"), 0.0),
            ]
        );
        assert_eq!(pool.exclusions.plan_change, 1, "{:?}", pool.exclusions);

        let mut unmapped = Recording::new(HOUR);
        for hour in 0..=2_i64 {
            let at = T0 + hour * HOUR;
            let window = |metric| SeriesKey::window(metric, "acct-1", "claude", "weekly", "");
            unmapped
                .insert(
                    window(Metric::WindowUtilizationRatio),
                    at,
                    0.01 * hour as f64,
                )
                .unwrap();
            unmapped
                .insert(
                    window(Metric::WindowResetTimestampSeconds),
                    at,
                    (T0 + 7 * 24 * HOUR) as f64,
                )
                .unwrap();
            let key = SeriesKey::tokens_on_plan("acct-1", "claude", UNMAPPED_PLAN, "input");
            unmapped.insert(key, at, 10.0 * hour as f64).unwrap();
        }
        let pool = pool_increments(&unmapped, "anthropic", "weekly", HOUR);
        assert_eq!(pool.increments.len(), 2);
        assert!(pool.increments.iter().all(|increment| increment.plan.is_none()));
    }

    #[test]
    fn a_counter_that_falls_drops_its_increment() {
        let pool = pool_increments(&recording(4, Some(2)), "anthropic", "weekly", HOUR);
        assert_eq!(pool.exclusions.counter_reset, 1);
        assert_eq!(pool.increments.len(), 3);
    }

    /// The span over which the window rolled over (a new reset, the
    /// utilization starting again) is no increment: its movement is not the
    /// served tokens'. The hours on either side are.
    #[test]
    fn an_increment_across_a_rollover_is_dropped() {
        let shape = Shape {
            rollover_at_hour: Some(3),
            ..Shape::default()
        };
        let pool = pool_increments(&shaped_recording(6, &shape), "anthropic", "weekly", HOUR);
        assert_eq!(pool.exclusions.reset, 1, "{:?}", pool.exclusions);
        assert_eq!(pool.increments.len(), 5);
        assert!(
            pool.increments
                .iter()
                .all(|increment| (increment.movement_pct - 1.0).abs() < 1e-9),
            "{:?}",
            pool.increments
        );
    }

    /// Two points further apart than [`MAX_GAP_STRIDES`] strides (a scrape
    /// gap) form no increment, even though the counters kept counting.
    #[test]
    fn points_across_a_gap_form_no_increment() {
        let shape = Shape {
            missing_hours: Some((2, 8)),
            ..Shape::default()
        };
        let pool = pool_increments(&shaped_recording(10, &shape), "anthropic", "weekly", HOUR);
        assert_eq!(pool.exclusions.gap, 1, "{:?}", pool.exclusions);
        // 0-1, 1-2, 8-9 and 9-10.
        assert_eq!(pool.increments.len(), 4);
        assert!(
            pool.increments
                .iter()
                .all(|increment| increment.end_ms - increment.start_ms == HOUR * 1000)
        );
    }

    #[test]
    fn an_account_without_counters_has_no_increments_and_is_counted() {
        let mut recording = recording(2, None);
        recording
            .insert(
                SeriesKey::window(
                    Metric::WindowUtilizationRatio,
                    "acct-2",
                    "claude",
                    "weekly",
                    "",
                ),
                T0,
                0.1,
            )
            .unwrap();
        let pool = pool_increments(&recording, "anthropic", "weekly", HOUR);
        assert_eq!(pool.exclusions.accounts_without_tokens, 1);
        assert_eq!(
            pools(&recording),
            BTreeSet::from([("anthropic", "weekly".to_string())])
        );
    }

    #[test]
    fn the_fixture_line_of_a_counter_carries_its_direction() {
        let text = format!(
            "{}\n{}\n",
            r#"{"kind":"header","format":"ah-ews-recorded-series","version":1,"step_seconds":300}"#,
            r#"{"kind":"series","metric":"account_tokens_total","account":"acct-1","agent":"claude","direction":"cache_read","runs":[[1800000000,2,5]]}"#
        );
        let recording = Recording::from_reader(text.as_bytes()).expect("reads");
        let samples =
            recording.samples(&SeriesKey::tokens("acct-1", "claude", "cache_read")).unwrap();
        assert_eq!(samples.len(), 2);
        let missing = text.replace(r#","direction":"cache_read""#, "");
        assert!(Recording::from_reader(missing.as_bytes()).is_err());
        // The plan label is the counter's only, and read when present.
        let planned = text.replace(
            r#""direction":"cache_read""#,
            r#""direction":"cache_read","plan":"claude-max""#,
        );
        let recording = Recording::from_reader(planned.as_bytes()).expect("reads");
        let key = SeriesKey::tokens_on_plan("acct-1", "claude", "claude-max", "cache_read");
        assert_eq!(recording.samples(&key).map(BTreeMap::len), Some(2));
        let window_with_plan = format!(
            "{}\n{}\n",
            r#"{"kind":"header","format":"ah-ews-recorded-series","version":1,"step_seconds":300}"#,
            r#"{"kind":"series","metric":"window_utilization_ratio","account":"acct-1","agent":"claude","window":"weekly","scope":"","plan":"claude-max","runs":[[1800000000,1,0.5]]}"#
        );
        assert!(Recording::from_reader(window_with_plan.as_bytes()).is_err());
    }
}
