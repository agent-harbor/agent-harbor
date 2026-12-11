// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A hub and workstation daemons of the account limits dashboard, each a real
//! `ah` process in a namespace of its own (`specs/Account-Limits-Dashboard.md`
//! § Multi-device synchronization and § Hub as the source of truth; milestones
//! AL16 and AL39 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! * **the hub**: `ah server start` on a port chosen up front (so a restart
//!   keeps its URL), authenticating clients with named per-client API keys
//!   (`AH_API_KEYS_DIR`, one key per workstation);
//! * **the workstation daemons**: `ah server start --no-access-point-loop`,
//!   the device daemon the auto-daemonization spawner runs, whose user
//!   configuration catalogs the hub (`[servers.hub]`, with the workstation's
//!   own API key) and names it as `credentials.account-limits.sync-server`.
//!   Each has its own device id (`AH_ACCOUNT_LIMITS_TEST_DEVICE_ID`): two
//!   daemons on one host would otherwise derive the same one.
//!
//! Every process's `AH_HOME`, pid file, sockets, database, `HOME` and XDG
//! directories are its own (`private_daemon.rs`), so nothing of the
//! developer's own daemon, registry or configuration is read or touched.
//! Every account, device id and key a caller passes is an invented fixture;
//! the registries' accounts hold no credential unless a test writes one.
//!
//! **No request reaches a provider**, whichever `ah` binary runs. Every
//! process runs with `AH_ACCOUNT_LIMITS_TEST_LOOPBACK_ONLY=1`
//! ([`crate::private_daemon::PrivateDaemon::configure`]), which confines its
//! collectors to loopback in any build, and [`Node::spawn`] fails unless a
//! device daemon (the only kind that collects) logs that it honours it. Every collector's base-URL override names
//! the node's [`ProviderSink`], a loopback listener that records each request
//! line and answers nothing, so a test can see where a stale account's
//! refresh went (a `test-support` build honours the overrides; a build
//! without it calls the discard port).
//!
//! Including test files declare `mod private_daemon` (`common/private_daemon.rs`)
//! beside this module. Another package's test may include both by `#[path]`
//! (`crates/ah-tui/tests/account_limits_page_hub.rs`, milestone AL43): the
//! harness names `ah` through [`crate::private_daemon::ah_binary`] and the pid
//! file through `ah-server`, never through `ah-cli` itself.

#![allow(dead_code)] // each including test uses the part it needs

use std::collections::BTreeMap;
use std::io::Read as _;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_account_limits::{
    LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
    WindowStatus, WindowValues,
};
use ah_credentials::{Account, AgentSoftware, CredentialsConfig, types::AccountRegistry};
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database, PoolConfig};
use ah_rest_api_contract::AccountLimitsList;

use crate::private_daemon::PrivateDaemon;

/// A process's first start opens and migrates its database and binds its
/// sockets; under a loaded test host that has taken tens of seconds.
pub const READY_TIMEOUT: Duration = Duration::from_secs(180);
/// How long the processes may take to agree: a round every five seconds, and
/// a backoff of up to thirty after an outage.
pub const CONVERGE_TIMEOUT: Duration = Duration::from_secs(120);
/// How long one `ah credentials status` may take.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(150);

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// ---------------------------------------------------------------------------
// Processes
// ---------------------------------------------------------------------------

/// A loopback stand-in for every provider origin: it accepts connections,
/// records each request's method and path (never its headers, which carry
/// the credential), and closes the connection without an answer, so a
/// collector call fails as a transport error, as it would against the
/// discard port.
pub struct ProviderSink {
    address: SocketAddr,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
}

impl ProviderSink {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the provider sink");
        let address = listener.local_addr().expect("the provider sink's address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (recorded, stopping) = (requests.clone(), stop.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stopping.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = stream else { continue };
                if let Some(line) = request_line(&mut stream) {
                    recorded.lock().expect("the sink's record").push(line);
                }
            }
        });
        Self {
            address,
            requests,
            stop,
        }
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// Each request received so far, as `METHOD /path`.
    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().expect("the sink's record").clone()
    }
}

impl Drop for ProviderSink {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop so it sees the flag.
        let _ = TcpStream::connect(self.address);
    }
}

/// The method and path of the request on `stream`, read within a bound.
fn request_line(stream: &mut TcpStream) -> Option<String> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut head = Vec::new();
    let mut chunk = [0u8; 1024];
    while !head.windows(2).any(|pair| pair == b"\r\n") && head.len() < 16 * 1024 {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            break;
        }
        head.extend_from_slice(&chunk[..read]);
    }
    let text = String::from_utf8_lossy(&head);
    let line = text.lines().next()?;
    let mut parts = line.split(' ');
    let method = parts.next()?;
    let target = parts.next()?;
    // The path alone: a query string could carry an identifier.
    let path = target.split('?').next().unwrap_or(target);
    Some(format!("{method} {path}"))
}

/// One `ah` process in a namespace of its own.
pub struct Node {
    pub daemon: PrivateDaemon,
    /// Where every collector of this process calls.
    pub sink: ProviderSink,
    child: Option<Child>,
    args: Vec<String>,
    env: Vec<(String, String)>,
    starts: usize,
    _root: tempfile::TempDir,
}

impl Node {
    /// A namespace whose user configuration is `user_config` and whose
    /// credential registry holds `accounts` (none with a credential unless the
    /// test writes one).
    pub async fn new(prefix: &str, user_config: &str, accounts: Vec<Account>) -> Self {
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
        seed_registry(&home, accounts).await;
        // Create and migrate the database before the process starts, so the
        // test's connection and the process agree on its schema.
        drop(
            Database::open_sqlite_path(&home.join("daemon.sqlite"), &PoolConfig::default())
                .await
                .expect("create the database"),
        );
        Self {
            daemon: PrivateDaemon::new(&home),
            sink: ProviderSink::start(),
            child: None,
            args: Vec::new(),
            env: Vec::new(),
            starts: 0,
            _root: root,
        }
    }

    pub fn home(&self) -> &Path {
        self.daemon.home()
    }

    pub fn base_command(&self) -> Command {
        let mut command = Command::new(crate::private_daemon::ah_binary());
        self.daemon.configure(&mut command);
        let home = self.home();
        let sink = self.sink.url();
        for variable in ah_account_limits::api_collectors::BASE_URL_OVERRIDE_ENVS {
            command.env(variable, &sink);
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
            .env_remove(ah_account_limits::sync_test_support::ROUND_PERIOD_OVERRIDE_ENV)
            .env_remove(ah_account_limits::sync_test_support::HUB_IGNORES_BATCH_MEMBERS_ENV)
            .env_remove("AH_PLATFORM_BOT_TOKEN")
            .env_remove("AH_PLATFORM_BOT_TOKEN_FILE");
        for (key, value) in &self.env {
            command.env(key, value);
        }
        command
    }

    /// Start `ah <args>` (again, after [`Node::stop`]) and wait for its REST
    /// endpoint.
    pub async fn start(&mut self, args: &[&str], env: &[(&str, &str)]) {
        self.args = args.iter().map(|arg| arg.to_string()).collect();
        self.env = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        self.spawn().await;
    }

    pub async fn spawn(&mut self) {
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
                // The pid file `ah-server` writes (`ah_cli::daemon` re-exports
                // it), named by its own crate so that another package's test
                // can include this file.
                if let Ok(parsed) = serde_json::from_str::<ah_server::pidfile::DaemonPidFile>(&raw)
                {
                    if parsed.rest.is_some() {
                        break;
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
        // Only a device daemon runs the refresh scheduler (the hub, `ah
        // server start`, never collects: `ah_cli::daemon::runtime`).
        if self.args.iter().any(|arg| arg == "--no-access-point-loop") {
            self.assert_confined(deadline).await;
        }
    }

    /// Fail unless the device daemon logged that it confines its collectors
    /// to loopback (`ah_account_limits::api_collectors::LOOPBACK_ONLY_LOG`):
    /// an `ah` that ignores `AH_ACCOUNT_LIMITS_TEST_LOOPBACK_ONLY` (one built
    /// before the variable existed) must not go on to run a test.
    async fn assert_confined(&self, deadline: Instant) {
        let marker = ah_account_limits::api_collectors::LOOPBACK_ONLY_LOG;
        while !std::fs::read_to_string(self.daemon.log_file())
            .unwrap_or_default()
            .contains(marker)
        {
            assert!(
                Instant::now() < deadline,
                "{:?} did not confine its collectors to loopback\n{}",
                self.args,
                self.logs()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Kill the process outright (an outage, not a shutdown).
    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.daemon.stop();
    }

    /// What the process logged: the stderr of each start, then the daemon's
    /// log file. [`PrivateDaemon::configure`] points `AH_LOG_FILE` at
    /// `$AH_HOME/daemon.log`, so the tracing output (every start's, appended)
    /// is there and stderr holds only what is written before logging is set
    /// up; a secret scan or a failure message that read stderr alone would
    /// see almost nothing.
    pub fn logs(&self) -> String {
        let mut logs = (1..=self.starts)
            .map(|start| {
                std::fs::read_to_string(self.home().join(format!("ah-{start}.log")))
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join("\n--- restart ---\n");
        logs.push_str("\n--- daemon log ---\n");
        logs.push_str(&std::fs::read_to_string(self.daemon.log_file()).unwrap_or_default());
        logs
    }

    pub async fn database(&self) -> Database {
        Database::open_sqlite_path(&self.home().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("open the database")
    }

    /// `ah credentials status <args>` in this namespace.
    pub async fn status(&self, args: &[&str]) -> (String, String) {
        let mut all = vec!["credentials", "status"];
        all.extend_from_slice(args);
        let ran = self.run(&all).await;
        assert!(
            ran.code == Some(0),
            "ah credentials status {args:?} failed ({:?})\n{}\n{}\n{}",
            ran.code,
            ran.stdout,
            ran.stderr,
            self.logs()
        );
        (ran.stdout, ran.stderr)
    }

    /// `ah <args>` in this namespace, to completion: its exit status and
    /// output, whatever the status.
    pub async fn run(&self, args: &[&str]) -> Ran {
        let mut command = self.base_command();
        command
            .env_remove("RUST_LOG")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut command = tokio::process::Command::from(command);
        command.kill_on_drop(true);
        let output = tokio::time::timeout(COMMAND_TIMEOUT, command.output())
            .await
            .unwrap_or_else(|_| panic!("`ah {args:?}` finished"))
            .expect("run ah");
        Ran {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    /// The daemon's own list (its local copy: its store, with its sync
    /// status), as `ah credentials status --local --json` prints it. From
    /// milestone AL42 a plain `ah credentials status` reads the hub.
    pub async fn list(&self) -> AccountLimitsList {
        let (stdout, _) = self.status(&["--local", "--json"]).await;
        serde_json::from_str(&stdout).expect("the JSON list")
    }
}

/// A finished `ah` command.
#[derive(Debug, Clone)]
pub struct Ran {
    /// The exit status; `None` when a signal ended it.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The credentials configuration of the namespace `home`.
pub fn credentials_of(home: &Path) -> CredentialsConfig {
    CredentialsConfig {
        ah_home_override: Some(home.to_path_buf()),
        ..CredentialsConfig::default()
    }
}

/// Invented Claude accounts named `names`, without credentials.
pub fn claude_accounts(names: &[&str]) -> Vec<Account> {
    names
        .iter()
        .map(|name| Account::new(name.to_string(), AgentSoftware::Claude))
        .collect()
}

/// Write the registry of the namespace `home`: `accounts`.
pub async fn seed_registry(home: &Path, accounts: Vec<Account>) {
    let credentials = credentials_of(home);
    let mut registry = AccountRegistry::new();
    for account in accounts {
        registry.add_account(account);
    }
    ah_credentials::storage::save_registry(&credentials, &registry)
        .await
        .expect("write the fixture registry");
}

/// A free loopback port, so the hub keeps its URL across a restart.
pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind a free port")
        .local_addr()
        .expect("its address")
        .port()
}

/// The hub, its port and its key directory.
pub struct Hub {
    pub node: Node,
    pub port: u16,
    keys: PathBuf,
    env: Vec<(String, String)>,
}

impl Hub {
    /// A hub that knows the named keys `keys` (`(client name, key)`), whose
    /// own registry holds `accounts`, started with the extra environment
    /// `env`.
    pub async fn start(
        keys: &[(&str, &str)],
        accounts: Vec<Account>,
        env: &[(&str, &str)],
    ) -> Self {
        let node = Node::new("al-hub-", "", accounts).await;
        // The server refuses a key directory or key file that is not its
        // user's alone (Self-Hosted-Fleet.md §3.3): 0700 and 0600, set
        // explicitly since the umask decides the defaults.
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
        let dir = node.home().join("api-keys");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .expect("create the key directory");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .expect("make the key directory private");
        for (client, key) in keys {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(dir.join(client))
                .expect("create a key file");
            std::io::Write::write_all(&mut file, key.as_bytes()).expect("write a key");
        }
        let port = free_port();
        let mut hub = Self {
            node,
            port,
            keys: dir,
            env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        };
        hub.spawn().await;
        hub
    }

    /// Start the hub process (again, after its node was stopped), on the
    /// same port and database.
    pub async fn spawn(&mut self) {
        let acp = self.node.home().join("acp.sock").display().to_string();
        let port = self.port.to_string();
        let keys = self.keys.display().to_string();
        let mut env: Vec<(&str, &str)> = vec![("AH_API_KEYS_DIR", &keys), ("AH_REST_PORT", &port)];
        env.extend(self.env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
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
                &env,
            )
            .await;
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// `GET /api/v1/account-limits` with `key`, as its body.
    pub async fn list_body(&self, key: &str) -> String {
        let response = reqwest::Client::new()
            .get(format!("{}/api/v1/account-limits", self.url()))
            .header("Authorization", format!("ApiKey {key}"))
            .send()
            .await
            .expect("reach the hub");
        assert!(
            response.status().is_success(),
            "the hub's list: {}",
            response.status()
        );
        response.text().await.expect("the hub's list")
    }

    /// `GET /api/v1/account-limits` with `key`.
    pub async fn list(&self, key: &str) -> AccountLimitsList {
        serde_json::from_str(&self.list_body(key).await).expect("the hub's list")
    }
}

/// The user configuration of a workstation that catalogs `hub_url` as `hub`
/// with `key` and synchronizes with it.
pub fn workstation_config(hub_url: &str, key: &str) -> String {
    format!(
        "[servers.hub]\nurl = \"{hub_url}\"\nauth_mode = \"api_key\"\napi_key = \"{key}\"\n\n\
         [credentials.account-limits]\nsync-server = \"hub\"\n"
    )
}

/// A workstation daemon synchronizing with the hub at `hub_url` under `key`,
/// as `device`, with its clock `offset` ms off, its registry holding
/// `accounts`, started with the extra environment `env`.
pub async fn start_workstation(
    prefix: &str,
    hub_url: &str,
    key: &str,
    device: &str,
    offset: i64,
    accounts: Vec<Account>,
    env: &[(&str, &str)],
) -> Node {
    let mut node = Node::new(prefix, &workstation_config(hub_url, key), accounts).await;
    start_as_workstation(&mut node, device, offset, env).await;
    node
}

/// Start the namespace `node` (made with [`workstation_config`]) as a
/// workstation daemon: as `device`, with its clock `offset` ms off and the
/// extra environment `env`. For a test that writes into the namespace (a
/// credential, a factor) before the daemon first reads it.
pub async fn start_as_workstation(
    node: &mut Node,
    device: &str,
    offset: i64,
    env: &[(&str, &str)],
) {
    let offset = offset.to_string();
    let mut all: Vec<(&str, &str)> = vec![
        (
            ah_account_limits::sync_test_support::DEVICE_ID_OVERRIDE_ENV,
            device,
        ),
        (
            ah_account_limits::sync_test_support::CLOCK_OFFSET_ENV,
            &offset,
        ),
    ];
    all.extend_from_slice(env);
    node.start(&["server", "start", "--no-access-point-loop"], &all).await;
}

// ---------------------------------------------------------------------------
// Observations
// ---------------------------------------------------------------------------

/// One reading, as a proxy on `device` records it.
#[allow(clippy::too_many_arguments)]
pub fn reading(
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
pub async fn record(node: &Node, observation: &WindowObservation, now_ms: i64) {
    let database = node.database().await;
    AccountLimitStore::new(database.pool())
        .record_observation(DEFAULT_TENANT_ID, observation, None, now_ms)
        .await
        .expect("record an observation");
}

/// Wait until `check` holds, or fail with `what` and the logs.
pub async fn wait_until<F, Fut>(what: &str, logs: &[&Node], check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    wait_until_within(what, CONVERGE_TIMEOUT, logs, check).await;
}

/// [`wait_until`] with a deadline of `within`.
pub async fn wait_until_within<F, Fut>(what: &str, within: Duration, logs: &[&Node], mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + within;
    while !check().await {
        if Instant::now() >= deadline {
            let logs: Vec<String> = logs.iter().map(|node| node.logs()).collect();
            panic!(
                "timed out waiting until {what}\n{}",
                logs.join("\n=== next ===\n")
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Per listed window: its device, observation time, reset and used share.
pub type Listed = BTreeMap<(String, String, String), (String, i64, Option<i64>, String)>;

/// The listed windows of a REST list, by account, window kind and scope.
pub fn listed(list: &AccountLimitsList) -> Listed {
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

// ---------------------------------------------------------------------------
// A daemon's REST API, as the Electron app reads it (milestone AL40)
// ---------------------------------------------------------------------------

/// A daemon's `/api/v1/account-limits*` routes, read with the GUI token
/// `ah webui --gui-token` mints over the daemon's control socket, as the
/// Electron app reads them.
pub struct DaemonApi {
    pub base: String,
    token: String,
    http: reqwest::Client,
}

impl Node {
    /// This daemon's REST API with a fresh GUI token.
    pub async fn daemon_api(&self) -> DaemonApi {
        let mut command = self.base_command();
        command
            .env_remove("RUST_LOG")
            .args(["webui", "--gui-token"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut command = tokio::process::Command::from(command);
        command.kill_on_drop(true);
        let output = tokio::time::timeout(COMMAND_TIMEOUT, command.output())
            .await
            .expect("`ah webui --gui-token` finished")
            .expect("run ah webui --gui-token");
        assert!(
            output.status.success(),
            "ah webui --gui-token failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let printed: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("the GUI token is one JSON line");
        DaemonApi {
            base: printed["url"].as_str().expect("url").trim_end_matches('/').to_string(),
            token: printed["token"].as_str().expect("token").to_string(),
            http: reqwest::Client::new(),
        }
    }
}

impl DaemonApi {
    /// The GUI token, for scanning output for it.
    pub fn token(&self) -> &str {
        &self.token
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}/api/v1/account-limits{path}", self.base))
            .header(
                reqwest::header::AUTHORIZATION,
                format!("AhUiToken {}", self.token),
            )
    }

    /// `GET /api/v1/account-limits{path}`: its status and body.
    pub async fn get(&self, path: &str) -> (reqwest::StatusCode, String) {
        let response =
            self.request(reqwest::Method::GET, path).send().await.expect("reach the daemon");
        let status = response.status();
        (status, response.text().await.expect("the daemon's answer"))
    }

    /// `GET /api/v1/account-limits`.
    pub async fn list(&self) -> AccountLimitsList {
        let (status, body) = self.get("").await;
        assert!(status.is_success(), "the daemon's list: {status} {body}");
        serde_json::from_str(&body).expect("the daemon's list")
    }

    /// `POST /api/v1/account-limits{path}`: its status and body.
    pub async fn post(&self, path: &str) -> (reqwest::StatusCode, String) {
        let response = self
            .request(reqwest::Method::POST, path)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .expect("reach the daemon");
        let status = response.status();
        (status, response.text().await.expect("the daemon's answer"))
    }

    /// `GET /api/v1/account-limits/events`, read frame by frame.
    pub async fn events(&self) -> EventReader {
        let response = self
            .request(reqwest::Method::GET, "/events")
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .send()
            .await
            .expect("open the daemon's stream");
        assert!(
            response.status().is_success(),
            "the stream: {}",
            response.status()
        );
        EventReader {
            body: Box::pin(response.bytes_stream()),
            buffer: String::new(),
            seen: Vec::new(),
        }
    }
}

/// An SSE stream read as `(event, data)` frames; keep-alive comments are
/// skipped. Every frame read is kept (`seen`) for a scan.
pub struct EventReader {
    body: std::pin::Pin<Box<dyn futures::Stream<Item = reqwest::Result<bytes::Bytes>> + Send>>,
    buffer: String,
    pub seen: Vec<(String, String)>,
}

impl EventReader {
    /// The next frame within `within`, or `None` when none came.
    pub async fn next(&mut self, within: Duration) -> Option<(String, String)> {
        use futures::StreamExt as _;
        let deadline = tokio::time::Instant::now() + within;
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let block: String = self.buffer.drain(..end + 2).collect();
                let mut event = String::from("message");
                let mut data = Vec::new();
                for line in block.lines() {
                    if let Some(name) = line.strip_prefix("event:") {
                        event = name.trim().to_string();
                    } else if let Some(value) = line.strip_prefix("data:") {
                        data.push(value.strip_prefix(' ').unwrap_or(value).to_string());
                    }
                }
                if data.is_empty() {
                    continue;
                }
                let frame = (event, data.join("\n"));
                self.seen.push(frame.clone());
                return Some(frame);
            }
            let chunk = tokio::time::timeout_at(deadline, self.body.next()).await.ok()??;
            let chunk = chunk.ok()?;
            self.buffer.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n", "\n"));
        }
    }

    /// Read frames until one named `event` satisfies `pick`, within
    /// `within`; the frames read meanwhile are returned too.
    pub async fn until(
        &mut self,
        within: Duration,
        mut pick: impl FnMut(&str, &serde_json::Value) -> bool,
    ) -> Option<(Vec<(String, String)>, serde_json::Value)> {
        let deadline = tokio::time::Instant::now() + within;
        let mut read = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let (event, data) = self.next(left).await?;
            let value: serde_json::Value = serde_json::from_str(&data).unwrap_or_default();
            read.push((event.clone(), data));
            if pick(&event, &value) {
                return Some((read, value));
            }
        }
    }
}
