// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Federated-Remote-Daemon M3, end to end: transparent CLI brokering of
//! session commands (`specs/Remote-Mode.md` §3.5).
//!
//! A real `ah daemon serve` (in this process) keeps its pooled connection to
//! a real in-process `ah-rest-server`, registered in its catalog as "hub".
//! Between them sits the recording proxy
//! (`crates/ah-server/tests/common/recording_proxy.rs`), which numbers the TCP
//! connections it accepts and records which one carried each request: what
//! the tests assert on is what arrived at the server, and over which
//! connection. The real `ah` binary runs the session commands with no
//! `--server` or `--api-base-url`; it is never told the server's address, and
//! the proxy never accepts a connection besides the daemon's.
//!
//! Each test writes its own log file and prints its path only on failure.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
#[path = "common/env_snapshot.rs"]
mod env_snapshot;

#[path = "../../ah-server/tests/common/recording_proxy.rs"]
mod recording_proxy;

use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_cli::daemon::{DaemonPidFile, ServeArgs};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_server::server_pool::ConnectionState;
use recording_proxy::{DIFF_MARKER, RecordingController, RecordingProxy, launch_session_with_diff};
use tokio::time::Instant;

const API_KEY: &str = "frd-m3-cli-fixture-key-91aa";
/// Cold daemon start runs the database migrations; see `daemon_metrics.rs`.
const DAEMON_READY_TIMEOUT: Duration = Duration::from_secs(120);

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-cli-frd-m3-{name}-{}-{}.log",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn note(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }

    fn contents(&self) -> String {
        std::fs::read_to_string(&self.path).unwrap_or_default()
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

struct EnvVarGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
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

fn harness_config() -> ah_rest_server::ServerConfig {
    ah_rest_server::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        api_key: Some(API_KEY.to_string()),
        enable_cors: true,
        acp: ah_rest_server::config::AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..ah_rest_server::config::AcpConfig::default()
        },
        ..ah_rest_server::ServerConfig::default()
    }
}

/// The server, the proxy in front of it, a daemon whose catalog names the
/// proxy as "hub", and one session on the server with a real diff.
struct Fleet {
    tmp: tempfile::TempDir,
    controller: RecordingController,
    harness: RestHarness,
    proxy: RecordingProxy,
    pid_file: PathBuf,
    control_sock: PathBuf,
    session: String,
    daemon: tokio::task::JoinHandle<anyhow::Result<()>>,
    _env: Vec<EnvVarGuard>,
}

impl Fleet {
    async fn start(log: &mut TestLog) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let ah_home = tmp.path().join("ah-home");
        std::fs::create_dir_all(&ah_home).unwrap();
        let catalog = tmp.path().join("config.toml");
        let env = vec![
            EnvVarGuard::set("AH_HOME", &ah_home),
            EnvVarGuard::set("AH_SERVERS_CONFIG", &catalog),
            EnvVarGuard::set("AH_DAEMON_DB_PATH", &tmp.path().join("daemon.db")),
        ];

        let controller = RecordingController::new();
        let harness =
            RestHarness::start_with_config(Arc::new(controller.clone()), harness_config()).await;
        let proxy = RecordingProxy::start(&harness.rest_url);
        // Created directly on the server, before the daemon exists.
        let session =
            launch_session_with_diff(&harness.rest_url, API_KEY, &tmp.path().join("workspace"))
                .await;
        std::fs::write(
            &catalog,
            format!(
                "[servers.hub]\nurl = \"{}\"\nauth_mode = \"api_key\"\napi_key = \"{API_KEY}\"\nenabled = true\n",
                proxy.url()
            ),
        )
        .unwrap();
        log.note(format!("session {session} via proxy {}", proxy.url()));

        let pid_file = tmp.path().join("daemon.pid");
        let control_sock = tmp.path().join("daemon.sock");
        let args = ServeArgs {
            idle_timeout: Some(300),
            daemon_child: false,
            pid_file: Some(pid_file.clone()),
            control_sock: Some(control_sock.clone()),
            rest_host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            rest_port: Some(0),
            no_rest: false,
            webui_pid_file: None,
            acp_sock: None,
            no_acp: true,
            task_manager_sock: Some(tmp.path().join("tm.sock")),
            no_recording: false,
            recordings_dir: Some(tmp.path().join("recordings")),
            remote_server: None,
            target_tokens_per_sec: None,
            upgrade_from: None,
        };
        let daemon = tokio::spawn(args.run());
        wait_for_pid_file(&pid_file).await;

        let fleet = Self {
            tmp,
            controller,
            harness,
            proxy,
            pid_file,
            control_sock,
            session,
            daemon,
            _env: env,
        };
        // The lifecycle feed has listed the session in the daemon's index.
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(snapshot) = fleet.remote_sessions().await {
                if snapshot.sessions.iter().any(|s| s.session_id == fleet.session) {
                    log.note(format!("index: {:?}", snapshot.sessions));
                    break;
                }
            }
            assert!(
                Instant::now() < deadline,
                "the daemon's index never listed the session"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        fleet
    }

    async fn control_stream(&self) -> Option<ah_ipc::BoxedIpcStream> {
        let stream = ah_ipc::connect(&self.control_sock).await.ok()?;
        Some(Box::new(stream))
    }

    async fn remote_sessions(&self) -> Option<ah_server::upstream::RemoteSessionsSnapshot> {
        let mut stream = self.control_stream().await?;
        ah_server::rpc::client::remote_sessions_on_stream(&mut stream).await.ok()
    }

    async fn hub_state(&self) -> Option<ConnectionState> {
        let mut stream = self.control_stream().await?;
        let rows = ah_server::rpc::client::server_connections_on_stream(&mut stream).await.ok()?;
        rows.into_iter().find(|row| row.name == "hub").map(|row| row.state)
    }

    /// Run the real `ah` with `args` against this daemon, in an isolated
    /// home with no configured server.
    async fn ah(&self, log: &mut TestLog, args: &[&str]) -> std::process::Output {
        let home = self.tmp.path().join("home");
        std::fs::create_dir_all(home.join(".config")).unwrap();
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .args(args)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("AH_HOME", self.tmp.path().join("ah-home"))
            .env("AH_DAEMON_PID_FILE", &self.pid_file)
            .env("AH_SERVERS_CONFIG", self.tmp.path().join("config.toml"))
            .env_remove("AH_DAEMON_CONTROL_SOCK")
            .env_remove("AH_API_KEY")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("AH_API_BASE_URL")
            .stdin(std::process::Stdio::null());
        let output = tokio::task::spawn_blocking(move || command.reliable_output())
            .await
            .expect("join the ah process")
            .expect("run ah");
        log.note(format!(
            "ah {}: {}\nstdout: {}\nstderr: {}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        output
    }

    /// The connection carrying the daemon's lifecycle feed: the pool's.
    fn pooled_connection(&self) -> usize {
        self.proxy
            .connection_of(ah_rest_api_contract::SESSION_LIFECYCLE_EVENTS_PATH)
            .expect("the daemon's lifecycle feed rides the pool")
    }

    fn assert_only_the_pooled_connection(&self) {
        assert_eq!(
            self.proxy.accepted(),
            1,
            "the server saw one connection, the daemon's: {:?}",
            self.proxy.requests()
        );
    }

    async fn stop(self) {
        self.daemon.abort();
        let _ = self.daemon.await;
        self.proxy.cut().await;
        self.harness.shutdown();
    }
}

async fn wait_for_pid_file(path: &Path) -> DaemonPidFile {
    let deadline = Instant::now() + DAEMON_READY_TIMEOUT;
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(parsed) = serde_json::from_str::<DaemonPidFile>(&raw) {
                if parsed.rest.is_some() {
                    return parsed;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the daemon did not publish its PID file within {DAEMON_READY_TIMEOUT:?}");
}

fn stdout_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// `ah session stop <id>` of a session on a connected server, with no
/// `--server`: the CLI asks the local daemon, the daemon proxies the stop over
/// its pooled connection, and the server's task controller is asked to stop
/// exactly that session — the request arriving on the connection that carries
/// the daemon's lifecycle feed, the only connection the server ever saw.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_cli_brokering_stops_remote_session_transparently() {
    let _env = env_snapshot::EnvSnapshot::take();
    let mut log = TestLog::new("brokered-stop");
    let fleet = Fleet::start(&mut log).await;
    let session = fleet.session.clone();
    assert!(fleet.controller.stops().is_empty());

    let output = fleet.ah(&mut log, &["session", "stop", &session]).await;
    assert!(
        output.status.success(),
        "ah session stop: {}",
        stderr_of(&output)
    );
    assert_eq!(stdout_of(&output).trim(), format!("stop {session}"));

    assert_eq!(
        fleet.controller.stops(),
        vec![session.clone()],
        "the server's controller stopped the session"
    );
    let stops = fleet.proxy.requests_to("POST", &format!("/api/v1/sessions/{session}/stop"));
    assert_eq!(stops.len(), 1, "{stops:?}");
    assert_eq!(
        stops[0].connection,
        fleet.pooled_connection(),
        "the stop rode the daemon's pooled connection"
    );
    fleet.assert_only_the_pooled_connection();
    assert!(
        !log.contents().contains(API_KEY),
        "the key is never printed"
    );
    fleet.stop().await;
}

/// `ah session diff <id>` (whole session, then one file) of a session on a
/// connected server, with no `--server`: the daemon fetches the diff over its
/// pooled connection and the CLI prints exactly what the server computes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_cli_brokering_fetches_remote_session_diff() {
    let _env = env_snapshot::EnvSnapshot::take();
    let mut log = TestLog::new("brokered-diff");
    let fleet = Fleet::start(&mut log).await;
    let session = fleet.session.clone();
    // What the server itself answers, asked directly (not through the proxy).
    let direct = ah_rest_client::RestClient::from_url(
        &fleet.harness.rest_url,
        ah_rest_client::AuthConfig::with_api_key(API_KEY),
    )
    .unwrap();
    let expected = direct.diff_session(&session).await.expect("the server's diff");
    assert!(
        expected.diff.contains(&format!("+{DIFF_MARKER}")),
        "{expected:?}"
    );

    let output = fleet.ah(&mut log, &["session", "diff", &session]).await;
    assert!(
        output.status.success(),
        "ah session diff: {}",
        stderr_of(&output)
    );
    assert_eq!(stdout_of(&output), expected.diff);

    let output = fleet.ah(&mut log, &["session", "diff", &session, "app.txt"]).await;
    assert!(
        output.status.success(),
        "ah session diff <file>: {}",
        stderr_of(&output)
    );
    assert!(
        stdout_of(&output).contains(DIFF_MARKER),
        "{}",
        stdout_of(&output)
    );

    let pooled = fleet.pooled_connection();
    for path in [
        format!("/api/v1/sessions/{session}/diff"),
        format!("/api/v1/sessions/{session}/diff/app.txt"),
    ] {
        let seen = fleet.proxy.requests_to("GET", &path);
        assert_eq!(seen.len(), 1, "{path}: {seen:?}");
        assert_eq!(
            seen[0].connection, pooled,
            "{path} rode the pooled connection"
        );
    }
    fleet.assert_only_the_pooled_connection();
    fleet.stop().await;
}

/// `ah session prompt` and `ah session timeline` are brokered the same way; a
/// session nobody knows falls back to the local path and its error names the
/// servers that were asked; and once the server is offline, a command for its
/// session fails with the server's connection status without reaching it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn cli_brokering_prompts_and_explains_unknown_sessions_and_offline_servers() {
    let _env = env_snapshot::EnvSnapshot::take();
    let mut log = TestLog::new("brokered-prompt-unknown-offline");
    let fleet = Fleet::start(&mut log).await;
    let session = fleet.session.clone();

    let output = fleet
        .ah(
            &mut log,
            &["session", "prompt", &session, "brokered follow-up"],
        )
        .await;
    assert!(
        output.status.success(),
        "ah session prompt: {}",
        stderr_of(&output)
    );
    assert_eq!(stdout_of(&output).trim(), "accepted");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fleet
        .controller
        .delivered(&session)
        .await
        .iter()
        .any(|text| text.contains("brokered follow-up"))
    {
        assert!(
            Instant::now() < deadline,
            "the prompt never reached the session"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let output = fleet.ah(&mut log, &["--json", "session", "timeline", &session]).await;
    assert!(
        output.status.success(),
        "ah session timeline: {}",
        stderr_of(&output)
    );
    let timeline: serde_json::Value =
        serde_json::from_str(&stdout_of(&output)).expect("the timeline is JSON");
    assert!(timeline.is_object(), "{timeline}");

    let pooled = fleet.pooled_connection();
    for (method, path) in [
        ("POST", format!("/api/v1/sessions/{session}/prompt")),
        ("GET", format!("/api/v1/sessions/{session}/timeline")),
    ] {
        let seen = fleet.proxy.requests_to(method, &path);
        assert_eq!(seen.len(), 1, "{method} {path}: {seen:?}");
        assert_eq!(seen[0].connection, pooled);
    }

    // Nobody knows this one: the daemon asks the hub, then the local path
    // answers, and the error says the hub was asked.
    let unknown = format!("00000000-0000-4000-8000-{:012x}", std::process::id());
    let output = fleet.ah(&mut log, &["session", "stop", &unknown]).await;
    assert!(
        !output.status.success(),
        "an unknown session cannot be stopped"
    );
    assert!(
        stderr_of(&output).contains("not found on the connected servers (hub)"),
        "{}",
        stderr_of(&output)
    );
    assert_eq!(
        fleet.proxy.requests_to("GET", &format!("/api/v1/sessions/{unknown}")).len(),
        1,
        "the hub was asked once"
    );
    assert!(fleet.controller.stops().is_empty());
    fleet.assert_only_the_pooled_connection();

    // The hub goes away: its session's commands fail with its status.
    fleet.proxy.cut().await;
    let deadline = Instant::now() + Duration::from_secs(60);
    while fleet.hub_state().await != Some(ConnectionState::Offline) {
        assert!(Instant::now() < deadline, "the hub never went offline");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let requests = fleet.proxy.requests().len();
    let output = fleet.ah(&mut log, &["session", "stop", &session]).await;
    assert!(
        !output.status.success(),
        "an offline server's session cannot be stopped"
    );
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains(&format!(
            "session {session} runs on server hub, which is not connected (state offline"
        )),
        "{stderr}"
    );
    assert!(stderr.contains("ah servers status"), "{stderr}");
    assert_eq!(
        fleet.proxy.requests().len(),
        requests,
        "nothing reached the server"
    );
    assert!(fleet.controller.stops().is_empty());
    fleet.stop().await;
}
