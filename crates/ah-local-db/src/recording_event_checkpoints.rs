// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recording event checkpoints (Hub Hot-Path Performance HHP-M6; migration
//! `20261127000300_recording_event_checkpoints`).
//!
//! Where in a session's `events.ahr` a reader resuming after an event index
//! may start decoding: block boundaries, each with the highest record
//! `event_idx` before it (a running maximum, so it never decreases along the
//! file). The REST server's recording-summary maintainer writes them with a
//! recording's summary, from the blocks it folds
//! (`ah_rest_server::recording_summaries`); a reader looks one up with
//! [`RecordingEventCheckpoints::before`] (`ah_rest_server::ahr_events`).
//!
//! Only a single-user server keeps these rows, like the summaries, so every
//! function runs on the local database outside any tenant transaction.
//! [`crate::RecordingSummaries::delete`] and
//! [`crate::RecordingSummaries::delete_on`] delete a session's checkpoints
//! with its summary.

use crate::dialect::{portable, portable_conn};

/// One checkpoint: a block boundary of a recording and the highest record
/// `event_idx` before it (-1 when there is none).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordingEventCheckpoint {
    pub block_off: u64,
    pub max_idx_before: i64,
}

/// The checkpoints of the recordings.
pub struct RecordingEventCheckpoints;

impl RecordingEventCheckpoints {
    /// Record `checkpoints` of `session_id`'s recording `file_identity`, in
    /// the caller's transaction. Checkpoints of another file are deleted, and
    /// when `from_start` (the fold read the file from its start: a new file,
    /// or one rewritten in place under the same identity) so are the file's
    /// own, which may not be block boundaries of its contents any more.
    pub async fn record_in_tx(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        file_identity: &str,
        from_start: bool,
        checkpoints: &[RecordingEventCheckpoint],
    ) -> crate::Result<()> {
        let forget = if from_start {
            "DELETE FROM recording_event_checkpoints WHERE session_id = ?"
        } else {
            "DELETE FROM recording_event_checkpoints WHERE session_id = ? AND file_identity <> ?"
        };
        let sql = portable_conn(conn, forget);
        let mut query = sqlx::query(&sql).bind(session_id);
        if !from_start {
            query = query.bind(file_identity);
        }
        query.execute(&mut *conn).await?;
        if checkpoints.is_empty() {
            return Ok(());
        }
        let sql = portable_conn(
            conn,
            "INSERT INTO recording_event_checkpoints \
             (session_id, org_id, file_identity, block_off, max_idx_before) \
             VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (session_id, file_identity, block_off) DO UPDATE SET \
             max_idx_before = excluded.max_idx_before",
        );
        for checkpoint in checkpoints {
            sqlx::query(&sql)
                .bind(session_id)
                .bind(org_id)
                .bind(file_identity)
                .bind(i64::try_from(checkpoint.block_off).unwrap_or(i64::MAX))
                .bind(checkpoint.max_idx_before)
                .execute(&mut *conn)
                .await?;
        }
        Ok(())
    }

    /// The last checkpoint of `session_id`'s recording `file_identity` before
    /// which no record has an index above `after_idx`: every record after
    /// `after_idx` lies at or after its offset. `None` when there is none
    /// (the reader starts at the recording's start).
    pub async fn before(
        pool: &sqlx::AnyPool,
        session_id: &str,
        file_identity: &str,
        after_idx: i64,
    ) -> crate::Result<Option<RecordingEventCheckpoint>> {
        let sql = portable(
            pool,
            "SELECT block_off, max_idx_before FROM recording_event_checkpoints \
             WHERE session_id = ? AND file_identity = ? AND max_idx_before <= ? \
             ORDER BY max_idx_before DESC, block_off DESC LIMIT 1",
        )
        .await?;
        let row: Option<(i64, i64)> = sqlx::query_as(&sql)
            .bind(session_id)
            .bind(file_identity)
            .bind(after_idx)
            .fetch_optional(pool)
            .await?;
        Ok(row.and_then(|(block_off, max_idx_before)| {
            Some(RecordingEventCheckpoint {
                block_off: u64::try_from(block_off).ok()?,
                max_idx_before,
            })
        }))
    }

    /// Every checkpoint of `session_id`, of any file, by offset (tests and
    /// diagnostics).
    pub async fn all(
        pool: &sqlx::AnyPool,
        session_id: &str,
    ) -> crate::Result<Vec<(String, RecordingEventCheckpoint)>> {
        let sql = portable(
            pool,
            "SELECT file_identity, block_off, max_idx_before FROM recording_event_checkpoints \
             WHERE session_id = ? ORDER BY file_identity, block_off",
        )
        .await?;
        let rows: Vec<(String, i64, i64)> =
            sqlx::query_as(&sql).bind(session_id).fetch_all(pool).await?;
        Ok(rows
            .into_iter()
            .filter_map(|(identity, block_off, max_idx_before)| {
                Some((
                    identity,
                    RecordingEventCheckpoint {
                        block_off: u64::try_from(block_off).ok()?,
                        max_idx_before,
                    },
                ))
            })
            .collect())
    }

    /// Delete `session_id`'s checkpoints, on a caller's connection.
    pub async fn delete_on(conn: &mut sqlx::AnyConnection, session_id: &str) -> crate::Result<()> {
        let sql = portable_conn(
            conn,
            "DELETE FROM recording_event_checkpoints WHERE session_id = ?",
        );
        sqlx::query(&sql).bind(session_id).execute(&mut *conn).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    const ORG: &str = crate::tenant::DEFAULT_TENANT_ID;

    fn at(block_off: u64, max_idx_before: i64) -> RecordingEventCheckpoint {
        RecordingEventCheckpoint {
            block_off,
            max_idx_before,
        }
    }

    /// The checkpoint before a cursor is the last one whose running maximum
    /// is at or below it; another file's checkpoints never answer, and a fold
    /// from a file's start forgets the file's old ones.
    #[tokio::test]
    async fn the_checkpoint_before_a_cursor_is_the_last_at_or_below_it() {
        let db = Database::open_in_memory().await.expect("database");
        let mut conn = db.pool().acquire().await.expect("connection");
        let checkpoints = [at(100, 63), at(200, 127), at(300, 127), at(400, 191)];
        RecordingEventCheckpoints::record_in_tx(&mut conn, ORG, "s", "file-a", true, &checkpoints)
            .await
            .expect("record");
        drop(conn);
        let before = |after| RecordingEventCheckpoints::before(db.pool(), "s", "file-a", after);
        assert_eq!(before(10).await.expect("read"), None);
        assert_eq!(before(63).await.expect("read"), Some(at(100, 63)));
        assert_eq!(before(150).await.expect("read"), Some(at(300, 127)));
        assert_eq!(before(10_000).await.expect("read"), Some(at(400, 191)));
        assert_eq!(
            RecordingEventCheckpoints::before(db.pool(), "s", "file-b", 10_000)
                .await
                .expect("read"),
            None,
            "another file's checkpoints"
        );

        let mut conn = db.pool().acquire().await.expect("connection");
        RecordingEventCheckpoints::record_in_tx(&mut conn, ORG, "s", "file-a", true, &[at(50, 9)])
            .await
            .expect("record again from the start");
        drop(conn);
        assert_eq!(
            RecordingEventCheckpoints::all(db.pool(), "s").await.expect("read"),
            vec![("file-a".to_string(), at(50, 9))]
        );

        let mut conn = db.pool().acquire().await.expect("connection");
        RecordingEventCheckpoints::record_in_tx(&mut conn, ORG, "s", "file-b", false, &[at(70, 3)])
            .await
            .expect("another file");
        drop(conn);
        assert_eq!(
            RecordingEventCheckpoints::all(db.pool(), "s").await.expect("read"),
            vec![("file-b".to_string(), at(70, 3))],
            "the other file's checkpoints are forgotten"
        );
    }
}
