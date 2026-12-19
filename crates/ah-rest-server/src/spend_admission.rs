// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The locks that serialize spend admission (`specs/Task-Orchestration-SDK.md`
//! § "Spend budget", `specs/Spend-Circuit-Breakers.md` § "Boundary 2").
//!
//! Admission reads committed spend and in-flight reservations, decides, and
//! records the admitted sub-session, whose row holds the reservation. Two
//! admissions that both read before either records each admit against the
//! same headroom. [`AdmissionLocks::take`] is the one place every admitting
//! path takes its locks, in one fixed order:
//!
//! 1. this process's lock of the task, when the admission is into a task;
//! 2. this process's lock of the organization;
//! 3. the database's locks, the task's and then the organization's
//!    ([`ah_local_db::SpendAdmissionLock`]: transaction-scoped advisory locks on
//!    PostgreSQL, held until the value is dropped).
//!
//! The database's locks are what serialize admissions made by different server
//! processes over one PostgreSQL database. The in-process locks stay in front
//! of them for two reasons. On SQLite they are the serialization: SQLite
//! serves one server process, and its writer lock cannot be held across the
//! admission's writes on other connections (see the `ah_local_db` module).
//! On PostgreSQL they make a process's concurrent admissions into one
//! organization wait in memory rather than each parking a pooled connection on
//! the advisory lock, so a burst of spawns in one organization holds at most
//! one connection per process while it waits. Admissions into different
//! organizations each hold one, and the database's lock bounds those at half
//! the pool, so the connections the admissions themselves read and write
//! through stay available.
//!
//! The in-process locks are kept per database handle
//! ([`ah_local_db::Database::extension`]), which in a server is per process: a
//! server opens its database once. Two servers built in one test process over
//! one database therefore lock like two processes, which is what the
//! cross-process tests rely on.
//!
//! The order matters only between the task's and the organization's locks. A
//! path that takes only the organization's (a Manager turn) never holds it
//! while waiting for a task's, so no two admissions wait on each other in a
//! cycle.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use crate::error::{ServerError, ServerResult};
use crate::state::AppState;

/// One process's admission locks, keyed by task and by organization. Kept as
/// an extension of the server's database handle (module docs).
#[derive(Default)]
struct InProcessAdmissionLocks {
    tasks: StdMutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    orgs: StdMutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl InProcessAdmissionLocks {
    /// The lock of `key` in `registry`, created on first use.
    fn lock_of(
        registry: &StdMutex<HashMap<String, Arc<AsyncMutex<()>>>>,
        key: &str,
    ) -> ServerResult<Arc<AsyncMutex<()>>> {
        let mut registry = registry
            .lock()
            .map_err(|_| ServerError::Internal("admission lock registry poisoned".to_string()))?;
        Ok(Arc::clone(
            registry.entry(key.to_string()).or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        ))
    }
}

/// The locks of one admission, held until dropped (module docs).
///
/// Whoever admits keeps this alive until the work it admitted is recorded (the
/// sub-session's row committed), so the next admission in any process reads
/// after it.
pub(crate) struct AdmissionLocks {
    /// The database's locks. Declared first, so they are released before the
    /// in-process locks: a waiter in this process then finds them free.
    _database: ah_local_db::SpendAdmissionLock,
    /// This process's organization lock. Never read.
    _org: OwnedMutexGuard<()>,
    /// This process's task lock, when the admission is into a task. Never read.
    _task: Option<OwnedMutexGuard<()>>,
}

impl AdmissionLocks {
    /// Take the admission locks of `org_id`, and first of `task_id` when the
    /// admission is into a task, in the order the module docs give.
    pub(crate) async fn take(
        state: &AppState,
        org_id: &str,
        task_id: Option<&str>,
    ) -> ServerResult<Self> {
        let locks = state.db.extension::<InProcessAdmissionLocks>();
        let task = match task_id {
            Some(task_id) => {
                Some(InProcessAdmissionLocks::lock_of(&locks.tasks, task_id)?.lock_owned().await)
            }
            None => None,
        };
        let org = InProcessAdmissionLocks::lock_of(&locks.orgs, org_id)?.lock_owned().await;
        // Boxed: every admitting route's future would otherwise carry the
        // database round trips' state inline, and those futures already sit
        // near a debug-build test thread's stack limit.
        let database = Box::pin(ah_local_db::SpendAdmissionLock::take(
            state.db.as_ref(),
            org_id,
            task_id,
        ))
        .await
        .map_err(|error| {
            ServerError::Internal(format!("taking the spend admission lock: {error}"))
        })?;
        Ok(Self {
            _database: database,
            _org: org,
            _task: task,
        })
    }
}
