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
        acting_lifetime: DEFAULT_ACTING_LIFETIME,
        decision_p90: Duration::ZERO,
    }
}

/// The acting point with no estimate: the 1-hour `manager.acting-lifetime`
/// minus its 6-minute fire margin.
const ACTING: u64 = 54 * MIN;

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
    let fired_at = timer.elapsed_at(planned.evaluation.at_ms);
    timer.finished(fired_at, planned, false);
    timer.plan(&schedule(), deadline);
}

#[test]
fn test_first_evaluation_per_timing_mode() {
    let cache = deadline(5 * MIN, DeadlineConfidence::Exact);
    // The fire margin of a 5-minute cache is 60 s (its 10% is 30 s), so its
    // acting point is 4 minutes after entry on the elapsed schedule too.
    let fire = (4 * MIN, EvaluationReason::CacheDeadline);
    let elapsed = (4 * MIN, EvaluationReason::Elapsed);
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
    // Under earliest the elapsed schedule wins when it comes first: a 1-hour
    // cache renewed an hour after the item entered expires 2 h after entry
    // (fire at 1 h 54), and its acting point is 54 min.
    let renewed = CacheDeadline {
        deadline_ms: ENTERED + 2 * HOUR,
        lifetime: Duration::from_secs(60 * 60),
        ..cache
    };
    let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::Earliest);
    timer.plan(&schedule(), Some(renewed));
    assert_eq!(at(&timer), Some((ACTING, EvaluationReason::Elapsed)));
}

/// The acting point (operator decisions of 2026-11-10 and 2026-11-11): the
/// session's cache lifetime minus the fire margin, from the entry. Without an
/// estimate it is `manager.acting-lifetime`'s (1 h): 54 minutes, about 50
/// with a 4-minute decision p90; with one it is the estimate's lifetime,
/// capped at `manager.acting-lifetime`; and it does not wait for the autonomy
/// curve.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[test]
fn test_the_first_evaluation_is_the_acting_point() {
    let first = |schedule: &Schedule, deadline: Option<CacheDeadline>| {
        let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::Elapsed);
        timer.plan(schedule, deadline);
        at(&timer)
    };
    assert_eq!(
        first(&schedule(), None),
        Some((ACTING, EvaluationReason::Elapsed))
    );
    let slow = Schedule {
        decision_p90: Duration::from_secs(4 * 60),
        ..schedule()
    };
    assert_eq!(
        first(&slow, None),
        Some((50 * MIN, EvaluationReason::Elapsed))
    );
    // A 5-minute API cache: 5 min minus max(60 s, 30 s).
    assert_eq!(
        first(
            &schedule(),
            Some(deadline(5 * MIN, DeadlineConfidence::Exact))
        ),
        Some((4 * MIN, EvaluationReason::Elapsed))
    );
    // A configured acting lifetime, and a curve that acts at once: the
    // acting point is the lifetime's either way.
    let configured = Schedule {
        acting_lifetime: Duration::from_secs(2 * 60 * 60),
        curve: AutonomyCurve::flat(0.9),
        ..schedule()
    };
    assert_eq!(
        first(&configured, None),
        Some((2 * HOUR - 12 * MIN, EvaluationReason::Elapsed))
    );
}

/// The host's `manager.acting-lifetime` and `manager.acting-bias`
/// (`specs/Configuration.md` → `[manager]` Section) replace the installed
/// setup's defaults when the scheduler starts, and a key left unset keeps
/// the setup's own value. The schedule the scheduler then plans with acts
/// at the configured lifetime's acting point; a lifetime shorter than the
/// one-minute fire margin acts as the item enters.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[test]
fn test_the_configured_schedule_replaces_the_setups_defaults() {
    let setup = ManagerEvaluationSetup::new(Arc::new(
        ah_manager_agent::decision::ScriptedManagerLlm::new(),
    ));
    assert!(ManagerScheduleSettings::default().is_empty());
    let unset = ManagerScheduleSettings::default().apply(setup.clone());
    assert_eq!(unset.acting_lifetime, DEFAULT_ACTING_LIFETIME);
    assert_eq!(unset.acting_bias, DEFAULT_ACTING_BIAS);

    let lifetime_only = ManagerScheduleSettings {
        acting_lifetime: Some(Duration::from_secs(10 * 60)),
        acting_bias: None,
    };
    assert!(!lifetime_only.is_empty());
    let configured = lifetime_only.apply(setup.clone());
    assert_eq!(configured.acting_lifetime, Duration::from_secs(10 * 60));
    assert_eq!(configured.acting_bias, DEFAULT_ACTING_BIAS, "unset: kept");
    // What the scheduler plans with ([`run`]'s `Schedule`): the configured
    // lifetime's acting point, 10 min minus the 1-minute margin.
    let planned = |setup: &ManagerEvaluationSetup| {
        let schedule = Schedule {
            curve: setup.curve,
            acting_bias: setup.acting_bias,
            acting_lifetime: setup.acting_lifetime,
            decision_p90: Duration::ZERO,
        };
        let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::Earliest);
        timer.plan(&schedule, None);
        at(&timer)
    };
    assert_eq!(
        planned(&configured),
        Some((9 * MIN, EvaluationReason::Elapsed))
    );

    let both = ManagerScheduleSettings {
        acting_lifetime: Some(Duration::from_secs(30)),
        acting_bias: Some(0.8),
    }
    .apply(setup);
    assert_eq!(both.acting_lifetime, Duration::from_secs(30));
    assert_eq!(both.acting_bias, 0.8);
    assert_eq!(
        planned(&both),
        Some((0, EvaluationReason::Elapsed)),
        "a lifetime below the margin acts as the item enters"
    );
}

/// The acting point's lifetime is capped at `manager.acting-lifetime`
/// (operator decision, 2026-11-11): an estimate longer than it acts as the
/// cap would, a shorter one keeps its own lifetime. A cache deadline
/// evaluation keeps the estimate's own fire margin, but under every timing
/// mode it comes first only when it is no later than the acting point
/// (operator decision, 2026-11-12).
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[test]
fn test_the_acting_point_caps_the_estimate_at_the_acting_lifetime() {
    let first = |deadline: Option<CacheDeadline>| {
        let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::Elapsed);
        timer.plan(&schedule(), deadline);
        at(&timer)
    };
    let long = |hours: u64| CacheDeadline {
        lifetime: Duration::from_secs(hours * 60 * 60),
        deadline_ms: ENTERED + hours * HOUR,
        ..deadline(5 * MIN, DeadlineConfidence::Exact)
    };
    // A 2-hour estimate acts at the 1-hour cap's 54 minutes, not at 108.
    assert_eq!(
        first(Some(long(2))),
        Some((ACTING, EvaluationReason::Elapsed))
    );
    // An estimate equal to the cap is unchanged.
    assert_eq!(
        first(Some(long(1))),
        Some((ACTING, EvaluationReason::Elapsed))
    );
    // A shorter estimate is not raised to the cap.
    assert_eq!(
        first(Some(deadline(5 * MIN, DeadlineConfidence::Exact))),
        Some((4 * MIN, EvaluationReason::Elapsed))
    );
    // The cap holds under cache-deadline too (operator decision,
    // 2026-11-12): a 2-hour cache's deadline comes after the acting point,
    // so the item is first evaluated at the acting point, as under elapsed.
    let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::CacheDeadline);
    timer.plan(&schedule(), Some(long(2)));
    assert_eq!(at(&timer), Some((ACTING, EvaluationReason::Elapsed)));
    // The later deadline is still evaluated if the item still waits, planned
    // on its own lifetime: 2 h minus max(60 s, 12 min), not minus the cap's
    // 6 min.
    defer(&mut timer, Some(long(2)));
    assert_eq!(
        at(&timer),
        Some((2 * HOUR - 12 * MIN, EvaluationReason::CacheDeadline))
    );
    // Under earliest the capped acting point comes first.
    let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::Earliest);
    timer.plan(&schedule(), Some(long(2)));
    assert_eq!(at(&timer), Some((ACTING, EvaluationReason::Elapsed)));
}

#[test]
fn test_acting_bias_the_curve_never_reaches_plans_no_elapsed_evaluation() {
    let unreachable = Schedule {
        acting_bias: 0.95,
        ..schedule()
    };
    // The acting point is planned, and once it deferred nothing more is on
    // the elapsed schedule.
    let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::Elapsed);
    timer.plan(&unreachable, None);
    assert_eq!(at(&timer), Some((ACTING, EvaluationReason::Elapsed)));
    let planned = timer.planned().expect("planned");
    timer.start();
    timer.finished(timer.elapsed_at(planned.evaluation.at_ms), planned, false);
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
    // Elapsed: the acting point at 54 min, then the acting bias at 2 h, then
    // where the ramp ends, then never.
    let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::Elapsed);
    timer.plan(&schedule(), None);
    assert_eq!(at(&timer), Some((ACTING, EvaluationReason::Elapsed)));
    defer(&mut timer, None);
    assert_eq!(at(&timer), Some((2 * HOUR, EvaluationReason::Elapsed)));
    defer(&mut timer, None);
    assert_eq!(at(&timer), Some((3 * HOUR, EvaluationReason::Elapsed)));
    defer(&mut timer, None);
    assert_eq!(
        at(&timer),
        None,
        "past the plateau only a new estimate plans it"
    );

    // Cache-deadline: a deferred deadline evaluation moves to the elapsed
    // schedule at the acting bias (2 h), not to the end of the defer window
    // at 1 h, where the bias is still the one it deferred at; and the same
    // deadline is not evaluated again, however often the item is re-planned.
    let cache = deadline(5 * MIN, DeadlineConfidence::Exact);
    let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::CacheDeadline);
    timer.plan(&schedule(), Some(cache));
    defer(&mut timer, Some(cache));
    assert_eq!(at(&timer), Some((2 * HOUR, EvaluationReason::Elapsed)));
    timer.plan(&schedule(), Some(cache));
    assert_eq!(at(&timer), Some((2 * HOUR, EvaluationReason::Elapsed)));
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
        Some((ACTING + 10 * MIN, EvaluationReason::Elapsed)),
        "resumes with the time already elapsed"
    );
    assert!(!timer.due(ENTERED + ACTING));
    assert!(timer.due(ENTERED + ACTING + 10 * MIN));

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
    timer.finished(timer.elapsed_at(planned.evaluation.at_ms), planned, true);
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

#[test]
fn test_a_hold_after_a_deferred_evaluation_does_not_bring_it_back() {
    // Deferred at the acting point and at the acting bias (2 h), then held
    // for half an hour: the schedule's wall times move on by the hold, and
    // the acting-bias point, now at 2 h 30 on the wall, was already
    // evaluated. The next point is where the ramp ends, 3 h into the
    // schedule (3 h 30 on the wall).
    let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::Elapsed);
    timer.plan(&schedule(), None);
    defer(&mut timer, None);
    defer(&mut timer, None);
    assert_eq!(at(&timer), Some((3 * HOUR, EvaluationReason::Elapsed)));
    timer.hold(ENTERED + 2 * HOUR + 10 * MIN);
    timer.release(ENTERED + 2 * HOUR + 40 * MIN);
    timer.plan(&schedule(), None);
    assert_eq!(
        at(&timer),
        Some((3 * HOUR + 30 * MIN, EvaluationReason::Elapsed)),
        "the acting-bias point is not evaluated a second time"
    );
}

/// The runner's path ([`Tracked`]): a re-plan that is not a new planning (a
/// release from a hold) keeps the deadline judged when the item was planned,
/// although the estimate now reads `expiring` inside its reach margin.
#[test]
fn test_a_replan_inside_the_reach_margin_keeps_the_judged_deadline() {
    let selector = SelectorConfig::default();
    let anchor = chrono::DateTime::from_timestamp_millis(ENTERED as i64).expect("time");
    let warmth = |state: WarmthState| CacheWarmth {
        state,
        deadline: Some(anchor + chrono::Duration::minutes(5)),
        confidence: WarmthConfidence::Exact,
        surface: None,
        ttl_secs: Some(300),
        anchor: Some(anchor),
        prefix_tokens: Some(150_000),
        stake: Some(ah_llm_cost::Stake::TokenEquivalents(300_000)),
        source: None,
    };
    let item = |state: WarmthState| WaitingItem {
        id: format!("s-1@{ENTERED}"),
        session_id: Some("s-1".into()),
        task_id: None,
        kind: InboxItemKind::EndedTurn,
        entered_at: anchor,
        question: None,
        request_id: None,
        status: Some(ah_rest_api_contract::SessionStatus::Running),
        warmth: Some(warmth(state)),
        manager_role: None,
        server: None,
        manager: None,
    };
    let mut entry = Tracked::new(
        item(WarmthState::Warm),
        AutoAnswerTiming::CacheDeadline,
        None,
        &schedule(),
        &selector,
    );
    let planned_at = Some((4 * MIN, EvaluationReason::CacheDeadline));
    assert_eq!(at(&entry.timer), planned_at);

    // Held from 1 min; the estimate moves into its reach margin (a timed
    // move: no new planning) and the deadline passes during the hold.
    entry.timer.hold(ENTERED + MIN);
    entry.observe(item(WarmthState::Expiring), &schedule(), &selector);
    entry.timer.release(ENTERED + 4 * MIN + 30_000);
    entry.replan(&schedule());
    assert_eq!(
        at(&entry.timer),
        planned_at,
        "the deadline fires on release"
    );
    assert!(entry.timer.due(ENTERED + 4 * MIN + 30_000));

    // A cache gone cold is a new basis: judged again, its deadline no
    // longer applies, and the elapsed schedule's acting point remains (the
    // estimate's 5-minute lifetime, moved on by the 3.5-minute hold).
    entry.observe(item(WarmthState::Cold), &schedule(), &selector);
    assert_eq!(
        at(&entry.timer),
        Some((7 * MIN + 30_000, EvaluationReason::Elapsed))
    );
}

#[test]
fn test_an_evaluation_that_did_not_decide_keeps_its_point() {
    // The Manager failed at the acting point: the point is not used up. The
    // same evaluation is retried, not before the retry time, so a failure
    // that repeats does not refire at once.
    let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::Elapsed);
    let planned = timer.plan(&schedule(), None).expect("planned");
    timer.start();
    let retry_at = ENTERED + ACTING + millis(EVALUATION_RETRY);
    timer.interrupted(planned, retry_at);
    assert_eq!(
        at(&timer),
        Some((ACTING + millis(EVALUATION_RETRY), EvaluationReason::Elapsed))
    );
    assert!(!timer.due(retry_at - 1));
    assert!(timer.due(retry_at));
    // When it is decided and deferred, the point is used up as usual.
    defer(&mut timer, None);
    assert_eq!(at(&timer), Some((2 * HOUR, EvaluationReason::Elapsed)));
}

/// A timer's record taken up by the timer of the same item after a restart
/// (`specs/Manager-Agent.md` § The evaluation scheduler, "Across a
/// restart"): a point evaluated before is not planned again; a hold under
/// way at the restart still holds, and when it is released the time held,
/// before the restart and after it, does not count on the elapsed schedule;
/// and a delivered item plans nothing.
#[test]
fn test_a_resumed_timer_keeps_what_it_evaluated_and_how_long_it_was_held() {
    let mut before = ItemTimer::new(ENTERED, AutoAnswerTiming::Elapsed);
    before.plan(&schedule(), None);
    defer(&mut before, None);
    let after_deferral = at(&before);
    // The operator looks at the item from 2 h to 2 h 10 min; the server
    // restarts at 2 h 5 min, with the hold under way.
    before.hold(ENTERED + 2 * HOUR);
    let record = before.record();

    let mut after = ItemTimer::new(ENTERED, AutoAnswerTiming::Elapsed);
    after.resume(record);
    after.plan(&schedule(), None);
    assert!(after.is_held(), "the hold under way is still a hold");
    assert_eq!(
        at(&after),
        after_deferral,
        "the deferred point is not planned again"
    );
    after.release(ENTERED + 2 * HOUR + 10 * MIN);
    assert_eq!(
        after.elapsed_at(ENTERED + 3 * HOUR),
        Duration::from_millis(3 * HOUR - 10 * MIN),
        "the 10 minutes held do not count"
    );

    let mut delivered = ItemTimer::new(ENTERED, AutoAnswerTiming::Elapsed);
    delivered.plan(&schedule(), None);
    let planned = delivered.planned().expect("planned");
    delivered.start();
    delivered.finished(
        delivered.elapsed_at(planned.evaluation.at_ms),
        planned,
        true,
    );
    let mut resumed = ItemTimer::new(ENTERED, AutoAnswerTiming::Elapsed);
    resumed.resume(delivered.record());
    assert_eq!(
        resumed.plan(&schedule(), None),
        None,
        "a delivered item plans nothing"
    );
}

/// The scheduler claims under a key that names its server
/// (`specs/Manager-Agent.md` § The evaluation scheduler, "The claimant names
/// its server"): on the wire `evaluation-scheduler:<server>`, which reads back
/// as the same key, and two servers' keys differ, even two servers started
/// on one host (a hub and a daemon). A Manager session's hold, whose
/// claimant is the session's own id, keeps working beside it: the session
/// holds its items against the scheduler, and may claim them itself.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[test]
fn the_scheduler_claimant_names_its_server_and_a_session_hold_still_works() {
    let claimant = SchedulerClaimant::for_server("01JSERVERINSTANCE");
    assert_eq!(claimant.wire(), "evaluation-scheduler:01JSERVERINSTANCE");
    assert_eq!(claimant.to_string(), claimant.wire());
    assert_eq!(claimant.server(), "01JSERVERINSTANCE");
    assert_eq!(
        SchedulerClaimant::parse("evaluation-scheduler:01JSERVERINSTANCE"),
        Some(claimant.clone())
    );
    assert_eq!(SchedulerClaimant::parse("evaluation-scheduler"), None);
    assert_eq!(SchedulerClaimant::parse("evaluation-scheduler:"), None);
    assert_eq!(SchedulerClaimant::parse("campaign-manager"), None);
    let hub = SchedulerClaimant::for_this_server();
    let daemon = SchedulerClaimant::for_this_server();
    assert_ne!(
        hub.wire(),
        daemon.wire(),
        "two servers on one host claim under different keys"
    );
    assert_eq!(SchedulerClaimant::parse(&hub.wire()), Some(hub.clone()));

    let claims = crate::inbox_claims::InboxClaims::default();
    const NOW: u64 = ENTERED;
    let item = format!("spawned@{NOW}");
    claims
        .hold_session("spawned", "spawned", NOW)
        .expect("the session holds itself");
    let refused = claims.claim(&item, &hub.wire(), NOW + 1).expect_err("held by the session");
    assert_eq!(refused.claimant, "spawned");
    assert!(
        claims.claim(&item, "spawned", NOW + 1).is_ok(),
        "the session may claim its item"
    );
    assert!(claims.release(&item, "spawned"));
    assert!(claims.release_session("spawned", "spawned"));
    assert!(
        claims.claim(&item, &hub.wire(), NOW + 2).is_ok(),
        "released, the scheduler may claim it"
    );
    assert!(
        claims.claim(&item, &daemon.wire(), NOW + 3).is_err(),
        "and the other server may not"
    );
}

/// FM-AREQ55: what each decision the scheduler carries out records on the
/// item. A delivered answer or product decision is `answered`; a reframe is
/// `reframed`, naming the reframed request the server found over the one
/// the Manager named, and the Manager's only when the server found none; a
/// pass-on is `passed_on`. A `continue`, with or without an async question,
/// records nothing.
///
/// @tag unit
/// @spec specs/Manager-Agent.md#a-sub-agents-question-answer-reframe-or-pass-on-fm-areq55
#[test]
fn each_decision_records_its_disposition_on_the_item() {
    use ah_manager_agent::decision::ManagerAction;
    use ah_rest_api_contract::{InboxManagerDisposition, ManagerDispositionKind};
    let at = chrono::DateTime::from_timestamp_millis(ENTERED as i64).expect("time");
    let parse = |json: &str| ManagerAction::parse(json).expect("parse");
    let expected = |kind, reason: &str, reframed: Option<&str>| InboxManagerDisposition {
        kind,
        at,
        fork_session_id: "mgr-fork-1".to_string(),
        reason: reason.to_string(),
        spec_refs: vec!["specs/Build.md#cache".to_string()],
        sources: vec!["https://example.com/caching".to_string()],
        reframed_request_id: reframed.map(str::to_string),
    };
    let audit = r#""spec_refs":["specs/Build.md#cache"],"sources":["https://example.com/caching"]"#;

    for steer in [
        r#"{"action":"continue","message":"go on"}"#,
        r#"{"action":"continue_while_asking_async","message":"go on","feedback_question":"DB?"}"#,
    ] {
        assert_eq!(
            disposition_for(&parse(steer), at, "mgr-fork-1", Some("88")),
            None,
            "{steer}"
        );
    }
    assert_eq!(
        disposition_for(
            &parse(&format!(
                r#"{{"action":"answer_blocking_question","answer":"Yes.","rationale":"Settled by the spec.",{audit}}}"#
            )),
            at,
            "mgr-fork-1",
            None,
        ),
        Some(expected(
            ManagerDispositionKind::Answered,
            "Settled by the spec.",
            None
        ))
    );
    assert_eq!(
        disposition_for(
            &parse(&format!(
                r#"{{"action":"make_product_decision","decision":"Adopt B.","reason":"B is in the AREQs.",{audit}}}"#
            )),
            at,
            "mgr-fork-1",
            None,
        ),
        Some(expected(
            ManagerDispositionKind::Answered,
            "B is in the AREQs.",
            None
        ))
    );
    let reframe = parse(&format!(
        r#"{{"action":"reframe","reason":"The specs leave the policy open.","reframed_request_id":"7",{audit}}}"#
    ));
    assert_eq!(
        disposition_for(&reframe, at, "mgr-fork-1", Some("88")),
        Some(expected(
            ManagerDispositionKind::Reframed,
            "The specs leave the policy open.",
            Some("88")
        )),
        "the request the server found wins over the Manager's"
    );
    assert_eq!(
        disposition_for(&reframe, at, "mgr-fork-1", None),
        Some(expected(
            ManagerDispositionKind::Reframed,
            "The specs leave the policy open.",
            Some("7")
        )),
        "the Manager's request when the server found none"
    );
    assert_eq!(
        disposition_for(
            &parse(&format!(
                r#"{{"action":"pass_on","reason":"The developer's call.",{audit}}}"#
            )),
            at,
            "mgr-fork-1",
            Some("88"),
        ),
        Some(expected(
            ManagerDispositionKind::PassedOn,
            "The developer's call.",
            None
        )),
        "only a reframe names a reframed request"
    );
}

/// A reframe or a pass-on ends the scheduler's work on the wait as a
/// delivery does: nothing is planned again, and the disposition is kept in
/// the item's record, so a restarted scheduler neither decides the item
/// again nor loses what the Manager did with it.
///
/// @tag unit
/// @spec specs/Manager-Agent.md#a-sub-agents-question-answer-reframe-or-pass-on-fm-areq55
#[test]
fn a_disposed_item_plans_nothing_and_keeps_its_disposition_across_a_restart() {
    use ah_rest_api_contract::{InboxManagerDisposition, ManagerDispositionKind};
    let disposition = InboxManagerDisposition {
        kind: ManagerDispositionKind::PassedOn,
        at: chrono::DateTime::from_timestamp_millis((ENTERED + ACTING) as i64).expect("time"),
        fork_session_id: "mgr-fork-1".to_string(),
        reason: "The developer's call.".to_string(),
        spec_refs: Vec::new(),
        sources: Vec::new(),
        reframed_request_id: None,
    };
    let mut timer = ItemTimer::new(ENTERED, AutoAnswerTiming::Elapsed);
    let planned = timer.plan(&schedule(), None).expect("planned");
    timer.start();
    timer.disposed(
        timer.elapsed_at(planned.evaluation.at_ms),
        planned,
        disposition.clone(),
    );
    assert_eq!(
        timer.plan(&schedule(), None),
        None,
        "nothing more is planned"
    );
    assert_eq!(timer.disposition(), Some(&disposition));

    let record = timer.record();
    assert_eq!(record.disposition.as_ref(), Some(&disposition));
    let mut restarted = ItemTimer::new(ENTERED, AutoAnswerTiming::Elapsed);
    restarted.resume(record);
    assert_eq!(restarted.plan(&schedule(), None), None);
    assert_eq!(restarted.disposition(), Some(&disposition));
}
