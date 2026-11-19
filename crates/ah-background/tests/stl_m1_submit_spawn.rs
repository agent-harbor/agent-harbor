// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! STL-M1: `submit_task_to_daemon` reaches the daemon through the real
//! `ensure_daemon_running`, which starts the hidden `ah daemon serve
//! --daemon-child` when no daemon runs, and then makes the control-socket RPC
//! (specs/Auto-Daemonization.md AD-AREQ7, AD-T1-17, AD-T1-20).
//!
//! Mocks, and why:
//! - The spawned `ah` is a stub shell script that records its argv and then
//!   signals readiness on the descriptor `ensure_daemon_running` hands it
//!   (`AH_DAEMON_READY_TOKEN`, the same channel the real daemon uses). A real
//!   daemon needs a database and tens of seconds; its own start-up is covered
//!   by `crates/ah-cli/tests/daemon_on_demand_spawn.rs`.
//! - The daemon's control socket is a real Unix socket served in this process
//!   by the real `serve_control_socket`, backed by a recording `TaskManager`;
//!   the client side is the real `RpcTaskManager`. Nothing about the socket,
//!   the PID file path or the spawn is faked.
//! - The terminal-multiplexer launcher is replaced by a launcher that makes
//!   the daemon call (`prepare_session`) and opens no terminal, because a real
//!   one would start tmux windows on the machine running the test.

#![cfg(unix)]

use std::{
    ffi::OsString,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use ah_background::{DaemonSubmitConfig, Tier1SessionLauncher, submit_task_to_daemon_with};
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
use ah_server::rpc::server::serve_control_socket;
use async_trait::async_trait;
use tokio::{net::UnixListener, sync::broadcast};

#[derive(Default)]
struct DaemonCalls {
    prepared_task_ids: Vec<String>,
}

struct RecordingTaskManager {
    calls: Arc<Mutex<DaemonCalls>>,
    working_dir: PathBuf,
    events: broadcast::Sender<SessionEvent>,
}

#[async_trait]
impl TaskManager for RecordingTaskManager {
    fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {}

    async fn launch_task(&self, _params: TaskLaunchParams) -> TaskLaunchResult {
        TaskLaunchResult::Failure {
            error: "the deprecated LaunchTask RPC reached the test daemon".to_owned(),
        }
    }

    async fn prepare_session(&self, params: TaskLaunchParams) -> Result<PreparedSession, String> {
        self.calls
            .lock()
            .expect("calls")
            .prepared_task_ids
            .push(params.task_id().to_string());
        Ok(PreparedSession {
            session_id: params.task_id().to_string(),
            recorder_socket_path: self.working_dir.join("task-manager.sock"),
            agent_argv: vec![OsString::from("/bin/true")],
            env: Vec::new(),
            working_dir: self.working_dir.clone(),
            workspace_path: None,
        })
    }

    async fn register_external_session(
        &self,
        _session_id: String,
        _agent_pid: u32,
        _mux_kind: String,
        _window_ref: String,
        _pane_ref: String,
        _agent_choice: AgentChoice,
    ) -> Result<(), String> {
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
        "recording STL-M1 test task manager"
    }
}

/// Makes the daemon call and opens no terminal.
struct PrepareOnlyLauncher;

impl Tier1SessionLauncher for PrepareOnlyLauncher {
    fn launch_via_task_manager<'a>(
        &'a self,
        task_manager: &'a dyn TaskManager,
        params: TaskLaunchParams,
    ) -> Pin<Box<dyn std::future::Future<Output = TaskLaunchResult> + Send + 'a>> {
        Box::pin(async move {
            match task_manager.prepare_session(params).await {
                Ok(session) => TaskLaunchResult::Success {
                    session_ids: vec![session.session_id],
                    working_dirs: vec![session.working_dir],
                },
                Err(error) => TaskLaunchResult::Failure { error },
            }
        })
    }
}

fn params(repo: &str) -> TaskLaunchParams {
    TaskLaunchParams::builder()
        .starting_point(StartingPoint::RepositoryBranch {
            repository: repo.to_owned(),
            branch: "main".to_owned(),
        })
        .working_copy_mode(WorkingCopyMode::InPlace)
        .description("STL-M1 spawn test".to_owned())
        .agents(vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_owned(),
            },
            model: "gpt-test".to_owned(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }])
        .agent_type(AgentSoftware::Codex)
        .split_mode(SplitMode::None)
        .focus(false)
        .record(true)
        .task_id("stl-m1-spawn".to_owned())
        .build()
        .expect("build params")
}

/// A stub `ah`: records its arguments, one per line, in `<--log-file>.argv`,
/// then signals readiness on the inherited descriptor and exits.
fn write_stub_ah(path: &Path) {
    std::fs::write(
        path,
        "#!/bin/sh\n\
         # $1 is --log-file and $2 its path (the spawn recipe's first pair).\n\
         printf '%s\\n' \"$@\" > \"$2.argv\"\n\
         if [ -n \"$AH_DAEMON_READY_TOKEN\" ]; then printf '\\001' >&\"$AH_DAEMON_READY_TOKEN\"; fi\n",
    )
    .expect("write the stub ah");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_submit_task_to_daemon_spawns_hidden_serve_when_absent() {
    assert!(
        std::env::var_os("AH_DAEMON_INPROC").is_none()
            && std::env::var_os("AH_DAEMON_CLIENT_NO_AUTOSPAWN").is_none(),
        "this test needs the production spawner"
    );
    // The control socket path must fit SUN_LEN, so it lives under /tmp.
    let dir = tempfile::Builder::new()
        .prefix("ah-stl-m1-")
        .tempdir_in("/tmp")
        .expect("scratch dir");
    let pid_file = dir.path().join("server.pid");
    let control_sock = dir.path().join("control.sock");
    let stub = dir.path().join("ah-stub");
    let argv_record = dir.path().join("server.log.argv");
    write_stub_ah(&stub);
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");

    // The daemon's control socket is served here, but no daemon is "running":
    // there is no PID file and no instance lock, so the client must spawn.
    let calls = Arc::new(Mutex::new(DaemonCalls::default()));
    let (events, _rx) = broadcast::channel(16);
    let manager = Arc::new(RecordingTaskManager {
        calls: Arc::clone(&calls),
        working_dir: repo.clone(),
        events,
    });
    let listener = UnixListener::bind(&control_sock).expect("bind the control socket");
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move {
                let _ = serve_control_socket(manager, stream).await;
            });
        }
    });
    assert!(!pid_file.exists());
    assert!(!argv_record.exists());

    let config = DaemonSubmitConfig {
        pid_file_path: pid_file.clone(),
        control_sock_path: control_sock.clone(),
        ah_bin: stub.clone().into_os_string(),
    };
    let result = tokio::time::timeout(
        Duration::from_secs(30),
        submit_task_to_daemon_with(&config, params(&repo.to_string_lossy()), || {
            Ok(Box::new(PrepareOnlyLauncher) as Box<dyn Tier1SessionLauncher>)
        }),
    )
    .await
    .expect("the submission did not finish");
    assert_eq!(result, Ok(()), "the submission succeeds");

    // The spawn ran the stub with the hidden daemon recipe.
    let argv = std::fs::read_to_string(&argv_record)
        .expect("the stub ran and recorded its arguments")
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert_eq!(
        argv,
        vec![
            "--log-file".to_owned(),
            dir.path().join("server.log").to_string_lossy().into_owned(),
            "daemon".to_owned(),
            "serve".to_owned(),
            "--daemon-child".to_owned(),
        ],
        "the on-demand spawn runs `ah --log-file <log> daemon serve --daemon-child`"
    );

    // And then the RPC reached the daemon.
    assert_eq!(
        calls.lock().expect("calls").prepared_task_ids,
        vec!["stl-m1-spawn".to_owned()],
        "the control-socket RPC prepared the submitted task"
    );
}
