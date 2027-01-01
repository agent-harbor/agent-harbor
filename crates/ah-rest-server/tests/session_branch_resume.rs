// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `specs/Agent-Time-Travel.md`, "Session resume with trim": a SessionBranch
//! of an agent that resumes is relaunched in "resume prior session" mode over
//! the trimmed session the branch seeded, with the injected message as the
//! turn it takes; an agent that cannot resume is launched fresh with its
//! prompt turns replayed.
//!
//! These tests branch a session through `POST /api/v1/sessions/{id}/branch`
//! for every agent with a session writer and read back what the executor
//! launches the child from: the child's durable session row (its resume
//! record, its prompt, its workspace mode) and the resume launch the executor
//! rebuilds from it (`ah_rest_server::branch_resume::resume_launch_for`).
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

use ah_core::observed_events::{
    AgentType, ObservedEvent, ObservedEventKind, ObservedEventTimeline, SessionMetadata,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateSessionFsSnapshotRequest, CreateTaskRequest, OutputConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType, SessionBranchRequest,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::branch_resume::{BranchResume, LAUNCH_RESUME_LABEL, resume_launch_for};
use ah_rest_server::models::{InternalSession, SessionInsertProbe, SessionStore};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use tokio::task::JoinHandle;
use uuid::Uuid;

const INJECTED: &str = "continue from the branch";

/// A per-test log, reported when the test fails.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-rest-session-branch-resume-{name}-{}.log",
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
    start_server_with(temp, None).await
}

/// [`start_server`], with `insert_probe` (when given) on its session store.
async fn start_server_with(
    temp: &Path,
    insert_probe: Option<Arc<dyn SessionInsertProbe>>,
) -> anyhow::Result<(RunningServer, Arc<dyn SessionStore>)> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = match insert_probe {
        Some(probe) => DefaultServerDependencies::new_read_only_with_insert_probe(config, probe),
        None => DefaultServerDependencies::new_read_only(config),
    }
    .await?;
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

/// A task in `workspace`, with the default (isolated) working-copy mode, so a
/// child that resumes visibly switches to running in place.
fn task_request(
    workspace: &Path,
    prompt: &str,
    labels: HashMap<String, String>,
) -> CreateTaskRequest {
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
        working_copy_mode: None,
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
        labels,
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

/// The agent version [`history`] records for an agent whose fork writer
/// stamps one.
fn recorded_version(agent_type: &AgentType) -> Option<&'static str> {
    match agent_type {
        AgentType::Codex => Some("0.128.0"),
        AgentType::ClaudeCode => Some("2.1.0"),
        _ => None,
    }
}

/// A two-turn history: one user turn, one agent reply.
///
/// The Codex and Claude Code fork writers stamp the version the forked
/// session recorded, else the installed agent's, and otherwise refuse
/// (`specs/Native-Session-Migration.md` R5). The history records one (as the
/// Codex rollout hook does from `session_meta.cli_version`), so the branch
/// does not depend on whichever agents the machine happens to have
/// installed; a history that records none is
/// `a_branch_whose_agent_version_is_unknown_is_refused_with_the_cause`.
fn history(agent_type: AgentType, cwd: &Path) -> ObservedEventTimeline {
    let mut metadata = SessionMetadata::new(Uuid::new_v4().to_string(), cwd.to_path_buf());
    if let Some(version) = recorded_version(&agent_type) {
        metadata = metadata.with_agent_version(version);
    }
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

/// Make the stored session `session_id` a session of `software`, with
/// `timeline` (when given) as its observed history.
async fn stage(
    store: &Arc<dyn SessionStore>,
    session_id: &str,
    software: AgentSoftware,
    timeline: Option<ObservedEventTimeline>,
) {
    let mut internal = store
        .get_session(session_id)
        .await
        .expect("read session")
        .expect("session exists");
    internal.session.agent.agent.software = software;
    internal.observed_timeline = timeline;
    store.update_session(session_id, &internal).await.expect("stage session");
}

async fn snapshot_and_branch(client: &RestClient, parent_id: &str, name: &str) -> String {
    let snapshot = client
        .create_session_fs_snapshot(
            parent_id,
            &CreateSessionFsSnapshotRequest {
                label: Some("fork point".to_string()),
                description: None,
            },
        )
        .await
        .expect("snapshot the parent");
    client
        .branch_session(
            parent_id,
            &SessionBranchRequest {
                snapshot_id: Some(snapshot.id.clone()),
                name: Some(format!("{name}-child")),
                injected_message: Some(INJECTED.to_string()),
                ..SessionBranchRequest::default()
            },
        )
        .await
        .expect("branch the parent")
        .id
}

/// Create a session of `software` with a two-turn history and branch it with
/// an injected message; returns the child's durable row.
async fn branch_of(
    client: &RestClient,
    store: &Arc<dyn SessionStore>,
    temp: &Path,
    log: &mut TestLog,
    software: AgentSoftware,
    agent_type: AgentType,
) -> InternalSession {
    let name = software.cli_arg();
    let workspace = temp.join(format!("workspace-{name}"));
    fs::create_dir_all(&workspace).expect("workspace");
    fs::write(workspace.join("story.txt"), "base\n").expect("seed file");
    let task = client
        .create_task(&task_request(
            &workspace,
            &format!("{name} parent"),
            HashMap::new(),
        ))
        .await
        .expect("create parent");
    let parent_id = task.session_ids.first().expect("parent session id").clone();
    stage(
        store,
        &parent_id,
        software,
        Some(history(agent_type, &workspace)),
    )
    .await;
    let child_id = snapshot_and_branch(client, &parent_id, name).await;
    let child = store.get_session(&child_id).await.expect("read child").expect("child exists");
    log.record(format!(
        "{name}: parent {parent_id} child {child_id} labels {:?} workspace {:?}",
        child.session.task.labels, child.session.workspace
    ));
    child
}

/// Where each agent's resume arguments name the session (by ID or path), as
/// `AgentLaunchConfig::to_cli_args` spells them.
fn resume_target(agent_type: &AgentType, args: &[String]) -> Option<String> {
    let after = |flag: &str| {
        args.iter()
            .position(|arg| arg == flag)
            .and_then(|pos| args.get(pos + 1))
            .cloned()
    };
    match agent_type {
        AgentType::Codex => (args.first().map(String::as_str) == Some("resume"))
            .then(|| args.get(1).cloned())
            .flatten(),
        AgentType::OpenCode => after("--session"),
        AgentType::Goose => args
            .iter()
            .any(|arg| arg == "--resume")
            .then(|| after("--session-id"))
            .flatten(),
        AgentType::Qwen => after("-r"),
        _ => after("--resume"),
    }
}

/// A branch of each agent that resumes is launched in resume mode over the
/// session the branch seeded in its workspace: the child records the session
/// (`ah.launch.resume`), runs in place in that workspace, takes the injected
/// message as its task prompt, and the seeded session carries the parent's
/// history but not the injected message (which the child would otherwise
/// take twice). The executor rebuilds the agent's resume arguments from the
/// record.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_branch_of_a_resumable_agent_resumes_the_seeded_session() -> anyhow::Result<()> {
    let mut log = TestLog::new("resumable");
    let temp = tempfile::tempdir()?;
    let (server, store) = start_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;

    for (software, agent_type) in [
        (AgentSoftware::Claude, AgentType::ClaudeCode),
        (AgentSoftware::Codex, AgentType::Codex),
        (AgentSoftware::Goose, AgentType::Goose),
        (AgentSoftware::Opencode, AgentType::OpenCode),
        (AgentSoftware::Gemini, AgentType::Gemini),
        (AgentSoftware::Qwen, AgentType::Qwen),
        (AgentSoftware::Grok, AgentType::Grok),
    ] {
        let name = software.cli_arg();
        let child = branch_of(
            &client,
            &store,
            temp.path(),
            &mut log,
            software,
            agent_type.clone(),
        )
        .await;

        let record: BranchResume = serde_json::from_str(
            child
                .session
                .task
                .labels
                .get(LAUNCH_RESUME_LABEL)
                .unwrap_or_else(|| panic!("{name}: the child records the session it resumes")),
        )?;
        assert_eq!(child.session.task.prompt, INJECTED, "{name}");
        assert_eq!(
            child.session.workspace.snapshot_provider, "in_place",
            "{name}: the child runs where its session was written"
        );
        assert_eq!(
            child.session.activity.context_reconstruction, None,
            "{name}: a resume is not a replay"
        );

        let workspace = PathBuf::from(&child.session.workspace.mount_path);
        assert!(
            record.session_file_path.starts_with(&workspace),
            "{name}: {} is in {}",
            record.session_file_path.display(),
            workspace.display()
        );
        let config = resume_launch_for(&child.session)
            .map_err(anyhow::Error::msg)?
            .unwrap_or_else(|| panic!("{name}: a resume launch"));
        log.record(format!("{name}: config {config:?}"));
        assert!(config.resume_mode, "{name}");
        assert_eq!(config.workspace_path, workspace, "{name}");
        let args = config.to_cli_args().unwrap();
        let target = resume_target(&agent_type, &args)
            .unwrap_or_else(|| panic!("{name}: resume arguments in {args:?}"));
        // Qwen resumes by the session ID its file is named after.
        let expected_target = record.resume_identifier.clone().unwrap_or_else(|| {
            if agent_type == AgentType::Qwen {
                record
                    .session_file_path
                    .file_stem()
                    .expect("a file stem")
                    .to_string_lossy()
                    .into_owned()
            } else {
                record.session_file_path.to_string_lossy().into_owned()
            }
        });
        assert_eq!(target, expected_target, "{name}: {args:?}");

        // The seeded session holds the parent's history, not the injected
        // message: that is the child's launch prompt. (opencode and goose
        // store sessions in SQLite, where the text is still visible as bytes.)
        let seeded = fs::read(&record.session_file_path)?;
        let seeded = String::from_utf8_lossy(&seeded);
        assert!(
            seeded.contains("first user turn"),
            "{name}: the parent's history is seeded"
        );
        assert!(
            !seeded.contains(INJECTED),
            "{name}: the injected message is not a turn of the seeded session"
        );
        if let Some(version) = recorded_version(&agent_type) {
            assert!(
                seeded.contains(&format!("\"{version}\"")),
                "{name}: the seeded session is stamped with the recorded version {version}"
            );
        }
    }

    server.stop().await;
    Ok(())
}

/// An agent that cannot resume (`agy`) is restored by prompt replay, as
/// before: it records no resume and keeps its parent's working-copy mode.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_branch_of_a_stateless_agent_records_no_resume() -> anyhow::Result<()> {
    let mut log = TestLog::new("stateless");
    let temp = tempfile::tempdir()?;
    let (server, store) = start_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;

    let child = branch_of(
        &client,
        &store,
        temp.path(),
        &mut log,
        AgentSoftware::AntiGravity,
        AgentType::AntiGravity,
    )
    .await;
    assert!(!child.session.task.labels.contains_key(LAUNCH_RESUME_LABEL));
    assert_ne!(child.session.workspace.snapshot_provider, "in_place");
    assert_eq!(
        child.session.activity.context_reconstruction.as_deref(),
        Some("replay")
    );
    assert_eq!(
        child.session.task.prompt,
        format!("first user turn\n\n{INJECTED}")
    );
    assert_eq!(resume_launch_for(&child.session), Ok(None));

    server.stop().await;
    Ok(())
}

/// The resume record is the server's: a branch of a child does not inherit
/// its parent's record (it names the parent's workspace), and a caller cannot
/// create a session carrying one.
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_resume_record_is_neither_inherited_nor_caller_writable() -> anyhow::Result<()> {
    let mut log = TestLog::new("server-owned");
    let temp = tempfile::tempdir()?;
    let (server, store) = start_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;

    let child = branch_of(
        &client,
        &store,
        temp.path(),
        &mut log,
        AgentSoftware::Codex,
        AgentType::Codex,
    )
    .await;
    assert!(child.session.task.labels.contains_key(LAUNCH_RESUME_LABEL));
    // The child has no observed history of its own yet, so its branch seeds
    // nothing, and must not resume the child's session.
    let grandchild_id = snapshot_and_branch(&client, &child.session.id, "grandchild").await;
    let grandchild = store.get_session(&grandchild_id).await?.expect("grandchild exists");
    log.record(format!(
        "grandchild labels {:?}",
        grandchild.session.task.labels
    ));
    assert!(
        !grandchild.session.task.labels.contains_key(LAUNCH_RESUME_LABEL),
        "a branch does not inherit its parent's resume record"
    );
    assert_eq!(resume_launch_for(&grandchild.session), Ok(None));

    let workspace = temp.path().join("workspace-forged");
    fs::create_dir_all(&workspace)?;
    let forged = HashMap::from([(
        LAUNCH_RESUME_LABEL.to_string(),
        serde_json::json!({ "sessionFilePath": "/etc/passwd" }).to_string(),
    )]);
    let refused = client.create_task(&task_request(&workspace, "forged", forged)).await;
    log.record(format!("forged: {refused:?}"));
    assert!(refused.is_err(), "a caller cannot write the resume record");

    server.stop().await;
    Ok(())
}

/// `AH_CODEX_BINARY` pointed at a path for the life of the guard, then
/// restored to what it was.
///
/// The variable is process-wide and every test in this file shares one
/// process under a plain `cargo test`, so a test that holds this guard takes
/// `#[serial_test::serial(env)]` and every other test, all of which start a
/// server that may resolve the Codex binary, takes
/// `#[serial_test::parallel(env)]`: no test reads the variable while another
/// test is setting it, or sees the path another test pointed it at.
struct CodexBinaryOverride {
    previous: Option<std::ffi::OsString>,
}

impl CodexBinaryOverride {
    const VAR: &'static str = "AH_CODEX_BINARY";

    fn set(path: &Path) -> Self {
        let previous = std::env::var_os(Self::VAR);
        // SAFETY: only `#[serial_test::serial(env)]` tests construct this
        // guard, and every other test in this binary is
        // `#[serial_test::parallel(env)]`, so no other test thread reads or
        // writes the environment while it is set.
        unsafe { std::env::set_var(Self::VAR, path) };
        Self { previous }
    }
}

impl Drop for CodexBinaryOverride {
    fn drop(&mut self) {
        // SAFETY: as in `set`; the guard is dropped before the test's
        // `serial(env)` lock is released.
        unsafe {
            match &self.previous {
                Some(previous) => std::env::set_var(Self::VAR, previous),
                None => std::env::remove_var(Self::VAR),
            }
        }
    }
}

/// A Codex branch of an unversioned parent refused over REST
/// ([`refuse_unversioned_branch`]), with what the tests inspect afterwards.
struct RefusedBranch {
    server: RunningServer,
    store: Arc<dyn SessionStore>,
    client: RestClient,
    /// The temporary root the parent's workspace (and so every branch's
    /// workspace copy, `<root>/.ah-session-branches/<child id>`) lives in.
    root: tempfile::TempDir,
    parent_id: String,
    snapshot_id: String,
    missing_codex: PathBuf,
    /// Points `AH_CODEX_BINARY` at `missing_codex` until the test ends.
    _codex_binary: CodexBinaryOverride,
    sessions_before: usize,
    branches_before: usize,
    refused: Result<ah_rest_api_contract::SessionBranchResponse, ah_rest_client::RestClientError>,
}

/// Branch, over REST, a Codex session that records no agent version on a
/// server whose Codex does not report one: the fork cannot be stamped
/// (`specs/Native-Session-Migration.md` R5), so seeding refuses it.
///
/// Such a parent is one whose recording could not learn the version — its
/// agent was launched through an ACP command, or did not answer
/// `--version` — or a recording made before recordings carried one.
async fn refuse_unversioned_branch(log: &mut TestLog) -> anyhow::Result<RefusedBranch> {
    let root = tempfile::tempdir()?;
    // The Codex a fork launches is AH_CODEX_BINARY when set: point it at a
    // binary that does not exist, so its version cannot be probed whatever
    // the host has installed.
    let missing_codex = root.path().join("no-such-codex");
    let codex_binary = CodexBinaryOverride::set(&missing_codex);
    let (server, store) = start_server(root.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;

    let workspace = root.path().join("workspace-unversioned");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("story.txt"), "base\n")?;
    let task = client
        .create_task(&task_request(
            &workspace,
            "unversioned parent",
            HashMap::new(),
        ))
        .await?;
    let parent_id = task.session_ids.first().expect("parent session id").clone();
    let mut unversioned = history(AgentType::Codex, &workspace);
    unversioned.session.agent_version = None;
    stage(&store, &parent_id, AgentSoftware::Codex, Some(unversioned)).await;

    let snapshot = client
        .create_session_fs_snapshot(
            &parent_id,
            &CreateSessionFsSnapshotRequest {
                label: Some("fork point".to_string()),
                description: None,
            },
        )
        .await?;
    let sessions_before = store.list_sessions(&Default::default()).await?.len();
    let branches_before = client.list_agentharborfs_branches(None).await?.branches.len();
    let refused = client
        .branch_session(
            &parent_id,
            &SessionBranchRequest {
                snapshot_id: Some(snapshot.id.clone()),
                name: Some("unversioned-child".to_string()),
                injected_message: Some(INJECTED.to_string()),
                ..SessionBranchRequest::default()
            },
        )
        .await;
    log.record(format!("branch: {refused:?}"));
    Ok(RefusedBranch {
        server,
        store,
        client,
        root,
        parent_id,
        snapshot_id: snapshot.id,
        missing_codex,
        _codex_binary: codex_binary,
        sessions_before,
        branches_before,
        refused,
    })
}

/// A branch that cannot be stamped is a condition of the server, cleared by
/// installing the agent, so it is refused with a 503 that names the cause
/// instead of an opaque internal error, and no child session is created.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_branch_whose_agent_version_is_unknown_is_refused_with_the_cause() -> anyhow::Result<()> {
    let mut log = TestLog::new("version-unknown");
    let branch = refuse_unversioned_branch(&mut log).await?;
    let Err(ah_rest_client::RestClientError::ServerError { status, details }) = &branch.refused
    else {
        panic!(
            "the branch is refused with a server error status: {:?}",
            branch.refused
        );
    };
    assert_eq!(status.as_u16(), 503, "{details:?}");
    assert!(
        details.detail.contains("records none")
            && details.detail.contains(&branch.missing_codex.display().to_string()),
        "the refusal names the missing version and the Codex probed: {details:?}"
    );
    assert_eq!(
        branch.store.list_sessions(&Default::default()).await?.len(),
        branch.sessions_before,
        "a refused branch creates no child session"
    );

    branch.server.stop().await;
    Ok(())
}

/// A branch refused while seeding leaves nothing behind: not the workspace
/// copy it materialised for the child, and not an AgentHarborFS branch
/// record. What the parent owns — the snapshot the branch would have forked
/// from, and the parent's own workspace — is kept.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_refused_branch_leaves_no_workspace_copy_or_branch_record() -> anyhow::Result<()> {
    let mut log = TestLog::new("refused-cleanup");
    let branch = refuse_unversioned_branch(&mut log).await?;
    assert!(branch.refused.is_err(), "the branch is refused");

    let copies = branch.root.path().join(".ah-session-branches");
    let left: Vec<_> = match fs::read_dir(&copies) {
        Ok(entries) => {
            entries.map(|entry| entry.map(|entry| entry.path())).collect::<Result<_, _>>()?
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(err.into()),
    };
    log.record(format!("workspace copies left: {left:?}"));
    assert!(
        left.is_empty(),
        "no workspace copy is left behind: {left:?}"
    );

    let branches = branch.client.list_agentharborfs_branches(None).await?.branches;
    log.record(format!("branches: {branches:?}"));
    assert_eq!(
        branches.len(),
        branch.branches_before,
        "no branch record is left behind: {branches:?}"
    );

    let snapshots = branch.client.list_session_fs_snapshots(&branch.parent_id, None).await?;
    assert!(
        snapshots.snapshots.iter().any(|snapshot| snapshot.id == branch.snapshot_id),
        "the parent's snapshot is kept: {snapshots:?}"
    );
    assert_eq!(
        fs::read_to_string(branch.root.path().join("workspace-unversioned").join("story.txt"))?,
        "base\n",
        "the parent's workspace is untouched"
    );

    branch.server.stop().await;
    Ok(())
}

/// The child of a branch runs under a copy of its parent's sandbox. A parent
/// whose stored sandbox hides or overlays a place the child's launch would not
/// apply is not branched: the refusal (`400`) names the setting, and no child
/// session or workspace copy is made. Control: without the list the same
/// parent is branched.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_branch_whose_launch_would_not_apply_a_path_list_is_refused() -> anyhow::Result<()> {
    let mut log = TestLog::new("path-lists");
    let root = tempfile::tempdir()?;
    let (server, store) = start_server(root.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let workspace = root.path().join("workspace-path-lists");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("story.txt"), "base\n")?;
    let task = client.create_task(&task_request(&workspace, "parent", HashMap::new())).await?;
    let parent_id = task.session_ids.first().expect("parent session id").clone();
    let timeline = history(AgentType::ClaudeCode, &workspace);
    stage(&store, &parent_id, AgentSoftware::Claude, Some(timeline)).await;
    let snapshot = client
        .create_session_fs_snapshot(
            &parent_id,
            &CreateSessionFsSnapshotRequest {
                label: Some("fork point".to_string()),
                description: None,
            },
        )
        .await?;
    let sessions_before = store.list_sessions(&Default::default()).await?.len();
    for key in ["blacklist-paths", "overlay-paths", ""] {
        let mut sandbox = serde_json::json!({ "mode": "dynamic" });
        if !key.is_empty() {
            sandbox[key] = serde_json::json!(["/srv/place"]);
        }
        let mut parent = store.get_session(&parent_id).await?.expect("the parent");
        parent.session.sandbox = Some(serde_json::from_value(sandbox)?);
        store.update_session(&parent_id, &parent).await?;
        let branched = client
            .branch_session(
                &parent_id,
                &SessionBranchRequest {
                    snapshot_id: Some(snapshot.id.clone()),
                    name: Some(format!("child-{key}")),
                    injected_message: Some(INJECTED.to_string()),
                    ..SessionBranchRequest::default()
                },
            )
            .await;
        log.record(format!("{key:?}: {branched:?}"));
        if key.is_empty() {
            assert!(branched.is_ok(), "the control: {branched:?}");
            continue;
        }
        let Err(ah_rest_client::RestClientError::ServerError { status, details }) = &branched
        else {
            panic!("{key}: the branch was not refused: {branched:?}");
        };
        assert_eq!(status.as_u16(), 400, "{key}: {details:?}");
        assert!(
            details.detail.contains(&format!("sandbox.{key} names \"/srv/place\"")),
            "{key}: {details:?}"
        );
        assert_eq!(
            store.list_sessions(&Default::default()).await?.len(),
            sessions_before,
            "{key}: a refused branch creates no child session"
        );
        let copies = root.path().join(".ah-session-branches");
        assert!(
            !copies.exists() || fs::read_dir(&copies)?.next().is_none(),
            "{key}: a refused branch makes no workspace copy"
        );
    }
    server.stop().await;
    Ok(())
}

/// A parent stored with a sandbox profile the server does not support is not
/// branched: the refusal (`400`) names the profile, and no child session is
/// made. Control: under `local` the same parent is branched.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_branch_under_an_unsupported_sandbox_profile_is_refused() -> anyhow::Result<()> {
    let mut log = TestLog::new("unsupported-profile");
    let root = tempfile::tempdir()?;
    let (server, store) = start_server(root.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let workspace = root.path().join("workspace-unsupported-profile");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("story.txt"), "base\n")?;
    let task = client.create_task(&task_request(&workspace, "parent", HashMap::new())).await?;
    let parent_id = task.session_ids.first().expect("parent session id").clone();
    let timeline = history(AgentType::ClaudeCode, &workspace);
    stage(&store, &parent_id, AgentSoftware::Claude, Some(timeline)).await;
    let snapshot = client
        .create_session_fs_snapshot(
            &parent_id,
            &CreateSessionFsSnapshotRequest {
                label: Some("fork point".to_string()),
                description: None,
            },
        )
        .await?;
    let sessions_before = store.list_sessions(&Default::default()).await?.len();
    for (name, supported) in [("default-tight", false), ("local", true)] {
        let mut parent = store.get_session(&parent_id).await?.expect("the parent");
        parent.session.sandbox = Some(serde_json::from_value(
            serde_json::json!({ "profile": name }),
        )?);
        store.update_session(&parent_id, &parent).await?;
        let branched = client
            .branch_session(
                &parent_id,
                &SessionBranchRequest {
                    snapshot_id: Some(snapshot.id.clone()),
                    name: Some(format!("child-{name}")),
                    injected_message: Some(INJECTED.to_string()),
                    ..SessionBranchRequest::default()
                },
            )
            .await;
        log.record(format!("{name}: {branched:?}"));
        if supported {
            assert!(branched.is_ok(), "the control: {branched:?}");
            continue;
        }
        let Err(ah_rest_client::RestClientError::ServerError { status, details }) = &branched
        else {
            panic!("the branch under the profile {name} was not refused: {branched:?}");
        };
        assert_eq!(status.as_u16(), 400, "{details:?}");
        assert!(
            details.detail.contains(&format!("sandbox.profile {name:?} is not supported")),
            "{details:?}"
        );
        assert_eq!(
            store.list_sessions(&Default::default()).await?.len(),
            sessions_before,
            "a refused branch creates no child session"
        );
    }
    server.stop().await;
    Ok(())
}

/// Fails every session insert, once armed, between its row and its commit —
/// the last point an insert can fail at — and records which sessions it
/// failed.
#[derive(Debug, Default)]
struct FailingSessionInsert {
    armed: std::sync::atomic::AtomicBool,
    failed: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl SessionInsertProbe for FailingSessionInsert {
    async fn row_written(&self, session_id: &str) -> anyhow::Result<()> {
        if !self.armed.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(());
        }
        self.failed.lock().expect("failed inserts").push(session_id.to_string());
        anyhow::bail!("injected failure of the session insert of {session_id}")
    }
}

/// A branch whose child session cannot be persisted answers with an error and
/// leaves nothing behind: not the child session (the store published it to
/// its caches before the insert failed), not the workspace copy it named, and
/// not the AgentHarborFS branch record.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_branch_whose_session_insert_fails_leaves_no_session_workspace_or_branch()
-> anyhow::Result<()> {
    let mut log = TestLog::new("insert-failure");
    let root = tempfile::tempdir()?;
    let probe = Arc::new(FailingSessionInsert::default());
    let (server, store) = start_server_with(
        root.path(),
        Some(Arc::clone(&probe) as Arc<dyn SessionInsertProbe>),
    )
    .await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;

    let workspace = root.path().join("workspace-insert-failure");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("story.txt"), "base\n")?;
    let task = client
        .create_task(&task_request(
            &workspace,
            "insert-failure parent",
            HashMap::new(),
        ))
        .await?;
    let parent_id = task.session_ids.first().expect("parent session id").clone();
    // A recorded version, so the branch gets as far as persisting its child.
    stage(
        &store,
        &parent_id,
        AgentSoftware::Codex,
        Some(history(AgentType::Codex, &workspace)),
    )
    .await;
    let snapshot = client
        .create_session_fs_snapshot(
            &parent_id,
            &CreateSessionFsSnapshotRequest {
                label: Some("fork point".to_string()),
                description: None,
            },
        )
        .await?;
    let sessions_before = store.list_sessions(&Default::default()).await?;
    let branches_before = client.list_agentharborfs_branches(None).await?.branches.len();

    probe.armed.store(true, std::sync::atomic::Ordering::SeqCst);
    let refused = client
        .branch_session(
            &parent_id,
            &SessionBranchRequest {
                snapshot_id: Some(snapshot.id.clone()),
                name: Some("insert-failure-child".to_string()),
                injected_message: Some(INJECTED.to_string()),
                ..SessionBranchRequest::default()
            },
        )
        .await;
    log.record(format!("branch: {refused:?}"));
    assert!(refused.is_err(), "the branch answers with an error");
    let failed = probe.failed.lock().expect("failed inserts").clone();
    log.record(format!("failed inserts: {failed:?}"));
    let [child_id] = failed.as_slice() else {
        panic!("the branch's child insert, and only it, failed: {failed:?}");
    };

    assert!(
        store.get_session(child_id).await?.is_none(),
        "the child is not served from the cache"
    );
    let sessions_after = store.list_sessions(&Default::default()).await?;
    assert!(
        !sessions_after.iter().any(|session| &session.id == child_id),
        "the child is not listed"
    );
    assert_eq!(sessions_after.len(), sessions_before.len());

    let copies = root.path().join(".ah-session-branches");
    let left: Vec<_> = match fs::read_dir(&copies) {
        Ok(entries) => {
            entries.map(|entry| entry.map(|entry| entry.path())).collect::<Result<_, _>>()?
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(err.into()),
    };
    log.record(format!("workspace copies left: {left:?}"));
    assert!(
        left.is_empty(),
        "no workspace copy is left behind: {left:?}"
    );
    let branches = client.list_agentharborfs_branches(None).await?.branches;
    assert_eq!(
        branches.len(),
        branches_before,
        "no branch record is left behind: {branches:?}"
    );

    server.stop().await;
    Ok(())
}
