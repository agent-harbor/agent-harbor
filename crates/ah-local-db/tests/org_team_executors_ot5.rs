// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per Logging Guidelines: test code may use print macros for debugging output.
#![allow(clippy::disallowed_methods)]

//! OT5 verification tests: org- and team-enrolled executors.
//! (Org-Team.milestones.org OT5; Organizations-and-Teams.md §Implementation
//! Scope → Executors.)
//!
//! - `test_org_enrolled_available_to_all_teams` — an org-enrolled (enrollment
//!   `team_id` NULL) executor is a candidate for EVERY team in the org; a
//!   team-enrolled executor serves its own team and, via
//!   `executor_team_authorizations`, additional authorized teams — but never a
//!   team it is neither enrolled for nor authorized for.
//! - `test_executor_selection_filters_by_org_and_team` — BOTH the capability
//!   matcher (`placement.rs`) and the hosted gateway selection
//!   (`executor_gateways::active_for_team`) filter executors by org and active
//!   team, with the same org-enrolled / team-enrolled / authorized-for-team
//!   predicate; cross-org executors are never selected.
//!
//! Both run against the SQLite in-memory store (full migration set on open).

use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
};
use ah_local_db::executor_features::ExecutorFeaturesStore;
use ah_local_db::executor_team_authorizations::ExecutorTeamAuthorizationStore;
use ah_local_db::placement::{ExecutorPlacementMatcher, PlacementScope};
use ah_local_db::shards::ServerNodeStore;
use ah_local_db::{Database, ExecutorGatewayStore, IssuedSvidRow, IssuedSvidStore};
use sqlx::AnyPool;

const CELL: &str = "cell-ot5";

async fn insert_org(pool: &AnyPool, id: &str) {
    sqlx::query("INSERT INTO orgs (id, name, slug) VALUES (?, ?, ?)")
        .bind(id)
        .bind(id)
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

async fn insert_team(pool: &AnyPool, id: &str, org_id: &str) {
    sqlx::query("INSERT INTO teams (id, org_id, name, slug) VALUES (?, ?, ?, ?)")
        .bind(id)
        .bind(org_id)
        .bind(id)
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

/// A single advertised, healthy feature so the executor appears in
/// `executor_features` (the matcher's enumeration source).
async fn advertise(pool: &AnyPool, executor_id: &str) {
    let descriptor = FeatureDescriptor {
        name: FeatureName::new("browser.automation").unwrap(),
        version: "1.0.0".to_string(),
        attributes: Default::default(),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    };
    ExecutorFeaturesStore::new(pool)
        .replace_features(executor_id, &[descriptor])
        .await
        .unwrap();
}

/// Record a live (non-revoked) enrollment for `executor_id` in `org`, with the
/// given team scope (`None` ⇒ org-enrolled).
async fn enroll(pool: &AnyPool, executor_id: &str, org: &str, team: Option<&str>, serial: &str) {
    IssuedSvidStore::new(pool)
        .record_issued(&IssuedSvidRow {
            serial_hex: serial.to_string(),
            tenant: org.to_string(),
            team_id: team.map(str::to_string),
            owner_user_id: None,
            project: None,
            vm_id: executor_id.to_string(),
            spiffe_id: format!("spiffe://ah.local/ah/executor/{executor_id}"),
            issued_at: 100,
            expires_at: 10_000,
            revoked_at: None,
        })
        .await
        .unwrap();
}

/// The set of executor ids the matcher, scoped to `(org, team)`, returns.
async fn matcher_candidates(pool: &AnyPool, org: &str, team: Option<&str>) -> Vec<String> {
    let scope = match team {
        None => PlacementScope::org(org),
        Some(t) => PlacementScope::team(org, t),
    };
    let matcher = ExecutorPlacementMatcher::new(pool).with_scope(scope);
    let mut ids: Vec<String> = matcher
        .find_candidates(&[])
        .await
        .expect("scoped identity filter")
        .into_iter()
        .map(|c| c.executor_id)
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn test_org_enrolled_available_to_all_teams() {
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();

    let org = "org-a";
    let team1 = "team-1";
    let team2 = "team-2";
    let team3 = "team-3";
    insert_org(pool, org).await;
    for t in [team1, team2, team3] {
        insert_team(pool, t, org).await;
    }

    // org-exec: org-enrolled (team NULL) ⇒ the org-wide shared pool.
    advertise(pool, "org-exec").await;
    enroll(pool, "org-exec", org, None, "s-org").await;

    // team1-exec: team-enrolled for team1, additionally authorized for team2.
    advertise(pool, "team1-exec").await;
    enroll(pool, "team1-exec", org, Some(team1), "s-t1").await;
    ExecutorTeamAuthorizationStore::new(pool)
        .authorize("team1-exec", org, team2)
        .await
        .unwrap();

    // An org-enrolled executor is a candidate for EVERY team in the org.
    for t in [team1, team2, team3] {
        let ids = matcher_candidates(pool, org, Some(t)).await;
        assert!(
            ids.contains(&"org-exec".to_string()),
            "org-enrolled executor must be available to team {t}, got {ids:?}"
        );
    }

    // The team-enrolled executor serves its own team (team1) and the team it is
    // authorized for (team2) — but NOT team3.
    assert!(
        matcher_candidates(pool, org, Some(team1))
            .await
            .contains(&"team1-exec".to_string())
    );
    assert!(
        matcher_candidates(pool, org, Some(team2))
            .await
            .contains(&"team1-exec".to_string()),
        "an authorized-for-team executor serves that team too"
    );
    assert!(
        !matcher_candidates(pool, org, Some(team3))
            .await
            .contains(&"team1-exec".to_string()),
        "a team-enrolled executor must not serve a team it is neither enrolled nor authorized for"
    );

    // It may be authorized for SEVERAL teams: grant team3 too, and it appears.
    ExecutorTeamAuthorizationStore::new(pool)
        .authorize("team1-exec", org, team3)
        .await
        .unwrap();
    assert!(
        matcher_candidates(pool, org, Some(team3))
            .await
            .contains(&"team1-exec".to_string())
    );

    // Org-level selection (no active team) sees every executor enrolled for the org.
    let org_level = matcher_candidates(pool, org, None).await;
    assert_eq!(
        org_level,
        vec!["org-exec".to_string(), "team1-exec".to_string()]
    );
}

#[tokio::test]
async fn test_executor_selection_filters_by_org_and_team() {
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();

    let org = "org-x";
    let other_org = "org-y";
    let team1 = "tx-1";
    let team2 = "tx-2";
    insert_org(pool, org).await;
    insert_org(pool, other_org).await;
    insert_team(pool, team1, org).await;
    insert_team(pool, team2, org).await;

    // team1-only executor in org-x, and a cross-org executor in org-y.
    advertise(pool, "x-team1").await;
    enroll(pool, "x-team1", org, Some(team1), "sx-t1").await;
    advertise(pool, "y-exec").await;
    enroll(pool, "y-exec", other_org, None, "sy").await;

    // --- Capability matcher filters by org and active team ---------------------
    // team1 sees x-team1 but never the cross-org y-exec.
    let t1 = matcher_candidates(pool, org, Some(team1)).await;
    assert_eq!(
        t1,
        vec!["x-team1".to_string()],
        "team1 sees only its executor"
    );
    // team2 (which x-team1 is neither enrolled nor authorized for) sees nothing.
    let t2 = matcher_candidates(pool, org, Some(team2)).await;
    assert!(t2.is_empty(), "team2 has no eligible executor, got {t2:?}");
    // The cross-org executor is only visible within its own org.
    assert_eq!(
        matcher_candidates(pool, other_org, None).await,
        vec!["y-exec".to_string()]
    );
    assert!(matcher_candidates(pool, org, None).await.contains(&"x-team1".to_string()));
    assert!(!matcher_candidates(pool, org, None).await.contains(&"y-exec".to_string()));

    // --- Hosted gateway selection filters by org and active team ---------------
    // Wire durable gateway authority (live lease + matching non-revoked SVID) for
    // x-team1 in org-x. The SVID already recorded above carries team1.
    ServerNodeStore::new(pool).register("node-1", "v", "e").await.unwrap();
    let gateways = ExecutorGatewayStore::new(pool);
    gateways
        .claim_authorized(CELL, "x-team1", "node-1", 300, org, "sx-t1")
        .await
        .unwrap();

    let now = 1_000;
    // Active team = team1 ⇒ selected.
    let sel = gateways
        .active_for_team(CELL, org, Some(team1), now, None)
        .await
        .unwrap()
        .expect("team1's executor is selectable");
    assert_eq!(sel.executor_id, "x-team1");
    assert_eq!(
        gateways
            .list_active_for_team(CELL, org, Some(team1), now)
            .await
            .unwrap()
            .into_iter()
            .map(|gateway| gateway.executor_id)
            .collect::<Vec<_>>(),
        vec!["x-team1"],
        "team inventory uses the same durable authority as placement",
    );

    // Active team = team2 ⇒ the team1-only executor is filtered out.
    assert!(
        gateways
            .active_for_team(CELL, org, Some(team2), now, None)
            .await
            .unwrap()
            .is_none(),
        "a team1-only executor must not be selected for team2"
    );
    assert!(
        gateways
            .list_active_for_team(CELL, org, Some(team2), now)
            .await
            .unwrap()
            .is_empty(),
        "team2 inventory must filter the team1-only executor"
    );

    // Wrong org ⇒ never selected regardless of team.
    assert!(
        gateways
            .active_for_team(CELL, other_org, Some(team1), now, None)
            .await
            .unwrap()
            .is_none(),
        "org isolation: another org can never select this executor"
    );
    assert!(
        gateways
            .list_active_for_team(CELL, other_org, Some(team1), now)
            .await
            .unwrap()
            .is_empty(),
        "org isolation applies equally to inventory"
    );

    // Authorize x-team1 for team2 ⇒ now selectable for team2 as well.
    ExecutorTeamAuthorizationStore::new(pool)
        .authorize("x-team1", org, team2)
        .await
        .unwrap();
    let sel2 = gateways
        .active_for_team(CELL, org, Some(team2), now, None)
        .await
        .unwrap()
        .expect("authorized-for-team executor becomes selectable");
    assert_eq!(sel2.executor_id, "x-team1");
    assert_eq!(
        gateways
            .list_active_for_team(CELL, org, Some(team2), now)
            .await
            .unwrap()
            .into_iter()
            .map(|gateway| gateway.executor_id)
            .collect::<Vec<_>>(),
        vec!["x-team1"],
    );

    // Org-level selection (no active team) still selects within the org.
    let org_level = gateways
        .active_for_team(CELL, org, None, now, None)
        .await
        .unwrap()
        .expect("org-level selection sees the org's executor");
    assert_eq!(org_level.executor_id, "x-team1");
    assert_eq!(
        gateways
            .list_active_for_tenant(CELL, org, now)
            .await
            .unwrap()
            .into_iter()
            .map(|gateway| gateway.executor_id)
            .collect::<Vec<_>>(),
        vec!["x-team1"],
    );
}
