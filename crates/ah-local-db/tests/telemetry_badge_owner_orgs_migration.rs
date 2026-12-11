// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Migration `20261204000300_telemetry_badge_owner_orgs` on **populated**
//! databases, SQLite and PostgreSQL, and the store over the relation it
//! creates (`specs/Public-Telemetry-Badges.md` § "Badge Scope Across
//! Organizations", badge milestone M9).
//!
//! The migration creates `badge_owner_orgs`, the owner-scoped projection of
//! the organizations a badge owner has had a session in, and seeds it from
//! the owners' existing sessions and ledger rows. This test applies every
//! migration before it, seeds sessions and ledger rows (the ledger through
//! the production store, so its rows and per-organization observations are
//! the ones the badge service writes), runs the full migration set on the
//! same database and checks that:
//!
//! - each owner has one row per organization their tasks ran sessions in or
//!   their ledger names, with the earliest ledger time where the ledger names
//!   it and the migration's time where only a session does;
//! - a task without a recorded creator, and a task without a session, seed
//!   nothing;
//! - `BadgeOwnerOrgStore` reads the rows sorted, records a new organization,
//!   keeps the first time of one already recorded, and refuses an empty user
//!   or organization;
//! - the revert drops the relation.
//!
//! On a converged hosted database forced row security hides `sessions`,
//! `tasks` and the ledger from the migration login, so the seed reads
//! nothing there; that posture is the hosted tests' (`ah-rest-server`
//! `hosted_rls_boot`), and this test covers the seed's own statement.
//!
//! No mocks: real SQLite files and the ephemeral PostgreSQL the `just test-*`
//! recipes provide (`DATABASE_URL`).

#[path = "support/test_log.rs"]
mod test_log;

use ah_domain_types::telemetry_badge::{
    BadgeCommitObservation, BadgePullRequestAction, BadgePullRequestObservation,
};
use ah_local_db::dialect::portable;
use ah_local_db::migrations::{
    POSTGRES_MIGRATOR, SQLITE_MIGRATOR, run_postgres_migrations, run_sqlite_migrations,
};
use ah_local_db::{BadgeLedgerStore, BadgeObserver, BadgeOwnerOrgStore};
use sqlx::migrate::Migrator;
use sqlx::postgres::PgConnectOptions;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{AnyPool, ConnectOptions, Connection, Row};
use std::borrow::Cow;
use std::str::FromStr;
use test_log::TestLog;

const VERSION: i64 = 20261204000300;

const SQLITE_DOWN: &str =
    include_str!("../migrations/20261204000300_telemetry_badge_owner_orgs.down.sql");
const POSTGRES_DOWN: &str =
    include_str!("../migrations/postgres/20261204000300_telemetry_badge_owner_orgs.down.sql");

/// The three organizations of the scenario (UUIDs: PostgreSQL's
/// `sessions.org_id` and `tasks.org_id` are `uuid`).
const ORG_A: &str = "0a000000-0000-4000-8000-00000000000a";
const ORG_B: &str = "0b000000-0000-4000-8000-00000000000b";
const ORG_C: &str = "0c000000-0000-4000-8000-00000000000c";

/// When bob's ledger rows were observed (Unix seconds).
const BOB_COMMIT_AT: u64 = 1_000;
const BOB_REQUEST_AT: u64 = 2_000;

/// The embedded migration set of `migrator` up to, and excluding, `version`.
fn migrations_before(migrator: &Migrator, version: i64) -> Migrator {
    Migrator {
        migrations: Cow::Owned(migrator.iter().filter(|m| m.version < version).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// The backend a check runs on: its name in the log and assertions, and
/// whether `sessions.org_id` and `tasks.org_id` are `uuid` (PostgreSQL),
/// which a text parameter must be cast to.
#[derive(Clone, Copy)]
struct Backend {
    name: &'static str,
    uuid_orgs: bool,
}

const SQLITE: Backend = Backend {
    name: "sqlite",
    uuid_orgs: false,
};
const POSTGRES: Backend = Backend {
    name: "postgres",
    uuid_orgs: true,
};

impl Backend {
    /// The placeholder of an organization id bound into `sessions` or
    /// `tasks`.
    fn org_param(self) -> &'static str {
        if self.uuid_orgs {
            "CAST(? AS UUID)"
        } else {
            "?"
        }
    }
}

/// `sql` (with `?` placeholders) in `pool`'s dialect.
async fn sql(pool: &AnyPool, sql: &str) -> String {
    portable(pool, sql).await.expect("dialect")
}

/// The current time, Unix seconds.
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs()
}

/// Seed the pre-migration database on `pool`: the three organizations,
/// alice's session in A (no ledger row), bob's ledger commit under B and
/// request under C (no session readable here), a session of a task with no
/// creator in B, and a task of alice's in C with no session.
async fn seed(pool: &AnyPool, backend: Backend) {
    let org = backend.org_param();
    // The organizations the tasks reference (`tasks.org_id` is a foreign
    // key into `orgs`).
    let insert_org = sql(
        pool,
        &format!("INSERT INTO orgs (id, name, slug, status) VALUES ({org}, ?, ?, 'active')"),
    )
    .await;
    for (index, id) in [ORG_A, ORG_B, ORG_C].into_iter().enumerate() {
        let slug = format!("badge-owner-orgs-{index}");
        sqlx::query(&insert_org)
            .bind(id)
            .bind(&slug)
            .bind(&slug)
            .execute(pool)
            .await
            .expect("seed organization");
    }
    let insert_task = sql(
        pool,
        &format!(
            "INSERT INTO tasks (id, org_id, prompt, status, created_by_user_id) \
             VALUES (?, {org}, 'badge', 'running', ?)"
        ),
    )
    .await;
    let insert_session = sql(
        pool,
        &format!(
            "INSERT INTO sessions (id, org_id, task_id, status, started_at) \
             VALUES (?, {org}, ?, 'completed', '2026-12-01T00:00:00Z')"
        ),
    )
    .await;
    for (task, org, creator) in [
        ("task-alice-a", ORG_A, Some("alice")),
        ("task-nobody-b", ORG_B, None),
        ("task-alice-c", ORG_C, Some("alice")),
    ] {
        sqlx::query(&insert_task)
            .bind(task)
            .bind(org)
            .bind(creator)
            .execute(pool)
            .await
            .expect("seed task");
    }
    for (session, org, task) in [
        ("session-alice-a", ORG_A, "task-alice-a"),
        ("session-nobody-b", ORG_B, "task-nobody-b"),
    ] {
        sqlx::query(&insert_session)
            .bind(session)
            .bind(org)
            .bind(task)
            .execute(pool)
            .await
            .expect("seed session");
    }
    let ledger = BadgeLedgerStore::new(pool);
    ledger
        .record_commit(
            &BadgeObserver {
                user_id: "bob",
                org_id: ORG_B,
            },
            &BadgeCommitObservation {
                session_id: "session-bob-b".to_string(),
                repo_fingerprint: "a".repeat(64),
                project_fingerprint: "f".repeat(64),
                commit_sha: "1".repeat(40),
                patch_id_sha256: Some("d".repeat(64)),
                message_digest_sha256: None,
                lines_added: 3,
                lines_removed: 1,
                doc_lines_delta: 0,
                observed_at: BOB_COMMIT_AT,
            },
        )
        .await
        .expect("bob's commit");
    ledger
        .record_pull_request(
            &BadgeObserver {
                user_id: "bob",
                org_id: ORG_C,
            },
            &BadgePullRequestObservation {
                session_id: "session-bob-c".to_string(),
                repo_fingerprint: "a".repeat(64),
                forge_kind: "github".to_string(),
                pr_number: 7,
                head_sha: Some("2".repeat(40)),
                action: BadgePullRequestAction::Opened,
                observed_at: BOB_REQUEST_AT,
            },
        )
        .await
        .expect("bob's request");
}

/// Every projection row, `user|org|first_recorded_at`, in key order.
async fn projection_rows(pool: &AnyPool) -> Vec<(String, String, i64)> {
    sqlx::query(
        "SELECT user_id, org_id, first_recorded_at FROM badge_owner_orgs ORDER BY user_id, org_id",
    )
    .fetch_all(pool)
    .await
    .expect("projection rows")
    .iter()
    .map(|row| {
        (
            row.try_get("user_id").expect("user_id"),
            row.try_get("org_id").expect("org_id"),
            row.try_get("first_recorded_at").expect("first_recorded_at"),
        )
    })
    .collect()
}

/// What both engines must show after the upgrade of the seeded database,
/// migrated no earlier than `migrated_from` (Unix seconds).
async fn check_upgraded(log: &mut TestLog, pool: &AnyPool, backend: Backend, migrated_from: u64) {
    let backend = backend.name;
    let rows = projection_rows(pool).await;
    log.record(format!("{backend} seeded projection: {rows:?}"));
    let keys: Vec<(&str, &str)> =
        rows.iter().map(|(user, org, _)| (user.as_str(), org.as_str())).collect();
    assert_eq!(
        keys,
        vec![("alice", ORG_A), ("bob", ORG_B), ("bob", ORG_C)],
        "{backend}: one row per organization a creator's session ran in or the ledger names; \
         none for a task without a creator or without a session"
    );
    let migrated_at = i64::try_from(migrated_from).expect("time");
    assert!(
        rows[0].2 >= migrated_at && rows[0].2 <= migrated_at + 600,
        "{backend}: a session-only organization is recorded at the migration's time: {rows:?}"
    );
    assert_eq!(
        (rows[1].2, rows[2].2),
        (
            i64::try_from(BOB_COMMIT_AT).expect("time"),
            i64::try_from(BOB_REQUEST_AT).expect("time")
        ),
        "{backend}: a ledger organization is recorded at its earliest ledger time"
    );

    let store = BadgeOwnerOrgStore::new(pool);
    assert_eq!(
        store.org_ids("bob").await.expect("bob's organizations"),
        vec![ORG_B.to_string(), ORG_C.to_string()],
        "{backend}: sorted"
    );
    assert!(store.org_ids("nobody").await.expect("none").is_empty());
    store.record("alice", ORG_C, 5).await.expect("record a new organization");
    store.record("alice", ORG_C, 9).await.expect("record it again");
    store.record("alice", ORG_A, 1).await.expect("record a seeded organization");
    let alice: Vec<(String, i64)> = projection_rows(pool)
        .await
        .into_iter()
        .filter(|(user, _, _)| user == "alice")
        .map(|(_, org, at)| (org, at))
        .collect();
    assert_eq!(
        alice,
        vec![(ORG_A.to_string(), rows[0].2), (ORG_C.to_string(), 5)],
        "{backend}: a recorded organization keeps its first time"
    );
    for (user, org) in [("", ORG_A), ("alice", " ")] {
        assert!(
            store.record(user, org, 1).await.is_err(),
            "{backend}: a user and an organization are required ({user:?}, {org:?})"
        );
    }
}

/// The revert drops the relation; rolled back so the database stays
/// upgraded for whatever runs after.
async fn check_revert(log: &mut TestLog, pool: &AnyPool, backend: Backend, down: &str) {
    let backend = backend.name;
    let mut connection = pool.acquire().await.expect("connection");
    let mut tx = connection.begin().await.expect("begin");
    sqlx::raw_sql(down).execute(&mut *tx).await.expect("revert");
    let gone = sqlx::query("SELECT COUNT(*) FROM badge_owner_orgs")
        .fetch_one(&mut *tx)
        .await
        .map(|_| "a row");
    log.record(format!("{backend} read after the revert: {gone:?}"));
    assert!(gone.is_err(), "{backend}: the revert drops the relation");
    tx.rollback().await.expect("rollback");
}

#[tokio::test]
async fn test_badge_owner_orgs_migration_seeds_a_populated_database() {
    sqlx::any::install_default_drivers();
    let mut log = TestLog::new("badge-owner-orgs-migration");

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
    .expect("apply the migrations before the owner projection");
    connection.close().await.expect("close");
    let url = format!("sqlite://{}?mode=rw", path.display());
    let pool = AnyPool::connect(&url).await.expect("open sqlite as any");
    seed(&pool, SQLITE).await;
    pool.close().await;
    let migrated_from = unix_now();
    let mut connection = options.connect().await.expect("reopen sqlite");
    run_sqlite_migrations(&mut connection, &SQLITE_MIGRATOR)
        .await
        .expect("upgrade sqlite");
    connection.close().await.expect("close");
    let pool = AnyPool::connect(&url).await.expect("open sqlite as any");
    check_upgraded(&mut log, &pool, SQLITE, migrated_from).await;
    check_revert(&mut log, &pool, SQLITE, SQLITE_DOWN).await;
    pool.close().await;

    // PostgreSQL, in a database of its own.
    let admin_url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the `just test-*` recipes provide; \
         refusing a vacuous pass",
    );
    let admin = PgConnectOptions::from_str(&admin_url).expect("parse DATABASE_URL");
    let database = format!("badge_owner_orgs_{}", uuid::Uuid::new_v4().simple());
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
        .expect("apply the migrations before the owner projection");
        let pg_url = options.to_url_lossy();
        let pool = AnyPool::connect(pg_url.as_str()).await.expect("connect as any");
        seed(&pool, POSTGRES).await;
        let migrated_from = unix_now();
        run_postgres_migrations(&mut connection, &POSTGRES_MIGRATOR)
            .await
            .expect("upgrade postgres");
        check_upgraded(&mut log, &pool, POSTGRES, migrated_from).await;
        check_revert(&mut log, &pool, POSTGRES, POSTGRES_DOWN).await;
        pool.close().await;
        connection.close().await.expect("close");
    }
    sqlx::query(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .execute(&mut admin_connection)
        .await
        .expect("drop database");
}
