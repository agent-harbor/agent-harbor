// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Migration `20261011000001_workspace_catalog` on a **populated** SQLite
//! database (campaign WA1).
//!
//! SQLite cannot drop a table constraint, so the migration rebuilds
//! `workspaces` while `sessions.workspace_id` references it. This test applies
//! every migration before it, seeds workspaces (organization-level and team
//! ones, with an id gap and an external id) and sessions that reference them,
//! then runs the full migration set on the same file and checks that every row
//! keeps its id and values, every reference still resolves, each row got a
//! distinct `ws_<ULID>` identity, the indexes are the catalog's, and name
//! uniqueness is now per owning team.
//!
//! Vacuity guard: the runner's connection is asserted to enforce foreign keys
//! (so the rebuild really had referenced rows to keep), and the seeded rows are
//! counted before the upgrade.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::migrations::{SQLITE_MIGRATOR, run_sqlite_migrations};
use sqlx::migrate::Migrator;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection, Row, SqliteConnection};
use std::borrow::Cow;
use std::path::Path;
use test_log::TestLog;

const CATALOG_VERSION: i64 = 20261011000001;

/// The embedded migration set as it was before the catalog migration.
fn before_catalog() -> Migrator {
    Migrator {
        migrations: Cow::Owned(
            SQLITE_MIGRATOR
                .iter()
                .filter(|m| m.version < CATALOG_VERSION)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
}

async fn connect(path: &Path) -> SqliteConnection {
    SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .connect()
        .await
        .expect("open sqlite")
}

type WorkspaceRow = (i64, String, Option<String>, String, String, Option<String>);

async fn workspace_rows(connection: &mut SqliteConnection) -> Vec<WorkspaceRow> {
    sqlx::query_as(
        "SELECT id, name, external_id, created_at, org_id, team_id FROM workspaces ORDER BY id",
    )
    .fetch_all(connection)
    .await
    .expect("read workspaces")
}

async fn session_refs(connection: &mut SqliteConnection) -> Vec<(String, Option<i64>)> {
    sqlx::query_as("SELECT id, workspace_id FROM sessions ORDER BY id")
        .fetch_all(connection)
        .await
        .expect("read sessions")
}

fn is_ulid_identity(uid: &str) -> bool {
    const ALPHABET: &str = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let Some(ulid) = uid.strip_prefix("ws_") else {
        return false;
    };
    ulid.len() == 26 && ulid.as_bytes()[0] <= b'7' && ulid.chars().all(|c| ALPHABET.contains(c))
}

#[tokio::test]
async fn test_workspace_catalog_migration_keeps_a_populated_database() {
    let mut log = TestLog::new("workspace-catalog-migration");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");

    let mut connection = connect(&path).await;
    run_sqlite_migrations(&mut connection, &before_catalog())
        .await
        .expect("apply the migrations before the catalog");
    let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&mut connection)
        .await
        .expect("read foreign_keys");
    assert_eq!(
        foreign_keys, 1,
        "vacuity: the runner's connection enforces foreign keys"
    );

    for statement in [
        "INSERT INTO workspaces (id, name) VALUES (1, 'alpha')",
        "INSERT INTO workspaces (id, name, external_id, team_id) VALUES (5, 'beta', 'ext-5', 'team-1')",
        "INSERT INTO workspaces (id, name, team_id) VALUES (9, 'gamma', 'team-2')",
        "INSERT INTO sessions (id, status, started_at, workspace_id) \
         VALUES ('s-alpha', 'completed', '2026-10-01T00:00:00Z', 1)",
        "INSERT INTO sessions (id, status, started_at, workspace_id) \
         VALUES ('s-beta', 'completed', '2026-10-01T00:00:00Z', 5)",
        "INSERT INTO sessions (id, status, started_at) \
         VALUES ('s-none', 'completed', '2026-10-01T00:00:00Z')",
    ] {
        sqlx::query(statement).execute(&mut connection).await.expect(statement);
    }
    let rows_before = workspace_rows(&mut connection).await;
    let sessions_before = session_refs(&mut connection).await;
    log.record(format!("before: {rows_before:?} {sessions_before:?}"));
    assert_eq!(rows_before.len(), 3, "vacuity: seeded workspaces");
    assert_eq!(sessions_before.len(), 3, "vacuity: seeded sessions");
    connection.close().await.expect("close");

    let mut connection = connect(&path).await;
    run_sqlite_migrations(&mut connection, &SQLITE_MIGRATOR)
        .await
        .expect("the catalog migration applies to a populated database");

    let rows_after = workspace_rows(&mut connection).await;
    let sessions_after = session_refs(&mut connection).await;
    log.record(format!("after: {rows_after:?} {sessions_after:?}"));
    assert_eq!(
        rows_after, rows_before,
        "every workspace keeps its id and values"
    );
    assert_eq!(
        sessions_after, sessions_before,
        "every session keeps its reference"
    );

    let violations = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(&mut connection)
        .await
        .expect("foreign_key_check");
    assert!(
        violations.is_empty(),
        "no dangling reference after the rebuild"
    );

    let catalog: Vec<(String, String)> =
        sqlx::query_as("SELECT uid, enrollment_state FROM workspaces ORDER BY id")
            .fetch_all(&mut connection)
            .await
            .expect("read the catalog columns");
    log.record(format!("catalog: {catalog:?}"));
    for (uid, state) in &catalog {
        assert!(is_ulid_identity(uid), "{uid} is not a ws_<ULID> identity");
        assert_eq!(state, "none");
    }
    let mut uids: Vec<&String> = catalog.iter().map(|(uid, _)| uid).collect();
    uids.sort();
    uids.dedup();
    assert_eq!(uids.len(), catalog.len(), "identities are distinct");

    let indexes: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'workspaces' \
         AND name NOT LIKE 'sqlite_autoindex_%' ORDER BY name",
    )
    .fetch_all(&mut connection)
    .await
    .expect("list indexes");
    assert_eq!(
        indexes,
        [
            "idx_workspaces_external_id",
            "idx_workspaces_team",
            "idx_workspaces_team_unique_name",
            "idx_workspaces_tenant",
            "idx_workspaces_tenant_name",
            "idx_workspaces_uid",
        ]
    );
    let table_sql: String = sqlx::query_scalar(
        "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'workspaces'",
    )
    .fetch_one(&mut connection)
    .await
    .expect("table definition");
    assert!(
        !table_sql.contains("UNIQUE(name)"),
        "the global unique name is gone"
    );

    // Names are unique per owning team now: another team may reuse one, the
    // same team (or the organization level) may not.
    sqlx::query("INSERT INTO workspaces (name, team_id) VALUES ('beta', 'team-2')")
        .execute(&mut connection)
        .await
        .expect("another team reuses a name");
    for (label, statement) in [
        (
            "same team",
            "INSERT INTO workspaces (name, team_id) VALUES ('beta', 'team-1')",
        ),
        (
            "organization level",
            "INSERT INTO workspaces (name) VALUES ('alpha')",
        ),
        (
            "same identity",
            "INSERT INTO workspaces (name, uid) SELECT 'delta', uid FROM workspaces WHERE id = 1",
        ),
    ] {
        assert!(
            sqlx::query(statement).execute(&mut connection).await.is_err(),
            "{label}: a duplicate must be refused"
        );
    }
    let next: i64 = sqlx::query("INSERT INTO workspaces (name) VALUES ('epsilon') RETURNING id")
        .fetch_one(&mut connection)
        .await
        .expect("insert")
        .get(0);
    assert!(next > 9, "new ids continue after the kept ones, got {next}");
    connection.close().await.expect("close");
}
