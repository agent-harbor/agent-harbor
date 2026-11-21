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

/// Returns `true` when the pool's backend is PostgreSQL, read from the URL the
/// pool connects with ([`options_are_postgres`]); it takes no connection.
///
/// Every store routes its SQL through [`crate::dialect::portable`], which
/// asks this, including store calls made inside a caller's open transaction.
/// Until 2026-11-20 it asked a live connection's `backend_name()`, acquiring
/// a second pooled connection for it: on SQLite a transaction that had taken
/// the one writer then waited for a connection that every other connection's
/// holder could only give back once it got the writer, and the fleet hub's
/// pool stayed empty until a restart. Infallible now; the `Result` is kept
/// for its callers.
pub async fn backend_is_postgres(pool: &AnyPool) -> Result<bool, sqlx::Error> {
    Ok(options_are_postgres(&pool.connect_options()))
}

/// Whether connect options name a PostgreSQL server: the scheme of their URL,
/// `postgres` or `postgresql` (<https://www.postgresql.org/docs/current/libpq-connect.html#LIBPQ-CONNSTRING-URIS>).
pub fn options_are_postgres(options: &sqlx::any::AnyConnectOptions) -> bool {
    let scheme = options.database_url.scheme();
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

    /// Telling the backend apart takes no connection from the pool: a store
    /// method called inside a caller's open transaction runs its SQL through
    /// [`crate::dialect::portable`], which asks [`backend_is_postgres`].
    ///
    /// On the fleet hub (2026-11-20) a request's transaction took SQLite's
    /// one writer, then such a call waited for a second pooled connection;
    /// every other connection was checked out by a writer waiting for that
    /// lock, so the pool never gave one, and the hub answered nothing
    /// authenticated until a restart. Here the pool has one connection and a
    /// transaction holds it, having written; both questions must answer at
    /// once. The deadline only detects a wait for a connection (the pool's
    /// own acquire timeout is longer); it is not a latency bound.
    #[tokio::test]
    async fn the_backend_is_known_while_a_transaction_holds_the_only_connection() {
        sqlx::any::install_default_drivers();
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(std::time::Duration::from_secs(30))
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        let mut tx = pool.begin().await.expect("transaction");
        sqlx::query("CREATE TABLE written (x INTEGER)")
            .execute(&mut *tx)
            .await
            .expect("write in the transaction");

        let answered = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let postgres = backend_is_postgres(&pool).await.expect("backend");
            let sql = crate::dialect::portable(&pool, "SELECT x FROM written WHERE x = ?")
                .await
                .expect("portable");
            (postgres, sql)
        })
        .await
        .expect("asking for the backend waited for a pooled connection");
        assert_eq!(
            answered,
            (false, "SELECT x FROM written WHERE x = ?".to_string())
        );
        tx.rollback().await.expect("rollback");
    }

    /// The scheme of a PostgreSQL URL, in either spelling, is PostgreSQL;
    /// a SQLite one is not.
    #[test]
    fn the_backend_follows_the_connect_url_scheme() {
        for (url, postgres) in [
            ("postgres://u@h/db", true),
            ("postgresql://u@h/db", true),
            ("POSTGRES://u@h/db", true),
            ("sqlite::memory:", false),
            ("sqlite:///var/lib/x/daemon.sqlite?mode=rwc", false),
        ] {
            let options: sqlx::any::AnyConnectOptions = url.parse().expect("url");
            assert_eq!(options_are_postgres(&options), postgres, "{url}");
        }
    }
}
