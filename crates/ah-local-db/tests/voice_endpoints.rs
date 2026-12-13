// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The voice endpoint registry store (`specs/Voice-Apps.md` § "Pairing and
//! signed requests"; migration `20261212160000_voice_endpoints`) on both
//! database backends.
//!
//! What it proves: a pinned endpoint is read back by its key and its id as
//! written; a key can be pinned once only, whatever the second row says; the
//! listing and the room change are scoped to the organization; seeing an
//! endpoint records the time; and unpairing deletes the row, so the key is
//! unknown at once and can be paired again.
//!
//! # Mocks
//!
//! None. Every scenario runs against the real migrated schema, on a SQLite
//! file and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided by
//! the ephemeral cluster of `scripts/with-ephemeral-postgres.sh`): its absence
//! fails the test rather than skipping half of it. Each scenario uses fresh
//! ids, keys and organizations, so scenarios sharing the cluster never see
//! each other's rows.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::{
    Database, PinOutcome, PoolConfig, PostgresConfig, SslMode, VoiceEndpointRow, VoiceEndpointStore,
};
use test_log::TestLog;

fn postgres_url() -> String {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
    url
}

async fn open_postgres() -> Database {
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
    Database::open_postgres(&postgres_url(), &config)
        .await
        .expect("postgres opens and migrates")
}

fn fresh(prefix: &str) -> String {
    format!("{prefix}{}", uuid::Uuid::new_v4().simple())
}

fn endpoint(org: &str, name: &str) -> VoiceEndpointRow {
    VoiceEndpointRow {
        endpoint_id: fresh("ep-"),
        org_id: org.to_string(),
        device_name: name.to_string(),
        public_key: fresh("key-"),
        surface: r#"{"kind":"endpoint","mic":true,"speaker":true,"screen":"none"}"#.to_string(),
        room: "kitchen".to_string(),
        paired_at: String::new(),
        last_seen_at: None,
    }
}

async fn all(log: &mut TestLog, db: &Database) {
    let store = VoiceEndpointStore::for_database(db);
    let org = fresh("org-");
    let other_org = fresh("org-");

    // Pinned, then read back by key and by id.
    let row = endpoint(&org, "kitchen-board");
    assert_eq!(store.pin(&row).await.unwrap(), PinOutcome::Pinned);
    let by_key = store.by_key(&row.public_key).await.unwrap().expect("pinned key is found");
    assert_eq!(by_key.endpoint_id, row.endpoint_id);
    assert_eq!(by_key.org_id, org);
    assert_eq!(by_key.surface, row.surface);
    assert_eq!(by_key.room, "kitchen");
    assert!(
        !by_key.paired_at.is_empty(),
        "the database stamps paired_at"
    );
    assert_eq!(by_key.last_seen_at, None);
    assert_eq!(
        store.by_id(&row.endpoint_id).await.unwrap(),
        Some(by_key.clone())
    );
    log.record("pinned and read back");

    // The same key again, under another id and organization: refused.
    let again = VoiceEndpointRow {
        endpoint_id: fresh("ep-"),
        org_id: other_org.clone(),
        ..row.clone()
    };
    assert_eq!(
        store.pin(&again).await.unwrap(),
        PinOutcome::KeyAlreadyPaired
    );
    assert_eq!(store.by_id(&again.endpoint_id).await.unwrap(), None);
    assert_eq!(
        store.by_key(&row.public_key).await.unwrap().unwrap().org_id,
        org
    );
    log.record("a key is pinned once");

    // Scoped listing and room change.
    let second = endpoint(&org, "bedroom-phone");
    store.pin(&second).await.unwrap();
    let foreign = endpoint(&other_org, "their-board");
    store.pin(&foreign).await.unwrap();
    let names: Vec<_> =
        store.list(&org).await.unwrap().into_iter().map(|r| r.device_name).collect();
    assert_eq!(names, ["bedroom-phone", "kitchen-board"]);
    assert!(!store.set_room(&other_org, &row.endpoint_id, "attic").await.unwrap());
    assert!(store.set_room(&org, &row.endpoint_id, "living room").await.unwrap());
    assert_eq!(
        store.by_id(&row.endpoint_id).await.unwrap().unwrap().room,
        "living room"
    );
    log.record("listing and room change are scoped");

    // Seen.
    store.touch(&row.endpoint_id).await.unwrap();
    assert!(store.by_id(&row.endpoint_id).await.unwrap().unwrap().last_seen_at.is_some());

    // Unpairing: another organization cannot; the owner can, and the key is
    // then unknown and can be pinned again.
    assert_eq!(
        store.unpair(&other_org, &row.endpoint_id).await.unwrap(),
        None
    );
    assert!(store.by_key(&row.public_key).await.unwrap().is_some());
    let gone = store.unpair(&org, &row.endpoint_id).await.unwrap().expect("unpaired");
    assert_eq!(gone.endpoint_id, row.endpoint_id);
    assert_eq!(store.by_key(&row.public_key).await.unwrap(), None);
    assert_eq!(store.by_id(&row.endpoint_id).await.unwrap(), None);
    assert_eq!(store.unpair(&org, &row.endpoint_id).await.unwrap(), None);
    let repaired = VoiceEndpointRow {
        endpoint_id: fresh("ep-"),
        ..row.clone()
    };
    assert_eq!(store.pin(&repaired).await.unwrap(), PinOutcome::Pinned);
    log.record("unpairing deletes the key at once");
}

#[tokio::test]
async fn voice_endpoint_store_on_sqlite() {
    let mut log = TestLog::new("voice-endpoints-sqlite");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.sqlite");
    let db = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect("open SQLite");
    all(&mut log, &db).await;
    // The registry survives closing and reopening the database.
    let row = endpoint("org-reopen", "survivor");
    VoiceEndpointStore::for_database(&db).pin(&row).await.unwrap();
    db.pool().close().await;
    let db = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect("reopen SQLite");
    assert!(
        VoiceEndpointStore::for_database(&db)
            .by_key(&row.public_key)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn voice_endpoint_store_on_postgres() {
    let mut log = TestLog::new("voice-endpoints-postgres");
    let db = open_postgres().await;
    all(&mut log, &db).await;
}
