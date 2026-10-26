// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server synchronization of workstation daemons
//! (`specs/Account-Limits-Dashboard.md` § Multi-device synchronization;
//! milestone AL16 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! Every test runs the real `ah` binary as separate processes on 127.0.0.1,
//! each in a namespace of its own (`common/private_daemon.rs`: `AH_HOME`, the
//! pid file, the sockets, the database, `HOME` and the XDG directories, so
//! nothing of the developer's own daemon, registry or configuration is read
//! or touched):
//!
//! * **the server**: `ah server start` on a port chosen up front (so a
//!   restart keeps its URL), authenticating clients with named per-client
//!   API keys (`AH_API_KEYS_DIR`, one key per workstation);
//! * **the workstation daemons**: `ah server start --no-access-point-loop`,
//!   the device daemon the auto-daemonization spawner runs, whose user
//!   configuration catalogs the server (`[servers.hub]`, with the
//!   workstation's own API key) and names it as
//!   `credentials.account-limits.sync-server`. Each has its own device id
//!   (`AH_ACCOUNT_LIMITS_TEST_DEVICE_ID`): two daemons on one host would
//!   otherwise derive the same one.
//!
//! Provider data is recorded directly through the real `AccountLimitStore`
//! into a daemon's database from the test's own connection, as the proxy's
//! sink (a) writes it from its process. A daemon's "list" is read with
//! `ah credentials status --json` in its namespace (the real control socket,
//! GUI token and REST route), the server's with `GET /api/v1/account-limits`
//! and its API key, and the stored rows of each through the store.
//!
//! The test lives in `ah-cli` (not `ah-rest-server`, as the milestone first
//! named the file) for the reason `account_limits_scheduler_spawn.rs` does:
//! the daemon runtime that starts the sync worker is here, and only this
//! package's tests get the freshly built `test-support` `ah`
//! (`CARGO_BIN_EXE_ah`).
//!
//! # Mocks
//!
//! None: real processes, real databases, real HTTP. Every account, device id
//! and key is an invented fixture; the registry's accounts hold no
//! credential, and the `test-support` build sends any collector call to the
//! loopback discard port, so no request can reach a provider.

#![cfg(unix)]

#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_account_limits::{
    LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
    WindowStatus, WindowValues,
};
use ah_credentials::{Account, AgentSoftware, CredentialsConfig, types::AccountRegistry};
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database, PoolConfig, WindowKey};
use ah_rest_api_contract::{AccountLimitsList, AccountLimitsSyncStatus};
use private_daemon::PrivateDaemon;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;

/// A process's first start opens and migrates its database and binds its
/// sockets; under a loaded test host that has taken tens of seconds.
const READY_TIMEOUT: Duration = Duration::from_secs(180);
/// How long the three may take to agree: a round every five seconds, and a
/// backoff of up to thirty after an outage.
const CONVERGE_TIMEOUT: Duration = Duration::from_secs(120);
/// How long one `ah credentials status` may take.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(150);

/// The invented per-workstation API keys.
const KEY_A: &str = "al16-invented-key-workstation-a-6c1d";
const KEY_B: &str = "al16-invented-key-workstation-b-0f4e";
/// The invented device ids.
const DEVICE_A: &str = "a16a0000000000000000000000000001";
const DEVICE_B: &str = "a16b0000000000000000000000000002";

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// ---------------------------------------------------------------------------
// Processes
// ---------------------------------------------------------------------------

/// One `ah` process in a namespace of its own.
struct Node {
    daemon: PrivateDaemon,
    child: Option<Child>,
    args: Vec<String>,
    env: Vec<(String, String)>,
    starts: usize,
    _root: tempfile::TempDir,
}

impl Node {
    async fn new(prefix: &str, user_config: &str) -> Self {
        // Short, under /tmp: the control socket path must fit `SUN_LEN`.
        let root = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in("/tmp")
            .expect("create the namespace directory");
        let home = root.path().to_path_buf();
        for dir in ["h", "xdg-config", "xdg-state", "xdg-data", "xdg-cache"] {
            std::fs::create_dir_all(home.join(dir)).expect("create a home directory");
        }
        // The user configuration (`$AH_HOME/config.toml`), as `ah config
        // --user` writes it.
        std::fs::write(home.join("config.toml"), user_config).expect("write the user config");
        seed_registry(&home).await;
        // Create and migrate the database before the process starts, so the
        // test's connection and the process agree on its schema.
        drop(
            Database::open_sqlite_path(&home.join("daemon.sqlite"), &PoolConfig::default())
                .await
                .expect("create the database"),
        );
        Self {
            daemon: PrivateDaemon::new(&home),
            child: None,
            args: Vec::new(),
            env: Vec::new(),
            starts: 0,
            _root: root,
        }
    }

    fn home(&self) -> &Path {
        self.daemon.home()
    }

    fn base_command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        self.daemon.configure(&mut command);
        let home = self.home();
        for variable in ah_account_limits::api_collectors::BASE_URL_OVERRIDE_ENVS {
            command.env_remove(variable);
        }
        command
            .env("HOME", home.join("h"))
            .env("XDG_CONFIG_HOME", home.join("xdg-config"))
            .env("XDG_STATE_HOME", home.join("xdg-state"))
            .env("XDG_DATA_HOME", home.join("xdg-data"))
            .env("XDG_CACHE_HOME", home.join("xdg-cache"))
            .env_remove("AH_API_KEY")
            .env_remove("AH_API_KEY_FILE")
            .env_remove("AH_API_KEYS_DIR")
            .env_remove("AH_JWT_SECRET")
            .env_remove(ah_account_limits::sync_test_support::DEVICE_ID_OVERRIDE_ENV)
            .env_remove(ah_account_limits::sync_test_support::CLOCK_OFFSET_ENV)
            .env_remove("AH_PLATFORM_BOT_TOKEN")
            .env_remove("AH_PLATFORM_BOT_TOKEN_FILE");
        for (key, value) in &self.env {
            command.env(key, value);
        }
        command
    }

    /// Start `ah <args>` (again, after [`Node::stop`]) and wait for its REST
    /// endpoint.
    async fn start(&mut self, args: &[&str], env: &[(&str, &str)]) {
        self.args = args.iter().map(|arg| arg.to_string()).collect();
        self.env = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        self.spawn().await;
    }

    async fn spawn(&mut self) {
        // A dead process's pid file would read as ready.
        let _ = std::fs::remove_file(self.daemon.pid_file());
        self.starts += 1;
        let log_name = format!("ah-{}.log", self.starts);
        let log = std::fs::File::create(self.home().join(&log_name)).expect("create the log");
        let mut command = self.base_command();
        command
            .env("RUST_LOG", "info,ah_rest_server::account_limits=debug")
            .args(&self.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log);
        self.child = Some(command.spawn().expect("spawn ah"));
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            if let Ok(raw) = std::fs::read_to_string(self.daemon.pid_file()) {
                if let Ok(parsed) = serde_json::from_str::<ah_cli::daemon::DaemonPidFile>(&raw) {
                    if parsed.rest.is_some() {
                        return;
                    }
                }
            }
            assert!(
                Instant::now() < deadline,
                "{:?} did not start\n{}",
                self.args,
                self.logs()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Kill the process outright (an outage, not a shutdown).
    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.daemon.stop();
    }

    fn logs(&self) -> String {
        (1..=self.starts)
            .map(|start| {
                std::fs::read_to_string(self.home().join(format!("ah-{start}.log")))
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join("\n--- restart ---\n")
    }

    async fn database(&self) -> Database {
        Database::open_sqlite_path(&self.home().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("open the database")
    }

    /// `ah credentials status <args>` in this namespace.
    async fn status(&self, args: &[&str]) -> (String, String) {
        let mut command = self.base_command();
        command
            .env_remove("RUST_LOG")
            .args(["credentials", "status"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut command = tokio::process::Command::from(command);
        command.kill_on_drop(true);
        let output = tokio::time::timeout(COMMAND_TIMEOUT, command.output())
            .await
            .expect("`ah credentials status` finished")
            .expect("run ah credentials status");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            output.status.success(),
            "ah credentials status {args:?} failed\n{stdout}\n{stderr}\n{}",
            self.logs()
        );
        (stdout, stderr)
    }

    /// The daemon's list, as `ah credentials status --json` prints it.
    async fn list(&self) -> AccountLimitsList {
        let (stdout, _) = self.status(&["--json"]).await;
        serde_json::from_str(&stdout).expect("the JSON list")
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The registry every node holds: the operator's two invented accounts,
/// without credentials (nothing is refreshed).
async fn seed_registry(home: &Path) {
    let credentials = CredentialsConfig {
        ah_home_override: Some(home.to_path_buf()),
        ..CredentialsConfig::default()
    };
    let mut registry = AccountRegistry::new();
    registry.add_account(Account::new("work-a".to_string(), AgentSoftware::Claude));
    registry.add_account(Account::new("work-b".to_string(), AgentSoftware::Claude));
    ah_credentials::storage::save_registry(&credentials, &registry)
        .await
        .expect("write the fixture registry");
}

/// Invented "secrets" a workstation's credential files hold; none may reach
/// the server (spec § Secrets: a device syncs window observations only).
const SECRET_MARKERS: [&str; 2] = [
    "sk-ant-oat01-AL16MARKER-workstation-access-5e1d",
    "sk-ant-ort01-AL16MARKER-workstation-refresh-9c2a",
];

/// Give `home`'s `work-a` a credential file holding [`SECRET_MARKERS`]. The
/// `test-support` build sends any collector call it makes to the loopback
/// discard port, so the invented token reaches no provider.
async fn seed_secret_credentials(home: &Path) {
    let credentials = CredentialsConfig {
        ah_home_override: Some(home.to_path_buf()),
        ..CredentialsConfig::default()
    };
    let data = serde_json::json!({ "claudeAiOauth": {
        "accessToken": SECRET_MARKERS[0],
        "refreshToken": SECRET_MARKERS[1],
        "expiresAt": 4_102_444_800_000_u64,
        "scopes": ["user:inference", "user:profile"]
    }});
    ah_credentials::storage::write_account_credentials(
        &credentials,
        &Account::new("work-a".to_string(), AgentSoftware::Claude),
        &data,
        None,
        None,
    )
    .await
    .expect("write the fixture credentials");
}

/// Fail when any file of the server's database holds a secret marker.
fn assert_no_secret_in_database(home: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let path = home.join(format!("daemon.sqlite{suffix}"));
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        for marker in SECRET_MARKERS {
            assert!(
                !bytes.windows(marker.len()).any(|window| window == marker.as_bytes()),
                "{} holds a workstation's credential bytes",
                path.display()
            );
        }
    }
}

/// A free loopback port, so the server keeps its URL across a restart.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind a free port")
        .local_addr()
        .expect("its address")
        .port()
}

/// The server, its port and its key directory.
struct Hub {
    node: Node,
    port: u16,
    keys: PathBuf,
}

impl Hub {
    async fn start() -> Self {
        let node = Node::new("al16-s-", "").await;
        let keys = node.home().join("api-keys");
        std::fs::create_dir_all(&keys).expect("create the key directory");
        std::fs::write(keys.join("workstation-a"), KEY_A).expect("write a key");
        std::fs::write(keys.join("workstation-b"), KEY_B).expect("write a key");
        let port = free_port();
        let mut hub = Self { node, port, keys };
        hub.spawn().await;
        hub
    }

    async fn spawn(&mut self) {
        let acp = self.node.home().join("acp.sock").display().to_string();
        let port = self.port.to_string();
        let keys = self.keys.display().to_string();
        self.node
            .start(
                &[
                    "server",
                    "start",
                    "--rest-port",
                    &port,
                    "--fleet-listen",
                    "127.0.0.1:0",
                    "--acp-standard-agents=false",
                    "--acp-agent-cmd",
                    "/bin/echo",
                    "--acp-uds",
                    &acp,
                ],
                &[("AH_API_KEYS_DIR", &keys), ("AH_REST_PORT", &port)],
            )
            .await;
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// `GET /api/v1/account-limits` with a workstation's key.
    async fn list(&self) -> AccountLimitsList {
        let response = reqwest::Client::new()
            .get(format!("{}/api/v1/account-limits", self.url()))
            .header("Authorization", format!("ApiKey {KEY_A}"))
            .send()
            .await
            .expect("reach the server");
        assert!(
            response.status().is_success(),
            "the server list: {}",
            response.status()
        );
        response.json().await.expect("the server's list")
    }
}

/// A workstation daemon syncing with `hub` under `key`, as `device`, with
/// its clock `clock_offset_ms` off.
async fn workstation(prefix: &str, hub: &Hub, key: &str, device: &str, offset: i64) -> Node {
    let config = format!(
        "[servers.hub]\nurl = \"{}\"\nauth_mode = \"api_key\"\napi_key = \"{key}\"\n\n\
         [credentials.account-limits]\nsync-server = \"hub\"\n",
        hub.url()
    );
    let mut node = Node::new(prefix, &config).await;
    let offset = offset.to_string();
    node.start(
        &["server", "start", "--no-access-point-loop"],
        &[
            (
                ah_account_limits::sync_test_support::DEVICE_ID_OVERRIDE_ENV,
                device,
            ),
            (
                ah_account_limits::sync_test_support::CLOCK_OFFSET_ENV,
                &offset,
            ),
        ],
    )
    .await;
    node
}

// ---------------------------------------------------------------------------
// Observations
// ---------------------------------------------------------------------------

/// One reading, as a proxy on `device` records it.
#[allow(clippy::too_many_arguments)]
fn reading(
    device: &str,
    account: &str,
    kind: WindowKind,
    used_percent: f64,
    observed_raw_ms: i64,
    reset_at_ms: i64,
    reset_basis: ResetBasis,
    seed: &str,
) -> WindowObservation {
    WindowObservation {
        values: WindowValues {
            account_id: account.to_string(),
            agent: "claude".to_string(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: kind,
            scope: String::new(),
            label: None,
            used_percent: Some(used_percent),
            used: None,
            limit_value: None,
            unit: None,
            status: WindowStatus::Ok,
            reset_at_ms: Some(reset_at_ms),
            window_seconds: None,
            observed_at_ms: observed_raw_ms,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".to_string()),
            device_id: device.to_string(),
            observation_id: ObservationId::derived(observed_raw_ms, seed.as_bytes()),
        },
        observed_at_raw_ms: observed_raw_ms,
        reset_basis,
    }
}

/// Record `observation` into `node`'s database as its own, at `now_ms` on its
/// clock.
async fn record(node: &Node, observation: &WindowObservation, now_ms: i64) {
    let database = node.database().await;
    AccountLimitStore::new(database.pool())
        .record_observation(DEFAULT_TENANT_ID, observation, None, now_ms)
        .await
        .expect("record an observation");
}

/// What identifies a latest window across the three databases.
type Latest = BTreeMap<(String, String, String), (String, String, i64, Option<i64>, String)>;

/// The stored latest windows of `database`: per window, its device,
/// observation, observation time, reset and used share.
async fn stored_latest(database: &Database) -> Latest {
    AccountLimitStore::new(database.pool())
        .latest_windows(DEFAULT_TENANT_ID, None)
        .await
        .expect("read the latest windows")
        .into_iter()
        .map(|row| {
            let values = row.values;
            (
                (
                    values.account_id,
                    values.window_kind.as_str().to_string(),
                    values.scope,
                ),
                (
                    values.device_id,
                    values.observation_id.as_str().to_string(),
                    values.observed_at_ms,
                    values.reset_at_ms,
                    format!("{:?}", values.used_percent),
                ),
            )
        })
        .collect()
}

/// Per listed window: its device, observation time, reset and used share.
type Listed = BTreeMap<(String, String, String), (String, i64, Option<i64>, String)>;

/// The listed windows of a REST list, as [`stored_latest`] keys them
/// (without the observation, which the list does not carry).
fn listed(list: &AccountLimitsList) -> Listed {
    list.accounts
        .iter()
        .flat_map(|account| {
            account.windows.iter().map(move |window| {
                (
                    (
                        account.account_id.clone(),
                        window.window_kind.clone(),
                        window.scope.clone(),
                    ),
                    (
                        window.device_id.clone(),
                        window.observed_at_ms,
                        window.reset_at_ms,
                        format!("{:?}", window.used_percent),
                    ),
                )
            })
        })
        .collect()
}

/// Wait until `check` holds, or fail with `what` and the logs.
async fn wait_until<F, Fut>(what: &str, logs: &[&Node], mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + CONVERGE_TIMEOUT;
    while !check().await {
        if Instant::now() >= deadline {
            let logs: Vec<String> = logs.iter().map(|node| node.logs()).collect();
            panic!(
                "timed out waiting until {what}\n{}",
                logs.join("\n=== next ===\n")
            );
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn status_of(list: &AccountLimitsList) -> &AccountLimitsSyncStatus {
    list.sync_status.as_ref().expect("a daemon's list carries its sync status")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Observations recorded on each daemon appear on the server and on the
/// other daemon, and all three list identical latest windows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_two_daemons_and_server_converge_on_latest_windows() {
    let hub = Hub::start().await;
    let a = workstation("al16-a-", &hub, KEY_A, DEVICE_A, 0).await;
    let b = workstation("al16-b-", &hub, KEY_B, DEVICE_B, 0).await;
    for node in [&a, &b] {
        seed_secret_credentials(node.home()).await;
    }
    let now = now_ms();
    let reset = now + 2 * HOUR_MS;
    // A: work-a's 5-hour and weekly windows. B: a newer reading of work-a's
    // 5-hour window (which wins everywhere) and work-b's.
    record(
        &a,
        &reading(
            DEVICE_A,
            "claude:work-a",
            WindowKind::Rolling5h,
            10.0,
            now - 2 * MINUTE_MS,
            reset,
            ResetBasis::Absolute,
            "a-5h",
        ),
        now,
    )
    .await;
    record(
        &a,
        &reading(
            DEVICE_A,
            "claude:work-a",
            WindowKind::Weekly,
            30.0,
            now - 2 * MINUTE_MS,
            now + 50 * HOUR_MS,
            ResetBasis::Absolute,
            "a-weekly",
        ),
        now,
    )
    .await;
    record(
        &b,
        &reading(
            DEVICE_B,
            "claude:work-a",
            WindowKind::Rolling5h,
            20.0,
            now - MINUTE_MS,
            reset,
            ResetBasis::Absolute,
            "b-5h-a",
        ),
        now,
    )
    .await;
    record(
        &b,
        &reading(
            DEVICE_B,
            "claude:work-b",
            WindowKind::Rolling5h,
            55.0,
            now - MINUTE_MS,
            reset,
            ResetBasis::Absolute,
            "b-5h-b",
        ),
        now,
    )
    .await;

    let (db_a, db_b, db_s) = (
        a.database().await,
        b.database().await,
        hub.node.database().await,
    );
    wait_until(
        "the three databases hold the same three latest windows",
        &[&hub.node, &a, &b],
        || async {
            let (la, lb, ls) = (
                stored_latest(&db_a).await,
                stored_latest(&db_b).await,
                stored_latest(&db_s).await,
            );
            ls.len() == 3 && la == ls && lb == ls
        },
    )
    .await;
    let latest = stored_latest(&db_s).await;
    let key = |account: &str, kind: &str| (account.to_string(), kind.to_string(), String::new());
    assert_eq!(
        latest[&key("claude:work-a", "rolling_5h")].0,
        DEVICE_B,
        "the newer reading wins"
    );
    assert_eq!(latest[&key("claude:work-a", "weekly")].0, DEVICE_A);
    assert_eq!(latest[&key("claude:work-b", "rolling_5h")].0, DEVICE_B);

    // The lists: both daemons (through the CLI) and the server (REST).
    let (list_a, list_b, list_s) = (a.list().await, b.list().await, hub.list().await);
    assert_eq!(
        listed(&list_a),
        listed(&list_s),
        "daemon A lists the server's windows"
    );
    assert_eq!(
        listed(&list_b),
        listed(&list_s),
        "daemon B lists the server's windows"
    );
    assert_eq!(listed(&list_s).len(), 3);
    assert!(
        list_s.sync_status.is_none(),
        "a server synchronizes with no one"
    );
    for list in [&list_a, &list_b] {
        let status = status_of(list);
        assert_eq!(status.state, "connected", "{status:?}");
        assert_eq!(status.server.as_deref(), Some("hub"));
        assert!(status.last_sync_at_ms.is_some());
    }
    // The server took each device from its credential's binding.
    let store = AccountLimitStore::new(db_s.pool());
    for device in [DEVICE_A, DEVICE_B] {
        let progress = store
            .device_ingest_progress(DEFAULT_TENANT_ID, device)
            .await
            .expect("read the progress")
            .expect("the device's progress");
        assert_eq!(progress.last_ingested_local_seq, 2, "{device}");
    }
    // Spec § Secrets: the workstations hold credentials; the server holds
    // their windows and none of their bytes.
    assert_no_secret_in_database(hub.node.home());
    let served = serde_json::to_string(&list_s).expect("encode the list");
    assert!(SECRET_MARKERS.iter().all(|marker| !served.contains(marker)));
}

/// The server is stopped while a daemon records 200 observations, then
/// restarted: every observation arrives exactly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_sync_survives_server_outage_without_loss_or_duplication() {
    let mut hub = Hub::start().await;
    let a = workstation("al16-o-", &hub, KEY_A, DEVICE_A, 0).await;
    let start = now_ms() - 30 * MINUTE_MS;
    let reset = start + 4 * HOUR_MS;
    let observe = |index: i64| {
        reading(
            DEVICE_A,
            "claude:work-a",
            WindowKind::Rolling5h,
            // Distinct values, so deduplication keeps every one in history.
            (index as f64) * 0.25,
            start + index * 5_000,
            reset,
            ResetBasis::Absolute,
            &format!("outage-{index}"),
        )
    };
    record(&a, &observe(0), now_ms()).await;
    let db_s = hub.node.database().await;
    let history = |database: Database| async move {
        AccountLimitStore::new(database.pool())
            .history(
                DEFAULT_TENANT_ID,
                WindowKey {
                    account_id: "claude:work-a",
                    window_kind: WindowKind::Rolling5h,
                    scope: "",
                },
                None,
                5_000,
            )
            .await
            .expect("read the history")
    };
    wait_until(
        "the first observation reached the server",
        &[&hub.node, &a],
        || {
            let db = db_s.clone();
            async move { history(db).await.len() == 1 }
        },
    )
    .await;
    drop(db_s);

    hub.node.stop();
    let outage_started = now_ms();
    for index in 1..=200 {
        record(&a, &observe(index), now_ms()).await;
    }
    wait_until(
        "the daemon reports the server unreachable",
        &[&a],
        || async {
            let list = a.list().await;
            let status = status_of(&list);
            status.state == "unreachable"
                && status.unreachable_since_ms.is_some_and(|since| since >= outage_started - 1_000)
        },
    )
    .await;

    hub.spawn().await;
    let db_s = hub.node.database().await;
    let db_a = a.database().await;
    wait_until(
        "all 201 observations reached the restarted server",
        &[&hub.node, &a],
        || {
            let db = db_s.clone();
            async move { history(db).await.len() >= 201 }
        },
    )
    .await;
    let server_rows = history(db_s.clone()).await;
    let device_rows = history(db_a.clone()).await;
    assert_eq!(device_rows.len(), 201, "the daemon kept every observation");
    assert_eq!(server_rows.len(), 201, "each arrived exactly once");
    let ids = |rows: &[ah_local_db::LimitObservationRow]| {
        rows.iter()
            .map(|row| row.observation.values.observation_id.as_str().to_string())
            .collect::<std::collections::BTreeSet<_>>()
    };
    assert_eq!(
        ids(&server_rows),
        ids(&device_rows),
        "keyed by observation_id"
    );
    let mut seqs: Vec<i64> = server_rows.iter().map(|row| row.local_seq).collect();
    seqs.sort_unstable();
    assert_eq!(
        seqs,
        (1..=201).collect::<Vec<_>>(),
        "the device's sequence, once each"
    );
    let progress = AccountLimitStore::new(db_s.pool())
        .device_ingest_progress(DEFAULT_TENANT_ID, DEVICE_A)
        .await
        .expect("read the progress")
        .expect("the device's progress");
    assert_eq!(progress.last_ingested_local_seq, 201);
    wait_until(
        "the server and the daemon agree on the latest window",
        &[&hub.node, &a],
        || {
            let (da, ds) = (db_a.clone(), db_s.clone());
            async move { stored_latest(&da).await == stored_latest(&ds).await }
        },
    )
    .await;
    let list = a.list().await;
    assert_eq!(
        status_of(&list).state,
        "connected",
        "the daemon reconnected"
    );
}

/// A daemon whose clock is ten minutes fast: the server corrects its
/// relative reset and observation time, and after the first acknowledgement
/// so does the daemon, so both list the same latest windows. Its observation
/// in the future is flagged, not promoted; a delayed batch of the previous
/// window instance does not replace the current one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_sync_applies_clock_skew_on_both_sides_and_rejects_stale_window_instance() {
    const OFFSET: i64 = 10 * MINUTE_MS;
    let hub = Hub::start().await;
    let a = workstation("al16-k-", &hub, KEY_A, DEVICE_A, OFFSET).await;
    let device_now = now_ms() + OFFSET;
    // A relative reset ("in 2 h") converted on the fast clock.
    let current = reading(
        DEVICE_A,
        "claude:work-a",
        WindowKind::Rolling5h,
        40.0,
        device_now - MINUTE_MS,
        device_now + 2 * HOUR_MS,
        ResetBasis::Relative,
        "skew-current",
    );
    record(&a, &current, device_now).await;
    // An observation five minutes ahead even of the fast clock: in the future
    // of every database once corrected.
    let future = reading(
        DEVICE_A,
        "claude:work-a",
        WindowKind::Weekly,
        12.0,
        device_now + 5 * MINUTE_MS,
        device_now + 100 * HOUR_MS,
        ResetBasis::Absolute,
        "skew-future",
    );
    record(&a, &future, device_now).await;

    let (db_a, db_s) = (a.database().await, hub.node.database().await);
    let five_hour = (
        "claude:work-a".to_string(),
        "rolling_5h".to_string(),
        String::new(),
    );
    wait_until(
        "the daemon and the server agree on the corrected window",
        &[&hub.node, &a],
        || async {
            let (la, ls) = (stored_latest(&db_a).await, stored_latest(&db_s).await);
            ls.contains_key(&five_hour) && la == ls
        },
    )
    .await;
    let server = stored_latest(&db_s).await;
    let (_, _, observed_at, reset_at, _) = &server[&five_hour];
    let skew = AccountLimitStore::new(db_s.pool())
        .device_ingest_progress(DEFAULT_TENANT_ID, DEVICE_A)
        .await
        .expect("read the progress")
        .expect("the device's progress")
        .clock_skew_ms;
    assert!(
        (skew + OFFSET).abs() < 5_000,
        "the server estimates -10 min: {skew}"
    );
    assert_eq!(
        *observed_at,
        current.observed_at_raw_ms + skew,
        "observation time corrected"
    );
    assert_eq!(
        *reset_at,
        current.values.reset_at_ms.map(|reset| reset + skew),
        "the relative reset corrected"
    );
    assert!(
        (observed_at - (now_ms() - MINUTE_MS)).abs() < 30_000,
        "on the server's clock"
    );
    // The future observation is history only, on both sides.
    for database in [&db_s, &db_a] {
        let weekly = AccountLimitStore::new(database.pool())
            .history(
                DEFAULT_TENANT_ID,
                WindowKey {
                    account_id: "claude:work-a",
                    window_kind: WindowKind::Weekly,
                    scope: "",
                },
                None,
                10,
            )
            .await
            .expect("read the weekly history");
        assert_eq!(weekly.len(), 1);
        assert!(weekly[0].future_skew, "flagged");
        assert!(
            !stored_latest(database).await.keys().any(|(_, kind, _)| kind == "weekly"),
            "not promoted"
        );
    }
    let (list_a, list_s) = (a.list().await, hub.list().await);
    assert_eq!(
        listed(&list_a),
        listed(&list_s),
        "both list the same latest windows"
    );

    // A delayed batch of the previous instance: observed four hours ago, its
    // window reset an hour ago, recorded (and numbered) after the current one.
    let device_now = now_ms() + OFFSET;
    let stale = reading(
        DEVICE_A,
        "claude:work-a",
        WindowKind::Rolling5h,
        95.0,
        device_now - 4 * HOUR_MS,
        device_now - HOUR_MS,
        ResetBasis::Absolute,
        "skew-stale",
    );
    record(&a, &stale, device_now).await;
    let stale_id = stale.values.observation_id.as_str().to_string();
    wait_until(
        "the delayed observation reached the server",
        &[&hub.node, &a],
        || async {
            AccountLimitStore::new(db_s.pool())
                .history(
                    DEFAULT_TENANT_ID,
                    WindowKey {
                        account_id: "claude:work-a",
                        window_kind: WindowKind::Rolling5h,
                        scope: "",
                    },
                    None,
                    10,
                )
                .await
                .expect("read the history")
                .iter()
                .any(|row| row.observation.values.observation_id.as_str() == stale_id)
        },
    )
    .await;
    let current_id = current.values.observation_id.as_str().to_string();
    for database in [&db_s, &db_a] {
        assert_eq!(
            stored_latest(database).await[&five_hour].1,
            current_id,
            "the current instance stays the latest"
        );
    }
}

/// With the server unreachable, the daemon lists its own rows and the rows it
/// last pulled, each with the device that observed it, and says the server
/// is unreachable since the outage.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_daemon_shows_local_and_last_pulled_state_offline() {
    let mut hub = Hub::start().await;
    let a = workstation("al16-f-", &hub, KEY_A, DEVICE_A, 0).await;
    let b = workstation("al16-g-", &hub, KEY_B, DEVICE_B, 0).await;
    let now = now_ms();
    record(
        &b,
        &reading(
            DEVICE_B,
            "claude:work-b",
            WindowKind::Rolling5h,
            61.0,
            now - MINUTE_MS,
            now + 3 * HOUR_MS,
            ResetBasis::Absolute,
            "offline-b",
        ),
        now,
    )
    .await;
    let db_a = a.database().await;
    let work_b = (
        "claude:work-b".to_string(),
        "rolling_5h".to_string(),
        String::new(),
    );
    wait_until(
        "daemon A pulled daemon B's window",
        &[&hub.node, &a, &b],
        || async { stored_latest(&db_a).await.get(&work_b).is_some_and(|row| row.0 == DEVICE_B) },
    )
    .await;

    hub.node.stop();
    let outage = now_ms();
    record(
        &a,
        &reading(
            DEVICE_A,
            "claude:work-a",
            WindowKind::Rolling5h,
            7.0,
            outage,
            outage + 4 * HOUR_MS,
            ResetBasis::Absolute,
            "offline-a",
        ),
        outage,
    )
    .await;
    wait_until(
        "daemon A reports the server unreachable since the outage",
        &[&a],
        || async {
            let list = a.list().await;
            let status = status_of(&list);
            status.state == "unreachable"
                && status.unreachable_since_ms.is_some_and(|since| since >= outage - 1_000)
        },
    )
    .await;
    let list = a.list().await;
    let windows = listed(&list);
    let work_a = (
        "claude:work-a".to_string(),
        "rolling_5h".to_string(),
        String::new(),
    );
    assert_eq!(windows[&work_a].0, DEVICE_A, "its own row");
    assert_eq!(
        windows[&work_b].0, DEVICE_B,
        "the pulled row keeps its device"
    );
    let status = status_of(&list);
    assert_eq!(status.server.as_deref(), Some("hub"));
    assert!(
        status.last_sync_at_ms.is_some_and(|at| at < outage + 1_000),
        "{status:?}"
    );
    // The CLI says so.
    let (table, note) = a.status(&[]).await;
    assert!(table.contains("claude:work-b"), "{table}");
    assert!(
        note.contains("Server hub unreachable since")
            && note.contains("showing this device's data"),
        "{note}"
    );
}

/// Milestone AL16 review: a daemon whose database was lost (or restored from
/// an older copy) numbers its observations from 1 again, under numbers the
/// server already holds with its earlier observations. The server answers
/// `409 local_seq_conflict` and the daemon renumbers above the server's
/// sequence, so its new observations still arrive, each once, and the old
/// ones stay. As first implemented every batch of the new database hit the
/// server's unique `(device, local_seq)` and failed, for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_daemon_that_lost_its_database_resumes_above_the_servers_sequence() {
    let hub = Hub::start().await;
    let mut a = workstation("al16-w-", &hub, KEY_A, DEVICE_A, 0).await;
    let start = now_ms() - 20 * MINUTE_MS;
    let observe = |index: i64, seed: &str| {
        reading(
            DEVICE_A,
            "claude:work-a",
            WindowKind::Rolling5h,
            (index as f64) * 5.0,
            start + index * MINUTE_MS,
            start + 4 * HOUR_MS,
            ResetBasis::Absolute,
            seed,
        )
    };
    let first_life = [observe(1, "life-1-a"), observe(2, "life-1-b")];
    for observation in &first_life {
        record(&a, observation, now_ms()).await;
    }
    let db_s = hub.node.database().await;
    let history = |database: Database| async move {
        AccountLimitStore::new(database.pool())
            .history(
                DEFAULT_TENANT_ID,
                WindowKey {
                    account_id: "claude:work-a",
                    window_kind: WindowKind::Rolling5h,
                    scope: "",
                },
                None,
                100,
            )
            .await
            .expect("read the history")
            .into_iter()
            .filter(|row| row.observation.values.device_id == DEVICE_A)
            .map(|row| {
                (
                    row.local_seq,
                    row.observation.values.observation_id.as_str().to_string(),
                )
            })
            .collect::<BTreeMap<i64, String>>()
    };
    wait_until(
        "the first database's observations reached the server",
        &[&hub.node, &a],
        || {
            let db = db_s.clone();
            async move { history(db).await.len() == 2 }
        },
    )
    .await;

    // The database is lost: a fresh one, numbering from 1 again.
    a.stop();
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(a.home().join(format!("daemon.sqlite{suffix}")));
    }
    drop(
        Database::open_sqlite_path(&a.home().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("create the new database"),
    );
    // Recorded before the daemon is back, so no round renumbers them before
    // the numbering is checked.
    let second_life = [observe(3, "life-2-a"), observe(4, "life-2-b")];
    for observation in &second_life {
        record(&a, observation, now_ms()).await;
    }
    let db_a = a.database().await;
    let own_numbers = history(db_a.clone()).await;
    assert_eq!(
        own_numbers.keys().copied().collect::<Vec<_>>(),
        vec![1, 2],
        "the new database numbers from 1 again"
    );
    a.spawn().await;

    wait_until(
        "the new database's observations reached the server",
        &[&hub.node, &a],
        || {
            let db = db_s.clone();
            async move { history(db).await.len() == 4 }
        },
    )
    .await;
    let server = history(db_s.clone()).await;
    let id =
        |observation: &WindowObservation| observation.values.observation_id.as_str().to_string();
    assert_eq!(
        server.get(&1),
        Some(&id(&first_life[0])),
        "the old ones stay"
    );
    assert_eq!(server.get(&2), Some(&id(&first_life[1])));
    let renumbered: Vec<(i64, String)> = server
        .iter()
        .filter(|(seq, _)| **seq > 2)
        .map(|(seq, id)| (*seq, id.clone()))
        .collect();
    assert_eq!(
        renumbered.iter().map(|(_, id)| id.clone()).collect::<Vec<_>>(),
        vec![id(&second_life[0]), id(&second_life[1])],
        "the new ones above the server's sequence, in order, once each"
    );
    // The daemon holds them under the numbers the server does.
    let own = history(db_a.clone()).await;
    assert_eq!(own.into_iter().collect::<Vec<_>>(), renumbered);
    // Its next observation is numbered after them, and arrives too.
    let third = observe(5, "life-2-c");
    record(&a, &third, now_ms()).await;
    wait_until(
        "the next observation reached the server",
        &[&hub.node, &a],
        || {
            let db = db_s.clone();
            async move { history(db).await.len() == 5 }
        },
    )
    .await;
    let server = history(db_s.clone()).await;
    let (last_seq, last_id) = server.iter().next_back().expect("a row");
    assert_eq!(*last_id, id(&third));
    assert!(*last_seq > renumbered.last().expect("renumbered").0);
    let list = a.list().await;
    assert_eq!(
        status_of(&list).state,
        "connected",
        "{:?}",
        list.sync_status
    );
}

/// Milestone AL16 review: a repeated reading that only refreshed the
/// daemon's latest row (deduplication keeps an unchanged reading out of
/// history for ten minutes) reaches the server too, so the server's row is
/// as new as the daemon's, and it adds no history row on either side. As
/// first implemented such a reading had no `local_seq` and was never pushed:
/// the server's row stayed as old as the last appended reading.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_refreshed_reading_reaches_the_server() {
    let hub = Hub::start().await;
    let a = workstation("al16-r-", &hub, KEY_A, DEVICE_A, 0).await;
    let now = now_ms();
    let reset = now + 3 * HOUR_MS;
    let first = reading(
        DEVICE_A,
        "claude:work-a",
        WindowKind::Rolling5h,
        42.0,
        now - 5 * MINUTE_MS,
        reset,
        ResetBasis::Absolute,
        "refresh-first",
    );
    record(&a, &first, now_ms()).await;
    let (db_a, db_s) = (a.database().await, hub.node.database().await);
    let five_hour = (
        "claude:work-a".to_string(),
        "rolling_5h".to_string(),
        String::new(),
    );
    let first_id = first.values.observation_id.as_str().to_string();
    wait_until(
        "the first reading reached the server",
        &[&hub.node, &a],
        || async {
            stored_latest(&db_s).await.get(&five_hour).is_some_and(|row| row.1 == first_id)
        },
    )
    .await;

    // The same reading two minutes later: deduplicated out of history, it
    // only refreshes the daemon's latest row.
    let repeated = reading(
        DEVICE_A,
        "claude:work-a",
        WindowKind::Rolling5h,
        42.0,
        now - 3 * MINUTE_MS,
        reset,
        ResetBasis::Absolute,
        "refresh-repeated",
    );
    record(&a, &repeated, now_ms()).await;
    let history_len = |database: Database| async move {
        AccountLimitStore::new(database.pool())
            .history(
                DEFAULT_TENANT_ID,
                WindowKey {
                    account_id: "claude:work-a",
                    window_kind: WindowKind::Rolling5h,
                    scope: "",
                },
                None,
                100,
            )
            .await
            .expect("read the history")
            .len()
    };
    let repeated_id = repeated.values.observation_id.as_str().to_string();
    assert_eq!(
        stored_latest(&db_a).await[&five_hour].1,
        repeated_id,
        "the repeated reading is the daemon's latest row"
    );
    assert_eq!(
        history_len(db_a.clone()).await,
        1,
        "and is not in its history"
    );

    wait_until(
        "the server's row is the repeated reading",
        &[&hub.node, &a],
        || async {
            stored_latest(&db_s)
                .await
                .get(&five_hour)
                .is_some_and(|row| row.1 == repeated_id)
        },
    )
    .await;
    assert_eq!(
        stored_latest(&db_s).await,
        stored_latest(&db_a).await,
        "the same latest windows"
    );
    assert_eq!(
        history_len(db_s.clone()).await,
        1,
        "no history row on the server either"
    );
    let (list_a, list_s) = (a.list().await, hub.list().await);
    assert_eq!(listed(&list_a), listed(&list_s));
}
