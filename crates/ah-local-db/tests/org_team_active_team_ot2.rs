// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per Logging Guidelines: test code may use print macros for debugging output.
#![allow(clippy::disallowed_methods)]

//! OT2 verification tests for active-team resolution + live-membership
//! re-verification (Org-Team.milestones.org OT2; Organizations-and-Teams.md).
//!
//! - `test_active_team_resolved_from_membership_with_hint` — resolution honors
//!   the `acting_team_id` hint ONLY when it is validated against a live
//!   `team_members` row, and otherwise falls back to the user's first active
//!   team within the resolved org.
//! - `test_signed_team_claim_reverified_against_membership` — a signed team
//!   claim is not trusted on its own: a claim naming a team the user is not a
//!   live member of (revoked, or belonging to another org) is dropped, never
//!   scoping the request and never crossing orgs.
//!
//! Both run against the SQLite in-memory store (the direct-`team_members`-join
//! path); the PostgreSQL path uses the `user_team_memberships` SECURITY DEFINER
//! function with identical semantics.

use ah_local_db::{
    Database, active_team::resolve_active_team, active_team::verify_team_membership,
};
use sqlx::AnyPool;

const ORG_A: &str = "aaaaaaaa-0000-0000-0000-000000000001";
const ORG_B: &str = "bbbbbbbb-0000-0000-0000-000000000002";
const USER: &str = "11111111-0000-0000-0000-000000000001";
const TEAM_A1: &str = "a1111111-0000-0000-0000-000000000001";
const TEAM_A2: &str = "a2222222-0000-0000-0000-000000000002";
const TEAM_B1: &str = "b1111111-0000-0000-0000-000000000001";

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

async fn seed_team(pool: &AnyPool, id: &str, org_id: &str, slug: &str, status: &str) {
    sqlx::query("INSERT INTO teams (id, org_id, name, slug, status) VALUES (?, ?, ?, ?, ?)")
        .bind(id)
        .bind(org_id)
        .bind(slug)
        .bind(slug)
        .bind(status)
        .execute(pool)
        .await
        .unwrap();
}

async fn seed_membership(
    pool: &AnyPool,
    id: &str,
    team_id: &str,
    org_id: &str,
    user_id: &str,
    status: &str,
) {
    sqlx::query(
        "INSERT INTO team_members (id, team_id, org_id, user_id, role, status)
         VALUES (?, ?, ?, ?, 'member', ?)",
    )
    .bind(id)
    .bind(team_id)
    .bind(org_id)
    .bind(user_id)
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
}

/// org A has two teams the user is an ACTIVE member of (A1, A2); org B has a
/// team B1 the user is a member of. Team A2's slug sorts after A1 so A1 is the
/// deterministic "first" team in org A.
async fn seed_world(pool: &AnyPool) {
    seed_org(pool, ORG_A, "org-a").await;
    seed_org(pool, ORG_B, "org-b").await;
    seed_user(pool, USER).await;
    seed_team(pool, TEAM_A1, ORG_A, "alpha", "active").await;
    seed_team(pool, TEAM_A2, ORG_A, "bravo", "active").await;
    seed_team(pool, TEAM_B1, ORG_B, "charlie", "active").await;
    seed_membership(pool, "m-a1", TEAM_A1, ORG_A, USER, "active").await;
    seed_membership(pool, "m-a2", TEAM_A2, ORG_A, USER, "active").await;
    seed_membership(pool, "m-b1", TEAM_B1, ORG_B, USER, "active").await;
}

#[tokio::test]
async fn test_active_team_resolved_from_membership_with_hint() {
    let db = Database::open_in_memory().await.expect("open in-memory sqlite");
    let pool = db.pool();
    seed_world(pool).await;

    // 1. A valid hint (a live active membership in the resolved org) is honored.
    let resolved = resolve_active_team(pool, ORG_A, USER, Some(TEAM_A2))
        .await
        .expect("resolve with valid hint");
    assert_eq!(
        resolved.as_ref().map(|t| t.as_str()),
        Some(TEAM_A2),
        "a hint backed by a live team_members row must be honored"
    );

    // 2. No hint ⇒ fall back to the user's FIRST active team within the org
    //    (deterministic order ⇒ TEAM_A1, slug 'alpha').
    let fallback = resolve_active_team(pool, ORG_A, USER, None)
        .await
        .expect("resolve with no hint");
    assert_eq!(
        fallback.as_ref().map(|t| t.as_str()),
        Some(TEAM_A1),
        "no hint ⇒ first active team within the resolved org"
    );

    // 3. A hint that is not a live membership (never joined) is dropped and the
    //    resolver falls back to the first active team — NOT the bogus hint.
    let never_member = "cccccccc-0000-0000-0000-000000000009";
    let dropped = resolve_active_team(pool, ORG_A, USER, Some(never_member))
        .await
        .expect("resolve with unbacked hint");
    assert_eq!(
        dropped.as_ref().map(|t| t.as_str()),
        Some(TEAM_A1),
        "an unbacked hint must be dropped, falling back to the first active team"
    );

    // 4. Revoking the hinted membership makes the hint stop being honored on the
    //    very next resolve (live read), falling back again.
    sqlx::query("UPDATE team_members SET status = 'removed' WHERE id = 'm-a2'")
        .execute(pool)
        .await
        .unwrap();
    let after_revoke = resolve_active_team(pool, ORG_A, USER, Some(TEAM_A2))
        .await
        .expect("resolve after revoke");
    assert_eq!(
        after_revoke.as_ref().map(|t| t.as_str()),
        Some(TEAM_A1),
        "a revoked team is no longer honored as a hint (live membership read)"
    );

    // 5. A user with no team in the org resolves to None (org-level), never an
    //    error.
    let stranger = "22222222-0000-0000-0000-000000000002";
    seed_user(pool, stranger).await;
    let none = resolve_active_team(pool, ORG_A, stranger, Some(TEAM_A1))
        .await
        .expect("resolve for non-member");
    assert!(
        none.is_none(),
        "no team membership in the org ⇒ None (org-level)"
    );
}

#[tokio::test]
async fn test_signed_team_claim_reverified_against_membership() {
    let db = Database::open_in_memory().await.expect("open in-memory sqlite");
    let pool = db.pool();
    seed_world(pool).await;

    // A signed claim is modeled by passing the claim's team id as the hint.

    // A) A claim naming a team the user IS a live member of is honored — but
    //    only because the DB confirms it, not because it was signed.
    assert!(
        verify_team_membership(pool, ORG_A, TEAM_A1, USER).await.unwrap(),
        "sanity: the user is a live member of TEAM_A1 in ORG_A"
    );
    let honored = resolve_active_team(pool, ORG_A, USER, Some(TEAM_A1)).await.unwrap();
    assert_eq!(honored.as_ref().map(|t| t.as_str()), Some(TEAM_A1));

    // B) CROSS-ORG: a signed claim naming TEAM_B1 (a real team, live membership)
    //    but presented while acting in ORG_A must NOT scope to TEAM_B1 — the
    //    re-verification is org-scoped, so the claim is dropped and resolution
    //    falls back to a team WITHIN ORG_A. A team hint never crosses orgs.
    assert!(
        !verify_team_membership(pool, ORG_A, TEAM_B1, USER).await.unwrap(),
        "TEAM_B1 belongs to ORG_B, so it is NOT a member row in ORG_A"
    );
    let cross_org = resolve_active_team(pool, ORG_A, USER, Some(TEAM_B1)).await.unwrap();
    assert_ne!(
        cross_org.as_ref().map(|t| t.as_str()),
        Some(TEAM_B1),
        "a cross-org team claim must never scope the request to the foreign team"
    );
    assert_eq!(
        cross_org.as_ref().map(|t| t.as_str()),
        Some(TEAM_A1),
        "cross-org claim dropped ⇒ fall back to the first active team in the acting org"
    );

    // C) STALE/REVOKED: revoke the user's TEAM_A1 membership, then present a
    //    signed claim for TEAM_A1. Even though the claim is validly signed, the
    //    live re-verification denies it, so it does not scope.
    sqlx::query("UPDATE team_members SET status = 'removed' WHERE id = 'm-a1'")
        .execute(pool)
        .await
        .unwrap();
    assert!(
        !verify_team_membership(pool, ORG_A, TEAM_A1, USER).await.unwrap(),
        "after revocation the live read denies TEAM_A1 membership immediately"
    );
    let stale = resolve_active_team(pool, ORG_A, USER, Some(TEAM_A1)).await.unwrap();
    assert_ne!(
        stale.as_ref().map(|t| t.as_str()),
        Some(TEAM_A1),
        "a stale signed claim for a revoked team must not be trusted on its own"
    );
    // Only TEAM_A2 remains active in ORG_A.
    assert_eq!(stale.as_ref().map(|t| t.as_str()), Some(TEAM_A2));

    // D) FORGED: a claim naming a team that does not exist / user never joined
    //    is dropped entirely.
    let forged = "dddddddd-0000-0000-0000-00000000000f";
    let forged_res = resolve_active_team(pool, ORG_A, USER, Some(forged)).await.unwrap();
    assert_ne!(forged_res.as_ref().map(|t| t.as_str()), Some(forged));
}
