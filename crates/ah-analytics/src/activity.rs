// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session Activity Model — idle / non-idle / turn interval reconstruction.
//!
//! Implements the model defined in `specs/Session-Analytics.md`
//! §"Session Activity Model (idle, non-idle, turn)" from the canonical
//! Session-Lifecycle M3 events (`SessionStarted` / `SessionAwaitingInput` /
//! `SessionResumed{deliverer}` / `SessionEnded`) carried on the recorded
//! [`ah_rest_api_contract::SessionEvent`] stream.
//!
//! Key rules (from the spec and the MDM-M1 prerequisite):
//!
//! - The session is **idle** from a `SessionAwaitingInput` until the *next*
//!   resume — but **only** when that resume is delivered by a **human**. If the
//!   Manager resolves the wait (`SessionResumed{deliverer=Manager}`), the
//!   session is treated as *never having gone idle*: the awaiting→resumed span
//!   is folded into non-idle active time and the turn is *not* closed.
//! - A **turn** opens at `SessionStarted` (or when a human resumes the session
//!   after an idle interval) and closes at the next `SessionAwaitingInput` that
//!   is subsequently resolved by a human (or at `SessionEnded`). A
//!   Manager-driven continuation does not close a turn, so a turn may span
//!   several Manager exchanges.
//! - `TurnComplete` is an *LLM* turn, not the human-input turn modelled here,
//!   and is deliberately ignored by this reconstruction.

use ah_rest_api_contract::{SessionDeliverer, SessionEvent};

/// A reconstructed interval of session activity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interval {
    /// Inclusive start timestamp (unix seconds).
    pub start: u64,
    /// Exclusive end timestamp (unix seconds).
    pub end: u64,
}

impl Interval {
    /// Duration in seconds (saturating).
    pub fn duration_secs(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }
}

/// The reconstructed activity timeline for a single session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionActivity {
    /// Turns: non-idle spans of one round of work.
    pub turns: Vec<Interval>,
    /// Idle intervals: waits ended by a human (or still open at session end are
    /// dropped as non-responses — see [`crate::feedback`]).
    pub idle: Vec<Interval>,
    /// Non-idle intervals (union of turns; a Manager-resolved wait is absorbed
    /// into the enclosing turn, so this equals `turns`).
    pub non_idle: Vec<Interval>,
}

impl SessionActivity {
    /// Total non-idle (active) time across the session, seconds.
    pub fn non_idle_secs(&self) -> u64 {
        self.non_idle.iter().map(Interval::duration_secs).sum()
    }

    /// Total idle time across the session, seconds.
    pub fn idle_secs(&self) -> u64 {
        self.idle.iter().map(Interval::duration_secs).sum()
    }

    /// Number of closed turns.
    pub fn turn_count(&self) -> usize {
        self.turns.len()
    }
}

/// Reconstruct the activity timeline from a session's ordered lifecycle events.
///
/// Non-lifecycle events (`TurnComplete`, `LlmRequest`, tool events, …) are
/// ignored — only the four canonical lifecycle transitions drive the model.
/// `events` need not be pre-sorted; they are sorted by timestamp here.
pub fn reconstruct(events: &[SessionEvent]) -> SessionActivity {
    // Extract only the lifecycle transitions, sorted by timestamp.
    let mut transitions: Vec<Transition> =
        events.iter().filter_map(Transition::from_event).collect();
    transitions.sort_by_key(|t| t.timestamp());

    let mut activity = SessionActivity::default();

    // `turn_start` is Some while a turn is open. `awaiting_since` is Some while
    // the session has requested input and we do not yet know whether the
    // resume will be human (idle) or Manager (non-idle, turn stays open).
    let mut turn_start: Option<u64> = None;
    let mut awaiting_since: Option<u64> = None;

    for t in &transitions {
        match t {
            Transition::Started(ts) => {
                turn_start.get_or_insert(*ts);
            }
            Transition::AwaitingInput(ts) => {
                // Mark the point the session requested input. We defer the
                // idle/non-idle decision to the resume's deliverer.
                awaiting_since = Some(*ts);
            }
            Transition::Resumed {
                deliverer,
                timestamp,
            } => {
                match (awaiting_since.take(), deliverer) {
                    (Some(await_ts), SessionDeliverer::Human | SessionDeliverer::Unknown) => {
                        // A human or unattributed terminal action resolved the wait:
                        // conservatively keep the wait idle rather than crediting
                        // automation. The await→resume span was
                        // genuine idle time and it closed the open turn.
                        if let Some(start) = turn_start.take() {
                            let turn = Interval {
                                start,
                                end: await_ts,
                            };
                            if turn.duration_secs() > 0 || turn.start == turn.end {
                                activity.turns.push(turn.clone());
                                activity.non_idle.push(turn);
                            }
                        }
                        activity.idle.push(Interval {
                            start: await_ts,
                            end: *timestamp,
                        });
                        // The human resume opens a fresh turn.
                        turn_start = Some(*timestamp);
                    }
                    (Some(await_ts), SessionDeliverer::Manager)
                    | (Some(await_ts), SessionDeliverer::System) => {
                        // Manager/system continued the session on the user's
                        // behalf: never idle, turn stays open. (A System resume
                        // is an automatic loop-driver continuation that needed
                        // no user action, so likewise never idle.)
                        turn_start.get_or_insert(await_ts);
                    }
                    (None, _) => {
                        // Resume without a preceding await (e.g. redundant
                        // event) — ensure a turn is open.
                        turn_start.get_or_insert(*timestamp);
                    }
                }
            }
            Transition::Ended(ts) => {
                // Close any open turn at session end. An await that was never
                // resumed (still pending at end) is a non-response, not idle
                // time, so we drop it (do not push an idle interval).
                let close_at = awaiting_since.take().unwrap_or(*ts);
                if let Some(start) = turn_start.take() {
                    let turn = Interval {
                        start,
                        end: close_at,
                    };
                    activity.turns.push(turn.clone());
                    activity.non_idle.push(turn);
                }
            }
        }
    }

    // If the stream ended without a SessionEnded (live/truncated), close the
    // open turn at the last observed transition timestamp.
    if let (Some(start), Some(last)) = (turn_start, transitions.last()) {
        let end = awaiting_since.unwrap_or_else(|| last.timestamp());
        let turn = Interval { start, end };
        if turn.end >= turn.start {
            activity.turns.push(turn.clone());
            activity.non_idle.push(turn);
        }
    }

    activity
}

/// Internal projection of the lifecycle events we care about.
enum Transition {
    Started(u64),
    AwaitingInput(u64),
    Resumed {
        deliverer: SessionDeliverer,
        timestamp: u64,
    },
    Ended(u64),
}

/// Whether `event` is a lifecycle transition the Session Activity Model reads
/// ([`reconstruct`] ignores every other event).
pub fn is_lifecycle_transition(event: &SessionEvent) -> bool {
    Transition::from_event(event).is_some()
}

impl Transition {
    fn from_event(event: &SessionEvent) -> Option<Transition> {
        match event {
            SessionEvent::SessionStarted(e) => Some(Transition::Started(e.timestamp)),
            SessionEvent::SessionAwaitingInput(e) => Some(Transition::AwaitingInput(e.timestamp)),
            SessionEvent::SessionResumed(e) => Some(Transition::Resumed {
                deliverer: e.deliverer,
                timestamp: e.timestamp,
            }),
            SessionEvent::SessionEnded(e) => Some(Transition::Ended(e.timestamp)),
            _ => None,
        }
    }

    fn timestamp(&self) -> u64 {
        match self {
            Transition::Started(ts) | Transition::AwaitingInput(ts) | Transition::Ended(ts) => *ts,
            Transition::Resumed { timestamp, .. } => *timestamp,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started(ts: u64) -> SessionEvent {
        SessionEvent::session_started(ts)
    }
    fn awaiting(ts: u64) -> SessionEvent {
        SessionEvent::session_awaiting_input("fr-1", ts)
    }
    fn resumed(d: SessionDeliverer, ts: u64) -> SessionEvent {
        SessionEvent::session_resumed(d, ts)
    }
    fn ended(ts: u64) -> SessionEvent {
        use ah_rest_api_contract::SessionEndOutcome;
        SessionEvent::session_ended(SessionEndOutcome::Completed, ts)
    }

    #[test]
    fn human_wait_produces_idle_and_two_turns() {
        // start@0 → await@10 → human-resume@30 → end@40
        let events = vec![
            started(0),
            awaiting(10),
            resumed(SessionDeliverer::Human, 30),
            ended(40),
        ];
        let a = reconstruct(&events);
        assert_eq!(a.idle, vec![Interval { start: 10, end: 30 }]);
        assert_eq!(
            a.turns,
            vec![
                Interval { start: 0, end: 10 },
                Interval { start: 30, end: 40 },
            ]
        );
        assert_eq!(a.idle_secs(), 20);
        assert_eq!(a.non_idle_secs(), 20);
        assert_eq!(a.turn_count(), 2);
    }

    #[test]
    fn unknown_resume_does_not_claim_manager_work() {
        let activity = reconstruct(&[
            started(0),
            awaiting(10),
            resumed(SessionDeliverer::Unknown, 30),
            ended(40),
        ]);
        assert_eq!(activity.idle, vec![Interval { start: 10, end: 30 }]);
        assert_eq!(
            activity.turns,
            vec![
                Interval { start: 0, end: 10 },
                Interval { start: 30, end: 40 }
            ]
        );
        assert_eq!(activity.non_idle_secs(), 20);
    }

    #[test]
    fn manager_wait_stays_non_idle_single_turn() {
        // start@0 → await@10 → Manager-resume@30 → end@40
        // The Manager resolved the question: no idle, the turn spans the whole
        // session.
        let events = vec![
            started(0),
            awaiting(10),
            resumed(SessionDeliverer::Manager, 30),
            ended(40),
        ];
        let a = reconstruct(&events);
        assert!(a.idle.is_empty(), "manager-resolved wait must not be idle");
        assert_eq!(a.turns, vec![Interval { start: 0, end: 40 }]);
        assert_eq!(a.idle_secs(), 0);
        assert_eq!(a.non_idle_secs(), 40);
        assert_eq!(a.turn_count(), 1);
    }

    #[test]
    fn unanswered_wait_at_end_is_not_idle() {
        // start@0 → await@10 → end@40 (never resumed).
        let events = vec![started(0), awaiting(10), ended(40)];
        let a = reconstruct(&events);
        assert!(a.idle.is_empty());
        // The open turn closes at the await point (work stopped there).
        assert_eq!(a.turns, vec![Interval { start: 0, end: 10 }]);
    }

    #[test]
    fn mixed_manager_then_human() {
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
        // Only the human wait counts as idle.
        assert_eq!(a.idle, vec![Interval { start: 25, end: 40 }]);
        // First turn spans 0..25 (manager continuation folded in), second 40..50.
        assert_eq!(
            a.turns,
            vec![
                Interval { start: 0, end: 25 },
                Interval { start: 40, end: 50 },
            ]
        );
    }
}
