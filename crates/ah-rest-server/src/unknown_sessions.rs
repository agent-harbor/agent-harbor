// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The unknown-session cache (production hotfix HF4, 0.6.18).
//!
//! Clients keep polling the routes of sessions that are gone (deleted, or
//! never on this hub), mostly `GET /sessions/{id}/events`. Every such request
//! took pooled connections before it could answer `404`: the session scope
//! check ([`crate::handlers::sessions::caller_may_address_session`]) reads
//! the card row, the store's team scope and, on a single-user hub, the
//! legacy material probe. Under load each of those waited for the pool
//! (0.6.18: 361 such requests in 14 minutes waited 5181 s for it in all).
//!
//! An id that one request found to be no session of an organization (no
//! row, no legacy material, no fleet session) is remembered here for
//! [`UNKNOWN_SESSION_TTL`]. The next request for it, in that organization,
//! is answered `404` from memory, after the roster (which holds every active
//! session, so a session created since is found there first) and before
//! any read.
//!
//! **When an entry stops answering.** At once, when the session's row is
//! written through the lifecycle journal's roster feed
//! ([`crate::roster::session_written`]), or its recording is folded
//! ([`crate::roster::recording_folded`]): [`forget`]. A lookup that started
//! before such a write and ended after it is not remembered: a write marks
//! the id, and [`remember`] skips an id written since its lookup started.
//! Anything else that could bring the id into existence without either feed
//! (a raw insert, another process, a snapshot) is seen once the entry
//! expires, within [`UNKNOWN_SESSION_TTL`].
//!
//! At most [`UNKNOWN_SESSIONS_MAX`] entries: past it, expired ones are
//! dropped, and if that is not enough the cache starts over. Losing an entry
//! costs one read, never a wrong answer.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long an id found unknown answers `404` from memory.
pub(crate) const UNKNOWN_SESSION_TTL: Duration = Duration::from_secs(30);

/// The most ids (with their organizations, and the written marks) held.
pub(crate) const UNKNOWN_SESSIONS_MAX: usize = 16_384;

#[derive(Default)]
struct Entry {
    /// The organizations the id was found unknown in, and when.
    unknown_in: Vec<(String, Instant)>,
    /// The last write of the id the roster's feeds announced.
    written_at: Option<Instant>,
}

static ENTRIES: LazyLock<Mutex<HashMap<String, Entry>>> = LazyLock::new(Default::default);

/// Requests answered from the cache (tests, and the debug line).
static HITS: AtomicU64 = AtomicU64::new(0);

fn entries() -> MutexGuard<'static, HashMap<String, Entry>> {
    ENTRIES.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether `session_id` was found to be no session of `org_id` less than
/// [`UNKNOWN_SESSION_TTL`] ago, with no write of it announced since.
pub(crate) fn recently_unknown(org_id: &str, session_id: &str) -> bool {
    let mut entries = entries();
    let Some(entry) = entries.get_mut(session_id) else {
        return false;
    };
    entry.unknown_in.retain(|(_, at)| at.elapsed() < UNKNOWN_SESSION_TTL);
    let hit = entry.unknown_in.iter().any(|(org, _)| org == org_id);
    if entry.unknown_in.is_empty()
        && entry.written_at.is_none_or(|at| at.elapsed() >= UNKNOWN_SESSION_TTL)
    {
        entries.remove(session_id);
    }
    if hit {
        HITS.fetch_add(1, Ordering::Relaxed);
        tracing::debug!(
            session_id,
            org_id,
            "unknown session answered from memory (HF4)"
        );
    }
    hit
}

/// Remember that a lookup started at `started` found `session_id` to be no
/// session of `org_id`. Skipped when a write of the id was announced since
/// `started`.
pub(crate) fn remember(org_id: &str, session_id: &str, started: Instant) {
    let mut entries = entries();
    if entries
        .get(session_id)
        .and_then(|entry| entry.written_at)
        .is_some_and(|written| written >= started)
    {
        return;
    }
    make_room(&mut entries);
    let entry = entries.entry(session_id.to_string()).or_default();
    entry.unknown_in.retain(|(org, _)| org != org_id);
    entry.unknown_in.push((org_id.to_string(), Instant::now()));
}

/// The roster's feeds announced a write of `session_id` (its row, or its
/// recording's summary): it is no longer answered from memory, and a lookup
/// in flight does not remember it.
pub(crate) fn forget(session_id: &str) {
    let mut entries = entries();
    make_room(&mut entries);
    let entry = entries.entry(session_id.to_string()).or_default();
    entry.unknown_in.clear();
    entry.written_at = Some(Instant::now());
}

fn make_room(entries: &mut HashMap<String, Entry>) {
    if entries.len() < UNKNOWN_SESSIONS_MAX {
        return;
    }
    entries.retain(|_, entry| {
        entry.unknown_in.retain(|(_, at)| at.elapsed() < UNKNOWN_SESSION_TTL);
        !entry.unknown_in.is_empty()
            || entry.written_at.is_some_and(|at| at.elapsed() < UNKNOWN_SESSION_TTL)
    });
    if entries.len() >= UNKNOWN_SESSIONS_MAX {
        entries.clear();
    }
}

/// Requests answered from the cache so far.
#[cfg(test)]
pub(crate) fn hits() -> u64 {
    HITS.load(Ordering::Relaxed)
}

#[cfg(test)]
#[path = "unknown_sessions_tests.rs"]
mod tests;
