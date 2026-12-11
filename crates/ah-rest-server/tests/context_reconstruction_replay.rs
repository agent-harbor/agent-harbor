// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `specs/Agent-Time-Travel.md`, "Restarting the agent from a SessionMoment":
//! an agent that cannot resume a restored session is launched fresh with its
//! prompt turns replayed, and the session is annotated with
//! `contextReconstruction: "replay"`, which clients show as a hint, together
//! with a clear warning.
//!
//! These tests drive the two REST paths that restore an agent's context, a
//! session branch and a dormant-session resume, for `agy` (which cannot
//! resume, `ah_core::agent_restore_support`) and read the result back through
//! the REST representation of the session.
//!
//! @tag agent-time-travel
//! @tag integration
//! @spec specs/Agent-Time-Travel.md

use std::{
    collections::HashMap,
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use ah_core::AgentLaunchConfig;
use ah_core::observed_events::{
    AgentType, ObservedEvent, ObservedEventKind, ObservedEventTimeline, SessionMetadata,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_fs_snapshots::{
    FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, SnapshotInfo,
    SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};
use ah_rest_api_contract::{
    CreateSessionFsSnapshotRequest, CreateTaskRequest, OutputConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType, SessionBranchRequest, SessionBranchResponse, SessionEvent,
    SessionLogLevel, SessionStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::dependencies::TaskController;
use ah_rest_server::models::SessionStore;
use ah_rest_server::resume_machinery::{
    CONTEXT_RECONSTRUCTION_EVENT_KIND, ProductionResumeMachinery, ProviderFactory, ResumeLauncher,
};
use ah_rest_server::session_delivery::RestSessionResumer;
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use ah_running_agent::mock::MockRunningAgent;
use ah_running_agent::{RunningAgentResult, SessionResumer, SharedRunningAgent};
use async_trait::async_trait;
use serde_json::Value;
use tokio::task::JoinHandle;
use uuid::Uuid;

/// A per-test log, reported when the test fails.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-rest-context-reconstruction-{name}-{}.log",
            Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        writeln!(self.file, "{}", msg.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

/// A REST server over read-only dependencies (no task execution), with its
/// session store, which the tests use to stage parent sessions.
async fn start_server(temp: &Path) -> anyhow::Result<(RunningServer, Arc<dyn SessionStore>)> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, abort_handles): (AppState, _) = deps.into_state_with_abort_handles();
    assert!(
        abort_handles.is_empty(),
        "read-only dependencies start no task execution"
    );
    let store = state.session_store.clone();

    let config = state.config.clone();
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_for_health(&base_url).await;
    Ok((RunningServer { base_url, handle }, store))
}

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn task_request(workspace: &Path, prompt: &str) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: prompt.to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// A two-turn history: one user turn, one agent reply.
fn history(agent_type: AgentType, session_id: &str, cwd: &Path) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(session_id.to_string(), cwd.to_path_buf());
    let mut timeline = ObservedEventTimeline::new(agent_type, metadata);
    timeline.push_event(ObservedEvent::new(
        "e1".into(),
        ObservedEventKind::UserMessage {
            content: "first user turn".into(),
        },
        0,
    ));
    timeline.push_event(ObservedEvent::new(
        "e2".into(),
        ObservedEventKind::AgentMessage {
            content: "first agent reply".into(),
            is_thinking: false,
        },
        10,
    ));
    timeline
}

/// Make the stored session `session_id` a session of `software` with
/// `timeline` as its observed history.
async fn stage_parent(
    store: &Arc<dyn SessionStore>,
    session_id: &str,
    software: AgentSoftware,
    agent_type: AgentType,
    workspace: &Path,
) {
    let mut internal = store
        .get_session(session_id)
        .await
        .expect("read session")
        .expect("session exists");
    internal.session.agent.agent.software = software;
    internal.observed_timeline = Some(history(agent_type, session_id, workspace));
    store.update_session(session_id, &internal).await.expect("stage parent session");
}

async fn session_json(base_url: &str, session_id: &str) -> Value {
    let response = reqwest::get(format!("{base_url}/api/v1/sessions/{session_id}"))
        .await
        .expect("GET session");
    assert!(
        response.status().is_success(),
        "GET session: {}",
        response.status()
    );
    response.json().await.expect("session JSON")
}

/// Create a session of `software` with a two-turn history, snapshot it and
/// branch it with an injected message.
async fn branch_of(
    client: &RestClient,
    store: &Arc<dyn SessionStore>,
    temp: &Path,
    log: &mut TestLog,
    software: AgentSoftware,
    agent_type: AgentType,
    name: &str,
) -> SessionBranchResponse {
    let workspace = temp.join(format!("workspace-{name}"));
    fs::create_dir_all(&workspace).expect("workspace");
    fs::write(workspace.join("story.txt"), "base\n").expect("seed file");
    let task = client
        .create_task(&task_request(&workspace, &format!("{name} parent")))
        .await
        .expect("create parent");
    let parent_id = task.session_ids.first().expect("parent session id").clone();
    let snapshot = client
        .create_session_fs_snapshot(
            &parent_id,
            &CreateSessionFsSnapshotRequest {
                label: Some("fork point".to_string()),
                description: None,
            },
        )
        .await
        .expect("snapshot the parent");
    stage_parent(store, &parent_id, software, agent_type, &workspace).await;
    let branch = client
        .branch_session(
            &parent_id,
            &SessionBranchRequest {
                snapshot_id: Some(snapshot.id.clone()),
                name: Some(format!("{name}-child")),
                injected_message: Some("continue from the branch".to_string()),
                ..SessionBranchRequest::default()
            },
        )
        .await
        .expect("branch the parent");
    log.record(format!("{name}: parent {parent_id} child {}", branch.id));
    branch
}

/// Branching an `agy` session, which cannot resume, launches the child fresh
/// with the parent's user turn and the injected message replayed as its
/// prompt; the branch response and the child session both say
/// `contextReconstruction: "replay"` and carry the warning, and the child's
/// events carry the warning as a `warn` log. A branch of an agent that
/// resumes is not annotated.
#[tokio::test]
async fn a_branch_restored_by_prompt_replay_is_annotated_and_warns() -> anyhow::Result<()> {
    let mut log = TestLog::new("branch");
    let temp = tempfile::tempdir()?;
    let (server, store) = start_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;

    let replayed = branch_of(
        &client,
        &store,
        temp.path(),
        &mut log,
        AgentSoftware::AntiGravity,
        AgentType::AntiGravity,
        "agy",
    )
    .await;
    assert_eq!(replayed.context_reconstruction.as_deref(), Some("replay"));
    let warning = replayed.context_reconstruction_warning.clone().expect("a replay warning");
    assert!(warning.contains("AntiGravity"), "{warning}");
    assert!(warning.contains("prompt replay"), "{warning}");

    let child = session_json(&server.base_url, &replayed.id).await;
    log.record(format!("agy child: {child}"));
    assert_eq!(child["contextReconstruction"], "replay", "{child}");
    assert_eq!(
        child["contextReconstructionWarning"],
        warning.as_str(),
        "{child}"
    );
    assert_eq!(
        child["task"]["prompt"], "first user turn\n\ncontinue from the branch",
        "the child replays the parent's user turn, then the injected message: {child}"
    );
    let events = store.get_session_events(&replayed.id).await?;
    assert!(
        events.iter().any(|event| matches!(
            event,
            SessionEvent::Log(entry)
                if entry.level == SessionLogLevel::Warn && entry.message == warning.as_bytes()
        )),
        "the child's events carry the warning: {events:?}"
    );

    let resumed = branch_of(
        &client,
        &store,
        temp.path(),
        &mut log,
        AgentSoftware::Claude,
        AgentType::ClaudeCode,
        "claude",
    )
    .await;
    assert_eq!(resumed.context_reconstruction, None);
    assert_eq!(resumed.context_reconstruction_warning, None);
    let child = session_json(&server.base_url, &resumed.id).await;
    assert!(child.get("contextReconstruction").is_none(), "{child}");
    assert_eq!(
        child["task"]["prompt"], "continue from the branch",
        "{child}"
    );

    server.stop().await;
    Ok(())
}

/// A snapshot provider that branches into a real temp directory.
struct TempWorkspaceProvider {
    root: PathBuf,
}

impl FsSnapshotProvider for TempWorkspaceProvider {
    fn kind(&self) -> SnapshotProviderKind {
        SnapshotProviderKind::AgentHarborFs
    }
    fn detect_capabilities(&self, _repo: &Path) -> ProviderCapabilities {
        ProviderCapabilities {
            kind: SnapshotProviderKind::AgentHarborFs,
            score: 100,
            supports_cow_overlay: true,
            notes: vec![],
            metadata: HashMap::new(),
        }
    }
    fn prepare_writable_workspace(
        &self,
        _repo: &Path,
        mode: WorkingCopyMode,
    ) -> ah_fs_snapshots::Result<PreparedWorkspace> {
        fs::create_dir_all(&self.root).expect("fork workspace");
        Ok(PreparedWorkspace {
            exec_path: self.root.clone(),
            working_copy: mode,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token: "temp-token".to_string(),
        })
    }
    fn snapshot_now(
        &self,
        _ws: &PreparedWorkspace,
        label: Option<&str>,
    ) -> ah_fs_snapshots::Result<SnapshotRef> {
        Ok(SnapshotRef {
            id: "temp-snap".to_string(),
            label: label.map(String::from),
            provider: SnapshotProviderKind::AgentHarborFs,
            meta: HashMap::new(),
        })
    }
    fn mount_readonly(&self, _snap: &SnapshotRef) -> ah_fs_snapshots::Result<PathBuf> {
        Ok(self.root.clone())
    }
    fn branch_from_snapshot(
        &self,
        _snap: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> ah_fs_snapshots::Result<PreparedWorkspace> {
        self.prepare_writable_workspace(Path::new("/"), mode)
    }
    fn list_snapshots(&self, _dir: &Path) -> ah_fs_snapshots::Result<Vec<SnapshotInfo>> {
        Ok(vec![])
    }
    fn cleanup(&self, _token: &str) -> ah_fs_snapshots::Result<()> {
        Ok(())
    }
}

/// The mocked process boundary: records the launch config and adopts a mock
/// agent under the session's id.
#[derive(Default)]
struct RecordingLauncher {
    launched: std::sync::Mutex<Vec<AgentLaunchConfig>>,
}

#[async_trait]
impl ResumeLauncher for RecordingLauncher {
    async fn launch(
        &self,
        session_id: &str,
        launch_config: &AgentLaunchConfig,
    ) -> RunningAgentResult<SharedRunningAgent> {
        self.launched.lock().unwrap().push(launch_config.clone());
        Ok(Arc::new(MockRunningAgent::new(session_id, vec![])) as SharedRunningAgent)
    }
}

struct NoopController;

#[async_trait]
impl TaskController for NoopController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

/// Resuming a dormant `agy` session restores it by prompt replay; the
/// session then says `contextReconstruction: "replay"` with the warning, and
/// its events carry the warning as a `warn` log next to the structured
/// record.
#[tokio::test]
async fn a_dormant_resume_by_prompt_replay_is_annotated_and_warns() -> anyhow::Result<()> {
    let mut log = TestLog::new("resume");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    let (server, store) = start_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;

    let task = client.create_task(&task_request(&workspace, "agy session")).await?;
    let session_id = task.session_ids.first().expect("session id").clone();
    stage_parent(
        &store,
        &session_id,
        AgentSoftware::AntiGravity,
        AgentType::AntiGravity,
        &workspace,
    )
    .await;
    let mut internal = store.get_session(&session_id).await?.expect("session");
    internal.session.status = SessionStatus::Paused;
    store.update_session(&session_id, &internal).await?;

    let launcher = Arc::new(RecordingLauncher::default());
    let root = temp.path().join("fork");
    let factory: ProviderFactory = Arc::new(move |_workspace: &Path| {
        Ok(Arc::new(TempWorkspaceProvider { root: root.clone() }) as _)
    });
    let machinery =
        ProductionResumeMachinery::new(factory, launcher.clone()).without_import_session();
    let resumer = RestSessionResumer::continuation(
        store.clone(),
        Arc::new(NoopController),
        ah_local_db::TenantContext::default().org_id().as_str().to_string(),
    )
    .with_machinery(Arc::new(machinery));
    let handle = resumer.resume(&session_id).await.expect("resume the agy session");

    let launched = launcher.launched.lock().unwrap().clone();
    assert_eq!(launched.len(), 1);
    assert!(!launched[0].resume_mode, "agy is launched fresh");
    assert_eq!(launched[0].replay_turns, ["first user turn"]);

    let session = session_json(&server.base_url, &session_id).await;
    log.record(format!("resumed session: {session}"));
    assert_eq!(session["contextReconstruction"], "replay", "{session}");
    let warning = session["contextReconstructionWarning"]
        .as_str()
        .unwrap_or_else(|| panic!("a replay warning: {session}"))
        .to_string();
    assert!(warning.contains("prompt replay"), "{warning}");

    let events = store.get_session_events(&session_id).await?;
    assert!(
        events.iter().any(|event| matches!(
            event,
            SessionEvent::Orchestration(record)
                if record.kind == CONTEXT_RECONSTRUCTION_EVENT_KIND.as_bytes()
        )),
        "the restore is recorded: {events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            SessionEvent::Log(entry)
                if entry.level == SessionLogLevel::Warn && entry.message == warning.as_bytes()
        )),
        "the warning is in the session's events: {events:?}"
    );

    handle.stop().await.expect("stop");
    server.stop().await;
    Ok(())
}
