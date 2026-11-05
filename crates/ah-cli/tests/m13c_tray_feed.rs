// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M13c Pass D / N3g: end-to-end integration test for the M13c launch
//! flow against the M8 tray feed.
//!
//! Spins up an in-process daemon with REST + recording enabled, builds a
//! `SessionLauncher` whose generic parameter is a tiny mock multiplexer,
//! and drives a launch through `launch_via_task_manager` against the
//! daemon's `RpcTaskManager`. After the launch, we feed synthetic
//! token-bearing `SessionEvent`s through the daemon's `task_manager_sock`
//! for the launched session id and assert the M8 tray feed observes them.

#![cfg(unix)]

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_cli::daemon::{DaemonPidFile, ServeArgs};
use ah_core::TaskManager;
use ah_core::task_manager::{StartingPoint, TaskLaunchParams};
use ah_core::task_manager_wire::{RegisterSessionPayload, TaskManagerMessage};
use ah_domain_types::{
    AcpLaunchCommand, AgentChoice, AgentSoftware, AgentSoftwareBuild, SplitMode,
};
use ah_mux_core::{
    CommandOptions, Multiplexer, MuxError, PaneId, SplitDirection, WindowId, WindowOptions,
};
use ah_rest_api_contract::SessionEvent as ApiSessionEvent;
use ah_server::rpc::client::RpcTaskManager;
use ah_tui_multiplexer::SessionLauncher;
use serde::Deserialize;
use tokio::time::Instant;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrayActivityFrame {
    active_agents: u32,
    tokens_per_sec: f64,
    #[serde(default)]
    target_tokens_per_sec: f64,
    #[serde(default)]
    idle_since_ms: Option<u64>,
}

/// Minimal `Multiplexer` impl that records calls without spawning anything.
/// Mirrors the `RecordingMux` pattern used in
/// `crates/ah-tui-multiplexer/tests/session_launcher_integration.rs` —
/// `SessionLauncher::launch_via_task_manager` only needs `id`,
/// `is_available`, `open_window`, `split_pane`, and the discovery hooks to
/// drive the prepare → spawn → register flow against a `TaskManager`.
#[derive(Default)]
struct MockMux;

impl Multiplexer for MockMux {
    fn id(&self) -> &'static str {
        "mock"
    }
    fn is_available(&self) -> bool {
        true
    }
    fn version(&self) -> Option<String> {
        Some("mock-1.0".to_string())
    }
    fn open_window(&self, _opts: &WindowOptions) -> Result<WindowId, MuxError> {
        Ok("mock-window-1".to_string())
    }
    fn split_pane(
        &self,
        _window: Option<&WindowId>,
        _target: Option<&PaneId>,
        _dir: SplitDirection,
        _percent: Option<u8>,
        _opts: &CommandOptions,
        _initial_cmd: Option<&str>,
    ) -> Result<PaneId, MuxError> {
        Ok("mock-pane-1".to_string())
    }
    fn run_command(
        &self,
        _pane: &PaneId,
        _cmd: &str,
        _opts: &CommandOptions,
    ) -> Result<(), MuxError> {
        Ok(())
    }
    fn focus_window(&self, _window: &WindowId) -> Result<(), MuxError> {
        Ok(())
    }
    fn focus_pane(&self, _pane: &PaneId) -> Result<(), MuxError> {
        Ok(())
    }
    fn list_windows(&self, _title_substr: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
        Ok(Vec::new())
    }
    fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
        Ok(Vec::new())
    }
}

/// Load-tolerant readiness budget for daemon cold start. The daemon runs
/// dozens of sqlx migration statements (~7 s even on an idle host) and binds
/// its REST + control + task-manager sockets before it publishes the PID
/// file; under full `just test-rust` parallelism that stretches to tens of
/// seconds. This bounds only readiness polling (not behavior), so a generous
/// value is legitimate.
///
/// NOTE: must stay below this binary's nextest kill ceiling. The
/// `m13c_tray_feed` binary needs an extended nextest timeout group for a
/// 120 s budget to be reachable (see the report); on the bare default
/// profile (30 s × 2 = 60 s) it would be SIGKILLed first.
const DAEMON_READY_TIMEOUT: Duration = Duration::from_secs(120);

/// Build (once per test binary) a fully-migrated daemon SQLite DB and return
/// its path. The expensive part of a daemon cold start is the first-ever run
/// of the ~60 idempotent sqlx migration statements against a *fresh* DB; each
/// `ALTER` is fsync-bound and balloons to seconds under I/O contention. A
/// production daemon pays that cost exactly once because its DB persists; the
/// tests otherwise pay it on every run because they use a fresh DB.
///
/// We pre-build a migrated template here and copy it per-test (see
/// `TestEnv::new`). The daemon still performs its real startup — open the DB,
/// run the now-idempotent migrate check (a fast no-op on an already-migrated
/// DB), bind its sockets, write the PID file — so no behavioral assertion is
/// weakened; only the one-time migration cost is removed, exactly mirroring a
/// real persistent daemon's normal restart.
fn seeded_daemon_db() -> &'static std::path::Path {
    use std::sync::OnceLock;
    static TEMPLATE: OnceLock<tempfile::NamedTempFile> = OnceLock::new();
    TEMPLATE
        .get_or_init(|| {
            // Build the template on a dedicated OS thread: this initializer can
            // be reached from within a `#[tokio::test]` runtime, and creating a
            // new runtime + `block_on` from a runtime thread panics. A separate
            // thread gives the blocking build a clean, runtime-free context.
            std::thread::spawn(|| {
                let f = tempfile::NamedTempFile::new().expect("daemon db template");
                let url = format!("sqlite:{}", f.path().display());
                let rt =
                    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                rt.block_on(async {
                    let db = ah_local_db::Database::open(&url, &Default::default())
                        .await
                        .expect("migrate template");
                    db.close().await;
                });
                f
            })
            .join()
            .expect("build daemon db template")
        })
        .path()
}

struct TestEnv {
    _tmp: tempfile::TempDir,
    /// Per-test copy of the migrated daemon DB template. `AH_DAEMON_DB_PATH`
    /// points the daemon at it so cold start skips the one-time migration
    /// cost. Kept alive for the test's duration.
    _db: tempfile::NamedTempFile,
    pid_file: PathBuf,
    control_sock: PathBuf,
    task_manager_sock: PathBuf,
    recordings_dir: PathBuf,
    repo_dir: PathBuf,
}

impl TestEnv {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let pid_file = tmp.path().join("daemon.pid");
        let control_sock = tmp.path().join("daemon.sock");
        let task_manager_sock = tmp.path().join("tm.sock");
        let recordings_dir = tmp.path().join("recordings");
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_dir).expect("create repo dir");
        // Seed this test's daemon DB from the migrated template and route the
        // daemon at it so cold start skips the one-time migration cost. This
        // test is `#[serial_test::serial]`, so process-global env is safe.
        let db = tempfile::NamedTempFile::new().expect("per-test daemon db");
        std::fs::copy(seeded_daemon_db(), db.path()).expect("copy seeded daemon db");
        std::env::set_var("AH_DAEMON_DB_PATH", db.path());
        // `prepare_session` runs in InPlace mode and only validates the
        // working directory exists; no git metadata required.
        Self {
            _tmp: tmp,
            _db: db,
            pid_file,
            control_sock,
            task_manager_sock,
            recordings_dir,
            repo_dir,
        }
    }

    fn serve_args(&self) -> ServeArgs {
        ServeArgs {
            idle_timeout: Some(60),
            daemon_child: false,
            pid_file: Some(self.pid_file.clone()),
            control_sock: Some(self.control_sock.clone()),
            rest_host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            rest_port: Some(0),
            no_rest: false,
            webui_pid_file: None,
            acp_sock: None,
            no_acp: true,
            task_manager_sock: Some(self.task_manager_sock.clone()),
            no_recording: false,
            recordings_dir: Some(self.recordings_dir.clone()),
            remote_server: None,
            target_tokens_per_sec: None,
            upgrade_from: None,
        }
    }
}

async fn wait_for_pid_file_with_rest(
    path: &std::path::Path,
    timeout: Duration,
) -> Option<DaemonPidFile> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(parsed) = serde_json::from_str::<DaemonPidFile>(&raw) {
                if parsed.rest.is_some() && parsed.task_manager_sock.is_some() {
                    return Some(parsed);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    None
}

async fn wait_for_path(path: &std::path::Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

/// Read one SSE `data:` frame from the response body, returning the JSON
/// payload as a string. Bounded by `timeout`.
async fn read_first_sse_frame(
    response: reqwest::Response,
    timeout: Duration,
) -> anyhow::Result<String> {
    use futures_util::StreamExt;

    let mut stream = response.bytes_stream();
    let mut buf = String::new();
    let result = tokio::time::timeout(timeout, async {
        while let Some(chunk) = stream.next().await {
            let bytes = chunk?;
            buf.push_str(&String::from_utf8_lossy(&bytes));
            if let Some(idx) = buf.find("\n\n") {
                let frame = buf[..idx].to_string();
                if let Some(rest) = frame.lines().find_map(|l| l.strip_prefix("data: ")) {
                    return Ok::<String, anyhow::Error>(rest.to_string());
                }
                buf = buf[idx + 2..].to_string();
            }
        }
        anyhow::bail!("SSE stream ended before first data frame")
    })
    .await
    .map_err(|_| anyhow::anyhow!("timed out waiting for SSE frame"))??;
    Ok(result)
}

/// Repeatedly fetch one SSE frame until `predicate` returns true or
/// the deadline expires.
async fn read_frame_until<F>(
    url: &str,
    deadline: std::time::Instant,
    predicate: F,
) -> anyhow::Result<TrayActivityFrame>
where
    F: Fn(&TrayActivityFrame) -> bool,
{
    let mut last: Option<TrayActivityFrame> = None;
    while std::time::Instant::now() < deadline {
        let response = reqwest::get(url).await?;
        let frame_text = read_first_sse_frame(response, Duration::from_secs(3)).await?;
        let frame: TrayActivityFrame = serde_json::from_str(&frame_text)?;
        if predicate(&frame) {
            return Ok(frame);
        }
        last = Some(frame);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    anyhow::bail!(
        "predicate did not become true before deadline; last frame: {:?}",
        last
    )
}

/// Open a recorder connection on `task_manager_sock` and register the
/// session so subsequent `SessionEvent` writes are attributed to it.
async fn open_recorder(socket: &PathBuf, session_id: &str) -> tokio::net::UnixStream {
    let mut stream = tokio::net::UnixStream::connect(socket).await.expect("connect tm sock");
    TaskManagerMessage::RegisterSession(RegisterSessionPayload {
        session_id: session_id.as_bytes().to_vec(),
        last_event_seq: 0,
    })
    .write_to(&mut stream)
    .await
    .expect("register");
    stream
}

/// N3g: build a `SessionLauncher` against a mock multiplexer + the
/// daemon's `RpcTaskManager`, drive a launch through
/// `launch_via_task_manager`, then feed synthetic token events through
/// the same daemon's `task_manager_sock` and assert the M8 SSE feed
/// reports the launched session as active with non-zero tokens/sec.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn launch_via_session_launcher_surfaces_in_tray_feed() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new();

    // The daemon's `prepare_session` resolves an `ah` binary path via
    // `AH_BIN` (or `current_exe` fallback) when constructing the agent
    // argv. The mock multiplexer never executes that argv, but the
    // resolution must succeed for `prepare_session` to return Ok. Set
    // AH_BIN to a canonicalizable executable that exists on every Unix
    // (/bin/sh is mandated by POSIX).
    let _ah_bin_guard = scopeguard::guard(std::env::var_os("AH_BIN"), |orig| match orig {
        Some(v) => std::env::set_var("AH_BIN", v),
        None => std::env::remove_var("AH_BIN"),
    });
    std::env::set_var("AH_BIN", "/bin/sh");

    let args = env.serve_args();
    let daemon_handle = tokio::spawn(args.run());

    let pid = wait_for_pid_file_with_rest(&env.pid_file, DAEMON_READY_TIMEOUT)
        .await
        .expect("PID file with REST + tm should appear");
    let rest = pid.rest.as_ref().unwrap();
    assert!(wait_for_path(&env.control_sock, DAEMON_READY_TIMEOUT).await);
    assert!(wait_for_path(&env.task_manager_sock, DAEMON_READY_TIMEOUT).await);

    // Connect an `RpcTaskManager` to the daemon's control socket.
    let stream = tokio::net::UnixStream::connect(&env.control_sock)
        .await
        .expect("connect to daemon control socket");
    let rpc: Arc<RpcTaskManager> = RpcTaskManager::connect(stream).await.expect("rpc connect");
    let rpc_dyn: Arc<dyn TaskManager> = rpc.clone();

    // Build the `SessionLauncher` with the mock multiplexer.
    let launcher = SessionLauncher::new(MockMux, None);

    // Synthesize TaskLaunchParams: InPlace mode + ACP agent with a
    // dummy launch command. The mock multiplexer never runs the argv,
    // but `prepare_session` validates and constructs it on the daemon
    // side, so all the inputs must parse.
    let session_id = "m13c-tray-feed-session".to_string();
    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Acp,
            version: "test".to_string(),
        },
        model: "test-model".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("Test Agent".to_string()),
        acp_stdio_launch_command: Some(AcpLaunchCommand {
            binary: PathBuf::from("/bin/sh"),
            args: vec!["-c".to_string(), ":".to_string()],
        }),
        tier: None,
    };
    let params = TaskLaunchParams::builder()
        .starting_point(StartingPoint::RepositoryBranch {
            repository: env.repo_dir.to_string_lossy().to_string(),
            branch: "main".to_string(),
        })
        .working_copy_mode(ah_core::WorkingCopyMode::InPlace)
        .description("M13c tray-feed integration test".to_string())
        .agents(vec![agent])
        .agent_type(AgentSoftware::Acp)
        .split_mode(SplitMode::None)
        .focus(false)
        .record(true)
        .task_id(session_id.clone())
        .headless(true)
        .build()
        .expect("build params");

    // Drive the M13c launch flow through the SessionLauncher → RPC →
    // headless daemon-side LocalTaskManager.
    let launch_result = launcher.launch_via_task_manager(&*rpc_dyn, params).await;
    let launched_ids = match launch_result {
        ah_core::task_manager::TaskLaunchResult::Success { session_ids, .. } => session_ids,
        ah_core::task_manager::TaskLaunchResult::Failure { error } => {
            panic!("launch_via_task_manager failed: {error}");
        }
    };
    assert_eq!(
        launched_ids,
        vec![session_id.clone()],
        "launcher should return the chosen session id"
    );

    // The launched session must now show up via RPC `get_initial_tasks`
    // because `register_external_session` was called as the final step
    // of `launch_via_task_manager`.
    let (_drafts, executions) =
        tokio::time::timeout(Duration::from_secs(5), rpc.get_initial_tasks())
            .await
            .expect("get_initial_tasks timeout");
    assert!(
        executions.iter().any(|e| e.id == session_id),
        "launched session must be visible via RPC get_initial_tasks; got: {:?}",
        executions.iter().map(|e| &e.id).collect::<Vec<_>>()
    );

    // Drive synthetic token events through the daemon's
    // `task_manager_sock` for the launched session id. Six events × 50
    // tokens/event = 300 tokens, which should yield ~10 tokens/sec
    // averaged over the 30 s window.
    let mut recorder = open_recorder(&env.task_manager_sock, &session_id).await;
    for ts in 0..6u64 {
        TaskManagerMessage::SessionEvent(ApiSessionEvent::turn_complete("end_turn", 25, 25, ts))
            .write_to(&mut recorder)
            .await
            .expect("write turn_complete");
    }
    // Give the daemon a moment to drain the kernel buffer.
    tokio::time::sleep(Duration::from_millis(250)).await;

    let url = format!("http://{}:{}/api/v1/metrics/tokens", rest.host, rest.port);
    let frame = read_frame_until(
        &url,
        std::time::Instant::now() + Duration::from_secs(10),
        |f| f.active_agents >= 1 && f.tokens_per_sec > 0.0,
    )
    .await
    .expect("tray feed should observe the launched session and its tokens");
    assert!(
        frame.active_agents >= 1,
        "active agents must include the launched session"
    );
    assert!(
        frame.tokens_per_sec > 0.0,
        "tokens/sec must be non-zero after synthetic events"
    );
    let _ = frame.idle_since_ms;
    let _ = frame.target_tokens_per_sec;

    drop(recorder);
    daemon_handle.abort();
    let _ = daemon_handle.await;
}
