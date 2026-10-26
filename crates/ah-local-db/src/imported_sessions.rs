// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Imported sessions (`specs/Fleet-Session-Archive.md` §3 "Registration";
//! milestone FSA4; migration `20261024000500_imported_sessions`).
//!
//! An agent-native session that Agent Harbor never recorded is converted to
//! AHR on the host that holds it and registered with the server as an
//! *imported* session. On the server it is an ordinary `sessions` row with a
//! terminal status and no placement, plus one `imported_sessions` row. The
//! presence of that row is the session kind `imported`: the `sessions` column
//! lists, which every session query reads in both dialects, stay unchanged.
//!
//! The row holds the provenance (origin node, agent, agent version, model,
//! native session id and path, the importing host's name), the key
//! `(org_id, origin_node, agent, native_session_id)`, unique within the
//! tenant, and the native-file check values: the `converter_version` that
//! produced the recording and the length and SHA-256 of the covered native
//! bytes it was converted from. The registration route
//! (`ah-rest-server` `handlers::session_import`) decides from them whether a
//! re-registration changes nothing, appends, or re-imports.
//! It also holds the recording generation (migration
//! `20261025000100_imported_sessions_recording_generation`), which every
//! re-import and every append registration raises, and every append or finalize of the recording must name.
//!
//! Links between imported sessions are named by native ids, because the
//! importing host knows no server ids: a sub-agent or fork names its parent
//! (`parent_native_session_id`, `parent_relation`), and a Claude Code
//! session that was continued names its continuation
//! (`continued_in_native_session_id`). [`ImportedSessions::resolve_links`]
//! turns them into `sessions.parent_session_ids` and
//! `sessions.continues_from` under the same origin node and agent, whichever
//! of the two sessions is registered first.
//!
//! Every function runs on a caller-owned connection, normally the request's
//! org-scoped transaction ([`crate::Database::begin_tenant_tx`]): on hosted
//! PostgreSQL the table is under forced row-level security keyed by `org_id`.

use sqlx::Row;

use crate::dialect::portable_conn;
use crate::session_parentage::SpawnParentage;

/// The relations a session may have to the session its
/// `parent_native_session_id` names.
pub const IMPORT_PARENT_RELATIONS: &[&str] = &["sub_agent", "fork"];

/// One stored imported session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedSessionRecord {
    /// The `sessions` row.
    pub session_id: String,
    /// The tenant.
    pub org_id: String,
    /// The executor id of the importing machine.
    pub origin_node: String,
    /// The agent that wrote the native session (`claude-code`, `codex`, …).
    pub agent: String,
    /// The converter's source identity of the native session.
    pub native_session_id: String,
    /// The importing host's name, for display.
    pub origin_host: Option<String>,
    /// The native file or store path on the importing host.
    pub native_path: Option<String>,
    pub agent_version: Option<String>,
    pub model: Option<String>,
    /// The import pipeline's `CONVERTER_VERSION` that produced the recording.
    pub converter_version: i64,
    /// Length of the covered native bytes the recording was converted from.
    pub native_len: i64,
    /// Lowercase hex SHA-256 of those bytes.
    pub native_sha256: String,
    /// Which upload the recording accepts: 1 at creation, raised by one by
    /// every re-import together with its truncation and by every append
    /// registration together with the grown values
    /// ([`ImportedSessions::advance_recording_generation`]). The recording
    /// routes refuse an append or finalize that names another generation.
    pub recording_generation: i64,
    /// The native id of the session this one is a sub-agent or fork of.
    pub parent_native_session_id: Option<String>,
    /// One of [`IMPORT_PARENT_RELATIONS`].
    pub parent_relation: Option<String>,
    /// The native id of the session that continued this one.
    pub continued_in_native_session_id: Option<String>,
    /// The user the session belongs to; `None` is the deployment owner of a
    /// single-user server.
    pub owner_user_id: Option<String>,
    /// When the session was first registered (RFC 3339).
    pub imported_at: String,
    /// When its native-file values last changed (RFC 3339).
    pub updated_at: String,
}

/// The key an imported session is registered under, within its tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportKey<'a> {
    pub origin_node: &'a str,
    pub agent: &'a str,
    pub native_session_id: &'a str,
}

/// The native-file check values of an imported session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeFileState<'a> {
    pub converter_version: i64,
    pub native_len: i64,
    pub native_sha256: &'a str,
}

/// The provenance a registration states, written at creation and refreshed
/// whenever the native-file values change.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportProvenanceFields<'a> {
    pub origin_host: Option<&'a str>,
    pub native_path: Option<&'a str>,
    pub agent_version: Option<&'a str>,
    pub model: Option<&'a str>,
    pub parent_native_session_id: Option<&'a str>,
    pub parent_relation: Option<&'a str>,
    pub continued_in_native_session_id: Option<&'a str>,
}

/// An imported session to record beside its new `sessions` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewImportedSession<'a> {
    pub session_id: &'a str,
    pub key: ImportKey<'a>,
    pub state: NativeFileState<'a>,
    pub provenance: ImportProvenanceFields<'a>,
    pub owner_user_id: Option<&'a str>,
}

/// The imported sessions of one organization.
pub struct ImportedSessions;

/// The columns a registration writes; `recording_generation` takes its
/// default, 1.
const INSERT_COLUMNS: &str = "session_id, org_id, origin_node, agent, native_session_id, \
     origin_host, native_path, agent_version, model, converter_version, native_len, \
     native_sha256, parent_native_session_id, parent_relation, continued_in_native_session_id, \
     owner_user_id, imported_at, updated_at";

/// The columns every read maps ([`ImportedSessions::map`]).
const COLUMNS: &str = "session_id, org_id, origin_node, agent, native_session_id, origin_host, \
     native_path, agent_version, model, converter_version, native_len, native_sha256, \
     parent_native_session_id, parent_relation, continued_in_native_session_id, owner_user_id, \
     imported_at, updated_at, recording_generation";

impl ImportedSessions {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<ImportedSessionRecord> {
        Ok(ImportedSessionRecord {
            session_id: row.try_get("session_id")?,
            org_id: row.try_get("org_id")?,
            origin_node: row.try_get("origin_node")?,
            agent: row.try_get("agent")?,
            native_session_id: row.try_get("native_session_id")?,
            origin_host: row.try_get("origin_host")?,
            native_path: row.try_get("native_path")?,
            agent_version: row.try_get("agent_version")?,
            model: row.try_get("model")?,
            converter_version: row.try_get("converter_version")?,
            native_len: row.try_get("native_len")?,
            native_sha256: row.try_get("native_sha256")?,
            recording_generation: row.try_get("recording_generation")?,
            parent_native_session_id: row.try_get("parent_native_session_id")?,
            parent_relation: row.try_get("parent_relation")?,
            continued_in_native_session_id: row.try_get("continued_in_native_session_id")?,
            owner_user_id: row.try_get("owner_user_id")?,
            imported_at: row.try_get("imported_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }

    /// The imported session whose `sessions` row is `session_id`, or `None`
    /// when that session is not an imported one of `org_id`.
    pub async fn get(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> crate::Result<Option<ImportedSessionRecord>> {
        let sql = portable_conn(
            conn,
            &format!("SELECT {COLUMNS} FROM imported_sessions WHERE org_id = ? AND session_id = ?"),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(session_id)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// The imported session registered under `key` in `org_id`.
    pub async fn by_key(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        key: ImportKey<'_>,
    ) -> crate::Result<Option<ImportedSessionRecord>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {COLUMNS} FROM imported_sessions WHERE org_id = ? AND origin_node = ? \
                 AND agent = ? AND native_session_id = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(key.origin_node)
            .bind(key.agent)
            .bind(key.native_session_id)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// Record `new` beside its `sessions` row, which the caller has written
    /// on the same connection. Returns `false`, writing nothing, when the key
    /// is registered already (a concurrent registration won): the caller
    /// rolls its transaction back, dropping the session row it wrote, and
    /// re-registers against the existing session.
    pub async fn insert(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        new: &NewImportedSession<'_>,
    ) -> crate::Result<bool> {
        validate_parent_relation(new.provenance.parent_relation)?;
        let now = crate::db_time::db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            &format!(
                "INSERT INTO imported_sessions ({INSERT_COLUMNS}) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (org_id, origin_node, agent, native_session_id) DO NOTHING"
            ),
        );
        let result = sqlx::query(&sql)
            .bind(new.session_id)
            .bind(org_id)
            .bind(new.key.origin_node)
            .bind(new.key.agent)
            .bind(new.key.native_session_id)
            .bind(new.provenance.origin_host)
            .bind(new.provenance.native_path)
            .bind(new.provenance.agent_version)
            .bind(new.provenance.model)
            .bind(new.state.converter_version)
            .bind(new.state.native_len)
            .bind(new.state.native_sha256)
            .bind(new.provenance.parent_native_session_id)
            .bind(new.provenance.parent_relation)
            .bind(new.provenance.continued_in_native_session_id)
            .bind(new.owner_user_id)
            .bind(&now)
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Store `new` as the native-file values of `session_id` and refresh its
    /// provenance, provided the stored values are still `expected` (compare
    /// and set). Returns `false`, changing nothing, when another registration
    /// changed them first.
    pub async fn update_native_state(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        expected: NativeFileState<'_>,
        new: NativeFileState<'_>,
        provenance: ImportProvenanceFields<'_>,
    ) -> crate::Result<bool> {
        validate_parent_relation(provenance.parent_relation)?;
        let now = crate::db_time::db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "UPDATE imported_sessions SET converter_version = ?, native_len = ?, \
             native_sha256 = ?, origin_host = COALESCE(?, origin_host), \
             native_path = COALESCE(?, native_path), \
             agent_version = COALESCE(?, agent_version), model = COALESCE(?, model), \
             parent_native_session_id = COALESCE(?, parent_native_session_id), \
             parent_relation = COALESCE(?, parent_relation), \
             continued_in_native_session_id = COALESCE(?, continued_in_native_session_id), \
             updated_at = ? \
             WHERE org_id = ? AND session_id = ? AND converter_version = ? AND native_len = ? \
             AND native_sha256 = ?",
        );
        let result = sqlx::query(&sql)
            .bind(new.converter_version)
            .bind(new.native_len)
            .bind(new.native_sha256)
            .bind(provenance.origin_host)
            .bind(provenance.native_path)
            .bind(provenance.agent_version)
            .bind(provenance.model)
            .bind(provenance.parent_native_session_id)
            .bind(provenance.parent_relation)
            .bind(provenance.continued_in_native_session_id)
            .bind(&now)
            .bind(org_id)
            .bind(session_id)
            .bind(expected.converter_version)
            .bind(expected.native_len)
            .bind(expected.native_sha256)
            .execute(&mut *conn)
            .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Raise the recording generation of `session_id` by one and return the
    /// new value; `None` when it is not an imported session of `org_id`.
    ///
    /// A re-import calls this in the transaction that truncates the
    /// recording, so the new generation and the empty recording commit or
    /// roll back together, and an upload that still names the old generation
    /// is refused from the commit on.
    /// An append registration calls it in the transaction that stores the
    /// grown values, which supersedes the earlier upload the same way.
    pub async fn advance_recording_generation(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> crate::Result<Option<i64>> {
        let sql = portable_conn(
            conn,
            "UPDATE imported_sessions SET recording_generation = recording_generation + 1 \
             WHERE org_id = ? AND session_id = ? RETURNING recording_generation",
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(session_id)
            .fetch_optional(&mut *conn)
            .await?;
        Ok(row.map(|row| row.try_get::<i64, _>(0)).transpose()?)
    }

    /// Resolve the links of `session` (an imported session of `org_id`) in
    /// both directions, under its origin node and agent:
    ///
    /// * its parent, when the session its `parent_native_session_id` names is
    ///   imported: `sessions.parent_session_ids` becomes `[parent]`;
    /// * its children, the imported sessions that name it as their parent;
    /// * its continuation, when the session its
    ///   `continued_in_native_session_id` names is imported: that session's
    ///   `continues_from` becomes this one;
    /// * its predecessors, the imported sessions that name it as their
    ///   continuation: this session's `continues_from` becomes theirs.
    ///
    /// Idempotent. A link whose other end is not imported yet is resolved
    /// when that end registers, by this same call on it. A link that names the
    /// session itself is ignored.
    pub async fn resolve_links(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session: &ImportedSessionRecord,
    ) -> crate::Result<()> {
        let key_of = |native_session_id| ImportKey {
            origin_node: &session.origin_node,
            agent: &session.agent,
            native_session_id,
        };

        if let Some(parent_native) = session.parent_native_session_id.as_deref() {
            if let Some(parent) = Self::by_key(conn, org_id, key_of(parent_native)).await? {
                set_parent(conn, org_id, &session.session_id, &parent.session_id).await?;
            }
        }
        for child in Self::linked_by(conn, org_id, session, "parent_native_session_id").await? {
            set_parent(conn, org_id, &child, &session.session_id).await?;
        }

        if let Some(next_native) = session.continued_in_native_session_id.as_deref() {
            if let Some(next) = Self::by_key(conn, org_id, key_of(next_native)).await? {
                set_continues_from(conn, org_id, &next.session_id, &session.session_id).await?;
            }
        }
        // A session continues one predecessor; should several name it, the
        // most recently registered one wins, deterministically.
        if let Some(previous) =
            Self::linked_by(conn, org_id, session, "continued_in_native_session_id")
                .await?
                .pop()
        {
            set_continues_from(conn, org_id, &session.session_id, &previous).await?;
        }
        Ok(())
    }

    /// The session ids of the imported sessions under `session`'s origin node
    /// and agent whose `column` names `session`'s native id, oldest
    /// registration first.
    async fn linked_by(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session: &ImportedSessionRecord,
        column: &'static str,
    ) -> crate::Result<Vec<String>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT session_id FROM imported_sessions WHERE org_id = ? AND origin_node = ? \
                 AND agent = ? AND {column} = ? AND session_id <> ? \
                 ORDER BY imported_at, session_id"
            ),
        );
        let rows = sqlx::query(&sql)
            .bind(org_id)
            .bind(&session.origin_node)
            .bind(&session.agent)
            .bind(&session.native_session_id)
            .bind(&session.session_id)
            .fetch_all(&mut *conn)
            .await?;
        rows.iter().map(|row| Ok(row.try_get::<String, _>(0)?)).collect()
    }
}

fn validate_parent_relation(relation: Option<&str>) -> crate::Result<()> {
    match relation {
        Some(relation) if !IMPORT_PARENT_RELATIONS.contains(&relation) => {
            Err(crate::Error::generic(format!(
                "{relation} is not an imported session's parent relation"
            )))
        }
        _ => Ok(()),
    }
}

/// `child`'s parentage becomes `[parent]`.
async fn set_parent(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    child: &str,
    parent: &str,
) -> crate::Result<()> {
    if child == parent {
        return Ok(());
    }
    let encoded = SpawnParentage::of_spawner(parent).encode();
    let sql = portable_conn(
        conn,
        "UPDATE sessions SET parent_session_ids = ? WHERE id = ? AND CAST(org_id AS TEXT) = ?",
    );
    sqlx::query(&sql)
        .bind(encoded)
        .bind(child)
        .bind(org_id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// `continuation` continues `previous`.
async fn set_continues_from(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    continuation: &str,
    previous: &str,
) -> crate::Result<()> {
    if continuation == previous {
        return Ok(());
    }
    let sql = portable_conn(
        conn,
        "UPDATE sessions SET continues_from = ? WHERE id = ? AND CAST(org_id AS TEXT) = ?",
    );
    sqlx::query(&sql)
        .bind(previous)
        .bind(continuation)
        .bind(org_id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}
