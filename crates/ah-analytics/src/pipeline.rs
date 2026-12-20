// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recorder → analytics-store plumbing.
//!
//! Implements the M0 FOUNDATION (store) + (events) deliverables of
//! `milestones/Session-Analytics.milestones.org`: the wiring that actually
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

/// The processor every session-tier replay of the Session Analytics screen
/// runs: the generic derivations, the prevented halts
/// (`specs/Prevented-Halts-Metric.md`) and the badge derivations
/// (`specs/Public-Telemetry-Badges.md` § "Analytics Store & Rollup
/// Extensions"). `GET /api/v1/analytics` and the session hosts that draw the
/// session view themselves ([`SessionAnalyticsFold`]) both build it here, so
/// they register the same derivations.
pub fn session_analytics_processor() -> MetricProcessor {
    let mut processor = MetricProcessor::with_default_generic_derivations();
    processor.register(Box::new(crate::PreventedHaltsDerivation::new()));
    processor.register(Box::new(crate::GitThroughputDerivation::new()));
    processor.register(Box::new(crate::DeepResearchDerivation::new()));
    processor
}

/// One session's analytics, folded from its events as they arrive: what
/// [`ingest_session`] computes from the whole list, without keeping the list.
///
/// A host that shows one live session and draws its Session Analytics view
/// itself (the live recorder, the post-record and replay viewers;
/// `specs/Session-Viewer-Status-Bar.md` § "Open analytics in the recorder and
/// the viewers") feeds it every event. The derivations observe one event at a
/// time and keep their own dedup state, so each event is processed once; only
/// the lifecycle transitions the Session Activity Model reads are kept, a few
/// per turn, and the activity metrics are computed from them when the store is
/// read ([`Self::store`]).
pub struct SessionAnalyticsFold {
    ctx: SessionContext,
    processor: MetricProcessor,
    store: AnalyticsStore,
    lifecycle: Vec<SessionEvent>,
    observed: bool,
}

impl SessionAnalyticsFold {
    /// An empty fold for `session_id`, with [`session_analytics_processor`].
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            ctx: SessionContext::new(session_id),
            processor: session_analytics_processor(),
            store: AnalyticsStore::new(),
            lifecycle: Vec::new(),
            observed: false,
        }
    }

    /// Whether the fold has observed no event yet.
    pub fn is_empty(&self) -> bool {
        !self.observed
    }

    /// The session the fold files its records under.
    pub fn session_id(&self) -> &str {
        &self.ctx.session_id
    }

    /// Fold the session's next event.
    pub fn observe(&mut self, event: &SessionEvent) {
        self.observed = true;
        self.processor.process(&self.ctx, std::slice::from_ref(event), &mut self.store);
        if activity::is_lifecycle_transition(event) {
            self.lifecycle.push(event.clone());
        }
    }

    /// The session-tier store: every derivation's records so far, and the
    /// activity metrics of the lifecycle seen so far, as [`ingest_session`]
    /// writes them for the same events.
    pub fn store(&self) -> AnalyticsStore {
        let mut store = self.store.clone();
        write_activity(
            &activity::reconstruct(&self.lifecycle),
            &Scope::Session(self.ctx.session_id.clone()),
            &mut store,
        );
        store
    }
}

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
    write_activity(
        &session_activity,
        &Scope::Session(ctx.session_id.clone()),
        store,
    );
    session_activity
}

/// Write the Session Activity Model's interval durations for `scope` as the
/// `NonIdleMs`, `TurnMs` and `IdleMs` metrics.
fn write_activity(session_activity: &SessionActivity, scope: &Scope, store: &mut AnalyticsStore) {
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

    /// The incremental fold leaves the store [`ingest_session`] writes for the
    /// same events, with the same processor: counters, samples and the
    /// activity metrics. Negative control: a fold that missed one event
    /// differs.
    #[test]
    fn session_analytics_fold_equals_ingest_session() {
        let events = [
            SessionEvent::session_started(0),
            SessionEvent::proxy_credential_rotated("req-1", "anthropic", "acct-b", 429, 5),
            SessionEvent::proxy_credential_rotated("req-1", "anthropic", "acct-b", 429, 6),
            SessionEvent::session_awaiting_input("fr-1", 10),
            SessionEvent::session_resumed(SessionDeliverer::Human, 30),
            SessionEvent::anti_halting_resume_confirmed("iv-1", "deadlock", 31),
            SessionEvent::session_ended(SessionEndOutcome::Completed, 40),
        ];
        let snapshot = |store: &AnalyticsStore| {
            let mut counters: Vec<String> = store.counters().map(|c| format!("{c:?}")).collect();
            let mut samples: Vec<String> = store.samples().map(|s| format!("{s:?}")).collect();
            counters.sort();
            samples.sort();
            (counters, samples)
        };
        let mut whole = AnalyticsStore::new();
        ingest_session(
            &session_analytics_processor(),
            &SessionContext::new("s1"),
            &events,
            &mut whole,
        );
        let mut fold = SessionAnalyticsFold::new("s1");
        for event in &events {
            fold.observe(event);
        }
        let folded = fold.store();
        assert_eq!(snapshot(&folded), snapshot(&whole));
        let scope = Scope::Session("s1".into());
        assert_eq!(folded.counter(&scope, &Metric::NonIdleMs, ""), 20_000);
        assert_eq!(
            folded.counter(&scope, &Metric::PreventedHalt, "leaf=proxy.rotation_limit"),
            1
        );
        assert_eq!(
            folded.counter(&scope, &Metric::PreventedHalt, "leaf=stall.deadlock"),
            1
        );

        let mut partial = SessionAnalyticsFold::new("s1");
        for event in &events[..events.len() - 1] {
            partial.observe(event);
        }
        assert_ne!(snapshot(&partial.store()), snapshot(&whole));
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
