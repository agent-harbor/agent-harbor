// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The database-time helpers of the HA layer (`db_time`,
//! `specs/Durable-Execution-State-and-HA.md` M4 §4): "now" is read inside the
//! database, never on the host, and printed in one shape on both backends
//! (`YYYY-MM-DDTHH:MM:SS.mmmZ`) so lease deadlines compare as strings. The
//! module's unit test covers `db_now` and `db_now_plus` on SQLite; these cover
//! the backend probes, the connection-scoped variants, the offsets and the
//! PostgreSQL path.
//!
//! # Mocks
//!
//! None. Every test runs against a real database: an in-memory SQLite one, and
//! PostgreSQL, which is mandatory (`DATABASE_URL`, provided by the ephemeral
//! cluster of `scripts/with-ephemeral-postgres.sh`): its absence fails the
//! PostgreSQL test rather than skipping it.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::db_time::{backend_is_postgres, conn_is_postgres};
use ah_local_db::{
    Database, PoolConfig, PostgresConfig, SslMode, db_now, db_now_conn, db_now_plus,
    db_now_plus_conn,
};
use chrono::{DateTime, Utc};
use test_log::TestLog;

/// Parse a database time, asserting the one shape both backends print.
fn parse_db_time(value: &str) -> DateTime<Utc> {
    let shape_ok = value.len() == 24
        && value.as_bytes()[10] == b'T'
        && value.as_bytes()[19] == b'.'
        && value.ends_with('Z');
    assert!(shape_ok, "not YYYY-MM-DDTHH:MM:SS.mmmZ: {value:?}");
    DateTime::parse_from_rfc3339(value)
        .unwrap_or_else(|error| panic!("{value:?} is not RFC 3339: {error}"))
        .with_timezone(&Utc)
}

/// Assert that `later` is `offset_secs` after `earlier`, give or take the
/// time the test took between the two reads, in either order: well under a
/// minute, and below every non-zero offset checked (ninety seconds or more).
fn assert_offset(earlier: &str, later: &str, offset_secs: i64) {
    let elapsed = parse_db_time(later) - parse_db_time(earlier);
    let skew = (elapsed - chrono::Duration::seconds(offset_secs)).abs();
    assert!(
        skew < chrono::Duration::seconds(60),
        "{later} is not {offset_secs}s after {earlier} (elapsed {elapsed})"
    );
}

/// Read the clock through every helper of `db` and check the shapes and the
/// offsets; `postgres` is the backend the probes must report.
async fn check_clock(log: &mut TestLog, db: &Database, postgres: bool) {
    let pool = db.pool();
    assert_eq!(backend_is_postgres(pool).await.expect("probe"), postgres);

    let now = db_now(pool).await.expect("db_now");
    let past = db_now_plus(pool, -90).await.expect("db_now_plus");
    let future = db_now_plus(pool, 3_600).await.expect("db_now_plus");
    log.record(format!("pool: now {now}, -90s {past}, +3600s {future}"));
    parse_db_time(&now);
    assert_offset(&past, &now, 90);
    assert_offset(&now, &future, 3_600);
    assert!(
        past < now && now < future,
        "the strings order as the times do"
    );

    let mut conn = pool.acquire().await.expect("acquire");
    assert_eq!(conn_is_postgres(&mut conn), postgres);
    let conn_now = db_now_conn(&mut conn).await.expect("db_now_conn");
    let conn_later = db_now_plus_conn(&mut conn, 600).await.expect("db_now_plus_conn");
    let conn_earlier = db_now_plus_conn(&mut conn, -600).await.expect("db_now_plus_conn");
    log.record(format!(
        "connection: now {conn_now}, +600s {conn_later}, -600s {conn_earlier}"
    ));
    assert_offset(&conn_now, &conn_later, 600);
    assert_offset(&conn_earlier, &conn_now, 600);
    assert_offset(&now, &conn_now, 0);
}

/// Fails if a helper stops reading the clock inside SQLite, stops printing the
/// shared shape, or stops applying its offset.
#[tokio::test]
async fn sqlite_reads_now_in_the_shared_shape_with_offsets() {
    let mut log = TestLog::new("db_time_sqlite");
    let db = Database::open_in_memory().await.expect("open database");
    check_clock(&mut log, &db, false).await;
}

/// Fails if a helper stops recognising PostgreSQL, or stops printing its
/// transaction timestamp in the shape SQLite prints.
#[tokio::test]
async fn postgres_reads_now_in_the_shared_shape_with_offsets() {
    let mut log = TestLog::new("db_time_postgres");
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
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
    let db = Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates");
    check_clock(&mut log, &db, true).await;
}
