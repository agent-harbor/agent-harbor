// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Taking SQLite's writer at the start of a transaction that reads before it
//! writes (specs/State-Persistence.md, "A transaction that will write must
//! write first").
//!
//! A deferred SQLite transaction that reads first holds a read snapshot. If
//! another connection holds the write lock or commits in the meantime, the
//! transaction cannot be promoted to a writer: its first write fails at once
//! with `SQLITE_BUSY` ("database is locked", or `SQLITE_BUSY_SNAPSHOT`),
//! which the busy timeout does not wait out
//! (<https://www.sqlite.org/rescode.html#busy_snapshot>). A write that
//! changes nothing, issued first, takes the writer instead and waits for it
//! on the busy timeout. On PostgreSQL nothing is needed: the stores' writes
//! are guarded by their own conflict handling or row locks.

use sqlx::AnyConnection;

/// Issue `lock_statement` (an `UPDATE <table> SET <col> = <col> WHERE 1 = 0`
/// that changes nothing) on SQLite, so the transaction on `conn` holds the
/// writer before its first read; nothing on PostgreSQL.
pub(crate) async fn take_writer(
    conn: &mut AnyConnection,
    lock_statement: &'static str,
) -> Result<(), sqlx::Error> {
    if !ah_local_db::db_time::conn_is_postgres(conn) {
        sqlx::query(lock_statement).execute(&mut *conn).await?;
    }
    Ok(())
}

/// The writer-first tests' fixture: a file-backed WAL SQLite database (an
/// in-memory one has a single connection, so it cannot have a concurrent
/// writer) and a second connection that holds the writer.
#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::Arc;
    use std::time::Duration;

    use ah_local_db::{Database, PoolConfig};
    use sqlx::pool::PoolConnection;

    /// A file-backed SQLite database in `dir`, migrated, with room for the
    /// operation's connection and the blocker's.
    pub(crate) async fn file_db(dir: &tempfile::TempDir) -> Arc<Database> {
        let url = format!("sqlite:{}", dir.path().join("state.db").display());
        let db = Database::open(
            &url,
            &PoolConfig {
                min_connections: 1,
                max_connections: 3,
                ..PoolConfig::default()
            },
        )
        .await
        .expect("open file-backed SQLite database");
        Arc::new(db)
    }

    /// Take the database's writer on a connection of its own and stage
    /// `staged_write` in it, as a concurrent writer does.
    pub(crate) async fn hold_writer(
        db: &Database,
        staged_write: &str,
    ) -> PoolConnection<sqlx::Any> {
        let mut blocker = db.pool().acquire().await.expect("acquire writer connection");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *blocker)
            .await
            .expect("take the SQLite writer");
        sqlx::query(staged_write)
            .execute(&mut *blocker)
            .await
            .expect("stage a concurrent write");
        blocker
    }

    /// Commit the blocker's write after a moment, while the operation under
    /// test waits for the writer.
    pub(crate) async fn release_later(mut blocker: PoolConnection<sqlx::Any>) {
        tokio::time::sleep(Duration::from_millis(150)).await;
        sqlx::query("COMMIT")
            .execute(&mut *blocker)
            .await
            .expect("commit the concurrent writer");
    }
}
