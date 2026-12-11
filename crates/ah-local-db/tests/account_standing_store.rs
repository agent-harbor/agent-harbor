// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How the hub's standing records ([`AccountStandingStore`],
//! `specs/Account-Onboarding.md` § the standing record, `MAS-AREQ8` of
//! `specs/Credentials-Management.md`) end a write the database does not
//! take.
//!
//! A merge runs in its own transaction and is retried a bounded number of
//! times when it lost a race (a concurrent first write of the same account
//! made its insert a no-op, or a unique violation); any other database error
//! is reported at once. Either way the caller gets an error back: a write
//! never spins.
//!
//! # Mocks
//!
//! None: an in-memory SQLite database with the real migrated schema, and the
//! PostgreSQL of `DATABASE_URL` (mandatory, provided by the ephemeral cluster
//! of `scripts/with-ephemeral-postgres.sh`; its absence fails the test
//! rather than passing it vacuously). One SQLite test adds a trigger that
//! drops every insert into `account_standings`, which is what a write sees
//! when a concurrent first write of the same account wins each of its
//! attempts; the PostgreSQL test runs a real concurrent first write. The
//! merge code is unchanged.

#[path = "support/test_log.rs"]
mod test_log;

use std::time::Duration;

use ah_domain_types::account_standing::{
    AccountStanding, AccountStandingRecord, StandingSource, StandingState,
};
use ah_local_db::{AccountStandingStore, Database, Error, PoolConfig, PostgresConfig, SslMode};
use sqlx::Row as _;
use test_log::TestLog;

/// How long a merge may take before the test calls it stuck. A merge that
/// ends takes milliseconds here; this bound only turns a write that never
/// ends into a failure instead of a hung test run.
const STUCK: Duration = Duration::from_secs(30);

fn record(account_id: &str, state: StandingState, since_ms: i64) -> AccountStandingRecord {
    AccountStandingRecord {
        account_id: account_id.to_string(),
        standing: AccountStanding {
            state,
            detail: "card expired".to_string(),
            since_ms,
            source: Some(StandingSource::Operator),
            actor: "dev-a/alice".to_string(),
        },
    }
}

/// Fails if a write the schema refuses (an account id shorter than
/// `<agent>:<name>` allows) is retried instead of reported: the refusal is
/// not a lost race, and retrying it can never succeed.
#[tokio::test]
async fn a_write_the_schema_refuses_is_reported_at_once() {
    let mut log = TestLog::new("account-standing-refused-write");
    let db = Database::open_in_memory().await.expect("open the database");
    let store = AccountStandingStore::new(db.pool());

    let refused = record("ab", StandingState::Suspended, 1_000);
    let outcome = tokio::time::timeout(STUCK, store.merge("0", &refused, 5))
        .await
        .expect("a refused write returns instead of being retried without end");
    let error = outcome.expect_err("the schema refuses an account id of two characters");
    log.record(format!("refused write: {error:?}"));
    assert!(
        matches!(error, Error::Database(_)),
        "the database's own refusal is reported: {error:?}"
    );
    assert_eq!(store.get("0", "ab").await.expect("read"), None);
    assert!(store.list("0").await.expect("list").is_empty());

    // The refusal is about that record only: a valid one is stored.
    let valid = record("claude:work", StandingState::Suspended, 1_000);
    assert!(store.merge("0", &valid, 6).await.expect("a valid write"));
    assert_eq!(
        store.get("0", "claude:work").await.expect("read"),
        Some(valid.standing)
    );
}

/// Fails if a first write that keeps losing the race to a concurrent first
/// write is retried without end, or ends in anything but a conflict.
#[tokio::test]
async fn a_first_write_that_keeps_losing_the_race_ends_in_a_conflict() {
    let mut log = TestLog::new("account-standing-lost-races");
    let db = Database::open_in_memory().await.expect("open the database");
    // Every insert is dropped without an error, as when the row a concurrent
    // first write inserted makes `ON CONFLICT DO NOTHING` a no-op.
    sqlx::query(
        "CREATE TRIGGER every_first_write_loses BEFORE INSERT ON account_standings \
         BEGIN SELECT RAISE(IGNORE); END",
    )
    .execute(db.pool())
    .await
    .expect("create the trigger");
    let store = AccountStandingStore::new(db.pool());

    let suspended = record("claude:work", StandingState::Suspended, 1_000);
    let outcome = tokio::time::timeout(STUCK, store.merge("0", &suspended, 5))
        .await
        .expect("a write that keeps losing gives up instead of retrying without end");
    let error = outcome.expect_err("no attempt stored the record");
    log.record(format!("every attempt lost: {error:?}"));
    assert!(
        matches!(error, Error::Conflict(_)),
        "a lost race is reported as a conflict: {error:?}"
    );
    assert_eq!(store.get("0", "claude:work").await.expect("read"), None);

    // Once nothing races it, the same record is stored by the next merge.
    sqlx::query("DROP TRIGGER every_first_write_loses")
        .execute(db.pool())
        .await
        .expect("drop the trigger");
    assert!(store.merge("0", &suspended, 6).await.expect("an uncontended write"));
    assert_eq!(
        store.get("0", "claude:work").await.expect("read"),
        Some(suspended.standing)
    );
}

async fn open_postgres() -> Database {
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
            max_connections: 8,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates")
}

/// Wait until a session of this database waits on a lock while inserting an
/// account standing: the condition the race below needs, polled rather than
/// slept on. Bounded, so a write that never waits fails the test.
async fn until_an_insert_waits_on_a_lock(db: &Database) {
    for _ in 0..600 {
        let waiting: i64 = sqlx::query(
            "SELECT COUNT(*) AS n FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock' \
             AND query LIKE 'INSERT INTO account_standings%'",
        )
        .fetch_one(db.pool())
        .await
        .expect("read pg_stat_activity")
        .try_get("n")
        .expect("count");
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the merge never waited on the concurrent first write");
}

/// Fails if a first write that loses one race (on PostgreSQL a concurrent
/// first write of the same account commits while this one waits to insert,
/// so its insert does nothing) is reported instead of retried: the retry
/// reads the winner's record and merges into it.
#[tokio::test]
async fn a_first_write_that_loses_one_race_is_retried_and_merged() {
    let mut log = TestLog::new("account-standing-one-lost-race-postgres");
    let db = open_postgres().await;
    let org = format!("race-{}", uuid::Uuid::new_v4().simple());

    // The rival first write, left uncommitted: invisible to the merge's
    // read, but its row makes the merge's insert wait.
    let mut rival = db.pool().begin().await.expect("the rival's transaction");
    sqlx::query(
        "INSERT INTO account_standings \
         (org_id, account_id, state, detail, since_ms, source, actor, updated_at_ms) \
         VALUES ($1, 'claude:work', 'suspended', 'card expired', 1000, 'operator', \
         'dev-b/bob', 1)",
    )
    .bind(&org)
    .execute(&mut *rival)
    .await
    .expect("the rival's first write");

    let later = record("claude:work", StandingState::Disabled, 2_000);
    let merge = tokio::spawn({
        let pool = db.pool().clone();
        let org = org.clone();
        let later = later.clone();
        async move { AccountStandingStore::new(&pool).merge(&org, &later, 5).await }
    });
    until_an_insert_waits_on_a_lock(&db).await;
    rival.commit().await.expect("the rival wins the race");

    let changed = tokio::time::timeout(STUCK, merge)
        .await
        .expect("the merge returns")
        .expect("the merge task")
        .expect("a lost race is retried, not reported");
    log.record(format!(
        "merge after a lost race changed the record: {changed}"
    ));
    assert!(changed, "the later record wins the merge with the rival's");
    assert_eq!(
        AccountStandingStore::new(db.pool())
            .get(&org, "claude:work")
            .await
            .expect("read"),
        Some(later.standing)
    );
}
