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
//! * `test_unhonourable_single_owner_postgres_selection_stops_the_start`: a
//!   selection that cannot be honoured (empty, not a PostgreSQL URL, an
//!   unreachable server) stops the start with the cause named and no password
//!   printed, instead of falling back to SQLite. That a PostgreSQL URL alone
//!   does NOT select the mode is covered where the decision is made:
//!   `ah-local-db`'s `a_postgres_url_alone_keeps_the_multi_tenant_fail_closed_behaviour`
//!   and `daemon::hub_database`'s unit tests.
//!
//! Nothing is mocked. The state and runtime directories are temp directories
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
