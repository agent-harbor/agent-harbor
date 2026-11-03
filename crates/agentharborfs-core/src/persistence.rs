// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Group commit of a persistent core's changes to its store
//! (`specs/AgentHarborFS/AgentHarborFS-Persistence.md` § Transactions and
//! durability).
//!
//! Changes accumulate in memory and are committed at the latest after
//! [`COMMIT_INTERVAL`], by a background committer, and immediately on
//! `fsync`, on every snapshot and branch operation, and on shutdown. A
//! commit makes the blobs written since the previous one durable first, then
//! writes the changed objects and the branch records in one SQLite
//! transaction, so a committed transaction never references content that is
//! not on disk.
//!
//! Lock order: the store lock ([`Persistence::lock_store`]) is always taken
//! first, before `nodes` or `branches`; it is what serializes commits with
//! snapshot and branch operations.

use crate::error::FsResult;
use crate::node_tables::{DirtyObject, NodeTables};
use crate::persist::Store;
use crate::storage::StorageBackend;
use crate::types::BranchId;
use crate::vfs::Branch;
use ahash::AHashMap as HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

/// How long a change may wait before it is committed.
pub(crate) const COMMIT_INTERVAL: Duration = Duration::from_secs(1);

pub(crate) struct Persistence {
    store: Mutex<Store>,
    nodes: Arc<Mutex<NodeTables>>,
    branches: Arc<Mutex<HashMap<BranchId, Branch>>>,
    next_node_id: Arc<AtomicU64>,
    storage: Arc<dyn StorageBackend>,
    stopping: Mutex<bool>,
    wake: Condvar,
    committer: Mutex<Option<JoinHandle<()>>>,
}

impl Persistence {
    pub(crate) fn new(
        store: Store,
        nodes: Arc<Mutex<NodeTables>>,
        branches: Arc<Mutex<HashMap<BranchId, Branch>>>,
        next_node_id: Arc<AtomicU64>,
        storage: Arc<dyn StorageBackend>,
    ) -> Arc<Self> {
        let this = Arc::new(Self {
            store: Mutex::new(store),
            nodes,
            branches,
            next_node_id,
            storage,
            stopping: Mutex::new(false),
            wake: Condvar::new(),
            committer: Mutex::new(None),
        });
        let weak = Arc::downgrade(&this);
        let handle = std::thread::Builder::new()
            .name("agentharborfs-commit".into())
            .spawn(move || committer_loop(weak))
            .expect("spawn the AgentHarborFS committer");
        *this.committer.lock().unwrap() = Some(handle);
        this
    }

    /// The store, locked. Taken before any other core lock.
    pub(crate) fn lock_store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The store, locked, with everything changed so far committed: the
    /// store then holds every version the core does, which is what a
    /// scope's removal decides reclamation from.
    pub(crate) fn lock_store_committed(&self) -> FsResult<MutexGuard<'_, Store>> {
        let mut store = self.lock_store();
        self.commit_locked(&mut store)?;
        Ok(store)
    }

    /// Remove blobs the committed store no longer references. Returns the
    /// bytes freed. A blob that cannot be removed now (open elsewhere on a
    /// platform that refuses that) is left for the sweep on the next open.
    pub(crate) fn reclaim(&self, blobs: &[u64]) -> u64 {
        let Some(backend) = self.storage.as_any().downcast_ref::<crate::storage::HostFsBackend>()
        else {
            return 0;
        };
        let mut freed = 0;
        for &blob in blobs {
            let id = crate::types::ContentId::new(blob);
            let len = backend.blob_len(id).unwrap_or(0);
            match backend.remove_blob(id) {
                Ok(()) => freed += len,
                Err(error) => {
                    tracing::warn!(blob, ?error, "could not remove a blob; the next open will")
                }
            }
        }
        freed
    }

    /// Commit everything changed so far.
    pub(crate) fn commit(&self) -> FsResult<()> {
        let mut store = self.lock_store();
        self.commit_locked(&mut store)
    }

    fn commit_locked(&self, store: &mut Store) -> FsResult<()> {
        let (changes, released) = {
            let mut nodes = self.nodes.lock().unwrap();
            (nodes.drain_changes(None), nodes.drain_released())
        };
        let result = (|| {
            self.storage.sync_written()?;
            let branches: Vec<Branch> = self.branches.lock().unwrap().values().cloned().collect();
            store.commit(
                &changes,
                &released,
                &branches,
                self.next_node_id.load(Ordering::Relaxed),
            )
        })();
        if result.is_err() {
            // Not lost: the next commit retries them.
            self.restore(&changes);
            self.nodes.lock().unwrap().restore_released(released);
        }
        result
    }

    fn restore(&self, changes: &[DirtyObject]) {
        let mut nodes = self.nodes.lock().unwrap();
        for (branch, id, _) in changes {
            nodes.mark_changed(*branch, *id);
        }
    }

    fn has_changes(&self) -> bool {
        self.nodes.lock().unwrap().has_changes()
    }

    /// Stop the committer and commit what is left. Idempotent.
    pub(crate) fn shutdown(&self) -> FsResult<()> {
        *self.stopping.lock().unwrap() = true;
        self.wake.notify_all();
        if let Some(handle) = self.committer.lock().unwrap().take() {
            if handle.thread().id() != std::thread::current().id() {
                let _ = handle.join();
            }
        }
        self.commit()
    }
}

fn committer_loop(this: Weak<Persistence>) {
    loop {
        let Some(p) = this.upgrade() else {
            return;
        };
        {
            let stopping = p.stopping.lock().unwrap();
            let (stopping, _) =
                p.wake.wait_timeout_while(stopping, COMMIT_INTERVAL, |stop| !*stop).unwrap();
            if *stopping {
                return;
            }
        }
        if p.has_changes() {
            if let Err(e) = p.commit() {
                tracing::warn!(error = %e, "AgentHarborFS commit failed; retrying");
            }
        }
    }
}
