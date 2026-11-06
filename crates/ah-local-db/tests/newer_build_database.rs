// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A daemon database a newer build migrated (class `ahead`,
//! `specs/Local-State-Classes.md`).
//!
//! A daemon hand-over to the next fleet pin's build migrates the database
//! before the successor serves. When that hand-over fails, the activation
//! hands the daemon back to the previous pin's build, which must open the
//! database it finds (`specs/Live-Upgrades.md` LU-AREQ7). It applies nothing,
//! rewrites nothing, and reads and writes its own tables.
//!
//! No mocks: a real SQLite file opened through `Database::open_sqlite_path`.
//! The newer build is simulated by what it leaves behind, a table and its
//! tracking row above this build's newest migration.

use ah_db_migrations::checksum;
use ah_local_db::connection::{Database, PoolConfig};
use ah_local_db::migrations::{SCHEMA_MIGRATIONS_TABLE, SQLITE_MIGRATOR};

const NEWER_MIGRATION_SQL: &str = "CREATE TABLE newer_build_widgets (id TEXT PRIMARY KEY);\n";

#[tokio::test]
async fn the_daemon_database_opens_after_a_newer_build_migrated_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");

    let database = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect("this build creates the database");
    let newest = SQLITE_MIGRATOR
        .iter()
        .map(|migration| migration.version)
        .max()
        .expect("embedded migrations");
    let newer_version = newest + 1;
    sqlx::raw_sql(NEWER_MIGRATION_SQL)
        .execute(database.pool())
        .await
        .expect("the newer build's table");
    sqlx::query(&format!(
        "INSERT INTO {SCHEMA_MIGRATIONS_TABLE} (version, description, success, checksum, \
         execution_time) VALUES (?, 'newer build widgets', 1, ?, 0)"
    ))
    .bind(newer_version)
    .bind(checksum(NEWER_MIGRATION_SQL).to_vec())
    .execute(database.pool())
    .await
    .expect("the newer build's tracking row");
    database.close().await;

    let reopened = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect("this build opens the database a newer build migrated");
    sqlx::query("INSERT INTO orgs (id, name, slug) VALUES ('org-older', 'Older', 'older')")
        .execute(reopened.pool())
        .await
        .expect("this build writes its own tables");
    let versions: Vec<i64> = sqlx::query_scalar(&format!(
        "SELECT version FROM {SCHEMA_MIGRATIONS_TABLE} WHERE version > ? ORDER BY version"
    ))
    .bind(newest)
    .fetch_all(reopened.pool())
    .await
    .expect("history");
    assert_eq!(
        versions,
        vec![newer_version],
        "the newer build's row is left alone"
    );
    reopened.close().await;
}
