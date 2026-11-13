// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA1 end-to-end: `ah workspace migrate [--dry-run]` reconciles the workspace
//! references of a real local database (`specs/Workspace-Repositories.md`
//! §"Identity" → Migration).
//!
//! The database is the machine's own (`$AH_HOME/daemon.sqlite`), created by
//! the production migrations and seeded with every reference family the spec
//! names: path-keyed tasks, sessions, manager channels and scheduled-task
//! payloads; integer-keyed sessions; free-form chat bindings, chat RBAC
//! mappings and delegated agents; and a legacy integer key of the DB workspace
//! configuration scope. The paths are real Git checkouts — enrolled, unenrolled
//! and removed — so step 2 detects workspaces on disk exactly as it would on a
//! developer machine. The real `ah` binary runs with `HOME`, the XDG
//! directories and `AH_HOME` pointed into the test and every inherited `AH_*`
//! variable removed, so no developer state is read or written.
//!
//! # Mocks
//!
//! None.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
#[path = "common/failure_log.rs"]
mod failure_log;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ah_local_db::Database;
use ah_repo::test_helpers::multi_repo::WorkspaceFixture;
use failure_log::FailureLog;
use serde_json::Value;

const ORG: &str = "00000000-0000-0000-0000-000000000000";

/// An identity no workspace of this machine's catalog has.
const FOREIGN_UID: &str = "ws_01J9Z3K7Q8M2N4P6R8S0T2V4W9";

/// An isolated user environment for the `ah` binary.
struct IsolatedUser {
    home: PathBuf,
}

impl IsolatedUser {
    fn new(base: &Path) -> Self {
        let home = base.join("home");
        for dir in [".config", ".local/share", ".local/state", ".cache", "ah"] {
            std::fs::create_dir_all(home.join(dir)).expect("isolated home");
        }
        std::fs::write(home.join(".gitconfig"), "").expect("empty git config");
        Self { home }
    }

    fn database(&self) -> PathBuf {
        self.home.join("ah/daemon.sqlite")
    }

    fn ah(&self, cwd: &Path, args: &[&str], log: &mut FailureLog) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("AH_") {
                cmd.env_remove(key);
            }
        }
        cmd.args(args)
            .current_dir(cwd)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("AH_HOME", self.home.join("ah"))
            .env("AH_LOG_LEVEL", "error")
            .env("GIT_CONFIG_GLOBAL", self.home.join(".gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        let output = cmd.reliable_output().expect("run ah");
        log.output(
            &format!("ah {} (in {})", args.join(" "), cwd.display()),
            &output,
        );
        output
    }

    fn ah_ok(&self, cwd: &Path, args: &[&str], log: &mut FailureLog) -> String {
        let output = self.ah(cwd, args, log);
        assert!(
            output.status.success(),
            "ah {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }
}

/// The identity `.ah-workspace` at `root` carries.
fn identity(root: &Path) -> String {
    let text = std::fs::read_to_string(root.join(".ah-workspace")).expect(".ah-workspace");
    let table: toml::Table = text.parse().expect(".ah-workspace parses");
    table.get("id").and_then(toml::Value::as_str).expect("identity").to_string()
}

/// Every row of the tables the migration may touch, every column quoted, for a
/// byte-for-byte before/after comparison.
async fn snapshot(db: &Database) -> Vec<String> {
    let mut out = Vec::new();
    for table in [
        "tasks",
        "sessions",
        "channels",
        "scheduled_tasks",
        "chat_project_bindings",
        "chat_rbac_mappings",
        "chat_room_bindings",
        "delegated_agents",
        "config_fragments",
        "config_files",
        "workspaces",
    ] {
        let columns: Vec<String> =
            sqlx::query_scalar(&format!("SELECT name FROM pragma_table_info('{table}')"))
                .fetch_all(db.pool())
                .await
                .expect("table columns");
        assert!(!columns.is_empty(), "{table} has columns");
        let row = columns
            .iter()
            .map(|column| format!("quote(\"{column}\")"))
            .collect::<Vec<_>>()
            .join(" || '|' || ");
        let rows: Vec<String> = sqlx::query_scalar(&format!(
            "SELECT '{table}:' || {row} FROM {table} ORDER BY rowid"
        ))
        .fetch_all(db.pool())
        .await
        .expect("snapshot rows");
        out.extend(rows);
    }
    out
}

/// The original reference columns of tasks and sessions, which the real run
/// must preserve.
async fn history(db: &Database) -> Vec<(String, Option<String>, Option<i64>)> {
    let mut rows: Vec<(String, Option<String>, Option<i64>)> =
        sqlx::query_as("SELECT 'task:' || id, workspace_path, NULL FROM tasks ORDER BY id")
            .fetch_all(db.pool())
            .await
            .expect("tasks");
    let sessions: Vec<(String, Option<String>, Option<i64>)> = sqlx::query_as(
        "SELECT 'session:' || id, workspace_path, workspace_id FROM sessions ORDER BY id",
    )
    .fetch_all(db.pool())
    .await
    .expect("sessions");
    rows.extend(sessions);
    rows
}

async fn recorded(db: &Database, table: &str, row: &str) -> Option<String> {
    sqlx::query_scalar(&format!(
        "SELECT workspace_uid FROM {table} WHERE CAST(id AS TEXT) = ?"
    ))
    .bind(row)
    .fetch_one(db.pool())
    .await
    .unwrap_or_else(|error| panic!("{table} {row}: {error}"))
}

/// The report entry of `site` and `row`.
fn entry<'a>(report: &'a Value, site: &str, row: &str) -> &'a Value {
    report["references"]
        .as_array()
        .expect("references")
        .iter()
        .find(|entry| entry["site"] == site && entry["row"] == row)
        .unwrap_or_else(|| panic!("no report entry for {site} {row} in {report:#}"))
}

/// Real local database seeded with path-keyed tasks and sessions,
/// integer-keyed sessions and string references (including an unresolvable
/// path, an ambiguous name, and a path whose checkout declares an identity
/// this machine's catalog does not hold). The dry run reports every mapping
/// and conflict and writes nothing; the real run preserves every task and
/// session row and records exactly the mappings the dry run reported.
///
/// Vacuity guard: the seed counts of every family (path, integer, name, and the
/// legacy configuration key) are asserted non-zero, and the dry run is asserted
/// to report a mapping, an unresolvable path, an ambiguous name and a conflict
/// before its "writes nothing" is checked.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_wa1_migration_reconciles_reference_families() {
    let mut log = FailureLog::new(
        "wa1-migrate",
        "e2e_wa1_migration_reconciles_reference_families",
    );
    let enrolled = WorkspaceFixture::builder().build().expect("enrolled fixture");
    let other = WorkspaceFixture::builder().build().expect("other enrolled fixture");
    let unenrolled = WorkspaceFixture::builder().build().expect("unenrolled fixture");
    // A checkout whose `.ah-workspace` declares an identity this machine's
    // catalog does not hold (a copy enrolled elsewhere, or a hand-written id).
    let foreign = WorkspaceFixture::builder().build().expect("foreign fixture");
    std::fs::write(
        foreign.root.join(".ah-workspace"),
        format!("id = \"{FOREIGN_UID}\"\n"),
    )
    .expect("declare an identity the catalog does not hold");
    let user = IsolatedUser::new(&enrolled.base);
    user.ah_ok(
        &enrolled.root,
        &["workspace", "enroll", "--name", "alpha"],
        &mut log,
    );
    user.ah_ok(
        &other.root,
        &["workspace", "enroll", "--name", "other"],
        &mut log,
    );
    let uid = identity(&enrolled.root);
    let other_uid = identity(&other.root);
    let gone = enrolled.base.join("removed-checkout");

    let db = Database::open_sqlite_path(&user.database(), &Default::default())
        .await
        .expect("the machine's database");
    let alpha_id: i64 = sqlx::query_scalar("SELECT id FROM workspaces WHERE uid = ?")
        .bind(&uid)
        .fetch_one(db.pool())
        .await
        .expect("alpha's catalog row");
    let other_id: i64 = sqlx::query_scalar("SELECT id FROM workspaces WHERE uid = ?")
        .bind(&other_uid)
        .fetch_one(db.pool())
        .await
        .expect("other's catalog row");
    let p = |path: &Path| path.display().to_string();
    let seed = [
        // Two teams of the organization each have a workspace named `shared`.
        "INSERT INTO workspaces (name, team_id, uid) VALUES ('shared', 'team-1', 'ws_01J9Z3K7Q8M2N4P6R8S0T2V4W1')".to_string(),
        "INSERT INTO workspaces (name, team_id, uid) VALUES ('shared', 'team-2', 'ws_01J9Z3K7Q8M2N4P6R8S0T2V4W2')".to_string(),
        // Paths: tasks.
        format!("INSERT INTO tasks (id, prompt, workspace_path) VALUES ('t-mapped', 'p', '{}')", p(&enrolled.root)),
        format!("INSERT INTO tasks (id, prompt, workspace_path) VALUES ('t-gone', 'p', '{}')", p(&gone)),
        format!("INSERT INTO tasks (id, prompt, workspace_path) VALUES ('t-unenrolled', 'p', '{}')", p(&unenrolled.root)),
        format!("INSERT INTO tasks (id, prompt, workspace_path) VALUES ('t-foreign', 'p', '{}')", p(&foreign.root)),
        // Paths and integers: sessions.
        format!("INSERT INTO sessions (id, status, started_at, workspace_path, workspace_id) VALUES ('s-agree', 'completed', 'now', '{}', {alpha_id})", p(&enrolled.root)),
        format!("INSERT INTO sessions (id, status, started_at, workspace_id) VALUES ('s-integer', 'completed', 'now', {other_id})"),
        format!("INSERT INTO sessions (id, status, started_at, workspace_path, workspace_id) VALUES ('s-conflict', 'completed', 'now', '{}', {alpha_id})", p(&other.root)),
        format!("INSERT INTO sessions (id, status, started_at, workspace_path) VALUES ('s-gone', 'completed', 'now', '{}')", p(&gone)),
        // Paths: a manager channel and a scheduled task's payload.
        format!("INSERT INTO channels (id, org_id, channel_type, workspace_path, created_at, updated_at) VALUES ('c-1', '{ORG}', 'telegram', '{}', 'now', 'now')", p(&enrolled.root)),
        format!(
            "INSERT INTO scheduled_tasks (id, org_id, name, status, schedule_spec_json, target_spec_json, \
             concurrency_policy, misfire_policy_json, history_retention_json, created_at, updated_at) \
             VALUES ('st-1', '{ORG}', 'nightly', 'Enabled', '{{}}', \
             '{{\"kind\":\"task\",\"task_payload_json\":{{\"prompt\":\"p\",\"workspace_path\":\"{}\"}}}}', \
             'Allow', '{{}}', '{{}}', 'now', 'now')",
            p(&other.root)
        ),
        // Names.
        format!("INSERT INTO chat_room_bindings (channel_type, platform_chat_id, org_id, workspace_id, bound_by_ah_user_id, bound_at) VALUES ('slack', 'C-alpha', '{ORG}', 'alpha', 'u', 'now')"),
        format!("INSERT INTO chat_room_bindings (channel_type, platform_chat_id, org_id, workspace_id, bound_by_ah_user_id, bound_at) VALUES ('slack', 'C-shared', '{ORG}', 'shared', 'u', 'now')"),
        format!("INSERT INTO chat_project_bindings (channel_type, platform_project_id, org_id, workspace_id, bound_by_ah_user_id, bound_at) VALUES ('gitlab', 'P-1', '{ORG}', '{uid}', 'u', 'now')"),
        format!("INSERT INTO chat_rbac_mappings (org_id, workspace_id, channel_type, platform_role, ah_workspace_role, created_at) VALUES ('{ORG}', 'nobody', 'slack', 'admin', 'admin', 'now')"),
        format!(
            "INSERT INTO delegated_agents (id, org_id, workspace_id, name, purpose, created_by_ah_user_id, \
             created_at, updated_at, status, sandbox_profile_id, workspace_template_id, session_scope, \
             session_ttl_secs, session_max_messages, session_max_concurrent, ampa_adapter_installs, \
             custom_tools_per_adapter, network_agnostic_tools, external_mcp_tools, \
             self_reflection_tool_enabled, self_reflection_scope, self_reflection_max_lookback_days, \
             feeds, mention_triggers, follow_list, rate_inbound_per_hour, engagement_filter, \
             outbound_policy, output_filters, rate_outbound_per_hour, rate_outbound_per_day, \
             rate_outbound_per_target_per_day, cost_budget_per_month_usd, display_name, \
             cannot_impersonate, audit_log_level, audit_retention_days, team_id) \
             VALUES ('da-1', '{ORG}', 'shared', 'agent', 'p', 'u', 'now', 'now', 'active', 'sp', 'wt', \
             'thread', 60, 10, 1, '[]', '{{}}', '[]', '[]', 0, 'own_threads_only', 1, '[]', '[]', '[]', \
             1, '{{}}', '{{}}', '[]', 1, 1, 1, 1.0, 'agent', '[]', 'summary', 1, 'team-2')"
        ),
        // The legacy DB workspace configuration key: alpha's integer id.
        format!("INSERT INTO config_fragments (org_id, scope, scope_key, fragment_name, document, updated_at) VALUES ('{ORG}', 'workspace', '{alpha_id}', 'extras', '{{\"extras\":{{\"legacy\":{{\"enabled\":true}}}}}}', 'now')"),
    ];
    for statement in &seed {
        sqlx::query(statement)
            .execute(db.pool())
            .await
            .unwrap_or_else(|error| panic!("seed `{statement}`: {error}"));
    }
    let count = |sql: &'static str| {
        let pool = db.pool().clone();
        async move {
            let n: i64 = sqlx::query_scalar(sql).fetch_one(&pool).await.expect(sql);
            n
        }
    };
    let path_refs = count(
        "SELECT (SELECT COUNT(*) FROM tasks WHERE workspace_path IS NOT NULL) + \
                (SELECT COUNT(*) FROM sessions WHERE workspace_path IS NOT NULL) + \
                (SELECT COUNT(*) FROM channels WHERE workspace_path IS NOT NULL)",
    )
    .await;
    let integer_refs = count("SELECT COUNT(*) FROM sessions WHERE workspace_id IS NOT NULL").await;
    let name_refs = count(
        "SELECT (SELECT COUNT(*) FROM chat_room_bindings) + (SELECT COUNT(*) FROM \
         chat_project_bindings) + (SELECT COUNT(*) FROM chat_rbac_mappings) + (SELECT COUNT(*) \
         FROM delegated_agents)",
    )
    .await;
    let legacy_keys =
        count("SELECT COUNT(*) FROM config_fragments WHERE scope = 'workspace'").await;
    let before = snapshot(&db).await;
    let history_before = history(&db).await;
    db.close().await;

    // Dry run.
    let dry = user.ah_ok(
        &enrolled.base,
        &["workspace", "migrate", "--dry-run", "--format", "json"],
        &mut log,
    );
    let dry: Value = serde_json::from_str(&dry).expect("dry-run report JSON");
    let dry_text = user.ah_ok(
        &enrolled.base,
        &["workspace", "migrate", "--dry-run"],
        &mut log,
    );
    let db = Database::open_sqlite_path(&user.database(), &Default::default())
        .await
        .expect("reopen");
    let after_dry = snapshot(&db).await;
    db.close().await;

    // Real run.
    let real = user.ah_ok(
        &enrolled.base,
        &["workspace", "migrate", "--format", "json"],
        &mut log,
    );
    let real: Value = serde_json::from_str(&real).expect("real-run report JSON");
    let db = Database::open_sqlite_path(&user.database(), &Default::default())
        .await
        .expect("reopen");
    let history_after = history(&db).await;
    let task_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks")
        .fetch_one(db.pool())
        .await
        .expect("tasks");
    let session_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
        .fetch_one(db.pool())
        .await
        .expect("sessions");
    let written = [
        ("tasks", "t-mapped"),
        ("tasks", "t-gone"),
        ("tasks", "t-unenrolled"),
        ("tasks", "t-foreign"),
        ("sessions", "s-agree"),
        ("sessions", "s-integer"),
        ("sessions", "s-conflict"),
        ("sessions", "s-gone"),
        ("channels", "c-1"),
        ("scheduled_tasks", "st-1"),
        ("chat_room_bindings", "1"),
        ("chat_room_bindings", "2"),
        ("chat_project_bindings", "1"),
        ("chat_rbac_mappings", "1"),
        ("delegated_agents", "da-1"),
    ];
    let mut recorded_after = Vec::new();
    for (table, row) in written {
        recorded_after.push((table, row, recorded(&db, table, row).await));
    }
    let keys_after: Vec<String> = sqlx::query_scalar(
        "SELECT scope_key FROM config_fragments WHERE scope = 'workspace' ORDER BY scope_key",
    )
    .fetch_all(db.pool())
    .await
    .expect("keys");
    db.close().await;
    // A second run finds everything already mapped and writes nothing.
    let again = user.ah_ok(
        &enrolled.base,
        &["workspace", "migrate", "--format", "json"],
        &mut log,
    );
    let again: Value = serde_json::from_str(&again).expect("second-run report JSON");

    // Vacuity guard.
    assert!(
        path_refs >= 6,
        "vacuity: path references seeded ({path_refs})"
    );
    assert!(
        integer_refs >= 3,
        "vacuity: integer references seeded ({integer_refs})"
    );
    assert!(
        name_refs >= 5,
        "vacuity: name references seeded ({name_refs})"
    );
    assert_eq!(legacy_keys, 1, "vacuity: a legacy configuration key seeded");

    // The dry run reports every mapping and conflict…
    let outcome = |report: &Value, site: &str, row: &str| -> String {
        let entry = entry(report, site, row);
        let id = entry["workspace_id"].as_str().unwrap_or("");
        format!(
            "{}{}{}",
            entry["outcome"].as_str().unwrap_or("?"),
            if id.is_empty() { "" } else { ":" },
            id
        )
    };
    let mapped = format!("mapped:{uid}");
    let mapped_other = format!("mapped:{other_uid}");
    assert_eq!(outcome(&dry, "tasks.workspace_path", "t-mapped"), mapped);
    assert_eq!(
        outcome(&dry, "tasks.workspace_path", "t-gone"),
        "unresolved"
    );
    assert!(
        entry(&dry, "tasks.workspace_path", "t-gone")["reason"]
            .as_str()
            .unwrap_or("")
            .contains("no longer exists"),
        "an unresolvable path is reported with its reason"
    );
    assert_eq!(
        outcome(&dry, "tasks.workspace_path", "t-unenrolled"),
        "unresolved"
    );
    // A path whose checkout declares an identity the catalog does not hold is
    // reported, not mapped to that identity (negative control: `t-mapped`,
    // whose identity the catalog holds, maps above).
    assert_eq!(
        identity(&foreign.root),
        FOREIGN_UID,
        "vacuity: the checkout declares it"
    );
    assert_eq!(
        outcome(&dry, "tasks.workspace_path", "t-foreign"),
        "unresolved"
    );
    assert!(
        entry(&dry, "tasks.workspace_path", "t-foreign")["reason"]
            .as_str()
            .unwrap_or("")
            .contains("does not hold"),
        "the report says why: {:#}",
        entry(&dry, "tasks.workspace_path", "t-foreign")
    );
    assert_eq!(outcome(&dry, "sessions.workspace_path", "s-agree"), mapped);
    assert_eq!(outcome(&dry, "sessions.workspace_id", "s-agree"), mapped);
    assert_eq!(
        outcome(&dry, "sessions.workspace_id", "s-integer"),
        mapped_other
    );
    assert_eq!(
        outcome(&dry, "sessions.workspace_path", "s-conflict"),
        "conflict"
    );
    assert_eq!(
        outcome(&dry, "sessions.workspace_id", "s-conflict"),
        "conflict"
    );
    assert_eq!(
        outcome(&dry, "sessions.workspace_path", "s-gone"),
        "unresolved"
    );
    assert_eq!(outcome(&dry, "channels.workspace_path", "c-1"), mapped);
    assert_eq!(
        outcome(
            &dry,
            "scheduled_tasks.target_spec_json(workspace_path)",
            "st-1"
        ),
        mapped_other
    );
    assert_eq!(
        outcome(&dry, "chat_room_bindings.workspace_id", "1"),
        mapped,
        "by name"
    );
    assert_eq!(
        outcome(&dry, "chat_room_bindings.workspace_id", "2"),
        "ambiguous",
        "a name two teams use, on a row that records no team"
    );
    assert_eq!(
        entry(&dry, "chat_room_bindings.workspace_id", "2")["candidates"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    assert_eq!(
        outcome(&dry, "chat_project_bindings.workspace_id", "1"),
        mapped,
        "by identity"
    );
    assert_eq!(
        outcome(&dry, "chat_rbac_mappings.workspace_id", "1"),
        "unresolved"
    );
    assert_eq!(
        outcome(&dry, "delegated_agents.workspace_id", "da-1"),
        "mapped:ws_01J9Z3K7Q8M2N4P6R8S0T2V4W2",
        "a row that records its team matches the name within that team"
    );
    assert_eq!(dry["config_keys"][0]["outcome"], "rekeyed");
    assert_eq!(dry["config_keys"][0]["workspace_id"], uid.as_str());
    assert_eq!(dry["summary"]["written"], 0);
    assert!(
        dry_text.contains("dry run: nothing was written") && dry_text.contains("AMBIGUOUS"),
        "{dry_text}"
    );
    // …and writes nothing.
    assert_eq!(after_dry, before, "the dry run writes nothing");

    // The real run preserves every task and session row…
    assert_eq!(
        history_after, history_before,
        "original references are kept"
    );
    assert_eq!(
        (task_count, session_count),
        (4, 4),
        "every task and session row remains"
    );
    // …and records exactly the reported mappings, and nothing for the rest.
    let some = |uid: &str| Some(uid.to_string());
    assert_eq!(
        recorded_after,
        vec![
            ("tasks", "t-mapped", some(&uid)),
            ("tasks", "t-gone", None),
            ("tasks", "t-unenrolled", None),
            ("tasks", "t-foreign", None),
            ("sessions", "s-agree", some(&uid)),
            ("sessions", "s-integer", some(&other_uid)),
            ("sessions", "s-conflict", None),
            ("sessions", "s-gone", None),
            ("channels", "c-1", some(&uid)),
            ("scheduled_tasks", "st-1", some(&other_uid)),
            ("chat_room_bindings", "1", some(&uid)),
            ("chat_room_bindings", "2", None),
            ("chat_project_bindings", "1", some(&uid)),
            ("chat_rbac_mappings", "1", None),
            (
                "delegated_agents",
                "da-1",
                some("ws_01J9Z3K7Q8M2N4P6R8S0T2V4W2")
            ),
        ]
    );
    assert_eq!(
        keys_after,
        vec![uid.clone()],
        "the legacy key moved to the identity"
    );
    assert_eq!(real["summary"]["written"], 9, "{:#}", real["summary"]);
    assert_eq!(
        again["summary"]["written"], 0,
        "a second run writes nothing"
    );
    assert_eq!(
        outcome(&again, "tasks.workspace_path", "t-mapped"),
        format!("already-mapped:{uid}")
    );
}
