// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recorder → analytics-store plumbing.
//!
//! Implements the M0 FOUNDATION (store) + (events) deliverables of
//! `specs/Public/Session-Analytics.milestones.org`: the wiring that actually
//! feeds the [`crate::store::AnalyticsStore`] from the recorded event stream.
//!
//! The recorder / `TurnComplete` / `SessionEvent` pipeline persists events into
//! the durable per-session log (`session_events` in `ah-local-db`, one row per
//! event carrying a `kind` + a JSON `payload`). Because
//! [`ah_rest_api_contract::SessionEvent`] serializes with an internal `type`
//! tag, each stored payload round-trips back to a typed `SessionEvent`; this
//! module is the replay path that turns a session's recorded events into
//! per-session store records:
//!
//! 1. the **generic** metric derivations run through [`MetricProcessor`]
//!    (tokens, models, context occupancy — historized here, not live-only);
//! 2. the **Session Activity Model** reconstructs idle/non-idle/turn intervals
//!    ([`crate::activity`]) and their durations are written as the `NonIdleMs`,
//!    `TurnMs`, and `IdleMs` metrics so the activity averages roll up like any
//!    other metric.
//!
//! Project/global tiers are then computed by [`crate::rollup::roll_up`]; they
//! are never persisted at the session tier twice.

use crate::activity::{self, SessionActivity};
use crate::processor::{MetricProcessor, SessionContext};
use crate::store::{AnalyticsStore, Metric, SamplePoint, Scope};
use ah_rest_api_contract::SessionEvent;

/// One recorded event row as it lands from the durable `session_events` log: a
/// `kind` discriminator plus the JSON `payload` of the serialized
/// [`SessionEvent`]. This is the shape `ah-local-db`'s `SessionEventStore`
/// hands back (`read_after`), decoupled from that crate so `ah-analytics` stays
/// backend-agnostic.
#[derive(Debug, Clone)]
pub struct RecordedEvent {
    /// The event kind string (diagnostics only; the payload is authoritative).
    pub kind: String,
    /// The JSON payload of the serialized [`SessionEvent`].
    pub payload: String,
}

/// Deserialize a batch of recorded event rows into typed [`SessionEvent`]s.
///
/// Rows whose payload does not deserialize into a known `SessionEvent` variant
/// are skipped (forward-compatible with event kinds this build does not model),
/// never an error — a single unknown row must not sink an entire session's
/// analytics replay.
pub fn decode_events(rows: &[RecordedEvent]) -> Vec<SessionEvent> {
    rows.iter()
        .filter_map(|row| serde_json::from_str::<SessionEvent>(&row.payload).ok())
        .collect()
}

/// Replay a single session's recorded events into per-session store records.
///
/// This is the plumbing the recorder pipeline calls (directly with typed
/// events, or via [`decode_events`] over durable-log rows). It runs the generic
/// derivations and then folds the Session Activity Model's interval durations in
/// as the `NonIdleMs` / `TurnMs` / `IdleMs` metrics.
///
/// Returns the reconstructed [`SessionActivity`] alongside the writes so callers
/// that also need the per-session activity (for the activity averages rollup via
/// [`crate::rollup::roll_up_activity`]) do not reconstruct it twice.
pub fn ingest_session(
    processor: &MetricProcessor,
    ctx: &SessionContext,
    events: &[SessionEvent],
    store: &mut AnalyticsStore,
) -> SessionActivity {
    // 1. Generic derivations (tokens, models, context occupancy).
    processor.process(ctx, events, store);

    // 2. Session Activity Model → NonIdle / Turn / Idle records.
    let session_activity = activity::reconstruct(events);
    let scope = Scope::Session(ctx.session_id.clone());

    // Total non-idle time as a summable counter (ms).
    let non_idle_ms = session_activity.non_idle_secs().saturating_mul(1000);
    if non_idle_ms > 0 {
        store.add_counter(scope.clone(), Metric::NonIdleMs, "", non_idle_ms);
    }

    // One sample per closed turn (duration ms), keyed to the turn's start.
    for turn in &session_activity.turns {
        store.add_sample(SamplePoint {
            scope: scope.clone(),
            metric: Metric::TurnMs,
            bucket: String::new(),
            timestamp: turn.start,
            value: (turn.duration_secs().saturating_mul(1000)) as f64,
        });
    }

    // One sample per idle interval (duration ms), keyed to the idle start.
    for idle in &session_activity.idle {
        store.add_sample(SamplePoint {
            scope: scope.clone(),
            metric: Metric::IdleMs,
            bucket: String::new(),
            timestamp: idle.start,
            value: (idle.duration_secs().saturating_mul(1000)) as f64,
        });
    }

    session_activity
}

/// Convenience: ingest a session directly from durable-log rows, decoding then
/// replaying in one step.
pub fn ingest_recorded(
    processor: &MetricProcessor,
    ctx: &SessionContext,
    rows: &[RecordedEvent],
    store: &mut AnalyticsStore,
) -> SessionActivity {
    let events = decode_events(rows);
    ingest_session(processor, ctx, &events, store)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{SessionDeliverer, SessionEndOutcome};

    fn recorded(event: &SessionEvent) -> RecordedEvent {
        RecordedEvent {
            kind: "test".to_string(),
            payload: serde_json::to_string(event).expect("serialize event"),
        }
    }

    #[test]
    fn recorded_rows_round_trip_to_typed_events() {
        let events = [
            SessionEvent::session_started(0),
            SessionEvent::session_awaiting_input("fr-1", 10),
            SessionEvent::session_resumed(SessionDeliverer::Human, 30),
            SessionEvent::session_ended(SessionEndOutcome::Completed, 40),
        ];
        let rows: Vec<RecordedEvent> = events.iter().map(recorded).collect();
        let decoded = decode_events(&rows);
        assert_eq!(decoded.len(), 4);
    }

    #[test]
    fn unknown_payload_is_skipped_not_fatal() {
        let mut rows = vec![recorded(&SessionEvent::session_started(0))];
        rows.push(RecordedEvent {
            kind: "garbage".into(),
            payload: "{not valid json".into(),
        });
        let decoded = decode_events(&rows);
        assert_eq!(decoded.len(), 1);
    }

    #[test]
    fn ingest_writes_activity_metrics() {
        // start@0 → await@10 → human-resume@30 → end@40 → idle 20s, non-idle 20s.
        let events = [
            SessionEvent::session_started(0),
            SessionEvent::session_awaiting_input("fr-1", 10),
            SessionEvent::session_resumed(SessionDeliverer::Human, 30),
            SessionEvent::session_ended(SessionEndOutcome::Completed, 40),
        ];
        let processor = MetricProcessor::with_default_generic_derivations();
        let ctx = SessionContext::new("s1");
        let mut store = AnalyticsStore::new();
        let activity = ingest_session(&processor, &ctx, &events, &mut store);

        let scope = Scope::Session("s1".into());
        // Non-idle 20s = 20000ms.
        assert_eq!(store.counter(&scope, &Metric::NonIdleMs, ""), 20_000);
        // Two turns, one idle interval → three activity samples.
        let turn_samples = store.samples().filter(|s| s.metric == Metric::TurnMs).count();
        let idle_samples = store.samples().filter(|s| s.metric == Metric::IdleMs).count();
        assert_eq!(turn_samples, 2);
        assert_eq!(idle_samples, 1);
        assert_eq!(activity.idle_secs(), 20);
        assert_eq!(activity.non_idle_secs(), 20);
    }
}
