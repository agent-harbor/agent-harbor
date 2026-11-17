// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recording generation of a session (`sessions.recording_generation`;
//! `specs/Fleet-Session-Archive.md` §3 "Session properties"; milestone FSA10;
//! migration `20261107000100_sessions_recording_generation`).
//!
//! The column is the session property that says how the server receives the
//! session's recording:
//!
//! * `NULL`: the server ingests it from the running session. Uploads go
//!   through the live append path (or the QUIC ingest), and the server itself
//!   appends the `SubAgent` events it projects from the session's
//!   sub-sessions.
//! * set (from 1): only the session's origin node uploads it, under recording
//!   generations. Every append and finalize names the generation it belongs
//!   to and is refused for another one; a re-registration that truncates or
//!   grows the recording raises it. The QUIC ingest refuses such a session,
//!   and no sub-session's events are projected into it.
//!
//! The property describes the recording, not how the session was created.
//! The import registration (`POST /api/v1/sessions/import`) is today the only
//! writer ([`RecordingGenerations::start`] through
//! [`crate::ImportedSessions::insert`]); direct sessions, whose daemon streams
//! the recording through the live path, do not carry it.
//!
//! The column lives on `sessions` because every principal that has to obey
//! it reads that table: the request role in its signed tenant transaction,
//! and on the hosted platform the background worker login, which projects
//! sub-session events and has no grant on the request-signed
//! `imported_sessions`.
//!
//! Every function here runs on a caller-owned connection, normally the
//! request's org-scoped transaction ([`crate::Database::begin_tenant_tx`]),
//! so a generation change commits or rolls back with the writes it governs.
//! [`crate::SessionStore::recording_generation`] reads it through a store's
//! own principal.

use sqlx::Row;

use crate::dialect::portable_conn;

/// The recording generations of one organization's sessions.
pub struct RecordingGenerations;

impl RecordingGenerations {
    /// The recording generation of `session_id` in `org_id`: `None` when the
    /// session's recording is ingested from the running session, or when the
    /// tenant has no such session.
    pub async fn get(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> crate::Result<Option<i64>> {
        let sql = portable_conn(
            conn,
            "SELECT recording_generation FROM sessions WHERE id = ? AND CAST(org_id AS TEXT) = ?",
        );
        let generation: Option<Option<i64>> = sqlx::query_scalar(&sql)
            .bind(session_id)
            .bind(org_id)
            .fetch_optional(&mut *conn)
            .await?;
        Ok(generation.flatten())
    }

    /// Put `session_id` under recording generations, at generation 1, in the
    /// transaction that registers it. A session already under them keeps its
    /// generation.
    ///
    /// Fails when the tenant has no such session row: a registration whose
    /// session the projection and the recording routes could not see as
    /// origin-uploaded must not commit.
    pub async fn start(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> crate::Result<()> {
        let sql = portable_conn(
            conn,
            "UPDATE sessions SET recording_generation = COALESCE(recording_generation, 1) \
             WHERE id = ? AND CAST(org_id AS TEXT) = ?",
        );
        let started = sqlx::query(&sql)
            .bind(session_id)
            .bind(org_id)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        if started != 1 {
            return Err(crate::Error::generic(format!(
                "session {session_id} has no sessions row in its tenant to put under recording \
                 generations"
            )));
        }
        Ok(())
    }

    /// Raise the recording generation of `session_id` by one and return the
    /// new value; `None` when the tenant has no such session or its recording
    /// is not under recording generations.
    ///
    /// A re-import calls this in the transaction that truncates the
    /// recording, so the new generation and the empty recording commit or
    /// roll back together, and an upload that still names the old generation
    /// is refused from the commit on. An append registration calls it in the
    /// transaction that stores the grown values, which supersedes the earlier
    /// upload the same way.
    pub async fn advance(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> crate::Result<Option<i64>> {
        let sql = portable_conn(
            conn,
            "UPDATE sessions SET recording_generation = recording_generation + 1 \
             WHERE id = ? AND CAST(org_id AS TEXT) = ? AND recording_generation IS NOT NULL \
             RETURNING recording_generation",
        );
        let row = sqlx::query(&sql)
            .bind(session_id)
            .bind(org_id)
            .fetch_optional(&mut *conn)
            .await?;
        Ok(row.map(|row| row.try_get::<i64, _>(0)).transpose()?)
    }

    /// The PostgreSQL data step that converts the retired imported marker
    /// into the property: every session marked `imported` whose
    /// `recording_generation` is still `NULL` takes the generation of its
    /// `imported_sessions` row (1 when the row has none). Returns the number
    /// of sessions it converted.
    ///
    /// Migration `20261107000100_sessions_recording_generation` makes this
    /// copy for the rows it finds, on PostgreSQL in a `DO` block that lifts
    /// FORCE, and its compatibility trigger converts a row marked later. That
    /// `DO` block is released (`v0.6.17`) and stays; the `dev` range check
    /// refuses it, a known finding for the DBISO-M10 flatten. A conversion
    /// after the migration belongs here instead (`specs/Fleet-Session-Archive.md`
    /// §3 "Session properties"; milestone FSA10b): a converged hosted database
    /// forces row-level security on both tables, the owner included, and the
    /// migration login matches none of their policies, so the copy has to
    /// lift FORCE, which the range check refuses in a migration. It converts
    /// what neither the migration nor the trigger saw, such as a marked row
    /// written with triggers suppressed (`session_replication_role =
    /// replica`: logical replication's apply, `pg_restore
    /// --disable-triggers`). [`crate::migrate_postgres_to_current`] runs it
    /// after the migrations, on its connection and under its advisory lock;
    /// that is the product phase of `ah-migrate` on a hosted database and the
    /// migrating open path of a single-tenant one.
    ///
    /// Idempotent: a converted session is no longer `NULL`, and nothing sets
    /// the property back to `NULL`, so a later run converts nothing. It runs
    /// in one transaction of its own: FORCE is lifted only on a table that
    /// has it (which needs the table's owner; a single-tenant database has
    /// none to lift) and set again before the commit. `ALTER TABLE` holds
    /// the table's lock to the commit, so no other session ever sees the
    /// relaxed state, and a failure rolls everything back, FORCE included.
    /// See <https://www.postgresql.org/docs/current/ddl-rowsecurity.html>.
    pub async fn backfill_postgres(conn: &mut sqlx::PgConnection) -> crate::Result<u64> {
        use sqlx::Connection as _;

        let mut tx = conn.begin().await?;
        // Unqualified names resolve through the search path, as the
        // migrations that created the tables did.
        let forced: Vec<(String, bool)> = sqlx::query_as(
            "SELECT relname::text, relforcerowsecurity FROM pg_catalog.pg_class \
             WHERE oid IN ('sessions'::regclass, 'imported_sessions'::regclass)",
        )
        .fetch_all(&mut *tx)
        .await?;
        // Fixed identifiers only: `relname` comes from this match, never
        // from the catalog row, so nothing read is interpolated.
        let forced_tables: Vec<&'static str> = ["sessions", "imported_sessions"]
            .into_iter()
            .filter(|table| forced.iter().any(|(name, force)| name == table && *force))
            .collect();
        for table in &forced_tables {
            sqlx::query(&format!("ALTER TABLE {table} NO FORCE ROW LEVEL SECURITY"))
                .execute(&mut *tx)
                .await?;
        }
        let converted = sqlx::query(
            "UPDATE sessions SET recording_generation = COALESCE( \
                 (SELECT imported_sessions.recording_generation FROM imported_sessions \
                   WHERE imported_sessions.session_id = sessions.id), \
                 1) \
             WHERE imported = 1 AND recording_generation IS NULL",
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        for table in &forced_tables {
            sqlx::query(&format!("ALTER TABLE {table} FORCE ROW LEVEL SECURITY"))
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(converted)
    }
}
