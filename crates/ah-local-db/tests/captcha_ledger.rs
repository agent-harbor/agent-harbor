// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The captcha spend ledger on the server (`ah_local_db::CaptchaLedgerStore`;
//! `specs/Browser-Automation/Browser-Command.md` § "Solving a captcha", step
//! 5; milestone AQ12).
//!
//! # Mocks
//!
//! None. Each test runs the real store over a SQLite file and, for the
//! PostgreSQL leg, over a fresh database of its own in the real PostgreSQL
//! that `DATABASE_URL` names (`scripts/with-ephemeral-postgres.sh`); the leg
//! fails, never skips, without it. "Two servers" are two independently
//! opened [`Database`]s on the same file or database. Organizations, users
//! and providers are invented.

#[path = "support/test_log.rs"]
mod test_log;

use std::str::FromStr as _;

use ah_local_db::{
    CaptchaCapKind, CaptchaLedgerStore, CaptchaReservationRequest, CaptchaReserveOutcome,
    CaptchaSettleOutcome, Database, PoolConfig, PostgresConfig, SslMode,
};
use sqlx::ConnectOptions as _;
use sqlx::postgres::PgConnectOptions;
use test_log::TestLog;

const NOW: i64 = 1_800_000_000_000;
const MONTH: &str = "2027-01";

fn request<'a>(
    org: &'a str,
    user: &'a str,
    organization_cap: Option<u64>,
    user_cap: Option<u64>,
    amount: u64,
) -> CaptchaReservationRequest<'a> {
    CaptchaReservationRequest {
        org_id: org,
        user_id: user,
        provider: "fixture-solver",
        currency: "USD",
        month: MONTH,
        organization_cap_minor: organization_cap,
        user_cap_minor: user_cap,
        amount_minor: amount,
        session_id: "session-fixture",
        attempt_id: "captcha-fixture",
        now_ms: NOW,
    }
}

async fn sqlite_pair() -> (tempfile::TempDir, Database, Database) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("server.sqlite");
    let first = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect("open SQLite");
    let second = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect("open SQLite again");
    (dir, first, second)
}

fn with_database(url: &str, database: &str) -> String {
    let (base, query) = match url.split_once('?') {
        Some((base, query)) => (base, Some(query)),
        None => (url, None),
    };
    let (server, _) = base.rsplit_once('/').expect("DATABASE_URL names a database");
    match query {
        Some(query) => format!("{server}/{database}?{query}"),
        None => format!("{server}/{database}"),
    }
}

async fn open_postgres(url: &str) -> Database {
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
    Database::open_postgres(url, &config)
        .await
        .expect("postgres opens and migrates")
}

/// Run `body` with two databases on a fresh PostgreSQL database of its own,
/// dropped afterwards.
async fn in_fresh_postgres<F, Fut>(label: &str, body: F)
where
    F: FnOnce(Database, Database) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let mut log = TestLog::new(label);
    let admin_url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name a real PostgreSQL (scripts/with-ephemeral-postgres.sh); refusing \
         a vacuous pass",
    );
    let admin = PgConnectOptions::from_str(&admin_url).expect("parse DATABASE_URL");
    let database = format!("captcha_ledger_{}", uuid::Uuid::new_v4().simple());
    let mut admin_connection = admin.connect().await.expect("connect admin");
    sqlx::query(&format!("CREATE DATABASE {database}"))
        .execute(&mut admin_connection)
        .await
        .expect("create database");
    log.record(format!("created {database}"));
    let url = with_database(&admin_url, &database);
    let first = open_postgres(&url).await;
    let second = open_postgres(&url).await;
    let outcome = tokio::spawn(body(first, second)).await;
    sqlx::query(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .execute(&mut admin_connection)
        .await
        .expect("drop database");
    if let Err(error) = outcome {
        std::panic::resume_unwind(error.into_panic());
    }
}

/// Two servers on one database, two users of one organization, reserving at
/// once: every reservation that fits both caps is made, none more; a
/// refusal names the cap it would pass; the sums never pass either cap.
async fn concurrent_reservations_fit_both_caps(first: Database, second: Database) {
    // The organization allows 1000; each user 600; a solve reserves 100.
    let mut tasks = Vec::new();
    for index in 0..24 {
        let database = if index % 2 == 0 {
            first.clone()
        } else {
            second.clone()
        };
        let user = if index % 3 == 0 { "user-b" } else { "user-a" };
        tasks.push(tokio::spawn(async move {
            CaptchaLedgerStore::new(database.pool())
                .reserve(&request("org-1", user, Some(1000), Some(600), 100))
                .await
                .expect("reserve")
        }));
    }
    let mut reserved = 0;
    let mut refused_by = Vec::new();
    for task in tasks {
        match task.await.expect("task") {
            CaptchaReserveOutcome::Reserved { .. } => reserved += 1,
            CaptchaReserveOutcome::CapReached { cap, .. } => refused_by.push(cap),
            other => panic!("unexpected {other:?}"),
        }
    }
    let store = CaptchaLedgerStore::new(first.pool());
    let organization = store.spend("org-1", "fixture-solver", "USD", MONTH, None).await.unwrap();
    let a = store
        .spend("org-1", "fixture-solver", "USD", MONTH, Some("user-a"))
        .await
        .unwrap();
    let b = store
        .spend("org-1", "fixture-solver", "USD", MONTH, Some("user-b"))
        .await
        .unwrap();
    assert!(organization.spent_minor <= 1000, "{organization:?}");
    assert!(a.spent_minor <= 600 && b.spent_minor <= 600, "{a:?} {b:?}");
    assert_eq!(organization.spent_minor, a.spent_minor + b.spent_minor);
    assert_eq!(organization.attempts, reserved);
    // Each user can reach 6 solves and both 12, so the organization's 1000
    // is always reached: exactly 10, whatever the order.
    assert_eq!(reserved, 10, "refusals: {refused_by:?}");
    assert_eq!(refused_by.len(), 14);

    // Each refusal names the cap it would pass.
    let store = CaptchaLedgerStore::new(second.pool());
    for _ in 0..2 {
        assert!(matches!(
            store
                .reserve(&request("org-2", "user-a", Some(300), Some(200), 100))
                .await
                .unwrap(),
            CaptchaReserveOutcome::Reserved { .. }
        ));
    }
    assert_eq!(
        store
            .reserve(&request("org-2", "user-a", Some(300), Some(200), 100))
            .await
            .unwrap(),
        CaptchaReserveOutcome::CapReached {
            cap: CaptchaCapKind::User,
            spent_minor: 200,
            cap_minor: 200
        }
    );
    assert!(matches!(
        store
            .reserve(&request("org-2", "user-b", Some(300), Some(200), 100))
            .await
            .unwrap(),
        CaptchaReserveOutcome::Reserved { .. }
    ));
    assert_eq!(
        store
            .reserve(&request("org-2", "user-b", Some(300), Some(200), 100))
            .await
            .unwrap(),
        CaptchaReserveOutcome::CapReached {
            cap: CaptchaCapKind::Organization,
            spent_minor: 300,
            cap_minor: 300
        }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_concurrent_reservations_fit_both_caps() {
    let (_dir, first, second) = sqlite_pair().await;
    concurrent_reservations_fit_both_caps(first, second).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postgres_concurrent_reservations_fit_both_caps() {
    in_fresh_postgres(
        "captcha-ledger-concurrent",
        concurrent_reservations_fit_both_caps,
    )
    .await;
}

/// A settlement replaces its reservation once; the same settlement again
/// changes nothing, from either server.
async fn a_settlement_applies_once(first: Database, second: Database) {
    let store = CaptchaLedgerStore::new(first.pool());
    let CaptchaReserveOutcome::Reserved { reservation_id } =
        store.reserve(&request("org-1", "user-a", Some(1000), None, 300)).await.unwrap()
    else {
        panic!("reserved");
    };
    assert_eq!(
        store.settle("org-1", &reservation_id, Some(120), NOW).await.unwrap(),
        CaptchaSettleOutcome::Settled { overcharged: false }
    );
    assert_eq!(
        CaptchaLedgerStore::new(second.pool())
            .settle("org-1", &reservation_id, Some(120), NOW)
            .await
            .unwrap(),
        CaptchaSettleOutcome::AlreadySettled
    );
    for user in [None, Some("user-a")] {
        let spend = store.spend("org-1", "fixture-solver", "USD", MONTH, user).await.unwrap();
        assert_eq!(spend.spent_minor, 120, "{user:?}");
        assert_eq!(spend.attempts, 1, "{user:?}");
    }
    assert_eq!(
        store.settle("org-1", "no-such-reservation", Some(1), NOW).await.unwrap(),
        CaptchaSettleOutcome::Unknown
    );
    // No report: the reservation stays counted.
    let CaptchaReserveOutcome::Reserved { reservation_id } =
        store.reserve(&request("org-1", "user-a", Some(1000), None, 300)).await.unwrap()
    else {
        panic!("reserved");
    };
    store.settle("org-1", &reservation_id, None, NOW).await.unwrap();
    assert_eq!(
        store
            .spend("org-1", "fixture-solver", "USD", MONTH, None)
            .await
            .unwrap()
            .spent_minor,
        420
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_a_settlement_applies_once() {
    let (_dir, first, second) = sqlite_pair().await;
    a_settlement_applies_once(first, second).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_a_settlement_applies_once() {
    in_fresh_postgres("captcha-ledger-settle-once", a_settlement_applies_once).await;
}

/// A cost above the reservation is counted and suspends the provider for the
/// organization for the month, until it is re-enabled; another organization
/// is not affected.
async fn an_overcharge_suspends_until_reenabled(first: Database, _second: Database) {
    let store = CaptchaLedgerStore::new(first.pool());
    let CaptchaReserveOutcome::Reserved { reservation_id } =
        store.reserve(&request("org-1", "user-a", Some(5000), None, 300)).await.unwrap()
    else {
        panic!("reserved");
    };
    assert_eq!(
        store.settle("org-1", &reservation_id, Some(900), NOW).await.unwrap(),
        CaptchaSettleOutcome::Settled { overcharged: true }
    );
    assert_eq!(
        store
            .spend("org-1", "fixture-solver", "USD", MONTH, None)
            .await
            .unwrap()
            .spent_minor,
        900
    );
    assert!(matches!(
        store.reserve(&request("org-1", "user-b", Some(5000), None, 300)).await.unwrap(),
        CaptchaReserveOutcome::Suspended { since_ms: NOW }
    ));
    assert!(matches!(
        store.reserve(&request("org-2", "user-c", Some(5000), None, 300)).await.unwrap(),
        CaptchaReserveOutcome::Reserved { .. }
    ));
    assert!(
        store
            .reenable("org-1", "fixture-solver", MONTH, "admin-fixture", NOW + 1)
            .await
            .unwrap()
    );
    assert!(
        !store
            .reenable("org-1", "fixture-solver", MONTH, "admin-fixture", NOW + 2)
            .await
            .unwrap()
    );
    let suspension = store.suspension("org-1", "fixture-solver", MONTH).await.unwrap().unwrap();
    assert_eq!(suspension.reenabled_by.as_deref(), Some("admin-fixture"));
    assert!(matches!(
        store.reserve(&request("org-1", "user-b", Some(5000), None, 300)).await.unwrap(),
        CaptchaReserveOutcome::Reserved { .. }
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_an_overcharge_suspends_until_reenabled() {
    let (_dir, first, second) = sqlite_pair().await;
    an_overcharge_suspends_until_reenabled(first, second).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_an_overcharge_suspends_until_reenabled() {
    in_fresh_postgres(
        "captcha-ledger-overcharge",
        an_overcharge_suspends_until_reenabled,
    )
    .await;
}
