// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The database behind the **agent-notification queue**: the daemon's SQLite
//! file, or the hub's PostgreSQL in the single-owner PostgreSQL mode.
//!
//! ## Why the queue has two backends
//!
//! The queue (`agent_session_events` and the readers' positions in
//! `agent_session_reader_cursors`) was per-host state by design: the processes
//! that read and write it (the session's monitor, its hooks, the LLM API
//! proxy) run on the machine of the daemon that owns the file. A hub on
//! PostgreSQL holds no state outside its database
//! (`specs/Durable-Execution-State-and-HA.md` § 10, FHA-AREQ3): a replica that
//! is killed and replaced must hold nothing the other replica cannot read. In
//! that mode the hub's queue lives in PostgreSQL, beside the routes and the
//! inbox ([`crate::NotificationStore::with_postgres_hub_at_url`]). A daemon
//! on SQLite, which is every host that is not such a hub, is unchanged.
//!
//! ## One body of SQL
//!
//! The queue's statements are written once, in SQLite's `?` placeholder
//! dialect, and expanded once per backend by [`queue_dispatch!`]: each
//! arm binds the concrete pool and a [`Dialect`] that rewrites `?` to `$1, $2,
//! …` for PostgreSQL ([`Dialect::sql`]). Statements use only syntax both
//! backends accept (`ON CONFLICT … DO UPDATE`, `RETURNING`, `CASE` instead of
//! SQLite's two-argument scalar `MAX`), so the SQL text is identical and only
//! its placeholders differ. The same rewrite is what `ah-local-db`'s
//! `dialect::portable` does for the stores on `sqlx::AnyPool`; the queue
//! cannot use that pool type because its SQLite pool carries the daemon key
//! through a connect hook ([`crate::store::install_sqlite_connect_hook`]),
//! which an `AnyPool` built from a URL would not apply.
//!
//! ## Serializing writers
//!
//! SQLite admits one writer at a time, and every write transaction of the
//! queue begins with a write, so two writers of one session are serialized and
//! each sees what the other committed (`agent_event_queue`'s notes on
//! `retract` and `drain_for_reader`). The per-session id assignment
//! (`COALESCE(MAX(id), 0) + 1` inside the `INSERT`) and the readers'
//! compare-and-set depend on that.
//!
//! PostgreSQL runs writers concurrently under READ COMMITTED, where two such
//! `INSERT`s would compute the same id. Every transaction of the queue
//! therefore begins with [`SessionLock::lock_session`]: on PostgreSQL a
//! transaction-scoped advisory lock on the `(org_id, session_id)` pair
//! (<https://www.postgresql.org/docs/current/explicit-locking.html#ADVISORY-LOCKS>),
//! exclusive for a write and shared for a read that must see one consistent
//! state across several statements. Different sessions do not wait for each
//! other (unless their keys collide in the hash, which only costs a wait). On
//! SQLite the lock is a no-op: the file's writer lock already serializes.

use std::borrow::Cow;

use sqlx::{PgPool, SqlitePool};

/// The pool the agent-notification queue reads and writes.
///
/// Cheap to clone (both variants are reference-counted pools).
#[derive(Clone, Debug)]
pub enum QueuePool {
    /// The daemon's SQLite file: every daemon, and a hub on SQLite.
    Sqlite(SqlitePool),
    /// The hub's PostgreSQL, in the single-owner PostgreSQL mode. The schema
    /// is `pg-migrations/0005_agent_session_queue.sql`, applied by
    /// [`crate::postgres_routes::migrate`].
    Postgres(PgPool),
}

impl From<SqlitePool> for QueuePool {
    fn from(pool: SqlitePool) -> Self {
        Self::Sqlite(pool)
    }
}

impl From<PgPool> for QueuePool {
    fn from(pool: PgPool) -> Self {
        Self::Postgres(pool)
    }
}

impl QueuePool {
    /// Whether the queue is in PostgreSQL.
    #[must_use]
    pub fn is_postgres(&self) -> bool {
        matches!(self, Self::Postgres(_))
    }

    /// The SQLite pool, when the queue is in SQLite: for the callers that
    /// address the daemon's file itself (the SQLite foreign-write watch).
    #[must_use]
    pub fn as_sqlite(&self) -> Option<&SqlitePool> {
        match self {
            Self::Sqlite(pool) => Some(pool),
            Self::Postgres(_) => None,
        }
    }
}

/// The placeholder dialect of one arm of [`queue_dispatch!`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dialect {
    Sqlite,
    Postgres,
}

impl Dialect {
    /// `sql`, written with SQLite's `?` placeholders, in this dialect.
    ///
    /// SQLite's text is returned as it is. For PostgreSQL the `n`-th `?`
    /// outside a quoted literal or identifier becomes `$n`, so the binds,
    /// applied in the same order, mean the same thing
    /// (<https://www.postgresql.org/docs/current/sql-prepare.html>).
    pub(crate) fn sql(self, sql: &'static str) -> Cow<'static, str> {
        match self {
            Self::Sqlite => Cow::Borrowed(sql),
            Self::Postgres => Cow::Owned(to_pg_placeholders(sql)),
        }
    }
}

/// `sql` with each `?` outside quotes replaced by `$1, $2, …` in order.
///
/// Single-quoted literals (`'…'`, with `''` as an escaped quote) and
/// double-quoted identifiers are copied unchanged, so a `?` inside one is not
/// a placeholder. The queue's statements contain neither today; the rule keeps
/// a later one from being silently misnumbered.
pub(crate) fn to_pg_placeholders(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len() + 16);
    let mut ordinal = 0usize;
    let mut quote: Option<char> = None;
    for ch in sql.chars() {
        match quote {
            Some(open) => {
                // A doubled quote closes and reopens: copying both characters
                // leaves the state as it was, which is what `''` means.
                if ch == open {
                    quote = None;
                }
                out.push(ch);
            }
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    out.push(ch);
                }
                '?' => {
                    ordinal += 1;
                    out.push('$');
                    out.push_str(&ordinal.to_string());
                }
                _ => out.push(ch),
            },
        }
    }
    out
}

/// How a transaction holds its session's advisory lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LockMode {
    /// A transaction that writes: excludes every other transaction on the
    /// session.
    Exclusive,
    /// A transaction that only reads, across several statements that must
    /// agree: excludes writers, not other readers.
    Shared,
}

/// The advisory lock class of the queue's per-session locks (ASCII "ahq1"):
/// the first key of PostgreSQL's two-key advisory lock, so these locks do not
/// meet the migration runner's single-key lock by construction of the key
/// value, and are easy to find in `pg_locks`.
const SESSION_LOCK_CLASS: i32 = 0x6168_7131;

/// Serialize a queue transaction with the other transactions on the same
/// session (module docs, "Serializing writers").
pub(crate) trait SessionLock {
    /// Take the lock for the rest of the current transaction. Must be the
    /// first statement the transaction runs.
    async fn lock_session(
        &mut self,
        org_id: &str,
        session_id: &str,
        mode: LockMode,
    ) -> Result<(), sqlx::Error>;
}

impl SessionLock for sqlx::SqliteConnection {
    async fn lock_session(&mut self, _: &str, _: &str, _: LockMode) -> Result<(), sqlx::Error> {
        // The file's writer lock serializes the queue's writers, each of which
        // begins with a write; a reader's deferred transaction reads one
        // snapshot (https://www.sqlite.org/isolation.html).
        Ok(())
    }
}

impl SessionLock for sqlx::PgConnection {
    async fn lock_session(
        &mut self,
        org_id: &str,
        session_id: &str,
        mode: LockMode,
    ) -> Result<(), sqlx::Error> {
        // The pair is joined with a separator no id contains, so ("a", "bc")
        // and ("ab", "c") are different keys.
        let statement = match mode {
            LockMode::Exclusive => "SELECT pg_advisory_xact_lock($1, hashtext($2))",
            LockMode::Shared => "SELECT pg_advisory_xact_lock_shared($1, hashtext($2))",
        };
        sqlx::query(statement)
            .bind(SESSION_LOCK_CLASS)
            .bind(format!("{org_id}\u{1f}{session_id}"))
            .execute(self)
            .await?;
        Ok(())
    }
}

/// Run `$body` against the concrete pool of `$pool` ([`QueuePool`]), with
/// `$p` bound to the pool and `$d` to its [`Dialect`]. The body is expanded
/// once per backend, so it is ordinary typed sqlx code in each.
macro_rules! queue_dispatch {
    ($pool:expr, |$p:ident, $d:ident| $body:block) => {
        match $pool {
            $crate::queue_pool::QueuePool::Sqlite($p) => {
                #[allow(unused_variables)]
                let $d = $crate::queue_pool::Dialect::Sqlite;
                $body
            }
            $crate::queue_pool::QueuePool::Postgres($p) => {
                #[allow(unused_variables)]
                let $d = $crate::queue_pool::Dialect::Postgres;
                $body
            }
        }
    };
}
pub(crate) use queue_dispatch;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_are_numbered_in_order() {
        assert_eq!(
            to_pg_placeholders("SELECT a FROM t WHERE b = ? AND c IN (?, ?)"),
            "SELECT a FROM t WHERE b = $1 AND c IN ($2, $3)"
        );
    }

    #[test]
    fn quoted_question_marks_are_not_placeholders() {
        assert_eq!(
            to_pg_placeholders(r#"SELECT '?', 'it''s ?', "q?" FROM t WHERE a = ?"#),
            r#"SELECT '?', 'it''s ?', "q?" FROM t WHERE a = $1"#
        );
    }

    #[test]
    fn sqlite_text_is_unchanged() {
        let sql = "UPDATE t SET a = ? WHERE b = ?";
        assert!(matches!(Dialect::Sqlite.sql(sql), Cow::Borrowed(s) if s == sql));
    }
}
