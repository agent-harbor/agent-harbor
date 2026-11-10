// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the evaluation scheduler's timer rules
//! (`specs/Manager-Agent.md` § The evaluation scheduler). Pure: every time is
//! given, nothing reads a clock, and nothing is mocked.
//!
//! @tag inbox-prioritization
//! @spec specs/Manager-Agent.md#the-evaluation-scheduler

use super::*;

const MIN: u64 = 60_000;
const HOUR: u64 = 60 * MIN;
/// The item's entry, in Unix milliseconds.
const ENTERED: u64 = 1_800_000_000_000;

fn schedule() -> Schedule {
    Schedule {
        curve: AutonomyCurve::default_curve(),
        acting_bias: DEFAULT_ACTING_BIAS,
        decision_p90: Duration::ZERO,
    }
}

/// A warm 5-minute cache that expires `after_ms` after the entry, with a
/// qualifying stake and `confidence`.
fn deadline(after_ms: u64, confidence: DeadlineConfidence) -> CacheDeadline {
    CacheDeadline {
        deadline_ms: ENTERED + after_ms,
        lifetime: Duration::from_secs(300),
        confidence,
        warm: true,
        stake_qualifies: true,
    }
}

fn at(timer: &ItemTimer) -> Option<(u64, EvaluationReason)> {
    timer.planned().map(|planned| {
        (
            planned.evaluation.at_ms - ENTERED,
            planned.evaluation.reason,
        )
    })
}

/// Fire the planned evaluation at its time, as deferred, and re-plan.
fn defer(timer: &mut ItemTimer, deadline: Option<CacheDeadline>) {
    let planned = timer.planned().expect("an evaluation is planned");
    timer.start();
    timer.finished(planned.evaluation.at_ms, planned, false);
    timer.plan(&schedule(), deadline);
}

#[test]
fn test_first_evaluation_per_timing_mode() {
    let cache = deadline(5 * MIN, DeadlineConfidence::Exact);
    // The fire margin of a 5-minute cache is 60 s (its 10% is 30 s).
    let fire = (4 * MIN, EvaluationReason::CacheDeadline);
    let elapsed = (2 * HOUR, EvaluationReason::Elapsed);
    for (mode, expected) in [
        (AutoAnswerTiming::Elapsed, elapsed),
        (AutoAnswerTiming::CacheDeadline, fire),
        (AutoAnswerTiming::Earliest, fire),
    ] {
        let mut timer = ItemTimer::new(ENTERED, mode);
        timer.plan(&schedule(), Some(cache));
        assert_eq!(at(&timer), Some(expected), "{mode:?}");
    }
    // A deadline that does not apply (expiring, learned, a small stake)
    // leaves every mode on the elapsed schedule.
    for cache in [
        CacheDeadline {
            warm: false,
            ..cache
        },
        deadline(5 * MIN, DeadlineConfidence::Learned),
        CacheDeadline {
            stake_qualifies: false,
            ..cache
        },
    ] {
        for mode in [AutoAnswerTiming::CacheDeadline, AutoAnswerTiming::Earliest] {
            let mut timer = ItemTimer::new(ENTERED, mode);
            timer.plan(&schedule(), Some(cache));
            assert_eq!(at(&timer), Some(elapsed), "{mode:?} with {cache:?}");
        }
    }
    // Under earliest the elapsed schedule wins when it comes first.
    let curve = AutonomyCurve::flat(0.9);
    let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::Earliest);
    timer.plan(
        &Schedule {
            curve,
            ..schedule()
        },
        Some(cache),
    );
    assert_eq!(at(&timer), Some((0, EvaluationReason::Elapsed)));
}

#[test]
fn test_acting_bias_the_curve_never_reaches_plans_no_elapsed_evaluation() {
    let unreachable = Schedule {
        acting_bias: 0.95,
        ..schedule()
    };
    let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::Elapsed);
    assert_eq!(timer.plan(&unreachable, None), None);
    // The deadline still schedules one under cache-deadline.
    let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::CacheDeadline);
    timer.plan(
        &unreachable,
        Some(deadline(5 * MIN, DeadlineConfidence::Estimated)),
    );
    assert_eq!(at(&timer), Some((4 * MIN, EvaluationReason::CacheDeadline)));
}

#[test]
fn test_an_evaluation_that_defers_replans_on_the_elapsed_schedule() {
    // Elapsed: the acting bias at 2 h, then where the ramp ends, then never.
    let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::Elapsed);
    timer.plan(&schedule(), None);
    defer(&mut timer, None);
    assert_eq!(at(&timer), Some((3 * HOUR, EvaluationReason::Elapsed)));
    defer(&mut timer, None);
    assert_eq!(
        at(&timer),
        None,
        "past the plateau only a new estimate plans it"
    );

    // Cache-deadline: a deferred deadline evaluation moves to the elapsed
    // schedule (the defer window ends at 1 h) and the same deadline is not
    // evaluated again, however often the item is re-planned.
    let cache = deadline(5 * MIN, DeadlineConfidence::Exact);
    let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::CacheDeadline);
    timer.plan(&schedule(), Some(cache));
    defer(&mut timer, Some(cache));
    assert_eq!(at(&timer), Some((HOUR, EvaluationReason::Elapsed)));
    timer.plan(&schedule(), Some(cache));
    assert_eq!(at(&timer), Some((HOUR, EvaluationReason::Elapsed)));
    // A new deadline (the agent reported a later expiry) is evaluated.
    let later = deadline(30 * MIN, DeadlineConfidence::Exact);
    timer.plan(&schedule(), Some(later));
    assert_eq!(
        at(&timer),
        Some((29 * MIN, EvaluationReason::CacheDeadline))
    );
}

#[test]
fn test_a_hold_pauses_the_elapsed_schedule_and_not_the_deadline() {
    let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::Elapsed);
    timer.plan(&schedule(), None);
    timer.hold(ENTERED + 30 * MIN);
    assert!(!timer.due(ENTERED + 2 * HOUR), "nothing fires while held");
    assert_eq!(
        timer.elapsed_at(ENTERED + 40 * MIN),
        Duration::from_millis(30 * MIN)
    );
    timer.release(ENTERED + 40 * MIN);
    timer.plan(&schedule(), None);
    assert_eq!(
        at(&timer),
        Some((2 * HOUR + 10 * MIN, EvaluationReason::Elapsed)),
        "resumes with the time already elapsed"
    );
    assert!(!timer.due(ENTERED + 2 * HOUR));
    assert!(timer.due(ENTERED + 2 * HOUR + 10 * MIN));

    // A deadline is the cache's: one that passed during a hold fires at
    // release.
    let cache = deadline(5 * MIN, DeadlineConfidence::Exact);
    let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::CacheDeadline);
    timer.plan(&schedule(), Some(cache));
    timer.hold(ENTERED + MIN);
    assert!(!timer.due(ENTERED + 4 * MIN));
    timer.release(ENTERED + 4 * MIN + 30_000);
    timer.plan(&schedule(), Some(cache));
    assert_eq!(at(&timer), Some((4 * MIN, EvaluationReason::CacheDeadline)));
    assert!(timer.due(ENTERED + 4 * MIN + 30_000));
}

#[test]
fn test_a_delivered_evaluation_plans_nothing_more() {
    let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::Elapsed);
    let planned = timer.plan(&schedule(), None).expect("planned");
    timer.start();
    assert!(
        !timer.due(ENTERED + 3 * HOUR),
        "an evaluation in flight is not due again"
    );
    timer.finished(planned.evaluation.at_ms, planned, true);
    assert_eq!(timer.plan(&schedule(), None), None);
}

#[test]
fn test_warmth_is_judged_when_planned_not_when_fired() {
    let selector = SelectorConfig::default();
    let anchor = chrono::DateTime::from_timestamp_millis(ENTERED as i64).expect("time");
    let warmth = |state: WarmthState, deadline_after: i64| CacheWarmth {
        state,
        deadline: Some(anchor + chrono::Duration::milliseconds(deadline_after)),
        confidence: WarmthConfidence::Exact,
        surface: None,
        ttl_secs: Some(300),
        anchor: Some(anchor),
        prefix_tokens: Some(150_000),
        stake: Some(ah_llm_cost::Stake::TokenEquivalents(300_000)),
        source: None,
    };
    let planned = DeadlineBasis::of(&warmth(WarmthState::Warm, 300_000), &selector);
    assert!(planned.is_some());
    // The cache moving into the reach margin is a timed move: no re-plan.
    assert_eq!(
        DeadlineBasis::of(&warmth(WarmthState::Expiring, 300_000), &selector),
        planned
    );
    // A new deadline, or a cache gone cold, re-plans.
    assert_ne!(
        DeadlineBasis::of(&warmth(WarmthState::Warm, 600_000), &selector),
        planned
    );
    assert_ne!(
        DeadlineBasis::of(&warmth(WarmthState::Cold, 300_000), &selector),
        planned
    );
    // What the planning reads: an expiring estimate is not warm.
    let expiring =
        cache_deadline(&warmth(WarmthState::Expiring, 300_000), &selector).expect("deadline");
    assert!(!expiring.warm);
    assert!(
        cache_deadline(&warmth(WarmthState::Warm, 300_000), &selector)
            .expect("deadline")
            .applies()
    );
}
