// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! The OSS fleet hub on PostgreSQL, in the explicitly selected single-owner
//! PostgreSQL mode (`specs/One-Click-Cloud-Launchers.md` § Database Profile
//! Selection → Single-owner PostgreSQL mode; `specs/CLI/server.md`, ENVIRONMENT
//! (hub database)).
//!
//! * `test_single_owner_postgres_hub_serves_bootstrap_redeem` runs a real
//!   `ah server start`, configured as the appliance unit configures it (state
//!   directory, identity, no key in the environment) plus the one setting that
//!   selects the mode, `AH_HUB_POSTGRES_URL`, against a real ephemeral
//!   PostgreSQL (`scripts/with-ephemeral-postgres.sh` provides it through
//!   `DATABASE_URL`). The database is owned by an ordinary role of its own, not
//!   the cluster superuser. It proves that the hub's state is in PostgreSQL
//!   (a REST write lands in the `drafts` table there, the SQLite file the hub
//!   was also pointed at holds none of it), that the bootstrap token redeems
//!   once (a wrong token is 401, a replay is 410) with the owner API key
//!   authenticating afterwards, and that no credential-less request is served.
//! * `test_single_owner_postgres_hub_keeps_notification_routes_in_postgres`:
//!   the routing store of the mode. `/api/v1/notification-routes` creates, lists,
//!   reads, patches and deletes routes (it answered 503 before), each state is
//!   read back from the PostgreSQL `notification_routes` table, and the
//!   per-host SQLite file never receives a routing row.
//! * `test_single_owner_postgres_hub_keeps_notification_inbox_in_postgres`: the
//!   inbox of the mode. Items published through `POST /api/v1/notifications`
//!   are rows of the PostgreSQL `notifications` and `notification_deliveries`
//!   tables, list/get/acknowledge work against them, and the per-host SQLite
//!   file holds zero rows in both tables.
//! * `test_unhonourable_single_owner_postgres_selection_stops_the_start`: a
//!   selection that cannot be honoured (empty, not a PostgreSQL URL, an
//!   unreachable server) stops the start with the cause named and no password
//!   printed, instead of falling back to SQLite. That a PostgreSQL URL alone
//!   does NOT select the mode is covered where the decision is made:
//!   `ah-local-db`'s `a_postgres_url_alone_keeps_the_multi_tenant_fail_closed_behaviour`
//!   and `daemon::hub_database`'s unit tests.
//!
//! * `test_hub_takes_the_postgres_password_from_pgpassfile`: the one exception
//!   to "nothing is mocked": a probe server stands in for PostgreSQL, because
//!   a real server in trust mode cannot show which password the hub offered.
//!
//! Otherwise nothing is mocked. The state and runtime directories are temp directories
//! standing in for `/var/lib/ah` and `/run/ah-bootstrap`, because the
//! production paths need root and the appliance's data volume. The one thing the
//! NixOS VM test covers that this does not is the local-socket `peer`
//! authentication; here the role connects over loopback TCP, which the
//! ephemeral cluster trusts.

use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::StatusCode;
use serde_json::{Value, json};
use sqlx::Row;

#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
use fleet_connect_harness::{
    BootstrapHub, TestLog, ah_bin, canonical_root, start_platform_bootstrap_hub,
};

const SUITE: &str = "single-owner-postgres-hub";

/// The cluster superuser's URL: `scripts/with-ephemeral-postgres.sh`.
fn admin_url() -> Result<String> {
    std::env::var("DATABASE_URL").context(
        "DATABASE_URL must name a real PostgreSQL (scripts/with-ephemeral-postgres.sh); refusing \
         a vacuous pass",
    )
}

async fn connect(url: &str) -> Result<sqlx::AnyPool> {
    sqlx::any::install_default_drivers();
    sqlx::any::AnyPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(20))
        .connect(url)
        .await
        .with_context(|| format!("connect to {url}"))
}

/// A database owned by a fresh ordinary (non-superuser) role of the same name.
struct HubDatabase {
    name: String,
    /// The URL the hub connects with, as that role.
    url: String,
}

impl HubDatabase {
    async fn create() -> Result<Self> {
        let admin_url = admin_url()?;
        let name = format!("hub_{}", uuid::Uuid::new_v4().simple());
        let admin = connect(&admin_url).await?;
        sqlx::query(&format!("CREATE ROLE {name} LOGIN NOSUPERUSER NOBYPASSRLS"))
            .execute(&admin)
            .await?;
        sqlx::query(&format!("CREATE DATABASE {name} OWNER {name}"))
            .execute(&admin)
            .await?;
        admin.close().await;
        // `postgres://postgres@127.0.0.1:<port>/<db>` -> as the owner role.
        let authority = admin_url
            .split_once("://")
            .and_then(|(_, rest)| rest.split_once('@'))
            .and_then(|(_, rest)| rest.split_once('/'))
            .map(|(authority, _)| authority.to_string())
            .context("DATABASE_URL has the shape postgres://user@host:port/db")?;
        Ok(Self {
            url: format!("postgres://{name}@{authority}/{name}"),
            name,
        })
    }

    async fn pool(&self) -> Result<sqlx::AnyPool> {
        connect(&self.url).await
    }

    async fn drop_it(self) {
        if let Ok(admin) = connect(&admin_url().unwrap_or_default()).await {
            let _ = sqlx::query(&format!(
                "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                self.name
            ))
            .execute(&admin)
            .await;
            let _ =
                sqlx::query(&format!("DROP ROLE IF EXISTS {}", self.name)).execute(&admin).await;
        }
    }
}

/// `ah server bootstrap-token <args>` as the appliance's first-boot unit runs it.
fn run_bootstrap_token(
    root: &std::path::Path,
    state_dir: &std::path::Path,
    runtime_dir: &std::path::Path,
    extra: &[&str],
) -> Result<std::process::Output> {
    let home = root.join("hub-admin-home");
    std::fs::create_dir_all(&home).context("create the hub admin HOME")?;
    std::process::Command::new(ah_bin())
        .args(["server", "bootstrap-token"])
        .args(extra)
        .arg("--state-dir")
        .arg(state_dir)
        .arg("--runtime-dir")
        .arg(runtime_dir)
        .env("HOME", &home)
        .env("AH_HOME", &home)
        .env_remove("AH_HUB_STATE_DIR")
        .env_remove("AH_BOOTSTRAP_RUNTIME_DIR")
        .stdin(Stdio::null())
        .output()
        .context("run ah server bootstrap-token")
}

async fn redeem(http: &reqwest::Client, rest_base: &str, token: &str) -> Result<reqwest::Response> {
    http.post(format!("{rest_base}/api/v1/auth/bootstrap-token/redeem"))
        .json(&json!({ "bootstrap_token": token, "device_name": "workstation" }))
        .send()
        .await
        .context("send the redeem request")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_single_owner_postgres_hub_serves_bootstrap_redeem() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_single_owner_postgres_hub_serves_bootstrap_redeem",
    )?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let state_dir = root.join("hub-state");
    let runtime_dir = root.join("hub-run");
    let database = HubDatabase::create().await?;
    log.record(format!("hub database {}", database.name));

    // --- First boot: the real `--init` ------------------------------------
    let init = run_bootstrap_token(&root, &state_dir, &runtime_dir, &["--init"])?;
    assert!(
        init.status.success(),
        "--init must succeed: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let shown = run_bootstrap_token(&root, &state_dir, &runtime_dir, &[])?;
    let token = String::from_utf8_lossy(&shown.stdout).trim().to_string();
    assert!(token.starts_with("bootstrap_v1_"), "token shape: {token}");

    // --- The hub, in single-owner PostgreSQL mode ---------------------------
    let platform = start_platform_bootstrap_hub(
        &root,
        &mut log,
        &BootstrapHub {
            state_dir: &state_dir,
            runtime_dir: &runtime_dir,
            extra_env: &[("AH_HUB_POSTGRES_URL", database.url.as_str())],
        },
    )
    .await
    .with_context(|| format!("start the hub on PostgreSQL; database {}", database.name))?;
    let http = reqwest::Client::new();
    let executors_url = format!("{}/api/v1/executors", platform.rest_base);

    // --- Not open: no credential, no service --------------------------------
    assert_eq!(
        http.get(&executors_url).send().await?.status(),
        StatusCode::UNAUTHORIZED,
        "an unclaimed single-owner hub must not be open"
    );

    // --- Single use: wrong 401, right 200, replay 410 ------------------------
    let wrong = format!("bootstrap_v1_{}", "z".repeat(43));
    assert_eq!(
        redeem(&http, &platform.rest_base, &wrong).await?.status(),
        StatusCode::UNAUTHORIZED,
        "a wrong token is refused with 401"
    );
    let redeemed = redeem(&http, &platform.rest_base, &token).await?;
    assert_eq!(
        redeemed.status(),
        StatusCode::OK,
        "the real token redeems once"
    );
    let body: Value = redeemed.json().await.context("redeem body")?;
    let api_key = body["api_key"].as_str().context("api_key")?.to_string();
    let access_token = body["access_token"].as_str().context("access_token")?.to_string();
    assert!(api_key.starts_with("ahk_"));
    assert_eq!(
        redeem(&http, &platform.rest_base, &token).await?.status(),
        StatusCode::GONE,
        "a replay is 410 Gone"
    );
    assert_eq!(
        redeem(&http, &platform.rest_base, &wrong).await?.status(),
        StatusCode::GONE,
        "a claimed hub answers 410 whatever the token"
    );

    // --- The owner principal authenticates (API key and exchanged session) --
    assert_eq!(
        http.get(&executors_url)
            .header(reqwest::header::AUTHORIZATION, format!("ApiKey {api_key}"))
            .send()
            .await?
            .status(),
        StatusCode::OK,
        "the owner API key authenticates against the PostgreSQL hub"
    );
    assert_eq!(
        http.get(&executors_url).bearer_auth(&access_token).send().await?.status(),
        StatusCode::OK,
        "the session the redemption minted authenticates, with no org claims"
    );
    assert_eq!(
        http.get(&executors_url)
            .header(reqwest::header::AUTHORIZATION, "ApiKey ahk_not_the_key")
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED,
        "another key does not"
    );

    // --- The hub's state is in PostgreSQL -----------------------------------
    let created = http
        .post(format!("{}/api/v1/drafts", platform.rest_base))
        .header(reqwest::header::AUTHORIZATION, format!("ApiKey {api_key}"))
        .json(&json!({
            "prompt": "state in postgres",
            "repo": { "mode": "none" },
            "agents": [],
            "runtime": { "type": "local" },
            "delivery": { "mode": "patch" }
        }))
        .send()
        .await?;
    let created_status = created.status();
    let created_body = created.text().await?;
    assert_eq!(
        created_status,
        StatusCode::OK,
        "a REST write on the PostgreSQL hub succeeds: {created_body}; {}",
        log.context()
    );
    let draft_id = serde_json::from_str::<Value>(&created_body)?["id"]
        .as_str()
        .context("draft id")?
        .to_string();

    let pg = database.pool().await?;
    let in_postgres: i64 = sqlx::query("SELECT count(*) FROM drafts WHERE id = $1")
        .bind(draft_id.clone())
        .fetch_one(&pg)
        .await?
        .try_get(0)?;
    assert_eq!(
        in_postgres, 1,
        "the draft is a row of the hub's PostgreSQL database"
    );
    let migrated: i64 = sqlx::query(
        "SELECT count(*) FROM pg_tables WHERE schemaname = current_schema() \
         AND tablename IN ('sessions', 'executor_gateways', 'issued_svids', 'drafts')",
    )
    .fetch_one(&pg)
    .await?
    .try_get(0)?;
    assert_eq!(migrated, 4, "the hub schema was migrated into PostgreSQL");
    let policies: i64 =
        sqlx::query("SELECT count(*) FROM pg_policies WHERE schemaname = current_schema()")
            .fetch_one(&pg)
            .await?
            .try_get(0)?;
    assert_eq!(policies, 0, "single-owner mode has no row-level security");
    // The fleet service shares the database: its gateway tables are the hub's
    // PostgreSQL ones (the schema is there and queryable by the owner role).
    let gateways: i64 = sqlx::query("SELECT count(*) FROM executor_gateways")
        .fetch_one(&pg)
        .await?
        .try_get(0)?;
    assert!(gateways >= 0);
    pg.close().await;

    // The SQLite file the hub was also pointed at (`--db-path`) does not hold
    // the hub's rows: whatever of it exists has no such draft.
    if platform.db_path.exists() {
        let sqlite = connect(&format!("sqlite:{}", platform.db_path.display())).await?;
        let has_drafts: i64 = sqlx::query(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'drafts'",
        )
        .fetch_one(&sqlite)
        .await?
        .try_get(0)?;
        if has_drafts == 1 {
            let rows: i64 = sqlx::query("SELECT count(*) FROM drafts")
                .fetch_one(&sqlite)
                .await?
                .try_get(0)?;
            assert_eq!(
                rows, 0,
                "no hub row may be written to the SQLite file in this mode"
            );
        }
        sqlite.close().await;
    }

    drop(platform);
    database.drop_it().await;
    Ok(())
}

/// A `notification-routes` request body with every column populated.
fn route_body(owner_id: &str, priority: i64) -> Value {
    json!({
        "owner_scope": "user",
        "owner_id": owner_id,
        "name": "approvals to the inbox",
        "match_filter": {
            "kind": {"kind": "any_of", "kinds": ["DraftApproval", "FeedbackRequest"]},
            "urgency_min": "Medium"
        },
        "sink_kind": {"kind": "webui_inbox"},
        "sink_config": {"max_unread_badge": 99},
        "priority": priority,
        "fanout": "first_available",
        "failover": null,
        "enabled": true
    })
}

/// The routing store of the single-owner PostgreSQL mode, end to end through a
/// real `ah server start` (`specs/One-Click-Cloud-Launchers.md`, "Single-owner
/// PostgreSQL mode"): `/api/v1/notification-routes` serves create, list, get,
/// patch and delete instead of answering 503, every state is read back from the
/// `notification_routes` table of the hub's PostgreSQL, and the hub's
/// per-host SQLite file (the one that keeps the agent-notification queue) never
/// receives a routing row. That last assertion is what fails if routing still
/// writes SQLite in this mode.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_single_owner_postgres_hub_keeps_notification_routes_in_postgres() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_single_owner_postgres_hub_keeps_notification_routes_in_postgres",
    )?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let state_dir = root.join("hub-state");
    let runtime_dir = root.join("hub-run");
    let database = HubDatabase::create().await?;

    let init = run_bootstrap_token(&root, &state_dir, &runtime_dir, &["--init"])?;
    assert!(
        init.status.success(),
        "--init: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let shown = run_bootstrap_token(&root, &state_dir, &runtime_dir, &[])?;
    let token = String::from_utf8_lossy(&shown.stdout).trim().to_string();

    let platform = start_platform_bootstrap_hub(
        &root,
        &mut log,
        &BootstrapHub {
            state_dir: &state_dir,
            runtime_dir: &runtime_dir,
            extra_env: &[("AH_HUB_POSTGRES_URL", database.url.as_str())],
        },
    )
    .await
    .with_context(|| format!("start the hub on PostgreSQL; database {}", database.name))?;
    let http = reqwest::Client::new();
    let redeemed: Value = redeem(&http, &platform.rest_base, &token).await?.json().await?;
    let api_key = redeemed["api_key"].as_str().context("api_key")?.to_string();
    let auth = format!("ApiKey {api_key}");
    let base = format!("{}/api/v1/notification-routes", platform.rest_base);
    let pg = database.pool().await?;
    let sqlite_route_rows = || async {
        // The per-host SQLite file keeps the queue; its routes
        // table exists (the store's immutable genesis) and must stay empty.
        let sqlite = connect(&format!("sqlite:{}", platform.db_path.display())).await?;
        let rows: i64 = sqlx::query("SELECT count(*) FROM notification_routes")
            .fetch_one(&sqlite)
            .await
            .context("the per-host SQLite file has the notification store's tables")?
            .try_get(0)?;
        sqlite.close().await;
        anyhow::Ok(rows)
    };
    let pg_route_rows = || async {
        anyhow::Ok(
            sqlx::query("SELECT count(*) FROM notification_routes")
                .fetch_one(&pg)
                .await
                .context("the hub's PostgreSQL has the routing table")?
                .try_get::<i64, _>(0)?,
        )
    };

    // Not open without a credential, and no longer 503 with one.
    assert_eq!(
        http.get(&base).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    let listed = http.get(&base).header(reqwest::header::AUTHORIZATION, &auth).send().await?;
    assert_eq!(
        listed.status(),
        StatusCode::OK,
        "the routes list answers on the PostgreSQL hub (it was 503): {}",
        log.context()
    );
    assert_eq!(pg_route_rows().await?, 0);

    // CREATE: a row of PostgreSQL, none of SQLite.
    let created = http
        .post(&base)
        .header(reqwest::header::AUTHORIZATION, &auth)
        .json(&route_body("user-1", 100))
        .send()
        .await?;
    assert_eq!(
        created.status(),
        StatusCode::CREATED,
        "create: {}",
        log.context()
    );
    let created: Value = created.json().await?;
    let id = created["id"].as_str().context("route id")?.to_string();
    let second = http
        .post(&base)
        .header(reqwest::header::AUTHORIZATION, &auth)
        .json(&route_body("user-2", 7))
        .send()
        .await?;
    assert_eq!(second.status(), StatusCode::CREATED);
    let second_id = second.json::<Value>().await?["id"].as_str().context("id")?.to_string();
    assert_eq!(pg_route_rows().await?, 2, "both routes are PostgreSQL rows");
    assert_eq!(
        sqlite_route_rows().await?,
        0,
        "no routing row may be written to SQLite"
    );
    let stored: i64 = sqlx::query("SELECT count(*) FROM notification_routes WHERE id = $1 AND owner_id = 'user-1' AND priority = 100")
        .bind(id.clone())
        .fetch_one(&pg)
        .await?
        .try_get(0)?;
    assert_eq!(stored, 1, "the created route is that row, with its columns");

    // LIST and GET read it back, in priority order.
    let list: Value = http
        .get(&base)
        .header(reqwest::header::AUTHORIZATION, &auth)
        .send()
        .await?
        .json()
        .await?;
    let ids: Vec<&str> = list
        .as_array()
        .context("list")?
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    assert_eq!(
        ids,
        vec![id.as_str(), second_id.as_str()],
        "priority descending"
    );
    let got = http
        .get(format!("{base}/{id}"))
        .header(reqwest::header::AUTHORIZATION, &auth)
        .send()
        .await?;
    assert_eq!(got.status(), StatusCode::OK);
    assert_eq!(
        got.json::<Value>().await?["sink_config"],
        json!({"max_unread_badge": 99})
    );

    // UPDATE: the PostgreSQL row changes.
    let patched = http
        .patch(format!("{base}/{id}"))
        .header(reqwest::header::AUTHORIZATION, &auth)
        .json(&json!({"priority": 500, "enabled": false, "name": "renamed"}))
        .send()
        .await?;
    assert_eq!(patched.status(), StatusCode::OK, "patch: {}", log.context());
    let changed: i64 = sqlx::query(
        "SELECT count(*) FROM notification_routes WHERE id = $1 AND priority = 500 \
         AND enabled = false AND name = 'renamed'",
    )
    .bind(id.clone())
    .fetch_one(&pg)
    .await?
    .try_get(0)?;
    assert_eq!(changed, 1, "the patch is in PostgreSQL");
    assert_eq!(sqlite_route_rows().await?, 0);

    // DELETE: gone from PostgreSQL; the other route stays.
    let deleted = http
        .delete(format!("{base}/{id}"))
        .header(reqwest::header::AUTHORIZATION, &auth)
        .send()
        .await?;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    assert_eq!(pg_route_rows().await?, 1);
    assert_eq!(
        http.get(format!("{base}/{id}"))
            .header(reqwest::header::AUTHORIZATION, &auth)
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(sqlite_route_rows().await?, 0, "SQLite never held a route");

    // The hosted multi-tenant security layer is not introduced by the table.
    let policies: i64 =
        sqlx::query("SELECT count(*) FROM pg_policies WHERE schemaname = current_schema()")
            .fetch_one(&pg)
            .await?
            .try_get(0)?;
    assert_eq!(
        policies, 0,
        "single-owner mode still has no row-level security"
    );

    pg.close().await;
    drop(platform);
    database.drop_it().await;
    Ok(())
}

/// The notification inbox of the single-owner PostgreSQL mode, end to end
/// through a real `ah server start` (`specs/One-Click-Cloud-Launchers.md`,
/// "Single-owner PostgreSQL mode"; `specs/Notification-Routing.md`, "Storage by
/// deployment profile"): items published through `POST /api/v1/notifications`
/// (the real write path: router, WebUI inbox sink, state machine) are rows of the
/// hub's PostgreSQL `notifications` and `notification_deliveries` tables, the
/// list/get/acknowledge endpoints read and write them there, and the hub's
/// per-host SQLite file (which keeps the agent-notification queue) holds ZERO
/// rows in both inbox tables. The zero-row assertions are what fail if inbox
/// items still land in SQLite in this mode.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_single_owner_postgres_hub_keeps_notification_inbox_in_postgres() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_single_owner_postgres_hub_keeps_notification_inbox_in_postgres",
    )?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let state_dir = root.join("hub-state");
    let runtime_dir = root.join("hub-run");
    let database = HubDatabase::create().await?;

    let init = run_bootstrap_token(&root, &state_dir, &runtime_dir, &["--init"])?;
    assert!(
        init.status.success(),
        "--init: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let shown = run_bootstrap_token(&root, &state_dir, &runtime_dir, &[])?;
    let token = String::from_utf8_lossy(&shown.stdout).trim().to_string();

    let platform = start_platform_bootstrap_hub(
        &root,
        &mut log,
        &BootstrapHub {
            state_dir: &state_dir,
            runtime_dir: &runtime_dir,
            extra_env: &[("AH_HUB_POSTGRES_URL", database.url.as_str())],
        },
    )
    .await
    .with_context(|| format!("start the hub on PostgreSQL; database {}", database.name))?;
    let http = reqwest::Client::new();
    let redeemed: Value = redeem(&http, &platform.rest_base, &token).await?.json().await?;
    let api_key = redeemed["api_key"].as_str().context("api_key")?.to_string();
    let auth = format!("ApiKey {api_key}");
    let base = format!("{}/api/v1/notifications", platform.rest_base);
    let pg = database.pool().await?;
    let pg_rows = |table: &'static str| {
        let pg = pg.clone();
        async move {
            anyhow::Ok(
                sqlx::query(&format!("SELECT count(*) FROM {table}"))
                    .fetch_one(&pg)
                    .await
                    .with_context(|| format!("the hub's PostgreSQL has {table}"))?
                    .try_get::<i64, _>(0)?,
            )
        }
    };
    let sqlite_rows = |table: &'static str| {
        let path = platform.db_path.clone();
        async move {
            // The per-host SQLite file keeps the queue; its inbox tables exist
            // (the store's immutable genesis) and must stay empty.
            let sqlite = connect(&format!("sqlite:{}", path.display())).await?;
            let rows: i64 = sqlx::query(&format!("SELECT count(*) FROM {table}"))
                .fetch_one(&sqlite)
                .await
                .context("the per-host SQLite file has the notification store's tables")?
                .try_get(0)?;
            sqlite.close().await;
            anyhow::Ok(rows)
        }
    };
    let body = |title: &str, expect_response: bool| {
        json!({
            "recipient": {"kind": "user", "id": "user-1"},
            "kind": "TaskCompletion",
            "urgency": "Medium",
            "source": {"kind": "infrastructure", "component": "single-owner-postgres-hub-test"},
            "payload": {
                "title": title,
                "body": "world",
                "body_format": "markdown",
                "attachments": [],
                "extras": {}
            },
            "expect_response": expect_response
        })
    };

    // Not open without a credential.
    assert_eq!(
        http.get(&base).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(pg_rows("notifications").await?, 0);

    // PUBLISH: two items through the real write path.
    let mut ids = Vec::new();
    for (title, expect_response) in [("completed item", false), ("awaiting item", true)] {
        let created = http
            .post(&base)
            .header(reqwest::header::AUTHORIZATION, &auth)
            .json(&body(title, expect_response))
            .send()
            .await?;
        assert_eq!(
            created.status(),
            StatusCode::CREATED,
            "publish {title}: {}",
            log.context()
        );
        let created: Value = created.json().await?;
        ids.push(created["id"].as_str().context("notification id")?.to_string());
    }
    assert_eq!(
        pg_rows("notifications").await?,
        2,
        "both items are PostgreSQL rows: {}",
        log.context()
    );
    assert_eq!(
        pg_rows("notification_deliveries").await?,
        2,
        "one WebUI inbox delivery each, in PostgreSQL"
    );
    assert_eq!(
        sqlite_rows("notifications").await?,
        0,
        "no inbox item may be written to the per-host SQLite file"
    );
    assert_eq!(
        sqlite_rows("notification_deliveries").await?,
        0,
        "no inbox delivery may be written to the per-host SQLite file"
    );
    let states: Vec<(String, String)> =
        sqlx::query("SELECT id, state FROM notifications ORDER BY created_at")
            .fetch_all(&pg)
            .await?
            .iter()
            .map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
            .collect::<Result<_>>()?;
    assert_eq!(
        states,
        vec![
            (ids[0].clone(), "completed".to_string()),
            (ids[1].clone(), "awaiting_response".to_string())
        ],
        "the state machine ran against PostgreSQL"
    );

    // LIST and GET read them back through PostgreSQL.
    let list: Value = http
        .get(format!("{base}?recipient_user=user-1"))
        .header(reqwest::header::AUTHORIZATION, &auth)
        .send()
        .await?
        .json()
        .await?;
    let listed: Vec<&str> = list
        .as_array()
        .context("list")?
        .iter()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert_eq!(listed.len(), 2, "the inbox lists both items: {list}");
    assert!(ids.iter().all(|id| listed.contains(&id.as_str())));
    let got: Value = http
        .get(format!("{base}/{}", ids[1]))
        .header(reqwest::header::AUTHORIZATION, &auth)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(got["deliveries"].as_array().context("deliveries")?.len(), 1);

    // ACKNOWLEDGE: the PostgreSQL delivery row changes.
    let acked = http
        .post(format!("{base}/{}/acknowledge", ids[1]))
        .header(reqwest::header::AUTHORIZATION, &auth)
        .json(&json!({}))
        .send()
        .await?;
    assert!(
        acked.status().is_success(),
        "acknowledge: {} {}",
        acked.status(),
        log.context()
    );
    let acknowledged: i64 = sqlx::query(
        "SELECT count(*) FROM notification_deliveries \
         WHERE notification_id = $1 AND state = 'acknowledged'",
    )
    .bind(ids[1].clone())
    .fetch_one(&pg)
    .await?
    .try_get(0)?;
    assert_eq!(acknowledged, 1, "the acknowledgement is in PostgreSQL");
    assert_eq!(sqlite_rows("notifications").await?, 0);
    assert_eq!(sqlite_rows("notification_deliveries").await?, 0);

    // The hosted multi-tenant security layer is not introduced by the tables.
    let policies: i64 =
        sqlx::query("SELECT count(*) FROM pg_policies WHERE schemaname = current_schema()")
            .fetch_one(&pg)
            .await?
            .try_get(0)?;
    assert_eq!(
        policies, 0,
        "single-owner mode still has no row-level security"
    );

    pg.close().await;
    drop(platform);
    database.drop_it().await;
    Ok(())
}

/// Run `ah server start` with `env` until it exits (or `limit` passes) and return
/// its status and everything it printed.
fn run_hub_until_exit(
    root: &std::path::Path,
    name: &str,
    env: &[(&str, &str)],
    limit: Duration,
) -> Result<(Option<std::process::ExitStatus>, String)> {
    let home = root.join(format!("{name}-home"));
    std::fs::create_dir_all(&home)?;
    let output_path = root.join(format!("{name}.out"));
    let output = std::fs::File::create(&output_path)?;
    let mut command = std::process::Command::new(ah_bin());
    command
        .args([
            "--log-level",
            "info",
            "server",
            "start",
            "--no-access-point-loop",
            "--rest-port",
            "0",
        ])
        .env("HOME", &home)
        .env("AH_HOME", &home)
        .env("XDG_STATE_HOME", home.join("state"))
        .env("AH_DAEMON_PID_FILE", home.join("server.pid"))
        .env("AH_DAEMON_CONTROL_SOCK", root.join(format!("{name}.sock")))
        .env("AH_SOCKET_DIR", home.join("sockets"))
        .env("AH_DAEMON_DB_PATH", home.join("server.sqlite"))
        .env("AH_PREWARM_ENABLED", "false")
        .env_remove("RUST_LOG")
        .env_remove("AH_HUB_POSTGRES_URL")
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::from(output.try_clone()?))
        .stderr(Stdio::from(output));
    std::fs::create_dir_all(home.join("sockets"))?;
    let mut child = command.spawn().context("spawn ah server start")?;
    let started = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    Ok((
        status,
        std::fs::read_to_string(&output_path).unwrap_or_default(),
    ))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_unhonourable_single_owner_postgres_selection_stops_the_start() -> Result<()> {
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;

    // A selection that cannot be honoured stops the start (no SQLite fallback),
    // names the cause, and does not print a password.
    for (name, value, expected) in [
        ("empty", "  ", "AH_HUB_POSTGRES_URL is set but empty"),
        (
            "not-postgres",
            "mysql://owner:hunter2@127.0.0.1/hub",
            "must be a postgres:// or postgresql:// URL",
        ),
    ] {
        let (status, printed) = run_hub_until_exit(
            &root,
            name,
            &[("AH_HUB_POSTGRES_URL", value)],
            Duration::from_secs(120),
        )?;
        let status =
            status.with_context(|| format!("{name}: the hub must exit, not serve; {printed}"))?;
        assert!(
            !status.success(),
            "{name}: a bad selection must fail the start; {printed}"
        );
        assert!(
            printed.contains(expected),
            "{name}: the cause is named: {printed}"
        );
        assert!(
            !printed.contains("hunter2"),
            "{name}: no password in the output: {printed}"
        );
    }
    // An unreachable PostgreSQL fails the start too.
    let (status, printed) = run_hub_until_exit(
        &root,
        "unreachable",
        &[("AH_HUB_POSTGRES_URL", "postgres://hub@127.0.0.1:1/hub")],
        Duration::from_secs(180),
    )?;
    let status = status.with_context(|| format!("unreachable: the hub must exit; {printed}"))?;
    assert!(
        !status.success(),
        "an unreachable database must fail the start; {printed}"
    );

    Ok(())
}

/// A server that speaks just enough of the PostgreSQL wire protocol to ask for
/// a cleartext password and report what the client sent. A mock is justified
/// here: the question is only "which password does the hub offer", and a real
/// server in trust mode accepts any answer, so it could not tell a password
/// taken from a password file from none at all. The hub's own connection code
/// is the real one.
fn password_probe_server() -> Result<(u16, std::sync::mpsc::Receiver<String>)> {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").context("bind the probe")?;
    let port = listener.local_addr()?.port();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // The hub retries; answer every connection the same way.
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut len = [0u8; 4];
            if stream.read_exact(&mut len).is_err() {
                continue;
            }
            let mut rest = vec![0u8; (u32::from_be_bytes(len) as usize).saturating_sub(4)];
            if stream.read_exact(&mut rest).is_err() {
                continue;
            }
            // An SSLRequest (code 80877103) is declined; the real startup follows.
            if rest.starts_with(&80877103u32.to_be_bytes()) {
                let _ = stream.write_all(b"N");
                if stream.read_exact(&mut len).is_err() {
                    continue;
                }
                rest = vec![0u8; (u32::from_be_bytes(len) as usize).saturating_sub(4)];
                if stream.read_exact(&mut rest).is_err() {
                    continue;
                }
            }
            // AuthenticationCleartextPassword.
            let _ = stream.write_all(&[b'R', 0, 0, 0, 8, 0, 0, 0, 3]);
            let mut kind = [0u8; 1];
            if stream.read_exact(&mut kind).is_err() || kind[0] != b'p' {
                continue;
            }
            if stream.read_exact(&mut len).is_err() {
                continue;
            }
            let mut body = vec![0u8; (u32::from_be_bytes(len) as usize).saturating_sub(4)];
            if stream.read_exact(&mut body).is_err() {
                continue;
            }
            body.retain(|byte| *byte != 0);
            let _ = tx.send(String::from_utf8_lossy(&body).into_owned());
            // ErrorResponse, so the hub stops with a cause instead of waiting.
            let message = b"SFATAL\0C28P01\0Mprobe done\0\0";
            let mut frame = vec![b'E'];
            frame.extend_from_slice(&((message.len() as u32 + 4).to_be_bytes()));
            frame.extend_from_slice(message);
            let _ = stream.write_all(&frame);
        }
    });
    Ok((port, rx))
}

/// `PGPASSFILE` answers the hub's password when `AH_HUB_POSTGRES_URL` carries
/// none, which the container image relies on to keep the password out of the
/// environment (BPP SI9). The password file is a libpq file `host:port:db:user:password`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_hub_takes_the_postgres_password_from_pgpassfile() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let (port, offered) = password_probe_server()?;
    let passfile = root.join("pgpass");
    std::fs::write(
        &passfile,
        format!("127.0.0.1:{port}:hub:hub:from-the-file\n"),
    )?;
    std::fs::set_permissions(&passfile, std::fs::Permissions::from_mode(0o600))?;
    let url = format!("postgres://hub@127.0.0.1:{port}/hub");
    let (status, printed) = run_hub_until_exit(
        &root,
        "pgpassfile",
        &[
            ("AH_HUB_POSTGRES_URL", url.as_str()),
            ("PGPASSFILE", passfile.to_str().context("utf-8 path")?),
        ],
        Duration::from_secs(180),
    )?;
    let status = status.with_context(|| format!("the hub must exit; {printed}"))?;
    assert!(!status.success(), "the probe refuses the login: {printed}");
    let password = offered
        .recv_timeout(Duration::from_secs(5))
        .with_context(|| format!("the hub never offered a password; {printed}"))?;
    assert_eq!(
        password, "from-the-file",
        "the password comes from PGPASSFILE"
    );
    assert!(
        !printed.contains("from-the-file"),
        "no password in the output: {printed}"
    );
    Ok(())
}

/// Every file under `dir` whose name starts with `history.sqlite` (the SDS3
/// store and its `-wal`, `-shm`, `.migrating` and `.lock` companions).
fn history_sqlite_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                pending.push(path);
            } else if entry
                .file_name()
                .to_string_lossy()
                .starts_with(ah_local_db::history::HISTORY_DATABASE_FILE_NAME)
            {
                found.push(path);
            }
        }
    }
    found
}

/// The titles of the hits of a `GET /api/v1/history/search` answer.
fn hit_titles(body: &Value) -> Vec<String> {
    let mut titles: Vec<String> = body["hits"]
        .as_array()
        .map(|hits| {
            hits.iter()
                .filter_map(|hit| hit["conversation"]["title"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    titles.sort();
    titles
}

/// A registry whose one account carries the `accounts.toml` usage snapshot the
/// daemon's start imports (milestone AL1).
const LEGACY_ACCOUNTS_TOML: &str = r#"
[[accounts]]
name = "work-a"
agent = "Claude"
aliases = []
encrypted = false
created = "2026-06-18T00:00:00Z"
last_used = "2026-06-18T00:00:00Z"
status = "active"

[accounts.telemetry]
last-verified = "2026-06-19T06:00:00Z"
last-verify-result = "success"
consecutive-failures = 0
plan-tier = "max"

[accounts.telemetry.rate-limits]
requests-used = 45
requests-limit = 50
requests-remaining = 5
reset-at = "2026-06-19T12:00:00Z"
window-seconds = 18000
observed-at = "2026-06-19T07:00:00Z"
usage-percent = 90
"#;

/// FHA-M4 (`specs/Auto-Daemonization.md` § "Work that runs once per host"):
/// on a hub in the single-owner PostgreSQL mode, the start's import of the
/// `accounts.toml` usage snapshot records into the hub's PostgreSQL account
/// limits store, never the per-host SQLite file. A real `ah server start` on a
/// real PostgreSQL, with a snapshot in its registry: the observations appear in
/// PostgreSQL's `account_limit_observations`, and the per-host file, which other
/// stores may still open in this mode, holds none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn postgres_mode_imports_the_accounts_snapshot_into_postgres() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "postgres_mode_imports_the_accounts_snapshot_into_postgres",
    )?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let state_dir = root.join("hub-state");
    let runtime_dir = root.join("hub-run");
    let database = HubDatabase::create().await?;
    log.record(format!("hub database {}", database.name));
    // The hub's registry: `AH_HOME` is the hub's home, and the registry is
    // `$AH_HOME/credentials/accounts.toml`.
    let credentials = root.join("server-home").join("credentials");
    std::fs::create_dir_all(&credentials).context("create the credentials dir")?;
    std::fs::write(credentials.join("accounts.toml"), LEGACY_ACCOUNTS_TOML)
        .context("write accounts.toml")?;

    let init = run_bootstrap_token(&root, &state_dir, &runtime_dir, &["--init"])?;
    assert!(
        init.status.success(),
        "--init: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let platform = start_platform_bootstrap_hub(
        &root,
        &mut log,
        &BootstrapHub {
            state_dir: &state_dir,
            runtime_dir: &runtime_dir,
            extra_env: &[("AH_HUB_POSTGRES_URL", database.url.as_str())],
        },
    )
    .await
    .with_context(|| format!("start the hub on PostgreSQL; database {}", database.name))?;

    // The import runs in the background at start: wait for its rows.
    let pg = database.pool().await?;
    let started = std::time::Instant::now();
    let mut observations = 0i64;
    while started.elapsed() < Duration::from_secs(60) {
        observations = sqlx::query("SELECT count(*) FROM account_limit_observations")
            .fetch_one(&pg)
            .await?
            .try_get(0)?;
        if observations > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    pg.close().await;
    log.record(format!("observations in PostgreSQL: {observations}"));
    assert!(
        observations > 0,
        "the snapshot's observations are in the hub's PostgreSQL {}",
        log.context()
    );

    // The per-host file holds none of them (it may exist for other stores
    // until FHA-M4's read-only state directory round).
    if platform.db_path.exists() {
        let sqlite = connect(&format!("sqlite:{}", platform.db_path.display())).await?;
        let has_table: i64 = sqlx::query(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' \
             AND name = 'account_limit_observations'",
        )
        .fetch_one(&sqlite)
        .await?
        .try_get(0)?;
        if has_table == 1 {
            let rows: i64 = sqlx::query("SELECT count(*) FROM account_limit_observations")
                .fetch_one(&sqlite)
                .await?
                .try_get(0)?;
            assert_eq!(
                rows,
                0,
                "the import wrote the per-host file {}",
                platform.db_path.display()
            );
        }
        sqlite.close().await;
    }

    drop(platform);
    database.drop_it().await;
    Ok(())
}

/// FHA-M3 (`milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`,
/// verification `postgres_mode_opens_no_sqlite_history`): a hub started with
/// `AH_HUB_POSTGRES_URL` serves the history and its search from the
/// PostgreSQL content store, and no `history.sqlite` (nor any companion file
/// of it) is created anywhere under its state, home or runtime directories.
///
/// The history is written into the hub's PostgreSQL database through the
/// content store (`PgContentStore`, the scope of the single owner), as the
/// hub's own writers do; the routes read it back. Only the `session-history`
/// source is read through the routes, the one an owner credential reads with
/// no data-source grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn postgres_mode_opens_no_sqlite_history() -> Result<()> {
    use ah_local_db::chat_history::HistoryScope;
    use ah_local_db::history::conversation::{
        Conversation, ConversationTranscript, ConversationUnit, HistoryAuthorRole, HistoryMessage,
        InboundMessage, SESSION_HISTORY_SOURCE,
    };
    use ah_local_db::history::{HistoryStore as _, PgContentStore, SyncPage};

    let mut log = TestLog::create(SUITE, "postgres_mode_opens_no_sqlite_history")?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let state_dir = root.join("hub-state");
    let runtime_dir = root.join("hub-run");
    let database = HubDatabase::create().await?;
    log.record(format!("hub database {}", database.name));

    let init = run_bootstrap_token(&root, &state_dir, &runtime_dir, &["--init"])?;
    assert!(
        init.status.success(),
        "--init: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let shown = run_bootstrap_token(&root, &state_dir, &runtime_dir, &[])?;
    let token = String::from_utf8_lossy(&shown.stdout).trim().to_string();

    let platform = start_platform_bootstrap_hub(
        &root,
        &mut log,
        &BootstrapHub {
            state_dir: &state_dir,
            runtime_dir: &runtime_dir,
            extra_env: &[("AH_HUB_POSTGRES_URL", database.url.as_str())],
        },
    )
    .await
    .with_context(|| format!("start the hub on PostgreSQL; database {}", database.name))?;
    let http = reqwest::Client::new();
    let redeemed: Value = redeem(&http, &platform.rest_base, &token).await?.json().await?;
    let api_key = redeemed["api_key"].as_str().context("api_key")?.to_string();
    let auth = format!("ApiKey {api_key}");

    // The history, written into the hub's PostgreSQL database (the hub has
    // migrated it by now) through the content store of the single owner.
    let db = ah_local_db::Database::open_single_owner_postgres(
        &database.url,
        &ah_local_db::PoolConfig::default(),
    )
    .await
    .context("open the hub's database in single-owner mode")?;
    let store = PgContentStore::new(db.clone(), HistoryScope::single_user())
        .context("the PostgreSQL content store")?;
    let session = |id: &str, title: &str, body: &str, hour: u32| ConversationTranscript {
        conversation: Conversation {
            id: format!("claude-code:{id}"),
            source: SESSION_HISTORY_SOURCE.to_string(),
            partition: None,
            platform: "claude-code".to_string(),
            platform_conversation_id: Some(id.to_string()),
            unit: ConversationUnit::SlidingWindow,
            title: title.to_string(),
            participants: vec!["self".to_string(), "claude-code".to_string()],
            first_activity: Some(format!("2026-11-30T{hour:02}:00:00.000Z")),
            last_activity: Some(format!("2026-11-30T{hour:02}:30:00.000Z")),
            message_count: 1,
            url: None,
        },
        messages: vec![HistoryMessage {
            message: InboundMessage {
                channel_type: "fixture".to_string(),
                platform_message_id: "1.0".to_string(),
                platform_chat_id: id.to_string(),
                platform_user_id: "self".to_string(),
                author_display: Some("self".to_string()),
                body: body.to_string(),
                timestamp: 1_796_000_000 + i64::from(hour) * 3600,
                thread_ref: None,
            },
            role: HistoryAuthorRole::SelfUser,
            platform_time: None,
            edited_at: None,
            reply_to: None,
            reactions: Vec::new(),
            attachments: Vec::new(),
            model: None,
        }],
    };
    store
        .write_sync_page(SyncPage {
            source: SESSION_HISTORY_SOURCE.to_string(),
            partition: None,
            account: None,
            conversations: vec![
                session(
                    "fha-m3-heron",
                    "Heron detector training",
                    "train the heron detector on the pond photos",
                    9,
                ),
                session(
                    "fha-m3-lantern",
                    "Lantern renderer fix",
                    "the lantern shader flickers on resize",
                    10,
                ),
            ],
            position: None,
            complete: true,
        })
        .await
        .context("write the history into PostgreSQL")?;

    let get = |path: String| {
        let http = http.clone();
        let auth = auth.clone();
        let url = format!("{}{path}", platform.rest_base);
        async move {
            let response = http
                .get(&url)
                .header(reqwest::header::AUTHORIZATION, &auth)
                .send()
                .await
                .with_context(|| format!("GET {url}"))?;
            let status = response.status();
            let body: Value = response.json().await.unwrap_or(Value::Null);
            anyhow::Ok((status, body))
        }
    };

    // The routes serve it: the sources, the listing, the search.
    let (status, sources) = get("/api/v1/history/sources?source=session-history".into()).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "sources: {sources} {}",
        log.context()
    );
    let (status, listing) =
        get("/api/v1/history/conversations?source=session-history".into()).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "listing: {listing} {}",
        log.context()
    );
    let listed: Vec<&str> = listing["conversations"]
        .as_array()
        .context("the listing's conversations")?
        .iter()
        .filter_map(|c| c["title"].as_str())
        .collect();
    assert_eq!(
        listed,
        ["Lantern renderer fix", "Heron detector training"],
        "the listing comes from PostgreSQL, newest first"
    );
    for (q, expected) in [
        ("heron", vec!["Heron detector training".to_string()]),
        ("lant*", vec!["Lantern renderer fix".to_string()]),
        // A substring inside a word: FTS5's trigram table on SQLite,
        // `pg_trgm` here.
        ("hader", vec!["Lantern renderer fix".to_string()]),
        ("absent-word", Vec::new()),
    ] {
        let (status, body) = get(format!(
            "/api/v1/history/search?source=session-history&q={q}"
        ))
        .await?;
        assert_eq!(
            status,
            StatusCode::OK,
            "search {q}: {body} {}",
            log.context()
        );
        assert_eq!(hit_titles(&body), expected, "search {q:?} on PostgreSQL");
    }
    let lantern = listing["conversations"][0]["id"].as_str().context("an id")?.to_string();
    let (status, transcript) = get(format!(
        "/api/v1/history/conversations/{lantern}?source=session-history"
    ))
    .await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "transcript: {transcript} {}",
        log.context()
    );

    // And no `history.sqlite` exists anywhere the hub keeps files: its state
    // directory, its home (beside the per-host SQLite file) or its runtime
    // directory.
    let stray = history_sqlite_files(&root);
    assert!(
        stray.is_empty(),
        "a hub in PostgreSQL mode must open no history.sqlite; found {stray:?} {}",
        log.context()
    );
    // The check looked in the right place: this hub's daemon wrote its
    // queue-location marker, saying PostgreSQL, beside the per-host file's
    // path. (That file itself need not exist: on a PostgreSQL hub no writer
    // creates it for the registry, the limits or the ledger any more. When
    // FHA-M4's read-only state directory round removes its last openers, this
    // becomes "daemon.sqlite is absent".)
    let location = ah_notification_routing::queue_location::read(&platform.db_path);
    assert!(
        matches!(
            location,
            Ok(ah_notification_routing::queue_location::QueueLocation::Postgres { .. })
        ),
        "this hub's daemon wrote its queue-location marker beside {} (the check looked in the \
         right place): {location:?}",
        platform.db_path.display()
    );

    db.pool().close().await;
    drop(platform);
    database.drop_it().await;
    Ok(())
}

/// One Claude Code transcript line of the synthetic session `session`.
fn claude_line(session: &str, fields: Value) -> String {
    let mut record = json!({
        "parentUuid": null, "isSidechain": false, "userType": "external",
        "cwd": "/home/dev/fha-m3", "sessionId": session, "version": "9.9.6",
        "gitBranch": "fha-m3-branch",
    });
    for (key, value) in fields.as_object().expect("object") {
        record[key] = value.clone();
    }
    record.to_string()
}

/// Turns `first..first + turns` of a synthetic Claude Code session, each
/// answer carrying `word`.
fn claude_turns(session: &str, first: usize, turns: usize, word: &str) -> String {
    let base = chrono::DateTime::parse_from_rfc3339("2026-11-30T08:00:00Z").expect("base");
    let at = |second: usize| {
        (base + chrono::Duration::seconds(second as i64))
            .with_timezone(&chrono::Utc)
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    };
    let mut lines = String::new();
    for turn in first..first + turns {
        lines.push_str(&claude_line(
            session,
            json!({"type": "user", "uuid": format!("u{turn}"), "timestamp": at(turn * 2),
                   "message": {"role": "user", "content": format!("Question {turn}?")}}),
        ));
        lines.push('\n');
        lines.push_str(&claude_line(
            session,
            json!({"type": "assistant", "uuid": format!("a{turn}"),
                   "parentUuid": format!("u{turn}"), "timestamp": at(turn * 2 + 1),
                   "message": {"role": "assistant", "model": "claude-synthetic-6",
                               "content": [{"type": "text",
                                            "text": format!("Answer {turn} about the {word}.")}]}}),
        ));
        lines.push('\n');
    }
    lines
}

/// Make `path` look written ten minutes ago, past the import's quiet period.
fn make_quiet(path: &std::path::Path) -> Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)?
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(600))?;
    Ok(())
}

/// `ah session import --upload --server test --json <extra>` on a host whose
/// home is `home` and whose `AH_HOME` is `ah_home`: its JSON report.
fn run_import(
    log: &mut TestLog,
    home: &std::path::Path,
    ah_home: &std::path::Path,
    tmpdir: &std::path::Path,
    extra: &[&str],
) -> Result<Value> {
    let mut args = vec![
        "session", "import", "--upload", "--server", "test", "--json",
    ];
    args.extend_from_slice(extra);
    let output = std::process::Command::new(ah_bin())
        .args(&args)
        .current_dir(tmpdir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("AH_HOME", ah_home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .env("TMPDIR", tmpdir)
        .env("RUST_LOG", "warn")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .output()
        .context("run ah session import --upload")?;
    log.record(format!(
        "ah {}: {}\nstdout: {}\nstderr: {}",
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    anyhow::ensure!(
        output.status.success(),
        "ah session import --upload {extra:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).context("the import report is JSON")
}

/// FHA-M3 step 2 (`milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`):
/// the fleet's hourly import (`ah session import --upload`,
/// `specs/Fleet-Session-Archive.md` §3) lands on a hub in single-owner
/// PostgreSQL mode, which is what a hub's cutover to PostgreSQL must keep
/// working.
///
/// A real `ah server start` with `AH_HUB_POSTGRES_URL`, and the real `ah`
/// importing a synthetic Claude Code transcript from an isolated home with
/// the hub's owner API key:
///
/// - the first run registers the session and uploads its recording
///   (`created`); the session is found by `GET /api/v1/search/sessions` by a
///   word of its transcript and listed by `GET /api/v1/history/conversations`;
/// - a second run is idempotent (`unchanged`, nothing uploaded);
/// - after the transcript grows, a run appends only the new events
///   (`appended`, the same session) and the new word is found;
/// - the session's index entry is a row of the hub's PostgreSQL
///   `conversations`, and no `history.sqlite` exists under the test's root.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn postgres_mode_takes_the_hourly_session_import() -> Result<()> {
    let mut log = TestLog::create(SUITE, "postgres_mode_takes_the_hourly_session_import")?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let state_dir = root.join("hub-state");
    let runtime_dir = root.join("hub-run");
    let database = HubDatabase::create().await?;
    log.record(format!("hub database {}", database.name));

    let init = run_bootstrap_token(&root, &state_dir, &runtime_dir, &["--init"])?;
    assert!(
        init.status.success(),
        "--init: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let shown = run_bootstrap_token(&root, &state_dir, &runtime_dir, &[])?;
    let token = String::from_utf8_lossy(&shown.stdout).trim().to_string();
    let platform = start_platform_bootstrap_hub(
        &root,
        &mut log,
        &BootstrapHub {
            state_dir: &state_dir,
            runtime_dir: &runtime_dir,
            extra_env: &[("AH_HUB_POSTGRES_URL", database.url.as_str())],
        },
    )
    .await
    .with_context(|| format!("start the hub on PostgreSQL; database {}", database.name))?;
    let http = reqwest::Client::new();
    let redeemed: Value = redeem(&http, &platform.rest_base, &token).await?.json().await?;
    let api_key = redeemed["api_key"].as_str().context("api_key")?.to_string();
    let auth = format!("ApiKey {api_key}");

    // The importing host: an isolated home holding one Claude Code
    // transcript, and its `ah` configuration naming the hub.
    let host = root.join("import-host");
    let (home, ah_home, host_tmp) = (host.join("home"), host.join("ah-home"), host.join("tmp"));
    for dir in [&home, &ah_home, &host_tmp] {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(
        ah_home.join("config.toml"),
        format!(
            "[servers.test]\nurl = \"{}\"\nauth_mode = \"api_key\"\napi_key = \"{api_key}\"\n\n\
             [import]\nlow-priority = false\nmax-upload-bytes-per-second = 0\n",
            platform.rest_base
        ),
    )?;
    let native_id = "fa3a0000-1111-4111-8111-111111111111";
    let transcript = home.join(format!(
        ".claude/projects/-home-dev-fha-m3/{native_id}.jsonl"
    ));
    std::fs::create_dir_all(transcript.parent().context("parent")?)?;
    std::fs::write(&transcript, claude_turns(native_id, 0, 3, "fhamthreeheron"))?;
    make_quiet(&transcript)?;

    let get = |path: String| {
        let http = http.clone();
        let auth = auth.clone();
        let url = format!("{}{path}", platform.rest_base);
        async move {
            let response = http
                .get(&url)
                .header(reqwest::header::AUTHORIZATION, &auth)
                .send()
                .await
                .with_context(|| format!("GET {url}"))?;
            let status = response.status();
            let body: Value = response.json().await.unwrap_or(Value::Null);
            anyhow::Ok((status, body))
        }
    };
    // The session ids a session search answers (the index is written as the
    // recording is finalized; give it a little time).
    let found_by = |word: &'static str, session: String| {
        let get = &get;
        async move {
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            loop {
                let (status, body) = get(format!("/api/v1/search/sessions?q={word}")).await?;
                anyhow::ensure!(status == StatusCode::OK, "search {word}: {status} {body}");
                let hits: Vec<String> = body["hits"]
                    .as_array()
                    .map(|hits| {
                        hits.iter()
                            .filter_map(|hit| hit["session_id"].as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                if hits.contains(&session) || std::time::Instant::now() > deadline {
                    return anyhow::Ok(hits);
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    };

    // --- The first run: register, append, finalize --------------------------
    let first = run_import(&mut log, &home, &ah_home, &host_tmp, &[])?;
    let result = first["sessions"]
        .as_array()
        .and_then(|sessions| sessions.iter().find(|s| s["path"].as_str() == transcript.to_str()))
        .cloned()
        .with_context(|| format!("no result for the transcript: {first:#}"))?;
    assert_eq!(result["action"], "created", "{first:#} {}", log.context());
    let session_id = result["session_id"].as_str().context("session id")?.to_string();
    let uploaded = result["frames_uploaded"].as_u64().unwrap_or(0);
    assert!(uploaded > 0, "the recording was uploaded: {result:#}");

    let hits = found_by("fhamthreeheron", session_id.clone()).await?;
    assert!(
        hits.contains(&session_id),
        "the imported session is found by a word of its transcript; hits {hits:?} {}",
        log.context()
    );
    let (status, listing) =
        get("/api/v1/history/conversations?source=session-history".into()).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "listing: {listing} {}",
        log.context()
    );
    assert!(
        listing.to_string().contains(&session_id),
        "the imported session is listed by the history: {listing:#}"
    );

    // --- A second run is idempotent -----------------------------------------
    let second = run_import(&mut log, &home, &ah_home, &host_tmp, &["--all"])?;
    assert_eq!(second["frames_uploaded"], 0, "{second:#}");
    assert_eq!(
        second["actions"]["unchanged"].as_u64(),
        Some(1),
        "{second:#}"
    );
    assert_eq!(
        second["actions"]["created"].as_u64().unwrap_or(0),
        0,
        "{second:#}"
    );

    // --- A grown transcript appends only its new events ----------------------
    {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new().append(true).open(&transcript)?;
        file.write_all(claude_turns(native_id, 3, 2, "fhamthreelantern").as_bytes())?;
    }
    make_quiet(&transcript)?;
    let third = run_import(&mut log, &home, &ah_home, &host_tmp, &["--all"])?;
    let grown = third["sessions"]
        .as_array()
        .and_then(|sessions| sessions.iter().find(|s| s["path"].as_str() == transcript.to_str()))
        .cloned()
        .with_context(|| format!("no result for the transcript: {third:#}"))?;
    assert_eq!(grown["action"], "appended", "{third:#} {}", log.context());
    assert_eq!(grown["session_id"].as_str(), Some(session_id.as_str()));
    assert_eq!(grown["acknowledged_before"].as_u64(), Some(uploaded));
    let hits = found_by("fhamthreelantern", session_id.clone()).await?;
    assert!(
        hits.contains(&session_id),
        "the appended events are searchable; hits {hits:?} {}",
        log.context()
    );

    // The index entry is a row of the hub's PostgreSQL database, and nothing
    // opened a SQLite history.
    let pg = database.pool().await?;
    let entries: i64 = sqlx::query(
        "SELECT count(*) FROM conversations WHERE source = 'session-history' AND id = $1",
    )
    .bind(session_id.clone())
    .fetch_one(&pg)
    .await?
    .try_get(0)?;
    assert_eq!(entries, 1, "the session's index entry is in PostgreSQL");
    let stray = history_sqlite_files(&root);
    assert!(stray.is_empty(), "no history.sqlite: {stray:?}");

    pg.close().await;
    drop(platform);
    database.drop_it().await;
    Ok(())
}
