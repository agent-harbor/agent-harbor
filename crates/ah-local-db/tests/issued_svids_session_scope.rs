// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-scoped executor identities in the store (Executor-Enrollment
//! §3.1.1, Batch K1; migration `20261028000200_issued_svids_session_scope`).
//!
//! - an issuance round-trips its scope, session and lease, and an executor's
//!   issuance reads back unscoped;
//! - the schema refuses a session scope without a session, and any scope but
//!   `executor` and `session`;
//! - revoking a session's identity revokes that session's SVIDs and nothing
//!   else; the other-scope probe sees only live issuances of the other scope;
//! - the placement matcher, on every scope it applies, never offers a
//!   per-session VM, while the organization's own executor stays a candidate;
//! - the connected-executor pool (the hosted placement candidate set) never
//!   lists, or selects by id, a lease bound to a session-scoped issuance;
//! - a revocation waits for a renewal of the same identity in flight and
//!   revokes its new serial too.
//!
//! All against the SQLite store (full migration set on open). The hosted
//! (PostgreSQL) half is driven end to end by
//! `crates/ah-cli/tests/hosted_executor_identity.rs`.

use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
};
use ah_local_db::executor_features::ExecutorFeaturesStore;
use ah_local_db::placement::{ExecutorPlacementMatcher, PlacementScope};
use ah_local_db::shards::ServerNodeStore;
use ah_local_db::{
    Database, ExecutorGatewayStore, IssuedSvidRow, IssuedSvidStore, SvidSessionScope,
};
use sqlx::AnyPool;

const ORG: &str = "org-k1";

fn row(serial: &str, vm_id: &str, session: Option<&str>) -> IssuedSvidRow {
    IssuedSvidRow {
        serial_hex: serial.to_string(),
        tenant: ORG.to_string(),
        team_id: None,
        owner_user_id: None,
        project: None,
        vm_id: vm_id.to_string(),
        spiffe_id: format!("spiffe://ah.local/ah/executor/{vm_id}"),
        issued_at: 100,
        expires_at: 10_000,
        revoked_at: None,
        session: session.map(|session_id| SvidSessionScope {
            session_id: session_id.to_string(),
            lease_id: Some(format!("lease-{session_id}")),
            deadline: None,
        }),
        managed: None,
    }
}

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

#[tokio::test]
async fn a_session_scoped_issuance_round_trips_and_the_schema_refuses_a_bad_scope() {
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();
    let store = IssuedSvidStore::new(pool);
    store.record_issued(&row("aa01", "vm-1", Some("session-1"))).await.unwrap();
    store.record_issued(&row("aa02", "pool-1", None)).await.unwrap();
    let scoped = store.get_by_serial("aa01").await.unwrap().unwrap();
    assert_eq!(
        scoped.session,
        Some(SvidSessionScope {
            session_id: "session-1".to_string(),
            lease_id: Some("lease-session-1".to_string()),
            deadline: None,
        })
    );
    assert_eq!(
        store.get_by_serial("aa02").await.unwrap().unwrap().session,
        None
    );

    for (scope, session) in [("session", None), ("tenant-wide", None)] {
        let refused = sqlx::query(
            "INSERT INTO issued_svids (serial_hex, tenant, vm_id, spiffe_id, issued_at, \
             expires_at, scope, session_id) VALUES ('bad', ?, 'vm-bad', 'spiffe://x/vm-bad', \
             1, 2, ?, ?)",
        )
        .bind(ORG)
        .bind(scope)
        .bind(session as Option<&str>)
        .execute(pool)
        .await;
        assert!(
            refused.is_err(),
            "the schema must refuse scope {scope:?} with session {session:?}"
        );
    }
}

#[tokio::test]
async fn a_sessions_identity_is_revoked_alone_and_the_scope_probe_sees_live_rows_only() {
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();
    let store = IssuedSvidStore::new(pool);
    store.record_issued(&row("bb01", "vm-1", Some("session-1"))).await.unwrap();
    store.record_issued(&row("bb02", "vm-2", Some("session-2"))).await.unwrap();
    store.record_issued(&row("bb03", "pool-1", None)).await.unwrap();

    // One connection at a time: the in-memory store is a single connection.
    let other_scope = |vm: &'static str, session_scoped: bool, now: i64| {
        let pool = pool.clone();
        async move {
            let mut conn = pool.acquire().await.unwrap();
            IssuedSvidStore::has_live_issuance_of_other_scope_on(
                &mut conn,
                ORG,
                vm,
                session_scoped,
                now,
            )
            .await
            .unwrap()
        }
    };
    assert!(
        other_scope("pool-1", true, 500).await,
        "a session VM may not take a pool id"
    );
    assert!(
        other_scope("vm-1", false, 500).await,
        "a pool executor may not take a VM's id"
    );
    assert!(
        !other_scope("vm-1", true, 500).await,
        "the same scope is no conflict"
    );
    assert!(
        !other_scope("pool-1", true, 20_000).await,
        "an expired issuance is no conflict"
    );

    let mut conn = pool.acquire().await.unwrap();
    let revoked = IssuedSvidStore::revoke_by_session_on(&mut conn, ORG, "session-1", 600)
        .await
        .unwrap();
    assert_eq!(revoked, 1);
    assert_eq!(
        IssuedSvidStore::revoke_by_session_on(&mut conn, "another-org", "session-2", 600)
            .await
            .unwrap(),
        0,
        "another organization's session is not this one's"
    );
    drop(conn);
    assert!(store.get_by_serial("bb01").await.unwrap().unwrap().revoked_at.is_some());
    assert!(store.get_by_serial("bb02").await.unwrap().unwrap().revoked_at.is_none());
    assert!(store.get_by_serial("bb03").await.unwrap().unwrap().revoked_at.is_none());
    assert!(
        !other_scope("vm-1", false, 500).await,
        "a revoked issuance is no conflict"
    );
}

#[tokio::test]
async fn the_placement_matcher_never_offers_a_per_session_vm() {
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();
    let store = IssuedSvidStore::new(pool);
    store.record_issued(&row("cc01", "vm-1", Some("session-1"))).await.unwrap();
    store.record_issued(&row("cc02", "pool-1", None)).await.unwrap();
    advertise(pool, "vm-1").await;
    advertise(pool, "pool-1").await;

    for (label, matcher) in [
        (
            "org scope",
            ExecutorPlacementMatcher::new(pool).with_scope(PlacementScope::org(ORG)),
        ),
        (
            "owner scope",
            ExecutorPlacementMatcher::new(pool).with_owner_scope(PlacementScope::org(ORG)),
        ),
    ] {
        let mut ids: Vec<String> = matcher
            .find_candidates(&[])
            .await
            .expect("candidates")
            .into_iter()
            .map(|candidate| candidate.executor_id)
            .collect();
        ids.sort();
        assert_eq!(ids, vec!["pool-1".to_string()], "{label}");
    }

    let mut conn = pool.acquire().await.unwrap();
    assert!(
        !ah_local_db::placement::owner_admits_executor_on(&mut conn, ORG, "vm-1", None)
            .await
            .unwrap(),
        "the owner predicate must not admit a per-session VM"
    );
    assert!(
        ah_local_db::placement::owner_admits_executor_on(&mut conn, ORG, "pool-1", None)
            .await
            .unwrap(),
        "the organization's own executor stays admitted"
    );
}

/// The hosted candidate set starts from the organization's connected
/// executors (`ExecutorGatewayStore::list_active_for_team_on`, and the
/// by-id selection a pinned task uses), not from advertised inventory. A
/// per-session VM that holds a live lease must not be in it: its lease is
/// bound to a session-scoped issuance (Executor-Enrollment §3.1.1).
#[tokio::test]
async fn the_connected_pool_never_lists_a_per_session_vm() {
    const CELL: &str = "cell-k1";
    const NOW: i64 = 1_000;
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();
    let store = IssuedSvidStore::new(pool);
    store.record_issued(&row("dd01", "vm-1", Some("session-1"))).await.unwrap();
    store.record_issued(&row("dd02", "pool-1", None)).await.unwrap();
    ServerNodeStore::new(pool).register("node-k1", "v", "e").await.unwrap();
    for (executor, serial) in [("vm-1", "dd01"), ("pool-1", "dd02")] {
        ExecutorGatewayStore::new(pool)
            .claim_authorized(CELL, executor, ORG, "node-k1", 300, serial)
            .await
            .unwrap_or_else(|error| panic!("lease for {executor}: {error}"));
    }

    // The in-memory store has one connection: take it only now.
    let mut conn = pool.acquire().await.unwrap();
    for team in [None, Some("team-1")] {
        let listed: Vec<String> =
            ExecutorGatewayStore::list_active_for_team_on(&mut conn, CELL, ORG, team, NOW)
                .await
                .expect("connected pool")
                .into_iter()
                .map(|gateway| gateway.executor_id)
                .collect();
        assert_eq!(listed, vec!["pool-1".to_string()], "team {team:?}");
    }
    let pinned =
        ExecutorGatewayStore::active_for_team_on(&mut conn, CELL, ORG, None, NOW, Some("vm-1"))
            .await
            .expect("selection by id");
    assert!(
        pinned.is_none(),
        "a task pinned to a per-session VM's id must not select it: {pinned:?}"
    );
    let own =
        ExecutorGatewayStore::active_for_team_on(&mut conn, CELL, ORG, None, NOW, Some("pool-1"))
            .await
            .expect("selection by id");
    assert_eq!(
        own.map(|gateway| gateway.executor_id).as_deref(),
        Some("pool-1")
    );
}

#[tokio::test]
async fn a_session_is_live_until_it_is_terminal() {
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();
    for (id, status) in [("s-running", "running"), ("s-done", "completed")] {
        sqlx::query("INSERT INTO sessions (id, status, started_at) VALUES (?, ?, ?)")
            .bind(id)
            .bind(status)
            .bind("2026-10-26T00:00:00Z")
            .execute(pool)
            .await
            .unwrap();
    }
    let mut conn = pool.acquire().await.unwrap();
    assert!(ah_local_db::session_is_live_on(&mut conn, "s-running").await.unwrap());
    assert!(!ah_local_db::session_is_live_on(&mut conn, "s-done").await.unwrap());
    assert!(!ah_local_db::session_is_live_on(&mut conn, "s-missing").await.unwrap());
}

/// SQLite parity of the issuance lock (`IssuedSvidStore::lock_identity_on`,
/// Executor-Enrollment §3.7 "Renewal"): there it is the database writer lock,
/// so a revocation of an identity waits while a renewal of it is being
/// recorded, and then revokes the renewed serial too, as on PostgreSQL
/// (driven end to end by `hosted_executor_identity`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revocation_waits_for_a_renewal_in_flight_and_revokes_its_serial() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite:{}", dir.path().join("svids.sqlite").display());
    let db = Database::open(&url, &ah_local_db::connection::PoolConfig::default())
        .await
        .unwrap();
    let pool = db.pool().clone();
    IssuedSvidStore::new(&pool)
        .record_issued(&row("cc01", "vm-race", None))
        .await
        .unwrap();

    let mut renewal = pool.begin().await.unwrap();
    IssuedSvidStore::lock_identity_on(&mut renewal, ORG, "vm-race").await.unwrap();
    IssuedSvidStore::record_issued_on(&mut renewal, &row("cc02", "vm-race", None))
        .await
        .unwrap();
    let revocation = tokio::spawn({
        let pool = pool.clone();
        async move {
            let mut tx = pool.begin().await.unwrap();
            let revoked = IssuedSvidStore::revoke_by_tenant_and_vm_on(&mut tx, ORG, "vm-race", 700)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            revoked
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let waited = !revocation.is_finished();
    renewal.commit().await.unwrap();
    let revoked = revocation.await.unwrap();

    assert!(waited, "the revocation must wait for the renewal in flight");
    assert_eq!(revoked, 2, "the renewed serial is revoked with the old one");
    let store = IssuedSvidStore::new(&pool);
    for serial in ["cc01", "cc02"] {
        assert!(
            store.get_by_serial(serial).await.unwrap().unwrap().revoked_at.is_some(),
            "{serial} must be revoked"
        );
    }
}
