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
//! an answer that is not a hand-off reaches the agent.
//!
//! The proxy publishes each delivered hand-off and the end of the sequence on
//! its notification socket ([`OverloadHoldData`]). The recorder writes both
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
//! so a sub-agent that answers while the main turn is handed back does not
//! end the main turn's sequence (and disarm the recorder's trigger), and a
//! sub-agent's hand-off does not open one.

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
    /// Any other error: an open sequence ends `failed`.
    Failed,
}

/// One open sequence.
#[derive(Debug, Clone)]
struct Sequence {
    id: String,
    started_at_ns: u64,
    handoffs: u32,
}

/// Whether a request with `request_headers` takes part in its session's held
/// sequence: a turn of the main conversation or its compaction, by the role
/// `ah_llm_cost::live_usage::classify_request_role` reads from the agent's
/// own headers (Codex's `x-openai-subagent`). A sub-agent's request and an
/// auxiliary side call (Codex's `memory_consolidation`, `guardian`) do not:
/// they run beside the main turn, and their answers say nothing about it.
/// The side-call catalogue, which reads the request body, is not consulted:
/// Codex marks its side calls in that header, and a request it does not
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
    open: Arc<Mutex<HashMap<String, Sequence>>>,
}

impl OverloadHoldSequences {
    /// Record what reached the agent for one Responses inference request of
    /// `session`, sent with `request_headers`, over `transport` (one of
    /// [`crate::notification_socket::overload_hold_transports`]), and return
    /// the notice to publish: one per hand-off, and one when an open
    /// sequence ends. `None` when the delivery changes no sequence, which a
    /// request that does not [take part](takes_part) never does.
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
        // A poisoned lock still holds consistent data: every update below is
        // a single insert or remove.
        let mut open = self.open.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let ended = |sequence: Sequence, outcome: u8| OverloadHoldData {
            session_id: session.as_bytes().to_vec(),
            sequence_id: sequence.id.into_bytes(),
            phase: overload_hold_phases::ENDED,
            outcome,
            transport,
            handoffs: sequence.handoffs,
            sequence_started_at_ns: sequence.started_at_ns,
            sent_at_ns: now_ns,
            ..OverloadHoldData::default()
        };
        match delivered {
            Delivered::HandOff(handoff) => {
                let sequence = open.entry(session.to_string()).or_insert_with(|| Sequence {
                    id: uuid::Uuid::now_v7().to_string(),
                    // The sequence began with this request's first overload.
                    started_at_ns: handoff.hold_started_at.map_or(now_ns, unix_ns).min(now_ns),
                    handoffs: 0,
                });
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
            Delivered::Answered => open
                .remove(session)
                .map(|sequence| ended(sequence, overload_hold_outcomes::ANSWERED)),
            Delivered::Failed => open
                .remove(session)
                .map(|sequence| ended(sequence, overload_hold_outcomes::FAILED)),
        }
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

    /// Another error ends the sequence `failed`, and sessions are apart.
    #[test]
    fn a_failure_ends_the_sequence_and_sessions_are_apart() {
        let sequences = OverloadHoldSequences::default();
        let now = UNIX_EPOCH + Duration::from_secs(2_000);
        let a = sequences
            .delivered(
                "a",
                &[],
                transports::REWRITING_HTTP,
                handoff(2, Some(now)),
                now,
            )
            .expect("a");
        let b = sequences
            .delivered(
                "b",
                &[],
                transports::REWRITING_HTTP,
                handoff(2, Some(now)),
                now,
            )
            .expect("b");
        assert_ne!(a.sequence_id, b.sequence_id);
        let failed = sequences
            .delivered("a", &[], transports::REWRITING_HTTP, Delivered::Failed, now)
            .expect("a ends");
        assert_eq!(failed.outcome, overload_hold_outcomes::FAILED);
        assert_eq!(failed.sequence_id, a.sequence_id);
        let b_again = sequences
            .delivered("b", &[], transports::REWRITING_HTTP, handoff(2, None), now)
            .expect("b goes on");
        assert_eq!(b_again.sequence_id, b.sequence_id);
        assert_eq!(b_again.handoffs, 2);
    }
}
