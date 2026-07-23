// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per Logging Guidelines: test code may use print macros for debugging output.
#![allow(clippy::disallowed_methods)]

//! OT3 verification: the first-class team-membership store + team roles
//! (Org-Team.milestones.org OT3; Organizations-and-Teams.md §Membership and
//! access).
//!
//! `test_team_membership_multi_team_multi_org` — a global user belongs to
//! zero-or-more teams across MULTIPLE orgs, and the team role
//! (`team_admin | member | viewer`) is resolved INDEPENDENTLY of any org role:
//! the same user is a `team_admin` of one team and a `viewer` of another, in a
//! different org, with no org-role input at all.
//!
//! Runs against the SQLite in-memory store (the `TeamMemberStore` direct path);
//! the PostgreSQL path applies identical `status='active'` / active-team
//! semantics.

use ah_local_db::{Database, TeamMemberStore, TeamPermission, TeamRole};
use sqlx::AnyPool;

const ORG_A: &str = "aaaaaaaa-0000-0000-0000-000000000001";
const ORG_B: &str = "bbbbbbbb-0000-0000-0000-000000000002";
const USER: &str = "11111111-0000-0000-0000-000000000001";
const OTHER: &str = "22222222-0000-0000-0000-000000000002";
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

async fn seed_team(pool: &AnyPool, id: &str, org_id: &str, slug: &str) {
    sqlx::query("INSERT INTO teams (id, org_id, name, slug, status) VALUES (?, ?, ?, ?, 'active')")
        .bind(id)
        .bind(org_id)
        .bind(slug)
        .bind(slug)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn test_team_membership_multi_team_multi_org() {
    let db = Database::open_in_memory().await.expect("open in-memory sqlite");
    let pool = db.pool();

    // Two orgs, three teams; USER spans BOTH orgs.
    seed_org(pool, ORG_A, "org-a").await;
    seed_org(pool, ORG_B, "org-b").await;
    seed_user(pool, USER).await;
    seed_user(pool, OTHER).await;
    seed_team(pool, TEAM_A1, ORG_A, "alpha").await;
    seed_team(pool, TEAM_A2, ORG_A, "bravo").await;
    seed_team(pool, TEAM_B1, ORG_B, "charlie").await;

    let store = TeamMemberStore::new(pool);

    // USER is team_admin of A1, viewer of A2 (SAME org, DIFFERENT team roles),
    // and member of B1 (a DIFFERENT org). No org-member rows are seeded at all —
    // proving team roles resolve WITHOUT any org-role input.
    store
        .add_member("m-a1", TEAM_A1, ORG_A, USER, TeamRole::TeamAdmin, None)
        .await
        .unwrap();
    store
        .add_member("m-a2", TEAM_A2, ORG_A, USER, TeamRole::Viewer, None)
        .await
        .unwrap();
    store
        .add_member("m-b1", TEAM_B1, ORG_B, USER, TeamRole::Member, None)
        .await
        .unwrap();

    // A user belongs to zero-or-more teams across multiple orgs.
    let mut memberships = store.memberships_for_user(USER).await.unwrap();
    memberships.sort_by(|a, b| a.team_id.cmp(&b.team_id));
    assert_eq!(memberships.len(), 3, "USER belongs to three teams");
    let orgs: std::collections::HashSet<&str> =
        memberships.iter().map(|m| m.org_id.as_str()).collect();
    assert_eq!(orgs.len(), 2, "spanning two DISTINCT orgs");
    assert!(orgs.contains(ORG_A) && orgs.contains(ORG_B));

    // Team role is resolved INDEPENDENTLY per team — team_admin in one, viewer in
    // another, in the SAME org.
    assert_eq!(
        store.member_role(TEAM_A1, USER).await.unwrap(),
        Some(TeamRole::TeamAdmin)
    );
    assert_eq!(
        store.member_role(TEAM_A2, USER).await.unwrap(),
        Some(TeamRole::Viewer)
    );
    assert_eq!(
        store.member_role(TEAM_B1, USER).await.unwrap(),
        Some(TeamRole::Member)
    );

    // The permission matrix follows the resolved team role, per team:
    //  - team_admin of A1 can manage members;
    assert!(
        store
            .resolve_permission(TEAM_A1, USER, TeamPermission::ManageTeamMembers)
            .await
            .unwrap()
    );
    //  - viewer of A2 can only view (not manage resources), despite being
    //    team_admin of A1 in the SAME org — roles do not leak across teams;
    assert!(store.resolve_permission(TEAM_A2, USER, TeamPermission::ViewTeam).await.unwrap());
    assert!(
        !store
            .resolve_permission(TEAM_A2, USER, TeamPermission::ManageTeamResources)
            .await
            .unwrap(),
        "viewer of A2 cannot manage resources even though the user is team_admin of A1"
    );
    //  - member of B1 (other org) can manage resources but not members.
    assert!(
        store
            .resolve_permission(TEAM_B1, USER, TeamPermission::ManageTeamResources)
            .await
            .unwrap()
    );
    assert!(
        !store
            .resolve_permission(TEAM_B1, USER, TeamPermission::ManageTeamMembers)
            .await
            .unwrap()
    );

    // A DIFFERENT user (OTHER) is a member of NONE of the teams — zero memberships,
    // and every permission check denies.
    assert!(store.memberships_for_user(OTHER).await.unwrap().is_empty());
    assert!(store.member_role(TEAM_A1, OTHER).await.unwrap().is_none());
    assert!(
        !store
            .resolve_permission(TEAM_A1, OTHER, TeamPermission::ViewTeam)
            .await
            .unwrap()
    );

    // Cross-team isolation: A1's roster is exactly [USER], not OTHER teams' members.
    let roster = store.list_members(TEAM_A1).await.unwrap();
    assert_eq!(roster.len(), 1);
    assert_eq!(roster[0].user_id, USER);
    assert_eq!(roster[0].role, "team_admin");

    // Live revocation in ONE org does not touch the user's teams in the OTHER org.
    store.remove_member(TEAM_A1, USER).await.unwrap();
    assert!(store.member_role(TEAM_A1, USER).await.unwrap().is_none());
    assert_eq!(
        store.member_role(TEAM_B1, USER).await.unwrap(),
        Some(TeamRole::Member),
        "removing the user from a team in ORG_A leaves their ORG_B membership intact"
    );
    let remaining = store.memberships_for_user(USER).await.unwrap();
    assert_eq!(
        remaining.len(),
        2,
        "one membership removed, two remain across the two orgs"
    );
}
