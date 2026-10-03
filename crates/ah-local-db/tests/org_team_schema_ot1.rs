// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per Logging Guidelines: test code may use print macros for debugging output.
#![allow(clippy::disallowed_methods)]

//! OT1 verification tests for the Org/Team schema (Org-Team.milestones.org OT1;
//! Organizations-and-Teams.md §Implementation Scope → Database schema).
//!
//! - `test_teams_and_team_members_schema_roundtrip` — the `teams` +
//!   `team_members` tables exist with the modeled columns/indexes; a team
//!   references exactly one org (org_id FK + org-scoped UNIQUE(org_id, slug))
//!   and cannot be re-parented.
//! - `test_org_stays_rls_boundary_team_is_subscope` — RLS keys on `org_id`
//!   (teams/team_members carry the denormalized org_id and are registered in
//!   the platform RLS `tenant_tables[]` array); `team_id` is a nullable
//!   app-layer sub-scope with NO `team_id` RLS predicate / `current_team_id()`
//!   GUC.
//! - `test_team_owned_tables_have_nullable_team_id` — the team-owned tables
//!   carry a nullable `team_id` (NULL ⇒ org-level) while org/billing/isolation
//!   tables do not.
//!
//! All three run against the SQLite in-memory store, which applies the full
//! migration set on open.

use ah_local_db::Database;
use sqlx::{AnyPool, Row};
use std::path::PathBuf;

/// Column names for `table` (via `PRAGMA table_info`).
async fn columns(pool: &AnyPool, table: &str) -> Vec<String> {
    let rows = sqlx::query(&format!("PRAGMA table_info({table})"))
        .fetch_all(pool)
        .await
        .unwrap_or_default();
    rows.iter().map(|r| r.get::<String, _>("name")).collect()
}

/// `Some(true)` if `col` on `table` is nullable, `Some(false)` if NOT NULL,
/// `None` if the column is absent. Reads the `notnull` flag from
/// `PRAGMA table_info`, tolerating the i32/i64 ambiguity of the sqlx Any driver.
async fn column_nullable(pool: &AnyPool, table: &str, col: &str) -> Option<bool> {
    let rows = sqlx::query(&format!("PRAGMA table_info({table})"))
        .fetch_all(pool)
        .await
        .unwrap_or_default();
    for r in &rows {
        if r.get::<String, _>("name") == col {
            let notnull = r
                .try_get::<i64, _>("notnull")
                .or_else(|_| r.try_get::<i32, _>("notnull").map(|v| v as i64))
                .unwrap_or(0);
            return Some(notnull == 0);
        }
    }
    None
}

/// The `CREATE` SQL text for a named schema object from `sqlite_master`.
async fn schema_sql(pool: &AnyPool, name: &str) -> Option<String> {
    let row = sqlx::query("SELECT sql FROM sqlite_master WHERE name = ?")
        .bind(name)
        .fetch_optional(pool)
        .await
        .unwrap();
    row.and_then(|r| r.try_get::<String, _>("sql").ok())
}

/// The set of parent tables referenced by `table`'s foreign keys.
async fn fk_targets(pool: &AnyPool, table: &str) -> Vec<String> {
    let rows = sqlx::query(&format!("PRAGMA foreign_key_list({table})"))
        .fetch_all(pool)
        .await
        .unwrap_or_default();
    rows.iter().map(|r| r.get::<String, _>("table")).collect()
}

async fn index_names(pool: &AnyPool, table: &str) -> Vec<String> {
    let rows = sqlx::query(&format!("PRAGMA index_list({table})"))
        .fetch_all(pool)
        .await
        .unwrap_or_default();
    rows.iter().map(|r| r.get::<String, _>("name")).collect()
}

#[tokio::test]
async fn test_teams_and_team_members_schema_roundtrip() {
    let db = Database::open_in_memory().await.expect("open in-memory sqlite");
    let pool = db.pool();

    // --- teams: modeled columns present ---
    let team_cols = columns(pool, "teams").await;
    for c in [
        "id",
        "org_id",
        "name",
        "slug",
        "status",
        "created_at",
        "updated_at",
    ] {
        assert!(
            team_cols.contains(&c.to_string()),
            "teams missing column '{c}': {team_cols:?}"
        );
    }

    // --- team_members: modeled columns present (mirrors org_members) ---
    let member_cols = columns(pool, "team_members").await;
    for c in [
        "id",
        "team_id",
        "org_id",
        "user_id",
        "role",
        "status",
        "joined_at",
    ] {
        assert!(
            member_cols.contains(&c.to_string()),
            "team_members missing column '{c}': {member_cols:?}"
        );
    }

    // --- A team references EXACTLY ONE org via a FK to orgs (no re-parenting) ---
    let team_fks = fk_targets(pool, "teams").await;
    assert!(
        team_fks.iter().any(|t| t == "orgs"),
        "teams.org_id must FK to orgs(id) so a team is bound to one org: {team_fks:?}"
    );
    // Org-scoped identity: the slug is unique WITHIN an org (org_id is part of
    // the key), so a slug cannot be re-homed to another org.
    let teams_sql = schema_sql(pool, "teams").await.expect("teams DDL");
    assert!(
        teams_sql.contains("UNIQUE (org_id, slug)"),
        "teams must be UNIQUE(org_id, slug): {teams_sql}"
    );

    // --- team_members FKs: team + org + user ---
    let member_fks = fk_targets(pool, "team_members").await;
    for parent in ["teams", "orgs", "users"] {
        assert!(
            member_fks.iter().any(|t| t == parent),
            "team_members must FK to {parent}: {member_fks:?}"
        );
    }

    // --- Partial-unique on the LIVE membership row (mirrors org_members) ---
    let member_indexes = index_names(pool, "team_members").await;
    assert!(
        member_indexes.iter().any(|n| n == "one_live_membership_per_team_user"),
        "team_members missing partial-unique index: {member_indexes:?}"
    );
    let idx_sql = schema_sql(pool, "one_live_membership_per_team_user")
        .await
        .expect("partial-unique index DDL");
    assert!(
        idx_sql.contains("status = 'active'"),
        "membership uniqueness must be partial on status='active': {idx_sql}"
    );

    // --- Insert roundtrip: org -> user -> team -> member ---
    sqlx::query("INSERT INTO orgs (id, name, slug) VALUES ('org-ot1', 'OT1 Org', 'org-ot1')")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO users (id, email) VALUES ('usr-ot1', 'ot1@example.com')")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO teams (id, org_id, name, slug) VALUES ('team-ot1', 'org-ot1', 'Alpha', 'alpha')",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO team_members (id, team_id, org_id, user_id, role) \
         VALUES ('tm-ot1', 'team-ot1', 'org-ot1', 'usr-ot1', 'team_admin')",
    )
    .execute(pool)
    .await
    .unwrap();

    let row = sqlx::query(
        "SELECT t.org_id AS torg, m.role AS role FROM teams t \
         JOIN team_members m ON m.team_id = t.id WHERE t.id = 'team-ot1'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("torg"), "org-ot1");
    assert_eq!(row.get::<String, _>("role"), "team_admin");

    // --- Org-scoped slug uniqueness is enforced (a duplicate (org, slug) fails).
    // This holds regardless of the foreign_keys pragma (a UNIQUE index always
    // enforces), and is what pins a team's identity within its org. ---
    let dup = sqlx::query(
        "INSERT INTO teams (id, org_id, name, slug) VALUES ('team-ot1-b', 'org-ot1', 'Alpha2', 'alpha')",
    )
    .execute(pool)
    .await;
    assert!(
        dup.is_err(),
        "a second team with the same (org_id, slug) must be rejected"
    );

    db.close().await;
}

#[tokio::test]
async fn test_org_stays_rls_boundary_team_is_subscope() {
    let db = Database::open_in_memory().await.expect("open in-memory sqlite");
    let pool = db.pool();

    // teams + team_members carry the (denormalized) org_id that keys RLS.
    assert!(
        columns(pool, "teams").await.contains(&"org_id".to_string()),
        "teams must carry org_id (the RLS isolation key)"
    );
    let member_cols = columns(pool, "team_members").await;
    assert!(
        member_cols.contains(&"org_id".to_string()),
        "team_members must carry the denormalized org_id (RLS key)"
    );
    // The membership row's org_id is the isolation key and is NOT NULL, so a
    // membership can never be org-less (cannot cross orgs).
    assert_eq!(
        column_nullable(pool, "team_members", "org_id").await,
        Some(false),
        "team_members.org_id must be NOT NULL (isolation key)"
    );
    // team_id, by contrast, is a nullable sub-scope on team-owned tables.
    assert_eq!(
        column_nullable(pool, "sessions", "team_id").await,
        Some(true),
        "sessions.team_id must be a NULLABLE app-layer sub-scope"
    );

    // The platform RLS schema registers teams/team_members in tenant_tables[]
    // (so they inherit org_id = current_org_id()), and defines NO team_id
    // predicate or current_team_id() GUC — team filtering is app-layer only.
    let rls = read_platform_rls_sql();
    assert!(
        rls.contains("'teams'"),
        "rls.sql tenant_tables[] must include 'teams'"
    );
    assert!(
        rls.contains("'team_members'"),
        "rls.sql tenant_tables[] must include 'team_members'"
    );
    // Strip `--` comments before checking for a team GUC: prose comments may name
    // `current_team_id()` to explain its deliberate ABSENCE. Only executable SQL
    // must be free of it.
    let rls_sql_only: String = rls
        .lines()
        .map(|line| line.split_once("--").map(|(code, _)| code).unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !rls_sql_only.contains("current_team_id"),
        "there must be NO current_team_id() GUC in executable SQL — team is not an RLS boundary"
    );

    db.close().await;
}

/// Read the authoritative platform RLS schema. It lives in the platform
/// submodule, one level up from this crate. A missing file is a real failure
/// (the OT1 rls.sql registration is part of this change).
fn read_platform_rls_sql() -> String {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let path = manifest
        .join("../../platform/crates/ah-platform-api/src/schema/rls.sql")
        .canonicalize()
        .unwrap_or_else(|e| {
            panic!(
                "platform rls.sql not resolvable from {}: {e}",
                manifest.display()
            )
        });
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
}

#[tokio::test]
async fn test_team_owned_tables_have_nullable_team_id() {
    let db = Database::open_in_memory().await.expect("open in-memory sqlite");
    let pool = db.pool();

    // Team-owned tables: nullable team_id (NULL ⇒ org-level). This is the exact
    // OT1 set from Organizations-and-Teams.md's team-owned categories that carry
    // org_id in the ah-local-db SQLite store.
    let team_owned = [
        // core resources
        "workspaces",
        "repos",
        "repository_catalog",
        "sessions",
        "tasks",
        "drafts",
        "starting_points",
        // session/task satellites
        "task_launch_params",
        "events",
        "fs_snapshots",
        "feedback_requests",
        "session_suggestions",
        // scheduling
        "scheduled_tasks",
        "scheduled_task_runs",
        "scheduled_task_run_extras",
        "scheduled_tasks_wakeup_signals",
        // delegated-agent ownership
        "delegated_agents",
        "delegated_agent_workspace_templates",
        // executors
        "hosted_executor_assignments",
    ];
    for table in team_owned {
        assert_eq!(
            column_nullable(pool, table, "team_id").await,
            Some(true),
            "team-owned table '{table}' must carry a NULLABLE team_id"
        );
    }

    // Org/billing/isolation tables: NO team_id (they stay org-only). Only tables
    // that actually exist in the ah-local-db SQLite store are asserted (the
    // commercial billing tables live exclusively in the platform-api schema).
    // NOTE: `vault_team_members` and `instance_leases` are deliberately absent
    // here — each already carries its OWN pre-existing `team_id` column with an
    // unrelated meaning (the crypto key-directory's free-form logical team id,
    // and the executor-lease team slot respectively), distinct from the OT1
    // sub-scope. `vault_objects`/`vault_devices` stand in as vault-family
    // isolation tables that correctly carry no team_id.
    let org_only = [
        "orgs",
        "audit_events",
        "vault_objects",
        "vault_devices",
        "tenant_data_keys",
        "share_grants",
        "login_requests",
        "commands",
        "operations",
        "org_cell_routes",
        "config_fragments",
        "config_files",
    ];
    for table in org_only {
        // Guard against a false pass: the table must actually exist (else
        // PRAGMA table_info is empty and team_id would read as "absent" too).
        let cols = columns(pool, table).await;
        assert!(
            !cols.is_empty(),
            "expected org-only table '{table}' to exist in the store"
        );
        assert!(
            !cols.contains(&"team_id".to_string()),
            "org/billing/isolation table '{table}' must NOT carry team_id: {cols:?}"
        );
    }

    // `executor_gateways` is connection ownership (Durable-Execution-State-and-HA.md
    // §4), one lease per executor id AND organization: an attested executor id
    // is not unique across organizations, so `org_id` (the tenant of the SVID
    // the connection presented) is part of its key. OT1 once gave it a team
    // scope too; that stays dropped, because an executor's team scope lives on
    // its enrollment record (`issued_svids`) and in
    // `executor_team_authorizations` (Organizations-and-Teams.md "Executors").
    let gateway_columns = columns(pool, "executor_gateways").await;
    assert!(
        gateway_columns.contains(&"org_id".to_string()),
        "executor_gateways must key its lease by organization: {gateway_columns:?}"
    );
    assert!(
        !gateway_columns.contains(&"team_id".to_string()),
        "executor_gateways must carry no team_id: {gateway_columns:?}"
    );

    db.close().await;
}
