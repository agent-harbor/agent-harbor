// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Imported sessions (`specs/Fleet-Session-Archive.md` §3 "Registration";
//! milestone FSA4; migration `20261024000500_imported_sessions`).
//!
//! An agent-native session that Agent Harbor never recorded is converted to
//! AHR on the host that holds it and registered with the server as an
//! *imported* session. On the server it is an ordinary `sessions` row with a
//! terminal status and no placement, plus one `imported_sessions` row, which
//! describes where the session came from. Nothing branches on that row's
//! existence: what the server does with the session follows from the
//! session's own properties (`specs/Fleet-Session-Archive.md` §3 "Session
//! properties"). The registration gives the session the one property an
//! import needs, a recording uploaded only by its origin node under
//! recording generations ([`crate::RecordingGenerations`], on the session
//! row), in the transaction that writes this row.
//!
//! The row holds the provenance (origin node, agent, agent version, model,
//! native session id and path, the importing host's name), the key
//! `(org_id, origin_node, agent, native_session_id)`, unique within the
//! tenant, and the native-file check values: the `converter_version` that
//! produced the recording and the length and SHA-256 of the covered native
//! bytes it was converted from. The registration route
//! (`ah-rest-server` `handlers::session_import`) decides from them whether a
//! re-registration changes nothing, appends, or re-imports. The
//! `imported_sessions.recording_generation` column (migration
//! `20261025000100_imported_sessions_recording_generation`) is no longer
//! read or written: the generation moved to `sessions.recording_generation`
//! (migration `20261107000100_sessions_recording_generation`), which every
//! read here joins in.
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
    /// The session's recording generation (`sessions.recording_generation`,
    /// joined in by every read): which upload the recording accepts. 1 at
    /// creation, raised by one by every re-import together with its
    /// truncation and by every append registration together with the grown
    /// values ([`crate::RecordingGenerations::advance`]). The recording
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

/// The columns a registration writes. The table's own
/// `recording_generation` keeps its default; the session's generation is on
/// its `sessions` row.
const INSERT_COLUMNS: &str = "session_id, org_id, origin_node, agent, native_session_id, \
     origin_host, native_path, agent_version, model, converter_version, native_len, \
     native_sha256, parent_native_session_id, parent_relation, continued_in_native_session_id, \
     owner_user_id, imported_at, updated_at";

/// The columns every read maps ([`ImportedSessions::map`]), from
/// `imported_sessions i` joined with its session row `s` ([`FROM`]).
const COLUMNS: &str = "i.session_id, i.org_id, i.origin_node, i.agent, i.native_session_id, \
     i.origin_host, i.native_path, i.agent_version, i.model, i.converter_version, i.native_len, \
     i.native_sha256, i.parent_native_session_id, i.parent_relation, \
     i.continued_in_native_session_id, i.owner_user_id, i.imported_at, i.updated_at, \
     s.recording_generation";

/// The relations every read selects from: the session's recording generation
/// is on its `sessions` row (`specs/Fleet-Session-Archive.md` §3 "Session
/// properties").
const FROM: &str = "imported_sessions i JOIN sessions s ON s.id = i.session_id";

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
            recording_generation: row
                .try_get::<Option<i64>, _>("recording_generation")?
                .ok_or_else(|| {
                    crate::Error::generic(
                        "an imported session's recording is not under recording generations",
                    )
                })?,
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
            &format!("SELECT {COLUMNS} FROM {FROM} WHERE i.org_id = ? AND i.session_id = ?"),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(session_id)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// The statement [`Self::by_key`] runs, before its placeholders are
    /// translated to the connection's dialect: one lookup by the table's
    /// unique key `(org_id, origin_node, agent, native_session_id)` and one
    /// by the session row's primary key. Public so the query-plan tests of
    /// the held lookup (Fleet-Session-Archive.md §3, "Which of a host's
    /// sessions the server holds") check the statement the route runs.
    #[must_use]
    pub fn by_key_sql() -> String {
        format!(
            "SELECT {COLUMNS} FROM {FROM} WHERE i.org_id = ? AND i.origin_node = ? \
             AND i.agent = ? AND i.native_session_id = ?"
        )
    }

    /// The imported session registered under `key` in `org_id`.
    pub async fn by_key(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        key: ImportKey<'_>,
    ) -> crate::Result<Option<ImportedSessionRecord>> {
        let sql = portable_conn(conn, &Self::by_key_sql());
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
    /// on the same connection, and put that session's recording under
    /// recording generations ([`crate::RecordingGenerations::start`]), which
    /// fails when the tenant has no such session row. Returns `false`,
    /// writing nothing, when the key is registered already (a concurrent
    /// registration won): the caller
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
        if result.rows_affected() != 1 {
            return Ok(false);
        }
        crate::RecordingGenerations::start(conn, org_id, new.session_id).await?;
        Ok(true)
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

    /// Link the imported session `child` of `org_id` to `parent`, a session
    /// that Agent Harbor recorded, named by its id because it is never
    /// imported (Fleet-Session-Archive.md §3, "Sub-agents and forks"):
    /// `child`'s `parent_session_ids` becomes `[parent]`, replacing a link
    /// [`Self::resolve_links`] made.
    ///
    /// Only when `parent` is a session of `org_id` other than `child`, checked
    /// in the same statement; `false`, and nothing changes, otherwise.
    pub async fn link_to_session(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        child: &str,
        parent: &str,
    ) -> crate::Result<bool> {
        if child == parent {
            return Ok(false);
        }
        let encoded = SpawnParentage::of_spawner(parent).encode();
        let sql = portable_conn(
            conn,
            "UPDATE sessions SET parent_session_ids = ? WHERE id = ? AND CAST(org_id AS TEXT) = ? \
             AND EXISTS (SELECT 1 FROM sessions parent WHERE parent.id = ? \
             AND CAST(parent.org_id AS TEXT) = ?)",
        );
        let linked = sqlx::query(&sql)
            .bind(encoded)
            .bind(child)
            .bind(org_id)
            .bind(parent)
            .bind(org_id)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        Ok(linked == 1)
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

#[cfg(test)]
mod tests {
    //! The session's recording generation and the retired `sessions.imported`
    //! marker on SQLite, against the real migrated schema (no mocks): the
    //! registration's insert puts the session under recording generations in
    //! its transaction, `SessionStore::recording_generation` reads it, and
    //! the marker's migration still backfills the sessions imported before
    //! it. The conversion of the marker into the generation is
    //! `tests/sessions_recording_generation_migration.rs`, on both dialects.

    use super::*;
    use crate::tenant::{TenantContext, TenantId};

    const SHA: &str = "abababababababababababababababababababababababababababababababab";
    const MARKER_VERSION: i64 = 20261027000200;

    fn new_import<'a>(session_id: &'a str, native_session_id: &'a str) -> NewImportedSession<'a> {
        NewImportedSession {
            session_id,
            key: ImportKey {
                origin_node: "exec-1",
                agent: "codex",
                native_session_id,
            },
            state: NativeFileState {
                converter_version: 1,
                native_len: 10,
                native_sha256: SHA,
            },
            provenance: ImportProvenanceFields::default(),
            owner_user_id: None,
        }
    }

    /// Registration puts its session under recording generation 1 in the
    /// same transaction, a lost key race changes nothing, a live session
    /// stays outside them, the read is tenant-scoped, an advance raises only
    /// a session under generations, and an import whose session row is
    /// missing in the tenant is refused rather than left without the
    /// property.
    #[tokio::test]
    async fn insert_puts_the_session_under_recording_generations() {
        let db = crate::Database::open_in_memory().await.expect("db");
        let tenant = TenantContext::default();
        let org = tenant.org_id().as_str().to_string();
        let store = crate::SessionStore::new(db.pool(), &tenant);
        for id in ["imported", "loser", "live"] {
            crate::test_insert_minimal_session_row(db.pool(), id, &org)
                .await
                .expect("session row");
        }

        let mut tx = db.pool().begin().await.expect("tx");
        assert!(
            ImportedSessions::insert(tx.as_mut(), &org, &new_import("imported", "n1"))
                .await
                .expect("insert")
        );
        // The same key again: the registration lost the race and changes
        // nothing.
        assert!(
            !ImportedSessions::insert(tx.as_mut(), &org, &new_import("loser", "n1"))
                .await
                .expect("conflict")
        );
        tx.commit().await.expect("commit");

        assert_eq!(
            store.recording_generation("imported").await.expect("read"),
            Some(1)
        );
        assert_eq!(
            store.recording_generation("loser").await.expect("read"),
            None
        );
        assert_eq!(
            store.recording_generation("live").await.expect("read"),
            None
        );
        assert_eq!(
            store.recording_generation("absent").await.expect("read"),
            None
        );
        let other = TenantContext::new(
            TenantId::new("00000000-0000-4000-8000-0000000000b2".to_string()).expect("org"),
        );
        assert_eq!(
            crate::SessionStore::new(db.pool(), &other)
                .recording_generation("imported")
                .await
                .expect("read"),
            None,
            "another tenant does not see the generation"
        );

        // The record joins the session's generation in; an advance raises it
        // and leaves a live session outside recording generations.
        let mut tx = db.pool().begin().await.expect("tx");
        let record = ImportedSessions::get(tx.as_mut(), &org, "imported")
            .await
            .expect("get")
            .expect("the imported record");
        assert_eq!(record.recording_generation, 1);
        assert_eq!(
            crate::RecordingGenerations::advance(tx.as_mut(), &org, "imported")
                .await
                .expect("advance"),
            Some(2)
        );
        assert_eq!(
            crate::RecordingGenerations::advance(tx.as_mut(), &org, "live")
                .await
                .expect("advance a live session"),
            None
        );
        tx.commit().await.expect("commit");
        assert_eq!(
            store.recording_generation("imported").await.expect("read"),
            Some(2)
        );
        assert_eq!(
            store.recording_generation("live").await.expect("read"),
            None
        );

        // No session row in the tenant: the insert fails, and its transaction
        // is rolled back with it.
        let mut tx = db.pool().begin().await.expect("tx");
        let missing =
            ImportedSessions::insert(tx.as_mut(), &org, &new_import("no-row", "n2")).await;
        drop(tx);
        assert!(
            missing.is_err(),
            "an import with no session row to put under recording generations must fail: \
             {missing:?}"
        );
    }

    /// A link to a session named by its id is made only to a session of the
    /// child's tenant: one of another tenant, one that does not exist, or the
    /// child itself changes nothing, and a valid one replaces the link to an
    /// imported parent.
    #[tokio::test]
    async fn link_to_session_links_only_within_the_tenant() {
        let db = crate::Database::open_in_memory().await.expect("db");
        let tenant = TenantContext::default();
        let org = tenant.org_id().as_str().to_string();
        let other_org = "00000000-0000-4000-8000-0000000000b2";
        for id in ["child", "recorded", "imported-parent"] {
            crate::test_insert_minimal_session_row(db.pool(), id, &org)
                .await
                .expect("session row");
        }
        crate::test_insert_minimal_session_row(db.pool(), "foreign", other_org)
            .await
            .expect("foreign session row");
        let parents = |id: &'static str| {
            let store = crate::SessionStore::new(db.pool(), &tenant);
            async move {
                let row = store.get(id).await.expect("read").expect("row");
                SpawnParentage::decode(row.parent_session_ids.as_deref()).ids().to_vec()
            }
        };

        let mut tx = db.pool().begin().await.expect("tx");
        set_parent(tx.as_mut(), &org, "child", "imported-parent").await.expect("set");
        for refused in ["foreign", "absent", "child"] {
            assert!(
                !ImportedSessions::link_to_session(tx.as_mut(), &org, "child", refused)
                    .await
                    .expect("link"),
                "{refused} is no parent of a session of this tenant"
            );
        }
        tx.commit().await.expect("commit");
        assert_eq!(parents("child").await, ["imported-parent"]);

        let mut tx = db.pool().begin().await.expect("tx");
        assert!(
            ImportedSessions::link_to_session(tx.as_mut(), &org, "child", "recorded")
                .await
                .expect("link")
        );
        tx.commit().await.expect("commit");
        assert_eq!(parents("child").await, ["recorded"]);
    }

    /// The migration marks the sessions imported before it from their
    /// `imported_sessions` rows, and leaves every other session unmarked.
    #[tokio::test]
    async fn sqlite_upgrade_backfills_the_imported_marker() {
        sqlx::any::install_default_drivers();
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("open sqlite");
        let mut pending = Vec::new();
        for migration in crate::migrations::SQLITE_MIGRATOR.iter() {
            if migration.migration_type.is_down_migration() {
                continue;
            }
            if migration.version >= MARKER_VERSION {
                pending.push(migration);
                continue;
            }
            sqlx::raw_sql(migration.sql.as_ref())
                .execute(&pool)
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "apply {} {}: {error}",
                        migration.version, migration.description
                    )
                });
        }
        let org = TenantContext::default().org_id().as_str().to_string();
        for id in ["old-import", "old-live"] {
            crate::test_insert_minimal_session_row(&pool, id, &org)
                .await
                .expect("session row");
        }
        sqlx::query(
            "INSERT INTO imported_sessions (session_id, org_id, origin_node, agent, \
             native_session_id, converter_version, native_len, native_sha256, imported_at, \
             updated_at) VALUES ('old-import', ?, 'exec-1', 'codex', 'n1', 1, 10, ?, 'now', 'now')",
        )
        .bind(&org)
        .bind(SHA)
        .execute(&pool)
        .await
        .expect("an import registered before the marker");

        assert_eq!(
            pending.first().map(|migration| migration.version),
            Some(MARKER_VERSION),
            "this test pins the upgrade into the imported marker"
        );
        // The marker's migration alone: its down migration below runs against
        // the schema it produced, as a rollback in version order would (the
        // FSA10 migration after it, whose triggers read the marker, is
        // `tests/sessions_recording_generation_migration.rs`).
        for migration in
            pending.into_iter().take_while(|migration| migration.version == MARKER_VERSION)
        {
            sqlx::raw_sql(migration.sql.as_ref())
                .execute(&pool)
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "apply {} {}: {error}",
                        migration.version, migration.description
                    )
                });
        }
        let marked: Vec<(String, i64)> =
            sqlx::query_as("SELECT id, imported FROM sessions ORDER BY id")
                .fetch_all(&pool)
                .await
                .expect("read the markers");
        assert_eq!(
            marked,
            vec![("old-import".to_string(), 1), ("old-live".to_string(), 0)]
        );

        // The down migration drops the marker (its column CHECK does not
        // block SQLite's DROP COLUMN) and keeps every session row.
        let down = crate::migrations::SQLITE_MIGRATOR
            .iter()
            .find(|migration| {
                migration.version == MARKER_VERSION && migration.migration_type.is_down_migration()
            })
            .expect("the marker's down migration");
        sqlx::raw_sql(down.sql.as_ref())
            .execute(&pool)
            .await
            .expect("apply the down migration");
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('sessions')")
                .fetch_all(&pool)
                .await
                .expect("read the sessions columns");
        assert!(
            !columns.iter().any(|column| column == "imported"),
            "{columns:?}"
        );
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
            .fetch_one(&pool)
            .await
            .expect("count sessions");
        assert_eq!(remaining, 2);
    }
}
