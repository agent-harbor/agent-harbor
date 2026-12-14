// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `manager-own` scope kind in the spend rollups
//! (`specs/Spend-Circuit-Breakers.md` § "The Manager's own budget", q9,
//! approved 2026-12-14): Manager turns that evaluate no session are kept per
//! user in the same calendar-window rollups as every other scope.
//!
//! Migration `20261214120000_spend_manager_own_scope` widens the rollups'
//! `scope_kind` constraint. On SQLite it rebuilds the table, and on PostgreSQL
//! it replaces the named constraint. Each test writes a `manager-own` row and
//! reads it back through the store. The constraint must still refuse a kind
//! that is not one, which proves the rebuild kept the check rather than
//! dropping it.
//!
//! No mocks: a SQLite file, and the ephemeral PostgreSQL the test recipes
//! provide (`DATABASE_URL`, from `scripts/with-ephemeral-postgres.sh`).

use ah_domain_types::spend::{SpendScopeKind, SpendWindowKind};
use ah_local_db::{
    Database, PoolConfig, PostgresConfig, SpendLedgerStore, SpendRollupKey, SslMode,
};

/// A UTC day's start, Unix milliseconds (2026-12-14T00:00:00Z).
const DAY_START_MS: i64 = 1_797_206_400_000;

/// Write a `manager-own` daily rollup for `user` of `org`, read it back, and
/// check that an unknown scope kind is still refused.
async fn manager_own_rollup_round_trips(db: &Database, org: &str, user: &str) {
    let insert = |kind: &str| {
        format!(
            "INSERT INTO spend_window_rollups \
             (org_id, scope_kind, scope_id, window_kind, window_id, window_start_ms, \
              spent_microdollars, spent_tokens) \
             VALUES ('{org}', '{kind}', '{user}', 'daily', '', {DAY_START_MS}, 1250000, 3400)"
        )
    };
    sqlx::query(&insert("manager-own"))
        .execute(db.pool())
        .await
        .expect("a manager-own rollup is accepted");

    let key = SpendRollupKey {
        scope_kind: SpendScopeKind::ManagerOwn,
        scope_id: user.to_string(),
        window_kind: SpendWindowKind::Daily,
        window_id: String::new(),
        window_start_ms: DAY_START_MS,
    };
    let rollup = SpendLedgerStore::new(db.pool())
        .rollup(org, &key)
        .await
        .expect("read the rollup")
        .expect("the manager-own rollup is there");
    assert_eq!(rollup.key.scope_kind, SpendScopeKind::ManagerOwn);
    assert_eq!(rollup.spent_microdollars, 1_250_000);
    assert_eq!(rollup.spent_tokens, 3400);

    let refused = sqlx::query(&insert("manager-elsewhere")).execute(db.pool()).await;
    assert!(
        refused.is_err(),
        "the scope_kind check still refuses a kind that is not one"
    );
}

#[tokio::test]
async fn sqlite_keeps_a_manager_own_rollup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Database::open_sqlite_path(&dir.path().join("local.sqlite"), &PoolConfig::default())
        .await
        .expect("open SQLite");
    manager_own_rollup_round_trips(&db, "org-a", "user-1").await;
}

#[tokio::test]
async fn postgres_keeps_a_manager_own_rollup() {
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
    let db = Database::open_postgres(&url, &config).await.expect("open PostgreSQL");
    // The cluster is shared by the run: a fresh organization per test.
    let org = format!("org-manager-own-{}", uuid::Uuid::new_v4().simple());
    manager_own_rollup_round_trips(&db, &org, "user-1").await;
}
