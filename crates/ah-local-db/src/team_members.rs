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

use sqlx::{AnyPool, Row};

use crate::db_time::db_now;
use crate::dialect::portable;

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
        // member: read the team + manage its resources, but not membership/admin.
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
    pub async fn add_member(
        &self,
        id: &str,
        team_id: &str,
        org_id: &str,
        user_id: &str,
        role: TeamRole,
        invited_by: Option<&str>,
    ) -> TeamMemberResult<()> {
        let now = db_now(self.pool).await?;
        // Upsert on the live-membership key. On conflict, reactivate + set the new
        // role rather than inserting a duplicate live row.
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO team_members (id, team_id, org_id, user_id, role, status, invited_by, joined_at)
            VALUES (?, ?, ?, ?, ?, 'active', ?, ?)
            ON CONFLICT(team_id, user_id) WHERE status = 'active'
            DO UPDATE SET role = excluded.role, org_id = excluded.org_id
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(id)
            .bind(team_id)
            .bind(org_id)
            .bind(user_id)
            .bind(role.as_str())
            .bind(invited_by)
            .bind(&now)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Change an active member's team role. No-op if the user is not an active
    /// member. Team-role change is independent of org roles.
    pub async fn change_role(
        &self,
        team_id: &str,
        user_id: &str,
        role: TeamRole,
    ) -> TeamMemberResult<()> {
        let sql = portable(
            self.pool,
            r#"
            UPDATE team_members SET role = ?
             WHERE CAST(team_id AS TEXT) = ? AND user_id = ? AND status = 'active'
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(role.as_str())
            .bind(team_id)
            .bind(user_id)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Soft-remove `user_id` from `team_id` (status → 'removed'). The historical
    /// row is retained (audit + re-add), mirroring the org `remove_member`
    /// soft-delete. The removal is reflected immediately on the next live read.
    pub async fn remove_member(&self, team_id: &str, user_id: &str) -> TeamMemberResult<()> {
        let sql = portable(
            self.pool,
            r#"
            UPDATE team_members SET status = 'removed'
             WHERE CAST(team_id AS TEXT) = ? AND user_id = ? AND status = 'active'
            "#,
        )
        .await?;
        sqlx::query(&sql).bind(team_id).bind(user_id).execute(self.pool).await?;
        Ok(())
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
        for perm in [ViewTeam, ManageTeamResources, ManageTeamMembers, AdminTeam] {
            assert!(team_role_grants("team_admin", perm));
        }
        assert!(team_role_grants("member", ViewTeam));
        assert!(team_role_grants("member", ManageTeamResources));
        assert!(!team_role_grants("member", ManageTeamMembers));
        assert!(!team_role_grants("member", AdminTeam));
        assert!(team_role_grants("viewer", ViewTeam));
        assert!(!team_role_grants("viewer", ManageTeamResources));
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
}
