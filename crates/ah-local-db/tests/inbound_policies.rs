// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The inbound agent policy store (`specs/Inbound-Agent-Policies.md` § "Data
//! Model"; migration `20261217100000_inbound_agent_policies`) on both database
//! backends.
//!
//! What it proves: a policy is stored at version 1 and read back as written,
//! wildcards and all; a name is used once per organization, and the same name
//! in another organization is a different policy; an edit is a
//! compare-and-swap on the version it read, and bumps it (a stale edit does
//! nothing); seeding writes each missing policy once, however often it runs; a
//! built-in is never deleted, an ordinary policy is; and every read is scoped
//! to the organization.
//!
//! # Mocks
//!
//! None: the real migrated schema, on a SQLite file and on PostgreSQL.
//! PostgreSQL is mandatory (`DATABASE_URL`, from the ephemeral cluster of
//! `scripts/with-ephemeral-postgres.sh`): its absence fails the test rather
//! than skipping half of it. Fresh ids per scenario keep runs apart.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::inbound_policies::{
    InboundPolicyMatchRow, InboundPolicyRow, InboundPolicyStore, PolicyDeletion,
};
use ah_local_db::{Database, PoolConfig, PostgresConfig, SslMode};
use test_log::TestLog;

fn fresh(prefix: &str) -> String {
    format!("{prefix}{}", uuid::Uuid::new_v4().simple())
}

fn policy(org: &str, name: &str, built_in: bool) -> InboundPolicyRow {
    InboundPolicyRow {
        id: fresh("pol-"),
        org_id: org.to_string(),
        name: name.to_string(),
        matching: InboundPolicyMatchRow {
            channel_type: Some("email".to_string()),
            binding_state: Some("unbound".to_string()),
            ..Default::default()
        },
        priority: 0,
        template: r#"{"workspace":"none"}"#.to_string(),
        version: 1,
        built_in,
        created_by: "admin".to_string(),
        updated_at: String::new(),
    }
}

async fn all(log: &mut TestLog, db: &Database) {
    let store = InboundPolicyStore::for_database(db);
    let org = fresh("org-");
    let other = fresh("org-");

    // Stored at version 1, read back as written; wildcards stay NULL.
    let p = policy(&org, "email-unbound", false);
    store.insert(&p).await.unwrap();
    let read = store.get(&org, &p.id).await.unwrap().expect("stored");
    assert_eq!(read.version, 1);
    assert_eq!(read.matching, p.matching);
    assert_eq!(
        read.matching.grant_tier, None,
        "a wildcard reads back as None"
    );
    assert_eq!(read.template, p.template);
    assert!(!read.built_in);
    assert!(!read.updated_at.is_empty());
    assert_eq!(
        store.get(&other, &p.id).await.unwrap(),
        None,
        "scoped to the org"
    );
    log.record("a policy is stored at version 1 and scoped");

    // One name per organization; the same name elsewhere is another policy.
    assert!(
        store.insert(&policy(&org, "email-unbound", false)).await.is_err(),
        "a name is used once per organization"
    );
    store.insert(&policy(&other, "email-unbound", false)).await.unwrap();
    assert_eq!(store.list(&org).await.unwrap().len(), 1);
    assert_eq!(store.list(&other).await.unwrap().len(), 1);
    log.record("names are unique per organization");

    // An edit is a compare-and-swap on the version, and bumps it.
    let wider = InboundPolicyMatchRow {
        channel_type: Some("email".to_string()),
        ..Default::default()
    };
    assert!(
        store
            .update(&org, &p.id, 1, &wider, 5, r#"{"workspace":"ws-1"}"#)
            .await
            .unwrap()
    );
    assert!(
        !store
            .update(&org, &p.id, 1, &wider, 6, r#"{"workspace":"ws-2"}"#)
            .await
            .unwrap(),
        "an edit of a stale version is not written"
    );
    assert!(
        !store.update(&other, &p.id, 2, &wider, 6, "{}").await.unwrap(),
        "an edit is scoped to the org"
    );
    let read = store.get(&org, &p.id).await.unwrap().unwrap();
    assert_eq!((read.version, read.priority), (2, 5));
    assert_eq!(read.matching, wider);
    assert_eq!(read.template, r#"{"workspace":"ws-1"}"#);
    assert_eq!(read.name, "email-unbound", "the name never changes");
    log.record("edits are compare-and-swap and bump the version");

    // Seeding writes each missing policy once.
    let fresh_org = fresh("org-");
    let seeds = vec![
        policy(&fresh_org, "quarantine", true),
        policy(&fresh_org, "trusted-task", true),
    ];
    assert_eq!(store.insert_missing(&seeds).await.unwrap(), 2);
    let again = vec![
        policy(&fresh_org, "quarantine", true),
        policy(&fresh_org, "trusted-task", true),
    ];
    assert_eq!(
        store.insert_missing(&again).await.unwrap(),
        0,
        "a second seed writes nothing"
    );
    let seeded = store.list(&fresh_org).await.unwrap();
    assert_eq!(
        seeded
            .iter()
            .map(|r| (r.name.as_str(), r.built_in, r.version))
            .collect::<Vec<_>>(),
        [("quarantine", true, 1), ("trusted-task", true, 1)]
    );
    assert_eq!(seeded[0].id, seeds[0].id, "the first seed's rows stay");
    log.record("seeding is idempotent");

    // A built-in is never deleted; an ordinary policy is, once.
    let quarantine = &seeded[0];
    assert_eq!(
        store.delete(&fresh_org, &quarantine.id).await.unwrap(),
        PolicyDeletion::BuiltIn
    );
    assert!(store.get(&fresh_org, &quarantine.id).await.unwrap().is_some());
    assert_eq!(
        store.delete(&other, &p.id).await.unwrap(),
        PolicyDeletion::NotFound,
        "scoped"
    );
    assert_eq!(
        store.delete(&org, &p.id).await.unwrap(),
        PolicyDeletion::Deleted
    );
    assert_eq!(
        store.delete(&org, &p.id).await.unwrap(),
        PolicyDeletion::NotFound
    );
    log.record("built-ins are never deleted");
}

#[tokio::test]
async fn inbound_policy_store_on_sqlite() {
    let mut log = TestLog::new("inbound-policies-sqlite");
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open_sqlite_path(&dir.path().join("local.sqlite"), &PoolConfig::default())
        .await
        .expect("open SQLite");
    all(&mut log, &db).await;
}

#[tokio::test]
async fn inbound_policy_store_on_postgres() {
    let mut log = TestLog::new("inbound-policies-postgres");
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
