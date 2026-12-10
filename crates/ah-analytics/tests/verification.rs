// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Analytics **M0** verification suite.
//!
//! These are the seven verification tests enumerated in the M0 section of
//! `milestones/Session-Analytics.milestones.org`. They exercise the crate's
//! public API (the lowest meaningful layer for the pure analytics logic) end to
//! end: the metric store + generic processor, the CPU/IO ratio derivation, the
//! context heatmap bucketing, the Session Activity Model, the activity-average
//! rollups, the human-response-time summary, and the agent-wait-time
//! decomposition. Only synthetic inputs are used — no network, no clocks, no
//! third-party agents — per `docs/contributors/Designing-Automated-Tests.md`
//! (deterministic by default; mock only LLM/network).

use ah_analytics::activity::Interval;
use ah_analytics::cpu_io::{IoBasis, ratio_between};
use ah_analytics::feedback::{FeedbackRecord, FeedbackStatus, summarize};
use ah_analytics::pipeline::ingest_session;
use ah_analytics::processor::{MetricProcessor, SessionContext};
use ah_analytics::rollup::{ProjectMembership, roll_up, roll_up_activity};
use ah_analytics::store::{AnalyticsStore, Metric, SamplePoint, Scope};
use ah_analytics::wait_time::{RequestTiming, decompose, request_totals, totals};
use ah_analytics::{SessionActivity, reconstruct};
use ah_hang_diag::progress::ProgressSample;
use ah_rest_api_contract::{
    SessionDeliverer, SessionEndOutcome, SessionEvent, SessionLlmRequestEvent,
    SessionTurnCompleteEvent, TokenUsage, TokenUsageSource,
};

// ---------------------------------------------------------------------------
// Shared synthetic-event helpers (mock only LLM/network — here, nothing at all).
// ---------------------------------------------------------------------------

fn usage(input: u64, output: u64) -> TokenUsage {
    TokenUsage {
        source: TokenUsageSource::ProviderReported,
        input_tokens: Some(input),
        output_tokens: Some(output),
        total_tokens: Some(input + output),
        ..TokenUsage::default()
    }
}

fn llm_request(model: &str, input: u64, output: u64, ts: u64) -> SessionEvent {
    SessionEvent::LlmRequest(SessionLlmRequestEvent {
        model: model.as_bytes().to_vec(),
        message_count: 2,
        response_summary: b"...".to_vec(),
        has_tool_calls: false,
        usage: Some(usage(input, output).into()),
        serving_credential_account: None,
        is_session_tied: true,
        timestamp: ts,
        capture: None,
    })
}

fn turn_complete(input: u64, output: u64, ts: u64) -> SessionEvent {
    SessionEvent::TurnComplete(SessionTurnCompleteEvent {
        stop_reason: b"end_turn".to_vec(),
        input_tokens: input,
        output_tokens: output,
        timestamp: ts,
    })
}

fn started(ts: u64) -> SessionEvent {
    SessionEvent::session_started(ts)
}
fn awaiting(ts: u64) -> SessionEvent {
    SessionEvent::session_awaiting_input("fr", ts)
}
fn resumed(d: SessionDeliverer, ts: u64) -> SessionEvent {
    SessionEvent::session_resumed(d, ts)
}
fn ended(ts: u64) -> SessionEvent {
    SessionEvent::session_ended(SessionEndOutcome::Completed, ts)
}

// ===========================================================================
// 1. test_metric_rollup_session_to_project_to_global
// ===========================================================================

/// Counters sum and series re-bucket correctly across session, project, and
/// global tiers.
///
/// @tag analytics
/// @spec milestones/Session-Analytics.milestones.org#M0
#[test]
fn test_metric_rollup_session_to_project_to_global() {
    let processor = MetricProcessor::with_default_generic_derivations();
    let mut store = AnalyticsStore::new();

    // s1 & s2 belong to proj-a; s3 belongs to proj-b.
    let ctx_s1 = SessionContext {
        session_id: "s1".into(),
        role: Some("implementation".into()),
        project_id: Some("proj-a".into()),
        context_window_tokens: Some(1000),
    };
    let ctx_s2 = SessionContext {
        session_id: "s2".into(),
        role: Some("research".into()),
        project_id: Some("proj-a".into()),
        context_window_tokens: Some(1000),
    };
    let ctx_s3 = SessionContext {
        session_id: "s3".into(),
        role: Some("reviewer".into()),
        project_id: Some("proj-b".into()),
        context_window_tokens: Some(1000),
    };

    processor.process(
        &ctx_s1,
        &[llm_request("opus", 100, 20, 1), turn_complete(300, 0, 2)],
        &mut store,
    );
    processor.process(
        &ctx_s2,
        &[llm_request("opus", 200, 40, 1), turn_complete(0, 0, 3)],
        &mut store,
    );
    processor.process(
        &ctx_s3,
        &[llm_request("sonnet", 50, 10, 1), turn_complete(0, 0, 4)],
        &mut store,
    );

    let mut membership = ProjectMembership::new();
    membership.insert("s1".into(), Some("proj-a".into()));
    membership.insert("s2".into(), Some("proj-a".into()));
    membership.insert("s3".into(), Some("proj-b".into()));

    let rolled = roll_up(&store, &membership);

    // Counters SUM across the tier. proj-a input tokens = (100+300) + 200 = 600.
    assert_eq!(
        rolled.counter(&Scope::Project("proj-a".into()), &Metric::Tokens, "input"),
        600
    );
    assert_eq!(
        rolled.counter(&Scope::Project("proj-b".into()), &Metric::Tokens, "input"),
        50
    );
    // Global sums every session.
    assert_eq!(
        rolled.counter(&Scope::Global, &Metric::Tokens, "input"),
        650
    );
    // Model request counts also sum: proj-a has 2 opus requests, global has 3.
    assert_eq!(
        rolled.counter(
            &Scope::Project("proj-a".into()),
            &Metric::ModelRequests,
            "model=opus"
        ),
        2
    );
    assert_eq!(
        rolled.counter(&Scope::Global, &Metric::ModelRequests, "model=opus"),
        2
    );
    assert_eq!(
        rolled.counter(&Scope::Global, &Metric::ModelRequests, "model=sonnet"),
        1
    );
    // Session tier preserved verbatim.
    assert_eq!(
        rolled.counter(&Scope::Session("s1".into()), &Metric::Tokens, "input"),
        400
    );

    // Series RE-BUCKET (union): proj-a occupancy samples = union of s1 + s2.
    let proj_a_occupancy = rolled
        .samples()
        .filter(|s| {
            s.scope == Scope::Project("proj-a".into()) && s.metric == Metric::ContextOccupancy
        })
        .count();
    assert_eq!(
        proj_a_occupancy, 2,
        "proj-a occupancy series is the union of s1 + s2"
    );
    let global_occupancy = rolled
        .samples()
        .filter(|s| s.scope == Scope::Global && s.metric == Metric::ContextOccupancy)
        .count();
    assert_eq!(
        global_occupancy, 3,
        "global occupancy series is the union of all sessions"
    );
}

// ===========================================================================
// 2. test_cpu_io_ratio_from_resource_sampler
// ===========================================================================

/// CPU-time vs I/O ratio derived per process from existing samples. When
/// `delayacct` I/O-wait is available the CPU-vs-I/O-wait-seconds ratio is
/// verified; otherwise the deliverable's always-shippable CPU-vs-I/O-bytes
/// fallback is verified. Both paths are exercised deterministically from
/// synthetic `ProgressSample`s (the anti-halting sampler's output type).
///
/// @tag analytics
/// @spec milestones/Session-Analytics.milestones.org#M0
#[test]
fn test_cpu_io_ratio_from_resource_sampler() {
    // Fallback path (delayacct unavailable): CPU-time vs I/O-BYTES.
    let prev = ProgressSample::builder().cpu_time_us(0).io_bytes(0).build();
    let curr = ProgressSample::builder().cpu_time_us(4000).io_bytes(2000).build();
    let bytes_ratio = ratio_between(&prev, &curr);
    assert_eq!(bytes_ratio.basis, IoBasis::Bytes);
    assert_eq!(bytes_ratio.cpu_time_us, 4000);
    assert_eq!(bytes_ratio.io_bytes, 2000);
    assert_eq!(bytes_ratio.ratio, Some(2.0));
    assert_eq!(
        bytes_ratio.io_wait_us, None,
        "no delayacct → no wait-seconds component"
    );

    // delayacct path (I/O-wait sampled): CPU-seconds vs I/O-WAIT-seconds. The
    // iowait.rs sampler wired into the Linux sampler populates io_wait_us; when
    // present the ratio switches basis, proving the genuine wait ratio is used
    // where the counter is available.
    let prev_w = ProgressSample::builder().cpu_time_us(0).io_bytes(0).io_wait_us(Some(0)).build();
    let curr_w = ProgressSample::builder()
        .cpu_time_us(6000)
        .io_bytes(500)
        .io_wait_us(Some(2000))
        .build();
    let wait_ratio = ratio_between(&prev_w, &curr_w);
    assert_eq!(wait_ratio.basis, IoBasis::WaitSeconds);
    assert_eq!(wait_ratio.io_wait_us, Some(2000));
    assert_eq!(wait_ratio.ratio, Some(3.0));
}

// ===========================================================================
// 3. test_context_heatmap_bucketed_by_role
// ===========================================================================

/// Historized context occupancy series are bucketed by project and by the
/// persisted agent role, and roll up into project × role heatmap buckets.
///
/// @tag analytics
/// @spec milestones/Session-Analytics.milestones.org#M0
#[test]
fn test_context_heatmap_bucketed_by_role() {
    let processor = MetricProcessor::with_default_generic_derivations();
    let mut store = AnalyticsStore::new();

    let impl_ctx = SessionContext {
        session_id: "s1".into(),
        role: Some("implementation".into()),
        project_id: Some("proj-a".into()),
        context_window_tokens: Some(1000),
    };
    let research_ctx = SessionContext {
        session_id: "s2".into(),
        role: Some("research".into()),
        project_id: Some("proj-a".into()),
        context_window_tokens: Some(1000),
    };

    // Two turns for the implementation session (occupancy grows over time) and
    // one for research — this is the historized series (per-turn samples), not
    // a single live value.
    processor.process(
        &impl_ctx,
        &[turn_complete(300, 0, 10), turn_complete(700, 0, 20)],
        &mut store,
    );
    processor.process(&research_ctx, &[turn_complete(500, 0, 15)], &mut store);

    let impl_samples: Vec<&SamplePoint> = store
        .samples()
        .filter(|s| {
            s.metric == Metric::ContextOccupancy && s.bucket == "role=implementation;project=proj-a"
        })
        .collect();
    assert_eq!(
        impl_samples.len(),
        2,
        "two historized occupancy samples for implementation"
    );
    assert_eq!(impl_samples[0].value, 0.3);
    assert_eq!(impl_samples[1].value, 0.7);

    let research_samples: Vec<&SamplePoint> = store
        .samples()
        .filter(|s| {
            s.metric == Metric::ContextOccupancy && s.bucket == "role=research;project=proj-a"
        })
        .collect();
    assert_eq!(research_samples.len(), 1);
    assert_eq!(research_samples[0].value, 0.5);

    // Roll up: the project heatmap keeps distinct role buckets (project × role).
    let mut membership = ProjectMembership::new();
    membership.insert("s1".into(), Some("proj-a".into()));
    membership.insert("s2".into(), Some("proj-a".into()));
    let rolled = roll_up(&store, &membership);
    let proj_impl = rolled
        .samples()
        .filter(|s| {
            s.scope == Scope::Project("proj-a".into())
                && s.bucket == "role=implementation;project=proj-a"
        })
        .count();
    let proj_research = rolled
        .samples()
        .filter(|s| {
            s.scope == Scope::Project("proj-a".into()) && s.bucket == "role=research;project=proj-a"
        })
        .count();
    assert_eq!(
        proj_impl, 2,
        "role=implementation bucket preserved at project tier"
    );
    assert_eq!(
        proj_research, 1,
        "role=research bucket preserved at project tier"
    );
}

// ===========================================================================
// 4. test_activity_model_idle_nonidle_turn_intervals
// ===========================================================================

/// Idle/non-idle/turn intervals are reconstructed from lifecycle events; a
/// Manager-resolved question keeps the session non-idle and does NOT close a
/// turn, while an unanswered request for human input counts as idle (closing
/// the turn at the point work stopped).
///
/// @tag analytics
/// @spec milestones/Session-Analytics.milestones.org#M0
#[test]
fn test_activity_model_idle_nonidle_turn_intervals() {
    // A Manager-resolved question mid-session keeps the turn open (non-idle),
    // then a genuine human wait opens idle time and closes the turn.
    // start@0 → await@10 → Manager@15 → await@25 → Human@40 → end@50
    let events = vec![
        started(0),
        awaiting(10),
        resumed(SessionDeliverer::Manager, 15),
        awaiting(25),
        resumed(SessionDeliverer::Human, 40),
        ended(50),
    ];
    let a = reconstruct(&events);

    // Only the HUMAN wait (25→40) is idle; the Manager-resolved wait is folded
    // into the enclosing turn.
    assert_eq!(a.idle, vec![Interval { start: 25, end: 40 }]);
    // First turn spans 0..25 (Manager continuation folded in — the turn was NOT
    // closed by the Manager resolution), second turn spans 40..50.
    assert_eq!(
        a.turns,
        vec![
            Interval { start: 0, end: 25 },
            Interval { start: 40, end: 50 }
        ]
    );
    assert_eq!(a.idle_secs(), 15);
    assert_eq!(a.non_idle_secs(), 35);
    assert_eq!(a.turn_count(), 2);

    // An unanswered human-input request at end left the session idle until
    // the end (human response time still counts it as a non-response).
    let unanswered = reconstruct(&[started(0), awaiting(10), ended(40)]);
    assert_eq!(
        unanswered.idle,
        vec![Interval { start: 10, end: 40 }],
        "an unresolved await is idle until the session ends"
    );
    assert_eq!(unanswered.turns, vec![Interval { start: 0, end: 10 }]);

    // A purely Manager-resolved session never goes idle and is a single turn.
    let manager_only = reconstruct(&[
        started(0),
        awaiting(10),
        resumed(SessionDeliverer::Manager, 30),
        ended(40),
    ]);
    assert!(manager_only.idle.is_empty());
    assert_eq!(manager_only.turns, vec![Interval { start: 0, end: 40 }]);
}

// ===========================================================================
// 5. test_average_nonidle_turn_idle_rollups
// ===========================================================================

/// Average session non-idle time, average turn time, and average idle time roll
/// up correctly per project and globally. The per-session activities are
/// produced by the ingest pipeline from recorded lifecycle events (proving the
/// recorder → store plumbing feeds the averages).
///
/// @tag analytics
/// @spec milestones/Session-Analytics.milestones.org#M0
#[test]
fn test_average_nonidle_turn_idle_rollups() {
    let processor = MetricProcessor::with_default_generic_derivations();
    let mut store = AnalyticsStore::new();
    let mut activities = std::collections::BTreeMap::new();

    // s1 (proj-a): start@0 await@10 human@30 end@60 → turns [0..10, 30..60],
    // idle [10..30]. non-idle 40, idle 20, 2 turns (10 + 30).
    let s1_events = vec![
        started(0),
        awaiting(10),
        resumed(SessionDeliverer::Human, 30),
        ended(60),
    ];
    let s1_ctx = SessionContext::new("s1");
    let s1_activity = ingest_session(&processor, &s1_ctx, &s1_events, &mut store);
    activities.insert("s1".to_string(), s1_activity);

    // s2 (proj-a): start@0 end@20 → single turn 0..20, no idle.
    let s2_events = vec![started(0), ended(20)];
    let s2_ctx = SessionContext::new("s2");
    let s2_activity = ingest_session(&processor, &s2_ctx, &s2_events, &mut store);
    activities.insert("s2".to_string(), s2_activity);

    // s3 (proj-b): start@0 await@5 human@25 end@45 → turns [0..5, 25..45],
    // idle [5..25]. non-idle 25, idle 20, turns 5 + 20.
    let s3_events = vec![
        started(0),
        awaiting(5),
        resumed(SessionDeliverer::Human, 25),
        ended(45),
    ];
    let s3_ctx = SessionContext::new("s3");
    let s3_activity = ingest_session(&processor, &s3_ctx, &s3_events, &mut store);
    activities.insert("s3".to_string(), s3_activity);

    // The pipeline also wrote NonIdleMs counters into the store.
    assert_eq!(
        store.counter(&Scope::Session("s1".into()), &Metric::NonIdleMs, ""),
        40_000
    );
    assert_eq!(
        store.counter(&Scope::Session("s3".into()), &Metric::NonIdleMs, ""),
        25_000
    );

    let mut membership = ProjectMembership::new();
    membership.insert("s1".into(), Some("proj-a".into()));
    membership.insert("s2".into(), Some("proj-a".into()));
    membership.insert("s3".into(), Some("proj-b".into()));

    let r = roll_up_activity(&activities, &membership);

    let a = r.per_project.get("proj-a").expect("proj-a averages");
    // proj-a: avg non-idle = (40 + 20) / 2 = 30.
    assert_eq!(a.avg_non_idle_secs, Some(30.0));
    // proj-a: avg idle = (20 + 0) / 2 = 10.
    assert_eq!(a.avg_idle_secs, Some(10.0));
    // proj-a: avg turn over turns [10, 30, 20] = 60 / 3 = 20.
    assert_eq!(a.avg_turn_secs, Some(20.0));

    let b = r.per_project.get("proj-b").expect("proj-b averages");
    assert_eq!(b.avg_non_idle_secs, Some(25.0));
    assert_eq!(b.avg_idle_secs, Some(20.0));

    // Global: 3 sessions; avg non-idle = (40 + 20 + 25) / 3.
    assert_eq!(r.global.session_count, 3);
    assert_eq!(r.global.avg_non_idle_secs, Some((40.0 + 20.0 + 25.0) / 3.0));
    assert_eq!(r.global.avg_idle_secs, Some((20.0 + 0.0 + 20.0) / 3.0));
    // Global avg turn over turns [10, 30, 20, 5, 20] = 85 / 5 = 17.
    assert_eq!(r.global.avg_turn_secs, Some(85.0 / 5.0));
}

// ===========================================================================
// 6. test_average_human_response_time_to_feedback
// ===========================================================================

/// Average human response time is measured per feedback request, excludes
/// Manager-resolved questions and non-responses (cancel/expiry/termination),
/// reports the response rate, and rolls up per project and globally.
///
/// @tag analytics
/// @spec milestones/Session-Analytics.milestones.org#M0
#[test]
fn test_average_human_response_time_to_feedback() {
    let recs = |session: &str, entries: &[(FeedbackStatus, u64, u64)]| -> Vec<FeedbackRecord> {
        entries
            .iter()
            .map(|(status, c, u)| FeedbackRecord {
                session_id: session.to_string(),
                created_at: *c,
                updated_at: *u,
                status: *status,
                responder_user_id: None,
            })
            .collect()
    };

    // proj-a: s1 answered 30s + 10s, one Manager-resolved (excluded), one expiry
    // (non-response). s2 answered 20s.
    let mut proj_a: Vec<FeedbackRecord> = recs(
        "s1",
        &[
            (FeedbackStatus::Answered, 100, 130),
            (FeedbackStatus::Answered, 200, 210),
            (FeedbackStatus::ManagerResolved, 300, 900),
            (FeedbackStatus::Expired, 400, 999),
        ],
    );
    proj_a.extend(recs("s2", &[(FeedbackStatus::Answered, 0, 20)]));

    let summary = summarize(&proj_a);
    // Answered = 3 (30 + 10 + 20 = 60s), mean = 20s.
    assert_eq!(summary.answered, 3);
    assert_eq!(summary.mean_response_secs, Some(20.0));
    // Eligible = answered(3) + expired(1) = 4; Manager-resolved is FULLY excluded.
    assert_eq!(summary.eligible, 4);
    // Response rate = 3 / 4.
    assert_eq!(summary.response_rate, Some(0.75));

    // A session where the Manager resolved everything reports no responses and a
    // rate of None (nothing eligible) — never a misleading low latency.
    let manager_only = recs(
        "s3",
        &[
            (FeedbackStatus::ManagerResolved, 0, 500),
            (FeedbackStatus::ManagerResolved, 600, 1200),
        ],
    );
    let ms = summarize(&manager_only);
    assert_eq!(ms.answered, 0);
    assert_eq!(ms.eligible, 0);
    assert_eq!(ms.mean_response_secs, None);
    assert_eq!(ms.response_rate, None);
}

// ===========================================================================
// 7. test_agent_wait_time_from_request_timing
// ===========================================================================

/// Model-wait and proxy-wait are derived from captured request start/latency
/// and structured proxy wait durations, NOT from a response-receipt timestamp
/// alone. Two requests with identical total latency but different proxy
/// recovery yield different model-wait, proving a receipt timestamp is
/// insufficient.
///
/// @tag analytics
/// @spec milestones/Session-Analytics.milestones.org#M0
#[test]
fn test_agent_wait_time_from_request_timing() {
    // Request A: 2000ms total, no proxy recovery → all model-wait.
    let a = RequestTiming {
        request_started_at_ns: 1_000_000,
        latency_ms: 2000,
        credential_wait_ms: 0,
        rate_limit_wait_ms: 0,
    };
    // Request B: SAME 2000ms total latency, but 300ms credential rotation +
    // 700ms rate-limit absorb → 1000ms proxy-wait, 1000ms model-wait.
    let b = RequestTiming {
        request_started_at_ns: 5_000_000,
        latency_ms: 2000,
        credential_wait_ms: 300,
        rate_limit_wait_ms: 700,
    };

    let da = decompose(&a);
    let db = decompose(&b);
    assert_eq!(da.proxy_wait_ms, 0);
    assert_eq!(da.model_wait_ms, 2000);
    assert_eq!(db.proxy_wait_ms, 1000);
    assert_eq!(db.model_wait_ms, 1000);

    // The KEY assertion: identical total latency, different model-wait — so a
    // response-receipt timestamp alone (which only fixes total latency) cannot
    // recover the split. The structured proxy waits are required.
    assert_eq!(a.latency_ms, b.latency_ms);
    assert_ne!(da.model_wait_ms, db.model_wait_ms);

    // Request-seconds are the plain sum across requests.
    let r = request_totals(&[a, b]);
    assert_eq!(r.proxy_wait_ms, 1000);
    assert_eq!(r.model_wait_ms, 3000);

    // Wall-clock wait is the union per category. A's model wait spans
    // [1, 2001) ms; B's proxy recovery [5, 1005) ms and its model wait
    // [1005, 2005) ms; so the model wait is [1, 2005) ms = 2004 ms.
    let t = totals(&[a, b]);
    assert_eq!(t.proxy_wait_ms, 1000);
    assert_eq!(t.model_wait_ms, 2004);
}

// A tiny sanity check that the re-exported `SessionActivity`/`Interval` types
// keep the empty-session invariant (guards against a regression in the empty
// rollup path the averages depend on).
#[test]
fn empty_activity_is_neutral() {
    let empty = SessionActivity::default();
    assert_eq!(empty.non_idle_secs(), 0);
    assert_eq!(empty.idle_secs(), 0);
    assert_eq!(empty.turn_count(), 0);
}
