// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Migration `20261128000300_task_request_extensions_key` on **populated**
//! databases, SQLite and PostgreSQL (Extensions rebrand M5).
//!
//! A task request's per-task Extension overrides moved from the key `extras`
//! to `extensions`, with no read alias, so the migration rewrites every stored
//! request:
//!
//! - a session's `runtime_config` key `extras_request` becomes
//!   `extensions_request`, so relaunching the session keeps its Extensions;
//! - a `task` scheduled task's `task_payload_json.extras` becomes
//!   `task_payload_json.extensions`, so its next fire launches with them.
//!
//! The value and every other key are kept. A document that already holds the
//! new key, a document without the old one, a NULL runtime configuration and
//! a delegated-agent target are all left exactly as they were.
//! The revert (`.down.sql`) restores the old key on every row it moved.
//!
//! Vacuity guards: every seeded row is read back before the upgrade, and the
//! rows the migration should move are shown to carry the old key.
//!
//! No mocks: real SQLite files and the ephemeral PostgreSQL the `just test-*`
//! recipes provide (`DATABASE_URL`).

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::migrations::{
    POSTGRES_MIGRATOR, SQLITE_MIGRATOR, run_postgres_migrations, run_sqlite_migrations,
};
use serde_json::{Value, json};
use sqlx::migrate::Migrator;
use sqlx::postgres::PgConnectOptions;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{AnyConnection, ConnectOptions, Connection, Row};
use std::borrow::Cow;
use std::str::FromStr;
use test_log::TestLog;

const VERSION: i64 = 20261128000300;

const SQLITE_DOWN: &str =
    include_str!("../migrations/20261128000300_task_request_extensions_key.down.sql");
const POSTGRES_DOWN: &str =
    include_str!("../migrations/postgres/20261128000300_task_request_extensions_key.down.sql");

/// The embedded migration set of `migrator` up to, and excluding, `version`.
fn migrations_before(migrator: &Migrator, version: i64) -> Migrator {
    Migrator {
        migrations: Cow::Owned(migrator.iter().filter(|m| m.version < version).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// The request a task was created with, under the old key.
fn old_request() -> Value {
    json!({ "with": ["figma-wireframing", "spec-review@1.2.0"], "without": ["stale"] })
}

/// Seeded sessions: id → runtime_config text (`None` = SQL NULL).
fn session_seeds() -> Vec<(&'static str, Option<String>)> {
    vec![
        // The case the migration exists for: a launched task's request.
        (
            "s-old",
            Some(
                json!({ "extras_request": old_request(), "org_id": "org-a", "allowed_tools": ["Read"] })
                    .to_string(),
            ),
        ),
        // A request stored as unreadable moves as it is.
        (
            "s-unreadable",
            Some(json!({ "extras_request": { "unreadable": "bad shape" } }).to_string()),
        ),
        // Already the new key: untouched.
        (
            "s-new",
            Some(json!({ "extensions_request": { "with": ["kept"] } }).to_string()),
        ),
        // Both keys (nothing writes this): left as it is, not merged.
        (
            "s-both",
            Some(
                json!({ "extras_request": { "with": ["a"] }, "extensions_request": { "with": ["b"] } })
                    .to_string(),
            ),
        ),
        // No request at all, and no runtime configuration.
        ("s-none", Some(json!({ "org_id": "org-a" }).to_string())),
        ("s-null", None),
    ]
}

/// Seeded scheduled tasks: id → target_spec_json.
fn schedule_seeds() -> Vec<(&'static str, Value)> {
    vec![
        (
            "t-old",
            json!({ "kind": "task", "task_payload_json": { "prompt": "nightly", "extras": old_request() } }),
        ),
        (
            "t-new",
            json!({ "kind": "task", "task_payload_json": { "prompt": "p", "extensions": { "with": ["kept"] } } }),
        ),
        (
            "t-none",
            json!({ "kind": "task", "task_payload_json": { "prompt": "no overrides" } }),
        ),
        // Another target kind whose payload merely has a key of that name.
        (
            "t-inbound",
            json!({
                "kind": "delegated_agent_inbound",
                "agent_id": "da-1",
                "scope_key": "k",
                "inbound_payload_json": { "extras": 1 },
                "task_payload_json": { "extras": 2 }
            }),
        ),
    ]
}

async fn seed(connection: &mut AnyConnection, postgres: bool) {
    for (id, runtime_config) in session_seeds() {
        let value = runtime_config.map_or("NULL".to_string(), |text| format!("'{text}'"));
        let statement = format!(
            "INSERT INTO sessions (id, status, started_at, runtime_config) VALUES ('{id}', \
             'completed', '2026-11-01T00:00:00Z', {value})"
        );
        sqlx::query(&statement).execute(&mut *connection).await.expect(&statement);
    }
    // SQLite's scheduled_tasks has no tenant_id column; PostgreSQL's requires it.
    let (tenant_column, tenant_value) = if postgres {
        (", tenant_id", ", 'org-a'")
    } else {
        ("", "")
    };
    for (id, target) in schedule_seeds() {
        let statement = format!(
            "INSERT INTO scheduled_tasks (id, org_id, name, status, schedule_spec_json, \
             target_spec_json, concurrency_policy, misfire_policy_json, history_retention_json, \
             created_at, updated_at{tenant_column}) VALUES ('{id}', 'org-a', '{id}', 'Enabled', \
             '{{}}', '{target}', 'Forbid', '{{}}', '{{}}', '2026-11-01T00:00:00Z', \
             '2026-11-01T00:00:00Z'{tenant_value})"
        );
        sqlx::query(&statement).execute(&mut *connection).await.expect(&statement);
    }
}

/// What the two tables hold: (id, parsed JSON or `None` for NULL), in id order.
type Rows = (Vec<(String, Option<Value>)>, Vec<(String, Value)>);

async fn rows(connection: &mut AnyConnection) -> Rows {
    let mut sessions = Vec::new();
    let sql = "SELECT id, CAST(runtime_config AS TEXT) AS runtime_config FROM sessions ORDER BY id";
    for row in sqlx::query(sql).fetch_all(&mut *connection).await.expect(sql) {
        let id: String = row.try_get("id").expect("id");
        let text: Option<String> = row.try_get("runtime_config").expect("runtime_config");
        sessions.push((
            id,
            text.map(|text| serde_json::from_str(&text).expect("runtime_config JSON")),
        ));
    }
    let mut schedules = Vec::new();
    let sql =
        "SELECT id, CAST(target_spec_json AS TEXT) AS target FROM scheduled_tasks ORDER BY id";
    for row in sqlx::query(sql).fetch_all(&mut *connection).await.expect(sql) {
        let id: String = row.try_get("id").expect("id");
        let text: String = row.try_get("target").expect("target");
        schedules.push((id, serde_json::from_str(&text).expect("target JSON")));
    }
    (sessions, schedules)
}

fn session<'a>(rows: &'a Rows, id: &str) -> &'a Option<Value> {
    &rows.0.iter().find(|r| r.0 == id).unwrap_or_else(|| panic!("no session {id}")).1
}

fn schedule<'a>(rows: &'a Rows, id: &str) -> &'a Value {
    &rows
        .1
        .iter()
        .find(|r| r.0 == id)
        .unwrap_or_else(|| panic!("no scheduled task {id}"))
        .1
}

async fn seed_and_read(connection: &mut AnyConnection, postgres: bool) -> Rows {
    seed(connection, postgres).await;
    let before = rows(connection).await;
    assert_eq!(
        before.0.len(),
        session_seeds().len(),
        "vacuity: every session is read"
    );
    assert_eq!(
        before.1.len(),
        schedule_seeds().len(),
        "vacuity: every schedule is read"
    );
    assert!(
        session(&before, "s-old")
            .as_ref()
            .is_some_and(|c| c.get("extras_request").is_some()),
        "vacuity: the old session key exists before the upgrade"
    );
    assert!(
        schedule(&before, "t-old")["task_payload_json"].get("extras").is_some(),
        "vacuity: the old schedule key exists before the upgrade"
    );
    before
}

fn check_upgraded(log: &mut TestLog, backend: &str, before: &Rows, after: &Rows) {
    log.record(format!("{backend} after: {after:#?}"));
    assert_eq!(
        session(after, "s-old"),
        &Some(
            json!({ "extensions_request": old_request(), "org_id": "org-a", "allowed_tools": ["Read"] })
        ),
        "{backend}: the stored request moves to the new key, other keys kept"
    );
    assert_eq!(
        session(after, "s-unreadable"),
        &Some(json!({ "extensions_request": { "unreadable": "bad shape" } })),
        "{backend}: an unreadable request moves as it is"
    );
    for id in ["s-new", "s-both", "s-none", "s-null"] {
        assert_eq!(
            session(after, id),
            session(before, id),
            "{backend}: session {id} is untouched"
        );
    }
    assert_eq!(
        schedule(after, "t-old"),
        &json!({ "kind": "task", "task_payload_json": { "prompt": "nightly", "extensions": old_request() } }),
        "{backend}: the scheduled request moves to the new key"
    );
    for id in ["t-new", "t-none", "t-inbound"] {
        assert_eq!(
            schedule(after, id),
            schedule(before, id),
            "{backend}: schedule {id} is untouched"
        );
    }
}

fn check_reverted(backend: &str, before: &Rows, reverted: &Rows) {
    for id in ["s-old", "s-unreadable", "s-both", "s-none", "s-null"] {
        assert_eq!(
            session(reverted, id),
            session(before, id),
            "{backend}: session {id} reverts"
        );
    }
    // A row that held only the new key before the upgrade gets the old key
    // back, like every row the upgrade could have moved.
    assert_eq!(
        session(reverted, "s-new"),
        &Some(json!({ "extras_request": { "with": ["kept"] } })),
        "{backend}: the revert renames every new key"
    );
    for id in ["t-old", "t-none", "t-inbound"] {
        assert_eq!(
            schedule(reverted, id),
            schedule(before, id),
            "{backend}: schedule {id} reverts"
        );
    }
}

#[tokio::test]
async fn test_task_request_extensions_key_migration_rewrites_stored_requests() {
    sqlx::any::install_default_drivers();
    let mut log = TestLog::new("task-request-extensions-key-migration");

    // SQLite.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");
    let options = SqliteConnectOptions::new().filename(&path).create_if_missing(true);
    let mut connection = options.connect().await.expect("open sqlite");
    run_sqlite_migrations(
        &mut connection,
        &migrations_before(&SQLITE_MIGRATOR, VERSION),
    )
    .await
    .expect("apply the migrations before the rename");
    connection.close().await.expect("close");
    let url = format!("sqlite://{}?mode=rw", path.display());
    let mut any = AnyConnection::connect(&url).await.expect("open sqlite as any");
    let before = seed_and_read(&mut any, false).await;
    log.record(format!("sqlite before: {before:#?}"));
    any.close().await.expect("close");

    let mut connection = options.connect().await.expect("reopen sqlite");
    run_sqlite_migrations(&mut connection, &SQLITE_MIGRATOR)
        .await
        .expect("upgrade sqlite");
    connection.close().await.expect("close");
    let mut any = AnyConnection::connect(&url).await.expect("open sqlite as any");
    let after = rows(&mut any).await;
    check_upgraded(&mut log, "sqlite", &before, &after);
    let mut tx = any.begin().await.expect("begin");
    sqlx::raw_sql(SQLITE_DOWN).execute(&mut *tx).await.expect("revert sqlite");
    let reverted = rows(&mut tx).await;
    tx.rollback().await.expect("rollback");
    check_reverted("sqlite", &before, &reverted);
    any.close().await.expect("close");

    // PostgreSQL, in a database of its own.
    let admin_url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the `just test-*` recipes provide; \
         refusing a vacuous pass",
    );
    let admin = PgConnectOptions::from_str(&admin_url).expect("parse DATABASE_URL");
    let database = format!("task_request_extensions_{}", uuid::Uuid::new_v4().simple());
    let mut admin_connection = admin.connect().await.expect("connect admin");
    sqlx::query(&format!("CREATE DATABASE {database}"))
        .execute(&mut admin_connection)
        .await
        .expect("create database");
    {
        let options = admin.clone().database(&database);
        let mut connection = options.connect().await.expect("connect");
        run_postgres_migrations(
            &mut connection,
            &migrations_before(&POSTGRES_MIGRATOR, VERSION),
        )
        .await
        .expect("apply the migrations before the rename");
        let pg_url = options.to_url_lossy();
        let mut any = AnyConnection::connect(pg_url.as_str()).await.expect("connect as any");
        let pg_before = seed_and_read(&mut any, true).await;
        assert_eq!(pg_before, before, "the engines hold the same seeded rows");
        run_postgres_migrations(&mut connection, &POSTGRES_MIGRATOR)
            .await
            .expect("upgrade postgres");
        let pg_after = rows(&mut any).await;
        check_upgraded(&mut log, "postgres", &pg_before, &pg_after);
        assert_eq!(pg_after, after, "the engines migrate identically");
        let mut tx = any.begin().await.expect("begin");
        sqlx::raw_sql(POSTGRES_DOWN).execute(&mut *tx).await.expect("revert postgres");
        let pg_reverted = rows(&mut tx).await;
        tx.rollback().await.expect("rollback");
        check_reverted("postgres", &pg_before, &pg_reverted);
        any.close().await.expect("close");
        connection.close().await.expect("close");
    }
    sqlx::query(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .execute(&mut admin_connection)
        .await
        .expect("drop database");
}
