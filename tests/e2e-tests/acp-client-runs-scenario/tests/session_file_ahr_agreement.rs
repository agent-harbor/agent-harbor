// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Level 2 Tests: Native Session File / AHR Agreement
//!
//! For each supported agent (Claude Code, Codex, OpenCode), these tests verify
//! that the agent's native session file agrees structurally with the AHR event
//! stream recorded by the REST server.
//!
//! # What is verified
//!
//! After recording a session with a real agent binary:
//!
//! 1. The agent's native session file exists and is non-empty
//! 2. Tool calls parsed from the native session file exactly match the AHR
//!    events. Sequential sessions preserve order; concurrent Codex rollouts
//!    compare stable tool identities because cross-session arrival order is not
//!    causally defined.
//! 3. User messages from the native session file are present in the AHR events
//! 4. Agent/assistant messages from the native session file are present in the AHR events
//!
//! # Architecture
//!
//! ```text
//! Real Agent (claude/codex/opencode)
//!   │
//!   ├──► writes native session data (JSONL / JSON / SQLite)
//!   │
//!   └──► REST Server captures SSE events ──► AHR file
//!
//! Test:
//!   1. Parse native session file using ah-agents session watchers
//!   2. Reconstruct AHR events using ah-rest-server::ahr_events
//!   3. Compare tool call names and message content
//! ```
//!
//! # Binary requirements
//!
//! Each test asserts the required agent binary is on PATH (provided by the
//! Nix dev-shell) and fails fast with a remediation hint if missing.

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::orchestrator::{ProxySpawnDiagnostics, TestOrchestrator};
use acp_client_runs_scenario::test_daemon::ScopedTestDaemonEnvironment;
use acp_client_runs_scenario::version_matrix::{ResolvedAgentLaunch, agent_archive_dir_for};
use ah_agents::session_watchers::codex::CodexSessionEventParser;
use ah_agents::session_watchers::{
    GooseSessionWatcher, GrokSessionWatcher, SessionEntryType, SessionFileEvent,
};
use ah_domain_types::{AgentSoftware, AgentSoftwareBuild};
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{
    AgentChoice, CreateTaskRequest, LlmApiStyle, LlmProviderConfig, OutputConfig,
    OutputFlavorConfig, OutputFormatConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionEvent as ApiSessionEvent, SessionStatus, SessionToolStatus, SessionUserInputEvent,
};
use ah_rest_client::RestClient;
use ah_rest_client::auth::AuthConfig;
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_scenario_format::{Scenario, TimelineEvent, extract_prompt_from_input_content};
use anyhow::{Context, Result};
use futures::{FutureExt, StreamExt};
use llm_api_proxy::scenario::tool_profiles::{DeclaredTools, ToolProfiles};
use rusqlite::{Connection, OpenFlags};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tracing_subscriber::{EnvFilter, fmt::Subscriber as FmtSubscriber};
use url::Url;

const SLOW_AGREEMENT_TERMINAL_TIMEOUT: Duration = Duration::from_secs(360);
const SESSION_FILE_AGREEMENT_NEXTEST_TIMEOUT: Duration = Duration::from_secs(480);
const SESSION_FILE_AGREEMENT_TIMEOUT_HEADROOM: Duration = Duration::from_secs(120);

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Set by the archive-capture driver (`just capture-agent-archive` /
/// `scripts/capture-agent-archives.sh`) to mark a run whose recorded request
/// becomes a COMMITTED fixture.
const CAPTURE_RUN_ENV: &str = "AH_AGENT_ARCHIVE_CAPTURE";

/// This run's scratch tree, rooted so the capture cannot record personal files.
///
/// Agents discover instruction files by walking their ancestor directories and
/// send what they find to the model — correct agent behavior. On Linux
/// `scripts/run-test-suite.sh` roots `AH_TEST_TMPDIR` (and therefore `TMPDIR`)
/// at `$HOME/.aht-<hash>/run-<pid>`, so that walk runs straight through the
/// developer's home directory. A capture turns whatever the agent sent into a
/// committed fixture, which is how 26 of them came to carry the capturing
/// developer's `~/.claude/CLAUDE.md` — see
/// `issues/2026-09-30-recorded-agent-request-fixtures-carry-personal-files.org`.
///
/// A capture run therefore roots its scratch tree outside `$HOME`, where no
/// personal instruction file can be an ancestor. An ORDINARY run keeps the
/// suite's shared root: it writes no committed artifact, and
/// `scripts/cleanup-test-processes.sh` finds its strays by matching
/// `/.aht-<hash>/run-` in process arguments, which only works while the tree
/// stays where the wrapper put it.
fn agreement_scratch_dir() -> Result<tempfile::TempDir> {
    if std::env::var_os(CAPTURE_RUN_ENV).is_none() {
        return Ok(tempfile::tempdir()?);
    }

    let base = capture_scratch_base();
    std::fs::create_dir_all(&base)
        .with_context(|| format!("create capture scratch base {}", base.display()))?;
    let dir = tempfile::Builder::new()
        .prefix("ah-capture-")
        .tempdir_in(&base)
        .with_context(|| format!("create capture scratch dir under {}", base.display()))?;
    tracing::info!(
        "{CAPTURE_RUN_ENV} set: rooting the agent workspace at {} so no personal \
         instruction file is an ancestor",
        dir.path().display(),
    );
    Ok(dir)
}

/// A scratch base with no user home directory above it.
///
/// `/var/tmp` rather than `/tmp`: it is disk-backed where `/tmp` is commonly a
/// tmpfs sized for a fraction of RAM, and it is short, which matters because
/// the suite binds unix sockets roughly 66 bytes below this base and Linux
/// stops at 108 (`sockaddr_un`). The override exists for hosts where
/// `/var/tmp` is unwritable or too small.
fn capture_scratch_base() -> PathBuf {
    if let Some(explicit) = std::env::var_os("AH_AGENT_ARCHIVE_CAPTURE_BASE") {
        return PathBuf::from(explicit);
    }
    #[cfg(windows)]
    {
        PathBuf::from(r"C:\ah-capture")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/var/tmp/ah-capture")
    }
}

/// Initialize tracing (idempotent).
fn init_tracing() {
    let _ = FmtSubscriber::builder()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

/// Get the path to scenario files within this crate.
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios/session_format")
}

fn diagnostic_file_component(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn agreement_diagnostic_paths(config: &AgreementTestConfig) -> (PathBuf, PathBuf) {
    let version = config.agent_version.as_deref().unwrap_or("path-fallback");
    let run_id = uuid::Uuid::new_v4();
    let stem = format!(
        "{}-{}-{run_id}",
        diagnostic_file_component(config.name),
        diagnostic_file_component(version),
    );
    let directory =
        workspace_root().join("target/test-logs/acp-client-runs-scenario/session-file-agreement");
    (
        directory.join(format!("{stem}.requests.jsonl")),
        directory.join(format!("{stem}.proxy.log")),
    )
}

fn require_agreement_scenario(path: &Path) -> Result<()> {
    anyhow::ensure!(
        path.is_file(),
        "session-file agreement scenario is missing: {}",
        path.display()
    );
    Ok(())
}

/// Initialize a minimal git repo in the given directory.
fn init_git_repo(dir: &Path, software: AgentSoftware) -> Result<()> {
    match software {
        AgentSoftware::Claude => init_claude_agreement_workspace(dir)?,
        AgentSoftware::Codex => init_codex_agreement_workspace(dir)?,
        _ => init_text_processor_agreement_workspace(dir)?,
    }

    Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(dir)
        .reliable_output()
        .context("git init failed")?;
    Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .reliable_output()
        .context("git add failed")?;
    Command::new("git")
        .args([
            "-c",
            "user.email=test@e2e.test",
            "-c",
            "user.name=E2E Test",
            "commit",
            "-m",
            "init",
        ])
        .current_dir(dir)
        .reliable_output()
        .context("git commit failed")?;
    Ok(())
}

fn init_text_processor_agreement_workspace(dir: &Path) -> Result<()> {
    let src_dir = dir.join("src");
    std::fs::create_dir_all(&src_dir)?;
    std::fs::write(
        dir.join("Cargo.toml"),
        r#"[package]
name = "text-processor"
version = "0.3.0"
edition = "2021"

[dependencies]
regex = "1.10"
unicode-segmentation = "1.10"
thiserror = "1.0"

[workspace]
"#,
    )?;
    std::fs::write(
        src_dir.join("main.rs"),
        r#"fn main() {
    println!("text processor");
}
"#,
    )?;
    std::fs::write(
        src_dir.join("lib.rs"),
        r#"//! Text processor library.

pub mod config;
pub mod parser;

pub use config::Config;
"#,
    )?;
    std::fs::write(
        src_dir.join("config.rs"),
        r#"pub struct Config {
    pub name: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            name: default_name(),
        }
    }
}

fn default_name() -> String {
    "text-processor".to_string()
}
"#,
    )?;
    std::fs::write(
        src_dir.join("parser.rs"),
        r#"pub fn trim_and_lower(input: &str) -> String {
    input.trim().to_lowercase()
}

pub fn extract_first_word(input: &str) -> String {
    input.split_whitespace().next().unwrap_or_default().to_string()
}
"#,
    )?;
    Ok(())
}

fn init_codex_agreement_workspace(dir: &Path) -> Result<()> {
    let src_dir = dir.join("src");
    std::fs::create_dir_all(&src_dir)?;
    std::fs::write(
        dir.join("Cargo.toml"),
        r#"[package]
name = "data-pipeline"
version = "0.2.0"
edition = "2021"

[dependencies]
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
thiserror = "1.0"
regex = "1.10"
"#,
    )?;
    std::fs::write(
        src_dir.join("main.rs"),
        r#"fn main() {
    println!("data pipeline");
}
"#,
    )?;
    std::fs::write(
        src_dir.join("lib.rs"),
        r#"//! Data pipeline library.

pub mod config;
pub mod transform;

pub use config::Config;
"#,
    )?;
    std::fs::write(
        src_dir.join("config.rs"),
        r#"#[derive(Debug, Clone)]
pub struct Config {
    pub name: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            name: "data-pipeline".to_string(),
        }
    }
}
"#,
    )?;
    std::fs::write(
        src_dir.join("transform.rs"),
        r#"pub fn normalize_record(input: &str) -> String {
    input.trim().to_string()
}
"#,
    )?;
    Ok(())
}

fn init_claude_agreement_workspace(dir: &Path) -> Result<()> {
    let src_dir = dir.join("src");
    std::fs::create_dir_all(&src_dir)?;
    std::fs::write(
        dir.join("project.toml"),
        r#"[project]
name = "example-project"
version = "0.1.0"

[dependencies]
serde = "1.0"
tokio = { version = "1", features = ["full"] }
"#,
    )?;
    std::fs::write(
        dir.join("Cargo.toml"),
        r#"[package]
name = "example-project"
version = "0.1.0"
edition = "2021"

[dependencies]
"#,
    )?;
    std::fs::write(
        src_dir.join("main.rs"),
        r#"pub fn main() {
    println!("example project");
}
"#,
    )?;
    std::fs::write(
        src_dir.join("lib.rs"),
        r#"pub mod config;
pub mod utils;

pub fn init() -> Result<(), Box<dyn std::error::Error>> {
    Ok(())
}

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
"#,
    )?;
    std::fs::write(
        src_dir.join("config.rs"),
        r#"pub struct Config {
    pub name: String,
}
"#,
    )?;
    Ok(())
}

/// Recursively find files matching any of the given extensions under `dir`.
fn find_files_with_extensions(dir: &Path, extensions: &[&str]) -> Vec<PathBuf> {
    let mut results = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                results.extend(find_files_with_extensions(&path, extensions));
            } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                if extensions.iter().any(|&e| ext == e || path.to_string_lossy().ends_with(e)) {
                    results.push(path);
                }
            }
        }
    }
    results
}

/// Find files matching a suffix pattern (e.g. ".rollout.jsonl") recursively.
fn find_files_with_suffix(dir: &Path, suffix: &str) -> Vec<PathBuf> {
    let mut results = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                results.extend(find_files_with_suffix(&path, suffix));
            } else if path.to_string_lossy().ends_with(suffix) {
                results.push(path);
            }
        }
    }
    results
}

fn is_codex_session_file(path: &Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };

    // Codex 0.125+ writes rollout-<timestamp>-<session>.jsonl; older fixtures
    // used <session>.rollout.jsonl.
    (file_name.starts_with("rollout-") && file_name.ends_with(".jsonl"))
        || file_name.ends_with(".rollout.jsonl")
}

fn find_codex_session_files(dir: &Path) -> Vec<PathBuf> {
    let mut results = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                results.extend(find_codex_session_files(&path));
            } else if is_codex_session_file(&path) {
                results.push(path);
            }
        }
    }
    results.sort();
    results
}

fn agent_session_home(ah_home: &Path, software: AgentSoftware) -> Option<PathBuf> {
    let agent_name = match software {
        AgentSoftware::Claude => "claude",
        AgentSoftware::Codex => "codex",
        AgentSoftware::Opencode => "opencode",
        AgentSoftware::Goose => "goose",
        AgentSoftware::Gemini => "gemini",
        AgentSoftware::Qwen => "qwen",
        AgentSoftware::Copilot => "copilot",
        AgentSoftware::Amp => "amp",
        AgentSoftware::CursorCli => "cursor",
        AgentSoftware::Grok => "grok",
        _ => return None,
    };
    Some(ah_home.join("agents").join(agent_name))
}

/// A handle that owns a running REST server and its background tasks.
struct TestServerHandle {
    addr: SocketAddr,
    abort_handles: Vec<tokio::task::AbortHandle>,
}

impl TestServerHandle {
    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Abort the server and executor, then wait for every task to release the
    /// state that owns its database pools and native child-process handles.
    /// Agreement failures must finish this teardown before nextest starts the
    /// next matrix cell.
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
        .context("timed out waiting for agreement server tasks to stop")?;

        self.abort_handles.clear();
        Ok(())
    }
}

impl Drop for TestServerHandle {
    fn drop(&mut self) {
        for handle in &self.abort_handles {
            handle.abort();
        }
    }
}

/// Start a REST server with recordings_dir configured.
async fn start_test_server(
    db_path: &Path,
    recordings_dir: &Path,
    agent_env_overrides: Vec<(String, String)>,
    expected_events_socket_path: Option<PathBuf>,
) -> Result<TestServerHandle> {
    std::fs::create_dir_all(recordings_dir).ok();

    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid bind address"),
        enable_cors: true,
        database_path: db_path.to_string_lossy().to_string(),
        recordings_dir: Some(recordings_dir.to_path_buf()),
        ..Default::default()
    };
    config.execution.agent_env_overrides = agent_env_overrides;
    // Proxy -> AHR tool-event bridge (Agent-Test-Matrix-Completion M4): when the
    // proxy was launched with a notification socket, wire it into the executor
    // so proxy-observed tool calls are mirrored into the AHR for a non-ACP agent
    // with no native session-file watcher. Harmless (no double-emit) for ACP and
    // native-file agents, whose tool events come from their own source.
    config.execution.expected_events_socket_path = expected_events_socket_path;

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

struct CollectedSessionEvents {
    events: Vec<serde_json::Value>,
    sse_terminal_status: Option<SessionStatus>,
}

fn is_terminal_session_status(status: &SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Completed
            | SessionStatus::Failed
            | SessionStatus::Cancelled
            | SessionStatus::Stopped
    )
}

/// Collect events from the SSE stream until a terminal status event is seen.
///
/// This agreement test must not accept partial evidence. A timeout before a
/// terminal status means the native session file and AHR stream may only
/// contain a prefix of the scenario.
async fn collect_events_until_complete(
    client: &RestClient,
    session_id: &str,
    timeout: Duration,
) -> Result<CollectedSessionEvents> {
    let mut stream = client
        .stream_session_events(session_id)
        .await
        .context("Failed to open SSE stream")?;

    let mut events: Vec<serde_json::Value> = Vec::new();
    let grace = Duration::from_millis(500);
    let mut terminal_status = None;

    loop {
        let current_timeout = if terminal_status.is_some() {
            grace
        } else {
            timeout
        };
        match tokio::time::timeout(current_timeout, stream.next()).await {
            Ok(Some(Ok(api_event))) => {
                let value = serde_json::to_value(&api_event)
                    .context("Failed to serialize SessionEvent to Value")?;

                let status = match &api_event {
                    ApiSessionEvent::Status(s) if is_terminal_session_status(&s.status) => {
                        Some(s.status.clone())
                    }
                    _ => None,
                };

                events.push(value);

                if let Some(status) = status {
                    tracing::info!(
                        "Terminal SSE status {:?} seen after {} events",
                        status,
                        events.len()
                    );
                    terminal_status = Some(status);
                }
            }
            Ok(Some(Err(e))) => {
                anyhow::bail!("SSE error before agreement collection completed: {e}");
            }
            Ok(None) => {
                tracing::info!("SSE stream closed after {} events", events.len());
                break;
            }
            Err(_) => {
                if terminal_status.is_some() {
                    tracing::debug!("Grace period expired, finishing collection");
                } else {
                    anyhow::bail!(
                        "Timeout waiting for terminal session status after {:?}; collected {} event(s)",
                        timeout,
                        events.len()
                    );
                }
                break;
            }
        }
    }

    Ok(CollectedSessionEvents {
        events,
        sse_terminal_status: terminal_status,
    })
}

async fn wait_for_rest_terminal_status(
    client: &RestClient,
    session_id: &str,
    timeout: Duration,
) -> Result<SessionStatus> {
    let deadline = tokio::time::Instant::now() + timeout;

    loop {
        let session = client
            .get_session(session_id)
            .await
            .with_context(|| format!("Failed to fetch REST session {session_id}"))?;
        if is_terminal_session_status(&session.status) {
            return Ok(session.status);
        }

        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!(
                "REST session {session_id} did not reach a terminal status within {:?}; last status was {:?}",
                timeout,
                session.status
            );
        }

        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Extract the `"type"` tag from a serialized `SessionEvent` Value.
fn event_type(v: &serde_json::Value) -> &str {
    v.get("type").and_then(|t| t.as_str()).unwrap_or("unknown")
}

fn first_scenario_user_prompt(scenario_path: &Path) -> Result<String> {
    let scenario = Scenario::from_file(scenario_path)
        .with_context(|| format!("Failed to parse scenario {}", scenario_path.display()))?;
    scenario
        .timeline
        .iter()
        .find_map(|tagged| {
            if let TimelineEvent::UserInputs { user_inputs } = &tagged.event {
                user_inputs
                    .first()
                    .and_then(|entry| extract_prompt_from_input_content(&entry.input))
            } else {
                None
            }
        })
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Scenario {} has no userInputs prompt",
                scenario_path.display()
            )
        })
}

/// Collect every user message the scenario declares (across all `userInputs`
/// timeline events). Used by the ScenarioExpectation agreement basis to assert
/// the real agent's AHR stream reproduces the declared user turns.
fn scenario_declared_user_messages(scenario_path: &Path) -> Result<Vec<String>> {
    let scenario = Scenario::from_file(scenario_path)
        .with_context(|| format!("Failed to parse scenario {}", scenario_path.display()))?;
    let mut messages = Vec::new();
    for tagged in &scenario.timeline {
        if let TimelineEvent::UserInputs { user_inputs } = &tagged.event {
            for entry in user_inputs {
                if let Some(prompt) = extract_prompt_from_input_content(&entry.input) {
                    messages.push(prompt);
                }
            }
        }
    }
    Ok(messages)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExpectedToolEvidence {
    scenario_tool_name: String,
    native_tool_name: String,
}

fn collect_expected_tool_uses_from_event(
    event: &TimelineEvent,
    tools: &mut Vec<ah_scenario_format::ToolUseData>,
) {
    match event {
        TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
            tools.push(agent_tool_use.clone());
        }
        TimelineEvent::LlmResponse { llm_response, .. } => {
            for element in llm_response {
                if let ah_scenario_format::ResponseElement::AgentToolUse { agent_tool_use } =
                    element
                {
                    tools.push(agent_tool_use.clone());
                }
            }
        }
        _ => {}
    }
}

fn scenario_expected_tool_evidence(
    scenario_path: &Path,
    software: AgentSoftware,
    workspace_root: &Path,
) -> Result<Vec<ExpectedToolEvidence>> {
    scenario_expected_tool_evidence_for_declared(
        scenario_path,
        software,
        workspace_root,
        &DeclaredTools::default(),
    )
}

fn scenario_expected_tool_evidence_for_declared(
    scenario_path: &Path,
    software: AgentSoftware,
    workspace_root: &Path,
    declared_tools: &DeclaredTools,
) -> Result<Vec<ExpectedToolEvidence>> {
    let scenario = Scenario::from_file(scenario_path)
        .with_context(|| format!("Failed to parse scenario {}", scenario_path.display()))?;
    let mut expected_tools = Vec::new();
    for tagged in &scenario.timeline {
        collect_expected_tool_uses_from_event(&tagged.event, &mut expected_tools);
    }

    let profiles = ToolProfiles::with_workspace_root(workspace_root);
    Ok(expected_tools
        .into_iter()
        .map(|tool| {
            let native_tool_name = profiles
                .map_tool_call_for_declared(
                    software,
                    &tool.tool_name,
                    &tool.args,
                    tool.tool_call_id.as_deref(),
                    declared_tools,
                )
                .map(|call| call.name)
                .unwrap_or_else(|| tool.tool_name.clone());
            ExpectedToolEvidence {
                scenario_tool_name: tool.tool_name,
                native_tool_name,
            }
        })
        .collect())
}

/// Read the live tool catalog from a consolidated proxy request log.
///
/// Copilot can select a different native file-tool vocabulary per process, so
/// its request is the only authoritative input to scenario-to-native mapping.
/// Every tool-bearing request in one run must retain the same mapper-relevant
/// names and argument keys; accepting catalog drift would make one expected
/// sequence ambiguous.
fn consistent_declared_tools_from_request_log(request_log: &Path) -> Result<DeclaredTools> {
    let raw = std::fs::read_to_string(request_log)
        .with_context(|| format!("Failed to read request log {}", request_log.display()))?;
    let records = serde_json::Deserializer::from_str(&raw).into_iter::<serde_json::Value>();
    let mut declared_tools = None;
    let mut tool_bearing_request_count = 0usize;

    for (record_index, record) in records.enumerate() {
        let record = record.with_context(|| {
            format!(
                "Invalid JSON record {record_index} in request log {}",
                request_log.display()
            )
        })?;
        if record.get("type").and_then(serde_json::Value::as_str) != Some("request") {
            continue;
        }

        // Consolidated logs put the normalized catalog at the record's top
        // level even though the full provider payload is retained under
        // `body`. Requests without a catalog are legitimate utility requests,
        // but a present catalog must be structurally complete; silently
        // dropping one malformed entry could select the wrong native contract.
        let Some(tool_definitions) = record.get("tools") else {
            continue;
        };
        let tool_definitions = tool_definitions.as_array().with_context(|| {
            format!(
                "Request record {record_index} in {} has a non-array tools catalog",
                request_log.display()
            )
        })?;
        if tool_definitions.is_empty() {
            continue;
        }
        let mut catalog_names = HashSet::new();
        for (tool_index, tool) in tool_definitions.iter().enumerate() {
            let name = DeclaredTools::tool_entry_name(tool).with_context(|| {
                format!(
                    "Tool {tool_index} in request record {record_index} of {} has no callable name",
                    request_log.display()
                )
            })?;
            anyhow::ensure!(
                catalog_names.insert(name),
                "Request record {record_index} in {} declares duplicate tool {name:?}",
                request_log.display(),
            );
        }

        let observed = DeclaredTools::from_request_payload(&record);
        anyhow::ensure!(
            !observed.is_empty(),
            "Request record {record_index} in {} has a non-empty catalog that produced no declared tools",
            request_log.display(),
        );
        tool_bearing_request_count += 1;

        if let Some(first) = declared_tools.as_ref() {
            anyhow::ensure!(
                first == &observed,
                "Tool catalog changed within request log {} at tool-bearing request {}: \
                 first={first:?}, observed={observed:?}",
                request_log.display(),
                tool_bearing_request_count,
            );
        } else {
            declared_tools = Some(observed);
        }
    }

    declared_tools.ok_or_else(|| {
        anyhow::anyhow!(
            "Request log {} contains no tool-bearing request; cannot derive the native Copilot \
             scenario contract",
            request_log.display()
        )
    })
}

// ---------------------------------------------------------------------------
// Native session file parsing
// ---------------------------------------------------------------------------

fn parse_claude_session_files(paths: &[PathBuf]) -> Result<Vec<SessionFileEvent>> {
    struct ParsedClaudeEvent {
        timestamp: String,
        file_index: usize,
        offset: usize,
        event: SessionFileEvent,
    }

    let mut parsed_events = Vec::new();

    for (file_index, path) in paths.iter().enumerate() {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read Claude session file: {}", path.display()))?;

        for (offset, line) in content.split('\n').enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<ah_agents::claude_code::ClaudeSessionEntry>(trimmed) {
                Ok(entry) => {
                    let entry_type = convert_claude_entry(&entry);
                    let event = SessionFileEvent::new(
                        format!("claude-parse-{}-{}", file_index, offset),
                        entry_type,
                        offset as u64,
                        ah_core::observed_events::AgentType::ClaudeCode,
                    );
                    parsed_events.push(ParsedClaudeEvent {
                        timestamp: entry.timestamp,
                        file_index,
                        offset,
                        event,
                    });
                }
                Err(e) => {
                    tracing::warn!(
                        "Failed to parse Claude session entry in {} at line {}: {}",
                        path.display(),
                        offset,
                        e
                    );
                }
            }
        }
    }

    parsed_events.sort_by(|left, right| {
        (&left.timestamp, left.file_index, left.offset).cmp(&(
            &right.timestamp,
            right.file_index,
            right.offset,
        ))
    });

    Ok(parsed_events.into_iter().map(|parsed| parsed.event).collect())
}

/// Convert a ClaudeSessionEntry to SessionEntryType.
fn convert_claude_entry(entry: &ah_agents::claude_code::ClaudeSessionEntry) -> SessionEntryType {
    use ah_agents::claude_code::{ClaudeContent, ClaudeContentBlock};

    match entry.entry_type.as_str() {
        "user" => match &entry.message.content {
            ClaudeContent::Text(text) => SessionEntryType::UserMessage {
                content: text.clone(),
            },
            ClaudeContent::Blocks(blocks) => {
                for block in blocks {
                    if let ClaudeContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    } = block
                    {
                        return SessionEntryType::ToolResult {
                            tool_id: tool_use_id.clone(),
                            content: content.clone(),
                            is_error: *is_error,
                        };
                    }
                }
                let text = blocks
                    .iter()
                    .filter_map(|b| {
                        if let ClaudeContentBlock::Text { text } = b {
                            Some(text.as_str())
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                SessionEntryType::UserMessage { content: text }
            }
        },
        "assistant" => match &entry.message.content {
            ClaudeContent::Text(text) => SessionEntryType::AgentMessage {
                content: text.clone(),
                is_thinking: false,
            },
            ClaudeContent::Blocks(blocks) => {
                for block in blocks {
                    if let ClaudeContentBlock::ToolUse { id, name, input } = block {
                        return SessionEntryType::ToolUse {
                            tool_name: name.clone(),
                            tool_id: Some(id.clone()),
                            args: input.clone(),
                        };
                    }
                }
                let text = blocks
                    .iter()
                    .filter_map(|b| {
                        if let ClaudeContentBlock::Text { text } = b {
                            Some(text.as_str())
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                SessionEntryType::AgentMessage {
                    content: text,
                    is_thinking: false,
                }
            }
        },
        _ => SessionEntryType::Unknown {
            description: format!("Unknown entry type: {}", entry.entry_type),
        },
    }
}

/// Parse a Codex native rollout JSONL file into SessionFileEvents.
fn parse_codex_session_file(path: &Path) -> Result<Vec<SessionFileEvent>> {
    let content = std::fs::read(path)
        .with_context(|| format!("Failed to read Codex session file: {}", path.display()))?;
    let mut parser = CodexSessionEventParser::new(0);
    let mut events = Vec::new();

    let mut append_results =
        |results: Vec<ah_agents::session_watchers::SessionWatcherResult<Vec<SessionFileEvent>>>| {
            for result in results {
                match result {
                    Ok(projected) => events.extend(projected),
                    Err(error) => tracing::warn!(
                        path = %path.display(),
                        %error,
                        "Failed to project Codex rollout record"
                    ),
                }
            }
        };

    append_results(parser.parse_new_content(&content));
    if let Some(final_record) = parser.finish() {
        append_results(vec![final_record]);
    }
    if parser.has_partial_record() {
        tracing::warn!(
            path = %path.display(),
            offset = parser.offset(),
            "Codex rollout retained an unprojected final record"
        );
    }

    Ok(events)
}

fn parse_codex_session_files(paths: &[PathBuf]) -> Result<Vec<SessionFileEvent>> {
    use std::collections::HashSet;

    struct ParsedCodexEvent {
        timestamp: Option<String>,
        file_index: usize,
        offset: u64,
        event: SessionFileEvent,
    }

    let mut parsed_events = Vec::new();
    for (file_index, path) in paths.iter().enumerate() {
        for event in parse_codex_session_file(path)? {
            parsed_events.push(ParsedCodexEvent {
                timestamp: event.raw_json.as_deref().and_then(codex_event_timestamp),
                file_index,
                offset: event.file_offset,
                event,
            });
        }
    }

    parsed_events.sort_by(|left, right| {
        (
            left.timestamp.as_deref().unwrap_or(""),
            left.file_index,
            left.offset,
        )
            .cmp(&(
                right.timestamp.as_deref().unwrap_or(""),
                right.file_index,
                right.offset,
            ))
    });

    let mut seen_event_keys = HashSet::new();
    Ok(parsed_events
        .into_iter()
        .filter_map(|parsed| match &parsed.event.entry_type {
            SessionEntryType::UserMessage { content } => {
                if content.trim_start().starts_with("<turn_aborted>") {
                    None
                } else if seen_event_keys.insert(format!("user:{content}")) {
                    Some(parsed.event)
                } else {
                    None
                }
            }
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                let key = format!(
                    "tool_use:{}:{}:{}",
                    tool_name,
                    tool_id.as_deref().unwrap_or(""),
                    args
                );
                seen_event_keys.insert(key).then_some(parsed.event)
            }
            SessionEntryType::ToolResult {
                tool_id, content, ..
            } => {
                let key = format!("tool_result:{tool_id}:{content}");
                seen_event_keys.insert(key).then_some(parsed.event)
            }
            _ => Some(parsed.event),
        })
        .collect())
}

fn codex_event_timestamp(raw_json: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(raw_json).ok().and_then(|value| {
        value
            .get("timestamp")
            .and_then(|timestamp| timestamp.as_str())
            .map(str::to_string)
    })
}

fn parse_grok_session_file(path: &Path) -> Result<Vec<SessionFileEvent>> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read Grok session file: {}", path.display()))?;
    let watcher = GrokSessionWatcher::new(path.to_path_buf());
    let mut events = Vec::new();
    let mut byte_offset = 0u64;

    for line in content.split_inclusive('\n') {
        let raw_line = line.trim_end_matches('\n');
        let line_offset = byte_offset;
        byte_offset += line.len() as u64;
        if raw_line.trim().is_empty() {
            continue;
        }
        let parsed = watcher.parse_entry(line_offset, raw_line).with_context(|| {
            format!(
                "Failed to parse Grok chat_history line at offset {} in {}",
                line_offset,
                path.display()
            )
        })?;
        events.extend(parsed);
    }

    Ok(events)
}

fn parse_grok_session_files(paths: &[PathBuf]) -> Result<Vec<SessionFileEvent>> {
    let mut events = Vec::new();
    for path in paths {
        events.extend(parse_grok_session_file(path)?);
    }
    events.sort_by_key(|event| event.file_offset);
    Ok(events)
}

/// Parse an OpenCode native session by reading the multi-file storage format.
///
/// OpenCode 1.1.x uses a multi-file format:
/// - session/{projectID}/ses_*.json - session metadata
/// - message/{sessionID}/msg_*.json - message metadata
/// - part/{messageID}/prt_*.json - message content (text, tool calls)
fn parse_opencode_session_files(
    storage_dir: &Path,
    session_id: &str,
) -> Result<Vec<SessionFileEvent>> {
    let mut events = Vec::new();

    // Find message files for this session
    let message_dir = storage_dir.join("message").join(session_id);
    if !message_dir.exists() {
        tracing::warn!(
            "OpenCode message directory not found: {}",
            message_dir.display()
        );
        return Ok(events);
    }

    // Collect and sort message files by name (which includes timestamp)
    let mut message_files: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&message_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                message_files.push(path);
            }
        }
    }
    message_files.sort();

    let parts_base = storage_dir.join("part");

    for (msg_idx, msg_path) in message_files.iter().enumerate() {
        // Parse message metadata to get role and message ID
        let msg_content = std::fs::read_to_string(msg_path)?;
        let msg_json: serde_json::Value = serde_json::from_str(&msg_content)?;

        let msg_id = msg_json["id"].as_str().unwrap_or_default().to_string();
        let role = msg_json["role"].as_str().unwrap_or("assistant");

        // Find part files for this message
        let part_dir = parts_base.join(&msg_id);
        if !part_dir.exists() {
            continue;
        }

        let mut part_files: Vec<PathBuf> = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&part_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("json") {
                    part_files.push(path);
                }
            }
        }
        part_files.sort();

        for (part_idx, part_path) in part_files.iter().enumerate() {
            let part_content = std::fs::read_to_string(part_path)?;
            let part_json: serde_json::Value = serde_json::from_str(&part_content)?;

            if let Some(entry_type) = opencode_part_entry(&part_json, role) {
                let event = SessionFileEvent::new(
                    format!("opencode-{}-{}", msg_idx, part_idx),
                    entry_type,
                    (msg_idx * 1000 + part_idx) as u64,
                    ah_core::observed_events::AgentType::OpenCode,
                );
                events.push(event);
            }
        }
    }

    Ok(events)
}

fn opencode_known_non_event_part_type(part_type: &str) -> bool {
    matches!(
        part_type,
        // OpenCode MessageV2.Part includes these storage/lifecycle records.
        // They carry snapshots, patches, retry/compaction metadata, or step
        // accounting, but not user text, assistant text, or tool calls.
        // Schema reference:
        // https://github.com/sst/opencode/blob/dev/packages/opencode/src/session/message-v2.ts
        "step-start" | "step-finish" | "snapshot" | "patch" | "retry" | "compaction"
    )
}

fn opencode_part_entry(part_json: &serde_json::Value, role: &str) -> Option<SessionEntryType> {
    let part_type = part_json["type"].as_str().unwrap_or_default();

    let entry = match part_type {
        "text" => {
            let text = part_json["text"].as_str().unwrap_or_default().to_string();
            if role == "user" {
                SessionEntryType::UserMessage { content: text }
            } else {
                SessionEntryType::AgentMessage {
                    content: text,
                    is_thinking: false,
                }
            }
        }
        "tool" => {
            let tool_name = part_json["tool"].as_str().unwrap_or_default().to_string();
            let call_id = part_json["callID"]
                .as_str()
                .or_else(|| part_json["call_id"].as_str())
                .unwrap_or_default()
                .to_string();
            let input = part_json["state"]["input"].clone();
            SessionEntryType::ToolUse {
                tool_name,
                tool_id: Some(call_id),
                args: input,
            }
        }
        part_type if opencode_known_non_event_part_type(part_type) => return None,
        _ => SessionEntryType::Unknown {
            description: format!("OpenCode part type: {}", part_type),
        },
    };
    Some(entry)
}

fn parse_opencode_sqlite_session_db(db_path: &Path) -> Result<Vec<SessionFileEvent>> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("Failed to open OpenCode SQLite DB {}", db_path.display()))?;

    let session_id: String = conn
        .query_row(
            "SELECT id FROM session ORDER BY time_updated DESC, time_created DESC, id DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .with_context(|| format!("No OpenCode sessions found in {}", db_path.display()))?;

    let mut message_stmt = conn.prepare(
        "SELECT id, data FROM message \
         WHERE session_id = ?1 \
         ORDER BY time_created, id",
    )?;
    let mut message_rows = message_stmt.query([&session_id])?;
    let mut events = Vec::new();
    let mut msg_idx = 0usize;

    while let Some(message_row) = message_rows.next()? {
        let msg_id: String = message_row.get(0)?;
        let msg_data: String = message_row.get(1)?;
        let msg_json: serde_json::Value = serde_json::from_str(&msg_data)
            .with_context(|| format!("Failed to parse OpenCode message {msg_id} JSON"))?;
        let role = msg_json["role"].as_str().unwrap_or("assistant");

        let mut part_stmt = conn.prepare(
            "SELECT id, data FROM part \
             WHERE session_id = ?1 AND message_id = ?2 \
             ORDER BY time_created, id",
        )?;
        let mut part_rows = part_stmt.query(rusqlite::params![&session_id, &msg_id])?;
        let mut part_idx = 0usize;

        while let Some(part_row) = part_rows.next()? {
            let part_id: String = part_row.get(0)?;
            let part_data: String = part_row.get(1)?;
            let part_json: serde_json::Value = serde_json::from_str(&part_data)
                .with_context(|| format!("Failed to parse OpenCode part {part_id} JSON"))?;
            if let Some(entry_type) = opencode_part_entry(&part_json, role) {
                let mut event = SessionFileEvent::new(
                    format!("opencode-sqlite-{}-{}-{}", msg_idx, part_idx, part_id),
                    entry_type,
                    (msg_idx * 1000 + part_idx) as u64,
                    ah_core::observed_events::AgentType::OpenCode,
                );
                event.raw_json = Some(part_data);
                events.push(event);
            }
            part_idx += 1;
        }

        if part_idx == 0 && role == "assistant" {
            if let Some(message) = msg_json["error"]["data"]["message"].as_str() {
                let mut event = SessionFileEvent::new(
                    format!("opencode-sqlite-{}-error", msg_idx),
                    SessionEntryType::AgentMessage {
                        content: message.to_string(),
                        is_thinking: false,
                    },
                    (msg_idx * 1000) as u64,
                    ah_core::observed_events::AgentType::OpenCode,
                );
                event.raw_json = Some(msg_data);
                events.push(event);
            }
        }

        msg_idx += 1;
    }

    Ok(events)
}

fn parse_latest_opencode_session_events(
    native_home_dir: &Path,
    config_name: &str,
) -> Result<Option<Vec<SessionFileEvent>>> {
    // OpenCode 1.1.x: $AH_HOME/agents/opencode/.local/share/opencode/storage/session/**/*.json
    // OpenCode 1.2.x: $AH_HOME/agents/opencode/.local/share/opencode/*.db
    let opencode_data = native_home_dir.join(".local/share/opencode");
    let opencode_storage = native_home_dir.join(".local/share/opencode/storage");
    let session_dir = opencode_storage.join("session");
    let session_files = find_files_with_extensions(&session_dir, &["json"]);
    let db_files = find_files_with_suffix(&opencode_data, ".db");
    tracing::info!(
        "[{}] Found {} OpenCode JSON session file(s) under {} and {} SQLite DB(s) under {}",
        config_name,
        session_files.len(),
        session_dir.display(),
        db_files.len(),
        opencode_data.display()
    );

    if let Some(latest) = session_files.into_iter().max_by_key(|p| {
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
    }) {
        tracing::info!(
            "[{}] Parsing OpenCode session file: {}",
            config_name,
            latest.display()
        );
        let oc_session_id =
            latest.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
        return parse_opencode_session_files(&opencode_storage, &oc_session_id).map(Some);
    }

    if let Some(latest_db) = db_files.into_iter().max_by_key(|p| {
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
    }) {
        tracing::info!(
            "[{}] Parsing OpenCode SQLite session DB: {}",
            config_name,
            latest_db.display()
        );
        return parse_opencode_sqlite_session_db(&latest_db).map(Some);
    }

    tracing::warn!(
        "[{}] No OpenCode session files found under {} or {}",
        config_name,
        session_dir.display(),
        opencode_data.display()
    );
    Ok(None)
}

async fn wait_for_opencode_native_tool_evidence(
    native_home_dir: &Path,
    config_name: &str,
    scenario_name: &str,
    expected: &[String],
    timeout: Duration,
) -> Result<Vec<SessionFileEvent>> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut last_events = Vec::new();
    let mut last_tools = Vec::new();

    loop {
        if let Some(events) = parse_latest_opencode_session_events(native_home_dir, config_name)? {
            last_tools = extract_session_file_tool_names(&events);
            last_events = events;
            if tool_evidence_satisfied(config_name, scenario_name, expected, &last_tools) {
                return Ok(last_events);
            }
        }

        if tokio::time::Instant::now() >= deadline {
            tracing::warn!(
                "[{}] Timed out waiting for native OpenCode tool evidence for {}: expected={:?}, observed={:?}",
                config_name,
                scenario_name,
                expected,
                last_tools
            );
            return Ok(last_events);
        }

        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Parse a Goose native session content block (an element of a `messages`
/// row's `content_json` array) into a `SessionEntryType`.
///
/// Current Goose (1.2x/1.3x/1.4x) persists sessions to a SQLite `sessions.db`,
/// not the reverse-engineered JSONL format modeled by
/// `ah_agents::goose::{GooseHeader,GooseMessage,GooseContentBlock}`. Each
/// `messages.content_json` is a JSON array of tagged blocks:
///
/// - text:         `{"type":"text","text":"..."}`
/// - toolRequest:  `{"type":"toolRequest","id":"call_1",
///                    "toolCall":{"status":"success",
///                                "value":{"name":"developer__shell",
///                                         "arguments":{...}}}}`
/// - toolResponse: `{"type":"toolResponse","id":"call_1",
///                    "toolResult":{"status":"success",
///                                  "value":{"content":[...],"isError":false}}}`
///
/// Tool-response messages carry the `user` role in the DB, but we classify by
/// block type first so they surface as `ToolResult`, not `UserMessage`.
fn goose_content_block_entry(block: &serde_json::Value, role: &str) -> Option<SessionEntryType> {
    match block.get("type").and_then(|t| t.as_str()).unwrap_or_default() {
        "text" => {
            let text = block.get("text").and_then(|t| t.as_str()).unwrap_or_default().to_string();
            if role == "user" {
                // goose 1.50.1 persists its own `<turn-context>` orientation
                // block as a separate `user` row, which the AHR projection
                // drops because the human never typed it. Both sides of this
                // comparison have to agree about that, so ask the projection's
                // own predicate rather than restating the rule here.
                if GooseSessionWatcher::is_turn_context_envelope(&text) {
                    return None;
                }
                Some(SessionEntryType::UserMessage { content: text })
            } else {
                Some(SessionEntryType::AgentMessage {
                    content: text,
                    is_thinking: false,
                })
            }
        }
        "toolRequest" => {
            let id = block.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            // Newer Goose nests the call under `toolCall.value`; be defensive
            // about older shapes that put `name`/`arguments` directly on the
            // `toolCall` object.
            let call = block.get("toolCall");
            let value = call.and_then(|c| c.get("value")).or(call);
            let tool_name = value
                .and_then(|v| v.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let args =
                value.and_then(|v| v.get("arguments")).cloned().unwrap_or(serde_json::json!({}));
            Some(SessionEntryType::ToolUse {
                tool_name,
                tool_id: Some(id),
                args,
            })
        }
        "toolResponse" => {
            let id = block.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            let result = block.get("toolResult");
            let status = result.and_then(|r| r.get("status")).and_then(|v| v.as_str());
            let is_error_flag = result
                .and_then(|r| r.get("value"))
                .and_then(|v| v.get("isError"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let is_error = matches!(status, Some("error")) || is_error_flag;
            let content =
                result.and_then(|r| r.get("value")).map(|v| v.to_string()).unwrap_or_default();
            Some(SessionEntryType::ToolResult {
                tool_id: id,
                content,
                is_error,
            })
        }
        // Reasoning / redacted / image blocks are not part of the agreement
        // comparison; skip them rather than emitting Unknown events.
        "thinking" | "redactedThinking" | "image" => None,
        "" => None,
        other => Some(SessionEntryType::Unknown {
            description: format!("Goose content block type: {other}"),
        }),
    }
}

/// Parse a single Goose SQLite `sessions.db`, reading the most recently updated
/// session's messages in order. Mirrors `parse_opencode_sqlite_session_db`.
fn parse_goose_sqlite_session_db(db_path: &Path) -> Result<Vec<SessionFileEvent>> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("Failed to open Goose SQLite DB {}", db_path.display()))?;

    let session_id: String = conn
        .query_row(
            "SELECT id FROM sessions ORDER BY updated_at DESC, created_at DESC, id DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .with_context(|| format!("No Goose sessions found in {}", db_path.display()))?;

    let mut message_stmt = conn.prepare(
        "SELECT role, content_json FROM messages \
         WHERE session_id = ?1 \
         ORDER BY created_timestamp, id",
    )?;
    let mut message_rows = message_stmt.query([&session_id])?;

    let mut events = Vec::new();
    let mut msg_idx = 0usize;
    while let Some(message_row) = message_rows.next()? {
        let role: String = message_row.get(0)?;
        let content_json: String = message_row.get(1)?;
        let blocks: serde_json::Value = serde_json::from_str(&content_json).with_context(|| {
            format!("Failed to parse Goose message content_json: {content_json}")
        })?;
        if let Some(array) = blocks.as_array() {
            for (block_idx, block) in array.iter().enumerate() {
                if let Some(entry_type) = goose_content_block_entry(block, &role) {
                    let mut event = SessionFileEvent::new(
                        format!("goose-sqlite-{msg_idx}-{block_idx}"),
                        entry_type,
                        (msg_idx * 1000 + block_idx) as u64,
                        ah_core::observed_events::AgentType::Goose,
                    );
                    event.raw_json = Some(block.to_string());
                    events.push(event);
                }
            }
        }
        msg_idx += 1;
    }

    Ok(events)
}

/// Parse the Goose native session store(s) discovered under the agent home.
/// Named to mirror the other agents' `parse_<agent>_session_files` helpers.
fn parse_goose_session_files(db_paths: &[PathBuf]) -> Result<Vec<SessionFileEvent>> {
    let mut events = Vec::new();
    for path in db_paths {
        events.extend(parse_goose_sqlite_session_db(path)?);
    }
    Ok(events)
}

// ---------------------------------------------------------------------------
// AHR event extraction helpers
// ---------------------------------------------------------------------------

/// Extract tool-use names from AHR SessionEvent list.
fn extract_ahr_tool_use_names(ahr_events: &[ApiSessionEvent]) -> Vec<String> {
    ahr_events
        .iter()
        .filter_map(|e| match e {
            ApiSessionEvent::ToolUse(tu) => String::from_utf8(tu.tool_name.clone()).ok(),
            _ => None,
        })
        .collect()
}

fn extract_ahr_tool_use_identities(ahr_events: &[ApiSessionEvent]) -> Vec<(String, String)> {
    ahr_events
        .iter()
        .filter_map(|event| {
            let ApiSessionEvent::ToolUse(tool_use) = event else {
                return None;
            };
            let tool_name = String::from_utf8(tool_use.tool_name.clone()).ok()?;
            let tool_id = String::from_utf8(tool_use.tool_execution_id.clone()).ok()?;
            Some((normalize_tool_name(&tool_name), tool_id))
        })
        .collect()
}

fn extract_ahr_user_message_evidence(ahr_events: &[ApiSessionEvent]) -> Vec<String> {
    let user_input_messages = ahr_events
        .iter()
        .filter_map(|event| match event {
            ApiSessionEvent::UserInput(ui) => String::from_utf8(ui.content.clone()).ok(),
            _ => None,
        })
        .collect::<HashSet<_>>();

    let mut messages = Vec::new();
    for event in ahr_events {
        match event {
            ApiSessionEvent::UserInput(ui) => {
                if let Ok(content) = String::from_utf8(ui.content.clone()) {
                    messages.push(content);
                }
            }
            ApiSessionEvent::ToolUse(tu) => {
                let Ok(tool_name) = String::from_utf8(tu.tool_name.clone()) else {
                    continue;
                };
                if tool_name != "spawn_agent" {
                    continue;
                }
                let Ok(tool_args) = String::from_utf8(tu.tool_args.clone()) else {
                    continue;
                };
                let Ok(args) = serde_json::from_str::<serde_json::Value>(&tool_args) else {
                    continue;
                };
                if let Some(message) = args.get("message").and_then(|value| value.as_str()) {
                    if !user_input_messages.contains(message) {
                        messages.push(message.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    messages
}

/// Extract tool names from parsed SessionFileEvents.
fn extract_session_file_tool_names(events: &[SessionFileEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match &e.entry_type {
            SessionEntryType::ToolUse { tool_name, .. } => Some(tool_name.clone()),
            SessionEntryType::ToolResult { tool_id, .. } => {
                tool_id.split_once(':').map(|(tool_name, _)| tool_name.to_string())
            }
            _ => None,
        })
        .collect()
}

fn extract_session_file_tool_identities(events: &[SessionFileEvent]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|event| match &event.entry_type {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id: Some(tool_id),
                ..
            } => Some((normalize_tool_name(tool_name), tool_id.clone())),
            _ => None,
        })
        .collect()
}

/// Extract user message content from parsed SessionFileEvents.
fn extract_session_file_user_messages(events: &[SessionFileEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match &e.entry_type {
            SessionEntryType::UserMessage { content } => {
                if !content.is_empty() {
                    Some(content.clone())
                } else {
                    None
                }
            }
            _ => None,
        })
        .collect()
}

/// Normalize user message content before comparing native session files to AHR.
///
/// Some agents persist internal control messages using the user role. Grok
/// writes a synthetic `<user_info>` preamble, while Codex writes a
/// `<turn_aborted>` marker when a parent cancels a child. The Codex native-file
/// merger already excludes that marker because it is transport state rather
/// than user input; apply the same rule to AHR evidence before comparison.
/// Codex also delivers `<subagent_notification>` asynchronously, so its native
/// timestamp can race with the next child prompt even though both recordings
/// contain identical causal evidence. Stably place those notifications after
/// real prompts while preserving every message and each subgroup's order. The
/// raw parsers remain observable and only this agreement view is normalized.
fn normalize_user_messages_for_ahr_agreement(
    software: AgentSoftware,
    messages: Vec<String>,
) -> Vec<String> {
    let filtered = messages
        .into_iter()
        .filter(|content| {
            !(software == AgentSoftware::Grok && is_grok_user_info_preamble(content)
                || software == AgentSoftware::Codex && is_codex_turn_aborted_marker(content))
        })
        .collect::<Vec<_>>();
    if software != AgentSoftware::Codex {
        return filtered;
    }

    let (mut prompts, notifications): (Vec<_>, Vec<_>) = filtered
        .into_iter()
        .partition(|content| !is_codex_subagent_notification(content));
    prompts.extend(notifications);
    prompts
}

fn is_codex_turn_aborted_marker(content: &str) -> bool {
    let trimmed = content.trim();
    trimmed.starts_with("<turn_aborted>") && trimmed.ends_with("</turn_aborted>")
}

fn is_codex_subagent_notification(content: &str) -> bool {
    let trimmed = content.trim();
    trimmed.starts_with("<subagent_notification>") && trimmed.ends_with("</subagent_notification>")
}

fn is_grok_user_info_preamble(content: &str) -> bool {
    let trimmed = content.trim();
    trimmed.starts_with("<user_info>")
        && trimmed.ends_with("</user_info>")
        && trimmed.contains("OS Version:")
        && trimmed.contains("Shell:")
        && trimmed.contains("Workspace Path:")
        && trimmed.contains("Today's date:")
}

/// Check if `needle` is a subsequence of `haystack`.
///
/// Each element in `needle` must appear in `haystack` in order, but they
/// do not need to be contiguous.
fn is_subsequence(needle: &[String], haystack: &[String]) -> bool {
    let mut hay_iter = haystack.iter();
    for n in needle {
        loop {
            match hay_iter.next() {
                Some(h) if h == n => break,
                Some(_) => continue,
                None => return false,
            }
        }
    }
    true
}

fn normalize_tool_name(tool_name: &str) -> String {
    // Drop an `<extension>__` namespace qualifier before anything else. It
    // names where a tool came from, not which tool it is, and the two sides of
    // this comparison do not have to agree on carrying it: goose 1.50.1
    // declares the builtin developer tools BARE (`shell`, `write`, `edit`,
    // `tree` — read straight off the pinned build's own request), still accepts
    // the qualified spelling the static profile emits for the 1.23.x builds
    // that required it, and records the resolved bare name in sessions.db
    // either way. Comparing `developer__tree` against the recorded `tree`
    // would make the qualifier part of the tool's identity, which it is not.
    // Note the punctuation strip below cannot do this: it would reduce
    // `developer__tree` to `developertree`, never to `tree`.
    let tool_name = match tool_name.split_once("__") {
        Some((extension, unqualified)) if !extension.is_empty() && !unqualified.is_empty() => {
            unqualified
        }
        _ => tool_name,
    };
    // Canonicalize capability aliases next so the same logical tool compares
    // equal across agents and platforms — claude-code-acp advertises `Bash` on
    // POSIX but `PowerShell` on Windows, and Codex's shell tool is
    // `exec_command` or `shell_command` depending on its version. The profile
    // builds expectations with the canonical name; the observed session files
    // carry whatever the live agent emitted.
    ToolProfiles::canonical_capability_name(tool_name)
        .chars()
        .filter(|c| *c != '_' && *c != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_tool_sequence_covered(expected: &[String], observed: &[String]) -> bool {
    let normalized_expected =
        expected.iter().map(|tool| normalize_tool_name(tool)).collect::<Vec<_>>();
    let normalized_observed =
        observed.iter().map(|tool| normalize_tool_name(tool)).collect::<Vec<_>>();
    is_subsequence(&normalized_expected, &normalized_observed)
}

fn is_tool_sequence_exact(expected: &[String], observed: &[String]) -> bool {
    let normalized_expected =
        expected.iter().map(|tool| normalize_tool_name(tool)).collect::<Vec<_>>();
    let normalized_observed =
        observed.iter().map(|tool| normalize_tool_name(tool)).collect::<Vec<_>>();
    normalized_expected == normalized_observed
}

fn tool_name_multiset(tools: &[String]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for tool in tools {
        *counts.entry(normalize_tool_name(tool)).or_insert(0) += 1;
    }
    counts
}

fn tool_identity_multiset(tools: &[(String, String)]) -> BTreeMap<(String, String), usize> {
    let mut counts = BTreeMap::new();
    for tool in tools {
        *counts.entry(tool.clone()).or_insert(0) += 1;
    }
    counts
}

fn is_codex_concurrent_scenario(agent_name: &str, scenario_name: &str) -> bool {
    agent_name == "codex" && scenario_name == "codex_all_events.yaml"
}

fn requires_exact_tool_sequence(agent_name: &str, scenario_name: &str) -> bool {
    matches!(
        (agent_name, scenario_name),
        ("opencode", "opencode_all_events.yaml") | ("copilot", "copilot_all_events.yaml")
    )
}

fn assert_expected_tool_evidence(
    agent_name: &str,
    scenario_name: &str,
    evidence_source: &str,
    expected: &[String],
    observed: &[String],
) {
    assert!(
        observed.len() >= expected.len(),
        "[{}] {} tool evidence is incomplete for scenario {}.\n\
         Expected at least {} tool-use event(s): {:?}\n\
         Observed {} tool-use event(s): {:?}",
        agent_name,
        evidence_source,
        scenario_name,
        expected.len(),
        expected,
        observed.len(),
        observed,
    );
    if is_codex_concurrent_scenario(agent_name, scenario_name) {
        let expected_counts = tool_name_multiset(expected);
        let observed_counts = tool_name_multiset(observed);
        assert!(
            expected_counts.iter().all(|(tool, expected_count)| {
                observed_counts.get(tool).copied().unwrap_or_default() >= *expected_count
            }),
            "[{}] {} tool evidence does not cover the concurrent scenario tool multiset.\n\
             Expected native multiset: {:?}\n\
             Observed multiset:        {:?}",
            agent_name,
            evidence_source,
            expected_counts,
            observed_counts,
        );
    } else if requires_exact_tool_sequence(agent_name, scenario_name) {
        assert!(
            is_tool_sequence_exact(expected, observed),
            "[{}] {} tool evidence must exactly match expected scenario tool sequence.\n\
             Expected native sequence: {:?}\n\
             Observed sequence:        {:?}",
            agent_name,
            evidence_source,
            expected,
            observed,
        );
    } else {
        assert!(
            is_tool_sequence_covered(expected, observed),
            "[{}] {} tool evidence does not cover expected scenario tool sequence in order.\n\
             Expected native sequence: {:?}\n\
             Observed sequence:        {:?}",
            agent_name,
            evidence_source,
            expected,
            observed,
        );
    }
}

fn tool_evidence_satisfied(
    agent_name: &str,
    scenario_name: &str,
    expected: &[String],
    observed: &[String],
) -> bool {
    if observed.len() < expected.len() {
        return false;
    }
    if is_codex_concurrent_scenario(agent_name, scenario_name) {
        let expected_counts = tool_name_multiset(expected);
        let observed_counts = tool_name_multiset(observed);
        expected_counts.iter().all(|(tool, expected_count)| {
            observed_counts.get(tool).copied().unwrap_or_default() >= *expected_count
        })
    } else if requires_exact_tool_sequence(agent_name, scenario_name) {
        is_tool_sequence_exact(expected, observed)
    } else {
        is_tool_sequence_covered(expected, observed)
    }
}

fn read_ahr_events(events_ahr: &Path, agent_name: &str) -> Result<Vec<ApiSessionEvent>> {
    ah_rest_server::ahr_events::reconstruct_session_events(events_ahr).with_context(|| {
        format!(
            "[{}] Failed to reconstruct AHR events from {}",
            agent_name,
            events_ahr.display()
        )
    })
}

async fn wait_for_ahr_tool_evidence(
    events_ahr: &Path,
    agent_name: &str,
    scenario_name: &str,
    expected: &[String],
    timeout: Duration,
) -> Result<Vec<ApiSessionEvent>> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut last_events = Vec::new();
    let mut last_tools = Vec::new();

    loop {
        if events_ahr.exists() {
            last_events = read_ahr_events(events_ahr, agent_name)?;
            last_tools = extract_ahr_tool_use_names(&last_events);
            if tool_evidence_satisfied(agent_name, scenario_name, expected, &last_tools) {
                return Ok(last_events);
            }
        }

        if tokio::time::Instant::now() >= deadline {
            tracing::warn!(
                "[{}] Timed out waiting for AHR tool evidence for {}: expected={:?}, observed={:?}",
                agent_name,
                scenario_name,
                expected,
                last_tools
            );
            return Ok(last_events);
        }

        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn agreement_api_key_for(config: &AgreementTestConfig) -> String {
    let scenario_path = scenarios_dir().join(config.scenario);
    let is_multi_role = Scenario::from_file(&scenario_path)
        .ok()
        .and_then(|scenario| scenario.server.and_then(|server| server.roles))
        .is_some_and(|roles| roles.contains_key("main_agent"));

    if is_multi_role {
        "test-key-main_agent".to_string()
    } else {
        format!("test-agreement-{}", config.name)
    }
}

// ---------------------------------------------------------------------------
// Core test logic
// ---------------------------------------------------------------------------

/// The basis on which an agent's AHR stream is checked for agreement.
///
/// Most agents persist a native session-event file (claude-code, codex,
/// opencode, goose, grok); their AHR stream is compared against that parsed
/// native file (`NativeFile`). Agents WITHOUT a recoverable native session-event
/// file — they only tar up their whole state dir (gemini, and later qwen /
/// copilot) — instead have their AHR stream checked against the comprehensive
/// scenario's declared tool calls + user messages (`ScenarioExpectation`): the
/// scenario is the contract and the test asserts the real agent's AHR reproduces
/// every declared event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgreementBasis {
    /// Compare the AHR stream against the agent's parsed native session file.
    NativeFile,
    /// Compare the AHR stream against the scenario's declared expectations.
    ScenarioExpectation,
}

/// Configuration for a session file / AHR agreement test.
struct AgreementTestConfig {
    /// Human-readable name for logging.
    name: &'static str,
    /// Scenario file relative to scenarios/session_format/.
    scenario: &'static str,
    /// Agent software type.
    software: AgentSoftware,
    /// Whether agreement is checked against the native session file or the
    /// scenario's declared expectations.
    agreement_basis: AgreementBasis,
    /// LLM API style for the proxy.
    api_style: LlmApiStyle,
    /// Agent type for the proxy's --agent-type flag.
    proxy_agent_type: AgentType,
    /// Multi-Version-Agent-Compatibility M4: how to launch a specific agent
    /// CLI build. When `Some`, its
    /// [`ResolvedAgentLaunch::single_program_path`] is published to the spawned
    /// agent's environment via `AH_CLAUDE_BINARY` / `AH_CODEX_BINARY` / … so
    /// `resolve_preferred_binary` picks this version regardless of PATH
    /// ordering. `None` reverts to whatever `which::which` resolves — the
    /// pre-M4 default and the current fallback path when neither
    /// `AH_INSTALLED_CLAUDE_CODE_VERSIONS` nor
    /// `AH_INSTALLED_CODEX_VERSIONS` is populated by the DIY / Nix shell.
    ///
    /// NOTE: this arm pins the build through a product ENV VAR rather than
    /// spawning the agent itself, so it is the one launch channel that cannot
    /// carry a node-wrap's argument prefix — see `single_program_path`.
    agent_launch: Option<ResolvedAgentLaunch>,
    /// M4: absolute path to `agent-requests/<tool>/<version>/`, the
    /// recorded scenario baseline the running agent build is expected to
    /// agree with. Verified for existence (specifically `tools.json`)
    /// before the scenario is driven, so a newly-installed but
    /// un-recorded version fails loudly with the `just record-agent-
    /// archive` remediation hint. `None` on the fallback / non-DIY path
    /// because there is no per-version archive to align against.
    agent_archive_dir: Option<PathBuf>,
    /// M4: version string mirroring the archive directory name (e.g.
    /// `"2.1.143"`) — used only for logging and the archive-missing
    /// error message.
    agent_version: Option<String>,
}

impl AgreementTestConfig {
    /// Minimal constructor for the small unit tests below that only need
    /// the scenario / software / API-style metadata (e.g. the
    /// `agreement_api_key_for` and `sse_terminal_timeout` checks) — leaves
    /// the M4 per-version fields at `None`.
    fn new_unversioned(
        name: &'static str,
        scenario: &'static str,
        software: AgentSoftware,
        api_style: LlmApiStyle,
        proxy_agent_type: AgentType,
    ) -> Self {
        Self {
            name,
            scenario,
            software,
            agreement_basis: AgreementBasis::NativeFile,
            api_style,
            proxy_agent_type,
            agent_launch: None,
            agent_archive_dir: None,
            agent_version: None,
        }
    }

    fn sse_terminal_timeout(&self) -> Duration {
        match self.software {
            // These real agents can spend several minutes draining their tool
            // sequence and publishing terminal status under full-suite load.
            // Codex 0.142.0 has crossed the old 240-second ceiling after all
            // substantive events arrived, so preserve a 360-second evidence
            // window while retaining 120 seconds for diagnostics and cleanup
            // beneath nextest's 480-second agreement-test ceiling.
            AgentSoftware::Claude
            | AgentSoftware::Codex
            | AgentSoftware::Opencode
            | AgentSoftware::Goose
            | AgentSoftware::Grok => SLOW_AGREEMENT_TERMINAL_TIMEOUT,
            _ => Duration::from_secs(120),
        }
    }
}

/// Run the session file / AHR agreement test for a single agent.
///
/// Steps:
/// 1. Start LlmMockServer proxy with the scenario
/// 2. Start REST server with recordings_dir
/// 3. Create task with the real agent binary
/// 4. Collect SSE events until session completes
/// 5. Find the agent's native session file
/// 6. Parse the native session file
/// 7. Reconstruct AHR events
/// 8. Compare tool call names and order
/// 9. Compare user messages
async fn run_session_file_ahr_agreement(config: AgreementTestConfig) -> Result<()> {
    init_tracing();
    match (&config.agent_version, &config.agent_launch) {
        (Some(ver), Some(launch)) => {
            tracing::info!(
                "Test: session_file_ahr_agreement_{} (agent version {}, binary {})",
                config.name,
                ver,
                launch.describe(),
            );
        }
        _ => {
            tracing::info!(
                "Test: session_file_ahr_agreement_{} (which::which fallback — no per-version binary pinned)",
                config.name,
            );
        }
    }

    // Multi-Version-Agent-Compatibility M4: verify the RESOLVED change-point
    // archive exists before doing any expensive spawn work. Under the
    // change-point corpus model `archive_dir` is `agent_archive_dir_for`'s
    // RESOLVED directory — the archive at the latest archived in-window version
    // `<=` this version (the schema in effect). If not even a prior change-point
    // resolves (e.g. the baseline anchor is missing), this fails LOUDLY here
    // with the `just record-agent-archive` hint, not silently or via a confusing
    // downstream assertion.
    if let (Some(archive_dir), Some(version)) = (&config.agent_archive_dir, &config.agent_version) {
        let tools_json = archive_dir.join("tools.json");
        if !tools_json.exists() {
            let tool_slug = match config.software {
                AgentSoftware::Claude => "claude-code",
                AgentSoftware::Codex => "codex",
                AgentSoftware::Opencode => "opencode",
                AgentSoftware::Goose => "goose",
                AgentSoftware::Gemini => "gemini",
                AgentSoftware::Qwen => "qwen",
                AgentSoftware::Copilot => "copilot",
                AgentSoftware::Amp => "amp",
                other => anyhow::bail!(
                    "M4 archive check invoked for unsupported agent software {other:?}"
                ),
            };
            anyhow::bail!(
                "{tool_slug} {version} is installed but has no scenario archive.\n\
                 Expected: {archive}\n\
                 Record one with:\n    just record-agent-archive {tool_slug} {version}\n\
                 Then re-run this test.",
                tool_slug = tool_slug,
                version = version,
                archive = tools_json.display(),
            );
        }
        tracing::info!(
            "[{}] M4: located recorded scenario archive at {}",
            config.name,
            archive_dir.display(),
        );
    }

    let scenario_path = scenarios_dir().join(config.scenario);
    require_agreement_scenario(&scenario_path)?;
    let temp_dir = agreement_scratch_dir()?;
    let ah_binary = ah_core::agent_executor::ah_full_path()
        .map(PathBuf::from)
        .map_err(anyhow::Error::msg)
        .context("resolve the production ah binary for agreement daemon ownership")?;
    let mut daemon_scope = ScopedTestDaemonEnvironment::install(temp_dir.path(), ah_binary)
        .context("isolate auto-daemon state for session-file agreement test")?;
    let working_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&working_dir)?;
    init_git_repo(&working_dir, config.software)?;
    let expectation_workspace = if config.software == AgentSoftware::Copilot {
        // Live-catalog reconciliation happens after the agent completes, but
        // Copilot's write mapping consults the filesystem to distinguish a new
        // path from an existing one. Keep an untouched copy of the initial
        // workspace so expected names reflect mapping time, not final state.
        let path = temp_dir.path().join("expectation-workspace");
        std::fs::create_dir_all(&path)?;
        init_git_repo(&path, config.software)?;
        path
    } else {
        working_dir.clone()
    };
    let scenario_prompt = first_scenario_user_prompt(&scenario_path)?;
    let mut expected_tool_evidence =
        scenario_expected_tool_evidence(&scenario_path, config.software, &expectation_workspace)?;
    let mut expected_native_tool_names = expected_tool_evidence
        .iter()
        .map(|tool| tool.native_tool_name.clone())
        .collect::<Vec<_>>();
    tracing::info!(
        "[{}] Scenario {} expects {} agentToolUse event(s): {:?}",
        config.name,
        config.scenario,
        expected_tool_evidence.len(),
        expected_tool_evidence,
    );

    let recordings_dir = temp_dir.path().join("recordings");
    let db_path = temp_dir.path().join("session_file_ahr.sqlite");
    let (request_log, proxy_process_log) = agreement_diagnostic_paths(&config);
    let mut diagnostic_artifacts =
        AgreementDiagnosticArtifacts::new([request_log.clone(), proxy_process_log.clone()]);

    // Keep all Agent Harbor state and native agent session files under this
    // test's temp directory. These values are passed through the REST server's
    // per-agent environment instead of mutating this test process, so agreement
    // cases can run concurrently without racing on process-global variables.
    let fake_home = temp_dir.path().join("home");
    let fake_ah_home = temp_dir.path().join("ah-home");
    let xdg_config_home = fake_home.join(".config");
    let xdg_cache_home = fake_home.join(".cache");
    let xdg_data_home = fake_home.join(".local/share");
    let xdg_state_home = fake_home.join(".local/state");
    for dir in [
        &fake_home,
        &fake_ah_home,
        &xdg_config_home,
        &xdg_cache_home,
        &xdg_data_home,
        &xdg_state_home,
    ] {
        std::fs::create_dir_all(dir)?;
    }
    let mut agent_env_overrides = vec![
        ("HOME".to_string(), fake_home.to_string_lossy().to_string()),
        (
            "_AH_TEST_HOME".to_string(),
            fake_home.to_string_lossy().to_string(),
        ),
        (
            "AH_HOME".to_string(),
            fake_ah_home.to_string_lossy().to_string(),
        ),
        (
            "XDG_CONFIG_HOME".to_string(),
            xdg_config_home.to_string_lossy().to_string(),
        ),
        (
            "XDG_CACHE_HOME".to_string(),
            xdg_cache_home.to_string_lossy().to_string(),
        ),
        (
            "XDG_DATA_HOME".to_string(),
            xdg_data_home.to_string_lossy().to_string(),
        ),
        (
            "XDG_STATE_HOME".to_string(),
            xdg_state_home.to_string_lossy().to_string(),
        ),
        (
            "AH_PRESERVE_NATIVE_SESSION_FILES".to_string(),
            "1".to_string(),
        ),
        // Claude Code makes a blocking statsig/telemetry call during startup
        // before it will answer the first prompt. Against this harness's mock
        // LLM provider that traffic can never do anything useful, so it is
        // dead time on every cell of a 58-version matrix — and where the
        // endpoint hangs rather than failing fast it is documented elsewhere
        // in this package as costing ~120 s per launch (see
        // `src/agent_launcher.rs`, `tests/egress_request_domain_e2e.rs`,
        // `tests/extensions_live_launch.rs`). Every other long-form Claude test
        // here already sets the kill switch, including the sibling resume
        // matrix (`tests/resume_from_ahr_matrix.rs`); the record matrix was
        // the one that did not. Ignored by the other agents' binaries, so it
        // is safe to publish for the whole matrix.
        (
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".to_string(),
            "1".to_string(),
        ),
    ];

    // A capture also has to move the agent's TEMP directory. The harness fakes
    // HOME and the XDG roots but lets TMPDIR through, and on Linux
    // scripts/run-test-suite.sh points that at $HOME/.aht-<hash>/run-<pid> —
    // which opencode (for one) quotes verbatim into its bash tool description
    // ("Use `<tmp>/opencode` for temporary work"). That lands in the `tools`
    // array, so it reaches the canonical archive and not just the recorded
    // prompt. Ordinary runs keep the suite's TMPDIR so their agent scratch
    // stays where cleanup-test-processes.sh looks for it.
    if std::env::var_os(CAPTURE_RUN_ENV).is_some() {
        let capture_tmp = temp_dir.path().join("tmp");
        std::fs::create_dir_all(&capture_tmp)?;
        let capture_tmp = capture_tmp.to_string_lossy().to_string();
        for key in ["TMPDIR", "TMP", "TEMP"] {
            agent_env_overrides.push((key.to_string(), capture_tmp.clone()));
        }
    }

    // Multi-Version-Agent-Compatibility M4: when the caller pinned a
    // per-version binary (`AH_INSTALLED_*_VERSIONS` matrix), route the
    // agent CLI resolution through `resolve_preferred_binary` inside the
    // spawned launcher by publishing `AH_CLAUDE_BINARY` / `AH_CODEX_BINARY`.
    // The env override is the highest-priority branch in the resolver, so
    // PATH ordering (which may still point at the pinned "current" shim)
    // does not decide which claude / codex build the matrix cell runs
    // against.
    //
    // The env var carries ONE program path and no argument prefix, so an npm
    // install (gemini / qwen / copilot on the DIY Windows sync) is pinned via
    // `single_program_path()` — the `node_modules/.bin/<tool>` launcher shim —
    // rather than the exact `node <js-entry>` node-wrap the direct-spawn arms
    // use. See `ResolvedAgentLaunch::single_program_path` for why and for the
    // multi-line-argument limitation that comes with the shim.
    if let Some(launch) = config.agent_launch.as_ref() {
        let binary_path = launch.single_program_path();
        let override_var = match config.software {
            AgentSoftware::Claude => Some("AH_CLAUDE_BINARY"),
            AgentSoftware::Codex => Some("AH_CODEX_BINARY"),
            AgentSoftware::Opencode => Some("AH_OPENCODE_BINARY"),
            AgentSoftware::Goose => Some("AH_GOOSE_BINARY"),
            AgentSoftware::Gemini => Some("AH_GEMINI_BINARY"),
            AgentSoftware::Qwen => Some("AH_QWEN_BINARY"),
            AgentSoftware::Copilot => Some("AH_COPILOT_BINARY"),
            AgentSoftware::Amp => Some("AH_AMP_BINARY"),
            AgentSoftware::CursorCli => Some("AH_CURSOR_BINARY"),
            AgentSoftware::Grok => Some("AH_GROK_BINARY"),
            _ => None,
        };
        if let Some(var) = override_var {
            agent_env_overrides.push((var.to_string(), binary_path.to_string_lossy().to_string()));
            tracing::info!(
                "[{}] M4: pinning {}={}",
                config.name,
                var,
                binary_path.display(),
            );
        } else {
            tracing::warn!(
                "[{}] M4: agent_launch is set but software {:?} has no binary-override env var",
                config.name,
                config.software,
            );
        }
    }

    // --- Phase 1: Start LlmMockServer proxy ---

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(&working_dir)
        .with_spawn_timeout(Duration::from_secs(60))
        .with_health_check_timeout(Duration::from_secs(10))
        // Proxy -> AHR tool-event bridge (Agent-Test-Matrix-Completion M4):
        // launch the proxy with a notification socket for every agent so the
        // REST executor can mirror proxy-observed tool calls into the AHR for
        // ScenarioExpectation-basis agents (gemini/qwen/copilot). The no-double-
        // emit guard keeps ACP and native-file agents unaffected.
        .with_notification_socket();

    let proxy = orchestrator
        .spawn_proxy_for_agent_with_diagnostics(
            &scenario_path,
            0,
            config.proxy_agent_type,
            None,
            ProxySpawnDiagnostics {
                request_log: Some(&request_log),
                pinned_agent_version: config.agent_version.as_deref(),
                process_log: Some(&proxy_process_log),
            },
        )
        .await
        .context("Failed to spawn LlmMockServer proxy")?;

    assert_eq!(
        proxy.process_log_path(),
        Some(proxy_process_log.as_path()),
        "[{}] proxy handle did not retain its persistent process log path",
        config.name,
    );
    if let Some(version) = config.agent_version.as_deref() {
        assert_eq!(
            proxy.command_option_value("--agent-version"),
            Some(std::ffi::OsStr::new(version)),
            "[{}] the exact spawned proxy command did not receive the pinned agent version",
            config.name,
        );
    }

    tracing::info!(
        "[{}] LlmMockServer proxy started on port {} (PID: {}, request_log={}, process_log={})",
        config.name,
        proxy.port(),
        proxy.pid(),
        request_log.display(),
        proxy_process_log.display(),
    );

    let proxy_url = match config.software {
        // Grok, Qwen, and Copilot drive an OpenAI-compatible client that appends
        // only `/chat/completions` to the configured base URL (Qwen Code sets it
        // via `OPENAI_BASE_URL`; Copilot BYOK sets it via
        // `COPILOT_PROVIDER_BASE_URL`). The mock proxy serves
        // `/v1/chat/completions`, so the base URL handed to these agents MUST
        // include the `/v1` version segment or every request 404s and the agent
        // never reaches the proxy (no tool calls broadcast, empty AHR).
        // Opencode/Goose configure their own provider path and take the bare host.
        AgentSoftware::Grok | AgentSoftware::Qwen | AgentSoftware::Copilot => {
            format!("http://127.0.0.1:{}/v1", proxy.port())
        }
        _ => format!("http://127.0.0.1:{}", proxy.port()),
    };

    // --- Cursor: transparent connect-redirect MITM reachability (SBCI) ---
    //
    // Unlike the OpenAI/Anthropic-HTTP ScenarioExpectation agents
    // (gemini/qwen/copilot/amp), Cursor speaks its OWN Connect/protobuf wire to
    // `api2.cursor.sh` and IGNORES base-URL overrides (setting
    // `CURSOR_API_ENDPOINT` to a localhost mock makes cursor-agent exit 1 on
    // hosted api-key validation). Its only mock-reachability path is the
    // PRODUCTION transparent request-capture MITM: the REST executor launches
    // cursor via `ah agent record -- ah cursor --no-record …`, whose inner
    // `ah cursor` routes through `AgentStartArgs::run` and — when
    // `AH_REQUEST_CAPTURE` is present in the agent env — wraps the real
    // cursor-agent in `llm-api-proxy raw-tls-mitm-launch`, connect-redirecting
    // cursor's real provider host to a per-session loopback TLS MITM whose
    // backend is THIS mock proxy (which serves the `cursor_proto`
    // RunSSE/BidiAppend routes and broadcasts each served AgentService Write onto
    // the notification socket the proxy→AHR bridge consumes). Process-scoped CA
    // injection makes cursor trust the MITM leaf. This mirrors the exact env
    // recipe `crates/ah-cli/tests/remote_agent_matrix.rs` drives over
    // `ah agent start`; here it is forwarded through the REST server's per-agent
    // environment instead. See specs/LLM-Request-Capture.md.
    if config.software == AgentSoftware::CursorCli {
        let backend = format!("http://127.0.0.1:{}", proxy.port());
        let out_dir = temp_dir.path().join("cursor-request-capture");
        std::fs::create_dir_all(&out_dir)?;
        let routes = AgentSoftware::CursorCli
            .provider_model()
            .connect_redirect_hosts()
            .iter()
            .map(|h| format!("{host}={backend},backend={backend}", host = h.host))
            .collect::<Vec<_>>()
            .join(";");
        let ca_pem = out_dir.join("ca.pem");
        let ca_bundle = out_dir.join("ca-bundle.pem");
        let node_shim = workspace_root().join("scripts").join("ah_node_connect_redirect.cjs");

        let mut cursor_env: Vec<(String, String)> = vec![
            ("AH_REQUEST_CAPTURE".to_string(), "1".to_string()),
            ("AH_REQUEST_CAPTURE_BACKEND".to_string(), backend.clone()),
            ("AH_REQUEST_CAPTURE_ROUTES".to_string(), routes),
            (
                "AH_REQUEST_CAPTURE_OUT_DIR".to_string(),
                out_dir.to_string_lossy().into_owned(),
            ),
            // Native-endpoint auth-token mode (NOT `--api-key`, which triggers
            // cursor's HOSTED api-key validation the local mock cannot satisfy) +
            // file-credentials preload + mock CLI config (approvalMode
            // unrestricted, HTTP/1.1 stream). Read by `CursorAgent::prepare_launch`.
            (
                "CURSOR_AUTH_TOKEN".to_string(),
                agreement_api_key_for(&config),
            ),
            (
                "AH_CURSOR_FORCE_FILE_CREDENTIALS".to_string(),
                "1".to_string(),
            ),
            ("AH_CURSOR_FORCE_HTTP1_AGENT".to_string(), "1".to_string()),
            // Process-scoped CA trust for cursor's Node TLS client + curl/rust
            // fallbacks. The MITM wrapper writes ca.pem / ca-bundle.pem under
            // OUT_DIR before cursor's first TLS call.
            (
                "NODE_EXTRA_CA_CERTS".to_string(),
                ca_pem.to_string_lossy().into_owned(),
            ),
            (
                "SSL_CERT_FILE".to_string(),
                ca_bundle.to_string_lossy().into_owned(),
            ),
            (
                "CURL_CA_BUNDLE".to_string(),
                ca_bundle.to_string_lossy().into_owned(),
            ),
        ];
        // Prefer the freshly-built workspace proxy so the MITM wrapper exercises
        // the source-under-test binary, not a stale packaged one.
        if let Ok(proxy_bin) = which::which("llm-api-proxy") {
            cursor_env.push((
                "AH_LLM_API_PROXY_BIN".to_string(),
                proxy_bin.to_string_lossy().into_owned(),
            ));
        }
        // Cursor redirects connect(2) in JS via the Node connect shim.
        if node_shim.is_file() {
            cursor_env.push((
                "AH_NODE_CONNECT_SHIM_PATH".to_string(),
                node_shim.to_string_lossy().into_owned(),
            ));
        }
        agent_env_overrides.extend(cursor_env);
        tracing::info!(
            "[{}] SBCI: cursor transparent request-capture MITM engaged (backend={}, out_dir={})",
            config.name,
            backend,
            out_dir.display(),
        );
    }

    // --- Phase 2: Start REST server ---

    let expected_events_socket_path = proxy.notification_socket_path().map(Path::to_path_buf);
    let server = start_test_server(
        &db_path,
        &recordings_dir,
        agent_env_overrides,
        expected_events_socket_path,
    )
    .await?;
    let api_url = server.url();
    tracing::info!("[{}] REST server started at {}", config.name, api_url);

    let client = RestClient::from_url(&api_url, AuthConfig::default())?;

    // Keep all fallible verification inside an unwind boundary so both normal
    // errors and assertion panics run the same process-owning cleanup below.
    let mut active_session_id = None;
    let test_outcome = std::panic::AssertUnwindSafe(async {

    // --- Phase 3: Create task with real agent ---

    let mut agent_settings = std::collections::HashMap::new();
    if config.software == AgentSoftware::Grok {
        agent_settings.insert("max_turns".to_string(), serde_json::json!(12));
    }

    // Most agents accept the mock's arbitrary `test-model` (the mock scenario
    // engine ignores the model id). Cursor is the exception: cursor-agent
    // validates the requested model against its OWN available-models list before
    // it will issue a turn, and rejects an unknown id ("Cannot use this model:
    // test-model. Available models: gpt-4o"). Cursor's mock RunSSE turn is driven
    // internally as `gpt-4o` (see `drive_cursor_run_sse`), so launch cursor with
    // `gpt-4o` — a model it accepts and the one the mock plays back.
    let launch_model = if config.software == AgentSoftware::CursorCli {
        "gpt-4o"
    } else {
        "test-model"
    };

    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: config.software,
            version: "latest".to_string(),
        },
        model: launch_model.to_string(),
        count: 1,
        settings: agent_settings,
        display_name: Some(format!("Agreement Test {}", config.name)),
        acp_stdio_launch_command: None,
        tier: None,
    };

    let llm_provider = LlmProviderConfig {
        api_style: config.api_style,
        base_url: Url::parse(&proxy_url).context("Failed to parse proxy URL")?,
        api_key: agreement_api_key_for(&config),
        api_key_is_placeholder: false,
        model: Some(launch_model.to_string()),
    };

    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: scenario_prompt,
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
        workspace_path: Some(working_dir.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![agent],
        llm_provider: Some(llm_provider),
        statistics: None,
        delivery: None,
        output: OutputConfig {
            format: OutputFormatConfig::StreamJson,
            flavor: OutputFlavorConfig::Ah,
            non_interactive: true,
        },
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

    let response = client.create_task(&request).await.context("Failed to create task")?;

    let session_id = response
        .session_ids
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("No session IDs returned from create_task"))?;
    active_session_id = Some(session_id.clone());

    tracing::info!(
        "[{}] Task created, session_id = {}",
        config.name,
        session_id
    );

    // --- Phase 4: Collect SSE events until a terminal status is observed. ---

    let collected =
        collect_events_until_complete(&client, &session_id, config.sse_terminal_timeout()).await?;
    let events = collected.events;
    // Budget rationale: SSE has already reported a terminal session_end
    // event by the time we reach this point. The REST view is fed by the
    // same recorder via the AhrEventWriterRegistry, but its session row
    // is updated by a separate task that drains the recorder queue under
    // the AnyPool's lock. Under `just test-rust` parallel load that
    // drain can lag the SSE fan-out by multiple seconds because the
    // pool is contended by sibling tests that also write sessions.
    // 30 s gives the drain enough headroom on a heavily loaded host
    // while still failing quickly when there is a real lag bug — the
    // poll runs every 250 ms, so a real regression surfaces within ~1 s.
    let rest_terminal_status =
        wait_for_rest_terminal_status(&client, &session_id, Duration::from_secs(30)).await?;
    tracing::info!(
        "[{}] Terminal status evidence: SSE={:?}, REST={:?}",
        config.name,
        collected.sse_terminal_status,
        rest_terminal_status,
    );

    // Copilot selects either `apply_patch` or `create`/`edit` per live process.
    // The static profile used before launch is only a fallback; once the real
    // request exists, derive the exact ordered contract through the same
    // request-aware mapper that generated the proxy responses.
    if config.software == AgentSoftware::Copilot {
        let declared_tools = consistent_declared_tools_from_request_log(&request_log)?;
        expected_tool_evidence = scenario_expected_tool_evidence_for_declared(
            &scenario_path,
            config.software,
            &expectation_workspace,
            &declared_tools,
        )?;
        expected_native_tool_names = expected_tool_evidence
            .iter()
            .map(|tool| tool.native_tool_name.clone())
            .collect();
        tracing::info!(
            "[{}] Live Copilot request declares {:?}; exact scenario projection is {:?}",
            config.name,
            declared_tools,
            expected_tool_evidence,
        );
    }

    let mut type_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for ev in &events {
        *type_counts.entry(event_type(ev)).or_default() += 1;
    }
    tracing::info!(
        "[{}] Collected {} SSE events: {:?}",
        config.name,
        events.len(),
        type_counts
    );

    assert!(
        !events.is_empty(),
        "[{}] Expected at least 1 SSE event from real agent, got 0",
        config.name,
    );

    // Give the server time to flush AHR writes.
    tokio::time::sleep(Duration::from_millis(1000)).await;

    // --- Phase 5: Reconstruct AHR events ---

    let events_ahr = ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, &session_id);

    if !events_ahr.exists() {
        anyhow::bail!(
            "[{}] AHR file not found at {}; cannot verify agreement",
            config.name,
            events_ahr.display()
        );
    }

    let mut ahr_events = read_ahr_events(&events_ahr, config.name)?;

    tracing::info!(
        "[{}] Reconstructed {} AHR events",
        config.name,
        ahr_events.len()
    );

    let mut ahr_tool_names = extract_ahr_tool_use_names(&ahr_events);
    if config.software == AgentSoftware::Opencode
        && !expected_native_tool_names.is_empty()
        && !tool_evidence_satisfied(
            config.name,
            config.scenario,
            &expected_native_tool_names,
            &ahr_tool_names,
        )
    {
        ahr_events = wait_for_ahr_tool_evidence(
            &events_ahr,
            config.name,
            config.scenario,
            &expected_native_tool_names,
            Duration::from_secs(10),
        )
        .await?;
        ahr_tool_names = extract_ahr_tool_use_names(&ahr_events);
    }
    tracing::info!("[{}] AHR tool-use names: {:?}", config.name, ahr_tool_names);

    // --- Phase 6 (ScenarioExpectation basis): agents without a recoverable
    // native session-event file (gemini, and later qwen / copilot) are checked
    // against the comprehensive scenario's declared expectations. The scenario
    // is the contract: the real agent's AHR stream must reproduce every declared
    // tool call (as an ordered subsequence cover) and every declared user
    // message. This is a REAL assertion — a gemini run that reproduced only a
    // subset of the scenario's tools, or none, fails here. ---
    if config.agreement_basis == AgreementBasis::ScenarioExpectation {
        assert!(
            !expected_native_tool_names.is_empty(),
            "[{}] ScenarioExpectation basis requires the scenario {} to declare at least one \
             agentToolUse event, but it declared none. An empty tool contract would make the \
             agreement trivially true.",
            config.name,
            config.scenario,
        );

        // Give the recorder a best-effort window to drain the agent's tool
        // activity into AHR. Unlike the native-file basis this must NOT hard-fail
        // on timeout: the empty-AHR case below is an explicitly-recorded
        // architectural gap, not a per-run flake.
        if !tool_evidence_satisfied(
            config.name,
            config.scenario,
            &expected_native_tool_names,
            &ahr_tool_names,
        ) {
            if let Ok(updated) = wait_for_ahr_tool_evidence(
                &events_ahr,
                config.name,
                config.scenario,
                &expected_native_tool_names,
                Duration::from_secs(15),
            )
            .await
            {
                ahr_events = updated;
                ahr_tool_names = extract_ahr_tool_use_names(&ahr_events);
            }
        }

        // M4 BLOCKER (architectural gap — NOT a defect in this test and NOT a
        // fault of the agent). Agents on the ScenarioExpectation basis
        // (gemini, and later qwen / copilot) have NO source that feeds their tool
        // activity into the AHR stream: AHR `ToolUse` / `UserInput` agent records
        // are produced ONLY by (a) the ACP bridge (`CoreEvent::ToolUse`) or
        // (b) a native session-file watcher (`register_session_event` ->
        // `EventFusionBuffer` -> `RecAgentEvent`). Gemini is non-ACP
        // (`supports_acp()==false`) and has no recoverable native session-event
        // file to watch (its `~/.gemini/tmp/**/logs.json` records only USER
        // messages — `MessageSenderType` defines only `USER` — and it otherwise
        // only tars its whole state dir). Empirically (Gemini CLI 0.40.1/0.50.0,
        // aarch64-darwin) the real binary ran to terminal `Completed` and
        // executed the scenario's declared tools against the mock proxy (visible
        // in the proxy request log), yet the AHR captured only lifecycle events
        // (`Status`/`Workspace`) — zero tool-use, zero user-input.
        //
        // A genuine AHR-vs-scenario agreement is therefore impossible until
        // gemini's tool activity is routed into the AHR (a new production source:
        // a Gemini session watcher over a parseable native file gemini does not
        // currently emit, OR a proxy-LLM-traffic -> AHR tool-event bridge). That
        // is out of scope for the "mirror goose wiring" plumbing and must be
        // decided at the milestone level. Per the M8 gap discipline we record the
        // gap EXPLICITLY (never silently dropped) rather than fake a passing
        // agreement. When a tool-event source lands, the AHR will carry tool
        // events and the REAL assertion below fires automatically.
        if ahr_tool_names.is_empty() {
            anyhow::ensure!(
                config.software != AgentSoftware::Copilot,
                "[{}] Copilot produced zero AHR tool events for exact live-catalog contract {:?}; \
                 the OpenAI-chat proxy bridge must record every served tool call",
                config.name,
                expected_native_tool_names,
            );
            let test_name = ci_skip_tracker::current_test_name();
            let reason = format!(
                "[blocked] {name}: ScenarioExpectation AHR agreement not asserted — the real agent \
                 ran to terminal completion and executed the scenario's declared tools {tools:?} \
                 against the mock proxy, but its tool activity is NOT observed in the AHR (non-ACP, \
                 no native session watcher; AHR carried only lifecycle events). Blocked pending an \
                 AHR tool-event source for ScenarioExpectation-basis agents. See \
                 Agent-Test-Matrix-Completion.milestones.org M4 Status log.",
                name = config.name,
                tools = expected_native_tool_names,
            );
            tracing::warn!(test = %test_name, reason = %reason, "M4 ScenarioExpectation blocker");
            ci_skip_tracker::record_skipped_test(&test_name, &reason);
            return Ok::<(), anyhow::Error>(());
        }

        // The AHR DID surface the agent's tool activity (a tool-event source has
        // landed): enforce the REAL, non-trivial agreement. Every declared tool
        // call must appear in the AHR stream, in order.
        assert_expected_tool_evidence(
            config.name,
            config.scenario,
            "AHR",
            &expected_native_tool_names,
            &ahr_tool_names,
        );

        // Every declared user message must appear in the AHR stream.
        let scenario_user_msgs = normalize_user_messages_for_ahr_agreement(
            config.software,
            scenario_declared_user_messages(&scenario_path)?,
        );
        assert!(
            !scenario_user_msgs.is_empty(),
            "[{}] Scenario {} declares zero user messages; cannot verify AHR agreement",
            config.name,
            config.scenario,
        );
        let ahr_user_msgs = normalize_user_messages_for_ahr_agreement(
            config.software,
            extract_ahr_user_message_evidence(&ahr_events),
        );
        assert_eq!(
            scenario_user_msgs, ahr_user_msgs,
            "[{}] Scenario-declared user messages do not exactly match AHR user messages.\n\
             Scenario user messages: {:?}\n\
             AHR user messages:      {:?}",
            config.name, scenario_user_msgs, ahr_user_msgs,
        );

        tracing::info!(
            "[{}] Verified ScenarioExpectation agreement: expected tools={:?}, AHR tools={:?}, \
             user messages={:?}",
            config.name,
            expected_native_tool_names,
            ahr_tool_names,
            ahr_user_msgs,
        );

        return Ok::<(), anyhow::Error>(());
    }

    // --- Phase 6: Find and parse native session file ---

    let native_home_dir =
        agent_session_home(&fake_ah_home, config.software).unwrap_or_else(|| fake_home.clone());

    let (session_file_events, native_file_found) = match config.software {
        AgentSoftware::Claude => {
            // Claude Code: $AH_HOME/agents/claude/.claude/projects/<encoded-path>/*.jsonl
            let claude_projects = native_home_dir.join(".claude/projects");
            let session_files = find_files_with_extensions(&claude_projects, &["jsonl"]);
            tracing::info!(
                "[{}] Found {} Claude session file(s) under {}",
                config.name,
                session_files.len(),
                claude_projects.display()
            );
            if !session_files.is_empty() {
                tracing::info!(
                    "[{}] Parsing {} Claude session file(s): {:?}",
                    config.name,
                    session_files.len(),
                    session_files
                );
                let parsed = parse_claude_session_files(&session_files)?;
                (parsed, true)
            } else {
                tracing::warn!(
                    "[{}] No Claude session files found under {}",
                    config.name,
                    claude_projects.display()
                );
                (Vec::new(), false)
            }
        }
        AgentSoftware::Codex => {
            // Codex: $AH_HOME/agents/codex/.codex/sessions/**/rollout-*.jsonl
            let codex_sessions = native_home_dir.join(".codex/sessions");
            let session_files = find_codex_session_files(&codex_sessions);
            tracing::info!(
                "[{}] Found {} Codex session file(s) under {}",
                config.name,
                session_files.len(),
                codex_sessions.display()
            );
            if !session_files.is_empty() {
                tracing::info!(
                    "[{}] Parsing {} Codex session file(s), including parent and sub-agent rollouts",
                    config.name,
                    session_files.len()
                );
                let parsed = parse_codex_session_files(&session_files)?;
                (parsed, true)
            } else {
                tracing::warn!(
                    "[{}] No Codex session files found under {}",
                    config.name,
                    codex_sessions.display()
                );
                (Vec::new(), false)
            }
        }
        AgentSoftware::Opencode => {
            match parse_latest_opencode_session_events(&native_home_dir, config.name)? {
                Some(parsed)
                    if !expected_native_tool_names.is_empty()
                        && !tool_evidence_satisfied(
                            config.name,
                            config.scenario,
                            &expected_native_tool_names,
                            &extract_session_file_tool_names(&parsed),
                        ) =>
                {
                    let parsed = wait_for_opencode_native_tool_evidence(
                        &native_home_dir,
                        config.name,
                        config.scenario,
                        &expected_native_tool_names,
                        Duration::from_secs(10),
                    )
                    .await?;
                    (parsed, true)
                }
                Some(parsed) => (parsed, true),
                None => (Vec::new(), false),
            }
        }
        AgentSoftware::Goose => {
            // Goose (1.2x+) keeps a SQLite session store (the reverse-engineered
            // JSONL format is obsolete for current releases). The agreement
            // harness sets AH_PRESERVE_NATIVE_SESSION_FILES so `goose run`
            // persists the store rather than passing `--no-session`.
            //
            // The store's location is PLATFORM-SPECIFIC because goose resolves
            // its data dir through `etcetera`:
            //   * unix:    <home>/.local/share/goose/sessions/sessions.db (XDG)
            //   * windows: <home>/AppData/Roaming/Block/goose/data/sessions/
            //              sessions.db (the WINDOWS strategy, which ignores
            //              XDG_DATA_HOME entirely)
            // Same layout the resume arm pins via `goose_sessions_db_path` in
            // tests/resume_from_ahr_matrix.rs; `GooseAgent::prepare_launch`
            // redirects APPDATA/LOCALAPPDATA into the isolated home so the store
            // lands there instead of in the invoking user's real profile. Both
            // go through the one shared derivation in `ah_core::agent_paths`,
            // which is also what the recorder's native watch root uses.
            let goose_sessions = ah_core::agent_paths::goose_sessions_dir(&native_home_dir);
            let db_files = find_files_with_suffix(&goose_sessions, "sessions.db");
            tracing::info!(
                "[{}] Found {} Goose sessions.db file(s) under {}",
                config.name,
                db_files.len(),
                goose_sessions.display()
            );
            if !db_files.is_empty() {
                tracing::info!(
                    "[{}] Parsing {} Goose sessions.db file(s): {:?}",
                    config.name,
                    db_files.len(),
                    db_files
                );
                let parsed = parse_goose_session_files(&db_files)?;
                (parsed, true)
            } else {
                tracing::warn!(
                    "[{}] No Goose sessions.db files found under {}",
                    config.name,
                    goose_sessions.display()
                );
                (Vec::new(), false)
            }
        }
        AgentSoftware::Grok => {
            // Grok: $AH_HOME/agents/grok/.grok/sessions/<encoded-cwd>/<session-uuid>/chat_history.jsonl
            let grok_sessions = native_home_dir.join(".grok/sessions");
            let session_files = find_files_with_suffix(&grok_sessions, "chat_history.jsonl");
            tracing::info!(
                "[{}] Found {} Grok chat_history file(s) under {}",
                config.name,
                session_files.len(),
                grok_sessions.display()
            );
            if !session_files.is_empty() {
                tracing::info!(
                    "[{}] Parsing {} Grok chat_history file(s): {:?}",
                    config.name,
                    session_files.len(),
                    session_files
                );
                let parsed = parse_grok_session_files(&session_files)?;
                (parsed, true)
            } else {
                tracing::warn!(
                    "[{}] No Grok chat_history files found under {}",
                    config.name,
                    grok_sessions.display()
                );
                (Vec::new(), false)
            }
        }
        _ => {
            tracing::warn!(
                "[{}] Unsupported agent software for native session file parsing",
                config.name
            );
            (Vec::new(), false)
        }
    };

    // --- Phase 7: Compare ---

    if !native_file_found {
        anyhow::bail!(
            "[{}] Native session file not found; cannot verify agreement. \
             The agent may have failed before writing its session file.",
            config.name
        );
    } else {
        let session_tools = extract_session_file_tool_names(&session_file_events);
        tracing::info!(
            "[{}] Session file tool names: {:?}",
            config.name,
            session_tools
        );

        if !expected_native_tool_names.is_empty() {
            assert!(
                !session_tools.is_empty(),
                "[{}] Scenario {} contains {} agentToolUse event(s), but the native session file produced zero tool events.\n\
                 Parsed session events: {:?}",
                config.name,
                config.scenario,
                expected_native_tool_names.len(),
                session_file_events,
            );
            assert!(
                !ahr_tool_names.is_empty(),
                "[{}] Scenario {} contains {} agentToolUse event(s), but AHR produced zero tool events.\n\
                 AHR events: {:?}",
                config.name,
                config.scenario,
                expected_native_tool_names.len(),
                ahr_events,
            );
            assert_expected_tool_evidence(
                config.name,
                config.scenario,
                "native session",
                &expected_native_tool_names,
                &session_tools,
            );
            assert_expected_tool_evidence(
                config.name,
                config.scenario,
                "AHR",
                &expected_native_tool_names,
                &ahr_tool_names,
            );
            tracing::info!(
                "[{}] Verified expected-vs-observed tool evidence: expected={:?}, native={:?}, AHR={:?}",
                config.name,
                expected_native_tool_names,
                session_tools,
                ahr_tool_names,
            );
        }

        // 7a. Sequential session files must exactly match AHR tool order.
        // Codex's all-events scenario merges independently written parent and
        // child rollouts; their arrival order can differ under snapshot load,
        // so compare exact IDs (including duplicate counts) without inventing
        // a total order across concurrent sessions.
        if is_codex_concurrent_scenario(config.name, config.scenario) {
            let session_identities = extract_session_file_tool_identities(&session_file_events);
            let ahr_identities = extract_ahr_tool_use_identities(&ahr_events);
            assert_eq!(
                tool_identity_multiset(&session_identities),
                tool_identity_multiset(&ahr_identities),
                "[{}] Session file tool identities do not exactly match AHR tool identities.\n\
                 Session file identities: {:?}\n\
                 AHR identities:          {:?}",
                config.name,
                session_identities,
                ahr_identities,
            );
            tracing::info!(
                "[{}] Verified: concurrent session file tool identities exactly match AHR ({})",
                config.name,
                session_identities.len(),
            );
        } else {
            assert_eq!(
                session_tools, ahr_tool_names,
                "[{}] Session file tools do not exactly match AHR tools.\n\
                 Session file tools: {:?}\n\
                 AHR tools:          {:?}",
                config.name, session_tools, ahr_tool_names,
            );
            tracing::info!(
                "[{}] Verified: session file tools exactly match AHR tools ({})",
                config.name,
                session_tools.len(),
            );
        }

        // 7b. Verify user messages from the session file are present in AHR events.
        let session_user_msgs = normalize_user_messages_for_ahr_agreement(
            config.software,
            extract_session_file_user_messages(&session_file_events),
        );
        assert!(
            !session_user_msgs.is_empty(),
            "[{}] Native session file produced zero user messages; cannot verify AHR agreement",
            config.name,
        );

        let ahr_user_msgs = normalize_user_messages_for_ahr_agreement(
            config.software,
            extract_ahr_user_message_evidence(&ahr_events),
        );

        tracing::info!(
            "[{}] Session file user messages: {} | AHR user messages: {}",
            config.name,
            session_user_msgs.len(),
            ahr_user_msgs.len(),
        );

        assert!(
            !ahr_user_msgs.is_empty(),
            "[{}] Native session file has {} user message(s), but AHR has zero UserInput events.\n\
             Session file user messages: {:?}",
            config.name,
            session_user_msgs.len(),
            session_user_msgs,
        );

        assert_eq!(
            session_user_msgs, ahr_user_msgs,
            "[{}] Session file user messages do not exactly match AHR user messages",
            config.name,
        );

        // 7c. Log session file event type breakdown
        let mut sf_type_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for ev in &session_file_events {
            let type_name = match &ev.entry_type {
                SessionEntryType::AgentMessage { .. } => "agent_message",
                SessionEntryType::UserMessage { .. } => "user_message",
                SessionEntryType::ToolUse { .. } => "tool_use",
                SessionEntryType::ToolResult { .. } => "tool_result",
                SessionEntryType::SessionHeader { .. } => "session_header",
                SessionEntryType::Unknown { .. } => "unknown",
            };
            *sf_type_counts.entry(type_name).or_default() += 1;
        }
        tracing::info!(
            "[{}] Session file event breakdown: {:?}",
            config.name,
            sf_type_counts
        );
        if config.software == AgentSoftware::Opencode {
            let unknown_events = session_file_events
                .iter()
                .filter_map(|ev| match &ev.entry_type {
                    SessionEntryType::Unknown { description } => Some(description.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert!(
                unknown_events.is_empty(),
                "[{}] Native OpenCode parser produced unknown event(s); resolve meaningful types \
                 or explicitly account for known metadata before accepting agreement.\n\
                 Unknown descriptions: {:?}",
                config.name,
                unknown_events,
            );
        }

        // 7d. AHR events should be a superset: it must have at least as many
        // tool_use events as the session file.
        assert!(
            ahr_tool_names.len() >= session_tools.len(),
            "[{}] AHR has fewer tool_use events ({}) than session file ({}). \
             AHR should be a superset.\n\
             AHR tools: {:?}\n\
             Session tools: {:?}",
            config.name,
            ahr_tool_names.len(),
            session_tools.len(),
            ahr_tool_names,
            session_tools,
        );
    }

    Ok::<(), anyhow::Error>(())
    })
    .catch_unwind()
    .await;

    let test_succeeded = matches!(&test_outcome, Ok(Ok(())));
    if !test_succeeded {
        if let Some(session_id) = active_session_id.as_deref() {
            match tokio::time::timeout(Duration::from_secs(10), client.cancel_session(session_id))
                .await
            {
                Ok(Ok(())) => tracing::info!(
                    "[{}] Cancelled incomplete agreement session {} before teardown",
                    config.name,
                    session_id,
                ),
                Ok(Err(error)) => tracing::warn!(
                    "[{}] Failed to cancel incomplete agreement session {}: {}",
                    config.name,
                    session_id,
                    error,
                ),
                Err(_) => tracing::warn!(
                    "[{}] Timed out cancelling incomplete agreement session {}",
                    config.name,
                    session_id,
                ),
            }
        }
    }

    let server_cleanup = server.shutdown().await;
    let proxy_cleanup = proxy.kill().await;
    let orchestrator_cleanup = orchestrator.cleanup().await;
    let daemon_cleanup = daemon_scope.cleanup();

    match test_outcome {
        Ok(Ok(())) => {
            server_cleanup.context("shut down agreement REST server")?;
            proxy_cleanup.context("shut down agreement proxy")?;
            orchestrator_cleanup.context("shut down agreement orchestrator")?;
            daemon_cleanup.context("terminate agreement test auto-daemon tree")?;
            for artifact in [&request_log, &proxy_process_log] {
                let metadata = std::fs::metadata(artifact).with_context(|| {
                    format!(
                        "agreement diagnostic was not created: {}",
                        artifact.display()
                    )
                })?;
                anyhow::ensure!(
                    metadata.len() > 0,
                    "agreement diagnostic is empty: {}",
                    artifact.display()
                );
            }
            diagnostic_artifacts.mark_succeeded();
            tracing::info!(
                "[{}] Session file / AHR agreement test completed",
                config.name,
            );
            Ok(())
        }
        Ok(Err(error)) => {
            if let Err(cleanup_error) = server_cleanup {
                tracing::warn!(
                    "[{}] REST cleanup after error failed: {cleanup_error:#}",
                    config.name
                );
            }
            if let Err(cleanup_error) = proxy_cleanup {
                tracing::warn!(
                    "[{}] proxy cleanup after error failed: {cleanup_error:#}",
                    config.name
                );
            }
            if let Err(cleanup_error) = orchestrator_cleanup {
                tracing::warn!(
                    "[{}] orchestrator cleanup after error failed: {cleanup_error:#}",
                    config.name,
                );
            }
            if let Err(cleanup_error) = daemon_cleanup {
                tracing::warn!(
                    "[{}] daemon cleanup after error failed: {cleanup_error:#}",
                    config.name,
                );
            }
            Err(error.context(diagnostic_artifacts.failure_context()))
        }
        Err(panic_payload) => {
            if let Err(cleanup_error) = server_cleanup {
                tracing::warn!(
                    "[{}] REST cleanup after panic failed: {cleanup_error:#}",
                    config.name
                );
            }
            if let Err(cleanup_error) = proxy_cleanup {
                tracing::warn!(
                    "[{}] proxy cleanup after panic failed: {cleanup_error:#}",
                    config.name
                );
            }
            if let Err(cleanup_error) = orchestrator_cleanup {
                tracing::warn!(
                    "[{}] orchestrator cleanup after panic failed: {cleanup_error:#}",
                    config.name,
                );
            }
            if let Err(cleanup_error) = daemon_cleanup {
                tracing::warn!(
                    "[{}] daemon cleanup after panic failed: {cleanup_error:#}",
                    config.name,
                );
            }
            std::panic::resume_unwind(panic_payload)
        }
    }
}

struct AgreementDiagnosticArtifacts {
    paths: [PathBuf; 2],
    succeeded: bool,
}

impl AgreementDiagnosticArtifacts {
    fn new(paths: [PathBuf; 2]) -> Self {
        Self {
            paths,
            succeeded: false,
        }
    }

    fn mark_succeeded(&mut self) {
        self.succeeded = true;
    }

    fn failure_context(&self) -> String {
        self.paths
            .iter()
            .map(|path| {
                let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
                format!("{} ({size} bytes)", path.display())
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl Drop for AgreementDiagnosticArtifacts {
    fn drop(&mut self) {
        if self.succeeded {
            return;
        }
        use std::io::Write as _;

        let mut stderr = std::io::stderr().lock();
        let _ = writeln!(
            stderr,
            "session-file agreement diagnostics: {}",
            self.failure_context()
        );
    }
}

struct TestLogArtifact {
    path: PathBuf,
}

impl Drop for TestLogArtifact {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            use std::io::Write as _;

            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(
                stderr,
                "test log available at {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

fn write_test_log(name: &str, content: &str) -> TestLogArtifact {
    let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-logs")
        .join("session_file_ahr_agreement");
    std::fs::create_dir_all(&log_dir).expect("create test log dir");
    let log_path = log_dir.join(format!("{}-{}.log", name, uuid::Uuid::new_v4()));
    std::fs::write(&log_path, content).expect("write test log");
    TestLogArtifact { path: log_path }
}

#[test]
fn agreement_diagnostics_are_unique_and_version_identified() {
    let mut config = AgreementTestConfig::new_unversioned(
        "claude_code",
        "claude_code_all_events.yaml",
        AgentSoftware::Claude,
        LlmApiStyle::Anthropic,
        AgentType::ClaudeCode,
    );
    config.agent_version = Some("2.1.153".to_string());
    let first = agreement_diagnostic_paths(&config);
    let second = agreement_diagnostic_paths(&config);
    let _log = write_test_log(
        "agreement_diagnostics_are_unique_and_version_identified",
        &format!("first={first:?}\nsecond={second:?}\n"),
    );

    assert_ne!(
        first, second,
        "parallel/versioned cases must never share logs"
    );
    for path in [first.0, first.1, second.0, second.1] {
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
        assert!(
            name.contains("claude_code-2.1.153-"),
            "diagnostic file does not identify its matrix cell: {}",
            path.display()
        );
    }
}

#[test]
fn missing_agreement_scenario_is_an_error() {
    let missing = std::env::temp_dir().join(format!(
        "missing-session-file-agreement-{}.yaml",
        uuid::Uuid::new_v4()
    ));
    let result = require_agreement_scenario(&missing);
    let _log = write_test_log(
        "missing_agreement_scenario_is_an_error",
        &format!("path={}\nresult={result:?}\n", missing.display()),
    );
    let error = result.expect_err("a missing agreement scenario must fail the test");
    assert!(
        error.to_string().contains("scenario is missing"),
        "missing-scenario failure lost its diagnostic: {error:#}"
    );
}

#[test]
fn terminal_session_status_includes_stopped() {
    assert!(is_terminal_session_status(&SessionStatus::Completed));
    assert!(is_terminal_session_status(&SessionStatus::Failed));
    assert!(is_terminal_session_status(&SessionStatus::Cancelled));
    assert!(is_terminal_session_status(&SessionStatus::Stopped));
    assert!(!is_terminal_session_status(&SessionStatus::Running));
}

#[tokio::test]
async fn agreement_server_shutdown_waits_for_aborted_background_tasks() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct CompletionFlag(Arc<AtomicBool>);

    impl Drop for CompletionFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let _log = write_test_log(
        "agreement_server_shutdown_waits_for_aborted_background_tasks",
        "verifying agreement server shutdown waits for background task release\n",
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
fn native_session_home_uses_isolated_ah_home_agent_dir() {
    let temp_dir = tempfile::TempDir::new().expect("create temp dir");
    let fake_home = temp_dir.path().join("home");
    let fake_ah_home = temp_dir.path().join("ah-home");
    std::fs::create_dir_all(&fake_ah_home).expect("create fake AH_HOME");

    let claude_home =
        agent_session_home(&fake_ah_home, AgentSoftware::Claude).expect("Claude is supported");
    let codex_home =
        agent_session_home(&fake_ah_home, AgentSoftware::Codex).expect("Codex is supported");
    let opencode_home =
        agent_session_home(&fake_ah_home, AgentSoftware::Opencode).expect("OpenCode is supported");
    let grok_home =
        agent_session_home(&fake_ah_home, AgentSoftware::Grok).expect("Grok is supported");

    let _log = write_test_log(
        "native_session_home_uses_isolated_ah_home_agent_dir",
        &format!(
            "AH_HOME={}\nClaude native home={}\nCodex native home={}\nOpenCode native home={}\nGrok native home={}",
            fake_ah_home.display(),
            claude_home.display(),
            codex_home.display(),
            opencode_home.display(),
            grok_home.display()
        ),
    );

    assert_eq!(claude_home, fake_ah_home.join("agents").join("claude"));
    assert_eq!(codex_home, fake_ah_home.join("agents").join("codex"));
    assert_eq!(opencode_home, fake_ah_home.join("agents").join("opencode"));
    assert_eq!(grok_home, fake_ah_home.join("agents").join("grok"));
    for native_home in [&claude_home, &codex_home, &opencode_home, &grok_home] {
        assert!(
            !native_home.starts_with(&fake_home),
            "native session discovery must use AH_HOME agent homes, not HOME directly"
        );
    }
}

#[test]
fn codex_session_file_discovery_accepts_current_rollout_names() {
    let temp_dir = tempfile::TempDir::new().expect("create temp dir");
    let session_dir = temp_dir
        .path()
        .join(".codex")
        .join("sessions")
        .join("2026")
        .join("05")
        .join("07");
    std::fs::create_dir_all(&session_dir).expect("create session dir");

    let current = session_dir.join("rollout-2026-05-07T02-15-00-019e0000-0000-7000-8000.jsonl");
    let legacy = session_dir.join("019e0000-0000-7000-8000.rollout.jsonl");
    let ignored = session_dir.join("history.jsonl");
    std::fs::write(&current, "{}\n").expect("write current rollout");
    std::fs::write(&legacy, "{}\n").expect("write legacy rollout");
    std::fs::write(&ignored, "{}\n").expect("write ignored file");

    let files = find_codex_session_files(&temp_dir.path().join(".codex").join("sessions"));

    let _log = write_test_log(
        "codex_session_file_discovery_accepts_current_rollout_names",
        &format!("files={files:?}"),
    );

    assert_eq!(files, vec![legacy, current]);
}

#[test]
fn codex_response_item_session_parsing_extracts_user_and_tool_events() {
    fn append_record(bytes: &mut Vec<u8>, record: &str, terminator: &[u8]) -> u64 {
        let offset = bytes.len() as u64;
        bytes.extend_from_slice(b" \t");
        bytes.extend_from_slice(record.as_bytes());
        bytes.extend_from_slice(b"  ");
        bytes.extend_from_slice(terminator);
        offset
    }

    let temp_dir = tempfile::TempDir::new().expect("create temp dir");
    let session_file = temp_dir
        .path()
        .join("rollout-2026-05-07T02-15-00-019e0000-0000-7000-8000.jsonl");
    let records = [
        serde_json::json!({
            "timestamp": "2026-05-07T02:15:00.000Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "developer",
                "content": [{ "type": "input_text", "text": "Use the configured workspace." }]
            }
        }),
        serde_json::json!({
            "timestamp": "2026-05-07T02:15:00.100Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{
                    "type": "input_text",
                    "text": "<environment_context>\n<cwd>/workspace</cwd>\n</environment_context>"
                }]
            }
        }),
        serde_json::json!({
            "timestamp": "2026-05-07T02:15:00.200Z",
            "type": "world_state",
            "payload": {
                "turn_id": "turn-019e",
                "cwd": "/workspace",
                "approval_policy": "never"
            }
        }),
        serde_json::json!({
            "timestamp": "2026-05-07T02:15:00.300Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "system",
                "content": [{ "type": "input_text", "text": "Synthetic system control" }]
            }
        }),
        serde_json::json!({
            "timestamp": "2026-05-07T02:15:01.000Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": "Create validation helpers" }]
            }
        }),
        serde_json::json!({
            "timestamp": "2026-05-07T02:15:02.000Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{
                    "type": "input_text",
                    "text": "Explain the literal <environment_context> marker in this file."
                }]
            }
        }),
        serde_json::json!({
            "timestamp": "2026-05-07T02:15:03.000Z",
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "name": "exec_command",
                "arguments": "{\"cmd\":\"sed -n '1,120p' src/config.rs\"}",
                "call_id": "call_read_config"
            }
        }),
        serde_json::json!({
            "timestamp": "2026-05-07T02:15:04.000Z",
            "type": "response_item",
            "payload": {
                "type": "function_call_output",
                "call_id": "call_read_config",
                "output": "config contents"
            }
        }),
        serde_json::json!({
            "timestamp": "2026-05-07T02:15:05.000Z",
            "type": "local_shell_call",
            "payload": {
                "call_id": "legacy_shell",
                "status": "failed",
                "action": { "command": "cat missing", "cwd": "/workspace" },
                "output": "missing file"
            }
        }),
    ];
    let records = records.iter().map(serde_json::Value::to_string).collect::<Vec<_>>();
    let mut bytes = b"\r\n".to_vec();
    let mut offsets = Vec::new();
    for (index, record) in records.iter().enumerate() {
        if index == 4 {
            offsets.push(append_record(&mut bytes, r#"{"timestamp":"broken""#, b"\n"));
        }
        let terminator: &[u8] = if index + 1 == records.len() {
            b""
        } else if index % 2 == 0 {
            b"\r\n"
        } else {
            b"\n"
        };
        offsets.push(append_record(&mut bytes, record, terminator));
    }
    std::fs::write(&session_file, &bytes).expect("write mixed Codex rollout bytes");

    let events = parse_codex_session_file(&session_file).expect("parse Codex rollout");
    let tools = extract_session_file_tool_names(&events);
    let tool_identities = extract_session_file_tool_identities(&events);
    let users = extract_session_file_user_messages(&events);

    let _log = write_test_log(
        "codex_response_item_session_parsing_extracts_user_and_tool_events",
        &format!(
            "bytes={}\noffsets={offsets:?}\nevents={events:?}\ntools={tools:?}\n\
             tool_identities={tool_identities:?}\nusers={users:?}",
            bytes.len()
        ),
    );

    assert_eq!(
        users,
        vec![
            "Create validation helpers",
            "Explain the literal <environment_context> marker in this file.",
        ],
        "only complete control envelopes are suppressed; genuine user text remains exact"
    );
    assert_eq!(tools, vec!["exec_command", "Bash"]);
    assert_eq!(
        tool_identities,
        vec![
            ("bash".to_string(), "call_read_config".to_string()),
            ("bash".to_string(), "legacy_shell".to_string()),
        ],
        "production projection must preserve the exact canonical tool identity"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.entry_type, SessionEntryType::ToolResult { .. }))
            .count(),
        2,
        "both current function output and legacy terminal shell output must survive"
    );
    assert!(
        events
            .iter()
            .all(|event| !matches!(event.entry_type, SessionEntryType::Unknown { .. })),
        "known Codex control/state records must not leak as unknown semantic events"
    );
    assert!(
        events.iter().all(|event| {
            event
                .raw_json
                .as_deref()
                .is_some_and(|raw| !raw.contains('\r') && raw == raw.trim())
        }),
        "historical projection must use live JSONL raw_json normalization"
    );
    assert_eq!(
        events
            .iter()
            .filter_map(|event| match &event.entry_type {
                SessionEntryType::ToolUse {
                    tool_id: Some(tool_id),
                    ..
                } => Some((tool_id.as_str(), event.file_offset)),
                _ => None,
            })
            .collect::<Vec<_>>(),
        vec![
            ("call_read_config", offsets[7]),
            ("legacy_shell", offsets[9]),
        ],
        "current and unterminated legacy records must retain physical byte offsets"
    );
}

#[test]
fn codex_session_parsing_merges_parent_and_sub_agent_rollouts() {
    let temp_dir = tempfile::TempDir::new().expect("create temp dir");
    let parent = temp_dir.path().join("rollout-2026-parent.jsonl");
    let sub_agent = temp_dir.path().join("rollout-2026-sub-agent.jsonl");
    std::fs::write(
        &parent,
        [
            serde_json::json!({
                "timestamp": "2026-05-07T02:15:00.000Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "parent prompt" }]
                }
            }),
            serde_json::json!({
                "timestamp": "2026-05-07T02:15:01.000Z",
                "type": "response_item",
                "payload": {
                    "type": "function_call",
                    "name": "exec_command",
                    "arguments": "{\"cmd\":\"cat Cargo.toml\"}",
                    "call_id": "parent-read"
                }
            }),
        ]
        .iter()
        .map(serde_json::Value::to_string)
        .collect::<Vec<_>>()
        .join("\n"),
    )
    .expect("write parent rollout");
    std::fs::write(
        &sub_agent,
        [
            serde_json::json!({
                "timestamp": "2026-05-07T02:15:00.500Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "parent prompt" }]
                }
            }),
            serde_json::json!({
                "timestamp": "2026-05-07T02:15:02.000Z",
                "type": "response_item",
                "payload": {
                    "type": "function_call",
                    "name": "exec_command",
                    "arguments": "{\"cmd\":\"cat Cargo.toml\"}",
                    "call_id": "parent-read"
                }
            }),
            serde_json::json!({
                "timestamp": "2026-05-07T02:15:03.000Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "sub-agent prompt" }]
                }
            }),
            serde_json::json!({
                "timestamp": "2026-05-07T02:15:04.000Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "<turn_aborted>\ninternal marker\n</turn_aborted>" }]
                }
            }),
        ]
        .iter()
        .map(serde_json::Value::to_string)
        .collect::<Vec<_>>()
        .join("\n"),
    )
    .expect("write sub-agent rollout");

    let events =
        parse_codex_session_files(&[sub_agent, parent]).expect("parse merged Codex rollouts");
    let tools = extract_session_file_tool_names(&events);
    let users = extract_session_file_user_messages(&events);

    let _log = write_test_log(
        "codex_session_parsing_merges_parent_and_sub_agent_rollouts",
        &format!("events={events:?}\ntools={tools:?}\nusers={users:?}"),
    );

    assert_eq!(tools, vec!["exec_command"]);
    assert_eq!(users, vec!["parent prompt", "sub-agent prompt"]);
}

#[test]
fn codex_all_events_sub_agent_tools_use_sub_agent_cursor_and_parent_waits() {
    fn tool_by_id<'a>(
        scenario: &'a Scenario,
        tool_call_id: &str,
    ) -> (usize, &'a ah_scenario_format::ToolUseData) {
        scenario
            .timeline
            .iter()
            .enumerate()
            .find_map(|(index, tagged)| {
                let TimelineEvent::AgentToolUse { agent_tool_use, .. } = &tagged.event else {
                    return None;
                };
                (agent_tool_use.tool_call_id.as_deref() == Some(tool_call_id))
                    .then_some((index, agent_tool_use))
            })
            .unwrap_or_else(|| panic!("{tool_call_id} tool use should exist"))
    }

    let scenario_path = scenarios_dir().join("codex_all_events.yaml");
    let scenario_source =
        std::fs::read_to_string(&scenario_path).expect("read Codex all-events scenario");
    let scenario = Scenario::from_file(&scenario_path).expect("parse Codex all-events scenario");

    let codex_sub_agent_prompt_marker = scenario
        .server
        .as_ref()
        .and_then(|server| server.roles.as_ref())
        .and_then(|roles| roles.get("sub_agent"))
        .and_then(|role| role.prompt_contains.as_ref())
        .and_then(ah_scenario_format::PromptMatch::sole_literal);
    let codex_cleanup_agent_prompt_marker = scenario
        .server
        .as_ref()
        .and_then(|server| server.roles.as_ref())
        .and_then(|roles| roles.get("cleanup_agent"))
        .and_then(|role| role.prompt_contains.as_ref())
        .and_then(ah_scenario_format::PromptMatch::sole_literal);
    let codex_cleanup_agent_hold_until_interrupt = scenario
        .server
        .as_ref()
        .and_then(|server| server.roles.as_ref())
        .and_then(|roles| roles.get("cleanup_agent"))
        .and_then(|role| role.hold_until_interrupt);
    let codex_sub_agent_terminal_barrier = scenario
        .server
        .as_ref()
        .and_then(|server| server.roles.as_ref())
        .and_then(|roles| roles.get("sub_agent"))
        .and_then(|role| role.parent_waits_for_terminal_after_tool.as_deref());
    let codex_cleanup_agent_terminal_barrier = scenario
        .server
        .as_ref()
        .and_then(|server| server.roles.as_ref())
        .and_then(|roles| roles.get("cleanup_agent"))
        .and_then(|role| role.parent_waits_for_terminal_after_tool.as_deref());
    let codex_sub_agent_parent_role = scenario
        .server
        .as_ref()
        .and_then(|server| server.roles.as_ref())
        .and_then(|roles| roles.get("sub_agent"))
        .and_then(|role| role.parent_role.as_deref());
    let codex_cleanup_agent_parent_role = scenario
        .server
        .as_ref()
        .and_then(|server| server.roles.as_ref())
        .and_then(|roles| roles.get("cleanup_agent"))
        .and_then(|role| role.parent_role.as_deref());
    let all_tool_steps = scenario
        .timeline
        .iter()
        .enumerate()
        .filter_map(|(index, tagged)| {
            let TimelineEvent::AgentToolUse { agent_tool_use, .. } = &tagged.event else {
                return None;
            };
            let tool_call_id = agent_tool_use.tool_call_id.as_deref()?;
            Some((
                index,
                tagged.role.as_deref(),
                agent_tool_use.tool_name.as_str(),
                tool_call_id,
            ))
        })
        .collect::<Vec<_>>();
    let exact_tool_membership = all_tool_steps
        .iter()
        .map(|(_, role, tool_name, tool_call_id)| (*tool_call_id, (*role, *tool_name)))
        .collect::<BTreeMap<_, _>>();
    let expected_tool_membership = BTreeMap::from([
        ("codex-read-config", (Some("main_agent"), "readFile")),
        ("codex-read-lib", (Some("main_agent"), "readFile")),
        ("codex-write-validate", (Some("main_agent"), "writeFile")),
        ("codex-write-lib", (Some("main_agent"), "writeFile")),
        ("codex-run-clippy", (Some("main_agent"), "runCmd")),
        ("codex-check-format", (Some("main_agent"), "runCmd")),
        ("codex-task-tests", (Some("main_agent"), "task")),
        ("codex-wait-tests", (Some("main_agent"), "wait_agent")),
        ("codex-sub-read-validate", (Some("sub_agent"), "readFile")),
        ("codex-sub-write-tests", (Some("sub_agent"), "writeFile")),
        ("codex-sub-run-tests", (Some("sub_agent"), "runCmd")),
        (
            "codex-sub-notify-parent",
            (Some("sub_agent"), "send_message"),
        ),
        ("codex-task-cleanup", (Some("main_agent"), "task")),
        ("codex-cleanup-arm", (Some("cleanup_agent"), "runCmd")),
        (
            "codex-interrupt-tests",
            (Some("main_agent"), "interrupt_agent"),
        ),
    ]);
    let main_tool_ids = all_tool_steps
        .iter()
        .filter(|(_, role, _, _)| *role == Some("main_agent"))
        .map(|(_, _, _, tool_call_id)| *tool_call_id)
        .collect::<Vec<_>>();
    let cleanup_agent_tool_ids = all_tool_steps
        .iter()
        .filter(|(_, role, _, _)| *role == Some("cleanup_agent"))
        .map(|(_, _, _, tool_call_id)| *tool_call_id)
        .collect::<Vec<_>>();
    let sub_agent_tool_ids = all_tool_steps
        .iter()
        .filter(|(_, role, _, _)| *role == Some("sub_agent"))
        .map(|(_, _, _, tool_call_id)| *tool_call_id)
        .collect::<Vec<_>>();
    let scripted_tool_steps = all_tool_steps
        .iter()
        .filter(|(_, _, _, tool_call_id)| {
            matches!(
                *tool_call_id,
                "codex-task-tests"
                    | "codex-sub-read-validate"
                    | "codex-sub-write-tests"
                    | "codex-sub-run-tests"
                    | "codex-sub-notify-parent"
                    | "codex-wait-tests"
                    | "codex-task-cleanup"
                    | "codex-cleanup-arm"
                    | "codex-interrupt-tests"
            )
        })
        .map(|(index, role, _, tool_call_id)| (*index, *role, *tool_call_id))
        .collect::<Vec<_>>();

    let (verification_index, verification_tool) = tool_by_id(&scenario, "codex-run-clippy");
    let (spawn_index, spawn_tool) = tool_by_id(&scenario, "codex-task-tests");
    let (wait_index, wait_tool) = tool_by_id(&scenario, "codex-wait-tests");
    let (sub_run_index, sub_run_tool) = tool_by_id(&scenario, "codex-sub-run-tests");
    let (sub_notify_index, sub_notify_tool) = tool_by_id(&scenario, "codex-sub-notify-parent");
    let (cleanup_spawn_index, cleanup_spawn_tool) = tool_by_id(&scenario, "codex-task-cleanup");
    let (cleanup_arm_index, cleanup_arm_tool) = tool_by_id(&scenario, "codex-cleanup-arm");
    let (interrupt_index, interrupt_tool) = tool_by_id(&scenario, "codex-interrupt-tests");
    let cleanup_terminal_index = scenario
        .timeline
        .iter()
        .enumerate()
        .find_map(|(index, tagged)| {
            (tagged.role.as_deref() == Some("cleanup_agent")
                && matches!(&tagged.event, TimelineEvent::LlmResponse { .. }))
            .then_some(index)
        })
        .expect("cleanup agent terminal response should exist");
    let cleanup_complete_index = scenario
        .timeline
        .iter()
        .enumerate()
        .find_map(|(index, tagged)| {
            (tagged.role.as_deref() == Some("cleanup_agent")
                && matches!(&tagged.event, TimelineEvent::Complete { complete: true }))
            .then_some(index)
        })
        .expect("cleanup agent completion should exist");
    let sub_complete_index = scenario
        .timeline
        .iter()
        .enumerate()
        .find_map(|(index, tagged)| {
            (tagged.role.as_deref() == Some("sub_agent")
                && matches!(&tagged.event, TimelineEvent::Complete { complete: true }))
            .then_some(index)
        })
        .expect("validation sub-agent completion should exist");
    let verification_command = verification_tool
        .args
        .get("cmd")
        .and_then(|value| value.as_str())
        .expect("verification step requires a shell command");
    let sub_run_command = sub_run_tool
        .args
        .get("cmd")
        .and_then(|value| value.as_str())
        .expect("sub-agent test step requires a shell command");
    let cleanup_arm_command = cleanup_arm_tool
        .args
        .get("cmd")
        .and_then(|value| value.as_str())
        .expect("cleanup arm requires a shell command");

    let _log = write_test_log(
        "codex_all_events_sub_agent_tools_use_sub_agent_cursor_and_parent_waits",
        &format!(
            "codex_sub_agent_prompt_marker={codex_sub_agent_prompt_marker:?}\n\
             codex_cleanup_agent_prompt_marker={codex_cleanup_agent_prompt_marker:?}\n\
             codex_cleanup_agent_hold_until_interrupt={codex_cleanup_agent_hold_until_interrupt:?}\n\
             codex_sub_agent_terminal_barrier={codex_sub_agent_terminal_barrier:?}\n\
             codex_cleanup_agent_terminal_barrier={codex_cleanup_agent_terminal_barrier:?}\n\
             codex_sub_agent_parent_role={codex_sub_agent_parent_role:?}\n\
             codex_cleanup_agent_parent_role={codex_cleanup_agent_parent_role:?}\n\
             all_tool_steps={all_tool_steps:?}\n\
             exact_tool_membership={exact_tool_membership:?}\n\
             main_tool_ids={main_tool_ids:?}\n\
             sub_agent_tool_ids={sub_agent_tool_ids:?}\n\
             cleanup_agent_tool_ids={cleanup_agent_tool_ids:?}\n\
             scripted_tool_steps={scripted_tool_steps:?}\n\
             spawn_tool={spawn_tool:?}\n\
             cleanup_spawn_tool={cleanup_spawn_tool:?}\n\
             cleanup_arm_tool={cleanup_arm_tool:?}\n\
             wait_tool={wait_tool:?}\n\
             sub_run_tool={sub_run_tool:?}\n\
             sub_notify_tool={sub_notify_tool:?}\n\
             interrupt_tool={interrupt_tool:?}\n\
             verification_command={verification_command:?}\n\
             sub_run_command={sub_run_command:?}\n\
             cleanup_arm_command={cleanup_arm_command:?}\n\
             scenario_source:\n{scenario_source}"
        ),
    );

    assert_eq!(
        codex_sub_agent_prompt_marker,
        Some("You are a sub-agent. Create unit tests"),
        "Codex task sub-agent prompts must route to the sub-agent scenario cursor"
    );
    assert_eq!(
        codex_cleanup_agent_prompt_marker,
        Some("You are a disposable sub-agent. Wait for cancellation."),
        "Codex cancellation probes must route by the delegated disposable-child prompt"
    );
    assert_eq!(
        codex_cleanup_agent_hold_until_interrupt,
        Some(true),
        "the disposable child must remain held until the parent serves interrupt_agent"
    );
    assert_eq!(
        codex_sub_agent_terminal_barrier, None,
        "the validation worker must stay independent of parent-response barriers"
    );
    assert_eq!(
        codex_cleanup_agent_terminal_barrier,
        Some("codex-task-cleanup"),
        "the cleanup terminal barrier must correlate the disposable-child spawn result by stable ID"
    );
    assert_eq!(
        codex_sub_agent_parent_role, None,
        "a worker without a parent terminal barrier must not declare a parent role"
    );
    assert_eq!(
        codex_cleanup_agent_parent_role,
        Some("main_agent"),
        "the cleanup barrier must be owned by the main-agent role"
    );
    assert_eq!(
        all_tool_steps.len(),
        15,
        "Codex all-events must retain exactly 15 tool events"
    );
    assert_eq!(
        exact_tool_membership.len(),
        all_tool_steps.len(),
        "every Codex tool event must have a unique stable id"
    );
    assert_eq!(
        exact_tool_membership, expected_tool_membership,
        "Codex all-events role/tool/id membership must remain exact"
    );
    assert_eq!(
        main_tool_ids,
        vec![
            "codex-read-config",
            "codex-read-lib",
            "codex-write-validate",
            "codex-write-lib",
            "codex-run-clippy",
            "codex-check-format",
            "codex-task-tests",
            "codex-wait-tests",
            "codex-task-cleanup",
            "codex-interrupt-tests",
        ],
        "parent tools must preserve spawn -> wait ordering"
    );
    assert_eq!(
        sub_agent_tool_ids,
        vec![
            "codex-sub-read-validate",
            "codex-sub-write-tests",
            "codex-sub-run-tests",
            "codex-sub-notify-parent",
        ],
        "worker tools must remain on the sub-agent cursor in read -> write -> test -> notify order"
    );
    assert_eq!(
        cleanup_agent_tool_ids,
        vec!["codex-cleanup-arm"],
        "the disposable child must run exactly one successful arm tool before its held terminal response"
    );
    assert_eq!(
        scripted_tool_steps
            .iter()
            .map(|(_, role, tool_call_id)| (*role, *tool_call_id))
            .collect::<Vec<_>>(),
        vec![
            (Some("main_agent"), "codex-task-tests"),
            (Some("main_agent"), "codex-wait-tests"),
            (Some("sub_agent"), "codex-sub-read-validate"),
            (Some("sub_agent"), "codex-sub-write-tests"),
            (Some("sub_agent"), "codex-sub-run-tests"),
            (Some("sub_agent"), "codex-sub-notify-parent"),
            (Some("main_agent"), "codex-task-cleanup"),
            (Some("cleanup_agent"), "codex-cleanup-arm"),
            (Some("main_agent"), "codex-interrupt-tests"),
        ],
        "Parent Codex must synchronize with the worker, then interrupt only disposable live work"
    );
    assert_eq!(spawn_tool.tool_name, "task");
    assert_eq!(
        spawn_tool.args.get("task_name").and_then(|value| value.as_str()),
        Some("validation_tests"),
        "spawn_agent requires a stable task_name"
    );
    assert_eq!(
        spawn_tool.args.get("fork_turns").and_then(|value| value.as_str()),
        Some("all"),
        "spawn_agent fork history must use the current string-valued argument"
    );
    assert!(
        !spawn_tool.args.contains_key("fork_context"),
        "the removed boolean fork_context argument must not be scripted"
    );
    assert_eq!(cleanup_spawn_tool.tool_name, "task");
    assert_eq!(
        cleanup_spawn_tool.args.get("task_name").and_then(|value| value.as_str()),
        Some("cleanup_probe"),
        "the cancellation probe requires a stable task name"
    );
    assert_eq!(
        cleanup_spawn_tool.args.get("fork_turns").and_then(|value| value.as_str()),
        Some("none"),
        "the disposable cancellation probe must not inherit worker context"
    );
    assert!(
        verification_index < spawn_index
            && spawn_index < wait_index
            && wait_index < sub_run_index
            && sub_run_index < sub_notify_index
            && sub_notify_index < sub_complete_index,
        "the fixture must make the parent wait before the worker sends its post-test wake-up message"
    );
    assert!(
        verification_command.contains("Checking data-pipeline v0.2.0")
            && !verification_command.contains("codex-parent-ready")
            && !verification_command.contains("sleep"),
        "the pre-spawn verification must not participate in worker synchronization"
    );
    assert_eq!(wait_tool.tool_name, "wait_agent");
    assert_eq!(
        wait_tool.args.len(),
        1,
        "Codex V2 wait_agent is mailbox-wide and accepts only a timeout"
    );
    assert!(!wait_tool.args.contains_key("targets"));
    assert_eq!(
        wait_tool.args.get("timeout_ms").and_then(|value| value.as_i64()),
        Some(30000),
        "wait_agent should allow the child session enough time to report"
    );
    assert!(
        wait_tool
            .result
            .as_ref()
            .and_then(|value| value.as_str())
            .is_some_and(|result| {
                result.contains("Wait completed") && result.contains("\"timed_out\":false")
            }),
        "wait_agent must use the current Codex V2 mailbox completion shape"
    );
    assert!(
        sub_run_command.contains("cat <<'EOF'")
            && sub_run_command.contains("test result: ok. 3 passed; 0 failed; 0 ignored")
            && !sub_run_command.contains("marker=")
            && !sub_run_command.contains("sleep")
            && !sub_run_command.contains("while")
            && !sub_run_command.contains("timeout"),
        "the worker test command must provide evidence without timing or filesystem polling"
    );
    assert_eq!(sub_notify_tool.tool_name, "send_message");
    assert_eq!(
        sub_notify_tool.args.get("target").and_then(|value| value.as_str()),
        Some("/root"),
        "the validation worker must notify the parent mailbox"
    );
    assert!(
        sub_notify_tool
            .args
            .get("message")
            .and_then(|value| value.as_str())
            .is_some_and(|message| {
                message.contains("Validation tests complete")
                    && message.contains("3 passed; 0 failed; 0 ignored")
            }),
        "the wake-up message must carry the worker's successful test evidence"
    );
    assert_eq!(sub_notify_tool.status.as_deref(), Some("ok"));
    assert!(
        !scenario_source.contains("terminalResponseDelayMs")
            && !scenario_source.contains("terminal_response_delay_ms")
            && !scenario_source.contains("holdTerminalUntilWaitAgent")
            && !scenario_source.contains("parentWaitsForTerminalAfterTool: codex-task-tests")
            && !scenario_source.contains("codex-parent-ready-after-spawn")
            && scenario_source.contains("parentWaitsForTerminalAfterTool: codex-task-cleanup")
            && scenario_source.matches("parentWaitsForTerminalAfterTool:").count() == 1
            && scenario_source.matches("parentRole: main_agent").count() == 1,
        "only the interrupt-held cleanup child may use a parent terminal barrier"
    );
    assert!(
        !scenario_source.contains(".codex-validation-tests-complete")
            && !scenario_source.contains("codex-await-tests-complete"),
        "the obsolete worker-completion marker and parent waiter must be removed"
    );
    assert!(
        cleanup_spawn_index < cleanup_arm_index
            && cleanup_arm_index < cleanup_terminal_index
            && cleanup_terminal_index < cleanup_complete_index
            && cleanup_complete_index < interrupt_index,
        "the cleanup child must arm, return its ToolResult, and reach the held terminal response before the parent interrupt turn"
    );
    assert_eq!(cleanup_arm_tool.tool_name, "runCmd");
    assert_eq!(cleanup_arm_tool.status.as_deref(), Some("ok"));
    assert!(
        cleanup_arm_tool
            .result
            .as_ref()
            .and_then(|value| value.as_str())
            .is_some_and(|result| {
                result.contains("cleanup child armed")
                    && result.contains("awaiting parent interrupt")
            }),
        "the cleanup arm must return useful successful output before the child terminal turn"
    );
    let cleanup_arm_execution = cleanup_arm_tool
        .tool_execution
        .as_ref()
        .expect("cleanup arm requires explicit successful execution timing");
    assert_eq!(cleanup_arm_execution.events.len(), 1);
    assert_eq!(cleanup_arm_execution.events[0].kind, "completion");
    assert_eq!(cleanup_arm_execution.events[0].exit_code, Some(0));
    assert!(
        cleanup_arm_execution.events[0].time_ms.is_some_and(|time_ms| time_ms <= 1000),
        "cleanup arm must complete quickly without relying on cancellation timing"
    );
    assert!(
        cleanup_arm_command.contains("cleanup child armed; awaiting parent interrupt")
            && !cleanup_arm_command.contains("sleep")
            && !cleanup_arm_command.contains("while")
            && !cleanup_arm_command.contains("timeout")
            && !cleanup_arm_command.contains("interrupt_agent")
            && !cleanup_arm_command.contains(".codex-"),
        "cleanup arm must use the released clients' supported shell tool without timing or recursive orchestration"
    );
    assert!(
        !scenario_source.contains("codex-pre-handoff-checkpoint"),
        "the cleanup arm replaces only the obsolete pre-handoff checkpoint"
    );
    assert_eq!(interrupt_tool.tool_name, "interrupt_agent");
    assert_eq!(
        interrupt_tool.args.get("target"),
        Some(&serde_yaml::Value::String(
            "${spawn_agent_id:codex-task-cleanup}".to_string()
        )),
        "interrupt_agent must target the disposable live child"
    );
}

#[test]
fn claude_all_events_sub_agent_tools_are_sequential_turns() {
    let scenario_path = scenarios_dir().join("claude_code_all_events.yaml");
    let scenario = Scenario::from_file(&scenario_path).expect("parse Claude all-events scenario");

    let sub_agent_tool_steps = scenario
        .timeline
        .iter()
        .enumerate()
        .filter_map(|(index, tagged)| {
            let TimelineEvent::AgentToolUse { agent_tool_use, .. } = &tagged.event else {
                return None;
            };
            let tool_call_id = agent_tool_use.tool_call_id.as_deref()?;
            if !tool_call_id.starts_with("claude-sub-") {
                return None;
            }
            let previous_is_sub_agent_response = index
                .checked_sub(1)
                .and_then(|previous_index| scenario.timeline.get(previous_index))
                .is_some_and(|previous| {
                    previous.role.as_deref() == Some("sub_agent")
                        && matches!(previous.event, TimelineEvent::LlmResponse { .. })
                });
            Some((
                index,
                tagged.role.as_deref(),
                tool_call_id.to_string(),
                previous_is_sub_agent_response,
            ))
        })
        .collect::<Vec<_>>();

    let _log = write_test_log(
        "claude_all_events_sub_agent_tools_are_sequential_turns",
        &format!("sub_agent_tool_steps={sub_agent_tool_steps:?}"),
    );

    let tool_ids = sub_agent_tool_steps
        .iter()
        .map(|(_, _, tool_call_id, _)| tool_call_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        tool_ids,
        vec![
            "claude-sub-read-utils",
            "claude-sub-write-tests",
            "claude-sub-bash-test",
            "claude-sub-bash-verify",
        ],
        "Claude sub-agent coverage should keep read, write, and both bash tools"
    );
    assert!(
        sub_agent_tool_steps.iter().all(|(_, role, _, previous_is_sub_agent_response)| {
            *role == Some("sub_agent") && *previous_is_sub_agent_response
        }),
        "Each Claude sub-agent tool should be emitted from its own response turn; \
         batching multiple sub-agent tools can leave Claude Code waiting under full-suite load"
    );
}

#[test]
fn codex_agreement_workspace_matches_all_events_scenario() {
    let temp_dir = tempfile::TempDir::new().expect("create temp dir");
    let workspace = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    init_git_repo(&workspace, AgentSoftware::Codex).expect("seed Codex agreement workspace");

    let cargo_toml =
        std::fs::read_to_string(workspace.join("Cargo.toml")).expect("read seeded Cargo.toml");
    let lib_rs = std::fs::read_to_string(workspace.join("src/lib.rs")).expect("read seeded lib.rs");
    let fmt_output = Command::new("cargo")
        .args(["fmt", "--check"])
        .current_dir(&workspace)
        .reliable_output();

    let _log = write_test_log(
        "codex_agreement_workspace_matches_all_events_scenario",
        &format!(
            "Cargo.toml=\n{cargo_toml}\n\nsrc/lib.rs=\n{lib_rs}\n\ncargo fmt --check={fmt_output:?}"
        ),
    );

    assert!(
        cargo_toml.contains("name = \"data-pipeline\""),
        "Codex all-events scenario expects a data-pipeline crate"
    );
    assert!(
        lib_rs.contains("pub mod transform;"),
        "Codex all-events scenario expects transform to be registered"
    );
    assert!(
        workspace.join("src/transform.rs").exists(),
        "Codex all-events seed must include src/transform.rs so real cargo fmt/check commands can advance"
    );

    let fmt_output = fmt_output.expect("run cargo fmt --check");
    assert!(
        fmt_output.status.success(),
        "seeded Codex agreement workspace must be rustfmt-resolvable; stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&fmt_output.stdout),
        String::from_utf8_lossy(&fmt_output.stderr)
    );
}

#[test]
fn text_processor_agreement_workspace_is_cargo_standalone_when_nested() {
    let nested_root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target").join("test-workspaces");
    std::fs::create_dir_all(&nested_root).expect("create nested workspace root");
    let temp_dir = tempfile::TempDir::new_in(&nested_root).expect("create nested temp dir");
    let workspace = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    init_git_repo(&workspace, AgentSoftware::Opencode).expect("seed text processor workspace");

    let cargo_toml =
        std::fs::read_to_string(workspace.join("Cargo.toml")).expect("read seeded Cargo.toml");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let metadata_output = Command::new(cargo)
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(&workspace)
        .reliable_output()
        .expect("run cargo metadata");

    let _log = write_test_log(
        "text_processor_agreement_workspace_is_cargo_standalone_when_nested",
        &format!("Cargo.toml=\n{cargo_toml}\n\ncargo metadata={metadata_output:?}"),
    );

    assert!(
        cargo_toml.contains("\n[workspace]\n"),
        "text-processor seed must declare its own workspace boundary so nested \
         scenario runs do not resolve the parent Agent Harbor workspace"
    );
    assert!(
        metadata_output.status.success(),
        "nested text-processor seed must be cargo-resolvable; stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&metadata_output.stdout),
        String::from_utf8_lossy(&metadata_output.stderr)
    );
    let metadata: serde_json::Value =
        serde_json::from_slice(&metadata_output.stdout).expect("parse cargo metadata");
    let package_names = metadata
        .get("packages")
        .and_then(|packages| packages.as_array())
        .expect("metadata packages")
        .iter()
        .filter_map(|package| package.get("name").and_then(|name| name.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        package_names,
        vec!["text-processor"],
        "cargo metadata should resolve only the seeded scenario crate"
    );
}

#[test]
fn ahr_user_message_evidence_includes_spawn_agent_message() {
    let events = vec![ApiSessionEvent::ToolUse(
        ah_rest_api_contract::SessionToolUseEvent {
            tool_name: b"spawn_agent".to_vec(),
            tool_args: br#"{"message":"Create tests in a sub-agent","fork_context":true}"#.to_vec(),
            tool_execution_id: b"task-1".to_vec(),
            status: SessionToolStatus::Completed,
            timestamp: 1,
        },
    )];

    let messages = extract_ahr_user_message_evidence(&events);

    let _log = write_test_log(
        "ahr_user_message_evidence_includes_spawn_agent_message",
        &format!("messages={messages:?}"),
    );

    assert_eq!(messages, vec!["Create tests in a sub-agent"]);
}

#[test]
fn ahr_user_message_evidence_does_not_duplicate_spawn_message_captured_as_user_input() {
    let sub_agent_prompt = "Create tests in a sub-agent";
    let events = vec![
        ApiSessionEvent::ToolUse(ah_rest_api_contract::SessionToolUseEvent {
            tool_name: b"spawn_agent".to_vec(),
            tool_args: br#"{"message":"Create tests in a sub-agent","fork_context":true}"#.to_vec(),
            tool_execution_id: b"task-1".to_vec(),
            status: SessionToolStatus::Completed,
            timestamp: 1,
        }),
        ApiSessionEvent::UserInput(SessionUserInputEvent {
            content: sub_agent_prompt.as_bytes().to_vec(),
            input_type: b"text".to_vec(),
            user_id: None,
            user_name: None,
            timestamp: 2,
        }),
    ];

    let messages = extract_ahr_user_message_evidence(&events);

    let _log = write_test_log(
        "ahr_user_message_evidence_does_not_duplicate_spawn_message_captured_as_user_input",
        &format!("messages={messages:?}"),
    );

    assert_eq!(messages, vec![sub_agent_prompt]);
}

#[test]
fn grok_ahr_agreement_ignores_synthetic_user_info_preamble() {
    let user_info = "<user_info>\n\
OS Version: linux\n\
Shell: /run/current-system/sw/bin/zsh\n\
Workspace Path: /tmp/workspace\n\
Today's date: 2026-07-08\n\
Note: Prefer using relative paths over absolute paths as tool call args when possible.\n\
</user_info>";
    let prompt = "<user_query>\nCreate validation helpers\n</user_query>";
    let events = vec![
        SessionFileEvent::new(
            "grok-user-info".to_string(),
            SessionEntryType::UserMessage {
                content: user_info.to_string(),
            },
            0,
            ah_core::observed_events::AgentType::Grok,
        ),
        SessionFileEvent::new(
            "grok-user-query".to_string(),
            SessionEntryType::UserMessage {
                content: prompt.to_string(),
            },
            1,
            ah_core::observed_events::AgentType::Grok,
        ),
    ];

    let ahr_events = vec![
        ApiSessionEvent::UserInput(SessionUserInputEvent {
            content: user_info.as_bytes().to_vec(),
            input_type: b"text".to_vec(),
            user_id: None,
            user_name: None,
            timestamp: 0,
        }),
        ApiSessionEvent::UserInput(SessionUserInputEvent {
            content: prompt.as_bytes().to_vec(),
            input_type: b"text".to_vec(),
            user_id: None,
            user_name: None,
            timestamp: 1,
        }),
    ];

    let raw_messages = extract_session_file_user_messages(&events);
    let native_agreement_messages =
        normalize_user_messages_for_ahr_agreement(AgentSoftware::Grok, raw_messages.clone());
    let ahr_raw_messages = extract_ahr_user_message_evidence(&ahr_events);
    let ahr_agreement_messages =
        normalize_user_messages_for_ahr_agreement(AgentSoftware::Grok, ahr_raw_messages.clone());

    let _log = write_test_log(
        "grok_ahr_agreement_ignores_synthetic_user_info_preamble",
        &format!(
            "native_raw={raw_messages:?}\n\
             native_agreement={native_agreement_messages:?}\n\
             ahr_raw={ahr_raw_messages:?}\n\
             ahr_agreement={ahr_agreement_messages:?}"
        ),
    );

    assert_eq!(raw_messages, vec![user_info, prompt]);
    assert_eq!(ahr_raw_messages, vec![user_info, prompt]);
    assert_eq!(native_agreement_messages, vec![prompt]);
    assert_eq!(ahr_agreement_messages, vec![prompt]);
}

#[test]
fn codex_ahr_agreement_ignores_synthetic_turn_aborted_marker() {
    let prompt = "You are a disposable sub-agent. Wait for cancellation.";
    let turn_aborted = "<turn_aborted>\nThe parent cancelled this turn.\n</turn_aborted>";
    let raw_messages = vec![prompt.to_string(), turn_aborted.to_string()];

    let agreement_messages =
        normalize_user_messages_for_ahr_agreement(AgentSoftware::Codex, raw_messages.clone());

    let _log = write_test_log(
        "codex_ahr_agreement_ignores_synthetic_turn_aborted_marker",
        &format!("raw={raw_messages:?}\nagreement={agreement_messages:?}"),
    );

    assert_eq!(agreement_messages, vec![prompt]);
}

#[test]
fn codex_ahr_agreement_canonicalizes_async_subagent_notifications() {
    let worker_prompt = "Create focused tests.";
    let worker_notification =
        "<subagent_notification>\n{\"status\":\"completed\"}\n</subagent_notification>";
    let cleanup_prompt = "Wait for cancellation.";
    let native_messages = vec![
        worker_prompt.to_string(),
        cleanup_prompt.to_string(),
        worker_notification.to_string(),
    ];
    let ahr_messages = vec![
        worker_prompt.to_string(),
        worker_notification.to_string(),
        cleanup_prompt.to_string(),
    ];

    let native_agreement =
        normalize_user_messages_for_ahr_agreement(AgentSoftware::Codex, native_messages);
    let ahr_agreement =
        normalize_user_messages_for_ahr_agreement(AgentSoftware::Codex, ahr_messages);

    let _log = write_test_log(
        "codex_ahr_agreement_canonicalizes_async_subagent_notifications",
        &format!("native={native_agreement:?}\nahr={ahr_agreement:?}"),
    );

    assert_eq!(native_agreement, ahr_agreement);
    assert_eq!(
        native_agreement,
        vec![worker_prompt, cleanup_prompt, worker_notification],
        "canonicalization must retain every prompt and notification"
    );
}

#[test]
fn codex_concurrent_tool_agreement_uses_exact_identity_multisets() {
    let native = vec![
        ("spawnagent".to_string(), "codex-task-tests".to_string()),
        ("waitagent".to_string(), "codex-wait-tests".to_string()),
        ("execcommand".to_string(), "codex-sub-run-tests".to_string()),
    ];
    let reordered_ahr = vec![
        ("execcommand".to_string(), "codex-sub-run-tests".to_string()),
        ("spawnagent".to_string(), "codex-task-tests".to_string()),
        ("waitagent".to_string(), "codex-wait-tests".to_string()),
    ];
    let mut missing_ahr = reordered_ahr.clone();
    missing_ahr.remove(0);

    let _log = write_test_log(
        "codex_concurrent_tool_agreement_uses_exact_identity_multisets",
        &format!("native={native:?}\nreordered_ahr={reordered_ahr:?}\nmissing_ahr={missing_ahr:?}"),
    );

    assert_ne!(
        native, reordered_ahr,
        "fixture must exercise cross-session reordering"
    );
    assert_eq!(
        tool_identity_multiset(&native),
        tool_identity_multiset(&reordered_ahr),
        "cross-session arrival order must not change exact identity agreement"
    );
    assert_ne!(
        tool_identity_multiset(&native),
        tool_identity_multiset(&missing_ahr),
        "dropping a concurrent tool boundary must still fail agreement"
    );
    assert!(tool_evidence_satisfied(
        "codex",
        "codex_all_events.yaml",
        &[
            "spawn_agent".into(),
            "wait_agent".into(),
            "exec_command".into()
        ],
        &[
            "exec_command".into(),
            "spawn_agent".into(),
            "wait_agent".into()
        ],
    ));
}

#[test]
fn claude_native_session_parsing_merges_parent_and_sub_agent_files_by_timestamp() {
    fn claude_tool_line(timestamp: &str, uuid: &str, tool_id: &str, tool_name: &str) -> String {
        serde_json::json!({
            "parentUuid": null,
            "isSidechain": false,
            "userType": "external",
            "cwd": "/workspace",
            "sessionId": "test-session",
            "version": "2.1.77",
            "type": "assistant",
            "message": {
                "role": "assistant",
                "content": [{
                    "type": "tool_use",
                    "id": tool_id,
                    "name": tool_name,
                    "input": {}
                }],
                "id": format!("msg_{uuid}"),
                "type": "message"
            },
            "uuid": uuid,
            "timestamp": timestamp
        })
        .to_string()
    }

    let temp_dir = tempfile::TempDir::new().expect("create temp dir");
    let parent = temp_dir.path().join("parent.jsonl");
    let sub_agent = temp_dir.path().join("sub-agent.jsonl");
    std::fs::write(
        &parent,
        [
            claude_tool_line("2026-05-07T01:00:00.000Z", "parent-read", "read", "Read"),
            claude_tool_line("2026-05-07T01:00:03.000Z", "parent-bash", "bash", "Bash"),
        ]
        .join("\n"),
    )
    .expect("write parent session");
    std::fs::write(
        &sub_agent,
        claude_tool_line("2026-05-07T01:00:01.000Z", "sub-write", "write", "Write"),
    )
    .expect("write sub-agent session");

    let events =
        parse_claude_session_files(&[parent, sub_agent]).expect("parse merged Claude files");
    let tools = extract_session_file_tool_names(&events);

    let _log = write_test_log(
        "claude_native_session_parsing_merges_parent_and_sub_agent_files_by_timestamp",
        &format!("tools={tools:?}"),
    );

    assert_eq!(tools, vec!["Read", "Write", "Bash"]);
}

#[test]
fn opencode_all_events_expected_tool_sequence_has_nine_native_tools() {
    let temp_dir = tempfile::TempDir::new().expect("create temp dir");
    let scenario_path = scenarios_dir().join("opencode_all_events.yaml");
    let expected =
        scenario_expected_tool_evidence(&scenario_path, AgentSoftware::Opencode, temp_dir.path())
            .expect("parse expected OpenCode tool sequence");
    let native_names =
        expected.iter().map(|tool| tool.native_tool_name.as_str()).collect::<Vec<_>>();

    let _log = write_test_log(
        "opencode_all_events_expected_tool_sequence_has_nine_native_tools",
        &format!("expected={expected:?}\nnative_names={native_names:?}"),
    );

    assert_eq!(
        native_names,
        vec![
            "glob", "read", "grep", "read", "write", "edit", "edit", "bash", "bash",
        ]
    );
}

#[test]
fn tool_name_normalization_ignores_only_the_extension_qualifier() {
    // The qualifier is not part of the tool's identity: goose accepts
    // `developer__shell` and records `shell`, so the two spellings must compare
    // equal — and so must the shell capability's cross-agent aliases.
    for (qualified, bare) in [
        ("developer__tree", "tree"),
        ("developer__shell", "shell"),
        ("developer__write", "write"),
        ("developer__edit", "edit"),
    ] {
        assert_eq!(
            normalize_tool_name(qualified),
            normalize_tool_name(bare),
            "{qualified} vs {bare}"
        );
    }
    assert_eq!(
        normalize_tool_name("developer__shell"),
        normalize_tool_name("exec_command"),
    );

    // It must not collapse DIFFERENT tools, and must strip only ONE level of
    // namespace: an MCP tool is `mcp__<server>__<tool>`, so dropping `mcp__`
    // keeps the server in the identity instead of equating every server's
    // `read` with the file-read capability.
    let distinct = [
        "developer__tree",
        "developer__write",
        "mcp__github__read",
        "read",
    ];
    let normalized = distinct.iter().map(|tool| normalize_tool_name(tool)).collect::<BTreeSet<_>>();
    let _log = write_test_log(
        "tool_name_normalization_ignores_only_the_extension_qualifier",
        &format!("distinct={distinct:?}\nnormalized={normalized:?}"),
    );
    assert_eq!(
        normalized.len(),
        distinct.len(),
        "distinct tools must stay distinct: {normalized:?}"
    );
}

#[test]
fn copilot_all_events_expected_tool_sequence_follows_live_catalog() {
    fn tool_definition(name: &str) -> serde_json::Value {
        let (property_names, required): (&[&str], &[&str]) = match name {
            "bash" => (
                &[
                    "command",
                    "description",
                    "shellId",
                    "mode",
                    "detach",
                    "initial_wait",
                ],
                &["command", "description"],
            ),
            "view" => (&["path", "view_range", "forceReadLargeFiles"], &["path"]),
            "create" => (&["path", "file_text"], &["path", "file_text"]),
            "edit" => (&["path", "old_str", "new_str"], &["path"]),
            "grep" => (
                &[
                    "pattern",
                    "paths",
                    "glob",
                    "type",
                    "-i",
                    "-n",
                    "-A",
                    "-B",
                    "-C",
                    "multiline",
                    "output_mode",
                    "head_limit",
                ],
                &["pattern"],
            ),
            _ => (&[], &[]),
        };
        let properties = property_names
            .iter()
            .map(|name| ((*name).to_string(), serde_json::json!({ "type": "string" })))
            .collect::<serde_json::Map<_, _>>();
        serde_json::json!({
            "type": "function",
            "function": {
                "name": name,
                "parameters": {
                    "type": "object",
                    "properties": properties,
                    "required": required,
                }
            }
        })
    }

    fn request_record(request_id: &str, tool_names: &[&str]) -> serde_json::Value {
        serde_json::json!({
            "type": "request",
            "request_id": request_id,
            "tools": tool_names.iter().map(|name| tool_definition(name)).collect::<Vec<_>>()
        })
    }

    fn mapped_calls(
        scenario_path: &Path,
        workspace_root: &Path,
        declared: &DeclaredTools,
    ) -> Vec<llm_api_proxy::scenario::ToolCall> {
        let scenario = Scenario::from_file(scenario_path).expect("parse Copilot scenario");
        let mut scenario_tools = Vec::new();
        for tagged in &scenario.timeline {
            collect_expected_tool_uses_from_event(&tagged.event, &mut scenario_tools);
        }
        let profiles = ToolProfiles::with_workspace_root(workspace_root);
        scenario_tools
            .into_iter()
            .map(|tool| {
                profiles
                    .map_tool_call_for_declared(
                        AgentSoftware::Copilot,
                        &tool.tool_name,
                        &tool.args,
                        tool.tool_call_id.as_deref(),
                        declared,
                    )
                    .unwrap_or_else(|| panic!("Copilot tool {:?} must map", tool.tool_name))
            })
            .collect()
    }

    fn argument_keys(call: &llm_api_proxy::scenario::ToolCall) -> Vec<&str> {
        let mut keys = call.args.keys().map(String::as_str).collect::<Vec<_>>();
        keys.sort_unstable();
        keys
    }

    let temp_dir = tempfile::TempDir::new().expect("create temp dir");
    let workspace = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create pristine Copilot workspace");
    init_git_repo(&workspace, AgentSoftware::Copilot).expect("seed pristine Copilot workspace");
    assert!(
        !workspace.join("src/strings.rs").exists(),
        "the projection fixture must precede the scenario's file creation"
    );
    let request_log = temp_dir.path().join("copilot-requests.jsonl");
    // Exact tool-name catalog in the captured 1.0.48 consolidated request log;
    // the mapper-relevant bash/create/edit keys above mirror its schemas.
    // Keeping the full name list here grounds every create/edit-era valid-tool
    // addition in an observed declaration rather than speculation.
    let create_edit_catalog = [
        "bash",
        "write_bash",
        "read_bash",
        "stop_bash",
        "list_bash",
        "view",
        "create",
        "edit",
        "web_fetch",
        "report_intent",
        "fetch_copilot_cli_documentation",
        "skill",
        "sql",
        "read_agent",
        "list_agents",
        "grep",
        "glob",
        "task",
    ];
    let records = [
        request_record("req-1", &create_edit_catalog),
        serde_json::json!({ "type": "response", "request_id": "req-1" }),
        request_record("req-2", &create_edit_catalog),
    ];
    let raw = records
        .iter()
        .map(serde_json::to_string_pretty)
        .collect::<std::result::Result<Vec<_>, _>>()
        .expect("serialize request records")
        .join("\n");
    std::fs::write(&request_log, raw).expect("write consolidated request log");

    let declared = consistent_declared_tools_from_request_log(&request_log)
        .expect("parse stable live Copilot catalog");
    let scenario_path = scenarios_dir().join("copilot_all_events.yaml");
    let create_edit_calls = mapped_calls(&scenario_path, &workspace, &declared);
    let create_edit_names =
        create_edit_calls.iter().map(|call| call.name.as_str()).collect::<Vec<_>>();

    let apply_patch_declared = DeclaredTools::from_names(["bash", "view", "apply_patch", "rg"]);
    let apply_patch_calls = mapped_calls(&scenario_path, &workspace, &apply_patch_declared);
    let apply_patch_names =
        apply_patch_calls.iter().map(|call| call.name.as_str()).collect::<Vec<_>>();

    let create_edit_argument_keys = create_edit_calls.iter().map(argument_keys).collect::<Vec<_>>();
    let apply_patch_argument_keys = apply_patch_calls.iter().map(argument_keys).collect::<Vec<_>>();

    let _log = write_test_log(
        "copilot_all_events_expected_tool_sequence_follows_live_catalog",
        &format!(
            "declared={declared:?}\ncreate_edit={create_edit_names:?}\n\
             create_edit_argument_keys={create_edit_argument_keys:?}\n\
             apply_patch={apply_patch_names:?}\n\
             apply_patch_argument_keys={apply_patch_argument_keys:?}\n"
        ),
    );

    assert_eq!(
        create_edit_names,
        vec![
            "bash", "view", "bash", "view", "bash", "edit", "edit", "bash", "bash",
        ],
        "the captured create/edit catalog must produce one exact ordered contract"
    );
    assert_eq!(
        apply_patch_names,
        vec![
            "bash",
            "view",
            "bash",
            "view",
            "apply_patch",
            "apply_patch",
            "apply_patch",
            "bash",
            "bash",
        ],
        "an apply_patch catalog must retain its exact ordered contract"
    );

    assert_eq!(
        create_edit_argument_keys[4],
        vec!["command", "description", "mode"],
        "a pristine-workspace create must use the parent-safe shell schema"
    );
    let create_command = create_edit_calls[4]
        .args
        .get("command")
        .and_then(serde_yaml::Value::as_str)
        .expect("parent-safe create command");
    assert!(
        create_command.contains("path.parent.mkdir(parents=True, exist_ok=True)")
            && create_command.contains("path.write_bytes"),
        "the pristine-workspace write must create parents and preserve bytes"
    );
    for edit_call in &create_edit_calls[5..=6] {
        assert_eq!(
            argument_keys(edit_call),
            vec!["new_str", "old_str", "path"],
            "captured edit calls must use Copilot's declared structured schema"
        );
        assert!(
            edit_call
                .args
                .get("path")
                .and_then(serde_yaml::Value::as_str)
                .is_some_and(|path| Path::new(path).is_absolute()),
            "Copilot edit paths must be absolute"
        );
        assert!(!edit_call.args.contains_key("input"));
    }
    for (index, patch_call) in apply_patch_calls[4..=6].iter().enumerate() {
        assert_eq!(
            argument_keys(patch_call),
            vec!["input"],
            "apply_patch must retain its freeform input schema"
        );
        let patch = patch_call
            .args
            .get("input")
            .and_then(serde_yaml::Value::as_str)
            .expect("apply_patch input");
        let expected_directive = if index == 0 {
            "*** Add File:"
        } else {
            "*** Update File:"
        };
        assert!(
            patch.contains(expected_directive),
            "apply_patch call {index} must use {expected_directive}: {patch}"
        );
    }
}

#[test]
fn copilot_request_log_rejects_tool_catalog_drift() {
    let temp_dir = tempfile::TempDir::new().expect("create temp dir");
    let request_log = temp_dir.path().join("copilot-drifted-requests.jsonl");
    let record = |request_id: &str, file_tool: &str| {
        serde_json::json!({
            "type": "request",
            "request_id": request_id,
            "tools": [
                { "type": "function", "function": { "name": "bash" } },
                { "type": "function", "function": { "name": file_tool } }
            ]
        })
    };
    let raw = [record("req-1", "apply_patch"), record("req-2", "edit")]
        .iter()
        .map(serde_json::to_string_pretty)
        .collect::<std::result::Result<Vec<_>, _>>()
        .expect("serialize drifted request records")
        .join("\n");
    std::fs::write(&request_log, raw).expect("write drifted request log");

    let error = consistent_declared_tools_from_request_log(&request_log)
        .expect_err("a run with multiple native contracts must fail");
    let message = format!("{error:#}");
    let _log = write_test_log(
        "copilot_request_log_rejects_tool_catalog_drift",
        &format!("error={message}\n"),
    );

    assert!(
        message.contains("Tool catalog changed within request log"),
        "failure must identify ambiguous within-run catalog drift: {message}"
    );
}

#[test]
fn copilot_request_log_rejects_argument_schema_drift() {
    let temp_dir = tempfile::TempDir::new().expect("create temp dir");
    let request_log = temp_dir.path().join("copilot-schema-drift-requests.jsonl");
    let record = |request_id: &str, edit_properties: &[&str]| {
        let properties = edit_properties
            .iter()
            .map(|name| ((*name).to_string(), serde_json::json!({ "type": "string" })))
            .collect::<serde_json::Map<_, _>>();
        serde_json::json!({
            "type": "request",
            "request_id": request_id,
            "tools": [{
                "type": "function",
                "function": {
                    "name": "edit",
                    "parameters": { "type": "object", "properties": properties }
                }
            }]
        })
    };
    let raw = [
        record("req-1", &["path", "old_str", "new_str"]),
        record("req-2", &["path", "old_string", "new_string"]),
    ]
    .iter()
    .map(serde_json::to_string_pretty)
    .collect::<std::result::Result<Vec<_>, _>>()
    .expect("serialize schema-drifted request records")
    .join("\n");
    std::fs::write(&request_log, raw).expect("write schema-drifted request log");

    let error = consistent_declared_tools_from_request_log(&request_log)
        .expect_err("a run whose declared argument keys drift must fail");
    let message = format!("{error:#}");
    let _log = write_test_log(
        "copilot_request_log_rejects_argument_schema_drift",
        &format!("error={message}\n"),
    );

    assert!(
        message.contains("Tool catalog changed within request log"),
        "failure must identify mapper-relevant argument-schema drift: {message}"
    );
}

#[test]
fn copilot_request_log_rejects_malformed_tool_catalog() {
    let temp_dir = tempfile::TempDir::new().expect("create temp dir");
    let request_log = temp_dir.path().join("copilot-malformed-requests.jsonl");
    let raw = serde_json::to_string_pretty(&serde_json::json!({
        "type": "request",
        "request_id": "req-malformed",
        "tools": [
            { "type": "function", "function": { "name": "bash" } },
            { "type": "function", "function": { "parameters": { "type": "object" } } }
        ]
    }))
    .expect("serialize malformed request record");
    std::fs::write(&request_log, raw).expect("write malformed request log");

    let error = consistent_declared_tools_from_request_log(&request_log)
        .expect_err("a malformed non-empty catalog must not be partially accepted");
    let message = format!("{error:#}");
    let _log = write_test_log(
        "copilot_request_log_rejects_malformed_tool_catalog",
        &format!("error={message}\n"),
    );

    assert!(
        message.contains("has no callable name"),
        "failure must identify the malformed catalog entry: {message}"
    );
}

#[test]
fn expected_tool_evidence_rejects_extra_copilot_tool_events() {
    let temp_dir = tempfile::TempDir::new().expect("create temp dir");
    let scenario_path = scenarios_dir().join("copilot_all_events.yaml");
    let declared = DeclaredTools::from_names(["bash", "view", "create", "edit", "grep"]);
    let expected = scenario_expected_tool_evidence_for_declared(
        &scenario_path,
        AgentSoftware::Copilot,
        temp_dir.path(),
        &declared,
    )
    .expect("map exact Copilot contract")
    .into_iter()
    .map(|tool| tool.native_tool_name)
    .collect::<Vec<_>>();
    let mut observed = expected.clone();
    observed.insert(5, "view".to_string());

    let result = std::panic::catch_unwind(|| {
        assert_expected_tool_evidence(
            "copilot",
            "copilot_all_events.yaml",
            "AHR",
            &expected,
            &observed,
        );
    });
    let _log = write_test_log(
        "expected_tool_evidence_rejects_extra_copilot_tool_events",
        &format!(
            "expected={expected:?}\nobserved={observed:?}\nrejected={}",
            result.is_err()
        ),
    );

    assert!(
        !tool_evidence_satisfied("copilot", "copilot_all_events.yaml", &expected, &observed,)
            && result.is_err(),
        "Copilot all-events agreement must reject extra AHR tool events"
    );
}

#[test]
fn expected_tool_evidence_rejects_glob_read_subset_for_opencode_all_events() {
    let temp_dir = tempfile::TempDir::new().expect("create temp dir");
    let scenario_path = scenarios_dir().join("opencode_all_events.yaml");
    let expected =
        scenario_expected_tool_evidence(&scenario_path, AgentSoftware::Opencode, temp_dir.path())
            .expect("parse expected OpenCode tool sequence")
            .into_iter()
            .map(|tool| tool.native_tool_name)
            .collect::<Vec<_>>();
    let observed = vec!["glob".to_string(), "read".to_string()];

    let result = std::panic::catch_unwind(|| {
        assert_expected_tool_evidence(
            "opencode",
            "opencode_all_events.yaml",
            "native session",
            &expected,
            &observed,
        );
    });

    let _log = write_test_log(
        "expected_tool_evidence_rejects_glob_read_subset_for_opencode_all_events",
        &format!(
            "expected={expected:?}\nobserved={observed:?}\nrejected={}",
            result.is_err()
        ),
    );

    assert!(
        result.is_err(),
        "glob/read-only evidence must not satisfy opencode_all_events expected tool coverage"
    );
}

#[test]
fn expected_tool_evidence_rejects_extra_opencode_tool_events() {
    let temp_dir = tempfile::TempDir::new().expect("create temp dir");
    let scenario_path = scenarios_dir().join("opencode_all_events.yaml");
    let expected =
        scenario_expected_tool_evidence(&scenario_path, AgentSoftware::Opencode, temp_dir.path())
            .expect("parse expected OpenCode tool sequence")
            .into_iter()
            .map(|tool| tool.native_tool_name)
            .collect::<Vec<_>>();
    let mut observed = expected.clone();
    observed.push("bash".to_string());

    let result = std::panic::catch_unwind(|| {
        assert_expected_tool_evidence(
            "opencode",
            "opencode_all_events.yaml",
            "native session",
            &expected,
            &observed,
        );
    });

    let _log = write_test_log(
        "expected_tool_evidence_rejects_extra_opencode_tool_events",
        &format!(
            "expected={expected:?}\nobserved={observed:?}\nrejected={}",
            result.is_err()
        ),
    );

    assert!(
        result.is_err(),
        "OpenCode all-events evidence must reject extra native tool events"
    );
}

#[test]
fn multi_role_agreement_scenarios_use_main_agent_api_key() {
    let claude_key = agreement_api_key_for(&AgreementTestConfig::new_unversioned(
        "claude_code",
        "claude_code_all_events.yaml",
        AgentSoftware::Claude,
        LlmApiStyle::Anthropic,
        AgentType::ClaudeCode,
    ));
    let codex_key = agreement_api_key_for(&AgreementTestConfig::new_unversioned(
        "codex",
        "codex_all_events.yaml",
        AgentSoftware::Codex,
        LlmApiStyle::OpenAi,
        AgentType::Codex,
    ));
    let opencode_key = agreement_api_key_for(&AgreementTestConfig::new_unversioned(
        "opencode",
        "opencode_all_events.yaml",
        AgentSoftware::Opencode,
        LlmApiStyle::OpenAi,
        AgentType::OpenCode,
    ));
    let grok_key = agreement_api_key_for(&AgreementTestConfig::new_unversioned(
        "grok",
        "grok_all_events.yaml",
        AgentSoftware::Grok,
        LlmApiStyle::OpenAi,
        AgentType::Grok,
    ));

    let _log = write_test_log(
        "multi_role_agreement_scenarios_use_main_agent_api_key",
        &format!(
            "claude_key={claude_key}\ncodex_key={codex_key}\nopencode_key={opencode_key}\ngrok_key={grok_key}"
        ),
    );

    assert_eq!(claude_key, "test-key-main_agent");
    assert_eq!(codex_key, "test-key-main_agent");
    assert_eq!(opencode_key, "test-agreement-opencode");
    assert_eq!(grok_key, "test-agreement-grok");
}

#[test]
fn slow_agreement_agents_retain_nextest_timeout_headroom() {
    let claude = AgreementTestConfig::new_unversioned(
        "claude_code",
        "claude_code_all_events.yaml",
        AgentSoftware::Claude,
        LlmApiStyle::Anthropic,
        AgentType::ClaudeCode,
    );
    let grok = AgreementTestConfig::new_unversioned(
        "grok",
        "grok_all_events.yaml",
        AgentSoftware::Grok,
        LlmApiStyle::OpenAi,
        AgentType::Grok,
    );
    let codex = AgreementTestConfig::new_unversioned(
        "codex",
        "codex_all_events.yaml",
        AgentSoftware::Codex,
        LlmApiStyle::OpenAi,
        AgentType::Codex,
    );
    let opencode = AgreementTestConfig::new_unversioned(
        "opencode",
        "opencode_all_events.yaml",
        AgentSoftware::Opencode,
        LlmApiStyle::OpenAi,
        AgentType::OpenCode,
    );

    for config in [&claude, &grok, &codex, &opencode] {
        assert_eq!(
            config.sse_terminal_timeout(),
            SLOW_AGREEMENT_TERMINAL_TIMEOUT
        );
    }
    assert_eq!(
        SLOW_AGREEMENT_TERMINAL_TIMEOUT + SESSION_FILE_AGREEMENT_TIMEOUT_HEADROOM,
        SESSION_FILE_AGREEMENT_NEXTEST_TIMEOUT,
        "terminal evidence collection must leave nextest time for diagnostics and cleanup"
    );
}

#[test]
fn opencode_known_non_event_parts_are_skipped_not_unknown() {
    for part_type in [
        "step-start",
        "step-finish",
        "snapshot",
        "patch",
        "retry",
        "compaction",
    ] {
        let part = serde_json::json!({
            "id": format!("prt_{part_type}"),
            "type": part_type,
        });
        assert_eq!(
            opencode_part_entry(&part, "assistant"),
            None,
            "{part_type} is OpenCode storage/lifecycle metadata, not user/agent/tool evidence",
        );
    }
}

#[test]
fn opencode_unknown_part_type_stays_visible() {
    let part = serde_json::json!({
        "id": "prt_future",
        "type": "future-opencode-event",
    });
    let parsed = opencode_part_entry(&part, "assistant").expect("unknown part is reported");

    assert!(matches!(
        parsed,
        SessionEntryType::Unknown { ref description }
            if description == "OpenCode part type: future-opencode-event"
    ));
}

// ============================================================================
// Test Matrix — Multi-Version-Agent-Compatibility M4
// ============================================================================
//
// The Claude Code and Codex agreement tests are now version-parameterised:
// `build.rs` reads `AH_INSTALLED_CLAUDE_CODE_VERSIONS` /
// `AH_INSTALLED_CODEX_VERSIONS` (semicolon-joined absolute install dirs
// published by the DIY / Nix shells — see M2 / M3) and emits one
// `#[tokio::test]` per installed version into the corresponding sub-module
// below. Each installed version therefore shows up in nextest as its own
// sub-test (e.g. `session_file_agreement_claude_code::v2_1_143`).
//
// When the env var is empty or unset at build time (developers running
// `cargo test` outside the DIY / Nix shell), the generator emits a single
// `fallback` sub-test that resolves the binary via `which::which` and
// records the degraded matrix state in the CI skip tracker.
//
// The `skip_if_agent_version_drifted` / `read_agent_semver` /
// `parse_semver_triplet` helpers that guarded the old fixed-ceiling tests
// have been deleted as part of M4 — the matrix supersedes them. The
// `AH_TEST_CLAUDE_INCOMPATIBLE` / `AH_TEST_CODEX_INCOMPATIBLE` env gates
// were also removed in M6 — the per-version archive coverage gate
// (`scripts/check-agent-archive-coverage.py`, wired via
// `just check-agent-archive-coverage`) is what now enforces that every
// installed claude-code / codex version has a matching
// `agent-requests/<tool>/<version>/tools.json` before merge. Other agents'
// env gates (`AH_TEST_OPENCODE_INCOMPATIBLE`, etc.) remain in place —
// they're outside the scope of the Multi-Version-Agent-Compatibility
// initiative.

// The next four helpers are called by the build-generated matrix. Depending
// on whether `AH_INSTALLED_*_VERSIONS` was set at build time, only one of
// the `run_*_for_install` / `run_*_via_which` paths is actually reachable
// per compile, so we suppress the resulting dead-code warnings rather than
// litter the module with cfg gates that don't reflect real conditional
// compilation.
#[allow(dead_code)]
/// Locate the workspace root by walking up from `CARGO_MANIFEST_DIR` until
/// we find `Cargo.lock`. Cached in the test binary via `env!` so we don't
/// pay a stat storm per invocation.
fn workspace_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .ancestors()
        .find(|candidate| candidate.join("Cargo.lock").exists())
        .map(Path::to_path_buf)
        .unwrap_or(manifest_dir)
}

#[allow(dead_code)]
/// Resolve how to launch the agent CLI inside an install directory published by
/// `AH_INSTALLED_*_VERSIONS`, delegating to the ONE shared resolver
/// ([`acp_client_runs_scenario::version_matrix::resolve_agent_launch_in_install`])
/// that every version-matrix arm uses.
///
/// This file used to carry a private native-only copy of that resolver. It
/// silently fell behind the shared one and therefore could not see the DIY-sync
/// Windows layouts the shared resolver already handled — `goose-package/` and
/// the npm installs (gemini / qwen / copilot), whose install dir holds no
/// executable at all, only `package.json` + `node_modules/`. That duplication
/// cost 63 matrix cells (copilot 23, qwen 21, gemini 11, goose 8) an
/// "no <tool> binary found under …" hard failure. Do not re-introduce a local
/// probe here: extend the shared resolver instead.
fn resolve_agent_launch_in_install(install_dir: &Path, tool: &str) -> Result<ResolvedAgentLaunch> {
    acp_client_runs_scenario::version_matrix::resolve_agent_launch_in_install(install_dir, tool)
}

/// Change-point archive resolution tests (Multi-Version-Agent-Compatibility).
/// These are pure/filesystem tests — they do not spawn any agent binary — so
/// they prove the resolver independently of the per-version matrix.
#[cfg(test)]
mod change_point_resolution_tests {
    use acp_client_runs_scenario::version_matrix::{
        nix_window_order, parse_nix_version_list, require_agent_archive_dir, resolve_change_point,
        workspace_root,
    };
    use std::collections::HashSet;
    use std::fs::File;
    use std::io::Write;
    use std::path::PathBuf;

    struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock before Unix epoch")
                .as_nanos();
            let directory =
                workspace_root().join("target/test-logs/acp-client-runs-scenario/version-matrix");
            std::fs::create_dir_all(&directory).expect("create version-matrix log directory");
            let path = directory.join(format!("{test_name}-{}-{unique}.log", std::process::id()));
            let file = File::create(&path).expect("create version-matrix test log");
            Self { path, file }
        }

        fn record(&mut self, message: impl std::fmt::Display) {
            writeln!(self.file, "{message}").expect("write version-matrix test log");
        }

        fn hint(&self) -> String {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            format!("full test log: {} ({size} bytes)", self.path.display())
        }
    }

    fn archived(versions: &[&str]) -> HashSet<String> {
        versions.iter().map(|v| v.to_string()).collect()
    }

    #[test]
    fn parses_nix_list_without_matching_sibling_attrs() {
        let text = "\
  codex-default = \"0.144.1\";\n\
  codex = [\n    \"0.137.0\"\n    \"0.140.0\"\n    \"0.144.0\"\n  ];\n\
  codex-sources = { };\n";
        assert_eq!(
            parse_nix_version_list(text, "codex"),
            vec!["0.137.0", "0.140.0", "0.144.0"]
        );
        // `codex-default` / `codex-sources` must NOT be matched by key "codex".
        assert!(parse_nix_version_list(text, "codex-default").is_empty());
    }

    #[test]
    fn resolves_to_latest_prior_change_point() {
        let window: Vec<String> =
            ["1.0.48", "1.0.49", "1.0.50", "1.0.51"].iter().map(|v| v.to_string()).collect();
        // Only the baseline is archived → every later version resolves to it.
        let arch = archived(&["1.0.48"]);
        assert_eq!(
            resolve_change_point("1.0.51", &window, &arch).as_deref(),
            Some("1.0.48")
        );
        assert_eq!(
            resolve_change_point("1.0.48", &window, &arch).as_deref(),
            Some("1.0.48")
        );
        // Two change points → a middle version resolves to the prior one.
        let arch = archived(&["1.0.48", "1.0.50"]);
        assert_eq!(
            resolve_change_point("1.0.49", &window, &arch).as_deref(),
            Some("1.0.48")
        );
        assert_eq!(
            resolve_change_point("1.0.50", &window, &arch).as_deref(),
            Some("1.0.50")
        );
        assert_eq!(
            resolve_change_point("1.0.51", &window, &arch).as_deref(),
            Some("1.0.50")
        );
    }

    #[test]
    fn missing_baseline_is_unresolvable() {
        let window: Vec<String> =
            ["1.0.48", "1.0.49", "1.0.50"].iter().map(|v| v.to_string()).collect();
        // No archived version at/before 1.0.49 → None (loud failure upstream).
        let arch = archived(&["1.0.50"]);
        assert_eq!(resolve_change_point("1.0.49", &window, &arch), None);
        // A version outside the window never resolves.
        assert_eq!(resolve_change_point("9.9.9", &window, &arch), None);
    }

    /// End-to-end against the REAL committed (pruned) change-point corpus: a
    /// version WITHOUT its own archive must resolve to the correct prior
    /// change-point directory that actually exists on disk. This is the
    /// shared archive path used by both the record and resume matrices.
    #[test]
    fn real_corpus_resolves_uncaptured_versions_to_change_points() {
        let mut log = TestLog::new("real_corpus_resolves_uncaptured_versions_to_change_points");

        // copilot: the probe this test lost when the window rolled past the
        // only archive (1.0.48, against a 1.0.78+ window) is back, because
        // `just capture-agent-archive copilot 1.0.78` recorded the in-window
        // baseline. 1.0.85 has no archive of its own, so it must resolve DOWN
        // to that baseline.
        let dir = require_agent_archive_dir("copilot", "1.0.85")
            .unwrap_or_else(|error| panic!("{error:#}; {}", log.hint()));
        log.record(format_args!("copilot 1.0.85 -> {}", dir.display()));
        assert_eq!(
            dir.file_name().unwrap().to_string_lossy(),
            "1.0.78",
            "copilot 1.0.85 is uncaptured and must resolve to the 1.0.78 baseline; {}",
            log.hint()
        );

        // Exercise the exact helper used by the resume matrix on a codex
        // version that has NO archive of its own: 0.142.0 sits between the
        // change points 0.140.0 and 0.144.0, so it must resolve DOWN to
        // 0.140.0 — the newest captured schema at or below it.
        //
        // This used to probe 0.144.1, which was then an uncaptured version
        // resolving to 0.144.0. It has since been captured in its own right
        // (its `tools.json` genuinely differs from 0.144.0's — same four
        // tools, different schemas), so it is a change point now and resolves
        // to itself. Probing it would no longer test resolution at all, hence
        // the move to a version that really is uncaptured.
        let dir = require_agent_archive_dir("codex", "0.142.0")
            .unwrap_or_else(|error| panic!("{error:#}; {}", log.hint()));
        log.record(format_args!("codex 0.142.0 -> {}", dir.display()));
        assert_eq!(
            dir.file_name().unwrap().to_string_lossy(),
            "0.140.0",
            "{}",
            log.hint()
        );

        // ...and the newly captured 0.144.1 resolves to ITSELF, which is what
        // makes the assertion above a real resolution test rather than an
        // accident of the corpus.
        let dir = require_agent_archive_dir("codex", "0.144.1")
            .unwrap_or_else(|error| panic!("{error:#}; {}", log.hint()));
        log.record(format_args!("codex 0.144.1 -> {}", dir.display()));
        assert_eq!(
            dir.file_name().unwrap().to_string_lossy(),
            "0.144.1",
            "0.144.1 has its own captured archive and must resolve to itself; {}",
            log.hint()
        );

        // claude-code: an in-window version WITHOUT its own archive resolves
        // to the right prior schema. 2.1.145 sits above the newest captured
        // change point (2.1.142) and below the next in-window version with an
        // archive, so it must resolve DOWN to 2.1.142.
        //
        // This used to probe 2.1.150, which has since rolled OUT of the nix
        // window (it now jumps from 2.1.149 to 2.1.221). Out-of-window
        // versions intentionally resolve to nothing so the matrices fail
        // closed with the recording diagnostic, hence the move to a version
        // that really is in-window and uncaptured.
        let dir = require_agent_archive_dir("claude-code", "2.1.145")
            .unwrap_or_else(|error| panic!("{error:#}; {}", log.hint()));
        log.record(format_args!("claude-code 2.1.145 -> {}", dir.display()));
        assert_eq!(
            dir.file_name().unwrap().to_string_lossy(),
            "2.1.142",
            "claude-code 2.1.145 (between change-points 2.1.142 and 2.1.152) must resolve to 2.1.142; {}",
            log.hint()
        );

        // opencode: likewise restored. The window rolled past every opencode
        // archive (1.18.12+ against a newest archive of 1.17.18) until
        // `just capture-agent-archive opencode 1.18.12` recorded the in-window
        // baseline; 1.18.20 is uncaptured and must resolve DOWN to it.
        let dir = require_agent_archive_dir("opencode", "1.18.20")
            .unwrap_or_else(|error| panic!("{error:#}; {}", log.hint()));
        log.record(format_args!("opencode 1.18.20 -> {}", dir.display()));
        assert_eq!(
            dir.file_name().unwrap().to_string_lossy(),
            "1.18.12",
            "opencode 1.18.20 is uncaptured and must resolve to the 1.18.12 baseline; {}",
            log.hint()
        );

        // The window order must be non-empty for a gated agent (sanity).
        assert!(
            !nix_window_order("claude-code").is_empty(),
            "{}",
            log.hint()
        );
    }

    /// The `nix/agent-versions.nix` window order for an agent, plus the scalar
    /// `<slug>-default` pin, keyed by the question-capability agent axis.
    ///
    /// Claude is the one agent whose nix attribute (`claude-code`) differs from
    /// its `software_key` (`claude`); every other key is identical. Spelled out
    /// here rather than guessed so a rename surfaces as the empty-window
    /// assertion below instead of silently skipping an agent.
    fn nix_window_key(agent: ah_scenario_format::agent_question::QuestionAgent) -> &'static str {
        use ah_scenario_format::agent_question::QuestionAgent;
        match agent {
            QuestionAgent::Claude => "claude-code",
            other => other.software_key(),
        }
    }

    /// EVERY version Agent Harbor can actually drive must map to a capability
    /// descriptor — the product ruling "all versions should have correctly
    /// mapped out capabilities", made durable.
    ///
    /// Without this the registry rots silently in one direction only. The
    /// fixture survey
    /// (`crates/llm-api-proxy/tests/capability_registry_fixtures.rs`) iterates
    /// the CAPTURED versions, so it can only check registry claims against
    /// archives that exist; it can never notice that a version AH installs has
    /// no descriptor at all. An unmapped version classifies as
    /// `UnknownAgentVersion`, and the proxy turns that into a scripted question
    /// that is never emitted — a scenario that proceeds as though it had never
    /// asked. Walking the real window from the authoritative pin file is the
    /// assertion that closes that direction, so the next window refresh cannot
    /// re-open the hole.
    #[test]
    fn every_in_window_agent_version_resolves_to_a_question_capability() {
        use acp_client_runs_scenario::version_matrix::nix_scalar_pin;
        use ah_scenario_format::agent_question::QuestionAgent;
        use ah_scenario_format::agent_question::capabilities::capability_for;

        let mut log =
            TestLog::new("every_in_window_agent_version_resolves_to_a_question_capability");
        let mut unmapped: Vec<String> = Vec::new();

        for &agent in QuestionAgent::ALL {
            let key = nix_window_key(agent);
            let mut window = nix_window_order(key);
            assert!(
                !window.is_empty(),
                "no `{key} = [ … ]` version window in nix/agent-versions.nix for {}; the \
                 registry cannot be checked against an agent whose window cannot be read \
                 (renamed attribute?); {}",
                agent.label(),
                log.hint()
            );
            // The installed default is the build the native-TUI and
            // real-agent tests actually drive, so it is checked explicitly
            // even though it is also a window member.
            let default_pin = nix_scalar_pin(&format!("{key}-default"))
                .unwrap_or_else(|error| panic!("{error:#}; {}", log.hint()));
            assert!(
                window.contains(&default_pin),
                "{key}-default = {default_pin:?} is not a member of the {key} window; {}",
                log.hint()
            );
            window.push(default_pin);

            for version in &window {
                match capability_for(agent, Some(version)) {
                    Some(capability) => log.record(format_args!(
                        "{key} {version} -> question_tool={:?}",
                        capability.question_tool
                    )),
                    None => unmapped.push(format!("{key} {version}")),
                }
            }
        }

        assert!(
            unmapped.is_empty(),
            "{} in-window agent version(s) resolve to NO capability descriptor \
             (`UnknownAgentVersion`), so a scripted agentQuestion would be silently dropped \
             for them: {unmapped:?}. Add or extend the governing entry in \
             crates/ah-scenario-format/src/agent_question/capabilities.rs — a \
             `VersionScope::From(<earliest in-window version>)` change point covers a whole \
             release line. {}",
            unmapped.len(),
            log.hint()
        );
    }

    /// The registry's version ordering must agree with the authoritative
    /// chronological order in `nix/agent-versions.nix`.
    ///
    /// `VersionScope::From` resolves a version to the newest change point at or
    /// below it, which is only the same thing the corpus does if "below" means
    /// the same thing in both places. The nix list order is the corpus order
    /// (`resolve_change_point` indexes into it directly), so this pins the
    /// registry's comparison against it for every shape the repo pins — amp's
    /// `0.0.<epoch>-g<sha>`, cursor's calendar ids, qwen's two-digit patches.
    #[test]
    fn real_window_order_matches_registry_version_ordering() {
        use ah_scenario_format::agent_question::QuestionAgent;
        use ah_scenario_format::agent_question::capabilities::version_at_or_above;

        for &agent in QuestionAgent::ALL {
            let key = nix_window_key(agent);
            let window = nix_window_order(key);
            assert!(!window.is_empty(), "no version window for {key}");
            for pair in window.windows(2) {
                let (earlier, later) = (&pair[0], &pair[1]);
                assert!(
                    version_at_or_above(later, earlier),
                    "nix window order says {key} {later} comes after {earlier}, but the \
                     capability registry's version ordering disagrees. `VersionScope::From` \
                     resolution would then pick the wrong change point. Fix \
                     `version_order_key` in \
                     crates/ah-scenario-format/src/agent_question/capabilities.rs, or the \
                     window list order."
                );
                assert!(
                    !version_at_or_above(earlier, later),
                    "{key} {earlier} must NOT resolve forward to the later change point \
                     {later}"
                );
            }
        }
    }
}

#[allow(dead_code)]
async fn run_claude_code_agreement_for_install(version: &str, install_dir: &str) -> Result<()> {
    let install_path = PathBuf::from(install_dir);
    let launch = resolve_agent_launch_in_install(&install_path, "claude")?;
    let archive_dir = agent_archive_dir_for("claude-code", version);
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "claude_code",
        scenario: "claude_code_all_events.yaml",
        software: AgentSoftware::Claude,
        agreement_basis: AgreementBasis::NativeFile,
        api_style: LlmApiStyle::Anthropic,
        proxy_agent_type: AgentType::ClaudeCode,
        agent_launch: Some(launch),
        agent_archive_dir: Some(archive_dir),
        agent_version: Some(version.to_string()),
    })
    .await
}

#[allow(dead_code)]
async fn run_codex_agreement_for_install(version: &str, install_dir: &str) -> Result<()> {
    let install_path = PathBuf::from(install_dir);
    let launch = resolve_agent_launch_in_install(&install_path, "codex")?;
    let archive_dir = agent_archive_dir_for("codex", version);
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "codex",
        scenario: "codex_all_events.yaml",
        software: AgentSoftware::Codex,
        agreement_basis: AgreementBasis::NativeFile,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::Codex,
        agent_launch: Some(launch),
        agent_archive_dir: Some(archive_dir),
        agent_version: Some(version.to_string()),
    })
    .await
}

#[allow(dead_code)]
async fn run_claude_code_agreement_via_which(env_var: &str) -> Result<()> {
    let test_name = ci_skip_tracker::current_test_name();
    let reason = format!(
        "[skip] {env_var} not set — session_file_agreement_claude_code matrix \
         degraded to a single `which::which(\"claude\")` fallback. Populate \
         AH_INSTALLED_CLAUDE_CODE_VERSIONS via the DIY / Nix dev shell (M2 / M3) \
         to run the full per-version matrix."
    );
    tracing::warn!(test = %test_name, reason = %reason, "M4 fallback");
    ci_skip_tracker::record_skipped_test(&test_name, &reason);
    assert!(
        which::which("claude").is_ok(),
        "claude required; install via nix develop, DIY sync, or comparable"
    );
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "claude_code",
        scenario: "claude_code_all_events.yaml",
        software: AgentSoftware::Claude,
        agreement_basis: AgreementBasis::NativeFile,
        api_style: LlmApiStyle::Anthropic,
        proxy_agent_type: AgentType::ClaudeCode,
        agent_launch: None,
        agent_archive_dir: None,
        agent_version: None,
    })
    .await
}

#[allow(dead_code)]
async fn run_codex_agreement_via_which(env_var: &str) -> Result<()> {
    let test_name = ci_skip_tracker::current_test_name();
    let reason = format!(
        "[skip] {env_var} not set — session_file_agreement_codex matrix \
         degraded to a single `which::which(\"codex\")` fallback. Populate \
         AH_INSTALLED_CODEX_VERSIONS via the DIY / Nix dev shell (M2 / M3) \
         to run the full per-version matrix."
    );
    tracing::warn!(test = %test_name, reason = %reason, "M4 fallback");
    ci_skip_tracker::record_skipped_test(&test_name, &reason);
    assert!(
        which::which("codex").is_ok(),
        "codex required; install via nix develop, DIY sync, or comparable"
    );
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "codex",
        scenario: "codex_all_events.yaml",
        software: AgentSoftware::Codex,
        agreement_basis: AgreementBasis::NativeFile,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::Codex,
        agent_launch: None,
        agent_archive_dir: None,
        agent_version: None,
    })
    .await
}

/// Session file / AHR agreement matrix for Claude Code — one sub-test per
/// version listed in `AH_INSTALLED_CLAUDE_CODE_VERSIONS`, or a single
/// `fallback` sub-test when the env var is unset. See `build.rs`. The
/// generated tests reach back through `super::` so no bulk import is
/// needed here.
mod session_file_agreement_claude_code {
    include!(concat!(env!("OUT_DIR"), "/claude_code_agreement_matrix.rs"));
}

/// Session file / AHR agreement matrix for Codex — one sub-test per
/// version listed in `AH_INSTALLED_CODEX_VERSIONS`, or a single
/// `fallback` sub-test when the env var is unset. See `build.rs`.
mod session_file_agreement_codex {
    include!(concat!(env!("OUT_DIR"), "/codex_agreement_matrix.rs"));
}

/// Session file / AHR agreement for OpenCode — one sub-test per installed
/// version (`AH_INSTALLED_OPENCODE_VERSIONS`), pinning the build via
/// `AH_OPENCODE_BINARY`, or a single `fallback` sub-test resolving `opencode`
/// via PATH when the env var is unset. See `build.rs`.
#[allow(dead_code)]
async fn run_opencode_agreement_for_install(version: &str, install_dir: &str) -> Result<()> {
    let install_path = PathBuf::from(install_dir);
    let launch = resolve_agent_launch_in_install(&install_path, "opencode")?;
    let archive_dir = agent_archive_dir_for("opencode", version);
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "opencode",
        scenario: "opencode_all_events.yaml",
        software: AgentSoftware::Opencode,
        agreement_basis: AgreementBasis::NativeFile,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::OpenCode,
        agent_launch: Some(launch),
        agent_archive_dir: Some(archive_dir),
        agent_version: Some(version.to_string()),
    })
    .await
}

#[allow(dead_code)]
async fn run_opencode_agreement_via_which(env_var: &str) -> Result<()> {
    ci_skip_tracker::skip_if_env_set!(
        "AH_TEST_OPENCODE_INCOMPATIBLE",
        "OpenCode binary is incompatible with this host (runner pre-flight)"
    );
    let test_name = ci_skip_tracker::current_test_name();
    let reason = format!(
        "[skip] {env_var} not set — session_file_agreement_opencode matrix \
         degraded to a single `which::which(\"opencode\")` fallback. Populate \
         AH_INSTALLED_OPENCODE_VERSIONS (build .#agentVersionMatrix and export \
         it) to run the full per-version matrix."
    );
    tracing::warn!(test = %test_name, reason = %reason, "M4x fallback");
    ci_skip_tracker::record_skipped_test(&test_name, &reason);
    assert!(
        which::which("opencode").is_ok(),
        "opencode required; install via nix develop or comparable"
    );
    run_session_file_ahr_agreement(AgreementTestConfig::new_unversioned(
        "opencode",
        "opencode_all_events.yaml",
        AgentSoftware::Opencode,
        LlmApiStyle::OpenAi,
        AgentType::OpenCode,
    ))
    .await
}

mod session_file_agreement_opencode {
    include!(concat!(env!("OUT_DIR"), "/opencode_agreement_matrix.rs"));
}

/// Session file / AHR agreement for Goose — one sub-test per installed version
/// (`AH_INSTALLED_GOOSE_VERSIONS`), pinning the build via `AH_GOOSE_BINARY`, or
/// a single `fallback` sub-test resolving `goose` via PATH when the env var is
/// unset. See `build.rs`.
#[allow(dead_code)]
async fn run_goose_agreement_for_install(version: &str, install_dir: &str) -> Result<()> {
    let install_path = PathBuf::from(install_dir);
    let launch = resolve_agent_launch_in_install(&install_path, "goose")?;
    let archive_dir = agent_archive_dir_for("goose", version);
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "goose",
        scenario: "goose_all_events.yaml",
        software: AgentSoftware::Goose,
        agreement_basis: AgreementBasis::NativeFile,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::Goose,
        agent_launch: Some(launch),
        agent_archive_dir: Some(archive_dir),
        agent_version: Some(version.to_string()),
    })
    .await
}

#[allow(dead_code)]
async fn run_goose_agreement_via_which(env_var: &str) -> Result<()> {
    let test_name = ci_skip_tracker::current_test_name();
    let reason = format!(
        "[skip] {env_var} not set — session_file_agreement_goose matrix \
         degraded to a single `which::which(\"goose\")` fallback. Populate \
         AH_INSTALLED_GOOSE_VERSIONS (build .#agentVersionMatrix and export \
         it) to run the full per-version matrix."
    );
    tracing::warn!(test = %test_name, reason = %reason, "M3 fallback");
    ci_skip_tracker::record_skipped_test(&test_name, &reason);
    assert!(
        which::which("goose").is_ok(),
        "goose required; install via nix develop or comparable"
    );
    run_session_file_ahr_agreement(AgreementTestConfig::new_unversioned(
        "goose",
        "goose_all_events.yaml",
        AgentSoftware::Goose,
        LlmApiStyle::OpenAi,
        AgentType::Goose,
    ))
    .await
}

mod session_file_agreement_goose {
    include!(concat!(env!("OUT_DIR"), "/goose_agreement_matrix.rs"));
}

/// Session file / AHR agreement for Gemini — one sub-test per installed version
/// (`AH_INSTALLED_GEMINI_VERSIONS`), pinning the build via `AH_GEMINI_BINARY`, or
/// a single `fallback` sub-test resolving `gemini` via PATH when the env var is
/// unset. See `build.rs`.
///
/// Gemini uses the `ScenarioExpectation` agreement basis (M4): it has no
/// recoverable native session-event file (its `~/.gemini/tmp/**/logs.json`
/// records only user messages — `MessageSenderType` only defines `USER` — and it
/// otherwise only tars its whole state dir), so the comprehensive scenario's
/// declared tool calls + user messages are the contract the real agent's AHR
/// stream must reproduce.
#[allow(dead_code)]
async fn run_gemini_agreement_for_install(version: &str, install_dir: &str) -> Result<()> {
    let install_path = PathBuf::from(install_dir);
    let launch = resolve_agent_launch_in_install(&install_path, "gemini")?;
    let archive_dir = agent_archive_dir_for("gemini", version);
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "gemini",
        scenario: "gemini_all_events.yaml",
        software: AgentSoftware::Gemini,
        agreement_basis: AgreementBasis::ScenarioExpectation,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::Gemini,
        agent_launch: Some(launch),
        agent_archive_dir: Some(archive_dir),
        agent_version: Some(version.to_string()),
    })
    .await
}

#[allow(dead_code)]
async fn run_gemini_agreement_via_which(env_var: &str) -> Result<()> {
    let test_name = ci_skip_tracker::current_test_name();
    let reason = format!(
        "[skip] {env_var} not set — session_file_agreement_gemini matrix \
         degraded to a single `which::which(\"gemini\")` fallback. Populate \
         AH_INSTALLED_GEMINI_VERSIONS (build .#agentVersionMatrix and export \
         it) to run the full per-version matrix."
    );
    tracing::warn!(test = %test_name, reason = %reason, "M4 fallback");
    ci_skip_tracker::record_skipped_test(&test_name, &reason);
    assert!(
        which::which("gemini").is_ok(),
        "gemini required; install via nix develop or comparable"
    );
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "gemini",
        scenario: "gemini_all_events.yaml",
        software: AgentSoftware::Gemini,
        agreement_basis: AgreementBasis::ScenarioExpectation,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::Gemini,
        agent_launch: None,
        agent_archive_dir: None,
        agent_version: None,
    })
    .await
}

mod session_file_agreement_gemini {
    include!(concat!(env!("OUT_DIR"), "/gemini_agreement_matrix.rs"));
}

/// Session file / AHR agreement for Qwen — one sub-test per installed version
/// (`AH_INSTALLED_QWEN_VERSIONS`), pinning the build via `AH_QWEN_BINARY`, or a
/// single `fallback` sub-test resolving `qwen` via PATH when the env var is
/// unset. See `build.rs`.
///
/// Qwen Code is a Gemini CLI fork and, like Gemini, uses the `ScenarioExpectation`
/// agreement basis (M5): it has no recoverable native session-event file (it only
/// tars its whole `~/.qwen` state dir), so the comprehensive scenario's declared
/// tool calls + user messages are the contract the real agent's AHR stream must
/// reproduce. Unlike Gemini (native `generateContent`), qwen-code speaks the
/// OpenAI chat-completions wire (Alibaba DashScope), so the proxy broadcasts its
/// tool calls through the generic OpenAI-chat expected-event path that feeds the
/// proxy -> AHR tool-event bridge.
#[allow(dead_code)]
async fn run_qwen_agreement_for_install(version: &str, install_dir: &str) -> Result<()> {
    let install_path = PathBuf::from(install_dir);
    let launch = resolve_agent_launch_in_install(&install_path, "qwen")?;
    let archive_dir = agent_archive_dir_for("qwen", version);
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "qwen",
        scenario: "qwen_all_events.yaml",
        software: AgentSoftware::Qwen,
        agreement_basis: AgreementBasis::ScenarioExpectation,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::Qwen,
        agent_launch: Some(launch),
        agent_archive_dir: Some(archive_dir),
        agent_version: Some(version.to_string()),
    })
    .await
}

#[allow(dead_code)]
async fn run_qwen_agreement_via_which(env_var: &str) -> Result<()> {
    let test_name = ci_skip_tracker::current_test_name();
    let reason = format!(
        "[skip] {env_var} not set — session_file_agreement_qwen matrix \
         degraded to a single `which::which(\"qwen\")` fallback. Populate \
         AH_INSTALLED_QWEN_VERSIONS (build .#agentVersionMatrix and export \
         it) to run the full per-version matrix."
    );
    tracing::warn!(test = %test_name, reason = %reason, "M5 fallback");
    ci_skip_tracker::record_skipped_test(&test_name, &reason);
    assert!(
        which::which("qwen").is_ok(),
        "qwen required; install via nix develop or comparable"
    );
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "qwen",
        scenario: "qwen_all_events.yaml",
        software: AgentSoftware::Qwen,
        agreement_basis: AgreementBasis::ScenarioExpectation,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::Qwen,
        agent_launch: None,
        agent_archive_dir: None,
        agent_version: None,
    })
    .await
}

mod session_file_agreement_qwen {
    include!(concat!(env!("OUT_DIR"), "/qwen_agreement_matrix.rs"));
}

/// Session file / AHR agreement for Copilot — one sub-test per installed version
/// (`AH_INSTALLED_COPILOT_VERSIONS`), pinning the build via `AH_COPILOT_BINARY`,
/// or a single `fallback` sub-test resolving `copilot` via PATH when the env var
/// is unset. See `build.rs`.
///
/// GitHub Copilot CLI uses the `ScenarioExpectation` agreement basis (M6,
/// reusing M4): it has no recoverable native session-event file (it only tars its
/// whole `~/.copilot` state dir), so the comprehensive scenario's declared tool
/// calls + user messages are the contract the real agent's AHR stream must
/// reproduce. Copilot BYOK speaks the OpenAI chat-completions wire
/// (`COPILOT_PROVIDER_BASE_URL` + `COPILOT_PROVIDER_TYPE=openai`), so — exactly
/// like qwen — the mock proxy serves it via the OpenAI-chat handler and
/// broadcasts each scripted tool call through the generic OpenAI-chat
/// expected-event path that feeds the proxy -> AHR tool-event bridge. No
/// copilot-specific proxy broadcast code is required.
#[allow(dead_code)]
async fn run_copilot_agreement_for_install(version: &str, install_dir: &str) -> Result<()> {
    let install_path = PathBuf::from(install_dir);
    let launch = resolve_agent_launch_in_install(&install_path, "copilot")?;
    let archive_dir = agent_archive_dir_for("copilot", version);
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "copilot",
        scenario: "copilot_all_events.yaml",
        software: AgentSoftware::Copilot,
        agreement_basis: AgreementBasis::ScenarioExpectation,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::Copilot,
        agent_launch: Some(launch),
        agent_archive_dir: Some(archive_dir),
        agent_version: Some(version.to_string()),
    })
    .await
}

#[allow(dead_code)]
async fn run_copilot_agreement_via_which(env_var: &str) -> Result<()> {
    let test_name = ci_skip_tracker::current_test_name();
    let reason = format!(
        "[skip] {env_var} not set — session_file_agreement_copilot matrix \
         degraded to a single `which::which(\"copilot\")` fallback. Populate \
         AH_INSTALLED_COPILOT_VERSIONS (build .#agentVersionMatrix and export \
         it) to run the full per-version matrix."
    );
    tracing::warn!(test = %test_name, reason = %reason, "M6 fallback");
    ci_skip_tracker::record_skipped_test(&test_name, &reason);
    assert!(
        which::which("copilot").is_ok(),
        "copilot required; install via nix develop or comparable"
    );
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "copilot",
        scenario: "copilot_all_events.yaml",
        software: AgentSoftware::Copilot,
        agreement_basis: AgreementBasis::ScenarioExpectation,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::Copilot,
        agent_launch: None,
        agent_archive_dir: None,
        agent_version: None,
    })
    .await
}

mod session_file_agreement_copilot {
    include!(concat!(env!("OUT_DIR"), "/copilot_agreement_matrix.rs"));
}

/// Session file / AHR agreement for amp (Sourcegraph Amp) — one sub-test per
/// installed version (`AH_INSTALLED_AMP_VERSIONS`), pinning the build via
/// `AH_AMP_BINARY`, or a single `fallback` sub-test resolving `amp` via PATH
/// when the env var is unset. See `build.rs`.
///
/// amp is a NON-ACP agent with no recoverable native session file, so — like
/// copilot/gemini/qwen — it uses the `ScenarioExpectation` agreement basis: the
/// mock proxy broadcasts each scripted tool call through the proxy -> AHR
/// tool-event bridge and the test asserts the AHR reproduces the comprehensive
/// scenario's tool sequence + user messages. No amp-specific proxy broadcast
/// code is required (`initialize_amp_tools` in the proxy already maps amp's
/// tool schema).
#[allow(dead_code)]
async fn run_amp_agreement_for_install(version: &str, install_dir: &str) -> Result<()> {
    let install_path = PathBuf::from(install_dir);
    let launch = resolve_agent_launch_in_install(&install_path, "amp")?;
    let archive_dir = agent_archive_dir_for("amp", version);
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "amp",
        scenario: "amp_all_events.yaml",
        software: AgentSoftware::Amp,
        agreement_basis: AgreementBasis::ScenarioExpectation,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::Amp,
        agent_launch: Some(launch),
        agent_archive_dir: Some(archive_dir),
        agent_version: Some(version.to_string()),
    })
    .await
}

#[allow(dead_code)]
async fn run_amp_agreement_via_which(env_var: &str) -> Result<()> {
    let test_name = ci_skip_tracker::current_test_name();
    let reason = format!(
        "[skip] {env_var} not set — session_file_agreement_amp matrix \
         degraded to a single `which::which(\"amp\")` fallback. Populate \
         AH_INSTALLED_AMP_VERSIONS (build .#agentVersionMatrix and export \
         it) to run the full per-version matrix."
    );
    tracing::warn!(test = %test_name, reason = %reason, "amp fallback");
    ci_skip_tracker::record_skipped_test(&test_name, &reason);
    assert!(
        which::which("amp").is_ok(),
        "amp required; install via nix develop or comparable"
    );
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "amp",
        scenario: "amp_all_events.yaml",
        software: AgentSoftware::Amp,
        agreement_basis: AgreementBasis::ScenarioExpectation,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::Amp,
        agent_launch: None,
        agent_archive_dir: None,
        agent_version: None,
    })
    .await
}

mod session_file_agreement_amp {
    include!(concat!(env!("OUT_DIR"), "/amp_agreement_matrix.rs"));
}

/// Session file / AHR agreement for Cursor (Cursor CLI / `cursor-agent`) — one
/// sub-test per installed version (`AH_INSTALLED_CURSOR_VERSIONS`), pinning the
/// build via `AH_CURSOR_BINARY`, or a single `fallback` sub-test resolving
/// `cursor-agent` via PATH when the env var is unset. See `build.rs`.
///
/// Cursor is a NON-ACP native agent with no recoverable native session file, so
/// — like copilot/gemini/qwen/amp — it uses the `ScenarioExpectation` agreement
/// basis: the mock proxy's `cursor_proto` backend broadcasts each served
/// AgentService Write through the proxy → AHR tool-event bridge and the test
/// asserts the AHR reproduces the scenario's tool sequence + user messages.
///
/// Cursor is UNIQUE among the ScenarioExpectation agents in HOW it reaches the
/// mock: it speaks Cursor's own Connect/protobuf wire (not an OpenAI/Anthropic
/// HTTP surface) and ignores base-URL overrides, so `run_session_file_ahr_agreement`
/// engages the transparent connect-redirect MITM (`AH_REQUEST_CAPTURE` + routes +
/// per-session CA) on the REST direct-launcher path — see the cursor block there.
///
/// ARCHIVE MODEL: cursor emits NO OpenAI/Anthropic-shaped `tools` request on the
/// wire (its tool schema is client-side), so it CANNOT produce a request archive
/// the way amp/copilot do. It is therefore EXEMPT from the request-archive
/// coverage gate (`scripts/check-agent-archive-coverage.py`) and pinned with
/// `agent_archive_dir: None` (the M4 archive-existence pre-check is skipped). Its
/// agreement is asserted via ScenarioExpectation + the proxy→AHR broadcast, not a
/// wire-logged tools request.
#[allow(dead_code)]
async fn run_cursor_agreement_for_install(version: &str, install_dir: &str) -> Result<()> {
    let install_path = PathBuf::from(install_dir);
    let launch = resolve_agent_launch_in_install(&install_path, "cursor-agent")?;
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "cursor",
        scenario: "cursor_cli_all_events.yaml",
        software: AgentSoftware::CursorCli,
        agreement_basis: AgreementBasis::ScenarioExpectation,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::Cursor,
        agent_launch: Some(launch),
        // Cursor is EXEMPT from the request-archive coverage gate (client-side
        // tool schema; no wire-logged tools request). No archive to locate.
        agent_archive_dir: None,
        agent_version: Some(version.to_string()),
    })
    .await
}

#[allow(dead_code)]
async fn run_cursor_agreement_via_which(env_var: &str) -> Result<()> {
    let test_name = ci_skip_tracker::current_test_name();
    let reason = format!(
        "[skip] {env_var} not set — session_file_agreement_cursor matrix \
         degraded to a single `which::which(\"cursor-agent\")` fallback. Populate \
         AH_INSTALLED_CURSOR_VERSIONS (build .#agentVersionMatrix and export \
         it) to run the full per-version matrix."
    );
    tracing::warn!(test = %test_name, reason = %reason, "cursor fallback");
    ci_skip_tracker::record_skipped_test(&test_name, &reason);

    // Cursor ships NO Windows build of `cursor-agent`: the vendor install
    // script (cursor.com/install) hard-rejects anything but linux/darwin with
    // "Unsupported operating system", and `nix/agent-versions.nix`'s
    // `cursor-sha256` table accordingly carries only linux-x64/arm64 and
    // darwin-x64/arm64 — there is no win32 key to add a checksum for. This is
    // therefore a prerequisite that CANNOT be provisioned here, not one that is
    // merely missing, so record it and stop.
    //
    // The gate is deliberately the PLATFORM, not the binary: using
    // `skip_if_binary_unavailable!` would also silently skip on linux/darwin
    // whenever cursor-agent simply had not been installed, which is exactly the
    // case that must stay a hard failure. Cursor is the only agent in this
    // matrix with no Windows distribution; every sibling arm keeps its assert.
    if cfg!(windows) {
        ci_skip_tracker::skip!(
            "cursor-agent has no Windows build (cursor.com/install supports only \
             linux/darwin), so the cursor agreement matrix cannot run on this \
             platform. Runs unskipped on linux/darwin."
        );
    }

    assert!(
        which::which("cursor-agent").is_ok(),
        "cursor-agent required; install via nix develop or comparable"
    );
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "cursor",
        scenario: "cursor_cli_all_events.yaml",
        software: AgentSoftware::CursorCli,
        agreement_basis: AgreementBasis::ScenarioExpectation,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::Cursor,
        agent_launch: None,
        agent_archive_dir: None,
        agent_version: None,
    })
    .await
}

mod session_file_agreement_cursor {
    include!(concat!(env!("OUT_DIR"), "/cursor_agreement_matrix.rs"));
}

/// Session file / AHR agreement for Grok (xAI) — one sub-test per installed
/// version (`AH_INSTALLED_GROK_VERSIONS`), pinning the build via `AH_GROK_BINARY`,
/// or a single `fallback` sub-test resolving `grok` via PATH when the env var is
/// unset. See `build.rs`.
///
/// Grok has a recoverable native session-event file
/// (`$AH_HOME/agents/grok/.grok/sessions/<encoded-cwd>/<uuid>/chat_history.jsonl`),
/// so it uses the `NativeFile` agreement basis like opencode/goose: the real
/// agent's chat_history is parsed via `GrokSessionWatcher` and compared against
/// the recorded AHR stream. Grok speaks the OpenAI chat-completions wire, so the
/// mock proxy serves it via the OpenAI-chat handler.
///
/// Runs the real Grok binary through the REST direct-launcher path, captures both
/// `chat_history.jsonl` and AHR events, and verifies structural agreement.
#[allow(dead_code)]
async fn run_grok_agreement_for_install(version: &str, install_dir: &str) -> Result<()> {
    let install_path = PathBuf::from(install_dir);
    let launch = resolve_agent_launch_in_install(&install_path, "grok")?;
    let archive_dir = agent_archive_dir_for("grok", version);
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "grok",
        scenario: "grok_all_events.yaml",
        software: AgentSoftware::Grok,
        agreement_basis: AgreementBasis::NativeFile,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::Grok,
        agent_launch: Some(launch),
        agent_archive_dir: Some(archive_dir),
        agent_version: Some(version.to_string()),
    })
    .await
}

#[allow(dead_code)]
async fn run_grok_agreement_via_which(env_var: &str) -> Result<()> {
    let test_name = ci_skip_tracker::current_test_name();
    let reason = format!(
        "[skip] {env_var} not set — session_file_agreement_grok matrix \
         degraded to a single `which::which(\"grok\")` fallback. Populate \
         AH_INSTALLED_GROK_VERSIONS (build .#agentVersionMatrix and export \
         it) to run the full per-version matrix."
    );
    tracing::warn!(test = %test_name, reason = %reason, "grok fallback");
    ci_skip_tracker::record_skipped_test(&test_name, &reason);
    assert!(
        which::which("grok").is_ok(),
        "grok required; install via nix develop or comparable"
    );
    run_session_file_ahr_agreement(AgreementTestConfig::new_unversioned(
        "grok",
        "grok_all_events.yaml",
        AgentSoftware::Grok,
        LlmApiStyle::OpenAi,
        AgentType::Grok,
    ))
    .await
}

mod session_file_agreement_grok {
    include!(concat!(env!("OUT_DIR"), "/grok_agreement_matrix.rs"));
}
