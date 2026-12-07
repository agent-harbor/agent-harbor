// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The database's spend-admission locks (`specs/Task-Orchestration-SDK.md`
//! § "Spend budget", `specs/Spend-Circuit-Breakers.md` § "Boundary 2").
//!
//! Spend admission reads committed spend and in-flight reservations, decides,
//! and then records the admitted sub-session, whose row is what holds the
//! reservation. Two server processes serving one task or one organization must
//! not both read before either records, or each admits against the same
//! headroom. An in-process mutex cannot span processes, so the lock is taken
//! in the database that every process shares.
//!
//! **PostgreSQL.** [`SpendAdmissionLock::take`] opens a transaction on a
//! connection of its own and takes transaction-scoped advisory locks in it
//! ([`pg_advisory_xact_lock`]): the task's first, then the organization's. The
//! order is fixed, and a caller that takes only the organization's lock (an
//! `ask`'s hierarchical check, a Manager turn) never waits for a task's lock
//! while holding the organization's, so the locks cannot deadlock. The
//! transaction stays open, holding the locks, until the returned value is
//! dropped. The caller keeps it alive across its reads and until the admitted
//! sub-session's row is committed, so the next admission in any process reads
//! after that row exists. Dropping the value rolls the transaction back (sqlx
//! queues the rollback and flushes it as the connection returns to its pool),
//! which releases the locks; the transaction writes nothing.
//!
//! **Connections.** Each holder parks one pooled connection on its locking
//! transaction while its admission reads and writes through other connections
//! of the same pool. If every connection of the pool were parked that way, no
//! holder could get the connection its own reads need, and each would wait for
//! one until the pool's acquire timeout failed it. So at most half of the
//! pool's connections (at least one) are lock connections at a time
//! ([`lock_connection_slots`]); a further admission waits for a slot before it
//! takes a connection, and the other half of the pool stays available to the
//! holders' reads and writes and to every other request. The bound is kept per
//! database handle ([`Database::extension`]).
//!
//! The transaction sets `idle_in_transaction_session_timeout` to zero for
//! itself (`SET LOCAL`): the admission between the lock and the row can be
//! long (a branch copies its parent's workspace inside it), and a deployment
//! default that ended the idle locking transaction would release the lock
//! while the admission still relied on it.
//!
//! **Keys.** Each lock is one 64-bit advisory key,
//! `pg_catalog.hashtextextended(<name>, 0)` of a name in the
//! `spend-admission|` namespace: [`task_lock_name`] is
//! `spend-admission|task|<org id>|<task id>` and [`org_lock_name`] is
//! `spend-admission|org|<org id>`. The other advisory locks of this crate hash
//! names in their own namespaces (`spend-budget-approval|<org>`, the
//! enrollment, workspace-feed and mailbox-owner names, ...) or take
//! two-integer keys, which PostgreSQL keeps in a separate key space
//! (`objsubid` 2), so these names cannot meet theirs except by a 64-bit hash
//! collision. A test can wait on the same key with
//! `pg_catalog.hashtextextended(name, 0)`.
//!
//! **SQLite.** No database lock is taken: [`SpendAdmissionLock::take`]
//! returns a value that holds nothing. SQLite's only cross-connection lock is
//! its single writer lock, and an admission writes on other connections of the
//! pool while it holds its lock (the execution contract, the workspace
//! breaker's transition, the session row), so a transaction holding the
//! writer lock across the admission would block those writes until the busy
//! timeout failed them (an in-memory database has one connection, which would
//! wait forever). SQLite serves one server process
//! (`specs/Durable-Execution-State-and-HA.md` § 9: "The SQLite dialect is for
//! local single-node mode only"), and that process's in-process admission
//! locks serialize it.
//!
//! [`pg_advisory_xact_lock`]: https://www.postgresql.org/docs/current/functions-admin.html#FUNCTIONS-ADVISORY-LOCKS

use std::sync::{Arc, OnceLock};

use sqlx::{Any, Transaction};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::{Database, DatabaseBackend, Result};

/// The namespace every spend-admission lock name starts with.
pub const SPEND_ADMISSION_LOCK_NAMESPACE: &str = "spend-admission|";

/// The advisory-lock name of `task_id`'s admission lock in `org_id`.
pub fn task_lock_name(org_id: &str, task_id: &str) -> String {
    format!("{SPEND_ADMISSION_LOCK_NAMESPACE}task|{org_id}|{task_id}")
}

/// The advisory-lock name of organization `org_id`'s admission lock.
pub fn org_lock_name(org_id: &str) -> String {
    format!("{SPEND_ADMISSION_LOCK_NAMESPACE}org|{org_id}")
}

/// How many of a pool's `max_connections` connections may be parked on
/// locking transactions at once: half, and at least one (module docs).
pub fn lock_connection_slots(max_connections: u32) -> usize {
    usize::try_from(max_connections / 2).unwrap_or(usize::MAX).max(1)
}

/// The lock-connection slots of one database handle (module docs), sized from
/// its pool when the first admission takes a lock.
#[derive(Default)]
struct LockConnectionSlots(OnceLock<Arc<Semaphore>>);

/// The database's spend-admission locks of one admission, held until dropped
/// (module docs).
#[must_use = "the admission locks are released when this value is dropped"]
pub struct SpendAdmissionLock {
    /// The locking transaction on PostgreSQL; `None` on SQLite, where the
    /// in-process lock is the serialization. Dropping it rolls the
    /// transaction back, which releases its advisory locks.
    ///
    /// Behind a mutex only so the lock is `Sync`: an `AnyConnection` is `Send`
    /// but not `Sync`, and admitting routes hold a reference to the admission
    /// that carries this lock across awaits, which a handler future that must
    /// be `Send` allows only for a `Sync` value. Only
    /// [`SpendAdmissionLock::holds_database_lock`] locks it, briefly.
    transaction: std::sync::Mutex<Option<Transaction<'static, Any>>>,
    /// The lock-connection slot the transaction's connection takes; `None` on
    /// SQLite. Declared after `transaction`, so it is released only once the
    /// connection has been handed back towards the pool.
    _slot: Option<OwnedSemaphorePermit>,
}

// The admission that carries the lock is held across awaits of request
// handlers (see `transaction`).
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SpendAdmissionLock>();
};

impl std::fmt::Debug for SpendAdmissionLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpendAdmissionLock")
            .field("holds_database_lock", &self.holds_database_lock())
            .finish()
    }
}

impl SpendAdmissionLock {
    /// Take the admission locks of `org_id`, and first of `task_id` when the
    /// admission is into a task, waiting until every other holder in any
    /// process has released them.
    pub async fn take(db: &Database, org_id: &str, task_id: Option<&str>) -> Result<Self> {
        if db.backend() != DatabaseBackend::Postgres {
            return Ok(Self {
                transaction: std::sync::Mutex::new(None),
                _slot: None,
            });
        }
        let slots = Arc::clone(db.extension::<LockConnectionSlots>().0.get_or_init(|| {
            Arc::new(Semaphore::new(lock_connection_slots(
                db.pool().options().get_max_connections(),
            )))
        }));
        // The semaphore is never closed, so acquiring fails only if it were.
        let slot = slots
            .acquire_owned()
            .await
            .map_err(|error| crate::Error::generic(format!("lock connection slots: {error}")))?;
        let mut transaction = db.pool().begin().await?;
        sqlx::query("SET LOCAL idle_in_transaction_session_timeout = 0")
            .execute(&mut *transaction)
            .await?;
        // The task's lock before the organization's: the fixed order
        // (module docs).
        let names = task_id
            .map(|task_id| task_lock_name(org_id, task_id))
            .into_iter()
            .chain(std::iter::once(org_lock_name(org_id)));
        for name in names {
            sqlx::query(
                "SELECT pg_catalog.pg_advisory_xact_lock(pg_catalog.hashtextextended($1, 0))",
            )
            .bind(name)
            .execute(&mut *transaction)
            .await?;
        }
        Ok(Self {
            transaction: std::sync::Mutex::new(Some(transaction)),
            _slot: Some(slot),
        })
    }

    /// Whether this value holds database locks (PostgreSQL) rather than
    /// nothing (SQLite).
    pub fn holds_database_lock(&self) -> bool {
        self.transaction
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_connections_take_at_most_half_of_the_pool_and_at_least_one() {
        assert_eq!(lock_connection_slots(0), 1);
        assert_eq!(lock_connection_slots(1), 1);
        assert_eq!(lock_connection_slots(2), 1);
        assert_eq!(lock_connection_slots(3), 1);
        assert_eq!(lock_connection_slots(10), 5);
        assert_eq!(lock_connection_slots(50), 25);
    }

    #[test]
    fn lock_names_are_namespaced_and_distinct() {
        assert_eq!(task_lock_name("o", "t"), "spend-admission|task|o|t");
        assert_eq!(org_lock_name("o"), "spend-admission|org|o");
        assert_ne!(task_lock_name("o", "t"), org_lock_name("o"));
    }
}
