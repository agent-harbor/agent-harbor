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
//! - A session paused by a spend budget is **idle** from its
//!   `BudgetCircuitBreakerTripped` to the next `SessionResumed`, whoever
//!   delivers it (the approval's `human` resume, or the `system` resume of a
//!   window that rolled over; `specs/Spend-Circuit-Breakers.md`). The trip
//!   closes the open turn, as a human-resolved wait does, and the resume opens
//!   the next one. A pause still standing at `SessionEnded` is dropped like an
//!   unanswered question.
//! - `TurnComplete` is an *LLM* turn, not the human-input turn modelled here,
//!   and is deliberately ignored by this reconstruction.
//!
//! **Units.** Current producers stamp lifecycle events in Unix
//! *milliseconds*; recordings made by older builds carry Unix *seconds*. Each
//! event's timestamp is normalised to milliseconds on its own
//! ([`event_timestamp_ms`]), so a recording that spans an upgrade still orders
//! and pairs correctly, and the reconstructed [`Interval`]s are reported in
//! whole Unix seconds, the unit the spec gives these metrics.

use ah_rest_api_contract::{SessionDeliverer, SessionEvent};

/// The bound below which an event timestamp is read as Unix *seconds* rather
/// than milliseconds: `10_000_000_000` s is the year 2286, while the same
/// number of milliseconds is April 1970, before any recording. The REST
/// server's session handlers use the same bound
/// (`ah-rest-server` `handlers/sessions.rs`, `event_timestamp_to_ms`).
pub const SECONDS_TIMESTAMP_BOUND: u64 = 10_000_000_000;

/// A session event's timestamp in Unix milliseconds: legacy recordings carry
/// seconds (below [`SECONDS_TIMESTAMP_BOUND`]), current events milliseconds.
#[must_use]
pub fn event_timestamp_ms(timestamp: u64) -> u64 {
    if timestamp < SECONDS_TIMESTAMP_BOUND {
        timestamp.saturating_mul(1_000)
    } else {
        timestamp
    }
}

/// A reconstructed interval of session activity.
///
/// Both ends are whole Unix seconds, truncated from the millisecond event
/// times. Truncating the *ends* (not each duration) keeps adjacent intervals
/// sharing an end, so a session's turns and idle intervals still add up to
/// its span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interval {
    /// Inclusive start timestamp (unix seconds).
    pub start: u64,
    /// Exclusive end timestamp (unix seconds).
    pub end: u64,
}

impl Interval {
    /// The interval between two Unix-millisecond instants, in whole seconds.
    fn from_ms(start_ms: u64, end_ms: u64) -> Self {
        Self {
            start: start_ms / 1_000,
            end: end_ms / 1_000,
        }
    }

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
/// ignored — only the four canonical lifecycle transitions and the budget trip
/// drive the model. `events` need not be pre-sorted; they are sorted here by
/// their timestamps normalised to milliseconds ([`event_timestamp_ms`]).
pub fn reconstruct(events: &[SessionEvent]) -> SessionActivity {
    // Extract only the lifecycle transitions, sorted by timestamp.
    let mut transitions: Vec<Transition> =
        events.iter().filter_map(Transition::from_event).collect();
    transitions.sort_by_key(|t| t.timestamp());

    let mut activity = SessionActivity::default();

    // All instants below are Unix milliseconds. `turn_start` is Some while a
    // turn is open. `awaiting_since` is Some while the session has requested
    // input and we do not yet know whether the resume will be human (idle) or
    // Manager (non-idle, turn stays open). `paused_since` is Some while a
    // spend budget holds the session: whoever resumes it, the pause was idle.
    let mut turn_start: Option<u64> = None;
    let mut awaiting_since: Option<u64> = None;
    let mut paused_since: Option<u64> = None;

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
            Transition::BudgetTripped(ts) => {
                // The first trip starts the pause; a sibling cap tripping
                // while already paused does not move it.
                paused_since.get_or_insert(*ts);
            }
            Transition::Resumed {
                deliverer,
                timestamp,
            } => {
                let awaited = awaiting_since.take();
                if let Some(pause_ts) = paused_since.take() {
                    // A budget pause is idle until its release, whatever
                    // delivers the resume. If the session was already waiting
                    // on a question when the cap tripped, it went idle there.
                    let idle_from = awaited.map_or(pause_ts, |a| a.min(pause_ts));
                    close_turn_into_idle(&mut activity, &mut turn_start, idle_from, *timestamp);
                    continue;
                }
                match (awaited, deliverer) {
                    (Some(await_ts), SessionDeliverer::Human | SessionDeliverer::Unknown) => {
                        // A human or unattributed terminal action resolved the wait:
                        // conservatively keep the wait idle rather than crediting
                        // automation. The await→resume span was
                        // genuine idle time and it closed the open turn.
                        close_turn_into_idle(&mut activity, &mut turn_start, await_ts, *timestamp);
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
                // Close any open turn at session end. An await or a budget
                // pause that was never resumed (still pending at end) is a
                // non-response, not idle time, so we drop it (do not push an
                // idle interval); the turn closes where work stopped.
                let close_at =
                    stopped_at(awaiting_since.take(), paused_since.take()).unwrap_or(*ts);
                if let Some(start) = turn_start.take() {
                    push_turn(&mut activity, Interval::from_ms(start, close_at));
                }
            }
        }
    }

    // If the stream ended without a SessionEnded (live/truncated), close the
    // open turn at the last observed transition timestamp, or where work
    // stopped if the session is waiting or paused.
    if let (Some(start), Some(last)) = (turn_start, transitions.last()) {
        let end = stopped_at(awaiting_since, paused_since).unwrap_or_else(|| last.timestamp());
        if end >= start {
            push_turn(&mut activity, Interval::from_ms(start, end));
        }
    }

    activity
}

/// Record a closed turn (it is also the session's non-idle time).
fn push_turn(activity: &mut SessionActivity, turn: Interval) {
    activity.turns.push(turn.clone());
    activity.non_idle.push(turn);
}

/// The session went idle at `idle_from` (ms) and a resume at `resumed_at` (ms)
/// ended the idle interval: close the open turn where it went idle, record the
/// idle interval, and open a fresh turn at the resume.
fn close_turn_into_idle(
    activity: &mut SessionActivity,
    turn_start: &mut Option<u64>,
    idle_from: u64,
    resumed_at: u64,
) {
    if let Some(start) = turn_start.take() {
        push_turn(activity, Interval::from_ms(start, idle_from));
    }
    activity.idle.push(Interval::from_ms(idle_from, resumed_at));
    *turn_start = Some(resumed_at);
}

/// Where work stopped, when the session is waiting on a question, paused by a
/// budget, or both: the earlier of the two.
fn stopped_at(awaiting_since: Option<u64>, paused_since: Option<u64>) -> Option<u64> {
    match (awaiting_since, paused_since) {
        (Some(a), Some(p)) => Some(a.min(p)),
        (a, p) => a.or(p),
    }
}

/// Internal projection of the lifecycle events we care about. Every timestamp
/// is in Unix milliseconds ([`event_timestamp_ms`]).
enum Transition {
    Started(u64),
    AwaitingInput(u64),
    BudgetTripped(u64),
    Resumed {
        deliverer: SessionDeliverer,
        timestamp: u64,
    },
    Ended(u64),
}

impl Transition {
    fn from_event(event: &SessionEvent) -> Option<Transition> {
        let ms = event_timestamp_ms;
        match event {
            SessionEvent::SessionStarted(e) => Some(Transition::Started(ms(e.timestamp))),
            SessionEvent::SessionAwaitingInput(e) => {
                Some(Transition::AwaitingInput(ms(e.timestamp)))
            }
            SessionEvent::BudgetCircuitBreakerTripped(e) => {
                Some(Transition::BudgetTripped(ms(e.timestamp)))
            }
            SessionEvent::SessionResumed(e) => Some(Transition::Resumed {
                deliverer: e.deliverer,
                timestamp: ms(e.timestamp),
            }),
            SessionEvent::SessionEnded(e) => Some(Transition::Ended(ms(e.timestamp))),
            _ => None,
        }
    }

    fn timestamp(&self) -> u64 {
        match self {
            Transition::Started(ts)
            | Transition::AwaitingInput(ts)
            | Transition::BudgetTripped(ts)
            | Transition::Ended(ts) => *ts,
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
    fn unanswered_wait_at_end_is_idle_until_the_end() {
        // start@0 → await@10 → end@40 (never resumed). The session sat
        // waiting from the question to the end.
        let events = vec![started(0), awaiting(10), ended(40)];
        let a = reconstruct(&events);
        assert_eq!(a.idle, vec![Interval { start: 10, end: 40 }]);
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
