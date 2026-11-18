// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **workspace catalog**: workspace identities, their owning team, and
//! their enrollment (`specs/Workspace-Repositories.md` §"Identity"; campaign
//! milestone WA1).
//!
//! A catalog row is one workspace: an opaque `ws_<ULID>` identity (`uid`), a
//! name unique within the owning team, the owning team itself (`team_id`;
//! `NULL` for an organization-level workspace, which is what every workspace of
//! a local, single-user installation is), and the workspace's enrollment —
//! what an authorized principal accepted as the workspace's configuration
//! source and revision. The integer `id` stays the internal key that
//! `sessions.workspace_id` and the extras-defaults DB scope use.
//!
//! # Who owns what
//!
//! On a server the catalog is the authority: the REST catalog API is its only
//! writer, and it decides who may enroll. On a developer machine the same table
//! in the local database holds the enrollments `ah workspace enroll` made
//! there: offline ones (`provisional`, until they are registered with a
//! server) and, for a workspace enrolled with a server, the server's answer.
//! Configuration resolution on that machine reads it to decide whether the
//! loaded workspace file is the enrolled revision
//! (`config_core::workspace_file`). Either way the record lives outside the
//! checkout, which is the property that matters: a revision a file inside the
//! checkout claimed would let any repository enroll itself.
//!
//! # Transactions
//!
//! Every function runs on a caller-owned connection, normally the caller's
//! org-scoped transaction ([`crate::Database::begin_tenant_tx`]): on hosted
//! PostgreSQL `workspaces` is under forced row-level security keyed by
//! `org_id`, so a statement outside the signed org context sees and changes
//! nothing. The caller's authorization guard, these statements and its
//! read-back are then one transaction. Writes are issued before the reads that
//! classify their outcome, so a deferred SQLite transaction is a writer from
//! its first statement (see `TaskStore::update` for why a read-then-write
//! SQLite transaction can fail under a concurrent writer).

use sqlx::Row;

use crate::db_time::{conn_is_postgres, db_now_conn};
use crate::dialect::portable_conn;

/// How far a workspace's enrollment has come (`workspaces.enrollment_state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnrollmentState {
    /// Never enrolled.
    None,
    /// Enrolled offline on a developer machine and not yet registered with a
    /// server. Only a local database holds this state.
    Provisional,
    /// Enrolled by a principal with workspace-administration permission.
    Enrolled,
    /// The enrollment was revoked. The row and its history remain; nothing
    /// trusts the accepted source any more.
    Unenrolled,
}

impl EnrollmentState {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Provisional => "provisional",
            Self::Enrolled => "enrolled",
            Self::Unenrolled => "unenrolled",
        }
    }

    /// Parse the stored spelling. An unknown value is an error, not a default:
    /// the table's CHECK constraint admits only these four.
    pub fn parse(raw: &str) -> crate::Result<Self> {
        match raw {
            "none" => Ok(Self::None),
            "provisional" => Ok(Self::Provisional),
            "enrolled" => Ok(Self::Enrolled),
            "unenrolled" => Ok(Self::Unenrolled),
            other => Err(crate::Error::generic(format!(
                "unknown workspace enrollment state {other:?}"
            ))),
        }
    }

    /// Whether the enrollment is in force: its accepted revision carries the
    /// configured trust tier.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Provisional | Self::Enrolled)
    }
}

/// The kind of configuration source an enrollment accepted
/// (`specs/Workspace-Repositories.md` §"Configuration source and precedence").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceKind {
    /// The root checkout's `.agents/workspace.toml`.
    Root,
    /// A file of a dedicated repository at a pinned commit.
    Dedicated,
    /// No workspace file; the DB workspace scope holds the configuration.
    DbOnly,
}

impl SourceKind {
    /// The stored spelling, which is also the `.ah-workspace` `[source] kind`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Dedicated => "dedicated",
            Self::DbOnly => "db-only",
        }
    }

    /// Parse the stored spelling.
    pub fn parse(raw: &str) -> crate::Result<Self> {
        match raw {
            "root" => Ok(Self::Root),
            "dedicated" => Ok(Self::Dedicated),
            "db-only" => Ok(Self::DbOnly),
            other => Err(crate::Error::generic(format!(
                "unknown workspace source kind {other:?}"
            ))),
        }
    }
}

/// The configuration source and revision an enrollment accepted.
///
/// `repository` and `path` name the workspace file (`.` and
/// `.agents/workspace.toml` for the root source); all three of them are `None`
/// for a `db-only` source, and `revision` is `None` when the source had no
/// committed workspace file to accept.
///
/// `materializer` is the id of the project materializer the workspace names
/// (`specs/Workspace-Repositories.md` "Tracked branches"): the registered
/// implementation that plans its membership. `None` is the built-in plain Git
/// materializer, which every enrollment that did not name one used. The server
/// looks the id up in its own registry; it never names an executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedSource {
    pub kind: SourceKind,
    pub repository: Option<String>,
    pub path: Option<String>,
    pub revision: Option<String>,
    pub materializer: Option<String>,
}

/// A workspace's enrollment as recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrollmentRecord {
    pub state: EnrollmentState,
    /// The accepted source. Kept after unenrollment as history.
    pub source: Option<AcceptedSource>,
    pub enrolled_by: Option<String>,
    pub enrolled_at: Option<String>,
    pub unenrolled_by: Option<String>,
    pub unenrolled_at: Option<String>,
}

impl EnrollmentRecord {
    /// The accepted source while the enrollment is in force, `None` otherwise.
    pub fn active_source(&self) -> Option<&AcceptedSource> {
        if self.state.is_active() {
            self.source.as_ref()
        } else {
            None
        }
    }
}

/// One catalog row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogWorkspace {
    /// The internal integer key (`sessions.workspace_id`).
    pub id: i64,
    /// The workspace identity, `ws_<ULID>`.
    pub uid: String,
    pub org_id: String,
    /// The owning team; `None` for an organization-level workspace.
    pub team_id: Option<String>,
    pub name: String,
    pub created_at: String,
    pub enrollment: EnrollmentRecord,
}

/// Why a create or an enrollment did not take place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogConflict {
    /// The owning team already has a different workspace with this name.
    NameTaken,
    /// The identity belongs to a workspace of another team — in this
    /// organization or another one. Registration never merges two teams'
    /// workspaces; the caller enrolls a new identity instead.
    IdBoundElsewhere,
}

/// The result of [`WorkspaceCatalog::create`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateOutcome {
    Created(Box<CatalogWorkspace>),
    Conflict(CatalogConflict),
}

/// The result of [`WorkspaceCatalog::enroll`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnrollOutcome {
    /// The workspace is enrolled. `created` tells whether the enrollment also
    /// registered the identity (a new catalog row) or enrolled an existing one.
    Enrolled {
        workspace: Box<CatalogWorkspace>,
        created: bool,
    },
    Conflict(CatalogConflict),
}

/// The result of [`WorkspaceCatalog::unenroll`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnenrollOutcome {
    /// The enrollment was in force and is now revoked.
    Unenrolled(Box<CatalogWorkspace>),
    /// The workspace exists but was not enrolled; nothing changed.
    NotEnrolled(Box<CatalogWorkspace>),
    NotFound,
}

/// What [`WorkspaceCatalog::enroll`] records.
#[derive(Debug, Clone, Copy)]
pub struct Enrollment<'a> {
    /// The name a newly registered identity gets. An existing workspace keeps
    /// its name: a copy registering is the same workspace, not a rename.
    pub name: &'a str,
    pub source: &'a AcceptedSource,
    /// The enrolling principal.
    pub principal: &'a str,
    /// [`EnrollmentState::Provisional`] for an offline enrollment on a
    /// developer machine, [`EnrollmentState::Enrolled`] otherwise.
    pub state: EnrollmentState,
}

/// The policy through which the hosted product background login
/// (`ah_session_delivery_worker`) reads `workspaces` for the workspace feed's
/// commit sweep ([`WorkspaceCatalog::list_enrolled_with_revision`]): SELECT
/// only, and only rows matching [`HOSTED_WORKSPACE_FEED_SWEEP_POLICY_USING`].
/// `ah-migrate` creates it and the real-hosted boot refuses to start unless
/// it is exactly this.
pub const HOSTED_WORKSPACE_FEED_SWEEP_POLICY: &str = "ah_workspace_feed_sweep";

/// The predicate of [`HOSTED_WORKSPACE_FEED_SWEEP_POLICY`]: enrolled
/// workspaces that accepted a revision, the only ones the sweep plans. Written
/// as PostgreSQL deparses it (`::text` included), so the boot check can compare
/// it with the catalog's form after removing whitespace and parentheses.
pub const HOSTED_WORKSPACE_FEED_SWEEP_POLICY_USING: &str =
    "enrollment_state = 'enrolled'::text AND source_revision IS NOT NULL";

/// The catalog's operations, over a caller-owned connection (see the module
/// documentation).
pub struct WorkspaceCatalog;

const SELECT_COLUMNS: &str = "id, uid, CAST(org_id AS TEXT) AS org_id, team_id, name, \
     CAST(created_at AS TEXT) AS created_at, enrollment_state, source_kind, \
     source_repository, source_path, source_revision, source_materializer, enrolled_by, \
     enrolled_at, unenrolled_by, unenrolled_at";

impl WorkspaceCatalog {
    /// `workspaces.org_id` is UUID in the hosted PostgreSQL schema and TEXT in
    /// SQLite; a text parameter is cast to be assignable and comparable.
    fn org_param(conn: &mut sqlx::AnyConnection) -> &'static str {
        if conn_is_postgres(conn) {
            "CAST(? AS UUID)"
        } else {
            "?"
        }
    }

    fn map_row(row: &sqlx::any::AnyRow) -> crate::Result<CatalogWorkspace> {
        let state = EnrollmentState::parse(&row.try_get::<String, _>("enrollment_state")?)?;
        let kind: Option<String> = row.try_get("source_kind")?;
        let source = match kind {
            Some(kind) => Some(AcceptedSource {
                kind: SourceKind::parse(&kind)?,
                repository: row.try_get("source_repository")?,
                path: row.try_get("source_path")?,
                revision: row.try_get("source_revision")?,
                materializer: row.try_get("source_materializer")?,
            }),
            None => None,
        };
        Ok(CatalogWorkspace {
            id: row.try_get("id")?,
            uid: row.try_get("uid")?,
            org_id: row.try_get("org_id")?,
            team_id: row.try_get("team_id")?,
            name: row.try_get("name")?,
            created_at: row.try_get("created_at")?,
            enrollment: EnrollmentRecord {
                state,
                source,
                enrolled_by: row.try_get("enrolled_by")?,
                enrolled_at: row.try_get("enrolled_at")?,
                unenrolled_by: row.try_get("unenrolled_by")?,
                unenrolled_at: row.try_get("unenrolled_at")?,
            },
        })
    }

    /// The workspace `uid` of organization `org_id`, whatever its team. Team
    /// authorization is the caller's: this answers what exists.
    pub async fn get(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        uid: &str,
    ) -> crate::Result<Option<CatalogWorkspace>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {SELECT_COLUMNS} FROM workspaces \
                 WHERE CAST(org_id AS TEXT) = ? AND uid = ?"
            ),
        );
        let row = sqlx::query(&sql).bind(org_id).bind(uid).fetch_optional(&mut *conn).await?;
        row.as_ref().map(Self::map_row).transpose()
    }

    /// The workspaces team `team_id` owns, or the organization-level ones when
    /// `team_id` is `None`, by name.
    pub async fn list(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        team_id: Option<&str>,
    ) -> crate::Result<Vec<CatalogWorkspace>> {
        let team_predicate = if team_id.is_some() {
            "team_id = ?"
        } else {
            "team_id IS NULL"
        };
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {SELECT_COLUMNS} FROM workspaces \
                 WHERE CAST(org_id AS TEXT) = ? AND {team_predicate} \
                 ORDER BY name, uid"
            ),
        );
        let mut query = sqlx::query(&sql).bind(org_id);
        if let Some(team) = team_id {
            query = query.bind(team);
        }
        let rows = query.fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map_row).collect()
    }

    /// The organizations whose workspaces enrollment is in force, across
    /// organizations: the tenants the practice-owned resource reconciler's
    /// startup and periodic sweeps walk. On a connection that is not signed
    /// for one organization; where forced row-level security hides rows from
    /// it (hosted PostgreSQL's background login), it answers what it may see.
    pub async fn list_active_org_ids(conn: &mut sqlx::AnyConnection) -> crate::Result<Vec<String>> {
        let sql = portable_conn(
            conn,
            "SELECT DISTINCT CAST(org_id AS TEXT) AS org_id FROM workspaces \
             WHERE enrollment_state IN ('provisional', 'enrolled') ORDER BY 1",
        );
        let rows = sqlx::query(&sql).fetch_all(&mut *conn).await?;
        rows.iter()
            .map(|row| row.try_get::<String, _>("org_id").map_err(crate::Error::from))
            .collect()
    }

    /// Every workspace of organization `org_id`, of every team, whose
    /// enrollment is in force (provisional or enrolled), by identity: the
    /// workspaces that may own server-side contributions, which the
    /// practice-owned resource reconciler instantiates parts in
    /// (`specs/Enabled-Practices.md` § "Practice-owned server resources").
    /// Run in the organization's signed tenant transaction.
    pub async fn list_active_in_org(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
    ) -> crate::Result<Vec<CatalogWorkspace>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {SELECT_COLUMNS} FROM workspaces \
                 WHERE CAST(org_id AS TEXT) = ? \
                   AND enrollment_state IN ('provisional', 'enrolled') \
                 ORDER BY uid"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map_row).collect()
    }

    /// Every workspace, of every organization, whose enrollment is in force
    /// (provisional or enrolled) and accepted a source revision, by
    /// organization and identity: what a tenant-global background service
    /// that acts for enrolled workspaces reads (the workspace feed's commit
    /// sweep, `specs/Coordinator-Agent.md` § "What it is fed").
    ///
    /// It crosses organizations, so it runs on a connection that is not
    /// signed for one. On hosted PostgreSQL that is the product background
    /// login, whose SELECT-only [`crate::HOSTED_WORKSPACE_FEED_SWEEP_POLICY`]
    /// admits exactly the enrolled rows that accepted a revision (provisional
    /// enrollments exist only in local databases); every other row stays
    /// invisible to it.
    pub async fn list_enrolled_with_revision(
        conn: &mut sqlx::AnyConnection,
    ) -> crate::Result<Vec<CatalogWorkspace>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {SELECT_COLUMNS} FROM workspaces \
                 WHERE enrollment_state IN ('provisional', 'enrolled') \
                   AND source_revision IS NOT NULL \
                 ORDER BY CAST(org_id AS TEXT), uid"
            ),
        );
        let rows = sqlx::query(&sql).fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map_row).collect()
    }

    /// Insert an identity. `ON CONFLICT DO NOTHING` absorbs a taken name or
    /// identity — including one held in another organization, which forced
    /// row-level security hides from this transaction but the unique index
    /// still sees. Returns whether the row was inserted.
    async fn insert(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        team_id: Option<&str>,
        uid: &str,
        name: &str,
    ) -> crate::Result<bool> {
        let org = Self::org_param(conn);
        let sql = portable_conn(
            conn,
            &format!(
                "INSERT INTO workspaces (org_id, team_id, uid, name) \
                 VALUES ({org}, ?, ?, ?) ON CONFLICT DO NOTHING"
            ),
        );
        let inserted = sqlx::query(&sql)
            .bind(org_id)
            .bind(team_id)
            .bind(uid)
            .bind(name)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        Ok(inserted == 1)
    }

    /// Classify an insert that did not happen.
    async fn conflict(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        team_id: Option<&str>,
        uid: &str,
        name: &str,
    ) -> crate::Result<CatalogConflict> {
        if Self::get(conn, org_id, uid).await?.is_some() {
            return Ok(CatalogConflict::IdBoundElsewhere);
        }
        let team_predicate = if team_id.is_some() {
            "team_id = ?"
        } else {
            "team_id IS NULL"
        };
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT COUNT(*) FROM workspaces \
                 WHERE CAST(org_id AS TEXT) = ? AND {team_predicate} AND name = ?"
            ),
        );
        let mut query = sqlx::query(&sql).bind(org_id);
        if let Some(team) = team_id {
            query = query.bind(team);
        }
        let taken: i64 = query.bind(name).fetch_one(&mut *conn).await?.try_get(0)?;
        // Neither the name nor the identity is visible here, so the identity is
        // held by a workspace this organization cannot see.
        Ok(if taken > 0 {
            CatalogConflict::NameTaken
        } else {
            CatalogConflict::IdBoundElsewhere
        })
    }

    /// Create an unenrolled workspace with identity `uid`, owned by `team_id`
    /// (or by the organization when `None`).
    pub async fn create(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        team_id: Option<&str>,
        uid: &str,
        name: &str,
    ) -> crate::Result<CreateOutcome> {
        if !Self::insert(conn, org_id, team_id, uid, name).await? {
            return Ok(CreateOutcome::Conflict(
                Self::conflict(conn, org_id, team_id, uid, name).await?,
            ));
        }
        let created = Self::get(conn, org_id, uid)
            .await?
            .ok_or_else(|| crate::Error::generic("an inserted workspace is not readable"))?;
        Ok(CreateOutcome::Created(Box::new(created)))
    }

    /// Enroll workspace `uid` for team `team_id` (or the organization when
    /// `None`), registering the identity when the catalog does not have it yet.
    ///
    /// - An identity this team does not have is registered with
    ///   `enrollment.name`: the offline-enrollment case, whose provisional ULID
    ///   is adopted unchanged.
    /// - An identity this team already has is enrolled again, at the given
    ///   source and revision; its name is kept. A copy of the workspace
    ///   registering with the same team is therefore the same workspace.
    /// - An identity another team holds — in this organization or another —
    ///   is refused with [`CatalogConflict::IdBoundElsewhere`]; a name the team
    ///   already uses for another workspace with [`CatalogConflict::NameTaken`].
    pub async fn enroll(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        team_id: Option<&str>,
        uid: &str,
        enrollment: Enrollment<'_>,
    ) -> crate::Result<EnrollOutcome> {
        if !enrollment.state.is_active() {
            return Err(crate::Error::generic(format!(
                "an enrollment cannot record state {:?}",
                enrollment.state.as_str()
            )));
        }
        let created = Self::insert(conn, org_id, team_id, uid, enrollment.name).await?;
        if !created {
            match Self::get(conn, org_id, uid).await? {
                Some(existing) if existing.team_id.as_deref() == team_id => {}
                Some(_) => return Ok(EnrollOutcome::Conflict(CatalogConflict::IdBoundElsewhere)),
                None => {
                    return Ok(EnrollOutcome::Conflict(
                        Self::conflict(conn, org_id, team_id, uid, enrollment.name).await?,
                    ));
                }
            }
        }
        let now = db_now_conn(conn).await?;
        let source = enrollment.source;
        let sql = portable_conn(
            conn,
            "UPDATE workspaces SET enrollment_state = ?, source_kind = ?, \
                 source_repository = ?, source_path = ?, source_revision = ?, \
                 source_materializer = ?, enrolled_by = ?, enrolled_at = ?, unenrolled_by = NULL, unenrolled_at = NULL \
             WHERE CAST(org_id AS TEXT) = ? AND uid = ?",
        );
        sqlx::query(&sql)
            .bind(enrollment.state.as_str())
            .bind(source.kind.as_str())
            .bind(source.repository.as_deref())
            .bind(source.path.as_deref())
            .bind(source.revision.as_deref())
            .bind(source.materializer.as_deref())
            .bind(enrollment.principal)
            .bind(&now)
            .bind(org_id)
            .bind(uid)
            .execute(&mut *conn)
            .await?;
        let workspace = Self::get(conn, org_id, uid)
            .await?
            .ok_or_else(|| crate::Error::generic("an enrolled workspace is not readable"))?;
        Ok(EnrollOutcome::Enrolled {
            workspace: Box::new(workspace),
            created,
        })
    }

    /// Revoke the enrollment of workspace `uid`. The row, its accepted source
    /// (as history) and everything that references it remain.
    pub async fn unenroll(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        uid: &str,
        principal: &str,
    ) -> crate::Result<UnenrollOutcome> {
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "UPDATE workspaces SET enrollment_state = 'unenrolled', \
                 unenrolled_by = ?, unenrolled_at = ? \
             WHERE CAST(org_id AS TEXT) = ? AND uid = ? \
               AND enrollment_state IN ('provisional', 'enrolled')",
        );
        let changed = sqlx::query(&sql)
            .bind(principal)
            .bind(&now)
            .bind(org_id)
            .bind(uid)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        Ok(match Self::get(conn, org_id, uid).await? {
            Some(workspace) if changed == 1 => UnenrollOutcome::Unenrolled(Box::new(workspace)),
            Some(workspace) => UnenrollOutcome::NotEnrolled(Box::new(workspace)),
            None => UnenrollOutcome::NotFound,
        })
    }

    /// Delete workspace `uid` from the catalog and answer the row as it was,
    /// or `None` when organization `org_id` has no such workspace. Team
    /// authorization is the caller's.
    ///
    /// History stays: a task or session that references the workspace keeps
    /// its row. `sessions.workspace_id` is a foreign key into this table, so a
    /// session that references the row by its integer id is first given the
    /// workspace's identity in `workspace_uid` (when it has none yet) and then
    /// released from the integer reference; tasks and the free-form references
    /// carry no foreign key and are not touched. The integer id is never
    /// issued again (`AUTOINCREMENT` on SQLite, a sequence on PostgreSQL), so
    /// nothing that still names it can be attached to another workspace.
    pub async fn delete(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        uid: &str,
    ) -> crate::Result<Option<CatalogWorkspace>> {
        // The write comes first, so a deferred SQLite transaction is a writer
        // from its first statement (see the module documentation).
        let release = portable_conn(
            conn,
            "UPDATE sessions SET workspace_uid = COALESCE(workspace_uid, ?), workspace_id = NULL \
             WHERE workspace_id IN (SELECT id FROM workspaces \
                                     WHERE CAST(org_id AS TEXT) = ? AND uid = ?)",
        );
        sqlx::query(&release)
            .bind(uid)
            .bind(org_id)
            .bind(uid)
            .execute(&mut *conn)
            .await?;
        let Some(existing) = Self::get(conn, org_id, uid).await? else {
            return Ok(None);
        };
        let sql = portable_conn(
            conn,
            "DELETE FROM workspaces WHERE CAST(org_id AS TEXT) = ? AND uid = ?",
        );
        let deleted = sqlx::query(&sql)
            .bind(org_id)
            .bind(uid)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        Ok((deleted == 1).then_some(existing))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    const ORG: &str = "00000000-0000-0000-0000-000000000000";

    fn root_source(revision: &str) -> AcceptedSource {
        AcceptedSource {
            kind: SourceKind::Root,
            repository: Some(".".to_string()),
            path: Some(".agents/workspace.toml".to_string()),
            revision: Some(revision.to_string()),
            materializer: None,
        }
    }

    fn enrollment<'a>(name: &'a str, source: &'a AcceptedSource) -> Enrollment<'a> {
        Enrollment {
            name,
            source,
            principal: "admin",
            state: EnrollmentState::Enrolled,
        }
    }

    /// Names are unique per owning team, not globally; identities are unique
    /// everywhere; an identity held by another team is never re-bound.
    #[tokio::test]
    async fn names_are_unique_per_team_and_identities_never_move_between_teams() {
        let db = Database::open_in_memory().await.expect("db");
        let mut tx = db.begin_tenant_tx(ORG).await.expect("tx");
        let conn = tx.as_mut();

        let a = WorkspaceCatalog::create(conn, ORG, Some("team-a"), "ws_A", "shared")
            .await
            .expect("create a");
        assert!(matches!(a, CreateOutcome::Created(_)), "{a:?}");
        let b = WorkspaceCatalog::create(conn, ORG, Some("team-b"), "ws_B", "shared")
            .await
            .expect("create b");
        assert!(
            matches!(b, CreateOutcome::Created(_)),
            "two teams may share a name: {b:?}"
        );
        let dup = WorkspaceCatalog::create(conn, ORG, Some("team-a"), "ws_C", "shared")
            .await
            .expect("duplicate");
        assert_eq!(dup, CreateOutcome::Conflict(CatalogConflict::NameTaken));

        let source = root_source(&"a".repeat(40));
        let stolen = WorkspaceCatalog::enroll(
            conn,
            ORG,
            Some("team-b"),
            "ws_A",
            enrollment("other", &source),
        )
        .await
        .expect("enroll another team's id");
        assert_eq!(
            stolen,
            EnrollOutcome::Conflict(CatalogConflict::IdBoundElsewhere)
        );

        let listed: Vec<String> = WorkspaceCatalog::list(conn, ORG, Some("team-a"))
            .await
            .expect("list")
            .into_iter()
            .map(|w| w.uid)
            .collect();
        assert_eq!(listed, ["ws_A"]);
    }

    /// The materializer an enrollment names is recorded with the accepted
    /// source, read back, kept by the sweep's listing, and replaced (or
    /// cleared back to the built-in default) by the next enrollment.
    #[tokio::test]
    async fn an_enrollment_records_the_materializer_it_names() {
        let db = Database::open_in_memory().await.expect("db");
        let mut tx = db.begin_tenant_tx(ORG).await.expect("tx");
        let conn = tx.as_mut();
        WorkspaceCatalog::create(conn, ORG, None, "ws_M", "m").await.expect("create");
        let named = AcceptedSource {
            materializer: Some("reprobuild".to_string()),
            ..root_source(&"a".repeat(40))
        };
        WorkspaceCatalog::enroll(conn, ORG, None, "ws_M", enrollment("m", &named))
            .await
            .expect("enroll");
        let read =
            |w: CatalogWorkspace| w.enrollment.active_source().and_then(|s| s.materializer.clone());
        let recorded = WorkspaceCatalog::get(conn, ORG, "ws_M").await.expect("get").expect("row");
        assert_eq!(read(recorded), Some("reprobuild".to_string()));

        let unnamed = root_source(&"b".repeat(40));
        WorkspaceCatalog::enroll(conn, ORG, None, "ws_M", enrollment("m", &unnamed))
            .await
            .expect("enroll again");
        let recorded = WorkspaceCatalog::get(conn, ORG, "ws_M").await.expect("get").expect("row");
        assert_eq!(
            read(recorded),
            None,
            "a later enrollment replaces the named materializer"
        );
    }

    /// The workspace feed sweep's listing crosses organizations and holds
    /// exactly the enrollments in force that accepted a revision: not a
    /// workspace that was never enrolled, an unenrolled one, or one whose
    /// source had no revision to accept.
    #[tokio::test]
    async fn the_sweep_lists_enrolled_workspaces_with_a_revision_in_every_org() {
        const OTHER: &str = "11111111-1111-1111-1111-111111111111";
        let db = Database::open_in_memory().await.expect("db");
        let db_only = AcceptedSource {
            kind: SourceKind::DbOnly,
            repository: None,
            path: None,
            revision: None,
            materializer: None,
        };
        for (org, uid, source) in [
            (ORG, "ws_ENROLLED", Some(root_source("aaaa"))),
            (OTHER, "ws_OTHER_ORG", Some(root_source("bbbb"))),
            (ORG, "ws_NO_REVISION", Some(db_only.clone())),
            (ORG, "ws_UNENROLLED", Some(root_source("cccc"))),
            (ORG, "ws_NEVER", None),
        ] {
            let mut tx = db.begin_tenant_tx(org).await.expect("tx");
            let conn = tx.as_mut();
            WorkspaceCatalog::create(conn, org, None, uid, uid).await.expect("create");
            if let Some(source) = &source {
                WorkspaceCatalog::enroll(conn, org, None, uid, enrollment(uid, source))
                    .await
                    .expect("enroll");
            }
            if uid == "ws_UNENROLLED" {
                WorkspaceCatalog::unenroll(conn, org, uid, "admin").await.expect("unenroll");
            }
            tx.commit().await.expect("commit");
        }
        let mut conn = db.pool().acquire().await.expect("connection");
        let listed: Vec<(String, String, Option<String>)> =
            WorkspaceCatalog::list_enrolled_with_revision(&mut conn)
                .await
                .expect("list")
                .into_iter()
                .map(|w| {
                    let revision = w.enrollment.active_source().and_then(|s| s.revision.clone());
                    (w.org_id, w.uid, revision)
                })
                .collect();
        assert_eq!(
            listed,
            vec![
                (
                    ORG.to_string(),
                    "ws_ENROLLED".to_string(),
                    Some("aaaa".to_string())
                ),
                (
                    OTHER.to_string(),
                    "ws_OTHER_ORG".to_string(),
                    Some("bbbb".to_string())
                ),
            ]
        );
    }

    /// Enrolling registers an unknown identity, re-enrolls a known one without
    /// renaming it, and unenrolling keeps the row and the accepted source.
    #[tokio::test]
    async fn enroll_registers_then_reenrolls_and_unenroll_keeps_history() {
        let db = Database::open_in_memory().await.expect("db");
        let mut tx = db.begin_tenant_tx(ORG).await.expect("tx");
        let conn = tx.as_mut();
        let first = root_source(&"1".repeat(40));
        let second = root_source(&"2".repeat(40));

        let outcome = WorkspaceCatalog::enroll(conn, ORG, None, "ws_X", enrollment("x", &first))
            .await
            .expect("enroll");
        let EnrollOutcome::Enrolled { workspace, created } = outcome else {
            panic!("not enrolled: {outcome:?}");
        };
        assert!(created);
        assert_eq!(workspace.enrollment.active_source(), Some(&first));

        let outcome =
            WorkspaceCatalog::enroll(conn, ORG, None, "ws_X", enrollment("renamed", &second))
                .await
                .expect("re-enroll");
        let EnrollOutcome::Enrolled { workspace, created } = outcome else {
            panic!("not enrolled: {outcome:?}");
        };
        assert!(!created);
        assert_eq!(workspace.name, "x", "a re-enrollment keeps the name");
        assert_eq!(workspace.enrollment.active_source(), Some(&second));

        let outcome =
            WorkspaceCatalog::unenroll(conn, ORG, "ws_X", "admin").await.expect("unenroll");
        let UnenrollOutcome::Unenrolled(workspace) = outcome else {
            panic!("not unenrolled: {outcome:?}");
        };
        assert_eq!(workspace.enrollment.state, EnrollmentState::Unenrolled);
        assert_eq!(workspace.enrollment.active_source(), None);
        assert_eq!(workspace.enrollment.source, Some(second), "history is kept");
        assert_eq!(workspace.enrollment.unenrolled_by.as_deref(), Some("admin"));

        let again = WorkspaceCatalog::unenroll(conn, ORG, "ws_X", "admin").await.expect("again");
        assert!(
            matches!(again, UnenrollOutcome::NotEnrolled(_)),
            "{again:?}"
        );
        let missing =
            WorkspaceCatalog::unenroll(conn, ORG, "ws_none", "admin").await.expect("none");
        assert_eq!(missing, UnenrollOutcome::NotFound);
    }

    /// Deleting a workspace removes its row, keeps the session that referenced
    /// it (now by identity), and never lets its integer id be issued again —
    /// not even when it was the largest one.
    #[tokio::test]
    async fn delete_keeps_history_and_never_reissues_the_id() {
        let db = Database::open_in_memory().await.expect("db");
        let mut tx = db.begin_tenant_tx(ORG).await.expect("tx");
        let conn = tx.as_mut();

        let CreateOutcome::Created(kept) =
            WorkspaceCatalog::create(conn, ORG, None, "ws_KEPT", "kept")
                .await
                .expect("create")
        else {
            panic!("kept not created");
        };
        let CreateOutcome::Created(doomed) =
            WorkspaceCatalog::create(conn, ORG, None, "ws_DOOMED", "doomed")
                .await
                .expect("create")
        else {
            panic!("doomed not created");
        };
        assert!(
            doomed.id > kept.id,
            "vacuity: the deleted row holds the largest id"
        );
        sqlx::query(
            "INSERT INTO sessions (id, status, started_at, workspace_id) \
             VALUES ('s-doomed', 'completed', 'now', ?), ('s-kept', 'completed', 'now', ?)",
        )
        .bind(doomed.id)
        .bind(kept.id)
        .execute(&mut *conn)
        .await
        .expect("sessions referencing both workspaces");

        let deleted = WorkspaceCatalog::delete(conn, ORG, "ws_DOOMED")
            .await
            .expect("delete")
            .expect("found");
        assert_eq!(deleted.uid, "ws_DOOMED");
        assert_eq!(
            WorkspaceCatalog::get(conn, ORG, "ws_DOOMED").await.expect("get"),
            None
        );
        assert_eq!(
            WorkspaceCatalog::delete(conn, ORG, "ws_DOOMED").await.expect("again"),
            None,
            "a second delete finds nothing"
        );

        let sessions: Vec<(String, Option<i64>, Option<String>)> =
            sqlx::query_as("SELECT id, workspace_id, workspace_uid FROM sessions ORDER BY id")
                .fetch_all(&mut *conn)
                .await
                .expect("sessions");
        assert_eq!(
            sessions,
            vec![
                ("s-doomed".to_string(), None, Some("ws_DOOMED".to_string())),
                ("s-kept".to_string(), Some(kept.id), None),
            ],
            "the deleted workspace's session remains and names it by identity; the other is \
             untouched"
        );

        let CreateOutcome::Created(next) =
            WorkspaceCatalog::create(conn, ORG, None, "ws_NEXT", "next")
                .await
                .expect("create")
        else {
            panic!("next not created");
        };
        assert!(
            next.id > doomed.id,
            "the deleted id {} must not be issued again (got {})",
            doomed.id,
            next.id
        );
    }
}
