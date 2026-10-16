// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The inbound message API's replay / retry store (`inbound_email_nonces`,
//! `specs/Communication-Channels.md` § "The inbound message API").
//!
//! # Mocks
//!
//! None. Every test runs against the real migrated schema, on a SQLite file
//! and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided by the
//! ephemeral cluster of `scripts/with-ephemeral-postgres.sh`): its absence
//! fails the test rather than skipping half of it. Each test uses fresh key ids,
//! so tests sharing the cluster's database never see each other's rows.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::{
    Database, InboundEmailNonceStore, NonceClaim, NonceState, PoolConfig, PostgresConfig, SslMode,
};
use std::sync::Arc;
use test_log::TestLog;

fn key_id() -> String {
    format!("adapter-{}", uuid::Uuid::new_v4().simple())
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

/// The claim lifecycle: pending duplicates, digest comparison, acceptance,
/// release and expiry.
async fn lifecycle(log: &mut TestLog, db: &Database) {
    let store = InboundEmailNonceStore::new(db.pool());
    let key = key_id();
    let now = 1_760_529_600;
    let expires = now + 300;

    let first = store.claim(&key, "nonce-a", "digest-1", expires, now).await.unwrap();
    log.record(format!("first claim: {first:?}"));
    assert_eq!(first, NonceClaim::Claimed);

    assert_eq!(
        store.claim(&key, "nonce-a", "digest-1", expires, now).await.unwrap(),
        NonceClaim::Duplicate {
            state: NonceState::Pending,
            same_request: true
        },
        "a concurrent retry sees the in-flight claim"
    );
    assert_eq!(
        store.claim(&key, "nonce-a", "digest-2", expires, now).await.unwrap(),
        NonceClaim::Duplicate {
            state: NonceState::Pending,
            same_request: false
        },
        "a reused nonce on different content is told apart"
    );

    store.mark_accepted(&key, "nonce-a").await.unwrap();
    store.release(&key, "nonce-a").await.unwrap();
    assert_eq!(
        store.claim(&key, "nonce-a", "digest-1", expires, now + 10).await.unwrap(),
        NonceClaim::Duplicate {
            state: NonceState::Accepted,
            same_request: true
        },
        "release never frees an accepted nonce"
    );

    // Another adapter key has its own nonce space.
    let other = key_id();
    assert_eq!(
        store.claim(&other, "nonce-a", "digest-9", expires, now).await.unwrap(),
        NonceClaim::Claimed
    );

    // Releasing a pending claim lets the retry claim it again.
    assert_eq!(
        store.claim(&key, "nonce-b", "digest-3", expires, now).await.unwrap(),
        NonceClaim::Claimed
    );
    store.release(&key, "nonce-b").await.unwrap();
    assert_eq!(
        store.claim(&key, "nonce-b", "digest-3", expires, now).await.unwrap(),
        NonceClaim::Claimed,
        "a released nonce is free again"
    );

    // Expiry: at `expires` the row is still live; past it the row is pruned
    // and the nonce can be claimed afresh.
    assert!(matches!(
        store.claim(&key, "nonce-a", "digest-1", expires, expires).await.unwrap(),
        NonceClaim::Duplicate { .. }
    ));
    assert_eq!(
        store
            .claim(&key, "nonce-a", "digest-1", expires + 400, expires + 1)
            .await
            .unwrap(),
        NonceClaim::Claimed,
        "an expired claim is pruned"
    );
}

/// Concurrent claims of one nonce: exactly one wins.
async fn concurrent_claims(log: &mut TestLog, db: Arc<Database>) {
    let key = key_id();
    let now = 1_760_529_600;
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let db = Arc::clone(&db);
        let key = key.clone();
        tasks.push(tokio::spawn(async move {
            InboundEmailNonceStore::new(db.pool())
                .claim(&key, "shared", "digest", now + 300, now)
                .await
        }));
    }
    let mut claimed = 0;
    for task in tasks {
        let outcome = task.await.expect("join").expect("claim");
        log.record(format!("concurrent outcome: {outcome:?}"));
        if outcome == NonceClaim::Claimed {
            claimed += 1;
        }
    }
    assert_eq!(claimed, 1, "exactly one concurrent claim wins");
}

#[tokio::test]
async fn inbound_email_nonce_store_sqlite() {
    let mut log = TestLog::new("inbound_email_nonce_store_sqlite");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = open_sqlite(&dir.path().join("nonces.db")).await;
    lifecycle(&mut log, &db).await;
    concurrent_claims(&mut log, Arc::new(db)).await;
}

#[tokio::test]
async fn inbound_email_nonce_store_postgres() {
    let mut log = TestLog::new("inbound_email_nonce_store_postgres");
    let db = open_postgres().await;
    lifecycle(&mut log, &db).await;
    concurrent_claims(&mut log, Arc::new(db)).await;
}
