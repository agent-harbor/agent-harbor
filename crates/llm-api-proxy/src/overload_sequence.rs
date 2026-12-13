// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The held provider-overload sequences of the sessions a proxy serves
//! (HD-AREQ6, `specs/Halt-Discovery.md` § "Resuming after an overload the
//! proxy could not absorb").
//!
//! Each request (or WebSocket `response.create`) has its own overload budget
//! ([`crate::overload::OverloadRetry`]); when it runs out, or the agent's
//! deadline comes first, the proxy hands the overload back to the agent as a
//! retryable error, and the agent re-sends the request with a fresh budget.
//! One agent turn can therefore be held across many budgets — up to about 90
//! minutes at the default policy against Codex's 30 re-sends. A **sequence**
//! is that whole hold: it opens with the first overload of a request the
//! proxy hands back, carries on through the agent's re-sends, and ends when
//! a successful answer reaches the agent. Another error answering one of the
//! requests does not end it: the agent's turn may have ended on it, but the
//! session has not had an answer since the overload, and when the recorder
//! resumes the turn, that resumed turn's answer is what ends the sequence
//! and closes the recorder's episode.
//!
//! The proxy publishes each delivered hand-off, each such failure and the
//! end of the sequence on its notification socket ([`OverloadHoldData`]). The recorder writes both
//! to the session's AHR file, so the length of a held turn is visible there,
//! and opens an overload-resume episode when the agent's turn ends after a
//! hand-off with no answer since. Nothing here is a prevented halt: the
//! overload reached the agent.
//!
//! Every proxy path reports to the same [`OverloadHoldSequences`] what it
//! delivered for a Responses inference request
//! ([`OverloadHoldSequences::delivered`]), after it delivered it.
//!
//! A sequence is the hold of the session's **main conversation**: the turn
//! whose end the recorder reads. The agent's own word on a request's role
//! ([`takes_part`]) keeps a sub-agent's or a side call's traffic out of it,
//! so a sub-agent or side call that answers while the main turn is handed
//! back does not end the main turn's sequence (and disarm the recorder's
//! trigger), and its hand-off does not open one.
//!
//! Each session also keeps the **probe template** of its latest hand-off
//! ([`OverloadHoldSequences::refresh_probe_template`]): a reduced copy of the
//! handed-back request, with the credentials and the model it went upstream
//! with, which the provider probe the recorder asks for before it resumes
//! the session sends ([`crate::overload_probe`]). It is held in memory only,
//! and dropped when the sequence ends.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::broadcast;

use crate::notification_socket::{
    ExpectedEventRequest, OverloadHoldData, overload_hold_outcomes, overload_hold_phases,
};

/// A hand-off the proxy delivered: the overload of one request (or
/// WebSocket `response.create`) it stopped absorbing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandOff {
    /// Overloads retried for the request before the one handed back.
    pub attempts: u32,
    /// Backoff the request waited.
    pub waited: Duration,
    /// The retry delay handed to the agent, seconds.
    pub retry_after_secs: u64,
    /// When the request's hold began: its first overload. `None` when the
    /// first overload was handed back at once.
    pub hold_started_at: Option<SystemTime>,
}

impl HandOff {
    /// The hand-off a request's retry state describes, with the retry delay
    /// the agent was given.
    pub fn of(retry: &crate::overload::OverloadRetry, retry_after_secs: u64) -> Self {
        Self {
            attempts: retry.attempts(),
            waited: retry.waited(),
            retry_after_secs,
            hold_started_at: retry.hold_started_at(),
        }
    }
}

/// What reached the agent for one Responses inference request, as far as a
/// held sequence is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivered {
    /// The overload hand-off: the sequence opens, or goes on.
    HandOff(HandOff),
    /// An overload rewritten after output was forwarded (an absorbed
    /// overload the agent re-sends itself): neither an answer nor a
    /// hand-off, so an open sequence goes on.
    RewrittenAfterOutput,
    /// A successful answer: an open sequence ends `answered`.
    Answered,
    /// Any other error: an open sequence is told of it (a `failed` notice)
    /// and goes on, until an answer ends it.
    Failed,
}

/// One open sequence.
#[derive(Debug, Clone)]
struct Sequence {
    id: String,
    started_at_ns: u64,
    handoffs: u32,
    /// When the agent turn the sequence now holds began being held: the
    /// sequence's first overload, or, after the recorder reported a new
    /// turn ([`OverloadHoldSequences::turn_started`]), the first overload of
    /// that turn's first request handed back. `None` from the new turn's
    /// report until that hand-off: the turn's requests count from their own
    /// first overload meanwhile.
    turn_started_at_ns: Option<u64>,
}

/// Whether a request with `request_headers` takes part in its session's held
/// sequence: a turn of the main conversation or its compaction, by the role
/// `ah_llm_cost::live_usage::classify_request_role` reads from the agent's
/// own headers (Codex's `x-openai-subagent`, and the `thread_source` of its
/// `x-codex-turn-metadata`, the only mark of its TUI's title call). A
/// sub-agent's request and an auxiliary side call (Codex's
/// `memory_consolidation`, `guardian`, its title call) do not: they run
/// beside the main turn, and their answers say nothing about it. The
/// side-call catalogue, which reads the request body, is not consulted:
/// Codex marks its side calls in those headers, and a request it does not
/// mark is taken as the main conversation's.
pub fn takes_part(request_headers: &[(String, String)]) -> bool {
    use ah_llm_cost::live_usage::{RequestRole, classify_request_role};
    matches!(
        classify_request_role(request_headers, "", None),
        RequestRole::Main | RequestRole::Compaction
    )
}

/// The open held sequences, by session. Cloning shares them.
///
/// Keyed by the session id the notification carries: the MITM knows its
/// session (`ah_session_id`); the request-rewriting proxy publishes with no
/// session id, as it does its absorbed overloads, because its notification
/// socket belongs to the one recorder that launched it.
#[derive(Debug, Clone, Default)]
pub struct OverloadHoldSequences {
    state: Arc<Mutex<SessionsState>>,
}

/// What [`OverloadHoldSequences`] holds, by session.
#[derive(Debug, Default)]
struct SessionsState {
    /// The open sequences.
    open: HashMap<String, Sequence>,
    /// The probe template of each session's latest hand-off. Kept beside
    /// the sequence rather than in it, because the request-rewriting proxy
    /// learns the template while it serves the request and publishes the
    /// hand-off (which opens the sequence) only after the answer is relayed.
    probe_templates: HashMap<String, Arc<crate::overload_probe::ProbeTemplate>>,
}

/// [`OverloadHoldSequences::probe_template`] found no open sequence of that
/// id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoSequence;

impl OverloadHoldSequences {
    /// Record what reached the agent for one Responses inference request of
    /// `session`, sent with `request_headers`, over `transport` (one of
    /// [`crate::notification_socket::overload_hold_transports`]), and return
    /// the notice to publish: one per hand-off, one per other error while a
    /// sequence is open (which leaves it open), and one when an answer ends
    /// it. `None` when there is nothing to tell: no sequence is open for an
    /// answer or an error, or the request does not [take part](takes_part).
    pub fn delivered(
        &self,
        session: &str,
        request_headers: &[(String, String)],
        transport: u8,
        delivered: Delivered,
        now: SystemTime,
    ) -> Option<OverloadHoldData> {
        if !takes_part(request_headers) {
            return None;
        }
        let now_ns = unix_ns(now);
        let mut state = self.lock();
        let SessionsState {
            open,
            probe_templates,
        } = &mut *state;
        let notice = |sequence: &Sequence, phase: u8, outcome: u8| OverloadHoldData {
            session_id: session.as_bytes().to_vec(),
            sequence_id: sequence.id.clone().into_bytes(),
            phase,
            outcome,
            transport,
            handoffs: sequence.handoffs,
            sequence_started_at_ns: sequence.started_at_ns,
            sent_at_ns: now_ns,
            ..OverloadHoldData::default()
        };
        match delivered {
            Delivered::HandOff(handoff) => {
                // The handed-back request's hold began with its first
                // overload.
                let request_held_since =
                    handoff.hold_started_at.map_or(now_ns, unix_ns).min(now_ns);
                let sequence = open.entry(session.to_string()).or_insert_with(|| Sequence {
                    id: uuid::Uuid::now_v7().to_string(),
                    started_at_ns: request_held_since,
                    handoffs: 0,
                    turn_started_at_ns: Some(request_held_since),
                });
                // A new turn's first hand-off: its re-sends count from here.
                sequence.turn_started_at_ns.get_or_insert(request_held_since);
                sequence.handoffs = sequence.handoffs.saturating_add(1);
                Some(OverloadHoldData {
                    session_id: session.as_bytes().to_vec(),
                    sequence_id: sequence.id.clone().into_bytes(),
                    phase: overload_hold_phases::HANDED_OFF,
                    outcome: 0,
                    transport,
                    attempts: handoff.attempts,
                    waited_ms: u64::try_from(handoff.waited.as_millis()).unwrap_or(u64::MAX),
                    retry_after_secs: handoff.retry_after_secs,
                    handoffs: sequence.handoffs,
                    sequence_started_at_ns: sequence.started_at_ns,
                    sent_at_ns: now_ns,
                })
            }
            Delivered::RewrittenAfterOutput => None,
            Delivered::Answered => open.remove(session).map(|sequence| {
                // The session is answering again: nothing is left to probe.
                probe_templates.remove(session);
                notice(
                    &sequence,
                    overload_hold_phases::ENDED,
                    overload_hold_outcomes::ANSWERED,
                )
            }),
            // The sequence stays open: only an answer ends it.
            Delivered::Failed => open
                .get(session)
                .map(|sequence| notice(sequence, overload_hold_phases::FAILED, 0)),
        }
    }

    /// When the agent turn the open held sequence of `session` holds began
    /// being held (the sequence's first overload, or that of the first
    /// request handed back since the recorder reported a new turn,
    /// [`Self::turn_started`]), for a request sent with `request_headers`
    /// that [takes part](takes_part) in it: the cap on one turn's total
    /// hold counts from it
    /// ([`crate::overload::OverloadRetry::in_turn_held_since`], HD-AREQ7).
    /// `None` when no sequence is open, the request does not take part, or
    /// a new turn was reported and none of its requests was handed back
    /// yet: the request then counts from its own first overload.
    pub fn held_since(
        &self,
        session: &str,
        request_headers: &[(String, String)],
    ) -> Option<SystemTime> {
        if !takes_part(request_headers) {
            return None;
        }
        self.lock()
            .open
            .get(session)
            .and_then(|sequence| sequence.turn_started_at_ns)
            .map(|started_ns| UNIX_EPOCH + Duration::from_nanos(started_ns))
    }

    /// The recorder began a new agent turn (it typed its resume prompt, or a
    /// human typed) while the open sequence `sequence_id` holds its
    /// session: restart the sequence's turn hold, so the new turn is held
    /// under the whole cap (HD-AREQ7 per turn, `specs/Halt-Discovery.md` →
    /// "Each turn has the whole cap"). The sequence itself, and the held
    /// time its notices report, run on. `false` when no sequence of that id
    /// is open.
    pub fn turn_started(&self, sequence_id: &str) -> bool {
        let mut state = self.lock();
        let Some(sequence) = state.open.values_mut().find(|sequence| sequence.id == sequence_id)
        else {
            return false;
        };
        sequence.turn_started_at_ns = None;
        true
    }

    /// Keep `template` as the probe template of `session`'s latest hand-off,
    /// replacing the one before, when the request sent with
    /// `request_headers` [takes part](takes_part). Each proxy path calls it
    /// for a hand-off, before it reports the hand-off to [`Self::delivered`],
    /// so a recorder's probe of the sequence uses the request the provider
    /// last refused: its model, instructions and credentials. Held in memory
    /// only; dropped when the sequence ends.
    pub fn refresh_probe_template(
        &self,
        session: &str,
        request_headers: &[(String, String)],
        template: crate::overload_probe::ProbeTemplate,
    ) {
        if !takes_part(request_headers) {
            return;
        }
        self.lock().probe_templates.insert(session.to_string(), Arc::new(template));
    }

    /// The probe template of the open sequence `sequence_id`, in whichever
    /// session it is: `Ok(None)` when it is open but no template could be
    /// kept for it (a hand-off whose request the proxy could not reduce, or
    /// a provider path it cannot probe), and [`NoSequence`] when no sequence
    /// of that id is open (it ended, or the proxy restarted).
    pub fn probe_template(
        &self,
        sequence_id: &str,
    ) -> Result<Option<Arc<crate::overload_probe::ProbeTemplate>>, NoSequence> {
        let state = self.lock();
        let session = state
            .open
            .iter()
            .find(|(_, sequence)| sequence.id == sequence_id)
            .map(|(session, _)| session)
            .ok_or(NoSequence)?;
        Ok(state.probe_templates.get(session).cloned())
    }

    /// The state, locked. A poisoned lock still holds consistent data: every
    /// update is a single insert or remove.
    fn lock(&self) -> std::sync::MutexGuard<'_, SessionsState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// [`Self::delivered`] at the current time, published on `tx` (when
    /// there is one) for the recorder.
    pub fn publish(
        &self,
        tx: Option<&broadcast::Sender<ExpectedEventRequest>>,
        session: &str,
        request_headers: &[(String, String)],
        transport: u8,
        delivered: Delivered,
    ) {
        let Some(notice) = self.delivered(
            session,
            request_headers,
            transport,
            delivered,
            SystemTime::now(),
        ) else {
            return;
        };
        let Some(tx) = tx else {
            return;
        };
        if let Err(error) = crate::notification_socket::send_overload_hold_event(tx, notice) {
            tracing::warn!(%error, "Could not publish the overload hand-off notification");
        }
    }
}

/// `at` as nanoseconds since the Unix epoch (0 before it).
fn unix_ns(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    //! The sequence rules, on the real tracker with explicit times. No mocks.

    use super::*;
    use crate::notification_socket::overload_hold_transports as transports;

    fn handoff(attempts: u32, hold_started_at: Option<SystemTime>) -> Delivered {
        Delivered::HandOff(HandOff {
            attempts,
            waited: Duration::from_millis(50),
            retry_after_secs: 1,
            hold_started_at,
        })
    }

    /// Hand-offs of one turn's re-sends share a sequence that began with the
    /// first overload of the first handed-off request; the answer that
    /// follows ends it, once, with the whole held time.
    #[test]
    fn handoffs_share_a_sequence_until_the_answer_ends_it() {
        let sequences = OverloadHoldSequences::default();
        let t0 = UNIX_EPOCH + Duration::from_secs(1_000);
        let first = sequences
            .delivered(
                "s",
                &[],
                transports::MITM_HTTP,
                handoff(1, Some(t0)),
                t0 + Duration::from_secs(181),
            )
            .expect("hand-off notice");
        assert_eq!(first.phase, overload_hold_phases::HANDED_OFF);
        assert_eq!(first.handoffs, 1);
        assert_eq!(first.attempts, 1);
        assert_eq!(first.waited_ms, 50);
        assert_eq!(first.held_ms(), 181_000);
        let second = sequences
            .delivered(
                "s",
                &[],
                transports::MITM_HTTP,
                handoff(10, Some(t0 + Duration::from_secs(182))),
                t0 + Duration::from_secs(363),
            )
            .expect("second hand-off notice");
        assert_eq!(
            second.sequence_id, first.sequence_id,
            "one sequence per turn"
        );
        assert_eq!(second.handoffs, 2);
        assert_eq!(second.held_ms(), 363_000, "held since the first overload");
        assert_eq!(
            sequences.delivered(
                "s",
                &[],
                transports::MITM_HTTP,
                Delivered::RewrittenAfterOutput,
                t0 + Duration::from_secs(364),
            ),
            None,
            "an overload the agent re-sends itself does not end the sequence"
        );
        let ended = sequences
            .delivered(
                "s",
                &[],
                transports::MITM_HTTP,
                Delivered::Answered,
                t0 + Duration::from_secs(400),
            )
            .expect("end notice");
        assert_eq!(ended.phase, overload_hold_phases::ENDED);
        assert_eq!(ended.outcome, overload_hold_outcomes::ANSWERED);
        assert_eq!(ended.sequence_id, first.sequence_id);
        assert_eq!(ended.handoffs, 2);
        assert_eq!(ended.held_ms(), 400_000);
        assert_eq!(
            sequences.delivered(
                "s",
                &[],
                transports::MITM_HTTP,
                Delivered::Answered,
                t0 + Duration::from_secs(401)
            ),
            None,
            "an answer with no open sequence publishes nothing"
        );
        let next = sequences
            .delivered(
                "s",
                &[],
                transports::MITM_HTTP,
                handoff(1, None),
                t0 + Duration::from_secs(500),
            )
            .expect("a later hand-off");
        assert_ne!(
            next.sequence_id, first.sequence_id,
            "a later stop is a new sequence"
        );
        assert_eq!(next.held_ms(), 0, "handed back at once: held from now");
    }

    /// The open sequence's start is when the turn's hold began, for the
    /// main conversation's requests only, and only while it is open.
    #[test]
    fn held_since_is_the_open_sequence_start_of_the_main_conversation() {
        let sequences = OverloadHoldSequences::default();
        let t0 = UNIX_EPOCH + Duration::from_secs(1_000);
        assert_eq!(sequences.held_since("s", &[]), None, "nothing open");
        sequences.delivered(
            "s",
            &[],
            transports::MITM_HTTP,
            handoff(3, Some(t0)),
            t0 + Duration::from_secs(181),
        );
        assert_eq!(sequences.held_since("s", &[]), Some(t0));
        assert_eq!(sequences.held_since("other", &[]), None, "per session");
        let side_call = [("x-openai-subagent".to_string(), "review".to_string())];
        assert_eq!(
            sequences.held_since("s", &side_call),
            None,
            "a sub-agent's request is not held as part of the main turn"
        );
        sequences.delivered(
            "s",
            &[],
            transports::MITM_HTTP,
            Delivered::Answered,
            t0 + Duration::from_secs(200),
        );
        assert_eq!(sequences.held_since("s", &[]), None, "the answer ended it");
    }

    /// D6b (HD-AREQ7 per turn, anti-halting-mgr, 2026-12-09): a new turn
    /// the recorder began restarts the turn hold of the sequence it names.
    /// The new turn's first request counts from its own first overload, and
    /// once that request is handed back its re-sends count from there, while
    /// the sequence itself, and the held time its notices name, run on from
    /// the first overload. An unknown or ended sequence restarts nothing.
    #[test]
    fn a_new_turn_restarts_the_turn_hold_of_its_sequence() {
        let sequences = OverloadHoldSequences::default();
        let t0 = UNIX_EPOCH + Duration::from_secs(1_000);
        let first = sequences
            .delivered(
                "s",
                &[],
                transports::MITM_HTTP,
                handoff(3, Some(t0)),
                t0 + Duration::from_secs(181),
            )
            .expect("hand-off notice");
        let id = String::from_utf8(first.sequence_id.clone()).expect("utf-8");
        assert_eq!(sequences.held_since("s", &[]), Some(t0));
        assert!(sequences.turn_started(&id));
        assert_eq!(
            sequences.held_since("s", &[]),
            None,
            "the new turn's first request counts from its own first overload"
        );
        let t1 = t0 + Duration::from_secs(3_600);
        let next = sequences
            .delivered(
                "s",
                &[],
                transports::MITM_HTTP,
                handoff(1, Some(t1)),
                t1 + Duration::from_secs(10),
            )
            .expect("the new turn's hand-off");
        assert_eq!(next.sequence_id, first.sequence_id, "the same sequence");
        assert_eq!(next.handoffs, 2);
        assert_eq!(
            next.held_ms(),
            3_610_000,
            "the sequence is held since its first overload"
        );
        assert_eq!(
            sequences.held_since("s", &[]),
            Some(t1),
            "the new turn's re-sends count from its first overload"
        );
        // A re-send of the same turn handed back in its turn: the turn's
        // re-sends still count together from that first overload.
        let t2 = t1 + Duration::from_secs(60);
        sequences.delivered(
            "s",
            &[],
            transports::MITM_HTTP,
            handoff(1, Some(t2)),
            t2 + Duration::from_secs(1),
        );
        assert_eq!(
            sequences.held_since("s", &[]),
            Some(t1),
            "a re-send's hand-off does not restart the turn"
        );
        assert!(!sequences.turn_started("unknown"));
        sequences.delivered(
            "s",
            &[],
            transports::MITM_HTTP,
            Delivered::Answered,
            t1 + Duration::from_secs(20),
        );
        assert!(!sequences.turn_started(&id), "the answer ended it");
    }

    /// A sub-agent's or a side call's request neither opens, extends nor ends
    /// the main conversation's sequence; a compaction is part of it.
    #[test]
    fn only_the_main_conversation_takes_part() {
        let sequences = OverloadHoldSequences::default();
        let now = UNIX_EPOCH + Duration::from_secs(3_000);
        let role = |value: &str| vec![("x-openai-subagent".to_string(), value.to_string())];
        for side in ["collab_spawn", "review", "memory_consolidation", "guardian"] {
            assert_eq!(
                sequences.delivered(
                    "s",
                    &role(side),
                    transports::MITM_HTTP,
                    handoff(1, Some(now)),
                    now
                ),
                None,
                "{side}: no sequence of its own"
            );
        }
        let main = sequences
            .delivered("s", &[], transports::MITM_HTTP, handoff(1, Some(now)), now)
            .expect("the main turn's hand-off");
        assert_eq!(main.handoffs, 1, "the side hand-offs were not counted");
        for side in ["collab_spawn", "guardian"] {
            assert_eq!(
                sequences.delivered(
                    "s",
                    &role(side),
                    transports::MITM_HTTP,
                    Delivered::Answered,
                    now
                ),
                None,
                "{side}: its answer does not end the main turn's sequence"
            );
        }
        let compaction = sequences
            .delivered(
                "s",
                &role("compact"),
                transports::MITM_HTTP,
                handoff(1, Some(now)),
                now,
            )
            .expect("a compaction's hand-off");
        assert_eq!(compaction.sequence_id, main.sequence_id);
        assert_eq!(compaction.handoffs, 2);
        let ended = sequences
            .delivered("s", &[], transports::MITM_HTTP, Delivered::Answered, now)
            .expect("the main turn's answer ends it");
        assert_eq!(ended.sequence_id, main.sequence_id);
    }

    /// Another error answering the held turn does not end the sequence: the
    /// proxy publishes it as a `failed` notice naming the sequence, and the
    /// sequence stays open, so the next answer of the main conversation (a
    /// resumed turn's) ends it `answered` and a later hand-off counts in it
    /// (`specs/Halt-Discovery.md` → "What cancels it"). Sessions are apart.
    #[test]
    fn a_failure_leaves_the_sequence_open_and_sessions_are_apart() {
        let sequences = OverloadHoldSequences::default();
        let t0 = UNIX_EPOCH + Duration::from_secs(2_000);
        let a = sequences
            .delivered(
                "a",
                &[],
                transports::REWRITING_HTTP,
                handoff(2, Some(t0)),
                t0,
            )
            .expect("a");
        let b = sequences
            .delivered(
                "b",
                &[],
                transports::REWRITING_HTTP,
                handoff(2, Some(t0)),
                t0,
            )
            .expect("b");
        assert_ne!(a.sequence_id, b.sequence_id);
        let failed = sequences
            .delivered(
                "a",
                &[],
                transports::REWRITING_HTTP,
                Delivered::Failed,
                t0 + Duration::from_secs(1),
            )
            .expect("the failure is published");
        assert_eq!(failed.phase, overload_hold_phases::FAILED);
        assert_eq!(failed.sequence_id, a.sequence_id);
        assert_eq!(failed.handoffs, 1);
        assert_eq!(failed.held_ms(), 1_000);
        let again = sequences
            .delivered(
                "a",
                &[],
                transports::REWRITING_HTTP,
                handoff(1, None),
                t0 + Duration::from_secs(5),
            )
            .expect("a later hand-off");
        assert_eq!(
            (again.sequence_id.as_slice(), again.handoffs),
            (a.sequence_id.as_slice(), 2),
            "the failure did not end the sequence"
        );
        let ended = sequences
            .delivered(
                "a",
                &[],
                transports::REWRITING_HTTP,
                Delivered::Answered,
                t0 + Duration::from_secs(9),
            )
            .expect("the answer ends it");
        assert_eq!(ended.phase, overload_hold_phases::ENDED);
        assert_eq!(ended.outcome, overload_hold_outcomes::ANSWERED);
        assert_eq!(ended.sequence_id, a.sequence_id);
        assert_eq!(ended.held_ms(), 9_000, "held since the first overload");
        assert_eq!(
            sequences.delivered(
                "a",
                &[],
                transports::REWRITING_HTTP,
                Delivered::Failed,
                t0 + Duration::from_secs(10)
            ),
            None,
            "a failure with no open sequence publishes nothing"
        );
        // A failure straight after the hand-off, then the answer alone: the
        // answer still ends the sequence the failure left open.
        let failed_b = sequences
            .delivered("b", &[], transports::REWRITING_HTTP, Delivered::Failed, t0)
            .expect("b fails");
        assert_eq!(failed_b.sequence_id, b.sequence_id);
        let ended_b = sequences
            .delivered(
                "b",
                &[],
                transports::REWRITING_HTTP,
                Delivered::Answered,
                t0,
            )
            .expect("b's answer ends it");
        assert_eq!(ended_b.sequence_id, b.sequence_id);
        assert_eq!(ended_b.phase, overload_hold_phases::ENDED);
    }

    /// Codex's TUI title call is a thread of its own, marked only by the
    /// `thread_source` of its `x-codex-turn-metadata` header (`system` on
    /// 0.154.0, `thread_title` on 0.167.1; the values as captured from each
    /// version's TUI on gpu-server-002, 2026-12-06). Its answer, which comes
    /// while the main turn is handed back, does not end the main turn's
    /// sequence, and its hand-off opens none. The main turn's requests, with
    /// `thread_source` `user`, take part.
    #[test]
    fn a_codex_title_call_marked_only_in_its_turn_metadata_does_not_take_part() {
        let metadata = |user_agent: &str, value: &str| {
            vec![
                ("user-agent".to_string(), user_agent.to_string()),
                ("x-codex-turn-metadata".to_string(), value.to_string()),
            ]
        };
        const UA_0154: &str =
            "codex-tui/0.154.0 (NixOS 26.5.0; x86_64) xterm-256color (codex-tui; 0.154.0)";
        const UA_0167: &str =
            "codex-tui/0.167.1 (NixOS 26.5.0; x86_64) xterm-256color (codex-tui; 0.167.1)";
        let title_0154 = metadata(
            UA_0154,
            r#"{"installation_id":"0b85cb47-42be-4c41-827e-d84c5eefb252","session_id":"01a24a75-7908-7c83-99ca-90fd5a2a5119","thread_id":"01a24a75-7908-7c83-99ca-90fd5a2a5119","agent_name":"/root","turn_id":"01a24a75-7944-71b0-8382-db43f99f8eea","window_id":"01a24a75-7908-7c83-99ca-90fd5a2a5119:0","window_number":0,"context_window_id":"01a24a75-7908-7c83-99ca-910b56203ff3","request_kind":"turn","root_turn_id":"01a24a75-7944-71b0-8382-db43f99f8eea","thread_source":"system","sandbox":"seccomp","sandbox_mode":"read-only","auto_review_enabled":false,"node_repl_auto_review_required":false,"node_repl_disabled":false,"turn_started_at_unix_ms":1796545542472}"#,
        );
        let title_0167 = metadata(
            UA_0167,
            r#"{"installation_id":"b94b53df-dada-44d2-bc0a-0cabc33ef364","session_id":"01a24a75-f60c-74a2-9a79-c48bd21cb14e","thread_id":"01a24a75-f60c-74a2-9a79-c48bd21cb14e","agent_name":"/root","turn_id":"01a24a75-f63f-7380-b275-ddce50f4fd74","window_id":"01a24a75-f60c-74a2-9a79-c48bd21cb14e:0","window_number":0,"context_window_id":"01a24a75-f616-7d20-af5e-bd7b7a9d9ddf","request_kind":"turn","history_initialization":"new","root_turn_id":"01a24a75-f63f-7380-b275-ddce50f4fd74","thread_source":"thread_title","sandbox":"seccomp","sandbox_mode":"read-only","auto_review_enabled":false,"node_repl_auto_review_required":false,"node_repl_disabled":false,"turn_started_at_unix_ms":1796545574465,"analytics_enabled":true,"model":"gpt-5.1-codex"}"#,
        );
        let main_0154 = metadata(
            UA_0154,
            r#"{"installation_id":"0b85cb47-42be-4c41-827e-d84c5eefb252","session_id":"01a24a75-76fb-7571-bd1e-76205e31833c","thread_id":"01a24a75-76fb-7571-bd1e-76205e31833c","agent_name":"/root","turn_id":"01a24a75-77fc-7b01-b1b9-2b063aaa8db3","window_id":"01a24a75-76fb-7571-bd1e-76205e31833c:0","window_number":0,"context_window_id":"01a24a75-76fb-7571-bd1e-7633de37992f","request_kind":"turn","root_turn_id":"01a24a75-77fc-7b01-b1b9-2b063aaa8db3","thread_source":"user","sandbox":"none","sandbox_mode":"danger-full-access","auto_review_enabled":false,"node_repl_auto_review_required":false,"node_repl_disabled":false,"turn_started_at_unix_ms":1796545542157}"#,
        );
        let main_0167 = metadata(
            UA_0167,
            r#"{"installation_id":"b94b53df-dada-44d2-bc0a-0cabc33ef364","session_id":"01a24a75-f3e9-75e0-b5da-52241d43dc87","thread_id":"01a24a75-f3e9-75e0-b5da-52241d43dc87","agent_name":"/root","turn_id":"01a24a75-f507-7973-8f19-92c29f3aeb9c","window_id":"01a24a75-f3e9-75e0-b5da-52241d43dc87:0","window_number":0,"context_window_id":"01a24a75-f424-7772-975f-278a89b22f64","request_kind":"turn","history_initialization":"new","root_turn_id":"01a24a75-f507-7973-8f19-92c29f3aeb9c","thread_source":"user","turn_trigger":"user","sandbox":"none","sandbox_mode":"danger-full-access","auto_review_enabled":false,"node_repl_auto_review_required":false,"node_repl_disabled":false,"turn_started_at_unix_ms":1796545574171,"analytics_enabled":true,"model":"gpt-5.1-codex"}"#,
        );
        let now = UNIX_EPOCH + Duration::from_secs(4_000);
        for (version, main, title) in [
            ("0.154.0", &main_0154, &title_0154),
            ("0.167.1", &main_0167, &title_0167),
        ] {
            assert!(takes_part(main), "{version}: the main turn takes part");
            assert!(!takes_part(title), "{version}: the title call does not");
            let sequences = OverloadHoldSequences::default();
            assert_eq!(
                sequences.delivered(
                    "s",
                    title,
                    transports::REWRITING_HTTP,
                    handoff(1, None),
                    now
                ),
                None,
                "{version}: the title call's hand-off opens no sequence"
            );
            let opened = sequences
                .delivered("s", main, transports::REWRITING_HTTP, handoff(1, None), now)
                .expect("the main turn's hand-off");
            assert_eq!(
                sequences.delivered(
                    "s",
                    title,
                    transports::REWRITING_HTTP,
                    Delivered::Answered,
                    now
                ),
                None,
                "{version}: the title call's answer does not end the main turn's sequence"
            );
            let ended = sequences
                .delivered(
                    "s",
                    main,
                    transports::REWRITING_HTTP,
                    Delivered::Answered,
                    now,
                )
                .expect("the main turn's answer ends it");
            assert_eq!(ended.sequence_id, opened.sequence_id, "{version}");
        }
    }
}
