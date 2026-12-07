// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_process_output::ReliableOutput;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateAgentHarborFsBranchRequest, CreateSnapshotRequest, CreateTaskRequest, FilterQuery,
    LogQuery, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType, SessionEvent,
    SessionLiveness, SessionLogLevel, SessionStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig,
    dependencies::{DefaultServerDependencies, TaskController},
    models::SessionStore,
    state::AppState,
};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use axum::{
    Json, Router,
    extract::{Path as AxumPath, State},
    routing::post,
};
use clap::CommandFactory;
use serde_json::{Value, json};
use serial_test::serial;
use tokio::{net::TcpListener, task::JoinHandle};
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-cli-m18-{name}-{}.log", Uuid::new_v4()));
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

struct CurrentDirGuard {
    previous: PathBuf,
}

impl CurrentDirGuard {
    fn enter(path: &Path) -> Result<Self> {
        let previous = std::env::current_dir().context("read current dir")?;
        std::env::set_current_dir(path)
            .with_context(|| format!("set current dir to {}", path.display()))?;
        Ok(Self { previous })
    }
}

impl Drop for CurrentDirGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.previous);
    }
}

#[derive(Default)]
struct RecordingPromptTaskController {
    prompts: Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl TaskController for RecordingPromptTaskController {
    async fn stop_task(&self, _session_id: &str) -> Result<()> {
        Ok(())
    }

    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        true
    }

    async fn send_prompt(
        &self,
        session_id: &str,
        message: &str,
    ) -> std::result::Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        self.prompts
            .lock()
            .expect("recorded prompt mutex")
            .push((session_id.to_string(), message.to_string()));
        Ok(())
    }
}

async fn start_server(state: AppState) -> Result<RunningServer> {
    let mut config = state.config.clone();
    config.bind_addr = "127.0.0.1:0".parse()?;
    config.enable_cors = true;

    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_for_health(&base_url).await;

    Ok(RunningServer { base_url, handle })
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

async fn create_m18_server(
    temp: &Path,
) -> Result<(
    RunningServer,
    Arc<RecordingPromptTaskController>,
    Arc<dyn SessionStore>,
)> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (mut state, abort_handles) = deps.into_state_with_abort_handles();
    assert!(
        abort_handles.is_empty(),
        "M18 black-box test must not start task execution"
    );
    let controller = Arc::new(RecordingPromptTaskController::default());
    state.task_controller = Some(controller.clone());
    let session_store = state.session_store.clone();
    Ok((start_server(state).await?, controller, session_store))
}

fn sample_task_request(workspace: &Path, prompt: &str) -> CreateTaskRequest {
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

fn run_ah_output(ah_home: &Path, cwd: &Path, args: &[String]) -> Result<std::process::Output> {
    Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(args)
        .env("AH_HOME", ah_home)
        .env("AH_DAEMON_DB_PATH", ah_home.join("daemon.sqlite"))
        .env("HOME", ah_home)
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .current_dir(cwd)
        .reliable_output()
        .with_context(|| format!("run ah {}", args.join(" ")))
}

fn run_ah_json(ah_home: &Path, cwd: &Path, args: Vec<String>) -> Result<Value> {
    let output = run_ah_output(ah_home, cwd, &args)?;

    if !output.status.success() {
        bail!(
            "ah {} failed with status {:?}\nstdout:\n{}\nstderr:\n{}",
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

/// The cause the stand-in server attaches to its rejection, as the real server
/// does from `ServerError::StructuredPromptUnavailable(reason)`.
const REJECTION_DETAIL: &str = "session direct-session: no live prompt subscriber";

/// A stand-in for the prompt endpoint, justified because what is under test is
/// how the **CLI** treats a rejection it is handed: its exit status and what it
/// prints. Which rejection the real server produces for which session is pinned
/// at the server, by `session_prompt_delivery_response`'s own tests; a real
/// server here would need a live session in exactly the unsubscribed state,
/// which is the condition the defect report was about and not what this cell
/// measures.
async fn reject_structured_prompt(AxumPath(session_id): AxumPath<String>) -> Json<Value> {
    Json(json!({
        "sessionId": session_id,
        "accepted": false,
        "deliveryState": "rejected",
        "stopReason": "structured_prompt_unavailable",
        "stopDetail": REJECTION_DETAIL
    }))
}

/// A prompt the server did not accept is a **failed** `ah session prompt`: it
/// exits non-zero and says why, with the stable code and the cause, in both
/// output modes.
///
/// This cell previously asserted the opposite — exit 0 with
/// `rejected: structured_prompt_unavailable` on stdout — which pinned the
/// defect in issue `2026-10-07-session-prompt-exits-zero-when-the-prompt-is-rejected`, fixed in `3378bd7130`
/// rather than the contract: `specs/CLI/README.md` § "General Exit Codes" makes
/// 0 mean success, and a caller that checked the status believed an
/// undelivered prompt had been delivered. The assertions are not weaker; they
/// are now the specified ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_session_prompt_surfaces_structured_rejection_in_text_and_json() -> Result<()> {
    let mut log = TestLog::new("session-prompt-structured-rejection");
    let temp = tempfile::tempdir()?;
    let app = Router::new().route(
        "/api/v1/sessions/:id/prompt",
        post(reject_structured_prompt),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base_url = format!("http://{}", listener.local_addr()?);
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("mock prompt rejection server");
    });

    let common = vec![
        "session".into(),
        "prompt".into(),
        "direct-session".into(),
        "--message".into(),
        "follow-up".into(),
        "--remote-server".into(),
        base_url.clone(),
    ];
    let text_output = run_ah_output(temp.path(), temp.path(), &common)?;
    let mut json_args = vec!["--json".into()];
    json_args.extend(common);
    let json_output = run_ah_output(temp.path(), temp.path(), &json_args)?;
    log.record(format!(
        "text_status={:?} text_stdout={:?} text_stderr={:?}",
        text_output.status.code(),
        String::from_utf8_lossy(&text_output.stdout),
        String::from_utf8_lossy(&text_output.stderr)
    ));
    log.record(format!(
        "json_status={:?} json_stdout={:?} json_stderr={:?}",
        json_output.status.code(),
        String::from_utf8_lossy(&json_output.stdout),
        String::from_utf8_lossy(&json_output.stderr)
    ));

    // Text mode: a failure, explained on stderr, with nothing on stdout that a
    // reader could mistake for an acknowledgement.
    assert!(
        !text_output.status.success(),
        "a rejected prompt must not exit 0"
    );
    assert!(String::from_utf8(text_output.stdout)?.trim().is_empty());
    let text_stderr = String::from_utf8(text_output.stderr)?;
    assert!(
        text_stderr.contains("structured_prompt_unavailable"),
        "the stable code is on stderr: {text_stderr}"
    );
    assert!(
        text_stderr.contains(REJECTION_DETAIL),
        "…and so is the cause the server gave: {text_stderr}"
    );

    // JSON mode: the same exit status, and the server's document — including
    // the cause — still on stdout for a machine caller to read.
    assert!(
        !json_output.status.success(),
        "--json does not turn a rejection into a success"
    );
    let json: Value = serde_json::from_slice(&json_output.stdout)?;
    assert_eq!(json["accepted"], false);
    assert_eq!(json["stopReason"], "structured_prompt_unavailable");
    assert_eq!(json["stopDetail"], REJECTION_DETAIL);

    handle.abort();
    let _ = handle.await;
    Ok(())
}

#[derive(Debug, Clone)]
struct CapturedPrompt {
    method: String,
    session_id: String,
    body: Value,
}

async fn capture_prompt(
    State(captured): State<Arc<Mutex<Option<CapturedPrompt>>>>,
    AxumPath(session_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    *captured.lock().expect("capture prompt mutex") = Some(CapturedPrompt {
        method: "POST".to_string(),
        session_id: session_id.clone(),
        body,
    });
    Json(json!({
        "sessionId": session_id,
        "accepted": true
    }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_cli_session_prompt_remote_backend() -> Result<()> {
    let mut log = TestLog::new("session-prompt-remote-backend");
    let temp = tempfile::tempdir()?;
    let captured = Arc::new(Mutex::new(None));
    let app = Router::new()
        .route("/api/v1/sessions/:id/prompt", post(capture_prompt))
        .with_state(Arc::clone(&captured));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base_url = format!("http://{}", listener.local_addr()?);
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("mock prompt server");
    });

    let stdout = run_ah_json(
        temp.path(),
        temp.path(),
        vec![
            "--json".into(),
            "session".into(),
            "prompt".into(),
            "session-remote-1".into(),
            "--message".into(),
            "remote follow-up".into(),
            "--operation-id".into(),
            "stable-cli-operation-1".into(),
            "--remote-server".into(),
            base_url.clone(),
        ],
    )?;
    log.record(format!("stdout={stdout}"));

    assert_eq!(stdout["sessionId"], "session-remote-1");
    assert_eq!(stdout["accepted"], true);
    let captured = captured
        .lock()
        .expect("capture prompt mutex")
        .clone()
        .expect("CLI should have sent a request to the remote backend");
    assert_eq!(captured.method, "POST");
    assert_eq!(captured.session_id, "session-remote-1");
    assert_eq!(captured.body["prompt"], "remote follow-up");
    assert_eq!(captured.body["operationId"], "stable-cli-operation-1");

    handle.abort();
    let _ = handle.await;
    Ok(())
}

/// Runs on `ah`'s own 16 MiB stack ([`ah_cli::on_ah_main_stack`]) rather
/// than on the 2 MiB test thread `#[tokio::test]` would `block_on` it on, and
/// gives the runtime's workers, which run the in-process REST server, the same
/// stack. The test never parses the `ah` command tree in-process (every CLI
/// call is a child `ah`), but in a debug build both its own future (which
/// holds every step's locals and polls the REST client inline) and the
/// server's request handling overflow a 1.5 MiB stack
/// (`RUST_MIN_STACK=1572864`), so the default 2 MiB leaves no margin as steps
/// or handler layers are added.
#[test]
#[serial]
fn e2e_complete_rest_m18_cli_blackbox_against_server() -> Result<()> {
    ah_cli::on_ah_main_stack(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .thread_stack_size(ah_core::async_entrypoint::ENTRYPOINT_STACK_BYTES)
            .enable_all()
            .build()
            .context("build the test's tokio runtime")?
            .block_on(cli_blackbox_against_server())
    })
}

async fn cli_blackbox_against_server() -> Result<()> {
    let mut log = TestLog::new("cli-blackbox-against-server");
    let temp = tempfile::tempdir()?;
    let _cwd_guard = CurrentDirGuard::enter(temp.path())?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("story.txt"), "base\n")?;

    let (server, prompt_controller, session_store) = create_m18_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client
        .create_task(&sample_task_request(
            &workspace,
            "complete REST M18 CLI blackbox",
        ))
        .await?;
    let task_id = task.task_id.clone();
    let session_id = task.session_ids.first().expect("session id").clone();
    log.record(format!("task_id={task_id} session_id={session_id}"));

    let base = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            session_id: Some(session_id.clone()),
            branch_id: Some("m18-main".to_string()),
            name: Some("base".to_string()),
        })
        .await?;
    fs::write(workspace.join("story.txt"), "base\nhead\n")?;
    let head = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: Some(workspace.to_string_lossy().to_string()),
            session_id: Some(session_id.clone()),
            branch_id: Some("m18-main".to_string()),
            name: Some("head".to_string()),
        })
        .await?;

    let ah_home = temp.path().join("ah-home");
    fs::create_dir_all(&ah_home)?;

    let session_files = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "session".into(),
            "files".into(),
            session_id.clone(),
            "--remote-server".into(),
            server.base_url.clone(),
        ],
    )?;
    assert!(
        session_files["items"].as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item["path"] == "story.txt"
                    && item["status"] == "modified"
                    && item["sessionId"] == session_id
            })
        }),
        "session files should expose modified session files through the REST-backed CLI: {session_files}"
    );

    let session_file = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "session".into(),
            "file".into(),
            session_id.clone(),
            "story.txt".into(),
            "--remote-server".into(),
            server.base_url.clone(),
        ],
    )?;
    assert_eq!(session_file["sessionId"], session_id);
    assert_eq!(session_file["path"], "story.txt");
    assert_eq!(session_file["text"], "base\nhead\n");

    let session_diff = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "session".into(),
            "diff".into(),
            session_id.clone(),
            "--remote-server".into(),
            server.base_url.clone(),
        ],
    )?;
    assert!(
        session_diff["filesChanged"].as_u64().unwrap_or_default() > 0,
        "session diff should expose the snapshot-backed session changes: {session_diff}"
    );
    assert!(
        session_diff["diff"].as_str().unwrap_or_default().contains("+head"),
        "session diff should include the edited line: {session_diff}"
    );

    let session_file_diff = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "session".into(),
            "diff".into(),
            session_id.clone(),
            "story.txt".into(),
            "--remote-server".into(),
            server.base_url.clone(),
        ],
    )?;
    assert_eq!(session_file_diff["sessionId"], session_id);
    assert_eq!(session_file_diff["path"], "story.txt");
    assert_eq!(session_file_diff["status"], "modified");
    assert!(
        session_file_diff["diff"].as_str().unwrap_or_default().contains("+head"),
        "session file diff should include the edited line: {session_file_diff}"
    );

    let branch = client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: head.id.clone(),
            name: Some("preview".to_string()),
            session_id: Some(session_id.clone()),
        })
        .await?;
    log.record(format!(
        "base_snapshot={} head_snapshot={} branch={}",
        base.id, head.id, branch.id
    ));

    let http = reqwest::Client::new();
    let feedback = http
        .post(format!(
            "{}/api/v1/tasks/{task_id}/feedback",
            server.base_url
        ))
        .json(&json!({
            "type": "question",
            "question": "Approve the CLI blackbox change?",
            "sessionId": session_id
        }))
        .send()
        .await?;
    let feedback_status = feedback.status();
    let feedback_text = feedback.text().await?;
    assert!(
        feedback_status.is_success(),
        "feedback create failed: status={feedback_status} body={feedback_text}"
    );
    let feedback_body: Value = serde_json::from_str(&feedback_text)?;
    let feedback_id = feedback_body["id"].as_str().expect("feedback id").to_string();
    log.record(format!("feedback_id={feedback_id}"));

    let prompt = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "session".into(),
            "prompt".into(),
            session_id.clone(),
            "--message".into(),
            "blackbox follow-up".into(),
            "--remote-server".into(),
            server.base_url.clone(),
        ],
    )?;
    assert_eq!(prompt["sessionId"], session_id);
    assert_eq!(prompt["accepted"], true);
    assert_eq!(
        prompt_controller.prompts.lock().expect("recorded prompt mutex").as_slice(),
        &[(session_id.clone(), "blackbox follow-up".to_string())]
    );

    let running_api = client
        .list_sessions(Some(&FilterQuery {
            status: Some("running".to_string()),
            agent: None,
            project_id: None,
            org_id: None,
            task_id: None,
            ..FilterQuery::default()
        }))
        .await?;
    assert!(
        running_api.items.iter().any(|session| {
            session.id == session_id
                && session.status == SessionStatus::Running
                && session.links.events == format!("/api/v1/sessions/{session_id}/events")
                && session.links.logs == format!("/api/v1/sessions/{session_id}/logs")
        }),
        "REST API should list the running session with event/log links: {running_api:?}"
    );

    let running_cli = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "session".into(),
            "list".into(),
            "--status".into(),
            "running".into(),
            "--remote-server".into(),
            server.base_url.clone(),
        ],
    )?;
    assert!(
        running_cli["items"].as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item["id"] == session_id
                    && item["status"] == "running"
                    && item["links"]["events"] == format!("/api/v1/sessions/{session_id}/events")
                    && item["links"]["logs"] == format!("/api/v1/sessions/{session_id}/logs")
            })
        }),
        "ah session list should expose running session metadata from the REST API: {running_cli}"
    );

    let shown_api = client.get_session(&session_id).await?;
    assert_eq!(shown_api.id, session_id);
    assert_eq!(shown_api.status, SessionStatus::Running);
    assert_eq!(shown_api.task.prompt, "complete REST M18 CLI blackbox");
    assert_eq!(
        shown_api.workspace.mount_path,
        workspace.to_string_lossy().to_string()
    );
    let shown_api_view = client.get_session_view(&session_id).await?;
    assert_eq!(shown_api_view.liveness, SessionLiveness::Live);

    let shown_cli = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "session".into(),
            "show".into(),
            session_id.clone(),
            "--remote-server".into(),
            server.base_url.clone(),
        ],
    )?;
    assert_eq!(shown_cli["id"], session_id);
    assert_eq!(shown_cli["status"], "running");
    assert_eq!(shown_cli["liveness"], "live");
    assert_eq!(
        shown_cli["task"]["prompt"],
        "complete REST M18 CLI blackbox"
    );
    assert_eq!(
        shown_cli["workspace"]["mountPath"],
        workspace.to_string_lossy().to_string()
    );

    // Session logs are the agent's output. This server runs no task (see
    // `create_m18_server`), so nothing would ever write one; the line below
    // stands in for the agent's, written through the server's own session
    // store exactly as a running agent's log events are. The prompt sent
    // above is not a log: since the delivered-history fix (a human prompt is
    // recorded as typed `user_input`, never as a `user: …` log line that
    // would read as assistant output) it reaches the session's events and
    // recording, which the recording checks below assert, and must stay out
    // of its logs.
    const AGENT_LOG: &str = "agent: applied the requested change";
    session_store
        .add_session_event(
            &session_id,
            SessionEvent::log(
                SessionLogLevel::Info,
                AGENT_LOG.to_string(),
                None,
                u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default(),
            ),
        )
        .await?;

    let logs_api = client
        .get_session_logs(
            &session_id,
            Some(&LogQuery {
                tail: Some(10),
                level: None,
                since: None,
            }),
        )
        .await?;
    assert!(
        logs_api.items.iter().any(|entry| entry.message == AGENT_LOG),
        "REST API should expose the session's log lines: {logs_api:?}"
    );
    assert!(
        !logs_api.items.iter().any(|entry| entry.message == "user: blackbox follow-up"),
        "a delivered human prompt must not appear as a session log line: {logs_api:?}"
    );

    let logs_cli = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "session".into(),
            "logs".into(),
            session_id.clone(),
            "--tail".into(),
            "10".into(),
            "--remote-server".into(),
            server.base_url.clone(),
        ],
    )?;
    assert!(
        logs_cli["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|entry| entry["message"] == AGENT_LOG)),
        "ah session logs should expose the session's log lines from the REST API: {logs_cli}"
    );

    let timeline_api = client.get_session_timeline(&session_id).await?;
    assert_eq!(timeline_api.session_id, session_id);
    assert!(
        timeline_api.fs_snapshots.iter().any(|snapshot| snapshot.id == base.id)
            && timeline_api.fs_snapshots.iter().any(|snapshot| snapshot.id == head.id),
        "REST API timeline should expose session filesystem snapshots: {timeline_api:?}"
    );

    let timeline_cli = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "session".into(),
            "timeline".into(),
            session_id.clone(),
            "--remote-server".into(),
            server.base_url.clone(),
        ],
    )?;
    assert_eq!(timeline_cli["sessionId"], session_id);
    assert!(
        timeline_cli["fsSnapshots"].as_array().is_some_and(|items| {
            items.iter().any(|snapshot| snapshot["id"] == base.id)
                && items.iter().any(|snapshot| snapshot["id"] == head.id)
        }),
        "ah session timeline should expose REST filesystem snapshots: {timeline_cli}"
    );

    let snapshots_api = client.list_session_fs_snapshots(&session_id, None).await?;
    assert!(
        snapshots_api.snapshots.iter().any(|snapshot| snapshot.id == head.id),
        "REST API should list the session head snapshot: {snapshots_api:?}"
    );

    let snapshots_cli = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "session".into(),
            "snapshots".into(),
            session_id.clone(),
            "--limit".into(),
            "10".into(),
            "--remote-server".into(),
            server.base_url.clone(),
        ],
    )?;
    assert!(
        snapshots_cli["snapshots"]
            .as_array()
            .is_some_and(|items| items.iter().any(|snapshot| snapshot["id"] == head.id)),
        "ah session snapshots should expose REST filesystem snapshots: {snapshots_cli}"
    );

    let recording_api = client.download_session_recording(&session_id, None).await?;
    assert_eq!(recording_api.format, "ahr-json");
    assert!(
        recording_api
            .events
            .iter()
            .any(|event| event.data.contains("blackbox follow-up")),
        "REST API recording should include live session events: {recording_api:?}"
    );

    let recording_cli = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "session".into(),
            "recording".into(),
            session_id.clone(),
            "--remote-server".into(),
            server.base_url.clone(),
        ],
    )?;
    assert_eq!(recording_cli["format"], "ahr-json");
    assert!(
        recording_cli["events"]
            .as_array()
            .is_some_and(|events| events.iter().any(|event| event["data"]
                .as_str()
                .is_some_and(|data| data.contains("blackbox follow-up")))),
        "ah session recording should expose live session events from the REST API: {recording_cli}"
    );

    let recording_output = temp.path().join("recording-output.json");
    let recording_output_cli = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "session".into(),
            "recording".into(),
            session_id.clone(),
            "--remote-server".into(),
            server.base_url.clone(),
            "--output".into(),
            recording_output.display().to_string(),
        ],
    )?;
    assert_eq!(recording_output_cli["format"], "ahr-json");
    assert_eq!(
        recording_output_cli["output"].as_str(),
        Some(recording_output.to_string_lossy().as_ref())
    );
    assert!(
        recording_output_cli["outputBytes"].as_u64().is_some_and(|bytes| bytes > 0),
        "ah session recording --output should report written bytes: {recording_output_cli}"
    );
    let recording_output_json: Value = serde_json::from_slice(
        &fs::read(&recording_output)
            .with_context(|| format!("read {}", recording_output.display()))?,
    )?;
    assert!(
        recording_output_json["events"]
            .as_array()
            .is_some_and(|events| events.iter().any(|event| event["data"]
                .as_str()
                .is_some_and(|data| data.contains("blackbox follow-up")))),
        "ah session recording --output should write the JSON recording document: {recording_output_json}"
    );

    let paused = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "task".into(),
            "pause".into(),
            task_id.clone(),
            "--remote-server".into(),
            server.base_url.clone(),
        ],
    )?;
    assert_eq!(paused["id"], task_id);
    assert_eq!(paused["status"], "paused");
    assert!(
        paused["affectedSessions"]
            .as_array()
            .is_some_and(|sessions| !sessions.is_empty()),
        "task pause should affect the running session: {paused}"
    );

    let resumed = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "task".into(),
            "resume".into(),
            task_id.clone(),
            "--remote-server".into(),
            server.base_url.clone(),
        ],
    )?;
    assert_eq!(resumed["id"], task_id);
    assert_eq!(resumed["status"], "running");

    let diff = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "snapshot".into(),
            "diff".into(),
            head.id.clone(),
            base.id.clone(),
            "--remote-server".into(),
            server.base_url.clone(),
        ],
    )?;
    assert!(
        diff["filesChanged"].as_u64().unwrap_or_default() > 0,
        "snapshot diff should report changed files: {diff}"
    );
    assert!(
        diff["diff"].as_str().unwrap_or_default().contains("+head"),
        "snapshot diff should include the edited line: {diff}"
    );

    let file = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "branch".into(),
            "file".into(),
            branch.id.clone(),
            "story.txt".into(),
            "--remote-server".into(),
            server.base_url.clone(),
        ],
    )?;
    assert_eq!(file["branchId"], branch.id);
    assert_eq!(file["text"], "base\nhead\n");

    let answered = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "feedback".into(),
            "respond".into(),
            feedback_id.clone(),
            "--task".into(),
            task_id.clone(),
            "--text".into(),
            "yes".into(),
            "--remote-server".into(),
            server.base_url.clone(),
        ],
    )?;
    assert_eq!(answered["id"], feedback_id);
    assert_eq!(answered["status"], "answered");
    assert_eq!(answered["response"]["text"], "yes");

    let manager_status = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "manager".into(),
            "status".into(),
            "--remote-server".into(),
            server.base_url.clone(),
        ],
    )?;
    assert_eq!(manager_status["online"], true);

    let channel = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "manager".into(),
            "channels".into(),
            "--remote-server".into(),
            server.base_url.clone(),
            "create".into(),
            "--type".into(),
            "cli".into(),
        ],
    )?;
    // M1 multi-tenant channel registry (commit 65bb97be0) issues a fresh
    // UUID per channel rather than reusing `channel_type` as the row id,
    // so the spec for `ah manager channels test|delete <CHANNEL_ID>` now
    // requires capturing the real id from the create response. Assert the
    // type still reflects the request and that the id round-trips through
    // the subsequent test/delete calls.
    assert_eq!(channel["channel_type"], "cli");
    let channel_id = channel["id"]
        .as_str()
        .expect("create response should expose the channel id as a string")
        .to_string();
    assert!(
        !channel_id.is_empty(),
        "create response must include a non-empty channel id: {channel}"
    );

    let channel_test = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "manager".into(),
            "channels".into(),
            "--remote-server".into(),
            server.base_url.clone(),
            "test".into(),
            channel_id.clone(),
        ],
    )?;
    assert_eq!(channel_test["success"], true);

    let deleted = run_ah_json(
        &ah_home,
        temp.path(),
        vec![
            "--json".into(),
            "manager".into(),
            "channels".into(),
            "--remote-server".into(),
            server.base_url.clone(),
            "delete".into(),
            channel_id.clone(),
        ],
    )?;
    assert_eq!(deleted["removed"], channel_id);

    server.stop().await;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ParityRow {
    status: String,
    endpoint: String,
    command: String,
    notes: String,
}

#[test]
fn verify_cli_rest_parity() -> Result<()> {
    let root = repo_root();
    let cli_rows = parse_parity_rows(&root.join("specs/CLI/snapshot.md"))?;
    let api_rows = parse_parity_rows(&root.join("specs/REST-Service/API.md"))?;

    let cli_set: BTreeSet<_> = cli_rows.iter().cloned().collect();
    let api_set: BTreeSet<_> = api_rows.iter().cloned().collect();
    if cli_set != api_set {
        let only_cli: Vec<_> = cli_set.difference(&api_set).collect();
        let only_api: Vec<_> = api_set.difference(&cli_set).collect();
        bail!(
            "CLI/API parity tables disagree\nonly in CLI snapshot: {only_cli:#?}\nonly in API.md: {only_api:#?}"
        );
    }

    let implemented_routes =
        parse_server_routes(&root.join("crates/ah-rest-server/src/server.rs"))?;
    assert_implemented_cli_examples_parse(&cli_rows)?;
    for row in cli_rows {
        match row.status.as_str() {
            "implemented" => {
                let Some((method, path)) = split_endpoint(&row.endpoint) else {
                    bail!(
                        "implemented CLI mapping has malformed endpoint `{}` for `{}`",
                        row.endpoint,
                        row.command
                    );
                };
                // Axum registers WebSocket upgrades as GET routes (the
                // `WebSocketUpgrade` extractor runs inside a `get()` handler),
                // so a mapping documented as `WS` is satisfied by a `GET`
                // registration. The route's WebSocket behavior itself is
                // covered by the streaming tests, not by this table.
                let method = if method == "WS" { "GET" } else { method };
                if !implemented_routes.contains_key(&format!("{method} {path}")) {
                    bail!(
                        "implemented CLI mapping `{}` -> `{}` is not registered in server.rs",
                        row.command,
                        row.endpoint
                    );
                }
            }
            "planned" => {
                if row.notes.trim().is_empty() || row.notes.trim() == "-" {
                    bail!(
                        "planned CLI mapping `{}` must include an explicit note",
                        row.command
                    );
                }
            }
            other => bail!(
                "unsupported CLI parity status `{other}` for command `{}`; use implemented or planned",
                row.command
            ),
        }
    }

    Ok(())
}

fn assert_implemented_cli_examples_parse(rows: &[ParityRow]) -> Result<()> {
    for row in rows {
        if row.status != "implemented" {
            continue;
        }
        if row.command == "none" {
            continue;
        }

        let argv = example_cli_argv(&row.command);
        // Built and matched on the stack `ah` runs Clap on: the whole command
        // tree takes about 1.5 MiB of stack in a debug build, at the edge of
        // a test thread's 2 MiB (`ah_cli::on_ah_main_stack`).
        let matched = {
            let argv = argv.clone();
            ah_cli::on_ah_main_stack(move || {
                ah_cli::Cli::command().try_get_matches_from(argv).map(|_| ())
            })
        };
        if let Err(err) = matched {
            bail!(
                "implemented CLI mapping `{}` -> `{}` does not parse through clap\nargv: {:?}\n{}",
                row.command,
                row.endpoint,
                argv,
                err
            );
        }
    }
    Ok(())
}

fn example_cli_argv(command: &str) -> Vec<String> {
    command
        .split_whitespace()
        .map(|token| match token {
            "<URL>" => "http://127.0.0.1:9".to_string(),
            "<TASK_ID>" => "task-m18".to_string(),
            "<SESSION_ID>" => "session-m18".to_string(),
            "<SNAPSHOT_ID>" => "snapshot-m18".to_string(),
            "<AGAINST>" => "snapshot-base".to_string(),
            "<BRANCH_ID>" => "branch-m18".to_string(),
            "<FEEDBACK_ID>" => "feedback-m18".to_string(),
            "<CHANNEL_ID>" => "cli".to_string(),
            "<PATH>" => "story.txt".to_string(),
            "<TYPE>" => "cli".to_string(),
            // `--agent` of `ah session resume` takes only the agents that can
            // resume a session (`claude-code`, `codex`), and `--native` one of
            // them with that agent's own session id.
            "<AGENT>" => "claude-code".to_string(),
            "<AGENT:NATIVE_ID>" => "claude-code:4a0c9f6e-1b2d-4c3e-8f70-0123456789ab".to_string(),
            "<FILE>" => "response.json".to_string(),
            other if other.starts_with('<') && other.ends_with('>') => "value".to_string(),
            other => other.to_string(),
        })
        .collect()
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn parse_parity_rows(path: &Path) -> Result<Vec<ParityRow>> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("read parity table from {}", path.display()))?;
    let start_marker = "<!-- CLI_REST_PARITY:BEGIN -->";
    let end_marker = "<!-- CLI_REST_PARITY:END -->";
    let start = content
        .find(start_marker)
        .with_context(|| format!("{} is missing {start_marker}", path.display()))?;
    let rest = &content[start + start_marker.len()..];
    let end = rest
        .find(end_marker)
        .with_context(|| format!("{} is missing {end_marker}", path.display()))?;
    let block = &rest[..end];
    let mut rows = Vec::new();

    for (line_index, line) in block.lines().enumerate() {
        let line = line.trim();
        if !line.starts_with('|') {
            continue;
        }
        let columns: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
        if columns.len() != 4 {
            bail!(
                "{} parity table line {} has {} columns, expected 4: {}",
                path.display(),
                line_index + 1,
                columns.len(),
                line
            );
        }
        if columns[0].eq_ignore_ascii_case("Status") || columns[0].starts_with("---") {
            continue;
        }
        rows.push(ParityRow {
            status: columns[0].to_string(),
            endpoint: columns[1].to_string(),
            command: columns[2].to_string(),
            notes: columns[3].to_string(),
        });
    }

    if rows.is_empty() {
        bail!("{} parity table has no mapping rows", path.display());
    }
    Ok(rows)
}

fn split_endpoint(endpoint: &str) -> Option<(&str, &str)> {
    let (method, path) = endpoint.split_once(' ')?;
    Some((method.trim(), path.trim()))
}

fn parse_server_routes(path: &Path) -> Result<BTreeMap<String, String>> {
    let content =
        fs::read_to_string(path).with_context(|| format!("read routes from {}", path.display()))?;
    let lines: Vec<_> = content.lines().collect();
    let mut routes = BTreeMap::new();

    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        if !line.contains(".route(") {
            index += 1;
            continue;
        }

        let mut window = String::new();
        let mut depth: isize = 0;
        let mut end_index = index;
        for (offset, next) in lines[index..].iter().enumerate() {
            window.push_str(next);
            window.push('\n');
            for ch in next.chars() {
                match ch {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
            }
            end_index = index + offset;
            if depth <= 0 {
                break;
            }
        }

        if let Some(route_path) = first_quoted_path(&window) {
            for method in ["get", "post", "put", "patch", "delete"] {
                if window.contains(&format!("{method}(")) {
                    let endpoint = format!(
                        "{} {}",
                        method.to_ascii_uppercase(),
                        normalize_route_path(&route_path)
                    );
                    routes.insert(endpoint, route_path.clone());
                }
            }
        }

        index = end_index + 1;
    }

    Ok(routes)
}

fn first_quoted_path(text: &str) -> Option<String> {
    let first_quote = text.find('"')?;
    let tail = &text[first_quote + 1..];
    let second_quote = tail.find('"')?;
    Some(tail[..second_quote].to_string())
}

fn normalize_route_path(path: &str) -> String {
    let mut normalized = String::from("/api/v1");
    for segment in path.trim_start_matches('/').split('/') {
        normalized.push('/');
        if let Some(name) = segment.strip_prefix(':') {
            normalized.push('{');
            normalized.push_str(name);
            normalized.push('}');
        } else if let Some(name) = segment.strip_prefix('*') {
            normalized.push('{');
            normalized.push_str(name);
            normalized.push('}');
        } else {
            normalized.push_str(segment);
        }
    }
    normalized
}
