// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Each organization's owner grants record (`specs/Extensions.md`
//! § "Capability-bearing parts and grants"; migration
//! `20261127000300_extension_owner_grants`): a write names the generation it
//! read and is refused, changing nothing, when the record moved; records of
//! two organizations are independent.
//!
//! # Mocks
//!
//! None. The test runs against the real migrated schema, on a SQLite file and
//! on PostgreSQL (`DATABASE_URL`, provided by the `just test-*` recipes'
//! ephemeral cluster; its absence fails the test rather than skipping half of
//! it). Each run uses fresh organization ids.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::{Database, ExtensionOwnerGrantsStore, PoolConfig, PostgresConfig, SslMode};
use serde_json::json;
use test_log::TestLog;

async fn open_postgres() -> Database {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the `just test-*` recipes provide; \
         refusing a vacuous pass",
    );
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 4,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates")
}

async fn exercise(log: &mut TestLog, db: &Database) {
    let store = ExtensionOwnerGrantsStore::for_database(db);
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let org = format!("org-{nonce}");
    let other = format!("other-{nonce}");

    assert_eq!(store.load(&org).await.expect("load"), None);

    // The first write expects generation 0, the record never written.
    let first = json!({ "extensions": { "live-panel": { "installed": { "revision": "a" } } } });
    let pins = vec!["extensions.live-panel.installed".to_string()];
    assert!(store.commit(&org, 0, &first, &pins, Some("admin")).await.expect("insert"));
    let record = store.load(&org).await.expect("load").expect("written");
    log.record(format!("after insert: {record:?}"));
    assert_eq!(record.generation, 1);
    assert_eq!(record.document, first);
    assert_eq!(record.enforced, pins);
    assert_eq!(record.updated_by.as_deref(), Some("admin"));

    // A second "first write" lost the race and changes nothing.
    let stale = json!({ "extensions": {} });
    assert!(!store.commit(&org, 0, &stale, &[], None).await.expect("stale insert"));
    assert_eq!(
        store.load(&org).await.expect("load").expect("kept").document,
        first
    );

    // A write at the generation read succeeds and moves the generation.
    let second = json!({ "extensions": { "live-panel": { "installed": { "revision": "b" } } } });
    assert!(store.commit(&org, 1, &second, &pins, Some("admin")).await.expect("update"));
    let record = store.load(&org).await.expect("load").expect("written");
    assert_eq!(
        (record.generation, record.document.clone()),
        (2, second.clone())
    );

    // A write at a generation the record moved past changes nothing.
    assert!(!store.commit(&org, 1, &stale, &[], None).await.expect("stale update"));
    assert_eq!(
        store.load(&org).await.expect("load").expect("kept").document,
        second
    );

    // Another organization's record is its own.
    assert_eq!(store.load(&other).await.expect("load"), None);
    assert!(store.commit(&other, 0, &stale, &[], None).await.expect("insert other"));
    assert_eq!(
        store.load(&org).await.expect("load").expect("kept").document,
        second
    );
    let orgs = store.org_ids().await.expect("org ids");
    log.record(format!("org ids: {orgs:?}"));
    assert!(orgs.contains(&org) && orgs.contains(&other));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_grants_records_compare_and_swap_on_both_backends() {
    let mut log = TestLog::new("owner_grants_records_compare_and_swap_on_both_backends");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = Database::open_sqlite_path(&dir.path().join("db.sqlite"), &PoolConfig::default())
        .await
        .expect("sqlite");
    exercise(&mut log, &sqlite).await;
    exercise(&mut log, &open_postgres().await).await;
}
