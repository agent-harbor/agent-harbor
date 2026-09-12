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

/// Returns `true` when the pool's backend is PostgreSQL. Detected from a live
/// connection's `backend_name()` (sqlx reports `"PostgreSQL"` / `"SQLite"`),
/// which works regardless of which `sqlx` cargo features the facade re-exports.
pub async fn backend_is_postgres(pool: &AnyPool) -> Result<bool, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    Ok(conn.as_mut().backend_name().eq_ignore_ascii_case("PostgreSQL"))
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
}
