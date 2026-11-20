// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The store of the passkeys people register to confirm themselves on a hosted
//! deployment (`person_passkeys`; `specs/Interactive-Login-Requests.md`
//! APR-AREQ6, the hosted passkey).
//!
//! # Mocks
//!
//! None. Every test runs against the real migrated schema, on a SQLite file
//! and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided by the
//! ephemeral cluster of `scripts/with-ephemeral-postgres.sh`): its absence
//! fails the test rather than skipping half of it. Each test uses fresh
//! organization ids, so tests sharing the cluster's database never see each
//! other's rows. The store runs on a plain pooled connection here; the forced
//! tenant floor the hosted request role adds on PostgreSQL is converged by
//! `ah-migrate` (`REQUEST_SIGNED_TENANT_TABLES`) and checked there.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::{Database, PersonPasskeys, PoolConfig, PostgresConfig, Registered, SslMode};
use test_log::TestLog;

fn org() -> String {
    format!("org-{}", uuid::Uuid::new_v4().simple())
}

async fn open_sqlite(path: &std::path::Path) -> Database {
    Database::open_sqlite_path(path, &PoolConfig::default())
        .await
        .expect("open SQLite")
}

async fn open_postgres() -> Database {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
         refusing a vacuous pass",
    );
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
    Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates")
}

/// Register, list per person, find, the counter's compare-and-set, disabling,
/// and the scoping by organization and person.
async fn passkeys(log: &mut TestLog, db: &Database) {
    let (org_a, org_b) = (org(), org());
    let mut tx = db.pool().acquire().await.unwrap();
    let stored =
        PersonPasskeys::register(tx.as_mut(), &org_a, "alice", "cred-1", "pk-1", 0, "laptop")
            .await
            .unwrap();
    assert_eq!(stored, Registered::Stored);
    // The same credential id again, even for another person, changes nothing.
    let again = PersonPasskeys::register(tx.as_mut(), &org_a, "bob", "cred-1", "pk-x", 9, "phone")
        .await
        .unwrap();
    assert_eq!(again, Registered::AlreadyRegistered);
    assert!(
        PersonPasskeys::register(tx.as_mut(), &org_a, "alice", "", "pk", 0, "x")
            .await
            .is_err(),
        "an empty credential id is refused"
    );

    let listed = PersonPasskeys::list_for_person(tx.as_mut(), &org_a, "alice").await.unwrap();
    log.record(format!("alice's passkeys: {listed:?}"));
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].public_key, "pk-1");
    assert_eq!(listed[0].sign_count, 0);
    assert!(listed[0].is_active());
    assert!(
        PersonPasskeys::list_for_person(tx.as_mut(), &org_a, "bob")
            .await
            .unwrap()
            .is_empty()
    );
    assert!(PersonPasskeys::has_active(tx.as_mut(), &org_a, "alice").await.unwrap());
    assert!(!PersonPasskeys::has_active(tx.as_mut(), &org_a, "bob").await.unwrap());
    assert!(
        PersonPasskeys::find(tx.as_mut(), &org_a, "bob", "cred-1")
            .await
            .unwrap()
            .is_none(),
        "a passkey is found only for the person who registered it"
    );

    // The counter moves only from the value it was read at.
    assert!(
        PersonPasskeys::record_assertion(tx.as_mut(), &org_a, "cred-1", 0, 5)
            .await
            .unwrap()
    );
    assert!(
        !PersonPasskeys::record_assertion(tx.as_mut(), &org_a, "cred-1", 0, 6)
            .await
            .unwrap(),
        "a second assertion verified against the old counter is not recorded"
    );
    let found = PersonPasskeys::find(tx.as_mut(), &org_a, "alice", "cred-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.sign_count, 5);
    assert!(found.last_used_at.is_some());

    // Another organization sees nothing and changes nothing.
    assert!(
        PersonPasskeys::list_for_person(tx.as_mut(), &org_b, "alice")
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !PersonPasskeys::record_assertion(tx.as_mut(), &org_b, "cred-1", 5, 7)
            .await
            .unwrap()
    );
    assert!(!PersonPasskeys::disable(tx.as_mut(), &org_b, "cred-1").await.unwrap());

    // A disabled passkey stays on record but confirms nobody.
    assert!(PersonPasskeys::disable(tx.as_mut(), &org_a, "cred-1").await.unwrap());
    assert!(!PersonPasskeys::disable(tx.as_mut(), &org_a, "cred-1").await.unwrap());
    assert!(!PersonPasskeys::has_active(tx.as_mut(), &org_a, "alice").await.unwrap());
    assert!(
        !PersonPasskeys::record_assertion(tx.as_mut(), &org_a, "cred-1", 5, 6)
            .await
            .unwrap(),
        "a disabled passkey records nothing"
    );
    let found = PersonPasskeys::find(tx.as_mut(), &org_a, "alice", "cred-1")
        .await
        .unwrap()
        .unwrap();
    assert!(!found.is_active());
}

#[tokio::test]
async fn person_passkey_store_sqlite() {
    let mut log = TestLog::new("person_passkey_store_sqlite");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = open_sqlite(&dir.path().join("person-passkeys.db")).await;
    passkeys(&mut log, &db).await;
}

#[tokio::test]
async fn person_passkey_store_postgres() {
    let mut log = TestLog::new("person_passkey_store_postgres");
    let db = open_postgres().await;
    passkeys(&mut log, &db).await;
}
