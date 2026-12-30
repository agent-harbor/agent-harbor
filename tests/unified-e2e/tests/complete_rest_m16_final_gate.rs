// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_process_output::ReliableOutput;
#[cfg(unix)]
use std::time::Instant;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::Write,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    ContextFile, ContextFileSource, CreateFeedbackRequest, CreateFeedbackResponse,
    CreateSessionFsSnapshotRequest, CreateSessionMomentRequest, CreateTaskRequest, FeedbackType,
    OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType, SessionEvent, SessionLogLevel,
    SessionStatus, SessionToolStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig,
    dependencies::{DefaultServerDependencies, TaskController},
    state::AppState,
};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use chrono::Utc;
use serde_json::{Value, json};
use tokio::{process::Child, task::JoinHandle};
use unified_e2e::test_prereqs::{ensure_ah_binary_for_e2e, repo_root};
use uuid::Uuid;

const FEEDBACK_QUESTION: &str = "Approve M16 final surface?";

struct NoopTaskController;

#[async_trait]
impl TaskController for NoopTaskController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn pause_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn resume_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn cancel_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn inject_message(&self, _session_id: &str, _message: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

struct RunningServer {
    base_url: String,
    handle: Option<JoinHandle<()>>,
    state: AppState,
}

impl RunningServer {
    async fn stop(mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
            let _ = handle.await;
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

struct RunningWebUi {
    base_url: String,
    child: Option<Child>,
}

impl RunningWebUi {
    async fn stop(mut self) {
        if let Some(mut child) = self.child.take() {
            terminate_webui_process_tree(&mut child);
            let _ = child.wait().await;
        }
    }
}

impl Drop for RunningWebUi {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            terminate_webui_process_tree(child);
        }
    }
}

#[cfg(unix)]
fn configure_webui_process_group(command: &mut tokio::process::Command) {
    command.process_group(0);
}

#[cfg(not(unix))]
fn configure_webui_process_group(_command: &mut tokio::process::Command) {}

fn terminate_webui_process_tree(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        signal_webui_process_group(pid, libc::SIGTERM);
        std::thread::sleep(Duration::from_millis(100));
        signal_webui_process_group(pid, libc::SIGKILL);
    }

    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    let _ = child.start_kill();
}

#[cfg(unix)]
fn signal_webui_process_group(pid: u32, signal: libc::c_int) {
    // The WebUI test launches through `yarn`, which then execs/spawns the real
    // Vinxi dev server.  Killing only the direct child can leave Vinxi orphaned;
    // the child is spawned as a process-group leader so a negative PID signals
    // the whole tree.
    unsafe {
        let _ = libc::kill(-(pid as libc::pid_t), signal);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_complete_rest_task_details_full_surface() -> Result<()> {
    let root = repo_root()?;
    let evidence_dir = create_evidence_dir(&root)?;
    let workspace_tmpdir = create_workspace_tmpdir()?;
    let workspace = workspace_tmpdir.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    seed_workspace(&workspace)?;
    fs::write(
        evidence_dir.join("workspace-path.txt"),
        format!("{}\n", workspace.display()),
    )?;

    let server = start_m16_server(&evidence_dir).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;

    let task = client
        .create_task(&sample_task_request(&workspace)?)
        .await
        .context("create M16 multi-session task")?;
    if task.session_ids.len() < 2 {
        bail!(
            "M16 scenario expected task creation to produce multiple sessions, got {:?}",
            task.session_ids
        );
    }

    let parent_session_id = task.session_ids[0].clone();
    let base_snapshot = client
        .create_session_fs_snapshot(
            &parent_session_id,
            &CreateSessionFsSnapshotRequest {
                label: Some("M16 parent base".to_string()),
                description: Some("base checkpoint before branching".to_string()),
            },
        )
        .await
        .context("create parent base snapshot")?;

    fs::write(
        workspace.join("src/app.rs"),
        "pub fn surface() -> &'static str {\n    \"M16 final surface parent\"\n}\n",
    )?;
    let parent_moment = client
        .create_session_moment(
            &parent_session_id,
            &CreateSessionMomentRequest {
                label: Some("M16 branch point".to_string()),
                description: Some("branchable parent moment for Task Details".to_string()),
                type_: Some("checkpoint".to_string()),
            },
        )
        .await
        .context("create parent timeline moment")?;

    let branch = client
        .branch_session_from_moment(
            &parent_session_id,
            &ah_rest_api_contract::SessionBranchFromMomentRequest {
                moment_id: Some(parent_moment.id.clone()),
                name: Some("m16-task-details-child".to_string()),
                injected_message: Some("continue M16 final surface from parent moment".to_string()),
                ..Default::default()
            },
        )
        .await
        .context("branch child session from parent moment")?;
    let child_session_id = branch.branch.id.clone();
    let child_workspace = PathBuf::from(&branch.branch.workspace_mount);

    fs::write(
        child_workspace.join("src/app.rs"),
        "pub fn surface() -> &'static str {\n    \"M16 final surface child\"\n}\n",
    )?;
    fs::create_dir_all(child_workspace.join("docs"))?;
    fs::write(
        child_workspace.join("docs/rest-m16.md"),
        "# M16 final surface\n\nTask Details reached this file through REST-backed snapshots.\n",
    )?;

    let child_head = client
        .create_session_fs_snapshot(
            &child_session_id,
            &CreateSessionFsSnapshotRequest {
                label: Some("M16 child head".to_string()),
                description: Some("after the scripted child edit".to_string()),
            },
        )
        .await
        .context("create child head snapshot")?;
    let child_moment = client
        .create_session_moment(
            &child_session_id,
            &CreateSessionMomentRequest {
                label: Some("M16 child checkpoint".to_string()),
                description: Some("focused child timeline moment".to_string()),
                type_: Some("checkpoint".to_string()),
            },
        )
        .await
        .context("create child timeline moment")?;

    seed_session_events(&server, &child_session_id).await?;
    let feedback = create_feedback(&server.base_url, &task.task_id, &child_session_id).await?;

    let webui = start_webui(&root, &server.base_url, &evidence_dir, &task.task_id).await?;
    run_browser_journey(
        &root,
        &evidence_dir,
        &webui.base_url,
        &task.task_id,
        &parent_session_id,
        &child_session_id,
        &feedback.id,
    )
    .await?;

    assert_delivery_journal(&server, &child_session_id, &feedback.id).await?;

    run_cli_spot_checks(
        &root,
        &evidence_dir,
        &server.base_url,
        &task.task_id,
        &child_session_id,
    )?;

    validate_evidence_bundle(&evidence_dir)?;
    write_summary(
        &evidence_dir,
        &task.task_id,
        &parent_session_id,
        &child_session_id,
        &base_snapshot.id,
        &child_head.id,
        &child_moment.id,
        &feedback.id,
    )?;

    webui.stop().await;
    server.stop().await;
    Ok(())
}

fn create_evidence_dir(root: &Path) -> Result<PathBuf> {
    let dir = root
        .join("test-runs")
        .join("complete-rest-m16")
        .join(Uuid::new_v4().to_string());
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn create_test_log(test_name: &str) -> Result<(File, PathBuf)> {
    let dir = repo_root()?.join("target").join("test-logs").join("unified-e2e");
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{test_name}-{}.log", Uuid::new_v4()));
    let file =
        File::create(&path).with_context(|| format!("create test log {}", path.display()))?;
    Ok((file, path))
}

fn create_browser_tmpdir() -> Result<tempfile::TempDir> {
    #[cfg(unix)]
    {
        tempfile::Builder::new()
            .prefix("ah-m16-browser.")
            .tempdir_in("/tmp")
            .context("create short Playwright browser temp directory")
    }

    #[cfg(not(unix))]
    {
        tempfile::Builder::new()
            .prefix("ah-m16-browser.")
            .tempdir()
            .context("create Playwright browser temp directory")
    }
}

fn create_workspace_tmpdir() -> Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix("ah-m16-workspace.")
        .tempdir()
        .context("create isolated M16 workspace directory")
}

#[test]
fn browser_journey_tmpdir_uses_short_unix_root() -> Result<()> {
    let (mut log, log_path) = create_test_log("browser_journey_tmpdir_uses_short_unix_root")?;
    let browser_tmpdir = create_browser_tmpdir()?;
    writeln!(log, "test_log={}", log_path.display())?;
    writeln!(log, "browser_tmpdir={}", browser_tmpdir.path().display())?;

    #[cfg(unix)]
    {
        if !browser_tmpdir.path().starts_with("/tmp") {
            bail!(
                "browser tmpdir should use /tmp on Unix, got {}; test log: {}",
                browser_tmpdir.path().display(),
                log_path.display()
            );
        }

        let len = browser_tmpdir.path().to_string_lossy().len();
        if len >= 80 {
            bail!(
                "browser tmpdir should stay short enough for Chromium startup, got length {len} at {}; test log: {}",
                browser_tmpdir.path().display(),
                log_path.display()
            );
        }
    }

    Ok(())
}

fn seed_workspace(workspace: &Path) -> Result<()> {
    fs::create_dir_all(workspace.join("src"))?;
    fs::create_dir_all(workspace.join(".ah/memory"))?;
    fs::write(
        workspace.join("src/app.rs"),
        "pub fn surface() -> &'static str {\n    \"base\"\n}\n",
    )?;
    fs::write(
        workspace.join(".ah/context.md"),
        "# M16 Context\n\nUse the REST-backed Task Details surface.\n",
    )?;
    fs::write(
        workspace.join(".ah/memory/preferences.md"),
        "# Preferences\n\nPrefer compact final-gate evidence.\n",
    )?;
    fs::write(
        workspace.join("Feature.milestones.org"),
        "* M16 Fixture\n** TODO Gate\n*** Deliverables\n- [ ] Render Task Details\n*** Verification\n- test_name: m16_fixture\n  status: pending\n",
    )?;
    Ok(())
}

#[test]
fn task_workspace_is_isolated_from_enclosing_git_checkout() -> Result<()> {
    let (mut log, log_path) =
        create_test_log("task_workspace_is_isolated_from_enclosing_git_checkout")?;
    let temp_root = create_workspace_tmpdir()?;
    let workspace = temp_root.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    seed_workspace(&workspace)?;

    let top_level = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(&workspace)
        .reliable_output()
        .context("probe isolated workspace Git root")?;
    log.write_all(&top_level.stdout)?;
    log.write_all(&top_level.stderr)?;
    if top_level.status.success() {
        bail!(
            "RepoMode::None workspace unexpectedly inherited Git root {}; test log: {}",
            String::from_utf8_lossy(&top_level.stdout).trim(),
            log_path.display()
        );
    }
    writeln!(log, "workspace={}", workspace.display())?;
    writeln!(log, "git_probe_status={}", top_level.status)?;
    Ok(())
}

fn sample_task_request(workspace: &Path) -> Result<CreateTaskRequest> {
    let context_path = workspace.join(".ah/context.md");
    Ok(CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "M16 final surface Task Details journey".to_string(),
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
            count: 3,
            settings: HashMap::new(),
            display_name: Some("Claude Sonnet".to_string()),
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
        task_context_files: Some(vec![ContextFile {
            name: "m16-context".to_string(),
            path: context_path.to_string_lossy().to_string(),
            purpose: "M16 final-gate context file".to_string(),
            editable: true,
            append_only: false,
            last_modified: String::new(),
            size: None,
            etag: String::new(),
            source: ContextFileSource::Registered,
        }]),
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
    })
}

async fn start_m16_server(evidence_dir: &Path) -> Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: evidence_dir.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(evidence_dir.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (mut state, abort_handles) = deps.into_state_with_abort_handles();
    if !abort_handles.is_empty() {
        bail!("M16 final-gate server unexpectedly started task executor workers");
    }
    state.task_controller = Some(Arc::new(NoopTaskController));
    start_server(state).await
}

async fn start_server(state: AppState) -> Result<RunningServer> {
    let mut config = state.config.clone();
    config.bind_addr = "127.0.0.1:0".parse()?;
    config.enable_cors = true;

    let server_state = state.clone();
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("M16 REST server should run");
    });
    wait_for_http(
        &format!("{base_url}/api/v1/healthz"),
        Duration::from_secs(10),
    )
    .await?;
    Ok(RunningServer {
        base_url,
        handle: Some(handle),
        state: server_state,
    })
}

async fn wait_for_http(url: &str, timeout: Duration) -> Result<()> {
    let client = reqwest::Client::builder().no_proxy().build()?;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Ok(response) = client.get(url).send().await {
            if response.status().is_success() {
                return Ok(());
            }
        }
        if tokio::time::Instant::now() >= deadline {
            bail!("{url} did not become healthy within {timeout:?}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn seed_session_events(server: &RunningServer, session_id: &str) -> Result<()> {
    let now = Utc::now();
    let mut internal = server
        .state
        .session_store
        .get_session(session_id)
        .await?
        .with_context(|| format!("session {session_id} should exist"))?;
    internal.session.status = SessionStatus::Running;
    internal.session.started_at = Some(now);
    server
        .state
        .session_store
        .update_session(session_id, &internal)
        .await
        .context("update child session status")?;

    let start = now.timestamp_millis() as u64;
    let events = [
        SessionEvent::status(SessionStatus::Running, start),
        SessionEvent::user_input(
            "M16 final surface scenario setup".to_string(),
            "prompt",
            Some("e2e".to_string()),
            Some("M16 E2E".to_string()),
            start + 1,
        ),
        SessionEvent::log(
            SessionLogLevel::Info,
            "user: M16 final surface scripted conversation".to_string(),
            None,
            start + 2,
        ),
        SessionEvent::tool_use(
            "write_file".to_string(),
            r#"{"path":"src/app.rs"}"#.to_string(),
            "tool-m16-write".to_string(),
            SessionToolStatus::Completed,
            start + 3,
        ),
        SessionEvent::tool_result(
            "write_file".to_string(),
            "M16 final surface child edit persisted".to_string(),
            "tool-m16-write".to_string(),
            SessionToolStatus::Completed,
            start + 4,
        ),
        SessionEvent::file_edit(
            "src/app.rs".to_string(),
            2,
            1,
            Some("+ M16 final surface child".to_string()),
            start + 5,
        ),
        SessionEvent::context_files(
            "added".to_string(),
            r#"[{"name":"m16-context","path":".ah/context.md","reason":"scenario"}]"#.to_string(),
            1,
            start + 6,
        ),
        SessionEvent::turn_complete("stop", 120, 45, start + 7),
        SessionEvent::tool_use(
            "bash".to_string(),
            r#"{"command":"printf M16 final surface"}"#.to_string(),
            "tool-m16-live-command".to_string(),
            SessionToolStatus::Started,
            start + 8,
        ),
    ];
    for event in events {
        server
            .state
            .session_store
            .add_session_event(session_id, event)
            .await
            .context("append scripted session event")?;
    }
    Ok(())
}

async fn create_feedback(
    base_url: &str,
    task_id: &str,
    session_id: &str,
) -> Result<CreateFeedbackResponse> {
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()?
        .post(format!("{base_url}/api/v1/tasks/{task_id}/feedback"))
        .json(&CreateFeedbackRequest {
            tags: Vec::new(),
            questions: None,
            feedback_type: FeedbackType::Question,
            question: FEEDBACK_QUESTION.to_string(),
            options: None,
            attachments: None,
            context: Some(json!({ "milestone": "M16", "surface": "task-details" })),
            session_id: Some(session_id.to_string()),
            content_dir: None,
            timeout: Some("10m".to_string()),
            expires_at: None,
            origin: None,
            reframes: None,
        })
        .send()
        .await
        .context("create feedback request")?;
    let status = response.status();
    if !status.is_success() {
        bail!(
            "create feedback failed with {status}: {}",
            response.text().await?
        );
    }
    response.json().await.context("decode feedback create response")
}

async fn start_webui(
    root: &Path,
    rest_base_url: &str,
    evidence_dir: &Path,
    task_id: &str,
) -> Result<RunningWebUi> {
    let port = free_port()?;
    let webui_home = evidence_dir.join("webui-home");
    let webui_test_home = evidence_dir.join("webui-test-home");
    fs::create_dir_all(&webui_home)?;
    fs::create_dir_all(&webui_test_home)?;
    let stdout = File::create(evidence_dir.join("webui.stdout.log"))?;
    let stderr = File::create(evidence_dir.join("webui.stderr.log"))?;
    let mut command = tokio::process::Command::new("yarn");
    command
        .args([
            "workspace",
            "ah-webui-ssr-sidecar",
            "exec",
            "vinxi",
            "dev",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
        ])
        .current_dir(root)
        .env("API_SERVER_URL", rest_base_url)
        .env("SSR_SERVER_URL", rest_base_url)
        .env("PORT", port.to_string())
        .env("QUIET_MODE", "true")
        .env("AH_HOME", &webui_home)
        .env("_AH_TEST_HOME", &webui_test_home)
        // Full-suite nextest runs can start enough file-watching tests in
        // parallel to exhaust inotify watches. Polling keeps this dev-server
        // harness deterministic without weakening the browser assertions.
        .env("CHOKIDAR_USEPOLLING", "true")
        .env("CHOKIDAR_INTERVAL", "250")
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .kill_on_drop(true);
    configure_webui_process_group(&mut command);
    let mut child = command.spawn().context("spawn WebUI SSR dev server")?;

    let base_url = format!("http://127.0.0.1:{port}");
    let ready_url = format!("{base_url}/tasks/{task_id}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    let http = reqwest::Client::builder().no_proxy().build()?;
    loop {
        if let Some(status) = child.try_wait()? {
            bail!("WebUI dev server exited before readiness with status {status}");
        }
        if http
            .get(&ready_url)
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
        {
            return Ok(RunningWebUi {
                base_url,
                child: Some(child),
            });
        }
        if tokio::time::Instant::now() >= deadline {
            bail!("WebUI dev server did not become ready at {ready_url}");
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn webui_process_tree_cleanup_terminates_wrapper_grandchild() -> Result<()> {
    let mut command = tokio::process::Command::new("sh");
    command
        .args(["-c", "sleep 300 & wait"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    configure_webui_process_group(&mut command);
    let mut child = command.spawn().context("spawn wrapper process with long-lived grandchild")?;
    let pgid = child.id().context("spawned wrapper process should expose a pid")?;

    tokio::time::sleep(Duration::from_millis(100)).await;
    terminate_webui_process_tree(&mut child);
    tokio::time::timeout(Duration::from_secs(2), child.wait())
        .await
        .context("wrapper process did not exit after process-group cleanup")?
        .context("wait for wrapper process")?;
    wait_for_process_group_empty(pgid, Duration::from_secs(2)).await
}

#[cfg(unix)]
async fn wait_for_process_group_empty(pgid: u32, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if !process_group_has_members(pgid)? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("process group {pgid} still had live members after cleanup");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(unix)]
fn process_group_has_members(pgid: u32) -> Result<bool> {
    let status = unsafe { libc::kill(-(pgid as libc::pid_t), 0) };
    if status == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        return Ok(false);
    }
    Err(error).with_context(|| format!("probe process group {pgid}"))
}

fn free_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

async fn run_browser_journey(
    root: &Path,
    evidence_dir: &Path,
    webui_base_url: &str,
    task_id: &str,
    prompt_session_id: &str,
    session_id: &str,
    feedback_id: &str,
) -> Result<()> {
    let browser_tmpdir = create_browser_tmpdir()?;
    fs::write(
        evidence_dir.join("browser-tmpdir.txt"),
        format!("{}\n", browser_tmpdir.path().display()),
    )?;
    let output = tokio::process::Command::new("node")
        .arg(root.join("tests/unified-e2e/scripts/complete-rest-task-details-full-surface.mjs"))
        .current_dir(root)
        .env("TMPDIR", browser_tmpdir.path())
        .env("AH_M16_EVIDENCE_DIR", evidence_dir)
        .env("AH_M16_WEBUI_BASE_URL", webui_base_url)
        .env("AH_M16_TASK_ID", task_id)
        .env("AH_M16_PROMPT_SESSION_ID", prompt_session_id)
        .env("AH_M16_SESSION_ID", session_id)
        .env("AH_M16_FEEDBACK_ID", feedback_id)
        .env("AH_M16_FEEDBACK_QUESTION", FEEDBACK_QUESTION)
        .output()
        .await
        .context("run Playwright browser journey")?;
    fs::write(evidence_dir.join("browser.stdout.log"), &output.stdout)?;
    fs::write(evidence_dir.join("browser.stderr.log"), &output.stderr)?;
    if !output.status.success() {
        bail!(
            "browser journey failed with {:?}; evidence: {}\nstdout:\n{}\nstderr:\n{}",
            output.status.code(),
            evidence_dir.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

/// The browser journey exercises both live-delivery routes against the same
/// consumer-less live session, so the durable journal is the ground truth for
/// what each one actually did.
///
/// Both must reach `delivered`: delivery is liveness-agnostic, so a live
/// session with no structured-prompt consumer takes the terminal route for a
/// follow-up prompt and for a feedback answer alike, and
/// `specs/REST-Service/API.md` reports `answered` exactly when that operation
/// finalized. Asserting the pair here stops a future change from silently
/// dropping either one behind a green HTTP status.
async fn assert_delivery_journal(
    server: &RunningServer,
    session_id: &str,
    feedback_id: &str,
) -> Result<()> {
    let org_id = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let operations = server
        .state
        .session_store
        .session_delivery_store(&org_id)
        .context("the M16 server must own a durable delivery journal")?
        .list_for_session(session_id)
        .await
        .context("read the durable delivery journal")?;
    let journal = operations
        .iter()
        .map(|operation| {
            (
                operation.source_kind.clone(),
                operation.state.as_str().to_string(),
            )
        })
        .collect::<Vec<_>>();
    if journal
        != vec![
            ("direct".to_string(), "delivered".to_string()),
            ("feedback".to_string(), "delivered".to_string()),
        ]
    {
        bail!("unexpected durable delivery journal for {session_id}: {journal:?}");
    }

    let feedback = ah_local_db::FeedbackRequestStore::new(
        server.state.db.pool(),
        &ah_local_db::TenantContext::default(),
    )
    .get(ah_local_db::FeedbackRequestId(
        feedback_id
            .parse::<i64>()
            .context("the M16 feedback request id is the durable row id")?,
    ))
    .await
    .context("read the answered feedback row")?
    .context("the M16 feedback request still exists")?;
    if feedback.status != ah_local_db::FeedbackStatus::Answered {
        bail!(
            "feedback {feedback_id} must be answered after the browser journey, got {:?}",
            feedback.status
        );
    }
    Ok(())
}

fn run_cli_spot_checks(
    root: &Path,
    evidence_dir: &Path,
    rest_base_url: &str,
    task_id: &str,
    session_id: &str,
) -> Result<()> {
    let ah = ensure_ah_binary_for_e2e()?;
    let ah_home = evidence_dir.join("ah-home");
    fs::create_dir_all(&ah_home)?;

    let task_sessions = run_ah_json(
        &ah,
        &ah_home,
        root,
        [
            "--json",
            "task",
            "sessions",
            "--remote-server",
            rest_base_url,
            task_id,
        ],
    )?;
    assert_json_contains_session(&task_sessions, session_id, "task sessions CLI spot check")?;
    write_json(evidence_dir.join("cli-task-sessions.json"), &task_sessions)?;

    let session_diff = run_ah_json(
        &ah,
        &ah_home,
        root,
        [
            "--json",
            "session",
            "diff",
            "--remote-server",
            rest_base_url,
            session_id,
        ],
    )?;
    if !session_diff.to_string().contains("src/app.rs") {
        bail!("CLI session diff did not include src/app.rs: {session_diff}");
    }
    write_json(evidence_dir.join("cli-session-diff.json"), &session_diff)?;

    let session_files = run_ah_json(
        &ah,
        &ah_home,
        root,
        [
            "--json",
            "session",
            "files",
            "--remote-server",
            rest_base_url,
            session_id,
        ],
    )?;
    if !session_files.to_string().contains("docs/rest-m16.md") {
        bail!("CLI session files did not include docs/rest-m16.md: {session_files}");
    }
    write_json(evidence_dir.join("cli-session-files.json"), &session_files)?;

    let feedback = run_ah_json(
        &ah,
        &ah_home,
        root,
        [
            "--json",
            "feedback",
            "list",
            "--remote-server",
            rest_base_url,
            "--task",
            task_id,
        ],
    )?;
    if !feedback.to_string().contains("answered") {
        bail!("CLI feedback list did not observe answered feedback: {feedback}");
    }
    write_json(evidence_dir.join("cli-feedback-list.json"), &feedback)?;

    Ok(())
}

fn run_ah_json<const N: usize>(
    ah: &Path,
    ah_home: &Path,
    cwd: &Path,
    args: [&str; N],
) -> Result<Value> {
    let output = Command::new(ah)
        .args(args)
        .env("AH_HOME", ah_home)
        .env("_AH_TEST_HOME", ah_home)
        .env("HOME", ah_home)
        .env("XDG_CONFIG_HOME", ah_home.join(".config"))
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .current_dir(cwd)
        .reliable_output()
        .with_context(|| format!("run ah {}", args.join(" ")))?;
    if !output.status.success() {
        bail!(
            "ah {} failed with {:?}\nstdout:\n{}\nstderr:\n{}",
            args.join(" "),
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "parse ah JSON stdout for {}\nstdout:\n{}\nstderr:\n{}",
            args.join(" "),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn assert_json_contains_session(value: &Value, session_id: &str, label: &str) -> Result<()> {
    if !value.to_string().contains(session_id) {
        bail!("{label} did not include focused session {session_id}: {value}");
    }
    Ok(())
}

fn write_json(path: PathBuf, value: &Value) -> Result<()> {
    fs::write(path, format!("{}\n", serde_json::to_string_pretty(value)?))?;
    Ok(())
}

fn validate_evidence_bundle(evidence_dir: &Path) -> Result<()> {
    for file in [
        "browser-evidence.json",
        "browser-session-export.md",
        "browser-session-export.html",
        "task-details-full-surface.png",
        "cli-task-sessions.json",
        "cli-session-diff.json",
        "cli-session-files.json",
        "cli-feedback-list.json",
    ] {
        let path = evidence_dir.join(file);
        let metadata = fs::metadata(&path)
            .with_context(|| format!("M16 evidence file missing: {}", path.display()))?;
        if metadata.len() == 0 {
            bail!("M16 evidence file is empty: {}", path.display());
        }
    }

    let browser_evidence = fs::read_to_string(evidence_dir.join("browser-evidence.json"))?;
    let browser_json: Value = serde_json::from_str(&browser_evidence)?;
    let api_responses = browser_json["apiResponses"].as_array().cloned().unwrap_or_default();
    for required in [
        "/api/v1/tasks/",
        "/feedback/",
        "/prompt",
        "/conversation?format=markdown",
        "/conversation?format=html",
    ] {
        if !api_responses
            .iter()
            .any(|entry| entry["request"].as_str().is_some_and(|path| path.contains(required)))
        {
            bail!("browser evidence is missing REST call containing {required}");
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_summary(
    evidence_dir: &Path,
    task_id: &str,
    parent_session_id: &str,
    child_session_id: &str,
    base_snapshot_id: &str,
    child_head_snapshot_id: &str,
    child_moment_id: &str,
    feedback_id: &str,
) -> Result<()> {
    let mut file = File::create(evidence_dir.join("SUMMARY.md"))?;
    writeln!(file, "# Complete REST M16 Evidence")?;
    writeln!(file)?;
    writeln!(file, "- task: {task_id}")?;
    writeln!(file, "- parent session: {parent_session_id}")?;
    writeln!(file, "- focused child session: {child_session_id}")?;
    writeln!(file, "- base snapshot: {base_snapshot_id}")?;
    writeln!(file, "- child head snapshot: {child_head_snapshot_id}")?;
    writeln!(file, "- child moment: {child_moment_id}")?;
    writeln!(file, "- completed feedback: {feedback_id}")?;
    Ok(())
}
