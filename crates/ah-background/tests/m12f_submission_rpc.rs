// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M12f L6d regression coverage for Tier-1 production submission.
//!
//! The production submitter connects a daemon `RpcTaskManager` but must not
//! call its deprecated `launch_task` RPC. After M13c, launchers prepare a
//! session through the daemon, spawn it in a local multiplexer, and register
//! the externally spawned session back with the daemon.

#![cfg(unix)]

use std::{
    ffi::OsString,
    future::Future,
    io::Write,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use ah_background::{Tier1LaunchClient, submit_task_via_session_launcher};
use ah_core::{
    TaskManager, WorkingCopyMode,
    task_manager::{
        PreparedSession, SaveDraftResult, SessionEvent, StartingPoint, TaskLaunchParams,
        TaskLaunchResult, TaskStopResult,
    },
};
use ah_domain_types::{
    AgentChoice, AgentSoftware, AgentSoftwareBuild, SplitMode, TaskExecution, TaskInfo,
};
use ah_mux_core::{
    CommandOptions, Multiplexer, MuxError, PaneId, SplitDirection, WindowId, WindowOptions,
};
use ah_server::{rpc::client::RpcTaskManager, rpc::server::serve_control_socket};
use ah_tui_multiplexer::SessionLauncher;
use async_trait::async_trait;
use tokio::{
    net::{UnixListener, UnixStream},
    sync::broadcast,
    time::timeout,
};

struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let mut dir = std::env::temp_dir();
        dir.push("ah_background_m12f_logs");
        std::fs::create_dir_all(&dir).expect("create log directory");

        let timestamp =
            SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
        let path = dir.join(format!(
            "{}_{}_{}.log",
            test_name,
            std::process::id(),
            timestamp.as_nanos()
        ));
        let file = std::fs::File::create(&path).expect("create log file");
        Self { file, path }
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RegisteredSession {
    session_id: String,
    agent_pid: u32,
    mux_kind: String,
    window_ref: String,
    pane_ref: String,
    agent_model: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct DaemonCalls {
    launch_task_count: usize,
    prepared_task_ids: Vec<String>,
    prepared_descriptions: Vec<String>,
    registered_sessions: Vec<RegisteredSession>,
}

struct RecordingTaskManager {
    calls: Arc<Mutex<DaemonCalls>>,
    working_dir: PathBuf,
    events: broadcast::Sender<SessionEvent>,
}

impl RecordingTaskManager {
    fn new(working_dir: PathBuf) -> Self {
        let (events, _rx) = broadcast::channel(16);
        Self {
            calls: Arc::new(Mutex::new(DaemonCalls::default())),
            working_dir,
            events,
        }
    }

    fn snapshot(&self) -> DaemonCalls {
        self.calls.lock().expect("daemon calls lock").clone()
    }
}

#[async_trait]
impl TaskManager for RecordingTaskManager {
    fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {}

    async fn launch_task(&self, _params: TaskLaunchParams) -> TaskLaunchResult {
        self.calls.lock().expect("daemon calls lock").launch_task_count += 1;
        TaskLaunchResult::Failure {
            error: "deprecated LaunchTask RPC reached test daemon".to_string(),
        }
    }

    async fn prepare_session(&self, params: TaskLaunchParams) -> Result<PreparedSession, String> {
        {
            let mut calls = self.calls.lock().expect("daemon calls lock");
            calls.prepared_task_ids.push(params.task_id().to_string());
            calls.prepared_descriptions.push(params.description().to_string());
        }

        Ok(PreparedSession {
            session_id: params.task_id().to_string(),
            recorder_socket_path: self.working_dir.join("task-manager.sock"),
            agent_argv: vec![
                OsString::from("/bin/sh"),
                OsString::from("-c"),
                OsString::from("printf tier1-m12f-rpc-marker"),
            ],
            env: vec![("AH_BACKGROUND_M12F_TEST".to_string(), "1".to_string())],
            working_dir: self.working_dir.clone(),
            workspace_path: None,
        })
    }

    async fn register_external_session(
        &self,
        session_id: String,
        agent_pid: u32,
        mux_kind: String,
        window_ref: String,
        pane_ref: String,
        agent_choice: AgentChoice,
    ) -> Result<(), String> {
        self.calls
            .lock()
            .expect("daemon calls lock")
            .registered_sessions
            .push(RegisteredSession {
                session_id,
                agent_pid,
                mux_kind,
                window_ref,
                pane_ref,
                agent_model: agent_choice.model,
            });
        Ok(())
    }

    fn task_events_receiver(&self, _task_id: &str) -> broadcast::Receiver<SessionEvent> {
        self.events.subscribe()
    }

    async fn get_initial_tasks(&self) -> (Vec<TaskInfo>, Vec<TaskExecution>) {
        (Vec::new(), Vec::new())
    }

    async fn save_draft_task(
        &self,
        _draft_id: &str,
        _description: &str,
        _repository: &str,
        _branch: &str,
        _models: &[AgentChoice],
    ) -> SaveDraftResult {
        SaveDraftResult::Success
    }

    async fn stop_task(&self, _task_id: &str) -> TaskStopResult {
        TaskStopResult::Success
    }

    fn description(&self) -> &str {
        "recording Tier-1 M12f test task manager"
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct MuxCalls {
    open_window_count: usize,
    init_commands: Vec<String>,
    window_titles: Vec<String>,
}

#[derive(Clone, Default)]
struct RecordingMux {
    calls: Arc<Mutex<MuxCalls>>,
}

impl RecordingMux {
    fn snapshot(&self) -> MuxCalls {
        self.calls.lock().expect("mux calls lock").clone()
    }
}

impl Multiplexer for RecordingMux {
    fn id(&self) -> &'static str {
        "mock"
    }

    fn is_available(&self) -> bool {
        true
    }

    fn version(&self) -> Option<String> {
        Some("mock-1.0".to_string())
    }

    fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
        let mut calls = self.calls.lock().expect("mux calls lock");
        calls.open_window_count += 1;
        calls.init_commands.push(opts.init_command.unwrap_or_default().to_string());
        calls.window_titles.push(opts.title.unwrap_or_default().to_string());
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

struct RpcSessionLaunchClient {
    task_manager: Arc<RpcTaskManager>,
    launcher: Arc<SessionLauncher<RecordingMux>>,
}

impl Tier1LaunchClient for RpcSessionLaunchClient {
    fn launch_task(
        &self,
        params: TaskLaunchParams,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
        let task_manager = Arc::clone(&self.task_manager);
        let launcher = Arc::clone(&self.launcher);
        Box::pin(async move {
            submit_task_via_session_launcher(&*task_manager, &*launcher, params).await
        })
    }
}

struct ServerHarness {
    socket_path: PathBuf,
    _tmp: tempfile::TempDir,
}

async fn spawn_server(tm: Arc<RecordingTaskManager>) -> ServerHarness {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let socket_path = tmp.path().join("daemon.sock");
    let listener = UnixListener::bind(&socket_path).expect("bind unix listener");

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let tm_for_conn = Arc::clone(&tm);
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

fn build_launch_params(repo: &str) -> TaskLaunchParams {
    TaskLaunchParams::builder()
        .starting_point(StartingPoint::RepositoryBranch {
            repository: repo.to_string(),
            branch: "main".to_string(),
        })
        .working_copy_mode(WorkingCopyMode::InPlace)
        .description("M12f Tier-1 synthetic submit".to_string())
        .agents(vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-test".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("Codex Test".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }])
        .agent_type(AgentSoftware::Codex)
        .split_mode(SplitMode::None)
        .focus(false)
        .record(true)
        .task_id("tier1-m12f-rpc".to_string())
        .build()
        .expect("build params")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tier1_submit_uses_prepare_and_register_rpc_not_launch_task() {
    let mut log = TestLog::new("tier1_submit_uses_prepare_and_register_rpc_not_launch_task");
    let tmp = tempfile::tempdir().expect("tmpdir");
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).expect("create repo dir");
    let manager = Arc::new(RecordingTaskManager::new(repo_dir.clone()));
    let harness = spawn_server(Arc::clone(&manager)).await;
    let rpc = connect_client(&harness).await;

    let mux = RecordingMux::default();
    let launcher = Arc::new(SessionLauncher::new(mux.clone(), None));
    let client = RpcSessionLaunchClient {
        task_manager: rpc,
        launcher,
    };
    let params = build_launch_params(&repo_dir.to_string_lossy());

    let result = timeout(Duration::from_secs(5), client.launch_task(params))
        .await
        .expect("Tier-1 submit timed out");
    assert!(result.is_ok(), "Tier-1 submit should succeed: {result:?}");

    let daemon_calls = manager.snapshot();
    let mux_calls = mux.snapshot();
    let _ = writeln!(log.file, "daemon_calls: {daemon_calls:#?}");
    let _ = writeln!(log.file, "mux_calls: {mux_calls:#?}");

    assert_eq!(
        daemon_calls.launch_task_count, 0,
        "Tier-1 must not call the deprecated LaunchTask RPC"
    );
    assert_eq!(
        daemon_calls.prepared_task_ids,
        vec!["tier1-m12f-rpc".to_string()],
        "Tier-1 should prepare the submitted session through RPC"
    );
    assert_eq!(
        daemon_calls.prepared_descriptions,
        vec!["M12f Tier-1 synthetic submit".to_string()]
    );
    assert_eq!(
        daemon_calls.registered_sessions,
        vec![RegisteredSession {
            session_id: "tier1-m12f-rpc".to_string(),
            agent_pid: 0,
            mux_kind: "mock".to_string(),
            window_ref: "mock-window-1".to_string(),
            pane_ref: "mock-window-1".to_string(),
            agent_model: "gpt-test".to_string(),
        }],
        "Tier-1 should register the externally spawned session through RPC"
    );
    assert_eq!(mux_calls.open_window_count, 1);
    assert_eq!(
        mux_calls.window_titles,
        vec!["ah-task-tier1-m12f-rpc".to_string()]
    );
    assert!(
        mux_calls.init_commands.iter().any(|cmd| cmd.contains("tier1-m12f-rpc-marker")),
        "mock multiplexer should receive the prepared agent command"
    );
}
