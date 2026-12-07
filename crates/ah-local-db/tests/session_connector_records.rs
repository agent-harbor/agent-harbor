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
//! written; a second insert for the same session, with other content, is
//! refused and changes nothing; of many concurrent first inserts exactly one
//! is written; the database itself refuses a trust class it does not know;
//! every read is scoped to the organization; and the record survives closing
//! and reopening the database.
//!
//! The records are keyed by organization and session (migration
//! `20261206000100_session_registration_tokens`): another organization's
//! record for the same session id is its own row, so it can neither take the
//! owning organization's place nor leave the owning organization without one.
//!
//! The registration tokens (rule 5 and decision 21: "one random token per
//! session, valid for one registration of that session only … The server
//! accepts the token once and erases it"): a token registers its session once,
//! in the organization it was minted for; it is spent by any presentation, so
//! it never registers twice; a fresh token for a session that already has a
//! record is refused and changes nothing; a token minted for one session
//! registers nothing for another; and of many concurrent presentations of one
//! token exactly one registers.
//!
//! The re-keying migration keeps every record a database already holds, column
//! for column, and its down migration restores the session-only key with the
//! rows: `the_rekey_migration_keeps_the_records_on_*` apply the real migration
//! files, in order, to a database that holds only E2a's table.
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
    Database, PoolConfig, PostgresConfig, RecordInsert, SessionConnectorRecordContent,
    SessionConnectorRecordRow, SessionConnectorRecordStore, SessionRegistrationTokenStore, SslMode,
    TokenRegistration,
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

/// Written once; a second registration with other content is refused and the
/// first stays. Another organization's record for the same session id is its
/// own row and does not touch the first.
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
    assert_eq!(
        store.load(&other_org, &session).await.expect("load"),
        None,
        "a read is scoped to the organization"
    );
    let elsewhere = record(&session, &other_org, "trusted-local", false);
    assert_eq!(
        store.insert(&elsewhere).await.expect("insert from another org"),
        RecordInsert::Inserted,
        "another organization's record of the same session id is its own row"
    );
    let after = store.load(&org, &session).await.expect("load");
    log.record(format!(
        "after a refused registration and another org's: {after:?}"
    ));
    assert_eq!(
        after.as_ref(),
        Some(&first),
        "the first record is unchanged"
    );
    assert_eq!(
        store.load(&other_org, &session).await.expect("load").as_ref(),
        Some(&elsewhere),
        "each organization reads its own record"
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

fn content(trust_class: &str, grant: bool, marker: &str) -> SessionConnectorRecordContent {
    SessionConnectorRecordContent {
        trust_class: trust_class.to_string(),
        third_party_grant: grant,
        bindings: format!("[\"{marker}\"]"),
    }
}

fn token_hash() -> String {
    fresh("hash-")
}

/// A token registers its session once, in the organization it was minted for,
/// and is spent: presented again it is unknown and the record is unchanged.
async fn a_token_registers_its_session_once(log: &mut TestLog, db: &Database) {
    let tokens = SessionRegistrationTokenStore::for_database(db);
    let records = SessionConnectorRecordStore::for_database(db);
    let org = fresh("org-");
    let session = fresh("session-");
    let hash = token_hash();
    tokens.issue(&org, &session, &hash).await.expect("issue");
    assert_eq!(
        records.load(&org, &session).await.expect("load"),
        None,
        "minting a token registers nothing"
    );
    let first = content("third-party-no-store", true, "first");
    assert_eq!(
        tokens.register(&hash, &session, &first).await.expect("register"),
        TokenRegistration::Registered {
            org_id: org.clone()
        }
    );
    let stored = records.load(&org, &session).await.expect("load").expect("a record");
    assert_eq!(
        (
            stored.trust_class.as_str(),
            stored.third_party_grant,
            stored.bindings.as_str()
        ),
        ("third-party-no-store", true, "[\"first\"]")
    );
    let again = tokens
        .register(&hash, &session, &content("trusted-local", false, "again"))
        .await
        .expect("register again");
    log.record(format!("the spent token presented again: {again:?}"));
    assert_eq!(again, TokenRegistration::UnknownToken, "the token is spent");
    assert_eq!(
        records.load(&org, &session).await.expect("load").expect("a record"),
        stored,
        "the record is unchanged"
    );
}

/// A fresh token for a session that already has a record is spent and
/// refused, and the record is unchanged.
async fn a_fresh_token_for_a_registered_session_changes_nothing(db: &Database) {
    let tokens = SessionRegistrationTokenStore::for_database(db);
    let records = SessionConnectorRecordStore::for_database(db);
    let org = fresh("org-");
    let session = fresh("session-");
    let (first_hash, second_hash) = (token_hash(), token_hash());
    tokens.issue(&org, &session, &first_hash).await.expect("issue");
    assert_eq!(
        tokens
            .register(
                &first_hash,
                &session,
                &content("third-party-no-store", true, "first")
            )
            .await
            .expect("register"),
        TokenRegistration::Registered {
            org_id: org.clone()
        }
    );
    let stored = records.load(&org, &session).await.expect("load");
    tokens.issue(&org, &session, &second_hash).await.expect("issue a second token");
    assert_eq!(
        tokens
            .register(
                &second_hash,
                &session,
                &content("trusted-local", false, "second")
            )
            .await
            .expect("register"),
        TokenRegistration::AlreadyRegistered {
            org_id: org.clone()
        }
    );
    assert_eq!(records.load(&org, &session).await.expect("load"), stored);
    assert_eq!(
        tokens
            .register(
                &second_hash,
                &session,
                &content("trusted-local", false, "third")
            )
            .await
            .expect("register"),
        TokenRegistration::UnknownToken,
        "the refused token is spent too"
    );
}

/// A token minted for one session registers nothing for another, and is
/// spent by the attempt.
async fn a_token_registers_no_other_session(db: &Database) {
    let tokens = SessionRegistrationTokenStore::for_database(db);
    let records = SessionConnectorRecordStore::for_database(db);
    let org = fresh("org-");
    let (minted_for, other) = (fresh("session-"), fresh("session-"));
    let hash = token_hash();
    tokens.issue(&org, &minted_for, &hash).await.expect("issue");
    assert_eq!(
        tokens
            .register(&hash, &other, &content("trusted-local", false, "other"))
            .await
            .expect("register"),
        TokenRegistration::NotThisSession
    );
    assert_eq!(records.load(&org, &other).await.expect("load"), None);
    assert_eq!(records.load(&org, &minted_for).await.expect("load"), None);
    assert_eq!(
        tokens
            .register(&hash, &minted_for, &content("trusted-local", false, "late"))
            .await
            .expect("register"),
        TokenRegistration::UnknownToken,
        "presented once, the token is spent"
    );
    assert_eq!(
        tokens
            .register(
                &token_hash(),
                &other,
                &content("trusted-local", false, "never")
            )
            .await
            .expect("register"),
        TokenRegistration::UnknownToken,
        "a token never minted registers nothing"
    );
}

/// Another organization that registers the same session id first, with a
/// token of its own, does not take the owning organization's record: the
/// owner's token still registers, and each organization reads its own.
async fn another_organization_cannot_take_a_sessions_record(log: &mut TestLog, db: &Database) {
    let tokens = SessionRegistrationTokenStore::for_database(db);
    let records = SessionConnectorRecordStore::for_database(db);
    let (owner, intruder) = (fresh("org-"), fresh("org-"));
    let session = fresh("session-");
    let (owner_hash, intruder_hash) = (token_hash(), token_hash());
    tokens.issue(&owner, &session, &owner_hash).await.expect("issue");
    tokens.issue(&intruder, &session, &intruder_hash).await.expect("issue");
    assert_eq!(
        tokens
            .register(
                &intruder_hash,
                &session,
                &content("trusted-local", false, "intruder")
            )
            .await
            .expect("register"),
        TokenRegistration::Registered {
            org_id: intruder.clone()
        }
    );
    assert_eq!(
        tokens
            .register(
                &owner_hash,
                &session,
                &content("third-party-no-store", true, "owner")
            )
            .await
            .expect("register"),
        TokenRegistration::Registered {
            org_id: owner.clone()
        },
        "the owner's registration is not refused by another organization's"
    );
    let owners = records.load(&owner, &session).await.expect("load").expect("a record");
    log.record(format!("the owner's record: {owners:?}"));
    assert_eq!(
        (
            owners.trust_class.as_str(),
            owners.third_party_grant,
            owners.bindings.as_str()
        ),
        ("third-party-no-store", true, "[\"owner\"]")
    );
    let intruders = records.load(&intruder, &session).await.expect("load").expect("a record");
    assert_eq!(intruders.bindings, "[\"intruder\"]");
}

/// Of many concurrent presentations of one token exactly one registers.
async fn concurrent_presentations_of_one_token_register_once(log: &mut TestLog, db: &Database) {
    let org = fresh("org-");
    let session = fresh("session-");
    let hash = token_hash();
    SessionRegistrationTokenStore::for_database(db)
        .issue(&org, &session, &hash)
        .await
        .expect("issue");
    let mut tasks = Vec::new();
    for index in 0..8 {
        let pool = db.pool().clone();
        let (hash, session) = (hash.clone(), session.clone());
        tasks.push(tokio::spawn(async move {
            let outcome = SessionRegistrationTokenStore::new(&pool)
                .register(
                    &hash,
                    &session,
                    &content("trusted-local", false, &format!("w{index}")),
                )
                .await
                .expect("register");
            (index, outcome)
        }));
    }
    let mut winners = Vec::new();
    for task in tasks {
        let (index, outcome) = task.await.expect("join");
        match outcome {
            TokenRegistration::Registered { .. } => winners.push(index),
            TokenRegistration::UnknownToken => {}
            other => panic!("presentation {index}: {other:?}"),
        }
    }
    log.record(format!("token winners: {winners:?}"));
    assert_eq!(winners.len(), 1, "exactly one registration: {winners:?}");
    let stored = SessionConnectorRecordStore::for_database(db)
        .load(&org, &session)
        .await
        .expect("load")
        .expect("a record");
    assert_eq!(stored.bindings, format!("[\"w{}\"]", winners[0]));
}

async fn all(log: &mut TestLog, db: &Database) {
    second_insert_is_refused(log, db).await;
    concurrent_inserts_write_one(log, db).await;
    unknown_trust_class_is_refused(db).await;
    a_token_registers_its_session_once(log, db).await;
    a_fresh_token_for_a_registered_session_changes_nothing(db).await;
    a_token_registers_no_other_session(db).await;
    another_organization_cannot_take_a_sessions_record(log, db).await;
    concurrent_presentations_of_one_token_register_once(log, db).await;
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

/// E2a's migration, then E2b's, as the files the runners apply.
const E2A_UP_SQLITE: &str =
    include_str!("../migrations/20261205001000_session_connector_records.up.sql");
const E2B_UP_SQLITE: &str =
    include_str!("../migrations/20261206000100_session_registration_tokens.up.sql");
const E2B_DOWN_SQLITE: &str =
    include_str!("../migrations/20261206000100_session_registration_tokens.down.sql");
const E2A_UP_POSTGRES: &str =
    include_str!("../migrations/postgres/20261205001000_session_connector_records.up.sql");
const E2B_UP_POSTGRES: &str =
    include_str!("../migrations/postgres/20261206000100_session_registration_tokens.up.sql");
const E2B_DOWN_POSTGRES: &str =
    include_str!("../migrations/postgres/20261206000100_session_registration_tokens.down.sql");

/// The rows the re-keying migration must keep: two sessions in two
/// organizations, both trust classes, both grant values.
const REKEY_ROWS: [(&str, &str, &str, i64, &str, &str); 2] = [
    (
        "session-a",
        "org-1",
        "third-party-no-store",
        1,
        r#"[{"connector":"ledger"}]"#,
        "2026-12-05T10:00:00.000Z",
    ),
    (
        "session-b",
        "org-2",
        "trusted-local",
        0,
        "[]",
        "2026-12-05T11:00:00.000Z",
    ),
];

type RekeyRow = (String, String, String, i64, String, String);

/// `sql` with `?` placeholders numbered for PostgreSQL when `conn` is one.
fn placeholders(conn: &sqlx::AnyConnection, sql: &str) -> String {
    if conn.backend_name() != "PostgreSQL" {
        return sql.to_string();
    }
    let mut numbered = String::new();
    for (index, piece) in sql.split('?').enumerate() {
        if index > 0 {
            numbered.push_str(&format!("${index}"));
        }
        numbered.push_str(piece);
    }
    numbered
}

async fn insert_rekey_row(
    conn: &mut sqlx::AnyConnection,
    (session, org, class, grant, bindings, at): (&str, &str, &str, i64, &str, &str),
) -> Result<(), sqlx::Error> {
    let sql = placeholders(
        conn,
        "INSERT INTO session_connector_records \
            (session_id, org_id, trust_class, third_party_grant, bindings, registered_at) \
         VALUES (?, ?, ?, ?, ?, ?)",
    );
    sqlx::query(&sql)
        .bind(session.to_string())
        .bind(org.to_string())
        .bind(class.to_string())
        .bind(grant)
        .bind(bindings.to_string())
        .bind(at.to_string())
        .execute(&mut *conn)
        .await
        .map(|_| ())
}

async fn read_rekey_rows(conn: &mut sqlx::AnyConnection) -> Vec<RekeyRow> {
    sqlx::query_as(
        "SELECT session_id, org_id, trust_class, third_party_grant, bindings, registered_at \
         FROM session_connector_records ORDER BY session_id, org_id",
    )
    .fetch_all(&mut *conn)
    .await
    .expect("read the records")
}

/// The re-keying migration and its down migration, on a connection where only
/// E2a's migration has been applied: every record is kept, column for column,
/// each way, and each way the key is the one the migration declares.
async fn rekey_keeps_the_records(conn: &mut sqlx::AnyConnection, up: &str, down: &str) {
    let another_orgs = (
        "session-a",
        "org-2",
        "trusted-local",
        0,
        "[]",
        "2026-12-06T00:00:00.000Z",
    );
    let same_orgs = (
        "session-a",
        "org-1",
        "trusted-local",
        0,
        "[]",
        "2026-12-06T00:00:00.000Z",
    );
    for row in REKEY_ROWS {
        insert_rekey_row(conn, row).await.expect("insert a record under E2a's key");
    }
    let expected: Vec<RekeyRow> = REKEY_ROWS
        .iter()
        .map(|(s, o, c, g, b, a)| {
            (
                s.to_string(),
                o.to_string(),
                c.to_string(),
                *g,
                b.to_string(),
                a.to_string(),
            )
        })
        .collect();

    sqlx::raw_sql(up)
        .execute(&mut *conn)
        .await
        .expect("the re-keying migration applies");
    assert_eq!(
        read_rekey_rows(conn).await,
        expected,
        "the re-keying migration keeps every record"
    );
    insert_rekey_row(conn, another_orgs)
        .await
        .expect("another organization's record of the same session id is its own row");
    assert!(
        insert_rekey_row(conn, same_orgs).await.is_err(),
        "a second record of a session in the same organization is refused by the key"
    );
    let delete = placeholders(
        conn,
        "DELETE FROM session_connector_records WHERE session_id = ? AND org_id = ?",
    );
    sqlx::query(&delete)
        .bind("session-a".to_string())
        .bind("org-2".to_string())
        .execute(&mut *conn)
        .await
        .expect("remove the other organization's row, which the old key cannot hold");

    sqlx::raw_sql(down)
        .execute(&mut *conn)
        .await
        .expect("the down migration applies");
    assert_eq!(
        read_rekey_rows(conn).await,
        expected,
        "the down migration keeps every record"
    );
    assert!(
        insert_rekey_row(conn, another_orgs).await.is_err(),
        "the down migration restores the session-only key"
    );
}

#[tokio::test]
async fn the_rekey_migration_keeps_the_records_on_sqlite() {
    use sqlx::Connection as _;
    sqlx::any::install_default_drivers();
    let mut conn = sqlx::AnyConnection::connect("sqlite::memory:").await.expect("open SQLite");
    sqlx::raw_sql(E2A_UP_SQLITE).execute(&mut conn).await.expect("E2a's migration");
    rekey_keeps_the_records(&mut conn, E2B_UP_SQLITE, E2B_DOWN_SQLITE).await;
}

#[tokio::test]
async fn the_rekey_migration_keeps_the_records_on_postgres() {
    use sqlx::Connection as _;
    sqlx::any::install_default_drivers();
    let mut conn = sqlx::AnyConnection::connect(&postgres_url())
        .await
        .expect("connect to PostgreSQL");
    // A schema of this test's own, holding only E2a's table, so the cluster
    // database's migrated tables are neither read nor touched.
    let schema = fresh("e2b_rekey_");
    sqlx::raw_sql(&format!(
        "CREATE SCHEMA {schema}; SET search_path TO {schema}"
    ))
    .execute(&mut conn)
    .await
    .expect("create the test's schema");
    sqlx::raw_sql(E2A_UP_POSTGRES)
        .execute(&mut conn)
        .await
        .expect("E2a's migration");
    rekey_keeps_the_records(&mut conn, E2B_UP_POSTGRES, E2B_DOWN_POSTGRES).await;
    sqlx::raw_sql(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&mut conn)
        .await
        .expect("drop the test's schema");
}
