// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-user registry of session viewers, and the choice of the viewers an
//! intent for a session is delivered to (Handling-AH-URL-Scheme.md, "Intent
//! delivery to session viewers"; M9e, deliverable 1).
//!
//! A session viewer (the live recorder's view, `ah session view`, `ah session
//! attach`, the `.ahr` replay viewer) registers with the daemon the way a
//! dashboard does ([`crate::dashboard_registry`]): it names the session it
//! shows, renews a lease, and is live while the lease is current and
//! `(pid, process start time)` still names the same process. A viewer that
//! switches session names the new one; a viewer that gets the window focus
//! reports it, so delivery can prefer the viewer the user last looked at.
//!
//! Only an attested client of the same user, outside any sandbox, may register
//! or change a viewer. The registry holds nothing secret and persists nothing.
//!
//! As the dashboard registry, this is a pure state machine: the clock and the
//! process table are parameters, so tests drive it without a daemon.

use std::collections::BTreeMap;

use crate::dashboard_registry::{Caller, ProcessTable, Refusal, admit_user, live_at};

/// What a session viewer tells the daemon about itself when it registers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewerRegistration {
    /// The viewer's id. The daemon chooses it, so no client can take over
    /// another viewer's entry by naming its id.
    pub id: String,
    /// The viewer process.
    pub pid: u32,
    /// The start time of that process, read from the process table.
    pub process_start_time: u64,
    /// The owner of the viewer process.
    pub uid: u32,
    /// The session the viewer shows now.
    pub session_id: String,
    /// The text the viewer puts in its terminal title (`ah:<id>`), so its
    /// window can be recognised by name.
    pub title_beacon: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    registration: ViewerRegistration,
    /// The registry's count of registrations when this one arrived. It orders
    /// registrations made within the same millisecond.
    sequence: u64,
    /// The daemon's clock at the last renewal.
    renewed_at_ms: u64,
    /// The daemon's clock when the viewer last reported the window focus, or
    /// `None` when it never has.
    /// The registry's focus counter at this viewer's last focus report, so
    /// the order of focus is exact even within one millisecond.
    focus_order: Option<u64>,
}

/// The per-user registry of session viewers. One instance per daemon.
#[derive(Debug)]
pub struct ViewerRegistry {
    owner_uid: u32,
    entries: BTreeMap<String, Entry>,
    /// The sequence number the next registration receives.
    next_sequence: u64,
    /// The focus counter: the number of focus reports so far.
    next_focus: u64,
}

impl ViewerRegistry {
    /// An empty registry for the daemon's user.
    pub fn new(owner_uid: u32) -> Self {
        Self {
            owner_uid,
            entries: BTreeMap::new(),
            next_sequence: 0,
            next_focus: 0,
        }
    }

    /// Registers a viewer. Its uid must be the caller's, so a client cannot
    /// register a viewer of another user.
    pub fn register(
        &mut self,
        caller: &Caller,
        registration: ViewerRegistration,
        now_ms: u64,
    ) -> Result<(), Refusal> {
        admit_user(self.owner_uid, caller)?;
        if registration.uid != caller.uid {
            return Err(Refusal::OtherUser);
        }
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        self.entries.insert(
            registration.id.clone(),
            Entry {
                registration,
                sequence,
                renewed_at_ms: now_ms,
                focus_order: None,
            },
        );
        Ok(())
    }

    /// Renews a viewer's lease.
    pub fn renew(&mut self, caller: &Caller, id: &str, now_ms: u64) -> Result<(), Refusal> {
        admit_user(self.owner_uid, caller)?;
        let entry = self.entries.get_mut(id).ok_or(Refusal::NotRegistered)?;
        entry.renewed_at_ms = now_ms;
        Ok(())
    }

    /// Records the session a viewer shows now. The change also renews the
    /// lease, because the viewer is evidently running.
    pub fn show_session(
        &mut self,
        caller: &Caller,
        id: &str,
        session_id: &str,
        now_ms: u64,
    ) -> Result<(), Refusal> {
        admit_user(self.owner_uid, caller)?;
        let entry = self.entries.get_mut(id).ok_or(Refusal::NotRegistered)?;
        entry.registration.session_id = session_id.to_string();
        entry.renewed_at_ms = now_ms;
        Ok(())
    }

    /// Records that a viewer's window has the focus. Focus is what orders the
    /// viewers of one session when an intent is delivered. It also renews the
    /// lease.
    pub fn report_focus(&mut self, caller: &Caller, id: &str, now_ms: u64) -> Result<(), Refusal> {
        admit_user(self.owner_uid, caller)?;
        let entry = self.entries.get_mut(id).ok_or(Refusal::NotRegistered)?;
        entry.renewed_at_ms = now_ms;
        self.next_focus += 1;
        entry.focus_order = Some(self.next_focus);
        Ok(())
    }

    /// The live viewers that show `session_id` at `now_ms`, in the order an
    /// intent is tried: the most recently focused first, then the viewers that
    /// never reported focus, the most recently registered first.
    pub fn route(
        &self,
        session_id: &str,
        now_ms: u64,
        procs: &dyn ProcessTable,
    ) -> Vec<&ViewerRegistration> {
        let mut live: Vec<&Entry> = self
            .entries
            .values()
            .filter(|entry| {
                entry.registration.session_id == session_id
                    && live_at(
                        entry.renewed_at_ms,
                        entry.registration.pid,
                        entry.registration.process_start_time,
                        now_ms,
                        procs,
                    )
            })
            .collect();
        // A viewer that never reported focus sorts after every one that did,
        // so the key's first element is whether the focus is absent.
        live.sort_by_key(|entry| {
            (
                entry.focus_order.is_none(),
                std::cmp::Reverse(entry.focus_order.unwrap_or(0)),
                std::cmp::Reverse(entry.sequence),
            )
        });
        live.into_iter().map(|entry| &entry.registration).collect()
    }

    /// Removes one viewer at once, as when its connection to the daemon
    /// closes. Returns whether the id was registered.
    pub fn deregister(&mut self, id: &str) -> bool {
        self.entries.remove(id).is_some()
    }

    /// Removes every viewer that is no longer live. Returns the ids removed,
    /// in order.
    pub fn reap(&mut self, now_ms: u64, procs: &dyn ProcessTable) -> Vec<String> {
        let stale: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, entry)| {
                !live_at(
                    entry.renewed_at_ms,
                    entry.registration.pid,
                    entry.registration.process_start_time,
                    now_ms,
                    procs,
                )
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in &stale {
            self.entries.remove(id);
        }
        stale
    }
}
