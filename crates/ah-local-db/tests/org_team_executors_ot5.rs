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
            session: None,
            managed: None,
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
        .claim_authorized(CELL, "x-team1", org, "node-1", 300, "sx-t1")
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

/// Batch 8d: every hosted placement and BYO-selection reader runs inside the
/// requesting org's signed transaction (`Database::begin_tenant_tx`). On
/// SQLite that is a plain transaction on one connection, so the connection-
/// scoped readers must issue every query (the database clock included) on
/// that connection and never on a side connection from the pool, or a
/// single-connection pool would wait forever while the transaction holds its
/// only connection. This runs them on exactly such a pool, under a timeout,
/// and checks they give the same org- and team-scoped answers as the pool
/// readers above. It also pins the gateway writer's organization stamp.
#[tokio::test]
async fn test_signed_transaction_readers_use_only_the_transaction_connection() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let url = format!("sqlite:{}", dir.path().join("ot5-tx.sqlite").display());
    let config = ah_local_db::PoolConfig {
        min_connections: 1,
        max_connections: 1,
        connect_timeout: 5,
        ..Default::default()
    };
    let db = Database::open(&url, &config).await.expect("open single-connection database");
    let pool = db.pool();

    let org = "org-tx";
    let other_org = "org-other";
    let (team1, team2) = ("tx-team-1", "tx-team-2");
    insert_org(pool, org).await;
    insert_org(pool, other_org).await;
    insert_team(pool, team1, org).await;
    insert_team(pool, team2, org).await;
    // The gateway writer stamps the organization of the executor's SVID.
    let descriptor = FeatureDescriptor {
        name: FeatureName::new("browser.automation").unwrap(),
        version: "1.0.0".to_string(),
        attributes: Default::default(),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    };
    ExecutorFeaturesStore::new(pool)
        .replace_features_for_org("tx-team1", org, std::slice::from_ref(&descriptor))
        .await
        .unwrap();
    ExecutorFeaturesStore::new(pool)
        .replace_features_for_org("other-exec", other_org, std::slice::from_ref(&descriptor))
        .await
        .unwrap();
    let stamps: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT executor_id, org_id FROM executor_features ORDER BY executor_id")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(
        stamps,
        vec![
            ("other-exec".to_string(), Some(other_org.to_string())),
            ("tx-team1".to_string(), Some(org.to_string())),
        ],
        "the gateway writer must stamp each executor's inventory with its SVID's org"
    );
    enroll(pool, "tx-team1", org, Some(team1), "stx-t1").await;
    enroll(pool, "other-exec", other_org, None, "stx-other").await;
    ExecutorTeamAuthorizationStore::new(pool)
        .authorize("tx-team1", org, team2)
        .await
        .unwrap();
    ServerNodeStore::new(pool).register("node-tx", "v", "e").await.unwrap();
    ExecutorGatewayStore::new(pool)
        .claim_authorized(CELL, "tx-team1", org, "node-tx", 300, "stx-t1")
        .await
        .unwrap();

    let readers = async {
        let mut tx = db.begin_tenant_tx(org).await.expect("begin the org transaction");
        let mut observed = Vec::new();
        for scope in [
            PlacementScope::team(org, team2),
            PlacementScope::org(org).for_user("somebody"),
        ] {
            let ids: Vec<String> = ExecutorPlacementMatcher::new(pool)
                .with_scope(scope)
                .find_candidates_on(&mut tx, &[])
                .await
                .expect("scoped placement on the transaction connection")
                .into_iter()
                .map(|candidate| candidate.executor_id)
                .collect();
            observed.push(format!("placement={ids:?}"));
        }
        let owner_scoped: Vec<String> = ExecutorPlacementMatcher::new(pool)
            .with_owner_scope(PlacementScope::org(org).for_user("somebody"))
            .find_candidates_on(&mut tx, &[])
            .await
            .expect("owner-scoped placement on the transaction connection")
            .into_iter()
            .map(|candidate| candidate.executor_id)
            .collect();
        // Locally only `issued_svids` scopes the owner-only filter, which keeps
        // an executor with no enrollment in this org (a single-user deployment
        // has one org). On hosted PostgreSQL the org-keyed inventory's row
        // security removes `other-exec` here (see `hosted_boot_pg`).
        observed.push(format!("owner-scoped placement={owner_scoped:?}"));
        let selected =
            ExecutorGatewayStore::active_for_team_on(&mut tx, CELL, org, Some(team2), 1_000, None)
                .await
                .expect("gateway selection on the transaction connection")
                .map(|gateway| gateway.executor_id);
        let listed: Vec<String> =
            ExecutorGatewayStore::list_active_for_team_on(&mut tx, CELL, org, Some(team2), 1_000)
                .await
                .expect("gateway inventory on the transaction connection")
                .into_iter()
                .map(|gateway| gateway.executor_id)
                .collect();
        let own_svid = IssuedSvidStore::get_by_serial_for_tenant_on(&mut tx, org, "stx-t1")
            .await
            .unwrap();
        let foreign_svid = IssuedSvidStore::get_by_serial_for_tenant_on(&mut tx, org, "stx-other")
            .await
            .unwrap();
        observed.push(format!(
            "gateway selected={selected:?} listed={listed:?} own svid={:?} foreign svid={:?}",
            own_svid.map(|row| row.vm_id),
            foreign_svid.map(|row| row.vm_id),
        ));
        tx.commit().await.expect("end the org transaction");
        observed
    };
    let observed = tokio::time::timeout(std::time::Duration::from_secs(30), readers)
        .await
        .expect("a connection-scoped reader must not wait for a second pool connection");
    assert_eq!(
        observed,
        vec![
            "placement=[\"tx-team1\"]".to_string(),
            "placement=[\"tx-team1\"]".to_string(),
            "owner-scoped placement=[\"other-exec\", \"tx-team1\"]".to_string(),
            "gateway selected=Some(\"tx-team1\") listed=[\"tx-team1\"] own svid=Some(\"tx-team1\") \
             foreign svid=None"
                .to_string(),
        ],
        "the connection-scoped readers must answer exactly like the pool readers"
    );
}

/// Fleet Connect M1 §2.4.5 for a connected executor that need not advertise
/// any inventory (Batch P1, hosted placement): an unowned executor is admitted
/// for anyone, an owner-scoped one for its owner, or for a live member of a
/// team it was widened to, and for no one when the caller names no principal.
#[tokio::test]
async fn test_owner_predicate_admits_connected_executors_without_inventory() {
    use ah_local_db::placement::owner_admits_executor_on;
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();
    let org = "org-owner";
    insert_org(pool, org).await;
    insert_team(pool, "team-owner", org).await;
    for user in ["alice", "carol", "dave"] {
        sqlx::query("INSERT INTO users (id, email, name) VALUES (?, ?, ?)")
            .bind(user)
            .bind(format!("{user}@owner.test"))
            .bind(user)
            .execute(pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO team_members (id, team_id, org_id, user_id, role, status) \
         VALUES ('m-alice', 'team-owner', ?, 'alice', 'member', 'active')",
    )
    .bind(org)
    .execute(pool)
    .await
    .unwrap();
    for (executor, owner) in [
        ("shared", None),
        ("laptop", Some("dave")),
        ("box", Some("carol")),
    ] {
        IssuedSvidStore::new(pool)
            .record_issued(&IssuedSvidRow {
                serial_hex: format!("s-{executor}"),
                tenant: org.to_string(),
                team_id: None,
                owner_user_id: owner.map(str::to_string),
                project: None,
                vm_id: executor.to_string(),
                spiffe_id: format!("spiffe://ah.local/ah/executor/{executor}"),
                issued_at: 100,
                expires_at: 10_000,
                revoked_at: None,
                session: None,
                managed: None,
            })
            .await
            .unwrap();
    }
    // Carol widened her box to the team alice is a live member of.
    ExecutorTeamAuthorizationStore::new(pool)
        .authorize("box", org, "team-owner")
        .await
        .unwrap();

    let mut conn = pool.acquire().await.unwrap();
    let mut admitted = Vec::new();
    for user in [Some("alice"), Some("dave"), None] {
        for executor in ["shared", "laptop", "box"] {
            if owner_admits_executor_on(&mut conn, org, executor, user).await.unwrap() {
                admitted.push(format!("{}:{executor}", user.unwrap_or("-")));
            }
        }
    }
    assert_eq!(
        admitted,
        vec![
            "alice:shared",
            "alice:box",
            "dave:shared",
            "dave:laptop",
            "-:shared",
        ]
    );
}
