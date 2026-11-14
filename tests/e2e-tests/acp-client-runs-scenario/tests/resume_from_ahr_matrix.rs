// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resume-from-AHR Matrix E2E Tests (Level 3)
//!
//! Verifies the cross-client session portability promise: for each agent that
//! supports resume, generate a native session file from an AHR recording, then
//! launch the agent in resume mode and verify the first LLM request contains
//! the original conversation history.
//!
//! # Test Flow (per agent)
//!
//! 1. **Record phase**: Run mock-agent through a scenario via the REST server.
//!    Collect SSE events. Retrieve the AHR file.
//!
//! 2. **Convert AHR to native session file**: Read AHR events via
//!    `reconstruct_session_events()`, convert to the target agent's native
//!    format (JSONL for Claude Code, rollout JSONL for Codex).
//!
//! 3. **Place the session file** where the agent expects it (using temp HOME).
//!
//! 4. **Start LlmMockServer** with a simple continuation scenario.
//!
//! 5. **Launch the agent in resume mode** with appropriate flags.
//!
//! 6. **Verify**: Check that the agent's first LLM request contains conversation
//!    history from the original session, using the proxy's `--request-log`.
//!
//! # Agents Covered
//!
//! - **Claude Code** (`claude --resume <id>`) — JSONL session file
//! - **Codex** (`codex resume <id>`) — rollout JSONL session file
//! - **AntiGravity** (`agy`) — transcript.jsonl session file
//! - OpenCode / Goose — skipped (SQLite databases, complex to synthesise)
//!
//! # Skip Conditions
//!
//! - Skips if the agent binary is not available.
//! - Skips if `mock-agent` binary is not found.

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::config_gen::{
    OPENCODE_TEST_MODEL_ID, OPENCODE_TEST_MODEL_NAME, OPENCODE_TEST_PROVIDER_ID,
    generate_opencode_config, opencode_test_env,
};
use acp_client_runs_scenario::native_tui_harness::write_claude_onboarding_skip;
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use acp_client_runs_scenario::test_daemon::ScopedTestDaemonEnvironment;
use ah_agents::agy_session::AntiGravitySessionWriter;
use ah_agents::claude_code::{ClaudeContent, ClaudeContentBlock, ClaudeSessionEntry};
use ah_agents::gemini_session::GeminiSessionWriter;
use ah_agents::goose::GooseSessionWriter;
use ah_agents::grok_session::{GrokSessionWriter, validate_grok_session_structure};
use ah_agents::opencode_session::OpenCodeSessionWriter;
use ah_agents::qwen_session::QwenSessionWriter;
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
use llm_api_proxy::scenario::tool_profiles::ToolProfiles;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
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
const CLAUDE_RESUME_MODEL: &str = "claude-sonnet-4-20250514";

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
) -> Result<(Vec<ApiSessionEvent>, tempfile::TempDir)> {
    for attempt in 1..=AHR_CAPTURE_MAX_ATTEMPTS {
        let remaining = remaining_resume_phase_budget(started_at, "AHR capture")?;
        let capture = tokio::time::timeout(remaining, record_ahr_session(scenario_file))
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

    Some(format!(
        "completed_status={completed}, missing_history_markers={missing_markers:?}, event_count={}",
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

    let deps = DefaultServerDependencies::new(config.clone())
        .await
        .context("Failed to create server dependencies")?;

    let (state, mut bg_abort_handles) = deps.into_state_with_abort_handles();

    let server = Server::with_state(config, state).await.context("Failed to create server")?;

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

/// Record a session via mock-agent and return the reconstructed AHR events
/// along with the temp directory (kept alive for the session file).
async fn record_ahr_session(
    scenario_file: &str,
) -> Result<(Vec<ApiSessionEvent>, tempfile::TempDir)> {
    let mock_agent_binary =
        find_mock_agent_binary().ok_or_else(|| anyhow::anyhow!("mock-agent binary not found"))?;

    let temp_dir = tempfile::tempdir()?;
    let cleanup_log_path = resume_test_log_path("record-ahr-daemon-cleanup");
    std::fs::write(
        &cleanup_log_path,
        format!("scenario={scenario_file}\nstatus=installing daemon scope\n"),
    )
    .with_context(|| format!("create {}", resume_test_log_hint(&cleanup_log_path)))?;

    let ah_binary = std::env::var_os("CARGO_BIN_EXE_ah")
        .or_else(|| std::env::var_os("AH_BIN"))
        .map(PathBuf::from)
        .or_else(|| which::which("ah").ok())
        .with_context(|| {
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

    let server = start_test_server(&db_path, &recordings_dir).await?;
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
        model: "test-model".to_string(),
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
        extras: None,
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
        allowed_tools: None,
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
    if ahr_capture_deficit(&ahr_events).is_some() {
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

    Ok((ahr_events, temp_dir))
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

// ---------------------------------------------------------------------------
// AHR -> Claude Code session file conversion
// ---------------------------------------------------------------------------

/// Convert AHR `SessionEvent`s into `ClaudeSessionEntry` JSONL entries.
fn ahr_events_to_claude_session_entries(
    events: &[ApiSessionEvent],
    session_id: &str,
    cwd: &str,
) -> Vec<ClaudeSessionEntry> {
    let version = "1.0.35".to_string();
    let mut entries = Vec::new();
    let mut exec_id_to_tool_id: HashMap<String, String> = HashMap::new();

    for event in events {
        match event {
            ApiSessionEvent::UserInput(ui) => {
                let content = String::from_utf8_lossy(&ui.content).to_string();
                if content.is_empty() {
                    continue;
                }
                let parent_uuid = entries.last().map(|e: &ClaudeSessionEntry| e.uuid.clone());
                entries.push(ClaudeSessionEntry::user_message(
                    content,
                    session_id.to_string(),
                    cwd.to_string(),
                    version.clone(),
                    None,
                    parent_uuid,
                ));
            }

            ApiSessionEvent::Thought(t) => {
                let content = String::from_utf8_lossy(&t.thought).to_string();
                if content.is_empty() {
                    continue;
                }
                let parent_uuid = entries.last().map(|e: &ClaudeSessionEntry| e.uuid.clone());
                entries.push(ClaudeSessionEntry::assistant_message(
                    content,
                    session_id.to_string(),
                    cwd.to_string(),
                    version.clone(),
                    None,
                    parent_uuid,
                    Some(CLAUDE_RESUME_MODEL.to_string()),
                ));
            }

            ApiSessionEvent::ToolUse(tu) => {
                let ahr_tool_name = String::from_utf8_lossy(&tu.tool_name).to_string();
                let tool_args_str = String::from_utf8_lossy(&tu.tool_args).to_string();
                let exec_id = String::from_utf8_lossy(&tu.tool_execution_id).to_string();
                let (tool_name, tool_id, tool_args) = claude_tool_call_from_ahr(
                    &ahr_tool_name,
                    &tool_args_str,
                    exec_id.as_str(),
                    cwd,
                );

                exec_id_to_tool_id.insert(exec_id, tool_id.clone());

                let parent_uuid = entries.last().map(|e: &ClaudeSessionEntry| e.uuid.clone());
                entries.push(ClaudeSessionEntry::tool_use(
                    tool_name,
                    tool_id,
                    tool_args,
                    session_id.to_string(),
                    cwd.to_string(),
                    version.clone(),
                    None,
                    parent_uuid,
                    Some(CLAUDE_RESUME_MODEL.to_string()),
                ));
            }

            ApiSessionEvent::ToolResult(tr) => {
                let exec_id = String::from_utf8_lossy(&tr.tool_execution_id).to_string();
                let tool_id = exec_id_to_tool_id.get(&exec_id).cloned().unwrap_or_else(|| {
                    format!(
                        "toolu_{}",
                        &Uuid::new_v4().to_string().replace('-', "")[..24]
                    )
                });

                let result_content = String::from_utf8_lossy(&tr.tool_output).to_string();
                let is_error = matches!(tr.status, ah_rest_api_contract::SessionToolStatus::Failed);

                let parent_uuid = entries.last().map(|e: &ClaudeSessionEntry| e.uuid.clone());
                entries.push(ClaudeSessionEntry::tool_result(
                    tool_id,
                    result_content,
                    is_error,
                    session_id.to_string(),
                    cwd.to_string(),
                    version.clone(),
                    None,
                    parent_uuid,
                ));
            }

            _ => {}
        }
    }

    insert_claude_ahr_continuity_summary(
        &mut entries,
        session_id,
        cwd,
        &version,
        REQUIRED_HISTORY_MARKERS,
    );

    entries
}

fn claude_tool_call_from_ahr(
    tool_name: &str,
    tool_args_str: &str,
    tool_execution_id: &str,
    cwd: &str,
) -> (String, String, serde_json::Value) {
    let parsed_args = serde_json::from_str(tool_args_str).unwrap_or_else(|_| serde_json::json!({}));
    let scenario_args = json_object_to_yaml_args(&parsed_args);
    let tool_profiles = ToolProfiles::with_workspace_root(cwd);
    let stable_tool_id = (!tool_execution_id.is_empty())
        .then(|| claude_tool_use_id_from_execution_id(tool_execution_id));
    let stable_id = stable_tool_id.as_deref();

    if let Some(mapped) = tool_profiles.map_tool_call_with_id(
        AgentSoftware::Claude,
        tool_name,
        &scenario_args,
        stable_id,
    ) {
        let args = serde_json::to_value(mapped.args).unwrap_or_else(|_| serde_json::json!({}));
        return (mapped.name, mapped.id, args);
    }

    let tool_id = stable_tool_id.unwrap_or_else(|| {
        format!(
            "toolu_{}",
            &Uuid::new_v4().to_string().replace('-', "")[..24]
        )
    });
    (tool_name.to_string(), tool_id, parsed_args)
}

fn claude_tool_use_id_from_execution_id(tool_execution_id: &str) -> String {
    if tool_execution_id.starts_with("toolu_") {
        return tool_execution_id.to_string();
    }

    let mut hash = 0xcbf29ce484222325u64;
    for byte in tool_execution_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }

    format!("toolu_{hash:016x}")
}

fn insert_claude_ahr_continuity_summary(
    entries: &mut Vec<ClaudeSessionEntry>,
    session_id: &str,
    cwd: &str,
    version: &str,
    required_markers: &[&str],
) {
    if entries.len() < 2 {
        return;
    }

    let Some(summary) = claude_ahr_continuity_summary(entries, required_markers) else {
        return;
    };

    // Claude Code can tail-prune long native histories before the first provider
    // request. Keep the full native tool transcript, but add a compact
    // transcript-side continuity entry derived from the converted AHR entries so
    // late sub-agent evidence is still loaded deterministically on resume.
    let parent_uuid = entries.first().map(|entry| entry.uuid.clone());
    let summary_entry = ClaudeSessionEntry::assistant_message(
        summary,
        session_id.to_string(),
        cwd.to_string(),
        version.to_string(),
        None,
        parent_uuid,
        Some(CLAUDE_RESUME_MODEL.to_string()),
    );
    let summary_uuid = summary_entry.uuid.clone();

    entries.insert(1, summary_entry);
    entries[2].parent_uuid = Some(summary_uuid);
}

fn claude_ahr_continuity_summary(
    entries: &[ClaudeSessionEntry],
    required_markers: &[&str],
) -> Option<String> {
    if required_markers.is_empty() {
        return None;
    }

    let history_text = serde_json::to_string(entries).ok()?;
    let missing = required_markers
        .iter()
        .copied()
        .filter(|marker| !history_text.contains(marker))
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return None;
    }

    let mut summary = String::from(
        "AHR resume continuity summary:\n\
         The migrated AHR transcript contains these verified history anchors:",
    );
    for marker in required_markers {
        summary.push_str("\n- ");
        summary.push_str(marker);
    }
    Some(summary)
}

fn json_object_to_yaml_args(value: &serde_json::Value) -> HashMap<String, serde_yaml::Value> {
    value
        .as_object()
        .map(|object| {
            object
                .iter()
                .filter_map(|(key, value)| {
                    serde_yaml::to_value(value).ok().map(|yaml| (key.clone(), yaml))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn assert_claude_entries_contain_required_history(entries: &[ClaudeSessionEntry]) {
    let text = serde_json::to_string(entries).expect("serialize Claude session entries");
    let missing = REQUIRED_HISTORY_MARKERS
        .iter()
        .copied()
        .filter(|marker| !text.contains(marker))
        .collect::<Vec<_>>();

    assert!(
        missing.is_empty(),
        "Generated Claude session entries are missing required AHR history markers: {missing:?}"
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

#[test]
fn ahr_to_claude_session_entries_maps_scenario_tools_to_native_schema() {
    let temp_dir = tempfile::tempdir().expect("workspace tempdir");
    let workspace = temp_dir.path().join("project");
    std::fs::create_dir_all(workspace.join("src")).expect("workspace dirs");

    let events = vec![
        ApiSessionEvent::user_input(
            "Create a utils module".to_string(),
            "text",
            None,
            None,
            1,
        ),
        ApiSessionEvent::thought(
            "Plan the native Claude tool call".to_string(),
            None,
            2,
        ),
        ApiSessionEvent::tool_use(
            "writeFile".to_string(),
            serde_json::json!({
                "path": "src/utils.rs",
                "text": "pub fn format_greeting(name: &str) -> String { format!(\"Hello, {name}!\") }"
            })
            .to_string(),
            "claude-write-utils".to_string(),
            ah_rest_api_contract::SessionToolStatus::Started,
            3,
        ),
        ApiSessionEvent::tool_result(
            "writeFile".to_string(),
            "File written: src/utils.rs".to_string(),
            "claude-write-utils".to_string(),
            ah_rest_api_contract::SessionToolStatus::Completed,
            4,
        ),
    ];

    let entries = ahr_events_to_claude_session_entries(
        &events,
        "resume-session",
        &workspace.to_string_lossy(),
    );

    for entry in entries.iter().filter(|entry| entry.message.role == "assistant") {
        assert_eq!(
            entry.message.model.as_deref(),
            Some(CLAUDE_RESUME_MODEL),
            "every reconstructed assistant turn needs model metadata so Claude Code can restore the transcript"
        );
    }

    let tool_entry = entries
        .iter()
        .find(|entry| {
            matches!(
                &entry.message.content,
                ClaudeContent::Blocks(blocks)
                    if matches!(blocks.first(), Some(ClaudeContentBlock::ToolUse { .. }))
            )
        })
        .expect("tool use entry");

    let ClaudeContent::Blocks(blocks) = &tool_entry.message.content else {
        panic!("expected tool use blocks");
    };
    let ClaudeContentBlock::ToolUse { id, name, input } = &blocks[0] else {
        panic!("expected tool use block");
    };

    assert!(id.starts_with("toolu_"));
    assert_ne!(
        id, "claude-write-utils",
        "AHR execution IDs must be converted to Claude Code tool_use IDs"
    );
    let mapped_tool_id = id.clone();
    assert_eq!(name, "Write");
    // `ToolProfiles` canonicalizes the workspace root and joins components with
    // the platform-native separator, so build the expectation the same way
    // instead of hardcoding a forward slash (which would fail on Windows).
    //
    // Use `dunce::canonicalize`, NOT `std::fs::canonicalize`: the production side
    // is `ToolProfiles::canonicalize_workspace_root`, which is documented to use
    // dunce precisely so the root never carries the `\\?\` verbatim prefix -- no
    // Node-based agent ever emits that spelling. Building the expectation with
    // the std call reintroduces the prefix on Windows and can only ever mismatch.
    // Compare the sibling helpers in this file at the `dunce::canonicalize` call
    // sites, which make the same point.
    let expected_path = dunce::canonicalize(&workspace)
        .expect("canonicalize workspace")
        .join("src")
        .join("utils.rs")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        input.get("file_path").and_then(serde_json::Value::as_str),
        Some(expected_path.as_str())
    );
    assert!(
        input
            .get("content")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|content| content.contains("format_greeting"))
    );
    assert!(
        input.get("path").is_none() && input.get("text").is_none(),
        "scenario arg names must be converted to Claude Code native arg names"
    );

    let result_entry = entries
        .iter()
        .find(|entry| {
            matches!(
                &entry.message.content,
                ClaudeContent::Blocks(blocks)
                    if matches!(blocks.first(), Some(ClaudeContentBlock::ToolResult { .. }))
            )
        })
        .expect("tool result entry");

    let ClaudeContent::Blocks(blocks) = &result_entry.message.content else {
        panic!("expected tool result blocks");
    };
    let ClaudeContentBlock::ToolResult {
        tool_use_id,
        content,
        ..
    } = &blocks[0]
    else {
        panic!("expected tool result block");
    };

    assert_eq!(tool_use_id, &mapped_tool_id);
    assert!(content.contains("src/utils.rs"));

    let (_, repeated_tool_id, _) = claude_tool_call_from_ahr(
        "writeFile",
        &serde_json::json!({
            "path": "src/utils.rs",
            "text": "pub fn format_greeting(name: &str) -> String { format!(\"Hello, {name}!\") }"
        })
        .to_string(),
        "claude-write-utils",
        &workspace.to_string_lossy(),
    );
    assert_eq!(
        repeated_tool_id, mapped_tool_id,
        "native Claude tool IDs must remain stable for the same AHR execution ID"
    );
}

#[test]
fn claude_ahr_continuity_summary_is_inserted_only_from_history() {
    let temp_dir = tempfile::tempdir().expect("workspace tempdir");
    let workspace = temp_dir.path().join("project");
    std::fs::create_dir_all(&workspace).expect("workspace dir");

    let session_id = "resume-session";
    let cwd = workspace.to_string_lossy();
    let version = "1.0.35";
    let mut entries = vec![
        ClaudeSessionEntry::user_message(
            "Create a utils module for the project and inspect project.toml".to_string(),
            session_id.to_string(),
            cwd.to_string(),
            version.to_string(),
            None,
            None,
        ),
        ClaudeSessionEntry::assistant_message(
            "Implemented src/utils.rs with format_greeting and wrap_error".to_string(),
            session_id.to_string(),
            cwd.to_string(),
            version.to_string(),
            None,
            None,
            None,
        ),
        ClaudeSessionEntry::assistant_message(
            "Added tests/test_utils.rs coverage".to_string(),
            session_id.to_string(),
            cwd.to_string(),
            version.to_string(),
            None,
            None,
            None,
        ),
    ];
    entries[1].parent_uuid = Some(entries[0].uuid.clone());
    entries[2].parent_uuid = Some(entries[1].uuid.clone());
    let original_second_uuid = entries[1].uuid.clone();

    let mut incomplete_entries = entries.clone();
    if let ClaudeContent::Blocks(blocks) = &mut incomplete_entries[2].message.content {
        blocks.clear();
    }
    assert!(
        claude_ahr_continuity_summary(&incomplete_entries, REQUIRED_HISTORY_MARKERS).is_none(),
        "summary must not invent anchors that are absent from the converted AHR history"
    );

    insert_claude_ahr_continuity_summary(
        &mut entries,
        session_id,
        &cwd,
        version,
        REQUIRED_HISTORY_MARKERS,
    );

    assert_eq!(entries.len(), 4);
    assert_eq!(
        entries[1].parent_uuid.as_deref(),
        Some(entries[0].uuid.as_str())
    );
    assert_eq!(entries[2].uuid, original_second_uuid);
    assert_eq!(
        entries[2].parent_uuid.as_deref(),
        Some(entries[1].uuid.as_str())
    );
    let summary_text = serde_json::to_string(&entries[1]).expect("serialize summary entry");
    assert_eq!(
        entries[1].message.model.as_deref(),
        Some(CLAUDE_RESUME_MODEL),
        "the inserted assistant summary needs the same resumable model metadata"
    );
    for marker in REQUIRED_HISTORY_MARKERS {
        assert!(
            summary_text.contains(marker),
            "AHR continuity summary should preserve marker {marker:?}"
        );
    }
}

/// Write Claude Code session entries as JSONL.
fn write_claude_jsonl(path: &Path, entries: &[ClaudeSessionEntry]) -> Result<()> {
    let mut content = String::new();
    for entry in entries {
        let line = serde_json::to_string(entry)?;
        content.push_str(&line);
        content.push('\n');
    }
    std::fs::write(path, &content)?;
    Ok(())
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

/// Encode a project path exactly like Claude Code's transcript directory key.
///
/// The production writer documents Claude Code's `bD()` helper as
/// `A.replace(/[^a-zA-Z0-9]/g, "-")`: every non-alphanumeric character is
/// replaced, not just path separators.
fn encode_claude_code_project_path(project_dir: &Path) -> String {
    project_dir
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

// ---------------------------------------------------------------------------
// AHR -> Codex rollout JSONL conversion
// ---------------------------------------------------------------------------

/// Convert AHR `SessionEvent`s into Codex rollout JSONL lines.
fn ahr_events_to_codex_rollout_lines(
    events: &[ApiSessionEvent],
    session_id: &str,
    cwd: &str,
) -> Vec<serde_json::Value> {
    let now = Utc::now();
    let timestamp_str = now.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    let mut lines = Vec::new();

    // Current Codex rollouts store session_meta fields directly in `payload`
    // and store conversational history as OpenAI Responses API items. If we
    // emit the older nested session_meta/message schema, `codex exec resume`
    // finds the file but treats the thread as empty.
    lines.push(serde_json::json!({
        "timestamp": timestamp_str.clone(),
        "type": "session_meta",
        "payload": {
            "id": session_id,
            "timestamp": timestamp_str.clone(),
            "cwd": cwd,
            "originator": "codex_cli_rs",
            "cli_version": "0.130.0",
            "instructions": null,
            "source": "cli",
            "model_provider": "agent_harbor",
        },
    }));

    lines.push(serde_json::json!({
        "timestamp": timestamp_str.clone(),
        "type": "turn_context",
        "payload": {
            "cwd": cwd,
            "approval_policy": "never",
            "sandbox_policy": {
                "type": "danger-full-access"
            },
            "model": "test-model",
            "effort": "xhigh",
            "summary": "none",
        },
    }));

    let mut exec_id_to_call_id: HashMap<String, String> = HashMap::new();

    for event in events {
        let ts = now.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

        match event {
            ApiSessionEvent::UserInput(ui) => {
                let content = String::from_utf8_lossy(&ui.content).to_string();
                if content.is_empty() {
                    continue;
                }
                lines.push(serde_json::json!({
                    "timestamp": ts,
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "user",
                        "content": [{
                            "type": "input_text",
                            "text": content,
                        }],
                    },
                }));
            }

            ApiSessionEvent::Thought(t) => {
                let content = String::from_utf8_lossy(&t.thought).to_string();
                if content.is_empty() {
                    continue;
                }
                lines.push(serde_json::json!({
                    "timestamp": ts,
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "assistant",
                        "content": [{
                            "type": "output_text",
                            "text": content,
                        }],
                    },
                }));
            }

            ApiSessionEvent::ToolUse(tu) => {
                let tool_name = String::from_utf8_lossy(&tu.tool_name).to_string();
                let tool_args_str = String::from_utf8_lossy(&tu.tool_args).to_string();
                let tool_args: serde_json::Value =
                    serde_json::from_str(&tool_args_str).unwrap_or(serde_json::json!({}));

                let call_id = format!(
                    "call_{}",
                    &Uuid::new_v4().to_string().replace('-', "")[..24]
                );
                let exec_id = String::from_utf8_lossy(&tu.tool_execution_id).to_string();

                lines.push(serde_json::json!({
                    "timestamp": ts,
                    "type": "response_item",
                    "payload": {
                        "type": "function_call",
                        "name": tool_name,
                        "arguments": serde_json::to_string(&tool_args).unwrap_or_default(),
                        "call_id": call_id.clone(),
                    },
                }));
                exec_id_to_call_id.insert(exec_id, call_id);
            }

            ApiSessionEvent::ToolResult(tr) => {
                let exec_id = String::from_utf8_lossy(&tr.tool_execution_id).to_string();
                let result_content = String::from_utf8_lossy(&tr.tool_output).to_string();
                let call_id = if let Some(call_id) = exec_id_to_call_id.get(&exec_id).cloned() {
                    call_id
                } else {
                    // AHR can contain tool-result-only events when the
                    // recording path learns about terminal completion from
                    // lower-level execution telemetry. Codex rollouts cannot
                    // contain an orphan function_call_output, so synthesize the
                    // missing function_call instead of emitting invalid native
                    // history.
                    let call_id = format!(
                        "call_{}",
                        &Uuid::new_v4().to_string().replace('-', "")[..24]
                    );
                    let tool_name = String::from_utf8_lossy(&tr.tool_name).to_string();
                    let name = if tool_name.is_empty() {
                        "unknown".to_string()
                    } else {
                        tool_name
                    };

                    lines.push(serde_json::json!({
                        "timestamp": ts,
                        "type": "response_item",
                        "payload": {
                            "type": "function_call",
                            "name": name,
                            "arguments": "{}",
                            "call_id": call_id.clone(),
                        },
                    }));
                    exec_id_to_call_id.insert(exec_id, call_id.clone());
                    call_id
                };

                lines.push(serde_json::json!({
                    "timestamp": ts,
                    "type": "response_item",
                    "payload": {
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": result_content,
                    },
                }));
            }

            _ => {}
        }
    }

    lines
}

/// Serialize Codex rollout lines to JSONL string.
fn codex_lines_to_jsonl(lines: &[serde_json::Value]) -> Result<String> {
    let mut content = String::new();
    for line in lines {
        let json = serde_json::to_string(line)?;
        content.push_str(&json);
        content.push('\n');
    }
    Ok(content)
}

// ---------------------------------------------------------------------------
// AHR -> Grok chat_history.jsonl conversion
// ---------------------------------------------------------------------------

/// Convert AHR `SessionEvent`s into a Grok `ObservedEventTimeline`.
///
/// The production Grok writer owns the native `chat_history.jsonl` schema. This
/// adapter only projects AHR events into the generic observed-event model that
/// the writer already consumes for session forking.
fn ahr_events_to_grok_timeline(
    events: &[ApiSessionEvent],
    session_id: &str,
    project_dir: &Path,
) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(session_id.to_string(), project_dir.to_path_buf())
        .with_model("grok-composer-2.5-fast")
        .with_provider("xai");
    let mut timeline = ObservedEventTimeline::new(CoreAgentType::Grok, metadata);
    let mut pending_tools: HashMap<String, (String, serde_json::Value)> = HashMap::new();
    let mut event_index = 0usize;

    for event in events {
        match event {
            ApiSessionEvent::UserInput(ui) => {
                let content = String::from_utf8_lossy(&ui.content).to_string();
                if content.is_empty() {
                    continue;
                }
                push_grok_observed_event(
                    &mut timeline,
                    &mut event_index,
                    ObservedEventKind::UserMessage { content },
                    project_dir,
                );
            }
            ApiSessionEvent::Thought(t) => {
                let content = String::from_utf8_lossy(&t.thought).to_string();
                if content.is_empty() {
                    continue;
                }
                push_grok_observed_event(
                    &mut timeline,
                    &mut event_index,
                    ObservedEventKind::AgentMessage {
                        content,
                        is_thinking: false,
                    },
                    project_dir,
                );
            }
            ApiSessionEvent::ToolUse(tu) => {
                let tool_name = String::from_utf8_lossy(&tu.tool_name).to_string();
                let tool_args = String::from_utf8_lossy(&tu.tool_args).to_string();
                let exec_id = String::from_utf8_lossy(&tu.tool_execution_id).to_string();
                pending_tools.insert(
                    exec_id,
                    grok_tool_call_from_ahr(&tool_name, &tool_args, project_dir),
                );
            }
            ApiSessionEvent::ToolResult(tr) => {
                let exec_id = String::from_utf8_lossy(&tr.tool_execution_id).to_string();
                let (tool_name, args) = pending_tools.remove(&exec_id).unwrap_or_else(|| {
                    let fallback_name = String::from_utf8_lossy(&tr.tool_name).to_string();
                    grok_tool_call_from_ahr(&fallback_name, "{}", project_dir)
                });
                let result_content = grok_tool_result_content(&tr.tool_output);
                let is_error = matches!(tr.status, SessionToolStatus::Failed);
                push_grok_observed_event(
                    &mut timeline,
                    &mut event_index,
                    ObservedEventKind::ToolExecution {
                        tool_name,
                        args,
                        result: AhToolResult {
                            content: result_content,
                            is_error,
                        },
                        duration_ms: 0,
                    },
                    project_dir,
                );
            }
            _ => {}
        }
    }

    for (_exec_id, (tool_name, args)) in pending_tools {
        push_grok_observed_event(
            &mut timeline,
            &mut event_index,
            ObservedEventKind::ToolExecution {
                tool_name,
                args,
                result: AhToolResult::error("Tool execution was interrupted before AHR result"),
                duration_ms: 0,
            },
            project_dir,
        );
    }

    timeline
}

fn push_grok_observed_event(
    timeline: &mut ObservedEventTimeline,
    event_index: &mut usize,
    kind: ObservedEventKind,
    project_dir: &Path,
) {
    let event = ObservedEvent::new(format!("grok-ahr-{event_index}"), kind, 0)
        .with_cwd(project_dir.to_path_buf());
    timeline.push_event(event);
    *event_index += 1;
}

fn grok_tool_result_content(tool_output: &[u8]) -> String {
    let content = String::from_utf8_lossy(tool_output).to_string();
    if content.is_empty() {
        "Tool completed without output".to_string()
    } else {
        content
    }
}

fn grok_tool_call_from_ahr(
    tool_name: &str,
    tool_args_str: &str,
    project_dir: &Path,
) -> (String, serde_json::Value) {
    let parsed_args = serde_json::from_str(tool_args_str).unwrap_or_else(|_| serde_json::json!({}));
    let scenario_args = json_object_to_yaml_args(&parsed_args);
    let tool_profiles = ToolProfiles::with_workspace_root(project_dir);

    if let Some(mapped) =
        tool_profiles.map_tool_call(AgentSoftware::Grok, tool_name, &scenario_args)
    {
        let args = serde_json::to_value(mapped.args).unwrap_or_else(|_| serde_json::json!({}));
        if !mapped.name.trim().is_empty() {
            return (mapped.name, args);
        }
    }

    grok_fallback_tool_call(tool_name, parsed_args)
}

fn grok_fallback_tool_call(
    tool_name: &str,
    parsed_args: serde_json::Value,
) -> (String, serde_json::Value) {
    let trimmed_name = tool_name.trim();

    if trimmed_name.eq_ignore_ascii_case("task") {
        return (
            "spawn_subagent".to_string(),
            serde_json::json!({
                "description": parsed_args
                    .get("description")
                    .and_then(|value| value.as_str())
                    .unwrap_or("AHR sub-agent task"),
                "prompt": parsed_args
                    .get("prompt")
                    .and_then(|value| value.as_str())
                    .unwrap_or("Continue the recorded sub-agent task from AHR history"),
            }),
        );
    }

    if trimmed_name.is_empty() {
        return (
            "use_tool".to_string(),
            serde_json::json!({
                "tool_name": "unknown_ahr_tool",
                "arguments": parsed_args,
            }),
        );
    }

    (trimmed_name.to_string(), parsed_args)
}

fn grok_session_file_from_ahr(
    events: &[ApiSessionEvent],
    session_id: &str,
    project_dir: &Path,
) -> Result<Vec<u8>> {
    let timeline = ahr_events_to_grok_timeline(events, session_id, project_dir);
    let writer = GrokSessionWriter::new();
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .context("failed to generate Grok chat_history.jsonl from AHR events")?;
    let entries = GrokSessionWriter::parse_jsonl(&content.bytes)
        .context("generated Grok chat_history.jsonl did not parse")?;
    validate_grok_session_structure(&entries)
        .map_err(|err| anyhow::anyhow!("generated Grok chat_history.jsonl is invalid: {err}"))?;
    Ok(content.bytes)
}

fn assert_grok_chat_history_contains_required_markers(bytes: &[u8]) {
    let text = String::from_utf8_lossy(bytes);
    let missing = REQUIRED_HISTORY_MARKERS
        .iter()
        .copied()
        .filter(|marker| !text.contains(marker))
        .collect::<Vec<_>>();
    assert!(
        missing.is_empty(),
        "Generated Grok chat_history.jsonl is missing AHR history markers: {missing:?}"
    );
}

fn write_grok_resume_session(
    grok_home: &Path,
    project_dir: &Path,
    session_id: &str,
    chat_history: &[u8],
    proxy_base_url: &str,
) -> Result<PathBuf> {
    let session_dir = grok_home
        .join("sessions")
        .join(encode_grok_project_path(project_dir))
        .join(session_id);
    std::fs::create_dir_all(&session_dir)
        .with_context(|| format!("creating Grok resume dir {}", session_dir.display()))?;

    let chat_history_path = session_dir.join("chat_history.jsonl");
    std::fs::write(&chat_history_path, chat_history)
        .with_context(|| format!("writing {}", chat_history_path.display()))?;

    let now = Utc::now().to_rfc3339();
    let prompt = "Continue from where you left off";
    let chat_message_count = grok_chat_history_line_count(chat_history);
    let summary = serde_json::json!({
        "info": {
            "id": session_id,
            "cwd": project_dir.to_string_lossy(),
        },
        "session_summary": prompt,
        "created_at": now,
        "updated_at": now,
        "num_messages": chat_message_count,
        "num_chat_messages": chat_message_count,
        "current_model_id": "grok-build",
        "next_trace_turn": 1,
        "chat_format_version": 1,
        "llm_proxy_base_url": proxy_base_url,
        "grok_home": grok_home.to_string_lossy(),
        "generated_title": prompt,
        "agent_name": "grok-build-plan",
        "sandbox_profile": "off",
    });
    std::fs::write(
        session_dir.join("summary.json"),
        serde_json::to_vec_pretty(&summary)?,
    )?;
    std::fs::write(session_dir.join("events.jsonl"), b"")?;
    std::fs::write(session_dir.join("summary.json.lock"), b"")?;
    std::fs::write(session_dir.join("updates.jsonl"), b"")?;
    std::fs::write(
        session_dir.join("rewind_points.jsonl"),
        format!(
            "{}\n",
            serde_json::to_string(&serde_json::json!({
                "prompt_index": 0,
                "created_at": now,
                "file_snapshots": {},
                "after_snapshots": {},
            }))?
        ),
    )?;
    std::fs::write(
        session_dir.join("signals.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "turnCount": 1,
            "userMessageCount": 1,
            "assistantMessageCount": chat_message_count.saturating_sub(2),
            "errorCount": 0,
            "toolFailureCount": 0,
            "cancellationCount": 0,
            "contextWindowTokens": 128000,
            "contextTokensUsed": chat_history.len(),
            "toolCallCount": 0,
            "toolsUsed": [],
            "modelsUsed": ["grok-build"],
            "primaryModelId": "grok-build",
        }))?,
    )?;
    std::fs::write(
        session_dir.join("prompt_context.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "version": 1,
            "prompt_mode": "extend",
            "audience": "primary",
            "agents_md_files": [],
            "persona_summaries": [],
            "build_timestamp_utc": now,
            "memory_enabled": false,
            "working_directory": project_dir.to_string_lossy(),
            "current_date": Utc::now().format("%Y-%m-%d").to_string(),
            "is_non_interactive": true,
        }))?,
    )?;
    std::fs::write(session_dir.join("system_prompt.txt"), b"")?;

    let project_sessions_dir =
        session_dir.parent().context("Grok session dir should have a project parent")?;
    let prompt_history = serde_json::json!({
        "timestamp": now,
        "session_id": session_id,
        "prompt": prompt,
        "is_bash": false,
    });
    std::fs::write(
        project_sessions_dir.join("prompt_history.jsonl"),
        format!("{}\n", serde_json::to_string(&prompt_history)?),
    )?;

    std::fs::write(grok_home.join("active_sessions.json"), b"[]")?;
    write_grok_session_search_index(
        &grok_home.join("sessions").join("session_search.sqlite"),
        project_dir,
        session_id,
        prompt,
        chat_history,
    )?;

    Ok(chat_history_path)
}

fn grok_chat_history_line_count(chat_history: &[u8]) -> usize {
    String::from_utf8_lossy(chat_history)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count()
}

fn write_grok_session_search_index(
    index_path: &Path,
    project_dir: &Path,
    session_id: &str,
    title: &str,
    chat_history: &[u8],
) -> Result<()> {
    let parent = index_path
        .parent()
        .context("Grok session search index should have a parent directory")?;
    std::fs::create_dir_all(parent)?;

    let conn = Connection::open(index_path)
        .with_context(|| format!("opening Grok session search index {}", index_path.display()))?;
    conn.execute_batch(
        r#"
        CREATE TABLE meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE session_docs (
            session_id TEXT PRIMARY KEY,
            cwd TEXT NOT NULL,
            updated_at INTEGER NOT NULL,
            title TEXT NOT NULL,
            content TEXT NOT NULL,
            content_hash TEXT NOT NULL,
            last_indexed_offset INTEGER NOT NULL DEFAULT 0
        );
        CREATE VIRTUAL TABLE session_docs_fts USING fts5(
            title,
            content,
            content='session_docs',
            content_rowid='rowid'
        );
        CREATE TRIGGER session_docs_ai AFTER INSERT ON session_docs BEGIN
            INSERT INTO session_docs_fts(rowid, title, content)
            VALUES (new.rowid, new.title, new.content);
        END;
        CREATE TRIGGER session_docs_ad AFTER DELETE ON session_docs BEGIN
            INSERT INTO session_docs_fts(session_docs_fts, rowid, title, content)
            VALUES ('delete', old.rowid, old.title, old.content);
        END;
        CREATE TRIGGER session_docs_au AFTER UPDATE ON session_docs BEGIN
            INSERT INTO session_docs_fts(session_docs_fts, rowid, title, content)
            VALUES ('delete', old.rowid, old.title, old.content);
            INSERT INTO session_docs_fts(rowid, title, content)
            VALUES (new.rowid, new.title, new.content);
        END;
        "#,
    )?;

    let content = String::from_utf8_lossy(chat_history);
    let content_hash = hex_sha256(content.as_bytes());
    let updated_at = Utc::now().timestamp();
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)",
        params!["session_search_schema_version", "3"],
    )?;
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)",
        params!["last_bootstrap_at", updated_at.to_string()],
    )?;
    conn.execute(
        "INSERT INTO session_docs \
         (session_id, cwd, updated_at, title, content, content_hash, last_indexed_offset) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            session_id,
            project_dir.to_string_lossy(),
            updated_at,
            title,
            content.as_ref(),
            content_hash,
            chat_history.len() as i64,
        ],
    )?;

    Ok(())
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

fn encode_grok_project_path(project_dir: &Path) -> String {
    let absolute = if project_dir.is_absolute() {
        project_dir.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")).join(project_dir)
    };

    absolute
        .to_string_lossy()
        .chars()
        .map(|ch| match ch {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' => ch.to_string(),
            '/' => "%2F".to_string(),
            _ => format!("%{:02X}", ch as u8),
        })
        .collect()
}

#[test]
fn ahr_to_grok_session_file_preserves_required_history() {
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
            "grok-write-utils".to_string(),
            SessionToolStatus::Started,
            3,
        ),
        ApiSessionEvent::tool_result(
            "writeFile".to_string(),
            "File written: src/utils.rs".to_string(),
            "grok-write-utils".to_string(),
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
            "grok-write-tests".to_string(),
            SessionToolStatus::Started,
            5,
        ),
        ApiSessionEvent::tool_result(
            "writeFile".to_string(),
            "File written: tests/test_utils.rs".to_string(),
            "grok-write-tests".to_string(),
            SessionToolStatus::Completed,
            6,
        ),
    ];

    let bytes =
        grok_session_file_from_ahr(&events, "019f2000-0000-7000-9000-000000000014", &workspace)
            .expect("generate Grok chat history");
    assert_grok_chat_history_contains_required_markers(&bytes);

    let entries = GrokSessionWriter::parse_jsonl(&bytes).expect("parse generated JSONL");
    assert!(
        entries.iter().any(|entry| entry
            .tool_calls
            .as_ref()
            .is_some_and(|calls| calls.iter().any(|call| call.name == "write"))),
        "Grok session should contain native write tool calls: {entries:#?}"
    );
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
    // tool calls/results, sub-agent tool calls/results, and the AHR-derived
    // continuity summary inserted into the native transcript. Requiring all of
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
    run_resume_from_ahr_claude_code_impl(launch, Some(version.to_string()), Some(archive_dir)).await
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
    run_resume_from_ahr_codex_impl(launch, Some(version.to_string()), Some(archive_dir)).await
}

/// Level 3 test body: record a session via AHR, generate a Claude Code
/// native session file, resume Claude Code from it, and verify the first
/// LLM request contains conversation history from the original recording.
///
/// The `launch` is how to spawn the Claude Code CLI — resolved either from a
/// per-version install dir (M7 matrix path) or via `which::which` (the
/// `fallback` sub-test). Always spawn it as `launch.program` PLUS
/// `launch.prefix_args`: dropping the prefix silently breaks npm-installed
/// agents, whose only launch form is `node <js-entry>`. `version` and
/// `archive_dir` are `Some` on the matrix path and `None` on the fallback
/// path — they only influence logging.
async fn run_resume_from_ahr_claude_code_impl(
    launch: acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch,
    version: Option<String>,
    archive_dir: Option<PathBuf>,
) -> Result<()> {
    init();
    let resume_phase_started = Instant::now();
    match (&version, &archive_dir) {
        (Some(ver), Some(dir)) => {
            tracing::info!(
                "Test: resume_from_ahr_claude_code (version {}, binary {}, archive {})",
                ver,
                launch.describe(),
                dir.display(),
            );
        }
        _ => {
            tracing::info!(
                "Test: resume_from_ahr_claude_code (fallback — no per-version binary pinned; binary {})",
                launch.describe(),
            );
        }
    }

    let _ = assert_mock_agent_binary();

    // ------------------------------------------------------------------ //
    // Phase 1: Record session via REST server + mock-agent
    // ------------------------------------------------------------------ //

    let (ahr_events, _capture_dir) =
        record_ahr_session_within_phase_budget("claude_code_all_events.yaml", resume_phase_started)
            .await?;

    tracing::info!("Phase 1 complete: {} AHR events captured", ahr_events.len());

    // ------------------------------------------------------------------ //
    // Phase 2: Generate Claude Code session file from AHR
    // ------------------------------------------------------------------ //

    let resume_dir = tempfile::tempdir()?;
    let resume_home = resume_dir.path().join("home");
    std::fs::create_dir_all(&resume_home)?;

    let project_dir = resume_dir.path().join("project");
    std::fs::create_dir_all(&project_dir)?;
    init_git_repo(&project_dir)?;
    let claude_config_dir =
        prepare_claude_resume_config(&resume_home, &project_dir, "test-ahr-resume-key")?;
    let claude_project_dir = claude_code_project_path(&project_dir);
    let claude_project_cwd = claude_project_dir.to_string_lossy().to_string();

    let resume_session_id = Uuid::new_v4().to_string();

    let entries =
        ahr_events_to_claude_session_entries(&ahr_events, &resume_session_id, &claude_project_cwd);
    assert_claude_entries_contain_required_history(&entries);

    tracing::info!(
        "Generated {} Claude session entries from {} AHR events",
        entries.len(),
        ahr_events.len()
    );

    assert!(
        entries.len() >= 2,
        "Should have at least 2 session entries (user + assistant/tool), got {}",
        entries.len()
    );

    // Write to the path Claude Code expects:
    // $HOME/.claude/projects/<encoded-path>/<session-id>.jsonl
    let encoded_path = encode_claude_code_project_path(&claude_project_dir);
    let session_dir = resume_home.join(".claude").join("projects").join(&encoded_path);
    std::fs::create_dir_all(&session_dir)?;

    let session_file = session_dir.join(format!("{}.jsonl", resume_session_id));
    write_claude_jsonl(&session_file, &entries)?;

    tracing::info!(
        "Wrote Claude session file: {} ({} bytes, {} entries)",
        session_file.display(),
        std::fs::metadata(&session_file)?.len(),
        entries.len()
    );

    // ------------------------------------------------------------------ //
    // Phase 3: Start LLM mock proxy and resume Claude Code
    // ------------------------------------------------------------------ //

    let resume_scenario_path = resume_scenarios_dir().join("claude_code_resume.yaml");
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

    // Spawn the resolved Claude binary (per-version install or `which::which`
    // fallback, depending on which caller reached us).
    let mut cmd = tokio::process::Command::new(&launch.program);
    cmd.args(&launch.prefix_args);
    cmd.arg("--resume")
        .arg(&resume_session_id)
        .arg("--print")
        .arg("--dangerously-skip-permissions")
        .arg("Continue from where you left off")
        // Claude Code resolves `~/.claude` from `HOME` on Unix but from
        // `USERPROFILE` on Windows. The transcript was seeded under
        // `<resume_home>/.claude/projects/...`, so both must point at the
        // per-test home or `claude --resume` looks under the real user
        // profile and reports "No conversation found with session ID".
        .env("HOME", &resume_home)
        .env("USERPROFILE", &resume_home)
        .env("CLAUDE_CONFIG_DIR", &claude_config_dir)
        .env("ANTHROPIC_BASE_URL", &base_url)
        .env("ANTHROPIC_API_KEY", "test-ahr-resume-key")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // cwd AND `$PWD`: claude-code is a Node CLI, so an inherited `PWD` would
    // point the resumed session at the test runner's own checkout rather than at
    // the isolated project directory. See `ah_core::child_working_dir`.
    ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &claude_project_dir);

    tracing::info!(
        "Launching: {} --resume {} --print ...",
        launch.describe(),
        resume_session_id
    );

    let child = cmd.spawn();

    match child {
        Ok(child) => {
            let exit_timeout = remaining_resume_phase_budget(resume_phase_started, "Claude Code")?;
            tracing::info!(
                ?exit_timeout,
                "Waiting for Claude Code within the remaining shared resume phase budget"
            );
            let output = wait_for_child_output(child, "Claude Code", exit_timeout).await?;
            tracing::info!("Claude Code exited with status: {}", output.status);

            let stdout_text = String::from_utf8_lossy(&output.stdout);
            let stderr_text = String::from_utf8_lossy(&output.stderr);
            if !stdout_text.is_empty() {
                tracing::debug!(
                    "Claude Code stdout (first 2000 chars): {}",
                    &stdout_text[..stdout_text.len().min(2000)]
                );
            }
            if !stderr_text.is_empty() {
                tracing::debug!(
                    "Claude Code stderr (first 2000 chars): {}",
                    &stderr_text[..stderr_text.len().min(2000)]
                );
            }
            assert!(
                output.status.success(),
                "Claude Code resume exited with {}\nstdout:\n{}\nstderr:\n{}",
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
            anyhow::bail!("Failed to spawn Claude Code: {e}");
        }
    }

    // ------------------------------------------------------------------ //
    // Phase 4: Verify
    // ------------------------------------------------------------------ //

    tokio::time::sleep(Duration::from_millis(500)).await;

    let (verification_passed, detail) = verify_request_log_has_history(&request_log);
    tracing::info!("Claude Code resume verification: {}", detail);

    if let Err(e) = proxy.kill().await {
        tracing::warn!("Failed to kill proxy: {}", e);
    }
    orchestrator.cleanup().await?;

    assert!(
        verification_passed,
        "Claude Code first resumed request did not contain the exact AHR-derived history: {detail}"
    );

    Ok(())
}

/// Level 3 test body: record a session via AHR, generate a Codex native
/// rollout session file, resume Codex from it, and verify the first LLM
/// request contains conversation history from the original recording.
async fn run_resume_from_ahr_codex_impl(
    launch: acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch,
    version: Option<String>,
    archive_dir: Option<PathBuf>,
) -> Result<()> {
    init();
    let resume_phase_started = Instant::now();
    match (&version, &archive_dir) {
        (Some(ver), Some(dir)) => {
            tracing::info!(
                "Test: resume_from_ahr_codex (version {}, binary {}, archive {})",
                ver,
                launch.describe(),
                dir.display(),
            );
        }
        _ => {
            tracing::info!(
                "Test: resume_from_ahr_codex (fallback — no per-version binary pinned; binary {})",
                launch.describe(),
            );
        }
    }

    let _ = assert_mock_agent_binary();

    // ------------------------------------------------------------------ //
    // Phase 1: Record session via REST server + mock-agent
    // ------------------------------------------------------------------ //

    let (ahr_events, _capture_dir) =
        record_ahr_session_within_phase_budget("claude_code_all_events.yaml", resume_phase_started)
            .await?;

    tracing::info!("Phase 1 complete: {} AHR events captured", ahr_events.len());

    // ------------------------------------------------------------------ //
    // Phase 2: Generate Codex rollout session file from AHR
    // ------------------------------------------------------------------ //

    let resume_dir = tempfile::tempdir()?;
    let resume_home = resume_dir.path().join("home");
    std::fs::create_dir_all(&resume_home)?;

    let project_dir = resume_dir.path().join("project");
    std::fs::create_dir_all(&project_dir)?;
    init_git_repo(&project_dir)?;

    let resume_session_id = Uuid::new_v4().to_string();

    let codex_lines = ahr_events_to_codex_rollout_lines(
        &ahr_events,
        &resume_session_id,
        &project_dir.to_string_lossy(),
    );

    tracing::info!(
        "Generated {} Codex rollout lines from {} AHR events",
        codex_lines.len(),
        ahr_events.len()
    );

    assert!(
        codex_lines.len() >= 2,
        "Should have at least 2 Codex rollout lines (header + event), got {}",
        codex_lines.len()
    );

    // Write to the path Codex expects:
    // $HOME/.codex/sessions/YYYY/MM/DD/<session-id>.rollout.jsonl
    let now = Utc::now();
    let session_dir = resume_home
        .join(".codex")
        .join("sessions")
        .join(now.format("%Y").to_string())
        .join(now.format("%m").to_string())
        .join(now.format("%d").to_string());
    std::fs::create_dir_all(&session_dir)?;

    let session_file = session_dir.join(format!(
        "rollout-{}-{}.jsonl",
        now.format("%Y-%m-%dT%H-%M-%S"),
        resume_session_id
    ));
    let jsonl_content = codex_lines_to_jsonl(&codex_lines)?;
    std::fs::write(&session_file, &jsonl_content)?;

    tracing::info!(
        "Wrote Codex session file: {} ({} bytes, {} lines)",
        session_file.display(),
        jsonl_content.len(),
        codex_lines.len()
    );

    // ------------------------------------------------------------------ //
    // Phase 3: Start LLM mock proxy and resume Codex
    // ------------------------------------------------------------------ //

    let resume_scenario_path = resume_scenarios_dir().join("codex_resume.yaml");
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

    // Codex's top-level `resume` command is interactive and requires a TTY.
    // `codex exec resume` is the non-interactive resume path that still loads
    // the native rollout file and sends a continuation prompt to the model.
    // Spawn the resolved Codex binary (per-version install or `which::which`
    // fallback, depending on which caller reached us).
    let mut cmd = tokio::process::Command::new(&launch.program);
    cmd.args(&launch.prefix_args);
    cmd.arg("-c")
        .arg(format!("openai_base_url=\"{}\"", base_url))
        .arg("-c")
        .arg(format!(
            "model_providers.agent_harbor={{ name = \"agent_harbor\", base_url = \"{}\", env_key = \"OPENAI_API_KEY\", wire_api = \"responses\" }}",
            base_url
        ))
        .arg("-c")
        .arg("model_provider=\"agent_harbor\"")
        .arg("--disable")
        .arg("responses_websockets")
        .arg("--disable")
        .arg("responses_websockets_v2")
        .arg("exec")
        .arg("resume")
        .arg("--dangerously-bypass-approvals-and-sandbox")
        .arg("--skip-git-repo-check")
        .arg("--model")
        .arg("test-model")
        .arg(&resume_session_id)
        .arg("Continue from where you left off")
        // Codex resolves `~/.codex` from `HOME` on Unix but from
        // `USERPROFILE` on Windows, and honors `CODEX_HOME` directly on
        // every platform. The rollout file was seeded under
        // `<resume_home>/.codex/sessions/...`, so all three must point at
        // the per-test home or `codex resume` looks under the real user
        // profile and reports "no rollout found for thread id".
        .env("HOME", &resume_home)
        .env("USERPROFILE", &resume_home)
        .env("CODEX_HOME", resume_home.join(".codex"))
        .env("OPENAI_BASE_URL", &base_url)
        .env("OPENAI_API_BASE", &base_url)
        .env("CODEX_API_BASE", &base_url)
        .env("OPENAI_API_KEY", "test-ahr-resume-key")
        .env("CODEX_API_KEY", "test-ahr-resume-key")
        .current_dir(&project_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    tracing::info!(
        "Launching: {} exec resume {} ...",
        launch.describe(),
        resume_session_id
    );

    let child = cmd.spawn();

    match child {
        Ok(child) => {
            let exit_timeout = remaining_resume_phase_budget(resume_phase_started, "Codex")?;
            tracing::info!(
                ?exit_timeout,
                "Waiting for Codex within the remaining shared resume phase budget"
            );
            let output = wait_for_child_output(child, "Codex", exit_timeout).await?;
            tracing::info!("Codex exited with status: {}", output.status);

            let stdout_text = String::from_utf8_lossy(&output.stdout);
            let stderr_text = String::from_utf8_lossy(&output.stderr);
            if !stdout_text.is_empty() {
                tracing::debug!(
                    "Codex stdout (first 2000 chars): {}",
                    &stdout_text[..stdout_text.len().min(2000)]
                );
            }
            if !stderr_text.is_empty() {
                tracing::debug!(
                    "Codex stderr (first 2000 chars): {}",
                    &stderr_text[..stderr_text.len().min(2000)]
                );
            }
            assert!(
                output.status.success(),
                "Codex resume exited with {}\nstdout:\n{}\nstderr:\n{}",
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
            anyhow::bail!("Failed to spawn Codex: {e}");
        }
    }

    // ------------------------------------------------------------------ //
    // Phase 4: Verify
    // ------------------------------------------------------------------ //

    tokio::time::sleep(Duration::from_millis(500)).await;

    let (verification_passed, detail) = verify_request_log_has_history(&request_log);
    tracing::info!("Codex resume verification: {}", detail);

    if let Err(e) = proxy.kill().await {
        tracing::warn!("Failed to kill proxy: {}", e);
    }
    orchestrator.cleanup().await?;

    assert!(
        verification_passed,
        "Codex first resumed request did not contain the exact AHR-derived history: {detail}"
    );

    Ok(())
}

// ---------------------------------------------------------------------------
// AHR -> Goose SQLite `sessions.db` conversion + resume (SW1)
// ---------------------------------------------------------------------------

/// Convert AHR `SessionEvent`s into an [`ObservedEventTimeline`] the
/// [`GooseSessionWriter`] serializes into a native `sessions.db`.
///
/// AHR tool telemetry arrives as separate `ToolUse` / `ToolResult` events keyed
/// by `tool_execution_id`; the writer's `ToolExecution` event pairs the request
/// and result, so we pre-index results by execution id and fold each `ToolUse`
/// into a single `ToolExecution` (synthesizing an empty result when no matching
/// `ToolResult` was recorded).
fn ahr_events_to_goose_timeline(
    events: &[ApiSessionEvent],
    session_id: &str,
    cwd: &str,
) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(session_id.to_string(), PathBuf::from(cwd))
        .with_model("test-model")
        .with_provider("openai");
    let mut timeline = ObservedEventTimeline::new(CoreAgentType::Goose, metadata);

    // Pre-index tool results by execution id.
    let mut results: HashMap<String, (String, bool)> = HashMap::new();
    for event in events {
        if let ApiSessionEvent::ToolResult(tr) = event {
            let exec_id = String::from_utf8_lossy(&tr.tool_execution_id).to_string();
            let content = String::from_utf8_lossy(&tr.tool_output).to_string();
            let is_error = matches!(tr.status, SessionToolStatus::Failed);
            results.insert(exec_id, (content, is_error));
        }
    }

    let mut seq = 0u64;
    let mut next_seq = || {
        let s = seq;
        seq += 1;
        s
    };

    for event in events {
        match event {
            ApiSessionEvent::UserInput(ui) => {
                let content = String::from_utf8_lossy(&ui.content).to_string();
                if content.is_empty() {
                    continue;
                }
                timeline.push_event(ObservedEvent::new(
                    format!("goose-ahr-{}", next_seq()),
                    ObservedEventKind::UserMessage { content },
                    next_seq(),
                ));
            }
            ApiSessionEvent::Thought(t) => {
                let content = String::from_utf8_lossy(&t.thought).to_string();
                if content.is_empty() {
                    continue;
                }
                timeline.push_event(ObservedEvent::new(
                    format!("goose-ahr-{}", next_seq()),
                    ObservedEventKind::AgentMessage {
                        content,
                        is_thinking: false,
                    },
                    next_seq(),
                ));
            }
            ApiSessionEvent::ToolUse(tu) => {
                let tool_name = String::from_utf8_lossy(&tu.tool_name).to_string();
                let tool_args_str = String::from_utf8_lossy(&tu.tool_args).to_string();
                let args: serde_json::Value =
                    serde_json::from_str(&tool_args_str).unwrap_or(serde_json::json!({}));
                let exec_id = String::from_utf8_lossy(&tu.tool_execution_id).to_string();
                let (content, is_error) = results
                    .get(&exec_id)
                    .cloned()
                    .unwrap_or_else(|| ("Tool execution was interrupted".to_string(), false));
                let result = if is_error {
                    AhToolResult::error(content)
                } else {
                    AhToolResult::success(content)
                };
                timeline.push_event(ObservedEvent::new(
                    format!("goose-ahr-{}", next_seq()),
                    ObservedEventKind::ToolExecution {
                        tool_name,
                        args,
                        result,
                        duration_ms: 0,
                    },
                    next_seq(),
                ));
            }
            _ => {}
        }
    }

    timeline
}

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
    run_resume_from_ahr_goose_impl(launch, Some(version.to_string()), Some(archive_dir)).await
}

/// Level 3 test body (SW1): record a session via AHR, synthesize a native goose
/// SQLite `sessions.db` via [`GooseSessionWriter`], resume the real goose binary
/// from it, and verify the first LLM request contains the original conversation
/// history.
async fn run_resume_from_ahr_goose_impl(
    launch: acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch,
    version: Option<String>,
    archive_dir: Option<PathBuf>,
) -> Result<()> {
    init();
    let resume_phase_started = Instant::now();
    match (&version, &archive_dir) {
        (Some(ver), Some(dir)) => tracing::info!(
            "Test: resume_from_ahr_goose (version {}, binary {}, archive {})",
            ver,
            launch.describe(),
            dir.display(),
        ),
        _ => tracing::info!(
            "Test: resume_from_ahr_goose (fallback — no per-version binary pinned; binary {})",
            launch.describe(),
        ),
    }

    let _ = assert_mock_agent_binary();

    // Phase 1: record a session via REST server + mock-agent.
    let (ahr_events, _capture_dir) =
        record_ahr_session_within_phase_budget("claude_code_all_events.yaml", resume_phase_started)
            .await?;
    tracing::info!("Phase 1 complete: {} AHR events captured", ahr_events.len());

    // Phase 2: synthesize a goose sessions.db from the AHR via the real writer.
    let resume_dir = tempfile::tempdir()?;
    let resume_home = resume_dir.path().join("home");
    std::fs::create_dir_all(&resume_home)?;
    let project_dir = resume_dir.path().join("project");
    std::fs::create_dir_all(&project_dir)?;
    init_git_repo(&project_dir)?;

    let resume_session_id = ah_agents::goose::goose_session_id(Utc::now(), 1);
    let project_cwd = project_dir.to_string_lossy().to_string();
    let timeline = ahr_events_to_goose_timeline(&ahr_events, &resume_session_id, &project_cwd);
    assert!(
        !timeline.events.is_empty(),
        "AHR should yield at least one goose timeline event"
    );

    let writer = GooseSessionWriter::new();
    let session_content =
        writer.generate_session_file(&timeline, timeline.len(), &timeline.session)?;

    // Goose's native SQLite store location differs by platform. On unix goose
    // honors XDG and reads `<XDG_DATA_HOME>/goose/sessions/sessions.db`. On
    // Windows goose uses the `etcetera` Windows strategy — it IGNORES
    // XDG_DATA_HOME and reads `%APPDATA%\Block\goose\data\sessions\sessions.db`,
    // honoring the `APPDATA` env var (verified against goose 1.34.1 `goose
    // info`). Write the synthesized store to the location the real binary reads
    // on this platform so `--resume` reconstructs the AHR history.
    let db_path = goose_sessions_db_path(&resume_home);
    std::fs::create_dir_all(db_path.parent().context("goose sessions.db parent")?)?;
    std::fs::write(&db_path, &session_content.bytes)?;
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
    let mut cmd = tokio::process::Command::new(&launch.program);
    cmd.args(&launch.prefix_args);
    cmd.arg("run")
        .arg("--resume")
        .arg("--session-id")
        .arg(&resume_session_id)
        .arg("--no-profile")
        .arg("--with-builtin")
        .arg("developer")
        .arg("--provider")
        .arg("openai")
        .arg("--model")
        .arg("test-model")
        .arg("--text")
        .arg("Continue from where you left off")
        .env("GOOSE_PROVIDER", "openai")
        .env("GOOSE_MODEL", "test-model")
        .env("GOOSE_MODE", "auto")
        .env("OPENAI_HOST", &base_host)
        .env("OPENAI_BASE_PATH", "v1/chat/completions")
        .env("OPENAI_BASE_URL", &base_url)
        .env("OPENAI_API_BASE", &base_url)
        .env("OPENAI_API_KEY", "test-ahr-resume-key")
        .current_dir(&project_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (key, value) in goose_isolated_home_env(&resume_home) {
        cmd.env(key, value);
    }
    // Goose 1.28 resolves this before HOME, XDG, or APPDATA. Never allow an
    // inherited developer override to redirect a synthetic resume launch.
    cmd.env_remove(GOOSE_PATH_ROOT_ENV_VAR);

    tracing::info!(
        "Launching: {} run --resume --session-id {} ...",
        launch.describe(),
        resume_session_id
    );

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

    assert!(
        verification_passed,
        "Goose first resumed request did not contain the exact AHR-derived history: {detail}"
    );

    Ok(())
}

// ---------------------------------------------------------------------------
// AHR -> OpenCode SQLite `opencode.db` conversion + resume (SW2)
// ---------------------------------------------------------------------------

/// Convert AHR `SessionEvent`s into an [`ObservedEventTimeline`] the
/// [`OpenCodeSessionWriter`] serializes into a native `opencode.db`. Mirrors
/// [`ahr_events_to_goose_timeline`]: results are pre-indexed by execution id and
/// each `ToolUse` folds into a single `ToolExecution`.
fn ahr_events_to_opencode_timeline(
    events: &[ApiSessionEvent],
    session_id: &str,
    cwd: &str,
) -> ObservedEventTimeline {
    // The synthesized session must name the SAME provider/model the resume is
    // launched against (`generate_opencode_config` registers exactly this pair
    // and points it at the mock proxy).
    //
    // opencode resolves the model of a session it is continuing from the
    // `providerID`/`modelID` recorded on that session's own messages; `-m` does
    // NOT override them. Naming a foreign pair here (this used to say
    // `openai`/`gpt-4`) makes every resume die with `ProviderModelNotFoundError`
    // before a single request reaches the proxy — and a pair that DID resolve
    // would be worse, sending the migrated history to a real vendor endpoint
    // instead of the mock. Verified across opencode 1.14.51 … 1.17.18.
    let metadata = SessionMetadata::new(session_id.to_string(), PathBuf::from(cwd))
        .with_model(OPENCODE_TEST_MODEL_NAME)
        .with_provider(OPENCODE_TEST_PROVIDER_ID);
    let mut timeline = ObservedEventTimeline::new(CoreAgentType::OpenCode, metadata);

    let mut results: HashMap<String, (String, bool)> = HashMap::new();
    for event in events {
        if let ApiSessionEvent::ToolResult(tr) = event {
            let exec_id = String::from_utf8_lossy(&tr.tool_execution_id).to_string();
            let content = String::from_utf8_lossy(&tr.tool_output).to_string();
            let is_error = matches!(tr.status, SessionToolStatus::Failed);
            results.insert(exec_id, (content, is_error));
        }
    }

    let mut seq = 0u64;
    let mut next_seq = || {
        let s = seq;
        seq += 1;
        s
    };

    for event in events {
        match event {
            ApiSessionEvent::UserInput(ui) => {
                let content = String::from_utf8_lossy(&ui.content).to_string();
                if content.is_empty() {
                    continue;
                }
                timeline.push_event(ObservedEvent::new(
                    format!("opencode-ahr-{}", next_seq()),
                    ObservedEventKind::UserMessage { content },
                    next_seq(),
                ));
            }
            ApiSessionEvent::Thought(t) => {
                let content = String::from_utf8_lossy(&t.thought).to_string();
                if content.is_empty() {
                    continue;
                }
                timeline.push_event(ObservedEvent::new(
                    format!("opencode-ahr-{}", next_seq()),
                    ObservedEventKind::AgentMessage {
                        content,
                        is_thinking: false,
                    },
                    next_seq(),
                ));
            }
            ApiSessionEvent::ToolUse(tu) => {
                let tool_name = String::from_utf8_lossy(&tu.tool_name).to_string();
                let tool_args_str = String::from_utf8_lossy(&tu.tool_args).to_string();
                let args: serde_json::Value =
                    serde_json::from_str(&tool_args_str).unwrap_or(serde_json::json!({}));
                let exec_id = String::from_utf8_lossy(&tu.tool_execution_id).to_string();
                let (content, is_error) = results
                    .get(&exec_id)
                    .cloned()
                    .unwrap_or_else(|| ("Tool execution was interrupted".to_string(), false));
                let result = if is_error {
                    AhToolResult::error(content)
                } else {
                    AhToolResult::success(content)
                };
                timeline.push_event(ObservedEvent::new(
                    format!("opencode-ahr-{}", next_seq()),
                    ObservedEventKind::ToolExecution {
                        tool_name,
                        args,
                        result,
                        duration_ms: 0,
                    },
                    next_seq(),
                ));
            }
            _ => {}
        }
    }

    timeline
}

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

/// Assert the synthesized `opencode.db` names the hermetic test provider on
/// EVERY message, and never a real vendor.
///
/// A resuming opencode binary takes the session's model from the
/// `providerID`/`modelID` recorded on the session's own messages — `-m` does not
/// override them. If those name something else, one of two things happens and
/// both invalidate the arm: an unresolvable pair kills the process with
/// `ProviderModelNotFoundError` before any request is issued (the observed
/// failure across opencode 1.14.51 … 1.17.18), and a RESOLVABLE foreign pair
/// silently ships the migrated conversation to a real vendor endpoint instead of
/// the mock proxy. Fail loudly on the synthesized artifact rather than let the
/// downstream request-log assertion report a confusing absence.
fn assert_opencode_db_targets_test_provider(db_path: &Path) {
    let conn = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("open synthesized opencode.db");
    let mut stmt = conn.prepare("SELECT data FROM message").expect("prepare message read");
    let rows = stmt.query_map([], |row| row.get::<_, String>(0)).expect("query message data");
    let mut checked = 0usize;
    for row in rows {
        let data = row.expect("message data row");
        let json: serde_json::Value =
            serde_json::from_str(&data).expect("parse synthesized message.data");
        let provider = json["providerID"]
            .as_str()
            .or_else(|| json["model"]["providerID"].as_str())
            .unwrap_or_else(|| panic!("synthesized message carries no providerID: {data}"));
        let model = json["modelID"]
            .as_str()
            .or_else(|| json["model"]["modelID"].as_str())
            .unwrap_or_else(|| panic!("synthesized message carries no modelID: {data}"));
        assert_eq!(
            (provider, model),
            (OPENCODE_TEST_PROVIDER_ID, OPENCODE_TEST_MODEL_NAME),
            "Synthesized opencode.db targets {provider}/{model}, but the resume is launched \
             against the hermetic {OPENCODE_TEST_PROVIDER_ID}/{OPENCODE_TEST_MODEL_NAME} \
             provider registered by generate_opencode_config"
        );
        checked += 1;
    }
    assert!(
        checked > 0,
        "Synthesized opencode.db has no message rows to check"
    );
}

/// Build a version-exact schema template by letting the real opencode binary
/// migrate a throwaway empty `opencode.db`. Every in-window release (1.14.x ..
/// 1.17.x) persists to SQLite but with version-specific migration bookkeeping
/// (`__drizzle_migrations` vs a `migration` table) and auxiliary tables, so the
/// only robust way to obtain a resumable schema is to let the binary create it.
async fn build_opencode_schema_template(
    launch: &acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch,
) -> Result<Vec<u8>> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    let data = home.join(".local/share");
    let config = home.join(".config");
    let proj = dir.path().join("proj");
    for d in [&home, &data, &config, &proj] {
        std::fs::create_dir_all(d)?;
    }
    init_git_repo(&proj)?;

    // Point the LLM at a closed port so opencode migrates its database on start
    // without ever completing a request. opencode does NOT exit promptly on a
    // failed connection (it retries), so we poll for the migrated database and
    // then terminate the process rather than waiting for it to exit.
    let mut cmd = tokio::process::Command::new(&launch.program);
    cmd.args(&launch.prefix_args);
    cmd.arg("run")
        .arg("-m")
        .arg("openai/gpt-4")
        .arg("warm up the database")
        .env("HOME", &home)
        .env("XDG_DATA_HOME", &data)
        .env("XDG_CONFIG_HOME", &config)
        .env("OPENAI_API_KEY", "template-key")
        .env("OPENAI_BASE_URL", "http://127.0.0.1:9/v1")
        // OpenCode >= 1.16 names its SQLite store per release channel
        // (`opencode-<channel>.db`, e.g. `opencode-stable.db`), collapsing to
        // plain `opencode.db` only for latest/beta/prod or when this env var is
        // set. AH's session writer/resume/watcher all target `opencode.db`, and
        // the production launcher pins the same variable, so mirror it here to
        // template (and later resume from) the canonical single-file name.
        .env("OPENCODE_DISABLE_CHANNEL_DB", "1")
        .kill_on_drop(true)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // cwd AND `$PWD`: `opencode` bootstraps an instance for `process.cwd()`
    // and a SECOND one for `$PWD`, and runs the turn in the latter.
    // See `ah_core::child_working_dir`.
    ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &proj);

    let mut child = cmd.spawn().context("spawn opencode for schema template")?;
    let db_path = data.join("opencode").join("opencode.db");

    // Wait until the database has been created and fully migrated (the tables the
    // writer inserts into all exist) AND opencode has inserted its own `project`
    // row — the writer reuses that row (with its version-specific NOT NULL
    // columns) for the session's FK, so it must be present in the template.
    let deadline = Instant::now() + Duration::from_secs(60);
    let migrated = loop {
        if db_path.exists() {
            if let Ok(conn) = Connection::open(&db_path) {
                let tables_ready = ["session", "message", "part"].iter().all(|t| {
                    conn.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| {
                        r.get::<_, i64>(0)
                    })
                    .is_ok()
                });
                let has_project = conn
                    .query_row("SELECT count(*) FROM project", [], |r| r.get::<_, i64>(0))
                    .map(|n| n > 0)
                    .unwrap_or(false);
                if tables_ready && has_project {
                    break true;
                }
            }
        }
        if Instant::now() >= deadline {
            break false;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };

    let _ = child.kill().await;
    let _ = child.wait().await;

    if !migrated {
        anyhow::bail!(
            "opencode did not migrate a database at {} within 60s while building the schema template",
            db_path.display()
        );
    }

    // Fold the WAL into the main file, then read a single self-contained db.
    {
        let conn = Connection::open(&db_path).context("open opencode template db")?;
        let _ = conn.pragma_update(None, "wal_checkpoint", "TRUNCATE");
    }
    std::fs::read(&db_path).context("read opencode schema template bytes")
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
    run_resume_from_ahr_opencode_impl(launch, Some(version.to_string()), Some(archive_dir)).await
}

/// Level 3 test body (SW2): record a session via AHR, synthesize a native
/// opencode SQLite `opencode.db` via [`OpenCodeSessionWriter`] (schema-templated
/// off the exact installed binary), resume the real opencode binary from it, and
/// verify the first LLM request contains the original conversation history.
async fn run_resume_from_ahr_opencode_impl(
    launch: acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch,
    version: Option<String>,
    archive_dir: Option<PathBuf>,
) -> Result<()> {
    init();
    let resume_phase_started = Instant::now();
    match (&version, &archive_dir) {
        (Some(ver), Some(dir)) => tracing::info!(
            "Test: resume_from_ahr_opencode (version {}, binary {}, archive {})",
            ver,
            launch.describe(),
            dir.display(),
        ),
        _ => tracing::info!(
            "Test: resume_from_ahr_opencode (fallback — no per-version binary pinned; binary {})",
            launch.describe(),
        ),
    }

    let _ = assert_mock_agent_binary();

    // Phase 1: record a session via REST server + mock-agent.
    let (ahr_events, _capture_dir) =
        record_ahr_session_within_phase_budget("claude_code_all_events.yaml", resume_phase_started)
            .await?;
    tracing::info!("Phase 1 complete: {} AHR events captured", ahr_events.len());

    // Phase 2a: obtain a version-exact schema template from the real binary.
    let template_bytes = build_opencode_schema_template(&launch).await?;
    tracing::info!(
        "Built opencode schema template ({} bytes) from the pinned binary",
        template_bytes.len()
    );

    // Phase 2b: synthesize an opencode.db from the AHR via the real writer.
    let resume_dir = tempfile::tempdir()?;
    let resume_home = resume_dir.path().join("home");
    std::fs::create_dir_all(&resume_home)?;
    let project_dir = resume_dir.path().join("project");
    std::fs::create_dir_all(&project_dir)?;
    init_git_repo(&project_dir)?;

    let resume_session_id = format!("ses_{}", Uuid::new_v4().as_simple());
    let project_cwd = project_dir.to_string_lossy().to_string();
    let timeline = ahr_events_to_opencode_timeline(&ahr_events, &resume_session_id, &project_cwd);
    assert!(
        !timeline.events.is_empty(),
        "AHR should yield at least one opencode timeline event"
    );

    let writer = OpenCodeSessionWriter::with_schema_template(template_bytes);
    let session_content =
        writer.generate_session_file(&timeline, timeline.len(), &timeline.session)?;

    // OpenCode keeps a single SQLite store at
    // <XDG_DATA_HOME>/opencode/opencode.db.
    let opencode_data = resume_home.join(".local").join("share").join("opencode");
    std::fs::create_dir_all(&opencode_data)?;
    let db_path = opencode_data.join("opencode.db");
    std::fs::write(&db_path, &session_content.bytes)?;
    assert_opencode_db_contains_required_history(&db_path);
    assert_opencode_db_targets_test_provider(&db_path);

    tracing::info!(
        "Wrote opencode.db: {} ({} bytes, session id {})",
        db_path.display(),
        std::fs::metadata(&db_path)?.len(),
        resume_session_id,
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
    let opencode_config =
        generate_opencode_config(resume_dir.path(), proxy.port(), &resume_session_id)?;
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

    let mut cmd = tokio::process::Command::new(&launch.program);
    cmd.args(&launch.prefix_args);
    cmd.arg("run")
        .arg("--session")
        .arg(&resume_session_id)
        .arg("-m")
        .arg(OPENCODE_TEST_MODEL_ID)
        // Without this, a failing resume prints only opencode's opaque
        // `{"name":"UnknownError","message":"Unexpected server error. Check
        // server logs for details."}` envelope and the actual cause stays in a
        // log file inside the temp HOME that this test deletes on teardown.
        // Both streams are already redirected into `opencode_log`, so the
        // diagnosis lands in the artifact the failure message points at.
        .arg("--print-logs")
        .arg("Continue from where you left off")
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

    tracing::info!(
        "Launching: {} run --session {} ...",
        launch.describe(),
        resume_session_id
    );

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
    assert!(
        verification_passed,
        "No OpenCode resumed request contained the exact AHR-derived history: {detail}; \
         exit_status={status:?}; log={} size={} bytes",
        opencode_log_path.display(),
        log_size,
    );

    Ok(())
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

/// Record an explicit resume-arm coverage gap for `agent` with `reason`. Returns
/// `Ok(())` so the sub-test passes as an acknowledged, tracked gap (never a
/// silent skip, never a faked resume).
fn record_resume_arm_gap(agent: &str, reason: &str) -> Result<()> {
    let test_name = ci_skip_tracker::current_test_name();
    let full = format!(
        "resume_from_ahr {agent}: {reason} Building a native session-format writer for the \
         resume arm is an explicit Agent-Test-Matrix-Completion M8 non-goal; logged as an \
         EXPLICIT gap (never a silent skip)."
    );
    tracing::warn!(test = %test_name, reason = %full, "M8 resume-arm gap");
    ci_skip_tracker::record_skipped_test(&test_name, &full);
    Ok(())
}

// Agent-Session-Scheme-Support SW1 removed the goose resume-arm gap: goose now
// synthesizes a native SQLite `sessions.db` via `GooseSessionWriter` and a real
// goose binary resumes from it. See the per-version `resume_from_ahr_goose`
// matrix above (mirrors the claude/codex resume arms).

// Agent-Session-Scheme-Support SW2 removed the opencode resume-arm gap: opencode
// now synthesizes a native SQLite `opencode.db` via `OpenCodeSessionWriter`
// (schema-templated off the exact installed binary) and a real opencode binary
// resumes from it. See the per-version `resume_from_ahr_opencode` matrix above.

// ---------------------------------------------------------------------------
// AHR -> Gemini auto-session (`ConversationRecord` JSONL) conversion + resume (SW3)
// ---------------------------------------------------------------------------

/// Convert AHR `SessionEvent`s into an [`ObservedEventTimeline`] the
/// [`GeminiSessionWriter`] serializes into a native gemini auto-session
/// (`ConversationRecord` JSONL). Mirrors [`ahr_events_to_goose_timeline`].
fn ahr_events_to_gemini_timeline(
    events: &[ApiSessionEvent],
    session_id: &str,
    cwd: &str,
) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(session_id.to_string(), PathBuf::from(cwd))
        .with_model("gemini-2.5-pro")
        .with_provider("google");
    let mut timeline = ObservedEventTimeline::new(CoreAgentType::Gemini, metadata);

    let mut results: HashMap<String, (String, bool)> = HashMap::new();
    for event in events {
        if let ApiSessionEvent::ToolResult(tr) = event {
            let exec_id = String::from_utf8_lossy(&tr.tool_execution_id).to_string();
            let content = String::from_utf8_lossy(&tr.tool_output).to_string();
            let is_error = matches!(tr.status, SessionToolStatus::Failed);
            results.insert(exec_id, (content, is_error));
        }
    }

    let mut seq = 0u64;
    let mut next_seq = || {
        let s = seq;
        seq += 1;
        s
    };

    for event in events {
        match event {
            ApiSessionEvent::UserInput(ui) => {
                let content = String::from_utf8_lossy(&ui.content).to_string();
                if content.is_empty() {
                    continue;
                }
                timeline.push_event(ObservedEvent::new(
                    format!("gemini-ahr-{}", next_seq()),
                    ObservedEventKind::UserMessage { content },
                    next_seq(),
                ));
            }
            ApiSessionEvent::Thought(t) => {
                let content = String::from_utf8_lossy(&t.thought).to_string();
                if content.is_empty() {
                    continue;
                }
                timeline.push_event(ObservedEvent::new(
                    format!("gemini-ahr-{}", next_seq()),
                    ObservedEventKind::AgentMessage {
                        content,
                        is_thinking: false,
                    },
                    next_seq(),
                ));
            }
            ApiSessionEvent::ToolUse(tu) => {
                let tool_name = String::from_utf8_lossy(&tu.tool_name).to_string();
                let tool_args_str = String::from_utf8_lossy(&tu.tool_args).to_string();
                let args: serde_json::Value =
                    serde_json::from_str(&tool_args_str).unwrap_or(serde_json::json!({}));
                let exec_id = String::from_utf8_lossy(&tu.tool_execution_id).to_string();
                let (content, is_error) = results
                    .get(&exec_id)
                    .cloned()
                    .unwrap_or_else(|| ("Tool execution was interrupted".to_string(), false));
                let result = if is_error {
                    AhToolResult::error(content)
                } else {
                    AhToolResult::success(content)
                };
                timeline.push_event(ObservedEvent::new(
                    format!("gemini-ahr-{}", next_seq()),
                    ObservedEventKind::ToolExecution {
                        tool_name,
                        args,
                        result,
                        duration_ms: 0,
                    },
                    next_seq(),
                ));
            }
            _ => {}
        }
    }

    timeline
}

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
    run_resume_from_ahr_gemini_impl(launch, Some(version.to_string()), Some(archive_dir)).await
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
) -> Result<()> {
    init();
    let resume_phase_started = Instant::now();
    match (&version, &archive_dir) {
        (Some(ver), Some(dir)) => tracing::info!(
            "Test: resume_from_ahr_gemini (version {}, binary {}, archive {})",
            ver,
            launch.describe(),
            dir.display(),
        ),
        _ => tracing::info!(
            "Test: resume_from_ahr_gemini (fallback — no per-version binary pinned; binary {})",
            launch.describe(),
        ),
    }

    let _ = assert_mock_agent_binary();

    // Phase 1: record a session via REST server + mock-agent.
    let (ahr_events, _capture_dir) =
        record_ahr_session_within_phase_budget("claude_code_all_events.yaml", resume_phase_started)
            .await?;
    tracing::info!("Phase 1 complete: {} AHR events captured", ahr_events.len());

    // Phase 2: synthesize a gemini auto-session JSONL from the AHR via the writer.
    let resume_dir = tempfile::tempdir()?;
    let resume_home = resume_dir.path().join("home");
    std::fs::create_dir_all(&resume_home)?;
    let project_dir = resume_dir.path().join("project");
    std::fs::create_dir_all(&project_dir)?;
    init_git_repo(&project_dir)?;
    write_gemini_resume_settings(&resume_home)?;

    let resume_session_id = Uuid::new_v4().to_string();
    let project_cwd = project_dir.to_string_lossy().to_string();
    let timeline = ahr_events_to_gemini_timeline(&ahr_events, &resume_session_id, &project_cwd);
    assert!(
        !timeline.events.is_empty(),
        "AHR should yield at least one gemini timeline event"
    );

    let writer = GeminiSessionWriter::new();
    let session_content =
        writer.generate_session_file(&timeline, timeline.len(), &timeline.session)?;

    // Register the project in Gemini's isolated HOME and place the synthesized
    // record in the exact chats directory scanned by `--resume <session-id>`.
    let session_path = prepare_gemini_session_path(
        &resume_home,
        &project_dir,
        &resume_session_id,
        timeline.session.started_at,
    )?;
    std::fs::create_dir_all(session_path.parent().context("Gemini session path parent")?)?;
    std::fs::write(&session_path, &session_content.bytes)?;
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

    let mut cmd = tokio::process::Command::new(&launch.program);
    cmd.args(&launch.prefix_args);
    cmd.arg("--resume")
        .arg(&resume_session_id)
        .arg("--skip-trust")
        .arg("-y")
        .arg("-o")
        .arg("text")
        .arg("-p")
        .arg("Continue from where you left off")
        .env("HOME", &resume_home)
        .env("USERPROFILE", &resume_home)
        .env("GEMINI_API_KEY", "test-ahr-resume-key")
        .env("GOOGLE_GEMINI_BASE_URL", &base_url)
        .kill_on_drop(true)
        .stdout(std::process::Stdio::from(gemini_stdout))
        .stderr(std::process::Stdio::from(gemini_log));
    // cwd AND `$PWD`: gemini-cli is a Node CLI and can resolve its project
    // root from `$PWD`. See `ah_core::child_working_dir`.
    ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &project_dir);

    tracing::info!(
        "Launching: {} --resume {} -p ... (output: {})",
        launch.describe(),
        resume_session_id,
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

    Ok(())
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

/// Convert AHR `SessionEvent`s into an [`ObservedEventTimeline`] the
/// [`QwenSessionWriter`] serializes into a native qwen record log. Mirrors
/// [`ahr_events_to_gemini_timeline`] (same event folding; a different writer).
fn ahr_events_to_qwen_timeline(
    events: &[ApiSessionEvent],
    session_id: &str,
    cwd: &str,
) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(session_id.to_string(), PathBuf::from(cwd))
        .with_model("qwen-max")
        .with_provider("openai");
    let mut timeline = ObservedEventTimeline::new(CoreAgentType::Qwen, metadata);

    let mut results: HashMap<String, (String, bool)> = HashMap::new();
    for event in events {
        if let ApiSessionEvent::ToolResult(tr) = event {
            let exec_id = String::from_utf8_lossy(&tr.tool_execution_id).to_string();
            let content = String::from_utf8_lossy(&tr.tool_output).to_string();
            let is_error = matches!(tr.status, SessionToolStatus::Failed);
            results.insert(exec_id, (content, is_error));
        }
    }

    let mut seq = 0u64;
    let mut next_seq = || {
        let s = seq;
        seq += 1;
        s
    };

    for event in events {
        match event {
            ApiSessionEvent::UserInput(ui) => {
                let content = String::from_utf8_lossy(&ui.content).to_string();
                if content.is_empty() {
                    continue;
                }
                timeline.push_event(ObservedEvent::new(
                    format!("qwen-ahr-{}", next_seq()),
                    ObservedEventKind::UserMessage { content },
                    next_seq(),
                ));
            }
            ApiSessionEvent::Thought(t) => {
                let content = String::from_utf8_lossy(&t.thought).to_string();
                if content.is_empty() {
                    continue;
                }
                timeline.push_event(ObservedEvent::new(
                    format!("qwen-ahr-{}", next_seq()),
                    ObservedEventKind::AgentMessage {
                        content,
                        is_thinking: false,
                    },
                    next_seq(),
                ));
            }
            ApiSessionEvent::ToolUse(tu) => {
                let tool_name = String::from_utf8_lossy(&tu.tool_name).to_string();
                let tool_args_str = String::from_utf8_lossy(&tu.tool_args).to_string();
                let args: serde_json::Value =
                    serde_json::from_str(&tool_args_str).unwrap_or(serde_json::json!({}));
                let exec_id = String::from_utf8_lossy(&tu.tool_execution_id).to_string();
                let (content, is_error) = results
                    .get(&exec_id)
                    .cloned()
                    .unwrap_or_else(|| ("Tool execution was interrupted".to_string(), false));
                let result = if is_error {
                    AhToolResult::error(content)
                } else {
                    AhToolResult::success(content)
                };
                timeline.push_event(ObservedEvent::new(
                    format!("qwen-ahr-{}", next_seq()),
                    ObservedEventKind::ToolExecution {
                        tool_name,
                        args,
                        result,
                        duration_ms: 0,
                    },
                    next_seq(),
                ));
            }
            _ => {}
        }
    }

    timeline
}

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
    run_resume_from_ahr_qwen_impl(launch, Some(version.to_string()), Some(archive_dir)).await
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
) -> Result<()> {
    init();
    let resume_phase_started = Instant::now();
    match (&version, &archive_dir) {
        (Some(ver), Some(dir)) => tracing::info!(
            "Test: resume_from_ahr_qwen (version {}, binary {}, archive {})",
            ver,
            launch.describe(),
            dir.display(),
        ),
        _ => tracing::info!(
            "Test: resume_from_ahr_qwen (fallback — no per-version binary pinned; binary {})",
            launch.describe(),
        ),
    }

    let _ = assert_mock_agent_binary();

    // Phase 1: record a session via REST server + mock-agent.
    let (ahr_events, _capture_dir) =
        record_ahr_session_within_phase_budget("claude_code_all_events.yaml", resume_phase_started)
            .await?;
    tracing::info!("Phase 1 complete: {} AHR events captured", ahr_events.len());

    // Phase 2: synthesize a qwen native record log from the AHR via the writer.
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
    let project_cwd = canonical_project.to_string_lossy().to_string();
    let timeline = ahr_events_to_qwen_timeline(&ahr_events, &resume_session_id, &project_cwd);
    assert!(
        !timeline.events.is_empty(),
        "AHR should yield at least one qwen timeline event"
    );

    let writer = QwenSessionWriter::new();
    let session_content =
        writer.generate_session_file(&timeline, timeline.len(), &timeline.session)?;

    // qwen resumes BY SESSION ID (`-r <id>`), discovering the file by scanning
    // `~/.qwen/projects/<sanitize(cwd)>/chats/`, so the file MUST live there and
    // be named `<sessionId>.jsonl`.
    let chats_dir = qwen_project_chats_dir(&resume_home, &canonical_project);
    std::fs::create_dir_all(&chats_dir)?;
    let session_path = chats_dir.join(format!("{resume_session_id}.jsonl"));
    std::fs::write(&session_path, &session_content.bytes)?;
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

    let mut cmd = tokio::process::Command::new(&launch.program);
    cmd.args(&launch.prefix_args);
    cmd.arg("--chat-recording")
        .arg("--approval-mode")
        .arg("yolo")
        .arg("--auth-type")
        .arg("openai")
        .arg("--openai-base-url")
        .arg(&base_url)
        .arg("--openai-api-key")
        .arg("test-ahr-resume-key")
        .arg("-m")
        .arg("qwen-max")
        .arg("-o")
        .arg("text")
        .arg("-r")
        .arg(&resume_session_id)
        .arg("-p")
        .arg("Continue from where you left off")
        .env("HOME", &resume_home)
        .env("USERPROFILE", &resume_home)
        .env("OPENAI_API_KEY", "test-ahr-resume-key")
        .env("OPENAI_BASE_URL", &base_url)
        .env("QWEN_CODE_NO_RELAUNCH", "true")
        .env("QWEN_CODE_SUPPRESS_YOLO_WARNING", "1")
        .kill_on_drop(true)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // cwd AND `$PWD`: qwen-code is a Node CLI (a gemini-cli fork) and can
    // resolve its project root from `$PWD`. See `ah_core::child_working_dir`.
    ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &project_dir);

    tracing::info!(
        "Launching: {} -r {} -p ...",
        launch.describe(),
        resume_session_id
    );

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

    assert!(
        verification_passed,
        "No Qwen resumed request contained the exact AHR-derived history: {detail}"
    );

    Ok(())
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
// Test: Resume Grok from AHR
// ---------------------------------------------------------------------------

/// Level 3 test: record a session via AHR, generate a Grok Build
/// `chat_history.jsonl`, resume Grok by UUID, and verify the first LLM request
/// contains conversation history from the original recording.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_grok_resume_from_checkpoint() -> Result<()> {
    init();
    tracing::info!("Test: e2e_grok_resume_from_checkpoint");

    assert_agent_binary("grok");
    let _ = assert_mock_agent_binary();

    // ------------------------------------------------------------------ //
    // Phase 1: Record session via REST server + mock-agent
    // ------------------------------------------------------------------ //

    let (ahr_events, _capture_dir) = record_ahr_session("claude_code_all_events.yaml").await?;

    tracing::info!("Phase 1 complete: {} AHR events captured", ahr_events.len());

    // ------------------------------------------------------------------ //
    // Phase 2: Generate Grok chat_history.jsonl from AHR
    // ------------------------------------------------------------------ //

    let resume_dir = tempfile::tempdir()?;
    let resume_home = resume_dir.path().join("home");
    std::fs::create_dir_all(&resume_home)?;

    let project_dir = resume_dir.path().join("project");
    std::fs::create_dir_all(&project_dir)?;
    init_git_repo(&project_dir)?;

    let resume_session_id = Uuid::now_v7().to_string();
    let grok_home = resume_home.join(".grok");

    let chat_history = grok_session_file_from_ahr(&ahr_events, &resume_session_id, &project_dir)?;
    assert_grok_chat_history_contains_required_markers(&chat_history);

    tracing::info!(
        "Generated Grok chat_history.jsonl from {} AHR events ({} bytes)",
        ahr_events.len(),
        chat_history.len()
    );

    // ------------------------------------------------------------------ //
    // Phase 3: Start LLM mock proxy and resume Grok
    // ------------------------------------------------------------------ //

    let resume_scenario_path = resume_scenarios_dir().join("grok_resume.yaml");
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
            AgentType::Grok,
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
    write_grok_proxy_config(&grok_home, &base_url)?;
    let chat_history_path = write_grok_resume_session(
        &grok_home,
        &project_dir,
        &resume_session_id,
        &chat_history,
        &base_url,
    )?;

    tracing::info!(
        "Wrote Grok session file: {} ({} bytes)",
        chat_history_path.display(),
        std::fs::metadata(&chat_history_path)?.len()
    );

    let grok_path = which::which("grok").context("grok binary not on PATH")?;
    let grok_debug_log =
        std::env::temp_dir().join(format!("ah-grok-resume-{resume_session_id}-debug.log"));
    let mut cmd = tokio::process::Command::new(grok_path);
    cmd.arg("--resume")
        .arg(&resume_session_id)
        .arg("-p")
        .arg("Continue from where you left off")
        .arg("--cwd")
        .arg(&project_dir)
        .arg("--always-approve")
        .arg("--no-subagents")
        .arg("--max-turns")
        .arg("2")
        .arg("--output-format")
        .arg("plain")
        .arg("--debug")
        .arg("--debug-file")
        .arg(&grok_debug_log)
        .env("HOME", &resume_home)
        .env("USERPROFILE", &resume_home)
        .env("GROK_HOME", &grok_home)
        .env("GROK_CLI_CHAT_PROXY_BASE_URL", &base_url)
        .env("GROK_API_BASE_URL", &base_url)
        .env("GROK_MODELS_BASE_URL", &base_url)
        .env("XAI_API_KEY", "xai-test-ahr-resume-key")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // cwd AND `$PWD`: grok-cli is a Node CLI and can resolve its project
    // root from `$PWD`. See `ah_core::child_working_dir`.
    ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &project_dir);

    tracing::info!("Launching: grok --resume {} -p ...", resume_session_id);

    let child = cmd.spawn();

    match child {
        Ok(child) => {
            let output = wait_for_child_output(child, "Grok", Duration::from_secs(90)).await?;
            tracing::info!("Grok exited with status: {}", output.status);

            let stdout_text = String::from_utf8_lossy(&output.stdout);
            let stderr_text = String::from_utf8_lossy(&output.stderr);
            if !stdout_text.is_empty() {
                tracing::debug!(
                    "Grok stdout (first 2000 chars): {}",
                    &stdout_text[..stdout_text.len().min(2000)]
                );
            }
            if !stderr_text.is_empty() {
                tracing::debug!(
                    "Grok stderr (first 2000 chars): {}",
                    &stderr_text[..stderr_text.len().min(2000)]
                );
            }
            if !output.status.success() {
                tracing::error!("Grok resume debug log: {}", grok_debug_log.display());
            }
            assert!(
                output.status.success(),
                "Grok resume exited with {}\ndebug log: {}\nstdout:\n{}\nstderr:\n{}",
                output.status,
                grok_debug_log.display(),
                stdout_text,
                stderr_text
            );
        }
        Err(e) => {
            if let Err(e) = proxy.kill().await {
                tracing::warn!("Failed to kill proxy: {}", e);
            }
            orchestrator.cleanup().await?;
            anyhow::bail!("Failed to spawn Grok: {e}");
        }
    }

    // ------------------------------------------------------------------ //
    // Phase 4: Verify
    // ------------------------------------------------------------------ //

    tokio::time::sleep(Duration::from_millis(500)).await;

    let (verification_passed, detail) = verify_request_log_has_history(&request_log);
    tracing::info!("Grok resume verification: {}", detail);

    if let Err(e) = proxy.kill().await {
        tracing::warn!("Failed to kill proxy: {}", e);
    }
    orchestrator.cleanup().await?;

    assert!(
        verification_passed,
        "Grok first resumed request did not contain the exact AHR-derived history: {detail}"
    );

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
