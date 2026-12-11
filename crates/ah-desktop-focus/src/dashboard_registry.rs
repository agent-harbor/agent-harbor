// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-user registry of TUI dashboards and the choice of the primary one
//! (Handling-AH-URL-Scheme.md, "The primary dashboard"; decisions L5 and L6).
//!
//! The daemon holds one registry per user, in memory. A dashboard registers
//! with the daemon, renews a ten-second lease, and is live while its lease is
//! current and `(pid, process start time)` still names the same process. The
//! primary dashboard is an explicit claim while its claimant is live, and
//! otherwise the earliest-registered live dashboard, preferring one with a
//! window on this machine.
//!
//! Only an attested client of the same user, outside any sandbox, may register,
//! renew or claim. The registry holds nothing secret.
//!
//! The clock and the process table are parameters, so the registry is a pure
//! state machine. The daemon supplies the real clock and the real process table.

use std::collections::BTreeMap;

/// How long a dashboard's lease lasts without renewal, in milliseconds.
pub const LEASE_MS: u64 = 10_000;

/// Admits a caller to a per-user registry: attested, outside every sandbox,
/// and of the registry's owner uid. Shared by the dashboard and the viewer
/// registries, so both refuse the same callers for the same reasons.
pub fn admit_user(owner_uid: u32, caller: &Caller) -> Result<(), Refusal> {
    if !caller.attested {
        return Err(Refusal::Unattested);
    }
    if caller.sandboxed {
        return Err(Refusal::Sandboxed);
    }
    if caller.uid != owner_uid {
        return Err(Refusal::OtherUser);
    }
    Ok(())
}

/// Whether a registration is live at `now_ms`: its lease was renewed within
/// [`LEASE_MS`] and `(pid, process start time)` still names the process that
/// registered. A recycled pid is a different process and is not live.
pub fn live_at(
    renewed_at_ms: u64,
    pid: u32,
    process_start_time: u64,
    now_ms: u64,
    procs: &dyn ProcessTable,
) -> bool {
    now_ms.saturating_sub(renewed_at_ms) <= LEASE_MS
        && procs.start_time(pid) == Some(process_start_time)
}

/// The operating system's answer about a process: its start time, or nothing
/// when no such process exists. The start time distinguishes a recycled pid.
pub trait ProcessTable {
    /// The start time of the process `pid`, or `None` when it has exited.
    fn start_time(&self, pid: u32) -> Option<u64>;

    /// The parent of the process `pid`, where the platform's sandbox claims
    /// are recognized by descent (macOS; `specs/Sandbox-Profiles.md`
    /// SBP-AREQ7). `None` when unknown or not read on this platform.
    fn parent(&self, pid: u32) -> Option<u32> {
        let _ = pid;
        None
    }
}

/// Whether a dashboard has a window on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
    /// The dashboard runs in a terminal on this machine's desktop.
    LocalGui,
    /// The dashboard runs over SSH or without a desktop; no window is focused.
    Remote,
}

impl SessionKind {
    /// Lower is preferred when choosing the primary dashboard.
    fn rank(self) -> u8 {
        match self {
            SessionKind::LocalGui => 0,
            SessionKind::Remote => 1,
        }
    }
}

/// Who is asking the daemon: what the connection loop learned about the peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// The peer's effective uid.
    pub uid: u32,
    /// Whether the peer passed the attestation of the control socket.
    pub attested: bool,
    /// Whether the peer runs inside a sandbox. A sandboxed agent may not
    /// register a window for the handler to raise.
    pub sandboxed: bool,
}

/// What a dashboard tells the daemon about itself when it registers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    /// The dashboard's id. The daemon chooses it, so no client can name another
    /// dashboard's entry.
    pub id: String,
    /// The dashboard process.
    pub pid: u32,
    /// The start time of that process, from the process table.
    pub process_start_time: u64,
    /// The owner of the dashboard process.
    pub uid: u32,
    /// Whether it has a window on this machine.
    pub session_kind: SessionKind,
    /// The text the dashboard puts in its terminal title (`ah:<id>`), so a window
    /// can be recognised by name.
    pub title_beacon: String,
}

/// Why the registry refused a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The peer did not pass attestation.
    Unattested,
    /// The peer runs inside a sandbox.
    Sandboxed,
    /// The peer or the registration belongs to another user.
    OtherUser,
    /// No registration has this id.
    NotRegistered,
    /// The registration is registered but its lease or process is gone.
    NotLive,
    /// Another dashboard holds the claim.
    NotClaimant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    registration: Registration,
    /// The daemon's clock when the dashboard registered: the order of "earliest".
    started_at_ms: u64,
    /// The registry's count of registrations when this one arrived. It orders
    /// registrations made within the same millisecond, which the clock alone
    /// cannot, so "earliest" never falls back to the random id.
    sequence: u64,
    /// The daemon's clock at the last renewal.
    renewed_at_ms: u64,
}

/// The per-user registry. One instance per daemon, which serves one user.
#[derive(Debug)]
pub struct DashboardRegistry {
    owner_uid: u32,
    entries: BTreeMap<String, Entry>,
    claim: Option<String>,
    /// The sequence number the next registration receives.
    next_sequence: u64,
}

impl DashboardRegistry {
    /// An empty registry for the daemon's user.
    pub fn new(owner_uid: u32) -> Self {
        Self {
            owner_uid,
            entries: BTreeMap::new(),
            claim: None,
            next_sequence: 0,
        }
    }

    /// Admits a caller: attested, not sandboxed, and of the owner's uid. Every
    /// mutation applies it; the daemon applies it to a query of the primary,
    /// whose answer names a process.
    pub fn admit(&self, caller: &Caller) -> Result<(), Refusal> {
        admit_user(self.owner_uid, caller)
    }

    /// Whether an entry is live at `now_ms`: its lease is current and its
    /// process is still the one that registered.
    fn is_live(entry: &Entry, now_ms: u64, procs: &dyn ProcessTable) -> bool {
        live_at(
            entry.renewed_at_ms,
            entry.registration.pid,
            entry.registration.process_start_time,
            now_ms,
            procs,
        )
    }

    /// Registers a dashboard, or re-registers it after a daemon restart. The
    /// registration's uid must be the caller's, so a client cannot register a
    /// dashboard of another user.
    pub fn register(
        &mut self,
        caller: &Caller,
        registration: Registration,
        now_ms: u64,
    ) -> Result<(), Refusal> {
        self.admit(caller)?;
        if registration.uid != caller.uid {
            return Err(Refusal::OtherUser);
        }
        let id = registration.id.clone();
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        self.entries.insert(
            id,
            Entry {
                registration,
                started_at_ms: now_ms,
                sequence,
                renewed_at_ms: now_ms,
            },
        );
        Ok(())
    }

    /// Renews a dashboard's lease.
    pub fn renew(&mut self, caller: &Caller, id: &str, now_ms: u64) -> Result<(), Refusal> {
        self.admit(caller)?;
        let entry = self.entries.get_mut(id).ok_or(Refusal::NotRegistered)?;
        entry.renewed_at_ms = now_ms;
        Ok(())
    }

    /// Makes a live dashboard primary until it is released or exits.
    pub fn claim_primary(
        &mut self,
        caller: &Caller,
        id: &str,
        now_ms: u64,
        procs: &dyn ProcessTable,
    ) -> Result<(), Refusal> {
        self.admit(caller)?;
        let entry = self.entries.get(id).ok_or(Refusal::NotRegistered)?;
        if !Self::is_live(entry, now_ms, procs) {
            return Err(Refusal::NotLive);
        }
        self.claim = Some(id.to_string());
        Ok(())
    }

    /// Gives up a claim. Only the claimant may release it.
    pub fn release_claim(&mut self, caller: &Caller, id: &str) -> Result<(), Refusal> {
        self.admit(caller)?;
        match self.claim.as_deref() {
            None => Ok(()),
            Some(current) if current == id => {
                self.claim = None;
                Ok(())
            }
            Some(_) => Err(Refusal::NotClaimant),
        }
    }

    /// The primary dashboard at `now_ms`, or `None` when no dashboard is live.
    ///
    /// A live claim wins. Otherwise the choice is the earliest-registered live
    /// dashboard with a window on this machine, and only when there is none,
    /// the earliest-registered live dashboard of any kind.
    pub fn primary(&self, now_ms: u64, procs: &dyn ProcessTable) -> Option<&Registration> {
        if let Some(claimed) = self.claim.as_deref() {
            if let Some(entry) = self.entries.get(claimed) {
                if Self::is_live(entry, now_ms, procs) {
                    return Some(&entry.registration);
                }
            }
        }
        self.entries
            .values()
            .filter(|entry| Self::is_live(entry, now_ms, procs))
            .min_by(|a, b| {
                (
                    a.registration.session_kind.rank(),
                    a.started_at_ms,
                    a.sequence,
                )
                    .cmp(&(
                        b.registration.session_kind.rank(),
                        b.started_at_ms,
                        b.sequence,
                    ))
            })
            .map(|entry| &entry.registration)
    }

    /// Removes one registration at once, and its claim, as when the
    /// dashboard's connection to the daemon closes: a dashboard that exits is
    /// replaced without waiting for its lease to run out. Returns whether the
    /// id was registered.
    pub fn deregister(&mut self, id: &str) -> bool {
        if self.claim.as_deref() == Some(id) {
            self.claim = None;
        }
        self.entries.remove(id).is_some()
    }

    /// Removes every registration that is no longer live, and a claim that
    /// belonged to one. Returns the ids removed, in order.
    pub fn reap(&mut self, now_ms: u64, procs: &dyn ProcessTable) -> Vec<String> {
        let stale: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, entry)| !Self::is_live(entry, now_ms, procs))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &stale {
            self.entries.remove(id);
            if self.claim.as_deref() == Some(id.as_str()) {
                self.claim = None;
            }
        }
        stale
    }
}
