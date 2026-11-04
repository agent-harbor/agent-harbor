// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session-instance deadline in the store (Executor-Enrollment §3.1.1,
//! "The phased plan", K2, decision D5; Batch K2b; migration
//! `20261102000100_session_instance_deadline`).
//!
//! - a session-scoped issuance round-trips its deadline;
//! - the schema refuses a deadline on an executor-scoped row;
//! - a lease round-trips its deadline, and a lease recorded without one has
//!   `created_at` plus the maximum session lifetime;
//! - revoking a lease's identities revokes exactly the SVIDs issued for it.
//!
//! All against the SQLite store (full migration set on open); the
//! PostgreSQL schema is exercised by the production-shaped migration run.

use ah_local_db::{
    Database, IntendParams, IssuedSvidRow, IssuedSvidStore, LeaseKind, LeaseStore, SvidSessionScope,
};

const ORG: &str = "org-k2b";

fn row(serial: &str, vm_id: &str) -> IssuedSvidRow {
    IssuedSvidRow {
        serial_hex: serial.to_string(),
        tenant: ORG.to_string(),
        team_id: None,
        owner_user_id: None,
        project: None,
        vm_id: vm_id.to_string(),
        spiffe_id: format!("spiffe://ah.local/ah/executor/{vm_id}"),
        issued_at: 100,
        expires_at: 4_000_000_000,
        revoked_at: None,
        session: None,
        managed: None,
    }
}

#[tokio::test]
async fn a_session_scoped_issuance_round_trips_its_deadline() {
    let db = Database::open_in_memory().await.unwrap();
    let store = IssuedSvidStore::new(db.pool());
    let session = IssuedSvidRow {
        session: Some(SvidSessionScope {
            session_id: "session-1".to_string(),
            lease_id: Some("lease-1".to_string()),
            deadline: Some(1_900_000_000),
        }),
        ..row("b1", "session-vm")
    };
    for issued in [&session, &row("c1", "byo")] {
        store.record_issued(issued).await.expect("record");
        assert_eq!(
            store.get_by_serial(&issued.serial_hex).await.unwrap().as_ref(),
            Some(issued),
            "the row reads back as written"
        );
    }
}

/// Only a session-scoped identity carries a deadline.
#[tokio::test]
async fn the_schema_refuses_a_deadline_on_an_executor_scoped_row() {
    let db = Database::open_in_memory().await.unwrap();
    let insert = |scope: &'static str, session_id: Option<&'static str>| {
        let pool = db.pool().clone();
        async move {
            sqlx::query(
                "INSERT INTO issued_svids (serial_hex, tenant, vm_id, spiffe_id, issued_at, \
                 expires_at, scope, session_id, session_deadline) \
                 VALUES (?, 'org-k2b', 'vm-raw', 'spiffe://x', 1, 2, ?, ?, 123)",
            )
            .bind(format!("raw-{scope}"))
            .bind(scope)
            .bind(session_id)
            .execute(&pool)
            .await
            .map(|_| ())
        }
    };
    assert!(
        insert("executor", None).await.is_err(),
        "the schema must refuse a deadline on an executor-scoped row"
    );
    insert("session", Some("s1")).await.expect("a session-scoped row may carry one");
}

fn lease(lease_id: &str, expires_at: Option<String>) -> IntendParams {
    IntendParams {
        lease_id: lease_id.to_string(),
        org_id: ORG.to_string(),
        team_id: None,
        orchestrator: "aws-ec2".to_string(),
        lease_kind: LeaseKind::SessionInstance,
        session_id: Some(format!("session-{lease_id}")),
        session_group_id: None,
        shard_id: None,
        region: None,
        attributes: None,
        expires_at,
    }
}

#[tokio::test]
async fn a_lease_records_its_deadline_and_one_without_takes_the_maximum_lifetime() {
    let db = Database::open_in_memory().await.unwrap();
    let store = LeaseStore::new(db.pool());
    let deadline = ah_local_db::unix_to_lease_timestamp(1_900_000_000);
    store.intend(&lease("with", Some(deadline.clone()))).await.unwrap();
    store.intend(&lease("without", None)).await.unwrap();

    let with = store.get("with").await.unwrap().unwrap();
    assert_eq!(with.expires_at.as_deref(), Some(deadline.as_str()));
    assert_eq!(
        ah_local_db::session_instance_deadline(&with, 60).map(|at| at.timestamp()),
        Some(1_900_000_000),
        "a recorded deadline wins over the maximum lifetime"
    );
    let without = store.get("without").await.unwrap().unwrap();
    assert_eq!(without.expires_at, None);
    let created = chrono::DateTime::parse_from_rfc3339(&without.created_at).unwrap().timestamp();
    assert_eq!(
        ah_local_db::session_instance_deadline(&without, 3_600).map(|at| at.timestamp()),
        Some(created + 3_600)
    );
    let mut host = without.clone();
    host.lease_kind = LeaseKind::ManagedExecutorHost;
    assert_eq!(
        ah_local_db::session_instance_deadline(&host, 3_600),
        None,
        "a host has none"
    );
}

#[tokio::test]
async fn revoking_a_leases_identities_revokes_exactly_its_svids() {
    let db = Database::open_in_memory().await.unwrap();
    let store = IssuedSvidStore::new(db.pool());
    for (serial, lease_id) in [("l1", "lease-a"), ("l2", "lease-a"), ("l3", "lease-b")] {
        store
            .record_issued(&IssuedSvidRow {
                session: Some(SvidSessionScope {
                    session_id: format!("session-{lease_id}"),
                    lease_id: Some(lease_id.to_string()),
                    deadline: None,
                }),
                ..row(serial, &format!("vm-{lease_id}"))
            })
            .await
            .unwrap();
    }
    let mut conn = db.pool().acquire().await.unwrap();
    assert_eq!(
        IssuedSvidStore::revoke_by_lease_on(&mut conn, None, "lease-a", 500)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        IssuedSvidStore::revoke_by_lease_on(&mut conn, Some("another-org"), "lease-b", 500)
            .await
            .unwrap(),
        0,
        "a tenant-qualified revocation never reaches another organization's rows"
    );
    drop(conn);
    for (serial, revoked) in [("l1", true), ("l2", true), ("l3", false)] {
        assert_eq!(
            store.get_by_serial(serial).await.unwrap().unwrap().revoked_at.is_some(),
            revoked,
            "{serial}"
        );
    }
}
