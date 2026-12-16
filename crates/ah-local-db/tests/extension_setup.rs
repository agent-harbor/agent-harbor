// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Extension setup store (`specs/Extensions.md` § "The setup plan and its
//! operations"; migration `20261216130000_extension_setup`) on both database
//! backends.
//!
//! What it proves: a plan is stored pending and read back as written; a state
//! move is a compare-and-swap (a second, stale move does nothing); records
//! come back in plan order with an absent before-value told apart from a JSON
//! `null`; one index is recorded once; a revert marks a record reverted or
//! left with its reason, once; and every read is scoped to the organization.
//!
//! # Mocks
//!
//! None: the real migrated schema, on a SQLite file and on PostgreSQL.
//! PostgreSQL is mandatory (`DATABASE_URL`, from the ephemeral cluster of
//! `scripts/with-ephemeral-postgres.sh`): its absence fails the test rather
//! than skipping half of it. Fresh ids per scenario keep runs apart.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::{
    Database, ExtensionSetupStore, PoolConfig, PostgresConfig, SetupPlanRow, SetupPlanState,
    SetupRecordRow, SslMode,
};
use test_log::TestLog;

fn fresh(prefix: &str) -> String {
    format!("{prefix}{}", uuid::Uuid::new_v4().simple())
}

fn plan(org: &str) -> SetupPlanRow {
    SetupPlanRow {
        plan_id: fresh("plan-"),
        org_id: org.to_string(),
        extension: "toy".to_string(),
        operations: r#"[{"kind":"state_file","path":"a","contents":"1"}]"#.to_string(),
        plan_hash: "h".repeat(64),
        approval_request_id: None,
        state: SetupPlanState::Pending,
        requested_by: "session-1".to_string(),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

fn record(plan_id: &str, index: i64, before: Option<&str>) -> SetupRecordRow {
    SetupRecordRow {
        plan_id: plan_id.to_string(),
        op_index: index,
        operation: "{}".to_string(),
        target: format!("state file {index}"),
        before_value: before.map(str::to_string),
        after_value: format!("\"after-{index}\""),
        applied_at: String::new(),
        reverted_at: None,
        left_reason: None,
    }
}

async fn all(log: &mut TestLog, db: &Database) {
    let store = ExtensionSetupStore::for_database(db);
    let org = fresh("org-");
    let p = plan(&org);
    store.create_plan(&p).await.unwrap();
    let read = store.plan(&org, &p.plan_id).await.unwrap().expect("stored");
    assert_eq!(read.state, SetupPlanState::Pending);
    assert_eq!(read.operations, p.operations);
    assert!(!read.created_at.is_empty());
    assert_eq!(
        store.plan(&fresh("org-"), &p.plan_id).await.unwrap(),
        None,
        "scoped to the org"
    );
    store.set_approval_request(&org, &p.plan_id, "req-1").await.unwrap();
    assert_eq!(
        store
            .plan(&org, &p.plan_id)
            .await
            .unwrap()
            .unwrap()
            .approval_request_id
            .as_deref(),
        Some("req-1")
    );
    log.record("a plan is stored and scoped");

    // A state move is a compare-and-swap.
    assert!(
        store
            .transition(
                &org,
                &p.plan_id,
                SetupPlanState::Pending,
                SetupPlanState::Approved
            )
            .await
            .unwrap()
    );
    assert!(
        !store
            .transition(
                &org,
                &p.plan_id,
                SetupPlanState::Pending,
                SetupPlanState::Rejected
            )
            .await
            .unwrap()
    );
    assert_eq!(
        store.plan(&org, &p.plan_id).await.unwrap().unwrap().state,
        SetupPlanState::Approved
    );
    log.record("state moves are compare-and-swap");

    // Records: plan order, absent vs JSON null, one per index.
    store.record_applied(&org, &record(&p.plan_id, 1, Some("null"))).await.unwrap();
    store.record_applied(&org, &record(&p.plan_id, 0, None)).await.unwrap();
    assert!(
        store.record_applied(&org, &record(&p.plan_id, 0, None)).await.is_err(),
        "an index is recorded once"
    );
    let records = store.records(&org, &p.plan_id).await.unwrap();
    assert_eq!(
        records.iter().map(|r| r.op_index).collect::<Vec<_>>(),
        [0, 1]
    );
    assert_eq!(records[0].before_value, None);
    assert_eq!(records[1].before_value.as_deref(), Some("null"));
    assert!(store.records(&fresh("org-"), &p.plan_id).await.unwrap().is_empty());
    log.record("records in plan order");

    // A revert marks each record once.
    store.mark_reverted(&org, &p.plan_id, 1, None).await.unwrap();
    store.mark_reverted(&org, &p.plan_id, 0, Some("changed since")).await.unwrap();
    store.mark_reverted(&org, &p.plan_id, 0, None).await.unwrap();
    let records = store.records(&org, &p.plan_id).await.unwrap();
    assert!(records.iter().all(|r| r.reverted_at.is_some()));
    assert_eq!(
        records[0].left_reason.as_deref(),
        Some("changed since"),
        "a second mark changes nothing"
    );
    assert_eq!(records[1].left_reason, None);

    // Plans of an Extension, newest first.
    let q = plan(&org);
    store.create_plan(&q).await.unwrap();
    let ids: Vec<_> =
        store.plans(&org, "toy").await.unwrap().into_iter().map(|r| r.plan_id).collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&p.plan_id) && ids.contains(&q.plan_id));
    log.record("reverts are marked once");
}

#[tokio::test]
async fn extension_setup_store_on_sqlite() {
    let mut log = TestLog::new("extension-setup-sqlite");
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open_sqlite_path(&dir.path().join("local.sqlite"), &PoolConfig::default())
        .await
        .expect("open SQLite");
    all(&mut log, &db).await;
}

#[tokio::test]
async fn extension_setup_store_on_postgres() {
    let mut log = TestLog::new("extension-setup-postgres");
    let url = std::env::var("DATABASE_URL")
        .expect("DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; refusing a vacuous pass");
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 8,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    let db = Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates");
    all(&mut log, &db).await;
}
