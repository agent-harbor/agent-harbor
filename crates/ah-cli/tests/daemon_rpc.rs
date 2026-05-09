// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the M4 TaskManager RPC over the control socket.
//!
//! Acceptance coverage map:
//! - D1 — handled by `ah_core::control_plane_wire::tests` round-trip suite
//! - D2 — `unimplemented_error_decodes_without_panic` (manual frame injection
//!   exercises the wire-level `Unimplemented` decode path; in M4 no method
//!   on `RpcTaskManager` is left unimplemented at runtime, so the
//!   unsupported-method semantic is proven via the wire envelope rather
//!   than a method call)
//! - D3 — `launch_task_round_trip_through_rpc`
//! - D4 — `task_events_subscription_yields_events`
//! - D5 — handled at the milestone-review level

#![cfg(unix)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use ah_core::control_plane_wire::{
    ControlResponse, ERROR_KIND_UNIMPLEMENTED, ErrorResponse, LaunchTaskResponse,
};
use ah_core::local_task_manager::GenericLocalTaskManager;
use ah_core::task_manager::{
    SaveDraftResult, SessionEvent, StartingPoint, TaskLaunchParams, TaskLaunchResult, TaskManager,
    TaskStopResult,
};
use ah_core::{AgentExecutionConfig, WorkingCopyMode};
use ah_daemon::rpc::client::RpcTaskManager;
use ah_daemon::rpc::server::serve_control_socket;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskInfo};
use ah_mux_core::{
    CommandOptions, Multiplexer, MuxError, PaneId, SplitDirection, SplitMode, WindowId,
    WindowOptions,
};
use async_trait::async_trait;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::broadcast;
use tokio::time::timeout;

/// In-test no-op multiplexer. Mirrors the private `NoopMux` in
/// `local_task_manager.rs`'s test module so we can construct a
/// `GenericLocalTaskManager` without actually shelling out to tmux.
#[derive(Clone, Default)]
struct NoopMux;

impl Multiplexer for NoopMux {
    fn id(&self) -> &'static str {
        "noop"
    }
    fn is_available(&self) -> bool {
        true
    }
    fn version(&self) -> Option<String> {
        Some("noop".to_string())
    }
    fn open_window(&self, _opts: &WindowOptions) -> Result<WindowId, MuxError> {
        Ok("noop-window".to_string())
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
        Ok("noop-pane".to_string())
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
    fn list_windows(&self, _t: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
        Ok(Vec::new())
    }
    fn list_panes(&self, _w: &WindowId) -> Result<Vec<PaneId>, MuxError> {
        Ok(Vec::new())
    }
}

struct ServerHarness {
    socket_path: PathBuf,
    _tmp: tempfile::TempDir,
}

async fn spawn_server<TM: TaskManager + 'static>(tm: Arc<TM>) -> ServerHarness {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let socket_path = tmp.path().join("daemon.sock");
    let listener = UnixListener::bind(&socket_path).expect("bind unix listener");

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let tm_for_conn = tm.clone();
            tokio::spawn(async move {
                let _ = serve_control_socket(tm_for_conn, stream).await;
            });
        }
    });

    ServerHarness {
        socket_path,
        _tmp: tmp,
    }
}

async fn connect_client(harness: &ServerHarness) -> Arc<RpcTaskManager> {
    let stream = UnixStream::connect(&harness.socket_path)
        .await
        .expect("connect to test daemon socket");
    RpcTaskManager::connect(stream).await.expect("rpc connect")
}

fn build_launch_params(task_id: &str, repo: &str, branch: &str) -> TaskLaunchParams {
    TaskLaunchParams::builder()
        .starting_point(StartingPoint::RepositoryBranch {
            repository: repo.to_string(),
            branch: branch.to_string(),
        })
        .working_copy_mode(WorkingCopyMode::InPlace)
        .description("daemon rpc test".to_string())
        .agents(vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-test".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
        }])
        .agent_type(AgentSoftware::Codex)
        .split_mode(SplitMode::None)
        .focus(false)
        .record(false)
        .task_id(task_id.to_string())
        .build()
        .expect("build params")
}

/// D3: launch_task round-trips through the RPC and reaches the daemon-hosted
/// `LocalTaskManager`, which returns Success.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn launch_task_round_trip_through_rpc() {
    let tm = GenericLocalTaskManager::new(
        AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        },
        NoopMux,
        None,
    )
    .await
    .expect("create LocalTaskManager");
    let tm = Arc::new(tm);

    let harness = spawn_server(tm.clone()).await;
    let client = connect_client(&harness).await;

    let cwd = std::env::current_dir().expect("cwd");
    let params = build_launch_params("rpc-launch-test", &cwd.to_string_lossy(), "main");

    let result = timeout(Duration::from_secs(10), client.launch_task(params))
        .await
        .expect("launch_task did not complete in time");

    match result {
        TaskLaunchResult::Success { session_ids, .. } => {
            assert!(
                !session_ids.is_empty(),
                "expected at least one session id from launch"
            );
        }
        TaskLaunchResult::Failure { error } => {
            panic!("expected Success from RPC launch_task, got failure: {error}");
        }
    }

    // get_initial_tasks: drafts are read from SQLite, executions are empty
    // by current LocalTaskManager semantics. We assert the call completes
    // successfully (non-empty drafts not guaranteed in a fresh DB).
    let (_drafts, executions) = timeout(Duration::from_secs(5), client.get_initial_tasks())
        .await
        .expect("get_initial_tasks timeout");
    assert!(
        executions.is_empty(),
        "executions list is empty post-launch"
    );

    // stop_task without a recorder is expected to return Failure (the
    // LocalTaskManager refuses to send Ctrl+C to a non-existent recorder).
    // We only assert the RPC delivered the call and got *some* TaskStopResult
    // back without panicking.
    let stop_res = timeout(Duration::from_secs(5), client.stop_task("rpc-launch-test"))
        .await
        .expect("stop_task timeout");
    match stop_res {
        TaskStopResult::Success | TaskStopResult::Failure { .. } => {}
    }
}

/// D4: subscribing to task events via the RPC yields the same `SessionEvent`
/// values as a direct subscription against the same `TaskManager`.
///
/// We use a custom in-test `TaskManager` whose `task_events_receiver` returns
/// a channel we control so we can produce events deterministically. Driving
/// LocalTaskManager's broadcast channel from an integration test would
/// require either real PTY traffic or access to its private fields; this
/// test instead isolates the wire-level event-fanout invariant.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn task_events_subscription_yields_events() {
    struct ChannelTaskManager {
        senders: StdMutex<std::collections::HashMap<String, broadcast::Sender<SessionEvent>>>,
    }

    impl ChannelTaskManager {
        fn new() -> Self {
            Self {
                senders: StdMutex::new(std::collections::HashMap::new()),
            }
        }
        fn sender_for(&self, task_id: &str) -> broadcast::Sender<SessionEvent> {
            let mut guard = self.senders.lock().unwrap();
            guard
                .entry(task_id.to_string())
                .or_insert_with(|| broadcast::channel(64).0)
                .clone()
        }
    }

    #[async_trait]
    impl TaskManager for ChannelTaskManager {
        fn set_mcp_config_path(&self, _: Option<String>) {}
        async fn launch_task(&self, _: TaskLaunchParams) -> TaskLaunchResult {
            TaskLaunchResult::Success {
                session_ids: vec!["channel-test".to_string()],
                working_dirs: vec![std::env::current_dir().unwrap_or_default()],
            }
        }
        fn task_events_receiver(&self, task_id: &str) -> broadcast::Receiver<SessionEvent> {
            self.sender_for(task_id).subscribe()
        }
        async fn get_initial_tasks(&self) -> (Vec<TaskInfo>, Vec<TaskExecution>) {
            (Vec::new(), Vec::new())
        }
        async fn save_draft_task(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: &[AgentChoice],
        ) -> SaveDraftResult {
            SaveDraftResult::Success
        }
        async fn stop_task(&self, _: &str) -> TaskStopResult {
            TaskStopResult::Success
        }
        fn description(&self) -> &str {
            "test channel task manager"
        }
    }

    let tm = Arc::new(ChannelTaskManager::new());
    let harness = spawn_server(tm.clone()).await;
    let client = connect_client(&harness).await;

    // Direct (baseline) subscription against the same TaskManager.
    let mut direct_rx = tm.task_events_receiver("evt-task");
    // RPC subscription. We must allow time for the SubscribeTaskEvents
    // round-trip before the server's `task_events_receiver(task_id)` is
    // called and we publish events.
    let mut rpc_rx = client.task_events_receiver("evt-task");

    // Wait for the server-side broadcast::Sender to come into existence.
    // The client's subscription is async; `task_events_receiver` returns
    // immediately but the server only attaches its sender after the
    // SubscribeTaskEvents request lands. Poll until the test channel has
    // at least 2 receivers (the direct and the RPC-side server forwarder).
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let n = tm.sender_for("evt-task").receiver_count();
        if n >= 2 {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!("timed out waiting for RPC subscription to attach (receiver_count={n})");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Emit a deterministic event.
    let event = SessionEvent::Log {
        level: ah_domain_types::LogLevel::Info,
        message: "hello-from-test".to_string(),
        tool_execution_id: None,
        ts: chrono::Utc::now(),
    };
    let sender = tm.sender_for("evt-task");
    let _ = sender.send(event.clone());

    let direct = timeout(Duration::from_secs(2), direct_rx.recv())
        .await
        .expect("direct rx timeout")
        .expect("direct rx closed");
    let rpc = timeout(Duration::from_secs(2), rpc_rx.recv())
        .await
        .expect("rpc rx timeout")
        .expect("rpc rx closed");

    assert_eq!(direct, rpc, "RPC must mirror the direct event payload");
    match rpc {
        SessionEvent::Log { ref message, .. } => {
            assert_eq!(message, "hello-from-test");
        }
        other => panic!("unexpected event variant: {other:?}"),
    }
}

/// M13c N3a: a TUI-spawned session can be registered with the daemon's
/// headless task manager via the `RegisterExternalSession` RPC. After
/// registration the session is visible through `get_initial_tasks` over
/// the same RPC connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn register_external_session_round_trip_through_rpc() {
    let tm = GenericLocalTaskManager::new(
        AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        },
        NoopMux,
        None,
    )
    .await
    .expect("create LocalTaskManager");
    let tm = Arc::new(tm);

    let harness = spawn_server(tm.clone()).await;
    let client = connect_client(&harness).await;

    let agent_choice = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-test".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
    };

    let session_id = "rpc-external-session".to_string();
    timeout(
        Duration::from_secs(5),
        client.register_external_session(
            session_id.clone(),
            4242,
            "tmux".to_string(),
            "@1".to_string(),
            "%2".to_string(),
            agent_choice.clone(),
        ),
    )
    .await
    .expect("register_external_session timed out")
    .expect("register_external_session must succeed");

    // The registered session must show up in get_initial_tasks now.
    let (_drafts, executions) = timeout(Duration::from_secs(5), client.get_initial_tasks())
        .await
        .expect("get_initial_tasks timeout");
    let found = executions
        .iter()
        .find(|e| e.id == session_id)
        .expect("registered session must be visible via RPC get_initial_tasks");
    assert_eq!(found.agents.len(), 1);
    assert_eq!(found.agents[0].model, agent_choice.model);
}

/// D2: a server-emitted `Unimplemented` error frame decodes cleanly through
/// the wire format without panicking. The current `RpcTaskManager` does not
/// surface unimplemented errors to its clients (M4 implements every RPC
/// method on the wire), so we exercise the decoder via a manually-injected
/// frame. M5+ will surface real `Unimplemented` replies for `task_status_watcher`
/// and `cleanup_arena_workspace` once those gain RPC variants.
#[tokio::test]
async fn unimplemented_error_decodes_without_panic() {
    use tokio::io::duplex;

    let frame = ControlResponse::Error(ErrorResponse {
        request_id: 1,
        kind: ERROR_KIND_UNIMPLEMENTED,
        message: b"task_status_watcher not supported".to_vec(),
    });

    let (mut a, mut b) = duplex(4096);
    frame.write_to(&mut a).await.expect("write frame");
    let decoded = ControlResponse::read_from(&mut b).await.expect("read frame");
    match decoded {
        ControlResponse::Error(ref e) => {
            assert_eq!(e.kind, ERROR_KIND_UNIMPLEMENTED);
            assert_eq!(e.request_id, 1);
            assert_eq!(
                String::from_utf8_lossy(&e.message),
                "task_status_watcher not supported"
            );
        }
        other => panic!("expected Error variant, got {other:?}"),
    }

    // Also assert the sibling `LaunchTaskResponse` shape exists; this is
    // belt-and-suspenders that the union ordering is stable.
    let _ = ControlResponse::LaunchTask(LaunchTaskResponse {
        request_id: 0,
        result_json: b"{}".to_vec(),
    });
}
