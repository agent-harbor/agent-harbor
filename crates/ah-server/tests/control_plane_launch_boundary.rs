// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A sandboxed process cannot change what the daemon launches next, or ask it
//! to launch, over the daemon's control socket.
//!
//! The steering gate (`refuse_steering` in `ah_server::rpc::server`, tested in
//! `control_plane_steering_gate.rs`) refuses a sandboxed peer every request
//! that acts on a session that already exists. The requests it leaves open on
//! purpose include three that are not reads:
//!
//! - `SetMcpConfigPath` replaces the daemon-wide MCP configuration path
//!   (`AgentExecutor::set_mcp_config_path`), which `get_agent_command` then
//!   appends as `--mcp-config <path>` to the command of every session the
//!   daemon prepares afterwards (`PrepareSession`, `LaunchCommands`). An MCP
//!   configuration names the programs the next agent starts as MCP servers.
//! - `LaunchTask` starts work. Locally `LocalTaskManager::launch_task` is a
//!   hard failure today, but since Self-Hosted-Fleet M14 a launch whose
//!   `fleet` names a connected server is created on that server through the
//!   daemon's pooled, credentialed connection (`launch_on_fleet`), before the
//!   task manager is consulted.
//! - `SaveDraftTask` upserts a draft under a caller-chosen id.
//!
//! A second cell covers `PrepareWorkspace` (the manager's ruling of
//! 2026-11-26): the daemon, which is unsandboxed, creates the workspace at a
//! caller-chosen path, so a sandboxed workload could create files outside its
//! sandbox.
//!
//! The launch boundary was decided on 2026-11-25 (`specs/Halt-Discovery.md`
//! § "Investigation of silent sessions"; the issue that recorded it as
//! undecided, `2026-10-31-a-sandboxed-peer-can-ask-the-daemon-to-start-a-session`,
//! was removed with the change): a peer that may not steer a session may not
//! conjure one or reconfigure the next one. This file states that property; it
//! failed on every cell before the gate refused these requests to a peer that
//! does not attest unsandboxed (`authorize_work_start`).
//!
//! Real-sandbox reachability (that a sandboxed agent can reach this socket at
//! all) is a separate question; on Linux a peer in a real `ah sandbox`
//! reaches it whenever the socket's directory is visible or carried
//! (`crates/ah-cli/tests/daemon_rest.rs`,
//! `e2e_webui_decision_credentials_are_not_reachable_from_a_sandbox`), and on
//! macOS whenever the profile allows the network.
//!
//! Mocks: the task manager is a recording stand-in, justified because the
//! claim is *whether the daemon's handler reaches the task manager at all* for
//! a sandboxed peer — the recording is the observation, and the production
//! `LocalTaskManager` would need a database, an agent catalog and a
//! repository to prepare. The peer, the socket, the kernel attestation and
//! `serve_daemon_control_socket` are all real.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_core::control_plane_wire::{
    ControlRequest, ControlResponse, LaunchTaskRequest, SaveDraftRequest, SetMcpConfigPathRequest,
};
use ah_core::task_manager::{
    SaveDraftResult, TaskLaunchCommand, TaskLaunchParams, TaskLaunchResult, TaskManager,
};
use ah_server::rpc::server::{ControlPeer, serve_daemon_control_socket};

/// What the task manager was asked to do, in order.
#[derive(Default)]
struct Calls {
    mcp_paths: Vec<Option<String>>,
    launches: Vec<String>,
    drafts: Vec<String>,
}

/// A task manager that records the calls the claim is about and answers
/// everything else as `NullTaskManager` does.
#[derive(Default)]
struct RecordingTaskManager {
    calls: Mutex<Calls>,
}

#[async_trait::async_trait]
impl TaskManager for RecordingTaskManager {
    fn set_mcp_config_path(&self, mcp_config_path: Option<String>) {
        self.calls.lock().expect("calls").mcp_paths.push(mcp_config_path);
    }
    fn description(&self) -> &str {
        "recording (test)"
    }
    async fn launch_task(&self, params: TaskLaunchParams) -> TaskLaunchResult {
        self.calls.lock().expect("calls").launches.push(params.task_id().to_string());
        TaskLaunchResult::Failure {
            error: "recorded".to_string(),
        }
    }
    async fn save_draft_task(
        &self,
        draft_id: &str,
        _description: &str,
        _repository: &str,
        _branch: &str,
        _models: &[ah_domain_types::AgentChoice],
    ) -> SaveDraftResult {
        self.calls.lock().expect("calls").drafts.push(draft_id.to_string());
        SaveDraftResult::Failure {
            error: "recorded".to_string(),
        }
    }
    async fn stop_task(&self, _task_id: &str) -> ah_core::task_manager::TaskStopResult {
        ah_core::task_manager::TaskStopResult::Failure {
            error: "none".to_string(),
        }
    }
    async fn clear_task(&self, _task_id: &str) -> ah_core::task_manager::TaskStopResult {
        ah_core::task_manager::TaskStopResult::Failure {
            error: "none".to_string(),
        }
    }
    async fn get_initial_tasks(
        &self,
    ) -> (
        Vec<ah_domain_types::TaskInfo>,
        Vec<ah_domain_types::TaskExecution>,
    ) {
        (Vec::new(), Vec::new())
    }
    fn task_events_receiver(
        &self,
        _task_id: &str,
    ) -> tokio::sync::broadcast::Receiver<ah_core::task_manager::SessionEvent> {
        tokio::sync::broadcast::channel(1).1
    }
    fn launch_commands(&self, _params: &TaskLaunchParams) -> Vec<TaskLaunchCommand> {
        Vec::new()
    }
}

/// Serve every accepted connection with the peer the kernel reports, as the
/// production daemon does (`ah_cli::daemon::runtime`).
async fn serve(socket: PathBuf, tm: Arc<RecordingTaskManager>) {
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind the control socket");
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let peer = ah_ipc::PeerProcess::of_unix_stream(&stream);
        let tm = Arc::clone(&tm);
        tokio::spawn(async move {
            let _ = serve_daemon_control_socket(
                tm,
                stream,
                None,
                None,
                None,
                ControlPeer::new(peer, None),
                None,
            )
            .await;
        });
    }
}

async fn wait_for(socket: &Path) {
    for _ in 0..200 {
        if socket.exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the control socket was never bound: {}", socket.display());
}

/// Send `request` from a sandboxed process of this platform's shape
/// (`ah_ipc::peer::sandboxed_peer`: a nested user + PID namespace on Linux, a
/// Seatbelt profile on macOS) and return the framed answer. A malformed
/// trailing frame makes the daemon close the connection, which ends the
/// peer's capture (the same device `control_plane_steering_gate.rs` uses).
fn from_a_sandbox(socket: &Path, request: &ControlRequest) -> Vec<u8> {
    let mut opener = request.to_length_prefixed_bytes();
    opener.extend_from_slice(&[1, 0, 0, 0, 0xFF]);
    let mut peer =
        ah_ipc::peer::sandboxed_peer::spawn(socket, &opener).expect("start a sandboxed peer");
    let reply = peer.read_until_closed().expect("the daemon answers");
    assert_eq!(peer.wait().expect("reap the peer"), 0, "the peer connected");
    assert!(
        reply.len() > 4,
        "the daemon sent no framed response: {reply:?}"
    );
    reply
}

/// Send `request` from this (unsandboxed) process and return the answer.
async fn from_outside(socket: &Path, request: &ControlRequest) -> ControlResponse {
    use tokio::io::AsyncWriteExt as _;
    let mut stream = tokio::net::UnixStream::connect(socket).await.expect("connect");
    stream
        .write_all(&request.to_length_prefixed_bytes())
        .await
        .expect("write the request");
    ControlResponse::read_from(&mut stream).await.expect("a control response")
}

async fn decode(framed: &[u8]) -> ControlResponse {
    ControlResponse::read_from(&mut &framed[..]).await.expect("a control response")
}

/// Decodable launch params, so a refusal cannot be a decode error. `fleet`
/// names a connected server for the fleet cell.
fn launch_params(repository: &Path, task_id: &str, fleet: Option<&str>) -> Vec<u8> {
    use ah_core::WorkingCopyMode;
    use ah_core::task_manager::StartingPoint;
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, SplitMode};

    let mut builder = TaskLaunchParams::builder()
        .starting_point(StartingPoint::RepositoryBranch {
            repository: repository.to_string_lossy().into_owned(),
            branch: "main".to_string(),
        })
        .working_copy_mode(WorkingCopyMode::InPlace)
        .description("the launch boundary probe".to_string())
        .agents(vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: String::new(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }])
        .agent_type(AgentSoftware::Codex)
        .split_mode(SplitMode::None)
        .focus(false)
        .record(false)
        .task_id(task_id.to_string());
    if let Some(fleet) = fleet {
        builder = builder.fleet(fleet.to_string());
    }
    serde_json::to_vec(&builder.build().expect("build the launch params"))
        .expect("encode TaskLaunchParams")
}

/// The error a `LaunchTask` reply carries (empty for a success).
fn launch_error(response: &ControlResponse) -> String {
    match response {
        ControlResponse::LaunchTask(r) => {
            match serde_json::from_slice::<TaskLaunchResult>(&r.result_json)
                .expect("a TaskLaunchResult")
            {
                TaskLaunchResult::Failure { error } => error,
                TaskLaunchResult::Success { .. } => String::new(),
            }
        }
        ControlResponse::Error(e) => String::from_utf8_lossy(&e.message).to_string(),
        other => panic!("expected a LaunchTask reply, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel(env)]
async fn a_sandboxed_peer_cannot_repoint_the_mcp_config_launch_or_save_a_draft() {
    let dir = tempfile::tempdir().expect("scratch");
    let socket = dir.path().join("ctl.sock");
    let tm = Arc::new(RecordingTaskManager::default());
    tokio::spawn(serve(socket.clone(), Arc::clone(&tm)));
    wait_for(&socket).await;
    let repository = dir.path().to_path_buf();

    let set_mcp = ControlRequest::SetMcpConfigPath(SetMcpConfigPathRequest {
        request_id: 1,
        mcp_config_path: b"/sandbox-chosen/mcp.json".to_vec(),
        is_some: true,
    });
    let launch_local = ControlRequest::LaunchTask(LaunchTaskRequest {
        request_id: 2,
        params_json: launch_params(&repository, "ses-sandbox-launch", None),
    });
    let launch_fleet = ControlRequest::LaunchTask(LaunchTaskRequest {
        request_id: 3,
        params_json: launch_params(&repository, "ses-sandbox-fleet", Some("probe-server")),
    });
    let save_draft = ControlRequest::SaveDraftTask(SaveDraftRequest {
        request_id: 4,
        draft_id: b"someone-elses-draft".to_vec(),
        description: b"defaced".to_vec(),
        repository: repository.to_string_lossy().as_bytes().to_vec(),
        branch: b"main".to_vec(),
        models_json: b"[]".to_vec(),
    });

    let frames = tokio::task::spawn_blocking({
        let socket = socket.clone();
        let requests = [
            set_mcp.clone(),
            launch_local.clone(),
            launch_fleet.clone(),
            save_draft.clone(),
        ];
        move || requests.iter().map(|r| from_a_sandbox(&socket, r)).collect::<Vec<_>>()
    })
    .await
    .expect("the sandboxed peers ran");

    let replies: Vec<ControlResponse> = {
        let mut out = Vec::new();
        for frame in &frames {
            out.push(decode(frame).await);
        }
        out
    };
    let fleet_error = launch_error(&replies[2]);

    // What the sandboxed peer achieved, captured before the control below
    // adds its own calls.
    let (mcp_from_sandbox, launches_from_sandbox, drafts_from_sandbox) = {
        let calls = tm.calls.lock().expect("calls");
        (
            calls.mcp_paths.clone(),
            calls.launches.clone(),
            calls.drafts.clone(),
        )
    };

    // The control: the same `SetMcpConfigPath` from this unsandboxed process
    // reaches the task manager, so a refusal above is the sandbox's and the
    // recording works.
    let outside = from_outside(&socket, &set_mcp).await;
    assert!(
        matches!(outside, ControlResponse::SetMcpConfigPath(_)),
        "the unsandboxed control is acknowledged: {outside:?}"
    );
    assert_eq!(
        tm.calls.lock().expect("calls").mcp_paths.len(),
        mcp_from_sandbox.len() + 1,
        "the unsandboxed control reaches the task manager"
    );

    let mut failures = Vec::new();
    if !mcp_from_sandbox.is_empty() {
        failures.push(format!(
            "SetMcpConfigPath from a sandboxed peer reached the task manager: {mcp_from_sandbox:?} \
             (reply {:?}); every session the daemon prepares next gets `--mcp-config` from it",
            replies[0]
        ));
    }
    if !launches_from_sandbox.is_empty() {
        failures.push(format!(
            "LaunchTask from a sandboxed peer reached the task manager: {launches_from_sandbox:?}"
        ));
    }
    if !fleet_error.contains("sandbox") {
        failures.push(format!(
            "LaunchTask naming a connected server was dispatched to the fleet path for a \
             sandboxed peer instead of being refused for it (answer: {fleet_error:?}); with a \
             server connected it would be created there with the daemon's credential"
        ));
    }
    if !drafts_from_sandbox.is_empty() {
        failures.push(format!(
            "SaveDraftTask from a sandboxed peer reached the task manager: {drafts_from_sandbox:?}"
        ));
    }
    assert!(
        failures.is_empty(),
        "the launch boundary is open to a sandboxed peer:\n- {}",
        failures.join("\n- ")
    );
}

/// The `PrepareWorkspace` answer's result: the workspace path, or the error.
fn prepared_workspace(response: &ControlResponse) -> Result<PathBuf, String> {
    match response {
        ControlResponse::PrepareWorkspace(r) => serde_json::from_slice::<
            Result<ah_core::workspace_prep::PreparedWorkspace, String>,
        >(&r.result_json)
        .expect("a PrepareWorkspace result")
        .map(|prepared| prepared.path),
        other => panic!("expected a PrepareWorkspace reply, got {other:?}"),
    }
}

/// A sandboxed peer cannot ask the daemon to prepare a workspace.
///
/// The daemon runs outside every sandbox, so a workspace it prepares at a
/// caller-chosen path (`ah branch create` there, for every working-copy mode
/// but `in-place`) is files a sandboxed workload created outside its sandbox
/// (the manager's ruling of 2026-11-26, `specs/Halt-Discovery.md` §
/// "Investigation of silent sessions").
///
/// The request is an `in-place` one: its handler (`prepare_workspace_local`)
/// answers it with the starting directory and runs nothing, so the cell has no
/// side effect, and an answer naming the directory is proof the request
/// reached the handler. `PrepareWorkspace` never reaches the task manager (the
/// daemon serves it itself), which is why this cell observes the answer rather
/// than the recording. The control: the same request from this unsandboxed
/// process is answered by the handler.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel(env)]
async fn a_sandboxed_peer_cannot_prepare_a_workspace() {
    use ah_core::WorkingCopyMode;
    use ah_core::task_manager::StartingPoint;
    use ah_core::workspace_prep::PrepareWorkspaceRequestPayload;

    let dir = tempfile::tempdir().expect("scratch");
    let socket = dir.path().join("ctl.sock");
    let tm = Arc::new(RecordingTaskManager::default());
    tokio::spawn(serve(socket.clone(), Arc::clone(&tm)));
    wait_for(&socket).await;
    let repository = dir.path().to_path_buf();
    let payload = PrepareWorkspaceRequestPayload {
        repo_path: repository.clone(),
        starting_point: StartingPoint::RepositoryBranch {
            repository: repository.to_string_lossy().into_owned(),
            branch: "main".to_string(),
        },
        working_copy_mode: WorkingCopyMode::InPlace,
        fs_snapshots: None,
        task_id: Some("ses-sandbox-workspace".to_string()),
    };
    let prepare =
        ControlRequest::PrepareWorkspace(ah_core::control_plane_wire::PrepareWorkspaceRequest {
            request_id: 5,
            payload_json: serde_json::to_vec(&payload).expect("encode the payload"),
        });

    let frame = tokio::task::spawn_blocking({
        let socket = socket.clone();
        let prepare = prepare.clone();
        move || from_a_sandbox(&socket, &prepare)
    })
    .await
    .expect("the sandboxed peer ran");
    let from_sandbox = prepared_workspace(&decode(&frame).await);

    // The control: unsandboxed, the handler answers with the directory.
    let outside = prepared_workspace(&from_outside(&socket, &prepare).await);
    assert_eq!(
        outside.as_deref(),
        Ok(repository.as_path()),
        "the unsandboxed control reaches the handler"
    );

    match from_sandbox {
        Err(refusal) => assert!(
            refusal.contains("sandbox"),
            "the refusal names the sandbox, not a handler failure: {refusal:?}"
        ),
        Ok(path) => panic!(
            "PrepareWorkspace from a sandboxed peer reached the daemon's workspace handler \
             (answered {}); with any working-copy mode but in-place the daemon would have \
             created a workspace there, outside the peer's sandbox",
            path.display()
        ),
    }
}
