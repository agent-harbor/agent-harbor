// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! When a session's account handoff is written into its recording (FM2 Spec
//! Changes records 20 and 22; `specs/Persistent-Agents.md` § Seeding a
//! session, "A seeded parent's history exposure").
//!
//! A session's recording carries its account handoff, written when the
//! session starts and again whenever it changes, so replaying the recording
//! ([`crate::replay_account_handoff`]) reconstructs it; a seed from the
//! recording and a leadership migration of the session take it from there and
//! refuse a recording that carries none.
//!
//! The handoff lives on the session's row, which several processes write (the
//! launch records its binding and repository policy, the proxy switches
//! accounts, a data-source read joins the governing set), so whoever numbers a
//! session's events reads the row at the events [`AccountHandoffRefresh::of`]
//! names and writes the handoff when it differs from the last one it wrote
//! ([`AccountHandoffWrites`]). Two writers apply this one rule: the REST
//! server's session store, for the events that reach it through
//! `add_session_event`, and the recording producer of a launch on this
//! machine, which numbers its events before the daemon writes them, so the
//! daemon's recording, the copy uploaded from it and a migration's flush
//! carry the same handoff events. The rule does no I/O: the writer reads the
//! row and appends the event.
//!
//! When both writers see one session (a server-launched session whose
//! recorder also produces), each skips a handoff equal to the last one it
//! wrote, so a change is written at most once by each, and replay takes the
//! last.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_domain_types::SessionAccountAffinity;

use crate::SessionEvent;
use crate::switch_os::SwitchOsAccountHandoff;

/// When appending an event refreshes the session's account handoff:
///
/// - **after** an account-bearing lifecycle event (`SessionStarted`,
///   `SessionResumed`, `SessionAccountSwitched`,
///   `SessionLeadershipMigrated`): the binding it announces is on the row;
/// - **before** a user input, a tool result and a turn's completion: what
///   changed during the turn (a launch's policy, a data source the tool read)
///   is recorded ahead of the content it let into the transcript, so a seed's
///   cut, which ends at an agent message after them, holds it.
///
/// A session's end forgets the writer's copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountHandoffRefresh {
    /// Write the handoff, when it changed, before the event.
    Before,
    /// Write the handoff, when it changed, after the event.
    After,
    /// The session ended: forget the last handoff written.
    Forget,
    /// The event calls for no refresh.
    None,
}

impl AccountHandoffRefresh {
    /// The refresh `event` calls for.
    #[must_use]
    pub fn of(event: &SessionEvent) -> Self {
        match event {
            SessionEvent::SessionStarted(_)
            | SessionEvent::SessionResumed(_)
            | SessionEvent::SessionAccountSwitched(_)
            | SessionEvent::SessionLeadershipMigrated(_) => Self::After,
            SessionEvent::UserInput(_)
            | SessionEvent::ToolResult(_)
            | SessionEvent::TurnComplete(_) => Self::Before,
            SessionEvent::SessionEnded(_) => Self::Forget,
            _ => Self::None,
        }
    }

    /// Whether the row is read for this event.
    #[must_use]
    pub fn reads_the_row(self) -> bool {
        matches!(self, Self::Before | Self::After)
    }
}

/// The account handoff a writer last wrote into each session's recording, so
/// an unchanged handoff is not written again. Clones share one record; an
/// entry goes when its session ends ([`Self::forget`]).
#[derive(Debug, Clone, Default)]
pub struct AccountHandoffWrites {
    written: Arc<Mutex<HashMap<String, SwitchOsAccountHandoff>>>,
}

impl AccountHandoffWrites {
    /// The handoff event to write for `session_id`, whose row holds
    /// `affinity`, at `at_ms`, or `None` when it equals the last one written.
    /// A row that holds no account (no associated account, unrestricted, no
    /// exposure) gives the empty handoff: a recording without one can be
    /// neither seeded from nor migrated (record 22). The caller appends the
    /// event and then reports it with [`Self::written`].
    #[must_use]
    pub fn changed(
        &self,
        session_id: &str,
        affinity: &SessionAccountAffinity,
        at_ms: u64,
    ) -> Option<(SessionEvent, SwitchOsAccountHandoff)> {
        let handoff = SwitchOsAccountHandoff::from_affinity(affinity);
        if self.lock().get(session_id) == Some(&handoff) {
            return None;
        }
        Some((
            SessionEvent::session_account_handoff(&handoff, at_ms),
            handoff,
        ))
    }

    /// Note that `handoff` was written into `session_id`'s recording.
    pub fn written(&self, session_id: &str, handoff: SwitchOsAccountHandoff) {
        self.lock().insert(session_id.to_string(), handoff);
    }

    /// Forget the handoff last written for `session_id` (its session ended).
    pub fn forget(&self, session_id: &str) {
        self.lock().remove(session_id);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, SwitchOsAccountHandoff>> {
        self.written.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rule: a handoff is written when it differs from the last one
    /// written, the empty one included, and again after the session's end
    /// forgot it.
    #[test]
    fn a_handoff_is_written_when_it_changes_and_once() {
        let writes = AccountHandoffWrites::default();
        let empty = SessionAccountAffinity::default();
        let (event, handoff) = writes.changed("s", &empty, 1).expect("the first is written");
        assert_eq!(
            event.account_handoff(),
            Some(SwitchOsAccountHandoff::default())
        );
        writes.written("s", handoff);
        assert!(writes.changed("s", &empty, 2).is_none(), "unchanged");
        let bound = SessionAccountAffinity {
            associated_account: Some("corp-a".to_string()),
            ..SessionAccountAffinity::default()
        };
        let (_, handoff) = writes.changed("s", &bound, 3).expect("a change is written");
        writes.written("s", handoff);
        assert!(writes.changed("s", &bound, 4).is_none());
        assert!(
            writes.clone().changed("s", &bound, 5).is_none(),
            "clones share"
        );
        writes.forget("s");
        assert!(
            writes.changed("s", &bound, 6).is_some(),
            "forgotten at the end"
        );
    }
}
