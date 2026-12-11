// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Analytics store, replay and Analytics-view contracts.
//!
//! The M0 verification suite (`tests/verification.rs`) and the `views` unit
//! tests prove the headline numbers; these tests pin the rest of what the
//! public API promises (`specs/Session-Analytics.md` § "Aggregation Tiers",
//! § "Analytics Screen"; the doc comments of `ah_analytics::store`,
//! `ah_analytics::pipeline` and `ah_analytics::views`):
//!
//! - every [`Metric`] has its own stable `sql_key` — the `metric` column the
//!   `analytics_counters` / `analytics_samples` rows are stored under, the
//!   `metric` field of the REST rollup and the key a plugin reads by;
//! - a [`Scope`] names its tier and identifier, and the view of a scope
//!   carries both;
//! - [`ingest_recorded`] replays durable `session_events` rows exactly as
//!   [`ingest_session`] replays the typed events they encode, skipping a row
//!   it cannot decode;
//! - the view's activity section averages turns and idle intervals each over
//!   its own samples, and a tier without any has no average (not 0, not NaN);
//! - the wait-time and CPU/I/O sections break their totals down by label.
//!
//! Synthetic inputs only, no clocks or network. Each test writes its full
//! output to its own log (`ah_otel::test_support::TestLog`), whose path is
//! printed only when the test fails.

use ah_analytics::pipeline::{RecordedEvent, ingest_recorded, ingest_session};
use ah_analytics::processor::{MetricProcessor, SessionContext};
use ah_analytics::store::{AnalyticsStore, Metric, SamplePoint, Scope};
use ah_analytics::views::{
    ActivitySection, LabeledCount, ProcessResourceRow, SnapshotFootprintInput, build_view,
};
use ah_otel::test_support::TestLog;
use ah_rest_api_contract::{SessionDeliverer, SessionEndOutcome, SessionEvent};
use std::collections::BTreeSet;

/// A sample of `metric` at `scope`, bucketed by `bucket`.
fn sample(scope: &Scope, metric: Metric, bucket: &str, timestamp: u64, value: f64) -> SamplePoint {
    SamplePoint {
        scope: scope.clone(),
        metric,
        bucket: bucket.to_string(),
        timestamp,
        value,
    }
}

/// The stored metric keys are persisted data: a renamed key orphans every
/// row already stored under the old one, and two metrics sharing a key make
/// a plugin's read by key ambiguous. So the table is pinned here, key by key.
#[test]
fn every_metric_has_its_own_stable_sql_key() {
    let mut log = TestLog::new("analytics-metric-sql-keys");
    let expected = [
        (Metric::Tokens, "tokens"),
        (Metric::ModelRequests, "model_requests"),
        (Metric::ContextOccupancy, "context_occupancy"),
        (Metric::AgentWaitMs, "agent_wait_ms"),
        (Metric::CpuTimeUs, "cpu_time_us"),
        (Metric::IoBytes, "io_bytes"),
        (Metric::IoWaitUs, "io_wait_us"),
        (Metric::NonIdleMs, "non_idle_ms"),
        (Metric::TurnMs, "turn_ms"),
        (Metric::IdleMs, "idle_ms"),
        (Metric::HumanResponseMs, "human_response_ms"),
        (Metric::PreventedHalt, "prevented_halt"),
        (Metric::SessionCommits, "session_commits"),
        (Metric::SessionPullRequests, "session_pull_requests"),
        (Metric::LinesAdded, "lines_added"),
        (Metric::LinesRemoved, "lines_removed"),
        (Metric::DeepResearchBriefs, "deep_research_briefs"),
        (Metric::WorkspaceInventory, "workspace_inventory"),
    ];
    let actual: Vec<(Metric, &str)> =
        expected.iter().map(|(metric, _)| (metric.clone(), metric.sql_key())).collect();
    log.record("sql keys", &actual);
    for (metric, key) in &expected {
        assert_eq!(metric.sql_key(), *key, "{metric:?}");
    }
    let distinct: BTreeSet<&str> = actual.iter().map(|(_, key)| *key).collect();
    assert_eq!(distinct.len(), expected.len(), "one key per metric");
}

/// Each tier names itself (`session` / `project` / `global`) and its
/// identifier (the session or project id, empty for the global tier), and
/// only a session scope is a session.
#[test]
fn scopes_name_their_tier_and_identifier() {
    let mut log = TestLog::new("analytics-scope-names");
    let cases = [
        (
            Scope::Session("ses-1".into()),
            "session",
            "ses-1",
            Some("ses-1"),
        ),
        (Scope::Project("proj-1".into()), "project", "proj-1", None),
        (Scope::Global, "global", "", None),
    ];
    for (scope, tier, identifier, session) in &cases {
        let view = build_view(
            &AnalyticsStore::new(),
            scope,
            SnapshotFootprintInput::default(),
        );
        log.record(
            "scope",
            (
                scope,
                scope.tier(),
                scope.identifier(),
                &view.scope_tier,
                &view.scope_id,
            ),
        );
        assert_eq!(scope.tier(), *tier);
        assert_eq!(scope.identifier(), *identifier);
        assert_eq!(scope.as_session_id(), *session);
        assert_eq!(
            (view.scope_tier.as_str(), view.scope_id.as_str()),
            (*tier, *identifier),
            "the view names the scope it was built for"
        );
    }
}

/// One durable-log row, as `ah-local-db`'s `SessionEventStore` hands it back.
fn recorded(event: &SessionEvent) -> RecordedEvent {
    RecordedEvent {
        kind: "session_event".to_string(),
        payload: serde_json::to_string(event).expect("serialize a session event"),
    }
}

/// `ingest_recorded` is the durable-log replay path: it yields the same
/// activity and writes the same per-session records as `ingest_session` over
/// the typed events the rows encode, and a row of an event kind this build
/// does not model is skipped rather than sinking the session's replay.
#[test]
fn ingest_recorded_replays_durable_rows_like_typed_events() {
    let mut log = TestLog::new("analytics-ingest-recorded");
    // start@0 → await@10 → human resume@30 → end@40: two turns, one idle span.
    let events = [
        SessionEvent::session_started(0),
        SessionEvent::session_awaiting_input("fr-1", 10),
        SessionEvent::session_resumed(SessionDeliverer::Human, 30),
        SessionEvent::session_ended(SessionEndOutcome::Completed, 40),
    ];
    let mut rows: Vec<RecordedEvent> = events.iter().map(recorded).collect();
    rows.insert(
        2,
        RecordedEvent {
            kind: "future_kind".to_string(),
            payload: r#"{"type":"a_kind_this_build_does_not_model"}"#.to_string(),
        },
    );
    let processor = MetricProcessor::with_default_generic_derivations();
    let ctx = SessionContext::new("ses-rows");

    let mut from_rows = AnalyticsStore::new();
    let activity = ingest_recorded(&processor, &ctx, &rows, &mut from_rows);
    let counters: Vec<_> = from_rows.counters().collect();
    let samples: Vec<_> = from_rows.samples().cloned().collect();
    log.record("activity", &activity);
    log.record("counters", &counters);
    log.record("samples", &samples);

    assert_eq!(activity.turn_count(), 2);
    assert_eq!(activity.idle_secs(), 20);
    assert_eq!(activity.non_idle_secs(), 20);
    let scope = Scope::Session("ses-rows".into());
    assert_eq!(from_rows.counter(&scope, &Metric::NonIdleMs, ""), 20_000);
    assert_eq!(
        samples.iter().filter(|s| s.metric == Metric::TurnMs).count(),
        2,
        "one sample per turn"
    );
    assert_eq!(
        samples.iter().filter(|s| s.metric == Metric::IdleMs).count(),
        1,
        "one sample per idle interval"
    );

    let mut from_events = AnalyticsStore::new();
    let typed = ingest_session(&processor, &ctx, &events, &mut from_events);
    assert_eq!(activity, typed, "the same activity as the typed replay");
    assert_eq!(
        counters,
        from_events.counters().collect::<Vec<_>>(),
        "the same counters as the typed replay"
    );
    assert_eq!(
        samples,
        from_events.samples().cloned().collect::<Vec<_>>(),
        "the same samples as the typed replay"
    );
}

/// The activity section's averages: turns over the number of turns, idle
/// intervals over the number of idle intervals, each from the scope's own
/// samples only; a scope without any has no averages at all.
#[test]
fn view_activity_averages_each_interval_kind_over_its_own_samples() {
    let mut log = TestLog::new("analytics-view-activity-averages");
    let session = Scope::Session("s1".into());
    let mut store = AnalyticsStore::new();
    store.add_counter(session.clone(), Metric::NonIdleMs, "", 24_000);
    for (metric, timestamp, ms) in [
        (Metric::TurnMs, 0, 4_000.0),
        (Metric::IdleMs, 4, 10_000.0),
        (Metric::TurnMs, 14, 8_000.0),
        (Metric::IdleMs, 22, 30_000.0),
        (Metric::TurnMs, 52, 12_000.0),
    ] {
        store.add_sample(sample(&session, metric, "", timestamp, ms));
    }
    // Another session's intervals are not this view's.
    let other = Scope::Session("s2".into());
    store.add_sample(sample(&other, Metric::IdleMs, "", 5, 1_000_000.0));
    store.add_sample(sample(&other, Metric::TurnMs, "", 5, 1_000_000.0));

    let view = build_view(&store, &session, SnapshotFootprintInput::default());
    log.record("activity", &view.activity);
    assert_eq!(
        view.activity,
        ActivitySection {
            non_idle_ms: 24_000,
            avg_turn_ms: Some(8_000.0),
            avg_idle_ms: Some(20_000.0),
            turn_count: 3,
        }
    );

    let quiet = build_view(
        &store,
        &Scope::Session("s3".into()),
        SnapshotFootprintInput::default(),
    );
    log.record("quiet activity", &quiet.activity);
    assert_eq!(
        quiet.activity,
        ActivitySection::default(),
        "no samples: no averages, not 0 and not NaN"
    );
}

/// Agent wait time sums per category, CPU time and I/O bytes sum per command
/// (a command with only one of the two reads 0 for the other), and the
/// CPU-to-I/O ratio exists only while some I/O does.
#[test]
fn view_breaks_wait_time_and_cpu_io_down_by_label() {
    let mut log = TestLog::new("analytics-view-breakdowns");
    let session = Scope::Session("s1".into());
    let mut store = AnalyticsStore::new();
    for (metric, bucket, value) in [
        (Metric::AgentWaitMs, "category=model", 1_500.0),
        (Metric::AgentWaitMs, "category=proxy", 250.0),
        (Metric::AgentWaitMs, "category=model", 500.0),
        (Metric::CpuTimeUs, "command=cargo", 9_000.0),
        (Metric::CpuTimeUs, "command=agent", 1_000.0),
        (Metric::IoBytes, "command=agent", 3_000.0),
        (Metric::IoBytes, "command=agent", 1_000.0),
    ] {
        store.add_sample(sample(&session, metric, bucket, 1, value));
    }
    let view = build_view(&store, &session, SnapshotFootprintInput::default());
    log.record("wait time", &view.wait_time);
    log.record("cpu/io", &view.cpu_io);
    assert_eq!(view.wait_time.total_ms, 2_250);
    assert_eq!(
        view.wait_time.by_category,
        vec![
            LabeledCount {
                label: "model".into(),
                value: 2_000
            },
            LabeledCount {
                label: "proxy".into(),
                value: 250
            },
        ]
    );
    assert_eq!(
        view.cpu_io.by_command,
        vec![
            ProcessResourceRow {
                command: "agent".into(),
                cpu_time_us: 1_000,
                io_bytes: 4_000,
            },
            ProcessResourceRow {
                command: "cargo".into(),
                cpu_time_us: 9_000,
                io_bytes: 0,
            },
        ]
    );
    assert_eq!(view.cpu_io.total_cpu_time_us, 10_000);
    assert_eq!(view.cpu_io.total_io_bytes, 4_000);
    assert_eq!(view.cpu_io.cpu_to_io_ratio, Some(2.5));

    // CPU time without any I/O: no ratio (division undefined), not NaN.
    let busy = Scope::Session("s2".into());
    store.add_sample(sample(
        &busy,
        Metric::CpuTimeUs,
        "command=cargo",
        1,
        7_000.0,
    ));
    let view = build_view(&store, &busy, SnapshotFootprintInput::default());
    log.record("cpu only", &view.cpu_io);
    assert_eq!(view.cpu_io.total_cpu_time_us, 7_000);
    assert_eq!(view.cpu_io.total_io_bytes, 0);
    assert_eq!(view.cpu_io.cpu_to_io_ratio, None);
}
