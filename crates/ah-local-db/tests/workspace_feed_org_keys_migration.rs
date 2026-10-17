// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Migration `20261015000004_workspace_feed_org_keys` on **populated**
//! databases, SQLite and PostgreSQL (campaign EP17).
//!
//! The migration leads every primary and unique key of the four workspace
//! feed tables with `org_id`. SQLite cannot change a primary key in place, so
//! it rebuilds the tables while `workspace_feed_refs` references
//! `workspace_feed_repositories`; PostgreSQL replaces the constraints in
//! place, dropping and recreating that foreign key around its parent's key.
//! This test applies every migration before it, seeds each feed table, runs
//! the full migration set on the same database and checks that:
//!
//! - every row of every feed table keeps every column;
//! - the foreign key still holds over the new key: deleting a repository
//!   baseline cascades to its branch tips and to nothing else;
//! - the new keys are organization-led: a second organization can now record
//!   the same workspace identity, position, dedup key, subscriber, baseline
//!   and branch, while a repeat within one organization is still refused.
//!
//! The revert (`.down.sql`) is run on the upgraded database: it restores the
//! identity-only keys over rows one organization holds, and fails (rather than
//! dropping either row) once two organizations share a key.
//!
//! Vacuity guards: the SQLite runner's connection is asserted to enforce
//! foreign keys, the seeded rows are counted before the upgrade, and the
//! cross-organization insert is shown to be refused before the upgrade.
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

const ORG_KEYS_VERSION: i64 = 20261015000004;

const SQLITE_DOWN: &str =
    include_str!("../migrations/20261015000004_workspace_feed_org_keys.down.sql");
const POSTGRES_DOWN: &str =
    include_str!("../migrations/postgres/20261015000004_workspace_feed_org_keys.down.sql");

/// The embedded migration set of `migrator` up to, and excluding, `version`.
fn migrations_before(migrator: &Migrator, version: i64) -> Migrator {
    Migrator {
        migrations: Cow::Owned(migrator.iter().filter(|m| m.version < version).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// Rows seeded into each feed table, one organization.
const SEED: [&str; 8] = [
    "INSERT INTO workspace_feed_events (workspace_uid, seq, org_id, class, kind, repository, \
     ref_name, commit_sha, payload, dedup_key, observed_at) VALUES ('ws_A', 1, 'org-a', \
     'version-control', 'commit', 'app', 'main', 'c1', '{\"m\":1}', 'commit:app:c1', \
     '2026-10-14T00:00:01Z')",
    "INSERT INTO workspace_feed_events (workspace_uid, seq, org_id, class, kind, session_id, \
     dedup_key, observed_at) VALUES ('ws_A', 2, 'org-a', 'session', 'session.started', 'run-1', \
     'session:run-1:1', '2026-10-14T00:00:02Z')",
    "INSERT INTO workspace_feed_checkpoints (workspace_uid, subscriber_id, org_id, acked_seq, \
     updated_at) VALUES ('ws_A', 'coordinator', 'org-a', 1, '2026-10-14T00:00:03Z')",
    "INSERT INTO workspace_feed_repositories (workspace_uid, repository, org_id, url, \
     baselined_at) VALUES ('ws_A', 'app', 'org-a', 'https://git.example.invalid/app.git', \
     '2026-10-14T00:00:04Z')",
    "INSERT INTO workspace_feed_repositories (workspace_uid, repository, org_id, url, \
     baselined_at) VALUES ('ws_A', 'lib', 'org-a', 'https://git.example.invalid/lib.git', \
     '2026-10-14T00:00:05Z')",
    "INSERT INTO workspace_feed_refs (workspace_uid, repository, ref_name, org_id, commit_sha, \
     updated_at) VALUES ('ws_A', 'app', 'main', 'org-a', 'c1', '2026-10-14T00:00:06Z')",
    "INSERT INTO workspace_feed_refs (workspace_uid, repository, ref_name, org_id, commit_sha, \
     updated_at) VALUES ('ws_A', 'app', 'release', 'org-a', 'c0', '2026-10-14T00:00:07Z')",
    "INSERT INTO workspace_feed_refs (workspace_uid, repository, ref_name, org_id, commit_sha, \
     updated_at) VALUES ('ws_A', 'lib', 'main', 'org-a', 'l1', '2026-10-14T00:00:08Z')",
];

/// The same keys as [`SEED`], in another organization: what the new keys
/// admit and the old ones refuse.
const OTHER_ORG: [&str; 5] = [
    "INSERT INTO workspace_feed_events (workspace_uid, seq, org_id, class, kind, dedup_key, \
     observed_at) VALUES ('ws_A', 1, 'org-b', 'version-control', 'commit', 'commit:app:c1', \
     '2026-10-15T00:00:01Z')",
    "INSERT INTO workspace_feed_events (workspace_uid, seq, org_id, class, kind, dedup_key, \
     observed_at) VALUES ('ws_A', 2, 'org-b', 'version-control', 'commit', 'commit:app:c9', \
     '2026-10-15T00:00:02Z')",
    "INSERT INTO workspace_feed_checkpoints (workspace_uid, subscriber_id, org_id, acked_seq, \
     updated_at) VALUES ('ws_A', 'coordinator', 'org-b', 0, '2026-10-15T00:00:03Z')",
    "INSERT INTO workspace_feed_repositories (workspace_uid, repository, org_id, url, \
     baselined_at) VALUES ('ws_A', 'app', 'org-b', 'https://git.example.invalid/b.git', \
     '2026-10-15T00:00:04Z')",
    "INSERT INTO workspace_feed_refs (workspace_uid, repository, ref_name, org_id, commit_sha, \
     updated_at) VALUES ('ws_A', 'app', 'main', 'org-b', 'b1', '2026-10-15T00:00:05Z')",
];

/// Repeats within one organization, which every key still refuses.
const SAME_ORG_REPEATS: [&str; 5] = [
    "INSERT INTO workspace_feed_events (workspace_uid, seq, org_id, class, kind, dedup_key, \
     observed_at) VALUES ('ws_A', 1, 'org-a', 'version-control', 'commit', 'other-key', \
     '2026-10-15T00:00:01Z')",
    "INSERT INTO workspace_feed_events (workspace_uid, seq, org_id, class, kind, dedup_key, \
     observed_at) VALUES ('ws_A', 9, 'org-a', 'version-control', 'commit', 'commit:app:c1', \
     '2026-10-15T00:00:01Z')",
    "INSERT INTO workspace_feed_checkpoints (workspace_uid, subscriber_id, org_id, acked_seq, \
     updated_at) VALUES ('ws_A', 'coordinator', 'org-a', 0, '2026-10-15T00:00:03Z')",
    "INSERT INTO workspace_feed_repositories (workspace_uid, repository, org_id, url, \
     baselined_at) VALUES ('ws_A', 'app', 'org-a', 'u', '2026-10-15T00:00:04Z')",
    "INSERT INTO workspace_feed_refs (workspace_uid, repository, ref_name, org_id, commit_sha, \
     updated_at) VALUES ('ws_A', 'app', 'main', 'org-a', 'x', '2026-10-15T00:00:05Z')",
];

/// Every row of every feed table, every column as text, in key order.
async fn feed_rows(connection: &mut AnyConnection) -> Vec<String> {
    let mut rows = Vec::new();
    for (table, columns, order) in [
        (
            "workspace_feed_events",
            "workspace_uid, CAST(seq AS TEXT), org_id, class, kind, session_id, repository, \
             ref_name, commit_sha, path, milestone_id, payload, dedup_key, observed_at",
            "org_id, workspace_uid, seq",
        ),
        (
            "workspace_feed_checkpoints",
            "workspace_uid, subscriber_id, org_id, CAST(acked_seq AS TEXT), updated_at",
            "org_id, workspace_uid, subscriber_id",
        ),
        (
            "workspace_feed_repositories",
            "workspace_uid, repository, org_id, url, baselined_at",
            "org_id, workspace_uid, repository",
        ),
        (
            "workspace_feed_refs",
            "workspace_uid, repository, ref_name, org_id, commit_sha, updated_at",
            "org_id, workspace_uid, repository, ref_name",
        ),
    ] {
        let sql = format!("SELECT {columns} FROM {table} ORDER BY {order}");
        for row in sqlx::query(&sql).fetch_all(&mut *connection).await.expect(&sql) {
            let fields: Vec<String> = (0..row.len())
                .map(|i| row.try_get::<Option<String>, _>(i).expect("text column"))
                .map(|value| value.unwrap_or_else(|| "NULL".to_string()))
                .collect();
            rows.push(format!("{table}|{}", fields.join("|")));
        }
    }
    rows
}

async fn execute_all(connection: &mut AnyConnection, statements: &[&str]) {
    for statement in statements {
        sqlx::query(statement).execute(&mut *connection).await.expect(statement);
    }
}

/// Whether `statement` succeeds; a refused one is rolled back by its
/// savepoint so the connection stays usable on PostgreSQL.
async fn succeeds(connection: &mut AnyConnection, statement: &str) -> bool {
    let mut tx = connection.begin().await.expect("begin");
    let ok = sqlx::query(statement).execute(&mut *tx).await.is_ok();
    tx.rollback().await.expect("rollback");
    ok
}

/// What both engines must show after the upgrade of the seeded database.
async fn check_upgraded(log: &mut TestLog, connection: &mut AnyConnection, before: &[String]) {
    let backend = connection.backend_name().to_string();
    let after = feed_rows(connection).await;
    log.record(format!("{backend} after:\n{}", after.join("\n")));
    assert_eq!(
        after, before,
        "{backend}: every feed row keeps every column"
    );

    for statement in SAME_ORG_REPEATS {
        assert!(
            !succeeds(connection, statement).await,
            "{backend}: a repeat within one organization is still refused: {statement}"
        );
    }
    // Together, because the other organization's tip needs its own baseline.
    let mut tx = connection.begin().await.expect("begin");
    for statement in OTHER_ORG {
        let inserted = sqlx::query(statement).execute(&mut *tx).await;
        assert!(
            inserted.is_ok(),
            "{backend}: another organization's row takes its own key: {statement}: {inserted:?}"
        );
    }
    tx.rollback().await.expect("rollback");

    // The foreign key holds over the new key: the cascade removes exactly the
    // tips of the deleted baseline.
    let mut tx = connection.begin().await.expect("begin");
    sqlx::query("DELETE FROM workspace_feed_repositories WHERE repository = 'app'")
        .execute(&mut *tx)
        .await
        .expect("delete a baseline");
    let left: Vec<String> = sqlx::query_scalar(
        "SELECT repository || '/' || ref_name FROM workspace_feed_refs ORDER BY 1",
    )
    .fetch_all(&mut *tx)
    .await
    .expect("read tips");
    tx.rollback().await.expect("rollback");
    assert_eq!(left, vec!["lib/main".to_string()], "{backend}: cascade");
    // And a tip without its baseline is refused.
    assert!(
        !succeeds(
            connection,
            "INSERT INTO workspace_feed_refs (workspace_uid, repository, ref_name, org_id, \
             commit_sha, updated_at) VALUES ('ws_A', 'lib', 'main', 'org-b', 'x', 'now')"
        )
        .await,
        "{backend}: a tip of another organization's baseline is refused"
    );
}

/// The revert restores the identity-only keys over one organization's rows
/// and fails once two organizations share a key.
async fn check_revert(
    log: &mut TestLog,
    connection: &mut AnyConnection,
    down: &str,
    before: &[String],
) {
    let backend = connection.backend_name().to_string();
    // Two organizations share keys: the revert fails as a whole.
    let mut tx = connection.begin().await.expect("begin");
    execute_all(&mut tx, &OTHER_ORG).await;
    let refused = sqlx::raw_sql(down).execute(&mut *tx).await;
    log.record(format!("{backend} revert with shared keys: {refused:?}"));
    assert!(
        refused.is_err(),
        "{backend}: the revert refuses shared keys"
    );
    tx.rollback().await.expect("rollback");

    let mut tx = connection.begin().await.expect("begin");
    sqlx::raw_sql(down).execute(&mut *tx).await.expect("revert");
    assert_eq!(
        feed_rows(&mut tx).await,
        before,
        "{backend}: revert keeps the rows"
    );
    let other_org_refused = sqlx::query(OTHER_ORG[0]).execute(&mut *tx).await.is_err();
    tx.rollback().await.expect("rollback");
    assert!(
        other_org_refused,
        "{backend}: the reverted key spans organizations again"
    );
}

#[tokio::test]
async fn test_workspace_feed_org_keys_migration_keeps_a_populated_database() {
    sqlx::any::install_default_drivers();
    let mut log = TestLog::new("workspace-feed-org-keys-migration");

    // SQLite.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");
    let options = SqliteConnectOptions::new().filename(&path).create_if_missing(true);
    let mut connection = options.connect().await.expect("open sqlite");
    run_sqlite_migrations(
        &mut connection,
        &migrations_before(&SQLITE_MIGRATOR, ORG_KEYS_VERSION),
    )
    .await
    .expect("apply the migrations before the org keys");
    let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&mut connection)
        .await
        .unwrap();
    assert_eq!(foreign_keys, 1, "vacuity: the runner enforces foreign keys");
    connection.close().await.expect("close");
    let url = format!("sqlite://{}?mode=rw", path.display());
    let mut any = AnyConnection::connect(&url).await.expect("open sqlite as any");
    sqlx::query("PRAGMA foreign_keys = ON").execute(&mut any).await.unwrap();
    execute_all(&mut any, &SEED).await;
    let before = feed_rows(&mut any).await;
    assert_eq!(
        before.len(),
        SEED.len(),
        "vacuity: every seeded row is read"
    );
    assert!(
        !succeeds(&mut any, OTHER_ORG[0]).await,
        "vacuity: before the upgrade the key spans organizations"
    );
    any.close().await.expect("close");

    let mut connection = options.connect().await.expect("reopen sqlite");
    run_sqlite_migrations(&mut connection, &SQLITE_MIGRATOR)
        .await
        .expect("upgrade sqlite");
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
    let database = format!("feed_org_keys_{}", uuid::Uuid::new_v4().simple());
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
            &migrations_before(&POSTGRES_MIGRATOR, ORG_KEYS_VERSION),
        )
        .await
        .expect("apply the migrations before the org keys");
        let pg_url = options.to_url_lossy();
        let mut any = AnyConnection::connect(pg_url.as_str()).await.expect("connect as any");
        execute_all(&mut any, &SEED).await;
        let pg_before = feed_rows(&mut any).await;
        assert_eq!(pg_before, before, "the engines hold the same seeded rows");
        assert!(
            !succeeds(&mut any, OTHER_ORG[0]).await,
            "vacuity: before the upgrade the key spans organizations"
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
