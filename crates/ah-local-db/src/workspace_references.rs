// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Workspace references by identity**: where tasks, sessions and the other
//! records that name a workspace store its `ws_<ULID>` catalog identity, and
//! the storage half of `ah workspace migrate`
//! (`specs/Workspace-Repositories.md` §"Identity" → Migration; campaign
//! milestone WA1).
//!
//! # The reference families
//!
//! Before the catalog, records named a workspace three incompatible ways. Each
//! [`ReferenceSite`] is one column that does, with the family it belongs to:
//!
//! | Family                   | Sites                                                                     |
//! | ------------------------ | ------------------------------------------------------------------------- |
//! | [`ReferenceFamily::Path`]    | `tasks.workspace_path`, `sessions.workspace_path`, `channels.workspace_path`, the `workspace_path` of a scheduled task's task payload |
//! | [`ReferenceFamily::Integer`] | `sessions.workspace_id` (a foreign key into `workspaces.id`)          |
//! | [`ReferenceFamily::Name`]    | `workspace_id` of `chat_project_bindings`, `chat_rbac_mappings`, `chat_room_bindings` and `delegated_agents` (free-form, user-supplied) |
//!
//! plus the keys of the **DB workspace configuration scope**
//! (`config_fragments` and `config_files` rows with `scope = 'workspace'`),
//! which were the integer id as a string and are now the identity
//! ([`ConfigKeyReference`]).
//!
//! Every table above carries a nullable `workspace_uid` (migration
//! `20261012000001_workspace_references`) next to the original column, which
//! is never rewritten: history keeps the value it was recorded with.
//! `workspace_uid` has no foreign key, so it keeps naming a workspace after the
//! catalog row is deleted.
//!
//! # What this module does and does not decide
//!
//! It reads the references ([`WorkspaceReferences::collect`]) and writes the
//! decided identities ([`WorkspaceReferences::record`],
//! [`WorkspaceReferences::rekey_config`]). It never decides a mapping: a path
//! maps by detecting the workspace on disk, which is the caller's (the CLI's)
//! job, and the rules for names and conflicts belong with the report the user
//! reviews. Writes only fill a `workspace_uid` that is still empty, so a
//! repeated or concurrent run never overwrites an identity recorded since.

use std::collections::BTreeMap;

use sqlx::Row;

use crate::dialect::portable_conn;

/// How a reference names its workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReferenceFamily {
    /// A filesystem path; maps to the identity of the workspace detected there.
    Path,
    /// The catalog's internal integer id; maps exactly.
    Integer,
    /// A free-form string: a `ws_` identity, or a workspace name matched
    /// exactly within the owning team.
    Name,
}

impl ReferenceFamily {
    /// The family's spelling in reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::Integer => "integer",
            Self::Name => "name",
        }
    }
}

/// One column that references a workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReferenceSite {
    TaskPath,
    SessionPath,
    SessionInteger,
    ChannelPath,
    ScheduledTaskPayloadPath,
    ChatProjectBinding,
    ChatRbacMapping,
    ChatRoomBinding,
    DelegatedAgent,
}

/// Where a site's reference lives: the table, its row key, its team column (if
/// it has one) and the expression that yields the reference.
struct SiteQuery {
    table: &'static str,
    key: &'static str,
    team: Option<&'static str>,
    value: &'static str,
}

impl ReferenceSite {
    /// Every site, in report order.
    pub const ALL: [ReferenceSite; 9] = [
        ReferenceSite::TaskPath,
        ReferenceSite::SessionPath,
        ReferenceSite::SessionInteger,
        ReferenceSite::ChannelPath,
        ReferenceSite::ScheduledTaskPayloadPath,
        ReferenceSite::ChatProjectBinding,
        ReferenceSite::ChatRbacMapping,
        ReferenceSite::ChatRoomBinding,
        ReferenceSite::DelegatedAgent,
    ];

    /// The family of the reference this site holds.
    pub fn family(self) -> ReferenceFamily {
        match self {
            Self::TaskPath
            | Self::SessionPath
            | Self::ChannelPath
            | Self::ScheduledTaskPayloadPath => ReferenceFamily::Path,
            Self::SessionInteger => ReferenceFamily::Integer,
            Self::ChatProjectBinding
            | Self::ChatRbacMapping
            | Self::ChatRoomBinding
            | Self::DelegatedAgent => ReferenceFamily::Name,
        }
    }

    /// The table whose `workspace_uid` this site's mapping fills.
    pub fn table(self) -> &'static str {
        self.query().table
    }

    /// `table.column`, as reports name the site.
    pub fn label(self) -> &'static str {
        match self {
            Self::TaskPath => "tasks.workspace_path",
            Self::SessionPath => "sessions.workspace_path",
            Self::SessionInteger => "sessions.workspace_id",
            Self::ChannelPath => "channels.workspace_path",
            Self::ScheduledTaskPayloadPath => "scheduled_tasks.target_spec_json(workspace_path)",
            Self::ChatProjectBinding => "chat_project_bindings.workspace_id",
            Self::ChatRbacMapping => "chat_rbac_mappings.workspace_id",
            Self::ChatRoomBinding => "chat_room_bindings.workspace_id",
            Self::DelegatedAgent => "delegated_agents.workspace_id",
        }
    }

    /// Whether the referencing row records its owning team. A row without one
    /// may belong to any team of its organization, so a name it carries is
    /// matched against all of them.
    pub fn has_team(self) -> bool {
        self.query().team.is_some()
    }

    fn query(self) -> SiteQuery {
        match self {
            Self::TaskPath => SiteQuery {
                table: "tasks",
                key: "id",
                team: Some("team_id"),
                value: "workspace_path",
            },
            Self::SessionPath => SiteQuery {
                table: "sessions",
                key: "id",
                team: Some("team_id"),
                value: "workspace_path",
            },
            Self::SessionInteger => SiteQuery {
                table: "sessions",
                key: "id",
                team: Some("team_id"),
                value: "CAST(workspace_id AS TEXT)",
            },
            Self::ChannelPath => SiteQuery {
                table: "channels",
                key: "id",
                team: None,
                value: "workspace_path",
            },
            // The payload is JSON; the path inside it is extracted in Rust.
            Self::ScheduledTaskPayloadPath => SiteQuery {
                table: "scheduled_tasks",
                key: "id",
                team: Some("team_id"),
                value: "target_spec_json",
            },
            Self::ChatProjectBinding => SiteQuery {
                table: "chat_project_bindings",
                key: "id",
                team: None,
                value: "workspace_id",
            },
            Self::ChatRbacMapping => SiteQuery {
                table: "chat_rbac_mappings",
                key: "id",
                team: None,
                value: "workspace_id",
            },
            Self::ChatRoomBinding => SiteQuery {
                table: "chat_room_bindings",
                key: "id",
                team: None,
                value: "workspace_id",
            },
            Self::DelegatedAgent => SiteQuery {
                table: "delegated_agents",
                key: "id",
                team: Some("team_id"),
                value: "workspace_id",
            },
        }
    }
}

/// One stored reference to a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredReference {
    pub site: ReferenceSite,
    /// The referencing row's key (as text).
    pub row: String,
    pub org_id: String,
    /// The referencing row's team, when its table records one.
    pub team_id: Option<String>,
    /// The reference as stored: a path, an integer id or a free-form string.
    pub value: String,
    /// The identity already recorded in the row's `workspace_uid`.
    pub recorded_uid: Option<String>,
}

/// One key of the DB workspace configuration scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigKeyReference {
    /// `config_fragments` or `config_files`.
    pub table: &'static str,
    pub org_id: String,
    /// The fragment or file name.
    pub name: String,
    /// The stored scope key: a legacy integer id, an identity, or anything
    /// else a writer used.
    pub scope_key: String,
}

/// A catalog row as reference reconciliation needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntryRef {
    pub id: i64,
    pub uid: String,
    pub org_id: String,
    pub team_id: Option<String>,
    pub name: String,
    /// How far the workspace's enrollment has come on this database.
    pub enrollment: crate::EnrollmentState,
}

/// The configuration scopes a session resolves: its organization, team,
/// workspace identity and repository (`specs/Configuration.md` §"Database
/// layers").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionConfigScope {
    pub org_id: String,
    pub team_id: Option<String>,
    pub workspace_uid: Option<String>,
    /// The session's catalog repository (`sessions.repo_id`) as the DB repo
    /// layer's scope key: the decimal id, the key the repository scope's
    /// fragments are stored under (Enabled-Practices EP1).
    pub repo_key: Option<String>,
}

/// The tables whose `workspace_uid` a mapping may fill.
const UID_TABLES: [&str; 8] = [
    "tasks",
    "sessions",
    "channels",
    "scheduled_tasks",
    "chat_project_bindings",
    "chat_rbac_mappings",
    "chat_room_bindings",
    "delegated_agents",
];

/// The configuration tables keyed by DB scope.
const CONFIG_TABLES: [(&str, &str); 2] = [
    ("config_fragments", "fragment_name"),
    ("config_files", "name"),
];

/// Reference reads and writes over a caller-owned connection.
pub struct WorkspaceReferences;

impl WorkspaceReferences {
    /// Every stored workspace reference, in [`ReferenceSite::ALL`] order and by
    /// row key within a site. Rows whose reference is empty are skipped; a
    /// scheduled task whose payload carries no `workspace_path` is too.
    pub async fn collect(conn: &mut sqlx::AnyConnection) -> crate::Result<Vec<StoredReference>> {
        let mut out = Vec::new();
        for site in ReferenceSite::ALL {
            let q = site.query();
            let team = q.team.unwrap_or("NULL");
            let sql = format!(
                "SELECT CAST({key} AS TEXT) AS row_key, CAST(org_id AS TEXT) AS org_id, \
                        {team} AS team_id, {value} AS value, workspace_uid \
                 FROM {table} WHERE {value} IS NOT NULL AND {value} <> '' \
                 ORDER BY row_key",
                key = q.key,
                value = q.value,
                table = q.table,
            );
            for row in sqlx::query(&sql).fetch_all(&mut *conn).await? {
                let raw: String = row.try_get("value")?;
                let value = if site == ReferenceSite::ScheduledTaskPayloadPath {
                    match payload_workspace_path(&raw) {
                        Some(path) => path,
                        None => continue,
                    }
                } else {
                    raw
                };
                out.push(StoredReference {
                    site,
                    row: row.try_get("row_key")?,
                    org_id: row.try_get("org_id")?,
                    team_id: row.try_get("team_id")?,
                    value,
                    recorded_uid: row.try_get("workspace_uid")?,
                });
            }
        }
        Ok(out)
    }

    /// Every key of the DB workspace configuration scope.
    pub async fn collect_config_keys(
        conn: &mut sqlx::AnyConnection,
    ) -> crate::Result<Vec<ConfigKeyReference>> {
        let mut out = Vec::new();
        for (table, name_column) in CONFIG_TABLES {
            let sql = format!(
                "SELECT CAST(org_id AS TEXT) AS org_id, {name_column} AS name, scope_key \
                 FROM {table} WHERE scope = 'workspace' ORDER BY org_id, scope_key, name"
            );
            for row in sqlx::query(&sql).fetch_all(&mut *conn).await? {
                out.push(ConfigKeyReference {
                    table,
                    org_id: row.try_get("org_id")?,
                    name: row.try_get("name")?,
                    scope_key: row.try_get("scope_key")?,
                });
            }
        }
        Ok(out)
    }

    /// Every catalog row, of every organization.
    pub async fn catalog(conn: &mut sqlx::AnyConnection) -> crate::Result<Vec<CatalogEntryRef>> {
        let rows = sqlx::query(
            "SELECT id, uid, CAST(org_id AS TEXT) AS org_id, team_id, name, enrollment_state \
             FROM workspaces ORDER BY id",
        )
        .fetch_all(&mut *conn)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(CatalogEntryRef {
                    id: row.try_get("id")?,
                    uid: row.try_get("uid")?,
                    org_id: row.try_get("org_id")?,
                    team_id: row.try_get("team_id")?,
                    name: row.try_get("name")?,
                    enrollment: crate::EnrollmentState::parse(
                        &row.try_get::<String, _>("enrollment_state")?,
                    )?,
                })
            })
            .collect()
    }

    /// Record `uid` as the workspace of row `row` of `table`, unless the row
    /// already records one. Returns whether the row was written.
    pub async fn record(
        conn: &mut sqlx::AnyConnection,
        table: &str,
        row: &str,
        uid: &str,
    ) -> crate::Result<bool> {
        if !UID_TABLES.contains(&table) {
            return Err(crate::Error::generic(format!(
                "{table} does not record a workspace identity"
            )));
        }
        let sql = portable_conn(
            conn,
            &format!(
                "UPDATE {table} SET workspace_uid = ? \
                 WHERE CAST(id AS TEXT) = ? AND workspace_uid IS NULL"
            ),
        );
        let changed =
            sqlx::query(&sql).bind(uid).bind(row).execute(&mut *conn).await?.rows_affected();
        Ok(changed == 1)
    }

    /// Move a DB workspace configuration entry from its legacy key to the
    /// workspace's identity. Refuses (answers `false`, writing nothing) when
    /// the identity already has an entry of that name, which the caller
    /// reports as a conflict.
    pub async fn rekey_config(
        conn: &mut sqlx::AnyConnection,
        key: &ConfigKeyReference,
        uid: &str,
    ) -> crate::Result<bool> {
        let Some((table, name_column)) =
            CONFIG_TABLES.iter().copied().find(|(table, _)| *table == key.table)
        else {
            return Err(crate::Error::generic(format!(
                "{} is not a configuration table",
                key.table
            )));
        };
        let sql = portable_conn(
            conn,
            &format!(
                "UPDATE {table} SET scope_key = ? \
                 WHERE CAST(org_id AS TEXT) = ? AND scope = 'workspace' AND scope_key = ? \
                   AND {name_column} = ? \
                   AND NOT EXISTS (SELECT 1 FROM {table} AS taken \
                                    WHERE CAST(taken.org_id AS TEXT) = ? \
                                      AND taken.scope = 'workspace' AND taken.scope_key = ? \
                                      AND taken.{name_column} = ?)"
            ),
        );
        let changed = sqlx::query(&sql)
            .bind(uid)
            .bind(&key.org_id)
            .bind(&key.scope_key)
            .bind(&key.name)
            .bind(&key.org_id)
            .bind(uid)
            .bind(&key.name)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        Ok(changed == 1)
    }

    /// Record the workspace a newly created task, and its sessions, run for.
    pub async fn record_task_workspace(
        conn: &mut sqlx::AnyConnection,
        task_id: &str,
        session_ids: &[String],
        uid: &str,
    ) -> crate::Result<()> {
        let task = portable_conn(conn, "UPDATE tasks SET workspace_uid = ? WHERE id = ?");
        sqlx::query(&task).bind(uid).bind(task_id).execute(&mut *conn).await?;
        let session = portable_conn(conn, "UPDATE sessions SET workspace_uid = ? WHERE id = ?");
        for session_id in session_ids {
            sqlx::query(&session).bind(uid).bind(session_id).execute(&mut *conn).await?;
        }
        Ok(())
    }

    /// The catalog workspace task `task_id` runs for (WA1), or `None` when the
    /// task records none or does not exist. A session created for the task
    /// that records no workspace of its own resolves this one
    /// ([`Self::session_scope`]).
    pub async fn task_workspace_uid(
        conn: &mut sqlx::AnyConnection,
        task_id: &str,
    ) -> crate::Result<Option<String>> {
        let sql = portable_conn(conn, "SELECT workspace_uid FROM tasks WHERE id = ?");
        let row = sqlx::query(&sql).bind(task_id).fetch_optional(&mut *conn).await?;
        Ok(match row {
            Some(row) => row.try_get("workspace_uid")?,
            None => None,
        })
    }

    /// The configuration scopes session `session_id` resolves, or `None` when
    /// there is no such session. A session that records no workspace of its own
    /// — one its task's manager or the SDK created later — runs for its task's
    /// workspace.
    pub async fn session_scope(
        conn: &mut sqlx::AnyConnection,
        session_id: &str,
    ) -> crate::Result<Option<SessionConfigScope>> {
        let sql = portable_conn(
            conn,
            "SELECT CAST(s.org_id AS TEXT) AS org_id, s.team_id AS team_id, \
                    COALESCE(s.workspace_uid, t.workspace_uid) AS workspace_uid, \
                    CAST(s.repo_id AS TEXT) AS repo_key \
             FROM sessions s LEFT JOIN tasks t ON t.id = s.task_id \
             WHERE s.id = ?",
        );
        let row = sqlx::query(&sql).bind(session_id).fetch_optional(&mut *conn).await?;
        row.map(|row| {
            Ok(SessionConfigScope {
                org_id: row.try_get("org_id")?,
                team_id: row.try_get("team_id")?,
                workspace_uid: row.try_get("workspace_uid")?,
                repo_key: row.try_get("repo_key")?,
            })
        })
        .transpose()
    }

    /// Count of rows per table that record a workspace identity, for reports.
    pub async fn recorded_counts(
        conn: &mut sqlx::AnyConnection,
    ) -> crate::Result<BTreeMap<&'static str, i64>> {
        let mut out = BTreeMap::new();
        for table in UID_TABLES {
            let count: i64 = sqlx::query(&format!(
                "SELECT COUNT(*) FROM {table} WHERE workspace_uid IS NOT NULL"
            ))
            .fetch_one(&mut *conn)
            .await?
            .try_get(0)?;
            out.insert(table, count);
        }
        Ok(out)
    }
}

/// The `workspace_path` of a scheduled task's task payload
/// (`ScheduledTaskSpec::Task { task_payload_json }`, the `POST /api/v1/tasks`
/// body), when there is one. Any other target, or a payload that does not
/// parse, carries no workspace reference.
fn payload_workspace_path(target_spec_json: &str) -> Option<String> {
    let spec: serde_json::Value = serde_json::from_str(target_spec_json).ok()?;
    let path = spec.get("task_payload_json")?.get("workspace_path")?.as_str()?;
    (!path.is_empty()).then(|| path.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    #[test]
    fn a_scheduled_task_payload_names_its_workspace_path() {
        assert_eq!(
            payload_workspace_path(
                r#"{"kind":"task","task_payload_json":{"prompt":"p","workspace_path":"/w"}}"#
            ),
            Some("/w".to_string())
        );
        for no_path in [
            r#"{"kind":"task","task_payload_json":{"prompt":"p"}}"#,
            r#"{"kind":"delegated_agent_inbound","agent_id":"a","scope_key":"k"}"#,
            r#"{"kind":"task","task_payload_json":{"workspace_path":""}}"#,
            "not json",
        ] {
            assert_eq!(payload_workspace_path(no_path), None, "{no_path}");
        }
    }

    /// Collection reads every family; recording fills only an empty
    /// `workspace_uid`; a configuration key moves to the identity unless the
    /// identity already has that entry.
    #[tokio::test]
    async fn collect_record_and_rekey() {
        let db = Database::open_in_memory().await.expect("db");
        let mut pooled = db.pool().acquire().await.expect("conn");
        let conn: &mut sqlx::AnyConnection = &mut pooled;
        for statement in [
            "INSERT INTO workspaces (id, name, uid) VALUES (4, 'alpha', 'ws_A')",
            "INSERT INTO tasks (id, prompt, workspace_path) VALUES ('t1', 'p', '/w/a')",
            "INSERT INTO tasks (id, prompt, workspace_path, workspace_uid) \
             VALUES ('t2', 'p', '/w/b', 'ws_B')",
            "INSERT INTO sessions (id, status, started_at, workspace_id, workspace_path) \
             VALUES ('s1', 'completed', 'now', 4, '/w/a')",
            "INSERT INTO chat_room_bindings (channel_type, platform_chat_id, org_id, workspace_id, \
                                             bound_by_ah_user_id, bound_at) \
             VALUES ('slack', 'C1', '00000000-0000-0000-0000-000000000000', 'alpha', 'u', 'now')",
            "INSERT INTO config_fragments (org_id, scope, scope_key, fragment_name, updated_at) \
             VALUES ('00000000-0000-0000-0000-000000000000', 'workspace', '4', 'extras', 'now'), \
                    ('00000000-0000-0000-0000-000000000000', 'workspace', '4', 'other', 'now'), \
                    ('00000000-0000-0000-0000-000000000000', 'workspace', 'ws_A', 'other', 'now')",
        ] {
            sqlx::query(statement).execute(&mut *conn).await.expect(statement);
        }

        let refs = WorkspaceReferences::collect(conn).await.expect("collect");
        let seen: Vec<(ReferenceSite, &str, &str, Option<&str>)> = refs
            .iter()
            .map(|r| {
                (
                    r.site,
                    r.row.as_str(),
                    r.value.as_str(),
                    r.recorded_uid.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            vec![
                (ReferenceSite::TaskPath, "t1", "/w/a", None),
                (ReferenceSite::TaskPath, "t2", "/w/b", Some("ws_B")),
                (ReferenceSite::SessionPath, "s1", "/w/a", None),
                (ReferenceSite::SessionInteger, "s1", "4", None),
                (ReferenceSite::ChatRoomBinding, "1", "alpha", None),
            ]
        );

        assert!(WorkspaceReferences::record(conn, "tasks", "t1", "ws_A").await.expect("record"));
        assert!(
            !WorkspaceReferences::record(conn, "tasks", "t2", "ws_A").await.expect("record"),
            "a recorded identity is never overwritten"
        );
        assert!(WorkspaceReferences::record(conn, "workspaces", "4", "ws_A").await.is_err());

        let keys = WorkspaceReferences::collect_config_keys(conn).await.expect("keys");
        let extras = keys.iter().find(|k| k.name == "extras").expect("extras key");
        let other = keys.iter().find(|k| k.name == "other" && k.scope_key == "4").expect("other");
        assert!(WorkspaceReferences::rekey_config(conn, extras, "ws_A").await.expect("rekey"));
        assert!(
            !WorkspaceReferences::rekey_config(conn, other, "ws_A").await.expect("rekey"),
            "an identity that already has the entry is not overwritten"
        );
        // A session without a workspace of its own runs for its task's.
        for statement in [
            "INSERT INTO tasks (id, prompt, workspace_uid) VALUES ('t-ws', 'p', 'ws_T')",
            "INSERT INTO sessions (id, task_id, status, started_at) \
             VALUES ('s-child', 't-ws', 'running', 'now')",
        ] {
            sqlx::query(statement).execute(&mut *conn).await.expect(statement);
        }
        let child = WorkspaceReferences::session_scope(conn, "s-child")
            .await
            .expect("scope")
            .expect("session");
        assert_eq!(child.workspace_uid.as_deref(), Some("ws_T"));
        assert_eq!(
            WorkspaceReferences::session_scope(conn, "nope").await.expect("scope"),
            None
        );

        let after: Vec<(String, String)> = sqlx::query_as(
            "SELECT scope_key, fragment_name FROM config_fragments ORDER BY fragment_name, scope_key",
        )
        .fetch_all(&mut *conn)
        .await
        .expect("fragments");
        assert_eq!(
            after,
            vec![
                ("ws_A".to_string(), "extras".to_string()),
                ("4".to_string(), "other".to_string()),
                ("ws_A".to_string(), "other".to_string()),
            ]
        );
    }
}
