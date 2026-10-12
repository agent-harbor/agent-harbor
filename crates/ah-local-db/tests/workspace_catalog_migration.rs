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
const REFERENCES_VERSION: i64 = 20261012000001;
const CONFIG_KEYS_VERSION: i64 = 20261012000003;

/// The embedded migration set up to, and excluding, `version`.
fn migrations_before(version: i64) -> Migrator {
    Migrator {
        migrations: Cow::Owned(
            SQLITE_MIGRATOR.iter().filter(|m| m.version < version).cloned().collect(),
        ),
        ..Migrator::DEFAULT
    }
}

/// The embedded migration set as it was before the catalog migration.
fn before_catalog() -> Migrator {
    migrations_before(CATALOG_VERSION)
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

/// The id a new workspace would get, probed inside a transaction that is
/// rolled back (`sqlite_sequence` is transactional), so the probe consumes
/// nothing.
async fn probe_next_id(connection: &mut SqliteConnection) -> i64 {
    let mut tx = connection.begin().await.expect("begin probe");
    let next: i64 = sqlx::query("INSERT INTO workspaces (name) VALUES ('probe') RETURNING id")
        .fetch_one(&mut *tx)
        .await
        .expect("probe insert")
        .get(0);
    tx.rollback().await.expect("roll back probe");
    next
}

/// Migration `20261012000001_workspace_references` restores the workspaces id
/// high-water mark that the catalog rebuild reset, so an id deleted before the
/// rebuild and still named somewhere — here a legacy DB-workspace
/// configuration fragment keyed by the integer id — is never issued to a new
/// workspace.
///
/// Vacuity guard: on the database as the catalog rebuild left it, the next id
/// *is* the deleted one; the repair is what moves it past.
#[tokio::test]
async fn test_workspace_id_high_water_mark_survives_the_catalog_rebuild() {
    let mut log = TestLog::new("workspace-id-high-water-mark");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");

    let mut connection = connect(&path).await;
    run_sqlite_migrations(&mut connection, &before_catalog())
        .await
        .expect("apply the migrations before the catalog");
    for statement in [
        "INSERT INTO workspaces (id, name) VALUES (1, 'alpha')",
        "INSERT INTO workspaces (id, name) VALUES (3, 'gamma')",
        "INSERT INTO workspaces (id, name) VALUES (7, 'deleted-later')",
        "DELETE FROM workspaces WHERE id = 7",
        "INSERT INTO config_fragments (org_id, scope, scope_key, fragment_name, updated_at) \
         VALUES ('00000000-0000-0000-0000-000000000000', 'workspace', '7', 'extras', 'now')",
    ] {
        sqlx::query(statement).execute(&mut connection).await.expect(statement);
    }
    let seq_before: i64 =
        sqlx::query_scalar("SELECT seq FROM sqlite_sequence WHERE name = 'workspaces'")
            .fetch_one(&mut connection)
            .await
            .expect("sequence before");
    assert_eq!(seq_before, 7, "vacuity: id 7 was issued and deleted");
    connection.close().await.expect("close");

    let mut connection = connect(&path).await;
    run_sqlite_migrations(&mut connection, &migrations_before(REFERENCES_VERSION))
        .await
        .expect("apply the catalog rebuild");
    let after_rebuild = probe_next_id(&mut connection).await;
    log.record(format!("next id after the rebuild alone: {after_rebuild}"));
    assert_eq!(
        after_rebuild, 4,
        "vacuity: the catalog rebuild reset the high-water mark to the largest surviving id"
    );
    connection.close().await.expect("close");

    let mut connection = connect(&path).await;
    run_sqlite_migrations(&mut connection, &SQLITE_MIGRATOR)
        .await
        .expect("apply the references migration");
    let repaired = probe_next_id(&mut connection).await;
    log.record(format!("next id after the repair: {repaired}"));
    assert!(
        repaired > 7,
        "id 7 is still named by a configuration fragment and must not be issued again \
         (got {repaired})"
    );
    connection.close().await.expect("close");
}

const TENANT_ZERO: &str = "00000000-0000-0000-0000-000000000000";
const OTHER_ORG: &str = "11111111-1111-1111-1111-111111111111";

/// The identity of workspace `id`.
async fn workspace_uid(connection: &mut SqliteConnection, id: i64) -> String {
    sqlx::query_scalar("SELECT uid FROM workspaces WHERE id = ?")
        .bind(id)
        .fetch_one(connection)
        .await
        .expect("workspace identity")
}

/// Every row of the DB workspace configuration tables, every column, for an
/// exact before/after comparison.
async fn configuration_rows(connection: &mut SqliteConnection) -> Vec<String> {
    let mut rows: Vec<String> = sqlx::query_scalar(
        "SELECT 'fragment|' || org_id || '|' || scope || '|' || scope_key || '|' \
                || fragment_name || '|' || document || '|' || enforced || '|' \
                || version || '|' || COALESCE(updated_by, '') || '|' || updated_at \
         FROM config_fragments ORDER BY rowid",
    )
    .fetch_all(&mut *connection)
    .await
    .expect("read config_fragments");
    let files: Vec<String> = sqlx::query_scalar(
        "SELECT 'file|' || org_id || '|' || scope || '|' || scope_key || '|' || name || '|' \
                || content || '|' || content_type || '|' || version || '|' \
                || COALESCE(updated_by, '') || '|' || updated_at \
         FROM config_files ORDER BY rowid",
    )
    .fetch_all(&mut *connection)
    .await
    .expect("read config_files");
    rows.extend(files);
    rows
}

/// Migration `20261012000003_workspace_config_keys` on a populated SQLite
/// database: every legacy integer key of the DB workspace scope that is
/// exactly the id of a workspace of its organization moves to that
/// workspace's identity, and nothing else changes.
///
/// Left exactly as they were: a key whose workspace already has an entry of
/// that name under its identity (no merge, no overwrite), another
/// organization's workspace id, an id no workspace has, a non-canonical
/// spelling of a real id, and a team-scope key that happens to be numeric.
///
/// Vacuity guard: before the upgrade the database holds an entry under each of
/// those shapes and no moved entry exists under any identity; the
/// before/after comparison covers every column of every row, so a moved row
/// is shown to keep its document, pins, version and audit columns.
#[tokio::test]
async fn test_workspace_config_keys_migration_rekeys_a_populated_database() {
    let mut log = TestLog::new("workspace-config-keys-sqlite");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");

    let mut connection = connect(&path).await;
    run_sqlite_migrations(&mut connection, &migrations_before(CONFIG_KEYS_VERSION))
        .await
        .expect("apply the migrations before the config-key move");
    for statement in [
        format!("INSERT INTO workspaces (id, name, org_id) VALUES (11, 'alpha', '{TENANT_ZERO}')"),
        format!("INSERT INTO workspaces (id, name, org_id) VALUES (12, 'beta', '{TENANT_ZERO}')"),
        format!("INSERT INTO workspaces (id, name, org_id) VALUES (13, 'gamma', '{OTHER_ORG}')"),
    ] {
        sqlx::query(&statement).execute(&mut connection).await.expect("seed workspaces");
    }
    let alpha = workspace_uid(&mut connection, 11).await;
    let beta = workspace_uid(&mut connection, 12).await;
    let fragment = |org: &str, scope: &str, key: &str, name: &str, document: &str| {
        format!(
            "INSERT INTO config_fragments (org_id, scope, scope_key, fragment_name, document, \
             enforced, version, updated_by, updated_at) VALUES ('{org}', '{scope}', '{key}', \
             '{name}', '{document}', '[\"pinned.key\"]', 4, 'admin@example.test', \
             '2026-01-02T03:04:05Z')"
        )
    };
    let file = |org: &str, key: &str, name: &str, content: &str| {
        format!(
            "INSERT INTO config_files (org_id, scope, scope_key, name, content, version, \
             updated_by, updated_at) VALUES ('{org}', 'workspace', '{key}', '{name}', \
             '{content}', 2, 'admin@example.test', '2026-01-02T03:04:05Z')"
        )
    };
    for statement in [
        // Moves to alpha's identity.
        fragment(TENANT_ZERO, "workspace", "11", "extras", r#"{"a":1}"#),
        // Beta already has `extras` under its identity: left, a conflict.
        fragment(TENANT_ZERO, "workspace", "12", "extras", r#"{"legacy":1}"#),
        fragment(
            TENANT_ZERO,
            "workspace",
            &beta,
            "extras",
            r#"{"current":1}"#,
        ),
        // Beta's other fragment moves.
        fragment(TENANT_ZERO, "workspace", "12", "other", r#"{"b":1}"#),
        // Gamma belongs to another organization: left.
        fragment(TENANT_ZERO, "workspace", "13", "extras", r#"{"c":1}"#),
        // No workspace has id 999: left.
        fragment(TENANT_ZERO, "workspace", "999", "extras", r#"{"d":1}"#),
        // Not the canonical spelling of 11: left.
        fragment(TENANT_ZERO, "workspace", "011", "spelled", r#"{"e":1}"#),
        // A numeric key of another scope: left.
        fragment(TENANT_ZERO, "team", "11", "extras", r#"{"f":1}"#),
        // Virtual files follow the same rule.
        file(TENANT_ZERO, "11", "prompts/review.md", "moves"),
        file(TENANT_ZERO, "12", "prompts/review.md", "legacy"),
        file(TENANT_ZERO, &beta, "prompts/review.md", "current"),
    ] {
        sqlx::query(&statement)
            .execute(&mut connection)
            .await
            .expect("seed configuration");
    }
    let before = configuration_rows(&mut connection).await;
    log.record(format!("before:\n{}", before.join("\n")));
    let under_alpha: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM config_fragments WHERE scope_key = ?")
            .bind(&alpha)
            .fetch_one(&mut connection)
            .await
            .expect("count alpha's entries");
    assert_eq!(before.len(), 11, "vacuity: every shape is seeded");
    assert_eq!(
        under_alpha, 0,
        "vacuity: nothing is keyed by alpha's identity yet"
    );
    connection.close().await.expect("close");

    let mut connection = connect(&path).await;
    run_sqlite_migrations(&mut connection, &SQLITE_MIGRATOR)
        .await
        .expect("apply the config-key move");
    let after = configuration_rows(&mut connection).await;
    log.record(format!("after:\n{}", after.join("\n")));
    connection.close().await.expect("close");

    // Exactly the movable keys changed, and only their scope_key.
    let expected: Vec<String> = before
        .iter()
        .map(|row| {
            let fields: Vec<&str> = row.split('|').collect();
            let rekey = match (fields[0], fields[2], fields[3], fields[4]) {
                ("fragment", "workspace", "11", "extras") => Some(&alpha),
                ("fragment", "workspace", "12", "other") => Some(&beta),
                ("file", "workspace", "11", "prompts/review.md") => Some(&alpha),
                _ => None,
            };
            match rekey {
                Some(uid) => {
                    let mut fields: Vec<String> = fields.iter().map(|f| f.to_string()).collect();
                    fields[3] = uid.clone();
                    fields.join("|")
                }
                None => row.clone(),
            }
        })
        .collect();
    assert_ne!(expected, before, "vacuity: some key is expected to move");
    assert_eq!(after, expected);
}
