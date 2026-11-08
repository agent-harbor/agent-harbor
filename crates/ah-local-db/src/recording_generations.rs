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
}
