// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Database-time helpers — Durable-Execution-State-and-HA M4 (§4).
//!
//! Lease deadlines and expiry checks in the HA layer are computed and compared
//! in **database time, never on application-host clocks** (§4 "Finding from
//! review"): VM suspension, NTP corrections, or clock skew between replicas
//! would otherwise cause premature failover or split ownership. These helpers
//! evaluate "now" **inside the database** so the value is independent of the
//! caller's host clock:
//!
//! - PostgreSQL: `transaction_timestamp()` (the canonical DB clock §4 names).
//! - SQLite: `strftime('%Y-%m-%dT%H:%M:%fZ','now')` — SQLite's `'now'` reads
//!   the OS time *of the process that holds the database*, which for the
//!   single-node SQLite deployment IS the database authority (there are no
//!   peer replicas to skew against), so it is the SQLite analogue of "DB time".
//!
//! The rendered value is an ISO-8601 millisecond UTC string, byte-comparable
//! against the `lease_deadline` / `next_attempt_at` columns the HA tables use
//! (and against [`crate::instance_leases::now_iso8601_pub`]), so a plain
//! lexical `<` comparison in SQL is a correct chronological comparison.

use sqlx::AnyPool;

/// Returns `true` when the pool's backend is PostgreSQL. Read from the
/// pool's connect options (its database URL's scheme), which acquires no
/// connection: every [`crate::dialect::portable`] statement asks this, and a
/// live `backend_name()` probe made each of them take two pool acquisitions
/// instead of one (Hub Hot-Path Performance HHP-M6, trace12: a catch-up's
/// three queries took six). Still async, as callers await it.
pub async fn backend_is_postgres(pool: &AnyPool) -> Result<bool, sqlx::Error> {
    Ok(url_is_postgres(
        pool.connect_options().database_url.scheme(),
    ))
}

/// Whether a database URL scheme names PostgreSQL (`postgres`, `postgresql`).
fn url_is_postgres(scheme: &str) -> bool {
    scheme.eq_ignore_ascii_case("postgres") || scheme.eq_ignore_ascii_case("postgresql")
}

/// Like [`backend_is_postgres`] but reads the backend directly from a live
/// [`sqlx::AnyConnection`] (e.g. one borrowed from an open transaction), so
/// queries that run inside a caller's transaction can be made dialect-portable
/// without acquiring a separate pool connection.
pub fn conn_is_postgres(conn: &mut sqlx::AnyConnection) -> bool {
    conn.backend_name().eq_ignore_ascii_case("PostgreSQL")
}

/// Render the database's current time as an ISO-8601 millisecond UTC string,
/// evaluated **inside the database** (never on the calling host's clock).
pub async fn db_now(pool: &AnyPool) -> Result<String, sqlx::Error> {
    db_now_plus(pool, 0).await
}

/// Render database time on a caller-owned transaction connection, preserving
/// the transaction's snapshot and avoiding an unsigned side-pool query during
/// a tenant-scoped logical operation.
pub async fn db_now_conn(conn: &mut sqlx::AnyConnection) -> Result<String, sqlx::Error> {
    db_now_plus_conn(conn, 0).await
}

/// Render `db_now + offset_secs` on a caller-owned transaction connection.
/// This is the transaction-scoped counterpart of [`db_now_plus`].
pub async fn db_now_plus_conn(
    conn: &mut sqlx::AnyConnection,
    offset_secs: i64,
) -> Result<String, sqlx::Error> {
    use sqlx::Row;
    let row = if conn_is_postgres(conn) {
        let sql = format!(
            "SELECT to_char((transaction_timestamp() AT TIME ZONE 'UTC') \
             + (interval '1 second' * {offset_secs}), \
             'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS now"
        );
        sqlx::query(&sql).fetch_one(&mut *conn).await?
    } else {
        let modifier = format!("{offset_secs} seconds");
        sqlx::query("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now', ?) AS now")
            .bind(modifier)
            .fetch_one(&mut *conn)
            .await?
    };
    row.try_get::<String, _>("now")
}

/// Render `db_now + offset_secs` as an ISO-8601 millisecond UTC string,
/// evaluated inside the database. A negative `offset_secs` is allowed (used by
/// tests that need a deadline already in the past in DB time).
pub async fn db_now_plus(pool: &AnyPool, offset_secs: i64) -> Result<String, sqlx::Error> {
    use sqlx::Row;
    let row = if backend_is_postgres(pool).await? {
        // transaction_timestamp() is the DB clock §4 mandates. Cast to a
        // millisecond ISO-8601 UTC string so it is byte-comparable with the
        // TEXT columns the HA tables use across both dialects.
        let sql = format!(
            "SELECT to_char((transaction_timestamp() AT TIME ZONE 'UTC') \
             + (interval '1 second' * {offset_secs}), \
             'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS now"
        );
        sqlx::query(&sql).fetch_one(pool).await?
    } else {
        // SQLite (and the `Any` default): strftime over 'now' reads the
        // database process's clock. The offset arithmetic rides in the
        // modifier string.
        let modifier = format!("{offset_secs} seconds");
        sqlx::query("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now', ?) AS now")
            .bind(modifier)
            .fetch_one(pool)
            .await?
    };
    row.try_get::<String, _>("now")
}

#[cfg(test)]
mod tests {

    /// The backend is told from the pool's URL without connecting: a lazy
    /// pool, which never opened a connection, of each scheme.
    #[tokio::test]
    async fn the_backend_is_told_from_the_pool_url_without_connecting() {
        sqlx::any::install_default_drivers();
        for (url, postgres) in [
            ("postgres://user@127.0.0.1:1/db", true),
            ("postgresql://user@127.0.0.1:1/db", true),
            ("sqlite::memory:", false),
        ] {
            let pool = sqlx::any::AnyPoolOptions::new()
                .max_connections(1)
                .connect_lazy(url)
                .expect("a lazy pool");
            assert_eq!(
                super::backend_is_postgres(&pool).await.expect("backend"),
                postgres,
                "{url}"
            );
            assert_eq!(pool.size(), 0, "{url}: nothing was connected");
        }
    }

    /// On PostgreSQL (the ephemeral cluster the test recipes export as
    /// DATABASE_URL), portable() still rewrites the placeholders, and the
    /// rewritten statement runs. Skipped without a PostgreSQL DATABASE_URL.
    #[tokio::test]
    async fn portable_statements_still_run_on_postgres() {
        let Some(url) = std::env::var("DATABASE_URL")
            .ok()
            .filter(|url| url.starts_with("postgres://") || url.starts_with("postgresql://"))
        else {
            // No PostgreSQL DATABASE_URL (outside the test recipes): nothing to check.
            return;
        };
        sqlx::any::install_default_drivers();
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .expect("the ephemeral PostgreSQL");
        let sql = crate::dialect::portable(&pool, "SELECT CAST(? AS BIGINT) + CAST(? AS BIGINT)")
            .await
            .expect("sql");
        assert_eq!(sql, "SELECT CAST($1 AS BIGINT) + CAST($2 AS BIGINT)");
        let sum: i64 = sqlx::query_scalar(&sql)
            .bind(40_i64)
            .bind(2_i64)
            .fetch_one(&pool)
            .await
            .expect("the rewritten statement runs");
        assert_eq!(sum, 42);
        pool.close().await;
    }

    /// HHP-M6 (trace12): a portable store call takes ONE pool acquisition,
    /// the statement's own; telling the backend borrows none (it took a
    /// second one per call before). Counted by the pool's own hooks: every
    /// acquisition of an idle connection runs before_acquire, and a new
    /// connection runs after_connect. The store is CloudWatchStore::head,
    /// of the usual shape (portable(pool) then a fetch on the pool).
    #[tokio::test]
    async fn a_portable_store_call_takes_one_pool_acquisition() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        sqlx::any::install_default_drivers();
        let acquisitions = Arc::new(AtomicUsize::new(0));
        let (on_reuse, on_connect) = (Arc::clone(&acquisitions), Arc::clone(&acquisitions));
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(2)
            .before_acquire(move |_conn, _meta| {
                let acquisitions = Arc::clone(&on_reuse);
                Box::pin(async move {
                    acquisitions.fetch_add(1, Ordering::SeqCst);
                    Ok(true)
                })
            })
            .after_connect(move |_conn, _meta| {
                let acquisitions = Arc::clone(&on_connect);
                Box::pin(async move {
                    acquisitions.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            })
            // One database for every connection of the pool (a plain
            // `sqlite::memory:` is a new, empty database per connection, and
            // the store's statement may run on another than the CREATE's).
            .connect("sqlite:file:a_portable_store_call_takes_one_pool_acquisition?mode=memory&cache=shared")
            .await
            .expect("pool");
        sqlx::query("CREATE TABLE cloud_session_events (org_id TEXT, seq INTEGER)")
            .execute(&pool)
            .await
            .expect("table");
        let before = acquisitions.load(Ordering::SeqCst);
        let head = crate::cloud_session_watch::CloudWatchStore::new(&pool)
            .head("org-a")
            .await
            .expect("head");
        assert_eq!(head, 0);
        assert_eq!(
            acquisitions.load(Ordering::SeqCst) - before,
            1,
            "one acquisition per call"
        );
    }

    /// HHP-M6 (trace12): telling the backend acquires no pool connection,
    /// so a portable statement costs one acquisition, not two. With the only
    /// connection of a one-connection pool held, the check still answers.
    #[tokio::test]
    async fn the_backend_check_acquires_no_connection() {
        sqlx::any::install_default_drivers();
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(std::time::Duration::from_secs(30))
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        let held = pool.acquire().await.expect("the only connection");
        let postgres = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            super::backend_is_postgres(&pool),
        )
        .await
        .expect("answered without a free connection")
        .expect("backend");
        assert!(!postgres);
        let sql = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            crate::dialect::portable(&pool, "SELECT ? WHERE ? = 1"),
        )
        .await
        .expect("portable answered without a free connection")
        .expect("sql");
        assert_eq!(sql, "SELECT ? WHERE ? = 1");
        drop(held);
        assert!(super::url_is_postgres("postgres") && super::url_is_postgres("PostgreSQL"));
        assert!(!super::url_is_postgres("sqlite"));
    }

    use super::*;
    use crate::connection::Database;

    #[tokio::test]
    async fn db_now_is_iso8601_and_comparable() {
        let db = Database::open_in_memory().await.unwrap();
        let now = db_now(db.pool()).await.unwrap();
        assert!(
            now.contains('T') && now.ends_with('Z'),
            "ISO-8601 UTC: {now}"
        );
        let past = db_now_plus(db.pool(), -60).await.unwrap();
        let future = db_now_plus(db.pool(), 3600).await.unwrap();
        // Byte-lexical comparison is chronological for this format.
        assert!(past < now, "past < now ({past} < {now})");
        assert!(now < future, "now < future ({now} < {future})");
    }
}
