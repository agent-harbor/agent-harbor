// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The store of the fleet balance history (`fleet_balance_samples`,
//! `fleet_balance_waste`; `specs/Fleet-Balance/Balance-Model.md`, Balance
//! history; FBAL-M4).
//!
//! # Mocks
//!
//! None. Every test runs against the real migrated schema, on a SQLite file
//! and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided by the
//! ephemeral cluster of `scripts/with-ephemeral-postgres.sh`): its absence
//! fails the test rather than skipping half of it. Each test uses fresh
//! organization ids. The store runs in a transaction of a plain pooled
//! connection here; the forced tenant floor the hosted request role adds on
//! PostgreSQL is converged by `ah-migrate` (`REQUEST_SIGNED_TENANT_TABLES`).

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::{
    BalanceSampleRow, Database, FleetBalanceHistory, PoolConfig, PostgresConfig, SslMode, WasteRow,
};
use test_log::TestLog;

fn org() -> String {
    format!("org-{}", uuid::Uuid::new_v4().simple())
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

fn quota_expired(account: &str, reset: &str, at: &str, amount: f64) -> WasteRow {
    WasteRow {
        kind: "quota_expired".to_string(),
        dedupe_key: format!("{account}|rolling_5h|{reset}"),
        at: at.to_string(),
        subject: account.to_string(),
        amount,
        tag: None,
    }
}

/// Samples kept per pool and time; waste recorded once per key, listed in
/// time order within the range; refusals of empty or negative values; and
/// the scoping by organization.
async fn history(log: &mut TestLog, db: &Database) {
    let (org_a, org_b) = (org(), org());
    let mut tx = db.pool().begin().await.expect("transaction A");
    let sample = |pool: &str, at: &str| BalanceSampleRow {
        pool: pool.to_string(),
        at: at.to_string(),
        document: format!("{{\"at\":\"{at}\"}}"),
    };
    for (pool, at) in [
        ("any", "2026-12-11T10:05:00.000000Z"),
        ("any", "2026-12-11T10:00:00.000000Z"),
        ("macos", "2026-12-11T10:00:00.000000Z"),
        ("any", "2026-12-11T11:00:00.000000Z"),
    ] {
        assert!(
            FleetBalanceHistory::insert_sample(tx.as_mut(), &org_a, &sample(pool, at))
                .await
                .expect("insert sample")
        );
    }
    assert!(
        !FleetBalanceHistory::insert_sample(
            tx.as_mut(),
            &org_a,
            &sample("any", "2026-12-11T10:00:00.000000Z")
        )
        .await
        .expect("insert again"),
        "one sample per pool and time"
    );
    let any = FleetBalanceHistory::samples(
        tx.as_mut(),
        &org_a,
        "any",
        "2026-12-11T10:00:00.000000Z",
        "2026-12-11T11:00:00.000000Z",
    )
    .await
    .expect("samples");
    log.record(format!("any: {any:?}"));
    assert_eq!(
        any.iter().map(|s| s.at.as_str()).collect::<Vec<_>>(),
        vec!["2026-12-11T10:00:00.000000Z", "2026-12-11T10:05:00.000000Z"],
        "the pool's samples in [from, to), oldest first"
    );

    let event = quota_expired("claude:a", "1", "2026-12-11T09:00:00.000000Z", 6.0);
    assert!(
        FleetBalanceHistory::record_waste(tx.as_mut(), &org_a, &event)
            .await
            .expect("waste")
    );
    assert!(
        !FleetBalanceHistory::record_waste(
            tx.as_mut(),
            &org_a,
            &WasteRow {
                amount: 9.0,
                ..event.clone()
            }
        )
        .await
        .expect("waste again"),
        "the same event is recorded once"
    );
    let later = quota_expired("claude:b", "2", "2026-12-11T11:30:00.000000Z", 1.5);
    assert!(
        FleetBalanceHistory::record_waste(tx.as_mut(), &org_a, &later)
            .await
            .expect("waste")
    );
    for bad in [
        WasteRow {
            subject: String::new(),
            ..event.clone()
        },
        WasteRow {
            amount: -1.0,
            ..event.clone()
        },
        WasteRow {
            amount: f64::NAN,
            ..event.clone()
        },
    ] {
        assert!(
            FleetBalanceHistory::record_waste(tx.as_mut(), &org_a, &bad).await.is_err(),
            "{bad:?}"
        );
    }
    let listed = FleetBalanceHistory::waste(
        tx.as_mut(),
        &org_a,
        "2026-12-11T00:00:00.000000Z",
        "2026-12-12T00:00:00.000000Z",
    )
    .await
    .expect("waste list");
    assert_eq!(listed, vec![event.clone(), later.clone()]);
    let early = FleetBalanceHistory::waste(
        tx.as_mut(),
        &org_a,
        "2026-12-11T00:00:00.000000Z",
        "2026-12-11T10:00:00.000000Z",
    )
    .await
    .expect("waste list");
    assert_eq!(early, vec![event.clone()], "within the range only");
    tx.commit().await.expect("commit A");

    let mut tx = db.pool().begin().await.expect("transaction B");
    assert!(
        FleetBalanceHistory::samples(tx.as_mut(), &org_b, "any", "0000", "9999")
            .await
            .expect("samples B")
            .is_empty()
    );
    assert!(
        FleetBalanceHistory::waste(tx.as_mut(), &org_b, "0000", "9999")
            .await
            .expect("waste B")
            .is_empty()
    );
    // B records the same key as its own event; A's is untouched.
    assert!(
        FleetBalanceHistory::record_waste(tx.as_mut(), &org_b, &event)
            .await
            .expect("waste B")
    );
    tx.commit().await.expect("commit B");
}

#[tokio::test]
async fn fleet_balance_history_store_sqlite() {
    let mut log = TestLog::new("fleet_balance_history_store_sqlite");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Database::open_sqlite_path(&dir.path().join("history.db"), &PoolConfig::default())
        .await
        .expect("open SQLite");
    history(&mut log, &db).await;
}

#[tokio::test]
async fn fleet_balance_history_store_postgres() {
    let mut log = TestLog::new("fleet_balance_history_store_postgres");
    let db = open_postgres().await;
    history(&mut log, &db).await;
}
