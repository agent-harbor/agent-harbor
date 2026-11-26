// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's writer of its `recordings_index` high-water marks
//! (`specs/Auto-Daemonization.md` § Work that runs once per host, R1;
//! milestone RA-M1a of `milestones/2026-11-25-Single-Instance-Work.milestones.org`).
//!
//! The recording aggregator counts every event it appends to a session's
//! `events.ahr` and mirrors that count into the session's
//! `recordings_index.acknowledged_seq`. The mark is an index of the
//! recording, not an acknowledgement: no recorder waits for it, and a daemon
//! that adopts a session after a restart counts the events on disk. So the
//! marks of one session can be coalesced: only the highest one matters, and
//! writing it subsumes every lower one.
//!
//! Before, each event spawned its own task, which inserted the session's row
//! if missing and then raised the mark: two durable commits per event under
//! `synchronous=FULL`, and an unbounded number of tasks queued on the
//! database's pool while it was slow (the production daemon's pool-acquire
//! waits over 2 s). Now:
//!
//! - **The mark is kept in memory.** A mark at or below the one already
//!   committed, being committed, or pending is not written at all, so a
//!   session whose count did not move costs no commit (a recorder that
//!   reconnects to an idle session, the syncs at registration and
//!   disconnect).
//! - **One writer per session, at most.** A mark is left in the session's
//!   pending slot; a writer task is started only when none is running, and it
//!   ends as soon as it finds the slot empty. The pending slot holds one mark,
//!   so the work queued per session is bounded by one, however fast the
//!   recorder sends, and nothing is lost: the writer always writes the latest
//!   mark. No backpressure on the recorder's link is needed.
//! - **The write is the group commit.** Each mark goes through
//!   [`Database::bump_acknowledged_seq_grouped`] (HHP-M5), which writes every
//!   session's bump that queued meanwhile in one transaction, and whose upsert
//!   also creates a missing row: a session's first mark pays no write of its
//!   own.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use ah_local_db::Database;
use ah_rest_server::ahr_events::events_ahr_path;
use anyhow::{Context, Result};
use tracing::warn;

/// What this daemon knows of one session's mark.
#[derive(Debug, Default)]
struct SessionMark {
    /// The highest mark committed by this daemon; `None` before its first
    /// commit, when the row may not exist yet.
    committed: Option<u64>,
    /// The mark the session's writer is committing now.
    in_flight: Option<u64>,
    /// The latest mark not yet handed to a commit.
    pending: Option<u64>,
    /// Whether a writer task runs for the session.
    writer_running: bool,
}

impl SessionMark {
    /// The highest mark already written or on its way.
    fn known(&self) -> Option<u64> {
        [self.committed, self.in_flight, self.pending].into_iter().flatten().max()
    }
}

/// The daemon's `recordings_index` writer. Cheap to clone; every clone shares
/// the same marks and writers.
#[derive(Clone)]
pub(crate) struct RecordingIndexUpdater {
    db: Database,
    recordings_dir: PathBuf,
    marks: Arc<Mutex<HashMap<String, SessionMark>>>,
    /// A test hook: while `true`, writers wait before each commit.
    paused: Arc<tokio::sync::watch::Sender<bool>>,
}

impl RecordingIndexUpdater {
    pub(crate) fn new(db: Database, recordings_dir: PathBuf) -> Self {
        Self {
            db,
            recordings_dir,
            marks: Arc::default(),
            paused: Arc::new(tokio::sync::watch::Sender::new(false)),
        }
    }

    /// The daemon database the marks are written to.
    pub(crate) fn db(&self) -> &Database {
        &self.db
    }

    /// Raise `session_id`'s mark to `acknowledged_seq` in the background:
    /// called for every event appended to the session's recording. Never
    /// blocks and never waits for the database.
    pub(crate) fn mark(&self, session_id: &str, acknowledged_seq: u64) {
        let start_writer = {
            let mut marks = self.lock();
            let mark = marks.entry(session_id.to_string()).or_default();
            if mark.known().is_some_and(|known| known >= acknowledged_seq) {
                return;
            }
            mark.pending = Some(acknowledged_seq);
            !std::mem::replace(&mut mark.writer_running, true)
        };
        if !start_writer {
            return;
        }
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(self.clone().write_marks(session_id.to_string()));
            }
            Err(_) => {
                // Without a runtime nothing can write: forget the claim, so a
                // later mark on a runtime starts a writer. The next sync of
                // the session writes the count.
                let mut marks = self.lock();
                if let Some(mark) = marks.get_mut(session_id) {
                    mark.writer_running = false;
                    mark.pending = None;
                }
                warn!(
                    session_id = %session_id,
                    acknowledged_seq,
                    "no runtime to write the daemon-local recordings_index mark on"
                );
            }
        }
    }

    /// Make `session_id`'s row exist with a mark of at least
    /// `acknowledged_seq`, and return once it is committed: the registration,
    /// disconnect and adoption paths, which read the row after. Writes
    /// nothing when this daemon already committed such a mark.
    pub(crate) async fn sync(&self, session_id: &str, acknowledged_seq: u64) -> Result<()> {
        let committed = self.lock().get(session_id).and_then(|mark| mark.committed);
        if committed.is_some_and(|committed| committed >= acknowledged_seq) {
            return Ok(());
        }
        self.commit(session_id, acknowledged_seq).await
    }

    /// The session's writer: commit the pending mark until there is none,
    /// then end. The `writer_running` claim is released under the same lock
    /// that finds the slot empty, so a mark left after it starts a new writer.
    async fn write_marks(self, session_id: String) {
        loop {
            let mut paused = self.paused.subscribe();
            // The sender lives as long as `self`, so the wait cannot fail.
            let _ = paused.wait_for(|paused| !paused).await;
            let seq = {
                let mut marks = self.lock();
                let Some(mark) = marks.get_mut(&session_id) else {
                    return;
                };
                match mark.pending.take() {
                    Some(seq) => {
                        mark.in_flight = Some(seq);
                        seq
                    }
                    None => {
                        mark.writer_running = false;
                        return;
                    }
                }
            };
            if let Err(err) = self.commit(&session_id, seq).await {
                // The mark is not retried: the next event's mark, or the sync
                // at the session's disconnect, writes a higher one.
                warn!(
                    session_id = %session_id,
                    acknowledged_seq = seq,
                    // The whole chain: the context alone hides the cause
                    // (a pool timeout, a busy database).
                    error = %format!("{err:#}"),
                    "failed to update daemon-local recordings_index row"
                );
            }
            if let Some(mark) = self.lock().get_mut(&session_id) {
                mark.in_flight = None;
            }
        }
    }

    /// One grouped commit of `seq` for `session_id`, then the committed mark
    /// is raised in memory.
    async fn commit(&self, session_id: &str, seq: u64) -> Result<()> {
        let events_path = events_ahr_path(&self.recordings_dir, session_id);
        let seq_i64 = i64::try_from(seq)
            .with_context(|| format!("recordings_index mark {seq} for {session_id} overflows"))?;
        self.db
            .bump_acknowledged_seq_grouped(session_id, &events_path.to_string_lossy(), seq_i64)
            .await
            .with_context(|| {
                format!("raising recordings_index acknowledged_seq for {session_id} to {seq}")
            })?;
        let mut marks = self.lock();
        let mark = marks.entry(session_id.to_string()).or_default();
        mark.committed = Some(mark.committed.map_or(seq, |committed| committed.max(seq)));
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, SessionMark>> {
        // A panic while holding the lock leaves marks that are still valid
        // lower bounds: keep using them.
        self.marks.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Hold every writer before its next commit (`true`), or release them.
    #[cfg(test)]
    pub(crate) fn pause_for_tests(&self, paused: bool) {
        self.paused.send_replace(paused);
    }

    /// The sessions whose writer task runs now.
    #[cfg(test)]
    pub(crate) fn running_writers_for_tests(&self) -> usize {
        self.lock().values().filter(|mark| mark.writer_running).count()
    }

    /// Wait until no writer runs and no mark is pending.
    #[cfg(test)]
    pub(crate) async fn settled_for_tests(&self) {
        loop {
            let busy =
                self.lock().values().any(|mark| mark.writer_running || mark.pending.is_some());
            if !busy {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }
}
