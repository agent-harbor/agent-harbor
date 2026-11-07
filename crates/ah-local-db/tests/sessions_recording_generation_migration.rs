// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Migration `20261107000100_sessions_recording_generation`
//! (`specs/Fleet-Session-Archive.md` §3 "Session properties"; milestone
//! FSA10 of `milestones/2026-10-21-Fleet-Session-Archive.milestones.org`), on
//! SQLite and PostgreSQL:
//!
//! * the upgrade converts the retired `sessions.imported` marker into the
//!   session property `sessions.recording_generation`: a marked session takes
//!   the generation its `imported_sessions` row holds, an unmarked one stays
//!   `NULL`;
//! * the compatibility triggers keep the two in step for a database a build
//!   before FSA10 writes again (an older registration's marker starts the
//!   generation from its `imported_sessions` row; this build's generation
//!   marks the session for the older build's projection check);
//! * on PostgreSQL the backfill restores FORCE row-level security where it
//!   was set;
//! * the down migration removes the column and the triggers and keeps every
//!   session row, and the upgrade applies again after it.
//!
//! # Mocks
//!
//! None: the real embedded migration files on a fresh SQLite file and on a
//! fresh database of the ephemeral PostgreSQL cluster (`DATABASE_URL`,
//! provided by `scripts/with-ephemeral-postgres.sh` through the `just
//! test-rust-package*` recipes; its absence fails the test rather than
//! skipping half of it). Sessions and imports are inserted with plain SQL as
//! the schema before the migration knows them; all values are synthetic.

#[path = "support/test_log.rs"]
mod test_log;

use sqlx::Row as _;
use test_log::TestLog;

/// The migration under test.
const VERSION: i64 = 20261107000100;

/// A synthetic organization; on PostgreSQL `sessions.org_id` is a `uuid`
/// referencing `orgs`.
const ORG: &str = "0000000a-0000-4000-8000-0000000fa510";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backend {
    Sqlite,
    Postgres,
}

fn migrator(backend: Backend) -> &'static sqlx::migrate::Migrator {
    match backend {
        Backend::Sqlite => &ah_local_db::migrations::SQLITE_MIGRATOR,
        Backend::Postgres => &ah_local_db::migrations::POSTGRES_MIGRATOR,
    }
}

async fn apply_below(pool: &sqlx::AnyPool, backend: Backend, below: i64) {
    for migration in migrator(backend).iter() {
        if migration.migration_type.is_down_migration() || migration.version >= below {
            continue;
        }
        sqlx::raw_sql(migration.sql.as_ref())
            .execute(pool)
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "{backend:?}: apply {} {}: {error}",
                    migration.version, migration.description
                )
            });
    }
}

async fn apply_version(pool: &sqlx::AnyPool, backend: Backend, down: bool) {
    let migration = migrator(backend)
        .iter()
        .find(|m| m.version == VERSION && m.migration_type.is_down_migration() == down)
        .unwrap_or_else(|| panic!("{backend:?}: migration {VERSION} (down: {down}) is embedded"));
    sqlx::raw_sql(migration.sql.as_ref())
        .execute(pool)
        .await
        .unwrap_or_else(|error| panic!("{backend:?}: apply {VERSION} (down: {down}): {error}"));
}

/// A session row as the schema before the migration takes it.
async fn insert_session(pool: &sqlx::AnyPool, backend: Backend, id: &str) {
    let org = match backend {
        Backend::Sqlite => "$2",
        Backend::Postgres => "CAST($2 AS UUID)",
    };
    sqlx::query(&format!(
        "INSERT INTO sessions (id, org_id, status, started_at) \
         VALUES ($1, {org}, 'completed', '2026-11-07T00:00:00Z')"
    ))
    .bind(id)
    .bind(ORG)
    .execute(pool)
    .await
    .unwrap_or_else(|error| panic!("{backend:?}: session {id}: {error}"));
}

/// An `imported_sessions` row whose recording generation is `generation`.
async fn insert_import(pool: &sqlx::AnyPool, backend: Backend, id: &str, generation: i64) {
    sqlx::query(
        "INSERT INTO imported_sessions (session_id, org_id, origin_node, agent, \
         native_session_id, converter_version, native_len, native_sha256, imported_at, \
         updated_at, recording_generation) \
         VALUES ($1, $2, 'exec-1', 'codex', $1, 1, 10, $3, 'now', 'now', $4)",
    )
    .bind(id)
    .bind(ORG)
    .bind("ab".repeat(32))
    .bind(generation)
    .execute(pool)
    .await
    .unwrap_or_else(|error| panic!("{backend:?}: import {id}: {error}"));
}

/// Every session's `(id, imported, recording_generation)`, by id.
async fn properties(pool: &sqlx::AnyPool) -> Vec<(String, i64, Option<i64>)> {
    sqlx::query("SELECT id, imported, recording_generation FROM sessions ORDER BY id")
        .fetch_all(pool)
        .await
        .expect("read the session properties")
        .iter()
        .map(|row| {
            (
                row.try_get("id").expect("id"),
                row.try_get("imported").expect("imported"),
                row.try_get("recording_generation").expect("recording_generation"),
            )
        })
        .collect()
}

async fn has_generation_column(pool: &sqlx::AnyPool, backend: Backend) -> bool {
    let sql = match backend {
        Backend::Sqlite => {
            "SELECT COUNT(*) FROM pragma_table_info('sessions') WHERE name = 'recording_generation'"
        }
        Backend::Postgres => {
            "SELECT COUNT(*) FROM information_schema.columns \
             WHERE table_schema = current_schema() AND table_name = 'sessions' \
             AND column_name = 'recording_generation'"
        }
    };
    let count: i64 = sqlx::query_scalar(sql).fetch_one(pool).await.expect("columns");
    count == 1
}

async fn exercise(log: &mut TestLog, pool: &sqlx::AnyPool, backend: Backend) {
    apply_below(pool, backend, VERSION).await;
    if backend == Backend::Postgres {
        sqlx::query(
            "INSERT INTO orgs (id, name, slug) VALUES (CAST($1 AS UUID), 'fsa10', 'fsa10')",
        )
        .bind(ORG)
        .execute(pool)
        .await
        .expect("org row");
        // As a converged hosted database has it: the backfill must put
        // FORCE back.
        sqlx::raw_sql("ALTER TABLE sessions FORCE ROW LEVEL SECURITY")
            .execute(pool)
            .await
            .expect("force RLS on sessions");
    }
    assert!(
        !has_generation_column(pool, backend).await,
        "{backend:?}: negative control, the previous head has no property"
    );

    // Before the migration: one session imported (and re-imported twice, so
    // its generation is 3), one live.
    insert_session(pool, backend, "a-imported").await;
    insert_session(pool, backend, "b-live").await;
    insert_import(pool, backend, "a-imported", 3).await;
    sqlx::query("UPDATE sessions SET imported = 1 WHERE id = 'a-imported'")
        .execute(pool)
        .await
        .expect("mark the import as the build before FSA10 does");

    apply_version(pool, backend, false).await;
    let converted = properties(pool).await;
    log.record(format!("{backend:?}: after the upgrade {converted:?}"));
    assert_eq!(
        converted,
        vec![
            ("a-imported".to_string(), 1, Some(3)),
            ("b-live".to_string(), 0, None),
        ],
        "{backend:?}: the marked row converts with its generation"
    );
    if backend == Backend::Postgres {
        let forced: Vec<(String, bool)> = sqlx::query_as(
            "SELECT relname::text, relforcerowsecurity FROM pg_catalog.pg_class \
             WHERE oid IN ('sessions'::regclass, 'imported_sessions'::regclass) \
             ORDER BY relname",
        )
        .fetch_all(pool)
        .await
        .expect("read the FORCE flags");
        assert_eq!(
            forced,
            vec![
                ("imported_sessions".to_string(), false),
                ("sessions".to_string(), true),
            ],
            "the backfill restores FORCE exactly where it was set"
        );
    }

    // An older build registers an import after the upgrade: it writes the
    // `imported_sessions` row, then marks the session.
    insert_session(pool, backend, "c-older-build").await;
    insert_import(pool, backend, "c-older-build", 1).await;
    sqlx::query("UPDATE sessions SET imported = 1 WHERE id = 'c-older-build'")
        .execute(pool)
        .await
        .expect("an older build marks its import");
    // This build registers one: it sets the generation only.
    insert_session(pool, backend, "d-this-build").await;
    sqlx::query(
        "UPDATE sessions SET recording_generation = COALESCE(recording_generation, 1) \
         WHERE id = 'd-this-build'",
    )
    .execute(pool)
    .await
    .expect("this build starts the generation");
    // Unrelated writes to a live session leave it alone.
    sqlx::query("UPDATE sessions SET status = 'failed' WHERE id = 'b-live'")
        .execute(pool)
        .await
        .expect("a status update");
    let mirrored = properties(pool).await;
    log.record(format!("{backend:?}: after mixed writes {mirrored:?}"));
    assert_eq!(
        mirrored,
        vec![
            ("a-imported".to_string(), 1, Some(3)),
            ("b-live".to_string(), 0, None),
            ("c-older-build".to_string(), 1, Some(1)),
            ("d-this-build".to_string(), 1, Some(1)),
        ],
        "{backend:?}: the triggers keep the marker and the property in step"
    );
    let refused = sqlx::query("UPDATE sessions SET recording_generation = 0 WHERE id = 'b-live'")
        .execute(pool)
        .await;
    assert!(refused.is_err(), "{backend:?}: a generation starts at 1");

    // Down, then up again: the column goes, every row stays, and the
    // upgrade converts them again.
    apply_version(pool, backend, true).await;
    assert!(
        !has_generation_column(pool, backend).await,
        "{backend:?}: down"
    );
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
        .fetch_one(pool)
        .await
        .expect("count");
    assert_eq!(
        remaining, 4,
        "{backend:?}: the down migration keeps the rows"
    );
    apply_version(pool, backend, false).await;
    assert_eq!(
        properties(pool).await,
        vec![
            ("a-imported".to_string(), 1, Some(3)),
            ("b-live".to_string(), 0, None),
            ("c-older-build".to_string(), 1, Some(1)),
            ("d-this-build".to_string(), 1, Some(1)),
        ],
        "{backend:?}: forward again"
    );
}

/// A fresh SQLite file with no migration applied.
async fn fresh_sqlite_pool(path: &std::path::Path) -> sqlx::AnyPool {
    sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&format!("sqlite:{}?mode=rwc", path.display()))
        .await
        .expect("open a fresh SQLite file")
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

/// A fresh database of its own on the ephemeral PostgreSQL cluster, so the
/// previous head can be applied from scratch.
struct FreshPostgres {
    admin: sqlx::AnyPool,
    database: String,
    pool: sqlx::AnyPool,
}

impl FreshPostgres {
    async fn create() -> Self {
        let admin_url = postgres_url();
        let admin = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect(&admin_url)
            .await
            .expect("connect as the cluster administrator");
        let database = format!("ah_fsa10_{}", uuid::Uuid::new_v4().simple());
        sqlx::raw_sql(&format!("CREATE DATABASE {database}"))
            .execute(&admin)
            .await
            .expect("create a fresh database");
        let database_url = {
            let without_query = admin_url.split('?').next().unwrap_or(&admin_url);
            let (base, _) = without_query.rsplit_once('/').expect("url database");
            format!("{base}/{database}")
        };
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await
            .expect("connect to the fresh database");
        Self {
            admin,
            database,
            pool,
        }
    }

    async fn drop_database(self) {
        self.pool.close().await;
        sqlx::raw_sql(&format!("DROP DATABASE {}", self.database))
            .execute(&self.admin)
            .await
            .expect("drop the fresh database");
    }
}

#[tokio::test]
async fn the_imported_marker_converts_to_the_recording_generation_on_both_backends() {
    let mut log = TestLog::new("sessions-recording-generation-migration");
    sqlx::any::install_default_drivers();

    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = fresh_sqlite_pool(&dir.path().join("previous-head.db")).await;
    exercise(&mut log, &sqlite, Backend::Sqlite).await;
    sqlite.close().await;

    let postgres = FreshPostgres::create().await;
    exercise(&mut log, &postgres.pool, Backend::Postgres).await;
    postgres.drop_database().await;
}
