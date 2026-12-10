// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The prevented-halts metric — a derivation on the M0 generic processor.
//!
//! Implements the M1 deliverable of
//! `milestones/Session-Analytics.milestones.org` and the counting rule of
//! `specs/Prevented-Halts-Metric.md`. It is deliberately **not** a new
//! event type: it is a [`crate::processor::Derivation`] that
//!
//! 1. **selects** the qualifying objective events already recorded by the source
//!    subsystems (proxy credential rotation succeeded, proxy rate-limit absorbed,
//!    loop-driver dispatcher restart, anti-halting resume-confirmed, the
//!    existing `SessionResumed{deliverer=Manager}` lifecycle event, and the
//!    recorder's resumed overload-resume episode), and
//! 2. **dedups** each source by its natural per-episode identity (the "dedup
//!    key" column of the Prevented-Halts-Metric.md Counted-Events table), so one
//!    episode counts once no matter how many internal retries it took, and
//! 3. **counts** the deduped episodes as [`Metric::PreventedHalt`] counters
//!    keyed by source `kind`.
//!
//! Registered on the processor exactly like any other metric — no processor
//! change — via [`crate::processor::MetricProcessor::register`]. The seam is the
//! one M0 proved with `extra_derivation_registers_without_touching_processor`.
//!
//! What does **not** count (per the spec):
//! - a controlled `# Stop` halt — the loop driver stops instead of recording a
//!   `DispatcherRestarted`, so there is no event to select;
//! - a routine Manager instruction the agent was **not** blocked on — that is a
//!   `SessionResumed` with a non-`Manager` deliverer (or no preceding
//!   `SessionAwaitingInput`); this derivation only counts a `SessionResumed`
//!   whose deliverer is `Manager`.

use crate::processor::{Derivation, SessionContext};
use crate::store::{AnalyticsStore, Metric, Scope};
use ah_rest_api_contract::{
    OVERLOAD_RESUME_STATE_CLOSED, OVERLOAD_RESUME_STATE_WAKE, SessionDeliverer, SessionEvent,
};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

/// Source `kind` dimension values written on the `PreventedHalt` counter. These
/// are the per-source breakdown labels the Analytics views bucket by.
pub mod kind {
    /// Credential rotation succeeded (proxy).
    pub const PROXY_ROTATION: &str = "proxy_rotation";
    /// Rate-limit / capacity throttle absorbed (proxy).
    pub const PROXY_RATE_LIMIT: &str = "proxy_rate_limit";
    /// Dispatcher restarted (long-horizon loop driver outer restart).
    pub const DISPATCHER_RESTART: &str = "dispatcher_restart";
    /// Session continued by the Manager (`SessionResumed{deliverer=Manager}`).
    pub const MANAGER_RESUME: &str = "manager_resume";
    /// Anti-halting intervention resumed forward progress (resume-confirmed).
    ///
    /// Also the home of a safety prompt Agent Harbor accepted behind its gate:
    /// the same `AntiHaltingResumeConfirmed` event, with
    /// `stall_type = safety_prompt` naming the halt instead of a diagnosed
    /// stall category (`specs/Agent-Safety-Prompts.md`,
    /// `specs/Prevented-Halts-Metric.md` § "Counted Events"). It needs no
    /// `kind` of its own: the halt prevented is the same kind of halt, and the
    /// breakdown a reader wants is already carried on the event.
    pub const ANTI_HALTING: &str = "anti_halting";
    /// A session a provider overload stopped, resumed by its recorder: an
    /// overload-resume episode that closed `llm_traffic_succeeded` after
    /// Agent Harbor typed its resume prompt (HD-AREQ6,
    /// `specs/Halt-Discovery.md` § "Resuming after an overload the proxy
    /// could not absorb").
    pub const OVERLOAD_RESUME: &str = "overload_resume";
}

/// The prevented-halts counting derivation.
///
/// Holds the per-source dedup sets so repeated/retried records of one episode
/// fold into a single count. The dedup set is interior-mutable ([`Mutex`])
/// because [`Derivation::observe`] takes `&self` (the processor replays the same
/// registered derivations across a session's events). One
/// `PreventedHaltsDerivation` instance is scoped to one processor run; construct
/// a fresh one per session-tier replay.
#[derive(Default)]
pub struct PreventedHaltsDerivation {
    state: Mutex<DerivationState>,
}

/// What [`PreventedHaltsDerivation`] remembers across a replay.
#[derive(Default)]
struct DerivationState {
    /// Seen dedup keys, `"kind\u{1f}session\u{1f}k1\u{1f}k2…"`. A
    /// `PreventedHalt` counter is incremented only the first time a key is
    /// seen.
    seen: HashSet<String>,
    /// Per session, the overload-resume episodes whose prompt was typed (a
    /// `wake` with `prompted`) and that have not closed yet: the resumed
    /// turns. An episode counts only when it closes from here, and the
    /// session's absorbed overloads fold into it meanwhile.
    resumed_turns: HashMap<String, HashSet<String>>,
}

/// The overload-resume episode `event` closes as a prevented halt, keyed by
/// its episode id, or what it does to `resumed_turns` (the session's open
/// resumed turns): a prompted wake opens one, a close ends one.
fn overload_resume_episode(
    resumed_turns: &mut HashSet<String>,
    event: &ah_rest_api_contract::SessionOverloadResumeEvent,
) -> Option<(&'static str, String)> {
    let episode = String::from_utf8_lossy(&event.episode_id).into_owned();
    if event.state == OVERLOAD_RESUME_STATE_WAKE.as_bytes() {
        if event.prompted {
            resumed_turns.insert(episode);
        }
        return None;
    }
    if event.state != OVERLOAD_RESUME_STATE_CLOSED.as_bytes() {
        return None;
    }
    let resumed = resumed_turns.remove(&episode);
    (resumed && event.reason == b"llm_traffic_succeeded")
        .then_some((kind::OVERLOAD_RESUME, episode))
}

impl PreventedHaltsDerivation {
    /// Construct a fresh derivation with an empty dedup set.
    pub fn new() -> Self {
        Self::default()
    }

    /// The prevented-halt episode `event` reports, if it is one: the source
    /// `kind` and the episode's identity within the session (the "dedup key"
    /// column of the `specs/Prevented-Halts-Metric.md` Counted-Events table,
    /// without the session id, which [`Self::first_sighting`] adds).
    ///
    /// What does **not** count returns `None`: a non-Manager resume (a human
    /// answered a real halt, or a system continuation that is the
    /// `dispatcher_restart` row when it applies), and every other event.
    pub fn episode_of(event: &SessionEvent) -> Option<(&'static str, String)> {
        match event {
            // Credential rotation succeeded — dedup
            // `(session_id, upstream_request_id, account_rotated_to)`.
            SessionEvent::ProxyCredentialRotated(e) => Some((
                kind::PROXY_ROTATION,
                format!(
                    "{}\u{1f}{}",
                    String::from_utf8_lossy(&e.upstream_request_id),
                    String::from_utf8_lossy(&e.account_rotated_to),
                ),
            )),
            // Rate-limit absorbed — dedup `(session_id, upstream_request_id)`;
            // every retry of one request records the same id and folds into one.
            SessionEvent::ProxyRateLimitAbsorbed(e) => Some((
                kind::PROXY_RATE_LIMIT,
                String::from_utf8_lossy(&e.upstream_request_id).to_string(),
            )),
            // Dispatcher restarted — dedup `(session_id, campaign_id, restart_seq)`.
            SessionEvent::DispatcherRestarted(e) => Some((
                kind::DISPATCHER_RESTART,
                format!(
                    "{}\u{1f}{}",
                    String::from_utf8_lossy(&e.campaign_id),
                    e.restart_seq,
                ),
            )),
            // Anti-halting intervention resumed progress — dedup
            // `(session_id, intervention_id)`; one count per stall incident.
            SessionEvent::AntiHaltingResumeConfirmed(e) => Some((
                kind::ANTI_HALTING,
                String::from_utf8_lossy(&e.intervention_id).to_string(),
            )),
            // Session continued by the Manager — the existing lifecycle event
            // with `deliverer = Manager`. This covers BOTH forms the metric
            // counts (`specs/Prevented-Halts-Metric.md`): answering a
            // blocked question AND a turn-end continue/steer of a session that
            // ended its turn awaiting direction (MDM M4). The turn-end steer is
            // recorded as a `SessionResumed{deliverer=Manager}` even when the
            // process was still live (MDM M4 emits it on the live push path), so
            // it flows through here identically to a dormant-resume answer.
            //
            // A non-Manager deliverer (human/system) is NOT a prevented halt: a
            // human-answered question is a real halt that required user action,
            // and a system/loop-driver continuation is the `dispatcher_restart`
            // row when applicable.
            //
            // Dedup `(session_id, resume_seq)`: `resume_seq` is the resume
            // event's own timestamp — a per-episode identity that is *stable*
            // (a redundant re-record of the same continuation carries the same
            // timestamp and folds to one count) yet *distinct* per continuation
            // (each Manager continuation is emitted at a distinct instant). This
            // is stable under replay, unlike a running count of prior resumes.
            SessionEvent::SessionResumed(e) if e.deliverer == SessionDeliverer::Manager => {
                Some((kind::MANAGER_RESUME, e.timestamp.to_string()))
            }
            _ => None,
        }
    }

    /// The source `kind` of the episode `event` reports when this is the
    /// **first** sighting of its dedup key in this derivation's lifetime;
    /// `None` for a repeated or retried record of an episode already seen,
    /// and for an event that is no prevented halt.
    ///
    /// This is the one counting rule: [`Derivation::observe`] writes the
    /// `PreventedHalt` store counter from it, and the OpenTelemetry bridge
    /// (`PreventedHaltsExporter`, feature `otel`) the `ah.prevented_halts.count` counter,
    /// so both count exactly the same episodes.
    ///
    /// Two sources need the session's history, which is why this and not
    /// [`Self::episode_of`] is the rule. A resumed overload
    /// ([`kind::OVERLOAD_RESUME`]) is an `OverloadResume` episode that closed
    /// `llm_traffic_succeeded` after a `wake` that had the recorder type its
    /// prompt; and while such a resumed turn is open, the session's
    /// `ProxyRateLimitAbsorbed` is that turn's own answer, folded into the
    /// episode rather than counted again (`specs/Prevented-Halts-Metric.md`
    /// § "Counted Events").
    pub fn first_sighting(
        &self,
        ctx: &SessionContext,
        event: &SessionEvent,
    ) -> Option<&'static str> {
        let mut state = match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let (kind, dedup_key) = match event {
            SessionEvent::OverloadResume(resume) => overload_resume_episode(
                state.resumed_turns.entry(ctx.session_id.clone()).or_default(),
                resume,
            )?,
            SessionEvent::ProxyRateLimitAbsorbed(_)
                if state
                    .resumed_turns
                    .get(&ctx.session_id)
                    .is_some_and(|turns| !turns.is_empty()) =>
            {
                return None;
            }
            _ => Self::episode_of(event)?,
        };
        // The session id is part of every dedup key (the spec keys are all
        // `(session_id, …)`), so cross-session episodes never collide.
        let full_key = format!("{kind}\u{1f}{}\u{1f}{dedup_key}", ctx.session_id);
        state.seen.insert(full_key).then_some(kind)
    }
}

impl Derivation for PreventedHaltsDerivation {
    fn name(&self) -> &'static str {
        "prevented_halts"
    }

    fn observe(&self, ctx: &SessionContext, event: &SessionEvent, store: &mut AnalyticsStore) {
        if let Some(kind) = self.first_sighting(ctx, event) {
            store.add_counter(
                Scope::Session(ctx.session_id.clone()),
                Metric::PreventedHalt,
                format!("kind={kind}"),
                1,
            );
        }
    }
}

/// One session's **live** prevented-halts count, and the publication of it —
/// the single computation PHM-AREQ1 (`specs/Prevented-Halts-Metric.md`)
/// requires, running where the session lives.
///
/// This is the component the Agent Harbor daemon and any other process that
/// hosts a session fold a session's events through: it owns no selection or
/// dedup rule of its own but defers to [`PreventedHaltsDerivation`], so the
/// store counter, the OpenTelemetry counter and every surface count exactly
/// the same episodes. It keeps no global state — one instance per session
/// stream, constructed by its host — so it is usable as a library component
/// (an embedding front-end can fold a session it hosts itself).
///
/// # Publication
///
/// The count is published as the derived
/// [`SessionEvent::PreventedHalts`] level, which rides the session channel
/// each surface already consumes. [`Self::publish_after`] is the one
/// production publisher: a host pipes each of the session's events through it
/// and forwards the publication it returns, which is `Some` exactly when the
/// count changed. Because the publication is a level and not an increment, a
/// surface that joins late, reconnects, or sees it twice still shows the right
/// number, and a host may also publish the current count unprompted with
/// [`Self::publication`] (the initial publication after a recorded session's
/// history is replayed).
///
/// ```
/// use ah_analytics::SessionPreventedHalts;
/// use ah_rest_api_contract::SessionEvent;
///
/// let mut halts = SessionPreventedHalts::new("sess-1");
/// // One stall incident, recorded twice (the intervention was retried).
/// let first = SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 10);
/// let retry = SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 11);
/// assert_eq!(halts.publish_after(&first), Some(SessionEvent::prevented_halts(1, 10)));
/// // The retry is the same episode: nothing to publish.
/// assert_eq!(halts.publish_after(&retry), None);
/// assert_eq!(halts.count(), 1);
/// ```
#[derive(Debug)]
pub struct SessionPreventedHalts {
    /// The session the episodes are attributed to; part of every dedup key.
    ctx: SessionContext,
    /// The one counting rule (selection + per-episode dedup).
    derivation: PreventedHaltsDerivation,
    /// Deduplicated episodes folded so far — the published level.
    count: u64,
}

impl std::fmt::Debug for PreventedHaltsDerivation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let seen = match self.state.lock() {
            Ok(guard) => guard.seen.len(),
            Err(poisoned) => poisoned.into_inner().seen.len(),
        };
        f.debug_struct("PreventedHaltsDerivation")
            .field("episodes_seen", &seen)
            .finish()
    }
}

impl SessionPreventedHalts {
    /// A fresh fold for `session_id`, with an empty dedup set and a count of
    /// zero.
    pub fn new(session_id: impl Into<String>) -> Self {
        Self::with_context(SessionContext::new(session_id))
    }

    /// [`Self::new`] for a host that already holds the session's analytics
    /// context (its role / project / context window).
    pub fn with_context(ctx: SessionContext) -> Self {
        Self {
            ctx,
            derivation: PreventedHaltsDerivation::new(),
            count: 0,
        }
    }

    /// The session's prevented-halts count as folded so far.
    pub fn count(&self) -> u64 {
        self.count
    }

    /// The publication of the current count, stamped `timestamp`. A host sends
    /// this once it has folded a session's existing history, so a surface that
    /// joins an already-running or already-finished session is told the count
    /// without replaying anything itself.
    pub fn publication(&self, timestamp: u64) -> SessionEvent {
        SessionEvent::prevented_halts(self.count, timestamp)
    }

    /// Fold one of the session's recorded events and return the publication to
    /// forward after it, or `None` when the count did not change (every event
    /// that is not a prevented halt, and every retried record of an episode
    /// already counted).
    ///
    /// This is the production publication path: a host that forwards what this
    /// returns publishes exactly the derivation's count, and a host that drops
    /// it publishes nothing at all.
    pub fn publish_after(&mut self, event: &SessionEvent) -> Option<SessionEvent> {
        self.observe(event)
            .map(|count| SessionEvent::prevented_halts(count, event.timestamp()))
    }

    /// Fold one event; `Some(count)` with the new count when this event opened
    /// a prevented-halt episode not yet counted, `None` otherwise.
    pub fn observe(&mut self, event: &SessionEvent) -> Option<u64> {
        self.derivation.first_sighting(&self.ctx, event)?;
        self.count += 1;
        Some(self.count)
    }

    /// Fold `events` (a session's history) and return the one publication that
    /// summarises them, stamped with the last folded event's timestamp.
    ///
    /// A host serving a recorded or already-running session publishes this
    /// before the live tail: the surface starts from the right number instead
    /// of from zero. It is returned even when the count is zero, because
    /// "nothing was prevented" is a known fact a surface should show, distinct
    /// from "not yet told".
    pub fn publish_history(&mut self, events: &[SessionEvent]) -> SessionEvent {
        let mut timestamp = 0;
        for event in events {
            self.observe(event);
            timestamp = timestamp.max(event.timestamp());
        }
        self.publication(timestamp)
    }
}

// ---------------------------------------------------------------------------
// OpenTelemetry export (OpenTelemetry-Observability-Export milestone M3)
// ---------------------------------------------------------------------------

#[cfg(feature = "otel")]
pub use otel_export::*;

/// The `ah.prevented_halts.count` export (feature `otel`).
#[cfg(feature = "otel")]
mod otel_export {
    use super::*;

    /// The `ah.prevented_halts.count` instrument
    /// (`specs/OpenTelemetry-Observability-Export.md` § "OpenTelemetry Metrics"):
    /// a monotonic counter of deduplicated prevented-halt episodes, by
    /// `ah.recovery.source` and `ah.role`.
    pub const PREVENTED_HALTS_COUNT: ah_otel::Instrument = ah_otel::Instrument {
        name: "ah.prevented_halts.count",
        description: "Prevented-halt recoveries: episodes in which Agent Harbor kept a session working \
                      instead of letting it stall",
        unit: "{recovery}",
        kind: ah_otel::InstrumentKind::Counter,
        value_type: ah_otel::ValueType::Int,
    };

    /// Session span attribute: the cumulative prevented-halts count of the
    /// session.
    pub const ATTR_ANTI_HALTING_RECOVERIES: &str = "ah.anti_halting.recoveries";
    /// Metric attribute: the recovery source.
    pub const ATTR_RECOVERY_SOURCE: &str = "ah.recovery.source";

    /// The exported `ah.recovery.source` value of a derivation source `kind`.
    ///
    /// The OTel source names are the spec's metrics-table values; the analytics
    /// store keeps its own (older) `kind` labels, which the Analytics views
    /// already bucket by, so the two are mapped here rather than renamed.
    pub fn recovery_source(kind: &str) -> &'static str {
        match kind {
            kind::PROXY_ROTATION => "proxy_credential_rotation",
            kind::PROXY_RATE_LIMIT => "proxy_rate_limit_absorb",
            kind::ANTI_HALTING => "anti_halting_resume",
            kind::DISPATCHER_RESTART => "dispatcher_restart",
            kind::MANAGER_RESUME => "manager_reply",
            kind::OVERLOAD_RESUME => "overload_resume",
            _ => "unknown",
        }
    }

    /// Exports one session's prevented halts to OpenTelemetry: each episode the
    /// [`PreventedHaltsDerivation`] counts (its dedup key seen for the first
    /// time) increments `ah.prevented_halts.count` once and the session's
    /// cumulative `ah.anti_halting.recoveries`; a retried record of the same
    /// episode increments neither.
    #[derive(Default)]
    pub struct PreventedHaltsExporter {
        derivation: PreventedHaltsDerivation,
        recoveries: std::sync::atomic::AtomicU64,
    }

    impl PreventedHaltsExporter {
        /// A fresh exporter (empty dedup set, zero recoveries) for one session.
        pub fn new() -> Self {
            Self::default()
        }

        /// Observe one recorded event. When it is a new episode, record it on
        /// `emitter` (when exporting) and return its `ah.recovery.source`.
        pub fn observe(
            &self,
            ctx: &SessionContext,
            event: &SessionEvent,
            emitter: Option<&ah_otel::TelemetryEmitter>,
        ) -> Option<&'static str> {
            self.observe_in(ctx, event, emitter, None)
        }

        /// [`Self::observe`] for an event recorded inside the trace
        /// `exemplar` (the session's current turn): presets that ask for
        /// exemplars attach it to the counter's point.
        pub fn observe_in(
            &self,
            ctx: &SessionContext,
            event: &SessionEvent,
            emitter: Option<&ah_otel::TelemetryEmitter>,
            exemplar: Option<&ah_otel::TraceContext>,
        ) -> Option<&'static str> {
            let kind = self.derivation.first_sighting(ctx, event)?;
            let source = recovery_source(kind);
            self.recoveries.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if let Some(emitter) = emitter {
                let mut attributes = vec![ah_otel::Attribute::new(ATTR_RECOVERY_SOURCE, source)];
                if let Some(role) = &ctx.role {
                    attributes.push(ah_otel::Attribute::new("ah.role", role.as_str()));
                }
                emitter.record_metric_in(&PREVENTED_HALTS_COUNT, 1.0, attributes, exemplar);
            }
            Some(source)
        }

        /// The session's cumulative prevented-halts count so far.
        pub fn recoveries(&self) -> u64 {
            self.recoveries.load(std::sync::atomic::Ordering::Relaxed)
        }

        /// Stamp `ah.anti_halting.recoveries` (the cumulative count) on the
        /// session's `ah.session` span.
        pub fn stamp_session_span(&self, span: &mut ah_otel::SpanRecord) {
            span.set_attribute(ATTR_ANTI_HALTING_RECOVERIES, self.recoveries());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::processor::MetricProcessor;

    fn manager_resume(ts: u64) -> SessionEvent {
        SessionEvent::session_resumed(SessionDeliverer::Manager, ts)
    }

    fn human_resume(ts: u64) -> SessionEvent {
        SessionEvent::session_resumed(SessionDeliverer::Human, ts)
    }

    fn count(store: &AnalyticsStore, session: &str, kind: &str) -> u64 {
        store.counter(
            &Scope::Session(session.to_string()),
            &Metric::PreventedHalt,
            &format!("kind={kind}"),
        )
    }

    #[test]
    fn registers_on_processor_without_touching_it() {
        let mut processor = MetricProcessor::empty();
        processor.register(Box::new(PreventedHaltsDerivation::new()));
        assert!(processor.derivation_names().contains(&"prevented_halts"));
    }

    #[test]
    fn manager_resume_counts_non_manager_does_not() {
        let processor = {
            let mut p = MetricProcessor::empty();
            p.register(Box::new(PreventedHaltsDerivation::new()));
            p
        };
        let ctx = SessionContext::new("s1");
        let events = vec![manager_resume(1), human_resume(2)];
        let mut store = AnalyticsStore::new();
        processor.process(&ctx, &events, &mut store);
        assert_eq!(count(&store, "s1", kind::MANAGER_RESUME), 1);
    }

    /// One overload-resume event of episode `episode` (sequence `seq`).
    fn resume(episode: &str, state: &str, reason: &str, ts: u64) -> SessionEvent {
        SessionEvent::overload_resume(episode, state, reason, "seq", 1, 50, ts)
    }

    /// A wake of `episode` whose probe `probe` found, `prompted` when it
    /// had the recorder type the resume prompt.
    fn wake(episode: &str, attempt: u32, prompted: bool, ts: u64) -> SessionEvent {
        let mut event = resume(episode, "wake", "", ts);
        if let SessionEvent::OverloadResume(wake) = &mut event {
            wake.attempt = attempt;
            wake.probe = if prompted {
                b"recovered".to_vec()
            } else {
                b"overloaded".to_vec()
            };
            wake.prompted = prompted;
        }
        event
    }

    /// The proxy's hand-off of sequence `seq`: not itself a prevented halt
    /// (the overload reached the agent).
    fn handed_off() -> SessionEvent {
        SessionEvent::ProxyOverloadHold(ah_rest_api_contract::SessionProxyOverloadHoldEvent {
            sequence_id: b"seq".to_vec(),
            phase: b"handed_off".to_vec(),
            outcome: Vec::new(),
            transport: b"mitm-http".to_vec(),
            attempts: 1,
            waited_ms: 50,
            retry_after_secs: 1,
            handoffs: 1,
            held_ms: 50,
            timestamp: 5,
        })
    }

    fn closed(episode: &str, reason: &str, ts: u64) -> SessionEvent {
        resume(episode, "closed", reason, ts)
    }

    /// Fold `events` of session `s1` through one derivation; the store.
    fn fold(events: &[SessionEvent]) -> AnalyticsStore {
        fold_sessions(&[("s1", events)])
    }

    /// Fold each session's events, in turn, through ONE derivation, as the
    /// analytics endpoint replays every in-scope session through one
    /// processor.
    fn fold_sessions(sessions: &[(&str, &[SessionEvent])]) -> AnalyticsStore {
        let mut processor = MetricProcessor::empty();
        processor.register(Box::new(PreventedHaltsDerivation::new()));
        let mut store = AnalyticsStore::new();
        for (session, events) in sessions {
            processor.process(&SessionContext::new(*session), events, &mut store);
        }
        store
    }

    fn total(store: &AnalyticsStore, session: &str) -> u64 {
        let scope = Scope::Session(session.to_string());
        store
            .counters()
            .filter(|c| c.scope == scope && c.metric == Metric::PreventedHalt)
            .map(|c| c.value)
            .sum()
    }

    /// D6: an overload-resume episode that closed `llm_traffic_succeeded`
    /// after the recorder typed its prompt is ONE prevented halt, however
    /// many wakes it took, and a re-recorded close does not count again.
    #[test]
    fn a_resumed_overload_episode_counts_once() {
        let store = fold(&[
            handed_off(),
            resume("seq#1", "opened", "turn_ended_after_handoff", 10),
            wake("seq#1", 1, false, 20),
            wake("seq#1", 2, true, 30),
            closed("seq#1", "llm_traffic_succeeded", 40),
            closed("seq#1", "llm_traffic_succeeded", 40),
        ]);
        assert_eq!(count(&store, "s1", kind::OVERLOAD_RESUME), 1);
        assert_eq!(total(&store, "s1"), 1, "nothing else counted");
    }

    /// A prompted episode that ended any other way prevented nothing: a
    /// human took over, the session ended, or the attempts ran out. An
    /// episode that closed `llm_traffic_succeeded` with no prompt typed
    /// (the agent's own re-send got through) was not resumed by Agent
    /// Harbor. Neither counts.
    #[test]
    fn an_episode_not_resumed_by_its_prompt_does_not_count() {
        for reason in ["human_input", "session_ended", "attempts_exhausted"] {
            let store = fold(&[
                resume("seq#1", "opened", "turn_ended_after_handoff", 10),
                wake("seq#1", 1, true, 20),
                closed("seq#1", reason, 30),
            ]);
            assert_eq!(total(&store, "s1"), 0, "{reason}");
        }
        let store = fold(&[
            resume("seq#1", "opened", "turn_ended_after_handoff", 10),
            wake("seq#1", 1, false, 20),
            closed("seq#1", "llm_traffic_succeeded", 30),
        ]);
        assert_eq!(total(&store, "s1"), 0, "no prompt was typed");
    }

    /// The resumed turn's request may itself meet an overload the proxy
    /// absorbs: its `ProxyRateLimitAbsorbed` is the answer that ends the
    /// held sequence and closes the episode, one halt prevented, counted
    /// once as the episode. An absorbed overload outside that window (before
    /// the prompt, after the close) is its own episode and counts.
    #[test]
    fn the_resumed_turns_absorbed_overload_folds_into_the_episode() {
        let store = fold(&[
            SessionEvent::proxy_rate_limit_absorbed("req-before", 1, 50, 5),
            resume("seq#1", "opened", "turn_ended_after_handoff", 10),
            wake("seq#1", 1, true, 20),
            SessionEvent::proxy_rate_limit_absorbed("req-resumed", 2, 100, 30),
            closed("seq#1", "llm_traffic_succeeded", 31),
            SessionEvent::proxy_rate_limit_absorbed("req-after", 1, 50, 40),
        ]);
        assert_eq!(count(&store, "s1", kind::OVERLOAD_RESUME), 1);
        assert_eq!(
            count(&store, "s1", kind::PROXY_RATE_LIMIT),
            2,
            "the absorbed overloads before the prompt and after the close"
        );
        assert_eq!(total(&store, "s1"), 3);
    }

    /// D6b: an episode closed `abandoned` (it outlived its schedule, or the
    /// recorder that took the recording over found it open) is no resumed
    /// session, and its close ends the window: the session's absorbed
    /// overloads after it count again as their own episodes.
    #[test]
    fn an_abandoned_episode_ends_the_fold_and_does_not_count() {
        let store = fold(&[
            resume("seq#1", "opened", "turn_ended_after_handoff", 10),
            wake("seq#1", 1, true, 20),
            SessionEvent::proxy_rate_limit_absorbed("req-resumed", 1, 50, 25),
            closed("seq#1", "abandoned", 30),
            SessionEvent::proxy_rate_limit_absorbed("req-after", 1, 50, 40),
        ]);
        assert_eq!(count(&store, "s1", kind::OVERLOAD_RESUME), 0);
        assert_eq!(
            count(&store, "s1", kind::PROXY_RATE_LIMIT),
            1,
            "the absorbed overload after the close"
        );
        assert_eq!(total(&store, "s1"), 1);
    }

    /// One derivation replays many sessions: a resumed turn open in one
    /// session folds only that session's absorbed overloads, and the same
    /// episode id in two sessions is two episodes.
    #[test]
    fn a_resume_window_belongs_to_its_session() {
        let a = [
            resume("seq#1", "opened", "turn_ended_after_handoff", 10),
            wake("seq#1", 1, true, 20),
        ];
        let b = [
            SessionEvent::proxy_rate_limit_absorbed("req-b", 1, 50, 25),
            resume("seq#1", "opened", "turn_ended_after_handoff", 30),
            wake("seq#1", 1, true, 31),
            closed("seq#1", "llm_traffic_succeeded", 32),
        ];
        let store = fold_sessions(&[("s1", &a), ("s2", &b)]);
        assert_eq!(total(&store, "s1"), 0, "still resuming");
        assert_eq!(count(&store, "s2", kind::PROXY_RATE_LIMIT), 1);
        assert_eq!(count(&store, "s2", kind::OVERLOAD_RESUME), 1);
    }

    #[test]
    fn distinct_manager_resumes_each_count() {
        let processor = {
            let mut p = MetricProcessor::empty();
            p.register(Box::new(PreventedHaltsDerivation::new()));
            p
        };
        let ctx = SessionContext::new("s1");
        let events = vec![manager_resume(1), manager_resume(5)];
        let mut store = AnalyticsStore::new();
        processor.process(&ctx, &events, &mut store);
        assert_eq!(count(&store, "s1", kind::MANAGER_RESUME), 2);
    }
}

#[cfg(test)]
#[cfg(feature = "otel")]
mod otel_verification {
    //! OpenTelemetry-Observability-Export M3 verification: the prevented-halts
    //! counter, the session span's `ah.anti_halting.recoveries`, and the
    //! resource / token / cost metrics, as an OTLP collector receives them.
    //!
    //! Mocks, and why: the only stand-in is the in-process OTLP/HTTP
    //! collector (`ah_otel::test_support::OtlpHttpReceiver`). The assertions
    //! are about what a collector actually receives — the decoded metric
    //! points and spans of the requests the real exporter sent over a real
    //! socket — and tests have no network or vendor account. It speaks the
    //! real OTLP/HTTP contract with the official protobuf messages. The
    //! events are the real `SessionEvent` constructors the source subsystems
    //! record with; the derivation, the bridge, the scrubbing emitter and the
    //! exporter run unmodified.

    use super::*;
    use crate::otel::{SessionMetricLabels, SessionMetricsBridge};
    use ah_otel::test_support::{OtlpHttpReceiver, ReceivedPoint, TestLog, span_int_attribute};
    use ah_otel::{ContentPolicy, ExportPipeline, SpanKind, SpanRecord, TelemetryEmitter};
    use std::time::Duration;

    fn emitter(receiver: &OtlpHttpReceiver) -> TelemetryEmitter {
        let config = otel_config(receiver.endpoint());
        let settings = ah_otel::ExporterSettings::from_config(&config, |_| None).expect("settings");
        TelemetryEmitter::new(
            ExportPipeline::start(settings).expect("pipeline"),
            ah_otel::TelemetryShield::without_session_secrets(),
            ContentPolicy::default(),
        )
    }

    fn otel_config(endpoint: &str) -> ah_config_types::telemetry::OtelConfig {
        serde_json::from_value(serde_json::json!({
            "enabled": true,
            "endpoint": endpoint,
            "protocol": "otlp-http",
            "scheduled_delay_ms": 50,
            "export_timeout_ms": 5000,
        }))
        .expect("valid [telemetry.otel]")
    }

    fn llm_request(timestamp: u64) -> SessionEvent {
        use ah_rest_api_contract::{
            SessionLlmRequestCapture, SessionLlmRequestEvent, TokenUsage, TokenUsageSource,
        };
        SessionEvent::LlmRequest(SessionLlmRequestEvent {
            model: b"claude-sonnet-4-5".to_vec(),
            message_count: 3,
            response_summary: b"...".to_vec(),
            has_tool_calls: false,
            usage: Some(std::sync::Arc::new(TokenUsage {
                source: TokenUsageSource::ProviderReported,
                input_tokens: Some(1000),
                output_tokens: Some(200),
                cache_read_input_tokens: Some(4000),
                ..TokenUsage::default()
            })),
            serving_credential_account: None,
            is_session_tied: true,
            timestamp,
            capture: Some(std::sync::Arc::new(SessionLlmRequestCapture {
                provider_host: Some(b"api.anthropic.com".to_vec()),
                ..Default::default()
            })),
        })
    }

    fn value(points: &[ReceivedPoint], key: &str, value: &str) -> Option<f64> {
        points
            .iter()
            .find(|p| p.attributes.get(key).map(String::as_str) == Some(value))
            .map(|p| p.value)
    }

    #[tokio::test]
    async fn test_analytics_prevented_halts_and_resource_metrics_export_to_otlp() {
        let mut log = TestLog::new("analytics-prevented-halts-otlp");
        let receiver = OtlpHttpReceiver::start().await;
        let emitter = emitter(&receiver);
        let ctx = SessionContext {
            session_id: "sess-otel".into(),
            role: Some("implementer".into()),
            project_id: None,
            context_window_tokens: None,
        };
        let bridge = SessionMetricsBridge::new(
            emitter.clone(),
            ctx,
            SessionMetricLabels {
                campaign_id: Some("campaign-7".into()),
                team_id: Some("team-a".into()),
                sandbox_type: Some("linux-sandbox".into()),
            },
        );

        // One recovery from each of the five sources, each followed by a
        // retried record of the same episode (the negative control), and a
        // human-answered resume that is no prevented halt at all.
        let events = [
            SessionEvent::proxy_credential_rotated("req-1", "anthropic", "acct-b", 401, 10),
            SessionEvent::proxy_credential_rotated("req-1", "anthropic", "acct-b", 401, 11),
            SessionEvent::proxy_rate_limit_absorbed("req-2", 1, 1000, 12),
            SessionEvent::proxy_rate_limit_absorbed("req-2", 2, 2000, 13),
            SessionEvent::proxy_rate_limit_absorbed("req-2", 3, 3000, 14),
            SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 15),
            SessionEvent::anti_halting_resume_confirmed("iv-1", "interactive", 16),
            SessionEvent::dispatcher_restarted("camp-1", 1, 17),
            SessionEvent::dispatcher_restarted("camp-1", 1, 18),
            SessionEvent::session_resumed(SessionDeliverer::Manager, 19),
            SessionEvent::session_resumed(SessionDeliverer::Manager, 19),
            SessionEvent::session_resumed(SessionDeliverer::Human, 20),
            llm_request(1_792_454_400),
        ];
        let counted: Vec<_> = events.iter().filter_map(|event| bridge.observe(event)).collect();
        log.record("counted", &counted);

        // A two-second sampling window with one CPU-second, 64 KiB read and
        // 4 KiB written.
        let previous = crate::otel::ResourceSample {
            at: std::time::Instant::now(),
            cpu_time_us: 5_000_000,
            read_bytes: 1_000,
            write_bytes: 500,
        };
        let current = crate::otel::ResourceSample {
            at: previous.at + Duration::from_secs(2),
            cpu_time_us: 6_000_000,
            read_bytes: 1_000 + 65_536,
            write_bytes: 500 + 4_096,
        };
        bridge.observe_resource_window(&previous, &current);

        // The session span carries the cumulative count.
        let ids = ah_otel::SessionTraceIds::derive("campaign-7", "sess-otel");
        let mut session = SpanRecord::with_context(
            "ah.session",
            SpanKind::Internal,
            ids.session.clone(),
            Some(ids.campaign.span_id),
        );
        bridge.stamp_session_span(&mut session);
        emitter.emit(session);
        assert!(
            emitter.pipeline().flush(Duration::from_secs(20)).await,
            "flush"
        );

        // --- What the collector received -----------------------------------
        let halts = receiver.latest_points(PREVENTED_HALTS_COUNT.name);
        log.record("ah.prevented_halts.count", &halts);
        // Vacuity guard: five distinct labeled series, one increment each.
        let mut sources: Vec<_> = halts
            .iter()
            .filter_map(|p| p.attributes.get(ATTR_RECOVERY_SOURCE).cloned())
            .collect();
        sources.sort();
        assert_eq!(
            sources,
            [
                "anti_halting_resume",
                "dispatcher_restart",
                "manager_reply",
                "proxy_credential_rotation",
                "proxy_rate_limit_absorb",
            ]
        );
        for point in &halts {
            // Negative control: the retried records of each episode did not
            // increment the exported counter a second (or third) time.
            assert_eq!(point.value, 1.0, "{point:?}");
            assert_eq!((point.kind, point.monotonic), ("sum", true));
            assert_eq!(point.unit, "{recovery}");
            assert_eq!(
                point.attributes.get("ah.role").map(String::as_str),
                Some("implementer")
            );
        }
        let spans = receiver.spans();
        log.record("spans", &spans);
        let session = spans.iter().find(|s| s.name == "ah.session").expect("session span");
        assert_eq!(
            span_int_attribute(session, ATTR_ANTI_HALTING_RECOVERIES),
            Some(5)
        );
        // The bridge reported the same five episodes it exported.
        assert_eq!(counted.len(), 5, "each episode counts once: {counted:?}");

        // Token usage per type, from the derivation's dialect-independent
        // split; the cost from the built-in price table.
        let tokens = receiver.latest_points(crate::otel::TOKEN_USAGE.name);
        log.record("gen_ai.client.token.usage", &tokens);
        assert_eq!(value(&tokens, "gen_ai.token.type", "input"), Some(1000.0));
        assert_eq!(value(&tokens, "gen_ai.token.type", "output"), Some(200.0));
        assert_eq!(
            value(&tokens, "gen_ai.token.type", "cache_read"),
            Some(4000.0)
        );
        assert!(tokens.iter().all(|p| p.kind == "histogram"
            && p.attributes.get("gen_ai.system").map(String::as_str) == Some("anthropic")
            && p.attributes.get("gen_ai.request.model").map(String::as_str)
                == Some("claude-sonnet-4-5")
            && p.attributes.get("ah.campaign_id").map(String::as_str) == Some("campaign-7")));
        let cost = receiver.latest_points(crate::otel::LLM_COST_USD.name);
        log.record("ah.llm.cost.usd", &cost);
        assert_eq!(cost.len(), 1);
        // 1000 × $3/M + 4000 × $0.30/M + 200 × $15/M.
        assert!((cost[0].value - 0.0072).abs() < 1e-9, "{cost:?}");
        assert_eq!(
            cost[0].attributes.get("ah.team_id").map(String::as_str),
            Some("team-a")
        );

        let cpu = receiver.latest_points(crate::otel::SESSION_CPU_UTILIZATION.name);
        log.record("ah.session.cpu.utilization", &cpu);
        assert_eq!(cpu.len(), 1);
        assert!((cpu[0].value - 0.5).abs() < 1e-9, "{cpu:?}");
        assert_eq!(
            cpu[0].attributes.get("ah.sandbox_type").map(String::as_str),
            Some("linux-sandbox")
        );
        let io = receiver.latest_points(crate::otel::SESSION_IO_BYTES.name);
        log.record("ah.session.io.bytes", &io);
        let mut by_direction: Vec<_> = io
            .iter()
            .map(|point| {
                assert_eq!(point.unit, "By");
                assert_eq!(
                    point.attributes.get("ah.session_id").map(String::as_str),
                    Some("sess-otel")
                );
                (
                    point.attributes.get(crate::otel::ATTR_IO_DIRECTION).cloned(),
                    point.value,
                )
            })
            .collect();
        by_direction.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            by_direction,
            vec![
                (Some("read".to_string()), 65_536.0),
                (Some("write".to_string()), 4_096.0)
            ]
        );
    }
}
