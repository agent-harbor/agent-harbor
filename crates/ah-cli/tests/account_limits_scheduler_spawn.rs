// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account limits refresh scheduler runs in a device daemon and never in
//! a server (`specs/Account-Limits-Dashboard.md` § Refresh scheduler;
//! milestone AL10 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! The real `ah` binary is started three times, each in a namespace of its
//! own (`common/private_daemon.rs`: `AH_HOME`, the pid file, the sockets, the
//! daemon database, `HOME` and the XDG directories, so nothing of the
//! developer's own daemon, registry or configuration is read or touched),
//! with the same user configuration (`refresh-enabled = true`, a one-minute
//! base interval) and the same invented registry (one Claude OAuth login):
//!
//! * as the device daemon: `ah server start --no-access-point-loop`, the
//!   target the auto-daemonization spawner runs;
//! * as a server: `ah server start`;
//! * as the fleet hub, a server that reuses daemon mode:
//!   `ah server start --no-access-point-loop` with a durable `--db-path` and
//!   fleet identity (`nix/nixos-modules/ah-fleet-hub.nix`).
//!
//! The daemon calls the usage fixture at least once; over the same window
//! (its time to the first call, plus ten seconds of margin, measured from
//! each server's readiness) neither server makes a call. The test lives in
//! `ah-cli` because the daemon runtime that spawns the scheduler is here,
//! out of reach of `ah-rest-server` tests.
//!
//! # Mocks
//!
//! `ah-cred-test-server` replaces `api.anthropic.com` (no real accounts in
//! CI, external determinism, blast radius on the operator's accounts); the
//! production collector is pointed at it through
//! `AH_ACCOUNT_LIMITS_TEST_ANTHROPIC_BASE_URL`, which only the `test-support`
//! build this test spawns reads, and only for a loopback URL. Everything else
//! is the real binary. The token is an invented marker.

#![cfg(unix)]

#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_cli::daemon::DaemonPidFile;
use ah_cred_test_server::{AppState, ServerConfig};
use ah_credentials::{Account, AgentSoftware, CredentialsConfig, types::AccountRegistry};
use private_daemon::PrivateDaemon;

/// The daemon's first start opens and migrates its database and binds its
/// sockets; under a loaded test host that has taken tens of seconds
/// (`daemon_rest.rs`).
const READY_TIMEOUT: Duration = Duration::from_secs(180);
/// The margin the server is watched beyond the daemon's time to its first
/// call.
const SERVER_MARGIN: Duration = Duration::from_secs(10);

/// The invented access token of the fixture registry.
const ACCESS_MARKER: &str = "sk-ant-oat01-AL10MARKER-spawn-access-6d2b";

/// The usage fixture, on loopback.
struct Provider {
    state: AppState,
    url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Provider {
    async fn start() -> Self {
        let state = AppState::new(ServerConfig::default());
        let (address, task) = ah_cred_test_server::serve(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            state.clone(),
        )
        .await
        .expect("serve the usage fixture");
        Self {
            state,
            url: format!("http://{address}"),
            task,
        }
    }

    fn calls(&self) -> u64 {
        self.state.usage_calls().get("anthropic").copied().unwrap_or(0)
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// One namespace: a registry, the user configuration and a running `ah`.
struct Namespace {
    daemon: PrivateDaemon,
    child: Option<Child>,
    _root: tempfile::TempDir,
}

impl Namespace {
    async fn new(prefix: &str) -> Self {
        // Short, under /tmp: the control socket path must fit `SUN_LEN`.
        let root = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in("/tmp")
            .expect("create the namespace directory");
        let home = root.path().to_path_buf();
        for dir in ["h", "xdg-config", "xdg-state", "xdg-data", "xdg-cache"] {
            std::fs::create_dir_all(home.join(dir)).expect("create a home directory");
        }
        // The user configuration (`$AH_HOME/config.toml`), as
        // `ah config --user` writes it: every value a string.
        std::fs::write(
            home.join("config.toml"),
            "[credentials.account-limits]\n\
             refresh-enabled = \"true\"\n\
             base-interval = \"1m\"\n\
             min-interval = \"1m\"\n",
        )
        .expect("write the user configuration");
        seed_registry(&home).await;
        Self {
            daemon: PrivateDaemon::new(&home),
            child: None,
            _root: root,
        }
    }

    fn home(&self) -> &Path {
        self.daemon.home()
    }

    /// `ah <args>` in this namespace, its collector pointed at `provider`.
    fn spawn(&mut self, args: &[&str], provider: &Provider, log_name: &str) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        self.daemon.configure(&mut command);
        let home = self.home().to_path_buf();
        let log = std::fs::File::create(home.join(log_name)).expect("create the process log");
        command
            .env("HOME", home.join("h"))
            .env("XDG_CONFIG_HOME", home.join("xdg-config"))
            .env("XDG_STATE_HOME", home.join("xdg-state"))
            .env("XDG_DATA_HOME", home.join("xdg-data"))
            .env("XDG_CACHE_HOME", home.join("xdg-cache"))
            .env("AH_ACCOUNT_LIMITS_TEST_ANTHROPIC_BASE_URL", &provider.url)
            .env("RUST_LOG", "info")
            .env_remove("AH_PLATFORM_BOT_TOKEN")
            .env_remove("AH_PLATFORM_BOT_TOKEN_FILE")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log);
        self.child = Some(command.spawn().expect("spawn ah"));
    }

    /// Wait until the process publishes its REST endpoint.
    async fn wait_ready(&self) -> Result<(), String> {
        let deadline = Instant::now() + READY_TIMEOUT;
        while Instant::now() < deadline {
            if let Ok(raw) = std::fs::read_to_string(self.daemon.pid_file()) {
                if let Ok(parsed) = serde_json::from_str::<DaemonPidFile>(&raw) {
                    if parsed.rest.is_some() {
                        return Ok(());
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err(format!("not ready; see {}", self.home().display()))
    }

    fn log(&self, log_name: &str) -> String {
        std::fs::read_to_string(self.home().join(log_name)).unwrap_or_default()
    }
}

impl Drop for Namespace {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.daemon.stop();
    }
}

async fn seed_registry(home: &Path) {
    let credentials = CredentialsConfig {
        ah_home_override: Some(home.to_path_buf()),
        ..CredentialsConfig::default()
    };
    let account = Account::new("work-a".to_string(), AgentSoftware::Claude);
    let mut registry = AccountRegistry::new();
    registry.add_account(account.clone());
    ah_credentials::storage::save_registry(&credentials, &registry)
        .await
        .expect("write the fixture registry");
    let expires_at = chrono::Utc::now().timestamp_millis() + 24 * 3_600_000;
    ah_credentials::storage::write_account_credentials(
        &credentials,
        &account,
        &serde_json::json!({ "claudeAiOauth": {
            "accessToken": ACCESS_MARKER,
            "refreshToken": "sk-ant-ort01-AL10MARKER-spawn-refresh-0e7a",
            "expiresAt": expires_at,
        }}),
        None,
        None,
    )
    .await
    .expect("write the fixture credential");
}

/// The daemon calls the fixture; `ah server start`, over the same window,
/// does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_server_start_spawns_no_account_limits_scheduler() {
    // The daemon half.
    let daemon_provider = Provider::start().await;
    let mut daemon = Namespace::new("al10-d-").await;
    let started = Instant::now();
    daemon.spawn(
        &["server", "start", "--no-access-point-loop"],
        &daemon_provider,
        "ah.log",
    );
    if let Err(error) = daemon.wait_ready().await {
        panic!(
            "the daemon did not start: {error}\n{}",
            daemon.log("ah.log")
        );
    }
    let ready = started.elapsed();
    let deadline = Instant::now() + READY_TIMEOUT;
    while daemon_provider.calls() == 0 {
        assert!(
            Instant::now() < deadline,
            "the daemon made no call to the usage fixture\n{}",
            daemon.log("ah.log")
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let to_first_call = started.elapsed().saturating_sub(ready);
    assert!(daemon_provider.calls() >= 1);
    let daemon_log = daemon.log("ah.log");
    assert!(
        !daemon_log.contains(ACCESS_MARKER),
        "the daemon log names no credential"
    );
    drop(daemon);

    // The server half, watched for the same window plus a margin.
    let server_provider = Provider::start().await;
    let mut server = Namespace::new("al10-s-").await;
    let acp_uds: PathBuf = server.home().join("acp.sock");
    let acp_uds = acp_uds.to_string_lossy().into_owned();
    server.spawn(
        &[
            "server",
            "start",
            "--rest-port",
            "0",
            "--fleet-listen",
            "127.0.0.1:0",
            "--acp-standard-agents=false",
            "--acp-agent-cmd",
            "/bin/echo",
            "--acp-uds",
            &acp_uds,
        ],
        &server_provider,
        "ah.log",
    );
    if let Err(error) = server.wait_ready().await {
        panic!(
            "the server did not start: {error}\n{}",
            server.log("ah.log")
        );
    }
    let watch = to_first_call + SERVER_MARGIN;
    assert_no_call_over(&server_provider, watch, "ah server start").await;
    drop(server);

    // The fleet hub (`nix/nixos-modules/ah-fleet-hub.nix`) reuses daemon
    // mode, `--no-access-point-loop`, with a durable fleet database and
    // identity: it is a server too, and runs no scheduler either.
    let hub_provider = Provider::start().await;
    let mut hub = Namespace::new("al10-h-").await;
    let state_path = |name: &str| hub.home().join(name).to_string_lossy().into_owned();
    let (db_path, ca_cert, ca_key, token_key) = (
        state_path("hub.sqlite"),
        state_path("hub-ca.pem"),
        state_path("hub-ca.key"),
        state_path("hub-token.key"),
    );
    hub.spawn(
        &[
            "server",
            "start",
            "--no-access-point-loop",
            "--rest-port",
            "0",
            "--fleet-listen",
            "127.0.0.1:0",
            "--db-path",
            &db_path,
            "--server-ca-cert",
            &ca_cert,
            "--server-ca-key",
            &ca_key,
            "--server-token-key",
            &token_key,
        ],
        &hub_provider,
        "ah.log",
    );
    if let Err(error) = hub.wait_ready().await {
        panic!(
            "the fleet hub did not start: {error}\n{}",
            hub.log("ah.log")
        );
    }
    assert_no_call_over(&hub_provider, watch, "the fleet hub").await;
}

/// Assert that `provider` receives no call for `watch`: the process under
/// test (`what`) runs no refresh scheduler.
async fn assert_no_call_over(provider: &Provider, watch: Duration, what: &str) {
    let watch_until = Instant::now() + watch;
    while Instant::now() < watch_until {
        assert_eq!(
            provider.calls(),
            0,
            "{what} called the usage fixture: it ran a refresh scheduler"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(provider.calls(), 0, "{what}: no call over {watch:?}");
}
