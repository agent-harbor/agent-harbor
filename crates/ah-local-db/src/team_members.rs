// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! First-class TEAM membership store + team roles — Org-Team OT3.
//!
//! # One of THREE unrelated "team" concepts — do not confuse them
//!
//! Agent Harbor carries three things that say "team"; this module is (c):
//!
//! 1. **The platform "team" handlers** (`platform/.../team_handlers.rs`,
//!    `platform/src/team/*`) are historically named but actually manage
//!    **organization members** (`org_members`, routes `/api/v1/orgs/:org_id/members`).
//!    They are the ORG-member manager, NOT a real team.
//! 2. **`vault_team_members`** ([`crate::team_membership`]) is a credential-vault
//!    key directory: a published-public-key list keyed by a **free-form** logical
//!    `team_id` string (its tests insert the literal `"team"`). It distributes
//!    crypto material; it is not the org-ownership team.
//! 3. **This module** is the real, first-class team-membership relation over the
//!    OT1 `team_members` table `(id, team_id → teams(id), org_id denormalized,
//!    user_id → users(id), role, status, …)` — a global user's membership in a
//!    first-class [`crate::TeamId`] team that OWNS workspaces / sessions within an
//!    org. It is modeled on the platform `org_members` store
//!    (`platform/.../middleware.rs` + `team_handlers.rs`).
//!
//! # Team roles are resolved INDEPENDENTLY of org roles
//!
//! A team role (`team_admin | member | viewer`) is resolved purely from the
//! `team_members` row — never derived from, and never gated by, the user's org
//! role. A user may be `team_admin` of one team and `viewer` of another (in the
//! same or a different org) regardless of their org membership role. The
//! [`team_role_grants`] matrix is the team twin of the org
//! `role_grants` permission matrix in `platform/.../middleware.rs` (team_admin ⊃
//! member ⊃ viewer).
//!
//! # A user is global across orgs and teams
//!
//! Because `team_members` carries the denormalized owning `org_id`, one user may
//! hold active memberships in multiple teams across multiple orgs. Membership
//! reads are pinned to the writer pool ([`crate::connection::RoutedReads`]
//! `Strong`) because membership is an authorization input — a replica's lag could
//! otherwise admit a just-revoked member.
//!
//! # Writing inside the caller's (signed) transaction
//!
//! In the hosted plane `team_members` is FORCE ROW LEVEL SECURITY on `org_id`
//! and requests are served by a non-owner role, so a write on a bare pool
//! connection carries no org context: an INSERT fails the policy's WITH CHECK
//! and an UPDATE matches no row. The mutations therefore also exist as
//! connection-scoped associated functions ([`TeamMemberStore::add_member_on`],
//! [`TeamMemberStore::change_role_on`], [`TeamMemberStore::remove_member_on`])
//! that run on a caller-owned connection — in the hosted plane, the caller's
//! transaction that pinned the signed org context (the platform's
//! `security::begin_org_tx`, or [`crate::Database::begin_tenant_tx`]) — so the
//! caller's authorization guard, these writes and its read-back are ONE
//! org-scoped transaction. The pool methods delegate to them on a connection
//! of their own, so both entry points run the same SQL.
//!
//! The functions issue exactly one statement each (plus the database clock read
//! in `add_member_on`), so they impose no statement order on the caller; a
//! caller that also reads inside the transaction on SQLite is responsible for
//! making a write its first statement (a deferred SQLite transaction that reads
//! first cannot later be promoted to a writer after a concurrent commit).

use sqlx::{AnyPool, Row};

use crate::db_time::{conn_is_postgres, db_now_conn};
use crate::dialect::{portable, portable_conn};

/// Errors specific to the team-member store.
#[derive(Debug, thiserror::Error)]
pub enum TeamMemberError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

/// Result alias for the team-member store.
pub type TeamMemberResult<T> = std::result::Result<T, TeamMemberError>;

/// A team role. Resolved independently of any org role (see the module docs).
///
/// The ordering `team_admin ⊃ member ⊃ viewer` is a strict privilege
/// containment expressed by [`team_role_grants`], NOT a numeric level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamRole {
    /// Full authority over the team: manage members/roles, resources, and
    /// destructive team-admin operations.
    TeamAdmin,
    /// An ordinary team member: view the team and manage its resources.
    Member,
    /// Read-only visibility into the team's resources.
    Viewer,
}

impl TeamRole {
    /// The canonical wire/DB string for the role.
    pub fn as_str(&self) -> &'static str {
        match self {
            TeamRole::TeamAdmin => "team_admin",
            TeamRole::Member => "member",
            TeamRole::Viewer => "viewer",
        }
    }

    /// Parse a DB/wire role string. Unknown strings yield `None` (fail-closed —
    /// an unrecognized role grants nothing rather than defaulting to a member).
    pub fn parse(s: &str) -> Option<TeamRole> {
        match s {
            "team_admin" => Some(TeamRole::TeamAdmin),
            "member" => Some(TeamRole::Member),
            "viewer" => Some(TeamRole::Viewer),
            _ => None,
        }
    }
}

/// Named permissions checked against a team role — the team twin of the org
/// [`Permission`](../../ah_platform_api/middleware/enum.Permission.html) matrix.
/// Endpoints check a named permission, not a role string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamPermission {
    /// Read the team and its resources (any member).
    ViewTeam,
    /// Create / move / delete the team's owned resources (workspaces, sessions).
    ManageTeamResources,
    /// Invite / remove members, change team roles.
    ManageTeamMembers,
    /// Destructive team-level operations (delete/rename the team).
    AdminTeam,
    /// Administer the team's workspaces: enroll one (which makes its accepted
    /// configuration revision trusted and lets it install server-side
    /// contributions) and revoke that enrollment
    /// (`specs/Workspace-Repositories.md` §"Identity"). Creating, listing and
    /// reading a workspace need only [`Self::ManageTeamResources`] /
    /// [`Self::ViewTeam`].
    AdministerWorkspaces,
}

/// Does team `role` grant `perm`? The single team permission matrix — the team
/// twin of the org `role_grants` in `platform/.../middleware.rs`, with
/// `team_admin ⊃ member ⊃ viewer`. Team-role resolution is INDEPENDENT of the
/// org role: this function is given a team role only.
pub fn team_role_grants(role: &str, perm: TeamPermission) -> bool {
    use TeamPermission::*;
    match role {
        // team_admin has every team permission (the strict superset).
        "team_admin" => true,
        // member: read the team + manage its resources, but not membership,
        // admin or workspace administration.
        "member" => matches!(perm, ViewTeam | ManageTeamResources),
        // viewer: read-only.
        "viewer" => matches!(perm, ViewTeam),
        // Unknown role ⇒ nothing (fail-closed).
        _ => false,
    }
}

/// One team-membership row (team + owning org + team role).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamMemberRow {
    pub team_id: String,
    pub org_id: String,
    pub user_id: String,
    pub role: String,
}

/// Live first-class team-membership authority over the OT1 `team_members` table.
///
/// Distinct from the crypto [`crate::team_membership::TeamMembershipStore`] (which
/// is over `vault_team_members`). This store is the team twin of the platform
/// `org_members` manager.
pub struct TeamMemberStore<'a> {
    pool: &'a AnyPool,
}

// Membership is an authorization input, so reads MUST be strong/primary — a
// replica's lag could otherwise admit a just-revoked member. `Database::store_pool`
// pins this store to the writer pool (mirrors the vault membership store).
impl crate::connection::RoutedReads for TeamMemberStore<'_> {
    const READ_CONSISTENCY: crate::connection::ReadConsistency =
        crate::connection::ReadConsistency::Strong;
}

impl<'a> TeamMemberStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// The LIVE team role of `user_id` in `team_id`, or `None` if the user is not
    /// an active member of an active team. A live DB read (never a cached claim):
    /// a just-revoked membership is excluded immediately.
    ///
    /// UUID-safe: `team_members.team_id` and `teams.id` are UUID in the hosted
    /// Postgres schema and TEXT in SQLite, so both sides are compared as text
    /// (`CAST(... AS TEXT)`) — the same portability convention the org
    /// `membership_role` / `team_handlers` queries use.
    pub async fn member_role(
        &self,
        team_id: &str,
        user_id: &str,
    ) -> TeamMemberResult<Option<TeamRole>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT tm.role AS role
              FROM team_members tm
              JOIN teams t ON CAST(t.id AS TEXT) = CAST(tm.team_id AS TEXT)
             WHERE CAST(tm.team_id AS TEXT) = ?
               AND tm.user_id = ?
               AND tm.status = 'active'
               AND t.status = 'active'
            "#,
        )
        .await?;
        let row = sqlx::query(&sql).bind(team_id).bind(user_id).fetch_optional(self.pool).await?;
        Ok(row.and_then(|r| TeamRole::parse(&r.get::<String, _>("role"))))
    }

    /// `true` iff `user_id` is currently an active member of `team_id`
    /// (regardless of role). A live read.
    pub async fn is_member(&self, team_id: &str, user_id: &str) -> TeamMemberResult<bool> {
        Ok(self.member_role(team_id, user_id).await?.is_some())
    }

    /// Resolve whether `user_id` holds `perm` in `team_id`, resolving the team
    /// role from `team_members` (INDEPENDENTLY of any org role) and applying the
    /// [`team_role_grants`] matrix. A non-member grants nothing.
    pub async fn resolve_permission(
        &self,
        team_id: &str,
        user_id: &str,
        perm: TeamPermission,
    ) -> TeamMemberResult<bool> {
        match self.member_role(team_id, user_id).await? {
            Some(role) => Ok(team_role_grants(role.as_str(), perm)),
            None => Ok(false),
        }
    }

    /// All LIVE team memberships for `user_id` across ALL their teams and orgs
    /// (a global user). Only active memberships in active teams are returned.
    pub async fn memberships_for_user(
        &self,
        user_id: &str,
    ) -> TeamMemberResult<Vec<TeamMemberRow>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT CAST(tm.team_id AS TEXT) AS team_id,
                   CAST(tm.org_id AS TEXT)  AS org_id,
                   tm.user_id               AS user_id,
                   tm.role                  AS role
              FROM team_members tm
              JOIN teams t ON CAST(t.id AS TEXT) = CAST(tm.team_id AS TEXT)
             WHERE tm.user_id = ?
               AND tm.status = 'active'
               AND t.status = 'active'
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql).bind(user_id).fetch_all(self.pool).await?;
        Ok(rows
            .into_iter()
            .map(|r| TeamMemberRow {
                team_id: r.get::<String, _>("team_id"),
                org_id: r.get::<String, _>("org_id"),
                user_id: r.get::<String, _>("user_id"),
                role: r.get::<String, _>("role"),
            })
            .collect())
    }

    /// The active members of `team_id` (any role).
    pub async fn list_members(&self, team_id: &str) -> TeamMemberResult<Vec<TeamMemberRow>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT CAST(tm.team_id AS TEXT) AS team_id,
                   CAST(tm.org_id AS TEXT)  AS org_id,
                   tm.user_id               AS user_id,
                   tm.role                  AS role
              FROM team_members tm
             WHERE CAST(tm.team_id AS TEXT) = ?
               AND tm.status = 'active'
             ORDER BY tm.joined_at ASC, tm.user_id ASC
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql).bind(team_id).fetch_all(self.pool).await?;
        Ok(rows
            .into_iter()
            .map(|r| TeamMemberRow {
                team_id: r.get::<String, _>("team_id"),
                org_id: r.get::<String, _>("org_id"),
                user_id: r.get::<String, _>("user_id"),
                role: r.get::<String, _>("role"),
            })
            .collect())
    }

    /// Add (or reactivate) an active membership of `user_id` in `team_id` with
    /// `role`, in the team's owning `org_id`. Mirrors the org `org_members`
    /// invite: the partial-unique `(team_id, user_id) WHERE status='active'`
    /// index keeps at most one live row; a prior `removed` row is reactivated.
    ///
    /// The caller is responsible for supplying the correct owning `org_id`
    /// (== `teams.org_id`); it is denormalized so membership inherits the org RLS
    /// policy and can be filtered per-org without a join.
    ///
    /// Runs on a pooled connection with no org context; see
    /// [`Self::add_member_on`] for the transaction-scoped form.
    pub async fn add_member(
        &self,
        id: &str,
        team_id: &str,
        org_id: &str,
        user_id: &str,
        role: TeamRole,
        invited_by: Option<&str>,
    ) -> TeamMemberResult<()> {
        let mut conn = self.pool.acquire().await?;
        Self::add_member_on(&mut conn, id, team_id, org_id, user_id, role, invited_by).await
    }

    /// [`Self::add_member`] on a caller-owned connection, normally the caller's
    /// signed org transaction (see the module docs). The live membership row is
    /// inserted, or an existing live row takes the new role; either way it is
    /// visible to the caller's next read on `conn`.
    ///
    /// `team_members.org_id` is UUID in the hosted PostgreSQL schema and TEXT in
    /// SQLite, so the org bind is cast on PostgreSQL (a text parameter is not
    /// assignable to a UUID column).
    pub async fn add_member_on(
        conn: &mut sqlx::AnyConnection,
        id: &str,
        team_id: &str,
        org_id: &str,
        user_id: &str,
        role: TeamRole,
        invited_by: Option<&str>,
    ) -> TeamMemberResult<()> {
        let now = db_now_conn(conn).await?;
        let org_bind = if conn_is_postgres(conn) {
            "CAST(? AS UUID)"
        } else {
            "?"
        };
        // Upsert on the live-membership key. On conflict, reactivate + set the new
        // role rather than inserting a duplicate live row.
        let sql = portable_conn(
            conn,
            &format!(
                r#"
            INSERT INTO team_members (id, team_id, org_id, user_id, role, status, invited_by, joined_at)
            VALUES (?, ?, {org_bind}, ?, ?, 'active', ?, ?)
            ON CONFLICT(team_id, user_id) WHERE status = 'active'
            DO UPDATE SET role = excluded.role, org_id = excluded.org_id
            "#
            ),
        );
        sqlx::query(&sql)
            .bind(id)
            .bind(team_id)
            .bind(org_id)
            .bind(user_id)
            .bind(role.as_str())
            .bind(invited_by)
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Change an active member's team role. No-op if the user is not an active
    /// member. Team-role change is independent of org roles.
    ///
    /// Runs on a pooled connection with no org context; see
    /// [`Self::change_role_on`] for the transaction-scoped form, which also
    /// reports whether a member was changed.
    pub async fn change_role(
        &self,
        team_id: &str,
        user_id: &str,
        role: TeamRole,
    ) -> TeamMemberResult<()> {
        let mut conn = self.pool.acquire().await?;
        Self::change_role_on(&mut conn, team_id, user_id, role).await?;
        Ok(())
    }

    /// [`Self::change_role`] on a caller-owned connection, normally the caller's
    /// signed org transaction (see the module docs). Returns `true` when an
    /// active membership took the role and `false` when `user_id` holds no
    /// active membership in `team_id` visible on `conn` — including, in the
    /// hosted plane, one that belongs to another org — so a caller can report
    /// a real "not a member" outcome instead of a silent success.
    pub async fn change_role_on(
        conn: &mut sqlx::AnyConnection,
        team_id: &str,
        user_id: &str,
        role: TeamRole,
    ) -> TeamMemberResult<bool> {
        let sql = portable_conn(
            conn,
            r#"
            UPDATE team_members SET role = ?
             WHERE CAST(team_id AS TEXT) = ? AND user_id = ? AND status = 'active'
            "#,
        );
        let affected = sqlx::query(&sql)
            .bind(role.as_str())
            .bind(team_id)
            .bind(user_id)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// Soft-remove `user_id` from `team_id` (status → 'removed'). The historical
    /// row is retained (audit + re-add), mirroring the org `remove_member`
    /// soft-delete. The removal is reflected immediately on the next live read.
    ///
    /// Runs on a pooled connection with no org context; see
    /// [`Self::remove_member_on`] for the transaction-scoped form, which also
    /// reports whether a member was removed.
    pub async fn remove_member(&self, team_id: &str, user_id: &str) -> TeamMemberResult<()> {
        let mut conn = self.pool.acquire().await?;
        Self::remove_member_on(&mut conn, team_id, user_id).await?;
        Ok(())
    }

    /// [`Self::remove_member`] on a caller-owned connection, normally the
    /// caller's signed org transaction (see the module docs). Returns `true`
    /// when an active membership was removed and `false` when there was none
    /// visible on `conn` to remove.
    pub async fn remove_member_on(
        conn: &mut sqlx::AnyConnection,
        team_id: &str,
        user_id: &str,
    ) -> TeamMemberResult<bool> {
        let sql = portable_conn(
            conn,
            r#"
            UPDATE team_members SET status = 'removed'
             WHERE CAST(team_id AS TEXT) = ? AND user_id = ? AND status = 'active'
            "#,
        );
        let affected = sqlx::query(&sql)
            .bind(team_id)
            .bind(user_id)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;

    async fn seed_org(pool: &AnyPool, id: &str, slug: &str) {
        sqlx::query("INSERT INTO orgs (id, name, slug, status) VALUES (?, ?, ?, 'active')")
            .bind(id)
            .bind(slug)
            .bind(slug)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn seed_user(pool: &AnyPool, id: &str) {
        sqlx::query("INSERT INTO users (id, email) VALUES (?, ?)")
            .bind(id)
            .bind(format!("{id}@example.test"))
            .execute(pool)
            .await
            .unwrap();
    }

    async fn seed_team(pool: &AnyPool, id: &str, org_id: &str, slug: &str) {
        sqlx::query(
            "INSERT INTO teams (id, org_id, name, slug, status) VALUES (?, ?, ?, ?, 'active')",
        )
        .bind(id)
        .bind(org_id)
        .bind(slug)
        .bind(slug)
        .execute(pool)
        .await
        .unwrap();
    }

    #[test]
    fn team_matrix_is_strict_containment() {
        use TeamPermission::*;
        // team_admin ⊃ member ⊃ viewer.
        for perm in [
            ViewTeam,
            ManageTeamResources,
            ManageTeamMembers,
            AdminTeam,
            AdministerWorkspaces,
        ] {
            assert!(team_role_grants("team_admin", perm));
        }
        assert!(team_role_grants("member", ViewTeam));
        assert!(team_role_grants("member", ManageTeamResources));
        assert!(!team_role_grants("member", ManageTeamMembers));
        assert!(!team_role_grants("member", AdminTeam));
        // Enrolling a workspace trusts its configuration: administrators only.
        assert!(!team_role_grants("member", AdministerWorkspaces));
        assert!(team_role_grants("viewer", ViewTeam));
        assert!(!team_role_grants("viewer", ManageTeamResources));
        assert!(!team_role_grants("viewer", AdministerWorkspaces));
        // Unknown role grants nothing.
        assert!(!team_role_grants("owner", ViewTeam));
    }

    #[tokio::test]
    async fn add_resolve_change_remove_roundtrip() {
        let db = Database::open_in_memory().await.unwrap();
        let pool = db.pool();
        seed_org(pool, "org-1", "org-1").await;
        seed_user(pool, "u1").await;
        seed_team(pool, "team-1", "org-1", "t1").await;
        let store = TeamMemberStore::new(pool);

        // Not a member yet.
        assert!(!store.is_member("team-1", "u1").await.unwrap());
        assert!(
            !store
                .resolve_permission("team-1", "u1", TeamPermission::ViewTeam)
                .await
                .unwrap()
        );

        // Add as viewer.
        store
            .add_member("mem-1", "team-1", "org-1", "u1", TeamRole::Viewer, None)
            .await
            .unwrap();
        assert_eq!(
            store.member_role("team-1", "u1").await.unwrap(),
            Some(TeamRole::Viewer)
        );
        assert!(
            store
                .resolve_permission("team-1", "u1", TeamPermission::ViewTeam)
                .await
                .unwrap()
        );
        assert!(
            !store
                .resolve_permission("team-1", "u1", TeamPermission::ManageTeamResources)
                .await
                .unwrap()
        );

        // Promote to team_admin (reuses the live row via the upsert key).
        store
            .add_member("mem-1b", "team-1", "org-1", "u1", TeamRole::TeamAdmin, None)
            .await
            .unwrap();
        assert_eq!(
            store.member_role("team-1", "u1").await.unwrap(),
            Some(TeamRole::TeamAdmin)
        );
        assert!(
            store
                .resolve_permission("team-1", "u1", TeamPermission::ManageTeamMembers)
                .await
                .unwrap()
        );

        // Demote via change_role.
        store.change_role("team-1", "u1", TeamRole::Member).await.unwrap();
        assert_eq!(
            store.member_role("team-1", "u1").await.unwrap(),
            Some(TeamRole::Member)
        );

        // Remove — reflected immediately.
        store.remove_member("team-1", "u1").await.unwrap();
        assert!(!store.is_member("team-1", "u1").await.unwrap());
    }

    /// The connection-scoped mutations share the caller's transaction: their
    /// effects are visible on that connection before commit, vanish with a
    /// rollback, and report whether a membership was actually changed.
    #[tokio::test]
    async fn connection_scoped_mutations_report_outcomes_and_share_the_transaction() {
        let db = Database::open_in_memory().await.unwrap();
        let pool = db.pool();
        seed_org(pool, "org-1", "org-1").await;
        seed_user(pool, "u1").await;
        seed_user(pool, "u2").await;
        seed_team(pool, "team-1", "org-1", "t1").await;
        let store = TeamMemberStore::new(pool);

        // A rolled-back add leaves nothing behind.
        let mut tx = pool.begin().await.unwrap();
        TeamMemberStore::add_member_on(
            &mut tx,
            "mem-rb",
            "team-1",
            "org-1",
            "u1",
            TeamRole::Member,
            None,
        )
        .await
        .unwrap();
        let in_tx: Option<String> = sqlx::query_scalar(
            "SELECT role FROM team_members WHERE team_id = 'team-1' AND user_id = 'u1' \
             AND status = 'active'",
        )
        .fetch_optional(&mut *tx)
        .await
        .unwrap();
        assert_eq!(in_tx.as_deref(), Some("member"), "visible inside the tx");
        tx.rollback().await.unwrap();
        assert!(!store.is_member("team-1", "u1").await.unwrap());

        // Change / remove report whether an active membership was touched.
        let mut tx = pool.begin().await.unwrap();
        assert!(
            !TeamMemberStore::change_role_on(&mut tx, "team-1", "u1", TeamRole::Viewer)
                .await
                .unwrap(),
            "no member to change"
        );
        assert!(
            !TeamMemberStore::remove_member_on(&mut tx, "team-1", "u1").await.unwrap(),
            "no member to remove"
        );
        TeamMemberStore::add_member_on(
            &mut tx,
            "mem-1",
            "team-1",
            "org-1",
            "u1",
            TeamRole::Member,
            Some("u2"),
        )
        .await
        .unwrap();
        assert!(
            TeamMemberStore::change_role_on(&mut tx, "team-1", "u1", TeamRole::TeamAdmin)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
        assert_eq!(
            store.member_role("team-1", "u1").await.unwrap(),
            Some(TeamRole::TeamAdmin)
        );

        let mut tx = pool.begin().await.unwrap();
        assert!(TeamMemberStore::remove_member_on(&mut tx, "team-1", "u1").await.unwrap());
        assert!(
            !TeamMemberStore::remove_member_on(&mut tx, "team-1", "u1").await.unwrap(),
            "a second removal finds no active membership"
        );
        tx.commit().await.unwrap();
        assert!(!store.is_member("team-1", "u1").await.unwrap());
    }
}
