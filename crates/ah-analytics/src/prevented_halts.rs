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
//!    loop-driver dispatcher restart, anti-halting resume-confirmed, and the
//!    existing `SessionResumed{deliverer=Manager}` lifecycle event), and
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
use ah_rest_api_contract::{SessionDeliverer, SessionEvent};
use std::collections::HashSet;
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
    /// Seen dedup keys, `"kind\u{1f}k1\u{1f}k2…"`. A `PreventedHalt` counter is
    /// incremented only the first time a key is seen.
    seen: Mutex<HashSet<String>>,
}

impl PreventedHaltsDerivation {
    /// Construct a fresh derivation with an empty dedup set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record one episode of `kind` identified by `dedup_key`, incrementing the
    /// per-session `PreventedHalt` counter only on the first sighting of the key.
    /// Returns `true` when this call counted a new episode (first sighting).
    fn count_episode(
        &self,
        ctx: &SessionContext,
        kind: &'static str,
        dedup_key: &str,
        store: &mut AnalyticsStore,
    ) -> bool {
        // The session id is part of every dedup key (the spec keys are all
        // `(session_id, …)`), so cross-session episodes never collide.
        let full_key = format!("{kind}\u{1f}{}\u{1f}{dedup_key}", ctx.session_id);
        let is_new = {
            let mut seen = match self.seen.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            seen.insert(full_key)
        };
        if is_new {
            store.add_counter(
                Scope::Session(ctx.session_id.clone()),
                Metric::PreventedHalt,
                format!("kind={kind}"),
                1,
            );
        }
        is_new
    }
}

impl Derivation for PreventedHaltsDerivation {
    fn name(&self) -> &'static str {
        "prevented_halts"
    }

    fn observe(&self, ctx: &SessionContext, event: &SessionEvent, store: &mut AnalyticsStore) {
        match event {
            // Credential rotation succeeded — dedup
            // `(session_id, upstream_request_id, account_rotated_to)`.
            SessionEvent::ProxyCredentialRotated(e) => {
                let key = format!(
                    "{}\u{1f}{}",
                    String::from_utf8_lossy(&e.upstream_request_id),
                    String::from_utf8_lossy(&e.account_rotated_to),
                );
                self.count_episode(ctx, kind::PROXY_ROTATION, &key, store);
            }
            // Rate-limit absorbed — dedup `(session_id, upstream_request_id)`;
            // every retry of one request records the same id and folds into one.
            SessionEvent::ProxyRateLimitAbsorbed(e) => {
                let key = String::from_utf8_lossy(&e.upstream_request_id).to_string();
                self.count_episode(ctx, kind::PROXY_RATE_LIMIT, &key, store);
            }
            // Dispatcher restarted — dedup `(session_id, campaign_id, restart_seq)`.
            SessionEvent::DispatcherRestarted(e) => {
                let key = format!(
                    "{}\u{1f}{}",
                    String::from_utf8_lossy(&e.campaign_id),
                    e.restart_seq,
                );
                self.count_episode(ctx, kind::DISPATCHER_RESTART, &key, store);
            }
            // Anti-halting intervention resumed progress — dedup
            // `(session_id, intervention_id)`; one count per stall incident.
            SessionEvent::AntiHaltingResumeConfirmed(e) => {
                let key = String::from_utf8_lossy(&e.intervention_id).to_string();
                self.count_episode(ctx, kind::ANTI_HALTING, &key, store);
            }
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
                self.count_episode(ctx, kind::MANAGER_RESUME, &e.timestamp.to_string(), store);
            }
            _ => {}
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
