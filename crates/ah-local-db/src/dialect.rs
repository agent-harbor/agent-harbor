// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Placeholder-dialect portability for shared SQLite/PostgreSQL stores.
//!
//! Durable-HA stores ([`crate::instance_leases`], [`crate::shards`],
//! [`crate::operations`], [`crate::executor_epoch`], [`crate::executor_gateways`],
//! [`crate::commands`], [`crate::command_journal`], [`crate::session_events`],
//! [`crate::team_membership`]), [`crate::scheduled_tasks`], and downstream
//! channel/DEK plus scheduled-task runtime stores run the **same SQL** over an
//! [`sqlx::AnyPool`] that may be backed by SQLite (local single-node) or
//! PostgreSQL (HA fleet).
//!
//! They are authored with SQLite-style `?` positional placeholders. sqlx 0.8's
//! `Any` driver forwards the query string **verbatim** to the backend — it does
//! not translate placeholders — so a `?`-bearing statement that works on SQLite
//! fails on PostgreSQL with `syntax error at or near ","`, because PostgreSQL
//! requires ordinal `$1, $2, …` placeholders. SQLite accepts only `?`. There is
//! no single literal that both backends accept. The complete caller audit is
//! therefore broader than the original durable-HA module list: every shared
//! store query containing a bind placeholder must pass through [`portable`] or
//! [`portable_conn`].
//!
//! [`portable`] is the single centralized fix: it rewrites `?` → `$1, $2, …`
//! (in left-to-right order) **only when the pool is PostgreSQL**, leaving the
//! SQLite path byte-for-byte unchanged. Every store builds each query string
//! through this helper at the point the query is issued, so neither backend ever
//! sees a placeholder it cannot parse, and there is exactly one place that knows
//! the two dialects differ.
//!
//! Binds are positional in both dialects and are applied in the same order, so
//! rewriting `?`→`$n` left-to-right (the `n`-th `?` becomes `$n`) preserves the
//! existing `.bind(...)` order with no other change required at the call site.

use sqlx::AnyPool;

use crate::db_time::{backend_is_postgres, conn_is_postgres};

/// Rewrite SQLite-style `?` positional placeholders into PostgreSQL-style
/// `$1, $2, …` ordinal placeholders, numbered in left-to-right order.
///
/// The audited shared stores never embed a literal `?` inside a SQL string
/// literal, so every `?` in the input is a bind placeholder and a plain scan is
/// correct. The `n`-th `?` (1-based) becomes `$n`, matching the positional bind
/// order both dialects use, so callers do not reorder `.bind`s.
pub fn to_pg_placeholders(sql: &str) -> String {
    use std::fmt::Write as _;
    // Pre-size: each `?` (1 byte) becomes at most `$<n>` — a few extra bytes.
    let mut out = String::with_capacity(sql.len() + 16);
    let mut next = 1u32;
    for ch in sql.chars() {
        if ch == '?' {
            // `write!` to a String is infallible.
            let _ = write!(out, "${next}");
            next += 1;
        } else {
            out.push(ch);
        }
    }
    out
}

/// Return `sql` adapted to the pool's backend dialect: unchanged for SQLite,
/// with `?`→`$n` placeholder rewriting for PostgreSQL.
///
/// This is the single point every shared SQLite/PostgreSQL store routes its
/// query strings through so the same SQL is portable across both backends the
/// `Any` pool can be wired to. Detects the backend via [`backend_is_postgres`]
/// (a live `backend_name()` probe), the same mechanism [`crate::db_time`] uses.
pub fn portable(
    pool: &AnyPool,
    sql: &str,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<String, sqlx::Error>> + Send + 'static>,
> {
    let pool = pool.clone();
    let sql = sql.to_string();
    Box::pin(async move {
        if backend_is_postgres(&pool).await? {
            Ok(to_pg_placeholders(&sql))
        } else {
            Ok(sql)
        }
    })
}

/// Like [`portable`] but for SQL issued **inside a caller's open transaction**,
/// where only a borrowed [`sqlx::AnyConnection`] is available (not the pool).
/// Detects the dialect from the connection itself, so a query that must commit
/// atomically with the caller's other writes is still placeholder-portable.
pub fn portable_conn(conn: &mut sqlx::AnyConnection, sql: &str) -> String {
    if conn_is_postgres(conn) {
        to_pg_placeholders(sql)
    } else {
        sql.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_each_qmark_in_order() {
        assert_eq!(
            to_pg_placeholders("INSERT INTO t (a, b, c) VALUES (?, ?, ?)"),
            "INSERT INTO t (a, b, c) VALUES ($1, $2, $3)"
        );
    }

    #[test]
    fn rewrites_across_clauses_preserving_order() {
        // The n-th `?` -> `$n`, spanning SET and WHERE, matches positional binds.
        assert_eq!(
            to_pg_placeholders("UPDATE t SET x = ?, y = ? WHERE id = ? AND v = ?"),
            "UPDATE t SET x = $1, y = $2 WHERE id = $3 AND v = $4"
        );
    }

    #[test]
    fn leaves_qmark_free_sql_untouched() {
        let sql = "SELECT a, b FROM t ORDER BY a";
        assert_eq!(to_pg_placeholders(sql), sql);
    }

    #[test]
    fn handles_in_list_placeholders() {
        assert_eq!(
            to_pg_placeholders("SELECT 1 FROM t WHERE x IN (?, ?, ?) AND y = ?"),
            "SELECT 1 FROM t WHERE x IN ($1, $2, $3) AND y = $4"
        );
    }

    #[tokio::test]
    async fn portable_is_noop_on_sqlite() {
        let db = crate::connection::Database::open_in_memory().await.unwrap();
        let sql = "SELECT * FROM instance_leases WHERE lease_id = ?";
        assert_eq!(portable(db.pool(), sql).await.unwrap(), sql);
    }
}
