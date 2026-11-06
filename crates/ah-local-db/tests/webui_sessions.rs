// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The persisted WebUI sessions (`webui_sessions`, `specs/WebUI-PRD.md`
//! WSIGN-AREQ3).
//!
//! # Mocks
//!
//! None. Every test runs against the real migrated schema, on a SQLite file
//! and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided by the
//! ephemeral cluster of `scripts/with-ephemeral-postgres.sh`): its absence
//! fails the test rather than skipping half of it. Each test uses fresh digests,
//! so tests sharing the cluster's database never see each other's rows.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::{
    Database, PoolConfig, PostgresConfig, SslMode, WebuiSessionRow, WebuiSessionStore,
};
use test_log::TestLog;

fn digest() -> String {
    format!("{:0>64}", uuid::Uuid::new_v4().simple())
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

fn row(digest: &str, keep: bool, now: i64, expires_at: i64) -> WebuiSessionRow {
    WebuiSessionRow {
        secret_digest: digest.to_string(),
        method: "password".to_string(),
        keep_signed_in: keep,
        created_at: now,
        last_used_at: now,
        expires_at,
    }
}

/// Insert, load, slide, revoke and prune, as the server uses them.
async fn lifecycle(log: &mut TestLog, db: &Database) {
    let store = WebuiSessionStore::new(db.pool());
    let now = 1_762_400_000;
    let (live, kept, gone) = (digest(), digest(), digest());
    store.insert(&row(&live, false, now, now + 3600)).await.unwrap();
    store.insert(&row(&kept, true, now, now + 86_400)).await.unwrap();
    store.insert(&row(&gone, false, now - 7200, now - 1)).await.unwrap();
    assert!(
        store.insert(&row(&live, false, now, now + 3600)).await.is_err(),
        "a digest is recorded once"
    );

    let loaded = store.load_live(now).await.unwrap();
    let mine: Vec<_> = loaded
        .iter()
        .filter(|r| [&live, &kept, &gone].contains(&&r.secret_digest))
        .collect();
    log.record(format!("loaded: {mine:?}"));
    assert_eq!(mine.len(), 2, "the expired row is not loaded");
    assert!(mine.iter().any(|r| r.secret_digest == kept && r.keep_signed_in));

    store.touch(&live, now + 60, now + 3660).await.unwrap();
    let slid = store.load_live(now + 3630).await.unwrap();
    assert!(
        slid.iter().any(|r| r.secret_digest == live
            && r.expires_at == now + 3660
            && r.last_used_at == now + 60),
        "a touch slides the expiry"
    );

    assert!(store.revoke(&live, now + 100).await.unwrap());
    assert!(
        !store.revoke(&live, now + 101).await.unwrap(),
        "revoking twice changes nothing"
    );
    store.touch(&live, now + 200, now + 9999).await.unwrap();
    assert!(
        !store
            .load_live(now + 200)
            .await
            .unwrap()
            .iter()
            .any(|r| r.secret_digest == live),
        "a touch after a revoke does not bring the session back"
    );

    assert!(
        store.prune(now + 300).await.unwrap() >= 2,
        "the revoked and the expired rows go"
    );
    assert!(store.revoke(&live, now + 400).await.is_ok());

    assert!(store.revoke_all(now + 500).await.unwrap() >= 1);
    assert!(
        !store
            .load_live(now + 500)
            .await
            .unwrap()
            .iter()
            .any(|r| r.secret_digest == kept),
        "revoke_all ends every session"
    );
}

#[tokio::test]
async fn webui_session_store_sqlite() {
    let mut log = TestLog::new("webui_session_store_sqlite");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = open_sqlite(&dir.path().join("sessions.db")).await;
    lifecycle(&mut log, &db).await;
}

#[tokio::test]
async fn webui_session_store_postgres() {
    let mut log = TestLog::new("webui_session_store_postgres");
    let db = open_postgres().await;
    lifecycle(&mut log, &db).await;
}
