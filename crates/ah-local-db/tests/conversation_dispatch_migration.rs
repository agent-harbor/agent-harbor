// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Migration `20261017000100_conversation_dispatch_and_binding_budgets` on
//! **populated** databases, SQLite and PostgreSQL (campaign milestone WA5).
//!
//! The migration admits the `conversation` caller kind and adds the
//! caller-owned `binding` column to `execution_contracts`. SQLite cannot
//! change a CHECK constraint in place, so it rebuilds the table: renames it
//! away, creates the final table under the final name, copies the rows in
//! insertion order and drops the old one, recreating the indexes and the
//! immutability triggers. PostgreSQL replaces the constraint and adds the
//! column in place. A rebuild is exactly the kind of statement sequence that
//! loses something quietly, so this test applies every migration before it,
//! seeds admitted contracts (a parent, a child naming it, an idempotent
//! launch), runs the full migration set on the same database and checks
//! that:
//!
//! - every contract keeps every column, its `binding` empty;
//! - the contracts are still immutable: UPDATE and DELETE are refused;
//! - the self-referencing foreign key still holds, and names the rebuilt
//!   table (SQLite keeps no reference to the renamed-away table);
//! - every index is back: a repeated idempotency key, task or session is
//!   refused within an organization;
//! - the new caller kind and the binding column are accepted, an empty
//!   binding refused;
//! - the two new relations accept their rows.
//!
//! The revert (`.down.sql`) is run on the upgraded database: it keeps the
//! contracts, and fails (rather than dropping the row) once a `conversation`
//! contract exists.
//!
//! Vacuity guards: the SQLite runner's connection is asserted to enforce
//! foreign keys, the seeded rows are counted before the upgrade, and the
//! `conversation` caller kind is shown to be refused before the upgrade.
//!
//! No mocks: real SQLite files and the ephemeral PostgreSQL the `just test-*`
//! recipes provide (`DATABASE_URL`).

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::migrations::{
    POSTGRES_MIGRATOR, SQLITE_MIGRATOR, run_postgres_migrations, run_sqlite_migrations,
};
use sqlx::migrate::Migrator;
use sqlx::postgres::PgConnectOptions;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{AnyConnection, ConnectOptions, Connection, Row};
use std::borrow::Cow;
use std::str::FromStr;
use test_log::TestLog;

const VERSION: i64 = 20261017000100;

const SQLITE_DOWN: &str =
    include_str!("../migrations/20261017000100_conversation_dispatch_and_binding_budgets.down.sql");
const POSTGRES_DOWN: &str = include_str!(
    "../migrations/postgres/20261017000100_conversation_dispatch_and_binding_budgets.down.sql"
);

/// The embedded migration set of `migrator` up to, and excluding, `version`.
fn migrations_before(migrator: &Migrator, version: i64) -> Migrator {
    Migrator {
        migrations: Cow::Owned(migrator.iter().filter(|m| m.version < version).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// A digest of the shape the table requires: `sha256:` and 64 hex digits.
fn digest(fill: char) -> String {
    format!("sha256:{}", fill.to_string().repeat(64))
}

/// An `execution_contracts` row; `extra` is `(column, literal)` pairs.
fn contract(org: &str, id: &str, fill: char, kind: &str, rest: &[(&str, &str)]) -> String {
    let mut columns = vec![
        "org_id".to_string(),
        "contract_id".to_string(),
        "digest".to_string(),
        "document".to_string(),
        "origins".to_string(),
        "caller_kind".to_string(),
        "created_at".to_string(),
    ];
    let mut values = vec![
        format!("'{org}'"),
        format!("'{id}'"),
        format!("'{}'", digest(fill)),
        format!("'{{\"schemaVersion\":1,\"profile\":\"{id}\"}}'"),
        "'{}'".to_string(),
        format!("'{kind}'"),
        "'2026-10-16T00:00:00Z'".to_string(),
    ];
    for (column, value) in rest {
        columns.push((*column).to_string());
        values.push((*value).to_string());
    }
    format!(
        "INSERT INTO execution_contracts ({}) VALUES ({})",
        columns.join(", "),
        values.join(", ")
    )
}

/// Admitted contracts in insertion order: a manual task, its sub-session
/// (the child names the parent), and a schedule occurrence with every
/// optional column set.
fn seed() -> Vec<String> {
    vec![
        contract(
            "org-a",
            "ctr_parent",
            'a',
            "manual",
            &[("task_id", "'task-1'"), ("principal", "'alice'")],
        ),
        contract(
            "org-a",
            "ctr_child",
            'b',
            "sub-session",
            &[
                ("task_id", "'task-1'"),
                ("session_id", "'session-2'"),
                ("parent_contract_id", "'ctr_parent'"),
                ("caller_ref", "'implementation'"),
            ],
        ),
        contract(
            "org-a",
            "ctr_schedule",
            'c',
            "schedule",
            &[
                ("team_key", "'team-x'"),
                ("task_id", "'task-3'"),
                ("caller_ref", "'sched/run'"),
                ("idempotency_key", "'scheduled-task-run:run'"),
                ("request_digest", "'sha256:req'"),
                ("principal", "'bob'"),
                ("scope_workspace", "'ws_A'"),
            ],
        ),
    ]
}

/// Every contract, every column as text, in key order.
async fn contract_rows(connection: &mut AnyConnection, with_binding: bool) -> Vec<String> {
    let binding = if with_binding { ", binding" } else { "" };
    let sql = format!(
        "SELECT org_id, contract_id, team_key, digest, document, origins, caller_kind, \
         caller_ref, task_id, session_id, parent_contract_id, idempotency_key, request_digest, \
         principal, scope_workspace, created_at{binding} FROM execution_contracts \
         ORDER BY org_id, contract_id"
    );
    let mut rows = Vec::new();
    for row in sqlx::query(&sql).fetch_all(&mut *connection).await.expect(&sql) {
        let fields: Vec<String> = (0..row.len())
            .map(|i| row.try_get::<Option<String>, _>(i).expect("text column"))
            .map(|value| value.unwrap_or_else(|| "NULL".to_string()))
            .collect();
        rows.push(fields.join("|"));
    }
    rows
}

/// Whether `statement` succeeds; it is rolled back either way, so the
/// connection stays usable on PostgreSQL.
async fn succeeds(connection: &mut AnyConnection, statement: &str) -> bool {
    let mut tx = connection.begin().await.expect("begin");
    let ok = sqlx::query(statement).execute(&mut *tx).await.is_ok();
    tx.rollback().await.expect("rollback");
    ok
}

/// What both engines must show after the upgrade of the seeded database.
async fn check_upgraded(log: &mut TestLog, connection: &mut AnyConnection, before: &[String]) {
    let backend = connection.backend_name().to_string();
    let after = contract_rows(connection, true).await;
    log.record(format!("{backend} after:\n{}", after.join("\n")));
    let expected: Vec<String> = before.iter().map(|row| format!("{row}|NULL")).collect();
    assert_eq!(
        after, expected,
        "{backend}: every contract keeps every column, with no binding"
    );

    // Immutable, as before.
    for statement in [
        "UPDATE execution_contracts SET principal = 'mallory' WHERE contract_id = 'ctr_parent'",
        "UPDATE execution_contracts SET binding = 'schedule:x' WHERE contract_id = 'ctr_schedule'",
        "DELETE FROM execution_contracts WHERE contract_id = 'ctr_child'",
    ] {
        assert!(
            !succeeds(connection, statement).await,
            "{backend}: contracts stay immutable: {statement}"
        );
    }

    // The self-referencing foreign key still holds.
    assert!(
        !succeeds(
            connection,
            &contract(
                "org-a",
                "ctr_orphan",
                'd',
                "sub-session",
                &[
                    ("session_id", "'s-9'"),
                    ("parent_contract_id", "'ctr_missing'")
                ],
            ),
        )
        .await,
        "{backend}: a child of a contract that does not exist is refused"
    );
    assert!(
        succeeds(
            connection,
            &contract(
                "org-a",
                "ctr_child2",
                'e',
                "operation",
                &[
                    ("session_id", "'s-10'"),
                    ("parent_contract_id", "'ctr_parent'")
                ],
            ),
        )
        .await,
        "{backend}: a child of an existing contract is admitted"
    );

    // The unique indexes are back.
    for (what, statement) in [
        (
            "idempotency key",
            contract(
                "org-a",
                "ctr_dup_key",
                'f',
                "manual",
                &[
                    ("task_id", "'task-9'"),
                    ("idempotency_key", "'scheduled-task-run:run'"),
                ],
            ),
        ),
        (
            "task",
            contract(
                "org-a",
                "ctr_dup_task",
                'f',
                "manual",
                &[("task_id", "'task-1'")],
            ),
        ),
        (
            "session",
            contract(
                "org-a",
                "ctr_dup_session",
                'f',
                "manual",
                &[("session_id", "'session-2'")],
            ),
        ),
    ] {
        assert!(
            !succeeds(connection, &statement).await,
            "{backend}: a repeated {what} is refused within an organization"
        );
    }
    assert!(
        succeeds(
            connection,
            &contract(
                "org-b",
                "ctr_other_org",
                'f',
                "manual",
                &[
                    ("task_id", "'task-1'"),
                    ("idempotency_key", "'scheduled-task-run:run'")
                ],
            ),
        )
        .await,
        "{backend}: another organization takes the same task and key"
    );

    // The new caller kind and the binding.
    assert!(
        succeeds(
            connection,
            &contract(
                "org-a",
                "ctr_conversation",
                'g',
                "conversation",
                &[
                    ("task_id", "'task-c'"),
                    ("binding", "'conversation:chan-1'")
                ],
            ),
        )
        .await,
        "{backend}: a conversation launch with its binding is admitted"
    );
    assert!(
        !succeeds(
            connection,
            &contract(
                "org-a",
                "ctr_empty_binding",
                'g',
                "conversation",
                &[("task_id", "'task-e'"), ("binding", "''")],
            ),
        )
        .await,
        "{backend}: an empty binding is refused"
    );

    // The new relations.
    for statement in [
        "INSERT INTO binding_budgets (org_id, binding, unit, total, updated_at) \
         VALUES ('org-a', 'schedule:s', 'tokens', 100, 't0')",
        "INSERT INTO conversation_dispatches (org_id, dispatch_id, channel_id, channel_type, \
         conversation_id, seq, message_key, prompt, approval, state, created_at, updated_at) \
         VALUES ('org-a', 'cdp_1', 'chan-1', 'telegram', '42', 1, 'msg:1', 'hi', 'draft', \
         'launching', 't0', 't0')",
    ] {
        assert!(
            succeeds(connection, statement).await,
            "{backend}: the new relation accepts its row: {statement}"
        );
    }
}

/// The revert keeps the contracts and refuses a `conversation` contract.
async fn check_revert(
    log: &mut TestLog,
    connection: &mut AnyConnection,
    down: &str,
    before: &[String],
) {
    let backend = connection.backend_name().to_string();
    let mut tx = connection.begin().await.expect("begin");
    sqlx::query(&contract(
        "org-a",
        "ctr_conversation",
        'g',
        "conversation",
        &[("task_id", "'task-c'")],
    ))
    .execute(&mut *tx)
    .await
    .expect("a conversation contract");
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await;
    log.record(format!(
        "{backend} revert over a conversation contract: {refused:?}"
    ));
    assert!(
        refused.is_err(),
        "{backend}: the revert refuses a conversation contract"
    );
    tx.rollback().await.expect("rollback");

    let mut tx = connection.begin().await.expect("begin");
    sqlx::raw_sql(down).execute(&mut *tx).await.expect("revert");
    assert_eq!(
        contract_rows(&mut tx, false).await,
        before,
        "{backend}: revert keeps the contracts"
    );
    let still_immutable = sqlx::query("DELETE FROM execution_contracts").execute(&mut *tx).await;
    tx.rollback().await.expect("rollback");
    assert!(
        still_immutable.is_err(),
        "{backend}: the reverted table is immutable"
    );
}

#[tokio::test]
async fn test_conversation_dispatch_migration_keeps_a_populated_database() {
    sqlx::any::install_default_drivers();
    let mut log = TestLog::new("conversation-dispatch-migration");
    let seed = seed();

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
    .expect("apply the migrations before the conversation dispatch");
    let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(foreign_keys, 1, "vacuity: the runner enforces foreign keys");
    connection.close().await.expect("close");
    let url = format!("sqlite://{}?mode=rw", path.display());
    let mut any = AnyConnection::connect(&url).await.expect("open sqlite as any");
    sqlx::query("PRAGMA foreign_keys = ON").execute(&mut any).await.unwrap();
    for statement in &seed {
        sqlx::query(statement).execute(&mut any).await.expect(statement);
    }
    let before = contract_rows(&mut any, false).await;
    assert_eq!(
        before.len(),
        seed.len(),
        "vacuity: every seeded row is read"
    );
    assert!(
        !succeeds(
            &mut any,
            &contract(
                "org-a",
                "ctr_early",
                'z',
                "conversation",
                &[("task_id", "'t-z'")]
            ),
        )
        .await,
        "vacuity: before the upgrade a conversation launch is refused"
    );
    any.close().await.expect("close");

    let mut connection = options.connect().await.expect("reopen sqlite");
    run_sqlite_migrations(&mut connection, &SQLITE_MIGRATOR)
        .await
        .expect("upgrade sqlite");
    // The rebuild leaves nothing pointing at the renamed-away table.
    let stale: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE sql LIKE '%execution_contracts_before%'",
    )
    .fetch_all(&mut connection)
    .await
    .expect("schema");
    assert!(stale.is_empty(), "stale references: {stale:?}");
    let mut objects: Vec<String> = sqlx::query_scalar(
        "SELECT type || ':' || name FROM sqlite_master WHERE tbl_name = 'execution_contracts' \
         AND name NOT LIKE 'sqlite_autoindex%' ORDER BY 1",
    )
    .fetch_all(&mut connection)
    .await
    .expect("schema");
    objects.sort();
    log.record(format!("sqlite execution_contracts objects: {objects:?}"));
    assert_eq!(
        objects,
        vec![
            "index:idx_execution_contracts_binding",
            "index:idx_execution_contracts_idempotency",
            "index:idx_execution_contracts_parent",
            "index:idx_execution_contracts_session",
            "index:idx_execution_contracts_task",
            "table:execution_contracts",
            "trigger:execution_contracts_no_delete",
            "trigger:execution_contracts_no_update",
        ]
    );
    let violations: Vec<String> =
        sqlx::query_scalar("SELECT \"table\" FROM pragma_foreign_key_check")
            .fetch_all(&mut connection)
            .await
            .expect("foreign key check");
    assert!(
        violations.is_empty(),
        "foreign key violations: {violations:?}"
    );
    connection.close().await.expect("close");
    let mut any = AnyConnection::connect(&url).await.expect("open sqlite as any");
    sqlx::query("PRAGMA foreign_keys = ON").execute(&mut any).await.unwrap();
    check_upgraded(&mut log, &mut any, &before).await;
    check_revert(&mut log, &mut any, SQLITE_DOWN, &before).await;
    any.close().await.expect("close");

    // PostgreSQL, in a database of its own.
    let admin_url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the `just test-*` recipes provide; \
         refusing a vacuous pass",
    );
    let admin = PgConnectOptions::from_str(&admin_url).expect("parse DATABASE_URL");
    let database = format!("conversation_dispatch_{}", uuid::Uuid::new_v4().simple());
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
        .expect("apply the migrations before the conversation dispatch");
        let pg_url = options.to_url_lossy();
        let mut any = AnyConnection::connect(pg_url.as_str()).await.expect("connect as any");
        for statement in &seed {
            sqlx::query(statement).execute(&mut any).await.expect(statement);
        }
        let pg_before = contract_rows(&mut any, false).await;
        assert_eq!(pg_before, before, "the engines hold the same seeded rows");
        assert!(
            !succeeds(
                &mut any,
                &contract(
                    "org-a",
                    "ctr_early",
                    'z',
                    "conversation",
                    &[("task_id", "'t-z'")]
                ),
            )
            .await,
            "vacuity: before the upgrade a conversation launch is refused"
        );
        run_postgres_migrations(&mut connection, &POSTGRES_MIGRATOR)
            .await
            .expect("upgrade postgres");
        check_upgraded(&mut log, &mut any, &pg_before).await;
        check_revert(&mut log, &mut any, POSTGRES_DOWN, &pg_before).await;
        any.close().await.expect("close");
        connection.close().await.expect("close");
    }
    sqlx::query(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .execute(&mut admin_connection)
        .await
        .expect("drop database");
}
