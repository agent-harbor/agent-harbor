// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The query plans of the per-session reads the hub's usage post depends on
//! (`specs/REST-Service/API.md` `POST /api/v1/llm-proxy/usage`, "The hub
//! answers in time"; M2c of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! - The by-session read of a session's launch parameters
//!   ([`ah_local_db::TASK_LAUNCH_PARAMS_BY_SESSION_SQL`]) is an index search
//!   on `idx_task_launch_params_session`, never a scan of the table and its
//!   launch prompts. Each backend's plan is also taken with that index
//!   dropped (inside a rolled-back transaction on PostgreSQL), which must be a
//!   scan: that proves the assertion can see one.
//! - The batched launcher lookup ([`ah_local_db::session_launchers_sql`])
//!   reaches `sessions`, `tasks` and `direct_sessions` by their keys only.
//!
//! The tables hold a few thousand sessions with launch prompts, so a planner
//! that weighs costs (PostgreSQL, after `ANALYZE`) sees a table worth
//! indexing, as on a hub with thousands of sessions. SQLite plans without
//! statistics, as the product's databases do (nothing runs `ANALYZE`).
//!
//! # Mocks
//!
//! None. Both backends run the real migrated schema: a SQLite file and
//! PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided by the
//! ephemeral cluster of `scripts/with-ephemeral-postgres.sh`): its absence
//! fails the test rather than skipping half of it. The rows use fresh ids, so
//! tests sharing the cluster's database never see each other's.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::{
    Database, PoolConfig, PostgresConfig, SslMode, TASK_LAUNCH_PARAMS_BY_SESSION_SQL,
    session_launchers_sql,
};
use sqlx::Row as _;
use test_log::TestLog;

/// Sessions seeded per backend.
const SESSIONS: usize = 3000;
/// The organization the rows belong to (the default one, which both
/// backends' migrations create).
const ORG: &str = "00000000-0000-0000-0000-000000000000";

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
            max_connections: 4,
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

/// Seed `SESSIONS` sessions, each with a task and launch parameters carrying
/// a 2 KiB prompt; every third one is also a direct session. Returns the ids.
async fn seed(db: &Database, prefix: &str) -> Vec<String> {
    let pool = db.pool();
    let postgres = matches!(db.backend(), ah_local_db::DatabaseBackend::Postgres);
    let sql = |text: &str| {
        if postgres {
            let mut out = String::new();
            let mut n = 0;
            for c in text.chars() {
                if c == '?' {
                    n += 1;
                    out.push_str(&format!("${n}"));
                } else {
                    out.push(c);
                }
            }
            out
        } else {
            text.to_string()
        }
    };
    let prompt = "p".repeat(2048);
    let mut tx = pool.begin().await.expect("begin");
    let mut ids = Vec::with_capacity(SESSIONS);
    for index in 0..SESSIONS {
        let session = format!("{prefix}-ses-{index:05}");
        let task = format!("{prefix}-task-{index:05}");
        sqlx::query(&sql(
            "INSERT INTO tasks (id, prompt, created_by_user_id) VALUES (?, ?, ?)",
        ))
        .bind(&task)
        .bind(&prompt)
        .bind(format!("user-{}", index % 7))
        .execute(&mut *tx)
        .await
        .expect("task");
        sqlx::query(&sql(
            "INSERT INTO sessions (id, task_id, status, started_at) VALUES (?, ?, 'completed', '2026-11-17T00:00:00Z')",
        ))
        .bind(&session)
        .bind(&task)
        .execute(&mut *tx)
        .await
        .expect("session");
        sqlx::query(&sql(
            "INSERT INTO task_launch_params (session_id, prompt) VALUES (?, ?)",
        ))
        .bind(&session)
        .bind(&prompt)
        .execute(&mut *tx)
        .await
        .expect("launch parameters");
        if index % 3 == 0 {
            sqlx::query(&sql(
                "INSERT INTO direct_sessions (session_id, org_id, origin_device_id, registered_at, updated_at, launcher_user_id) \
                 VALUES (?, ?, 'device-1', '2026-11-17T00:00:00Z', '2026-11-17T00:00:00Z', 'user-1')",
            ))
            .bind(&session)
            .bind(ORG)
            .execute(&mut *tx)
            .await
            .expect("direct session");
        }
        ids.push(session);
    }
    tx.commit().await.expect("commit");
    // PostgreSQL plans by statistics, which its autovacuum keeps: take them
    // now. SQLite has none unless `ANALYZE` runs, and the product never runs
    // it, so a hub's SQLite plans without them (with them it could use a
    // skip-scan of the `(org_id, session_id)` index instead of a scan).
    if postgres {
        sqlx::query("ANALYZE").execute(pool).await.expect("analyze");
    }
    ids
}

/// The plan of `sql` (with `?` placeholders) for `binds`, one line per node.
async fn plan(conn: &mut sqlx::AnyConnection, sql: &str, binds: &[&str]) -> Vec<String> {
    let postgres = ah_local_db::dialect::portable_conn(conn, "?") != "?";
    let statement = ah_local_db::dialect::portable_conn(conn, sql);
    let explain = if postgres {
        format!("EXPLAIN (COSTS OFF) {statement}")
    } else {
        format!("EXPLAIN QUERY PLAN {statement}")
    };
    let mut query = sqlx::query(&explain);
    for bind in binds {
        query = query.bind(*bind);
    }
    let rows = query.fetch_all(&mut *conn).await.expect("explain");
    rows.iter()
        .map(|row| {
            if postgres {
                row.try_get::<String, _>(0).expect("plan line")
            } else {
                row.try_get::<String, _>("detail").expect("plan detail")
            }
        })
        .collect()
}

fn is_scan_of(line: &str, table: &str) -> bool {
    let line = line.trim();
    // SQLite: `SCAN <table>`; PostgreSQL: `Seq Scan on <table>`.
    line.starts_with(&format!("SCAN {table}")) || line.contains(&format!("Seq Scan on {table}"))
}

async fn check_plans(db: &Database, prefix: &str, log: &mut TestLog) {
    let ids = seed(db, prefix).await;
    let backend = format!("{:?}", db.backend());
    let target = ids[SESSIONS / 2].as_str();

    let mut conn = db.pool().acquire().await.expect("connection");
    let by_session = plan(&mut conn, TASK_LAUNCH_PARAMS_BY_SESSION_SQL, &[target, ORG]).await;
    log.record(format!(
        "{backend} launch parameters by session: {by_session:#?}"
    ));
    assert!(
        by_session.iter().any(|line| line.contains("idx_task_launch_params_session")),
        "{backend}: the read searches idx_task_launch_params_session: {by_session:#?}"
    );
    assert!(
        !by_session.iter().any(|line| is_scan_of(line, "task_launch_params")),
        "{backend}: the read scans no table: {by_session:#?}"
    );

    let launchers_sql = session_launchers_sql(3, true);
    let lookup = [ORG, ORG, ids[1].as_str(), target, "no-such-session"];
    let launchers = plan(&mut conn, &launchers_sql, &lookup).await;
    log.record(format!("{backend} batched launchers: {launchers:#?}"));
    // Any scan, of a table or of an alias (`SCAN s`, `Seq Scan on tasks t`).
    assert!(
        !launchers
            .iter()
            .any(|line| line.trim().starts_with("SCAN ") || line.contains("Seq Scan")),
        "{backend}: the launcher lookup scans no table: {launchers:#?}"
    );
    assert!(
        launchers.len() >= 3,
        "{backend}: the plan reaches the three tables: {launchers:#?}"
    );

    // Vacuity guard: the same read without the index is a scan, which the
    // assertion above would have caught. Rolled back, so the index stays.
    let mut tx = db.pool().begin().await.expect("begin");
    sqlx::query("DROP INDEX idx_task_launch_params_session")
        .execute(&mut *tx)
        .await
        .expect("drop the index");
    drop(conn);
    let without = plan(&mut tx, TASK_LAUNCH_PARAMS_BY_SESSION_SQL, &[target, ORG]).await;
    log.record(format!("{backend} without the index: {without:#?}"));
    tx.rollback().await.expect("rollback");
    assert!(
        !without.iter().any(|line| line.contains("idx_task_launch_params_session")),
        "{backend}: the index is gone in the control: {without:#?}"
    );
    assert!(
        without.iter().any(|line| is_scan_of(line, "task_launch_params")
            || line.contains("Index Scan using idx_task_launch_params_tenant_session")
            || line.contains("Bitmap Heap Scan on task_launch_params")),
        "{backend}: without the index the read walks the table or the whole \
         (org_id, session_id) index: {without:#?}"
    );
}

#[tokio::test]
async fn session_reads_search_their_indexes_on_sqlite_and_postgres() {
    let mut log = TestLog::new("session_reads_search_their_indexes_on_sqlite_and_postgres");
    let dir = tempfile::tempdir().expect("temp dir");
    let sqlite =
        Database::open_sqlite_path(&dir.path().join("plans.sqlite"), &PoolConfig::default())
            .await
            .expect("open SQLite");
    check_plans(&sqlite, "sqlite", &mut log).await;
    let postgres = open_postgres().await;
    let prefix = format!("pg-{}", uuid::Uuid::new_v4().simple());
    check_plans(&postgres, &prefix, &mut log).await;
}
