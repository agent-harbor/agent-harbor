// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Lifecycle **M2** lowest-layer verification: the production
//! resume-from-dormant continuation machinery.
//!
//! [`ProductionResumeMachinery::resume`] wires the real continuation recipe —
//! reconstruct the canonical history, `SessionForker` (snapshot restore +
//! native session-file regeneration + queued-message injection + per-agent
//! `--resume`/`--session` flags), the check that the agent has an adapter,
//! then launch and adopt under the same session id. These tests run all of that for real;
//! the *only* mocked boundary is the final process spawn (the LLM/network
//! boundary), supplied here as a recording [`ResumeLauncher`].
//! The typed-history regression additionally uses an acknowledgement controller
//! to seed real delivered journal turns without launching a provider; SQLite,
//! projection, reconstruction, filesystem forking and native session-file writing
//! run for real. This complements actual editor/provider scenario acceptance.
//!
//! Validates `specs/Session-Lifecycle.md` (§Resume / Continuation) and
//! the M2 milestone in `milestones/Session-Lifecycle.milestones.org`.
//!
//! @tag session-lifecycle
//! @tag integration
//! @spec specs/Session-Lifecycle.md

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_core::AgentLaunchConfig;
use ah_core::observed_events::{
    AgentType, ObservedEvent, ObservedEventKind, ObservedEventTimeline, SessionMetadata,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_fs_snapshots::{
    FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, SnapshotInfo,
    SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};
use ah_local_db::TenantContext;
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionDeliverer, SessionEvent, SessionLogLevel, SessionStatus,
};
use ah_rest_server::dependencies::TaskController;
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use ah_rest_server::resume_machinery::{
    ProductionResumeMachinery, ProviderFactory, ResumeContext, ResumeLauncher,
};
use ah_rest_server::session_delivery::RestSessionResumer;
use ah_running_agent::mock::MockRunningAgent;
use ah_running_agent::{RunningAgent, RunningAgentResult, SessionResumer, SharedRunningAgent};
use async_trait::async_trait;
use mock_agent::MockAgentSessionWriter;

/// A snapshot provider that branches into a fresh real temp directory, so the
/// forker genuinely restores a workspace and writes the regenerated native
/// session file there. Nothing about the fork/import recipe is faked.
struct TempWorkspaceProvider {
    root: PathBuf,
}

impl TempWorkspaceProvider {
    fn new(root: PathBuf) -> Self {
        Self { root }
    }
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
            metadata: std::collections::HashMap::new(),
        }
    }
    fn prepare_writable_workspace(
        &self,
        _repo: &Path,
        mode: WorkingCopyMode,
    ) -> ah_fs_snapshots::Result<PreparedWorkspace> {
        std::fs::create_dir_all(&self.root).unwrap();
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
            meta: std::collections::HashMap::new(),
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
        std::fs::create_dir_all(&self.root).unwrap();
        Ok(PreparedWorkspace {
            exec_path: self.root.clone(),
            working_copy: mode,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token: "temp-token".to_string(),
        })
    }
    fn list_snapshots(&self, _dir: &Path) -> ah_fs_snapshots::Result<Vec<SnapshotInfo>> {
        Ok(vec![])
    }
    fn cleanup(&self, _token: &str) -> ah_fs_snapshots::Result<()> {
        Ok(())
    }
}

/// The mocked boundary: a launcher that records the launch config it received
/// and returns a real [`MockRunningAgent`] adopted under the same session id.
#[derive(Default)]
struct RecordingLauncher {
    launched: Mutex<Vec<(String, AgentLaunchConfig)>>,
    produced: Mutex<Vec<Arc<MockRunningAgent>>>,
}

impl RecordingLauncher {
    fn last_produced(&self) -> Arc<MockRunningAgent> {
        self.produced.lock().unwrap().last().cloned().expect("a process was launched")
    }
}

#[async_trait]
impl ResumeLauncher for RecordingLauncher {
    async fn launch(
        &self,
        session_id: &str,
        launch_config: &AgentLaunchConfig,
    ) -> RunningAgentResult<SharedRunningAgent> {
        self.launched
            .lock()
            .unwrap()
            .push((session_id.to_string(), launch_config.clone()));
        let agent = Arc::new(MockRunningAgent::new(session_id, vec![]));
        self.produced.lock().unwrap().push(agent.clone());
        Ok(agent as SharedRunningAgent)
    }
}

#[derive(Default)]
struct MismatchedLauncher {
    produced: Mutex<Option<Arc<MockRunningAgent>>>,
}

struct StatusCheckingLauncher {
    store: Arc<dyn SessionStore>,
    observed: Mutex<Vec<SessionStatus>>,
}

#[async_trait]
impl ResumeLauncher for StatusCheckingLauncher {
    async fn launch(
        &self,
        session_id: &str,
        _launch_config: &AgentLaunchConfig,
    ) -> RunningAgentResult<SharedRunningAgent> {
        let status = self
            .store
            .get_session(session_id)
            .await
            .map_err(|error| ah_running_agent::RunningAgentError::Transport(error.to_string()))?
            .expect("resume session must remain durable during launch")
            .session
            .status;
        self.observed.lock().unwrap().push(status);
        Ok(Arc::new(MockRunningAgent::new(session_id, vec![])))
    }
}

#[derive(Default)]
struct NoopController;

#[derive(Default)]
struct HistoryAcknowledgementController {
    prompts: Mutex<Vec<String>>,
}

#[async_trait]
impl TaskController for HistoryAcknowledgementController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        true
    }
    async fn send_prompt(
        &self,
        _session_id: &str,
        message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        self.prompts.lock().unwrap().push(message.into());
        Ok(())
    }
}

#[async_trait]
impl TaskController for NoopController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

#[async_trait]
impl ResumeLauncher for MismatchedLauncher {
    async fn launch(
        &self,
        _session_id: &str,
        _launch_config: &AgentLaunchConfig,
    ) -> RunningAgentResult<SharedRunningAgent> {
        let agent = Arc::new(MockRunningAgent::new("wrong-session", vec![]));
        *self.produced.lock().unwrap() = Some(agent.clone());
        Ok(agent)
    }
}

struct FailureLog(PathBuf);

impl Drop for FailureLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            use std::io::Write as _;

            let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.0.display()
            );
        }
    }
}

/// Build a `ResumeContext` for a mock-agent session with a prior history of two
/// turns, a workspace at `workspace`, and one queued continuation message.
fn make_context(session_id: &str, workspace: PathBuf) -> ResumeContext {
    // Reconstructed "pre-dormant" history: an observed timeline with two turns.
    let metadata = SessionMetadata::new(session_id.to_string(), workspace.clone());
    let mut timeline = ObservedEventTimeline::new(AgentType::MockAgent, metadata);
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
        0,
    ));

    ResumeContext {
        session_id: session_id.to_string(),
        resume_generation: "resume-generation-1".to_string(),
        agent_type: AgentType::MockAgent,
        // No adapter check for the mock agent (no matching AgentExecutor); the
        // forker still regenerates + injects for real.
        agent_name: None,
        workspace_path: workspace,
        workspace_provider: None,
        history: vec![],
        observed_timeline: Some(timeline),
        queued_messages: vec!["please continue the task".to_string()],
    }
}

fn machinery(root: PathBuf, launcher: Arc<RecordingLauncher>) -> ProductionResumeMachinery {
    let factory: ProviderFactory =
        Arc::new(move |_ws: &Path| Ok(Arc::new(TempWorkspaceProvider::new(root.clone())) as _));
    let mut m = ProductionResumeMachinery::new(factory, launcher);
    m.register_writer(
        AgentType::MockAgent,
        Arc::new(MockAgentSessionWriter::new()),
    );
    m
}

fn task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "resume activation barrier".into(),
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
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: std::collections::HashMap::new(),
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
        labels: std::collections::HashMap::new(),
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

#[tokio::test]
async fn resumed_runtime_identity_mismatch_is_stopped_and_rejected() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let log = PathBuf::from("target/test-logs/ah-rest-server").join(format!(
        "resume-runtime-identity-mismatch-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(log.parent().expect("log parent")).expect("create log directory");
    let _failure_log = FailureLog(log.clone());
    let launcher = Arc::new(MismatchedLauncher::default());
    let factory: ProviderFactory = {
        let root = tmp.path().join("fork");
        Arc::new(move |_workspace: &Path| {
            Ok(Arc::new(TempWorkspaceProvider::new(root.clone())) as _)
        })
    };
    let mut machinery = ProductionResumeMachinery::new(factory, launcher.clone());
    machinery.register_writer(
        AgentType::MockAgent,
        Arc::new(MockAgentSessionWriter::new()),
    );

    let error = match machinery
        .resume(make_context(
            "expected-session",
            tmp.path().join("workspace"),
        ))
        .await
    {
        Ok(_) => panic!("mismatched runtime identity must fail closed"),
        Err(error) => error,
    };
    let produced = launcher.produced.lock().unwrap().clone().expect("launcher ran");
    let running = produced.is_running().await;
    std::fs::write(
        &log,
        format!("error={error} wrong_runtime_running={running}\n"),
    )
    .expect("write test log");
    assert!(error.to_string().contains("identity mismatch"));
    assert!(
        !running,
        "mismatched child must be stopped before returning the error"
    );
}

/// Agent Session Supervision M2 P9b: a resume whose agent name resolves to no
/// agent adapter is refused before any process starts, with the durable
/// workspace kept; it is never launched without its regenerated native
/// session imported. The production factory (`ah_agents::agent_by_name`)
/// runs; only the name is one no adapter has.
#[tokio::test]
async fn test_resume_machinery_refuses_an_agent_name_with_no_adapter() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let launcher = Arc::new(RecordingLauncher::default());
    let machinery = machinery(tmp.path().join("fork"), launcher.clone());
    let mut ctx = make_context("unknown-adapter-session", tmp.path().join("workspace"));
    ctx.agent_name = Some("no-such-agent-adapter".to_string());

    let error = match machinery.resume(ctx).await {
        Ok(_) => panic!("a resume with no agent adapter must be refused"),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("no agent adapter is named \"no-such-agent-adapter\""),
        "{error}"
    );
    assert!(error.contains("durable workspace retained"), "{error}");
    assert!(
        launcher.launched.lock().unwrap().is_empty(),
        "no process may start without the imported session"
    );

    // Control: the same context with no agent name (a pure test double) has
    // no import step and resumes.
    let ctx = make_context("no-adapter-session", tmp.path().join("workspace"));
    machinery.resume(ctx).await.expect("a context with no agent name resumes");
    assert_eq!(launcher.launched.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn rest_resume_persists_resuming_before_runtime_launch() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let log = PathBuf::from("target/test-logs/ah-rest-server").join(format!(
        "rest-resume-activation-barrier-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(log.parent().expect("log parent")).expect("create log directory");
    let _failure_log = FailureLog(log.clone());

    let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("db"));
    let store = Arc::new(DatabaseSessionStore::new(db.clone()));
    let session_id = store
        .create_session(&task_request())
        .await
        .expect("create session")
        .pop()
        .expect("created session id");
    let mut internal =
        store.get_session(&session_id).await.expect("read session").expect("session");
    internal.session.status = SessionStatus::Paused;
    internal.session.workspace.mount_path = tmp.path().join("workspace").display().to_string();
    store
        .update_session(&session_id, &internal)
        .await
        .expect("persist dormant session");

    let store_for_launcher: Arc<dyn SessionStore> = store.clone();
    let launcher = Arc::new(StatusCheckingLauncher {
        store: store_for_launcher.clone(),
        observed: Mutex::new(Vec::new()),
    });
    let root = tmp.path().join("fork");
    let factory: ProviderFactory = Arc::new(move |_workspace: &Path| {
        Ok(Arc::new(TempWorkspaceProvider::new(root.clone())) as _)
    });
    let machinery =
        ProductionResumeMachinery::new(factory, launcher.clone()).without_adapter_check();
    let resumer = RestSessionResumer::continuation(
        store_for_launcher,
        Arc::new(NoopController),
        TenantContext::default().org_id().as_str().to_string(),
    )
    .with_machinery(Arc::new(machinery));

    let handle = resumer.resume(&session_id).await.expect("resume session");
    let observed = launcher.observed.lock().unwrap().clone();
    let final_status = store
        .get_session(&session_id)
        .await
        .expect("read final session")
        .expect("session")
        .session
        .status;
    std::fs::write(
        &log,
        format!(
            "session_id={session_id}\nlaunch_status={observed:?}\nfinal_status={final_status:?}\n"
        ),
    )
    .expect("write test log");

    assert_eq!(handle.session_id(), session_id);
    assert_eq!(
        observed,
        vec![SessionStatus::Resuming],
        "the durable owner must be live before runtime launch can start"
    );
    assert_eq!(final_status, SessionStatus::Running);
}

/// Resume produces a new `RunningAgent` adopted by the same `Session` id with no
/// history discontinuity: the freshly forked native session file contains the
/// pre-dormant history *and* the injected continuation message, in order.
#[tokio::test]
async fn typed_durable_initial_and_followups_regenerate_native_continuation() {
    let tmp = tempfile::tempdir().expect("real filesystem fixture");
    let url = format!(
        "sqlite:{}",
        tmp.path().join("typed-resume.sqlite").display()
    );
    let db = Arc::new(ah_local_db::Database::open(&url, &Default::default()).await.unwrap());
    let store: Arc<dyn SessionStore> = Arc::new(DatabaseSessionStore::new(db.clone()));
    let id = store.create_session(&task_request()).await.unwrap().pop().unwrap();
    let mut internal = store.get_session(&id).await.unwrap().unwrap();
    internal.session.status = SessionStatus::Running;
    store.update_session(&id, &internal).await.unwrap();
    let initial = internal.session.task.prompt.clone();
    store
        .add_session_event(
            &id,
            SessionEvent::user_input(initial.clone(), "text", None, Some("user".into()), 1),
        )
        .await
        .unwrap();
    store
        .add_session_event(
            &id,
            SessionEvent::log(
                SessionLogLevel::Info,
                "assistant before follow-up".into(),
                None,
                2,
            ),
        )
        .await
        .unwrap();
    let controller = Arc::new(HistoryAcknowledgementController::default());
    for _ in 0..2 {
        ah_rest_server::session_delivery::deliver_to_session(
            store.clone(),
            Some(controller.clone()),
            None,
            &id,
            SessionStatus::Running,
            "identical typed follow-up",
            SessionDeliverer::Human,
        )
        .await
        .expect("actual delivered journal input");
    }
    store
        .add_session_event(
            &id,
            SessionEvent::log(
                SessionLogLevel::Info,
                "user: archived human turn".into(),
                None,
                3,
            ),
        )
        .await
        .unwrap();
    store
        .add_session_event(
            &id,
            SessionEvent::log(
                SessionLogLevel::Info,
                "manager: existing manager message".into(),
                None,
                4,
            ),
        )
        .await
        .unwrap();
    let history = store.get_session_events(&id).await.unwrap();
    assert_eq!(
        history
            .iter()
            .filter(|event| matches!(event, SessionEvent::UserInput(_)))
            .count(),
        3
    );
    assert_eq!(
        controller.prompts.lock().unwrap().as_slice(),
        ["identical typed follow-up", "identical typed follow-up"]
    );
    let workspace = tmp.path().join("workspace");
    let mut richer = ObservedEventTimeline::new(
        AgentType::MockAgent,
        SessionMetadata::new(id.clone(), workspace.clone()),
    );
    richer.push_event(ObservedEvent::new(
        "command-trace-rich-event".into(),
        ObservedEventKind::AgentMessage {
            content: "retained rich reasoning".into(),
            is_thinking: true,
        },
        123,
    ));
    let ctx = ResumeContext {
        session_id: id.clone(),
        resume_generation: "typed-history-generation".into(),
        agent_type: AgentType::MockAgent,
        agent_name: None,
        workspace_path: workspace,
        workspace_provider: None,
        history,
        observed_timeline: Some(richer),
        queued_messages: vec!["actual queued continuation".into()],
    };
    let launcher = Arc::new(RecordingLauncher::default());
    let machine = machinery(tmp.path().join("fork"), launcher.clone());
    let handle = machine
        .resume(ctx)
        .await
        .expect("regenerate native session file through production machinery");
    assert_eq!(handle.session_id(), id);
    // Take what the assertions need and release the guard before the
    // `stop().await` below; a std mutex must not be held across an await.
    let (path, launch_prompt) = {
        let launched = launcher.launched.lock().unwrap();
        assert_eq!(launched.len(), 1);
        (
            launched[0].1.session_file_path.clone().expect("actual regenerated file"),
            launched[0].1.launch_prompt(),
        )
    };
    let contents = std::fs::read_to_string(path).unwrap();
    let records: Vec<serde_json::Value> =
        contents.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let users: Vec<_> = records
        .iter()
        .filter(|record| record["type"] == "user_message")
        .map(|record| record["content"].as_str().unwrap())
        .collect();
    assert_eq!(
        users,
        [
            initial.as_str(),
            "identical typed follow-up",
            "identical typed follow-up",
            "archived human turn",
        ],
        "typed and archived inputs retain exact roles/order/cardinality"
    );
    // The queued continuation is the turn the resumed process takes: its
    // launch prompt, not a turn in the regenerated file.
    assert_eq!(launch_prompt.as_deref(), Some("actual queued continuation"));
    assert!(
        records.iter().any(|record| record["type"] == "agent_message"
            && record["content"] == "retained rich reasoning"
            && record["is_thinking"] == true)
    );
    assert!(
        records.iter().any(|record| record["type"] == "agent_message"
            && record["content"] == "manager: existing manager message")
    );
    handle.stop().await.unwrap();
}

#[tokio::test]
async fn test_resume_adopts_handle_same_session_id() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let workspace = tmp.path().join("ws");
    let launcher = Arc::new(RecordingLauncher::default());
    let m = machinery(tmp.path().join("fork"), launcher.clone());

    let ctx = make_context("sess-adopt", workspace);
    let handle = m.resume(ctx).await.expect("resume");

    // (1) Same session id — the handle is adoptable by the same Session.
    assert_eq!(
        handle.session_id(),
        "sess-adopt",
        "resumed handle must share the session id"
    );
    assert!(handle.is_running().await, "resumed handle is live");

    // (2) The launcher received a launch config with the per-agent resume flag
    //     and the regenerated native session-file path (the resume recipe).
    let launched = launcher.launched.lock().unwrap();
    assert_eq!(launched.len(), 1, "exactly one process launched");
    let (launched_id, config) = &launched[0];
    assert_eq!(launched_id, "sess-adopt");
    assert!(config.resume_mode, "resume mode is set");
    let args = config.to_cli_args().unwrap();
    assert!(
        args.iter().any(|a| a == "--resume"),
        "mock-agent resume uses --resume flag, got: {args:?}"
    );
    let session_file =
        config.session_file_path.as_ref().expect("regenerated native session file path");

    // (3) Continuity: the regenerated native session file holds the pre-dormant
    //     history, in order, and the queued continuation is the prompt the
    //     resumed process is launched with — the turn it takes next — proving
    //     no history discontinuity above the Session boundary. The turn is not
    //     also in the file: a resumed agent does not act on a trailing user
    //     turn in its session, and would otherwise take it twice.
    let contents = std::fs::read_to_string(session_file).expect("read regenerated session file");
    let first = contents.find("first user turn").expect("pre-dormant user turn present");
    let reply = contents.find("first agent reply").expect("pre-dormant agent turn present");
    assert!(
        first < reply,
        "history must be continuous and ordered, got:\n{contents}"
    );
    assert!(
        !contents.contains("please continue the task"),
        "the queued turn is the launch prompt, not a turn in the file:\n{contents}"
    );
    assert_eq!(
        config.launch_prompt().as_deref(),
        Some("please continue the task")
    );
}

/// The production writer registration resumes a Codex session with the
/// `cli_version` its source rollout recorded (`SessionMetadata::agent_version`,
/// set by the rollout hook), never the retired `0.1.0` placeholder
/// (`specs/Native-Session-Migration.md` R5). The recorded version keeps this
/// independent of whatever `codex` the machine has installed.
#[tokio::test]
async fn codex_resume_keeps_the_recorded_cli_version() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let launcher = Arc::new(RecordingLauncher::default());
    let root = tmp.path().join("fork");
    let factory: ProviderFactory =
        Arc::new(move |_ws: &Path| Ok(Arc::new(TempWorkspaceProvider::new(root.clone())) as _));
    // Only the built-in writers: Codex is the production `for_forks` writer.
    let machine = ProductionResumeMachinery::new(factory, launcher.clone());

    let mut ctx = make_context("sess-codex", tmp.path().join("ws"));
    ctx.agent_type = AgentType::Codex;
    let timeline = ctx.observed_timeline.as_mut().expect("timeline");
    timeline.agent_type = AgentType::Codex;
    timeline.session = timeline.session.clone().with_agent_version("0.128.0");

    let handle = machine.resume(ctx).await.expect("resume a codex session");
    let (path, args, launch_prompt) = {
        let launched = launcher.launched.lock().unwrap();
        assert_eq!(launched.len(), 1, "exactly one process launched");
        (
            launched[0].1.session_file_path.clone().expect("regenerated rollout"),
            launched[0].1.to_cli_args().unwrap(),
            launched[0].1.launch_prompt(),
        )
    };
    let contents = std::fs::read_to_string(&path).expect("read regenerated rollout");
    let header: serde_json::Value =
        serde_json::from_str(contents.lines().next().expect("a header")).expect("JSON header");
    assert_eq!(header["type"], "session_meta", "{contents}");
    assert_eq!(header["payload"]["cli_version"], "0.128.0", "{contents}");
    // The Agent Harbor session ID is not a thread UUID, so the rollout is
    // stored under a fresh one, named in its file name, and resumed by it.
    let thread_id = header["payload"]["id"].as_str().expect("thread id");
    uuid::Uuid::parse_str(thread_id).expect("a thread UUID");
    let file_name = path.file_name().expect("file name").to_string_lossy().into_owned();
    assert!(
        file_name.starts_with("rollout-") && file_name.ends_with(&format!("-{thread_id}.jsonl")),
        "{}",
        path.display()
    );
    assert_eq!(args[..2], ["resume".to_string(), thread_id.to_string()]);
    assert!(!contents.contains("\"0.1.0\""), "{contents}");
    // `codex exec resume <uuid>` refuses to start without a prompt, and the
    // interactive `codex resume <uuid>` waits for input: the queued turn is
    // the launch prompt, which the Codex launcher passes as `resume`'s
    // `[PROMPT]`, and not also a turn of the rollout.
    assert!(
        !contents.contains("please continue the task"),
        "the queued turn is not a turn of the rollout: {contents}"
    );
    assert_eq!(launch_prompt.as_deref(), Some("please continue the task"));
    handle.stop().await.expect("stop");
}

/// A Claude Code session left Dormant mid-turn (its process lost with the
/// server under it) resumes the conversation it had, not just its first
/// prompt. Its recorded history holds the prompt as typed user input and the
/// agent's tool call and result as `ToolUse` / `ToolResult` events naming the
/// call's id, as the session-file projection records them; the call is
/// recorded twice (started, then completed), and the agent's message and
/// thinking are prefixed log lines.
///
/// The regenerated transcript the resumed process is launched over carries
/// the prompt, the tool call under the id the agent gave it with its input,
/// the result answering that id, and the agent's message without its prefix;
/// the wake-up is the launch prompt, not a turn of the file. Before the fix
/// the reconstruction dropped every tool event, so the transcript held the
/// prompt alone and the resumed agent lost the work of its first launch.
#[tokio::test]
async fn claude_resume_carries_the_recorded_tool_turns() {
    use ah_rest_api_contract::SessionToolStatus;

    let tmp = tempfile::tempdir().expect("tempdir");
    let launcher = Arc::new(RecordingLauncher::default());
    let root = tmp.path().join("fork");
    let factory: ProviderFactory =
        Arc::new(move |_ws: &Path| Ok(Arc::new(TempWorkspaceProvider::new(root.clone())) as _));
    // Only the built-in writers: Claude Code is the production `for_forks`
    // writer, stamped with the version the session recorded.
    let machine = ProductionResumeMachinery::new(factory, launcher.clone());

    let workspace = tmp.path().join("ws");
    let metadata = SessionMetadata::new("sess-claude".to_string(), workspace.clone())
        .with_agent_version("2.1.312");
    let read_args = serde_json::json!({ "file_path": "/work/a.txt" });
    let history = vec![
        SessionEvent::user_input("Read a.txt, then report.".into(), "text", None, None, 1),
        SessionEvent::log(
            SessionLogLevel::Info,
            "[session-file:thinking] The file comes first.".into(),
            None,
            2,
        ),
        SessionEvent::log(
            SessionLogLevel::Info,
            "[session-file:agent] Reading the file.".into(),
            None,
            3,
        ),
        SessionEvent::tool_use(
            "Read".into(),
            read_args.to_string(),
            "toolu_0000".into(),
            SessionToolStatus::Started,
            4,
        ),
        SessionEvent::tool_use(
            "Read".into(),
            read_args.to_string(),
            "toolu_0000".into(),
            SessionToolStatus::Completed,
            5,
        ),
        SessionEvent::tool_result(
            "Read".into(),
            "contents of a.txt".into(),
            "toolu_0000".into(),
            SessionToolStatus::Completed,
            6,
        ),
        // A result whose call is not in the history cannot be a turn.
        SessionEvent::tool_result(
            "Read".into(),
            "an orphaned result".into(),
            "toolu_9999".into(),
            SessionToolStatus::Completed,
            7,
        ),
    ];
    let ctx = ResumeContext {
        session_id: "sess-claude".to_string(),
        resume_generation: "resume-generation-1".to_string(),
        agent_type: AgentType::ClaudeCode,
        // The adapter check is covered elsewhere; this test reads the
        // transcript the forker regenerated.
        agent_name: None,
        workspace_path: workspace.clone(),
        workspace_provider: None,
        history,
        observed_timeline: Some(ObservedEventTimeline::new(AgentType::ClaudeCode, metadata)),
        queued_messages: vec!["Call trace_info again.".to_string()],
    };

    let workspace_for_assert = workspace;
    let handle = machine.resume(ctx).await.expect("resume a claude session");
    let (path, launch_prompt, recover_from) = {
        let launched = launcher.launched.lock().unwrap();
        assert_eq!(launched.len(), 1, "exactly one process launched");
        (
            launched[0].1.session_file_path.clone().expect("regenerated transcript"),
            launched[0].1.launch_prompt(),
            launched[0].1.recover_from_cwd.clone(),
        )
    };
    // The launcher is told where the lost execution ran, so it can resume
    // that execution's own transcript when the history is behind it.
    assert_eq!(
        recover_from.as_deref(),
        Some(workspace_for_assert.as_path())
    );
    let contents = std::fs::read_to_string(&path).expect("read regenerated transcript");
    let entries: Vec<serde_json::Value> = contents
        .lines()
        .map(|line| serde_json::from_str(line).expect("a JSONL entry"))
        .filter(|entry: &serde_json::Value| {
            matches!(entry["type"].as_str(), Some("user" | "assistant"))
        })
        .collect();
    let blocks = |entry: &serde_json::Value| -> Vec<serde_json::Value> {
        match &entry["message"]["content"] {
            serde_json::Value::Array(blocks) => blocks.clone(),
            serde_json::Value::String(text) => {
                vec![serde_json::json!({ "type": "text", "text": text })]
            }
            other => panic!("unexpected content {other}: {contents}"),
        }
    };
    let turns: Vec<(String, Vec<serde_json::Value>)> = entries
        .iter()
        .map(|entry| {
            (
                entry["type"].as_str().unwrap_or_default().to_string(),
                blocks(entry),
            )
        })
        .collect();
    assert_eq!(turns.len(), 4, "prompt, message, call, result: {contents}");

    assert_eq!(turns[0].0, "user", "{contents}");
    assert_eq!(
        turns[0].1[0]["text"], "Read a.txt, then report.",
        "{contents}"
    );
    assert_eq!(turns[1].0, "assistant", "{contents}");
    assert_eq!(turns[1].1[0]["text"], "Reading the file.", "{contents}");
    assert_eq!(turns[2].0, "assistant", "{contents}");
    assert_eq!(turns[2].1.len(), 1, "one call, recorded twice: {contents}");
    assert_eq!(turns[2].1[0]["type"], "tool_use", "{contents}");
    assert_eq!(
        turns[2].1[0]["id"], "toolu_0000",
        "the agent's own call id: {contents}"
    );
    assert_eq!(turns[2].1[0]["name"], "Read", "{contents}");
    assert_eq!(turns[2].1[0]["input"], read_args, "{contents}");
    assert_eq!(turns[3].0, "user", "{contents}");
    assert_eq!(turns[3].1[0]["type"], "tool_result", "{contents}");
    assert_eq!(turns[3].1[0]["tool_use_id"], "toolu_0000", "{contents}");
    assert!(
        contents.contains("contents of a.txt"),
        "the call's result is in the transcript: {contents}"
    );
    for absent in [
        "an orphaned result",
        "The file comes first.",
        "[session-file:",
        "Call trace_info",
    ] {
        assert!(
            !contents.contains(absent),
            "{absent:?} is not in the transcript: {contents}"
        );
    }
    assert_eq!(launch_prompt.as_deref(), Some("Call trace_info again."));
    handle.stop().await.expect("stop");
}

/// Every regular file under `dir`, found without following a symbolic link.
#[cfg(unix)]
fn regular_files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(here) = pending.pop() {
        for entry in std::fs::read_dir(&here).expect("list a workspace directory") {
            let path = entry.expect("a directory entry").path();
            let kind = std::fs::symlink_metadata(&path).expect("examine an entry").file_type();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                found.push(path);
            }
        }
    }
    found
}

/// Resume a dormant Claude Code session whose fork workspace `fork` holds
/// what `prepare` puts into it, with the production executor factory
/// (`ah_agents::agent_by_name` resolves `claude` to Claude Code's adapter, so
/// the adapter step runs) and the built-in writers.
#[cfg(unix)]
async fn resume_claude_into(
    tmp: &Path,
    fork: &Path,
    session_id: &str,
) -> (
    Arc<RecordingLauncher>,
    RunningAgentResult<SharedRunningAgent>,
) {
    let launcher = Arc::new(RecordingLauncher::default());
    let root = fork.to_path_buf();
    let factory: ProviderFactory =
        Arc::new(move |_ws: &Path| Ok(Arc::new(TempWorkspaceProvider::new(root.clone())) as _));
    let machine = ProductionResumeMachinery::new(factory, launcher.clone());
    let workspace = tmp.join("ws");
    let metadata = SessionMetadata::new(session_id.to_string(), workspace.clone())
        .with_agent_version("2.1.312");
    let ctx = ResumeContext {
        session_id: session_id.to_string(),
        resume_generation: "resume-generation-1".to_string(),
        agent_type: AgentType::ClaudeCode,
        agent_name: Some("claude".to_string()),
        workspace_path: workspace,
        workspace_provider: None,
        history: vec![SessionEvent::user_input(
            "Read a.txt, then report.".into(),
            "text",
            None,
            None,
            1,
        )],
        observed_timeline: Some(ObservedEventTimeline::new(AgentType::ClaudeCode, metadata)),
        queued_messages: vec!["Continue.".to_string()],
    };
    let resumed = machine.resume(ctx).await;
    (launcher, resumed)
}

/// No session archive anywhere under `fork`.
#[cfg(unix)]
fn assert_no_session_archive(fork: &Path) {
    let archives: Vec<_> = regular_files_under(fork)
        .into_iter()
        .filter(|file| file.to_string_lossy().ends_with("-resume-session.tar.gz"))
        .collect();
    assert!(archives.is_empty(), "no session archive: {archives:?}");
}

/// A resume reads nothing through a symbolic link in the fork's workspace.
/// The resumed process starts from the native session file the forker wrote
/// there, and nothing else in the workspace is read, copied or packed for it:
/// a link in the agent's config directory (`.claude/planted`, to a file
/// outside the workspace) stays the same link, no file in the workspace
/// receives what it points to, and no session archive is written.
// Mutation: in step 3, pack `executor.config_dir(home)` with
// `tar::Builder::append_dir_all` (which follows links) into
// `<workspace>/claude-resume-session.tar.gz` and unpack it back with
// `tar::Archive::unpack`. `.claude/planted` then becomes a regular file
// holding the outside text, and the first assertion fails.
#[cfg(unix)]
#[tokio::test]
async fn a_resume_reads_nothing_through_a_link_in_the_workspace() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let fork = tmp.path().join("fork");

    // Made-up content in a directory apart from the workspace.
    let elsewhere = tmp.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("create the outside directory");
    let outside_text = format!("not-in-the-workspace-{}", uuid::Uuid::new_v4());
    let outside_file = elsewhere.join("made-up.txt");
    std::fs::write(&outside_file, &outside_text).expect("write the outside file");

    let claude = fork.join(".claude");
    std::fs::create_dir_all(&claude).expect("create .claude");
    std::os::unix::fs::symlink(&outside_file, claude.join("planted")).expect("make the link");

    let (launcher, resumed) = resume_claude_into(tmp.path(), &fork, "sess-claude-link").await;

    let planted = std::fs::symlink_metadata(claude.join("planted")).expect("planted is there");
    assert!(
        planted.file_type().is_symlink(),
        ".claude/planted is still a symbolic link"
    );
    assert_eq!(
        std::fs::read_link(claude.join("planted")).expect("read planted"),
        outside_file
    );
    for file in regular_files_under(&fork) {
        let bytes = std::fs::read(&file).expect("read a workspace file");
        assert!(
            !String::from_utf8_lossy(&bytes).contains(&outside_text),
            "{} holds the outside text",
            file.display()
        );
    }
    assert_no_session_archive(&fork);
    assert_eq!(
        std::fs::read_to_string(&outside_file).expect("read the outside file"),
        outside_text
    );
    let handle = resumed.expect("the resume succeeds");
    assert_eq!(launcher.launched.lock().unwrap().len(), 1);
    handle.stop().await.expect("stop");
}

/// A person's own relative link in the workspace (`.claude/skills ->
/// ../shared`, inside the repository) neither fails a resume nor changes:
/// the fork already holds it, and the resume reads nothing through it.
// Mutation: the same as for
// `a_resume_reads_nothing_through_a_link_in_the_workspace`: the round trip
// packs `skills/skill.md` through the link, and the resume fails or
// `.claude/skills` is no longer the link.
#[cfg(unix)]
#[tokio::test]
async fn a_resume_keeps_a_persons_own_links_in_the_workspace() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let fork = tmp.path().join("fork");
    let claude = fork.join(".claude");
    std::fs::create_dir_all(&claude).expect("create .claude");
    std::fs::create_dir_all(fork.join("shared")).expect("create shared");
    std::fs::write(fork.join("shared").join("skill.md"), "made-up skill").expect("write skill");
    std::os::unix::fs::symlink("../shared", claude.join("skills")).expect("link skills");

    let (launcher, resumed) = resume_claude_into(tmp.path(), &fork, "sess-claude-own-link").await;

    let handle = resumed.expect("the resume succeeds");
    assert_eq!(launcher.launched.lock().unwrap().len(), 1);
    assert!(
        std::fs::symlink_metadata(claude.join("skills"))
            .expect("skills is there")
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        std::fs::read_link(claude.join("skills")).expect("read skills"),
        PathBuf::from("../shared")
    );
    assert_eq!(
        std::fs::read_to_string(fork.join("shared").join("skill.md")).expect("read skill"),
        "made-up skill"
    );
    assert_no_session_archive(&fork);
    handle.stop().await.expect("stop");
}

/// `agy` resumes only from its `conversations/<id>.db` store, which no fork
/// writes, so resuming a dormant AntiGravity session takes the prompt-replay
/// path (`specs/Agent-Time-Travel.md`, "Restarting the agent from a
/// SessionMoment"): the process is launched fresh with no resume flag, and the
/// prior user turns plus the queued turn are its replayed prompt.
#[tokio::test]
async fn antigravity_resume_falls_back_to_prompt_replay() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let launcher = Arc::new(RecordingLauncher::default());
    let root = tmp.path().join("fork");
    let factory: ProviderFactory =
        Arc::new(move |_ws: &Path| Ok(Arc::new(TempWorkspaceProvider::new(root.clone())) as _));
    // Only the built-in writers: AntiGravity is the production writer.
    let machine = ProductionResumeMachinery::new(factory, launcher.clone());

    assert_eq!(
        AgentType::for_software(ah_domain_types::AgentSoftware::AntiGravity),
        AgentType::AntiGravity
    );
    let mut ctx = make_context("sess-agy", tmp.path().join("ws"));
    ctx.agent_type = AgentType::AntiGravity;
    ctx.observed_timeline.as_mut().expect("timeline").agent_type = AgentType::AntiGravity;

    let handle = machine.resume(ctx).await.expect("resume an AntiGravity session");
    let config = {
        let launched = launcher.launched.lock().unwrap();
        assert_eq!(launched.len(), 1, "exactly one process launched");
        launched[0].1.clone()
    };
    assert!(
        !config.resume_mode,
        "agy is launched fresh, not in resume mode"
    );
    let args = config.to_cli_args().unwrap();
    assert!(
        !args.iter().any(|arg| arg == "--resume" || arg.starts_with("--conversation")),
        "agy must not be handed a resume flag: {args:?}"
    );
    assert_eq!(
        config.replay_turns,
        ["first user turn", "please continue the task"],
        "the prior user turn and the queued turn are replayed in order"
    );
    assert_eq!(
        config.replay_prompt().as_deref(),
        Some("first user turn\n\nplease continue the task")
    );
    handle.stop().await.expect("stop");
}

/// A dormant session is resumed into a new live agent process with continuous
/// history and serves the next turn: after resume the adopted process accepts
/// and records the next prompt.
#[tokio::test]
async fn e2e_resume_dormant_session_continues() {
    use ah_running_agent::{AgentInput, Session, SessionDeliverer, SessionInbox};

    let tmp = tempfile::tempdir().expect("tempdir");
    let workspace = tmp.path().join("ws");
    let launcher = Arc::new(RecordingLauncher::default());
    let m = Arc::new(machinery(tmp.path().join("fork"), launcher.clone()));

    // Materialize the resumed process from the dormant session's canonical
    // history via the production machinery.
    let ctx = make_context("sess-e2e", workspace);
    let resumed = m.resume(ctx).await.expect("resume");
    assert_eq!(resumed.session_id(), "sess-e2e");

    // Adopt it under a Session and prove the resumed process serves the next
    // turn (indistinguishable above the Session boundary from the original).
    let mut session = Session::live("sess-e2e", resumed.clone());
    let next = session
        .deliver("the next turn", SessionDeliverer::Human)
        .await
        .expect("deliver next turn");
    assert_eq!(
        next,
        ah_running_agent::SessionDeliveryOutcome::PushedToLive,
        "the resumed session is live and serves the next turn directly"
    );

    // The freshly resumed process received the next turn.
    let mock = launcher.last_produced();
    let inputs = mock.recorded_inputs().await;
    assert!(
        inputs
            .iter()
            .any(|i| matches!(i, AgentInput::Prompt(p) if p == "the next turn")),
        "the resumed process serves the next turn, got: {inputs:?}"
    );

    let _ = std::marker::PhantomData::<Box<dyn SessionInbox>>;
}
