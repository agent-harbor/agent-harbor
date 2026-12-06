// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session connector record store (platform
//! `specs/Third-Party-Web-Integration.md` § "Department SaaS connector hosts
//! through the out-of-uid broker", rule 5 and decision 21: "a second
//! registration for the same session is refused, and no request updates or
//! deletes it while the session lives"; migration
//! `20261205001000_session_connector_records`) on both database backends.
//!
//! What it proves: a session's record is written once and read back as
//! written; a second insert for the same session, with other content and even
//! from another organization, is refused and changes nothing; of many
//! concurrent first inserts exactly one is written; the database itself
//! refuses a trust class it does not know; every read is scoped to the
//! organization; and the record survives closing and reopening the database.
//!
//! # Mocks
//!
//! None. Every scenario runs against the real migrated schema, on a SQLite
//! file and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided by
//! the ephemeral cluster of `scripts/with-ephemeral-postgres.sh`): its absence
//! fails the test rather than skipping half of it. Each scenario uses fresh
//! session ids and organizations, so scenarios sharing the cluster's database
//! never see each other's rows.

#[path = "support/test_log.rs"]
mod test_log;

use std::path::Path;

use ah_local_db::{
    Database, PoolConfig, PostgresConfig, RecordInsert, SessionConnectorRecordRow,
    SessionConnectorRecordStore, SslMode,
};
use test_log::TestLog;

async fn open_sqlite(path: &Path) -> Database {
    Database::open_sqlite_path(path, &PoolConfig::default())
        .await
        .expect("open SQLite")
}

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

fn record(session: &str, org: &str, trust_class: &str, grant: bool) -> SessionConnectorRecordRow {
    SessionConnectorRecordRow {
        session_id: session.to_string(),
        org_id: org.to_string(),
        trust_class: trust_class.to_string(),
        third_party_grant: grant,
        bindings: format!(
            r#"[{{"connector":"ledger","service":"ledger","credential":"{session}-key","manifest_hosts":["api.ledger.test"],"kind":"executor_credential"}}]"#
        ),
    }
}

/// Written once; a second registration with other content, from the same and
/// from another organization, is refused and the first stays.
async fn second_insert_is_refused(log: &mut TestLog, db: &Database) {
    let store = SessionConnectorRecordStore::for_database(db);
    let org = fresh("org-");
    let session = fresh("session-");
    let first = record(&session, &org, "third-party-no-store", true);
    assert_eq!(
        store.insert(&first).await.expect("insert"),
        RecordInsert::Inserted
    );
    assert_eq!(
        store.load(&org, &session).await.expect("load").as_ref(),
        Some(&first)
    );

    let mut trusted = record(&session, &org, "trusted-local", false);
    trusted.bindings = "[]".to_string();
    assert_eq!(
        store.insert(&trusted).await.expect("second insert"),
        RecordInsert::AlreadyRegistered,
        "a second registration must be refused"
    );
    let other_org = fresh("org-");
    let elsewhere = record(&session, &other_org, "trusted-local", false);
    assert_eq!(
        store.insert(&elsewhere).await.expect("insert from another org"),
        RecordInsert::AlreadyRegistered
    );
    let after = store.load(&org, &session).await.expect("load");
    log.record(format!("after two refused registrations: {after:?}"));
    assert_eq!(
        after.as_ref(),
        Some(&first),
        "the first record is unchanged"
    );
    assert_eq!(
        store.load(&other_org, &session).await.expect("load"),
        None,
        "a read is scoped to the organization"
    );
    assert_eq!(
        store.load(&org, &fresh("session-")).await.expect("load"),
        None,
        "a session that never registered has no record"
    );
}

/// Of many concurrent first registrations exactly one is written.
async fn concurrent_inserts_write_one(log: &mut TestLog, db: &Database) {
    let org = fresh("org-");
    let session = fresh("session-");
    let mut tasks = Vec::new();
    for index in 0..8 {
        let pool = db.pool().clone();
        let mut row = record(&session, &org, "trusted-local", false);
        row.bindings = format!("[\"writer-{index}\"]");
        tasks.push(tokio::spawn(async move {
            (
                index,
                SessionConnectorRecordStore::new(&pool).insert(&row).await.expect("insert"),
            )
        }));
    }
    let mut winners = Vec::new();
    for task in tasks {
        let (index, outcome) = task.await.expect("join");
        if outcome == RecordInsert::Inserted {
            winners.push(index);
        }
    }
    log.record(format!("winners: {winners:?}"));
    assert_eq!(
        winners.len(),
        1,
        "exactly one first registration: {winners:?}"
    );
    let stored = SessionConnectorRecordStore::for_database(db)
        .load(&org, &session)
        .await
        .expect("load")
        .expect("a record");
    assert_eq!(stored.bindings, format!("[\"writer-{}\"]", winners[0]));
}

/// The database refuses a trust class it does not know.
async fn unknown_trust_class_is_refused(db: &Database) {
    let store = SessionConnectorRecordStore::for_database(db);
    let org = fresh("org-");
    let session = fresh("session-");
    let bad = record(&session, &org, "trusted", false);
    assert!(store.insert(&bad).await.is_err(), "an unknown trust class");
    assert_eq!(store.load(&org, &session).await.expect("load"), None);
}

async fn all(log: &mut TestLog, db: &Database) {
    second_insert_is_refused(log, db).await;
    concurrent_inserts_write_one(log, db).await;
    unknown_trust_class_is_refused(db).await;
}

#[tokio::test]
async fn session_connector_record_store_on_sqlite() {
    let mut log = TestLog::new("session-connector-records-sqlite");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.sqlite");
    let db = open_sqlite(&path).await;
    all(&mut log, &db).await;
    let org = fresh("org-");
    let session = fresh("session-");
    let row = record(&session, &org, "third-party-no-store", true);
    SessionConnectorRecordStore::for_database(&db)
        .insert(&row)
        .await
        .expect("insert");
    db.pool().close().await;
    drop(db);
    let reopened = open_sqlite(&path).await;
    assert_eq!(
        SessionConnectorRecordStore::for_database(&reopened)
            .load(&org, &session)
            .await
            .expect("load"),
        Some(row)
    );
}

#[tokio::test]
async fn session_connector_record_store_on_postgres() {
    let mut log = TestLog::new("session-connector-records-postgres");
    let db = open_postgres().await;
    all(&mut log, &db).await;
    let org = fresh("org-");
    let session = fresh("session-");
    let row = record(&session, &org, "third-party-no-store", true);
    SessionConnectorRecordStore::for_database(&db)
        .insert(&row)
        .await
        .expect("insert");
    db.pool().close().await;
    drop(db);
    let reopened = open_postgres().await;
    assert_eq!(
        SessionConnectorRecordStore::for_database(&reopened)
            .load(&org, &session)
            .await
            .expect("load"),
        Some(row)
    );
}
