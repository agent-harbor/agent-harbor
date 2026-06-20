// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executor-side accepted-epoch store — Durable-Execution-State-and-HA M4 (§4).
//!
//! Every executor RPC carries the canonical tuple
//! `{cell_id, shard_id, shard_epoch, operation_id}`. The executor **rejects
//! any `shard_epoch` lower than the highest it has accepted for that exact
//! `(cell_id, shard_id)`** — so a buffered command from an *old* owner of
//! shard A cannot execute, while shard B's independent epoch is unaffected.
//!
//! The accepted-epoch state is persisted **keyed by `(cell_id, shard_id)`,
//! NEVER by team and NEVER as one global value**, and it survives an executor
//! **process restart**: an in-memory "highest epoch seen" would not stop an
//! executor that restarted and then received an old buffered command. This
//! store is the `executor_accepted_epochs` table that gives that durability.

use sqlx::{AnyPool, Row};

use crate::db_time::db_now;
use crate::dialect::portable;

/// Outcome of an executor-side epoch check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpochCheck {
    /// The RPC's epoch is >= the highest accepted for `(cell_id, shard_id)`;
    /// it was recorded as the new high-water mark (if higher) and accepted.
    Accepted,
    /// The RPC's epoch is below the highest accepted for `(cell_id, shard_id)`
    /// — a stale-owner RPC. Rejected; nothing was mutated.
    Rejected {
        /// The highest epoch already accepted for the key.
        highest_accepted: i64,
    },
}

/// Errors specific to the executor-epoch store.
#[derive(Debug, thiserror::Error)]
pub enum ExecutorEpochError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

/// Result alias.
pub type ExecutorEpochResult<T> = std::result::Result<T, ExecutorEpochError>;

/// Durable per-`(cell_id, shard_id)` highest-accepted-epoch store.
pub struct ExecutorEpochStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> ExecutorEpochStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Read the highest accepted epoch for `(cell_id, shard_id)`, or `None`
    /// when this executor has never accepted an RPC for that key.
    pub async fn highest_accepted(
        &self,
        cell_id: &str,
        shard_id: &str,
    ) -> ExecutorEpochResult<Option<i64>> {
        let sql = portable(
            self.pool,
            "SELECT accepted_epoch FROM executor_accepted_epochs \
             WHERE cell_id = ? AND shard_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql)
        .bind(cell_id)
        .bind(shard_id)
        .fetch_optional(self.pool)
        .await?;
        match row {
            None => Ok(None),
            Some(row) => Ok(Some(row.try_get::<i64, _>("accepted_epoch")?)),
        }
    }

    /// **Check-and-record (§4).** Accept the RPC iff `epoch` is >= the highest
    /// accepted for `(cell_id, shard_id)`; reject it otherwise. On accept, the
    /// stored high-water mark is bumped to `epoch` when it is strictly higher
    /// (a monotonic, durable, per-key value). This is the executor's fencing
    /// gate; it persists across process restarts because it is a DB row, not
    /// in-memory state.
    ///
    /// The whole operation is a single atomic upsert + conditional bump so two
    /// concurrent RPCs for the same key can never both be accepted at a stale
    /// epoch.
    pub async fn check_and_record(
        &self,
        cell_id: &str,
        shard_id: &str,
        epoch: i64,
    ) -> ExecutorEpochResult<EpochCheck> {
        let now = db_now(self.pool).await?;

        // Insert the row if absent (first sight of this key); never lowers an
        // existing value. The `WHERE` on the conflict path guarantees the
        // stored value only ever moves up.
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO executor_accepted_epochs (cell_id, shard_id, accepted_epoch, updated_at)
            VALUES (?, ?, ?, ?)
            ON CONFLICT(cell_id, shard_id) DO UPDATE SET
                accepted_epoch = CASE
                    WHEN excluded.accepted_epoch > executor_accepted_epochs.accepted_epoch
                    THEN excluded.accepted_epoch
                    ELSE executor_accepted_epochs.accepted_epoch
                END,
                updated_at = CASE
                    WHEN excluded.accepted_epoch > executor_accepted_epochs.accepted_epoch
                    THEN excluded.updated_at
                    ELSE executor_accepted_epochs.updated_at
                END
            "#,
        )
        .await?;
        sqlx::query(&sql)
        .bind(cell_id)
        .bind(shard_id)
        .bind(epoch)
        .bind(&now)
        .execute(self.pool)
        .await?;

        // Read back the now-authoritative high-water mark and decide. If the
        // stored value exceeds the RPC's epoch, the RPC is stale → reject.
        let highest = self.highest_accepted(cell_id, shard_id).await?.unwrap_or(epoch);
        if epoch < highest {
            Ok(EpochCheck::Rejected {
                highest_accepted: highest,
            })
        } else {
            Ok(EpochCheck::Accepted)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;

    #[tokio::test]
    async fn rejects_below_highest_per_shard_and_persists() {
        let db = Database::open_in_memory().await.unwrap();
        let store = ExecutorEpochStore::new(db.pool());

        // First sight: epoch 5 accepted, high-water = 5.
        assert_eq!(
            store.check_and_record("c", "shardA", 5).await.unwrap(),
            EpochCheck::Accepted
        );
        // Higher epoch advances the mark.
        assert_eq!(
            store.check_and_record("c", "shardA", 6).await.unwrap(),
            EpochCheck::Accepted
        );
        // A stale epoch (3 < 6) is rejected, and the mark is NOT lowered.
        assert!(matches!(
            store.check_and_record("c", "shardA", 3).await.unwrap(),
            EpochCheck::Rejected {
                highest_accepted: 6
            }
        ));
        assert_eq!(
            store.highest_accepted("c", "shardA").await.unwrap(),
            Some(6)
        );

        // A different shard has an independent mark.
        assert_eq!(
            store.check_and_record("c", "shardB", 2).await.unwrap(),
            EpochCheck::Accepted
        );
        assert_eq!(
            store.highest_accepted("c", "shardB").await.unwrap(),
            Some(2)
        );
        // shardB at 2 is accepted even though shardA is at 6 (per-shard keying).
    }
}
