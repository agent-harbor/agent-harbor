// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent execution engine for spawning and managing agent processes
//!
//! This module provides the core functionality for spawning agent processes.
//! It is used by both REST server and local task managers for basic agent execution.

use ah_domain_types::{AgentSoftware, WorkingCopyMode, redact_cli_args_for_diagnostics};
use ah_local_db::Database;
use anyhow::Result;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tracing::{error, info, warn};

mod process;
pub use process::{
    AgentProcessHandle, ContainedCommand, ContainedOutcome, RunnerPlacement, SpawnObserver,
    SpawnedRoot, UserUnitRunner,
};

const AGENT_PROCESS_OUTPUT_TAIL_BYTES: usize = 8192;
const AGENT_PROCESS_OUTPUT_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// File name of a session's byte-perfect PTY recording inside its recording
/// directory: `<recordings_dir>/<session_id>/recording.ahr`.
///
/// This is one half of a session's recording directory; the other is
/// `events.ahr`, the structured agent-event stream the daemon owns
/// (`ah_rest_server::ahr_events`). Both are named in `specs/Local-Mode.md` §3.4
/// and `specs/ah-agent-record.md`. The two files stay separate because each has
/// its own single writer — `events.ahr` is appended by the daemon across
/// processes under an advisory lock, while `recording.ahr` is created and held
/// open by one recorder — and `AhrWriter` seeks to the end once at open rather
/// than using `O_APPEND`, so a second long-lived writer on one file would
/// overwrite the other's blocks.
///
/// Shared so the writer (the direct-launcher recorder) and the readers
/// (`AgentExecutor::find_recording_for_session`,
/// `ah_rest_server::handlers::recording_rpc`) cannot drift apart: a mismatch
/// silently orphans the terminal stream instead of failing loudly.
pub const SESSION_RECORDING_AHR_FILE_NAME: &str = "recording.ahr";

/// Configuration for agent execution
#[derive(Debug, Clone)]
pub struct AgentExecutionConfig {
    /// Optional config file to pass to agent commands
    pub config_file: Option<String>,
    /// Optional MCP config file path to pass to agent commands
    pub mcp_config_path: Option<String>,
    /// Whether recording is disabled (e.g., when fs-snapshots is set to disable)
    pub recording_disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProcessOutcome {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub stdout_tail: Option<String>,
    pub stderr_tail: Option<String>,
}

impl AgentProcessOutcome {
    pub fn success(exit_code: Option<i32>) -> Self {
        Self {
            success: true,
            exit_code,
            error: None,
            stdout_tail: None,
            stderr_tail: None,
        }
    }

    pub fn failure(exit_code: Option<i32>, error: impl Into<String>) -> Self {
        Self {
            success: false,
            exit_code,
            error: Some(error.into()),
            stdout_tail: None,
            stderr_tail: None,
        }
    }

    pub fn with_output_tails(
        mut self,
        stdout_tail: Option<String>,
        stderr_tail: Option<String>,
    ) -> Self {
        self.stdout_tail = stdout_tail;
        self.stderr_tail = stderr_tail;
        self
    }

    pub fn description(&self) -> String {
        match (&self.error, self.exit_code) {
            (Some(error), Some(code)) => format!("{error} (exit code {code})"),
            (Some(error), None) => error.clone(),
            (None, Some(code)) => format!("process exited with code {code}"),
            (None, None) => "process exited without an exit code".to_string(),
        }
    }

    pub fn output_tail_summary(&self) -> Option<String> {
        let mut sections = Vec::new();
        if let Some(stdout) = non_empty_output_tail(self.stdout_tail.as_deref()) {
            sections.push(format!(
                "stdout tail (last {AGENT_PROCESS_OUTPUT_TAIL_BYTES} bytes):\n{stdout}"
            ));
        }
        if let Some(stderr) = non_empty_output_tail(self.stderr_tail.as_deref()) {
            sections.push(format!(
                "stderr tail (last {AGENT_PROCESS_OUTPUT_TAIL_BYTES} bytes):\n{stderr}"
            ));
        }
        (!sections.is_empty()).then(|| sections.join("\n\n"))
    }
}

fn non_empty_output_tail(tail: Option<&str>) -> Option<&str> {
    tail.map(str::trim).filter(|tail| !tail.is_empty())
}

fn append_output_tail(tail: &mut Vec<u8>, chunk: &[u8], limit: usize) {
    if limit == 0 || chunk.is_empty() {
        return;
    }

    if chunk.len() >= limit {
        tail.clear();
        tail.extend_from_slice(&chunk[chunk.len() - limit..]);
        return;
    }

    let overflow = tail.len().saturating_add(chunk.len()).saturating_sub(limit);
    if overflow > 0 {
        tail.drain(0..overflow);
    }
    tail.extend_from_slice(chunk);
}

async fn capture_output_tail<R>(mut reader: R) -> Vec<u8>
where
    R: AsyncRead + Unpin,
{
    let mut tail = Vec::new();
    let mut buffer = [0_u8; 4096];

    loop {
        match reader.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => {
                append_output_tail(&mut tail, &buffer[..read], AGENT_PROCESS_OUTPUT_TAIL_BYTES)
            }
            Err(err) => {
                warn!(error = %err, "Failed to read agent process output tail");
                break;
            }
        }
    }

    tail
}

fn output_tail_to_string(bytes: Vec<u8>) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let output = String::from_utf8_lossy(&bytes).trim_end_matches(['\r', '\n']).to_string();
    (!output.trim().is_empty()).then_some(output)
}

/// Agent executor for spawning and managing agent processes
#[derive(Debug)]
pub struct AgentExecutor {
    config: std::sync::Mutex<AgentExecutionConfig>,
}

#[derive(Debug)]
pub struct AgentCommandContext<'a> {
    pub session_id: &'a str,
    pub cwd: Option<&'a Path>,
    pub snapshot_id: Option<String>,
    pub task_manager_socket_path: Option<&'a str>,
    pub session_socket_path: Option<&'a Path>,
}

fn normalize_model_id_for_launch(model_id: &str) -> &str {
    let trimmed = model_id.trim();
    trimmed.strip_prefix("openai/").unwrap_or(trimmed)
}

fn env_override<'a>(env_vars: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env_vars
        .iter()
        .rev()
        .find_map(|(name, value)| (name == key && !value.is_empty()).then_some(value.as_str()))
}

fn recorder_metadata_args_from_env(env_vars: &[(String, String)]) -> Vec<String> {
    const RECORDER_METADATA_ENV_TO_ARG: &[(&str, &str)] = &[
        ("AH_RECORD_TASK_PROMPT", "--task-prompt"),
        ("AH_RECORD_WORKSPACE_PROVIDER", "--workspace-provider"),
        ("AH_RECORD_REMOTE_STARTING_POINT", "--remote-starting-point"),
    ];

    let mut args = Vec::new();
    for (env_key, arg_name) in RECORDER_METADATA_ENV_TO_ARG {
        if let Some(value) = env_vars.iter().rev().find_map(|(name, value)| {
            let value = value.trim();
            (name == env_key && !value.is_empty()).then(|| value.to_string())
        }) {
            args.push((*arg_name).to_string());
            args.push(value);
        }
    }
    args
}

/// Splice `extra` into the **outer** `ah agent record` portion of a recorded
/// launch, before the `--` that introduces the inner agent command.
///
/// A no-op when there is no separator, which is a launch that is not being
/// recorded: there is no outer recorder to tell.
fn insert_outer_recorder_args(args: &mut Vec<String>, extra: Vec<String>) {
    if extra.is_empty() {
        return;
    }
    if let Some(separator) = args.iter().position(|arg| arg == "--") {
        args.splice(separator..separator, extra);
    }
}

fn insert_outer_recorder_metadata_args(args: &mut Vec<String>, env_vars: &[(String, String)]) {
    insert_outer_recorder_args(args, recorder_metadata_args_from_env(env_vars));
}

/// The hidden flag a parent hands its resolved sandbox spec to the agent
/// process with (`specs/CLI/sandbox.md`, `--resolved-sandbox-spec`).
pub const RESOLVED_SANDBOX_SPEC_FLAG: &str = "--resolved-sandbox-spec";

/// The built-in profile a caller that needs the host names
/// (`TaskLaunchParams::sandbox_profile`); its agent gets `--no-sandbox`.
pub const DISABLED_SANDBOX_PROFILE: &str = "disabled";

/// The file a session's resolved sandbox spec is written to: inside the
/// session directory (`{base}/recordings/{session_id}/`, `specs/Local-Mode.md`
/// §3.4), so it lives and is cleaned up with the session.
pub fn resolved_sandbox_spec_path(session_id: &str) -> Result<PathBuf, String> {
    if session_id.is_empty()
        || session_id.contains(['/', '\\'])
        || session_id == "."
        || session_id == ".."
    {
        return Err(format!(
            "{session_id:?} is not a session id a directory can be named after"
        ));
    }
    let base = AgentExecutor::get_recordings_dir().map_err(|error| error.to_string())?;
    Ok(base.join(session_id).join("sandbox-spec.json"))
}

/// Write `spec` (its RFC 8785 canonical JSON form) where
/// [`resolved_sandbox_spec_path`] names it, readable by its owner only, and
/// return the path.
fn write_resolved_sandbox_spec(
    spec: &ah_domain_types::sandbox::SandboxSpec,
    session_id: &str,
) -> Result<PathBuf, String> {
    let path = resolved_sandbox_spec_path(session_id)?;
    let fail = |error: std::io::Error| {
        format!(
            "cannot write the resolved sandbox spec to {}: {error}",
            path.display()
        )
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    use std::io::Write as _;
    let mut file = options.open(&path).map_err(fail)?;
    file.write_all(spec.canonical_json().as_bytes()).map_err(fail)?;
    file.sync_all().map_err(fail)?;
    Ok(path)
}

/// The one place an agent launcher's final command line is assembled:
/// [`AgentExecutor::get_agent_command`], the sandbox/extra arguments, and the
/// recorder output-path and native-home rewrites. Both the real spawn and the
/// supervision capsule projection call it, so they cannot disagree.
#[allow(clippy::too_many_arguments)]
fn assemble_launch_command(
    config_file: Option<String>,
    mcp_config_path: Option<String>,
    session_id: &str,
    agent_type: &str,
    model: &str,
    prompt: &str,
    working_copy_mode: WorkingCopyMode,
    cwd: Option<&Path>,
    snapshot_id: Option<String>,
    task_manager_socket_path: Option<&Path>,
    session_socket_path: Option<&Path>,
    env_vars: &[(String, String)],
    extra_cli_args: Vec<String>,
    headless: bool,
) -> Result<Vec<String>, String> {
    // A temporary executor only to reach the shared command builder.
    let temp_executor = AgentExecutor::new(AgentExecutionConfig {
        config_file,
        mcp_config_path,
        recording_disabled: false, // Not relevant for temp executor
    });
    let with_recording = true;
    let mut command_args = temp_executor.get_agent_command(
        session_id,
        agent_type,
        model,
        prompt,
        working_copy_mode,
        None, // fs_snapshots: default None for backwards compatibility
        cwd,
        snapshot_id,
        with_recording,
        with_recording, // persist only when recording is enabled
        task_manager_socket_path.map(|p| p.to_string_lossy().to_string()).as_deref(),
        session_socket_path,
        headless, // Pass through headless flag for REST API execution without TTY
    )?;

    // Append extra CLI arguments (e.g., sandbox configuration args).
    //
    // `get_agent_command` selects no sandbox profile, so the launcher's own
    // resolver picks one: the caller's `--no-sandbox` (a session that needs
    // the host), `--sandbox-profile`, or nothing (the default, `local`;
    // `specs/CLI/sandbox.md` § Sandbox Profile Selection and Shared Flags).
    // `__enable_sandbox` is a REST/launch-envelope marker for "a sandbox was
    // asked for"; with no `--no-sandbox` baseline left to remove it says
    // nothing the launcher's default does not, and is dropped.
    //
    // Two sources can speak here: the session's own request and its task's
    // launch envelope. A session that asks for a sandbox keeps it over an
    // envelope whose sandbox is off, as it did when the envelope's off was
    // the baseline's `--no-sandbox`; `--no-sandbox` from both is said once
    // (the selection flags refuse a repeat).
    if !extra_cli_args.is_empty() {
        let requests_a_sandbox = extra_cli_args.iter().any(|a| {
            a == "__enable_sandbox"
                || a == "--sandbox"
                || a.starts_with("--sandbox=")
                || a == "--sandbox-profile"
                || a == RESOLVED_SANDBOX_SPEC_FLAG
        });
        let mut no_sandbox_said = requests_a_sandbox;
        let filtered: Vec<String> = extra_cli_args
            .into_iter()
            .filter(|a| a != "__enable_sandbox")
            .filter(|a| {
                if a != "--no-sandbox" {
                    return true;
                }
                !std::mem::replace(&mut no_sandbox_said, true)
            })
            .collect();
        if !filtered.is_empty() {
            let redacted = redact_cli_args_for_diagnostics(&filtered);
            info!(
                extra_args_count = filtered.len(),
                extra_args = %redacted.join(" "),
                "Appending extra CLI arguments to agent command"
            );
            command_args.extend(filtered);
        }
    }

    if let Some(recording_path) = recording_path_from_agent_env(env_vars, session_id) {
        if rewrite_out_file_arg(&mut command_args, &recording_path) {
            info!(
                session_id = %session_id,
                out_file = %recording_path.display(),
                "Using AH_HOME override for agent recording path"
            );
        }
    }
    insert_outer_recorder_native_home_args(&mut command_args, env_vars);
    Ok(command_args)
}

/// Native-session location overrides that the outer recorder must see as
/// explicit child configuration. Passing only these non-secret paths through
/// `--env` lets the recorder distinguish task-scoped homes from unrelated
/// ambient agent state without exposing arbitrary launch credentials in argv.
fn insert_outer_recorder_native_home_args(args: &mut Vec<String>, env_vars: &[(String, String)]) {
    const NATIVE_HOME_ENV_KEYS: &[&str] = &[
        "AH_HOME",
        "HOME",
        "USERPROFILE",
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
        "XDG_DATA_HOME",
        "GROK_HOME",
        "GEMINI_DIR",
    ];

    let mut native_home_args = Vec::new();
    for key in NATIVE_HOME_ENV_KEYS {
        if let Some(value) = env_vars.iter().rev().find_map(|(name, value)| {
            (name == key && !value.trim().is_empty()).then(|| value.clone())
        }) {
            native_home_args.push("--env".to_string());
            native_home_args.push(format!("{key}={value}"));
        }
    }
    if native_home_args.is_empty() {
        return;
    }

    if let Some(separator) = args.iter().position(|arg| arg == "--") {
        args.splice(separator..separator, native_home_args);
    }
}

fn recording_path_from_agent_env(
    env_vars: &[(String, String)],
    session_id: &str,
) -> Option<PathBuf> {
    let ah_home = env_override(env_vars, "AH_HOME")?;
    Some(session_recording_path_in(
        &PathBuf::from(ah_home).join("recordings"),
        session_id,
    ))
}

/// A session's PTY recording inside `recordings_dir`, in the canonical
/// local-session layout `<recordings_dir>/<session_id>/recording.ahr`.
///
/// Every producer of a local session's recording goes through this so the
/// readers ([`AgentExecutor::find_recording_for_session`],
/// `ah_rest_server::handlers::recording_rpc`) can construct the same path from a
/// session id alone. A producer that invents its own layout writes a recording
/// nothing can find — see the note on [`SESSION_RECORDING_AHR_FILE_NAME`].
fn session_recording_path_in(recordings_dir: &Path, session_id: &str) -> PathBuf {
    recordings_dir.join(session_id).join(SESSION_RECORDING_AHR_FILE_NAME)
}

fn rewrite_out_file_arg(args: &mut [String], recording_path: &Path) -> bool {
    let Some(pos) = args.iter().position(|arg| arg == "--out-file") else {
        return false;
    };
    let Some(out_file) = args.get_mut(pos + 1) else {
        return false;
    };
    *out_file = recording_path.to_string_lossy().to_string();
    true
}

fn agent_type_has_direct_launcher(agent_type: &str) -> bool {
    AgentSoftware::from_str_flexible(agent_type)
        .is_some_and(|software| software.has_direct_launcher())
}

/// Get the full path to the `ah` CLI binary.
///
/// # Resolution Order
///
/// 1. If the current executable is named `ah`, use it
/// 2. Look for `ah` in PATH using `which`
/// 3. Fall back to current executable (legacy behavior)
///
/// This allows tests to run correctly since test binaries are not named `ah`
/// and cannot handle the `agent` subcommand. By looking up `ah` in PATH,
/// we can use the actual Agent Harbor CLI for spawning agents.
/// Resolve an executable path, handling the Linux-specific case where
/// `/proc/self/exe` returns `"<path> (deleted)"` after the binary has been
/// replaced on disk (e.g., by `cargo build` while the process is running).
///
/// When `canonicalize()` succeeds, the canonical path is returned directly.
/// When it fails and the raw path ends with `" (deleted)"`:
/// - If a file exists at the stripped path (the replacement binary), use it.
/// - Otherwise, return the raw path unchanged so callers can fall back to
///   other lookup strategies (e.g., PATH search).
///
/// For non-`(deleted)` canonicalization failures, an error is returned.
///
/// Ref: <https://man7.org/linux/man-pages/man5/proc_pid_exe.5.html>
fn resolve_exe_path(raw_exe: PathBuf) -> Result<PathBuf, String> {
    match dunce::canonicalize(&raw_exe) {
        Ok(canonical) => Ok(canonical),
        Err(_) => {
            let raw_str = raw_exe.to_string_lossy();
            if let Some(stripped) = raw_str.strip_suffix(" (deleted)") {
                let stripped_path = PathBuf::from(stripped);
                if stripped_path.exists() {
                    tracing::info!(
                        "Binary was replaced on disk; using replacement at: {}",
                        stripped
                    );
                    Ok(stripped_path)
                } else {
                    tracing::warn!(
                        "Binary was deleted and no replacement found at: {}",
                        stripped
                    );
                    // Return the raw path so the caller can fall back to PATH lookup
                    Ok(raw_exe)
                }
            } else {
                Err(format!(
                    "Failed to canonicalize executable path: {}",
                    raw_exe.display()
                ))
            }
        }
    }
}

pub fn ah_full_path() -> Result<String, String> {
    // First, get the current executable path
    let raw_exe = std::env::current_exe()
        .map_err(|e| format!("Failed to get current executable path: {}", e))?;

    if let Some(ah_bin) = std::env::var_os("AH_BIN") {
        let configured = PathBuf::from(ah_bin);
        let canonical = dunce::canonicalize(&configured).map_err(|e| {
            format!(
                "Failed to canonicalize AH_BIN '{}': {}",
                configured.display(),
                e
            )
        })?;
        tracing::debug!("Using AH_BIN override: {}", canonical.display());
        return Ok(canonical.to_string_lossy().to_string());
    }

    let current_exe = resolve_exe_path(raw_exe)?;

    // Check if the current executable is named 'ah'
    let exe_name = current_exe.file_name().and_then(|n| n.to_str()).unwrap_or("");

    if exe_name == "ah" {
        // Current exe is the ah binary, use it directly
        return Ok(current_exe.to_string_lossy().to_string());
    }

    if let Some(candidate) = workspace_ah_from_current_exe(&current_exe) {
        let canonical = dunce::canonicalize(&candidate)
            .map_err(|e| format!("Failed to canonicalize workspace ah path: {}", e))?;
        tracing::debug!(
            "Using workspace ah binary: {} (current_exe was: {})",
            canonical.display(),
            current_exe.display()
        );
        return Ok(canonical.to_string_lossy().to_string());
    }

    // Current exe is not 'ah' (e.g., we're running in a test), look in PATH
    if let Ok(ah_path) = which::which("ah") {
        let canonical = dunce::canonicalize(&ah_path)
            .map_err(|e| format!("Failed to canonicalize ah path: {}", e))?;
        tracing::debug!(
            "Using 'ah' from PATH: {} (current_exe was: {})",
            canonical.display(),
            current_exe.display()
        );
        return Ok(canonical.to_string_lossy().to_string());
    }

    // Fallback to current exe (legacy behavior)
    tracing::warn!(
        "Could not find 'ah' in PATH, falling back to current executable: {}",
        current_exe.display()
    );
    Ok(current_exe.to_string_lossy().to_string())
}

fn workspace_ah_from_current_exe(current_exe: &Path) -> Option<PathBuf> {
    let deps_dir = current_exe.parent()?;
    if deps_dir.file_name().and_then(|n| n.to_str()) != Some("deps") {
        return None;
    }

    let candidate = {
        #[cfg(windows)]
        {
            deps_dir.parent()?.join("ah.exe")
        }
        #[cfg(not(windows))]
        {
            deps_dir.parent()?.join("ah")
        }
    };

    if candidate.exists() {
        Some(candidate)
    } else {
        None
    }
}

/// `env_remove` plus every server secret set in this process
/// ([`crate::server_secrets::server_secret_names`]): the removals an agent
/// launch applies, so anything that runs the agent's binary on the launch's
/// behalf (the capability probe of a managed launch) sees the environment the
/// launch will hand it, without the server's secrets.
pub fn with_server_only_env_vars(mut env_remove: Vec<String>) -> Vec<String> {
    for name in crate::server_secrets::server_secret_names() {
        let Some(name) = name.to_str() else { continue };
        if !env_remove.iter().any(|existing| existing == name) {
            env_remove.push(name.to_string());
        }
    }
    env_remove
}

impl AgentExecutor {
    /// Create a new agent executor
    pub fn new(config: AgentExecutionConfig) -> Self {
        Self {
            config: std::sync::Mutex::new(config),
        }
    }

    /// Component fixtures that substitute the AH executable cannot implement
    /// its fixed service protocol. They opt in explicitly and still exercise
    /// real session containment/readers. This is never production preparation
    /// evidence and cannot be selected by a child-controlled environment flag.
    ///
    /// The fixed pre-containment service-preparation boundary is not present in
    /// this tree, so this constructor is currently equivalent to [`Self::new`];
    /// it exists so fixtures declare the opt-out at their call site.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_process_fixture(config: AgentExecutionConfig) -> Self {
        Self::new(config)
    }

    /// Get the configuration
    pub fn config(&self) -> std::sync::MutexGuard<'_, AgentExecutionConfig> {
        self.config.lock().unwrap()
    }

    /// Update the MCP config path in the configuration
    pub fn set_mcp_config_path(&self, mcp_config_path: Option<String>) {
        let mut config = self.config.lock().unwrap();
        config.mcp_config_path = mcp_config_path;
    }

    /// Get the recordings directory path based on AH_HOME or platform defaults.
    ///
    /// This follows the same logic as the database path (see State-Persistence.md):
    /// Uses the same base directory as the database and appends "recordings/".
    /// - AH_HOME environment variable (custom)
    /// - Platform-specific defaults:
    ///   - Linux: `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/recordings/`
    ///   - macOS: `~/Library/Application Support/agent-harbor/recordings/`
    ///   - Windows: `%LOCALAPPDATA%\agent-harbor\recordings\`
    pub fn get_recordings_dir() -> Result<PathBuf> {
        Ok(Database::default_base_dir()?.join("recordings"))
    }

    /// Find the AHR recording file for a given session ID.
    ///
    /// Prefers the canonical local-session layout,
    /// `{base}/recordings/{session_id}/recording.ahr` (see `specs/Local-Mode.md`
    /// §3.4), which is also the path
    /// `ah_rest_server::handlers::recording_rpc` resolves a session's terminal
    /// stream from. Falls back to the historical date-partitioned layout
    /// (`{base}/recordings/YYYY/MM/{session_id}.ahr`) by scanning all
    /// year/month subdirectories, so recordings written before the layout
    /// change stay replayable.
    ///
    /// Returns the path if found, or `Ok(None)` if no recording exists.
    pub fn find_recording_for_session(session_id: &str) -> Result<Option<PathBuf>> {
        let recordings_dir = Self::get_recordings_dir()?;

        let canonical = session_recording_path_in(&recordings_dir, session_id);
        if canonical.exists() {
            return Ok(Some(canonical));
        }

        let filename = format!("{}.ahr", session_id);
        if recordings_dir.exists() {
            for year_entry in std::fs::read_dir(&recordings_dir)? {
                let year_path = year_entry?.path();
                if year_path.is_dir() {
                    for month_entry in std::fs::read_dir(&year_path)? {
                        let month_path = month_entry?.path();
                        if month_path.is_dir() {
                            let candidate = month_path.join(&filename);
                            if candidate.exists() {
                                return Ok(Some(candidate));
                            }
                        }
                    }
                }
            }
        }

        Ok(None)
    }

    /// Get the command line for executing the agent
    ///
    /// Returns the command arguments that should be executed to run the agent.
    /// This follows the pattern where core traits provide commands to be executed,
    /// and thin wrappers handle the execution in different contexts (direct spawn,
    /// multiplexer, SSH, etc.).
    ///
    /// # Recording Parameters
    ///
    /// - `with_recording`: Whether to wrap the agent command with `ah agent record`
    ///   for capturing output and providing session viewer UI
    /// - `persist_recording`: Whether to save the recording to a file on disk
    ///   (only effective when `with_recording` is true)
    /// - `headless`: Whether to run in headless mode (no TTY required, useful for tests)
    #[allow(clippy::too_many_arguments)]
    pub fn get_agent_command(
        &self,
        session_id: &str,
        agent_type: &str,
        model: &str,
        prompt: &str,
        working_copy_mode: WorkingCopyMode,
        fs_snapshots: Option<&str>,
        cwd: Option<&Path>,
        snapshot_id: Option<String>,
        with_recording: bool,
        persist_recording: bool,
        task_manager_socket_path: Option<&str>,
        session_socket_path: Option<&Path>,
        headless: bool,
    ) -> Result<Vec<String>, String> {
        let exe_path = ah_full_path()?;

        // Use the direct launcher command (e.g., `ah codex`) for agents that have
        // one, otherwise fall back to `ah agent start --agent <type>` for internal
        // agent types (mock, acp, cloud-*).
        let has_launcher = agent_type_has_direct_launcher(agent_type);

        let is_acp_type = agent_type.eq_ignore_ascii_case("acp");

        // No sandbox selection here: every one of these commands reduces its
        // flags, `AH_SANDBOX_*` and the configuration through the profile
        // resolver, whose default is the built-in `local` profile. A launch
        // with no sandbox request therefore runs under `local`; a caller that
        // needs the host passes `disabled` explicitly, which becomes
        // `--no-sandbox` (`specs/CLI/sandbox.md` § Sandbox Profile Selection
        // and Shared Flags, decided 2026-12-01).
        let mut agent_args = if has_launcher {
            vec![exe_path.clone(), agent_type.to_string()]
        } else if is_acp_type {
            // ACP agents use `ah acp client` instead of `ah agent start --agent acp`
            vec![exe_path.clone(), "acp".to_string(), "client".to_string()]
        } else {
            vec![
                exe_path.clone(),
                "agent".to_string(),
                "start".to_string(),
                "--agent".to_string(),
                agent_type.to_string(),
            ]
        };

        if has_launcher && with_recording {
            agent_args.insert(2, "--no-record".to_string());
        }

        // Add working copy mode
        match working_copy_mode {
            WorkingCopyMode::Isolated => {
                agent_args.push("--working-copy".to_string());
                agent_args.push("isolated".to_string());
            }
            WorkingCopyMode::CowOverlay => {
                agent_args.push("--working-copy".to_string());
                agent_args.push("cow-overlay".to_string());
            }
            WorkingCopyMode::Worktree => {
                agent_args.push("--working-copy".to_string());
                agent_args.push("worktree".to_string());
            }
            WorkingCopyMode::InPlace => {
                agent_args.push("--working-copy".to_string());
                agent_args.push("in-place".to_string());
            }
        }

        // Add fs-snapshots parameter if specified and not "disable"
        if let Some(provider) = fs_snapshots {
            let trimmed = provider.trim();
            if !trimmed.is_empty() && trimmed != "disable" {
                agent_args.push("--fs-snapshots".to_string());
                agent_args.push(trimmed.to_string());
            }
        }

        // Add either --from-snapshot or prompt based on whether we have a cached snapshot.
        // In-place launches intentionally run in the current working tree; passing
        // --from-snapshot would force the lower-level agent wrapper to materialize
        // an isolated workspace and, for launcher commands, would also omit the
        // initial prompt.
        if let Some(snapshot_id) =
            snapshot_id.as_ref().filter(|_| working_copy_mode != WorkingCopyMode::InPlace)
        {
            agent_args.push("--from-snapshot".to_string());
            agent_args.push(snapshot_id.clone());
        } else if has_launcher {
            // Direct launcher commands take prompt as a positional argument,
            // which is optional. An empty prompt is no prompt: the positional
            // would still count as one, and it conflicts with the
            // `--prompt-file` a caller passes for a prompt too large for argv
            // (clap refuses `[PROMPT]` with `--prompt-file`, even empty).
            if !prompt.is_empty() {
                agent_args.push(prompt.to_string());
            }
        } else {
            // `ah agent start` and `ah acp client` take --prompt as a named flag.
            agent_args.push("--prompt".to_string());
            agent_args.push(prompt.to_string());
        }

        let config = self.config.lock().unwrap();

        // Add config file to start command if specified
        let config_file_clone = config.config_file.clone();
        let mcp_config_path_clone = config.mcp_config_path.clone();

        // Drop the lock before using the cloned values
        drop(config);

        if let Some(ref config_file) = config_file_clone {
            agent_args.push("--config".to_string());
            agent_args.push(config_file.clone());
        }

        // Add MCP config file to start command if specified
        if let Some(ref mcp_config_path) = mcp_config_path_clone {
            agent_args.push("--mcp-config".to_string());
            agent_args.push(mcp_config_path.clone());
        }

        // Add model argument when the caller supplied one. Some ACP agents
        // rely on their native config/default model and fail if the bridge sends
        // session/set_model before the first prompt.
        let normalized_model = normalize_model_id_for_launch(model);
        if !normalized_model.is_empty() {
            agent_args.push("--model".to_string());
            agent_args.push(normalized_model.to_string());
        }

        // Add workspace path if available
        if let Some(cwd) = cwd {
            agent_args.push("--cwd".to_string());
            agent_args.push(cwd.to_string_lossy().to_string());
        }

        // Add task manager socket path to the inner command only when NOT recording.
        // When recording is enabled, the outer `ah agent record` command handles the
        // task manager socket communication, so the inner command should not also connect.
        // Having both connect causes issues with ACP mode where `run_acp_with_socket_forwarding`
        // would create a duplicate connection that interferes with event flow.
        if let Some(socket_path) = task_manager_socket_path {
            if !with_recording {
                agent_args.push("--task-manager-socket".to_string());
                agent_args.push(socket_path.to_string());

                // Pass session ID to ah agent start for socket forwarding
                agent_args.push("--session-id".to_string());
                agent_args.push(session_id.to_string());
            }
        }

        if with_recording {
            // Get the full path to the current executable
            // Construct the full command: <exe_path> agent record --session-id <id> --task-manager-socket <path> --out-file <path> -- <agent_args...>
            let mut cmd_parts = vec![
                exe_path,
                "agent".to_string(),
                "record".to_string(),
                "--session-id".to_string(),
                session_id.to_string(),
                "--agent-software".to_string(),
                agent_type.to_string(),
            ];

            // Native-session ownership is established by the outer recorder,
            // which must know both the agent format and the exact workspace it
            // launched. The inner command's `--cwd` is not visible after the
            // `--` separator when the recorder prepares its pre-spawn proof.
            if let Some(cwd) = cwd {
                cmd_parts.push("--repo".to_string());
                cmd_parts.push(cwd.to_string_lossy().to_string());
            }

            // When session_socket_path is provided, use passthrough mode to forward
            // events directly to the session socket instead of rendering them in a TUI.
            // Note: --passthrough requires --session-socket to be specified.
            if let Some(session_sock) = session_socket_path {
                cmd_parts.push("--passthrough".to_string());
                cmd_parts.push("--session-socket".to_string());
                cmd_parts.push(session_sock.to_string_lossy().to_string());
            }

            // Add headless flag for test environments without TTY
            if headless {
                cmd_parts.push("--headless".to_string());
            }

            if let Some(socket_name) = task_manager_socket_path {
                cmd_parts.push("--task-manager-socket".to_string());
                cmd_parts.push(socket_name.to_string());
            }

            // Add --out-file parameter with the default recordings path only when persistence is requested
            if persist_recording {
                let recordings_dir = Self::get_recordings_dir().map_err(|e| e.to_string())?;
                let recording_path = session_recording_path_in(&recordings_dir, session_id);
                cmd_parts.push("--out-file".to_string());
                cmd_parts.push(recording_path.to_string_lossy().to_string());
            }

            // Add config file to record command if specified (reuse cloned value)
            if let Some(ref config_file) = config_file_clone {
                cmd_parts.push("--config".to_string());
                cmd_parts.push(config_file.clone());
            }

            // Add the agent start command as the command to record
            cmd_parts.push("--".to_string());
            cmd_parts.extend(agent_args);

            Ok(cmd_parts)
        } else {
            Ok(agent_args)
        }
    }

    /// Get the command line as a string for executing the agent
    ///
    /// Returns the full command line string that should be executed to run the agent.
    /// This is a convenience method that wraps get_agent_command and joins the arguments.
    #[allow(clippy::too_many_arguments)]
    pub fn get_agent_command_string(
        &self,
        session_id: &str,
        agent_type: &str,
        model: &str,
        prompt: &str,
        working_copy_mode: WorkingCopyMode,
        cwd: Option<&Path>,
        snapshot_id: Option<String>,
        with_recording: bool,
        persist_recording: bool,
        task_manager_socket_path: Option<&str>,
        session_socket_path: Option<&Path>,
    ) -> Result<String, String> {
        let cmd_args = self.get_agent_command(
            session_id,
            agent_type,
            model,
            prompt,
            working_copy_mode,
            None, // fs_snapshots: default None for backwards compatibility
            cwd,
            snapshot_id,
            with_recording,
            persist_recording,
            task_manager_socket_path,
            session_socket_path,
            false, // headless: default false for backwards compatibility
        )?;

        Ok(cmd_args
            .into_iter()
            .map(|arg| Self::shell_escape(&arg))
            .collect::<Vec<_>>()
            .join(" "))
    }

    /// Get the full agent command with advanced launch options
    #[allow(clippy::too_many_arguments)]
    pub fn get_agent_command_with_options(
        &self,
        params: &crate::task_manager::TaskLaunchParams,
        model: &ah_domain_types::AgentChoice,
        context: AgentCommandContext<'_>,
    ) -> Result<Vec<String>, String> {
        // Use the specific model passed as parameter instead of hardcoded first model
        let AgentCommandContext {
            session_id,
            cwd,
            snapshot_id,
            task_manager_socket_path,
            session_socket_path,
        } = context;
        let acp_stdio_command = model.acp_stdio_launch_command.as_ref();
        let output_config = params.output_config();

        // Only use ACP mode when we have an ACP command AND we're in Ah UI style
        let agent_cli_arg = if acp_stdio_command.is_some()
            && output_config.agent_ui_style == ah_domain_types::AgentUiStyle::Ah
        {
            // Use ACP mode for Agent Harbor unified TUI
            ah_domain_types::AgentSoftware::Acp.cli_arg()
        } else {
            // Use the model's native agent software (claude, codex, etc.)
            model.agent.software.cli_arg()
        };

        // When launched from a dashboard (task_manager_socket_path is set), default to
        // headless mode so the agent's native TUI renders directly in the tmux pane.
        // The overlay (F2) provides scrollback, search, and snapshot navigation on demand.
        let headless = params.headless() || task_manager_socket_path.is_some();

        let mut agent_args = self.get_agent_command(
            session_id,
            agent_cli_arg,
            &model.model,
            params.description(),
            *params.working_copy_mode(),
            params.fs_snapshots(),
            cwd,
            snapshot_id,
            params.record(),
            params.record() && params.record_output().unwrap_or(false),
            task_manager_socket_path,
            session_socket_path,
            headless,
        )?;

        if agent_cli_arg == ah_domain_types::AgentSoftware::Acp.cli_arg() {
            if let Some(acp_cmd) = acp_stdio_command {
                agent_args.push("--acp-agent-cmd".to_string());
                agent_args.push(acp_cmd.to_command_string());
            }
        }

        // Extensions (`--with`): handed to the launched agent verbatim, so the
        // launch resolves them in its own configuration: a connector or
        // department preset expands to its `depends_on` stack, an unknown name
        // fails closed before the agent starts, and a per-task
        // `name:key=value` option override reaches the Extension.
        for selection in params.with_extensions() {
            agent_args.push("--with".to_string());
            agent_args.push(selection.clone());
        }

        // Add advanced launch options that are actually supported by the CLI

        // Web search capability
        if let Some(allow_web_search) = params.allow_web_search() {
            if allow_web_search {
                agent_args.push("--allow-web-search".to_string());
            }
        }

        // Output configuration (maps to --output-format, --output-flavor, --non-interactive flags)
        let output_config = params.output_config();
        let mut non_interactive_requested = output_config.non_interactive;

        // Interactive mode (inverse of non-interactive)
        if let Some(interactive_mode) = params.interactive_mode() {
            if !interactive_mode {
                non_interactive_requested = true;
            }
        }

        // Output format (text, basic-text, json, stream-json)
        match output_config.output_format {
            ah_domain_types::OutputFormat::BasicText => {
                agent_args.push("--output-format".to_string());
                agent_args.push("basic-text".to_string());
            }
            ah_domain_types::OutputFormat::Json => {
                agent_args.push("--output-format".to_string());
                agent_args.push("json".to_string());
            }
            ah_domain_types::OutputFormat::StreamJson => {
                agent_args.push("--output-format".to_string());
                agent_args.push("stream-json".to_string());
            }
            ah_domain_types::OutputFormat::Text => {
                // Text is the default, no flag needed
            }
        }

        // Agent UI style
        if output_config.agent_ui_style == ah_domain_types::AgentUiStyle::Ah {
            agent_args.push("--agent-ui-style".to_string());
            agent_args.push("ah".to_string());
        }

        // Non-interactive mode
        if non_interactive_requested {
            agent_args.push("--non-interactive".to_string());
        }

        // LLM provider/API settings
        if let Some(llm_provider) = params.llm_provider() {
            if !llm_provider.is_empty() {
                agent_args.push("--llm-api".to_string());
                agent_args.push(llm_provider.to_string());
            }
        }

        // The account of the launch (ACCP-AREQ2): the entry's
        // `settings.account` pins it (`--account NAME`), `settings.accountsStrategy`
        // names a strategy other than the default (`--accounts-strategy NAME`),
        // and the default `balanced` adds nothing. The same rule the REST
        // server's launcher applies (`ah_domain_types::launch_account`).
        let account_choice = model.account_choice().map_err(|error| error.to_string())?;
        let account_args = account_choice.cli_args();
        if agent_cli_arg == ah_domain_types::AgentSoftware::Acp.cli_arg()
            && !account_args.is_empty()
        {
            // `ah acp client` has no account flags: refuse rather than start
            // the agent on an account the operator did not choose.
            return Err(
                "an account choice is not supported for an agent launched over ACP".to_string(),
            );
        }
        agent_args.extend(account_args);

        // HD-AREQ2: tell the RECORDER, not only the agent, that this launch
        // is unattended.
        //
        // `--non-interactive` above goes to the inner `ah agent start` and
        // configures the agent. The recorder needs the same fact for a
        // different decision — whether a `turn_ended` silence is a halt
        // (`specs/Halt-Discovery.md` § "Session silence detection": "a halt
        // only in an unattended session") — and nothing else in a REST,
        // fleet or `ah task` launch gives it to the recorder:
        // `--task-prompt` is set only by the direct launchers, and the
        // CI-environment fallback does not fire on a fleet host.
        //
        // A flag of its own rather than the recorder's own
        // `--non-interactive`: that one also drives the PTY child's
        // environment, and this must change nothing but the silence rule.
        if params.record() && non_interactive_requested {
            insert_outer_recorder_args(&mut agent_args, vec!["--unattended-launch".to_string()]);
        }

        // The task's environment variables are the agent's. Their values are
        // never put on a command line, where any local user can read them
        // (`/proc/<pid>/cmdline`): they travel in the launch's environment, in
        // the agent environment channel ([`Self::agent_command_env`],
        // `crate::agent_env_channel`), bound to this session, and the launch
        // command only names them and the session (`--agent-env-names`,
        // `--agent-env-session`), for the launcher to read them back
        // (`read_agent_env_from_channel`). Only the recorder metadata and the
        // native homes, which are not secrets, are also given to the outer
        // recorder on its command line.
        if let Some(env_vars) = params.environment_variables() {
            let agent_env = crate::agent_env_channel::AgentEnv::new(session_id, env_vars)
                .map_err(|error| format!("task environment variables: {error}"))?;
            if params.record() && !env_vars.is_empty() {
                insert_outer_recorder_metadata_args(&mut agent_args, env_vars);
                insert_outer_recorder_native_home_args(&mut agent_args, env_vars);
            }
            agent_args.extend(agent_env.launch_args());
        }

        // Sandbox settings.
        //
        // `get_agent_command` selects no profile, so a launch with no sandbox
        // request runs under the agent command's own default, the built-in
        // `local` profile, resolved by its resolver against the launch's
        // configuration (decided 2026-12-01: `specs/CLI/sandbox.md` § Sandbox
        // Profile Selection and Shared Flags). A resolved spec (the launching
        // command reduced its flags and configuration to it,
        // `specs/Sandboxing/Sandbox-Spec.md` § Crossing process boundaries) is
        // handed to the agent process as a file in the session directory, and
        // the child does not resolve again. A profile name (the TUI) is a
        // selection: `disabled`, the explicit request of a caller that needs
        // the host, is `--no-sandbox`; another name is `--sandbox-profile`
        // (`local` and an empty name are the default and select nothing).
        if let Some(spec) = params.sandbox_spec() {
            let path = write_resolved_sandbox_spec(spec, session_id)?;
            agent_args.push(RESOLVED_SANDBOX_SPEC_FLAG.to_string());
            agent_args.push(path.to_string_lossy().into_owned());
        } else if let Some(sandbox_profile) = params.sandbox_profile() {
            if sandbox_profile == DISABLED_SANDBOX_PROFILE {
                agent_args.push("--no-sandbox".to_string());
            } else if !sandbox_profile.is_empty() && sandbox_profile != "local" {
                agent_args.push("--sandbox-profile".to_string());
                agent_args.push(sandbox_profile.to_string());
            }
        }

        // Container and KVM permissions (map to existing flags)
        if let Some(allow_containers) = params.allow_containers() {
            agent_args.push("--allow-containers".to_string());
            agent_args.push(allow_containers.to_string());
        }

        if let Some(allow_vms) = params.allow_vms() {
            agent_args.push("--allow-vms".to_string());
            agent_args.push(allow_vms.to_string());
        }

        // Network access (maps to allow-network)
        if let Some(allow_egress) = params.allow_egress() {
            agent_args.push("--allow-network".to_string());
            agent_args.push(allow_egress.to_string());
        }

        // TODO: Add support for the following options when CLI flags are implemented:
        // - devcontainer_path: --devcontainer-path (devcontainer integration)
        // - fs_snapshots: --fs-snapshots (filesystem snapshot provider selection)
        // - record_output: --no-record-output (disable output recording)
        // - timeout: --timeout (execution timeout setting)
        // - delivery_method: --delivery-method (PR/branch/patch delivery)
        // - target_branch: --target-branch (target branch for delivery)
        // - create_metadata_commits: --no-create-metadata-commits (disable metadata commits)
        // - notifications: --notifications (enable notifications)
        // - labels: --label KEY=VALUE (task labeling)
        // - fleet: --fleet (fleet selection for distributed execution)

        Ok(agent_args)
    }

    /// The environment the command [`Self::get_agent_command_with_options`]
    /// builds for `params` and `session_id` (the [`AgentCommandContext`]'s)
    /// must be started with: the agent environment channel that carries the
    /// task's environment variables, bound to that session,
    /// `(AH_AGENT_ENV, <wire format>)` (`crate::agent_env_channel`), or
    /// nothing when the task has none.
    ///
    /// The command names those variables and the session and carries none of
    /// their values; a launcher started without this entry refuses to start
    /// the agent rather than start it without them. The entry holds the
    /// values: it belongs in the child's environment, never on a command line
    /// or in a log.
    pub fn agent_command_env(
        params: &crate::task_manager::TaskLaunchParams,
        session_id: &str,
    ) -> Result<Vec<(String, String)>, String> {
        let agent_env = crate::agent_env_channel::AgentEnv::new(
            session_id,
            params.environment_variables().unwrap_or_default(),
        )
        .map_err(|error| format!("task environment variables: {error}"))?;
        Ok(agent_env.channel_entry().into_iter().collect())
    }

    /// Escape a string for safe use in shell commands
    pub fn shell_escape(s: &str) -> String {
        if s.is_empty() {
            return "''".to_string();
        }

        // If the string contains only safe characters, return as-is.
        if s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
        {
            return s.to_string();
        }

        // Single-quote escape for safe shell usage (prevents expansion and preserves newlines).
        let mut escaped = String::with_capacity(s.len() + 2);
        escaped.push('\'');
        for ch in s.chars() {
            if ch == '\'' {
                escaped.push_str("'\\''");
            } else {
                escaped.push(ch);
            }
        }
        escaped.push('\'');
        escaped
    }

    /// Build CLI arguments from a SandboxConfig.
    ///
    /// Converts supported REST API SandboxConfig policy fields into agent launch CLI arguments.
    /// This is used by the REST server executor to pass sandbox configuration
    /// to the agent spawning process.
    ///
    /// Runtime-only sandbox settings such as cgroup limits, tmpfs sizing, path
    /// overlays, and static/dynamic sandbox mode are retained in REST session
    /// metadata. They are intentionally not emitted here because launcher-style
    /// commands such as `ah acp client` do not accept those flags.
    pub fn sandbox_config_to_cli_args(config: &ah_rest_api_contract::SandboxConfig) -> Vec<String> {
        let mut args = Vec::new();

        // Note: The `--sandbox` flag is NOT added here because this function only
        // converts configuration options to CLI args. The caller (e.g., REST server
        // executor) should add `--sandbox` when sandbox mode should be enabled.
        //
        // Per CLI.md, sandbox defaults to `local` mode when `--sandbox` is passed.

        fn push_bool_arg(args: &mut Vec<String>, name: &str, value: Option<bool>) {
            if let Some(value) = value {
                args.push(name.to_string());
                args.push(value.to_string());
            }
        }

        push_bool_arg(&mut args, "--allow-network", config.allow_network);
        push_bool_arg(&mut args, "--allow-containers", config.containers);

        let vm = if config.allow_kvm == Some(true) {
            Some(true)
        } else {
            config.vm
        };
        push_bool_arg(&mut args, "--allow-vms", vm);
        push_bool_arg(&mut args, "--allow-kvm", config.allow_kvm);

        args
    }

    /// Spawn the agent process using `ah agent record` wrapping `ah agent start`
    ///
    /// This method is kept for backward compatibility but is deprecated in favor
    /// of the pattern where core traits provide command lines and thin wrappers
    /// handle execution in different contexts.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_agent_process(
        &self,
        session_id: &str,
        agent_type: &str,
        model: &str,
        prompt: &str,
        working_copy_mode: WorkingCopyMode,
        cwd: Option<&Path>,
        snapshot_id: Option<String>,
        task_manager_socket_path: Option<std::path::PathBuf>,
        session_socket_path: Option<std::path::PathBuf>,
    ) -> Result<AgentProcessHandle> {
        // Delegate to the new method with empty environment variables, extra args, and headless=false
        self.spawn_agent_process_with_env(
            session_id,
            agent_type,
            model,
            prompt,
            working_copy_mode,
            cwd,
            snapshot_id,
            task_manager_socket_path,
            session_socket_path,
            Vec::new(),
            Vec::new(),
            false, // backwards compatibility: default to non-headless (TUI) mode
        )
        .await
    }

    /// Spawn the agent process with additional environment variables.
    ///
    /// This extends `spawn_agent_process` to allow callers to pass custom environment
    /// variables to the spawned agent process. This is useful for features like
    /// command tracing where the `AH_CMDTRACE_SOCKET` environment variable needs
    /// to be set for the shim to communicate with the trace server.
    ///
    /// # Arguments
    ///
    /// * `env_vars` - Additional environment variables to set for the spawned process.
    ///   Each entry is a (key, value) tuple.
    /// * `extra_cli_args` - Additional CLI arguments to append to the agent command.
    ///   These are typically sandbox-related arguments like --allow-network, --allow-containers, etc.
    /// * `headless` - If true, disables terminal setup. Use for REST API execution which doesn't have a TTY.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_agent_process_with_env(
        &self,
        session_id: &str,
        agent_type: &str,
        model: &str,
        prompt: &str,
        working_copy_mode: WorkingCopyMode,
        cwd: Option<&Path>,
        snapshot_id: Option<String>,
        task_manager_socket_path: Option<std::path::PathBuf>,
        session_socket_path: Option<std::path::PathBuf>,
        env_vars: Vec<(String, String)>,
        extra_cli_args: Vec<String>,
        headless: bool,
    ) -> Result<AgentProcessHandle> {
        self.spawn_agent_process_with_env_scrubbed(
            session_id,
            agent_type,
            model,
            prompt,
            working_copy_mode,
            cwd,
            snapshot_id,
            task_manager_socket_path,
            session_socket_path,
            env_vars,
            Vec::new(),
            extra_cli_args,
            headless,
        )
        .await
    }

    /// [`Self::spawn_agent_process_with_env`], additionally REMOVING the
    /// inherited variables named in `env_remove` from the spawned process's
    /// environment (and so from every process it starts).
    ///
    /// The daemon's own environment is whatever its starter had — for a daemon
    /// a CLI auto-started, the operator's whole shell, every credential in it.
    /// A launch that must not hand an agent credentials unrelated to it names
    /// them here (`ah_agents::llm_credentials::unrelated_credential_env_vars`).
    /// A variable named in both lists is set to the value `env_vars` gives it.
    /// The server's own secrets ([`crate::server_secrets`]) are always removed.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_agent_process_with_env_scrubbed(
        &self,
        session_id: &str,
        agent_type: &str,
        model: &str,
        prompt: &str,
        working_copy_mode: WorkingCopyMode,
        cwd: Option<&Path>,
        snapshot_id: Option<String>,
        task_manager_socket_path: Option<std::path::PathBuf>,
        session_socket_path: Option<std::path::PathBuf>,
        env_vars: Vec<(String, String)>,
        env_remove: Vec<String>,
        extra_cli_args: Vec<String>,
        headless: bool,
    ) -> Result<AgentProcessHandle> {
        self.spawn_agent_process_observed(
            session_id,
            agent_type,
            model,
            prompt,
            working_copy_mode,
            cwd,
            snapshot_id,
            task_manager_socket_path,
            session_socket_path,
            env_vars,
            env_remove,
            extra_cli_args,
            headless,
            None,
            ah_proc_contain::launch_secrets::LaunchSecrets::default(),
        )
        .await
    }

    /// The complete command line [`Self::spawn_agent_process_observed`] would
    /// execute for these inputs, without executing anything. Supervision
    /// projects this (never the live argv, which carries the prompt and any
    /// credential handed over on it) into the launch capsule, so the capsule
    /// and the spawn are derived by one function and cannot drift.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_launch_command(
        &self,
        session_id: &str,
        agent_type: &str,
        model: &str,
        prompt: &str,
        working_copy_mode: WorkingCopyMode,
        cwd: Option<&Path>,
        snapshot_id: Option<String>,
        task_manager_socket_path: Option<&Path>,
        session_socket_path: Option<&Path>,
        env_vars: &[(String, String)],
        extra_cli_args: &[String],
        headless: bool,
    ) -> Result<Vec<String>, String> {
        let (config_file, mcp_config_path) = {
            let config = self.config.lock().unwrap();
            (config.config_file.clone(), config.mcp_config_path.clone())
        };
        assemble_launch_command(
            config_file,
            mcp_config_path,
            session_id,
            agent_type,
            model,
            prompt,
            working_copy_mode,
            cwd,
            snapshot_id,
            task_manager_socket_path,
            session_socket_path,
            env_vars,
            extra_cli_args.to_vec(),
            headless,
        )
    }

    /// [`Self::spawn_agent_process_with_env_scrubbed`] that additionally
    /// reports the started root process to `on_spawned`, from the owning task,
    /// as soon as the operating system accepted the spawn. When the launcher
    /// cannot be started the observer is never called and the returned handle
    /// resolves with the failure.
    ///
    /// The launch `secrets` are handed to the child on a descriptor when there
    /// are any ([`ah_proc_contain::launch_secrets`]): never on its command line
    /// or in its environment, so neither the launch capsule
    /// ([`Self::prepare_launch_command`]) nor anything logged holds them. The
    /// server's own secrets are removed from what the child inherits
    /// ([`ah_proc_contain::server_secrets`]).
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_agent_process_observed(
        &self,
        session_id: &str,
        agent_type: &str,
        model: &str,
        prompt: &str,
        working_copy_mode: WorkingCopyMode,
        cwd: Option<&Path>,
        snapshot_id: Option<String>,
        task_manager_socket_path: Option<std::path::PathBuf>,
        session_socket_path: Option<std::path::PathBuf>,
        env_vars: Vec<(String, String)>,
        env_remove: Vec<String>,
        extra_cli_args: Vec<String>,
        headless: bool,
        on_spawned: Option<SpawnObserver>,
        secrets: ah_proc_contain::launch_secrets::LaunchSecrets,
    ) -> Result<AgentProcessHandle> {
        self.spawn_agent_process_observed_with_runner_args(
            session_id,
            agent_type,
            model,
            prompt,
            working_copy_mode,
            cwd,
            snapshot_id,
            task_manager_socket_path,
            session_socket_path,
            env_vars,
            env_remove,
            extra_cli_args,
            headless,
            on_spawned,
            secrets,
            Vec::new(),
            RunnerPlacement::Child,
        )
        .await
    }

    /// [`Self::spawn_agent_process_observed`] that also hands the runner (the
    /// outer `ah agent record`) `runner_args`, inserted among its own options:
    /// the supervision flags of a supervised launch (the execution epoch of
    /// the consumed launch fence and the `[supervision]` settings,
    /// `ah_session_supervision::runner_settings`; Agent Session Supervision
    /// §3.3).
    ///
    /// They are the execution's, not the launch's, and are not part of the
    /// command [`Self::prepare_launch_command`] projects into the launch
    /// capsule: the capsule is attested before the fence that carries the
    /// epoch is consumed (§3.1 rule 4), and a relaunch under a later epoch
    /// reuses the same capsule.
    ///
    /// `placement` is where the runner runs: this process's child, or a
    /// transient systemd user service of its own
    /// ([`RunnerPlacement::UserUnit`], `specs/Live-Upgrades.md` § Who starts
    /// the runner), whose main process is then the root `on_spawned` is told.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_agent_process_observed_with_runner_args(
        &self,
        session_id: &str,
        agent_type: &str,
        model: &str,
        prompt: &str,
        working_copy_mode: WorkingCopyMode,
        cwd: Option<&Path>,
        snapshot_id: Option<String>,
        task_manager_socket_path: Option<std::path::PathBuf>,
        session_socket_path: Option<std::path::PathBuf>,
        env_vars: Vec<(String, String)>,
        env_remove: Vec<String>,
        extra_cli_args: Vec<String>,
        headless: bool,
        on_spawned: Option<SpawnObserver>,
        secrets: ah_proc_contain::launch_secrets::LaunchSecrets,
        runner_args: Vec<String>,
        placement: RunnerPlacement,
    ) -> Result<AgentProcessHandle> {
        let env_remove = with_server_only_env_vars(env_remove);
        let session_id = session_id.to_string();
        let agent_type = agent_type.to_string();
        let model = model.to_string();
        let prompt = prompt.to_string();
        let cwd = cwd.map(|p| p.to_path_buf());
        let config = self.config.lock().unwrap();
        let config_file = config.config_file.clone();
        let mcp_config_path = config.mcp_config_path.clone();
        let session_socket_path = session_socket_path.clone();
        drop(config);

        // Build the command: ah agent record --session-id <id> -- <agent_command>
        #[cfg(test)]
        let phase = process::TestPhase::default();
        #[cfg(test)]
        let worker_phase = phase.clone();
        let handle = AgentProcessHandle::spawn(move |cancel| async move {
            info!("Spawning agent process for session {}", session_id);

            // The one command assembly the supervision capsule projects too.
            let mut command_args = match assemble_launch_command(
                config_file,
                mcp_config_path,
                &session_id,
                &agent_type,
                &model,
                &prompt,
                working_copy_mode,
                cwd.as_deref(),
                snapshot_id,
                task_manager_socket_path.as_deref(),
                session_socket_path.as_deref(),
                &env_vars,
                extra_cli_args,
                headless,
            ) {
                Ok(args) => args,
                Err(e) => {
                    error!("Failed to get agent command: {}", e);
                    return AgentProcessOutcome::failure(None, e);
                }
            };

            // The runner's supervision flags go among the outer recorder's own
            // options, before the `--` that starts the recorded command.
            insert_outer_recorder_args(&mut command_args, runner_args);

            info!(
                "Executing command: {}",
                redact_cli_args_for_diagnostics(&command_args).join(" ")
            );

            if command_args.is_empty() {
                error!("Empty command arguments for session {}", session_id);
                return AgentProcessOutcome::failure(None, "empty command arguments");
            }

            process::run(
                command_args,
                env_vars,
                env_remove,
                on_spawned,
                secrets,
                placement,
                cancel,
                #[cfg(test)]
                worker_phase,
            )
            .await
        });

        #[cfg(test)]
        let handle = handle.observe_phase(phase);

        Ok(handle)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_servers_secrets_are_always_scrubbed_from_a_launch() {
        let scrubbed = super::with_server_only_env_vars(vec![
            "OPENAI_API_KEY".to_string(),
            "AH_API_KEY_FILE".to_string(),
        ]);
        assert!(scrubbed.iter().any(|name| name == "OPENAI_API_KEY"));
        for name in crate::server_secrets::SERVER_SECRET_ENV_VARS {
            assert_eq!(
                scrubbed.iter().filter(|listed| listed == name).count(),
                1,
                "{name}"
            );
        }
    }

    use super::*;
    use ah_rest_api_contract::{SandboxConfig, SandboxLimits, SandboxMode};

    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[test]
    #[serial_test::parallel(env)]
    fn command_diagnostics_redact_credentials_without_changing_argument_shape() {
        let secret = "deployment-secret-that-must-never-be-logged";
        let args = vec![
            "ah".to_string(),
            "copilot".to_string(),
            "--llm-api-key".to_string(),
            secret.to_string(),
            format!("--auth-token={secret}"),
            "--model".to_string(),
            "gpt-production".to_string(),
        ];

        let rendered = redact_cli_args_for_diagnostics(&args);
        assert_eq!(rendered.len(), args.len());
        assert!(!rendered.join(" ").contains(secret));
        assert_eq!(rendered[2], "--llm-api-key");
        assert_eq!(rendered[3], "[REDACTED]");
        assert_eq!(rendered[4], "--auth-token=[REDACTED]");
        assert_eq!(&rendered[5..], &args[5..]);
        assert_eq!(args[3], secret, "redaction must not mutate launch argv");
    }

    struct RestoreEnv {
        key: &'static str,
        value: Option<std::ffi::OsString>,
    }

    impl RestoreEnv {
        fn set_path(key: &'static str, value: &Path) -> Self {
            let old = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, value: old }
        }
    }

    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            if let Some(value) = &self.value {
                std::env::set_var(self.key, value);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn get_agent_command_preserves_openai_effort_suffixes() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use tempfile::TempDir;

        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = TempDir::new().expect("tempdir");
        let bin_dir = temp.path().join("bin");
        fs::create_dir_all(&bin_dir).expect("create bin dir");

        let ah_path = bin_dir.join("ah");
        fs::write(&ah_path, "#!/bin/sh\nexit 0\n").expect("write fake ah");
        let mut perms = fs::metadata(&ah_path).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&ah_path, perms).expect("chmod fake ah");

        let old_path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{}", bin_dir.display(), old_path));
        struct ResetPath(String);
        impl Drop for ResetPath {
            fn drop(&mut self) {
                std::env::set_var("PATH", &self.0);
            }
        }
        let _reset = ResetPath(old_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });

        let args = executor
            .get_agent_command(
                "sess",
                "codex",
                "openai/gpt-5.2-codex/xhigh",
                "prompt",
                WorkingCopyMode::InPlace,
                None, // fs_snapshots
                None,
                None,
                false,
                false,
                None,
                None,
                false,
            )
            .expect("command args");

        assert!(
            args.windows(2).any(|w| w == ["--model", "gpt-5.2-codex/xhigh"]),
            "expected --model gpt-5.2-codex/xhigh, got args={args:?}"
        );
    }

    fn create_fake_ah(temp: &tempfile::TempDir) -> PathBuf {
        let ah_path = temp.path().join(if cfg!(windows) { "ah.exe" } else { "ah" });
        std::fs::write(&ah_path, b"#!/bin/sh\nexit 0\n").expect("write fake ah");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&ah_path).expect("metadata").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&ah_path, perms).expect("chmod fake ah");
        }
        ah_path
    }

    /// A real descendant retains both inherited output writers after its launcher
    /// exits. Successful executor completion must retire it and join both readers;
    /// aborting the async readers cannot cancel Windows' underlying blocking read.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_agent_process_root_exit_retires_inherited_pipe_writers() -> Result<()> {
        check_agent_process_retirement("root-exit").await
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_agent_process_cancellation_retires_writers_after_waiter_retry() -> Result<()> {
        check_agent_process_retirement("cancel-live").await
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_agent_process_cancellation_during_output_drain_joins_readers() -> Result<()> {
        check_agent_process_retirement("cancel-drain").await
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_agent_process_normal_exit_preserves_late_output() -> Result<()> {
        check_agent_process_retirement("late-output").await
    }

    async fn check_agent_process_retirement(mode: &str) -> Result<()> {
        let _env_guard = ENV_LOCK.lock().await;
        let temp = tempfile::TempDir::new()?;
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/agent-process-retirement")
            .join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&log_dir)?;
        std::fs::write(log_dir.join("mode"), mode)?;
        // This private cooperative stop capability exists before any process can
        // start. Keep it outside TempDir so unwind cannot erase a stop request.
        struct FixtureStop(PathBuf);
        impl Drop for FixtureStop {
            fn drop(&mut self) {
                let _ = std::fs::write(self.0.join("stop"), b"stop");
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while self.0.join("ready").exists()
                    && !self.0.join("exited").exists()
                    && std::time::Instant::now() < deadline
                {
                    if std::fs::read_to_string(self.0.join("ready"))
                        .ok()
                        .and_then(|text| text.parse::<u16>().ok())
                        .is_some_and(|port| {
                            std::net::TcpStream::connect(("127.0.0.1", port)).is_err()
                        })
                    {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
        let fallback = FixtureStop(log_dir.clone());
        let script = log_dir.join("workload.py");
        std::fs::write(
            &script,
            r#"import os, pathlib, socket, subprocess, sys, time
p = pathlib.Path(__file__).parent
mode = (p / 'mode').read_text()
if len(sys.argv) == 1:
    subprocess.Popen([sys.executable, '-u', __file__, 'child'], close_fds=False)
    while not (p / 'ready').exists(): time.sleep(0.01)
    (p / 'root-exited').write_text(str(os.getpid()))
    if mode == 'cancel-live':
        while not (p / 'stop').exists(): time.sleep(0.01)
else:
    sock = socket.socket()
    sock.bind(('127.0.0.1', 0))
    sock.listen()
    print('descendant stdout', flush=True)
    print('descendant stderr', file=sys.stderr, flush=True)
    (p / 'ready').write_text(str(sock.getsockname()[1]))
    while not (p / 'stop').exists():
        if mode == 'late-output' and (p / 'finish').exists():
            print('late stdout', flush=True)
            print('late stderr', file=sys.stderr, flush=True)
            break
        time.sleep(0.01)
    sock.close()
    (p / 'exited').write_text('cooperative fallback completed')
"#,
        )?;
        let python = which::which("python3").or_else(|_| which::which("python"))?;
        let ah_path = temp.path().join(if cfg!(windows) { "ah.cmd" } else { "ah" });
        #[cfg(windows)]
        std::fs::write(
            &ah_path,
            format!(
                "@echo off\r\n\"{}\" -u \"{}\"\r\n",
                python.display(),
                script.display()
            ),
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(
                &ah_path,
                format!(
                    "#!/bin/sh\nexec '{}' -u '{}'\n",
                    python.display(),
                    script.display()
                ),
            )?;
            std::fs::set_permissions(&ah_path, std::fs::Permissions::from_mode(0o755))?;
        }
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);
        let executor = AgentExecutor::for_process_fixture(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });
        let mut handle = executor
            .spawn_agent_process_with_env(
                "sess-pipe-retirement",
                "codex",
                "gpt-5.5",
                "prompt",
                WorkingCopyMode::InPlace,
                Some(temp.path()),
                None,
                None,
                None,
                Vec::new(),
                Vec::new(),
                true,
            )
            .await?;
        let readiness = tokio::time::timeout(Duration::from_secs(5), async {
            while !log_dir.join("root-exited").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            std::fs::read_to_string(log_dir.join("ready"))?
                .parse::<u16>()
                .map_err(anyhow::Error::from)
        })
        .await;
        let live_witness = readiness
            .as_ref()
            .ok()
            .and_then(|port| port.as_ref().ok())
            .is_some_and(|port| std::net::TcpStream::connect(("127.0.0.1", *port)).is_ok());
        let expected_phase = if mode == "cancel-live" { 1 } else { 2 };
        let owner_phase = tokio::time::timeout(Duration::from_secs(1), async {
            while handle.phase() != expected_phase {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await;
        // An ordinary lookup clone must not cancel the registered owner.
        drop(handle.clone());
        let waiter_cancelled =
            tokio::time::timeout(Duration::from_millis(20), handle.clone()).await.is_err();
        let still_running_after_waiter_drop = !handle.is_finished();
        if mode.starts_with("cancel-") {
            handle.abort();
        }
        if mode == "late-output" {
            std::fs::write(log_dir.join("finish"), b"finish")?;
        }
        let outcome = tokio::time::timeout(Duration::from_secs(7), &mut handle).await;
        let still_listening = readiness
            .as_ref()
            .ok()
            .and_then(|port| port.as_ref().ok())
            .is_some_and(|port| std::net::TcpStream::connect(("127.0.0.1", *port)).is_ok());
        std::fs::write(
            log_dir.join("result.log"),
            format!(
                "mode={mode}\nreadiness={readiness:?}\nlive_witness={live_witness}\nowner_phase={owner_phase:?}\nexpected_phase={expected_phase}\nwaiter_cancelled={waiter_cancelled}\nstill_running_after_waiter_drop={still_running_after_waiter_drop}\noutcome={outcome:?}\nwriter_alive_before_fallback={still_listening}\n"
            ),
        )?;
        // Always close writers before assertions, even on the expected RED. The
        // recorded pre-fallback observation, not eventual fixture cleanup, is the assertion.
        drop(fallback);
        if outcome.is_err() {
            handle.abort();
            let _ = handle.await;
        }
        let _port = readiness??;
        owner_phase?;
        assert!(
            waiter_cancelled && still_running_after_waiter_drop,
            "dropping temporary waiters must preserve the owner; log={}",
            log_dir.display()
        );
        assert!(
            live_witness,
            "fixture must be witnessed alive; log={}",
            log_dir.display()
        );
        assert!(
            outcome.is_ok(),
            "executor never retired; log={}",
            log_dir.display()
        );
        assert!(
            !still_listening,
            "executor returned with live inherited pipe writers; log={}",
            log_dir.display()
        );
        let outcome = outcome??;
        assert_eq!(
            outcome.success,
            !mode.starts_with("cancel-"),
            "{outcome:?}; log={}",
            log_dir.display()
        );
        assert!(outcome.stdout_tail.as_deref().is_some_and(|s| s.contains("descendant stdout")));
        assert!(outcome.stderr_tail.as_deref().is_some_and(|s| s.contains("descendant stderr")));
        if mode == "late-output" {
            assert!(outcome.stdout_tail.as_deref().is_some_and(|s| s.contains("late stdout")));
            assert!(outcome.stderr_tail.as_deref().is_some_and(|s| s.contains("late stderr")));
        }
        Ok(())
    }
    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    #[serial_test::serial(env)]
    async fn spawned_agent_failure_captures_stdout_and_stderr_tails() {
        use std::os::unix::fs::PermissionsExt;

        let _env_guard = ENV_LOCK.lock().await;
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = temp.path().join("ah");
        std::fs::write(
            &ah_path,
            b"#!/bin/sh\n\
              printf 'visible stdout diagnostic\\n'\n\
              printf 'codex account model error\\n' >&2\n\
              exit 7\n",
        )
        .expect("write fake ah");
        let mut perms = std::fs::metadata(&ah_path).expect("metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&ah_path, perms).expect("chmod fake ah");
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });
        let handle = executor
            .spawn_agent_process_with_env(
                "sess-output-tail",
                "codex",
                "gpt-5.5",
                "prompt",
                WorkingCopyMode::InPlace,
                Some(temp.path()),
                None,
                None,
                None,
                Vec::new(),
                Vec::new(),
                true,
            )
            .await
            .expect("spawn fake agent process");

        let outcome = handle.await.expect("agent process task should finish");

        assert!(!outcome.success);
        assert_eq!(outcome.exit_code, Some(7));
        assert!(
            outcome
                .stdout_tail
                .as_deref()
                .is_some_and(|tail| tail.contains("visible stdout diagnostic")),
            "stdout tail should contain fake agent diagnostic: {outcome:?}"
        );
        assert!(
            outcome
                .stderr_tail
                .as_deref()
                .is_some_and(|tail| tail.contains("codex account model error")),
            "stderr tail should contain fake agent diagnostic: {outcome:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn in_place_snapshot_launch_passes_prompt_instead_of_from_snapshot() {
        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });

        let args = executor
            .get_agent_command(
                "sess",
                "codex",
                "gpt-5.5",
                "dogfood prompt",
                WorkingCopyMode::InPlace,
                Some("disable"),
                None,
                Some("dirty:/repo".to_string()),
                true,
                false,
                None,
                None,
                false,
            )
            .expect("command args");

        let expected_ah = ah_path.to_string_lossy().to_string();
        assert_eq!(args.first().map(String::as_str), Some(expected_ah.as_str()));
        assert!(
            !args.iter().any(|arg| arg == "--from-snapshot"),
            "in-place launch must not pass --from-snapshot; args={args:?}"
        );
        assert!(
            args.iter().any(|arg| arg == "dogfood prompt"),
            "launcher command must receive the prompt as positional input; args={args:?}"
        );
        assert!(
            args.windows(2).any(|window| window == ["--working-copy", "in-place"]),
            "in-place launch must pass --working-copy in-place; args={args:?}"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn acp_launch_passes_prompt_as_flag_before_bridge_command() {
        use crate::task_manager::TaskLaunchParams;
        use ah_domain_types::{
            AcpLaunchCommand, AgentChoice, AgentOutputConfig, AgentSoftware, AgentSoftwareBuild,
            AgentUiStyle, OutputFormat,
        };

        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });

        let params = TaskLaunchParams::builder()
            .repository("https://github.com/test/repo".to_string())
            .branch("main".to_string())
            .working_copy_mode(WorkingCopyMode::InPlace)
            .description("implement the task".to_string())
            .agents(vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "test-model".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: Some(AcpLaunchCommand {
                    binary: "mock-agent".into(),
                    args: vec!["--scenario".to_string(), "scenario.yaml".to_string()],
                }),
                tier: None,
            }])
            .agent_type(AgentSoftware::Codex)
            .task_id("test-task-id".to_string())
            .record(true)
            .output_config(AgentOutputConfig {
                output_format: OutputFormat::Text,
                agent_ui_style: AgentUiStyle::Ah,
                non_interactive: false,
            })
            .build()
            .expect("params build");

        let model = params.models()[0].clone();
        let session_socket = temp.path().join("session.sock");
        let args = executor
            .get_agent_command_with_options(
                &params,
                &model,
                AgentCommandContext {
                    session_id: "sess",
                    cwd: Some(temp.path()),
                    snapshot_id: None,
                    task_manager_socket_path: Some("/tmp/task-manager.sock"),
                    session_socket_path: Some(&session_socket),
                },
            )
            .expect("command args");

        let separator = args.iter().position(|arg| arg == "--").expect("record command separator");
        let inner = &args[separator + 1..];

        assert!(
            inner.len() >= 4
                && Path::new(&inner[0]).file_stem().and_then(|s| s.to_str()) == Some("ah")
                && inner[1] == "acp"
                && inner[2] == "client"
                // No sandbox request: no selection, the launcher's default.
                && !inner.iter().any(|arg| arg == "--no-sandbox"),
            "expected recorded ACP bridge command, got args={args:?}"
        );

        let prompt_flag = inner
            .iter()
            .position(|arg| arg == "--prompt")
            .expect("ACP command should pass prompt as a named flag");
        assert_eq!(
            inner.get(prompt_flag + 1).map(String::as_str),
            Some("implement the task")
        );

        let bridge_flag = inner
            .iter()
            .position(|arg| arg == "--acp-agent-cmd")
            .expect("ACP command should include bridge launch command");
        assert!(
            prompt_flag < bridge_flag,
            "prompt flag should precede --acp-agent-cmd so the task text cannot be parsed as the bridge command; inner={inner:?}"
        );
        assert_eq!(
            inner.get(bridge_flag + 1).map(String::as_str),
            Some("mock-agent --scenario scenario.yaml")
        );
    }

    fn assert_arg_count(args: &[String], arg: &str, expected: usize) {
        assert_eq!(
            args.iter().filter(|value| value.as_str() == arg).count(),
            expected,
            "expected {arg} to appear {expected} time(s), got args={args:?}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn recording_path_from_agent_env_uses_explicit_ah_home() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let env = vec![(
            "AH_HOME".to_string(),
            temp.path().to_string_lossy().to_string(),
        )];

        let path =
            recording_path_from_agent_env(&env, "sess-123").expect("path from AH_HOME override");

        assert_eq!(
            path,
            temp.path().join("recordings").join("sess-123").join("recording.ahr"),
            "an `ah agent record` launch must persist into the session's own \
             recording directory, the one readers resolve from a session id"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn rewrite_out_file_arg_updates_recording_command_path() {
        let mut args = vec![
            "ah".to_string(),
            "agent".to_string(),
            "record".to_string(),
            "--out-file".to_string(),
            "/tmp/original.ahr".to_string(),
            "--".to_string(),
            "ah".to_string(),
            "codex".to_string(),
        ];
        let replacement = PathBuf::from("/tmp/isolated/recordings/sess/recording.ahr");

        assert!(rewrite_out_file_arg(&mut args, &replacement));

        assert_eq!(args[4], replacement.to_string_lossy().as_ref());
    }

    #[test]
    #[serial_test::serial(env)]
    fn recording_command_includes_session_socket_once_for_native_agents() {
        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });

        let session_socket = temp.path().join("session.sock");
        let args = executor
            .get_agent_command(
                "sess",
                "opencode",
                "model",
                "prompt",
                WorkingCopyMode::InPlace,
                None,
                Some(temp.path()),
                None,
                true,
                false,
                Some("/tmp/task-manager.sock"),
                Some(&session_socket),
                true,
            )
            .expect("command args");

        assert!(args.iter().any(|arg| arg == "--passthrough"));
        assert_arg_count(&args, "--session-socket", 1);
        assert_arg_count(&args, "--task-manager-socket", 1);
        let separator = args.iter().position(|arg| arg == "--").expect("record separator");
        let recorder_args = &args[..separator];
        assert!(
            recorder_args.windows(2).any(|pair| pair == ["--agent-software", "opencode"]),
            "outer recorder must receive the native session format; args={args:?}"
        );
        assert!(
            recorder_args.windows(2).any(|pair| {
                pair[0] == "--repo" && pair[1].as_str() == temp.path().to_string_lossy().as_ref()
            }),
            "outer recorder must receive the canonical launch workspace; args={args:?}"
        );
        assert!(
            args.windows(2).any(|w| w[0] == "--session-socket"
                && w[1].as_str() == session_socket.to_string_lossy().as_ref()),
            "session socket path missing from args={args:?}"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn recording_command_disables_inner_recorder_for_direct_launchers() {
        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });

        let session_socket = temp.path().join("session.sock");
        let args = executor
            .get_agent_command(
                "sess",
                "codex",
                "model",
                "prompt",
                WorkingCopyMode::InPlace,
                None,
                Some(temp.path()),
                None,
                true,
                false,
                Some("/tmp/task-manager.sock"),
                Some(&session_socket),
                true,
            )
            .expect("command args");

        assert!(args.windows(3).any(|w| w == ["agent", "record", "--session-id"]));
        assert_arg_count(&args, "--no-record", 1);

        let separator = args.iter().position(|arg| arg == "--").expect("record command separator");
        let inner = &args[separator + 1..];
        // File stem matches "ah" on both unix (file_name = "ah") and Windows
        // (file_name = "ah.exe").
        assert!(
            inner.len() >= 4
                && Path::new(&inner[0]).file_stem().and_then(|s| s.to_str()) == Some("ah")
                && inner[1] == "codex"
                && inner[2] == "--no-record"
                // No sandbox request: no selection, the launcher's default.
                && !inner.iter().any(|arg| arg == "--no-sandbox"),
            "expected recorded codex launcher to disable inner recording, got args={args:?}"
        );
    }

    /// The sandbox request of a launch the execution core builds, as the
    /// launcher's selection (Sandbox Profiles SBP-M3, decision B, 2026-12-01:
    /// `specs/CLI/sandbox.md` § Sandbox Profile Selection and Shared Flags).
    ///
    /// No request (no spec, no profile: a REST task with no `sandbox`, the
    /// TUI's instruction launch) selects nothing, so the launcher's resolver
    /// picks its default, `local`; before the decision it was `--no-sandbox`.
    /// A caller that needs the host names `disabled` and its agent gets
    /// `--no-sandbox` (`ah implement --no-sandbox` reaches here as REST's
    /// `sandbox.profile = "disabled"`); another name is `--sandbox-profile`.
    #[test]
    #[serial_test::serial(env)]
    fn a_launch_without_a_sandbox_request_selects_nothing_and_disabled_is_explicit() {
        use crate::task_manager::TaskLaunchParams;
        use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};

        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });

        let command = |software: AgentSoftware, profile: Option<&str>| {
            let mut builder = TaskLaunchParams::builder()
                .repository("https://github.com/test/repo".to_string())
                .branch("main".to_string())
                .working_copy_mode(WorkingCopyMode::InPlace)
                .description("sandbox request".to_string())
                .agents(vec![AgentChoice {
                    agent: AgentSoftwareBuild {
                        software,
                        version: "latest".to_string(),
                    },
                    model: "some-model".to_string(),
                    count: 1,
                    settings: std::collections::HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                    tier: None,
                }])
                .agent_type(software)
                .task_id("test-task-id".to_string())
                .record(false);
            if let Some(profile) = profile {
                builder = builder.sandbox_profile(profile.to_string());
            }
            let params = builder.build().expect("params build");
            let model = params.models()[0].clone();
            executor
                .get_agent_command_with_options(
                    &params,
                    &model,
                    AgentCommandContext {
                        session_id: "sess",
                        cwd: Some(temp.path()),
                        snapshot_id: None,
                        task_manager_socket_path: None,
                        session_socket_path: None,
                    },
                )
                .expect("command args")
        };
        let count = |args: &[String], flag: &str| args.iter().filter(|a| *a == flag).count();
        let selection = [
            "--no-sandbox",
            "--sandbox",
            "--sandbox-profile",
            "--sandbox-type",
        ];

        // A direct launcher (codex), `ah acp client` and `ah agent start`
        // (a cloud agent, which has no launcher) alike.
        for software in [
            AgentSoftware::Codex,
            AgentSoftware::Acp,
            AgentSoftware::CloudCodex,
        ] {
            let unrequested = command(software, None);
            for flag in selection {
                assert_eq!(
                    count(&unrequested, flag),
                    0,
                    "{software:?}: no request selects nothing ({flag}), got args={unrequested:?}"
                );
            }
            // `local` is the default: it selects nothing either.
            assert_eq!(
                command(software, Some("local")),
                unrequested,
                "{software:?}"
            );

            let host = command(software, Some("disabled"));
            assert_eq!(
                count(&host, "--no-sandbox"),
                1,
                "{software:?}: disabled is one --no-sandbox, got args={host:?}"
            );
            assert_eq!(count(&host, "--sandbox-profile"), 0, "{host:?}");

            let tight = command(software, Some("default-tight"));
            assert!(
                tight.windows(2).any(|w| w == ["--sandbox-profile", "default-tight"]),
                "{software:?}: a named profile is selected, got args={tight:?}"
            );
            assert_eq!(count(&tight, "--no-sandbox"), 0, "{tight:?}");
        }
    }

    /// `ah task create --with <connector>` reaches the launched agent command:
    /// each selection becomes a `--with <selection>` pair on the launcher, in
    /// order, with any per-task `:key=value` option suffix intact. Without a
    /// selection the command carries no `--with` at all.
    #[test]
    #[serial_test::serial(env)]
    fn task_with_extensions_become_with_flags_on_the_launched_agent() {
        use crate::task_manager::TaskLaunchParams;
        use ah_domain_types::{
            AgentChoice, AgentOutputConfig, AgentSoftware, AgentSoftwareBuild, AgentUiStyle,
            OutputFormat,
        };

        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);
        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });

        let build = |selections: Option<Vec<String>>| {
            let mut builder = TaskLaunchParams::builder()
                .repository("https://github.com/test/repo".to_string())
                .branch("main".to_string())
                .working_copy_mode(WorkingCopyMode::InPlace)
                .description("reconcile the ledger".to_string())
                .agents(vec![AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Codex,
                        version: "latest".to_string(),
                    },
                    model: "gpt-5-codex".to_string(),
                    count: 1,
                    settings: std::collections::HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                    tier: None,
                }])
                .agent_type(AgentSoftware::Codex)
                .task_id("test-task-id".to_string())
                .record(false)
                .output_config(AgentOutputConfig {
                    output_format: OutputFormat::Text,
                    agent_ui_style: AgentUiStyle::Native,
                    non_interactive: false,
                });
            if let Some(selections) = selections {
                builder = builder.with_extensions(selections);
            }
            builder.build().expect("params build")
        };
        let command_for = |params: &TaskLaunchParams| {
            let model = params.models()[0].clone();
            executor
                .get_agent_command_with_options(
                    params,
                    &model,
                    AgentCommandContext {
                        session_id: "sess",
                        cwd: Some(temp.path()),
                        snapshot_id: None,
                        task_manager_socket_path: None,
                        session_socket_path: None,
                    },
                )
                .expect("command args")
        };

        let none = build(None);
        assert!(none.with_extensions().is_empty());
        assert!(!command_for(&none).iter().any(|arg| arg == "--with"));

        let some = build(Some(vec![
            "finance-suite".to_string(),
            "stripe-finance:access_mode=read-only".to_string(),
        ]));
        assert_eq!(
            some.with_extensions(),
            ["finance-suite", "stripe-finance:access_mode=read-only"]
        );
        let args = command_for(&some);
        let pairs: Vec<&str> = args
            .windows(2)
            .filter(|pair| pair[0] == "--with")
            .map(|pair| pair[1].as_str())
            .collect();
        assert_eq!(
            pairs,
            ["finance-suite", "stripe-finance:access_mode=read-only"],
            "{args:?}"
        );

        // The selections survive the daemon control-plane's JSON hop, and a
        // payload from before the field existed still deserializes.
        let round_trip: TaskLaunchParams =
            serde_json::from_str(&serde_json::to_string(&some).unwrap()).unwrap();
        assert_eq!(round_trip.with_extensions(), some.with_extensions());
        let mut legacy: serde_json::Value = serde_json::to_value(&none).unwrap();
        legacy.as_object_mut().unwrap().remove("with_extensions");
        let legacy: TaskLaunchParams = serde_json::from_value(legacy).unwrap();
        assert!(legacy.with_extensions().is_empty());
    }

    /// MiniMax Code campaign M6: with `ah minimax-code` in place, a
    /// daemon/TUI launch runs `ah minimax-code …` rather than the generic
    /// `ah agent start --agent minimax-code`.
    #[test]
    #[serial_test::serial(env)]
    fn minimax_code_launcher_command_uses_direct_launcher_shape() {
        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });

        let args = executor
            .get_agent_command(
                "sess",
                "minimax-code",
                "minimax/MiniMax-M3",
                "prompt",
                WorkingCopyMode::InPlace,
                None,
                Some(temp.path()),
                None,
                false,
                false,
                Some("/tmp/task-manager.sock"),
                None,
                true,
            )
            .expect("command args");

        assert_eq!(
            args.get(1).map(String::as_str),
            Some("minimax-code"),
            "{args:?}"
        );
        assert!(
            !args.windows(2).any(|w| w == ["agent", "start"]),
            "minimax-code must use the direct launcher path, got args={args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["--model", "minimax/MiniMax-M3"]),
            "the launcher should receive the selected model, got args={args:?}"
        );
    }

    /// Muse campaign M4: with `ah muse` in place, `has_direct_launcher()` is
    /// true for Muse, so a daemon/TUI launch runs `ah muse …` rather than the
    /// generic `ah agent start --agent muse`.
    #[test]
    #[serial_test::serial(env)]
    fn muse_launcher_command_uses_direct_launcher_shape() {
        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });

        let args = executor
            .get_agent_command(
                "sess",
                "muse",
                "muse-invented-model",
                "prompt",
                WorkingCopyMode::InPlace,
                None,
                Some(temp.path()),
                None,
                false,
                false,
                Some("/tmp/task-manager.sock"),
                None,
                true,
            )
            .expect("command args");

        assert_eq!(args.get(1).map(String::as_str), Some("muse"), "{args:?}");
        assert!(
            !args.windows(4).any(|w| w == ["agent", "start", "--agent", "muse"]),
            "muse must use the direct launcher path, got args={args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["--model", "muse-invented-model"]),
            "the muse launcher should receive the selected model, got args={args:?}"
        );
    }

    /// ZCode campaign M6: with `ah zcode` in place, `has_direct_launcher()` is
    /// true for ZCode, so a daemon/TUI launch runs `ah zcode …` rather than
    /// the generic `ah agent start --agent zcode`.
    #[test]
    #[serial_test::serial(env)]
    fn zcode_launcher_command_uses_direct_launcher_shape() {
        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });

        let args = executor
            .get_agent_command(
                "sess",
                "zcode",
                "glm-invented-model",
                "prompt",
                WorkingCopyMode::InPlace,
                None,
                Some(temp.path()),
                None,
                false,
                false,
                Some("/tmp/task-manager.sock"),
                None,
                true,
            )
            .expect("command args");

        assert_eq!(args.get(1).map(String::as_str), Some("zcode"), "{args:?}");
        assert!(
            !args.windows(4).any(|w| w == ["agent", "start", "--agent", "zcode"]),
            "zcode must use the direct launcher path, got args={args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["--model", "glm-invented-model"]),
            "the zcode launcher should receive the selected model, got args={args:?}"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn grok_launcher_command_uses_direct_launcher_shape() {
        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });

        let args = executor
            .get_agent_command(
                "sess",
                "grok",
                "grok-composer-2.5-fast",
                "prompt",
                WorkingCopyMode::InPlace,
                None,
                Some(temp.path()),
                None,
                false,
                false,
                Some("/tmp/task-manager.sock"),
                None,
                true,
            )
            .expect("command args");

        assert!(
            Path::new(&args[0]).file_stem().and_then(|s| s.to_str()) == Some("ah"),
            "expected ah binary, got args={args:?}"
        );
        assert_eq!(args.get(1).map(String::as_str), Some("grok"));
        assert!(
            !args.windows(4).any(|w| w == ["agent", "start", "--agent", "grok"]),
            "grok must use the direct launcher path, got args={args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["--model", "grok-composer-2.5-fast"]),
            "grok launcher should receive the selected model, got args={args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["--session-id", "sess"]),
            "non-recording launcher should receive task-manager session id, got args={args:?}"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn empty_model_omits_model_flag() {
        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });

        let args = executor
            .get_agent_command(
                "sess",
                "acp",
                "",
                "prompt",
                WorkingCopyMode::InPlace,
                None,
                Some(temp.path()),
                None,
                false,
                false,
                None,
                None,
                true,
            )
            .expect("command args");

        assert!(
            !args.iter().any(|arg| arg == "--model"),
            "empty launch model should not force ACP session/set_model, got args={args:?}"
        );
    }

    /// A direct launcher's prompt is an optional positional: an empty one is
    /// left out, so it neither counts as a prompt nor conflicts with a
    /// `--prompt-file` the caller appends.
    #[test]
    #[serial_test::serial(env)]
    fn an_empty_prompt_is_not_a_direct_launcher_positional() {
        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);
        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });
        let command = |prompt: &str| {
            executor
                .get_agent_command(
                    "sess",
                    "codex",
                    "",
                    prompt,
                    WorkingCopyMode::InPlace,
                    None,
                    Some(temp.path()),
                    None,
                    false,
                    false,
                    None,
                    None,
                    true,
                )
                .expect("command args")
        };

        let with_prompt = command("the turn");
        assert!(
            with_prompt.iter().any(|arg| arg == "the turn"),
            "{with_prompt:?}"
        );
        let without = command("");
        assert!(!without.iter().any(String::is_empty), "{without:?}");
        assert_eq!(
            without.len() + 1,
            with_prompt.len(),
            "{without:?} vs {with_prompt:?}"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn recording_command_disables_inner_recorder_for_grok_launcher() {
        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });

        let session_socket = temp.path().join("session.sock");
        let args = executor
            .get_agent_command(
                "sess",
                "grok",
                "grok-composer-2.5-fast",
                "prompt",
                WorkingCopyMode::InPlace,
                None,
                Some(temp.path()),
                None,
                true,
                false,
                Some("/tmp/task-manager.sock"),
                Some(&session_socket),
                true,
            )
            .expect("command args");

        assert!(args.windows(3).any(|w| w == ["agent", "record", "--session-id"]));
        assert_arg_count(&args, "--no-record", 1);
        assert_arg_count(&args, "--task-manager-socket", 1);

        let separator = args.iter().position(|arg| arg == "--").expect("record command separator");
        let inner = &args[separator + 1..];
        assert!(
            inner.len() >= 4
                && Path::new(&inner[0]).file_stem().and_then(|s| s.to_str()) == Some("ah")
                && inner[1] == "grok"
                && inner[2] == "--no-record"
                // No sandbox request: no selection, the launcher's default.
                && !inner.iter().any(|arg| arg == "--no-sandbox"),
            "expected recorded grok launcher to disable the inner recorder and explicit sandbox baseline, got args={args:?}"
        );
        assert!(
            !inner.windows(4).any(|w| w == ["agent", "start", "--agent", "grok"]),
            "recorded grok launcher must not fall back to ah agent start, got args={args:?}"
        );
    }

    /// Where `--non-interactive` lands in a recorded launch, and therefore
    /// whether the **recorder** knows the session is unattended.
    ///
    /// Settles a disagreement rather than restating the code: HD-AREQ2's
    /// `turn_ended` rule is "a halt only in an unattended session", and the
    /// recorder decides that from its own `RecordArgs`. A flag that lands
    /// after the `--` configures the inner `ah agent start` and is invisible
    /// to `ah agent record`, so a REST-, fleet- or `ah task`-launched
    /// session would look attended and have every `turn_ended` silence
    /// suppressed.
    #[test]
    #[serial_test::serial(env)]
    fn a_non_interactive_launch_tells_the_outer_recorder_it_is_unattended() {
        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });
        let model = ah_domain_types::AgentChoice {
            agent: ah_domain_types::AgentSoftwareBuild {
                software: ah_domain_types::AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-5".to_string(),
            count: 1,
            settings: Default::default(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        };
        let params = crate::task_manager::TaskLaunchParams::builder()
            .starting_point(crate::task_manager::StartingPoint::RepositoryBranch {
                repository: temp.path().to_string_lossy().to_string(),
                branch: "main".to_string(),
            })
            .working_copy_mode(WorkingCopyMode::InPlace)
            .description("An unattended launch".to_string())
            .agents(vec![model.clone()])
            .task_id("task-unattended".to_string())
            .record(true)
            .record_output(false)
            .headless(true)
            // What a delegated `CreateTaskRequest` carries
            // (`ah_rest_server::executor`'s `OutputConfig { non_interactive:
            // true, .. }`), and what `ah task --non-interactive` carries.
            .output_config(ah_domain_types::AgentOutputConfig {
                non_interactive: true,
                ..Default::default()
            })
            .build()
            .expect("task launch params");

        let args = executor
            .get_agent_command_with_options(
                &params,
                &model,
                AgentCommandContext {
                    session_id: "sess-unattended",
                    cwd: Some(temp.path()),
                    snapshot_id: None,
                    task_manager_socket_path: Some("/tmp/task-manager.sock"),
                    session_socket_path: None,
                },
            )
            .expect("command args");

        let separator = args.iter().position(|arg| arg == "--").expect("record command separator");
        let outer = &args[..separator];
        let inner = &args[separator + 1..];

        assert!(
            inner.iter().any(|arg| arg == "--non-interactive"),
            "the inner agent is told, as it always was; args={args:?}"
        );
        assert!(
            outer.iter().any(|arg| arg == "--unattended-launch"),
            "and the OUTER recorder is told too, because the attended/unattended rule for a \
             `turn_ended` silence (HD-AREQ2) is decided in the recorder and nothing else in a \
             REST, fleet or `ah task` launch tells it: `--non-interactive` goes to the inner \
             command and `--task-prompt` is set only by the direct launchers. args={args:?}"
        );

        // The control: an interactive launch says nothing, so a session a
        // person is driving is never treated as unattended.
        let interactive = crate::task_manager::TaskLaunchParams::builder()
            .starting_point(crate::task_manager::StartingPoint::RepositoryBranch {
                repository: temp.path().to_string_lossy().to_string(),
                branch: "main".to_string(),
            })
            .working_copy_mode(WorkingCopyMode::InPlace)
            .description("An attended launch".to_string())
            .agents(vec![model.clone()])
            .task_id("task-attended".to_string())
            .record(true)
            .record_output(false)
            .build()
            .expect("task launch params");
        let args = executor
            .get_agent_command_with_options(
                &interactive,
                &model,
                AgentCommandContext {
                    session_id: "sess-attended",
                    cwd: Some(temp.path()),
                    snapshot_id: None,
                    task_manager_socket_path: Some("/tmp/task-manager.sock"),
                    session_socket_path: None,
                },
            )
            .expect("command args");
        assert!(
            !args.iter().any(|arg| arg == "--unattended-launch"),
            "an interactive launch is not unattended; args={args:?}"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn recorded_command_passes_recorder_metadata_before_separator_from_launch_env() {
        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });
        let model = ah_domain_types::AgentChoice {
            agent: ah_domain_types::AgentSoftwareBuild {
                software: ah_domain_types::AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-5".to_string(),
            count: 1,
            settings: Default::default(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        };
        let remote_starting_point =
            r#"{"mode":"agentharborfs","starting_point":{"kind":"mode","mode":"clean"}}"#;
        let params = crate::task_manager::TaskLaunchParams::builder()
            .starting_point(crate::task_manager::StartingPoint::RepositoryBranch {
                repository: temp.path().to_string_lossy().to_string(),
                branch: "main".to_string(),
            })
            .working_copy_mode(WorkingCopyMode::InPlace)
            .description("Record remote session metadata".to_string())
            .agents(vec![model.clone()])
            .task_id("task-remote-metadata".to_string())
            .record(true)
            .record_output(false)
            .headless(true)
            .environment_variables(vec![
                (
                    "AH_RECORD_REMOTE_STARTING_POINT".to_string(),
                    remote_starting_point.to_string(),
                ),
                (
                    "AH_RECORD_TASK_PROMPT".to_string(),
                    "  Remote task label  ".to_string(),
                ),
                (
                    "AH_RECORD_WORKSPACE_PROVIDER".to_string(),
                    "  remote-ssh  ".to_string(),
                ),
                ("AGENT_ONLY_ENV".to_string(), "agent-value".to_string()),
                ("CODEX_HOME".to_string(), "/task/codex-home".to_string()),
                ("GEMINI_DIR".to_string(), "/task/gemini-home".to_string()),
                (
                    "OPENAI_API_KEY".to_string(),
                    "must-not-enter-argv".to_string(),
                ),
            ])
            .build()
            .expect("task launch params");

        let args = executor
            .get_agent_command_with_options(
                &params,
                &model,
                AgentCommandContext {
                    session_id: "sess-remote-metadata",
                    cwd: Some(temp.path()),
                    snapshot_id: None,
                    task_manager_socket_path: Some("/tmp/task-manager.sock"),
                    session_socket_path: None,
                },
            )
            .expect("command args");

        let separator = args.iter().position(|arg| arg == "--").expect("record command separator");
        let outer = &args[..separator];
        let inner = &args[separator + 1..];

        assert!(
            outer
                .windows(2)
                .any(|w| w[0] == "--remote-starting-point" && w[1] == remote_starting_point),
            "remote starting-point metadata must be passed to the outer recorder before --; args={args:?}"
        );
        assert!(
            outer.windows(2).any(|w| w == ["--task-prompt", "Remote task label"]),
            "task prompt metadata should be trimmed and passed to the outer recorder; args={args:?}"
        );
        assert!(
            outer.windows(2).any(|w| w == ["--workspace-provider", "remote-ssh"]),
            "workspace provider metadata should be trimmed and passed to the outer recorder; args={args:?}"
        );
        assert!(
            outer.windows(2).any(|w| w == ["--env", "CODEX_HOME=/task/codex-home"]),
            "task-scoped native home must be explicit to the outer recorder; args={args:?}"
        );
        assert!(
            outer.windows(2).any(|w| w == ["--env", "GEMINI_DIR=/task/gemini-home"]),
            "AntiGravity's task-scoped native home must be explicit to the outer recorder; args={args:?}"
        );
        assert!(
            !outer.iter().any(|arg| arg.contains("must-not-enter-argv")),
            "credential values must not be copied into outer recorder argv; args={args:?}"
        );
        // The task's variables reach the inner agent command by name only: their
        // values travel in the launch's environment (`AH_AGENT_ENV`,
        // `crate::agent_env_channel`), never on a command line, where any local
        // user can read them (`/proc/<pid>/cmdline`). Only the recorder metadata
        // and the native homes above are argv by design, and only on the outer
        // recorder.
        assert!(
            !args
                .iter()
                .any(|arg| arg == "--agent-flags" || arg.starts_with("--agent-flags=")),
            "task variables must not be forwarded as --agent-flags KEY=VALUE; args={args:?}"
        );
        for value in ["agent-value", "must-not-enter-argv"] {
            assert!(
                !args.iter().any(|arg| arg.contains(value)),
                "the value of a task variable is on the launch's command line; args={args:?}"
            );
        }
        assert!(
            !inner.iter().any(|arg| arg.contains(remote_starting_point)),
            "recorder metadata values must stay on the outer recorder only; args={args:?}"
        );
        assert!(
            inner.windows(2).any(|w| w
                == [
                    "--agent-env-names",
                    "AH_RECORD_REMOTE_STARTING_POINT,AH_RECORD_TASK_PROMPT,\
                     AH_RECORD_WORKSPACE_PROVIDER,AGENT_ONLY_ENV,CODEX_HOME,GEMINI_DIR,\
                     OPENAI_API_KEY"
                ]),
            "the inner agent command must name every task variable, in order, \
             with --agent-env-names; args={args:?}"
        );
        assert!(
            inner.windows(2).any(|w| w == ["--agent-env-session", "sess-remote-metadata"]),
            "the inner agent command must name the session its variables belong to \
             with --agent-env-session; args={args:?}"
        );
        assert!(
            !outer
                .iter()
                .any(|arg| arg == "--agent-env-names" || arg == "--agent-env-session"),
            "the names are for the inner agent command, not the recorder; args={args:?}"
        );
    }

    /// The commands [`AgentExecutor::get_agent_command_with_options`] can start
    /// an agent with, and how a task selects each.
    #[derive(Clone, Copy, Debug)]
    enum AgentFlagsRoute {
        /// `ah codex …`: an agent with a direct launcher.
        DirectLauncher,
        /// `ah agent start --agent cloud-codex …`: an agent without one.
        AgentStart,
        /// `ah acp client …`: an ACP agent under the Agent Harbor UI style.
        AcpClient,
    }

    impl AgentFlagsRoute {
        const ALL: [AgentFlagsRoute; 3] = [
            AgentFlagsRoute::DirectLauncher,
            AgentFlagsRoute::AgentStart,
            AgentFlagsRoute::AcpClient,
        ];

        /// The launch command's own words, after the `ah` binary.
        fn command_words(self) -> &'static [&'static str] {
            match self {
                AgentFlagsRoute::DirectLauncher => &["codex"],
                AgentFlagsRoute::AgentStart => &["agent", "start"],
                AgentFlagsRoute::AcpClient => &["acp", "client"],
            }
        }

        fn params(
            self,
            temp: &Path,
            record: bool,
            vars: Vec<(String, String)>,
        ) -> (
            crate::task_manager::TaskLaunchParams,
            ah_domain_types::AgentChoice,
        ) {
            let software = match self {
                AgentFlagsRoute::AgentStart => ah_domain_types::AgentSoftware::CloudCodex,
                AgentFlagsRoute::DirectLauncher | AgentFlagsRoute::AcpClient => {
                    ah_domain_types::AgentSoftware::Codex
                }
            };
            let model = ah_domain_types::AgentChoice {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software,
                    version: "latest".to_string(),
                },
                model: "gpt-5".to_string(),
                count: 1,
                settings: Default::default(),
                display_name: None,
                acp_stdio_launch_command: matches!(self, AgentFlagsRoute::AcpClient).then(|| {
                    ah_domain_types::AcpLaunchCommand {
                        binary: PathBuf::from("stub-acp-agent"),
                        args: vec!["acp".to_string()],
                    }
                }),
                tier: None,
            };
            let output_config = ah_domain_types::AgentOutputConfig {
                agent_ui_style: match self {
                    AgentFlagsRoute::AcpClient => ah_domain_types::AgentUiStyle::Ah,
                    _ => ah_domain_types::AgentUiStyle::default(),
                },
                ..Default::default()
            };
            let params = crate::task_manager::TaskLaunchParams::builder()
                .starting_point(crate::task_manager::StartingPoint::RepositoryBranch {
                    repository: temp.to_string_lossy().to_string(),
                    branch: "main".to_string(),
                })
                .working_copy_mode(WorkingCopyMode::InPlace)
                .description("agent flags route".to_string())
                .agents(vec![model.clone()])
                .task_id(format!("task-agent-flags-{self:?}-{record}"))
                .record(record)
                .record_output(false)
                .headless(true)
                .output_config(output_config)
                .environment_variables(vars)
                .build()
                .expect("task launch params");
            (params, model)
        }
    }

    /// On every route, recorded or not, a task variable's value is on no
    /// argument of the launch command, and the launch command names the
    /// variables (`--agent-env-names`), and only names them. The values reach
    /// the agent through the launch's environment
    /// (`agent_flags_launch_env_round_trips_through_the_reader_on_every_route`).
    #[test]
    #[serial_test::serial(env)]
    fn agent_flags_values_never_enter_argv_on_any_route() {
        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);
        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });
        let sentinel = format!("MUST-NOT-APPEAR-{:x}", std::process::id());
        let vars = vec![
            ("TASK_API_TOKEN".to_string(), sentinel.clone()),
            (
                "TASK_SPACED_VALUE".to_string(),
                format!("two words = {sentinel} 'q' $(true)"),
            ),
        ];

        for route in AgentFlagsRoute::ALL {
            for record in [false, true] {
                let (params, model) = route.params(temp.path(), record, vars.clone());
                let args = executor
                    .get_agent_command_with_options(
                        &params,
                        &model,
                        AgentCommandContext {
                            session_id: "sess-agent-flags-route",
                            cwd: Some(temp.path()),
                            snapshot_id: None,
                            task_manager_socket_path: record.then_some("/tmp/task-manager.sock"),
                            session_socket_path: None,
                        },
                    )
                    .expect("command args");
                let context = format!("route={route:?} record={record} args={args:?}");

                assert!(
                    !args.iter().any(|arg| arg.contains(&sentinel)),
                    "a task variable's value is on the launch's command line; {context}"
                );
                assert!(
                    !args
                        .iter()
                        .any(|arg| arg == "--agent-flags" || arg.starts_with("--agent-flags=")),
                    "no --agent-flags on the launch command; {context}"
                );
                // The launch command is the inner one when recording (after `--`).
                let inner = match args.iter().position(|arg| arg == "--") {
                    Some(separator) if record => &args[separator + 1..],
                    _ => &args[..],
                };
                assert_eq!(
                    inner.get(1..1 + route.command_words().len()),
                    Some(
                        route
                            .command_words()
                            .iter()
                            .map(|word| word.to_string())
                            .collect::<Vec<_>>()
                            .as_slice()
                    ),
                    "the route's launch command; {context}"
                );
                let named: Vec<&[String]> =
                    inner.windows(2).filter(|pair| pair[0] == "--agent-env-names").collect();
                assert_eq!(
                    named,
                    [[
                        "--agent-env-names".to_string(),
                        "TASK_API_TOKEN,TASK_SPACED_VALUE".to_string()
                    ]
                    .as_slice()],
                    "the launch command names the task variables once, in order; {context}"
                );
                let bound: Vec<&[String]> =
                    inner.windows(2).filter(|pair| pair[0] == "--agent-env-session").collect();
                assert_eq!(
                    bound,
                    [[
                        "--agent-env-session".to_string(),
                        "sess-agent-flags-route".to_string()
                    ]
                    .as_slice()],
                    "the launch command names the session its variables belong to; {context}"
                );
            }
        }
    }

    /// On every route, recorded or not, the launch command's names and the
    /// launch environment's channel read back, through the reader the
    /// launcher calls, as exactly the task's variables; a task without
    /// variables adds neither.
    #[test]
    #[serial_test::serial(env)]
    fn agent_flags_launch_env_round_trips_through_the_reader_on_every_route() {
        use crate::agent_env_channel::{
            AGENT_ENV_NAMES_FLAG, AGENT_ENV_SESSION_FLAG, AGENT_ENV_VAR, read_agent_env,
        };

        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);
        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });
        let vars = vec![
            ("OPENAI_API_KEY".to_string(), "sk-round-trip".to_string()),
            (
                "SPACED".to_string(),
                " two words = 'q' $(true) \"x\"\n".to_string(),
            ),
            ("EMPTY".to_string(), String::new()),
        ];

        for route in AgentFlagsRoute::ALL {
            for record in [false, true] {
                for task_vars in [vars.clone(), Vec::new()] {
                    let (params, model) = route.params(temp.path(), record, task_vars.clone());
                    let args = executor
                        .get_agent_command_with_options(
                            &params,
                            &model,
                            AgentCommandContext {
                                session_id: "sess-agent-flags-round-trip",
                                cwd: Some(temp.path()),
                                snapshot_id: None,
                                task_manager_socket_path: record
                                    .then_some("/tmp/task-manager.sock"),
                                session_socket_path: None,
                            },
                        )
                        .expect("command args");
                    let env =
                        AgentExecutor::agent_command_env(&params, "sess-agent-flags-round-trip")
                            .expect("launch env");
                    let context = format!(
                        "route={route:?} record={record} vars={} args={args:?}",
                        task_vars.len()
                    );

                    let names: Vec<&String> = args
                        .windows(2)
                        .filter(|pair| pair[0] == AGENT_ENV_NAMES_FLAG)
                        .map(|pair| &pair[1])
                        .collect();
                    assert_eq!(
                        names.len(),
                        usize::from(!task_vars.is_empty()),
                        "names only when the task has variables; {context}"
                    );
                    assert_eq!(
                        env.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(),
                        if task_vars.is_empty() {
                            vec![]
                        } else {
                            vec![AGENT_ENV_VAR]
                        },
                        "the launch environment is the channel, when there are variables; \
                         {context}"
                    );
                    let sessions: Vec<&String> = args
                        .windows(2)
                        .filter(|pair| pair[0] == AGENT_ENV_SESSION_FLAG)
                        .map(|pair| &pair[1])
                        .collect();
                    assert_eq!(
                        sessions,
                        if task_vars.is_empty() {
                            vec![]
                        } else {
                            vec!["sess-agent-flags-round-trip"]
                        },
                        "the session, when the task has variables; {context}"
                    );
                    let names_arg = names.first().map(|names| names.as_str()).unwrap_or("");
                    let session_arg = sessions.first().map(|session| session.as_str());
                    let channel = env.first().map(|(_, value)| std::ffi::OsString::from(value));
                    assert_eq!(
                        read_agent_env(names_arg, session_arg, channel.as_deref()),
                        Ok(task_vars.clone()),
                        "the launcher reads back exactly the task's variables; {context}"
                    );
                    if !task_vars.is_empty() {
                        assert!(
                            matches!(
                                read_agent_env(
                                    names_arg,
                                    Some("sess-another-launch"),
                                    channel.as_deref()
                                ),
                                Err(crate::agent_env_channel::AgentEnvChannelError::SessionMismatch { .. })
                            ),
                            "another launch never reads this launch's channel; {context}"
                        );
                    }
                }
            }
        }
    }

    /// A variable the channel cannot carry fails the launch before anything
    /// starts, from both halves of the launch, and the error names the
    /// variable without showing its value.
    #[test]
    #[serial_test::serial(env)]
    fn agent_flags_unusable_variables_fail_the_launch_without_showing_values() {
        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);
        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });
        let secret = "sk-shown-nowhere";
        for (name, value) in [
            ("NOT-A-NAME", secret.to_string()),
            ("NUL_IN_VALUE", format!("{secret}\0tail")),
            ("AH_AGENT_ENV", secret.to_string()),
        ] {
            let (params, model) = AgentFlagsRoute::AgentStart.params(
                temp.path(),
                false,
                vec![(name.to_string(), value)],
            );
            let errors = [
                executor
                    .get_agent_command_with_options(
                        &params,
                        &model,
                        AgentCommandContext {
                            session_id: "sess-agent-flags-refused",
                            cwd: Some(temp.path()),
                            snapshot_id: None,
                            task_manager_socket_path: None,
                            session_socket_path: None,
                        },
                    )
                    .expect_err("the command is refused"),
                AgentExecutor::agent_command_env(&params, "sess-agent-flags-refused")
                    .expect_err("the env is refused"),
            ];
            for error in errors {
                assert!(error.contains(name), "the error names {name}: {error}");
                assert!(!error.contains(secret), "the error shows a value: {error}");
            }
        }
    }

    #[test]
    #[serial_test::serial(env)]
    fn recording_command_includes_session_socket_once_for_acp_agents() {
        let _env_guard = ENV_LOCK.blocking_lock();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = create_fake_ah(&temp);
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });

        let session_socket = temp.path().join("session.sock");
        let args = executor
            .get_agent_command(
                "sess",
                "acp",
                "model",
                "prompt",
                WorkingCopyMode::InPlace,
                None,
                Some(temp.path()),
                None,
                true,
                false,
                Some("/tmp/task-manager.sock"),
                Some(&session_socket),
                true,
            )
            .expect("command args");

        assert!(args.iter().any(|arg| arg == "--passthrough"));
        assert_arg_count(&args, "--session-socket", 1);
        assert_arg_count(&args, "--task-manager-socket", 1);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    #[serial_test::serial(env)]
    async fn aborting_spawned_agent_handle_kills_grandchildren() {
        use std::os::unix::fs::PermissionsExt;

        let _env_guard = ENV_LOCK.lock().await;
        let temp = tempfile::TempDir::new().expect("tempdir");
        let ah_path = temp.path().join("ah");
        let child_pid_file = temp.path().join("grandchild.pid");
        std::fs::write(
            &ah_path,
            b"#!/bin/sh\n\
              (while :; do sleep 1; done) &\n\
              echo $! > \"$AH_TEST_CHILD_PID_FILE\"\n\
              while :; do sleep 1; done\n",
        )
        .expect("write fake ah");
        let mut perms = std::fs::metadata(&ah_path).expect("metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&ah_path, perms).expect("chmod fake ah");
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });
        let handle = executor
            .spawn_agent_process_with_env(
                "sess-grandchild-kill",
                "codex",
                "gpt-5.5",
                "prompt",
                WorkingCopyMode::InPlace,
                Some(temp.path()),
                None,
                None,
                None,
                vec![(
                    "AH_TEST_CHILD_PID_FILE".to_string(),
                    child_pid_file.to_string_lossy().to_string(),
                )],
                Vec::new(),
                true,
            )
            .await
            .expect("spawn fake agent process");

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while !child_pid_file.exists() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "fake agent did not report its grandchild pid"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let child_pid: i32 = std::fs::read_to_string(&child_pid_file)
            .expect("read grandchild pid")
            .trim()
            .parse()
            .expect("parse grandchild pid");

        handle.abort();
        let _ = handle.await;

        let killed = wait_until_process_exits(child_pid, std::time::Duration::from_secs(2)).await;
        if !killed {
            // SAFETY: this is test cleanup for a known child PID written by the
            // fake launcher.
            unsafe {
                libc::kill(child_pid, libc::SIGKILL);
            }
        }
        assert!(
            killed,
            "aborting the agent executor handle must kill the launched process group"
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    #[serial_test::serial(env)]
    async fn aborting_output_drain_after_launcher_exit_kills_grandchildren() {
        use std::os::unix::fs::PermissionsExt;

        let _env_guard = ENV_LOCK.lock().await;
        let temp = tempfile::TempDir::new().expect("tempdir");
        let log_dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-core-agent-executor");
        std::fs::create_dir_all(&log_dir).expect("create agent executor test log directory");
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let log_path = log_dir.join(format!(
            "aborting_output_drain_after_launcher_exit_kills_grandchildren-{}-{timestamp}.log",
            std::process::id()
        ));
        std::fs::write(
            &log_path,
            "starting launcher-exit process-tree cancellation regression\n",
        )
        .expect("create test log");

        let ah_path = temp.path().join("ah");
        let parent_pid_file = temp.path().join("launcher.pid");
        let child_pid_file = temp.path().join("grandchild.pid");
        std::fs::write(
            &ah_path,
            b"#!/bin/sh\n\
              echo $$ > \"$AH_TEST_PARENT_PID_FILE\"\n\
              (while :; do sleep 1; done) &\n\
              echo $! > \"$AH_TEST_CHILD_PID_FILE\"\n\
              exit 0\n",
        )
        .expect("write fake ah");
        let mut perms = std::fs::metadata(&ah_path).expect("metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&ah_path, perms).expect("chmod fake ah");
        let _restore_ah_bin = RestoreEnv::set_path("AH_BIN", &ah_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });
        let handle = executor
            .spawn_agent_process_with_env(
                "sess-output-drain-grandchild-kill",
                "codex",
                "gpt-5.5",
                "prompt",
                WorkingCopyMode::InPlace,
                Some(temp.path()),
                None,
                None,
                None,
                vec![
                    (
                        "AH_TEST_PARENT_PID_FILE".to_string(),
                        parent_pid_file.to_string_lossy().to_string(),
                    ),
                    (
                        "AH_TEST_CHILD_PID_FILE".to_string(),
                        child_pid_file.to_string_lossy().to_string(),
                    ),
                ],
                Vec::new(),
                true,
            )
            .await
            .expect("spawn fake agent process");

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while !parent_pid_file.exists() || !child_pid_file.exists() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "fake agent did not report its process ids; log={}",
                log_path.display()
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let parent_pid: i32 = std::fs::read_to_string(&parent_pid_file)
            .expect("read launcher pid")
            .trim()
            .parse()
            .expect("parse launcher pid");
        let child_pid: i32 = std::fs::read_to_string(&child_pid_file)
            .expect("read grandchild pid")
            .trim()
            .parse()
            .expect("parse grandchild pid");

        // The owner retains the exited root's PID until retirement so group
        // signalling cannot target a recycled PID. Observe root exit, not reap:
        // kill(pid, 0) only becomes false after the drain timeout has finished.
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while handle.phase() != 2 {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "fake launcher should exit before cancellation; log={}",
                log_path.display()
            )
        });
        assert!(
            !handle.is_finished(),
            "grandchild should keep the inherited output pipe open; log={}",
            log_path.display()
        );

        handle.abort();
        let _ = handle.await;

        let killed = wait_until_process_exits(child_pid, std::time::Duration::from_secs(2)).await;
        if !killed {
            // SAFETY: this is test cleanup for the dedicated process group whose
            // leader PID was written by the fake launcher.
            unsafe {
                libc::kill(-parent_pid, libc::SIGKILL);
            }
        }
        std::fs::write(
            &log_path,
            format!(
                "launcher_pid={parent_pid}\ngrandchild_pid={child_pid}\n\
                 launcher_exited=true\ngrandchild_killed={killed}\n"
            ),
        )
        .expect("finalize test log");
        assert!(
            killed,
            "aborting output drain must kill the launched process group; log={}",
            log_path.display()
        );
    }

    #[cfg(unix)]
    async fn wait_until_process_exits(pid: i32, timeout: std::time::Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            // SAFETY: signal 0 only probes process existence.
            let alive = unsafe { libc::kill(pid, 0) == 0 };
            if !alive {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// Test that `resolve_exe_path` returns the canonical path for a valid file.
    #[test]
    #[serial_test::parallel(env)]
    fn resolve_exe_path_returns_canonical_for_valid_file() {
        let tmp = tempfile::NamedTempFile::new().expect("create tempfile");
        let path = tmp.path().to_path_buf();

        let result = resolve_exe_path(path.clone()).expect("should resolve");
        // Canonical path should be absolute and point to the same file
        assert!(result.is_absolute());
        assert!(result.exists());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn workspace_ah_from_current_exe_uses_target_sibling_binary() {
        use std::fs;

        let tmp = tempfile::TempDir::new().expect("create tempdir");
        let deps_dir = tmp.path().join("target").join("debug").join("deps");
        fs::create_dir_all(&deps_dir).expect("create deps dir");

        let current_exe = deps_dir.join("matrix_agent_actions-abc123");
        fs::write(&current_exe, b"test").expect("write test binary");

        let expected_ah = {
            #[cfg(windows)]
            {
                deps_dir.parent().expect("deps dir parent").join("ah.exe")
            }
            #[cfg(not(windows))]
            {
                deps_dir.parent().expect("deps dir parent").join("ah")
            }
        };
        fs::write(&expected_ah, b"ah").expect("write ah binary");

        let result = workspace_ah_from_current_exe(&current_exe);
        assert_eq!(result, Some(expected_ah));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn workspace_ah_from_current_exe_returns_none_outside_deps_dir() {
        use std::fs;

        let tmp = tempfile::TempDir::new().expect("create tempdir");
        let current_exe = tmp.path().join("target").join("debug").join("ah-rest-server");
        fs::create_dir_all(current_exe.parent().expect("parent dir")).expect("create parent");
        fs::write(&current_exe, b"test").expect("write test binary");

        assert!(workspace_ah_from_current_exe(&current_exe).is_none());
    }

    /// Test that `resolve_exe_path` strips " (deleted)" suffix and returns the
    /// replacement binary path when the file exists at the stripped location.
    /// This simulates the Linux /proc/self/exe behavior after `cargo build`
    /// replaces a binary while the process is running.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn resolve_exe_path_handles_deleted_suffix_with_replacement() {
        use std::fs;

        let tmp_dir = tempfile::TempDir::new().expect("create tempdir");
        let real_binary = tmp_dir.path().join("ah");
        fs::write(&real_binary, b"#!/bin/sh\nexit 0\n").expect("write fake binary");

        // Simulate the Linux " (deleted)" path — the file at the *deleted* path
        // doesn't exist, but the stripped path does (the replacement binary).
        let deleted_path = PathBuf::from(format!("{} (deleted)", real_binary.display()));
        // The deleted_path itself must NOT exist on disk (that's the whole point)
        assert!(
            !deleted_path.exists(),
            "deleted_path should not exist on disk"
        );

        let result = resolve_exe_path(deleted_path).expect("should resolve via stripping");
        assert_eq!(result, real_binary);
    }

    /// Test that `resolve_exe_path` returns the raw path when the " (deleted)"
    /// suffix is present but no replacement binary exists at the stripped path.
    /// This allows the caller to fall back to PATH lookup.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn resolve_exe_path_returns_raw_when_deleted_and_no_replacement() {
        let deleted_path = PathBuf::from("/tmp/nonexistent-ah-binary-for-test-12345 (deleted)");
        // Neither the deleted path nor the stripped path should exist
        assert!(!deleted_path.exists());
        assert!(!PathBuf::from("/tmp/nonexistent-ah-binary-for-test-12345").exists());

        let result = resolve_exe_path(deleted_path.clone()).expect("should return raw path");
        assert_eq!(result, deleted_path);
    }

    /// Test that `resolve_exe_path` returns an error for a non-existent path
    /// that does NOT have the " (deleted)" suffix — this is a genuine failure.
    #[test]
    #[serial_test::parallel(env)]
    fn resolve_exe_path_errors_on_nonexistent_without_deleted_suffix() {
        let bad_path = PathBuf::from("/tmp/definitely-does-not-exist-73821");
        assert!(!bad_path.exists());

        let result = resolve_exe_path(bad_path);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Failed to canonicalize executable path"));
    }

    /// Verifies that an empty SandboxConfig produces no CLI arguments.
    #[test]
    #[serial_test::parallel(env)]
    fn test_sandbox_config_to_cli_args_empty_config() {
        let config = SandboxConfig::default();
        let args = AgentExecutor::sandbox_config_to_cli_args(&config);
        assert!(args.is_empty(), "Default config should produce no args");
    }

    /// Verifies that `allow_network: Some(true)` produces `--allow-network`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_sandbox_config_to_cli_args_allow_network() {
        let config = SandboxConfig {
            allow_network: Some(true),
            ..Default::default()
        };
        let args = AgentExecutor::sandbox_config_to_cli_args(&config);
        assert_eq!(args, vec!["--allow-network", "true"]);
    }

    /// Verifies that `allow_network: Some(false)` is preserved at the executor boundary.
    #[test]
    #[serial_test::parallel(env)]
    fn test_sandbox_config_to_cli_args_allow_network_false() {
        let config = SandboxConfig {
            allow_network: Some(false),
            ..Default::default()
        };
        let args = AgentExecutor::sandbox_config_to_cli_args(&config);
        assert_eq!(args, vec!["--allow-network", "false"]);
    }

    /// Verifies that `containers: Some(true)` produces `--allow-containers`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_sandbox_config_to_cli_args_containers() {
        let config = SandboxConfig {
            containers: Some(true),
            ..Default::default()
        };
        let args = AgentExecutor::sandbox_config_to_cli_args(&config);
        assert_eq!(args, vec!["--allow-containers", "true"]);
    }

    /// Verifies that `vm: Some(true)` produces the documented VM flag.
    #[test]
    #[serial_test::parallel(env)]
    fn test_sandbox_config_to_cli_args_vm() {
        let config = SandboxConfig {
            vm: Some(true),
            ..Default::default()
        };
        let args = AgentExecutor::sandbox_config_to_cli_args(&config);
        assert_eq!(args, vec!["--allow-vms", "true"]);
    }

    /// Verifies that `allow_kvm: Some(false)` is preserved even when VM support is enabled.
    #[test]
    #[serial_test::parallel(env)]
    fn test_sandbox_config_to_cli_args_vm_respects_allow_kvm_false() {
        let config = SandboxConfig {
            vm: Some(true),
            allow_kvm: Some(false),
            ..Default::default()
        };
        let args = AgentExecutor::sandbox_config_to_cli_args(&config);
        assert_eq!(args, vec!["--allow-vms", "true", "--allow-kvm", "false"]);
    }

    /// Verifies that `allow_kvm: Some(true)` without `vm` also enables VM workloads.
    #[test]
    #[serial_test::parallel(env)]
    fn test_sandbox_config_to_cli_args_allow_kvm_standalone() {
        let config = SandboxConfig {
            allow_kvm: Some(true),
            ..Default::default()
        };
        let args = AgentExecutor::sandbox_config_to_cli_args(&config);
        assert_eq!(args, vec!["--allow-vms", "true", "--allow-kvm", "true"]);
    }

    /// Verifies that runtime-only sandbox settings are not leaked to agent launch commands.
    #[test]
    #[serial_test::parallel(env)]
    fn test_sandbox_config_to_cli_args_omits_runtime_only_settings() {
        let config = SandboxConfig {
            debug: Some(false),
            mode: Some(SandboxMode::Static),
            blacklist_paths: vec![
                "/home/user/.ssh".to_string(),
                "/home/user/.gnupg".to_string(),
            ],
            rw_paths: vec!["/home/user/project".to_string()],
            overlay_paths: vec!["/usr/local".to_string(), "/opt".to_string()],
            tmpfs_size: Some("512m".to_string()),
            limits: Some(SandboxLimits {
                pids_max: Some(2048),
                memory_max: Some("4G".to_string()),
                memory_high: Some("2G".to_string()),
                cpu_max: Some("160000 100000".to_string()),
                io_max: Some("8:0 rbps=1048576".to_string()),
            }),
            ..Default::default()
        };
        let args = AgentExecutor::sandbox_config_to_cli_args(&config);
        assert!(
            args.is_empty(),
            "runtime-only sandbox settings should remain session metadata, not launch args"
        );
    }

    /// Verifies that a comprehensive config with all options produces correct CLI arguments.
    #[test]
    #[serial_test::parallel(env)]
    fn test_sandbox_config_to_cli_args_comprehensive() {
        let config = SandboxConfig {
            mode: Some(SandboxMode::Static),
            profile: None,
            debug: Some(false),
            allow_network: Some(true),
            containers: Some(true),
            vm: Some(true),
            allow_kvm: Some(true), // Redundant with vm, but should not duplicate --allow-kvm
            rw_paths: vec!["/home/user/project".to_string()],
            overlay_paths: vec!["/usr/local".to_string()],
            blacklist_paths: vec!["/home/user/.ssh".to_string()],
            ro_paths: Vec::new(),
            tmpfs_size: Some("256m".to_string()),
            limits: Some(SandboxLimits {
                pids_max: Some(1024),
                memory_max: Some("2G".to_string()),
                memory_high: None,
                cpu_max: None,
                io_max: None,
            }),
            mmap_exec_policy: None,
            mmap_exec_allowlist: Vec::new(),
            allow_escape: None,
            sudo: None,
            read_only_workspace: None,
        };
        let args = AgentExecutor::sandbox_config_to_cli_args(&config);

        // Verify expected arguments are present
        assert!(args.contains(&"--allow-network".to_string()));
        assert!(args.contains(&"--allow-containers".to_string()));
        assert!(args.contains(&"--allow-vms".to_string()));
        assert!(args.contains(&"--allow-kvm".to_string()));
        assert!(!args.contains(&"--no-debug".to_string()));
        assert!(!args.contains(&"--sandbox-mode".to_string()));
        assert!(!args.contains(&"--blacklist-path".to_string()));
        assert!(!args.contains(&"--rw-path".to_string()));
        assert!(!args.contains(&"--overlay-path".to_string()));
        assert!(!args.contains(&"--tmpfs-size".to_string()));
        assert!(!args.contains(&"--pids-max".to_string()));
        assert!(!args.contains(&"--memory-max".to_string()));

        // When vm=true, --allow-kvm should appear exactly once (not duplicated)
        let kvm_count = args.iter().filter(|&a| a == "--allow-kvm").count();
        assert_eq!(kvm_count, 1, "--allow-kvm should appear exactly once");
    }

    /// Verifies that empty path lists produce no path-related arguments.
    #[test]
    #[serial_test::parallel(env)]
    fn test_sandbox_config_to_cli_args_empty_paths() {
        let config = SandboxConfig {
            rw_paths: vec![],
            overlay_paths: vec![],
            blacklist_paths: vec![],
            ..Default::default()
        };
        let args = AgentExecutor::sandbox_config_to_cli_args(&config);
        assert!(args.is_empty(), "Empty paths should produce no args");
    }
}
