// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The turn router (`specs/Manager-Agent.md` § Manager Conversations, "The
//! turn router"; `FM-AREQ27`, `FM-AREQ47`).
//!
//! The one place that decides where an operator's turn in a Manager
//! conversation goes: to the conversation's own session, kept from its last
//! turn, or to a fresh fork from the latest journal seed. A conversation looks
//! continuous to every client; underneath, each incoming turn is routed here
//! (the operator, 2026-12-10: "even though the manager appears as a regular
//! conversation, the underlying mechanism still perform fork on incoming
//! messages. It automatically decides when to start a new session"). The
//! client sees the decision only as a lineage frame of the conversation's
//! stream (`crate::manager_conversation_stream`), which the session-holding
//! Manager (`crate::manager_session::SessionSpawnManagerLlm`) reports through
//! [`ah_manager_agent::decision::TurnObserver`] as soon as it acts on it.

use std::collections::BTreeSet;
use std::time::Duration;

/// The conversation's own session, as the Manager holds it.
#[derive(Debug, Clone, Copy)]
pub struct LiveSession<'a> {
    /// When its last turn ended, on the Manager's clock.
    pub last_turn_ms: u64,
    /// Whether a turn is running in it.
    pub busy: bool,
    /// The journal entries it knows: its seed's and those it wrote.
    pub knows: &'a BTreeSet<String>,
}

/// Why a turn goes to a fresh fork.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fresh {
    /// The conversation has no live session.
    NoSession,
    /// Its session is still answering an earlier turn: this turn is answered
    /// beside it, from the kick-off, which holds both turns.
    Busy,
    /// The conversation went quiet: its last turn ended
    /// `conversation-stickiness-secs` ago or more.
    Quiet,
    /// The journal holds entries its session does not know, or could not be
    /// read: only a fresh seed carries them (`FM-AREQ25`).
    JournalMoved,
}

/// Where a turn goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// To the conversation's own session.
    Keep,
    /// To a fresh fork from the latest journal seed.
    Fresh(Fresh),
}

/// Whether the journal must be read to decide: only for a live session that
/// is free and inside its window. [`decide`] answers every other case alone.
pub fn needs_journal(live: Option<LiveSession<'_>>, now_ms: u64, stickiness: Duration) -> bool {
    matches!(
        decide(live, now_ms, stickiness, None),
        Route::Fresh(Fresh::JournalMoved)
    )
}

/// Where a turn arriving at `now_ms` goes. `journal` is the workspace's
/// journal entries now, `None` when unread or unreadable, which keeps no
/// session.
pub fn decide(
    live: Option<LiveSession<'_>>,
    now_ms: u64,
    stickiness: Duration,
    journal: Option<&BTreeSet<String>>,
) -> Route {
    let Some(live) = live else {
        return Route::Fresh(Fresh::NoSession);
    };
    if live.busy {
        return Route::Fresh(Fresh::Busy);
    }
    let window = u64::try_from(stickiness.as_millis()).unwrap_or(u64::MAX);
    if now_ms.saturating_sub(live.last_turn_ms) >= window {
        return Route::Fresh(Fresh::Quiet);
    }
    match journal {
        Some(entries) if entries.is_subset(live.knows) => Route::Keep,
        _ => Route::Fresh(Fresh::JournalMoved),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Duration = Duration::from_secs(1_800);

    fn entries(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|n| (*n).to_string()).collect()
    }

    #[test]
    fn a_turn_inside_the_window_keeps_the_session_and_one_after_it_does_not() {
        let knows = entries(&["a"]);
        let live = LiveSession {
            last_turn_ms: 1_000,
            busy: false,
            knows: &knows,
        };
        let journal = entries(&["a"]);
        assert_eq!(
            decide(Some(live), 1_000 + 1_799_999, WINDOW, Some(&journal)),
            Route::Keep
        );
        assert_eq!(
            decide(Some(live), 1_000 + 1_800_000, WINDOW, Some(&journal)),
            Route::Fresh(Fresh::Quiet)
        );
    }

    #[test]
    fn a_moved_or_unread_journal_a_busy_session_or_none_gets_a_fresh_fork() {
        let knows = entries(&["a"]);
        let live = LiveSession {
            last_turn_ms: 0,
            busy: false,
            knows: &knows,
        };
        assert_eq!(
            decide(Some(live), 10, WINDOW, Some(&entries(&["a", "b"]))),
            Route::Fresh(Fresh::JournalMoved)
        );
        assert_eq!(
            decide(Some(live), 10, WINDOW, None),
            Route::Fresh(Fresh::JournalMoved)
        );
        let busy = LiveSession { busy: true, ..live };
        assert_eq!(
            decide(Some(busy), 10, WINDOW, Some(&knows)),
            Route::Fresh(Fresh::Busy)
        );
        assert_eq!(
            decide(None, 10, WINDOW, Some(&knows)),
            Route::Fresh(Fresh::NoSession)
        );
    }

    #[test]
    fn the_journal_is_read_only_when_it_decides() {
        let knows = entries(&["a"]);
        let live = LiveSession {
            last_turn_ms: 0,
            busy: false,
            knows: &knows,
        };
        assert!(needs_journal(Some(live), 10, WINDOW));
        assert!(!needs_journal(Some(live), 1_800_000, WINDOW));
        assert!(!needs_journal(
            Some(LiveSession { busy: true, ..live }),
            10,
            WINDOW
        ));
        assert!(!needs_journal(None, 10, WINDOW));
    }
}
