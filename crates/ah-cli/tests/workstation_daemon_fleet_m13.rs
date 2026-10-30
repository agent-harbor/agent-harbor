// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! Self-Hosted-Fleet M13: a workstation daemon federated with an OSS hub
//! (`specs/Self-Hosted-Fleet.md` §3.8, `specs/Remote-Mode.md` §3).
//!
//! * `test_workstation_daemon_syncs_oss_fleet_sessions` — a real
//!   `ah daemon serve` (in this process) whose catalog names the hub, with the
//!   hub's API key in an `api_key_file`, follows the hub's lifecycle feed. A
//!   session placed on an enrolled executor appears in the daemon's index of
//!   remote sessions with its origin — the catalog name of the hub and the
//!   executor it runs on — and the index tracks its status from running to
//!   completed, as the hub records it. The hub is a real `ah server start`
//!   process and the executor a real `ah server enrollment-agent` process
//!   enrolled through `ah enroll install` (`common/oss_hub_harness.rs`).
//! * `test_session_attach_brokered_through_local_daemon` — `ah session attach
//!   <ID>` with no `--server`, for a session on an enrolled executor of the
//!   hub, is attached by the local daemon: the session's terminal repaints,
//!   a line typed into the attach reaches the session's PTY and is answered
//!   by the session's own program, and the detach key detaches while the
//!   session keeps running. `ah session stop <ID>`, again with no
//!   `--server`, is routed by the daemon to the hub, whose task controller
//!   is asked to stop exactly that session.
//!
//! What the tests assert on is what arrived at the hub, and over which
//! connection: between the daemon and the hub sits the recording proxy
//! (`crates/ah-server/tests/common/recording_proxy.rs`), which numbers the TCP
//! connections it accepts and records each request with its connection and
//! the scheme of the credential it presented (never the credential). The CLI
//! is given no catalog and no server address; only the daemon knows the hub.
//!
//! The attach test's hub runs in this process (a real single-user
//! `ah-rest-server` with an API key) and its session is a real recorded PTY
//! behind a real QUIC executor connection (`common/attach_quic_harness.rs`):
//! the enrollment daemon's fleet connection does not serve the
//! `AttachSessionTerminal` stream yet (Self-Hosted-Fleet M14), so no attach
//! can reach a session placed through `ah server enrollment-agent`. The M5 and
//! M6 attach suites use the same path.
//!
//! Each test writes its own log under `target/test-logs/ah-cli/<suite>/` and
//! names it (with its size) in every failure message.

#[path = "common/attach_quic_harness.rs"]
mod attach_quic_harness;
#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;
#[path = "../../ah-server/tests/common/recording_proxy.rs"]
mod recording_proxy;

use std::ffi::OsString;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_cli::daemon::{DaemonPidFile, ServeArgs};
use ah_rest_api_contract::{SESSION_LIFECYCLE_EVENTS_PATH, SessionStatus};
use ah_server::server_pool::ConnectionState;
use ah_server::session_index::RemoteSessionEntry;
use ah_server::upstream::RemoteSessionsSnapshot;
use anyhow::{Context, Result, bail, ensure};
use oss_hub_harness::{ChildGuard, ExecutorHost, Hub, TestLog, ah_bin, server_db};
use recording_proxy::{RecordingController, RecordingProxy};

const SUITE: &str = "workstation-daemon-fleet-m13";

/// The catalog name the daemon knows the hub by.
const SERVER_NAME: &str = "hub";

/// The agent the placed session runs; the executor's stand-in is named so.
const AGENT: &str = "claude";

/// Cold daemon start runs the database migrations; see `daemon_metrics.rs`.
const DAEMON_READY_TIMEOUT: Duration = Duration::from_secs(180);

/// A placed session reaching its executor, or a change reaching the index,
/// on a loaded host.
const SESSION_TIMEOUT: Duration = Duration::from_secs(240);

/// How long an attach may take to paint, or a typed line to come back.
const PAINT_TIMEOUT: Duration = Duration::from_secs(90);

// =============================================================================
// The workstation: a real `ah daemon serve`, in this process
// =============================================================================

/// Sets an environment variable of this process for the guard's lifetime.
///
/// The daemon runs in this process and reads its locations from the
/// environment, exactly as `ah daemon serve` does; the tests are serial.
struct EnvVarGuard {
    key: &'static str,
    previous: Option<OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &Path) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match self.previous.as_ref() {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

/// A workstation prepared but not started: its environment, and its catalog
/// naming the hub (through `proxy_url`) with the key in an `api_key_file`.
struct PreparedWorkstation {
    root: PathBuf,
    /// The daemon's credentials directory (its `ah login` session store).
    credentials_dir: PathBuf,
    env: Vec<EnvVarGuard>,
}

impl PreparedWorkstation {
    fn new(root: &Path, proxy_url: &str, api_key: &str, log: &mut TestLog) -> Result<Self> {
        let root = root.join("workstation");
        let ah_home = root.join("ah-home");
        std::fs::create_dir_all(&ah_home)?;
        // The key lives in a file the catalog names; it is read into the
        // daemon's resolver and never appears on a command line or in a log.
        let key_file = root.join("hub.apikey");
        std::fs::write(&key_file, format!("{api_key}\n")).context("write the API key file")?;
        let catalog = root.join("servers.toml");
        std::fs::write(
            &catalog,
            format!(
                "[servers.{SERVER_NAME}]\nurl = \"{proxy_url}\"\nauth_mode = \"api_key\"\n\
                 api_key_file = \"{}\"\nenabled = true\n",
                key_file.display()
            ),
        )?;
        log.record(format!(
            "workstation catalog: {SERVER_NAME} -> {proxy_url} (api_key_file)"
        ));
        std::fs::create_dir_all(root.join("runtime"))?;
        std::fs::create_dir_all(root.join("xdg-config"))?;
        let env = vec![
            EnvVarGuard::set("AH_HOME", &ah_home),
            EnvVarGuard::set("AH_SERVERS_CONFIG", &catalog),
            EnvVarGuard::set("AH_DAEMON_DB_PATH", &root.join("daemon.db")),
            EnvVarGuard::set("XDG_RUNTIME_DIR", &root.join("runtime")),
            // Hermetic: the daemon's user configuration and credentials
            // (its `ah login` session store) live under the test's root.
            EnvVarGuard::set("XDG_CONFIG_HOME", &root.join("xdg-config")),
        ];
        let credentials_dir = ah_cli::server_access::ServerAccessContext::discover()
            .credentials_dir
            .context("the daemon's credentials directory")?;
        ensure!(
            credentials_dir.starts_with(&root),
            "the daemon's credentials stay under the test root: {}",
            credentials_dir.display()
        );
        Ok(Self {
            root,
            credentials_dir,
            env,
        })
    }

    /// Start the daemon and wait until it follows the hub.
    async fn start(self, log: &mut TestLog) -> Result<Workstation> {
        let root = self.root;
        let pid_file = root.join("daemon.pid");
        let control_sock = root.join("daemon.sock");
        let args = ServeArgs {
            idle_timeout: 600,
            daemon_child: false,
            pid_file: Some(pid_file.clone()),
            control_sock: Some(control_sock.clone()),
            rest_host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            rest_port: Some(0),
            no_rest: false,
            webui_pid_file: None,
            acp_sock: None,
            no_acp: true,
            task_manager_sock: Some(root.join("tm.sock")),
            no_recording: false,
            recordings_dir: Some(root.join("recordings")),
            remote_server: None,
            target_tokens_per_sec: None,
            upgrade_from: None,
        };
        let daemon = tokio::spawn(args.run());
        let workstation = Workstation {
            root,
            pid_file,
            control_sock,
            daemon,
            _env: self.env,
        };
        workstation.wait_ready(log).await?;
        Ok(workstation)
    }
}

/// The workstation's resident daemon (see [`PreparedWorkstation`]).
struct Workstation {
    root: PathBuf,
    pid_file: PathBuf,
    control_sock: PathBuf,
    daemon: tokio::task::JoinHandle<anyhow::Result<()>>,
    _env: Vec<EnvVarGuard>,
}

impl Workstation {
    async fn start(root: &Path, proxy_url: &str, api_key: &str, log: &mut TestLog) -> Result<Self> {
        PreparedWorkstation::new(root, proxy_url, api_key, log)?.start(log).await
    }

    /// Wait for the PID file, then for the hub to be online with its
    /// lifecycle feed open.
    async fn wait_ready(&self, log: &mut TestLog) -> Result<()> {
        let deadline = Instant::now() + DAEMON_READY_TIMEOUT;
        loop {
            let published = std::fs::read_to_string(&self.pid_file)
                .ok()
                .and_then(|raw| serde_json::from_str::<DaemonPidFile>(&raw).ok())
                .is_some_and(|pid| pid.rest.is_some());
            if published && self.hub_state().await == Some(ConnectionState::Online) {
                if let Some(snapshot) = self.remote_sessions().await {
                    if snapshot.servers.iter().any(|s| s.server == SERVER_NAME && s.live) {
                        log.record(format!("workstation ready: {:?}", snapshot.servers));
                        return Ok(());
                    }
                }
            }
            ensure!(
                !self.daemon.is_finished(),
                "the workstation daemon exited early; {}",
                log.context()
            );
            ensure!(
                Instant::now() < deadline,
                "the workstation daemon never followed the hub's lifecycle feed; {}",
                log.context()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn control_stream(&self) -> Option<ah_ipc::BoxedIpcStream> {
        let stream = ah_ipc::connect(&self.control_sock).await.ok()?;
        Some(Box::new(stream))
    }

    async fn remote_sessions(&self) -> Option<RemoteSessionsSnapshot> {
        let mut stream = self.control_stream().await?;
        ah_server::rpc::client::remote_sessions_on_stream(&mut stream).await.ok()
    }

    async fn hub_state(&self) -> Option<ConnectionState> {
        let mut stream = self.control_stream().await?;
        let rows = ah_server::rpc::client::server_connections_on_stream(&mut stream).await.ok()?;
        rows.into_iter().find(|row| row.name == SERVER_NAME).map(|row| row.state)
    }

    /// The index entry for `session_id`, if listed.
    async fn entry(&self, session_id: &str) -> Option<RemoteSessionEntry> {
        self.remote_sessions()
            .await?
            .sessions
            .into_iter()
            .find(|entry| entry.session_id == session_id)
    }

    /// The real `ah` against this daemon, in a HOME of its own with no
    /// catalog, no configured server and no credential: the CLI is never
    /// told where the hub is.
    fn ah(&self, log: &mut TestLog, label: &str) -> Command {
        let home = self.root.join("cli-home");
        let _ = std::fs::create_dir_all(home.join(".config"));
        let mut command = Command::new(ah_bin());
        command
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_RUNTIME_DIR", self.root.join("runtime"))
            .env("AH_HOME", self.root.join("ah-home"))
            .env("AH_DAEMON_PID_FILE", &self.pid_file)
            .env("AH_LOG_FILE", log.process_log(label))
            .env("RUST_LOG", "info")
            .env_remove("AH_SERVERS_CONFIG")
            .env_remove("AH_DAEMON_CONTROL_SOCK")
            .env_remove("AH_API_KEY")
            .env_remove("AH_API_KEY_FILE")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("AH_API_BASE_URL");
        command
    }

    async fn stop(self) {
        self.daemon.abort();
        let _ = self.daemon.await;
    }
}

/// The connection that carries the daemon's lifecycle feed: its pooled one.
fn pooled_connection(proxy: &RecordingProxy, log: &TestLog) -> Result<usize> {
    proxy.connection_of(SESSION_LIFECYCLE_EVENTS_PATH).with_context(|| {
        format!(
            "the daemon's lifecycle feed never reached the hub: {:?}; {}",
            proxy.requests(),
            log.context()
        )
    })
}

// =============================================================================
// test_workstation_daemon_syncs_oss_fleet_sessions
// =============================================================================

/// An enrolled, connected executor whose stand-in agent runs until released.
struct GatedExecutor {
    executor_id: String,
    started: PathBuf,
    release: PathBuf,
    _daemon: ChildGuard,
}

/// Enroll an executor with the hub (`ah enroll install` with a minted
/// token), give it a stand-in agent that records that it started and then
/// waits for a release file, start its enrollment daemon, and wait for the
/// hub's gateway lease.
async fn enroll_gated_executor(
    hub: &Hub,
    root: &Path,
    display_id: &str,
    log: &mut TestLog,
) -> Result<GatedExecutor> {
    let host = ExecutorHost::under(root, display_id)?;
    let (token, executor_id) = hub.mint_token(display_id).await?;
    let token_file = root.join(format!("{display_id}.token"));
    std::fs::write(&token_file, format!("{token}\n"))?;
    host.enroll_install(hub, &token_file, log)?;

    let bin_dir = root.join(display_id).join("bin");
    std::fs::create_dir_all(&bin_dir)?;
    let started = root.join(format!("{display_id}.started"));
    let release = root.join(format!("{display_id}.release"));
    ah_test_process_tree::write_executable(
        bin_dir.join(AGENT),
        format!(
            "#!/bin/sh\necho started >> '{}'\nwhile [ ! -f '{}' ]; do sleep 0.2; done\nexit 0\n",
            started.display(),
            release.display()
        ),
    )?;
    let mut path = OsString::from(bin_dir.as_os_str());
    if let Some(inherited) = std::env::var_os("PATH") {
        path.push(":");
        path.push(inherited);
    }
    let daemon = host.spawn_daemon(
        log,
        &format!("enrollment-agent-{display_id}"),
        &[
            ("PATH", path),
            (
                "AH_EXECUTOR_FEATURES_MANIFEST",
                root.join(format!("{display_id}.features.yaml")).into_os_string(),
            ),
            ("AH_EXECUTOR_WORKSPACE_ROOTS", root.as_os_str().to_owned()),
        ],
    )?;
    oss_hub_harness::wait_for_connection(&hub.db_path, &executor_id, None, 0, log).await?;
    Ok(GatedExecutor {
        executor_id,
        started,
        release,
        _daemon: daemon,
    })
}

/// Place a session on `executor_id` with the real `ah agent start`, talking
/// to the hub directly (not through the proxy, and not through the daemon:
/// the daemon must learn of the session from the hub alone).
fn place_session(hub: &Hub, root: &Path, executor_id: &str, log: &mut TestLog) -> Result<String> {
    let client_home = root.join("placing-client");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&client_home)?;
    std::fs::create_dir_all(&workspace)?;
    let output = Command::new(ah_bin())
        .args(["agent", "start", "--agent", AGENT, "--non-interactive"])
        .args(["--prompt", "Self-Hosted-Fleet M13 federation probe"])
        .args(["--output-format", "json", "--executor", executor_id])
        .arg("--cwd")
        .arg(&workspace)
        .env("HOME", &client_home)
        .env("AH_HOME", client_home.join(".ah"))
        .env("AH_API_BASE_URL", hub.rest_base())
        .env("AH_API_KEY", &hub.api_key)
        .env("AH_LOG_FILE", log.process_log("agent-start"))
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env_remove("AH_SERVERS_CONFIG")
        .stdin(Stdio::null())
        .output()
        .context("run ah agent start")?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    log.record(format!(
        "ah agent start --executor {executor_id}: {} stdout={stdout} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    ));
    ensure!(
        output.status.success(),
        "ah agent start failed; {}",
        log.context()
    );
    let response: serde_json::Value = serde_json::from_str(stdout.trim())
        .with_context(|| format!("decode CreateTaskResponse; {}", log.context()))?;
    let session_id = response["session_ids"]
        .as_array()
        .or_else(|| response["sessionIds"].as_array())
        .and_then(|ids| ids.first())
        .and_then(serde_json::Value::as_str)
        .with_context(|| format!("no session id in {response}; {}", log.context()))?;
    Ok(session_id.to_string())
}

/// The status the hub's own database records for `session_id`.
async fn hub_status(hub: &Hub, session_id: &str) -> Result<Option<String>> {
    let pool = server_db(&hub.db_path).await?;
    let status: Option<(String,)> = sqlx::query_as("SELECT status FROM sessions WHERE id = ?")
        .bind(session_id)
        .fetch_optional(&pool)
        .await
        .context("query the hub's session status")?;
    pool.close().await;
    Ok(status.map(|row| row.0))
}

/// Wait until the daemon's index lists `session_id` with `executor_id` as
/// its origin and a status `accept` takes, recording every distinct
/// `(status, executor)` it showed on the way into `seen`.
async fn wait_for_entry(
    workstation: &Workstation,
    session_id: &str,
    executor_id: &str,
    accept: impl Fn(&SessionStatus) -> bool,
    seen: &mut Vec<(SessionStatus, Option<String>)>,
    log: &mut TestLog,
) -> Result<RemoteSessionEntry> {
    let deadline = Instant::now() + SESSION_TIMEOUT;
    loop {
        if let Some(entry) = workstation.entry(session_id).await {
            let observed = (entry.status.clone(), entry.executor.clone());
            if seen.last() != Some(&observed) {
                log.record(format!("index: {entry:?}"));
                seen.push(observed);
            }
            if entry.executor.as_deref() == Some(executor_id) && accept(&entry.status) {
                return Ok(entry);
            }
        }
        if Instant::now() >= deadline {
            bail!(
                "the daemon's index never showed {session_id} on executor {executor_id} in \
                 the expected state; it showed {seen:?}; {}",
                log.context()
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_workstation_daemon_syncs_oss_fleet_sessions() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_workstation_daemon_syncs_oss_fleet_sessions")?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let root = tmp.path();

    // The hub (a real `ah server start`) and one enrolled executor.
    let hub = Hub::new(root.join("hub-home"), "hub-m13")?;
    let mut server = hub.start(&[], &mut log, "hub start").await?;
    let executor = enroll_gated_executor(&hub, root, "m13-exec", &mut log).await?;

    // The workstation: its daemon reaches the hub through the recording
    // proxy, authenticated by the catalog entry's API key file.
    let proxy = RecordingProxy::start(&hub.rest_base());
    let workstation = Workstation::start(root, &proxy.url(), &hub.api_key, &mut log).await?;

    // A session placed on the executor, created on the hub directly.
    let session_id = place_session(&hub, root, &executor.executor_id, &mut log)?;
    let deadline = Instant::now() + SESSION_TIMEOUT;
    while !executor.started.exists() {
        ensure!(
            Instant::now() < deadline,
            "the executor never started the placed session; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // While the agent runs: listed with its origin, in the hub's own state.
    let mut seen = Vec::new();
    let running = wait_for_entry(
        &workstation,
        &session_id,
        &executor.executor_id,
        |status| !status.is_terminal(),
        &mut seen,
        &mut log,
    )
    .await?;
    assert_eq!(
        running.server,
        SERVER_NAME,
        "origin server; {}",
        log.context()
    );
    let hub_running = hub_status(&hub, &session_id).await?;
    log.record(format!("hub status while the agent runs: {hub_running:?}"));
    assert_eq!(
        hub_running.as_deref(),
        Some("running"),
        "the hub runs the session; {}",
        log.context()
    );
    // The index follows the hub to its current status, not merely "listed".
    let running = wait_for_entry(
        &workstation,
        &session_id,
        &executor.executor_id,
        |status| *status == SessionStatus::Running,
        &mut seen,
        &mut log,
    )
    .await?;
    assert_eq!(running.agent.as_deref(), Some(AGENT), "{running:?}");

    // The agent finishes: the index tracks the hub's completed status.
    std::fs::write(&executor.release, b"go")?;
    let completed = wait_for_entry(
        &workstation,
        &session_id,
        &executor.executor_id,
        |status| *status == SessionStatus::Completed,
        &mut seen,
        &mut log,
    )
    .await?;
    assert_eq!(completed.server, SERVER_NAME);
    assert!(completed.ended_at.is_some(), "{completed:?}");
    assert_eq!(
        hub_status(&hub, &session_id).await?.as_deref(),
        Some("completed"),
        "the hub completed it too; {}",
        log.context()
    );
    log.record(format!("statuses seen: {seen:?}"));

    // It was the lifecycle feed that told the daemon, not a re-listing: one
    // list resync (the first connection's), feed changes applied since.
    let snapshot = workstation.remote_sessions().await.context("snapshot")?;
    let sync = snapshot
        .servers
        .iter()
        .find(|status| status.server == SERVER_NAME)
        .context("the hub's sync status")?;
    log.record(format!("sync: {sync:?}"));
    assert_eq!(sync.full_resyncs, 1, "{sync:?}; {}", log.context());
    assert!(sync.events_applied >= 2, "{sync:?}; {}", log.context());
    assert_eq!(sync.stream_opens, 1, "{sync:?}; {}", log.context());

    // Server side: the feed arrived on the daemon's one connection, presenting
    // the catalog's API key, and nothing else connected.
    let pooled = pooled_connection(&proxy, &log)?;
    let feeds: Vec<_> = proxy
        .requests()
        .into_iter()
        .filter(|request| request.path == SESSION_LIFECYCLE_EVENTS_PATH)
        .collect();
    assert_eq!(feeds.len(), 1, "{feeds:?}; {}", log.context());
    assert_eq!(
        feeds[0].auth_scheme.as_deref(),
        Some("ApiKey"),
        "the feed presented the catalog entry's API key; {}",
        log.context()
    );
    assert_eq!(pooled, 1);
    assert_eq!(
        proxy.accepted(),
        1,
        "the hub saw one connection, the daemon's: {:?}; {}",
        proxy.requests(),
        log.context()
    );
    let logged = std::fs::read_to_string(log.path()).unwrap_or_default();
    assert!(
        !logged.contains(&hub.api_key),
        "the key is never logged; {}",
        log.context()
    );

    workstation.stop().await;
    proxy.cut().await;
    drop(executor);
    server.stop();
    log.record("passed");
    Ok(())
}

// =============================================================================
// The in-process hub of the attach and login-session tests
// =============================================================================

/// A single-user hub with an API key and a session signing secret — the
/// configuration `ah server start` serves — whose task controller records
/// the stops it is asked for.
struct InProcessHub {
    harness: ah_rest_server::test_harness::rest_harness::RestHarness,
    api_key: String,
    controller: RecordingController,
}

impl InProcessHub {
    async fn start() -> Result<Self> {
        use ah_rest_server::config::{AcpConfig, DeploymentMode};
        let api_key = format!("m13-api-key-{}", uuid::Uuid::new_v4().simple());
        let controller = RecordingController::new();
        let harness = ah_rest_server::test_harness::rest_harness::RestHarness::start_with_config(
            Arc::new(controller.clone()),
            ah_rest_server::ServerConfig {
                bind_addr: "127.0.0.1:0".parse().context("REST bind addr")?,
                api_key: Some(api_key.clone()),
                jwt_secret: Some(format!(
                    "m13-session-secret-{}",
                    uuid::Uuid::new_v4().simple()
                )),
                deployment_mode: DeploymentMode::SingleUser,
                acp: AcpConfig {
                    enabled: false,
                    bind_addr: "127.0.0.1:0".parse().context("ACP bind addr")?,
                    ..AcpConfig::default()
                },
                ..ah_rest_server::ServerConfig::default()
            },
        )
        .await;
        Ok(Self {
            harness,
            api_key,
            controller,
        })
    }
}

// =============================================================================
// test_session_attach_brokered_through_local_daemon
// =============================================================================

/// Accumulate a child's stdout on a thread (an attached client never closes
/// it by itself, so reading inline would hang the test rather than fail it).
fn drain(mut stdout: std::process::ChildStdout) -> Arc<std::sync::Mutex<Vec<u8>>> {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = [0u8; 4096];
        loop {
            match stdout.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => sink.lock().expect("sink").extend_from_slice(&buf[..n]),
            }
        }
    });
    seen
}

fn text(seen: &Arc<std::sync::Mutex<Vec<u8>>>) -> String {
    String::from_utf8_lossy(&seen.lock().expect("seen")).into_owned()
}

async fn wait_for_text(seen: &Arc<std::sync::Mutex<Vec<u8>>>, needle: &str) -> bool {
    let deadline = Instant::now() + PAINT_TIMEOUT;
    while Instant::now() < deadline {
        if text(seen).contains(needle) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_session_attach_brokered_through_local_daemon() -> Result<()> {
    use attach_quic_harness::{ExecutorFixture, RecordedSession, socket_root};
    use std::io::Write as _;

    const MARKER: &str = "M13-ATTACH-IS-UP";
    // The session's program answers each line it reads; only the session can
    // print the answer, so seeing it proves the keys reached its PTY (a local
    // echo of what was typed would show the typed text alone).
    const TYPED: &str = "m13-keys-through-the-daemon";
    const ANSWER: &str = "pty-answered:m13-keys-through-the-daemon";

    let mut log = TestLog::create(SUITE, "test_session_attach_brokered_through_local_daemon")?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let root = tmp.path();
    let InProcessHub {
        harness,
        api_key,
        controller,
    } = InProcessHub::start().await?;

    // A live session on an enrolled executor, routed through the hub.
    let recorder_root = socket_root("ah-m13-")?;
    let mut recorded = RecordedSession::start_script(
        recorder_root,
        "m13-attach",
        &format!("echo {MARKER}; while read line; do echo \"pty-answered:$line\"; done"),
    )
    .await?;
    let executor = ExecutorFixture::connect(recorded.socket.clone()).await?;
    let session_id = harness.create_session().await;
    harness
        .executor_presence
        .register("m13-executor", "m13-vm", std::time::Instant::now())
        .await;
    harness
        .executor_presence
        .set_connection("m13-executor", executor.connection.clone())
        .await;
    harness
        .executor_router
        .set_executor_route_alias(
            session_id.clone(),
            "m13-attach",
            "m13-executor",
            Arc::new(ah_rest_server::executor_routing::QuicPullClient::new(
                executor.connection.clone(),
            )),
        )
        .await;
    log.record(format!("session {session_id} on executor m13-executor"));

    let proxy = RecordingProxy::start(&harness.rest_url);
    let workstation = Workstation::start(root, &proxy.url(), &api_key, &mut log).await?;
    let deadline = Instant::now() + SESSION_TIMEOUT;
    while workstation.entry(&session_id).await.is_none() {
        ensure!(
            Instant::now() < deadline,
            "the daemon's index never listed the session; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let pooled = pooled_connection(&proxy, &log)?;

    // --- ah session attach <id>, no --server ------------------------------
    let mut attach = workstation
        .ah(&mut log, "session-attach")
        .args(["session", "attach", &session_id])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(log.stdio()?)
        .spawn()
        .context("spawn ah session attach")?;
    let seen = drain(attach.stdout.take().context("attach stdout")?);
    let mut keys = attach.stdin.take().context("attach stdin")?;
    let painted = wait_for_text(&seen, MARKER).await;
    log.record(format!("attach painted={painted}: {:?}", text(&seen)));
    ensure!(
        painted,
        "the brokered attach must repaint the session's terminal; {}",
        log.context()
    );

    keys.write_all(format!("{TYPED}\n").as_bytes())
        .context("type into the attach")?;
    keys.flush()?;
    let answered = wait_for_text(&seen, ANSWER).await;
    log.record(format!("typed line answered={answered}: {:?}", text(&seen)));
    ensure!(
        answered,
        "a line typed into the attach must reach the session's PTY and be answered by it; {}",
        log.context()
    );

    // The detach key (Ctrl-b d) detaches; the session keeps running.
    keys.write_all(b"\x02d").context("press the detach key")?;
    keys.flush()?;
    let deadline = Instant::now() + PAINT_TIMEOUT;
    let status = loop {
        if let Some(status) = attach.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = attach.kill();
            bail!("the attach did not detach; {}", log.context());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    // The drain thread sees EOF once the process is gone.
    tokio::time::sleep(Duration::from_millis(300)).await;
    log.record(format!("attach exited {status}: {:?}", text(&seen)));
    ensure!(status.success(), "the attach exits 0; {}", log.context());
    ensure!(
        text(&seen).contains(&format!("Detached from {session_id}")),
        "the attach says it detached; {}",
        log.context()
    );
    ensure!(
        recorded.is_running(),
        "detaching leaves the session running"
    );

    // Server side: the terminal upgrade reached the hub from the daemon,
    // with the catalog entry's credential, on a connection of its own (a
    // WebSocket cannot ride the pooled HTTP/2 connection); the CLI, which
    // knows no server, opened nothing.
    let terminal_path = format!("/api/v1/sessions/{session_id}/terminal");
    let upgrades = proxy.requests_to("GET", &terminal_path);
    log.record(format!("terminal upgrades at the hub: {upgrades:?}"));
    assert_eq!(upgrades.len(), 1, "{upgrades:?}; {}", log.context());
    assert_eq!(
        upgrades[0].auth_scheme.as_deref(),
        Some("ApiKey"),
        "the daemon presented the catalog entry's API key on the upgrade; {}",
        log.context()
    );
    assert_ne!(upgrades[0].connection, pooled, "{}", log.context());
    assert_eq!(
        proxy.accepted(),
        2,
        "the hub saw the daemon's pooled connection and the attach's: {:?}; {}",
        proxy.requests(),
        log.context()
    );

    // --- ah session stop <id>, no --server --------------------------------
    assert!(controller.stops().is_empty());
    let stop = workstation
        .ah(&mut log, "session-stop")
        .args(["session", "stop", &session_id])
        .stdin(Stdio::null())
        .output()
        .context("run ah session stop")?;
    let stdout = String::from_utf8_lossy(&stop.stdout).into_owned();
    log.record(format!(
        "ah session stop: {} stdout={stdout} stderr={}",
        stop.status,
        String::from_utf8_lossy(&stop.stderr)
    ));
    ensure!(stop.status.success(), "ah session stop; {}", log.context());
    assert_eq!(stdout.trim(), format!("stop {session_id}"));
    assert_eq!(
        controller.stops(),
        vec![session_id.clone()],
        "the hub's controller was asked to stop exactly the session; {}",
        log.context()
    );
    let stops = proxy.requests_to("POST", &format!("/api/v1/sessions/{session_id}/stop"));
    assert_eq!(stops.len(), 1, "{stops:?}; {}", log.context());
    assert_eq!(
        stops[0].connection,
        pooled,
        "the stop rode the daemon's pooled connection; {}",
        log.context()
    );
    assert_eq!(stops[0].auth_scheme.as_deref(), Some("ApiKey"));
    assert_eq!(proxy.accepted(), 2, "the stop opened no connection");
    let logged = std::fs::read_to_string(log.path()).unwrap_or_default();
    assert!(!logged.contains(&api_key), "the key is never logged");

    workstation.stop().await;
    proxy.cut().await;
    executor.shutdown();
    recorded.cleanup().await;
    harness.shutdown();
    log.record("passed");
    Ok(())
}

// =============================================================================
// workstation_daemon_authenticates_with_its_login_session_and_renews_it
// =============================================================================

/// The upstream connection authenticates with the catalog entry's `ah login`
/// session when one is stored (Self-Hosted-Fleet.md §3.1), in preference to
/// the entry's API key, and renews it through the refresh grant: the daemon's
/// resolver is `server_access::resolve_server_access`, the same one every
/// `--server` command uses, and its renewal the stored session's.
///
/// The stored session is the one `ah login` would store for an OSS hub
/// (exchanged from the API key at `POST /api/v1/auth/api-key/session`), with
/// its access token replaced by one the hub would refuse and recorded as
/// expired, so the daemon can only succeed by renewing it first
/// (`POST /api/v1/auth/token`, `grant_type=refresh_token`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn workstation_daemon_authenticates_with_its_login_session_and_renews_it() -> Result<()> {
    use ah_cli::login::session::{SessionEntry, SessionKind, SessionStore};

    const EXPIRED: &str = "m13-expired-access-token";
    let mut log = TestLog::create(
        SUITE,
        "workstation_daemon_authenticates_with_its_login_session_and_renews_it",
    )?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let root = tmp.path();
    let hub = InProcessHub::start().await?;
    let session_id = hub.harness.create_session().await;
    let proxy = RecordingProxy::start(&hub.harness.rest_url);
    let prepared = PreparedWorkstation::new(root, &proxy.url(), &hub.api_key, &mut log)?;

    // The session `ah login --server hub` exchanges the key for, asked of the
    // hub directly (not through the proxy, whose record is the daemon's).
    let issued: serde_json::Value = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/auth/api-key/session",
            hub.harness.rest_url
        ))
        .header(
            reqwest::header::AUTHORIZATION,
            format!("ApiKey {}", hub.api_key),
        )
        .json(&serde_json::json!({
            "device_name": "m13-workstation",
            "scopes": ["executor.self_enroll", "sessions", "vault"],
        }))
        .send()
        .await
        .context("POST /api/v1/auth/api-key/session")?
        .error_for_status()
        .context("the hub issues a session for its API key")?
        .json()
        .await
        .context("decode the issued session")?;
    let issued_refresh = issued["refresh_token"].as_str().context("refresh_token")?.to_string();
    let store_path = SessionStore::path_in(&prepared.credentials_dir);
    let mut store = SessionStore::default();
    store.upsert(SessionEntry {
        // Keyed by the catalog entry's URL, as `ah login` stores it.
        server: proxy.url(),
        access_token: EXPIRED.to_string(),
        refresh_token: issued_refresh.clone(),
        access_token_expires_at: Some(chrono::Utc::now().timestamp() - 60),
        device_name: Some("m13-workstation".to_string()),
        kind: Some(SessionKind::OssApiKey),
    });
    store.save(&store_path).context("store the login session")?;
    log.record(format!(
        "stored an expired OSS session for {} in {}",
        proxy.url(),
        store_path.display()
    ));

    let workstation = prepared.start(&mut log).await?;
    let deadline = Instant::now() + SESSION_TIMEOUT;
    while workstation.entry(&session_id).await.is_none() {
        ensure!(
            Instant::now() < deadline,
            "the daemon's index never listed the hub's session; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Server side: the daemon renewed the session at the hub, then read the
    // feed with it — as a bearer session, never with the catalog's API key.
    let requests = proxy.requests();
    log.record(format!(
        "requests at the hub: {requests:?}; connections: {}",
        proxy.accepted()
    ));
    let renewals = proxy.requests_to("POST", "/api/v1/auth/token");
    assert!(
        !renewals.is_empty(),
        "the daemon renewed the expired session at the hub: {requests:?}; {}",
        log.context()
    );
    let feeds: Vec<_> = requests
        .iter()
        .filter(|request| request.path == SESSION_LIFECYCLE_EVENTS_PATH)
        .collect();
    assert_eq!(feeds.len(), 1, "{feeds:?}; {}", log.context());
    assert_eq!(
        feeds[0].auth_scheme.as_deref(),
        Some("Bearer"),
        "the feed presented the login session; {}",
        log.context()
    );
    assert!(
        requests.iter().all(|request| request.auth_scheme.as_deref() != Some("ApiKey")),
        "with a session stored, the catalog's API key is never presented: {requests:?}; {}",
        log.context()
    );

    // The renewal was stored, as `ah login`'s sessions are renewed by every
    // command: a fresh access and refresh pair with a future expiry.
    let renewed = SessionStore::load(&store_path)?
        .get(&proxy.url())
        .cloned()
        .context("the stored session")?;
    assert_ne!(renewed.access_token, EXPIRED, "{}", log.context());
    assert_ne!(renewed.refresh_token, issued_refresh, "{}", log.context());
    assert!(
        renewed
            .access_token_expires_at
            .is_some_and(|at| at > chrono::Utc::now().timestamp()),
        "{}",
        log.context()
    );
    let logged = std::fs::read_to_string(log.path()).unwrap_or_default();
    assert!(
        !logged.contains(&hub.api_key)
            && !logged.contains(&renewed.access_token)
            && !logged.contains(&issued_refresh),
        "no credential is logged"
    );

    workstation.stop().await;
    proxy.cut().await;
    hub.harness.shutdown();
    log.record("passed");
    Ok(())
}
