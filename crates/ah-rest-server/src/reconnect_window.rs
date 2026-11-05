// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The sessions a daemon has not heard from since it started
//! (`specs/Live-Upgrades.md` § Display, OD-5: "a new `reconnecting` state,
//! shown as such, never `stopped`").
//!
//! A daemon that replaces another starts with every session the previous one
//! recorded. Until a session's recorder registers again, the new daemon has
//! no link to it: a session whose recorder lives stays `running`
//! (`specs/Live-Upgrades.md` § Daemon replacement), but nothing it shows is
//! current. The recording aggregator, which owns the recorders' connections,
//! opens this window at its start with the sessions it found whose recorder
//! process still runs, and closes it for each one whose recorder registers or
//! exits; the REST layer reports a `running` session still in the window as
//! `reconnecting`
//! ([`ah_rest_api_contract::types::SessionActivity::reconnecting`]).
//!
//! The window is in memory only: it describes this daemon process, and a
//! later daemon opens its own.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};

use ah_rest_api_contract::{Session, SessionStatus};

/// The shared set of sessions whose recorder has not reconnected since the
/// daemon started. Cheap to clone; every clone is the same window. The
/// default window is empty and stays so unless an aggregator opens it.
#[derive(Debug, Clone, Default)]
pub struct ReconnectWindow {
    awaiting: Arc<Mutex<HashSet<String>>>,
}

impl ReconnectWindow {
    /// Start awaiting the recorders of `session_ids`.
    pub fn open(&self, session_ids: impl IntoIterator<Item = String>) {
        self.lock().extend(session_ids);
    }

    /// `session_id`'s recorder has reconnected, or the session has ended: it
    /// is no longer awaited.
    pub fn close(&self, session_id: &str) {
        self.lock().remove(session_id);
    }

    /// Whether `session_id`'s recorder is still awaited.
    #[must_use]
    pub fn awaits(&self, session_id: &str) -> bool {
        self.lock().contains(session_id)
    }

    /// Set each session's `reconnecting` from the window. Only a `running`
    /// session is reconnecting: one that has ended, or one the window does not
    /// name, is not, whatever an earlier read said.
    pub fn attach(&self, sessions: &mut [Session]) {
        let awaiting = self.lock();
        for session in sessions {
            session.activity.reconnecting =
                session.status == SessionStatus::Running && awaiting.contains(&session.id);
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashSet<String>> {
        // A panic while holding the lock leaves a set that is still a valid
        // set of ids: keep using it.
        self.awaiting.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
