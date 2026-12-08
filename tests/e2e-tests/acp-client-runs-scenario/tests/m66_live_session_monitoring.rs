// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M66 live session monitoring validation for REST and `ah session` CLI.
//!
//! This test avoids real `ah review` credentials by launching a deterministic
//! review-like ACP scenario through the production REST task/session stack.
//! While the session is still running, it probes the same monitoring surfaces
//! used by operators: session list/show/logs/files/diff/timeline/recording plus
//! AHR export where the generated recording is available.

use ah_process_output::ReliableOutput;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

use acp_client_runs_scenario::workspace_binaries::resolve_or_build_binary;
use ah_domain_types::{AcpLaunchCommand, AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, FilterQuery, ListSessionFilesQuery, LogQuery, OutputConfig, RepoConfig,
    RepoMode, RuntimeConfig, RuntimeType, Session, SessionFileDiffQuery, SessionRecordingQuery,
    SessionStatus,
};
use ah_rest_client::{RestClient, auth::AuthConfig};
use ah_rest_server::{Server, config::ServerConfig, dependencies::DefaultServerDependencies};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use tempfile::TempDir;
use tokio::process::Command;
use tokio::time::{Instant, sleep, timeout};
use tracing_subscriber::{EnvFilter, FmtSubscriber};
use url::Url;

const REVIEW_FILE: &str = "src/review.txt";
const REVIEW_TEXT: &str = "M66 live review monitoring evidence";

fn init_tracing() {
    let _ = FmtSubscriber::builder()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace tests dir")
        .parent()
        .expect("workspace tests parent")
        .parent()
        .expect("repo root")
        .join("tests")
        .join("scenarios")
}

struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(root: &Path, name: &str) -> Result<Self> {
        let dir = root.join("logs");
        fs::create_dir_all(&dir).context("create test log dir")?;
        let path = dir.join(format!("{name}.log"));
        fs::write(&path, format!("test={name}\n")).context("create test log")?;
        Ok(Self { path })
    }

    fn append(&self, label: &str, content: impl AsRef<str>) -> Result<()> {
        let mut file = OpenOptions::new()
            .append(true)
            .open(&self.path)
            .with_context(|| format!("open {}", self.path.display()))?;
        writeln!(file, "\n===== {label} =====")?;
        file.write_all(content.as_ref().as_bytes())?;
        if !content.as_ref().ends_with('\n') {
            writeln!(file)?;
        }
        Ok(())
    }

    fn failure_hint(&self) -> String {
        let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log={} size={} bytes", self.path.display(), size)
    }
}

struct TestServerHandle {
    addr: SocketAddr,
    abort_handles: Vec<tokio::task::AbortHandle>,
    recordings_dir: PathBuf,
}

impl TestServerHandle {
    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn events_ahr_path(&self, session_id: &str) -> PathBuf {
        self.recordings_dir.join(session_id).join("events.ahr")
    }
}

impl Drop for TestServerHandle {
    fn drop(&mut self) {
        for handle in &self.abort_handles {
            handle.abort();
        }
    }
}

async fn start_test_server(root: &Path, db_path: &Path, ah_bin: &Path) -> Result<TestServerHandle> {
    let recordings_dir = root.join("recordings");
    let fake_home = root.join("agent-home");
    let ah_home = root.join("agent-ah-home");
    fs::create_dir_all(&recordings_dir).context("create recordings dir")?;
    fs::create_dir_all(&fake_home).context("create fake agent home")?;
    fs::create_dir_all(&ah_home).context("create agent AH_HOME")?;

    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid bind address"),
        enable_cors: true,
        database_path: db_path.to_string_lossy().to_string(),
        recordings_dir: Some(recordings_dir.clone()),
        ..Default::default()
    };
    config.execution.agent_env_overrides = vec![
        (
            "_AH_TEST_HOME".to_string(),
            fake_home.to_string_lossy().into_owned(),
        ),
        (
            "AH_HOME".to_string(),
            ah_home.to_string_lossy().into_owned(),
        ),
        ("AH_BIN".to_string(), ah_bin.to_string_lossy().into_owned()),
    ];

    let deps = DefaultServerDependencies::new(config.clone())
        .await
        .context("create REST server dependencies")?;
    let (state, mut bg_abort_handles) = deps.into_state_with_abort_handles();
    let server = Server::with_state(config, state).await.context("create REST server")?;
    let bound = server.bind().await.context("bind REST server")?;
    let addr = bound.local_addr();

    let server_handle = tokio::spawn(async move {
        if let Err(error) = bound.serve().await {
            tracing::warn!(%error, "REST server exited with error");
        }
    });
    bg_abort_handles.push(server_handle.abort_handle());
    sleep(Duration::from_millis(100)).await;

    Ok(TestServerHandle {
        addr,
        abort_handles: bg_abort_handles,
        recordings_dir,
    })
}

fn run_git(log: &TestLog, cwd: &Path, args: &[&str]) -> Result<String> {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .reliable_output()
        .with_context(|| format!("run git {}", args.join(" ")))?;
    log_command_output(log, &format!("git {}", args.join(" ")), &output)?;
    if !output.status.success() {
        bail!(
            "git {} failed with status {}; {}",
            args.join(" "),
            output.status,
            log.failure_hint()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn log_command_output(log: &TestLog, label: &str, output: &Output) -> Result<()> {
    log.append(
        label,
        format!(
            "status={}\nstdout:\n{}\nstderr:\n{}\n",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ),
    )
}

fn prepare_review_repo(root: &Path, log: &TestLog) -> Result<(PathBuf, String)> {
    let repo = root.join("review-repo");
    fs::create_dir_all(repo.join("src")).context("create review repo")?;
    fs::write(
        repo.join(REVIEW_FILE),
        "initial review note\nfinding: pending\n",
    )
    .context("seed review file")?;
    run_git(log, &repo, &["init"])?;
    run_git(log, &repo, &["checkout", "-B", "main"])?;
    run_git(log, &repo, &["config", "user.email", "m66@example.invalid"])?;
    run_git(log, &repo, &["config", "user.name", "M66 Test"])?;
    run_git(log, &repo, &["add", "."])?;
    run_git(log, &repo, &["commit", "-m", "seed review fixture"])?;
    let head = run_git(log, &repo, &["rev-parse", "HEAD"])?;
    Ok((repo, head))
}

async fn create_live_review_task(
    client: &RestClient,
    scenario_path: &Path,
    working_dir: &Path,
    commit: &str,
    mock_agent_bin: &Path,
) -> Result<String> {
    let launch_cmd = AcpLaunchCommand {
        binary: mock_agent_bin.to_path_buf(),
        args: vec![
            "--disable-follower".to_string(),
            "--scenario".to_string(),
            scenario_path.to_string_lossy().to_string(),
            "--grace-period-ms".to_string(),
            "0".to_string(),
        ],
    };
    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Acp,
            version: "test".to_string(),
        },
        model: "test-model".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some("M66 Review Monitor".to_string()),
        acp_stdio_launch_command: Some(launch_cmd),
        tier: None,
    };
    let repo_url = Url::parse(&format!("file://{}", working_dir.display()))
        .context("parse fixture repo URL")?;
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "Review the current change and keep the live monitoring session open.".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: Some(repo_url),
            branch: Some("main".to_string()),
            commit: Some(commit.to_string()),
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(working_dir.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![agent],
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
    };

    let response = client.create_task(&request).await.context("create live review task")?;
    response
        .session_ids
        .into_iter()
        .next()
        .context("task response did not include a session id")
}

async fn wait_for_running_file_surface(
    client: &RestClient,
    session_id: &str,
    log: &TestLog,
) -> Result<Session> {
    let deadline = Instant::now() + Duration::from_secs(12);
    let query = ListSessionFilesQuery {
        path: Some(REVIEW_FILE.to_string()),
        ..Default::default()
    };
    let mut last_files_error = None;

    loop {
        let session = client
            .get_session(session_id)
            .await
            .with_context(|| format!("get session {session_id} while waiting for live file"))?;
        let file_seen = match client.list_session_files(session_id, Some(&query)).await {
            Ok(files) => files.items.iter().any(|item| item.path == REVIEW_FILE),
            Err(error) => {
                last_files_error = Some(error.to_string());
                false
            }
        };

        if session.status == SessionStatus::Running && file_seen {
            log.append(
                "live surface ready",
                format!(
                    "session_id={session_id}\nstatus={}\nfile={REVIEW_FILE}\n",
                    session.status
                ),
            )?;
            return Ok(session);
        }

        if matches!(
            session.status,
            SessionStatus::Completed | SessionStatus::Failed | SessionStatus::Cancelled
        ) {
            bail!(
                "session reached terminal status {} before live monitoring probes; last files error={:?}; {}",
                session.status,
                last_files_error,
                log.failure_hint()
            );
        }

        if Instant::now() >= deadline {
            bail!(
                "timed out waiting for running session with {} visible; last status={:?}, last files error={:?}; {}",
                REVIEW_FILE,
                session.status,
                last_files_error,
                log.failure_hint()
            );
        }
        sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_for_ahr(path: &Path) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if fs::metadata(path).map(|m| m.len() > 0).unwrap_or(false) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!(
                "timed out waiting for non-empty AHR recording at {}",
                path.display()
            );
        }
        sleep(Duration::from_millis(100)).await;
    }
}

fn cli_env(root: &Path) -> Result<Vec<(String, String)>> {
    let home = root.join("cli-home");
    let ah_home = root.join("cli-ah-home");
    fs::create_dir_all(&home).context("create CLI fake home")?;
    fs::create_dir_all(&ah_home).context("create CLI AH_HOME")?;
    Ok(vec![
        ("HOME".to_string(), home.to_string_lossy().into_owned()),
        (
            "_AH_TEST_HOME".to_string(),
            home.to_string_lossy().into_owned(),
        ),
        (
            "AH_HOME".to_string(),
            ah_home.to_string_lossy().into_owned(),
        ),
        ("NO_COLOR".to_string(), "1".to_string()),
    ])
}

async fn run_ah_json(
    ah_bin: &Path,
    envs: &[(String, String)],
    log: &TestLog,
    args: &[String],
) -> Result<Value> {
    let mut command = Command::new(ah_bin);
    command.args(args).envs(envs.iter().map(|(k, v)| (k, v)));
    let output = timeout(Duration::from_secs(20), command.output())
        .await
        .with_context(|| format!("ah {} timed out", args.join(" ")))?
        .with_context(|| format!("spawn ah {}", args.join(" ")))?;
    log_command_output(log, &format!("ah {}", args.join(" ")), &output)?;
    if !output.status.success() {
        bail!(
            "ah {} failed with status {}; {}",
            args.join(" "),
            output.status,
            log.failure_hint()
        );
    }
    serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "parse JSON stdout for ah {}; {}",
            args.join(" "),
            log.failure_hint()
        )
    })
}

fn session_args(base_url: &str, command: &str, extra: &[&str]) -> Vec<String> {
    let mut args = vec![
        "--json".to_string(),
        "session".to_string(),
        command.to_string(),
        "--remote-server".to_string(),
        base_url.to_string(),
    ];
    args.extend(extra.iter().map(|arg| arg.to_string()));
    args
}

fn json_array<'a>(value: &'a Value, field: &str) -> Result<&'a Vec<Value>> {
    value
        .get(field)
        .and_then(Value::as_array)
        .with_context(|| format!("expected JSON array field {field}: {value}"))
}

fn assert_json_item_path(items: &[Value], path: &str) -> Result<()> {
    ensure!(
        items.iter().any(|item| item.get("path").and_then(Value::as_str) == Some(path)),
        "expected JSON items to contain path {path}: {items:?}"
    );
    Ok(())
}

async fn assert_rest_surfaces(client: &RestClient, session_id: &str) -> Result<()> {
    let listed = client
        .list_sessions(Some(&FilterQuery {
            status: Some("running".to_string()),
            ..Default::default()
        }))
        .await
        .context("REST list running sessions")?;
    ensure!(
        listed.items.iter().any(|session| session.id == session_id),
        "REST list did not include running session {session_id}"
    );

    let shown = client.get_session(session_id).await.context("REST show session")?;
    ensure!(
        shown.status == SessionStatus::Running,
        "expected running session from REST show, got {}",
        shown.status
    );

    let logs = client
        .get_session_logs(
            session_id,
            Some(&LogQuery {
                tail: Some(25),
                level: None,
                since: None,
            }),
        )
        .await
        .context("REST session logs")?;
    ensure!(!logs.items.is_empty(), "REST session logs were empty");

    let files = client
        .list_session_files(
            session_id,
            Some(&ListSessionFilesQuery {
                path: Some(REVIEW_FILE.to_string()),
                ..Default::default()
            }),
        )
        .await
        .context("REST session files")?;
    ensure!(
        files.items.iter().any(|item| item.path == REVIEW_FILE),
        "REST files did not include {REVIEW_FILE}: {:?}",
        files.items
    );

    let diff = client.diff_session(session_id).await.context("REST session diff")?;
    ensure!(
        diff.files_changed >= 1,
        "REST whole-session diff had no changed files"
    );
    ensure!(
        diff.diff.contains(REVIEW_TEXT),
        "REST whole-session diff did not contain review evidence: {}",
        diff.diff
    );

    let file_diff = client
        .diff_session_file(
            session_id,
            REVIEW_FILE,
            Some(&SessionFileDiffQuery {
                snapshot_id: None,
                context: Some(3),
            }),
        )
        .await
        .context("REST session file diff")?;
    ensure!(
        file_diff.path == REVIEW_FILE,
        "REST file diff returned {}",
        file_diff.path
    );
    ensure!(
        file_diff.diff.contains(REVIEW_TEXT),
        "REST file diff did not include review evidence: {}",
        file_diff.diff
    );

    let timeline =
        client.get_session_timeline(session_id).await.context("REST session timeline")?;
    ensure!(
        timeline.session_id == session_id,
        "REST timeline session id mismatch"
    );
    ensure!(
        timeline.recording.as_ref().is_some_and(|r| r.format == "ahr-json"),
        "REST timeline did not advertise ahr-json recording: {:?}",
        timeline.recording
    );

    let recording = client
        .download_session_recording(session_id, Some(&SessionRecordingQuery::default()))
        .await
        .context("REST session recording")?;
    ensure!(
        recording.format == "ahr-json",
        "unexpected recording format {}",
        recording.format
    );
    ensure!(
        !recording.events.is_empty(),
        "REST recording returned no events while session was running"
    );

    Ok(())
}

async fn assert_cli_surfaces(
    ah_bin: &Path,
    cli_env: &[(String, String)],
    log: &TestLog,
    base_url: &str,
    session_id: &str,
    ahr_path: &Path,
    output_dir: &Path,
) -> Result<()> {
    let list = run_ah_json(
        ah_bin,
        cli_env,
        log,
        &session_args(base_url, "list", &["--all"]),
    )
    .await
    .context("CLI session list")?;
    ensure!(
        json_array(&list, "items")?
            .iter()
            .any(
                |item| item.get("id").and_then(Value::as_str) == Some(session_id)
                    && item.get("status").and_then(Value::as_str) == Some("running")
            ),
        "CLI session list did not include running session {session_id}: {list}"
    );

    let show = run_ah_json(
        ah_bin,
        cli_env,
        log,
        &session_args(base_url, "show", &[session_id]),
    )
    .await
    .context("CLI session show")?;
    ensure!(
        show.get("id").and_then(Value::as_str) == Some(session_id),
        "CLI show id mismatch"
    );
    ensure!(
        show.get("status").and_then(Value::as_str) == Some("running"),
        "CLI show did not report running status: {show}"
    );

    let logs = run_ah_json(
        ah_bin,
        cli_env,
        log,
        &session_args(base_url, "logs", &[session_id, "--tail", "25"]),
    )
    .await
    .context("CLI session logs")?;
    ensure!(
        !json_array(&logs, "items")?.is_empty(),
        "CLI logs were empty: {logs}"
    );

    let files = run_ah_json(
        ah_bin,
        cli_env,
        log,
        &session_args(base_url, "files", &[session_id, "--path", REVIEW_FILE]),
    )
    .await
    .context("CLI session files")?;
    assert_json_item_path(json_array(&files, "items")?, REVIEW_FILE)?;

    let file = run_ah_json(
        ah_bin,
        cli_env,
        log,
        &session_args(base_url, "file", &[session_id, REVIEW_FILE]),
    )
    .await
    .context("CLI session file")?;
    ensure!(
        file.get("text")
            .and_then(Value::as_str)
            .is_some_and(|text| text.contains(REVIEW_TEXT)),
        "CLI session file did not include review evidence: {file}"
    );

    let diff = run_ah_json(
        ah_bin,
        cli_env,
        log,
        &session_args(base_url, "diff", &[session_id]),
    )
    .await
    .context("CLI session diff")?;
    ensure!(
        diff.get("diff")
            .and_then(Value::as_str)
            .is_some_and(|text| text.contains(REVIEW_TEXT)),
        "CLI session diff did not include review evidence: {diff}"
    );

    let file_diff = run_ah_json(
        ah_bin,
        cli_env,
        log,
        &session_args(base_url, "diff", &[session_id, REVIEW_FILE]),
    )
    .await
    .context("CLI session file diff")?;
    ensure!(
        file_diff
            .get("diff")
            .and_then(Value::as_str)
            .is_some_and(|text| text.contains(REVIEW_TEXT)),
        "CLI session file diff did not include review evidence: {file_diff}"
    );

    let timeline = run_ah_json(
        ah_bin,
        cli_env,
        log,
        &session_args(base_url, "timeline", &[session_id]),
    )
    .await
    .context("CLI session timeline")?;
    ensure!(
        timeline.get("sessionId").and_then(Value::as_str) == Some(session_id),
        "CLI timeline session id mismatch: {timeline}"
    );
    ensure!(
        timeline.get("recording").and_then(|r| r.get("format")).and_then(Value::as_str)
            == Some("ahr-json"),
        "CLI timeline did not expose ahr-json recording metadata: {timeline}"
    );

    let recording = run_ah_json(
        ah_bin,
        cli_env,
        log,
        &session_args(base_url, "recording", &[session_id]),
    )
    .await
    .context("CLI session recording")?;
    ensure!(
        recording.get("format").and_then(Value::as_str) == Some("ahr-json"),
        "CLI recording format mismatch: {recording}"
    );
    ensure!(
        !json_array(&recording, "events")?.is_empty(),
        "CLI recording returned no events: {recording}"
    );

    let recording_output = output_dir.join("session-recording.json");
    let recording_written = run_ah_json(
        ah_bin,
        cli_env,
        log,
        &session_args(
            base_url,
            "recording",
            &[
                session_id,
                "--output",
                recording_output.to_str().context("recording output path utf8")?,
            ],
        ),
    )
    .await
    .context("CLI session recording --output")?;
    ensure!(
        recording_output.exists(),
        "CLI recording --output did not create {}",
        recording_output.display()
    );
    ensure!(
        recording_written
            .get("outputBytes")
            .and_then(Value::as_u64)
            .is_some_and(|bytes| bytes > 0),
        "CLI recording --output reported no bytes: {recording_written}"
    );

    let export_output = output_dir.join("session.rollout.jsonl");
    let export = run_ah_json(
        ah_bin,
        cli_env,
        log,
        &[
            "--json".to_string(),
            "session".to_string(),
            "export".to_string(),
            ahr_path.to_string_lossy().into_owned(),
            "--format".to_string(),
            "codex".to_string(),
            "--output".to_string(),
            export_output.to_string_lossy().into_owned(),
        ],
    )
    .await
    .context("CLI session export")?;
    ensure!(
        export_output.exists(),
        "CLI session export did not create {}",
        export_output.display()
    );
    ensure!(
        export
            .get("output_bytes")
            .and_then(Value::as_u64)
            .is_some_and(|bytes| bytes > 0),
        "CLI session export reported no bytes: {export}"
    );

    Ok(())
}

/// Verifies the production REST and `ah session` CLI monitoring surfaces can
/// inspect a running review-like session.
///
/// @tag rest
/// @tag session-monitoring
/// @tag m66
#[tokio::test(flavor = "multi_thread")]
async fn m66_live_session_monitoring_surfaces_rest_and_cli() -> Result<()> {
    init_tracing();

    let temp = TempDir::new().context("create temp dir")?;
    let log = TestLog::new(
        temp.path(),
        "m66_live_session_monitoring_surfaces_rest_and_cli",
    )?;
    let ah_bin = resolve_or_build_binary("ah").context("resolve ah binary")?;
    let mock_agent_bin =
        resolve_or_build_binary("mock-agent").context("resolve mock-agent binary")?;
    log.append(
        "binaries",
        format!(
            "ah={}\nmock-agent={}\n",
            ah_bin.display(),
            mock_agent_bin.display()
        ),
    )?;

    let scenario_path = scenarios_dir().join("e2e").join("m66_live_review_monitoring.yaml");
    ensure!(
        scenario_path.exists(),
        "required scenario does not exist: {}",
        scenario_path.display()
    );
    let (repo, commit) = prepare_review_repo(temp.path(), &log)?;
    let server = start_test_server(temp.path(), &temp.path().join("m66.sqlite"), &ah_bin).await?;
    let base_url = server.url();
    let client = RestClient::from_url(&base_url, AuthConfig::default())
        .with_context(|| format!("create REST client for {base_url}"))?;

    let session_id =
        create_live_review_task(&client, &scenario_path, &repo, &commit, &mock_agent_bin)
            .await
            .context("launch live review task")?;
    log.append(
        "session",
        format!("session_id={session_id}\nbase_url={base_url}\n"),
    )?;

    let live_session = wait_for_running_file_surface(&client, &session_id, &log).await?;
    ensure!(
        live_session.workspace.mount_path == repo.to_string_lossy(),
        "expected in-place workspace {}, got {}",
        repo.display(),
        live_session.workspace.mount_path
    );

    // `GET /logs` intentionally exposes persisted SessionEvent::Log entries,
    // not every assistant message. Exercise the production non-prompt running
    // agent input route once: it records a log entry without injecting another
    // natural-language turn or moving this in-flight ACP session to paused.
    match client
        .running_agent_input(
            &session_id,
            &serde_json::json!({"kind": "keystrokes", "payload": [10]}),
        )
        .await
    {
        Ok(response) => log.append("log input", format!("{response}\n"))?,
        Err(error) => log.append("log input error", error.to_string())?,
    }

    assert_rest_surfaces(&client, &session_id)
        .await
        .context("REST live monitoring surfaces")?;

    let ahr_path = server.events_ahr_path(&session_id);
    wait_for_ahr(&ahr_path).await?;
    let cli_env = cli_env(temp.path())?;
    assert_cli_surfaces(
        &ah_bin,
        &cli_env,
        &log,
        &base_url,
        &session_id,
        &ahr_path,
        temp.path(),
    )
    .await
    .context("CLI live monitoring surfaces")?;

    if let Err(error) = client.stop_session(&session_id, Some("m66 monitoring test cleanup")).await
    {
        log.append("cleanup stop error", error.to_string())?;
    }

    Ok(())
}
