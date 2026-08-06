// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per Logging Guidelines: test code may use print macros for debugging output.
#![allow(clippy::disallowed_methods)]

//! Org-Team **OT7** follow-up: the LIVE executor-seconds metering accrual stamps
//! the acting `team_id` onto the immutable `usage_ledger`, so the OT7 rollup
//! reflects REAL attributed usage — not just seeded rows — while billing stays
//! org-scoped (the org total is unchanged; team is only an attribution
//! dimension).
//!
//! `verify_live_metering_attributes_team` drives the real platform accrual path
//! (`ah_platform_api::executor_metering::accrue_executor_seconds_for_team`) over
//! the in-memory-SQLite platform schema (the same harness the OT7 rollup
//! integration test uses), then asserts:
//!   - the accrued `usage_ledger` row carries the acting team's `team_id`;
//!   - the OT7 rollup (`roll_up_org_usage`) groups the seconds under that team;
//!   - the org total equals the SUM of the per-team quantities (billing is
//!     org-scoped and UNCHANGED by the added attribution).
//!
//! The token / share accrual paths write different (non-rollup) meters and carry
//! no acting-team at their call sites today; this covers the rollup-relevant
//! executor path end-to-end. See the change report for the token/share note.

use ah_platform_api::executor_metering::accrue_executor_seconds_for_team;
use ah_platform_api::usage_rollup::roll_up_org_usage;
use sqlx::AnyPool;
use sqlx::any::install_default_drivers;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::str::FromStr;
use std::sync::Once;

static INSTALL: Once = Once::new();

fn ensure_drivers() {
    INSTALL.call_once(|| {
        install_default_drivers();
    });
}

/// A shared in-memory SQLite pool with the full platform schema applied (mirrors
/// the OT7 `usage_rollup_integration` harness).
async fn setup_db(db_name: &str) -> AnyPool {
    ensure_drivers();
    let shared_url = format!("sqlite:file:{}?mode=memory&cache=shared", db_name);
    let sqlite_opts = SqliteConnectOptions::from_str(&shared_url).unwrap().create_if_missing(true);
    let sqlite_pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(2)
        .connect_with(sqlite_opts)
        .await
        .expect("sqlite connect");
    let any_pool = sqlx::any::AnyPoolOptions::new()
        .max_connections(2)
        .connect(&shared_url)
        .await
        .expect("any pool connect");
    ah_platform_api::schema::run_migrations(
        &any_pool,
        &ah_platform_api::test_support::TEST_ORG_CONTEXT_KEY,
    )
    .await
    .expect("run platform sqlite migrations");
    std::mem::forget(sqlite_pool);
    any_pool
}

#[tokio::test]
async fn verify_live_metering_attributes_team() {
    let pool = setup_db("ot7_live_metering_team").await;
    let signer = ah_platform_api::test_support::org_context_signer_for_tests();

    let org = "org-live-metering";
    sqlx::query("INSERT INTO orgs (id, name, slug, status, plan) VALUES ($1, 'Live', 'live', 'active', 'team')")
        .bind(org)
        .execute(&pool)
        .await
        .unwrap();

    let ps = "2026-07-01T00:00:00.000Z";
    let pe = "2026-07-01T01:00:00.000Z";

    // Accrue REAL executor-seconds under two teams plus an org-level (no team)
    // host, exactly as the live accrual sweep does when it reads each managed
    // executor's OT5 `team_id`.
    accrue_executor_seconds_for_team(
        &pool,
        &signer,
        org,
        Some("team-a"),
        "exec-a",
        "standard",
        "x86_64",
        ps,
        pe,
        7200,
        139,
    )
    .await
    .expect("accrue team-a");
    accrue_executor_seconds_for_team(
        &pool,
        &signer,
        org,
        Some("team-b"),
        "exec-b",
        "standard",
        "x86_64",
        ps,
        pe,
        3600,
        139,
    )
    .await
    .expect("accrue team-b");
    accrue_executor_seconds_for_team(
        &pool, &signer, org, None, // org-level / unattributed host
        "exec-c", "standard", "x86_64", ps, pe, 1800, 139,
    )
    .await
    .expect("accrue org-level");

    // --- (1) The accrued ledger row carries the acting team's team_id. ---
    let team_a_row: Option<String> = sqlx::query_scalar(
        "SELECT CAST(team_id AS TEXT) FROM usage_ledger \
         WHERE org_id = $1 AND meter = 'executor_seconds' AND grain_key = $2",
    )
    .bind(org)
    .bind(format!("exec-a:{ps}"))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        team_a_row.as_deref(),
        Some("team-a"),
        "the live metered row records the acting team's team_id"
    );
    let org_level_row: Option<String> = sqlx::query_scalar(
        "SELECT CAST(team_id AS TEXT) FROM usage_ledger \
         WHERE org_id = $1 AND meter = 'executor_seconds' AND grain_key = $2",
    )
    .bind(org)
    .bind(format!("exec-c:{ps}"))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        org_level_row, None,
        "an org-level accrual leaves team_id NULL (not the org id)"
    );

    // --- (2) The OT7 rollup groups the seconds under the team; the org total is
    //         the SUM of per-team quantities (billing is org-scoped, UNCHANGED). ---
    let mut conn = pool.acquire().await.unwrap();
    let rollup = roll_up_org_usage(&mut conn, org).await.expect("rollup");

    assert_eq!(
        rollup.executor_seconds.org_total, 12600,
        "org total = 7200 + 3600 + 1800 (what bills; unchanged by attribution)"
    );
    assert!(
        rollup.executor_seconds.rolls_up(),
        "org_total == Σ per-team quantities (the OT7 rollup invariant)"
    );
    let find = |meter: &ah_platform_api::usage_rollup::MeterRollup, id: Option<&str>| -> i64 {
        meter
            .by_team
            .iter()
            .find(|t| t.team_id.as_deref() == id)
            .map(|t| t.quantity)
            .unwrap_or(-1)
    };
    assert_eq!(
        find(&rollup.executor_seconds, Some("team-a")),
        7200,
        "team-a's REAL attributed seconds appear in the rollup"
    );
    assert_eq!(find(&rollup.executor_seconds, Some("team-b")), 3600);
    assert_eq!(
        find(&rollup.executor_seconds, None),
        1800,
        "the org-level (NULL team) bucket carries the unattributed host"
    );
    // 12600 s / 3600 = 3.5 h — hours derive from the org total.
    assert_eq!(rollup.executor_hours, 3.5);
}
