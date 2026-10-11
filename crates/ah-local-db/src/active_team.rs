// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Active-team resolution + live-membership re-verification — Org-Team OT2.
//!
//! A team is an intra-org access refinement, never an isolation boundary (the
//! org, carried by [`crate::TenantContext`], stays the RLS key). This module is
//! the single source of truth for turning a *hint* (a UI `acting_team_id` from
//! `auth_sessions`, or a signed `active_team_id` JWT/SDK claim) into the actual
//! [`crate::TeamId`] a request scopes to.
//!
//! # Security: a signed team claim is NEVER trusted on its own
//!
//! The resolution deliberately mirrors the org `user_memberships` /
//! `acting_org_id` machinery (`platform/crates/ah-platform-api/src/middleware.rs`):
//! a hint (whatever its source, including a cryptographically-signed claim) is
//! honored ONLY when it is re-checked against a **live** `team_members` row that
//! is `status='active'`, in an `active` team, **within the resolved org**. A
//! forged, stale, or cross-org hint therefore never scopes the request — it is
//! dropped and resolution falls back to the user's first active team in the org,
//! or `None` (org-level) when the user has no team there. This is fail-closed:
//! an unresolvable/cross-org hint yields org-level access, never an error and
//! never a cross-org scope.
//!
//! # Dialect
//!
//! On PostgreSQL the membership read goes through the `user_team_memberships`
//! `SECURITY DEFINER` function (the team twin of `user_memberships`) so it keeps
//! working once the serving pool runs as the non-superuser request role under
//! forced RLS — a plain `SELECT FROM team_members` at resolution time (before an
//! org GUC is set) would fail-closed to zero rows. On SQLite (no RLS / no
//! function) the direct `team_members`-join is used. Both apply identical
//! `status='active'` / active-team / owning-org semantics.

use sqlx::{AnyPool, Row};

use crate::db_time::conn_is_postgres;
use crate::tenant::TeamId;

/// One active team membership row for a user (team + owning org + team role).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamMembershipRow {
    pub team_id: String,
    pub org_id: String,
    pub role: String,
}

/// Read the user's LIVE active team memberships (across all their orgs). The
/// answer reflects `team_members` at call time, so a just-revoked membership is
/// excluded immediately.
async fn user_team_memberships(
    pool: &AnyPool,
    user_id: &str,
) -> Result<Vec<TeamMembershipRow>, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    user_team_memberships_on(&mut conn, user_id).await
}

/// [`user_team_memberships`] on a caller-owned connection (for example a
/// handler's signed org transaction), so the membership guard and the write it
/// authorizes run in one transaction.
async fn user_team_memberships_on(
    conn: &mut sqlx::AnyConnection,
    user_id: &str,
) -> Result<Vec<TeamMembershipRow>, sqlx::Error> {
    let rows = if conn_is_postgres(conn) {
        // PostgreSQL: go through the SECURITY DEFINER function (team twin of
        // `user_memberships`) so the read survives forced RLS whatever org
        // context the connection carries. It returns only this user's active
        // memberships in active teams.
        sqlx::query("SELECT team_id, org_id, role FROM user_team_memberships($1)")
            .bind(user_id)
            .fetch_all(&mut *conn)
            .await?
    } else {
        // SQLite: direct join, applying the same active-membership / active-team
        // filter the function encodes. UUID-safe text casts mirror the org SQL.
        sqlx::query(
            "SELECT tm.team_id AS team_id, CAST(tm.org_id AS TEXT) AS org_id, tm.role AS role
               FROM team_members tm
               JOIN teams t ON t.id = tm.team_id
              WHERE tm.user_id = $1
                AND tm.status = 'active'
                AND t.status = 'active'",
        )
        .bind(user_id)
        .fetch_all(&mut *conn)
        .await?
    };

    Ok(rows
        .into_iter()
        .map(|r| TeamMembershipRow {
            team_id: r.get::<String, _>("team_id"),
            org_id: r.get::<String, _>("org_id"),
            role: r.get::<String, _>("role"),
        })
        .collect())
}

/// `true` iff `user_id` currently has an active membership in `team_id` **within
/// `org_id`**. A live DB read — the authorization input the middleware and owner
/// routing re-check before trusting any signed team claim.
///
/// The `org_id` scoping is what makes a cross-org team hint impossible to honor:
/// a team that belongs to another org is never returned for the resolved org.
pub async fn verify_team_membership(
    pool: &AnyPool,
    org_id: &str,
    team_id: &str,
    user_id: &str,
) -> Result<bool, sqlx::Error> {
    Ok(user_team_memberships(pool, user_id)
        .await?
        .into_iter()
        .any(|m| m.team_id == team_id && m.org_id == org_id))
}

/// [`verify_team_membership`] on a caller-owned connection, normally the
/// caller's signed org transaction ([`crate::Database::begin_tenant_tx`]), so a
/// handler's membership guard and the write it authorizes are one
/// transaction. Same live, org-scoped answer: a team of another org is never
/// a membership in `org_id`.
pub async fn verify_team_membership_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    team_id: &str,
    user_id: &str,
) -> Result<bool, sqlx::Error> {
    Ok(user_team_memberships_on(conn, user_id)
        .await?
        .into_iter()
        .any(|m| m.team_id == team_id && m.org_id == org_id))
}

/// The live team role of `user_id` in `team_id` **within `org_id`**, on a
/// caller-owned connection (normally the handler's signed org transaction), or
/// `None` when the user is not an active member of that active team there.
///
/// The connection-scoped twin of [`crate::TeamMemberStore::member_role`]:
/// that store reads `team_members` directly, which a forced-RLS request
/// connection outside an org context cannot see, while this goes through the
/// same membership read the active-team resolution uses. An unknown role
/// string resolves to `None` (fail-closed).
pub async fn team_role_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    team_id: &str,
    user_id: &str,
) -> Result<Option<crate::TeamRole>, sqlx::Error> {
    Ok(user_team_memberships_on(conn, user_id)
        .await?
        .into_iter()
        .find(|m| m.team_id == team_id && m.org_id == org_id)
        .and_then(|m| crate::TeamRole::parse(&m.role)))
}

/// The user's first active team within `org_id` (deterministic order), or
/// `None` if the user has no active team there. The org-scoped fallback used
/// when there is no valid hint.
pub async fn first_active_team_in_org(
    pool: &AnyPool,
    org_id: &str,
    user_id: &str,
) -> Result<Option<TeamId>, sqlx::Error> {
    let mut teams: Vec<String> = user_team_memberships(pool, user_id)
        .await?
        .into_iter()
        .filter(|m| m.org_id == org_id)
        .map(|m| m.team_id)
        .collect();
    // Deterministic "first" (the ordering is a UI convenience, not authority).
    teams.sort();
    Ok(teams.into_iter().next().and_then(|t| TeamId::new(t).ok()))
}

/// Resolve the active [`TeamId`] for a request, given an optional `hint` (the
/// `acting_team_id` UI hint from `auth_sessions`, or a signed `active_team_id`
/// claim). Resolution order (mirroring the org `acting_org_id` machinery):
///
/// 1. the `hint`, **only if** re-verified against a live `team_members` row in
///    the resolved `org_id` (a forged/stale/cross-org hint is dropped), else
/// 2. the user's first active team within `org_id`, else
/// 3. `None` (org-level).
///
/// Never errors on an invalid hint and never crosses orgs — it fails closed to
/// org-level access.
pub async fn resolve_active_team(
    pool: &AnyPool,
    org_id: &str,
    user_id: &str,
    hint: Option<&str>,
) -> Result<Option<TeamId>, sqlx::Error> {
    let memberships = user_team_memberships(pool, user_id).await?;

    // 1. Honor the hint only when it maps to a live membership in THIS org.
    if let Some(hint) = hint.map(str::trim).filter(|h| !h.is_empty()) {
        if memberships.iter().any(|m| m.team_id == hint && m.org_id == org_id) {
            if let Ok(team) = TeamId::new(hint) {
                return Ok(Some(team));
            }
        }
        // else: fall through — the signed/hinted team is NOT trusted on its own.
    }

    // 2. Fallback: first active team within the resolved org.
    let mut teams: Vec<String> = memberships
        .into_iter()
        .filter(|m| m.org_id == org_id)
        .map(|m| m.team_id)
        .collect();
    teams.sort();
    Ok(teams.into_iter().next().and_then(|t| TeamId::new(t).ok()))
}
