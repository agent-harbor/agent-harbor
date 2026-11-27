// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a recording append needs to know about its session, kept in the
//! session's topic ([`crate::active_session::ActiveSession::ingest`]) so a
//! steady-state append reads it from memory instead of the database (Hub
//! Hot-Path Performance HHP-M5, audit rows I1 and I2: each of these facts was
//! one or more database reads per append, ~10-19 KB of page reads each).
//!
//! # Ownership and invalidation
//!
//! Ingest owns the slot's contents. The routes that change a fact invalidate
//! the slot ([`IngestSlot::invalidate`]): a re-registration that starts or
//! advances the session's recording generation, `PUT /direct` (the direct
//! origin), a finalize, a re-import's truncation; a deleted session's topic is
//! removed with it. Every invalidation bumps the slot's version.
//!
//! # The stale-generation rule
//!
//! An append must never write under a generation the session no longer has.
//! The append reads the facts and the version ([`IngestSlot::snapshot`]), and
//! re-checks the version ([`IngestSlot::still`]) while it holds the session's
//! events lock, right before its write. A generation change holds that same
//! lock while it invalidates the slot. So either the change came first, the
//! append sees the new version and retries with fresh facts, or the append's
//! write came first and the change waits for the lock to truncate after it.
//!
//! # Locks
//!
//! The slot's mutex is a leaf lock: held only to copy or replace the facts,
//! never across `.await` or I/O, and never taken while the topic's publish
//! lock (the fan-out mutex) is held.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

/// A session's facts, as one append needs them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IngestFacts {
    /// The session's recording generation: `None` for a session whose
    /// recording the server ingests from the running session; `Some` for one
    /// whose origin uploads it under recording generations.
    pub generation: Option<u64>,
    /// The device a direct session's recording is uploaded from; `None` for
    /// a session that is not direct.
    pub direct_origin: Option<String>,
    /// The highest frame sequence acknowledged (the `recordings_index`
    /// high-water mark), 0 when the session has no row yet.
    pub acknowledged_seq: u64,
    /// Whether the recording is finalized (appends are refused).
    pub finalized: bool,
}

/// The ingest slot of a session's topic. See the module documentation.
#[derive(Debug, Default)]
pub struct IngestSlot {
    facts: Mutex<Option<IngestFacts>>,
    version: AtomicU64,
}

impl IngestSlot {
    /// The current version and facts (`None`: not known; read them from the
    /// database and [`Self::fill`] the slot), read together.
    pub fn snapshot(&self) -> (u64, Option<IngestFacts>) {
        let facts = lock(&self.facts);
        (self.version.load(Ordering::Acquire), facts.clone())
    }

    /// Store facts read from the database after [`Self::snapshot`] returned
    /// `seen_version`, unless the slot was invalidated meanwhile (the facts
    /// may predate that change). Returns whether they were stored.
    pub fn fill(&self, seen_version: u64, facts: IngestFacts) -> bool {
        let mut slot = lock(&self.facts);
        if self.version.load(Ordering::Acquire) != seen_version {
            return false;
        }
        *slot = Some(facts);
        true
    }

    /// Forget the facts and bump the version: a fact changed. Called by the
    /// route that changed it; a generation change calls it while holding the
    /// session's events lock.
    pub fn invalidate(&self) {
        let mut slot = lock(&self.facts);
        self.version.fetch_add(1, Ordering::AcqRel);
        *slot = None;
    }

    /// Whether the slot is still at `version`: an append checks it under the
    /// session's events lock, right before its write.
    pub fn still(&self, version: u64) -> bool {
        self.version.load(Ordering::Acquire) == version
    }

    /// Raise the known high-water mark to `seq` after an append's commit (the
    /// mark only rises, so this is no invalidation).
    pub fn raise_acknowledged_seq(&self, seq: u64) {
        if let Some(facts) = lock(&self.facts).as_mut() {
            facts.acknowledged_seq = facts.acknowledged_seq.max(seq);
        }
    }

    /// The current version.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }
}

/// Invalidate `session_id`'s ingest slot, when the session has a topic: for
/// the routes that change one of its facts (module documentation). A route
/// that changes the recording generation calls it after its transaction
/// commits and before it releases the session's events lock.
pub fn invalidate(state: &crate::state::AppState, session_id: &str) {
    if let Some(topic) =
        state.session_store.active_sessions().and_then(|topics| topics.get(session_id))
    {
        topic.ingest().invalidate();
    }
}

/// [`invalidate`] for a route that changed `session_id`'s recording
/// generation (a re-import, or a re-registration that advances it): the
/// session's topic forgets its ingest facts and is told its producer's
/// numbering restarted ([`generation_changed_on`]). Called, like
/// [`invalidate`] on that path, after the transaction commits and before the
/// session's events lock is released.
pub fn generation_changed(state: &crate::state::AppState, session_id: &str) {
    if let Some(topic) =
        state.session_store.active_sessions().and_then(|topics| topics.get(session_id))
    {
        generation_changed_on(&topic);
    }
}

/// A new recording generation, at the session's topic: the ingest slot is
/// invalidated, and a producer-numbered topic turns history-only
/// ([`ActiveSession::producer_restarted`]; a store-numbered one is left as it
/// is), since the new generation's uploads number from 1 again.
///
/// [`ActiveSession::producer_restarted`]: crate::active_session::ActiveSession::producer_restarted
pub fn generation_changed_on(topic: &crate::active_session::ActiveSession) {
    topic.ingest().invalidate();
    topic.producer_restarted();
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic under this short section leaves consistent state.
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn facts(generation: Option<u64>) -> IngestFacts {
        IngestFacts {
            generation,
            ..IngestFacts::default()
        }
    }

    #[test]
    fn a_fill_after_an_invalidation_is_refused() {
        let slot = IngestSlot::default();
        let (seen, known) = slot.snapshot();
        assert_eq!(known, None);
        // A generation change lands while the reader is at the database.
        slot.invalidate();
        assert!(
            !slot.fill(seen, facts(Some(1))),
            "stale facts must not be stored"
        );
        assert_eq!(slot.snapshot().1, None);
        let (seen, _) = slot.snapshot();
        assert!(slot.fill(seen, facts(Some(2))));
        assert_eq!(slot.snapshot().1, Some(facts(Some(2))));
    }

    #[test]
    fn the_mark_only_rises_and_is_no_invalidation() {
        let slot = IngestSlot::default();
        let (seen, _) = slot.snapshot();
        assert!(slot.fill(seen, facts(None)));
        slot.raise_acknowledged_seq(7);
        slot.raise_acknowledged_seq(3);
        let (version, known) = slot.snapshot();
        assert_eq!(version, seen);
        assert_eq!(known.map(|f| f.acknowledged_seq), Some(7));
    }

    /// The stale-generation rule at the slot: an append that read the facts
    /// before an invalidation never finds its version still current, however
    /// the two interleave.
    #[test]
    fn an_invalidation_is_seen_by_every_append_that_read_before_it() {
        for _ in 0..200 {
            let slot = Arc::new(IngestSlot::default());
            let (seen, _) = slot.snapshot();
            assert!(slot.fill(seen, facts(None)));
            let (read_version, _) = slot.snapshot();
            let invalidator = std::thread::spawn({
                let slot = Arc::clone(&slot);
                move || slot.invalidate()
            });
            invalidator.join().expect("invalidator");
            assert!(
                !slot.still(read_version),
                "the append must see the invalidation"
            );
            assert_eq!(slot.snapshot().1, None);
        }
    }

    /// HHP-M5's stale-generation rule, with the registry's real events lock:
    /// an append that read its session's facts, then waits for the events
    /// lock while a generation change (a re-import) holds it and invalidates
    /// the slot, writes nothing once it gets the lock; the next append, which
    /// reads the new facts, writes.
    #[cfg(feature = "test-support")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_append_that_read_before_a_generation_change_writes_nothing() {
        use crate::ahr_events::{AhrEventWriterRegistry, events_ahr_path};
        use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, RecAgentEvent, Record};

        let dir = tempfile::tempdir().expect("tempdir");
        let registry = Arc::new(AhrEventWriterRegistry::new(
            dir.path().to_path_buf(),
            ah_core::EventStoragePolicy::AhrOnly,
        ));
        let mut lock_waits = registry.observe_lock_waits();
        let record = || {
            Record::AgentEvent(RecAgentEvent::new(
                1,
                1,
                EVENT_TAG_AGENT_MESSAGE,
                b"{}".to_vec(),
            ))
        };
        let slot = Arc::new(IngestSlot::default());
        let (seen, _) = slot.snapshot();
        assert!(slot.fill(seen, facts(None)));
        // The append read the facts: a live session (no generation).
        let (read_version, read) = slot.snapshot();
        assert_eq!(read.map(|f| f.generation), Some(None));

        // A re-import takes the session's events lock...
        let reimport = registry.lock_session("raced").await.expect("events lock");
        // ...while the append's write waits for it.
        let append = tokio::task::spawn_blocking({
            let (registry, slot) = (Arc::clone(&registry), Arc::clone(&slot));
            move || {
                registry.write_raw_records_if("raced", vec![record()], || slot.still(read_version))
            }
        });
        let waiting = tokio::time::timeout(std::time::Duration::from_secs(30), lock_waits.recv())
            .await
            .expect("the append waits for the events lock");
        assert_eq!(waiting.as_deref(), Some("raced"));
        // The re-import changes the generation, invalidates the slot under the
        // lock, and releases it.
        slot.invalidate();
        drop(reimport);

        let outcome = append.await.expect("append");
        assert!(
            outcome.is_none(),
            "an append with stale facts must not write: {outcome:?}"
        );
        let path = events_ahr_path(dir.path(), "raced");
        assert!(
            std::fs::metadata(&path).map_or(true, |meta| meta.len() == 0),
            "nothing reached the recording"
        );

        // The retry reads the new facts and writes.
        let (seen, known) = slot.snapshot();
        assert_eq!(known, None);
        assert!(slot.fill(seen, facts(Some(2))));
        let (version, _) = slot.snapshot();
        let outcome = tokio::task::spawn_blocking({
            let (registry, slot) = (Arc::clone(&registry), Arc::clone(&slot));
            move || registry.write_raw_records_if("raced", vec![record()], || slot.still(version))
        })
        .await
        .expect("retry");
        assert!(matches!(outcome, Some((1, None))), "{outcome:?}");
    }
}
