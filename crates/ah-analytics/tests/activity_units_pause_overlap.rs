// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regressions for three divergences of the analytics derivations from
//! `specs/Session-Analytics.md`:
//!
//! 1. **Units.** Lifecycle producers stamp events in Unix milliseconds, while
//!    recordings made by older builds carry Unix seconds. One second between
//!    two lifecycle events must count as one second of activity in either case
//!    (§ "Average session non-idle (active) time": "Unit. Seconds").
//! 2. **Budget pause.** A session paused by a spend budget is idle from its
//!    `BudgetCircuitBreakerTripped` to the `SessionResumed` that releases it
//!    (§ "Session Activity Model").
//! 3. **Overlapping waits.** A wait category's seconds are the union of its
//!    intervals, so overlapping model requests count their overlap once; the
//!    plain sum of latencies is the separate request-seconds measure
//!    (§ "Agent wait time").
//!
//! Synthetic events only: no clocks, no network.

use std::collections::BTreeMap;

use ah_analytics::activity::Interval;
use ah_analytics::pipeline::ingest_session;
use ah_analytics::processor::{MetricProcessor, SessionContext};
use ah_analytics::store::{AnalyticsStore, Metric, Scope};
use ah_analytics::wait_time::{RequestTiming, request_totals, totals};
use ah_analytics::{reconstruct, session_cost_report};
use ah_llm_cost::PriceTable;
use ah_rest_api_contract::{
    SessionBudgetCircuitBreakerTrippedEvent, SessionBudgetConstraintExpiredEvent,
    SessionBudgetOverrideApprovedEvent, SessionDeliverer, SessionEndOutcome, SessionEvent,
    SessionLlmRequestEvent, TokenUsage, TokenUsageSource,
};

/// A recording timestamp in milliseconds, as current producers stamp it.
const T0_MS: u64 = 1_700_000_000_000;
/// The same instant in whole seconds, as older builds stamped it.
const T0_SECS: u64 = 1_700_000_000;

/// Friday 2026-12-04 09:00:00 UTC, Unix seconds.
const FRI_0900: u64 = 1_796_374_800;
/// Friday 2026-12-04 18:00:00 UTC, Unix seconds.
const FRI_1800: u64 = 1_796_407_200;
/// Monday 2026-12-07 09:00:00 UTC, Unix seconds.
const MON_0900: u64 = 1_796_634_000;
const HOUR: u64 = 3_600;

fn started(ts: u64) -> SessionEvent {
    SessionEvent::session_started(ts)
}
fn awaiting(ts: u64) -> SessionEvent {
    SessionEvent::session_awaiting_input("fr-1", ts)
}
fn resumed(deliverer: SessionDeliverer, ts: u64) -> SessionEvent {
    SessionEvent::session_resumed(deliverer, ts)
}
fn ended(ts: u64) -> SessionEvent {
    SessionEvent::session_ended(SessionEndOutcome::Completed, ts)
}
/// A budget trip at `tripped_at_ms`, stamped in milliseconds like current
/// producers do.
fn budget_tripped(tripped_at_ms: u64) -> SessionEvent {
    SessionEvent::BudgetCircuitBreakerTripped(SessionBudgetCircuitBreakerTrippedEvent::new(
        "campaign",
        "per_campaign",
        "usd",
        10_000_000,
        10_250_000,
        100,
        tripped_at_ms,
    ))
}

/// The approval of the trip `budget_tripped` raised, decided at
/// `timestamp_ms`; its `SessionResumed` (deliverer `human`) follows it.
fn budget_approved(timestamp_ms: u64) -> SessionEvent {
    SessionEvent::BudgetOverrideApproved(SessionBudgetOverrideApprovedEvent {
        override_id: b"ovr-1".to_vec(),
        scope: b"campaign".to_vec(),
        window: b"per_campaign".to_vec(),
        unit: b"usd".to_vec(),
        delta: 5_000_000,
        new_limit: 15_000_000,
        approved_by: b"approver".to_vec(),
        reason: b"weekend run".to_vec(),
        timestamp: timestamp_ms,
    })
}

/// The release of the same trip by its window rolling over, at
/// `timestamp_ms`; its `SessionResumed` (deliverer `system`) follows it.
fn budget_expired(timestamp_ms: u64) -> SessionEvent {
    SessionEvent::BudgetConstraintExpired(SessionBudgetConstraintExpiredEvent {
        scope: b"campaign".to_vec(),
        window: b"per_campaign".to_vec(),
        unit: b"usd".to_vec(),
        timestamp: timestamp_ms,
    })
}

// ---------------------------------------------------------------------------
// 1. Units
// ---------------------------------------------------------------------------

/// The probe from the 2026-10-12 issue record: two lifecycle events one second
/// apart, stamped in milliseconds, are one second of activity (it was 1000).
#[test]
fn millisecond_lifecycle_events_measure_one_second_as_one_second() {
    let activity = reconstruct(&[started(T0_MS), ended(T0_MS + 1_000)]);
    assert_eq!(activity.non_idle_secs(), 1);
    assert_eq!(
        activity.turns,
        vec![Interval {
            start: T0_SECS,
            end: T0_SECS + 1
        }],
        "intervals are in Unix seconds, whatever unit the events carried"
    );
}

/// Control: a recording from an older build, stamped in whole seconds, keeps
/// measuring the same way.
#[test]
fn legacy_second_events_still_measure_seconds() {
    let activity = reconstruct(&[started(T0_SECS), ended(T0_SECS + 1)]);
    assert_eq!(activity.non_idle_secs(), 1);
    assert_eq!(
        activity.turns,
        vec![Interval {
            start: T0_SECS,
            end: T0_SECS + 1
        }]
    );
}

/// A recording that spans an upgrade (its first events in seconds, its later
/// ones in milliseconds) is normalised event by event, so the events still
/// order and pair correctly.
#[test]
fn mixed_unit_recording_is_normalised_per_event() {
    let activity = reconstruct(&[
        started(T0_SECS),
        awaiting((T0_SECS + 10) * 1_000),
        resumed(SessionDeliverer::Human, (T0_SECS + 30) * 1_000),
        ended((T0_SECS + 40) * 1_000),
    ]);
    assert_eq!(
        activity.idle,
        vec![Interval {
            start: T0_SECS + 10,
            end: T0_SECS + 30
        }]
    );
    assert_eq!(activity.idle_secs(), 20);
    assert_eq!(activity.non_idle_secs(), 20);
    assert_eq!(activity.turn_count(), 2);
}

/// The pipeline writes millisecond metrics from millisecond events: a 10 s
/// turn is 10 000 ms of `NonIdleMs`, not 10 000 000, and the per-turn sample
/// is keyed to the turn start in Unix seconds, as `SamplePoint` documents.
#[test]
fn pipeline_writes_correct_metrics_from_millisecond_events() {
    let events = [started(T0_MS), ended(T0_MS + 10_000)];
    let processor = MetricProcessor::with_default_generic_derivations();
    let ctx = SessionContext::new("s-ms");
    let mut store = AnalyticsStore::new();
    ingest_session(&processor, &ctx, &events, &mut store);

    let scope = Scope::Session("s-ms".into());
    assert_eq!(store.counter(&scope, &Metric::NonIdleMs, ""), 10_000);
    let turns: Vec<_> = store
        .samples()
        .filter(|s| s.metric == Metric::TurnMs)
        .map(|s| (s.timestamp, s.value))
        .collect();
    assert_eq!(turns, vec![(T0_SECS, 10_000.0)]);
}

// ---------------------------------------------------------------------------
// 2. Budget pause
// ---------------------------------------------------------------------------

/// The confirmation owed by the 2026-11-30 issue record: a session that trips its
/// budget on Friday 18:00 and is approved on Monday 09:00 spent those 63
/// hours idle, not working.
#[test]
fn budget_pause_from_friday_to_monday_is_idle() {
    let activity = reconstruct(&[
        started(FRI_0900 * 1_000),
        budget_tripped(FRI_1800 * 1_000),
        resumed(SessionDeliverer::Human, MON_0900 * 1_000),
        ended((MON_0900 + HOUR) * 1_000),
    ]);
    assert_eq!(
        activity.idle,
        vec![Interval {
            start: FRI_1800,
            end: MON_0900
        }]
    );
    assert_eq!(activity.idle_secs(), 63 * HOUR);
    assert_eq!(
        activity.turns,
        vec![
            Interval {
                start: FRI_0900,
                end: FRI_1800
            },
            Interval {
                start: MON_0900,
                end: MON_0900 + HOUR
            },
        ],
        "the trip closes the turn; the approval's resume opens the next one"
    );
    assert_eq!(activity.non_idle_secs(), 10 * HOUR);
}

/// A pause released by its window rolling over (the server's
/// `BudgetConstraintExpired`, then `SessionResumed` with deliverer `system`,
/// `specs/Spend-Circuit-Breakers.md`) was idle as well: the session waited
/// the whole time, and a system resume does not make the wait active work as
/// it does for a question the loop driver answers.
#[test]
fn budget_pause_released_by_a_system_resume_is_idle() {
    let activity = reconstruct(&[
        started(FRI_0900 * 1_000),
        budget_tripped(FRI_1800 * 1_000),
        resumed(SessionDeliverer::System, MON_0900 * 1_000),
        ended((MON_0900 + HOUR) * 1_000),
    ]);
    assert_eq!(activity.idle_secs(), 63 * HOUR);
    assert_eq!(activity.non_idle_secs(), 10 * HOUR);
    assert_eq!(activity.turn_count(), 2);
}

/// A cap that trips while the session already waits on a question: the
/// session went idle at the question, and the approval's resume ends both.
#[test]
fn budget_pause_during_a_pending_question_is_idle_from_the_question() {
    let activity = reconstruct(&[
        started(T0_MS),
        awaiting(T0_MS + 10_000),
        budget_tripped(T0_MS + 15_000),
        resumed(SessionDeliverer::Human, T0_MS + 30_000),
        ended(T0_MS + 40_000),
    ]);
    assert_eq!(
        activity.idle,
        vec![Interval {
            start: T0_SECS + 10,
            end: T0_SECS + 30
        }]
    );
    assert_eq!(activity.non_idle_secs(), 20);
    assert_eq!(activity.turn_count(), 2);
}

/// A pause still standing when the session ends was idle up to the end:
/// the spec makes a budget pause idle "however long that takes". The turn
/// closes at the trip.
#[test]
fn budget_pause_never_released_is_idle_until_the_session_ends() {
    let activity = reconstruct(&[
        started(FRI_0900 * 1_000),
        budget_tripped(FRI_1800 * 1_000),
        ended(MON_0900 * 1_000),
    ]);
    assert_eq!(
        activity.idle,
        vec![Interval {
            start: FRI_1800,
            end: MON_0900
        }]
    );
    assert_eq!(
        activity.turns,
        vec![Interval {
            start: FRI_0900,
            end: FRI_1800
        }]
    );
}

/// A question still unanswered when the session ends runs through the same
/// rule: idle from the question to the end.
#[test]
fn question_unanswered_at_the_end_is_idle_until_the_session_ends() {
    let activity = reconstruct(&[
        started(T0_MS),
        awaiting(T0_MS + 10_000),
        ended(T0_MS + 40_000),
    ]);
    assert_eq!(
        activity.idle,
        vec![Interval {
            start: T0_SECS + 10,
            end: T0_SECS + 40
        }]
    );
    assert_eq!(activity.non_idle_secs(), 10);
}

/// A Manager answer to a question while the budget pause stands does not end
/// the pause: only the release (the approval's `BudgetOverrideApproved`, or
/// the window's `BudgetConstraintExpired`) and the resume after it do.
#[test]
fn manager_answer_during_a_budget_pause_does_not_end_it() {
    let activity = reconstruct(&[
        started(FRI_0900 * 1_000),
        budget_tripped(FRI_1800 * 1_000),
        awaiting((FRI_1800 + 60) * 1_000),
        resumed(SessionDeliverer::Manager, (FRI_1800 + 120) * 1_000),
        budget_approved(MON_0900 * 1_000),
        resumed(SessionDeliverer::Human, MON_0900 * 1_000),
        ended((MON_0900 + HOUR) * 1_000),
    ]);
    assert_eq!(
        activity.idle,
        vec![Interval {
            start: FRI_1800,
            end: MON_0900
        }]
    );
    assert_eq!(activity.non_idle_secs(), 10 * HOUR);
    assert_eq!(activity.turn_count(), 2);
}

/// Where the recording carries the release events, a human answering a
/// question during the pause does not end it either: the session is still
/// held until the release.
#[test]
fn human_answer_before_the_release_does_not_end_a_pause() {
    let activity = reconstruct(&[
        started(FRI_0900 * 1_000),
        budget_tripped(FRI_1800 * 1_000),
        awaiting((FRI_1800 + 60) * 1_000),
        resumed(SessionDeliverer::Human, (FRI_1800 + 120) * 1_000),
        budget_expired(MON_0900 * 1_000),
        resumed(SessionDeliverer::System, MON_0900 * 1_000),
        ended((MON_0900 + HOUR) * 1_000),
    ]);
    assert_eq!(
        activity.idle,
        vec![Interval {
            start: FRI_1800,
            end: MON_0900
        }]
    );
    assert_eq!(activity.turn_count(), 2);
}

/// A recording cut off while paused (no `SessionEnded`) closes the open turn
/// at the trip rather than at the last event.
#[test]
fn truncated_recording_while_paused_closes_the_turn_at_the_trip() {
    let activity = reconstruct(&[started(FRI_0900 * 1_000), budget_tripped(FRI_1800 * 1_000)]);
    assert_eq!(
        activity.turns,
        vec![Interval {
            start: FRI_0900,
            end: FRI_1800
        }]
    );
    assert!(activity.idle.is_empty());
}

// ---------------------------------------------------------------------------
// 3. Overlapping waits
// ---------------------------------------------------------------------------

/// A pure model request (no proxy recovery) starting `start_secs` into the
/// session and lasting `latency_secs`.
fn model_request(start_secs: u64, latency_secs: u64) -> RequestTiming {
    RequestTiming {
        request_started_at_ns: (T0_SECS + start_secs) * 1_000_000_000,
        latency_ms: latency_secs * 1_000,
        credential_wait_ms: 0,
        rate_limit_wait_ms: 0,
    }
}

/// The confirmation owed by the 2026-11-30 issue record: two model requests from
/// 0 s to 10 s and from 5 s to 15 s are 15 s of model wait, not 20.
#[test]
fn overlapping_model_requests_count_their_overlap_once() {
    let waits = totals(&[model_request(0, 10), model_request(5, 10)]);
    assert_eq!(waits.model_wait_ms, 15_000);
    assert_eq!(waits.proxy_wait_ms, 0);
}

/// The plain sum of the same two requests is the separate request-seconds
/// measure: 20 s.
#[test]
fn overlapping_model_requests_are_twenty_request_seconds() {
    let requests = request_totals(&[model_request(0, 10), model_request(5, 10)]);
    assert_eq!(requests.model_wait_ms, 20_000);
    assert_eq!(requests.proxy_wait_ms, 0);
}

/// Control: with a single request the union is the request's own latency,
/// and both measures agree.
#[test]
fn single_request_wait_is_its_latency() {
    let one = [model_request(0, 10)];
    assert_eq!(totals(&one).model_wait_ms, 10_000);
    assert_eq!(totals(&one), request_totals(&one));
}

// ---------------------------------------------------------------------------
// 4. Pricing date
// ---------------------------------------------------------------------------

/// Thursday 2026-12-31 12:00:00 UTC, Unix seconds.
const DEC31_NOON: u64 = 1_798_718_400;

/// A table where model `m` costs $1 per million input tokens through
/// 2026-12-31 and $3 afterwards.
fn dated_price_table() -> PriceTable {
    PriceTable::from_toml_str(
        r#"schema_version = 1
version = "t"
currency = "USD"
unit = "per_million_tokens"
[[provider]]
id = "x"
source = "s"
retrieved = "2026-10-12"
verified = "table"
cache_read_multiplier = 0.1
cache_write_multipliers = { "default" = 1.0 }
[[provider.model]]
id = "m"
input = 1.0
output = 0.0
valid_until = "2026-12-31"
[[provider.model]]
id = "m"
input = 3.0
output = 0.0
"#,
    )
    .expect("price table")
}

/// One million uncached input tokens of model `m`, at `timestamp`.
fn priced_request(timestamp: u64) -> SessionEvent {
    SessionEvent::LlmRequest(SessionLlmRequestEvent {
        model: b"m".to_vec(),
        message_count: 1,
        response_summary: Vec::new(),
        has_tool_calls: false,
        usage: Some(
            TokenUsage {
                source: TokenUsageSource::ProviderReported,
                input_tokens: Some(1_000_000),
                output_tokens: Some(0),
                total_tokens: Some(1_000_000),
                ..TokenUsage::default()
            }
            .into(),
        ),
        serving_credential_account: None,
        is_session_tied: true,
        timestamp,
        capture: None,
    })
}

/// A request stamped in milliseconds is priced on its own day, 2026-12-31
/// ($1), not on a day tens of thousands of years later ($3).
#[test]
fn millisecond_llm_request_is_priced_on_its_own_date() {
    let report = session_cost_report(
        &[priced_request(DEC31_NOON * 1_000)],
        &dated_price_table(),
        &BTreeMap::new(),
    );
    let request = &report.requests[0];
    assert_eq!(request.timestamp.timestamp(), DEC31_NOON as i64);
    let usd = request.cost_usd.expect("priced");
    assert!((usd - 1.0).abs() < 1e-9, "priced at {usd}, want 1.0");
}

/// Control: the same request from an older build, stamped in seconds.
#[test]
fn legacy_second_llm_request_is_priced_on_its_own_date() {
    let report = session_cost_report(
        &[priced_request(DEC31_NOON)],
        &dated_price_table(),
        &BTreeMap::new(),
    );
    let usd = report.requests[0].cost_usd.expect("priced");
    assert!((usd - 1.0).abs() < 1e-9, "priced at {usd}, want 1.0");
}
