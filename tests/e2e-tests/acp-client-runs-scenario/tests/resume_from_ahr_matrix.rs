// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resume-from-AHR Matrix E2E Tests (Level 3), and the native resume history
//! matrix of Agent Session Supervision (`test_session_supervision_native_resume_history_matrix`,
//! `specs/Agent-Session-Supervision.md` §6, §7.3 and §14, ASS-14.5).
//!
//! Verifies the cross-client session portability promise: for each agent the
//! recovery capability registry resumes natively from a session Agent Harbor
//! writes (`ah_recovery_capability::Registry::seeded_resume_software`), import
//! an AHR recording into the agent's native store, launch the real agent in
//! resume mode, and verify the first LLM request contains the original
//! conversation history.
//!
//! # Test Flow (per agent)
//!
//! 1. **Record phase**: Run mock-agent through a scenario via the REST server
//!    and keep the session's `events.ahr`. The cell imports the
//!    interrupted-turn fixture made from it (`interrupted_turn_fixture`): the
//!    recording with one more tool call at its end that has no result, a
//!    dangling call.
//! 2. **Import** the AHR through the production `ah session resume-ahr
//!    --no-launch`: the AHR reader of `ah session export` and the target's
//!    production `AgentSessionWriter`, under its versioned
//!    `AhrImportCapability` of the version the cell probed
//!    (`--target-version`). A native agent (Claude Code, Codex, Grok Build)
//!    is installed in its own isolated store; a structured-context file
//!    (goose, OpenCode, Gemini, Qwen) is written where the agent's store reads
//!    it. The test converts nothing itself.
//! 3. **Start the mocked LLM** (`llm-api-proxy` with a continuation scenario).
//! 4. **Resume** the exact native id the import reported, with the argv and
//!    environment rendered from the registry's resume recipe
//!    (`acp_client_runs_scenario::resume_cells`); the test adds only the
//!    agent's one-turn mode and the mocked endpoint's address.
//! 5. **Verify** the first LLM request carries the required history markers
//!    (the first prompt, file and tool names, the last turn) and tool history,
//!    and, in the native resume history matrix, that the dangling call reaches
//!    the agent as its registry entry declares (`dangling_tool_calls`):
//!    absent where the production writer drops it (Claude Code and goose drop
//!    a dangling call themselves; Grok Build declares nothing and has no
//!    sourced interrupted form, so its writer drops it and reports the loss),
//!    and answered by exactly the agent's own interrupted result where the
//!    writer closes it (Codex `aborted`, opencode `Tool execution aborted`,
//!    Gemini CLI `[Operation Cancelled] Operation cancelled.`, Qwen Code its
//!    orphaned-call repair error), never by a successful one.
//!
//! OpenCode's import fills the empty store the installed `opencode` migrates
//! itself (`ah_agents::opencode_session::schema_template_from_binary`), the
//! store schema of that exact release. Grok Build's import is `native`: it
//! installs the session directory in the cell's `GROK_HOME` and adds its row
//! to Grok's shared search index, beside a session the real grok created
//! there itself, whose row must survive unchanged
//! (`ah_agents::grok_session::GrokSessionStore`).
//!
//! # The native resume history matrix
//!
//! `build.rs` generates one test per registry cell. A cell probes the binary
//! the dev shell puts on `PATH` with the entry's declared probe and lets the
//! registry select the entry, exactly as admission does; an entry without a
//! tested range, a failed probe or a version outside the range is refused and
//! the cell fails with the refusal, as does an agent without a production-path
//! arm. Gaps are reported (the cell's log, the CI skip tracker for the M8 arm
//! gaps) and never pass.
//!
//! # Mocks
//!
//! Only the LLM API is mocked: `llm-api-proxy` serves a scripted continuation
//! so the first request the resumed agent sends can be inspected and no real
//! provider is contacted (the only credential is that endpoint's test key).
//! The source session is recorded from the in-repo `mock-agent` ACP agent
//! running a scripted scenario; it is the recorded subject, not a stand-in for
//! the system under test, which is the import, the recipe and the real
//! resumed agent.

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::config_gen::opencode_test_env;
use acp_client_runs_scenario::native_tui_harness::write_claude_onboarding_skip;
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use acp_client_runs_scenario::test_daemon::ScopedTestDaemonEnvironment;
use ah_agents::agy_session::AntiGravitySessionWriter;
use ah_core::{
    AgentSessionWriter, AgentType as CoreAgentType, ObservedEvent, ObservedEventKind,
    ObservedEventTimeline, SessionMetadata, ToolResult as AhToolResult,
    agent_paths::{GOOSE_PATH_ROOT_ENV_VAR, goose_isolated_home_env},
    prepare_gemini_session_path,
};
use ah_domain_types::{AgentSoftware, AgentSoftwareBuild};
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{
    AcpLaunchCommand, AgentChoice, CreateTaskRequest, OutputConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType, SessionEvent as ApiSessionEvent, SessionLogLevel, SessionStatus,
    SessionToolStatus,
};
use ah_rest_client::RestClient;
use ah_rest_client::auth::AuthConfig;
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use anyhow::{Context, Result};
use chrono::Utc;
use futures::StreamExt;
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

const REQUIRED_HISTORY_MARKERS: &[&str] = &[
    "Create a utils module for the project",
    "project.toml",
    "src/utils.rs",
    "tests/test_utils.rs",
    "format_greeting",
    "wrap_error",
];

fn init() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .try_init();
}

fn prepare_claude_resume_config(
    resume_home: &Path,
    project_dir: &Path,
    api_key: &str,
) -> Result<PathBuf> {
    let config_dir = resume_home.join(".claude");

    // Claude Code's configuration location changed across the rolling matrix.
    // Seed the legacy HOME-relative file and the modern CLAUDE_CONFIG_DIR file
    // so every installed release starts non-interactively while sharing the
    // same isolated session store under `<resume_home>/.claude/projects`.
    let claude_version =
        acp_client_runs_scenario::version_matrix::nix_scalar_pin("claude-code-default")
            .context("read claude-code-default pin for onboarding seed")?;
    write_claude_onboarding_skip(resume_home, project_dir, api_key, &claude_version)
        .context("seed legacy Claude HOME onboarding state")?;
    write_claude_onboarding_skip(&config_dir, project_dir, api_key, &claude_version)
        .context("seed Claude config-dir onboarding state")?;

    Ok(config_dir)
}

fn resume_test_log_path(name: &str) -> PathBuf {
    let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-logs")
        .join("resume_from_ahr_matrix");
    std::fs::create_dir_all(&log_dir).expect("create resume test log directory");
    log_dir.join(format!("{name}-{}.log", Uuid::new_v4()))
}

fn write_resume_test_log(name: &str, content: &str) {
    let log_path = resume_test_log_path(name);
    std::fs::write(log_path, content).expect("write resume test log");
}

fn resume_test_log_hint(path: &Path) -> String {
    let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("log={} ({} bytes)", path.display(), size)
}

async fn wait_for_child_output(
    mut child: tokio::process::Child,
    label: &str,
    timeout: Duration,
) -> Result<std::process::Output> {
    use tokio::io::AsyncReadExt;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let stdout_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut stdout) = stdout {
            stdout.read_to_end(&mut buf).await?;
        }
        std::io::Result::Ok(buf)
    });
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut stderr) = stderr {
            stderr.read_to_end(&mut buf).await?;
        }
        std::io::Result::Ok(buf)
    });

    let deadline = tokio::time::Instant::now() + timeout;
    let (status, timed_out) = tokio::select! {
        status = child.wait() => (
            status.with_context(|| format!("{label} wait failed"))?,
            false,
        ),
        _ = tokio::time::sleep_until(deadline) => {
            tracing::warn!("{label} did not exit within {:?}, killing", timeout);
            child.kill().await.with_context(|| format!("kill timed-out {label}"))?;
            (
                child.wait().await.with_context(|| format!("reap timed-out {label}"))?,
                true,
            )
        }
    };

    let stdout = stdout_task
        .await
        .with_context(|| format!("{label} stdout reader task failed"))?
        .with_context(|| format!("{label} stdout read failed"))?;
    let stderr = stderr_task
        .await
        .with_context(|| format!("{label} stderr reader task failed"))?
        .with_context(|| format!("{label} stderr read failed"))?;

    if timed_out {
        let stdout = String::from_utf8_lossy(&stdout);
        let stderr = String::from_utf8_lossy(&stderr);
        anyhow::bail!(
            "{label} did not exit within {timeout:?}\nstdout:\n{}\nstderr:\n{}",
            bounded_output_excerpt(&stdout),
            bounded_output_excerpt(&stderr),
        );
    }

    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

// Versioned resume clients can spend substantial wall time waiting for the
// shared executor, starting, and draining while the proxy remains healthy and
// the full workspace competes for CPU and I/O. Give capture, conversion, proxy
// setup, and the resumed client one shared budget: a fast capture transfers its
// unused allowance to a starved client, while nextest retains a fixed cleanup
// and diagnostic reserve.
const AHR_CAPTURE_EVENT_TIMEOUT: Duration = Duration::from_secs(180);
const AHR_CAPTURE_TERMINAL_GRACE: Duration = Duration::from_secs(15);
const AHR_CAPTURE_STREAM_DRAIN_GRACE: Duration = Duration::from_millis(500);
const AHR_CAPTURE_MAX_ATTEMPTS: usize = 2;
const RESUME_MATRIX_PHASE_BUDGET: Duration = Duration::from_secs(360);
const RESUME_MATRIX_NEXTEST_TIMEOUT: Duration = Duration::from_secs(480);
const RESUME_MATRIX_TIMEOUT_HEADROOM: Duration = Duration::from_secs(120);

#[test]
fn resume_phase_timeouts_preserve_nextest_headroom() {
    assert_eq!(AHR_CAPTURE_EVENT_TIMEOUT, Duration::from_secs(180));
    assert_eq!(AHR_CAPTURE_TERMINAL_GRACE, Duration::from_secs(15));
    assert_eq!(RESUME_MATRIX_PHASE_BUDGET, Duration::from_secs(360));
    assert!(AHR_CAPTURE_TERMINAL_GRACE < AHR_CAPTURE_EVENT_TIMEOUT);
    assert!(AHR_CAPTURE_EVENT_TIMEOUT < RESUME_MATRIX_PHASE_BUDGET);
    assert_eq!(
        RESUME_MATRIX_PHASE_BUDGET + RESUME_MATRIX_TIMEOUT_HEADROOM,
        RESUME_MATRIX_NEXTEST_TIMEOUT
    );
}

fn remaining_resume_phase_budget(started_at: Instant, label: &str) -> Result<Duration> {
    RESUME_MATRIX_PHASE_BUDGET
        .checked_sub(started_at.elapsed())
        .filter(|remaining| !remaining.is_zero())
        .with_context(|| {
            format!(
                "{label} exhausted the shared {RESUME_MATRIX_PHASE_BUDGET:?} resume phase budget"
            )
        })
}

async fn record_ahr_session_within_phase_budget(
    scenario_file: &str,
    started_at: Instant,
) -> Result<(Vec<ApiSessionEvent>, tempfile::TempDir, PathBuf)> {
    for attempt in 1..=AHR_CAPTURE_MAX_ATTEMPTS {
        let remaining = remaining_resume_phase_budget(started_at, "AHR capture")?;
        // Boxed, as the cell arms are: the capture builds the REST server's
        // whole state on the polling thread, and its future overflows the
        // test thread's 2 MiB stack when it is held inline.
        let capture = tokio::time::timeout(remaining, Box::pin(record_ahr_session(scenario_file)))
            .await
            .with_context(|| {
            format!(
                "AHR capture exceeded the shared {RESUME_MATRIX_PHASE_BUDGET:?} resume phase budget"
            )
        })??;

        if let Some(deficit) = ahr_capture_deficit(&capture.0) {
            if attempt == AHR_CAPTURE_MAX_ATTEMPTS {
                anyhow::bail!(
                    "AHR capture remained incomplete after {attempt} attempts: {deficit}"
                );
            }

            tracing::warn!(
                attempt,
                max_attempts = AHR_CAPTURE_MAX_ATTEMPTS,
                %deficit,
                "Retrying incomplete AHR capture with a fresh server and workspace"
            );
            continue;
        }

        return Ok(capture);
    }

    unreachable!("AHR capture loop always returns or reports its final deficit")
}

fn ahr_capture_deficit(events: &[ApiSessionEvent]) -> Option<String> {
    let completed = events.iter().any(
        |event| matches!(event, ApiSessionEvent::Status(status) if status.status == SessionStatus::Completed),
    );
    let history = serde_json::to_string(events).expect("serialize reconstructed AHR events");
    let missing_markers = REQUIRED_HISTORY_MARKERS
        .iter()
        .copied()
        .filter(|marker| !history.contains(marker))
        .collect::<Vec<_>>();

    if completed && missing_markers.is_empty() {
        return None;
    }

    let statuses = events
        .iter()
        .filter_map(|event| match event {
            ApiSessionEvent::Status(status) => Some(format!("{:?}", status.status)),
            _ => None,
        })
        .collect::<Vec<_>>();
    Some(format!(
        "completed_status={completed}, statuses={statuses:?}, missing_history_markers={missing_markers:?}, event_count={}",
        events.len()
    ))
}

fn history_contains_required_markers<T: serde::Serialize>(events: &[T]) -> bool {
    let history = serde_json::to_string(events).expect("serialize captured history events");
    REQUIRED_HISTORY_MARKERS.iter().all(|marker| history.contains(marker))
}

fn next_ahr_event_timeout(
    events: &[serde_json::Value],
    terminal_seen: bool,
    event_timeout: Duration,
) -> Duration {
    if terminal_seen {
        AHR_CAPTURE_STREAM_DRAIN_GRACE
    } else if history_contains_required_markers(events) {
        // Once every required history marker has arrived, a missing terminal
        // status is an incomplete capture rather than a reason to consume the
        // full per-event allowance. Return promptly so the fresh-capture retry
        // retains enough of the shared phase budget to run.
        AHR_CAPTURE_TERMINAL_GRACE
    } else {
        event_timeout
    }
}

#[test]
fn incomplete_ahr_captures_require_retry() {
    let queued_only = vec![ApiSessionEvent::status(SessionStatus::Queued, 1)];
    assert!(ahr_capture_deficit(&queued_only).is_some());

    let completed_without_history = vec![ApiSessionEvent::status(SessionStatus::Completed, 2)];
    assert!(ahr_capture_deficit(&completed_without_history).is_some());

    let mut complete_history = REQUIRED_HISTORY_MARKERS.join(" ");
    complete_history.push_str(" captured");
    let complete = vec![
        ApiSessionEvent::log(SessionLogLevel::Info, complete_history, None, 3),
        ApiSessionEvent::status(SessionStatus::Completed, 4),
    ];
    assert_eq!(ahr_capture_deficit(&complete), None);
}

#[test]
fn complete_history_shortens_only_the_terminal_wait() {
    let ordinary = vec![serde_json::json!({"message": "still collecting"})];
    assert_eq!(
        next_ahr_event_timeout(&ordinary, false, AHR_CAPTURE_EVENT_TIMEOUT),
        AHR_CAPTURE_EVENT_TIMEOUT
    );

    let complete_history = vec![serde_json::json!({
        "message": REQUIRED_HISTORY_MARKERS.join(" ")
    })];
    assert_eq!(
        next_ahr_event_timeout(&complete_history, false, AHR_CAPTURE_EVENT_TIMEOUT),
        AHR_CAPTURE_TERMINAL_GRACE
    );
    assert_eq!(
        next_ahr_event_timeout(&complete_history, true, AHR_CAPTURE_EVENT_TIMEOUT),
        AHR_CAPTURE_STREAM_DRAIN_GRACE
    );
}

fn bounded_output_excerpt(output: &str) -> &str {
    const MAX_BYTES: usize = 4_000;
    if output.len() <= MAX_BYTES {
        return output;
    }
    let mut end = MAX_BYTES;
    while !output.is_char_boundary(end) {
        end -= 1;
    }
    &output[..end]
}

/// Locate the mock-agent binary.
///
/// Uses the shared `workspace_binaries` resolver so the platform-correct
/// executable name (`mock-agent` vs `mock-agent.exe`) and both `debug` and
/// `release` target directories are honored.
fn find_mock_agent_binary() -> Option<PathBuf> {
    acp_client_runs_scenario::workspace_binaries::find_target_binary("mock-agent")
        .or_else(|| which::which("mock-agent").ok())
}

/// Assert that the mock-agent binary is built. Built by `just build-rust`
/// (workspace `cargo build`).
fn assert_mock_agent_binary() -> PathBuf {
    find_mock_agent_binary().expect(
        "mock-agent binary must be built. Run `just build-rust` (or `cargo build -p mock-agent`) \
         from a Nix dev-shell before executing tests.",
    )
}

/// Assert that an agent binary is available on PATH (provided by Nix dev-shell).
fn assert_agent_binary(name: &str) {
    assert!(
        which::which(name).is_ok(),
        "{name} must be on PATH (provided by the Nix dev-shell). \
         Enter the dev-shell with `nix develop` or `direnv allow` before running tests."
    );
}

/// Scenario files for the capture phase.
fn session_format_scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios/session_format")
}

/// Scenario files for the resume phase.
fn resume_scenarios_dir() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests/scenarios/session")
}

/// Initialise a minimal git repo.
fn init_git_repo(dir: &Path) -> Result<()> {
    std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(dir)
        .reliable_output()
        .context("git init failed")?;
    std::process::Command::new("git")
        .args([
            "-c",
            "user.email=test@e2e.test",
            "-c",
            "user.name=E2E Test",
            "commit",
            "--allow-empty",
            "-m",
            "init",
        ])
        .current_dir(dir)
        .reliable_output()
        .context("git commit failed")?;
    Ok(())
}

/// A handle owning a running REST server.
struct TestServerHandle {
    addr: SocketAddr,
    abort_handles: Vec<tokio::task::AbortHandle>,
}

impl TestServerHandle {
    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Abort the server and executor, then wait until both have released the
    /// app state that owns their SQLite pools. A capture retry must not start a
    /// replacement server while the prior attempt is still shutting down.
    async fn shutdown(mut self) -> Result<()> {
        for handle in &self.abort_handles {
            handle.abort();
        }

        tokio::time::timeout(Duration::from_secs(30), async {
            while self.abort_handles.iter().any(|handle| !handle.is_finished()) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .context("timed out waiting for AHR capture server tasks to stop")?;

        self.abort_handles.clear();
        Ok(())
    }
}

impl Drop for TestServerHandle {
    fn drop(&mut self) {
        for h in &self.abort_handles {
            h.abort();
        }
    }
}

/// Start a REST server with recordings_dir configured.
async fn start_test_server(db_path: &Path, recordings_dir: &Path) -> Result<TestServerHandle> {
    std::fs::create_dir_all(recordings_dir).ok();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid bind address"),
        enable_cors: true,
        database_path: db_path.to_string_lossy().to_string(),
        recordings_dir: Some(recordings_dir.to_path_buf()),
        ..Default::default()
    };

    let deps = Box::pin(DefaultServerDependencies::new(config.clone()))
        .await
        .context("Failed to create server dependencies")?;

    let (state, mut bg_abort_handles) = deps.into_state_with_abort_handles();

    let server = Box::pin(Server::with_state(config, state))
        .await
        .context("Failed to create server")?;

    let bound = server.bind().await.context("Failed to bind server")?;
    let addr = bound.local_addr();

    let server_handle = tokio::spawn(async move {
        if let Err(e) = bound.serve().await {
            tracing::warn!("REST server error: {}", e);
        }
    });
    bg_abort_handles.push(server_handle.abort_handle());

    tokio::time::sleep(Duration::from_millis(100)).await;

    Ok(TestServerHandle {
        addr,
        abort_handles: bg_abort_handles,
    })
}

/// Collect SSE events until the session reaches a terminal status.
async fn collect_events_until_complete(
    client: &RestClient,
    session_id: &str,
    timeout: Duration,
) -> Result<Vec<serde_json::Value>> {
    let mut stream = client
        .stream_session_events(session_id)
        .await
        .context("Failed to open SSE stream")?;

    let mut events: Vec<serde_json::Value> = Vec::new();
    let mut terminal_seen = false;

    loop {
        let current_timeout = next_ahr_event_timeout(&events, terminal_seen, timeout);
        match tokio::time::timeout(current_timeout, stream.next()).await {
            Ok(Some(Ok(api_event))) => {
                let value = serde_json::to_value(&api_event)?;
                let is_terminal = matches!(
                    &api_event,
                    ApiSessionEvent::Status(s) if matches!(
                        s.status,
                        SessionStatus::Completed
                            | SessionStatus::Failed
                            | SessionStatus::Cancelled
                    )
                );
                events.push(value);
                if is_terminal {
                    tracing::info!("Terminal status seen after {} events", events.len());
                    terminal_seen = true;
                }
            }
            Ok(Some(Err(e))) => {
                tracing::warn!("SSE error: {}", e);
                break;
            }
            Ok(None) => {
                tracing::info!("SSE stream closed after {} events", events.len());
                break;
            }
            Err(_) => {
                if !terminal_seen {
                    tracing::warn!("Timeout waiting for events ({:?})", current_timeout);
                }
                break;
            }
        }
    }

    Ok(events)
}

// ---------------------------------------------------------------------------
// Phase 1: Record a session via REST server and retrieve AHR events
// ---------------------------------------------------------------------------

/// Record a session via mock-agent and return the reconstructed AHR events,
/// the temp directory (kept alive for the recording) and the recording's
/// `events.ahr`, which the resume arms import through the production
/// `ah session resume-ahr`.
async fn record_ahr_session(
    scenario_file: &str,
) -> Result<(Vec<ApiSessionEvent>, tempfile::TempDir, PathBuf)> {
    let mock_agent_binary =
        find_mock_agent_binary().ok_or_else(|| anyhow::anyhow!("mock-agent binary not found"))?;

    let temp_dir = tempfile::tempdir()?;
    let cleanup_log_path = resume_test_log_path("record-ahr-daemon-cleanup");
    std::fs::write(
        &cleanup_log_path,
        format!("scenario={scenario_file}\nstatus=installing daemon scope\n"),
    )
    .with_context(|| format!("create {}", resume_test_log_hint(&cleanup_log_path)))?;

    let ah_binary = resolve_ah_binary().with_context(|| {
        format!(
            "resolve ah binary; {}",
            resume_test_log_hint(&cleanup_log_path)
        )
    })?;
    let mut daemon_scope = ScopedTestDaemonEnvironment::install(temp_dir.path(), ah_binary)
        .with_context(|| {
            format!(
                "isolate AHR capture daemon; {}",
                resume_test_log_hint(&cleanup_log_path)
            )
        })?;
    let workspace_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&workspace_dir)?;
    init_git_repo(&workspace_dir)?;

    let recordings_dir = temp_dir.path().join("recordings");
    let db_path = temp_dir.path().join("capture.sqlite");

    let server = Box::pin(start_test_server(&db_path, &recordings_dir)).await?;
    let api_url = server.url();
    tracing::info!("REST server started at {}", api_url);

    let client = RestClient::from_url(&api_url, AuthConfig::default())?;

    let scenario_path = session_format_scenarios_dir().join(scenario_file);
    if !scenario_path.exists() {
        anyhow::bail!("Scenario file not found: {}", scenario_path.display());
    }

    let launch_cmd = AcpLaunchCommand {
        binary: mock_agent_binary.to_path_buf(),
        args: vec![
            "--disable-follower".to_string(),
            "--scenario".to_string(),
            scenario_path.to_string_lossy().to_string(),
        ],
    };

    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Acp,
            version: "test".to_string(),
        },
        // No model: the mock agent implements neither `session/set_model` nor
        // a model config option, and a launch that names a model fails the
        // session when the agent rejects the selection.
        model: String::new(),
        count: 1,
        settings: Default::default(),
        display_name: Some("AHR Capture Agent".to_string()),
        acp_stdio_launch_command: Some(launch_cmd),
        tier: None,
    };

    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "Create a utils module for the project. Read the existing config, update sources, and add tests.".to_string(),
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
        workspace_path: Some(workspace_dir.to_string_lossy().to_string()),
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
        labels: Default::default(),
        webhooks: vec![],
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

    let response = client.create_task(&request).await?;
    let session_id = response
        .session_ids
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("No session IDs returned"))?;

    tracing::info!("Task created, session_id = {}", session_id);

    let _events =
        collect_events_until_complete(&client, &session_id, AHR_CAPTURE_EVENT_TIMEOUT).await?;

    tracing::info!("SSE collection complete ({} events)", _events.len());

    // Give server time to flush AHR
    tokio::time::sleep(Duration::from_millis(500)).await;

    let events_ahr = ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, &session_id);
    assert!(
        events_ahr.exists(),
        "AHR file should exist at {}",
        events_ahr.display()
    );

    let ahr_events = ah_rest_server::ahr_events::reconstruct_session_events(&events_ahr)?;
    tracing::info!("Reconstructed {} events from AHR", ahr_events.len());
    assert!(
        !ahr_events.is_empty(),
        "AHR should contain at least one event"
    );

    // An incomplete recording can still have a live mock-agent behind it. Stop
    // that process before releasing the server so a fresh retry never overlaps
    // the previous attempt's executor or database pool.
    if let Some(deficit) = ahr_capture_deficit(&ahr_events) {
        // Keep what the incomplete capture recorded, so its failure can be
        // read from the log the error names.
        let events_log = resume_test_log_path("record-ahr-incomplete-events");
        let _ = std::fs::write(
            &events_log,
            format!(
                "deficit={deficit}\n{}\n",
                serde_json::to_string_pretty(&ahr_events).unwrap_or_default()
            ),
        );
        tracing::warn!(log = %events_log.display(), "incomplete AHR capture recorded");
        client
            .cancel_session(&session_id)
            .await
            .context("cancel incomplete AHR capture before retry")?;
    }
    server.shutdown().await.with_context(|| {
        format!(
            "shut down AHR capture server; {}",
            resume_test_log_hint(&cleanup_log_path)
        )
    })?;
    let terminated_daemon_pids = daemon_scope.cleanup().with_context(|| {
        format!(
            "terminate AHR capture daemon tree; {}",
            resume_test_log_hint(&cleanup_log_path)
        )
    })?;
    let cleanup_detail = format!(
        "scenario={scenario_file}\nterminated_daemon_processes={terminated_daemon_pids:?}\nstatus=clean\n"
    );
    std::fs::write(&cleanup_log_path, cleanup_detail)
        .with_context(|| format!("finalize {}", resume_test_log_hint(&cleanup_log_path)))?;
    anyhow::ensure!(
        std::fs::metadata(&cleanup_log_path)?.len() > 0,
        "AHR capture lifecycle log must be nonempty; {}",
        resume_test_log_hint(&cleanup_log_path)
    );

    Ok((ahr_events, temp_dir, events_ahr))
}

/// The `ah` binary the test runs: the one cargo built for this package
/// (`CARGO_BIN_EXE_ah`, injected by `scripts/rust-test-binary-env.sh`), else
/// `AH_BIN`, else the first on `PATH`.
fn resolve_ah_binary() -> Option<PathBuf> {
    std::env::var_os("CARGO_BIN_EXE_ah")
        .or_else(|| std::env::var_os("AH_BIN"))
        .map(PathBuf::from)
        .or_else(|| which::which("ah").ok())
}

#[tokio::test]
async fn test_server_shutdown_waits_for_aborted_background_tasks() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct CompletionFlag(Arc<AtomicBool>);

    impl Drop for CompletionFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    write_resume_test_log(
        "test-server-shutdown",
        "verifying capture server shutdown waits for background task release\n",
    );
    let completed = Arc::new(AtomicBool::new(false));
    let completion_flag = CompletionFlag(Arc::clone(&completed));
    let task = tokio::spawn(async move {
        let _completion_flag = completion_flag;
        std::future::pending::<()>().await;
    });
    let server = TestServerHandle {
        addr: "127.0.0.1:1".parse().expect("test socket address"),
        abort_handles: vec![task.abort_handle()],
    };
    drop(task);

    server.shutdown().await.expect("shutdown test server");

    assert!(
        completed.load(Ordering::SeqCst),
        "shutdown returned before the aborted background task released its state"
    );
}

#[test]
fn claude_resume_config_seeds_legacy_and_modern_locations() {
    let temp_dir = tempfile::tempdir().expect("resume config tempdir");
    let resume_home = temp_dir.path().join("home");
    let project_dir = temp_dir.path().join("project");
    std::fs::create_dir_all(&resume_home).expect("resume home");
    std::fs::create_dir_all(&project_dir).expect("project directory");

    let api_key = "test-ahr-resume-key";
    let config_dir = prepare_claude_resume_config(&resume_home, &project_dir, api_key)
        .expect("seed Claude resume config");
    let config_paths = [
        resume_home.join(".claude.json"),
        config_dir.join(".claude.json"),
    ];
    // Derive the `projects` key through the SAME shared helper the seed writes
    // with. `write_claude_onboarding_skip` documents this as the one spelling it
    // deliberately shares, because "two independent spellings of the same path is
    // exactly the drift that silently disables the whole seed" -- and rolling one
    // here was that drift: `Path::canonicalize` yields `\\?\D:\...` with
    // backslashes, whereas Claude Code keys `projects` by the non-verbatim path
    // with POSIX separators on every platform. The lookup could only return None.
    let project_key = ah_agents::claude::claude_project_key(&project_dir);

    let mut logged_configs = Vec::new();
    for config_path in config_paths {
        let raw = std::fs::read_to_string(&config_path).expect("read Claude resume config");
        let config: serde_json::Value = serde_json::from_str(&raw).expect("parse Claude config");
        logged_configs.push(format!("{}\n{}", config_path.display(), raw));

        assert_eq!(
            config.get("theme").and_then(serde_json::Value::as_str),
            Some("dark")
        );
        assert_eq!(
            config.get("hasCompletedOnboarding").and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            config.get("bypassPermissionsModeAccepted").and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert!(
            config["customApiKeyResponses"]["approved"]
                .as_array()
                .is_some_and(|approved| approved.iter().any(|value| value == api_key)),
            "the isolated API key must be pre-approved"
        );
        assert_eq!(
            config["projects"][&project_key]["hasTrustDialogAccepted"].as_bool(),
            Some(true),
            "the resume workspace must be trusted"
        );
    }

    write_resume_test_log(
        "claude_resume_config_seeds_legacy_and_modern_locations",
        &logged_configs.join("\n---\n"),
    );
    assert_eq!(config_dir, resume_home.join(".claude"));
}

#[cfg(unix)]
#[tokio::test]
async fn timed_out_child_reports_partial_stdout_and_stderr() {
    let mut command = tokio::process::Command::new("sh");
    command
        .args([
            "-c",
            "printf 'startup stdout'; printf 'startup stderr' >&2; sleep 30",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = command.spawn().expect("spawn diagnostic child");

    let error = wait_for_child_output(child, "diagnostic child", Duration::from_millis(100))
        .await
        .expect_err("child should time out");
    let detail = format!("{error:#}");
    write_resume_test_log("timed_out_child_reports_partial_stdout_and_stderr", &detail);

    assert!(
        detail.contains("startup stdout"),
        "stdout must survive timeout: {detail}"
    );
    assert!(
        detail.contains("startup stderr"),
        "stderr must survive timeout: {detail}"
    );
}

/// Return the project path identity Claude Code uses for transcript lookup.
///
/// On macOS, temp directories commonly enter the test as `/var/...`, while
/// Node/Claude Code resolves the process cwd through `/private/var/...`.
/// The transcript must use the canonical cwd in both the JSONL `cwd` fields
/// and the `$HOME/.claude/projects/<encoded-path>` directory, otherwise
/// `claude --resume <id>` reports that the conversation does not exist.
///
/// On Windows, `std::fs::canonicalize` returns an extended-length `\\?\`
/// verbatim path, but Node/Claude Code reports `process.cwd()` without that
/// prefix. `dunce::canonicalize` returns the non-verbatim form, so the
/// transcript directory key matches the cwd the agent actually encodes.
fn claude_code_project_path(project_dir: &Path) -> PathBuf {
    dunce::canonicalize(project_dir).unwrap_or_else(|_| project_dir.to_path_buf())
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn write_grok_proxy_config(grok_home: &Path, proxy_base_url: &str) -> Result<()> {
    std::fs::create_dir_all(grok_home)
        .with_context(|| format!("creating GROK_HOME {}", grok_home.display()))?;
    let config = format!(
        r#"[ui]
permission_mode = "always-approve"
project_picker_disabled = true
auto_update = false
auto_update_checks = false

[endpoints]
models_base_url = "{proxy_base_url}"

[models]
default = "grok-build"

[model.grok-build]
model = "grok-build"
base_url = "{proxy_base_url}"
api_backend = "responses"
env_key = "XAI_API_KEY"

[model.grok-composer-2.5-fast]
model = "grok-composer-2.5-fast"
base_url = "{proxy_base_url}"
api_backend = "responses"
env_key = "XAI_API_KEY"
"#
    );
    std::fs::write(grok_home.join("config.toml"), config)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Request log verification
// ---------------------------------------------------------------------------

/// Check the first captured inference request for exact historical markers.
///
/// This intentionally inspects only the request payload, not the full
/// request/response log. Searching the whole log can pass when a mock response
/// contains the expected fixture text even if the resumed agent did not load
/// the generated native session file.
fn verify_request_log_has_history(log_path: &Path) -> (bool, String) {
    if !log_path.exists() {
        return (false, "Request log file does not exist".to_string());
    }

    let log_content = match std::fs::read_to_string(log_path) {
        Ok(c) => c,
        Err(e) => return (false, format!("Failed to read request log: {}", e)),
    };

    if log_content.is_empty() {
        return (false, "Request log is empty".to_string());
    }

    let request_payload = match first_request_payload(&log_content) {
        Ok(payload) => payload,
        Err(detail) => return (false, detail),
    };
    let request_text = match serde_json::to_string(&request_payload) {
        Ok(text) => text,
        Err(e) => {
            return (
                false,
                format!("Failed to serialize first request payload: {e}"),
            );
        }
    };

    // These markers are distributed across the original user prompt, main-agent
    // tool calls/results and sub-agent tool calls/results that the production
    // import wrote into the native session. Requiring all of
    // them plus tool history in the first resumed request proves that the target
    // agent loaded migrated history rather than only sending the new
    // continuation turn.
    let missing_markers = REQUIRED_HISTORY_MARKERS
        .iter()
        .copied()
        .filter(|marker| !request_text.contains(marker))
        .collect::<Vec<_>>();

    let has_tool_history = request_text.contains("tool_use")
        || request_text.contains("tool_result")
        || request_text.contains("function_call")
        || request_text.contains("local_shell_call")
        || request_text.contains("Bash")
        || request_text.contains("Read")
        || request_text.contains("Write");

    let has_user_role =
        request_text.contains("\"role\":\"user\"") || request_text.contains("\"role\": \"user\"");
    let has_assistant_role = request_text.contains("\"role\":\"assistant\"")
        || request_text.contains("\"role\": \"assistant\"");
    let has_conversation = has_user_role && has_assistant_role;

    let detail = format!(
        "missing_markers={:?}, tool_history={}, conversation={}, request_bytes={}, log_bytes={}",
        missing_markers,
        has_tool_history,
        has_conversation,
        request_text.len(),
        log_content.len()
    );

    let passed = missing_markers.is_empty() && has_tool_history && has_conversation;
    (passed, detail)
}

fn first_request_payload(log_content: &str) -> std::result::Result<serde_json::Value, String> {
    let stream = serde_json::Deserializer::from_str(log_content).into_iter::<serde_json::Value>();
    for value in stream {
        let value = value.map_err(|e| format!("Failed to parse request log JSON stream: {e}"))?;
        if value.get("type").and_then(serde_json::Value::as_str) != Some("request") {
            continue;
        }
        return value
            .get("request")
            .or_else(|| value.get("payload"))
            .or_else(|| value.get("body"))
            .cloned()
            .ok_or_else(|| {
                "First request log entry does not contain a request payload/body".to_string()
            });
    }
    Err("Request log does not contain a request entry".to_string())
}

// ---------------------------------------------------------------------------
// The interrupted turn: a dangling tool call in the imported AHR
// ---------------------------------------------------------------------------

/// The marker in the arguments of the dangling call the interrupted-turn
/// fixture appends ([`interrupted_turn_fixture`]); nothing else in the
/// recording or the resume carries it.
const DANGLING_CALL_MARKER: &str = "AHR-DANGLING-CALL-6d1f";

/// The interrupted-turn fixture every AHR-import cell imports: a copy of the
/// recorded `events.ahr` whose last turn ends with one more tool call, a
/// `ToolUse` the recording holds no `ToolResult` for, as when the session
/// stops while the tool runs. It is written next to `recorded`, with the
/// recorder's own writer; the recorded history before it is unchanged, so
/// every required history marker is still in it.
///
/// The AHR reader keeps that call with the reserved "no result" marker, and
/// the target's production writer handles it as the agent's registry entry
/// declares ([`expected_dangling_outcome`]).
fn interrupted_turn_fixture(recorded: &Path) -> Result<PathBuf> {
    use ah_recorder::format::{RecAgentEvent, session_event_kind_tag};
    use ah_recorder::{AhrReader, AhrWriter, Record, WriterConfig};

    let target = recorded.with_file_name("interrupted-turn.ahr");
    let records = AhrReader::new(recorded)
        .with_context(|| format!("open {}", recorded.display()))?
        .read_all_records()
        .with_context(|| format!("read {}", recorded.display()))?;
    let next_event = records
        .iter()
        .filter_map(|record| match record {
            Record::AgentEvent(event) => Some(event.event_idx),
            _ => None,
        })
        .max()
        .context("the recording has no agent events")?
        + 1;
    let last_ts = records.iter().map(Record::ts_ns).max().unwrap_or(0);
    let call = ApiSessionEvent::ToolUse(ah_rest_api_contract::SessionToolUseEvent {
        tool_name: b"runCmd".to_vec(),
        tool_args: serde_json::to_vec(&serde_json::json!({
            "cmd": format!("printf {DANGLING_CALL_MARKER}"),
            "description": "Run the interrupted command",
        }))?,
        tool_execution_id: b"ahr-dangling-call-6d1f".to_vec(),
        status: SessionToolStatus::Started,
        timestamp: Utc::now().timestamp().max(0) as u64,
    });
    let tag = session_event_kind_tag(&call);
    let payload = serde_json::to_vec(&call)?;
    let mut writer = AhrWriter::create(&target, WriterConfig::default())
        .with_context(|| format!("create {}", target.display()))?;
    for record in records {
        writer.append_record_sync(record).context("copy a recorded record")?;
    }
    writer
        .append_record_sync(Record::AgentEvent(RecAgentEvent::new(
            last_ts + 1,
            next_event,
            tag,
            payload,
        )))
        .context("append the dangling call")?;
    writer.finalize().context("finalize the interrupted-turn AHR")?;
    Ok(target)
}

/// What the first resumed request must show of the dangling call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DanglingOutcome {
    /// The call is not in the request: the agent drops a dangling call.
    Absent,
    /// The call is in the request, answered by exactly the result the
    /// agent itself gives an interrupted call.
    ClosedWith(&'static str),
}

/// The outcome `software`'s registry entry declares for a dangling call,
/// through its production writer's handling, which must follow that
/// declaration (`DanglingCallHandling::follows`): absent when the writer
/// drops it, closed with the agent's own interrupted result when it closes
/// it.
fn expected_dangling_outcome(
    software: AgentSoftware,
    selection: &ah_recovery_capability::Selection<'_>,
) -> Result<DanglingOutcome> {
    use ah_agents::session_writer_registry::{DanglingCallHandling, production_writer_fidelity};

    let agent_type = CoreAgentType::from_software(software)
        .with_context(|| format!("{software:?} has no agent type"))?;
    let handling = production_writer_fidelity(&agent_type)
        .with_context(|| format!("{software:?} has no production writer"))?
        .dangling_tool_calls;
    let declared = selection.capability.dangling_tool_calls.behavior;
    anyhow::ensure!(
        handling.follows(declared),
        "{software:?}'s writer handles a dangling call as {handling:?}, but the selected entry \
         declares {declared:?}"
    );
    Ok(match handling {
        DanglingCallHandling::Dropped => DanglingOutcome::Absent,
        DanglingCallHandling::ClosedAsInterrupted { .. } => {
            DanglingOutcome::ClosedWith(match software {
                AgentSoftware::Codex => ah_agents::CodexSessionWriter::ABORTED_CALL_OUTPUT,
                AgentSoftware::Opencode => ah_agents::OpenCodeSessionWriter::ABORTED_TOOL_ERROR,
                AgentSoftware::Gemini => ah_agents::GeminiSessionWriter::CANCELLED_CALL_ERROR,
                AgentSoftware::Qwen => ah_agents::QwenSessionWriter::ORPHANED_CALL_ERROR,
                other => {
                    anyhow::bail!("{other:?} closes a dangling call in no form this matrix knows")
                }
            })
        }
    })
}

/// The first logged request that carries the recorded history (every
/// required history marker): the resumed request the dangling call is
/// judged on. OpenCode may send a title request before it.
fn history_request_payload(log_path: &Path) -> Result<serde_json::Value> {
    let log = std::fs::read_to_string(log_path)
        .with_context(|| format!("read {}", log_path.display()))?;
    serde_json::Deserializer::from_str(&log)
        .into_iter::<serde_json::Value>()
        .flatten()
        .filter(|value| value.get("type").and_then(serde_json::Value::as_str) == Some("request"))
        .filter_map(|value| {
            value
                .get("request")
                .or_else(|| value.get("payload"))
                .or_else(|| value.get("body"))
                .cloned()
        })
        .find(|payload| {
            let text = payload.to_string();
            REQUIRED_HISTORY_MARKERS.iter().all(|marker| text.contains(marker))
        })
        .context("no logged request carries the recorded history")
}

/// Every JSON object in `value`, depth first.
fn json_objects(value: &serde_json::Value) -> Vec<&serde_json::Map<String, serde_json::Value>> {
    let mut found = Vec::new();
    let mut stack = vec![value];
    while let Some(value) = stack.pop() {
        match value {
            serde_json::Value::Object(map) => {
                found.push(map);
                stack.extend(map.values());
            }
            serde_json::Value::Array(items) => stack.extend(items),
            _ => {}
        }
    }
    found
}

/// The keys under which the request formats the cells speak name a tool
/// call, on the call and on the result that answers it: Anthropic
/// (`id`/`tool_use_id`), OpenAI chat (`id`/`tool_call_id`), OpenAI Responses
/// (`call_id`), Gemini (`id` on `functionCall`/`functionResponse`).
const TOOL_CALL_ID_KEYS: &[&str] = &["id", "call_id", "tool_call_id", "tool_use_id", "toolCallId"];

/// Check the dangling call's outcome in the request that carries the
/// recorded history, and describe it. `Absent`: the marker is nowhere in
/// the request. `ClosedWith(text)`: the call is in the request, and an item
/// that names the same call (by its id, or for a format without ids by the
/// call's name) and does not repeat its arguments carries `text`, so the
/// call is answered by the agent's interrupted result and by no successful
/// one.
fn verify_dangling_call_outcome(
    request: &serde_json::Value,
    expected: DanglingOutcome,
) -> Result<String> {
    let carries = |map: &serde_json::Map<String, serde_json::Value>, text: &str| {
        serde_json::Value::Object(map.clone()).to_string().contains(text)
    };
    let objects = json_objects(request);
    let calls: Vec<_> = objects.iter().filter(|map| carries(map, DANGLING_CALL_MARKER)).collect();
    match expected {
        DanglingOutcome::Absent => {
            anyhow::ensure!(
                !request.to_string().contains(DANGLING_CALL_MARKER),
                "the agent drops a dangling call, but the resumed request carries it"
            );
            Ok("dangling call absent from the resumed request".to_string())
        }
        DanglingOutcome::ClosedWith(text) => {
            anyhow::ensure!(
                !calls.is_empty(),
                "the dangling call is closed for this agent, but the resumed request does not \
                 carry it"
            );
            let ids: Vec<&str> = calls
                .iter()
                .flat_map(|map| TOOL_CALL_ID_KEYS.iter().filter_map(|key| map.get(*key)))
                .filter_map(serde_json::Value::as_str)
                .collect();
            let names: Vec<&str> = calls
                .iter()
                .filter_map(|map| map.get("name").and_then(serde_json::Value::as_str))
                .collect();
            let answers: Vec<_> = objects
                .iter()
                .filter(|map| !carries(map, DANGLING_CALL_MARKER))
                .filter(|map| {
                    TOOL_CALL_ID_KEYS.iter().any(|key| {
                        map.get(*key)
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|id| ids.contains(&id))
                    })
                })
                .collect();
            let answers = if answers.is_empty() && ids.is_empty() {
                objects
                    .iter()
                    .filter(|map| !carries(map, DANGLING_CALL_MARKER))
                    .filter(|map| {
                        map.get("name")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|name| names.contains(&name))
                            && carries(map, text)
                    })
                    .collect()
            } else {
                answers
            };
            anyhow::ensure!(
                !answers.is_empty(),
                "the resumed request carries the dangling call (ids {ids:?}, names {names:?}) \
                 but no result that answers it"
            );
            anyhow::ensure!(
                answers.iter().all(|map| carries(map, text)),
                "the dangling call is answered by {answers:?}, not by the agent's interrupted \
                 result {text:?}"
            );
            Ok(format!(
                "dangling call closed in the resumed request with {text:?} (ids {ids:?})"
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// The production path every arm resumes through
// ---------------------------------------------------------------------------
//
// History is materialised by the production `ah session resume-ahr --no-launch`
// (the AHR reader of `ah session export`, then the target agent's production
// `AgentSessionWriter` from the writer registry, under its versioned
// `AhrImportCapability`), never by a converter of this test. The resume command
// line is rendered from the recovery capability registry's recipe
// (`acp_client_runs_scenario::resume_cells`), never spelled here.

/// The key of the mocked LLM endpoint; the only credential a resume holds.
const MOCK_LLM_KEY: &str = "test-ahr-resume-key";

/// The first turn of every resumed agent.
const RESUME_PROMPT: &str = "Continue from where you left off";

/// What `ah session resume-ahr --no-launch` wrote.
#[derive(Debug, Clone)]
struct ProductionImport {
    /// The agent-native id the session was written under.
    native_session_id: String,
    /// Where the session was written.
    path: PathBuf,
    /// The import mode (`native` or `structured_context`).
    mode: String,
    /// The recovery capability registry revision the import ran under.
    registry_revision: String,
    /// `sha256:<hex>` of the written session.
    artifact_digest: String,
}

/// What a resume arm did, for the native resume history matrix.
#[derive(Debug, Clone)]
struct ResumedSession {
    /// The import the agent resumed.
    import: ProductionImport,
    /// The argv the agent was launched with (after the program).
    argv: Vec<String>,
    /// The first resumed request that carries the recorded history
    /// ([`history_request_payload`]), on which the cell judges the dangling
    /// call of the interrupted turn.
    history_request: serde_json::Value,
}

/// One import into `agent` (an `ah session resume-ahr --agent` value).
struct ImportRequest<'a> {
    ahr: &'a Path,
    agent: &'a str,
    /// The isolated home (`HOME`, `USERPROFILE`).
    home: &'a Path,
    /// Further environment of the import: the agent's store root.
    env: Vec<(&'static str, PathBuf)>,
    /// The working directory the session is resumed in.
    cwd: &'a Path,
    /// A session id of the format the agent's store needs.
    session_id: Option<String>,
    /// Where a structured-context session file goes (the agent's store).
    output: Option<PathBuf>,
    /// The version a native writer stamps.
    target_version: Option<String>,
}

/// Import `request.ahr` through the production `ah session resume-ahr
/// --no-launch` in an isolated environment, and check what it reports
/// against what it wrote: the written file exists where it says, its digest
/// matches, and it holds every required history marker.
async fn import_ahr_through_production(request: ImportRequest<'_>) -> Result<ProductionImport> {
    let ah = resolve_ah_binary().context("resolve the ah binary for `ah session resume-ahr`")?;
    let log_path = resume_test_log_path(&format!("resume-ahr-{}", request.agent));
    let mut command = tokio::process::Command::new(&ah);
    command
        .arg("--json")
        .arg("session")
        .arg("resume-ahr")
        .arg(request.ahr)
        .arg("--agent")
        .arg(request.agent)
        .arg("--no-launch")
        .arg("--cwd")
        .arg(request.cwd);
    if let Some(id) = &request.session_id {
        command.arg("--session-id").arg(id);
    }
    if let Some(output) = &request.output {
        command.arg("--output").arg(output);
    }
    if let Some(version) = &request.target_version {
        command.arg("--target-version").arg(version);
    }
    command
        .env("HOME", request.home)
        .env("USERPROFILE", request.home)
        .env("XDG_CONFIG_HOME", request.home.join(".config"))
        .env("XDG_DATA_HOME", request.home.join(".local/share"))
        .envs(request.env.iter().map(|(name, value)| (*name, value)))
        .current_dir(request.cwd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output = command.output().await.with_context(|| format!("run {}", ah.display()))?;
    std::fs::write(
        &log_path,
        format!(
            "agent={}\nahr={}\nstatus={}\nstdout:\n{}\nstderr:\n{}\n",
            request.agent,
            request.ahr.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
    .with_context(|| format!("write {}", log_path.display()))?;
    anyhow::ensure!(
        output.status.success(),
        "`ah session resume-ahr --agent {}` failed ({}); {}",
        request.agent,
        output.status,
        resume_test_log_hint(&log_path)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "parse the resume-ahr result; {}",
            resume_test_log_hint(&log_path)
        )
    })?;
    let text = |pointer: &str| -> Result<String> {
        result
            .pointer(pointer)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .with_context(|| {
                format!(
                    "resume-ahr result has no {pointer}; {}",
                    resume_test_log_hint(&log_path)
                )
            })
    };
    let import = ProductionImport {
        native_session_id: text("/native_session_id")?,
        path: PathBuf::from(text("/path")?),
        mode: text("/mode")?,
        registry_revision: text("/capability/registry_revision")?,
        artifact_digest: text("/artifact_digest")?,
    };
    if let Some(output) = &request.output {
        anyhow::ensure!(
            &import.path == output,
            "resume-ahr wrote {} instead of the store path {}",
            import.path.display(),
            output.display()
        );
    }
    let bytes = std::fs::read(&import.path)
        .with_context(|| format!("read the imported session {}", import.path.display()))?;
    anyhow::ensure!(
        import.artifact_digest == format!("sha256:{}", hex_sha256(&bytes)),
        "the reported digest {} is not the digest of {}",
        import.artifact_digest,
        import.path.display()
    );
    let missing = REQUIRED_HISTORY_MARKERS
        .iter()
        .copied()
        .filter(|marker| !bytes.windows(marker.len()).any(|window| window == marker.as_bytes()))
        .collect::<Vec<_>>();
    anyhow::ensure!(
        missing.is_empty(),
        "the production {} import {} lacks the history markers {missing:?}",
        request.agent,
        import.path.display()
    );
    tracing::info!(?import, "imported the AHR through the production writer");
    Ok(import)
}

/// Assert that `argv` resumes exactly `native_id` through the registry's
/// recipe of `software`: the words the registry renders to select that
/// conversation appear in it, contiguous and in order, and the id appears
/// nowhere else.
fn assert_resumes_exact_id(
    software: AgentSoftware,
    argv: &[std::ffi::OsString],
    native_id: &str,
) -> Result<Vec<String>> {
    let selection =
        acp_client_runs_scenario::resume_cells::launcher_selection_args(software, native_id)
            .map_err(|error| anyhow::anyhow!("render {software:?}'s registry recipe: {error}"))?;
    let words: Vec<String> = argv.iter().map(|word| word.to_string_lossy().into_owned()).collect();
    anyhow::ensure!(
        !selection.is_empty()
            && words.windows(selection.len()).any(|window| window == selection.as_slice()),
        "{software:?} argv {words:?} does not carry the registry's selection {selection:?}"
    );
    anyhow::ensure!(
        words.iter().filter(|word| word.contains(native_id)).count() == 1,
        "{software:?} argv {words:?} names {native_id} more than once"
    );
    Ok(words)
}

/// The registry's resume launch of `software` for `native_id` in `cwd`
/// ([`acp_client_runs_scenario::resume_cells::render_resume_launch`]) with the
/// mocked endpoint's key as its only credential.
fn registry_resume_launch(
    software: AgentSoftware,
    native_id: &str,
    cwd: &Path,
    settings: &acp_client_runs_scenario::resume_cells::ResumeSettings,
) -> Result<ah_recovery_capability::StructuredLaunch> {
    acp_client_runs_scenario::resume_cells::render_resume_launch(
        software,
        native_id,
        cwd,
        settings,
        &acp_client_runs_scenario::resume_cells::MockLlmCredential::new(software, MOCK_LLM_KEY),
    )
    .map_err(|error| anyhow::anyhow!("render {software:?}'s registry resume recipe: {error}"))
}

/// Append a rendered launch's argv and environment to `cmd`. Its working
/// directory is set by the caller through
/// `ah_core::child_working_dir::set_tokio_child_working_dir` (cwd and `$PWD`).
fn apply_rendered_launch(
    cmd: &mut tokio::process::Command,
    launch: &ah_recovery_capability::StructuredLaunch,
) {
    cmd.args(&launch.argv);
    for (name, value) in &launch.env {
        match value {
            ah_recovery_capability::RenderedEnvValue::Plain(value) => cmd.env(name, value),
            ah_recovery_capability::RenderedEnvValue::Secret(secret) => {
                cmd.env(name, secret.expose())
            }
        };
    }
}

/// The argv `cmd` was configured with, after its program.
fn command_argv(cmd: &tokio::process::Command) -> Vec<std::ffi::OsString> {
    cmd.as_std().get_args().map(std::ffi::OsStr::to_os_string).collect()
}

// ---------------------------------------------------------------------------
// Agent Session Supervision M2 — the native resume history matrix
// ---------------------------------------------------------------------------

/// One cell of `test_session_supervision_native_resume_history_matrix`
/// (`specs/Agent-Session-Supervision.md` §6, §7.3, §14; ASS-14.5).
///
/// The cell is the registry's native resume target `software`
/// (`ah_recovery_capability::Registry::seeded_resume_software`, generated by
/// `build.rs`). It probes the binary the dev shell puts on `PATH` with the
/// entry's declared probe (`ah_agents::recovery_probe`), and the registry
/// selects the entry from that probe exactly as admission does. Then it
/// records a session, imports it through the production `ah session
/// resume-ahr`, resumes the exact native id the import reported with the
/// registry's recipe, and requires the first mocked-LLM request to carry the
/// recorded history.
///
/// A gap cannot pass. An entry without a probe or a tested range, a probe
/// that fails, a version outside the tested range, an agent this matrix has
/// no production-path arm for, and a resume that does not deliver the
/// history all fail the cell, with the reason in its log. So does an entry
/// that is not `Supported` by this test (SS-7): its real resume still runs,
/// and its log records what the resume showed, which is the evidence the
/// entry is promoted on.
async fn run_native_resume_history_cell(software: AgentSoftware) -> Result<()> {
    init();
    let log_path = resume_test_log_path(&format!("native-resume-history-{}", software.cli_arg()));
    let mut report = String::new();
    // Boxed: the arm futures are large, and nesting them on the test
    // thread's stack overflows it.
    let outcome = Box::pin(native_resume_history_cell(software, &mut report)).await;
    let verdict = match &outcome {
        Ok(()) => "PASS".to_string(),
        Err(error) => format!("FAIL {error:#}"),
    };
    let _ = writeln!(report, "result={verdict}");
    std::fs::write(&log_path, &report).with_context(|| format!("write {}", log_path.display()))?;
    outcome.with_context(|| {
        format!(
            "native resume history cell {software:?}; {}",
            resume_test_log_hint(&log_path)
        )
    })
}

/// A reported gap: the cell fails with its reason.
fn native_resume_gap(
    report: &mut String,
    software: AgentSoftware,
    kind: &str,
    detail: &str,
) -> Result<()> {
    Err(native_resume_gap_error(report, software, kind, detail))
}

/// The error of a reported gap, recorded in the cell's report.
fn native_resume_gap_error(
    report: &mut String,
    software: AgentSoftware,
    kind: &str,
    detail: &str,
) -> anyhow::Error {
    let _ = writeln!(report, "gap={kind}\ngap_detail={detail}");
    tracing::warn!(?software, kind, detail, "native resume history matrix gap");
    anyhow::anyhow!("GAP {software:?} {kind}: {detail}")
}

/// The dev shell's binary of `software`, probed with its NativeCli entry's
/// declared probe, and the entry the registry selects from that probe exactly
/// as admission does: the step every cell of the native resume history
/// matrix starts with. A pair without a probe plan, a failed probe and a
/// version no tested range holds are reported gaps (`Err`).
async fn select_dev_shell_entry(
    software: AgentSoftware,
    report: &mut String,
) -> Result<(ah_recovery_capability::Selection<'static>, PathBuf)> {
    use ah_recovery_capability::Backend;

    let registry = ah_recovery_capability::registry();
    for entry in registry.entries_of(software, Backend::NativeCli) {
        let _ = writeln!(
            report,
            "cell={software:?}\nentry={}\ntested_versions={:?}\ndisposition={:?}\ndangling_tool_calls={:?}",
            entry.revision_id(),
            entry.key.versions,
            entry.disposition,
            entry.dangling_tool_calls.behavior,
        );
    }
    let spec = match registry.probe_plan(software, Backend::NativeCli) {
        Ok(spec) => spec.clone(),
        Err(refusal) => {
            return Err(native_resume_gap_error(
                report,
                software,
                &refusal_kind(&refusal),
                &refusal.to_string(),
            ));
        }
    };
    // The dev shell's binary: no user-preferred directory under HOME and no
    // per-agent override, only PATH, for both the probe and the launch.
    let resolution = ah_agents::binary_resolver::launch_resolution(software)
        .with_context(|| format!("{software:?} has no local launch resolution"))?;
    let environment = ah_agents::recovery_probe::LaunchEnvironment {
        set: Vec::new(),
        removed: vec!["HOME".to_string(), resolution.override_env_var.to_string()],
    };
    let probe =
        ah_agents::recovery_probe::probe(software, Backend::NativeCli, &spec, &environment, None)
            .await;
    let _ = writeln!(report, "probe={probe:?}");
    let selection = match registry.select_software(software, Backend::NativeCli, &probe) {
        Ok(selection) => selection,
        Err(refusal) => {
            return Err(native_resume_gap_error(
                report,
                software,
                &refusal_kind(&refusal),
                &refusal.to_string(),
            ));
        }
    };
    let executable = ah_agents::binary_resolver::resolve_launch_executable(
        &resolution,
        None,
        None,
        std::env::var_os("PATH"),
    )
    .with_context(|| format!("resolve the probed {software:?} executable"))?;
    let _ = writeln!(
        report,
        "selected={} version={} executable={} digest={}",
        selection.revision_id,
        selection.version,
        executable.display(),
        selection.executable_digest
    );
    Ok((selection, executable))
}

/// The wire tag of a registry refusal (`version_outside_range`).
fn refusal_kind(refusal: &ah_recovery_capability::Refusal) -> String {
    serde_json::to_value(refusal)
        .ok()
        .and_then(|value| value.get("refusal").and_then(|tag| tag.as_str().map(str::to_string)))
        .unwrap_or_else(|| "refusal".to_string())
}

/// SS-7: only an entry that is `Supported` and names this matrix as its
/// evidence test promises supervision; every other entry's cell is reported
/// as not supported and cannot pass, whatever its resume showed. The entry
/// is the one the probe selected, and the evidence it is promoted on is the
/// cell's resume, recorded in its log.
fn require_supported_by_matrix(
    report: &mut String,
    software: AgentSoftware,
    selection: &ah_recovery_capability::Selection<'_>,
    shown: &str,
) -> Result<()> {
    match &selection.capability.disposition {
        ah_recovery_capability::TestDisposition::Supported { evidence_test }
            if evidence_test == NATIVE_RESUME_HISTORY_MATRIX =>
        {
            Ok(())
        }
        disposition => native_resume_gap(
            report,
            software,
            "not_supported",
            &format!(
                "{shown}, but the entry's disposition is {disposition:?}, not Supported by \
                 {NATIVE_RESUME_HISTORY_MATRIX}"
            ),
        ),
    }
}

async fn native_resume_history_cell(software: AgentSoftware, report: &mut String) -> Result<()> {
    let (selection, executable) = select_dev_shell_entry(software, report).await?;
    let launch = acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch::native(executable);
    let version = Some(selection.version.to_string());
    let resumed = match software {
        AgentSoftware::Claude => {
            Box::pin(run_resume_from_ahr_claude_code_impl(launch, version, None)).await?
        }
        AgentSoftware::Codex => {
            Box::pin(run_resume_from_ahr_codex_impl(launch, version, None)).await?
        }
        AgentSoftware::Goose => {
            Box::pin(run_resume_from_ahr_goose_impl(launch, version, None)).await?
        }
        AgentSoftware::Gemini => {
            Box::pin(run_resume_from_ahr_gemini_impl(launch, version, None)).await?
        }
        AgentSoftware::Qwen => {
            Box::pin(run_resume_from_ahr_qwen_impl(launch, version, None)).await?
        }
        AgentSoftware::Opencode => {
            Box::pin(run_resume_from_ahr_opencode_impl(launch, version, None)).await?
        }
        AgentSoftware::Grok => {
            Box::pin(run_resume_from_ahr_grok_impl(launch, version, None)).await?
        }
        other => {
            return native_resume_gap(
                report,
                other,
                "no_production_path_arm",
                "this matrix has no arm that imports the AHR through `ah session resume-ahr` \
                 for this agent",
            );
        }
    };
    let _ = writeln!(
        report,
        "import={:?}\nargv={:?}",
        resumed.import, resumed.argv
    );
    anyhow::ensure!(
        resumed.import.registry_revision == selection.revision_id,
        "the import ran under {} but the probe selected {}",
        resumed.import.registry_revision,
        selection.revision_id
    );
    assert_resumes_exact_id(
        software,
        &resumed.argv.iter().map(std::ffi::OsString::from).collect::<Vec<_>>(),
        &resumed.import.native_session_id,
    )?;
    let _ = writeln!(report, "resume=delivered the recorded history");
    // The interrupted turn: the dangling call reaches the agent as its
    // registry entry declares.
    let expected = expected_dangling_outcome(software, &selection)?;
    let _ = writeln!(report, "dangling_expected={expected:?}");
    match verify_dangling_call_outcome(&resumed.history_request, expected) {
        Ok(outcome) => {
            let _ = writeln!(report, "dangling={outcome}");
        }
        Err(error) => {
            return native_resume_gap(
                report,
                software,
                "dangling_call_mishandled",
                &format!("{error:#}"),
            );
        }
    }
    require_supported_by_matrix(
        report,
        software,
        &selection,
        "the real resume delivered the recorded history",
    )
}

// ---------------------------------------------------------------------------
// The native-id cells: an agent's own session, resumed by its recorded id
// ---------------------------------------------------------------------------

/// One native-id cell of `test_session_supervision_native_resume_history_matrix`
/// (`acp_client_runs_scenario::resume_cells::CellKind::NativeId`): an agent
/// Agent Harbor writes no session for (no AHR import), whose CLI resumes its
/// own session by the native id it recorded
/// (`ah_recovery_capability::Registry::native_id_resume_software`; Copilot
/// and Cursor are native-id resume only, `specs/Agent-Session-Supervision.md`
/// SS-9).
///
/// The cell probes the dev shell's binary and selects its entry as
/// admission does, has the real agent create two sessions against the mocked
/// LLM (the recorded one, then a newer decoy), discovers the recorded one's
/// id in the agent's own store, resumes exactly that id with the registry's
/// recipe, and requires the first resumed request to carry the recorded
/// session's marker and not the decoy's. It proves native-id resume of a
/// session the agent created, not AHR history. An agent this matrix has no
/// native-id arm for, and an entry not `Supported` by this test, fail the
/// cell as reported gaps.
///
/// A native-id cell has no interrupted-turn case: Agent Harbor writes
/// nothing for the agent, so there is no dangling call an import could
/// preserve or lose. A dangling call in a session the agent created is
/// handled by the agent's own resume, which this cell does not change.
async fn run_native_id_resume_cell(software: AgentSoftware) -> Result<()> {
    init();
    let log_path = resume_test_log_path(&format!("native-id-resume-{}", software.cli_arg()));
    let mut report = String::from("cell_kind=native_id\n");
    let outcome = Box::pin(native_id_resume_cell(software, &mut report)).await;
    let verdict = match &outcome {
        Ok(()) => "PASS".to_string(),
        Err(error) => format!("FAIL {error:#}"),
    };
    let _ = writeln!(report, "result={verdict}");
    std::fs::write(&log_path, &report).with_context(|| format!("write {}", log_path.display()))?;
    outcome.with_context(|| {
        format!(
            "native-id resume cell {software:?}; {}",
            resume_test_log_hint(&log_path)
        )
    })
}

async fn native_id_resume_cell(software: AgentSoftware, report: &mut String) -> Result<()> {
    let (selection, executable) = select_dev_shell_entry(software, report).await?;
    let resumed = match software {
        AgentSoftware::Copilot => Box::pin(copilot_native_id_resume(&executable, report)).await?,
        AgentSoftware::Muse => Box::pin(muse_native_id_resume(&executable, report)).await?,
        AgentSoftware::AntiGravity => Box::pin(agy_native_id_resume(&executable, report)).await?,
        // The mocked Cursor endpoint (`llm-api-proxy`'s `cursor_proto`)
        // serves the conversation state Cursor's protocol carries (M2 P7).
        AgentSoftware::CursorCli => {
            let budget = remaining_resume_phase_budget(Instant::now(), "Cursor")?;
            let resumed = Box::pin(
                acp_client_runs_scenario::cursor_native_id::cursor_native_id_resume(
                    &executable,
                    report,
                    budget,
                ),
            )
            .await?;
            NativeIdResume {
                native_id: resumed.native_id,
                argv: resumed.argv,
            }
        }
        other => {
            return native_resume_gap(
                report,
                other,
                "no_native_id_arm",
                "this matrix has no arm that creates a session with this agent against the \
                 mocked LLM and resumes it by its recorded id",
            );
        }
    };
    let _ = writeln!(
        report,
        "native_id={}\nargv={:?}",
        resumed.native_id, resumed.argv
    );
    assert_resumes_exact_id(
        software,
        &resumed.argv.iter().map(std::ffi::OsString::from).collect::<Vec<_>>(),
        &resumed.native_id,
    )?;
    let _ = writeln!(
        report,
        "resume=the first resumed request carried the recorded session's turn, not the decoy's"
    );
    require_supported_by_matrix(
        report,
        software,
        &selection,
        "the real resume of the recorded id carried the prior turn",
    )
}

/// What a native-id arm resumed.
struct NativeIdResume {
    /// The id the agent recorded for the session it created.
    native_id: String,
    /// The resume argv (after the program).
    argv: Vec<String>,
}

/// Every request payload the mocked LLM logged at `log_path`, serialized.
fn logged_request_payloads(log_path: &Path) -> Vec<String> {
    let Ok(content) = std::fs::read_to_string(log_path) else {
        return Vec::new();
    };
    serde_json::Deserializer::from_str(&content)
        .into_iter::<serde_json::Value>()
        .flatten()
        .filter(|value| value.get("type").and_then(serde_json::Value::as_str) == Some("request"))
        .filter_map(|value| {
            value
                .get("request")
                .or_else(|| value.get("payload"))
                .or_else(|| value.get("body"))
                .and_then(|payload| serde_json::to_string(payload).ok())
        })
        .collect()
}

/// The entries of `dir` (names), empty when it does not exist.
fn dir_entries(dir: &Path) -> std::collections::BTreeSet<String> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// The marker the recorded Copilot session's first turn carries.
const COPILOT_RECORDED_MARKER: &str = "NATIVE-ID-RECORDED-7f3c2a";
/// The marker of the decoy session created after it.
const COPILOT_DECOY_MARKER: &str = "NATIVE-ID-DECOY-91be04";
/// The model the mocked endpoint serves Copilot (its BYOK provider).
const COPILOT_MOCK_MODEL: &str = "gpt-4o";

/// Copilot CLI's environment against the mocked LLM: its isolated home
/// (Copilot keeps sessions under `$HOME/.copilot/session-state/<id>/`, the
/// registry's native store), BYOK on the OpenAI chat wire at `base_url`, no
/// GitHub token, no update check.
fn copilot_mock_env(cmd: &mut tokio::process::Command, home: &Path, base_url: &str) {
    cmd.env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("COPILOT_HOME")
        .env_remove("GITHUB_TOKEN")
        .env("COPILOT_PROVIDER_BASE_URL", base_url)
        .env("COPILOT_PROVIDER_TYPE", "openai")
        .env("COPILOT_PROVIDER_API_KEY", MOCK_LLM_KEY)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
}

/// Run one Copilot launch to its exit within `budget`, failing on a non-zero
/// exit with its output.
async fn run_copilot_to_exit(
    mut cmd: tokio::process::Command,
    what: &str,
    budget: Duration,
    report: &mut String,
) -> Result<()> {
    let output = tokio::time::timeout(budget, cmd.output())
        .await
        .with_context(|| format!("copilot ({what}) did not exit within {budget:?}"))?
        .with_context(|| format!("spawn copilot ({what})"))?;
    let _ = writeln!(
        report,
        "copilot_{what}_status={}\ncopilot_{what}_stdout={}\ncopilot_{what}_stderr={}",
        output.status,
        bounded_output_excerpt(&String::from_utf8_lossy(&output.stdout)),
        bounded_output_excerpt(&String::from_utf8_lossy(&output.stderr)),
    );
    anyhow::ensure!(
        output.status.success(),
        "copilot ({what}) exited {}",
        output.status
    );
    Ok(())
}

/// The Copilot native-id arm. Copilot creates the recorded session, then a
/// newer decoy, each a one-turn `-p` run against the mocked LLM; the id of
/// the recorded one is read from Copilot's own store
/// (`$HOME/.copilot/session-state/`, the registry's identity discovery), and
/// it is resumed with the registry's recipe plus Copilot's one-turn `-p` and
/// the mocked endpoint. Copilot's chat-completions requests are stateless,
/// so the first resumed request carries the resumed session's prior turn.
async fn copilot_native_id_resume(
    executable: &Path,
    report: &mut String,
) -> Result<NativeIdResume> {
    let started = Instant::now();
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    let project = dir.path().join("project");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&project)?;
    init_git_repo(&project)?;
    let project = dunce::canonicalize(&project).unwrap_or(project);
    let scenario = resume_scenarios_dir().join("copilot_native_id_resume.yaml");
    anyhow::ensure!(
        scenario.exists(),
        "scenario {} is missing",
        scenario.display()
    );
    let store = home.join(".copilot").join("session-state");

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));
    let outcome = async {
        // One mocked endpoint per launch, each with its own request log, so
        // the resumed launch's first request is unambiguous.
        let mut ids = Vec::new();
        for (marker, phase) in [
            (COPILOT_RECORDED_MARKER, "recorded"),
            (COPILOT_DECOY_MARKER, "decoy"),
        ] {
            let log = dir.path().join(format!("requests-{phase}.jsonl"));
            let proxy = orchestrator
                .spawn_proxy_for_agent_with_options(
                    &scenario,
                    0,
                    AgentType::Copilot,
                    None,
                    Some(&log),
                )
                .await?;
            let base_url = format!("http://127.0.0.1:{}/v1", proxy.port());
            let before = dir_entries(&store);
            let mut cmd = tokio::process::Command::new(executable);
            cmd.arg("--no-auto-update")
                .arg("--model")
                .arg(COPILOT_MOCK_MODEL)
                .arg("--allow-all-tools")
                .arg("-p")
                .arg(format!("{marker}: reply with one short sentence."));
            copilot_mock_env(&mut cmd, &home, &base_url);
            ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &project);
            let budget =
                remaining_resume_phase_budget(started, "Copilot")?.min(Duration::from_secs(120));
            let ran = run_copilot_to_exit(cmd, phase, budget, report).await;
            let _ = proxy.kill().await;
            ran?;
            anyhow::ensure!(
                logged_request_payloads(&log).iter().any(|request| request.contains(marker)),
                "the {phase} session's turn never reached the mocked LLM"
            );
            let created: Vec<String> = dir_entries(&store).difference(&before).cloned().collect();
            anyhow::ensure!(
                created.len() == 1,
                "the {phase} launch created {created:?} in {}, not exactly one session",
                store.display()
            );
            ids.push(created[0].clone());
        }
        let recorded_id = ids[0].clone();
        let _ = writeln!(report, "recorded_id={recorded_id}\ndecoy_id={}", ids[1]);

        let log = dir.path().join("requests-resume.jsonl");
        let proxy = orchestrator
            .spawn_proxy_for_agent_with_options(&scenario, 0, AgentType::Copilot, None, Some(&log))
            .await?;
        let base_url = format!("http://127.0.0.1:{}/v1", proxy.port());
        // The registry's recipe (model, approval bypass, the recorded id, the
        // credential reference), then Copilot's one-turn `-p` and the mocked
        // endpoint.
        let rendered = registry_resume_launch(
            AgentSoftware::Copilot,
            &recorded_id,
            &project,
            &acp_client_runs_scenario::resume_cells::ResumeSettings {
                model: Some(COPILOT_MOCK_MODEL.to_string()),
                approval: Some(ah_recovery_capability::PolicySetting::Bypass),
                ..Default::default()
            },
        )?;
        let mut cmd = tokio::process::Command::new(executable);
        cmd.arg("--no-auto-update");
        apply_rendered_launch(&mut cmd, &rendered);
        cmd.arg("-p").arg(RESUME_PROMPT);
        copilot_mock_env(&mut cmd, &home, &base_url);
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &project);
        let argv =
            assert_resumes_exact_id(AgentSoftware::Copilot, &command_argv(&cmd), &recorded_id)?;
        let budget =
            remaining_resume_phase_budget(started, "Copilot")?.min(Duration::from_secs(120));
        let ran = run_copilot_to_exit(cmd, "resumed", budget, report).await;
        let _ = proxy.kill().await;
        ran?;
        let requests = logged_request_payloads(&log);
        // The first request of the resumed turn: the first that carries its
        // prompt.
        let first =
            requests
                .iter()
                .find(|request| request.contains(RESUME_PROMPT))
                .with_context(|| {
                    format!(
                        "no resumed request reached the mocked LLM ({} logged)",
                        requests.len()
                    )
                })?;
        let _ = writeln!(report, "resumed_requests={}", requests.len());
        anyhow::ensure!(
            first.contains(COPILOT_RECORDED_MARKER),
            "the first resumed request does not carry the recorded session's turn"
        );
        anyhow::ensure!(
            !first.contains(COPILOT_DECOY_MARKER),
            "the first resumed request carries the decoy session's turn"
        );
        anyhow::ensure!(
            first.contains("\"role\":\"assistant\"") && first.contains("\"role\":\"user\""),
            "the first resumed request has no prior conversation"
        );
        Ok(NativeIdResume {
            native_id: recorded_id,
            argv,
        })
    }
    .await;
    orchestrator.cleanup().await?;
    outcome
}

/// A scenario of one turn: the mocked LLM answers the user input `prompt`
/// (the scenario mock pairs an answer with the turn whose prompt it names)
/// with each of `answers` in turn. Written into `dir` for one launch.
fn write_one_turn_scenario(
    dir: &Path,
    name: &str,
    prompt: &str,
    answers: &[&str],
) -> Result<PathBuf> {
    anyhow::ensure!(
        !prompt.contains('\'') && answers.iter().all(|answer| !answer.contains('\'')),
        "the scenario text is written single-quoted"
    );
    let mut yaml = format!(
        "name: {name}\ndescription: 'native-id resume, one turn'\ntimeline:\n  - userInputs:\n      \
         - relativeTime: 0\n        input: '{prompt}'\n"
    );
    for answer in answers {
        let _ = write!(
            yaml,
            "  - llmResponse:\n      - assistant:\n          - relativeTime: 10\n            \
             content: '{answer}'\n"
        );
    }
    yaml.push_str("  - complete: true\n");
    let path = dir.join(format!("{name}.yaml"));
    std::fs::write(&path, yaml).with_context(|| format!("write {}", path.display()))?;
    Ok(path)
}

/// The mocked LLM (`llm-api-proxy test-server`) for an agent the
/// orchestrator has no `AgentType` for, named by its `--agent-type`: the
/// same binary, scenario and request log as
/// `TestOrchestrator::spawn_proxy_for_agent_with_options`.
async fn spawn_typed_test_server(
    agent_type: &str,
    scenario: &Path,
    request_log: &Path,
    work_dir: &Path,
) -> Result<acp_client_runs_scenario::proxy_handle::ProxyHandle> {
    let binary = match std::env::var_os("LLM_API_PROXY_BIN") {
        Some(binary) => PathBuf::from(binary),
        None => {
            acp_client_runs_scenario::workspace_binaries::resolve_or_build_binary("llm-api-proxy")?
        }
    };
    let mut cmd = tokio::process::Command::new(binary);
    cmd.arg("test-server")
        .arg("--port")
        .arg("0")
        .arg("--host")
        .arg("127.0.0.1")
        .arg("--scenario-file")
        .arg(scenario)
        .arg("--agent-type")
        .arg(agent_type)
        .arg("--request-log")
        .arg(request_log)
        .arg("--log-body")
        .arg("--log-headers")
        .env(
            "LLM_API_PROXY_AGENT_REQUESTS_DIR",
            work_dir.join(format!("agent-requests-{}", Uuid::new_v4())),
        );
    let proxy =
        acp_client_runs_scenario::proxy_handle::ProxyHandle::spawn(cmd, 0, scenario.to_path_buf())
            .await?;
    match tokio::time::timeout(Duration::from_secs(15), proxy.wait_ready()).await {
        Ok(Ok(())) => Ok(proxy),
        outcome => {
            let _ = proxy.kill().await;
            anyhow::bail!("the mocked LLM ({agent_type}) did not become ready: {outcome:?}")
        }
    }
}

/// The first logged request of `log_path` that carries the resumed turn's
/// prompt, waiting for it until `budget` passes or `child_exited` says the
/// agent is gone.
async fn wait_for_resumed_request(
    log_path: &Path,
    budget: Duration,
    mut child_exited: impl FnMut() -> bool,
) -> Option<String> {
    let deadline = Instant::now() + budget;
    loop {
        let found = logged_request_payloads(log_path)
            .into_iter()
            .find(|request| request.contains(RESUME_PROMPT));
        if found.is_some() {
            return found;
        }
        if child_exited() || Instant::now() >= deadline {
            return logged_request_payloads(log_path)
                .into_iter()
                .find(|request| request.contains(RESUME_PROMPT));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Require the first resumed request to carry the recorded session's turn
/// and not the decoy's.
fn require_recorded_not_decoy(
    first: &str,
    recorded_marker: &str,
    decoy_marker: &str,
) -> Result<()> {
    anyhow::ensure!(
        first.contains(recorded_marker),
        "the first resumed request does not carry the recorded session's turn"
    );
    anyhow::ensure!(
        !first.contains(decoy_marker),
        "the first resumed request carries the decoy session's turn"
    );
    Ok(())
}

// ---- Muse Code ------------------------------------------------------------

/// The marker the recorded Muse session's first turn carries.
const MUSE_RECORDED_MARKER: &str = "NATIVE-ID-MUSE-RECORDED-4e81";
/// The marker of the decoy session created after it.
const MUSE_DECOY_MARKER: &str = "NATIVE-ID-MUSE-DECOY-c27a";

/// Muse Code's environment in the cell's isolated home: its data and
/// configuration roots (`$XDG_DATA_HOME/muse/sessions/` is the registry's
/// native store), the file credential backend, no inherited credential.
fn muse_env(home: &Path) -> Vec<(String, std::ffi::OsString)> {
    vec![
        ("HOME".to_string(), home.as_os_str().to_owned()),
        ("USERPROFILE".to_string(), home.as_os_str().to_owned()),
        (
            "XDG_CONFIG_HOME".to_string(),
            home.join(".config").into_os_string(),
        ),
        (
            "XDG_DATA_HOME".to_string(),
            home.join(".local/share").into_os_string(),
        ),
        ("TBH_CREDENTIAL_BACKEND".to_string(), "file".into()),
    ]
}

/// The ids of the sessions in Muse's store
/// (`sessions/<YYYY>/<MM>/<DD>/<session-uuidv7>/`,
/// specs/3rd-Party-Agents/Muse.md "Where are chat sessions stored?").
fn muse_session_ids(store: &Path) -> std::collections::BTreeSet<String> {
    let mut ids = std::collections::BTreeSet::new();
    for year in dir_entries(store).into_iter().filter(|name| !name.starts_with('.')) {
        for month in dir_entries(&store.join(&year)) {
            for day in dir_entries(&store.join(&year).join(&month)) {
                ids.extend(dir_entries(&store.join(&year).join(&month).join(&day)));
            }
        }
    }
    ids
}

/// The Muse Code native-id arm. Muse creates the recorded session, then a
/// newer decoy, each one headless `muse exec` turn against the mocked LLM;
/// the recorded id is read from Muse's own store, and resumed with the
/// registry's recipe (`muse … resume <id>`, the TUI, which takes no prompt:
/// `PromptTransport::TerminalInput`) in a PTY, where the cell types the
/// resumed turn. The first request of that turn must carry the recorded
/// session's turn and not the decoy's.
async fn muse_native_id_resume(executable: &Path, report: &mut String) -> Result<NativeIdResume> {
    let started = Instant::now();
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    let project = dir.path().join("project");
    std::fs::create_dir_all(home.join(".config/muse"))?;
    std::fs::create_dir_all(&project)?;
    init_git_repo(&project)?;
    let project = dunce::canonicalize(&project).unwrap_or(project);
    // The one-time notice the TUI shows on its first start (Muse.md "How to
    // skip the initial onboarding screens").
    std::fs::write(
        home.join(".config/muse/settings.json"),
        r#"{"schema_version":1,"tui":{"foreign_context_notice_shown":true}}"#,
    )?;
    let store = home.join(".local/share/muse/sessions");

    let mut ids = Vec::new();
    for (marker, phase) in [
        (MUSE_RECORDED_MARKER, "recorded"),
        (MUSE_DECOY_MARKER, "decoy"),
    ] {
        let prompt = format!("{marker}: reply with one short sentence.");
        let scenario =
            write_one_turn_scenario(dir.path(), &format!("muse-{phase}"), &prompt, &["Noted."])?;
        let log = dir.path().join(format!("requests-{phase}.jsonl"));
        let proxy = spawn_typed_test_server("muse", &scenario, &log, dir.path()).await?;
        let base_url = format!("http://127.0.0.1:{}/v1", proxy.port());
        let before = muse_session_ids(&store);
        let mut cmd = tokio::process::Command::new(executable);
        cmd.arg("exec")
            .arg("--base-url")
            .arg(&base_url)
            .arg("--approval-mode")
            .arg("never")
            .arg("--disable-sandbox")
            .arg("--trust-workspace")
            .arg("--disable-reminders")
            .arg("--disable-web-tools")
            .arg("--no-foreign-personal-context")
            .arg(&prompt)
            .env_clear()
            .envs(muse_env(&home))
            .env("META_API_KEY", MOCK_LLM_KEY)
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if let Some(path) = std::env::var_os("PATH") {
            cmd.env("PATH", path);
        }
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &project);
        let budget = remaining_resume_phase_budget(started, "Muse")?.min(Duration::from_secs(90));
        let ran = tokio::time::timeout(budget, cmd.output()).await;
        let _ = proxy.kill().await;
        let output = ran
            .with_context(|| format!("muse exec ({phase}) did not exit within {budget:?}"))?
            .with_context(|| format!("spawn muse exec ({phase})"))?;
        let _ = writeln!(
            report,
            "muse_{phase}_status={}\nmuse_{phase}_stderr={}",
            output.status,
            bounded_output_excerpt(&String::from_utf8_lossy(&output.stderr))
        );
        anyhow::ensure!(
            output.status.success(),
            "muse exec ({phase}) exited {}",
            output.status
        );
        anyhow::ensure!(
            logged_request_payloads(&log).iter().any(|request| request.contains(marker)),
            "the {phase} session's turn never reached the mocked LLM"
        );
        let created: Vec<String> = muse_session_ids(&store).difference(&before).cloned().collect();
        anyhow::ensure!(
            created.len() == 1,
            "the {phase} run created {created:?} in {}, not exactly one session",
            store.display()
        );
        ids.push(created[0].clone());
    }
    let recorded_id = ids[0].clone();
    let _ = writeln!(report, "recorded_id={recorded_id}\ndecoy_id={}", ids[1]);

    // The resumed turn, typed into the resumed TUI.
    let scenario =
        write_one_turn_scenario(dir.path(), "muse-resume", RESUME_PROMPT, &["Continuing."])?;
    let log = dir.path().join("requests-resume.jsonl");
    let proxy = spawn_typed_test_server("muse", &scenario, &log, dir.path()).await?;
    let base_url = format!("http://127.0.0.1:{}/v1", proxy.port());
    let rendered = registry_resume_launch(
        AgentSoftware::Muse,
        &recorded_id,
        &project,
        &acp_client_runs_scenario::resume_cells::ResumeSettings {
            sandbox: Some(ah_recovery_capability::PolicySetting::Bypass),
            approval: Some(ah_recovery_capability::PolicySetting::Native {
                value: "never".to_string(),
            }),
            ..Default::default()
        },
    )?;
    // The mocked endpoint and the workspace trust, then the registry's
    // recipe (its sandbox and approval settings, `resume <id>`).
    let mut argv: Vec<std::ffi::OsString> = vec![
        "--base-url".into(),
        base_url.into(),
        "--trust-workspace".into(),
    ];
    argv.extend(rendered.argv.iter().cloned());
    let words = assert_resumes_exact_id(AgentSoftware::Muse, &argv, &recorded_id)?;
    let budget = remaining_resume_phase_budget(started, "Muse")?.min(Duration::from_secs(120));
    let mut env = muse_env(&home);
    for (name, value) in &rendered.env {
        env.push((
            name.clone(),
            match value {
                ah_recovery_capability::RenderedEnvValue::Plain(value) => value.clone().into(),
                ah_recovery_capability::RenderedEnvValue::Secret(secret) => secret.expose().into(),
            },
        ));
    }
    let resumed = run_tui_turn_in_pty(executable, &argv, &env, &project, &log, budget).await;
    let _ = proxy.kill().await;
    let (first, screen) = resumed?;
    let _ = writeln!(
        report,
        "muse_resumed_screen={}",
        bounded_output_excerpt(&screen)
    );
    let first = first.context("no resumed request reached the mocked LLM")?;
    require_recorded_not_decoy(&first, MUSE_RECORDED_MARKER, MUSE_DECOY_MARKER)?;
    Ok(NativeIdResume {
        native_id: recorded_id,
        argv: words,
    })
}

/// Run `program argv` in a pseudo-terminal (a TUI that takes its prompt from
/// the terminal), wait for its input line, type [`RESUME_PROMPT`] and Enter,
/// and wait for the first request of that turn in the mocked LLM's
/// `request_log`; then stop the program. Returns that request (if any) and
/// the screen output.
async fn run_tui_turn_in_pty(
    program: &Path,
    argv: &[std::ffi::OsString],
    env: &[(String, std::ffi::OsString)],
    cwd: &Path,
    request_log: &Path,
    budget: Duration,
) -> Result<(Option<String>, String)> {
    use portable_pty::{CommandBuilder, NativePtySystem, PtySize, PtySystem};
    use std::io::{Read as _, Write as _};

    let pty = NativePtySystem::default()
        .openpty(PtySize {
            rows: 40,
            cols: 120,
            pixel_width: 0,
            pixel_height: 0,
        })
        .context("open a pseudo-terminal")?;
    let mut builder = CommandBuilder::new(program);
    builder.args(argv);
    builder.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        builder.env("PATH", path);
    }
    builder.env("TERM", "xterm-256color");
    builder.env("PWD", cwd);
    for (name, value) in env {
        builder.env(name, value);
    }
    builder.cwd(cwd);
    let mut child = pty.slave.spawn_command(builder).context("spawn the TUI")?;
    drop(pty.slave);
    let mut reader = pty.master.try_clone_reader().context("read the TUI")?;
    let mut writer = pty.master.take_writer().context("write to the TUI")?;
    let screen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let sink = screen.clone();
    let drain = std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        while let Ok(read) = reader.read(&mut buffer) {
            if read == 0 {
                break;
            }
            sink.lock().expect("screen lock").extend_from_slice(&buffer[..read]);
        }
    });
    let screen_text = |screen: &std::sync::Mutex<Vec<u8>>| {
        String::from_utf8_lossy(&screen.lock().expect("screen lock")).into_owned()
    };
    let deadline = Instant::now() + budget;
    // The input line is drawn with its prompt mark once the session is
    // loaded.
    let mut exited = false;
    while !screen_text(&screen).contains('❯') {
        if Instant::now() >= deadline || child.try_wait().ok().flatten().is_some() {
            exited = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let first = if exited {
        None
    } else {
        // Let the TUI finish drawing before typing.
        tokio::time::sleep(Duration::from_secs(1)).await;
        writer.write_all(RESUME_PROMPT.as_bytes()).context("type the prompt")?;
        writer.flush().ok();
        tokio::time::sleep(Duration::from_millis(800)).await;
        writer.write_all(b"\r").context("press Enter")?;
        writer.flush().ok();
        let remaining = deadline.saturating_duration_since(Instant::now());
        wait_for_resumed_request(request_log, remaining, || {
            child.try_wait().ok().flatten().is_some()
        })
        .await
    };
    // The child is the one this call spawned.
    let _ = child.kill();
    let _ = child.wait();
    drop(writer);
    drop(pty.master);
    let _ = drain.join();
    Ok((first, screen_text(&screen)))
}

// ---- AntiGravity (agy) ----------------------------------------------------

/// The marker the recorded agy conversation's first turn carries.
const AGY_RECORDED_MARKER: &str = "NATIVE-ID-AGY-RECORDED-9b13";
/// The marker of the decoy conversation created after it.
const AGY_DECOY_MARKER: &str = "NATIVE-ID-AGY-DECOY-5f60";

/// Hosts agy 1.2.3 contacts besides its provider hosts (telemetry), routed to
/// the mocked LLM too so nothing leaves the host
/// (specs/3rd-Party-Agents/AntiGravity.md "Through the remote LLM proxy").
const AGY_EXTRA_FORWARD_HOSTS: &[&str] = &["play.googleapis.com"];

/// The mocked LLM in front of agy: `llm-api-proxy test-server --agent-type
/// agy` (Cloud Code), reached through `llm-api-proxy raw-tls-mitm` as agy's
/// `HTTPS_PROXY`. agy is a Go binary with no endpoint override (its
/// native-TUI cell reaches the mock through `ah agent start`'s request
/// capture); Go honours `HTTPS_PROXY` and `SSL_CERT_FILE`, so the MITM, with
/// a CA made for this launch, terminates agy's TLS for the provider hosts
/// and hands their requests to the test server.
struct AgyMock {
    proxy: acp_client_runs_scenario::proxy_handle::ProxyHandle,
    mitm: tokio::process::Child,
    mitm_port: u16,
    ca_cert: PathBuf,
}

impl AgyMock {
    async fn start(
        orchestrator: &mut TestOrchestrator,
        dir: &Path,
        label: &str,
        scenario: &Path,
        request_log: &Path,
    ) -> Result<Self> {
        let proxy = orchestrator
            .spawn_proxy_for_agent_with_options(
                scenario,
                0,
                AgentType::AntiGravity,
                None,
                Some(request_log),
            )
            .await?;
        let backend = format!("http://127.0.0.1:{}", proxy.port());
        let ca = llm_api_proxy::mitm::generate_ca("Agent Harbor agy native-id cell")?;
        let ca_cert = dir.join(format!("{label}-ca.pem"));
        let ca_key = dir.join(format!("{label}-ca.key"));
        std::fs::write(&ca_cert, &ca.cert_pem)?;
        std::fs::write(&ca_key, &ca.key_pem)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&ca_key, std::fs::Permissions::from_mode(0o600))?;
        }
        let mut routes = Vec::new();
        for host in AgentSoftware::AntiGravity.provider_model().connect_redirect_hosts() {
            routes.push(if host.forward_only {
                // Never send the synthetic credential to a real Google auth
                // or user-info endpoint.
                format!("{}={backend}", host.host)
            } else {
                format!("{}=https://{},backend={backend}", host.host, host.host)
            });
        }
        routes.extend(AGY_EXTRA_FORWARD_HOSTS.iter().map(|host| format!("{host}={backend}")));
        let mitm_port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let binary = match std::env::var_os("LLM_API_PROXY_BIN") {
            Some(binary) => PathBuf::from(binary),
            None => acp_client_runs_scenario::workspace_binaries::resolve_or_build_binary(
                "llm-api-proxy",
            )?,
        };
        let mitm_log = std::fs::File::create(dir.join(format!("{label}-mitm.log")))?;
        let mut cmd = tokio::process::Command::new(binary);
        cmd.arg("raw-tls-mitm")
            .arg("--port")
            .arg(mitm_port.to_string())
            .arg("--host")
            .arg("127.0.0.1")
            .arg("--ca-cert")
            .arg(&ca_cert)
            .arg("--ca-key")
            .arg(&ca_key);
        for route in &routes {
            cmd.arg("--route").arg(route);
        }
        cmd.kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(mitm_log.try_clone()?))
            .stderr(std::process::Stdio::from(mitm_log));
        let mut mitm = cmd.spawn().context("spawn llm-api-proxy raw-tls-mitm")?;
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if tokio::net::TcpStream::connect(("127.0.0.1", mitm_port)).await.is_ok() {
                break;
            }
            if Instant::now() >= deadline || mitm.try_wait().ok().flatten().is_some() {
                let _ = mitm.kill().await;
                let _ = proxy.kill().await;
                anyhow::bail!("the agy MITM did not listen on {mitm_port}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok(Self {
            proxy,
            mitm,
            mitm_port,
            ca_cert,
        })
    }

    /// agy's environment against this mock, in the isolated `home`.
    fn apply(&self, cmd: &mut tokio::process::Command, home: &Path) {
        let proxy_url = format!("http://127.0.0.1:{}", self.mitm_port);
        cmd.env_clear()
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("USER", "agent-harbor-test")
            .env("HTTPS_PROXY", &proxy_url)
            .env("https_proxy", &proxy_url)
            .env("SSL_CERT_FILE", &self.ca_cert)
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if let Some(path) = std::env::var_os("PATH") {
            cmd.env("PATH", path);
        }
    }

    async fn stop(mut self) {
        let _ = self.mitm.kill().await;
        let _ = self.proxy.kill().await;
    }
}

/// agy's login in the isolated `home`: a synthetic token file
/// (`~/.gemini/antigravity-cli/antigravity-oauth-token`, the file agy reads
/// once its keyring-unavailable marker is fresh; AntiGravity.md
/// "Credentials"). It reaches only the mocked endpoints.
fn write_agy_login(home: &Path) -> Result<()> {
    let root = home.join(".gemini/antigravity-cli");
    std::fs::create_dir_all(root.join("cache"))?;
    std::fs::write(root.join("cache/antigravity-keyring-unavailable"), b"")?;
    let token = root.join("antigravity-oauth-token");
    std::fs::write(
        &token,
        serde_json::to_vec_pretty(&serde_json::json!({
            "auth_method": "consumer",
            "token": {
                "access_token": "agent-harbor-test-access-token",
                "token_type": "Bearer",
                "refresh_token": "agent-harbor-test-refresh-token",
                "expiry": "2099-01-01T00:00:00Z"
            }
        }))?,
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// The AntiGravity (agy) native-id arm. agy creates the recorded
/// conversation, then a newer decoy, each one `agy -p` turn against the
/// mocked LLM ([`AgyMock`]); the recorded id is read from agy's own store
/// (`~/.gemini/antigravity-cli/conversations/<id>.db`, the registry's
/// identity discovery), and resumed with the registry's recipe
/// (`--conversation=<id>`) plus agy's one-turn `-p`. The first request of the
/// resumed turn must carry the recorded conversation's turn and not the
/// decoy's; agy keeps polling the scripted mock after it, so it is stopped
/// once that request is logged.
async fn agy_native_id_resume(executable: &Path, report: &mut String) -> Result<NativeIdResume> {
    let started = Instant::now();
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    let project = dir.path().join("project");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&project)?;
    init_git_repo(&project)?;
    let project = dunce::canonicalize(&project).unwrap_or(project);
    write_agy_login(&home)?;
    let store = home.join(".gemini/antigravity-cli/conversations");
    let conversations = || -> std::collections::BTreeSet<String> {
        dir_entries(&store)
            .into_iter()
            .filter_map(|name| name.strip_suffix(".db").map(str::to_string))
            .collect()
    };

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));
    let outcome = async {
        let mut ids = Vec::new();
        for (marker, phase) in [
            (AGY_RECORDED_MARKER, "recorded"),
            (AGY_DECOY_MARKER, "decoy"),
        ] {
            let prompt = format!("{marker}: reply with one short sentence.");
            // agy asks for a conversation title, then takes the turn.
            let scenario = write_one_turn_scenario(
                dir.path(),
                &format!("agy-{phase}"),
                &prompt,
                &["Recorded conversation", "Noted."],
            )?;
            let log = dir.path().join(format!("requests-{phase}.jsonl"));
            let mock =
                AgyMock::start(&mut orchestrator, dir.path(), phase, &scenario, &log).await?;
            let before = conversations();
            let mut cmd = tokio::process::Command::new(executable);
            mock.apply(&mut cmd, &home);
            cmd.arg("--dangerously-skip-permissions").arg("-p").arg(&prompt);
            ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &project);
            let budget =
                remaining_resume_phase_budget(started, "agy")?.min(Duration::from_secs(90));
            let ran = tokio::time::timeout(budget, cmd.output()).await;
            mock.stop().await;
            let output = ran
                .with_context(|| format!("agy ({phase}) did not exit within {budget:?}"))?
                .with_context(|| format!("spawn agy ({phase})"))?;
            let _ = writeln!(
                report,
                "agy_{phase}_status={}\nagy_{phase}_stderr={}",
                output.status,
                bounded_output_excerpt(&String::from_utf8_lossy(&output.stderr))
            );
            anyhow::ensure!(
                output.status.success(),
                "agy ({phase}) exited {}",
                output.status
            );
            anyhow::ensure!(
                logged_request_payloads(&log).iter().any(|request| request.contains(marker)),
                "the {phase} conversation's turn never reached the mocked LLM"
            );
            let created: Vec<String> = conversations().difference(&before).cloned().collect();
            anyhow::ensure!(
                created.len() == 1,
                "the {phase} run created {created:?} in {}, not exactly one conversation",
                store.display()
            );
            ids.push(created[0].clone());
        }
        let recorded_id = ids[0].clone();
        let _ = writeln!(report, "recorded_id={recorded_id}\ndecoy_id={}", ids[1]);

        let scenario =
            write_one_turn_scenario(dir.path(), "agy-resume", RESUME_PROMPT, &["Continuing."])?;
        let log = dir.path().join("requests-resume.jsonl");
        let mock =
            AgyMock::start(&mut orchestrator, dir.path(), "resumed", &scenario, &log).await?;
        // The registry's recipe (the approval bypass, `--conversation=<id>`),
        // then agy's one-turn `-p`.
        let rendered = registry_resume_launch(
            AgentSoftware::AntiGravity,
            &recorded_id,
            &project,
            &acp_client_runs_scenario::resume_cells::ResumeSettings {
                approval: Some(ah_recovery_capability::PolicySetting::Bypass),
                ..Default::default()
            },
        )?;
        let mut cmd = tokio::process::Command::new(executable);
        mock.apply(&mut cmd, &home);
        apply_rendered_launch(&mut cmd, &rendered);
        cmd.arg("-p").arg(RESUME_PROMPT);
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &project);
        let argv = assert_resumes_exact_id(
            AgentSoftware::AntiGravity,
            &command_argv(&cmd),
            &recorded_id,
        )?;
        let budget = remaining_resume_phase_budget(started, "agy")?.min(Duration::from_secs(120));
        let mut child = cmd.spawn().context("spawn the resumed agy")?;
        let first =
            wait_for_resumed_request(&log, budget, || child.try_wait().ok().flatten().is_some())
                .await;
        // The child is the one this arm spawned.
        let _ = child.kill().await;
        let _ = child.wait().await;
        mock.stop().await;
        let first = first.context("no resumed request reached the mocked LLM")?;
        let _ = writeln!(
            report,
            "resumed_requests={}",
            logged_request_payloads(&log).len()
        );
        require_recorded_not_decoy(&first, AGY_RECORDED_MARKER, AGY_DECOY_MARKER)?;
        Ok(NativeIdResume {
            native_id: recorded_id,
            argv,
        })
    }
    .await;
    orchestrator.cleanup().await?;
    outcome
}

/// The verification entry this matrix is, and the evidence test a
/// `Supported` entry it covers names.
const NATIVE_RESUME_HISTORY_MATRIX: &str = "test_session_supervision_native_resume_history_matrix";

/// Agent Session Supervision M2: the native resume history matrix, one test
/// per registry cell, generated by `build.rs` from
/// `ah_recovery_capability::Registry::seeded_resume_software`.
mod test_session_supervision_native_resume_history_matrix {
    include!(concat!(env!("OUT_DIR"), "/native_resume_history_matrix.rs"));
}

// ---------------------------------------------------------------------------
// Multi-Version-Agent-Compatibility M7 — resume matrix
// ---------------------------------------------------------------------------
//
// The next helpers implement the resume-side counterpart of M4's record-arm
// matrix. `build.rs` reads `AH_INSTALLED_CLAUDE_CODE_VERSIONS` /
// `AH_INSTALLED_CODEX_VERSIONS` and emits one `#[tokio::test]` per installed
// version that dispatches to `run_resume_from_ahr_{claude_code,codex}_for_
// install`. When the env var is empty (developers running `cargo test`
// outside the DIY / Nix shell), the generator emits a single `fallback`
// sub-test that dispatches to the `_via_which` helper — the pre-M7
// `which::which` lookup path, tracked as a soft skip in
// `ci_skip_tracker`.
//
// The archive-missing diagnostic ("record via `just record-agent-archive
// <tool> <version>`") is emitted by
// `version_matrix::assert_agent_archive_recorded` so BOTH arms share one
// wording — that invariant is enforced offline by the M6 coverage gate
// (`scripts/check-agent-archive-coverage.py`).
//
// Only the version discovery + binary resolution changes here; the resume
// assertion body (record → convert → seed → launch → verify first LLM
// request) is identical to the pre-M7 tests.

/// Locate the Claude Code CLI resolved via `which::which`.
///
/// Kept as a fallback helper for the `fallback` sub-test when the DIY / Nix
/// shell has NOT published `AH_INSTALLED_CLAUDE_CODE_VERSIONS`. This is the
/// pre-M7 behaviour and is tracked as a soft skip so CI can still detect the
/// degraded matrix state.
#[allow(dead_code)]
async fn run_resume_from_ahr_claude_code_via_which(env_var: &str) -> Result<()> {
    let test_name = ci_skip_tracker::current_test_name();
    let reason = format!(
        "{env_var} not set — resume_from_ahr_claude_code matrix degraded to a \
         single `which::which(\"claude\")` fallback. Populate \
         AH_INSTALLED_CLAUDE_CODE_VERSIONS via the DIY / Nix dev shell \
         (M2 / M3) to run the full per-version matrix."
    );
    tracing::warn!(test = %test_name, reason = %reason, "M7 fallback");
    ci_skip_tracker::record_skipped_test(&test_name, &reason);

    assert_agent_binary("claude");
    let binary = which::which("claude").context("claude binary not on PATH")?;
    run_resume_from_ahr_claude_code_impl(
        acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch::native(binary),
        None,
        None,
    )
    .await
    .map(drop)
}

/// Locate the Codex CLI resolved via `which::which`.
#[allow(dead_code)]
async fn run_resume_from_ahr_codex_via_which(env_var: &str) -> Result<()> {
    let test_name = ci_skip_tracker::current_test_name();
    let reason = format!(
        "{env_var} not set — resume_from_ahr_codex matrix degraded to a \
         single `which::which(\"codex\")` fallback. Populate \
         AH_INSTALLED_CODEX_VERSIONS via the DIY / Nix dev shell \
         (M2 / M3) to run the full per-version matrix."
    );
    tracing::warn!(test = %test_name, reason = %reason, "M7 fallback");
    ci_skip_tracker::record_skipped_test(&test_name, &reason);

    assert_agent_binary("codex");
    let binary = which::which("codex").context("codex binary not on PATH")?;
    run_resume_from_ahr_codex_impl(
        acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch::native(binary),
        None,
        None,
    )
    .await
    .map(drop)
}

/// Multi-Version-Agent-Compatibility M7 per-install entry point for Claude
/// Code. `install_dir` is the absolute path to
/// `<InstallRoot>/claude-code/<version>/` (or the Nix per-version symlink);
/// this helper resolves the versioned binary inside it and drives the same
/// resume assertion the pre-M7 test used.
#[allow(dead_code)]
async fn run_resume_from_ahr_claude_code_for_install(
    version: &str,
    install_dir: &str,
) -> Result<()> {
    let install_path = PathBuf::from(install_dir);
    let launch = acp_client_runs_scenario::version_matrix::resolve_agent_launch_in_install(
        &install_path,
        "claude",
    )?;
    let archive_dir = acp_client_runs_scenario::version_matrix::require_agent_archive_dir(
        "claude-code",
        version,
    )?;
    run_resume_from_ahr_claude_code_impl(launch, Some(version.to_string()), Some(archive_dir))
        .await
        .map(drop)
}

/// Multi-Version-Agent-Compatibility M7 per-install entry point for Codex.
#[allow(dead_code)]
async fn run_resume_from_ahr_codex_for_install(version: &str, install_dir: &str) -> Result<()> {
    let install_path = PathBuf::from(install_dir);
    let launch = acp_client_runs_scenario::version_matrix::resolve_agent_launch_in_install(
        &install_path,
        "codex",
    )?;
    let archive_dir =
        acp_client_runs_scenario::version_matrix::require_agent_archive_dir("codex", version)?;
    run_resume_from_ahr_codex_impl(launch, Some(version.to_string()), Some(archive_dir))
        .await
        .map(drop)
}

/// Log which binary an arm resumes.
fn log_resume_arm(
    arm: &str,
    launch: &acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch,
    version: &Option<String>,
    archive_dir: &Option<PathBuf>,
) {
    match (version, archive_dir) {
        (Some(ver), Some(dir)) => tracing::info!(
            "Test: resume_from_ahr_{arm} (version {ver}, binary {}, archive {})",
            launch.describe(),
            dir.display(),
        ),
        (Some(ver), None) => tracing::info!(
            "Test: resume_from_ahr_{arm} (probed version {ver}, binary {})",
            launch.describe(),
        ),
        _ => tracing::info!(
            "Test: resume_from_ahr_{arm} (fallback — no per-version binary pinned; binary {})",
            launch.describe(),
        ),
    }
}

/// Spawn a resumed agent whose output is piped, wait for it within the
/// arm's remaining budget and require a successful exit; on a spawn failure
/// the proxy is stopped first.
async fn run_resumed_agent_to_exit(
    cmd: &mut tokio::process::Command,
    label: &str,
    resume_phase_started: Instant,
) -> Result<()> {
    let child = cmd.spawn().with_context(|| format!("Failed to spawn {label}"))?;
    let exit_timeout = remaining_resume_phase_budget(resume_phase_started, label)?;
    tracing::info!(
        ?exit_timeout,
        "Waiting for {label} within the remaining shared resume phase budget"
    );
    let output = wait_for_child_output(child, label, exit_timeout).await?;
    tracing::info!("{label} exited with status: {}", output.status);
    let stdout_text = String::from_utf8_lossy(&output.stdout);
    let stderr_text = String::from_utf8_lossy(&output.stderr);
    anyhow::ensure!(
        output.status.success(),
        "{label} resume exited with {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        bounded_output_excerpt(&stdout_text),
        bounded_output_excerpt(&stderr_text)
    );
    Ok(())
}

/// Level 3 test body: record a session via AHR, import it into Claude Code
/// through the production `ah session resume-ahr` (installed in the isolated
/// `$CLAUDE_CONFIG_DIR/projects` store), resume the exact session id the
/// import reports with the recovery capability registry's recipe, and
/// verify the first LLM request contains the recorded history.
///
/// The `launch` is how to spawn the Claude Code CLI — resolved from a
/// per-version install dir (M7 matrix path), from the probe of the native
/// resume history matrix, or via `which::which` (the `fallback` sub-test).
/// Always spawn it as `launch.program` PLUS `launch.prefix_args`: dropping
/// the prefix silently breaks npm-installed agents, whose only launch form is
/// `node <js-entry>`. `version` is the version the import stamps (`None`:
/// the `claude` on `PATH`); `archive_dir` only influences logging.
async fn run_resume_from_ahr_claude_code_impl(
    launch: acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch,
    version: Option<String>,
    archive_dir: Option<PathBuf>,
) -> Result<ResumedSession> {
    init();
    let resume_phase_started = Instant::now();
    log_resume_arm("claude_code", &launch, &version, &archive_dir);
    let _ = assert_mock_agent_binary();

    // Phase 1: record a session via the REST server + mock-agent.
    let (ahr_events, _capture_dir, ahr_path) =
        record_ahr_session_within_phase_budget("claude_code_all_events.yaml", resume_phase_started)
            .await?;
    tracing::info!("Phase 1 complete: {} AHR events captured", ahr_events.len());
    let ahr_path = interrupted_turn_fixture(&ahr_path)?;

    // Phase 2: the production import, into the isolated Claude Code store.
    let resume_dir = tempfile::tempdir()?;
    let resume_home = resume_dir.path().join("home");
    std::fs::create_dir_all(&resume_home)?;
    let project_dir = resume_dir.path().join("project");
    std::fs::create_dir_all(&project_dir)?;
    init_git_repo(&project_dir)?;
    let claude_config_dir = prepare_claude_resume_config(&resume_home, &project_dir, MOCK_LLM_KEY)?;
    let claude_project_dir = claude_code_project_path(&project_dir);
    let import = import_ahr_through_production(ImportRequest {
        ahr: &ahr_path,
        agent: "claude-code",
        home: &resume_home,
        env: vec![("CLAUDE_CONFIG_DIR", claude_config_dir.clone())],
        cwd: &claude_project_dir,
        session_id: None,
        output: None,
        target_version: version.clone(),
    })
    .await?;
    anyhow::ensure!(
        import.mode == "native" && import.path.starts_with(claude_config_dir.join("projects")),
        "Claude Code import is not installed in its store: {import:?}"
    );

    // Phase 3: start the LLM mock proxy and resume Claude Code.
    let resume_scenario_path = resume_scenarios_dir().join("claude_code_resume.yaml");
    anyhow::ensure!(
        resume_scenario_path.exists(),
        "Resume scenario not found: {}",
        resume_scenario_path.display()
    );
    let request_log = resume_dir.path().join("captured-requests.jsonl");
    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(resume_dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));
    let proxy = orchestrator
        .spawn_proxy_for_agent_with_options(
            &resume_scenario_path,
            0,
            AgentType::ClaudeCode,
            None,
            Some(request_log.as_path()),
        )
        .await?;
    tracing::info!(
        "Proxy started on port {} (PID: {})",
        proxy.port(),
        proxy.pid()
    );
    let base_url = format!("http://localhost:{}", proxy.port());

    let rendered = registry_resume_launch(
        AgentSoftware::Claude,
        &import.native_session_id,
        &claude_project_dir,
        &acp_client_runs_scenario::resume_cells::ResumeSettings {
            approval: Some(ah_recovery_capability::PolicySetting::Bypass),
            prompt: Some(RESUME_PROMPT.to_string()),
            store_root: Some(claude_config_dir.clone()),
            ..Default::default()
        },
    )?;
    let mut cmd = tokio::process::Command::new(&launch.program);
    cmd.args(&launch.prefix_args);
    // One non-interactive turn (`claude -p`), the mode `ah session resume-ahr
    // --non-interactive` launches; the registry's recipe follows it.
    cmd.arg("-p");
    apply_rendered_launch(&mut cmd, &rendered);
    // Claude Code resolves `~/.claude` from `HOME` on Unix but from
    // `USERPROFILE` on Windows; both point at the per-test home, whose
    // `.claude` is the store the recipe's CLAUDE_CONFIG_DIR names.
    cmd.env("HOME", &resume_home)
        .env("USERPROFILE", &resume_home)
        .env("ANTHROPIC_BASE_URL", &base_url)
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // cwd AND `$PWD`: claude-code is a Node CLI, so an inherited `PWD` would
    // point the resumed session at the test runner's own checkout rather than at
    // the isolated project directory. See `ah_core::child_working_dir`.
    ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &claude_project_dir);
    let argv = assert_resumes_exact_id(
        AgentSoftware::Claude,
        &command_argv(&cmd),
        &import.native_session_id,
    )?;
    tracing::info!("Launching: {} {:?}", launch.describe(), argv);

    let run = run_resumed_agent_to_exit(&mut cmd, "Claude Code", resume_phase_started).await;

    // Phase 4: verify the first resumed request.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (verification_passed, detail) = verify_request_log_has_history(&request_log);
    tracing::info!("Claude Code resume verification: {}", detail);
    if let Err(e) = proxy.kill().await {
        tracing::warn!("Failed to kill proxy: {}", e);
    }
    orchestrator.cleanup().await?;
    run?;
    anyhow::ensure!(
        verification_passed,
        "Claude Code first resumed request did not contain the exact AHR-derived history: {detail}"
    );
    Ok(ResumedSession {
        import,
        argv,
        history_request: history_request_payload(&request_log)?,
    })
}

/// Level 3 test body: record a session via AHR, import it into Codex through
/// the production `ah session resume-ahr` (installed as a rollout in the
/// isolated `$CODEX_HOME/sessions` store), resume the exact thread id the
/// import reports with the registry's recipe, and verify the first LLM
/// request contains the recorded history.
async fn run_resume_from_ahr_codex_impl(
    launch: acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch,
    version: Option<String>,
    archive_dir: Option<PathBuf>,
) -> Result<ResumedSession> {
    init();
    let resume_phase_started = Instant::now();
    log_resume_arm("codex", &launch, &version, &archive_dir);
    let _ = assert_mock_agent_binary();

    // Phase 1: record a session via the REST server + mock-agent.
    let (ahr_events, _capture_dir, ahr_path) =
        record_ahr_session_within_phase_budget("claude_code_all_events.yaml", resume_phase_started)
            .await?;
    tracing::info!("Phase 1 complete: {} AHR events captured", ahr_events.len());
    let ahr_path = interrupted_turn_fixture(&ahr_path)?;

    // Phase 2: the production import, into the isolated Codex store.
    let resume_dir = tempfile::tempdir()?;
    let resume_home = resume_dir.path().join("home");
    std::fs::create_dir_all(&resume_home)?;
    let project_dir = resume_dir.path().join("project");
    std::fs::create_dir_all(&project_dir)?;
    init_git_repo(&project_dir)?;
    let codex_home = resume_home.join(".codex");
    std::fs::create_dir_all(&codex_home)?;
    let import = import_ahr_through_production(ImportRequest {
        ahr: &ahr_path,
        agent: "codex",
        home: &resume_home,
        env: vec![("CODEX_HOME", codex_home.clone())],
        cwd: &project_dir,
        session_id: None,
        output: None,
        target_version: version.clone(),
    })
    .await?;
    anyhow::ensure!(
        import.mode == "native" && import.path.starts_with(codex_home.join("sessions")),
        "Codex import is not installed in its store: {import:?}"
    );

    // Phase 3: start the LLM mock proxy and resume Codex.
    let resume_scenario_path = resume_scenarios_dir().join("codex_resume.yaml");
    anyhow::ensure!(
        resume_scenario_path.exists(),
        "Resume scenario not found: {}",
        resume_scenario_path.display()
    );
    let request_log = resume_dir.path().join("captured-requests.jsonl");
    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(resume_dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));
    let proxy = orchestrator
        .spawn_proxy_for_agent_with_options(
            &resume_scenario_path,
            0,
            AgentType::Codex,
            None,
            Some(request_log.as_path()),
        )
        .await?;
    tracing::info!(
        "Proxy started on port {} (PID: {})",
        proxy.port(),
        proxy.pid()
    );
    let base_url = format!("http://localhost:{}/v1", proxy.port());

    let rendered = registry_resume_launch(
        AgentSoftware::Codex,
        &import.native_session_id,
        &project_dir,
        &acp_client_runs_scenario::resume_cells::ResumeSettings {
            model: Some("test-model".to_string()),
            sandbox: Some(ah_recovery_capability::PolicySetting::Bypass),
            approval: Some(ah_recovery_capability::PolicySetting::Bypass),
            prompt: Some(RESUME_PROMPT.to_string()),
            store_root: Some(codex_home.clone()),
        },
    )?;
    // The mocked endpoint as the model provider. Codex's top-level resume is
    // interactive and needs a TTY; `codex exec` is its one-turn mode, the one
    // `ah session resume-ahr --non-interactive` launches, and the registry's
    // recipe follows it.
    let mut cmd = tokio::process::Command::new(&launch.program);
    cmd.args(&launch.prefix_args);
    cmd.arg("-c")
        .arg(format!("openai_base_url=\"{base_url}\""))
        .arg("-c")
        .arg(format!(
            "model_providers.agent_harbor={{ name = \"agent_harbor\", base_url = \"{base_url}\", env_key = \"OPENAI_API_KEY\", wire_api = \"responses\" }}"
        ))
        .arg("-c")
        .arg("model_provider=\"agent_harbor\"")
        .arg("--disable")
        .arg("responses_websockets")
        .arg("--disable")
        .arg("responses_websockets_v2")
        .arg("exec")
        .arg("--skip-git-repo-check");
    apply_rendered_launch(&mut cmd, &rendered);
    // Codex resolves `~/.codex` from `HOME` on Unix but from `USERPROFILE` on
    // Windows, and honors `CODEX_HOME` (the recipe's store root) everywhere.
    cmd.env("HOME", &resume_home)
        .env("USERPROFILE", &resume_home)
        .env("OPENAI_BASE_URL", &base_url)
        .env("OPENAI_API_BASE", &base_url)
        .env("CODEX_API_BASE", &base_url)
        .env("CODEX_API_KEY", MOCK_LLM_KEY)
        .current_dir(&project_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let argv = assert_resumes_exact_id(
        AgentSoftware::Codex,
        &command_argv(&cmd),
        &import.native_session_id,
    )?;
    tracing::info!("Launching: {} {:?}", launch.describe(), argv);

    let run = run_resumed_agent_to_exit(&mut cmd, "Codex", resume_phase_started).await;

    // Phase 4: verify the first resumed request.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (verification_passed, detail) = verify_request_log_has_history(&request_log);
    tracing::info!("Codex resume verification: {}", detail);
    if let Err(e) = proxy.kill().await {
        tracing::warn!("Failed to kill proxy: {}", e);
    }
    orchestrator.cleanup().await?;
    run?;
    anyhow::ensure!(
        verification_passed,
        "Codex first resumed request did not contain the exact AHR-derived history: {detail}"
    );
    Ok(ResumedSession {
        import,
        argv,
        history_request: history_request_payload(&request_log)?,
    })
}

// ---------------------------------------------------------------------------
// AHR -> Goose SQLite `sessions.db` conversion + resume (SW1)
// ---------------------------------------------------------------------------

/// Assert the synthesized goose `sessions.db` embeds every required AHR history
/// marker in its `content_json` so the resumed request cannot pass by chance.
fn assert_goose_db_contains_required_history(db_path: &Path) {
    let conn = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("open synthesized goose sessions.db");
    let mut stmt = conn.prepare("SELECT content_json FROM messages").expect("prepare");
    let mut all = String::new();
    let rows = stmt.query_map([], |row| row.get::<_, String>(0)).expect("query content_json");
    for row in rows {
        all.push_str(&row.expect("content_json row"));
        all.push('\n');
    }
    let missing = REQUIRED_HISTORY_MARKERS
        .iter()
        .copied()
        .filter(|marker| !all.contains(marker))
        .collect::<Vec<_>>();
    assert!(
        missing.is_empty(),
        "Synthesized goose sessions.db is missing required AHR history markers: {missing:?}"
    );
}

/// Path to the native goose SQLite session store under an isolated `home`.
///
/// Unix: `<home>/.local/share/goose/sessions/sessions.db` (XDG). Windows:
/// `<home>/AppData/Roaming/Block/goose/data/sessions/sessions.db`, the
/// `etcetera` Windows-strategy layout the real goose binary reads (author
/// `Block`, app `goose`, `data` subdir) once `APPDATA` is redirected into
/// `home` through the shared isolated Goose environment.
///
/// This delegates to the SINGLE shared derivation used by the launcher
/// (`GooseAgent`), the recorder's native watch roots and the session forker, so
/// the resume arm can never disagree with the directory goose is launched
/// against.
fn goose_sessions_db_path(home: &Path) -> PathBuf {
    ah_core::agent_paths::goose_sessions_db_path(home)
}

/// SW1 fallback entry point: resolve `goose` via `which::which` when
/// `AH_INSTALLED_GOOSE_VERSIONS` is unset at build time (tracked as a soft skip).
#[allow(dead_code)]
async fn run_resume_from_ahr_goose_via_which(env_var: &str) -> Result<()> {
    let test_name = ci_skip_tracker::current_test_name();
    let reason = format!(
        "{env_var} not set — resume_from_ahr_goose matrix degraded to a \
         single `which::which(\"goose\")` fallback. Populate \
         AH_INSTALLED_GOOSE_VERSIONS via the DIY / Nix dev shell to run the \
         full per-version matrix."
    );
    tracing::warn!(test = %test_name, reason = %reason, "SW1 fallback");
    ci_skip_tracker::record_skipped_test(&test_name, &reason);

    assert_agent_binary("goose");
    let binary = which::which("goose").context("goose binary not on PATH")?;
    run_resume_from_ahr_goose_impl(
        acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch::native(binary),
        None,
        None,
    )
    .await
    .map(drop)
}

/// SW1 per-install entry point for Goose. Resolves the versioned binary and
/// drives the same resume assertion as the fallback path.
#[allow(dead_code)]
async fn run_resume_from_ahr_goose_for_install(version: &str, install_dir: &str) -> Result<()> {
    let install_path = PathBuf::from(install_dir);
    let launch = acp_client_runs_scenario::version_matrix::resolve_agent_launch_in_install(
        &install_path,
        "goose",
    )?;
    let archive_dir =
        acp_client_runs_scenario::version_matrix::require_agent_archive_dir("goose", version)?;
    run_resume_from_ahr_goose_impl(launch, Some(version.to_string()), Some(archive_dir))
        .await
        .map(drop)
}

/// Level 3 test body (SW1): record a session via AHR, import it into goose
/// through the production `ah session resume-ahr` (its [`GooseSessionWriter`]
/// `sessions.db`, written to the store the real binary reads), resume the
/// exact session id with the registry's recipe, and verify the first LLM
/// request contains the original conversation history.
async fn run_resume_from_ahr_goose_impl(
    launch: acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch,
    version: Option<String>,
    archive_dir: Option<PathBuf>,
) -> Result<ResumedSession> {
    init();
    let resume_phase_started = Instant::now();
    log_resume_arm("goose", &launch, &version, &archive_dir);
    let _ = assert_mock_agent_binary();

    // Phase 1: record a session via REST server + mock-agent.
    let (ahr_events, _capture_dir, ahr_path) =
        record_ahr_session_within_phase_budget("claude_code_all_events.yaml", resume_phase_started)
            .await?;
    tracing::info!("Phase 1 complete: {} AHR events captured", ahr_events.len());
    let ahr_path = interrupted_turn_fixture(&ahr_path)?;

    // Phase 2: the production import of the AHR into goose's store.
    let resume_dir = tempfile::tempdir()?;
    let resume_home = resume_dir.path().join("home");
    std::fs::create_dir_all(&resume_home)?;
    let project_dir = resume_dir.path().join("project");
    std::fs::create_dir_all(&project_dir)?;
    init_git_repo(&project_dir)?;

    // Goose's native SQLite store location differs by platform. On unix goose
    // honors XDG and reads `<XDG_DATA_HOME>/goose/sessions/sessions.db`. On
    // Windows goose uses the `etcetera` Windows strategy — it IGNORES
    // XDG_DATA_HOME and reads `%APPDATA%\Block\goose\data\sessions\sessions.db`,
    // honoring the `APPDATA` env var (verified against goose 1.34.1 `goose
    // info`). The import writes the store where the real binary reads it on
    // this platform, under a session id of goose's own format.
    let db_path = goose_sessions_db_path(&resume_home);
    let import = import_ahr_through_production(ImportRequest {
        ahr: &ahr_path,
        agent: "goose",
        home: &resume_home,
        env: Vec::new(),
        cwd: &project_dir,
        session_id: Some(ah_agents::goose::goose_session_id(Utc::now(), 1)),
        output: Some(db_path.clone()),
        target_version: version.clone(),
    })
    .await?;
    let resume_session_id = import.native_session_id.clone();
    assert_goose_db_contains_required_history(&db_path);

    tracing::info!(
        "Wrote goose sessions.db: {} ({} bytes, session id {})",
        db_path.display(),
        std::fs::metadata(&db_path)?.len(),
        resume_session_id,
    );

    // Phase 3: start the LLM mock proxy and resume goose.
    let resume_scenario_path = resume_scenarios_dir().join("goose_resume.yaml");
    if !resume_scenario_path.exists() {
        anyhow::bail!(
            "Resume scenario not found: {}",
            resume_scenario_path.display()
        );
    }

    let request_log = resume_dir.path().join("captured-requests.jsonl");

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(resume_dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));

    let proxy = orchestrator
        .spawn_proxy_for_agent_with_options(
            &resume_scenario_path,
            0,
            AgentType::Goose,
            None,
            Some(request_log.as_path()),
        )
        .await?;

    tracing::info!(
        "Proxy started on port {} (PID: {})",
        proxy.port(),
        proxy.pid()
    );

    // Goose configures its own OpenAI provider path and takes the bare host in
    // OPENAI_HOST; OPENAI_BASE_PATH supplies the `/v1/chat/completions` suffix.
    let base_host = format!("http://127.0.0.1:{}", proxy.port());
    let base_url = format!("{base_host}/v1/chat/completions");
    // `goose run` is goose's one-turn mode, which the `ah goose` launcher
    // picks for a non-interactive turn in place of the recipe's `session`; the
    // words that select the session are the registry's.
    let mut cmd = tokio::process::Command::new(&launch.program);
    cmd.args(&launch.prefix_args);
    cmd.arg("run")
        .args(
            acp_client_runs_scenario::resume_cells::launcher_selection_args(
                AgentSoftware::Goose,
                &resume_session_id,
            )
            .map_err(|error| anyhow::anyhow!("render goose's registry recipe: {error}"))?,
        )
        .arg("--no-profile")
        .arg("--with-builtin")
        .arg("developer")
        .arg("--provider")
        .arg("openai")
        .arg("--model")
        .arg("test-model")
        .arg("--text")
        .arg(RESUME_PROMPT)
        .env("GOOSE_PROVIDER", "openai")
        .env("GOOSE_MODEL", "test-model")
        .env("GOOSE_MODE", "auto")
        .env("OPENAI_HOST", &base_host)
        .env("OPENAI_BASE_PATH", "v1/chat/completions")
        .env("OPENAI_BASE_URL", &base_url)
        .env("OPENAI_API_BASE", &base_url)
        .env("OPENAI_API_KEY", MOCK_LLM_KEY)
        .current_dir(&project_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (key, value) in goose_isolated_home_env(&resume_home) {
        cmd.env(key, value);
    }
    // Goose 1.28 resolves this before HOME, XDG, or APPDATA. Never allow an
    // inherited developer override to redirect a synthetic resume launch.
    cmd.env_remove(GOOSE_PATH_ROOT_ENV_VAR);
    let argv = assert_resumes_exact_id(
        AgentSoftware::Goose,
        &command_argv(&cmd),
        &resume_session_id,
    )?;
    tracing::info!("Launching: {} {:?}", launch.describe(), argv);

    let child = cmd.spawn();
    match child {
        Ok(child) => {
            let exit_timeout = remaining_resume_phase_budget(resume_phase_started, "Goose")?;
            let output = wait_for_child_output(child, "Goose", exit_timeout).await?;
            tracing::info!("Goose exited with status: {}", output.status);
            let stdout_text = String::from_utf8_lossy(&output.stdout);
            let stderr_text = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success(),
                "Goose resume exited with {}\nstdout:\n{}\nstderr:\n{}",
                output.status,
                stdout_text,
                stderr_text
            );
        }
        Err(e) => {
            if let Err(e) = proxy.kill().await {
                tracing::warn!("Failed to kill proxy: {}", e);
            }
            orchestrator.cleanup().await?;
            anyhow::bail!("Failed to spawn Goose: {e}");
        }
    }

    // Phase 4: verify the first resumed request carries the AHR history.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (verification_passed, detail) = verify_request_log_has_history(&request_log);
    tracing::info!("Goose resume verification: {}", detail);

    if let Err(e) = proxy.kill().await {
        tracing::warn!("Failed to kill proxy: {}", e);
    }
    orchestrator.cleanup().await?;

    anyhow::ensure!(
        verification_passed,
        "Goose first resumed request did not contain the exact AHR-derived history: {detail}"
    );

    Ok(ResumedSession {
        import,
        argv,
        history_request: history_request_payload(&request_log)?,
    })
}

// ---------------------------------------------------------------------------
// AHR -> OpenCode SQLite `opencode.db` import + resume (SW2)
// ---------------------------------------------------------------------------

/// Assert the synthesized opencode `opencode.db` embeds every required AHR
/// history marker across its `message`/`part` `data` columns so the resumed
/// request cannot pass by chance.
fn assert_opencode_db_contains_required_history(db_path: &Path) {
    let conn = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("open synthesized opencode.db");
    let mut all = String::new();
    for table in ["message", "part"] {
        let mut stmt =
            conn.prepare(&format!("SELECT data FROM {table}")).expect("prepare data read");
        let rows = stmt.query_map([], |row| row.get::<_, String>(0)).expect("query data");
        for row in rows {
            all.push_str(&row.expect("data row"));
            all.push('\n');
        }
    }
    let missing = REQUIRED_HISTORY_MARKERS
        .iter()
        .copied()
        .filter(|marker| !all.contains(marker))
        .collect::<Vec<_>>();
    assert!(
        missing.is_empty(),
        "Synthesized opencode.db is missing required AHR history markers: {missing:?}"
    );
}

/// SW2 fallback entry point: resolve `opencode` via `which::which` when
/// `AH_INSTALLED_OPENCODE_VERSIONS` is unset at build time (tracked as a soft
/// skip).
#[allow(dead_code)]
async fn run_resume_from_ahr_opencode_via_which(env_var: &str) -> Result<()> {
    let test_name = ci_skip_tracker::current_test_name();
    let reason = format!(
        "{env_var} not set — resume_from_ahr_opencode matrix degraded to a \
         single `which::which(\"opencode\")` fallback. Populate \
         AH_INSTALLED_OPENCODE_VERSIONS via the DIY / Nix dev shell to run the \
         full per-version matrix."
    );
    tracing::warn!(test = %test_name, reason = %reason, "SW2 fallback");
    ci_skip_tracker::record_skipped_test(&test_name, &reason);

    assert_agent_binary("opencode");
    let binary = which::which("opencode").context("opencode binary not on PATH")?;
    run_resume_from_ahr_opencode_impl(
        acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch::native(binary),
        None,
        None,
    )
    .await
    .map(drop)
}

/// SW2 per-install entry point for OpenCode. Resolves the versioned binary and
/// drives the same resume assertion as the fallback path.
#[allow(dead_code)]
async fn run_resume_from_ahr_opencode_for_install(version: &str, install_dir: &str) -> Result<()> {
    let install_path = PathBuf::from(install_dir);
    let launch = acp_client_runs_scenario::version_matrix::resolve_agent_launch_in_install(
        &install_path,
        "opencode",
    )?;
    let archive_dir =
        acp_client_runs_scenario::version_matrix::require_agent_archive_dir("opencode", version)?;
    run_resume_from_ahr_opencode_impl(launch, Some(version.to_string()), Some(archive_dir))
        .await
        .map(drop)
}

/// Level 3 test body (SW2): record a session via AHR, import it into
/// opencode through the production `ah session resume-ahr` (its
/// `ah_agents::OpenCodeSessionWriter` filling the empty store the installed opencode
/// migrates itself, written where the binary reads it), resume the exact
/// session id with the registry's recipe, and verify a resumed LLM request
/// contains the original conversation history.
async fn run_resume_from_ahr_opencode_impl(
    launch: acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch,
    version: Option<String>,
    archive_dir: Option<PathBuf>,
) -> Result<ResumedSession> {
    init();
    let resume_phase_started = Instant::now();
    log_resume_arm("opencode", &launch, &version, &archive_dir);
    let _ = assert_mock_agent_binary();

    // Phase 1: record a session via REST server + mock-agent.
    let (ahr_events, _capture_dir, ahr_path) =
        record_ahr_session_within_phase_budget("claude_code_all_events.yaml", resume_phase_started)
            .await?;
    tracing::info!("Phase 1 complete: {} AHR events captured", ahr_events.len());
    let ahr_path = interrupted_turn_fixture(&ahr_path)?;

    // Phase 2: the production import of the AHR into opencode's store, the
    // single `<XDG_DATA_HOME>/opencode/opencode.db` the binary reads when its
    // store name is not channel-suffixed (`OPENCODE_DISABLE_CHANNEL_DB`, as
    // the production launcher sets it).
    let resume_dir = tempfile::tempdir()?;
    let resume_home = resume_dir.path().join("home");
    std::fs::create_dir_all(&resume_home)?;
    let project_dir = resume_dir.path().join("project");
    std::fs::create_dir_all(&project_dir)?;
    init_git_repo(&project_dir)?;
    let db_path = resume_home.join(".local").join("share").join("opencode").join("opencode.db");
    let import = import_ahr_through_production(ImportRequest {
        ahr: &ahr_path,
        agent: "opencode",
        home: &resume_home,
        env: Vec::new(),
        cwd: &project_dir,
        session_id: Some(format!("ses_{}", Uuid::new_v4().as_simple())),
        output: Some(db_path.clone()),
        target_version: version.clone(),
    })
    .await?;
    let resume_session_id = import.native_session_id.clone();
    assert_opencode_db_contains_required_history(&db_path);
    // The model the session names: a resuming opencode takes it from the
    // session's own messages, not from `-m`, so the mocked endpoint is
    // registered under exactly that provider and model.
    let (session_provider, session_model) = opencode_db_model(&db_path)?;
    tracing::info!(
        "Wrote opencode.db: {} ({} bytes, session id {}, model {}/{})",
        db_path.display(),
        std::fs::metadata(&db_path)?.len(),
        resume_session_id,
        session_provider,
        session_model,
    );

    // Phase 3: start the LLM mock proxy and resume opencode.
    let resume_scenario_path = resume_scenarios_dir().join("opencode_resume.yaml");
    if !resume_scenario_path.exists() {
        anyhow::bail!(
            "Resume scenario not found: {}",
            resume_scenario_path.display()
        );
    }

    let request_log = resume_dir.path().join("captured-requests.jsonl");

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(resume_dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));

    let proxy = orchestrator
        .spawn_proxy_for_agent_with_options(
            &resume_scenario_path,
            0,
            AgentType::OpenCode,
            None,
            Some(request_log.as_path()),
        )
        .await?;

    tracing::info!(
        "Proxy started on port {} (PID: {})",
        proxy.port(),
        proxy.pid()
    );

    let base_host = format!("http://127.0.0.1:{}", proxy.port());
    let xdg_data = resume_home.join(".local").join("share");
    let xdg_config = resume_home.join(".config");
    let xdg_state = resume_home.join(".local").join("state");
    std::fs::create_dir_all(&xdg_config)?;
    std::fs::create_dir_all(&xdg_state)?;

    // Use the same hermetic provider configuration as the other OpenCode
    // integration paths. OPENAI_BASE_URL only configures the built-in OpenAI
    // provider and no longer gives every supported OpenCode release a
    // deterministic model catalog, so the process may reject the model and
    // exit before sending any request.
    let opencode_config = write_opencode_mock_config(
        resume_dir.path(),
        proxy.port(),
        &session_provider,
        &session_model,
    )?;
    let opencode_log_path = resume_test_log_path("opencode-native-resume");
    let mut opencode_log = OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(&opencode_log_path)
        .with_context(|| {
            format!(
                "create OpenCode native resume log {}",
                opencode_log_path.display()
            )
        })?;
    writeln!(
        opencode_log,
        "binary={}\nsession={}\nproject={}\nconfig={}\nproxy={base_host}",
        launch.describe(),
        resume_session_id,
        project_dir.display(),
        opencode_config.display(),
    )?;
    opencode_log.flush()?;

    // `opencode run` is opencode's one-turn mode; the words that select the
    // session are the registry's (its recipe's `--prompt` is the TUI's, so
    // the turn is `run`'s positional message).
    let mut cmd = tokio::process::Command::new(&launch.program);
    cmd.args(&launch.prefix_args);
    cmd.arg("run")
        .args(
            acp_client_runs_scenario::resume_cells::launcher_selection_args(
                AgentSoftware::Opencode,
                &resume_session_id,
            )
            .map_err(|error| anyhow::anyhow!("render opencode's registry recipe: {error}"))?,
        )
        .arg("-m")
        .arg(format!("{session_provider}/{session_model}"))
        // Without this, a failing resume prints only opencode's opaque
        // `{"name":"UnknownError","message":"Unexpected server error. Check
        // server logs for details."}` envelope and the actual cause stays in a
        // log file inside the temp HOME that this test deletes on teardown.
        // Both streams are already redirected into `opencode_log`, so the
        // diagnosis lands in the artifact the failure message points at.
        .arg("--print-logs")
        .arg(RESUME_PROMPT)
        .env("HOME", &resume_home)
        .env("USERPROFILE", &resume_home)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_STATE_HOME", &xdg_state)
        // Resume from the canonical single-file `opencode.db` the writer produced;
        // without this the channel-suffixed store name (e.g. `opencode-stable.db`)
        // would leave the synthesized session invisible to the resuming binary.
        // Mirrors the production launcher (see `OpenCode::prepare_launch`).
        .env("OPENCODE_DISABLE_CHANNEL_DB", "1")
        .kill_on_drop(true)
        .stdout(std::process::Stdio::from(opencode_log.try_clone()?))
        .stderr(std::process::Stdio::from(opencode_log.try_clone()?));
    // cwd AND `$PWD`: `opencode` bootstraps an instance for `process.cwd()`
    // and a SECOND one for `$PWD`, and runs the turn in the latter.
    // See `ah_core::child_working_dir`.
    ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &project_dir);
    // Windows: `opencode run` reads piped stdin to EOF whenever stdin is not a
    // TTY (to support `echo prompt | opencode run`). This spawn leaves stdin
    // inheriting the test process's own stdin, which under the multi-threaded
    // nextest/`cargo test` harness is a non-TTY pipe whose write end stays open —
    // so opencode's stdin read never observes EOF and the process hangs right
    // after logging `init`, before resolving a provider or sending any request
    // (the mock proxy therefore sees 0 requests). Standalone in a terminal stdin
    // is a TTY, so opencode skips the read and the run proceeds — which is why
    // this reproduced only under the harness, never in isolation. Give opencode a
    // NUL stdin (immediate EOF, non-TTY) so it proceeds, mirroring the production
    // launcher, which sets stdin explicitly instead of inheriting the parent's
    // (`OpenCode::prepare_launch`). Gated to Windows so unix stays byte-identical.
    #[cfg(windows)]
    cmd.stdin(std::process::Stdio::null());
    for (key, value) in opencode_test_env(&opencode_config) {
        cmd.env(key, value);
    }

    let argv = assert_resumes_exact_id(
        AgentSoftware::Opencode,
        &command_argv(&cmd),
        &resume_session_id,
    )?;
    tracing::info!("Launching: {} {:?}", launch.describe(), argv);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            if let Err(e) = proxy.kill().await {
                tracing::warn!("Failed to kill proxy: {}", e);
            }
            orchestrator.cleanup().await?;
            anyhow::bail!("Failed to spawn OpenCode: {e}");
        }
    };

    // Phase 4: opencode resumes and streams the whole `opencode_resume.yaml`
    // conversation, so `run` does not terminate on its own. We only need proof
    // that a RESUMED LLM request carried the migrated history, so poll the
    // request log until some request contains the full AHR history (opencode may
    // emit a small-model title request first that does not), then stop opencode.
    let poll_budget = remaining_resume_phase_budget(resume_phase_started, "OpenCode")?
        .min(Duration::from_secs(150));
    let deadline = Instant::now() + poll_budget;
    let mut exit_status = None;
    let (verification_passed, detail) = loop {
        let (passed, detail) = verify_any_request_has_history(&request_log);
        if passed {
            break (true, detail);
        }
        if let Some(status) = child.try_wait().context("poll OpenCode resume process")? {
            exit_status = Some(status);
            // opencode exited; do a final read of whatever it logged.
            break verify_any_request_has_history(&request_log);
        }
        if Instant::now() >= deadline {
            break (false, detail);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    tracing::info!("OpenCode resume verification: {}", detail);

    let _ = child.kill().await;
    let status = child.wait().await.ok().or(exit_status);
    writeln!(
        opencode_log,
        "exit_status={status:?}\nverification={detail}"
    )?;
    opencode_log.flush()?;

    let log_size = opencode_log.metadata().map(|metadata| metadata.len()).unwrap_or(0);
    if let Err(e) = proxy.kill().await {
        tracing::warn!("Failed to kill proxy: {}", e);
    }
    orchestrator.cleanup().await.with_context(|| {
        format!(
            "clean up OpenCode resume orchestrator; log={} size={} bytes",
            opencode_log_path.display(),
            log_size,
        )
    })?;

    if !verification_passed {
        let _ = writeln!(
            std::io::stderr().lock(),
            "OpenCode native resume failed; log={} size={} bytes",
            opencode_log_path.display(),
            log_size,
        );
    }
    anyhow::ensure!(
        verification_passed,
        "No OpenCode resumed request contained the exact AHR-derived history: {detail}; \
         exit_status={status:?}; log={} size={} bytes",
        opencode_log_path.display(),
        log_size,
    );

    Ok(ResumedSession {
        import,
        argv,
        history_request: history_request_payload(&request_log)?,
    })
}

/// The `(providerID, modelID)` every message of the opencode store at
/// `db_path` names. A resuming opencode takes the model from the session's
/// messages, so the arm registers the mocked endpoint under it.
fn opencode_db_model(db_path: &Path) -> Result<(String, String)> {
    let conn = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("open {}", db_path.display()))?;
    let mut stmt = conn.prepare("SELECT data FROM message")?;
    let mut models = std::collections::BTreeSet::new();
    for data in stmt.query_map([], |row| row.get::<_, String>(0))? {
        let json: serde_json::Value = serde_json::from_str(&data?)?;
        let field = |name: &str| {
            json[name].as_str().or_else(|| json["model"][name].as_str()).map(str::to_string)
        };
        if let (Some(provider), Some(model)) = (field("providerID"), field("modelID")) {
            models.insert((provider, model));
        }
    }
    anyhow::ensure!(
        models.len() == 1,
        "the imported opencode session names {models:?}, not exactly one model"
    );
    Ok(models.into_iter().next().expect("one model"))
}

/// An opencode configuration whose only reachable provider is the mocked
/// endpoint, registered as `provider`/`model` (the pair the imported session
/// names), so the resumed history can reach nothing else. Every other
/// built-in provider is disabled.
fn write_opencode_mock_config(
    dir: &Path,
    proxy_port: u16,
    provider: &str,
    model: &str,
) -> Result<PathBuf> {
    let disabled: Vec<&str> = ["anthropic", "openai", "google"]
        .into_iter()
        .filter(|name| *name != provider)
        .collect();
    let config = serde_json::json!({
        "$schema": "https://opencode.ai/config.json",
        "provider": {
            provider: {
                "name": "Mocked LLM",
                "npm": "@ai-sdk/openai-compatible",
                "options": {
                    "baseURL": format!("http://localhost:{proxy_port}/v1"),
                    "apiKey": MOCK_LLM_KEY,
                },
                "models": {
                    model: {
                        "id": "gpt-4",
                        "tool_call": true,
                        "limit": { "context": 128000, "output": 4096 },
                    },
                },
            },
        },
        "model": format!("{provider}/{model}"),
        "small_model": format!("{provider}/{model}"),
        "lsp": false,
        "disabled_providers": disabled,
    });
    let path = dir.join("opencode-mock-llm.jsonc");
    std::fs::write(&path, serde_json::to_string_pretty(&config)?)
        .with_context(|| format!("write {}", path.display()))?;
    Ok(path)
}

/// Scan EVERY request payload in `log_path` and return `(true, …)` if any of
/// them carries the full AHR history (all [`REQUIRED_HISTORY_MARKERS`] plus tool
/// history and a user+assistant conversation). Unlike
/// [`verify_request_log_has_history`], which inspects only the first request,
/// this tolerates opencode's leading small-model "title" request that does not
/// replay the migrated conversation.
fn verify_any_request_has_history(log_path: &Path) -> (bool, String) {
    let Ok(log_content) = std::fs::read_to_string(log_path) else {
        return (false, "Request log file does not exist".to_string());
    };
    if log_content.is_empty() {
        return (false, "Request log is empty".to_string());
    }

    let mut request_count = 0usize;
    let mut best_detail = String::from("no request carried the full history");
    let stream = serde_json::Deserializer::from_str(&log_content).into_iter::<serde_json::Value>();
    for value in stream.flatten() {
        if value.get("type").and_then(serde_json::Value::as_str) != Some("request") {
            continue;
        }
        let Some(payload) = value
            .get("request")
            .or_else(|| value.get("payload"))
            .or_else(|| value.get("body"))
        else {
            continue;
        };
        request_count += 1;
        let request_text = match serde_json::to_string(payload) {
            Ok(text) => text,
            Err(_) => continue,
        };

        let missing_markers = REQUIRED_HISTORY_MARKERS
            .iter()
            .copied()
            .filter(|marker| !request_text.contains(marker))
            .collect::<Vec<_>>();
        let has_tool_history = request_text.contains("tool_use")
            || request_text.contains("tool_result")
            || request_text.contains("function_call")
            || request_text.contains("local_shell_call")
            || request_text.contains("Bash")
            || request_text.contains("Read")
            || request_text.contains("Write")
            || request_text.contains("bash")
            || request_text.contains("read");
        let has_user_role = request_text.contains("\"role\":\"user\"")
            || request_text.contains("\"role\": \"user\"");
        let has_assistant_role = request_text.contains("\"role\":\"assistant\"")
            || request_text.contains("\"role\": \"assistant\"");

        if missing_markers.is_empty() && has_tool_history && has_user_role && has_assistant_role {
            return (
                true,
                format!("request #{request_count} carried the full AHR history"),
            );
        }
        best_detail = format!(
            "request #{request_count}: missing_markers={missing_markers:?}, tool_history={has_tool_history}, user={has_user_role}, assistant={has_assistant_role}"
        );
    }

    (
        false,
        format!("{request_count} request(s) logged; {best_detail}"),
    )
}

/// M7 resume matrix for Claude Code — one sub-test per version listed in
/// `AH_INSTALLED_CLAUDE_CODE_VERSIONS`, or a single `fallback` sub-test when
/// the env var is unset. See `build.rs`. The generated tests reach back
/// through `super::` so no bulk import is needed here.
mod resume_from_ahr_claude_code {
    include!(concat!(env!("OUT_DIR"), "/claude_code_resume_matrix.rs"));
}

/// M7 resume matrix for Codex — one sub-test per version listed in
/// `AH_INSTALLED_CODEX_VERSIONS`, or a single `fallback` sub-test when the
/// env var is unset. See `build.rs`.
mod resume_from_ahr_codex {
    include!(concat!(env!("OUT_DIR"), "/codex_resume_matrix.rs"));
}

/// SW1 resume matrix for Goose — one sub-test per version listed in
/// `AH_INSTALLED_GOOSE_VERSIONS`, or a single `fallback` sub-test when the env
/// var is unset. See `build.rs`. Replaces the M8 `resume_from_ahr_goose_gap`
/// with real per-version resume coverage.
mod resume_from_ahr_goose {
    include!(concat!(env!("OUT_DIR"), "/goose_resume_matrix.rs"));
}

/// SW2 resume matrix for OpenCode — one sub-test per version listed in
/// `AH_INSTALLED_OPENCODE_VERSIONS`, or a single `fallback` sub-test when the
/// env var is unset. See `build.rs`. Replaces the M8 `resume_from_ahr_opencode_gap`
/// with real per-version resume coverage.
mod resume_from_ahr_opencode {
    include!(concat!(env!("OUT_DIR"), "/opencode_resume_matrix.rs"));
}

// ---------------------------------------------------------------------------
// Agent-Test-Matrix-Completion M8 — resume-arm gaps (EXPLICIT, never silent)
// ---------------------------------------------------------------------------
//
// The resume arm resumes an agent from a NATIVE session file synthesized from an
// AHR recording (see the file header). It therefore covers only agents whose
// native session format the resume arm can WRITE:
//
//   * claude-code — JSONL   (per-version matrix `resume_from_ahr_claude_code`)
//   * codex       — rollout JSONL (per-version matrix `resume_from_ahr_codex`)
//   * grok        — chat_history.jsonl (`e2e_grok_resume_from_checkpoint`)
//
// Those three cover the LATEST installed version already (the claude/codex
// per-version matrices generate a sub-test for every install incl. the newest;
// pinning a single latest install yields exactly the `v<latest>` sub-test).
//
// goose (SW1), opencode (SW2), gemini (SW3), and qwen (SW4) now HAVE
// resume-capable native session writers, each covered by a per-version
// `resume_from_ahr_{goose,opencode,gemini,qwen}` matrix above. (SW3 empirically
// corrected the earlier "gemini has no native session" claim: gemini's
// auto-session `~/.gemini/tmp/<projId>/chats/session-*.jsonl` — a
// `ConversationRecord` JSONL with `toolCalls[]` — is resumable WITH tool calls
// via `gemini --resume <session-id>`, because `convertSessionToClientHistory`
// rebuilds the `functionCall`/`functionResponse` parts from `toolCalls[]`. SW4
// STEP-0 corrected the "qwen == gemini fork, same format" assumption: qwen
// DIVERGED into a claude-code-style parentUuid JSONL at
// `~/.qwen/projects/<sanitize(cwd)>/chats/<sessionId>.jsonl`, resumed BY SESSION
// ID via `qwen -r <sessionId>` — see `ah_agents::qwen_session`.)
// The remaining M8 "other-matrix" agent still has NO resume-capable native
// session writer:
//
//   * copilot — persists no recoverable native session-event file at all
//               (closed-source; only assessable via a credentialed run).
//
// Building such writers is an explicit M8 NON-GOAL. Rather than silently drop
// these agents, each records an EXPLICIT `ci_skip_tracker` gap below so the
// coverage state is reviewable. If a native session-format writer later lands for
// one of these agents, replace its gap test with a per-version resume matrix
// (mirroring the claude/codex arms in `build.rs`).

/// Report an explicit resume-arm coverage gap for `agent` with `reason`, in
/// the CI skip tracker and the test's log, and fail: a gap is never a pass
/// (`specs/Agent-Session-Supervision.md` §14: "gaps are reported but cannot
/// pass").
fn record_resume_arm_gap(agent: &str, reason: &str) -> Result<()> {
    let test_name = ci_skip_tracker::current_test_name();
    let full = format!(
        "resume_from_ahr {agent}: {reason} Building a native session-format writer for the \
         resume arm is an explicit Agent-Test-Matrix-Completion M8 non-goal; reported as an \
         EXPLICIT gap, which fails."
    );
    tracing::warn!(test = %test_name, reason = %full, "M8 resume-arm gap");
    ci_skip_tracker::record_skipped_test(&test_name, &full);
    let log_path = resume_test_log_path(&format!("resume-arm-gap-{agent}"));
    std::fs::write(&log_path, &full).with_context(|| format!("write {}", log_path.display()))?;
    anyhow::bail!("GAP {full}; {}", resume_test_log_hint(&log_path))
}

// Agent-Session-Scheme-Support SW1 removed the goose resume-arm gap: goose now
// synthesizes a native SQLite `sessions.db` via `GooseSessionWriter` and a real
// goose binary resumes from it. See the per-version `resume_from_ahr_goose`
// matrix above (mirrors the claude/codex resume arms).

// Agent-Session-Scheme-Support SW2 removed the opencode resume-arm gap: the
// production `ah session resume-ahr` writes a native SQLite `opencode.db`
// through `OpenCodeSessionWriter` (into the empty store the installed binary
// migrates itself) and a real opencode binary resumes from it. See the
// per-version `resume_from_ahr_opencode` matrix above.

// ---------------------------------------------------------------------------
// AHR -> Gemini auto-session (`ConversationRecord` JSONL) conversion + resume (SW3)
// ---------------------------------------------------------------------------

/// Assert the synthesized gemini `session-*.jsonl` embeds every required AHR
/// history marker so the resumed request cannot pass by chance.
fn assert_gemini_session_contains_required_history(path: &Path) {
    let content = std::fs::read_to_string(path).expect("read synthesized gemini session file");
    let missing = REQUIRED_HISTORY_MARKERS
        .iter()
        .copied()
        .filter(|marker| !content.contains(marker))
        .collect::<Vec<_>>();
    assert!(
        missing.is_empty(),
        "Synthesized gemini session file is missing required AHR history markers: {missing:?}"
    );
}

/// Seed `<home>/.gemini/settings.json` so real gemini starts non-interactively
/// (auth preselected, onboarding/update nags off, folder-trust disabled).
fn write_gemini_resume_settings(home: &Path) -> Result<()> {
    let gemini_dir = home.join(".gemini");
    std::fs::create_dir_all(&gemini_dir).context("create resume .gemini dir")?;
    let settings = serde_json::json!({
        "general": {"disableAutoUpdate": true, "disableUpdateNag": true},
        "ide": {"enabled": false, "hasSeenNudge": true},
        "ui": {"hideTips": true},
        "security": {
            "auth": {"selectedType": "gemini-api-key"},
            "folderTrust": {"enabled": false}
        }
    });
    std::fs::write(
        gemini_dir.join("settings.json"),
        serde_json::to_string_pretty(&settings)?,
    )
    .context("write resume .gemini/settings.json")?;
    Ok(())
}

/// SW3 fallback entry point: resolve `gemini` via `which::which` when
/// `AH_INSTALLED_GEMINI_VERSIONS` is unset at build time (tracked as a soft skip).
#[allow(dead_code)]
async fn run_resume_from_ahr_gemini_via_which(env_var: &str) -> Result<()> {
    let test_name = ci_skip_tracker::current_test_name();
    let reason = format!(
        "{env_var} not set — resume_from_ahr_gemini matrix degraded to a \
         single `which::which(\"gemini\")` fallback. Populate \
         AH_INSTALLED_GEMINI_VERSIONS via the DIY / Nix dev shell to run the \
         full per-version matrix."
    );
    tracing::warn!(test = %test_name, reason = %reason, "SW3 fallback");
    ci_skip_tracker::record_skipped_test(&test_name, &reason);

    assert_agent_binary("gemini");
    let binary = which::which("gemini").context("gemini binary not on PATH")?;
    run_resume_from_ahr_gemini_impl(
        acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch::native(binary),
        None,
        None,
    )
    .await
    .map(drop)
}

/// SW3 per-install entry point for Gemini. Resolves the versioned binary and
/// drives the same resume assertion as the fallback path.
#[allow(dead_code)]
async fn run_resume_from_ahr_gemini_for_install(version: &str, install_dir: &str) -> Result<()> {
    let install_path = PathBuf::from(install_dir);
    let launch = acp_client_runs_scenario::version_matrix::resolve_agent_launch_in_install(
        &install_path,
        "gemini",
    )?;
    let archive_dir =
        acp_client_runs_scenario::version_matrix::require_agent_archive_dir("gemini", version)?;
    run_resume_from_ahr_gemini_impl(launch, Some(version.to_string()), Some(archive_dir))
        .await
        .map(drop)
}

/// Level 3 test body (SW3): record a session via AHR, synthesize a native gemini
/// auto-session (`ConversationRecord` JSONL) via [`GeminiSessionWriter`], resume
/// the real gemini binary from it non-interactively via `--resume <id>`, and
/// verify a resumed LLM request contains the original conversation history.
///
/// STEP-0 empirical finding (see the SW3 status log): gemini reconstructs the
/// `functionCall`/`functionResponse` history from the auto-session `toolCalls[]`
/// (`convertSessionToClientHistory`), so native session-ID resume preserves tool
/// calls — the interactive-only named checkpoint is not needed.
async fn run_resume_from_ahr_gemini_impl(
    launch: acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch,
    version: Option<String>,
    archive_dir: Option<PathBuf>,
) -> Result<ResumedSession> {
    init();
    let resume_phase_started = Instant::now();
    log_resume_arm("gemini", &launch, &version, &archive_dir);
    let _ = assert_mock_agent_binary();

    // Phase 1: record a session via REST server + mock-agent.
    let (ahr_events, _capture_dir, ahr_path) =
        record_ahr_session_within_phase_budget("claude_code_all_events.yaml", resume_phase_started)
            .await?;
    tracing::info!("Phase 1 complete: {} AHR events captured", ahr_events.len());
    let ahr_path = interrupted_turn_fixture(&ahr_path)?;

    // Phase 2: the production import of the AHR as a gemini auto-session.
    let resume_dir = tempfile::tempdir()?;
    let resume_home = resume_dir.path().join("home");
    std::fs::create_dir_all(&resume_home)?;
    let project_dir = resume_dir.path().join("project");
    std::fs::create_dir_all(&project_dir)?;
    init_git_repo(&project_dir)?;
    write_gemini_resume_settings(&resume_home)?;

    // Register the project in Gemini's isolated HOME; the import writes the
    // record in the exact chats directory scanned by `--resume <session-id>`.
    let resume_session_id = Uuid::new_v4().to_string();
    let session_path =
        prepare_gemini_session_path(&resume_home, &project_dir, &resume_session_id, Utc::now())?;
    std::fs::create_dir_all(session_path.parent().context("Gemini session path parent")?)?;
    let import = import_ahr_through_production(ImportRequest {
        ahr: &ahr_path,
        agent: "gemini",
        home: &resume_home,
        env: Vec::new(),
        cwd: &project_dir,
        session_id: Some(resume_session_id.clone()),
        output: Some(session_path.clone()),
        target_version: version.clone(),
    })
    .await?;
    let resume_session_id = import.native_session_id.clone();
    assert_gemini_session_contains_required_history(&session_path);

    tracing::info!(
        "Wrote gemini session file: {} ({} bytes, session id {})",
        session_path.display(),
        std::fs::metadata(&session_path)?.len(),
        resume_session_id,
    );

    // Phase 3: start the LLM mock proxy and resume gemini.
    let resume_scenario_path = resume_scenarios_dir().join("gemini_resume.yaml");
    if !resume_scenario_path.exists() {
        anyhow::bail!(
            "Resume scenario not found: {}",
            resume_scenario_path.display()
        );
    }

    let request_log = resume_dir.path().join("captured-requests.jsonl");

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(resume_dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));

    let proxy = orchestrator
        .spawn_proxy_for_agent_with_options(
            &resume_scenario_path,
            0,
            AgentType::Gemini,
            None,
            Some(request_log.as_path()),
        )
        .await?;

    tracing::info!(
        "Proxy started on port {} (PID: {})",
        proxy.port(),
        proxy.pid()
    );

    // Gemini speaks its native `generateContent` protocol; GOOGLE_GEMINI_BASE_URL
    // overrides the base host (no `/v1` suffix). See the record-arm native-TUI
    // harness wiring.
    let base_url = format!("http://127.0.0.1:{}", proxy.port());

    let gemini_log_path = resume_test_log_path("gemini-native-resume");
    let mut gemini_log = std::fs::File::create(&gemini_log_path)?;
    writeln!(
        gemini_log,
        "binary={}\nhome={}\nproject={}\nsession_id={}\nsession_file={}\n",
        launch.describe(),
        resume_home.display(),
        project_dir.display(),
        resume_session_id,
        session_path.display(),
    )?;
    let gemini_stdout = gemini_log.try_clone()?;

    // The registry's recipe (approval `yolo`, the session id, the mocked
    // endpoint's key), then gemini's one-turn `-p`.
    let rendered = registry_resume_launch(
        AgentSoftware::Gemini,
        &resume_session_id,
        &project_dir,
        &acp_client_runs_scenario::resume_cells::ResumeSettings {
            approval: Some(ah_recovery_capability::PolicySetting::Native {
                value: "yolo".to_string(),
            }),
            ..Default::default()
        },
    )?;
    let mut cmd = tokio::process::Command::new(&launch.program);
    cmd.args(&launch.prefix_args);
    apply_rendered_launch(&mut cmd, &rendered);
    cmd.arg("--skip-trust")
        .arg("-o")
        .arg("text")
        .arg("-p")
        .arg(RESUME_PROMPT)
        .env("HOME", &resume_home)
        .env("USERPROFILE", &resume_home)
        .env("GOOGLE_GEMINI_BASE_URL", &base_url)
        .kill_on_drop(true)
        .stdout(std::process::Stdio::from(gemini_stdout))
        .stderr(std::process::Stdio::from(gemini_log));
    // cwd AND `$PWD`: gemini-cli is a Node CLI and can resolve its project
    // root from `$PWD`. See `ah_core::child_working_dir`.
    ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &project_dir);

    let argv = assert_resumes_exact_id(
        AgentSoftware::Gemini,
        &command_argv(&cmd),
        &resume_session_id,
    )?;
    tracing::info!(
        "Launching: {} {:?} (output: {})",
        launch.describe(),
        argv,
        gemini_log_path.display(),
    );

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            if let Err(e) = proxy.kill().await {
                tracing::warn!("Failed to kill proxy: {}", e);
            }
            orchestrator.cleanup().await?;
            anyhow::bail!(
                "Failed to spawn Gemini: {e}; output log: {}",
                gemini_log_path.display()
            );
        }
    };

    // Phase 4: gemini resumes and issues its first LLM request carrying the
    // migrated history. Poll the request log until some request contains the full
    // AHR history, then stop gemini (it may keep the process alive after the
    // turn).
    let poll_budget = remaining_resume_phase_budget(resume_phase_started, "Gemini")?
        .min(Duration::from_secs(150));
    let deadline = Instant::now() + poll_budget;
    let (verification_passed, detail) = loop {
        let (passed, detail) = verify_any_request_has_history(&request_log);
        if passed {
            break (true, detail);
        }
        if child.try_wait().ok().flatten().is_some() {
            break verify_any_request_has_history(&request_log);
        }
        if Instant::now() >= deadline {
            break (false, detail);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    tracing::info!("Gemini resume verification: {}", detail);

    let _ = child.kill().await;
    let _ = child.wait().await;
    if let Err(e) = proxy.kill().await {
        tracing::warn!("Failed to kill proxy: {}", e);
    }
    orchestrator.cleanup().await?;

    if !verification_passed {
        let log_size = std::fs::metadata(&gemini_log_path).map(|m| m.len()).unwrap_or_default();
        anyhow::bail!(
            "No Gemini resumed request contained the exact AHR-derived history: {detail}; \
             Gemini output: {} ({log_size} bytes)",
            gemini_log_path.display()
        );
    }

    Ok(ResumedSession {
        import,
        argv,
        history_request: history_request_payload(&request_log)?,
    })
}

/// SW3 resume matrix for Gemini — one sub-test per version listed in
/// `AH_INSTALLED_GEMINI_VERSIONS`, or a single `fallback` sub-test when the env
/// var is unset. See `build.rs`. Replaces the M8 `resume_from_ahr_gemini_gap`
/// with real per-version resume coverage: gemini synthesizes a native
/// auto-session (`ConversationRecord` JSONL) via `GeminiSessionWriter` and a real
/// gemini binary resumes from it non-interactively via `--resume <session-id>`.
mod resume_from_ahr_gemini {
    include!(concat!(env!("OUT_DIR"), "/gemini_resume_matrix.rs"));
}

// ---------------------------------------------------------------------------
// AHR -> Qwen native session (parentUuid record log) conversion + resume (SW4)
// ---------------------------------------------------------------------------
//
// SW4 STEP-0 empirically established that qwen (a Gemini CLI fork) DIVERGED from
// gemini's on-disk scheme. Both in-window releases (0.16.0 oldest, 0.19.9
// newest) persist a claude-code-style parentUuid JSONL record log at
// `~/.qwen/projects/<sanitize(cwd)>/chats/<sessionId>.jsonl` and RESUME BY
// SESSION ID via `qwen -r <sessionId>` (NOT gemini's `--session-file`). Qwen
// drives an OpenAI-compatible backend, so the resumed history is replayed as
// OpenAI `messages[]`. Verified by writing a synthesized `<sessionId>.jsonl` and
// resuming with `qwen -r`: the first LLM request carried the full history (all
// markers + tool call/result + user/assistant/tool roles) on BOTH 0.16.0 and
// 0.19.9. See `ah_agents::qwen_session::QwenSessionWriter`.

/// Assert the synthesized qwen `<sessionId>.jsonl` embeds every required AHR
/// history marker so the resumed request cannot pass by chance.
fn assert_qwen_session_contains_required_history(path: &Path) {
    let content = std::fs::read_to_string(path).expect("read synthesized qwen session file");
    let missing = REQUIRED_HISTORY_MARKERS
        .iter()
        .copied()
        .filter(|marker| !content.contains(marker))
        .collect::<Vec<_>>();
    assert!(
        missing.is_empty(),
        "Synthesized qwen session file is missing required AHR history markers: {missing:?}"
    );
}

/// Seed `<home>/.qwen/settings.json` so real qwen starts non-interactively
/// (openai auth preselected, telemetry/nags off, yolo tool approval).
fn write_qwen_resume_settings(home: &Path) -> Result<()> {
    let qwen_dir = home.join(".qwen");
    std::fs::create_dir_all(&qwen_dir).context("create resume .qwen dir")?;
    let settings = serde_json::json!({
        "privacy": {"usageStatisticsEnabled": false},
        "telemetry": {"enabled": false},
        "ui": {"hideTips": true},
        "ide": {"enabled": false, "hasSeenNudge": true},
        "tools": {"approvalMode": "yolo"},
        "security": {
            "auth": {"selectedType": "openai"},
            "folderTrust": {"enabled": false}
        }
    });
    std::fs::write(
        qwen_dir.join("settings.json"),
        serde_json::to_string_pretty(&settings)?,
    )
    .context("write resume .qwen/settings.json")?;
    Ok(())
}

/// Compute qwen's per-project chats dir under `home` for `project_cwd`:
/// `~/.qwen/projects/<sanitize(project_cwd)>/chats` (qwen's `sanitizeCwd`
/// replaces every non-alphanumeric char with `-`, identical to claude-code's
/// `encode_project_path`).
fn qwen_project_chats_dir(home: &Path, project_cwd: &Path) -> PathBuf {
    let encoded: String = project_cwd
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    home.join(".qwen").join("projects").join(encoded).join("chats")
}

/// SW4 fallback entry point: resolve `qwen` via `which::which` when
/// `AH_INSTALLED_QWEN_VERSIONS` is unset at build time (tracked as a soft skip).
#[allow(dead_code)]
async fn run_resume_from_ahr_qwen_via_which(env_var: &str) -> Result<()> {
    let test_name = ci_skip_tracker::current_test_name();
    let reason = format!(
        "{env_var} not set — resume_from_ahr_qwen matrix degraded to a \
         single `which::which(\"qwen\")` fallback. Populate \
         AH_INSTALLED_QWEN_VERSIONS via the DIY / Nix dev shell to run the \
         full per-version matrix."
    );
    tracing::warn!(test = %test_name, reason = %reason, "SW4 fallback");
    ci_skip_tracker::record_skipped_test(&test_name, &reason);

    assert_agent_binary("qwen");
    let binary = which::which("qwen").context("qwen binary not on PATH")?;
    run_resume_from_ahr_qwen_impl(
        acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch::native(binary),
        None,
        None,
    )
    .await
    .map(drop)
}

/// SW4 per-install entry point for Qwen. Resolves the versioned binary and
/// drives the same resume assertion as the fallback path.
#[allow(dead_code)]
async fn run_resume_from_ahr_qwen_for_install(version: &str, install_dir: &str) -> Result<()> {
    let install_path = PathBuf::from(install_dir);
    let launch = acp_client_runs_scenario::version_matrix::resolve_agent_launch_in_install(
        &install_path,
        "qwen",
    )?;
    let archive_dir =
        acp_client_runs_scenario::version_matrix::require_agent_archive_dir("qwen", version)?;
    run_resume_from_ahr_qwen_impl(launch, Some(version.to_string()), Some(archive_dir))
        .await
        .map(drop)
}

/// Level 3 test body (SW4): record a session via AHR, synthesize a native qwen
/// record log (`<sessionId>.jsonl`) via [`QwenSessionWriter`], resume the real
/// qwen binary from it BY SESSION ID via `qwen -r <sessionId>` against the mock
/// proxy, and verify a resumed LLM request contains the original conversation
/// history.
///
/// STEP-0 empirical finding (see the SW4 status log): qwen DIVERGED from gemini —
/// it stores a claude-code-style parentUuid JSONL at
/// `~/.qwen/projects/<sanitize(cwd)>/chats/<sessionId>.jsonl` and resumes by
/// session ID (`-r`), NOT via `--session-file`; it also speaks OpenAI
/// chat-completions (not gemini `generateContent`).
async fn run_resume_from_ahr_qwen_impl(
    launch: acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch,
    version: Option<String>,
    archive_dir: Option<PathBuf>,
) -> Result<ResumedSession> {
    init();
    let resume_phase_started = Instant::now();
    log_resume_arm("qwen", &launch, &version, &archive_dir);
    let _ = assert_mock_agent_binary();

    // Phase 1: record a session via REST server + mock-agent.
    let (ahr_events, _capture_dir, ahr_path) =
        record_ahr_session_within_phase_budget("claude_code_all_events.yaml", resume_phase_started)
            .await?;
    tracing::info!("Phase 1 complete: {} AHR events captured", ahr_events.len());
    let ahr_path = interrupted_turn_fixture(&ahr_path)?;

    // Phase 2: the production import of the AHR as a qwen native record log.
    let resume_dir = tempfile::tempdir()?;
    let resume_home = resume_dir.path().join("home");
    std::fs::create_dir_all(&resume_home)?;
    let project_dir = resume_dir.path().join("project");
    std::fs::create_dir_all(&project_dir)?;
    init_git_repo(&project_dir)?;
    write_qwen_resume_settings(&resume_home)?;

    // qwen validates `-r <id>` as a UUID and names the file `<sessionId>.jsonl`.
    let resume_session_id = Uuid::new_v4().to_string();
    // qwen discovers the session by scanning the chats dir for the CANONICAL
    // (`fs::realpath`) project cwd — macOS `/tmp` is a symlink to `/private/tmp`,
    // and qwen sanitizes the resolved path. On Windows `std::fs::canonicalize`
    // returns an extended-length `\\?\` verbatim path, but qwen (Node) reports
    // `process.cwd()` WITHOUT that prefix, so its sanitized chats-dir name would
    // never match ours; `dunce::canonicalize` returns the non-verbatim form the
    // agent actually encodes (same fix as `claude_code_project_path`).
    let canonical_project =
        dunce::canonicalize(&project_dir).unwrap_or_else(|_| project_dir.clone());
    // qwen resumes BY SESSION ID (`-r <id>`), discovering the file by scanning
    // `~/.qwen/projects/<sanitize(cwd)>/chats/`, so the import writes it there,
    // named `<sessionId>.jsonl`.
    let chats_dir = qwen_project_chats_dir(&resume_home, &canonical_project);
    std::fs::create_dir_all(&chats_dir)?;
    let session_path = chats_dir.join(format!("{resume_session_id}.jsonl"));
    let import = import_ahr_through_production(ImportRequest {
        ahr: &ahr_path,
        agent: "qwen",
        home: &resume_home,
        env: Vec::new(),
        cwd: &canonical_project,
        session_id: Some(resume_session_id.clone()),
        output: Some(session_path.clone()),
        target_version: version.clone(),
    })
    .await?;
    let resume_session_id = import.native_session_id.clone();
    assert_qwen_session_contains_required_history(&session_path);

    tracing::info!(
        "Wrote qwen session file: {} ({} bytes, session id {})",
        session_path.display(),
        std::fs::metadata(&session_path)?.len(),
        resume_session_id,
    );

    // Phase 3: start the LLM mock proxy and resume qwen.
    let resume_scenario_path = resume_scenarios_dir().join("qwen_resume.yaml");
    if !resume_scenario_path.exists() {
        anyhow::bail!(
            "Resume scenario not found: {}",
            resume_scenario_path.display()
        );
    }

    let request_log = resume_dir.path().join("captured-requests.jsonl");

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(resume_dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));

    let proxy = orchestrator
        .spawn_proxy_for_agent_with_options(
            &resume_scenario_path,
            0,
            AgentType::Qwen,
            None,
            Some(request_log.as_path()),
        )
        .await?;

    tracing::info!(
        "Proxy started on port {} (PID: {})",
        proxy.port(),
        proxy.pid()
    );

    // Qwen speaks the OpenAI chat-completions wire; the mock proxy serves
    // `/v1/chat/completions`, so the base URL handed to qwen MUST include `/v1`.
    let base_url = format!("http://127.0.0.1:{}/v1", proxy.port());

    // The registry's recipe (model, approval `yolo`, the session id, the
    // mocked endpoint's key), then qwen's own provider options and one-turn
    // `-p`.
    let rendered = registry_resume_launch(
        AgentSoftware::Qwen,
        &resume_session_id,
        &canonical_project,
        &acp_client_runs_scenario::resume_cells::ResumeSettings {
            model: Some("qwen-max".to_string()),
            approval: Some(ah_recovery_capability::PolicySetting::Native {
                value: "yolo".to_string(),
            }),
            ..Default::default()
        },
    )?;
    let mut cmd = tokio::process::Command::new(&launch.program);
    cmd.args(&launch.prefix_args);
    apply_rendered_launch(&mut cmd, &rendered);
    cmd.arg("--chat-recording")
        .arg("--auth-type")
        .arg("openai")
        .arg("--openai-base-url")
        .arg(&base_url)
        .arg("--openai-api-key")
        .arg(MOCK_LLM_KEY)
        .arg("-o")
        .arg("text")
        .arg("-p")
        .arg(RESUME_PROMPT)
        .env("HOME", &resume_home)
        .env("USERPROFILE", &resume_home)
        .env("OPENAI_BASE_URL", &base_url)
        .env("QWEN_CODE_NO_RELAUNCH", "true")
        .env("QWEN_CODE_SUPPRESS_YOLO_WARNING", "1")
        .kill_on_drop(true)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // cwd AND `$PWD`: qwen-code is a Node CLI (a gemini-cli fork) and can
    // resolve its project root from `$PWD`. See `ah_core::child_working_dir`.
    ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &project_dir);

    let argv =
        assert_resumes_exact_id(AgentSoftware::Qwen, &command_argv(&cmd), &resume_session_id)?;
    tracing::info!("Launching: {} {:?}", launch.describe(), argv);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            if let Err(e) = proxy.kill().await {
                tracing::warn!("Failed to kill proxy: {}", e);
            }
            orchestrator.cleanup().await?;
            anyhow::bail!("Failed to spawn Qwen: {e}");
        }
    };

    // Phase 4: qwen resumes and issues its first LLM request carrying the
    // migrated history. Poll the request log until some request contains the full
    // AHR history, then stop qwen.
    let poll_budget =
        remaining_resume_phase_budget(resume_phase_started, "Qwen")?.min(Duration::from_secs(150));
    let deadline = Instant::now() + poll_budget;
    let (verification_passed, detail) = loop {
        let (passed, detail) = verify_any_request_has_history(&request_log);
        if passed {
            break (true, detail);
        }
        if child.try_wait().ok().flatten().is_some() {
            break verify_any_request_has_history(&request_log);
        }
        if Instant::now() >= deadline {
            break (false, detail);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    tracing::info!("Qwen resume verification: {}", detail);

    let _ = child.kill().await;
    let _ = child.wait().await;
    if let Err(e) = proxy.kill().await {
        tracing::warn!("Failed to kill proxy: {}", e);
    }
    orchestrator.cleanup().await?;

    anyhow::ensure!(
        verification_passed,
        "No Qwen resumed request contained the exact AHR-derived history: {detail}"
    );

    Ok(ResumedSession {
        import,
        argv,
        history_request: history_request_payload(&request_log)?,
    })
}

/// SW4 resume matrix for Qwen — one sub-test per version listed in
/// `AH_INSTALLED_QWEN_VERSIONS`, or a single `fallback` sub-test when the env
/// var is unset. See `build.rs`. Replaces the M8 `resume_from_ahr_qwen_gap` with
/// real per-version resume coverage: qwen synthesizes a native parentUuid record
/// log via `QwenSessionWriter` and a real qwen binary resumes from it by session
/// id via `qwen -r <sessionId>`.
mod resume_from_ahr_qwen {
    include!(concat!(env!("OUT_DIR"), "/qwen_resume_matrix.rs"));
}

/// M8 resume-arm GAP: copilot persists no recoverable native session-event file.
#[tokio::test(flavor = "multi_thread")]
async fn resume_from_ahr_copilot_gap() -> Result<()> {
    init();
    record_resume_arm_gap(
        "copilot",
        "resume arm needs a native session file; copilot has none — see M8 non-goals.",
    )
}

// ---------------------------------------------------------------------------
// Resume Grok Build from AHR (the native import into $GROK_HOME)
// ---------------------------------------------------------------------------

/// The marker of the session Grok creates itself beside the imported one
/// (`grok_native_other_session.yaml`, whose user input is
/// [`GROK_OTHER_SESSION_PROMPT`]): it must never reach the resumed request.
const GROK_OTHER_SESSION_MARKER: &str = "GROK-OTHER-SESSION-5d2e";
/// The prompt of that session, which the scenario answers.
const GROK_OTHER_SESSION_PROMPT: &str = "GROK-OTHER-SESSION-5d2e: reply with one short sentence.";

/// One row of Grok's shared search index (`session_docs`), every column.
type GrokIndexRow = (String, String, i64, String, String, String, i64);

/// Every row of Grok's search index at `index`, by session id.
fn grok_index_rows(index: &Path) -> Result<Vec<GrokIndexRow>> {
    let connection =
        Connection::open(index).with_context(|| format!("open {}", index.display()))?;
    let mut statement = connection.prepare(
        "SELECT session_id, cwd, updated_at, title, content, content_hash, last_indexed_offset \
         FROM session_docs ORDER BY session_id",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// `grok` (the probed binary) in the cell's isolated home and `GROK_HOME`
/// against the mocked endpoint `base_url`, in `project`.
fn grok_mock_command(
    launch: &acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch,
    home: &Path,
    grok_home: &Path,
    base_url: &str,
    project: &Path,
) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(&launch.program);
    cmd.args(&launch.prefix_args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("GROK_HOME", grok_home)
        .env("GROK_CLI_CHAT_PROXY_BASE_URL", base_url)
        .env("GROK_API_BASE_URL", base_url)
        .env("GROK_MODELS_BASE_URL", base_url)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // cwd AND `$PWD`. See `ah_core::child_working_dir`.
    ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, project);
    cmd
}

/// Run one grok command to its exit within `budget`, failing on a non-zero
/// exit with its output.
async fn run_grok_to_exit(
    mut cmd: tokio::process::Command,
    what: &str,
    budget: Duration,
) -> Result<std::process::Output> {
    let output = tokio::time::timeout(budget, cmd.output())
        .await
        .with_context(|| format!("grok ({what}) did not exit within {budget:?}"))?
        .with_context(|| format!("spawn grok ({what})"))?;
    anyhow::ensure!(
        output.status.success(),
        "grok ({what}) exited {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        bounded_output_excerpt(&String::from_utf8_lossy(&output.stdout)),
        bounded_output_excerpt(&String::from_utf8_lossy(&output.stderr)),
    );
    Ok(output)
}

/// The Grok Build arm of the native resume history matrix.
///
/// 1. Record an AHR session (mock-agent through the REST server).
/// 2. Have the real grok create a session of its own in the cell's
///    `GROK_HOME` and working directory against the mocked LLM
///    (`grok_native_other_session.yaml`), and index it (`grok sessions
///    search`), so the shared search index holds another session's row.
/// 3. Import the AHR through the production `ah session resume-ahr --agent
///    grok --no-launch --target-version <probed>`, which installs the session
///    in `GROK_HOME` (§7.3 `native`): its directory, and its row in the
///    index. The other session's row must be exactly as it was.
/// 4. Resume the imported id with the registry's recipe plus grok's one-turn
///    `-p`, and require the first resumed request to carry the recorded
///    history and not the other session's turn.
async fn run_resume_from_ahr_grok_impl(
    launch: acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch,
    version: Option<String>,
    archive_dir: Option<PathBuf>,
) -> Result<ResumedSession> {
    init();
    let started = Instant::now();
    log_resume_arm("grok", &launch, &version, &archive_dir);
    let _ = assert_mock_agent_binary();

    // Phase 1: record a session via REST server + mock-agent.
    let (ahr_events, _capture_dir, ahr_path) =
        record_ahr_session_within_phase_budget("claude_code_all_events.yaml", started).await?;
    tracing::info!("Phase 1 complete: {} AHR events captured", ahr_events.len());
    let ahr_path = interrupted_turn_fixture(&ahr_path)?;

    let resume_dir = tempfile::tempdir()?;
    let home = resume_dir.path().join("home");
    std::fs::create_dir_all(&home)?;
    let project = resume_dir.path().join("project");
    std::fs::create_dir_all(&project)?;
    init_git_repo(&project)?;
    let project = dunce::canonicalize(&project).unwrap_or(project);
    let grok_home = home.join(".grok");
    let index = grok_home.join("sessions").join("session_search.sqlite");
    let other_scenario = resume_scenarios_dir().join("grok_native_other_session.yaml");
    let resume_scenario = resume_scenarios_dir().join("grok_resume.yaml");
    for scenario in [&other_scenario, &resume_scenario] {
        anyhow::ensure!(
            scenario.exists(),
            "scenario {} is missing",
            scenario.display()
        );
    }
    let arm_log_path = resume_test_log_path("grok-native-resume");
    let mut arm_log = format!(
        "binary={}\nhome={}\nproject={}\n",
        launch.describe(),
        home.display(),
        project.display()
    );

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(resume_dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));
    let outcome = async {
        // Phase 2: grok's own session in the same store, then indexed.
        let other_log = resume_dir.path().join("requests-other.jsonl");
        let proxy = orchestrator
            .spawn_proxy_for_agent_with_options(
                &other_scenario,
                0,
                AgentType::Grok,
                None,
                Some(&other_log),
            )
            .await?;
        let base_url = format!("http://127.0.0.1:{}/v1", proxy.port());
        write_grok_proxy_config(&grok_home, &base_url)?;
        let mut cmd = grok_mock_command(&launch, &home, &grok_home, &base_url, &project);
        cmd.env("XAI_API_KEY", MOCK_LLM_KEY)
            .arg("--always-approve")
            .arg("-p")
            .arg(GROK_OTHER_SESSION_PROMPT)
            .arg("--cwd")
            .arg(&project)
            .arg("--no-subagents")
            .arg("--max-turns")
            .arg("2")
            .arg("--output-format")
            .arg("plain");
        let budget = remaining_resume_phase_budget(started, "Grok")?.min(Duration::from_secs(90));
        let ran = run_grok_to_exit(cmd, "other session", budget).await;
        let _ = proxy.kill().await;
        ran?;
        let mut search = grok_mock_command(&launch, &home, &grok_home, &base_url, &project);
        search.arg("sessions").arg("search").arg(GROK_OTHER_SESSION_MARKER);
        let budget = remaining_resume_phase_budget(started, "Grok")?.min(Duration::from_secs(60));
        run_grok_to_exit(search, "sessions search", budget).await?;
        let others = grok_index_rows(&index)?;
        let _ = writeln!(arm_log, "index_before_import={others:?}");
        anyhow::ensure!(
            others.len() == 1 && others[0].4.contains(GROK_OTHER_SESSION_MARKER),
            "grok did not index its own session: {others:?}"
        );

        // Phase 3: the production import into the same GROK_HOME.
        let import = import_ahr_through_production(ImportRequest {
            ahr: &ahr_path,
            agent: "grok",
            home: &home,
            env: vec![("GROK_HOME", grok_home.clone())],
            cwd: &project,
            session_id: None,
            output: None,
            target_version: version.clone(),
        })
        .await?;
        let resume_session_id = import.native_session_id.clone();
        let _ = writeln!(arm_log, "import={import:?}");
        anyhow::ensure!(
            import.mode == "native",
            "the Grok import is {}, not native",
            import.mode
        );
        anyhow::ensure!(
            import.path.starts_with(grok_home.join("sessions"))
                && import
                    .path
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name == resume_session_id.as_str())
                && import.path.with_file_name("summary.json").is_file(),
            "the import is not installed as session {resume_session_id} in {}: {}",
            grok_home.display(),
            import.path.display()
        );
        let after = grok_index_rows(&index)?;
        let _ = writeln!(arm_log, "index_after_import={after:?}");
        anyhow::ensure!(
            after.contains(&others[0]),
            "the import changed or removed the other session's index row: {after:?}"
        );
        anyhow::ensure!(
            after.len() == 2 && after.iter().any(|row| row.0 == resume_session_id),
            "the index does not hold exactly the other session and the import: {after:?}"
        );

        // Phase 4: resume the imported id.
        let request_log = resume_dir.path().join("captured-requests.jsonl");
        let proxy = orchestrator
            .spawn_proxy_for_agent_with_options(
                &resume_scenario,
                0,
                AgentType::Grok,
                None,
                Some(&request_log),
            )
            .await?;
        let base_url = format!("http://127.0.0.1:{}/v1", proxy.port());
        write_grok_proxy_config(&grok_home, &base_url)?;
        // The registry's recipe (`--always-approve`, the session id,
        // GROK_HOME and the mocked endpoint's key), then grok's one-turn `-p`
        // and its options.
        let rendered = registry_resume_launch(
            AgentSoftware::Grok,
            &resume_session_id,
            &project,
            &acp_client_runs_scenario::resume_cells::ResumeSettings {
                approval: Some(ah_recovery_capability::PolicySetting::Bypass),
                store_root: Some(grok_home.clone()),
                ..Default::default()
            },
        )?;
        let mut cmd = grok_mock_command(&launch, &home, &grok_home, &base_url, &project);
        apply_rendered_launch(&mut cmd, &rendered);
        cmd.arg("-p")
            .arg(RESUME_PROMPT)
            .arg("--cwd")
            .arg(&project)
            .arg("--no-subagents")
            .arg("--max-turns")
            .arg("2")
            .arg("--output-format")
            .arg("plain");
        let argv =
            assert_resumes_exact_id(AgentSoftware::Grok, &command_argv(&cmd), &resume_session_id)?;
        // The first resumed request is what is checked; against the scripted
        // mock grok may keep retrying after its turn, so it is stopped once
        // that request is logged (as the Gemini arm does).
        let budget = remaining_resume_phase_budget(started, "Grok")?.min(Duration::from_secs(120));
        let mut child = cmd.spawn().context("spawn the resumed grok")?;
        let deadline = Instant::now() + budget;
        let (passed, detail) = loop {
            let (passed, detail) = verify_request_log_has_history(&request_log);
            if passed || Instant::now() >= deadline {
                break (passed, detail);
            }
            if child.try_wait().ok().flatten().is_some() {
                break verify_request_log_has_history(&request_log);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        let exited = child.try_wait().ok().flatten();
        // The child is the one this arm spawned.
        let _ = child.kill().await;
        let _ = child.wait().await;
        let _ = proxy.kill().await;
        let _ = writeln!(arm_log, "resumed_exit_before_stop={exited:?}");
        let _ = writeln!(arm_log, "verification={detail}");
        anyhow::ensure!(
            passed,
            "Grok's first resumed request did not carry the recorded history: {detail}"
        );
        let first = first_request_payload(&std::fs::read_to_string(&request_log)?)
            .map_err(|detail| anyhow::anyhow!(detail))?;
        anyhow::ensure!(
            !first.to_string().contains(GROK_OTHER_SESSION_MARKER),
            "Grok's first resumed request carries the other session's turn"
        );
        Ok(ResumedSession {
            import,
            argv,
            history_request: history_request_payload(&request_log)?,
        })
    }
    .await;
    let _ = writeln!(arm_log, "outcome={:?}", outcome.as_ref().map(|_| ()));
    let _ = std::fs::write(&arm_log_path, &arm_log);
    orchestrator.cleanup().await?;
    outcome.with_context(|| format!("Grok arm; {}", resume_test_log_hint(&arm_log_path)))
}

/// The Grok Build resume through the production import with the `grok` on
/// `PATH`, outside the native resume history matrix (which runs the same arm
/// on the probed binary).
#[tokio::test(flavor = "multi_thread")]
async fn e2e_grok_resume_from_checkpoint() -> Result<()> {
    init();
    assert_agent_binary("grok");
    let grok = which::which("grok").context("grok binary not on PATH")?;
    let launch = acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch::native(grok);
    Box::pin(run_resume_from_ahr_grok_impl(launch, None, None)).await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Test: AntiGravity session file from AHR
// ---------------------------------------------------------------------------

fn ahr_events_to_agy_timeline(
    events: &[ApiSessionEvent],
    session_id: &str,
    project_dir: &Path,
) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(session_id.to_string(), project_dir.to_path_buf())
        .with_model("agy")
        .with_provider("antigravity");
    let mut timeline = ObservedEventTimeline::new(CoreAgentType::AntiGravity, metadata);
    let mut pending_tools: HashMap<String, (String, serde_json::Value)> = HashMap::new();
    let mut event_index = 0usize;

    for event in events {
        match event {
            ApiSessionEvent::UserInput(ui) => {
                let content = String::from_utf8_lossy(&ui.content).to_string();
                if !content.is_empty() {
                    let event = ObservedEvent::new(
                        format!("agy-ahr-{event_index}"),
                        ObservedEventKind::UserMessage { content },
                        0,
                    )
                    .with_cwd(project_dir.to_path_buf());
                    timeline.push_event(event);
                    event_index += 1;
                }
            }
            ApiSessionEvent::Thought(t) => {
                let content = String::from_utf8_lossy(&t.thought).to_string();
                if !content.is_empty() {
                    let event = ObservedEvent::new(
                        format!("agy-ahr-{event_index}"),
                        ObservedEventKind::AgentMessage {
                            content,
                            is_thinking: false,
                        },
                        0,
                    )
                    .with_cwd(project_dir.to_path_buf());
                    timeline.push_event(event);
                    event_index += 1;
                }
            }
            ApiSessionEvent::ToolUse(tu) => {
                let tool_name = String::from_utf8_lossy(&tu.tool_name).to_string();
                let tool_args_str = String::from_utf8_lossy(&tu.tool_args).to_string();
                let exec_id = String::from_utf8_lossy(&tu.tool_execution_id).to_string();
                let parsed_args =
                    serde_json::from_str(&tool_args_str).unwrap_or_else(|_| serde_json::json!({}));
                pending_tools.insert(exec_id, (tool_name, parsed_args));
            }
            ApiSessionEvent::ToolResult(tr) => {
                let exec_id = String::from_utf8_lossy(&tr.tool_execution_id).to_string();
                let (tool_name, args) = pending_tools.remove(&exec_id).unwrap_or_else(|| {
                    let fallback_name = String::from_utf8_lossy(&tr.tool_name).to_string();
                    (fallback_name, serde_json::json!({}))
                });
                let result_content = String::from_utf8_lossy(&tr.tool_output).to_string();
                let is_error = matches!(tr.status, SessionToolStatus::Failed);
                let event = ObservedEvent::new(
                    format!("agy-ahr-{event_index}"),
                    ObservedEventKind::ToolExecution {
                        tool_name,
                        args,
                        result: AhToolResult {
                            content: result_content,
                            is_error,
                            no_result: false,
                        },
                        duration_ms: 0,
                    },
                    0,
                )
                .with_cwd(project_dir.to_path_buf());
                timeline.push_event(event);
                event_index += 1;
            }
            _ => {}
        }
    }

    timeline
}

fn agy_session_file_from_ahr(
    events: &[ApiSessionEvent],
    session_id: &str,
    project_dir: &Path,
) -> Result<Vec<u8>> {
    let timeline = ahr_events_to_agy_timeline(events, session_id, project_dir);
    let writer = AntiGravitySessionWriter::new();
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .map_err(|err| {
            anyhow::anyhow!("failed to generate AntiGravity session file from AHR events: {err}")
        })?;
    Ok(content.bytes)
}

#[test]
fn ahr_to_antigravity_session_file_preserves_required_history() {
    let temp_dir = tempfile::tempdir().expect("workspace tempdir");
    let workspace = temp_dir.path().join("project");
    std::fs::create_dir_all(workspace.join("src")).expect("workspace dirs");

    let events = vec![
        ApiSessionEvent::user_input(
            "Create a utils module for the project and inspect project.toml".to_string(),
            "text",
            None,
            None,
            1,
        ),
        ApiSessionEvent::thought(
            "Implemented src/utils.rs with format_greeting and wrap_error".to_string(),
            None,
            2,
        ),
        ApiSessionEvent::tool_use(
            "writeFile".to_string(),
            serde_json::json!({
                "path": "src/utils.rs",
                "text": "pub fn format_greeting(name: &str) -> String { format!(\"Hello, {name}!\") }\n\
                         pub fn wrap_error(message: &str) -> String { format!(\"error: {message}\") }"
            })
            .to_string(),
            "agy-write-utils".to_string(),
            SessionToolStatus::Started,
            3,
        ),
        ApiSessionEvent::tool_result(
            "writeFile".to_string(),
            "File written: src/utils.rs".to_string(),
            "agy-write-utils".to_string(),
            SessionToolStatus::Completed,
            4,
        ),
        ApiSessionEvent::tool_use(
            "writeFile".to_string(),
            serde_json::json!({
                "path": "tests/test_utils.rs",
                "text": "assert_eq!(format_greeting(\"AH\"), \"Hello, AH!\");"
            })
            .to_string(),
            "agy-write-tests".to_string(),
            SessionToolStatus::Started,
            5,
        ),
        ApiSessionEvent::tool_result(
            "writeFile".to_string(),
            "File written: tests/test_utils.rs".to_string(),
            "agy-write-tests".to_string(),
            SessionToolStatus::Completed,
            6,
        ),
    ];

    let bytes =
        agy_session_file_from_ahr(&events, "019f2000-0000-7000-9000-000000000015", &workspace)
            .expect("generate AntiGravity session file");
    let text = String::from_utf8_lossy(&bytes);
    for marker in REQUIRED_HISTORY_MARKERS {
        assert!(
            text.contains(marker),
            "Generated AntiGravity transcript is missing AHR history marker: {marker:?}"
        );
    }
}
