// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Native TUI Harness Implementation (M12)
//!
//! This module implements the TestHarness trait for Native TUI mode testing,
//! enabling scenario execution through the agent's native terminal interface
//! rather than through the ACP protocol.
//!
//! # Architecture
//!
//! The NativeTuiHarness uses:
//! - **PTY (pseudo-terminal)**: Spawns the agent in a PTY for native TUI interaction
//! - **LLM API Proxy**: Plays back scenario responses via the LLM API
//! - **Session File Watcher**: Monitors the agent's session file for events
//! - **Event Conversion**: Converts SessionFileEvents to TestEvents
//!
//! # Key Differences from ACP Client Harness
//!
//! Unlike the AcpClientHarness which communicates directly with agents via ACP:
//! - Agent runs in Native TUI mode (not ACP mode)
//! - Input is sent via PTY stdin (simulating terminal keyboard input)
//! - Events are captured by watching the agent's session file
//! - No direct ACP JSON-RPC communication
//!
//! # Event Flow
//!
//! ```text
//! User Prompt → PTY stdin → Agent (Native TUI Mode)
//!                               │
//!                               ├── LLM API Proxy (scenario playback)
//!                               │
//!                               └── Session File
//!                                      │
//!                                      ▼
//!                               SessionFileWatcher
//!                                      │
//!                                      ▼
//!                               SessionFileEvent → TestEvent
//! ```
//!
//! # Usage
//!
//! ```rust,ignore
//! use acp_client_runs_scenario::native_tui_harness::NativeTuiHarnessBuilder;
//! use acp_client_runs_scenario::agent_types::AgentType;
//! use std::path::PathBuf;
//!
//! let harness = NativeTuiHarnessBuilder::new(PathBuf::from("scenario.yaml"))
//!     .agent_type(AgentType::OpenCode)
//!     .working_dir(PathBuf::from("/tmp/test"))
//!     .build()
//!     .await?;
//!
//! let events = harness.send_prompt("Create a hello world file").await?;
//! ```

use crate::agent_launcher::grok_local_proxy_auth_env;
use crate::agent_types::AgentType;
use crate::config_gen;
use crate::proxy_handle::ProxyHandle;
use crate::recorder_handle::{RecorderHandle, RecorderOptions};
use crate::version_matrix::ResolvedAgentLaunch;
use ah_process_output::ReliableOutput;

/// Wrapper for std::process::Child that implements portable_pty::Child trait.
///
/// This allows us to use subprocess-spawned processes (like `opencode run`)
/// in the same way as PTY-spawned processes.
#[derive(Debug)]
struct WaitableChild {
    inner: std::process::Child,
}

impl WaitableChild {
    fn new(child: std::process::Child) -> Self {
        Self { inner: child }
    }
}

impl portable_pty::Child for WaitableChild {
    fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
        match self.inner.try_wait()? {
            Some(status) => Ok(Some(portable_pty::ExitStatus::with_exit_code(
                status.code().unwrap_or(0) as u32,
            ))),
            None => Ok(None),
        }
    }

    fn wait(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
        let status = self.inner.wait()?;
        Ok(portable_pty::ExitStatus::with_exit_code(
            status.code().unwrap_or(0) as u32,
        ))
    }

    fn process_id(&self) -> Option<u32> {
        Some(self.inner.id())
    }

    #[cfg(windows)]
    fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
        use std::os::windows::io::AsRawHandle;
        Some(AsRawHandle::as_raw_handle(&self.inner))
    }
}

impl portable_pty::ChildKiller for WaitableChild {
    fn kill(&mut self) -> std::io::Result<()> {
        self.inner.kill()
    }

    fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
        // We can't actually clone a std::process::Child, so return a no-op killer
        // The process will be killed when WaitableChild is dropped
        Box::new(NoOpKiller)
    }
}

/// A no-op child killer for cases where we can't clone the killer.
#[derive(Debug)]
struct NoOpKiller;

impl portable_pty::ChildKiller for NoOpKiller {
    fn kill(&mut self) -> std::io::Result<()> {
        // No-op - the original child will handle termination
        Ok(())
    }

    fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
        Box::new(NoOpKiller)
    }
}

/// Launch a child into `working_dir` — as the OS cwd **and** as the logical
/// working directory advertised through `PWD`.
///
/// `Command::current_dir` only changes the OS-level cwd. It does not touch the
/// inherited `PWD`, which still names whatever directory the *test runner* was
/// started from — for this suite, the agent-harbor checkout itself. Agents that
/// resolve their project root from `PWD` therefore ignore the isolated
/// workspace entirely.
///
/// That is not hypothetical: `opencode run` bootstraps an instance for
/// `process.cwd()` and then creates a **second** instance for `$PWD` and runs
/// the turn there. With the inherited `PWD` it opened its session against the
/// monorepo checkout (`service=session directory=D:\...\agent-harbor`,
/// `service=vcs branch=dev initialized`, `service=snapshot initialized`), where
/// taking a project snapshot of the whole worktree never finished inside the
/// harness's collect window — so the assistant message was never written, the
/// session watcher only ever saw the user message, and the turn reported zero
/// events. A single-variable control (identical run, only `PWD` changed) is
/// decisive: `PWD`=checkout hangs past 60s with zero session rows; `PWD`=the
/// child's own working dir completes in ~2s with the scripted answer persisted.
///
/// Production already holds this invariant — `ah-cli`'s sandbox and agent-start
/// paths both push `PWD = working_dir` alongside the launcher cwd, and every
/// Node/Bun launcher in `ah-agents` now goes through the same seam — so keeping
/// `PWD` and `current_dir` together here aligns the harness with the product
/// rather than special-casing one agent.
fn apply_isolated_working_dir(cmd: &mut std::process::Command, working_dir: &Path) {
    ah_core::child_working_dir::set_child_working_dir(cmd, working_dir);
}

/// [`apply_isolated_working_dir`] for a `portable-pty` [`CommandBuilder`].
///
/// The PTY path is where *most* native-TUI agents are launched — opencode and
/// grok are the only two that take the PTY-less single-turn route — so leaving
/// it out would have fixed the invariant for two agents and left seven
/// (claude, codex, gemini, qwen, copilot, amp, agy) reading the runner's `PWD`.
///
/// `CommandBuilder` seeds its environment from the launching process, so `PWD`
/// is present-and-wrong rather than absent; the `env()` override is what
/// replaces it.
fn apply_isolated_pty_working_dir(cmd: &mut CommandBuilder, working_dir: &Path) {
    cmd.cwd(working_dir.as_os_str());
    cmd.env(ah_core::child_working_dir::PWD_ENV, working_dir.as_os_str());
}

/// Durable stdout/stderr log paths for the single-turn `opencode run` child.
///
/// The OpenCode native-TUI path never opens a PTY: `send_opencode_run_command`
/// spawns `opencode run <prompt>` over ordinary stdio. Those streams used to be
/// `Stdio::piped()` and then never read, which cost the suite twice:
///
/// 1. **No diagnosis.** When the run produced no session events, the only
///    evidence the test could report was "prompt completed without producing
///    session events" — opencode's own account of what it did (provider
///    resolution, request errors, permission prompts) was written into a pipe
///    nobody drained and discarded on exit.
/// 2. **A real wedge risk.** An unread pipe stops the writer once the OS buffer
///    fills (8 KiB for Rust's Windows anonymous pipes), which stalls the agent
///    mid-turn and reproduces as exactly the same silent "no events" failure.
///
/// Writing both streams straight to files removes the buffer limit and keeps a
/// durable record, mirroring [`recorder_handle::recorder_output_log_paths`] so
/// the two native-TUI launch paths report failures the same way.
fn opencode_run_output_log_paths() -> Result<(PathBuf, PathBuf)> {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/opencode-run");
    std::fs::create_dir_all(&directory).with_context(|| {
        format!(
            "create opencode run output log directory {}",
            directory.display()
        )
    })?;
    let id = uuid::Uuid::new_v4();
    Ok((
        directory.join(format!("opencode-run-{id}.stdout.log")),
        directory.join(format!("opencode-run-{id}.stderr.log")),
    ))
}

/// `path (N bytes)` for a captured-output file, so failures name the artifact
/// and its size instead of inlining an unbounded log into the assertion.
fn native_tui_output_log_hint(path: &Path) -> String {
    let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("{} ({size} bytes)", path.display())
}

fn spawn_pipe_reader<R>(mut pipe: R, label: &'static str) -> std::thread::JoinHandle<String>
where
    R: Read + Send + 'static,
{
    std::thread::spawn(move || {
        let mut output = String::new();
        match pipe.read_to_string(&mut output) {
            Ok(_) => output,
            Err(error) => format!("[failed to read {label}: {error}]"),
        }
    })
}

fn join_pipe_reader(
    reader: Option<std::thread::JoinHandle<String>>,
    label: &'static str,
) -> String {
    match reader {
        Some(handle) => handle.join().unwrap_or_else(|_| format!("[{label} reader panicked]")),
        None => String::new(),
    }
}

fn terminate_grok_process_group(child: &mut std::process::Child, pid: u32) {
    // `pid` is the process-group id we would signal on Unix. On Windows there is
    // no equivalent primitive, so we skip straight to `child.kill()` and the
    // param is intentionally unread.
    #[cfg(not(unix))]
    let _ = pid;
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGTERM);
        }
        let child_exited = matches!(child.wait_timeout(Duration::from_secs(2)), Ok(Some(_)));
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
        if child_exited {
            return;
        }
    }

    let _ = child.kill();
    let _ = child.wait();
}

fn terminate_grok_descendants(pid: u32) {
    // Same Windows caveat as `terminate_grok_process_group`.
    #[cfg(not(unix))]
    let _ = pid;
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGTERM);
        }
        std::thread::sleep(Duration::from_millis(100));
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
    }
}

fn grok_timed_out_after_plain_output(stdout: &str, stderr: &str) -> bool {
    !stdout.trim().is_empty() && stderr.trim().is_empty()
}

/// Agents whose native-TUI readiness — and therefore prompt submission — is
/// gated on the RENDERED screen rather than on a process or stdio signal.
///
/// This is the single source of truth for that set, and it is load-bearing in
/// two places that must agree: [`NativeTuiHarness::wait_for_native_composer_until`]
/// refuses to gate an agent outside it, and the builder retains an `.ahr` for
/// exactly these agents. The second half matters because under the recorder the
/// ONLY screen source is the `.ahr` stream
/// ([`NativeTuiHarness::recorder_screen_text`]) — with no recording the gate
/// polls an empty screen and can never pass.
///
/// When the two drifted apart, Copilot was screen-gated but absent here, so on
/// Windows (where every PTY agent takes the implicit recorder fallback) its
/// composer gate ran against an empty screen and timed out after 45 s even
/// though the composer was mounted and correct. Gemini and Qwen only escaped
/// that because their live tests happen to request `capture_terminal_output`,
/// which allocates a recording for an unrelated reason.
/// ZCode's isolated data root, relative to the per-test workspace.
const ZCODE_HOME_DIR: &str = ".zcode-home";
/// The model ZCode's proxy-routed provider selects (any id the proxy accepts).
const ZCODE_NATIVE_SMOKE_MODEL: &str = "glm-5.3";

/// The variables that put ZCode's data root at `home`, as the production
/// adapter sets them (`ZCODE_DATA_BASE_DIR`, else `HOME`, else
/// `USERPROFILE`).
fn zcode_isolated_environment(home: &Path) -> [(&'static str, &std::ffi::OsStr); 3] {
    [
        ("HOME", home.as_os_str()),
        ("USERPROFILE", home.as_os_str()),
        ("ZCODE_DATA_BASE_DIR", home.as_os_str()),
    ]
}

fn uses_recorder_screen_gate(agent_type: AgentType) -> bool {
    matches!(
        agent_type,
        AgentType::Codex
            | AgentType::ClaudeCode
            | AgentType::Gemini
            | AgentType::Qwen
            | AgentType::Copilot
            | AgentType::AntiGravity
            | AgentType::Goose
            | AgentType::Zcode
            | AgentType::MinimaxCode
    )
}
use crate::test_harness::{TestEvent, TestHarness, TestState};
use agent_client_protocol::StopReason;
use ah_agents::grok::MINIMAL_CONFIG_TOML as GROK_MINIMAL_CONFIG_TOML;
use ah_agents::output_matchers::{AgentOutputMatcher, get_matcher_for_agent};
use ah_agents::session_watchers::{
    SessionEntryType, SessionFileEvent, SessionFileWatcher, create_watcher_for_path,
};
use ah_core::agent_paths::{
    GOOSE_PATH_ROOT_ENV_VAR, GOOSE_SESSIONS_DB_FILE, goose_config_path_under_path_root,
    goose_isolated_home_env, goose_isolated_path_root, goose_sessions_dir_under_path_root,
};
use ah_scenario_format::Scenario;
use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize};
use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{debug, info, trace, warn};
use wait_timeout::ChildExt;

/// Default terminal size for the PTY
const DEFAULT_COLS: u16 = 120;
const DEFAULT_ROWS: u16 = 40;

/// Default timeout for operations
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// Default idle timeout after the last event
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(5);

/// Per-workspace proxy trace used to distinguish an agent that never reached
/// its first LLM request from a question that reached the render/recognize path.
const NATIVE_TUI_PROXY_REQUEST_LOG: &str = "llm-api-proxy-requests.jsonl";

// Detecting a native agent CLI's version lives in
// `crate::version_matrix::probe_launch_version`, so the harness (which threads
// the version to the mock proxy) and the native-TUI latest-version matrix
// (which uses it to prove a pin bound to the requested build) can never
// disagree about what a given launch reports. See the call site in
// `initialize`.

/// The harness only needs Gemini's header and first user turn to bind a live
/// transcript to its injected prompt. Keep that ownership read bounded.
const GEMINI_OWNERSHIP_PROMPT_BYTE_LIMIT: u64 = 1024 * 1024;
const GEMINI_OWNERSHIP_SCAN_ENTRY_LIMIT: usize = 100_000;

/// Qwen writes the first user turn as the ownership record for its native
/// JSONL transcript. Discovery reads only this bounded prefix.
const QWEN_OWNERSHIP_RECORD_BYTE_LIMIT: u64 = 1024 * 1024;

/// Non-secret credential accepted by the deterministic local test provider.
/// It is stored only in the isolated Qwen settings file, never in child argv or
/// the recorder's structured environment arguments.
const QWEN_NATIVE_TEST_CREDENTIAL: &str = "test-session";

/// Qwen stops its upward `.env` search when this project-scoped file exists.
/// Keeping the file intentionally value-free prevents a parent workspace file
/// from restoring credentials, cloud routes, proxy settings, or `NO_COLOR`.
const QWEN_ENV_BOUNDARY: &[u8] = b"# Agent Harbor native-TUI environment boundary.\n";

/// Model served by the deterministic native-TUI smoke scenario.
///
/// Exported so the live evidence assertion cannot drift from the launch it is
/// validating.
pub const CODEX_NATIVE_SMOKE_MODEL: &str = "gpt-5.2-codex";

/// Model served by the deterministic Claude native-TUI smoke scenario.
///
/// Claude accepts arbitrary model aliases when routed to the local Anthropic
/// mock, so using the scenario's stable test name makes request-contract drift
/// visible without depending on an external model catalog.
pub const CLAUDE_NATIVE_SMOKE_MODEL: &str = "test-model";

/// Model displayed by Copilot's mounted composer and served by the local
/// OpenAI-compatible smoke scenario.
pub const COPILOT_NATIVE_SMOKE_MODEL: &str = "gpt-4o";

/// Provider Goose is pinned to for the native-TUI smoke path: the local
/// OpenAI-compatible mock proxy.
pub const GOOSE_NATIVE_SMOKE_PROVIDER: &str = "openai";

/// Model served to Goose by the OpenAI-compatible native-TUI smoke scenario.
pub const GOOSE_NATIVE_SMOKE_MODEL: &str = "gpt-4o";

/// Model served by the deterministic Gemini native-TUI smoke scenario.
///
/// Pinning the model keeps Gemini's direct and recorder request contracts
/// identical and avoids its automatic model-router bootstrap choosing a
/// different provider request under host-dependent state.
pub const GEMINI_NATIVE_SMOKE_MODEL: &str = "gemini-2.5-flash";

/// Model served by the deterministic Qwen native-TUI smoke scenario.
///
/// Qwen 0.19.9 displays this model in its mounted composer and sends the same
/// value on its OpenAI-compatible request, making both readiness and routing
/// assertions independent of ambient provider configuration.
pub const QWEN_NATIVE_SMOKE_MODEL: &str = "qwen3.5-plus";

/// Maximum terminal history retained solely to recognize a native composer.
///
/// Callers that explicitly request terminal capture still receive the complete
/// stream. The ordinary semantic smoke path only needs a recent screen window,
/// so bounding it prevents a noisy or wedged TUI from growing memory until the
/// outer interaction timeout expires.
const COMPOSER_READINESS_CAPTURE_LIMIT: usize = 256 * 1024;

/// Gemini 0.40.1 treats bracketed paste as unsafe for 40 ms when Kitty keyboard
/// support is unavailable, and its key parser separately turns Enter into
/// Shift+Enter for 30 ms after an insertable key. Both comparisons include the
/// boundary, so the harness crosses each package-owned interval by one
/// millisecond. The paste interval is followed by an observable suffix/backspace
/// round trip; the Enter interval starts only after the restored prompt renders:
/// https://github.com/google-gemini/gemini-cli/blob/v0.40.1/packages/cli/src/ui/components/InputPrompt.tsx
/// https://github.com/google-gemini/gemini-cli/blob/v0.40.1/packages/cli/src/ui/contexts/KeypressContext.tsx
const GEMINI_UNSAFE_PASTE_TIMEOUT: Duration = Duration::from_millis(40);
const GEMINI_PASTE_ACK_GUARD: Duration =
    GEMINI_UNSAFE_PASTE_TIMEOUT.saturating_add(Duration::from_millis(1));
const GEMINI_FAST_RETURN_TIMEOUT: Duration = Duration::from_millis(30);
const GEMINI_TYPED_SUBMIT_GUARD: Duration =
    GEMINI_FAST_RETURN_TIMEOUT.saturating_add(Duration::from_millis(1));
const GEMINI_PASTE_ACK_SUFFIX: &str = "~";
const INK_BACKSPACE: &[u8] = b"\x7f";

/// One native agent launch represented independently of either PTY transport.
///
/// The direct path turns this into [`CommandBuilder`]; the recorder path turns
/// the same environment and argv into one shell-escaped command. This prevents
/// the two native paths from drifting toward ACP-only wrappers or different
/// provider and isolation settings.
#[derive(Debug)]
struct NativeAgentLaunch {
    program: String,
    environment: Vec<(String, String)>,
    arguments: Vec<String>,
}

impl NativeAgentLaunch {
    fn command_builder(&self) -> CommandBuilder {
        let mut command = CommandBuilder::new(&self.program);
        for (key, value) in &self.environment {
            command.env(key, value);
        }
        command.args(&self.arguments);
        command
    }

    fn shell_command(&self) -> String {
        let mut words = self
            .environment
            .iter()
            .map(|(key, value)| {
                format!(
                    "{key}={}",
                    shell_escape::escape(value.as_str().into()).into_owned()
                )
            })
            .collect::<Vec<_>>();
        words.push(shell_escape::escape(self.program.as_str().into()).into_owned());
        words.extend(
            self.arguments
                .iter()
                .map(|argument| shell_escape::escape(argument.as_str().into()).into_owned()),
        );
        words.join(" ")
    }
}

/// Seed Claude Code's isolated home with non-interactive onboarding, trust,
/// theme, API-key approval, and bypass-permissions acceptance state.
///
/// Pre-populates `~/.claude.json` in `home_dir` with the flags claude checks
/// before showing its first-time onboarding / trust-dialog / API-key-approval
/// screens. Without this, launching `claude` against a fresh HOME under a PTY
/// results in claude blocking on the welcome screen indefinitely — no HTTP
/// request to the proxy is ever sent.
///
/// Mirrors the production `ah-agents::claude::setup_onboarding_skip` helper.
/// The set of flags is what the production launcher writes; we keep it in sync
/// here rather than depending on the agent type's internal API. The one
/// exception is the `projects` key spelling, which is shared through
/// `ah-agents::claude::claude_project_key`: two independent spellings of the
/// same path is exactly the drift that silently disables the whole seed. The
/// same `.claude.json` shape is also used by the project's
/// `scripts/manual-test-agent-start.py`.
///
/// `home_dir` may be either a conventional HOME (where Claude reads
/// `<home>/.claude.json`) or the directory named by `CLAUDE_CONFIG_DIR` (where
/// newer Claude Code releases read `<config-dir>/.claude.json`).
///
/// `claude_version` seeds `lastOnboardingVersion`/`lastReleaseNotesSeen`,
/// exactly like the production helper seeds them with the detected binary
/// version. A stale hardcoded pair presents every newer release as an update
/// and parks the PTY on post-update dialogs — 2.1.272 shows "Try the new
/// fullscreen renderer?" (Enter/Esc) whenever the seed claims 2.1.138 — so the
/// version is a parameter, never a literal. Callers pass the
/// `claude-code-default` pin from `nix/agent-versions.nix`, which is also what
/// the version assertion proves the driven binary to be.
pub fn write_claude_onboarding_skip(
    home_dir: &Path,
    repo_dir: &Path,
    api_key: &str,
    claude_version: &str,
) -> std::io::Result<()> {
    match fs::symlink_metadata(home_dir) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(std::io::Error::other(format!(
                "Claude state root is not a real directory: {}",
                home_dir.display()
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(home_dir)?;
        }
        Err(error) => return Err(error),
    }

    let claude_dir = home_dir.join(".claude");
    match fs::symlink_metadata(&claude_dir) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(std::io::Error::other(format!(
                "Claude nested state directory is not a real directory: {}",
                claude_dir.display()
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(&claude_dir)?;
        }
        Err(error) => return Err(error),
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let timestamp_ms = now.as_millis();
    let timestamp_iso = chrono::DateTime::from_timestamp(
        now.as_secs() as i64,
        (now.as_nanos() % 1_000_000_000) as u32,
    )
    .map(|dt| dt.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string())
    .unwrap_or_else(|| "2026-01-01T00:00:00.000000Z".to_string());

    // Claude Code keys its `projects` map with the POSIX-separator spelling of
    // the workspace on every platform, and looks the entry up by exact string
    // match. Delegating to the production helper keeps the two seeders from
    // drifting into two different spellings — a Windows key written as
    // `C:\...` misses, and the workspace trust dialog then blocks the PTY
    // forever despite `hasTrustDialogAccepted` and
    // `--dangerously-skip-permissions`.
    let project_key = ah_agents::claude::claude_project_key(repo_dir);

    let api_key_approved = if api_key.is_empty() {
        vec![]
    } else {
        vec![api_key.to_string()]
    };

    let config = serde_json::json!({
        "numStartups": 2,
        "installMethod": "unknown",
        "autoUpdates": false,
        "customApiKeyResponses": {
            "approved": api_key_approved,
            "rejected": []
        },
        "promptQueueUseCount": 3,
        "cachedStatsigGates": {
            "tengu_disable_bypass_permissions_mode": false,
            "tengu_use_file_checkpoints": false
        },
        "firstStartTime": timestamp_iso,
        "userID": "",
        "projects": {
            project_key: {
                "allowedTools": [],
                "history": [{
                    "display": "test prompt",
                    "pastedContents": {}
                }],
                "mcpContextUris": [],
                "mcpServers": {},
                "enabledMcpjsonServers": [],
                "disabledMcpjsonServers": [],
                "hasTrustDialogAccepted": true,
                "projectOnboardingSeenCount": 1,
                "hasClaudeMdExternalIncludesApproved": true,
                "hasClaudeMdExternalIncludesWarningShown": true,
                "hasCompletedProjectOnboarding": true,
                "lastTotalWebSearchRequests": 0,
                "lastCost": 0,
                "lastAPIDuration": 15,
                "lastToolDuration": 0,
                "lastDuration": 13312,
                "lastLinesAdded": 0,
                "lastLinesRemoved": 0,
                "lastTotalInputTokens": 0,
                "lastTotalOutputTokens": 0,
                "lastTotalCacheCreationInputTokens": 0,
                "lastTotalCacheReadInputTokens": 0,
                "lastSessionId": "9fdef27f-462a-4c46-ae37-7623a8b1d951"
            }
        },
        "sonnet45MigrationComplete": true,
        "changelogLastFetched": timestamp_ms,
        "shiftEnterKeyBindingInstalled": true,
        // Claude's FIRST-RUN theme picker ("Choose the text style…") is a
        // SEPARATE gate from onboarding: it appears whenever `theme` is unset,
        // even with hasCompletedOnboarding=true. Without it, real claude under
        // the recorder PTY blocks on the theme menu (a numbered list the
        // native-TUI recognizer can even false-match as a question) and never
        // reaches the actual AskUserQuestion. Pin a theme to skip it.
        "theme": "dark",
        // The LSP plugin recommendation ("Would you like to install this LSP
        // plugin?") opens over the transcript as soon as a workspace has a
        // language's files (Cargo.toml → rust-analyzer-lsp), a dialog the
        // first turn then types into. It is a first-run prompt like the
        // others: declined up front.
        "lspRecommendationDisabled": true,
        "hasCompletedOnboarding": true,
        "lastOnboardingVersion": claude_version,
        "hasOpusPlanDefault": false,
        "lastReleaseNotesSeen": claude_version,
        "hasIdeOnboardingBeenShown": { "cursor": true },
        "isQualifiedForDataSharing": false,
        "fallbackAvailableWarningThreshold": 0.5,
        "bypassPermissionsModeAccepted": true,
        // 2.1.272's "Try the new fullscreen renderer?" modal is the UPSELL
        // dialog, gated by NEITHER onboarding version above: bundle logic
        // shows it while `(se().fullscreenUpsellSeenCount ?? 0) < 3` (and
        // `tui` is unset, which it is here). Seed the cap so the PTY starts
        // at the composer. The downsell cap below covers the SEPARATE
        // post-trial downsell surface (`...DownsellSeenCount < 5`).
        "fullscreenUpsellSeenCount": 3,
        "fullscreenDownsellSeenCount": 5
    });

    let config_path = home_dir.join(".claude.json");
    match fs::symlink_metadata(&config_path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(std::io::Error::other(format!(
                "Claude onboarding config is not a real file: {}",
                config_path.display()
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    // Replace the directory entry atomically from inside the already-validated
    // state root. This avoids following a planted hard link while updating an
    // existing isolated workspace.
    let mut staged = tempfile::NamedTempFile::new_in(home_dir)?;
    staged.write_all(serde_json::to_string_pretty(&config)?.as_bytes())?;
    staged.as_file().sync_all()?;
    #[cfg(windows)]
    if config_path.exists() {
        fs::remove_file(&config_path)?;
    }
    staged.persist(&config_path).map_err(|error| error.error)?;
    Ok(())
}

/// Seed `<home>/.gemini/settings.json` so real Gemini CLI skips its first-run
/// onboarding (theme picker + auth-method selection) and starts straight at the
/// composer. Mirrors the production `ah-agents::gemini` config: Gemini reads
/// `~/.gemini/settings.json` (relative to `HOME`), so the per-test HOME isolates
/// it. Workspace trust is handled by the `GEMINI_CLI_TRUST_WORKSPACE=true` env on
/// the launch command.
fn write_gemini_onboarding_skip(home_dir: &Path) -> std::io::Result<()> {
    let gemini_dir = home_dir.join(".gemini");
    match fs::symlink_metadata(home_dir) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(std::io::Error::other(format!(
                "Gemini state root is not a real directory: {}",
                home_dir.display()
            )));
        }
        Ok(_) => {}
        Err(error) => return Err(error),
    }
    match fs::symlink_metadata(&gemini_dir) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(std::io::Error::other(format!(
                "Gemini nested state directory is not a real directory: {}",
                gemini_dir.display()
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(&gemini_dir)?;
        }
        Err(error) => return Err(error),
    }
    // Gemini 0.40.x settings.json uses NESTED sections, and the auth method is
    // `security.auth.selectedType` — NOT a flat `selectedAuthType`. Pinning it to
    // `gemini-api-key` skips the interactive "How would you like to authenticate?"
    // picker (which otherwise blocks before the composer and even false-matches as
    // a question). Mirrors ah-agents::gemini::setup_onboarding_skip.
    let settings = serde_json::json!({
        "general": {
            "disableAutoUpdate": true,
            "disableUpdateNag": true,
        },
        "ide": {
            "enabled": false,
            "hasSeenNudge": true,
        },
        "ui": {
            "hideTips": true,
        },
        "security": {
            "auth": {
                "selectedType": "gemini-api-key",
            },
        },
    });
    let settings_path = gemini_dir.join("settings.json");
    match fs::symlink_metadata(&settings_path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(std::io::Error::other(format!(
                "Gemini onboarding config is not a real file: {}",
                settings_path.display()
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    // Replace the validated entry atomically from inside the isolated state
    // directory. This neither follows a planted destination nor modifies an
    // external inode if the old entry was a regular hard link.
    let mut staged = tempfile::NamedTempFile::new_in(&gemini_dir)?;
    staged.write_all(serde_json::to_string_pretty(&settings)?.as_bytes())?;
    staged.as_file().sync_all()?;
    #[cfg(windows)]
    if settings_path.exists() {
        fs::remove_file(&settings_path)?;
    }
    staged.persist(&settings_path).map_err(|error| error.error)?;
    Ok(())
}

/// Seed the launch-owned Qwen settings and environment boundary.
///
/// Qwen reads both files below `QWEN_HOME`. The settings skip first-run UI and
/// hold the local test credential outside process arguments and environment.
/// The comment-only `.env` stops Qwen's upward search before it can import an
/// ambient credential, provider route, proxy, or `NO_COLOR` value.
fn ensure_qwen_control_file(
    path: &Path,
    expected: &[u8],
    description: &str,
    created_files: &mut Vec<PathBuf>,
) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            anyhow::bail!("{description} is not a real file: {}", path.display());
        }
        Ok(metadata) => {
            anyhow::ensure!(
                metadata.len() == expected.len() as u64,
                "pre-existing {description} differs from the isolated launch contract: {}",
                path.display()
            );
            let file = open_isolated_regular_file(path)?.with_context(|| {
                format!("open pre-existing {description} at {}", path.display())
            })?;
            let mut actual = Vec::with_capacity(expected.len());
            file.take(expected.len() as u64 + 1).read_to_end(&mut actual)?;
            anyhow::ensure!(
                actual == expected,
                "pre-existing {description} differs from the isolated launch contract: {}",
                path.display()
            );
            return Ok(());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }

    let directory = path.parent().context("Qwen control file omitted parent directory")?;
    let mut staged = tempfile::NamedTempFile::new_in(directory)?;
    staged.write_all(expected)?;
    staged.as_file().sync_all()?;
    staged.persist_noclobber(path).map_err(|error| error.error)?;
    created_files.push(path.to_path_buf());
    Ok(())
}

fn write_qwen_onboarding_skip(home_dir: &Path, created_files: &mut Vec<PathBuf>) -> Result<()> {
    let qwen_dir = home_dir.join(".qwen");
    match fs::symlink_metadata(home_dir) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            anyhow::bail!(
                "Qwen state root is not a real directory: {}",
                home_dir.display()
            );
        }
        Ok(_) => {}
        Err(error) => return Err(error.into()),
    }
    match fs::symlink_metadata(&qwen_dir) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            anyhow::bail!(
                "Qwen runtime directory is not a real directory: {}",
                qwen_dir.display()
            );
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(&qwen_dir)?;
        }
        Err(error) => return Err(error.into()),
    }
    // Qwen 0.19.9 reads global settings from QWEN_HOME. These values skip every
    // first-run surface, keep the local credential out of process arguments,
    // and preserve native chat recording.
    let settings = serde_json::json!({
        "general": {
            "disableAutoUpdate": true,
            "disableUpdateNag": true,
            "chatRecording": true,
        },
        "privacy": {"usageStatisticsEnabled": false},
        "telemetry": {"enabled": false},
        "memory": {
            "enableManagedAutoMemory": false,
            "enableManagedAutoDream": false,
            "enableAutoSkill": false,
            "enableTeamMemory": false,
            "enableTeamMemorySync": false,
        },
        "ide": {
            "enabled": false,
            "hasSeenNudge": true,
        },
        "ui": {
            "hideTips": true,
        },
        "security": {
            "auth": {
                "selectedType": "openai",
                "apiKey": QWEN_NATIVE_TEST_CREDENTIAL,
            },
            "folderTrust": {
                "enabled": false,
            },
        },
        "tools": {"approvalMode": "yolo"},
    });
    let settings_path = qwen_dir.join("settings.json");
    let settings = serde_json::to_vec_pretty(&settings)?;
    ensure_qwen_control_file(
        &settings_path,
        &settings,
        "Qwen onboarding config",
        created_files,
    )?;
    ensure_qwen_control_file(
        &qwen_dir.join(".env"),
        QWEN_ENV_BOUNDARY,
        "Qwen environment boundary",
        created_files,
    )?;
    Ok(())
}

/// Extract the POSIX environment assignments that precede the executable in a
/// recorder shell command. These values must also reach `ah agent record` via
/// its structured `--env` surface so recorder-owned monitoring resolves the
/// same HOME/config roots as the PTY child.
///
/// Delegates to [`crate::recorder_handle::split_recorder_command`] so this half
/// of the parse can never drift from the argv half the recorder actually spawns.
fn leading_shell_environment(command: &str) -> Result<Vec<(String, String)>> {
    Ok(crate::recorder_handle::split_recorder_command(command)?.0)
}

/// Render the codex `config.toml` body that marks `working_dir` as a trusted
/// project, so codex skips its startup "Do you trust the contents of this
/// directory?" dialog.
///
/// Two details are load-bearing, both reproduced first-hand on Windows 11
/// (2026-08-17) against codex-cli 0.144.1 under `ah agent record`:
///
/// * The project key is SERIALIZED through `toml`, never string-formatted into a
///   TOML *basic* string. Inside `"…"` every backslash introduces an escape, so a
///   Windows project path such as `C:\Users\…` contains `\U`, which TOML reads as
///   the start of a `\UXXXXXXXX` code point and rejects
///   (<https://toml.io/en/v1.0.0#string>). Codex then fails to load its config and
///   exits 1 during startup, printing nothing beyond its unrelated "WARNING:
///   proceeding, even though we could not create PATH aliases" line — which is
///   exactly why this presented for a long time as a codex-side PATH-alias defect
///   rather than as a malformed config this harness wrote.
/// * The path is resolved with `dunce::canonicalize`, not `Path::canonicalize`.
///   The latter returns the `\\?\`-prefixed verbatim form on Windows, which never
///   equals the plain cwd codex compares against, so the trust entry would parse
///   yet silently not match and codex would park on the trust dialog. `dunce`
///   still resolves symlinks, which macOS needs (its temp root is `/var` ->
///   `/private/var`).
fn codex_trust_config_contents(working_dir: &Path) -> Result<String> {
    let project = dunce::canonicalize(working_dir)
        .unwrap_or_else(|_| working_dir.to_path_buf())
        .to_string_lossy()
        .to_string();
    let mut trust = toml::map::Map::new();
    trust.insert(
        "trust_level".to_string(),
        toml::Value::String("trusted".to_string()),
    );
    let mut projects = toml::map::Map::new();
    projects.insert(project, toml::Value::Table(trust));
    let mut root = toml::map::Map::new();
    root.insert("projects".to_string(), toml::Value::Table(projects));
    toml::to_string(&toml::Value::Table(root)).context("serialize codex trust config")
}

/// Render the complete isolated Goose environment as leading shell assignments.
///
/// The recorder parses these assignments and forwards them through its
/// cross-platform `--env` contract. In particular, replacing GOOSE_PATH_ROOT
/// with a launch-local root avoids the non-portable `env -u` executable wrapper
/// while still overriding any inherited developer value.
fn goose_isolated_shell_prefix(home: &Path) -> String {
    let mut environment = goose_isolated_home_env(home);
    environment.push((GOOSE_PATH_ROOT_ENV_VAR, goose_isolated_path_root(home)));
    environment
        .into_iter()
        .map(|(key, value)| {
            format!(
                "{key}={}",
                shell_escape::escape(value.to_string_lossy().into_owned().into())
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Mark the launch-local Goose store as already configured, so the interactive
/// native TUI starts a session instead of goose's first-run onboarding wizard.
///
/// Goose 1.41 opens that wizard whenever the store it resolves has no
/// `config.yaml`, and every native-TUI test points `GOOSE_PATH_ROOT` at a fresh
/// per-test root — so without this seed the wizard blocks EVERY isolated
/// interactive launch, `sessions.db` is never created, and the drive times out.
/// The behavior, the environment variables that do NOT suppress it, and the
/// evidence are documented on
/// [`ah_agents::goose::write_goose_first_run_config`].
fn seed_goose_first_run_config(home: &Path) -> Result<()> {
    let config_path = goose_config_path_under_path_root(&goose_isolated_path_root(home));
    ah_agents::goose::write_goose_first_run_config(
        &config_path,
        GOOSE_NATIVE_SMOKE_PROVIDER,
        GOOSE_NATIVE_SMOKE_MODEL,
    )
    .with_context(|| {
        format!(
            "seed isolated Goose first-run config {}",
            config_path.display()
        )
    })
}

/// Canonical recorder identity, deliberately independent of executable aliases
/// such as `goose-local`, `codex-acp`, or `claude-agent-acp`.
fn canonical_recorder_agent_software(agent: AgentType) -> Option<String> {
    ah_domain_types::AgentSoftware::try_from(agent)
        .ok()
        .map(|software| software.cli_arg().to_owned())
}

/// Pre-write GitHub Copilot CLI config under `<home>/.copilot` so real copilot
/// skips its interactive folder-trust dialog at startup.
///
/// Captured first-hand from github-copilot-cli 1.0.40 driven under a PTY: on a
/// fresh HOME, copilot renders a "Confirm folder trust — Do you trust the files
/// in this folder? 1. Yes / 2. Yes, and remember / 3. No (Esc)" numbered dialog
/// BEFORE it processes any prompt (it never reaches the LLM/tool-approval surface
/// while parked there). Copilot persists trust in `~/.copilot/config.json` under
/// the camelCase key `trustedFolders` (NOT the snake_case `trusted_folders` the
/// ah-agents launcher wrote for older builds — copilot 1.0.40 rewrites it), and
/// tracks onboarding via `firstLaunchAt`. Pre-seeding both skips the dialog so
/// copilot reaches its composer and, after the prompt, its genuine tool-approval
/// consent surface. User settings (theme) live in `settings.json`.
fn write_copilot_onboarding_skip(home_dir: &Path) -> std::io::Result<()> {
    let copilot_dir = home_dir.join(".copilot");
    fs::create_dir_all(&copilot_dir)?;
    let working = home_dir.to_string_lossy().to_string();
    // config.json: managed-automatically file holding trustedFolders + firstLaunchAt.
    let config = serde_json::json!({
        "trustedFolders": [".", working],
        "firstLaunchAt": "2026-03-11T00:00:00.000Z",
    });
    fs::write(
        copilot_dir.join("config.json"),
        serde_json::to_string_pretty(&config)?,
    )?;
    // settings.json: user settings; pin the theme so no theme picker renders.
    let settings = serde_json::json!({
        "theme": "dark",
    });
    fs::write(
        copilot_dir.join("settings.json"),
        serde_json::to_string_pretty(&settings)?,
    )?;
    Ok(())
}

/// Shared, launch-independent directory holding the extracted Copilot package.
///
/// The installed `copilot` executable is a Node SEA that unpacks its embedded
/// package into a **package cache** before it can run, and that unpack cost 28.6 s
/// on this Windows host. A per-test cache would therefore burn most of the
/// composer-readiness budget on every launch, so the extraction is shared while
/// everything that is genuinely per-session state (`~/.copilot`) stays isolated
/// per test. The cache is keyed by version inside (`pkg/<platform>/<version>`),
/// so pinning a different build cannot be served a stale extraction.
fn copilot_package_cache_dir() -> Result<PathBuf> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/agent-caches/copilot");
    fs::create_dir_all(&dir)
        .with_context(|| format!("create Copilot package cache {}", dir.display()))?;
    Ok(dir)
}

/// The environment that makes the packaged Copilot CLI both HERMETIC and
/// VERSION-PINNED.
///
/// `HOME`/`USERPROFILE` alone are not enough, and the gap is not cosmetic.
/// Copilot's launcher searches a list of **package caches** and re-execs the
/// HIGHEST version it finds anywhere in it (`@github/copilot` 1.0.70 bundle,
/// `N0t()`/`p9e()`): `$COPILOT_CACHE_HOME/pkg`, the platform cache root
/// (`%LOCALAPPDATA%\copilot\pkg` on Windows, `~/Library/Caches/copilot/pkg` on
/// macOS, `$XDG_CACHE_HOME/copilot/pkg` elsewhere), `$COPILOT_HOME/pkg`, and
/// `~/.copilot/pkg`. It also self-updates into that cache unless
/// `COPILOT_AUTO_UPDATE=false` is set.
///
/// Observed first-hand on this host: every one of the eleven pinned Copilot
/// installs — 1.0.48 through 1.0.70 — reported `GitHub Copilot CLI 1.0.80`,
/// because a `copilot update` had populated `%LOCALAPPDATA%\copilot\pkg` with
/// 1.0.80 and each pinned binary re-exec'd it. The live tests were therefore
/// driving a developer-machine-dependent build behind a version-pinned launch,
/// AND writing to a shared cache under the developer's real profile. Redirecting
/// every cache root and disabling auto-update restores both properties: each
/// pinned binary again reports its own version.
fn copilot_isolated_environment(working_dir: &Path) -> Result<Vec<(String, String)>> {
    let package_cache = copilot_package_cache_dir()?;
    let entries: Vec<(&str, PathBuf)> = vec![
        ("HOME", working_dir.to_path_buf()),
        ("USERPROFILE", working_dir.to_path_buf()),
        // Windows platform cache root.
        ("LOCALAPPDATA", working_dir.join("AppData").join("Local")),
        // Linux (and the non-Windows/non-macOS fallback) platform cache root.
        ("XDG_CACHE_HOME", working_dir.join(".cache")),
        ("COPILOT_HOME", working_dir.join(".copilot")),
        ("COPILOT_CACHE_HOME", package_cache),
    ];
    let mut environment = entries
        .into_iter()
        .map(|(key, value)| {
            Ok((
                key.to_string(),
                value
                    .to_str()
                    .with_context(|| format!("isolated Copilot {key} path is not valid UTF-8"))?
                    .to_string(),
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    environment.push(("COPILOT_AUTO_UPDATE".to_string(), "false".to_string()));
    Ok(environment)
}

/// Extract the version from `copilot --version` output, which reads
/// `GitHub Copilot CLI 1.0.70.` followed by an update hint on the next line.
fn parse_copilot_version(output: &str) -> Option<String> {
    output.split_whitespace().find_map(|token| {
        let candidate = token.trim_end_matches('.');
        let parts = candidate.split('.').collect::<Vec<_>>();
        (parts.len() == 3
            && parts
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())))
        .then(|| candidate.to_string())
    })
}

/// Write the amp settings file the RA-Amp native-TUI path needs and return its
/// path.
///
/// Captured first-hand from amp-cli (build g64087b) driven under a PTY (see
/// `crates/amp-poc-backend/SPEC.md`). Three settings are load-bearing for the
/// approval round-trip:
/// - `amp.url` points amp at the mock proxy's amp backend (RivetKit / thread-
///   actor endpoints under `/api/*` + `/actors/*`).
/// - `amp.permissions:[{tool:"Bash", action:"ask"}]` forces the Bash tool to
///   resolve to `ask` — amp otherwise runs tools without asking, so the native
///   "Approval Required" dialog never renders.
/// - `amp.showWelcome:false` dismisses the first-run "Welcome to Amp / Space to
///   continue" splash that would otherwise block the composer.
fn write_amp_settings(home_dir: &Path, amp_url: &str) -> std::io::Result<PathBuf> {
    fs::create_dir_all(home_dir)?;
    let settings_path = home_dir.join("amp-settings.json");
    let settings = serde_json::json!({
        "amp.url": amp_url,
        "amp.showWelcome": false,
        "amp.permissions": [{"tool": "Bash", "action": "ask"}],
    });
    fs::write(&settings_path, serde_json::to_string_pretty(&settings)?)?;
    Ok(settings_path)
}

/// Pre-seed the isolated HOME `ah agent start --agent cursor` runs cursor-agent
/// under so real cursor authenticates against the connect-redirected loopback
/// MITM cursor_proto backend AND renders its on-screen "Run this command?"
/// approval dialog. Mirrors the pieces the ACP consent cell writes
/// (`crates/ah-cli/tests/remote_agent_matrix.rs`, `AgentType::CursorCli` arm),
/// plus the WORKSPACE-TRUST marker cursor's interactive TUI checks before it will
/// run in a directory:
///
///   * `~/.config/cursor/auth.json` + `~/.cursor/cli-config.json` — file
///     credentials (PASSES cursor's auth gate, no browser OAuth) and a cli-config
///     that DROPS `approvalMode: unrestricted` / the `Shell(*)` allowlist so
///     cursor's `shouldBlockShellCommand` GATES the shell tool → the on-screen
///     dialog renders. Keeps `network.useHttp1ForAgent` (the mock serves
///     HTTP/1.1) and disables the sandbox.
///   * `agent-harbor-file-credentials-preload.cjs` — the production Node preload
///     (verbatim from cursor.rs) forcing the Linux/XDG file-credential path so the
///     pre-written creds are used instead of the macOS Keychain.
///   * `~/.cursor/projects/<slug>/.workspace-trusted` — cursor's interactive TUI
///     otherwise blocks on a "Do you trust the files in this folder?" prompt
///     before it reaches the composer; the marker pre-trusts the working dir.
///
/// Returns the NODE_OPTIONS preload path so the caller can thread it onto the
/// cursor-agent process env.
fn write_cursor_native_tui_config(
    agent_home: &Path,
    working_dir: &Path,
    api_key: &str,
) -> std::io::Result<PathBuf> {
    let cursor_xdg = agent_home.join(".config").join("cursor");
    fs::create_dir_all(&cursor_xdg)?;
    fs::write(
        cursor_xdg.join("auth.json"),
        serde_json::json!({
            "accessToken": api_key,
            "refreshToken": api_key,
            "apiKey": api_key,
        })
        .to_string(),
    )?;

    // cli-config WITHOUT unrestricted/Shell(*) → genuine gate. Written to both the
    // XDG and `~/.cursor` locations cursor reads.
    let cli_config = serde_json::json!({
        "version": 1,
        "network": { "useHttp1ForAgent": true },
        "sandbox": { "mode": "disabled", "networkAccess": "allow_all" },
    })
    .to_string();
    fs::write(cursor_xdg.join("cli-config.json"), &cli_config)?;
    let cursor_home_dir = agent_home.join(".cursor");
    fs::create_dir_all(&cursor_home_dir)?;
    fs::write(cursor_home_dir.join("cli-config.json"), &cli_config)?;

    // File-credentials Node preload (verbatim from cursor.rs / the ACP cell) so
    // cursor's credential helper uses the XDG file path instead of the Keychain.
    let preload_path = cursor_home_dir.join("agent-harbor-file-credentials-preload.cjs");
    fs::write(
        &preload_path,
        r#"const os = require("node:os");
os.platform = () => "linux";

const childProcess = require("node:child_process");
const originalExecFileSync = childProcess.execFileSync;
childProcess.execFileSync = function patchedExecFileSync(file, args, options) {
  if (
    file === "/usr/bin/security" &&
    Array.isArray(args) &&
    (args[0] === "add-generic-password" || args[0] === "delete-generic-password") &&
    args.includes("-a") &&
    args.includes("cursor-keychain-probe") &&
    args.includes("-s") &&
    args.includes("cursor-keychain-probe")
  ) {
    return Buffer.alloc(0);
  }
  return originalExecFileSync.apply(this, arguments);
};
"#,
    )?;

    // Workspace-trust marker: cursor's interactive TUI pre-trusts the working dir
    // so it does not block on the folder-trust prompt before the composer.
    //
    // Verified FIRST-HAND from the cursor-cli 2026.04.08 bundle (project-paths.ts /
    // trust.ts). The interactive trust check is:
    //
    //   const _ = ".workspace-trusted";
    //   function y(cwd){ return existsSync(join(Xq(cwd), _)) || v(cwd); }
    //   function Xq(e){ return join(M(), slugifyPath(e)); }   // = j
    //   function M(){ return join(F(), "projects"); }
    //   function F(){ return CURSOR_DATA_DIR?.trim() || join(homedir(), ".cursor"); }
    //   function slugifyPath(e){                              // = An
    //     return e.replace(/[^a-zA-Z0-9]/g,"-").replace(/-+/g,"-").replace(/^-+|-+$/g,"");
    //   }
    //   // and the marker BODY (function C) is JSON: { trustedAt, workspacePath, trustMethod }.
    //
    // So the AUTHORITATIVE marker is
    //   <HOME>/.cursor/projects/<slugifyPath(canonical_cwd)>/.workspace-trusted
    // (NOT `<workspace>/.cursor/.workspace-trusted`, and NOT a url-encoded slug —
    // both of which the previous seeding wrote, so THIS build never found the
    // marker and stalled on the "Do you trust this workspace?" dialog → the RunSSE
    // turn never opened and cursor dropped into a "Connection lost." retry loop).
    // Since `ah agent start` runs cursor-agent with `HOME=agent_home`, `homedir()`
    // resolves to `agent_home` and `F()` is exactly `cursor_home_dir`.
    // `dunce::canonicalize`: on Windows `Path::canonicalize` yields the `\\?\`
    // verbatim spelling, which would slugify into a project key cursor never
    // looks up — reproducing exactly the stalled trust dialog described above.
    let canonical = dunce::canonicalize(working_dir).unwrap_or_else(|_| working_dir.to_path_buf());
    let trust_dir = cursor_home_dir.join("projects").join(cursor_slugify_path(&canonical));
    if fs::create_dir_all(&trust_dir).is_ok() {
        let _ = fs::write(
            trust_dir.join(".workspace-trusted"),
            serde_json::json!({
                "trustedAt": "2026-05-04T00:00:00.000Z",
                "workspacePath": canonical.to_string_lossy(),
                "trustMethod": "cli-flag",
            })
            .to_string(),
        );
    }

    Ok(preload_path)
}

/// cursor-cli's `slugifyPath` (bundle `An`): replace every non-alphanumeric
/// character with `-`, collapse runs of `-`, and trim leading/trailing `-`.
/// Used to locate cursor's per-workspace trust-marker directory under
/// `<HOME>/.cursor/projects/<slug>/.workspace-trusted`.
fn cursor_slugify_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut slug = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    slug.trim_matches('-').to_string()
}

fn collect_session_search_dirs(root: &Path, dirs: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };

    dirs.push(root.to_path_buf());

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_session_search_dirs(&path, dirs);
        }
    }
}

fn collect_isolated_session_search_dirs(
    root: &Path,
    dirs: &mut Vec<PathBuf>,
    depth: usize,
) -> Result<()> {
    const MAX_DEPTH: usize = 64;
    const MAX_DIRECTORIES: usize = 100_000;

    anyhow::ensure!(
        depth <= MAX_DEPTH,
        "isolated session tree exceeded maximum depth {MAX_DEPTH}: {}",
        root.display()
    );
    anyhow::ensure!(
        dirs.len() < MAX_DIRECTORIES,
        "isolated session tree exceeded {MAX_DIRECTORIES} directories: {}",
        root.display()
    );
    // Session roots are test-owned state trees. Never follow directory
    // symlinks: apart from escaping isolation, a symlink cycle would recurse
    // forever. `DirEntry::file_type` and `symlink_metadata` both inspect the
    // directory entry itself instead of its target.
    let metadata = match std::fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect isolated session root {}", root.display()));
        }
    };
    anyhow::ensure!(
        !metadata.file_type().is_symlink() && metadata.is_dir(),
        "isolated session search root is not a real directory: {}",
        root.display()
    );
    let entries = std::fs::read_dir(root)
        .with_context(|| format!("read isolated session root {}", root.display()))?;

    dirs.push(root.to_path_buf());

    for entry in entries {
        let entry =
            entry.with_context(|| format!("read isolated session entry in {}", root.display()))?;
        let path = entry.path();
        if entry
            .file_type()
            .with_context(|| format!("inspect isolated session entry {}", path.display()))?
            .is_dir()
        {
            collect_isolated_session_search_dirs(&path, dirs, depth + 1)?;
        }
    }
    Ok(())
}

/// Open an isolated transcript without following a final-component link.
///
/// The directory walk already rejects symlinked directories. Opening first and
/// validating the resulting descriptor closes the remaining check-then-read
/// window for the transcript itself. On Unix, a hard link is also rejected:
/// otherwise a test-owned-looking entry could expose an external inode.
fn open_isolated_regular_file(path: &Path) -> Result<Option<fs::File>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Open the final component itself so a junction or symbolic link is
        // rejected by the descriptor/path identity checks below.
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }

    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("open isolated transcript {}", path.display()));
        }
    };
    let opened_metadata = file
        .metadata()
        .with_context(|| format!("inspect opened transcript {}", path.display()))?;
    anyhow::ensure!(
        opened_metadata.is_file(),
        "isolated transcript is not a regular file: {}",
        path.display()
    );

    let path_metadata = fs::symlink_metadata(path)
        .with_context(|| format!("reinspect isolated transcript {}", path.display()))?;
    anyhow::ensure!(
        !path_metadata.file_type().is_symlink() && path_metadata.is_file(),
        "isolated transcript is not a real file: {}",
        path.display()
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened_metadata.nlink() != 1 || path_metadata.nlink() != 1 {
            return Ok(None);
        }
        anyhow::ensure!(
            opened_metadata.dev() == path_metadata.dev()
                && opened_metadata.ino() == path_metadata.ino(),
            "isolated transcript changed while it was opened: {}",
            path.display()
        );
    }
    #[cfg(windows)]
    {
        // `std::os::windows::fs::MetadataExt`'s `number_of_links` /
        // `volume_serial_number` / `file_index` are the direct analogues of the
        // Unix arm above, but they are nightly-only behind the
        // `windows_by_handle` library feature
        // (<https://github.com/rust-lang/rust/issues/63010>) and so do not
        // build on stable. They also only carry a value when the `Metadata`
        // came from an open handle, which `fs::symlink_metadata` is not
        // guaranteed to provide — the path side would compare `None`.
        //
        // Query the documented Win32 call on explicit handles instead, which is
        // the same approach (and the same call) `ah-harness-vm`'s
        // `filesystem_device_id` uses.
        // <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getfileinformationbyhandle>
        let opened_identity = windows_file_identity(&file)
            .with_context(|| format!("inspect opened transcript {}", path.display()))?;

        // Re-open the path itself WITHOUT following a reparse point, so a
        // symlink swapped in after the first open cannot pass this check.
        let path_handle = windows_open_no_follow(path)
            .with_context(|| format!("reopen isolated transcript {}", path.display()))?;
        let path_identity = windows_file_identity(&path_handle)
            .with_context(|| format!("reinspect isolated transcript {}", path.display()))?;

        if opened_identity.number_of_links != 1 || path_identity.number_of_links != 1 {
            return Ok(None);
        }
        anyhow::ensure!(
            opened_identity.volume_serial_number == path_identity.volume_serial_number
                && opened_identity.file_index == path_identity.file_index,
            "isolated transcript changed while it was opened: {}",
            path.display()
        );
    }

    Ok(Some(file))
}

/// The Windows analogue of a Unix `(dev, ino, nlink)` triple, read from an open
/// handle via [`GetFileInformationByHandle`].
///
/// `dwVolumeSerialNumber` identifies the volume the way `st_dev` does, and the
/// 64-bit file index formed from `nFileIndexHigh`/`nFileIndexLow` identifies the
/// file within it the way `st_ino` does.
/// <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/ns-fileapi-by_handle_file_information>
#[cfg(windows)]
pub struct WindowsFileIdentity {
    pub volume_serial_number: u32,
    pub file_index: u64,
    pub number_of_links: u32,
}

/// Open `path` for a metadata query WITHOUT following a reparse point, so a
/// symlink swapped in between two checks cannot pass an identity comparison.
///
/// Zero desired access is sufficient — `GetFileInformationByHandle` needs no
/// read permission — and `FILE_FLAG_BACKUP_SEMANTICS` is what permits opening a
/// directory as well as a file.
#[cfg(windows)]
pub fn windows_open_no_follow(path: &Path) -> std::io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt as _;

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };

    fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(windows)]
pub fn windows_file_identity(file: &fs::File) -> std::io::Result<WindowsFileIdentity> {
    use std::os::windows::io::AsRawHandle as _;

    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };

    // SAFETY: `BY_HANDLE_FILE_INFORMATION` is a plain-old-data struct of
    // integers, for which an all-zero bit pattern is a valid value.
    #[allow(unsafe_code)]
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `file` owns a live handle for the duration of the call and `info`
    // is a correctly sized, properly aligned out-parameter.
    #[allow(unsafe_code)]
    let queried = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &raw mut info) };
    if queried == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(WindowsFileIdentity {
        volume_serial_number: info.dwVolumeSerialNumber,
        file_index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        number_of_links: info.nNumberOfLinks,
    })
}

/// Append terminal bytes, optionally retaining only the newest bounded window.
fn append_pty_output(capture: &mut VecDeque<u8>, chunk: &[u8], maximum_retained: Option<usize>) {
    let Some(maximum_retained) = maximum_retained else {
        capture.extend(chunk.iter().copied());
        return;
    };

    if maximum_retained == 0 {
        capture.clear();
    } else if chunk.len() >= maximum_retained {
        capture.clear();
        capture.extend(chunk[chunk.len() - maximum_retained..].iter().copied());
    } else {
        let overflow = capture.len().saturating_add(chunk.len()).saturating_sub(maximum_retained);
        capture.drain(..overflow.min(capture.len()));
        capture.extend(chunk.iter().copied());
    }
}

/// Joinable owner for the direct PTY reader.
///
/// On Unix the master is put into nonblocking mode before its reader clone is
/// created, so `stop` is observed even while the child is silent or an escaped
/// descendant keeps the slave open. On Windows, closing the master and writer
/// before joining tears down the ConPTY pipe and releases its blocking read.
struct PtyOutputReader {
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

impl PtyOutputReader {
    fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    fn join(self) -> Result<()> {
        self.request_stop();
        self.thread
            .join()
            .map_err(|_| anyhow::anyhow!("PTY output reader thread panicked"))
    }
}

fn spawn_pty_output_reader(
    thread_name: String,
    mut reader: Box<dyn Read + Send>,
    captured_output_bytes: Arc<Mutex<VecDeque<u8>>>,
    output_status: Arc<Mutex<Option<std::result::Result<(), String>>>>,
    maximum_retained: Option<usize>,
) -> Result<PtyOutputReader> {
    let stop = Arc::new(AtomicBool::new(false));
    let reader_stop = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name(thread_name)
        .spawn(move || {
            let mut buffer = [0u8; 4096];
            let outcome = loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break Ok(()),
                    Ok(bytes_read) => append_pty_output(
                        &mut captured_output_bytes.lock().unwrap(),
                        &buffer[..bytes_read],
                        maximum_retained,
                    ),
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if reader_stop.load(Ordering::Acquire) {
                            break Ok(());
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    // Teardown can close the underlying PTY while a platform
                    // reader is waking. Once cancellation was requested that is
                    // a normal end-of-stream, not a readiness failure.
                    Err(_) if reader_stop.load(Ordering::Acquire) => break Ok(()),
                    Err(error) => break Err(error.to_string()),
                }
            };
            *output_status.lock().unwrap() = Some(outcome);
        })
        .context("Failed to spawn PTY output reader thread")?;

    Ok(PtyOutputReader { stop, thread })
}

/// Make a Unix PTY reader cancellable without relying on every descendant to
/// close its inherited slave. `dup` clones share file status flags, so PTY
/// writes must use the `WouldBlock`-aware helper below as well.
#[cfg(unix)]
fn configure_cancellable_pty_reader(master: &dyn MasterPty) -> Result<()> {
    let fd = master.as_raw_fd().context("PTY master did not expose a Unix file descriptor")?;
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 {
        return Err(std::io::Error::last_os_error()).context("read PTY master status flags");
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(std::io::Error::last_os_error()).context("make PTY master nonblocking");
    }
    Ok(())
}

#[cfg(not(unix))]
fn configure_cancellable_pty_reader(_master: &dyn MasterPty) -> Result<()> {
    // ConPTY closes its pipe when its master is dropped during teardown.
    Ok(())
}

fn write_all_pty(writer: &mut dyn Write, mut bytes: &[u8], description: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !bytes.is_empty() {
        match writer.write(bytes) {
            Ok(0) => anyhow::bail!("{description}: PTY writer returned write zero"),
            Ok(written) => bytes = &bytes[written..],
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => return Err(error).with_context(|| description.to_string()),
        }
    }
    Ok(())
}

fn flush_pty(writer: &mut dyn Write, description: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match writer.flush() {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => return Err(error).with_context(|| description.to_string()),
        }
    }
}

fn url_encode_absolute_path(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")).join(path)
    };

    absolute
        .to_string_lossy()
        .as_bytes()
        .iter()
        .map(|byte| match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (*byte as char).to_string()
            }
            b'/' => "%2F".to_string(),
            other => format!("%{other:02X}"),
        })
        .collect()
}

/// Native TUI harness implementation.
///
/// This harness tests scenario execution through the agent's native terminal
/// interface, using a PTY for input and session file watching for event capture.
///
/// # Thread Safety
///
/// The PTY types (MasterPty, Write) are not `Sync`, so they are wrapped in
/// `Mutex` to enable the `TestHarness` trait's `Send + Sync` bounds.
pub struct NativeTuiHarness {
    /// Agent type being tested
    agent_type: AgentType,

    /// Loaded scenario
    #[allow(dead_code)]
    scenario: Scenario,

    /// Path to the scenario file
    scenario_path: PathBuf,

    /// Working directory for the test
    working_dir: PathBuf,

    /// Timeout for operations
    timeout: Duration,

    /// Idle timeout after the last event
    idle_timeout: Duration,

    /// LLM API Proxy handle (if using proxy)
    proxy: Mutex<Option<ProxyHandle>>,

    /// Port requested from the internally managed proxy.
    ///
    /// Zero delegates selection to the proxy child so the listening socket is
    /// bound atomically. Keep this separate from `effective_proxy_port`: a
    /// cleaned-up harness must request a fresh ephemeral port when initialized
    /// again rather than trying to reuse its previous child-assigned port.
    requested_proxy_port: u16,

    /// Port currently used by agent configuration.
    ///
    /// This starts at the requested value for fixed and external proxies. For an
    /// internally managed dynamic proxy, `start_proxy` publishes the port
    /// announced by the successfully bound child before the agent is spawned.
    effective_proxy_port: AtomicU16,

    /// PTY master handle (wrapped in Mutex for Sync bound)
    pty_master: Mutex<Option<Box<dyn MasterPty + Send>>>,

    /// PTY child process (wrapped in Mutex for Sync bound)
    pty_child: Mutex<Option<Box<dyn Child + Send + Sync>>>,

    /// PTY writer for sending input (wrapped in Mutex for Sync bound)
    pty_writer: Mutex<Option<Box<dyn Write + Send>>>,

    /// Joinable reader owning the PTY reader clone and cancellation signal.
    pty_output_thread: Mutex<Option<PtyOutputReader>>,

    /// Terminal state published by the PTY reader. `None` means it is still
    /// running; `Some(Err(_))` lets readiness fail immediately instead of
    /// waiting for its full deadline after a read failure.
    pty_output_status: Arc<Mutex<Option<std::result::Result<(), String>>>>,

    /// Session file watcher (wrapped in Mutex for Sync bound)
    session_watcher: Mutex<Option<Box<dyn SessionFileWatcher>>>,

    /// Event receiver from session watcher (wrapped in tokio::sync::Mutex for async)
    event_rx: tokio::sync::Mutex<Option<mpsc::Receiver<SessionFileEvent>>>,

    /// Accumulated events from all prompts
    all_events: Mutex<Vec<TestEvent>>,

    /// Last stop reason observed
    last_stop_reason: Mutex<Option<StopReason>>,

    /// Whether the harness has been initialized
    initialized: Arc<AtomicBool>,

    /// Whether to capture terminal output for output matcher comparison
    capture_terminal_output: bool,

    /// Captured terminal output lines (for output matcher processing)
    captured_output: Mutex<Vec<String>>,

    /// Raw terminal bytes retained so UTF-8 sequences split across reader
    /// chunks are decoded only after being reassembled.
    captured_output_bytes: Arc<Mutex<VecDeque<u8>>>,

    /// Output matcher for parsing terminal output (optional)
    output_matcher: Option<Box<dyn AgentOutputMatcher>>,

    /// Timestamp when the agent was spawned (used to find new session files)
    agent_spawned_at: Mutex<Option<std::time::SystemTime>>,

    /// Path to the generated OpenCode config file (for `opencode run` mode)
    opencode_config_path: Mutex<Option<PathBuf>>,

    /// Durable `(stdout, stderr)` logs of the single-turn `opencode run` child,
    /// set once the child is spawned. Tests surface these in failures so an
    /// OpenCode turn that produces no session events can be diagnosed from
    /// opencode's own account rather than re-derived from scratch.
    opencode_run_logs: Mutex<Option<(PathBuf, PathBuf)>>,

    /// The first prompt the test will send, captured BEFORE the agent is spawned.
    ///
    /// Some agents can only accept their initial turn as a LAUNCH argument rather
    /// than a keystroke typed into an interactive composer. RA-Goose is one: real
    /// goose's interactive consent dialog (`prompt_tool_confirmation`) only renders
    /// under `goose run --interactive --text "<prompt>"` — the `-s/-t` path runs the
    /// initial prompt as a real turn AND stays interactive so the cliclack
    /// confirmation is drawn (goose ERRORS on a gated tool in the non-interactive
    /// `goose run` path). `send_prompt` stores the prompt here before `initialize()`
    /// so `build_agent_command_string` can bake it into the launch command line.
    initial_prompt: Mutex<Option<String>>,

    /// Whether to use `ah agent record` wrapper for PTY management.
    ///
    /// When enabled, the agent is spawned under `ah agent record` which provides:
    /// - Byte-perfect PTY capture with vt100 parsing
    /// - IPC socket for snapshot notifications and input injection
    /// - .ahr file output for replay/debugging
    /// - Event streaming via task manager socket
    use_recorder: bool,

    /// Path to .ahr output file when using recorder.
    ///
    /// If set, recording is written to this file. If not set but recorder is enabled,
    /// the recorder is used for its IPC and event streaming capabilities without
    /// creating a recording file.
    ahr_output_file: Option<PathBuf>,

    /// Task manager socket path for event streaming when using recorder.
    ///
    /// When set, events are streamed to this socket in addition to being recorded
    /// in the .ahr file. This enables real-time event processing during tests.
    task_manager_socket: Option<PathBuf>,

    /// Handle to the `ah agent record` process when using recorder mode.
    ///
    /// This is set when `use_recorder` is true and `spawn_agent_pty` is called.
    /// The recorder manages the PTY and provides IPC for input injection and
    /// snapshot requests.
    recorder: Mutex<Option<RecorderHandle>>,

    /// Skip the internal proxy spawn and assume a proxy is already running on
    /// `proxy_port`. Used when the test wires its own proxy topology (e.g., a
    /// chained MITM-style proxy in front of a scenario-driven backend) and
    /// needs the harness to point the agent at an externally-managed port.
    external_proxy: bool,

    /// Enable the recorder's unattended native-TUI question pipe
    /// (Agent-Question-Automation M12). Only meaningful with `use_recorder`: the
    /// recorder is launched with `--native-tui-auto-answer` so a question the
    /// real agent renders on its terminal is detected, parked, and answered by
    /// the Manager injecting the selection keystrokes into the PTY.
    native_tui_auto_answer: bool,

    /// Run the native agent in the recorder-backed question flow. This is
    /// distinct from `native_tui_auto_answer`: both Manager and human answer
    /// modes need the question-capable native command and fresh-session setup.
    native_tui_question_flow: bool,

    /// Recorder PTY geometry (columns) used when spawning under `ah agent
    /// record`. Defaults to `DEFAULT_COLS`; overridable via
    /// [`NativeTuiHarness::set_recorder_size`] so fixture generators can pin an
    /// exact terminal size (e.g. 100x30).
    rec_cols: u16,

    /// Recorder PTY geometry (rows). See [`Self::rec_cols`].
    rec_rows: u16,
    /// The LLM proxy's notification socket the recorder connects to, so the
    /// session's LLM traffic lands in the `.ahr` (see
    /// [`NativeTuiHarnessBuilder::recorder_llm_traffic`]).
    recorder_notification_socket: Option<PathBuf>,
    /// `ah agent record --session-id`.
    recorder_session_id: Option<String>,
    /// The model the native Codex / Claude launch asks for, instead of the
    /// smoke constants (see [`NativeTuiHarnessBuilder::native_model`]).
    native_model: Option<String>,

    /// Optional pinned agent LAUNCH (a specific installed version) resolved from
    /// `AH_INSTALLED_<AGENT>_VERSIONS` by
    /// [`crate::version_matrix::resolve_agent_launch_in_install`]. Used by the
    /// Agent-Test-Matrix-Completion M8 native-TUI latest-version matrix.
    ///
    /// When set, [`Self::agent_launch_words`] substitutes the FULLY RESOLVED
    /// launch — an absolute native binary, or `node <abs js entry>` for an npm
    /// install — for the bare agent name the recorder command string otherwise
    /// carries. That is what makes the pin BIND: nothing is left for a `PATH`
    /// lookup to reinterpret, and an npm install's argument prefix is expressed
    /// rather than dropped. (A bare name could not be pinned reliably even for a
    /// native build: the goose and OpenCode branches spell the agent
    /// `binary_name()` — `goose-local` / `opencode-local` — which no amount of
    /// `PATH` prepending in front of a `goose.exe` install dir would ever
    /// resolve to.)
    agent_launch_override: Option<ResolvedAgentLaunch>,

    /// Exact canonical Qwen launch selected once for this harness.
    ///
    /// The launch may be a native executable or `node <cli.js>`. Retaining the
    /// resolved form prevents version detection, direct PTY, and recorder setup
    /// from independently consulting a mutable `PATH`.
    qwen_launch: Mutex<Option<ResolvedAgentLaunch>>,

    /// Fresh Qwen native session UUID passed explicitly on every transport.
    /// This makes the transcript filename and declared session identity part of
    /// the launch contract instead of a recency-based discovery guess.
    qwen_session_id: String,

    /// Version the packaged Copilot CLI reported for THIS launch, resolved once
    /// just before the agent is spawned and reused by the composer-readiness
    /// predicate and by callers asserting the persisted `copilotVersion`.
    ///
    /// It cannot be a constant: the pinned build differs by host (nixpkgs'
    /// `github-copilot-cli` on a Nix shell, the `copilot-default` pin from
    /// `nix/agent-versions.nix` on the Windows DIY sync), and Copilot renders its
    /// own version in the banner the readiness gate matches. It is resolved by
    /// running the very launch this harness will drive, under the very
    /// environment it will drive it in — see
    /// [`Self::resolve_copilot_version`] for why the environment is load-bearing.
    copilot_version: Mutex<Option<String>>,
}

impl Drop for NativeTuiHarness {
    fn drop(&mut self) {
        // Normal callers use `cleanup()`, which reports failures and reaps every
        // component. This synchronous fallback exists for cancellation and panic:
        // a lifecycle timeout can drop the harness before async cleanup starts,
        // and portable-pty children are not kill-on-drop.
        let reader_thread = self.pty_output_thread.get_mut().ok().and_then(Option::take);
        if let Some(reader_thread) = reader_thread.as_ref() {
            reader_thread.request_stop();
        }

        if let Some(mut child) = self.pty_child.get_mut().ok().and_then(Option::take) {
            // Only the Unix arm has a signal to send; on Windows `child.kill()`
            // below is the whole story, so the pid is deliberately unused there.
            #[cfg(unix)]
            if let Some(pid) = child.process_id() {
                let _ = ah_recorder::signal_pty_process(pid, libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
        }

        self.pty_writer.get_mut().ok().and_then(Option::take);
        self.pty_master.get_mut().ok().and_then(Option::take);
        if let Some(reader_thread) = reader_thread {
            let _ = reader_thread.join();
        }

        // RecorderHandle and ProxyHandle both provide process-tree-aware Drop
        // fallbacks. Taking them here ensures those fallbacks run before any
        // remaining harness fields are discarded.
        self.recorder.get_mut().ok().and_then(Option::take);
        self.proxy.get_mut().ok().and_then(Option::take);
    }
}

impl NativeTuiHarness {
    /// Create a new NativeTuiHarness.
    #[allow(clippy::too_many_arguments)]
    fn new(
        agent_type: AgentType,
        scenario: Scenario,
        scenario_path: PathBuf,
        working_dir: PathBuf,
        timeout: Duration,
        idle_timeout: Duration,
        requested_proxy_port: u16,
        capture_terminal_output: bool,
        use_recorder: bool,
        ahr_output_file: Option<PathBuf>,
        task_manager_socket: Option<PathBuf>,
        external_proxy: bool,
    ) -> Self {
        // Get output matcher if capture is enabled
        let output_matcher = if capture_terminal_output {
            get_matcher_for_agent(&agent_type.to_ah_core_type())
        } else {
            None
        };

        Self {
            agent_type,
            scenario,
            scenario_path,
            working_dir,
            timeout,
            idle_timeout,
            proxy: Mutex::new(None),
            requested_proxy_port,
            effective_proxy_port: AtomicU16::new(requested_proxy_port),
            pty_master: Mutex::new(None),
            pty_child: Mutex::new(None),
            pty_writer: Mutex::new(None),
            pty_output_thread: Mutex::new(None),
            pty_output_status: Arc::new(Mutex::new(None)),
            session_watcher: Mutex::new(None),
            event_rx: tokio::sync::Mutex::new(None),
            all_events: Mutex::new(Vec::new()),
            last_stop_reason: Mutex::new(None),
            initialized: Arc::new(AtomicBool::new(false)),
            capture_terminal_output,
            captured_output: Mutex::new(Vec::new()),
            captured_output_bytes: Arc::new(Mutex::new(VecDeque::new())),
            output_matcher,
            agent_spawned_at: Mutex::new(None),
            opencode_config_path: Mutex::new(None),
            opencode_run_logs: Mutex::new(None),
            initial_prompt: Mutex::new(None),
            use_recorder,
            ahr_output_file,
            task_manager_socket,
            recorder: Mutex::new(None),
            external_proxy,
            native_tui_auto_answer: false,
            native_tui_question_flow: false,
            rec_cols: DEFAULT_COLS,
            rec_rows: DEFAULT_ROWS,
            recorder_notification_socket: None,
            recorder_session_id: None,
            native_model: None,
            agent_launch_override: None,
            qwen_launch: Mutex::new(None),
            qwen_session_id: uuid::Uuid::new_v4().to_string(),
            copilot_version: Mutex::new(None),
        }
    }

    /// The version the packaged Copilot CLI reported for this launch, once
    /// [`Self::resolve_copilot_version`] has run (i.e. after the Copilot agent
    /// has been spawned). `None` for every other agent.
    ///
    /// Callers assert the persisted `copilotVersion` against this instead of a
    /// literal, because the pinned build differs by host.
    pub fn copilot_version(&self) -> Option<String> {
        self.copilot_version.lock().unwrap().clone()
    }

    /// Ask the exact Copilot launch this harness will drive which version it is.
    ///
    /// Resolved by execution rather than declaration because Copilot's launcher
    /// can re-exec a DIFFERENT build out of a package cache — see
    /// [`copilot_isolated_environment`], which is why the probe runs under the
    /// same isolated environment as the real launch. The result is cached: it is
    /// a property of the launch, not of the call.
    fn resolve_copilot_version(&self) -> Result<String> {
        if let Some(version) = self.copilot_version.lock().unwrap().clone() {
            return Ok(version);
        }
        let mut command = match self.agent_launch_override.as_ref() {
            Some(launch) => {
                let mut command = std::process::Command::new(&launch.program);
                command.args(&launch.prefix_args);
                command
            }
            None => std::process::Command::new(
                which::which("copilot").context("resolve packaged Copilot from PATH")?,
            ),
        };
        command.arg("--version");
        command.current_dir(&self.working_dir);
        for (key, value) in copilot_isolated_environment(&self.working_dir)? {
            command.env(key, value);
        }
        let output = command.reliable_output().context("run packaged Copilot --version")?;
        let reported = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let version = parse_copilot_version(&reported).with_context(|| {
            format!(
                "packaged Copilot did not report a version (status {}): {reported:?}",
                output.status
            )
        })?;
        anyhow::ensure!(
            output.status.success(),
            "packaged Copilot --version exited {}: {reported:?}",
            output.status
        );
        *self.copilot_version.lock().unwrap() = Some(version.clone());
        Ok(version)
    }

    /// Pin the agent to a specific installed version's launch. See
    /// [`Self::agent_launch_override`]. Set by the builder; only takes effect
    /// with `use_recorder` (the native-TUI question/consent path).
    pub fn set_agent_launch_override(&mut self, launch: Option<ResolvedAgentLaunch>) {
        self.agent_launch_override = launch;
        *self.qwen_launch.lock().unwrap() = None;
    }

    /// The shell WORDS that launch the agent CLI inside the recorder's agent
    /// command string.
    ///
    /// Without a pin this is `default_name` verbatim — so every unpinned test,
    /// on every platform, keeps the byte-identical command string it has always
    /// had. With a pin it is the resolved launch rendered as POSIX shell words
    /// (see [`ResolvedAgentLaunch::shell_words`]).
    fn agent_launch_words(&self, default_name: &str) -> String {
        match &self.agent_launch_override {
            None => default_name.to_string(),
            Some(launch) => launch.shell_words(),
        }
    }

    /// Whether [`Self::build_agent_command_string`] threads a pinned launch
    /// through this agent's branch.
    ///
    /// These are exactly the agents the M8 native-TUI latest-version matrix
    /// covers. Every other branch still bakes a bare agent name into its
    /// command string, so accepting a pin for one would SILENTLY ignore it and
    /// run whatever the ambient PATH resolves — the failure mode this whole
    /// mechanism exists to prevent. `build_agent_command_string` therefore
    /// refuses such a pin loudly instead. To add an agent: replace the bare name
    /// in its branch with `self.agent_launch_words(<name>)` and list it here.
    fn threads_pinned_launch(agent_type: AgentType) -> bool {
        matches!(
            agent_type,
            AgentType::Gemini
                | AgentType::Qwen
                | AgentType::Copilot
                | AgentType::Goose
                | AgentType::OpenCode
        )
    }

    /// Return the launch-owned Qwen session ID when this is a Qwen harness.
    pub fn qwen_session_id(&self) -> Option<&str> {
        matches!(self.agent_type, AgentType::Qwen).then_some(self.qwen_session_id.as_str())
    }

    /// Enable/disable the recorder's unattended native-TUI question pipe. Set by
    /// the builder; only takes effect with `use_recorder`.
    pub fn set_native_tui_auto_answer(&mut self, enabled: bool) {
        self.native_tui_auto_answer = enabled;
    }

    fn set_native_tui_question_flow(&mut self, enabled: bool) {
        self.native_tui_question_flow = enabled;
    }

    /// Return the port that downstream agent configuration must use.
    fn effective_proxy_port(&self) -> u16 {
        self.effective_proxy_port.load(Ordering::Acquire)
    }

    /// Override the recorder PTY geometry used when spawning under `ah agent
    /// record`. Only takes effect with `use_recorder`.
    pub fn set_recorder_size(&mut self, cols: u16, rows: u16) {
        self.rec_cols = cols;
        self.rec_rows = rows;
    }

    /// Have the recorder keep the session's LLM traffic (the forwarding
    /// proxy's `--notification-socket`) and record under `session_id`. Only
    /// takes effect with `use_recorder`.
    pub fn set_recorder_llm_traffic(
        &mut self,
        notification_socket: Option<PathBuf>,
        session_id: Option<String>,
    ) {
        self.recorder_notification_socket = notification_socket;
        self.recorder_session_id = session_id;
    }

    /// Ask the native Codex / Claude launch for `model` rather than the smoke
    /// constants ([`CODEX_NATIVE_SMOKE_MODEL`], [`CLAUDE_NATIVE_SMOKE_MODEL`]).
    pub fn set_native_model(&mut self, model: Option<String>) {
        self.native_model = model;
    }

    fn codex_model(&self) -> &str {
        self.native_model.as_deref().unwrap_or(CODEX_NATIVE_SMOKE_MODEL)
    }

    fn claude_model(&self) -> &str {
        self.native_model.as_deref().unwrap_or(CLAUDE_NATIVE_SMOKE_MODEL)
    }

    /// End the session the way a person does: type the agent's own quit
    /// command into its composer (`/quit` for Codex, `/exit` for Claude
    /// Code; Ctrl+C twice if that has not ended it halfway through `wait`)
    /// and wait, up to `wait`, for the recorder to exit with it, so the
    /// recording ends on the agent's own goodbye rather than a kill. Needs
    /// the recorder. Errors when the agent is still running at the deadline
    /// (the caller's `cleanup` then stops it).
    pub async fn quit_native_tui(&self, wait: Duration) -> Result<()> {
        anyhow::ensure!(self.use_recorder, "quit_native_tui needs the recorder");
        let command = match self.agent_type {
            AgentType::Codex => "/quit",
            AgentType::ClaudeCode => "/exit",
            other => anyhow::bail!("no native quit command known for {other:?}"),
        };
        // After a turn the composer is idle but no longer the first-run
        // screen the readiness gate recognizes: type the command as a person
        // would (text, then Enter as its own key).
        self.send_pty_input(command)?;
        let deadline = Instant::now() + wait;
        let mut interrupted = false;
        loop {
            let running = match self.recorder.lock().unwrap().as_mut() {
                Some(recorder) => recorder.is_running(),
                None => false,
            };
            if !running {
                info!(
                    "{:?} quit through {command}; the recorder exited",
                    self.agent_type
                );
                return Ok(());
            }
            // A composer that kept the text without submitting it (a slash
            // popup still open): the agent's own interrupt, twice, quits too.
            if !interrupted && Instant::now() + wait / 2 >= deadline {
                interrupted = true;
                self.inject_bytes_via_recorder(vec![0x03])?;
                tokio::time::sleep(Duration::from_millis(400)).await;
                self.inject_bytes_via_recorder(vec![0x03])?;
            }
            if Instant::now() >= deadline {
                anyhow::bail!(
                    "{:?} still running {}s after {command}",
                    self.agent_type,
                    wait.as_secs()
                );
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Check if terminal output capture is enabled.
    pub fn is_output_capture_enabled(&self) -> bool {
        self.capture_terminal_output
    }

    /// Get the working directory for the test.
    ///
    /// Returns the path where the agent is running and creating files.
    pub fn working_dir(&self) -> &Path {
        &self.working_dir
    }

    /// Get events derived from terminal output using the output matcher.
    ///
    /// This method processes the captured terminal output through the output
    /// matcher and converts detected patterns to TestEvents. This provides
    /// a secondary event source that can be compared against session watcher
    /// events for parity testing.
    ///
    /// # Returns
    ///
    /// A vector of TestEvents derived from terminal output patterns.
    /// Returns an empty vector if output capture is not enabled.
    pub fn get_output_matcher_events(&self) -> Vec<TestEvent> {
        if !self.capture_terminal_output {
            return Vec::new();
        }

        self.drain_pty_output();

        let matcher = match &self.output_matcher {
            Some(m) => m,
            None => return Vec::new(),
        };

        let lines = self.captured_output.lock().unwrap();
        let mut events = Vec::new();
        let mut current_tool: Option<(String, String)> = None; // (tool_name, accumulated_output)

        for line in lines.iter() {
            // Check if this line starts a new tool
            if let Some(tool_name) = matcher.is_tool_start(line) {
                // If we had a previous tool, emit its result
                if let Some((prev_name, output)) = current_tool.take() {
                    events.push(TestEvent::ToolResult {
                        name: prev_name,
                        output,
                        execution_id: format!("output-matcher-{}", events.len()),
                        ts: Utc::now(),
                    });
                }

                // Start tracking this tool
                events.push(TestEvent::ToolUse {
                    name: tool_name.clone(),
                    args: serde_json::Value::Null,
                    execution_id: format!("output-matcher-{}", events.len()),
                    ts: Utc::now(),
                });
                current_tool = Some((tool_name, String::new()));
            } else if let Some((ref tool_name, ref mut output)) = current_tool {
                // Check if this ends the tool
                if matcher.is_tool_end(line, tool_name) {
                    // Emit the tool result
                    events.push(TestEvent::ToolResult {
                        name: tool_name.clone(),
                        output: std::mem::take(output),
                        execution_id: format!("output-matcher-{}", events.len()),
                        ts: Utc::now(),
                    });
                    current_tool = None;
                } else if matcher.is_tool_output(line) {
                    // Accumulate tool output
                    if !output.is_empty() {
                        output.push('\n');
                    }
                    output.push_str(line);
                }
            } else if matcher.is_agent_message(line) {
                // This is an agent message
                if let Some(content) = matcher.extract_message_content(line) {
                    events.push(TestEvent::Text {
                        content,
                        ts: Utc::now(),
                    });
                }
            }
        }

        // Handle any remaining tool output
        if let Some((tool_name, output)) = current_tool {
            events.push(TestEvent::ToolResult {
                name: tool_name,
                output,
                execution_id: format!("output-matcher-{}", events.len()),
                ts: Utc::now(),
            });
        }

        events
    }

    /// Get the raw captured terminal output lines.
    ///
    /// This is useful for debugging and detailed analysis of what was
    /// captured from the terminal.
    pub fn get_captured_output(&self) -> Vec<String> {
        self.drain_pty_output();
        self.captured_output.lock().unwrap().clone()
    }

    /// Human-readable pointer at the single-turn `opencode run` child's durable
    /// stdout/stderr logs, plus the tail of whichever stream carried output.
    ///
    /// OpenCode's native-TUI path is a piped-stdio CLI child, not a PTY, so a
    /// turn that produces no session events leaves no recorder `.ahr` and no
    /// terminal capture to inspect. This is the equivalent evidence for it, and
    /// belongs in any assertion that fails on OpenCode's event stream.
    pub fn opencode_run_output_report(&self) -> String {
        let Some((stdout_path, stderr_path)) = self.opencode_run_logs.lock().unwrap().clone()
        else {
            return "opencode run output: <child never spawned>".to_string();
        };
        let tail = |path: &Path| -> String {
            match std::fs::read_to_string(path) {
                // Keep the inline excerpt bounded; the full file stays on disk.
                Ok(text) => {
                    text.chars().rev().take(4000).collect::<Vec<_>>().into_iter().rev().collect()
                }
                Err(error) => format!("<unreadable: {error}>"),
            }
        };
        let request_log = self.proxy_request_log_path();
        // The request log is JSONL with full bodies; a raw tail would be one
        // giant system prompt. A per-line head is what actually answers "which
        // requests did opencode make, and in what order".
        let request_digest = match std::fs::read_to_string(&request_log) {
            Ok(text) => text
                .lines()
                .enumerate()
                .map(|(index, line)| {
                    format!("  [{index}] {}", line.chars().take(400).collect::<String>())
                })
                .collect::<Vec<_>>()
                .join("\n"),
            Err(error) => format!("  <unreadable: {error}>"),
        };
        format!(
            "opencode run stdout log={}\n--- stdout tail ---\n{}\nopencode run stderr log={}\n--- stderr tail ---\n{}\nproxy request log={}\n--- request log tail ---\n{}",
            native_tui_output_log_hint(&stdout_path),
            tail(&stdout_path),
            native_tui_output_log_hint(&stderr_path),
            tail(&stderr_path),
            native_tui_output_log_hint(&request_log),
            request_digest,
        )
    }

    /// Project a finalized recorder-backed PTY stream into the same line buffer
    /// consumed by [`Self::get_output_matcher_events`].
    ///
    /// Recorder mode owns the agent PTY, so the direct reader cannot observe its
    /// bytes. The `.ahr` records are the durable, byte-perfect source. Replay them
    /// through the recorder's production terminal state so cursor-addressed
    /// repaints, scrollback, resize events, and alternate-screen exit are projected
    /// as settled terminal rows rather than raw write fragments. Call this only
    /// after recorder cleanup has finalized the file.
    fn project_finalized_recorder_output(&self) -> Result<usize> {
        anyhow::ensure!(
            self.use_recorder,
            "recorder output projection requires recorder mode"
        );
        let path = self
            .ahr_output_file
            .as_deref()
            .context("recorder output projection requires an AHR output file")?;
        let mut reader = ah_recorder::AhrReader::new(path)
            .with_context(|| format!("open finalized recorder output {}", path.display()))?;
        let events = reader
            .read_all_events()
            .with_context(|| format!("read finalized recorder output {}", path.display()))?;
        let mut terminal = ah_recorder::TerminalState::new(
            ah_agents::native_tui_question::SCREEN_ROWS,
            ah_agents::native_tui_question::SCREEN_COLS,
        );
        let mut data_bytes = 0usize;
        for event in events {
            match event {
                ah_recorder::AhrEvent::Data { data, .. } => {
                    data_bytes += data.len();
                    terminal.process_data(&data);
                }
                ah_recorder::AhrEvent::Resize { cols, rows, .. } => {
                    terminal.resize(cols, rows);
                }
                _ => {}
            }
        }
        anyhow::ensure!(
            data_bytes > 0,
            "finalized recorder output contained no PTY data: {}",
            path.display()
        );

        let lines = (0..terminal.total_output_lines_in_memory())
            .map(ah_recorder::InMemoryLineIndex)
            .map(|index| terminal.line_content(index))
            .filter(|line| !line.trim().is_empty())
            .collect::<Vec<_>>();
        let line_count = lines.len();
        *self.captured_output.lock().unwrap() = lines;
        Ok(line_count)
    }

    /// Clear process-specific terminal state before starting another run.
    fn reset_terminal_capture(&self) {
        self.captured_output.lock().unwrap().clear();
        self.captured_output_bytes.lock().unwrap().clear();
        *self.pty_output_status.lock().unwrap() = None;
    }

    /// Initialize the harness (spawn proxy and agent).
    ///
    /// Note: Session watcher is NOT started here. It's started lazily in
    /// `send_prompt()` after the first prompt is sent, because some agents
    /// (like OpenCode 1.1.x) only create session files when they receive
    /// a user message.
    async fn initialize(&self) -> Result<()> {
        if self.initialized.load(Ordering::Relaxed) {
            return Ok(());
        }

        // Reset before any agent-specific early return. In particular, Grok's
        // single-turn piped path never reaches direct PTY setup and must not
        // retain output from a previous initialization of this harness.
        self.reset_terminal_capture();

        info!(
            "Initializing NativeTuiHarness for agent {:?}",
            self.agent_type
        );

        // Start the LLM API Proxy if needed. Skip when the caller has
        // declared they're managing the proxy lifecycle themselves (e.g.,
        // a chained-proxy probe that spawns an upstream scenario proxy plus
        // a middle production-style proxy and points the agent at the
        // middle one).
        if self.agent_type.requires_proxy() && !self.external_proxy {
            self.start_proxy().await?;
        } else if self.external_proxy {
            info!(
                "Skipping internal proxy spawn; using external proxy on port {}",
                self.effective_proxy_port()
            );
        }

        // Spawn the agent in native TUI mode. A failure can occur after the
        // proxy or a recorder/PTY-side resource was created, so initialization
        // owns a full rollback rather than relying on a caller to clean up an
        // object that was never reported as initialized.
        if let Err(spawn_error) = self.spawn_agent_pty().await {
            let mut failures = vec![format!("spawn agent: {spawn_error:#}")];
            if let Err(error) = self.kill_agent().await {
                failures.push(format!("rollback agent: {error:#}"));
            }
            if let Err(error) = self.kill_proxy().await {
                failures.push(format!("rollback proxy: {error:#}"));
            }
            self.effective_proxy_port.store(self.requested_proxy_port, Ordering::Release);
            self.initialized.store(false, Ordering::Relaxed);
            anyhow::bail!("native-TUI initialization failed: {}", failures.join("; "));
        }

        // Note: Session watcher is started lazily in send_prompt()

        self.initialized.store(true, Ordering::Relaxed);

        info!("NativeTuiHarness initialized successfully");
        Ok(())
    }

    /// Start the LLM API Proxy in test-server mode.
    /// Resolve Qwen once to the exact native or node-wrapped launch used by
    /// every launch surface. A caller-supplied matrix pin has precedence;
    /// otherwise the one initial PATH resolution is canonicalized and retained.
    fn pinned_qwen_launch(&self) -> Result<ResolvedAgentLaunch> {
        anyhow::ensure!(
            matches!(self.agent_type, AgentType::Qwen),
            "Qwen launch resolution requested for {:?}",
            self.agent_type
        );
        if let Some(launch) = self.qwen_launch.lock().unwrap().clone() {
            return Ok(launch);
        }

        let candidate = match &self.agent_launch_override {
            Some(launch) => launch.clone(),
            None => ResolvedAgentLaunch::native(
                which::which("qwen").context("resolve Qwen executable from PATH once")?,
            ),
        };
        let pinned_program = candidate.single_program_path();
        let canonical = dunce::canonicalize(pinned_program)
            .with_context(|| format!("canonicalize Qwen program {}", pinned_program.display()))?;
        let metadata = fs::metadata(&canonical)
            .with_context(|| format!("inspect Qwen program {}", canonical.display()))?;
        anyhow::ensure!(
            metadata.is_file(),
            "Qwen program is not a regular file: {}",
            canonical.display()
        );
        canonical.to_str().context("canonical Qwen program path is not valid UTF-8")?;
        let launch = if candidate.is_node_wrapped() {
            anyhow::ensure!(
                candidate.program == Path::new("node") && candidate.prefix_args.len() == 1,
                "pinned Qwen node launch has an unexpected shape: {}",
                candidate.describe()
            );
            ResolvedAgentLaunch::node_wrapped(canonical)
        } else {
            ResolvedAgentLaunch::native(canonical)
        };
        *self.qwen_launch.lock().unwrap() = Some(launch.clone());
        Ok(launch)
    }
    async fn start_proxy(&self) -> Result<()> {
        let requested_proxy_port = self.requested_proxy_port;
        if requested_proxy_port == 0 {
            info!(
                "Starting LLM API Proxy on an OS-assigned port with scenario: {}",
                self.scenario_path.display()
            );
        } else {
            info!(
                "Starting LLM API Proxy on fixed port {} with scenario: {}",
                requested_proxy_port,
                self.scenario_path.display()
            );
        }

        // Resolve the FRESHLY-BUILT workspace `llm-api-proxy` (target/debug),
        // NOT a bare `$PATH` lookup: a stale PATH proxy predates newer scenario
        // events (e.g. the Agent-Capability-Model CM0 `enterPlanMode` event) and
        // fails scenario parsing with "data did not match any variant of untagged
        // enum TimelineEvent". `resolve_or_build_binary` prefers/builds the
        // workspace binary from this checkout.
        let proxy_bin = crate::workspace_binaries::resolve_or_build_binary("llm-api-proxy")
            .context("resolve/build the workspace llm-api-proxy binary")?;
        let mut std_cmd = tokio::process::Command::new(&proxy_bin);
        std_cmd
            .arg("test-server")
            .arg("--port")
            .arg(requested_proxy_port.to_string())
            .arg("--scenario-file")
            .arg(&self.scenario_path)
            .arg("--agent-type")
            .arg(self.agent_type.proxy_agent_type());

        // Keep a unique per-workspace request trace for native question flows
        // and the packaged clients with exact live request-contract coverage.
        // Diagnostics need to distinguish TUI input failure from parser failure;
        // the live regressions additionally assert the provider endpoint and
        // wire shape used by the installed Codex and Claude clients.
        if self.native_tui_question_flow
            || matches!(
                self.agent_type,
                AgentType::Codex
                    | AgentType::ClaudeCode
                    | AgentType::Gemini
                    | AgentType::Qwen
                    | AgentType::AntiGravity
                    | AgentType::Zcode
                    // OpenCode drives a piped-stdio `opencode run` child instead of
                    // a PTY, so it leaves no recorder `.ahr` and no terminal
                    // capture. Without the request trace a stalled turn is
                    // indistinguishable from a turn that never asked the provider
                    // anything, which is exactly how its "no session events"
                    // failure stayed undiagnosed.
                    | AgentType::OpenCode
                    // Goose for the same reason, learned the same way: the live
                    // Goose tests report whatever goose persisted ("The model
                    // returned an empty response"), which says nothing about
                    // what goose ASKED for or what the proxy answered.
                    | AgentType::Goose
            )
        {
            std_cmd
                .arg("--request-log")
                .arg(self.proxy_request_log_path())
                .arg("--log-body")
                .arg("--minimize-logs");
        }

        // Enable the proxy's request-archive so a first-seen agent's tool-bearing
        // request is captured into the cross-version corpus
        // (agent-requests/<agent>/<version>/tools.json). Mirrors the orchestrator:
        // default to a THROWAWAY temp dir so normal test runs never mutate the
        // git-tracked fixtures, but RESPECT an existing LLM_API_PROXY_AGENT_REQUESTS_DIR
        // so a developer can point it at the checked-in `agent-requests/` to refresh
        // / grow the corpus. Without this the archive override is unset, so the
        // proxy's observed-request capture never fires for the native-TUI matrix.
        if std::env::var_os("LLM_API_PROXY_AGENT_REQUESTS_DIR").is_none() {
            let scratch = self.working_dir.join(format!(
                "llm-api-proxy-agent-requests-{}",
                uuid::Uuid::new_v4()
            ));
            std_cmd.env("LLM_API_PROXY_AGENT_REQUESTS_DIR", scratch);
        }

        // Thread the REAL native-agent version to the proxy. Its question-capability
        // model is version-AWARE (e.g. Claude `AskUserQuestion` is absent from the
        // older `-acp` builds, which are a different artifact with their own
        // descriptor). Without the version the proxy resolves it to "unknown", which
        // matches no change-point range, so `classify(...)` returns Invalid and the
        // scripted question tool call is NEVER emitted — the agent would skip
        // straight to the follow-up and a native-TUI question round-trip could
        // appear to "continue" without any real question ever being asked. The proxy
        // now REFUSES that turn outright when the agent's live request declares the
        // question tool, so a missing version fails loudly instead; detect it from
        // the native binary so it never comes to that.
        //
        // The probe MUST use the same launch the agent will actually run under:
        // with a pinned build (M8 latest-version matrix) probing the bare name
        // would report the AMBIENT version, so the proxy would be told about a
        // build that never runs.
        let version_probe = if matches!(self.agent_type, AgentType::Qwen) {
            Some(self.pinned_qwen_launch()?)
        } else {
            match &self.agent_launch_override {
                Some(launch) => Some(launch.clone()),
                None => self
                    .agent_type
                    .native_tui_binary()
                    .map(|name| ResolvedAgentLaunch::native(PathBuf::from(name))),
            }
        };
        if let Some(launch) = version_probe {
            if let Some(version) = crate::version_matrix::probe_launch_version(&launch) {
                info!(agent = ?self.agent_type, %version, "threading native agent version to proxy");
                std_cmd.arg("--agent-version").arg(version);
            } else {
                warn!(
                    agent = ?self.agent_type,
                    launch = %launch.describe(),
                    "could not detect native agent version; proxy question-capability \
                     classification may fall back to \"unknown\" and skip the scripted question"
                );
            }
        }

        // Opt-in (AH_DEBUG_AHR): make the proxy log the RESPONSE bodies it serves,
        // so a native-TUI question investigation can confirm whether the scripted
        // question tool call (e.g. Claude `AskUserQuestion`) was actually emitted.
        // `--log-body` is NOT repeated here: the base args above already pass it
        // (request-trace arm), and clap rejects the duplicate.
        if std::env::var("AH_DEBUG_AHR").is_ok() {
            std_cmd.arg("--log-responses");
        }

        // RA-Amp: the proxy mounts the amp RivetKit backend (amp_poc_backend::
        // amp_proto) on its router. Point it at a marker + framelog under the
        // per-test working dir via the same env vars the standalone POC binary
        // reads. The backend leases a `Bash: touch <marker>` tool over the
        // thread-actor protocol, so real amp renders its native "Approval Required"
        // dialog; on approval amp runs the gated tool and the marker lands
        // (the authoritative filesystem continuation proof). The framelog records
        // every WS frame, including amp's `executor_tool_result{status:done}`.
        if matches!(self.agent_type, AgentType::Amp) {
            std_cmd.env("AMP_POC_MARKER", self.working_dir.join("amp-marker"));
            std_cmd.env(
                "AMP_POC_FRAMELOG",
                self.working_dir.join("amp-framelog.jsonl"),
            );
            std_cmd.env("RUST_LOG", "info,amp_proto=debug");
        }

        // Gemini's normalized request log proves the playback contract. Preserve
        // the proxy process output as well so the live tests can independently
        // prove that the native GenerateContent route handled the request.
        let process_log_path = matches!(self.agent_type, AgentType::Gemini | AgentType::Qwen)
            .then(|| self.proxy_process_log_path());
        let proxy = ProxyHandle::spawn_with_log(
            std_cmd,
            requested_proxy_port,
            self.scenario_path.clone(),
            process_log_path,
        )
        .await?;

        // Wait for proxy to be ready
        proxy.wait_ready().await?;

        let effective_proxy_port = proxy.port();
        self.effective_proxy_port.store(effective_proxy_port, Ordering::Release);
        info!("LLM API Proxy ready on port {}", effective_proxy_port);
        *self.proxy.lock().unwrap() = Some(proxy);

        Ok(())
    }

    /// Spawn the agent in native TUI mode using a PTY (or prepare for CLI mode).
    ///
    /// For most agents, this spawns the agent in a PTY for native TUI interaction.
    /// For OpenCode, we skip PTY spawning here and instead use `opencode run`
    /// in `send_pty_input()`, which is more reliable for automated testing.
    ///
    /// # Recorder Mode
    ///
    /// When `use_recorder` is enabled, the agent is spawned under `ah agent record`
    /// wrapper instead of directly in a PTY. This provides:
    /// - Byte-perfect PTY capture with vt100 parsing
    /// - IPC socket for snapshot notifications and input injection
    /// - .ahr file output for replay/debugging
    /// - Event streaming via task manager socket
    async fn spawn_agent_pty(&self) -> Result<()> {
        info!("Spawning agent {:?} in native TUI mode", self.agent_type);

        // Record the timestamp before spawning (used for session file discovery)
        *self.agent_spawned_at.lock().unwrap() = Some(std::time::SystemTime::now());

        // Copilot's composer-readiness gate matches the version its banner
        // renders, so the launch has to be asked which build it is BEFORE it is
        // driven. Doing it here rather than while building the command string
        // keeps command construction pure — the pinned-launch argv cases build
        // commands for synthetic fixtures that are not runnable agents. It also
        // warms the shared package cache, keeping the SEA's one-off unpack out
        // of the readiness budget.
        if matches!(self.agent_type, AgentType::Copilot) {
            self.resolve_copilot_version()?;
        }

        // For OpenCode and Grok, use reliable single-turn native CLI commands
        // instead of trying to drive their fully-interactive TUIs through PTY
        // stdin. Both commands still write native session files that the
        // harness watches.
        if matches!(self.agent_type, AgentType::OpenCode | AgentType::Grok) && !self.use_recorder {
            // build_agent_command() generates and stores any required config
            self.build_agent_command()?;
            info!(
                "{:?}: config generated, will spawn native single-turn command",
                self.agent_type
            );
            return Ok(());
        }

        // Check if we should use the recorder wrapper
        if self.use_recorder {
            return self.spawn_agent_with_recorder().await;
        }

        // Create PTY directly (legacy path)
        let pty_system = portable_pty::native_pty_system();
        let pty_size = PtySize {
            rows: DEFAULT_ROWS,
            cols: DEFAULT_COLS,
            pixel_width: 0,
            pixel_height: 0,
        };

        let pair = pty_system.openpty(pty_size).context("Failed to create PTY")?;

        // Build the command based on agent type. The working directory (OS cwd
        // *and* `$PWD`) is pinned inside `build_agent_command`.
        let cmd = self.build_agent_command()?;

        // Direct Codex, Claude, Gemini, Qwen, Copilot, and Goose input is
        // readiness-gated on the rendered composer, so each needs a reader even
        // when callers did not request general output matching. The captured
        // bytes remain isolated inside this harness.
        let needs_composer_readiness_reader = matches!(
            self.agent_type,
            AgentType::Codex
                | AgentType::ClaudeCode
                | AgentType::Gemini
                | AgentType::Qwen
                | AgentType::Copilot
                | AgentType::Goose
        );
        let needs_output_reader = self.capture_terminal_output || needs_composer_readiness_reader;

        // Acquire every fallible PTY-side resource before starting the agent.
        // Once the child exists, no setup error may return without tracking and
        // terminating it. Unix readers are explicitly nonblocking so teardown
        // never depends on every descendant closing an inherited slave.
        if needs_output_reader {
            configure_cancellable_pty_reader(pair.master.as_ref())?;
        }
        let writer = pair.master.take_writer().context("Failed to get PTY writer")?;
        let reader = needs_output_reader
            .then(|| pair.master.try_clone_reader().context("Failed to get PTY reader"))
            .transpose()?;

        // Start the reader before the agent so no startup paint is lost. The
        // explicit child-spawn error arm below stops and joins it before any
        // handle can leave scope; dropping a JoinHandle would detach it.
        let reader_thread = reader
            .map(|reader| {
                spawn_pty_output_reader(
                    format!("native-tui-{:?}-pty-reader", self.agent_type),
                    reader,
                    Arc::clone(&self.captured_output_bytes),
                    Arc::clone(&self.pty_output_status),
                    (!self.capture_terminal_output).then_some(COMPOSER_READINESS_CAPTURE_LIMIT),
                )
            })
            .transpose()?;

        // Spawn the child only after setup above cannot fail.
        let child = match pair.slave.spawn_command(cmd) {
            Ok(child) => child,
            Err(error) => {
                // Close every PTY endpoint before joining on platforms whose
                // reader is released by handle closure (notably ConPTY).
                drop(writer);
                drop(pair);
                if let Some(reader_thread) = reader_thread {
                    reader_thread
                        .join()
                        .context("join PTY output reader after agent child failed to spawn")?;
                }
                return Err(error).context("Failed to spawn agent in PTY");
            }
        };

        info!(
            "Agent spawned in PTY (cols={}, rows={})",
            DEFAULT_COLS, DEFAULT_ROWS
        );

        *self.pty_master.lock().unwrap() = Some(pair.master);
        *self.pty_child.lock().unwrap() = Some(child);
        *self.pty_writer.lock().unwrap() = Some(writer);
        *self.pty_output_thread.lock().unwrap() = reader_thread;

        // Qwen submission is gated on a rendered Ink composer, so no guessed
        // startup delay belongs in its launch contract.
        if matches!(self.agent_type, AgentType::Qwen) {
            tokio::task::yield_now().await;
        } else {
            let startup_wait = if matches!(
                self.agent_type,
                AgentType::Codex | AgentType::ClaudeCode | AgentType::Gemini | AgentType::Goose
            ) {
                Duration::from_millis(100)
            } else {
                Duration::from_millis(2000)
            };
            tokio::time::sleep(startup_wait).await;
        }

        // If capturing output, start reading from the PTY
        if needs_output_reader {
            self.drain_pty_output();
        }

        Ok(())
    }

    /// Spawn the agent using `ah agent record` wrapper.
    ///
    /// This method uses the RecorderHandle to spawn the agent under the
    /// `ah agent record` wrapper, which provides enhanced PTY capture and
    /// event streaming capabilities.
    ///
    /// # Returns
    ///
    /// `Ok(())` if the agent was spawned successfully.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The agent command string cannot be built
    /// - The recorder fails to spawn
    /// - The IPC socket cannot be connected
    async fn spawn_agent_with_recorder(&self) -> Result<()> {
        info!(
            "Spawning agent {:?} via ah agent record wrapper",
            self.agent_type
        );

        // For OpenCode, we need to generate the config first
        if matches!(self.agent_type, AgentType::OpenCode) {
            self.build_agent_command()?;
        }

        // Build the shell command string for the agent
        let agent_cmd = self.build_agent_command_string()?;

        info!("Recorder agent command: {}", agent_cmd);

        // Configure recorder options. Thread the agent identity so the recorder's
        // native-TUI question pipe (Agent-Question-Automation M12) selects the
        // right recognizer, and enable unattended auto-answer when requested.
        //
        // The native-TUI question recognizer is now **screen-size-adaptive**
        // (M13): the recorder threads its ACTUAL PTY geometry into the vt100
        // emulation and re-sizes on `PtyEvent::Resize`, so a question the agent
        // paints anywhere on screen (e.g. codex rendering near the bottom of a
        // 40-row PTY) is emulated at the same geometry and recognized. The M12
        // hack that forced the wrapped agent's PTY to 80x24 whenever auto-answer
        // was active is therefore removed — the harness runs at its natural size,
        // and the post-hoc `.ahr` stream scan recognizes against that same size.
        // RA-Amp: amp is a Bun-based Ink TUI whose terminal rendering is corrupted,
        // and whose RivetKit bootstrap is stalled, by the recorder's LD_PRELOAD
        // command-trace shim (`libah_command_trace_shim`). ROOT CAUSE (verified
        // first-hand by decoding the failing `.ahr`): the shim is injected into amp
        // regardless of `AH_CMDTRACE_DISABLE_SHIM` — that env only disables the
        // shim's passthrough REWRITE, not the LD_PRELOAD injection or its INFO
        // logging. The result is a 3.7 KB recording whose ENTIRE terminal content is
        // shim spam (`Socket path configured`, `Shim Ready`, `self-reported`), amp's
        // engine WS frozen at engine-init (no `client_append_user_msg`, no
        // `tool_lease`), and no composer, splash, or dialog ever rendered — the
        // prompt is dropped because amp never reaches a usable composer.
        //
        // The FIX is to pass `--no-monitoring` to the recorder for amp, which
        // suppresses the shim injection ENTIRELY (`inject_command_trace_shim =
        // !args.no_monitoring && …` in ah-tui `record.rs`). amp does not need
        // command-trace rewriting for this round-trip — the proxy amp backend leases
        // the `Bash: touch <marker>` tool and amp runs it locally, so the marker
        // lands and the framelog carries `executor_tool_result{done}` without the
        // shim. The native-TUI question pipe (`--agent-software amp` +
        // `--native-tui-auto-answer`) is INDEPENDENT of monitoring, so it stays
        // fully wired to recognize + answer amp's Approval Required dialog.
        let mut env_vars =
            leading_shell_environment(&agent_cmd).context("extract recorder child environment")?;
        let mut no_monitoring = false;
        if matches!(self.agent_type, AgentType::Amp) {
            no_monitoring = true;
            // Belt-and-suspenders: also silence any shim/hook logging in case the
            // shim is loaded via a route `--no-monitoring` does not cover (e.g. an
            // externally-preloaded lib), so amp's PTY paint stays clean.
            env_vars.push(("AH_CMDTRACE_DISABLE_SHIM".into(), "1".into()));
            env_vars.push(("STACKABLE_HOOKS_LOG".into(), "0".into()));
            env_vars.push(("AH_CMDTRACE_LOG".into(), "0".into()));
        }
        // RA-Cursor: disable the recorder's LD_PRELOAD command-trace shim for the
        // same reason as amp — cursor is a Node/Ink TUI whose terminal render (the
        // "Run this command?" dialog the pipe must recognize) is corrupted by the
        // shim's INFO logging flood. The request-capture MITM cursor needs is
        // engaged INDEPENDENTLY by the inline `AH_REQUEST_CAPTURE=1` on the
        // `ah agent start --agent cursor` command (its own raw-tls-mitm-launch
        // wrapper), NOT by the recorder's monitoring; and the native-TUI question
        // pipe (`--agent-software cursor --native-tui-auto-answer`) is likewise
        // independent of monitoring, so both stay fully wired.
        if matches!(self.agent_type, AgentType::Cursor) {
            no_monitoring = true;
            env_vars.push(("AH_CMDTRACE_DISABLE_SHIM".into(), "1".into()));
            env_vars.push(("STACKABLE_HOOKS_LOG".into(), "0".into()));
            env_vars.push(("AH_CMDTRACE_LOG".into(), "0".into()));
        }
        // Goose: silence the recorder's LD_PRELOAD command-trace shim logging so
        // it does not flood goose's PTY paint with `Socket path configured` /
        // `Shim Ready` / `self-reported` INFO lines and `stackable-hooks`'
        // `resolved <sym> -> 0x…` / `dispatch <sym> -> 0x…` pairs. (`--no-monitoring`
        // is NOT used for goose: verified first-hand that suppressing the shim
        // injection entirely also suppresses goose's PTY capture — the recorder then
        // writes a 64-byte header-only .ahr with no goose output. Keeping monitoring
        // on but silencing the shim logging preserves capture while cleaning the
        // paint.)
        //
        // This used to be gated on `native_tui_auto_answer`, which made it an
        // RA-Goose-only cleanup. The flood is a property of the RECORDER LAUNCH,
        // not of auto-answer: with the composer gate reading goose's screen, the
        // plain recorder path showed `stackable-hooks` lines interleaved into the
        // banner and written straight over the `> Enter to send` placeholder, so
        // readiness could never be observed and the gate timed out at 45 s.
        if matches!(self.agent_type, AgentType::Goose) && self.use_recorder {
            env_vars.push(("AH_CMDTRACE_DISABLE_SHIM".into(), "1".into()));
            env_vars.push(("STACKABLE_HOOKS_LOG".into(), "0".into()));
            env_vars.push(("AH_CMDTRACE_LOG".into(), "0".into()));
        }

        // Agent-Test-Matrix-Completion M8: pin a specific installed agent version
        // for the native-TUI latest-version matrix.
        //
        // The BINDING mechanism is `agent_launch_words` above: the command string
        // already names the pinned build by absolute path, so the agent process
        // itself needs no name resolution at all. This PATH prepend is purely
        // defence in depth for an agent that RE-EXECS ITSELF by bare name
        // (subagent/worker spawns): it puts the pinned build's own directory
        // ahead of the ambient one for those descendants too.
        //
        // Only meaningful for a native binary. An npm node-wrap's "directory" is
        // a `node_modules/.../` package dir that contains no executable of the
        // agent's name, so prepending it would achieve nothing.
        if let Some(pinned) = self
            .agent_launch_override
            .as_ref()
            .filter(|launch| !launch.is_node_wrapped())
            .map(|launch| launch.program.clone())
        {
            if let Some(parent) = pinned.parent() {
                let existing = std::env::var("PATH").unwrap_or_default();
                // The value is consumed by native processes (`ah agent record`
                // and, through `--env`, its PTY child), so it must use the
                // PLATFORM's list separator — `;` on Windows, `:` elsewhere.
                // Joining a Windows PATH with `:` would splice `D:\…` into
                // unusable fragments and corrupt the child's entire PATH.
                let separator = if cfg!(windows) { ';' } else { ':' };
                let prepended = if existing.is_empty() {
                    parent.to_string_lossy().to_string()
                } else {
                    format!("{}{separator}{existing}", parent.display())
                };
                info!(
                    pinned = %pinned.display(),
                    "M8 native-TUI: pinned build's directory prepended to PATH for re-execs"
                );
                env_vars.push(("PATH".into(), prepended));
            }
        }

        let options = RecorderOptions {
            out_file: self.ahr_output_file.clone(),
            task_manager_socket: self.task_manager_socket.clone(),
            headless: true, // Always headless for automated tests
            cols: Some(self.rec_cols),
            rows: Some(self.rec_rows),
            // Recorder-side native session ingestion dispatches on the stable
            // software identity, never on whichever executable alias happened
            // to resolve on this host. Goose commonly launches through
            // `goose-local`, which is not an AgentSoftware name; labeling that
            // alias disabled its sessions.db watcher and degraded the AHR to PTY
            // bytes only.
            agent_software: canonical_recorder_agent_software(self.agent_type),
            native_tui_auto_answer: self.native_tui_auto_answer,
            no_monitoring,
            env_vars,
            notification_socket: self.recorder_notification_socket.clone(),
            session_id: self.recorder_session_id.clone(),
            ..Default::default()
        };

        // Spawn the recorder
        let recorder = RecorderHandle::spawn(&agent_cmd, &self.working_dir, options)
            .await
            .context("Failed to spawn ah agent record")?;

        info!(
            "Agent spawned via recorder (pid={:?}, session_socket={})",
            recorder.pid(),
            recorder.session_socket().display()
        );

        // Store the recorder handle
        *self.recorder.lock().unwrap() = Some(recorder);

        // Preserve established startup settles for agents that do not yet expose
        // a reliable readiness signal. Codex and Claude deliberately use zero
        // here: `send_prompt` waits for their actual rendered composers before it
        // injects anything, so correctness does not depend on a guessed delay.
        let startup_wait = match self.agent_type {
            // Gemini joins Codex and Claude on the rendered-screen gate below;
            // correctness no longer depends on a guessed Ink startup delay.
            AgentType::Gemini | AgentType::Qwen => Duration::ZERO,
            // Copilot joins the rendered-screen gate below; correctness no
            // longer depends on waiting a guessed amount of time for its Ink
            // composer to mount.
            AgentType::Copilot => Duration::ZERO,
            // OpenCode's interactive TUI (RA-OpenCode consent path, recorder only)
            // performs a one-time SQLite DB migration on a fresh HOME and boots its
            // Bubble Tea UI before the composer accepts input; under the recorder it
            // needs a generous settle or the injected prompt is dropped and no turn
            // starts. (The non-recorder `opencode run` path never reaches here.)
            AgentType::OpenCode if self.use_recorder => Duration::from_millis(12000),
            // Amp's native TUI first connects the BARE-framed userActor engine WS,
            // creates the thread actor, and completes the executor bootstrap before
            // its composer accepts input. Rather than a blind fixed settle (which
            // races amp's variable Bun/RivetKit bootstrap and drops the prompt),
            // RA-Amp gates the prompt injection on amp's OWN readiness signals in
            // `send_amp_prompt_readiness_gated` (framelog `engine-init` →
            // `client_append_user_msg`). This startup_wait only covers recorder +
            // PTY spin-up; the real readiness wait happens at inject time.
            AgentType::Amp => Duration::from_millis(2000),
            // Grok's Build TUI (RA-Grok question path, recorder only) loads its full
            // interactive UI — session bootstrap, model/gateway probe, composer —
            // before it accepts typed input. Under the recorder a blind 2s inject
            // races that startup and is silently dropped (composer stays empty, no
            // turn started, session watcher collects 0 events). A ~12s settle (same
            // as the other rich TUIs) lets grok's composer be ready so the typed
            // prompt lands and the scripted `ask_user_question` turn runs. Verified
            // first-hand: at a 12s settle grok processes the typed prompt and renders
            // its on-screen picker.
            AgentType::Grok if self.use_recorder => Duration::from_millis(12000),
            // RA-Cursor: cursor-agent is launched through the `ah agent start` two-hop
            // (workspace prep + isolated-home projection + raw-tls-mitm-launch spin-up,
            // then cursor's Node/Ink TUI loads config/skills and connects the
            // connect-redirected RunSSE before its composer accepts input). This is a
            // heavier startup than a bare agent; give it a generous settle before the
            // screen-gated typed prompt (the real readiness wait is the screen gate in
            // `send_cursor_prompt_screen_gated`).
            AgentType::Cursor => Duration::from_millis(8000),
            // Codex and Claude use live screen gates;
            // no guessed startup sleep participates in correctness.
            AgentType::Codex | AgentType::ClaudeCode => Duration::ZERO,
            // Goose joins the rendered-screen gate below on every path EXCEPT
            // RA-Goose, where the prompt is a `goose run --interactive --text`
            // LAUNCH argument and nothing is injected into a composer at all.
            AgentType::Goose if !self.native_tui_auto_answer => Duration::ZERO,
            _ => Duration::from_millis(2000),
        };
        tokio::time::sleep(startup_wait).await;

        Ok(())
    }

    /// Project bytes already captured by the dedicated PTY reader thread into
    /// lines without ever reading the PTY on this async task.
    fn drain_pty_output(&self) {
        let text = {
            let mut bytes = self.captured_output_bytes.lock().unwrap();
            // OpenCode and Grok use native single-turn subprocesses with piped
            // stdout/stderr instead of a PTY reader. Their output is already in
            // `captured_output`; an empty PTY projection must not erase it.
            if bytes.is_empty() {
                return;
            }
            String::from_utf8_lossy(bytes.make_contiguous()).into_owned()
        };
        let lines = text.lines().map(str::to_string).collect::<Vec<_>>();
        for line in &lines {
            trace!("Captured PTY line: {}", line);
        }
        *self.captured_output.lock().unwrap() = lines;
    }

    /// Build the command for launching the agent in native TUI mode.
    fn build_agent_command(&self) -> Result<CommandBuilder> {
        let mut cmd = CommandBuilder::new(self.agent_type.binary_name());
        let proxy_port = self.effective_proxy_port();

        // Configure based on agent type
        // Note: We do NOT use acp_args() here because we want native TUI mode
        match self.agent_type {
            AgentType::OpenCode => {
                // OpenCode: Use the "run" command for non-interactive execution.
                // The TUI mode has complex PTY input handling that's unreliable for testing.
                // The "run" command provides reliable prompt execution and still creates
                // session files that we can watch.
                //
                // We generate the config here and store the path for later use by
                // send_opencode_run_command().
                let api_style = self.agent_type.preferred_api_style();
                // RA-OpenCode consent round-trip: when driven under the recorder's
                // native-TUI auto-answer pipe, gate tool execution so opencode
                // renders its "△ Permission required" approval dialog (its genuine
                // native consent surface) for the pipe to recognize + answer. In the
                // plain `opencode run` path (no recorder) tools stay ungated so the
                // non-interactive session completes without a dialog.
                let gate_permissions = self.use_recorder && self.native_tui_auto_answer;
                let config_path = config_gen::generate_opencode_config_with_options(
                    &self.working_dir,
                    &config_gen::ConfigOptions::new()
                        .with_proxy_port(proxy_port)
                        .with_session_id(uuid::Uuid::new_v4().to_string())
                        .with_api_style(api_style)
                        .with_gate_permissions(gate_permissions),
                )
                .context("Failed to generate OpenCode config")?;

                // Store the config path for send_opencode_run_command()
                *self.opencode_config_path.lock().unwrap() = Some(config_path);
                // Note: We don't spawn here - the command will be spawned in send_opencode_run_command()
            }
            AgentType::Codex => {
                // ACP executable resolution is intentionally separate:
                // `AgentType::Codex::binary_name()` remains `codex-acp`, while
                // every native terminal path is materialized from this real
                // `codex` launch representation.
                cmd = self.native_codex_launch()?.command_builder();
            }
            AgentType::ClaudeCode => {
                // ACP executable resolution remains separate: native coverage
                // always runs the packaged `claude` TUI through the launch
                // shared with the recorder transport.
                cmd = self.native_claude_launch()?.command_builder();
            }
            AgentType::Goose => {
                // Goose native mode. HOME alone is insufficient: etcetera
                // honors ambient XDG/APPDATA values, and Goose 1.28 gives
                // GOOSE_PATH_ROOT even higher precedence. Mirror the production
                // Goose launcher so the live harness can never touch developer
                // session state.
                let host = format!("http://localhost:{proxy_port}");
                seed_goose_first_run_config(&self.working_dir)?;
                cmd.env("GOOSE_PROVIDER", GOOSE_NATIVE_SMOKE_PROVIDER);
                cmd.env("GOOSE_MODEL", GOOSE_NATIVE_SMOKE_MODEL);
                cmd.env("OPENAI_HOST", &host);
                cmd.env("OPENAI_API_KEY", "test-session");
                cmd.env("GOOSE_TELEMETRY_OFF", "1");
                for (key, value) in goose_isolated_home_env(&self.working_dir) {
                    cmd.env(key, value);
                }
                cmd.env(
                    GOOSE_PATH_ROOT_ENV_VAR,
                    goose_isolated_path_root(&self.working_dir),
                );
            }
            AgentType::Grok => {
                // Grok native TUI mode with isolated state and local proxy auth.
                let proxy_base_url = format!("http://localhost:{proxy_port}/v1");
                let grok_home = self.prepare_grok_home()?;
                cmd.env("GROK_CLI_CHAT_PROXY_BASE_URL", &proxy_base_url);
                cmd.env("GROK_MODELS_BASE_URL", &proxy_base_url);
                cmd.env("GROK_HOME", &grok_home);
                cmd.env("HOME", &self.working_dir);
                cmd.env("USERPROFILE", &self.working_dir);
                cmd.env("AH_AGENT_WORKING_DIR", &self.working_dir);
                for (key, value) in grok_local_proxy_auth_env() {
                    cmd.env(key, value);
                }
                cmd.arg("--cwd");
                cmd.arg(&self.working_dir);
                cmd.arg("--no-alt-screen");
                cmd.arg("--always-approve");
                cmd.arg("--no-subagents");
            }
            AgentType::Gemini => {
                // Gemini's direct and recorder transports deliberately share one
                // canonical isolated launch representation.
                cmd = self.native_gemini_launch()?.command_builder();
            }
            AgentType::Qwen => {
                // Direct and recorder Qwen transports materialize the same exact
                // executable, argv, provider, state, and credential contract.
                cmd = self.native_qwen_launch()?.command_builder();
            }
            AgentType::Copilot => {
                // Copilot native TUI over BYOK (no GitHub auth): point at the mock
                // proxy via COPILOT_PROVIDER_BASE_URL (which MUST end in `/v1` — the
                // proxy serves `/v1/chat/completions`), send a dummy Bearer key, pin
                // the model, select the completions wire, and force offline so no
                // GitHub traffic is attempted. Config/onboarding (folder-trust) is
                // isolated + skipped under the per-test HOME's ~/.copilot. Copilot is
                // launched WITHOUT --allow-all-tools so its on-screen tool-approval
                // prompt renders for the recorder pipe to recognize + answer; only
                // --allow-all-paths is set to skip the file-path gate.
                let base_url = format!("http://localhost:{proxy_port}/v1");
                if let Err(e) = write_copilot_onboarding_skip(&self.working_dir) {
                    warn!("Failed to pre-write copilot onboarding-skip config: {}", e);
                }
                cmd = CommandBuilder::new("copilot");
                cmd.arg("--allow-all-paths");
                cmd.arg("--no-color");
                for (key, value) in copilot_isolated_environment(&self.working_dir)? {
                    cmd.env(key, value);
                }
                cmd.env("COPILOT_PROVIDER_BASE_URL", &base_url);
                cmd.env("COPILOT_PROVIDER_API_KEY", "test");
                cmd.env("COPILOT_MODEL", COPILOT_NATIVE_SMOKE_MODEL);
                cmd.env("COPILOT_PROVIDER_WIRE_API", "completions");
                cmd.env("COPILOT_OFFLINE", "true");
            }
            AgentType::Amp => {
                // Amp native TUI: point at the mock proxy's amp RivetKit backend
                // via AMP_URL, write the amp settings (gate Bash to `ask` + skip the
                // welcome splash) into the per-test HOME, and isolate amp's data
                // dirs under it. The proxy leases a `Bash: touch <marker>` tool over
                // the thread-actor protocol, so real amp renders its native
                // "Approval Required" dialog for the recorder pipe to answer.
                let amp_url = format!("http://localhost:{proxy_port}");
                let settings_path = write_amp_settings(&self.working_dir, &amp_url)
                    .context("write amp settings")?;
                cmd = CommandBuilder::new("amp");
                cmd.arg("--no-ide");
                cmd.arg("--no-notifications");
                cmd.arg("--settings-file");
                cmd.arg(settings_path.to_string_lossy().as_ref());
                cmd.env("HOME", &self.working_dir);
                cmd.env("USERPROFILE", &self.working_dir);
                cmd.env("AMP_URL", &amp_url);
                cmd.env("AMP_API_KEY", "test-session");
                cmd.env(
                    "AMP_HOME",
                    self.working_dir.join(".amp").to_string_lossy().as_ref(),
                );
            }
            AgentType::Cursor => {
                // Cursor native TUI is launched ONLY through the recorder path
                // (`build_agent_command_string`), which wraps it in the production
                // `ah agent start --agent cursor` two-hop so the transparent
                // request-capture MITM connect-redirect engages (cursor reaches the
                // cursor_proto mock via connect-redirect, NOT a base-URL override).
                // The bare structured builder is not used for cursor.
                anyhow::bail!(
                    "Cursor native TUI must be launched via the recorder two-hop \
                     (build_agent_command_string), not the bare structured builder"
                );
            }
            AgentType::AntiGravity => {
                // `agy` exposes no base-URL or API-key override: the binary
                // contains no AGY_API_BASE_URL / AGY_API_KEY (its only AGY_*
                // name is AGY_BUSINESS_PAYGO_TIER), and no --api-base-url flag.
                // Like Cursor above, it can therefore only reach the mock
                // provider through the recorder two-hop's transparent
                // request-capture connect-redirect, not through the bare
                // structured builder.
                anyhow::bail!(
                    "AntiGravity native TUI must be launched via the recorder two-hop \
                     (build_agent_command_string), not the bare structured builder: \
                     agy has no endpoint-override environment or flag"
                );
            }
            AgentType::Zcode => {
                // ZCode's TUI in an isolated data root whose provider_config.json
                // routes it to the scenario proxy (Anthropic Messages). The TUI
                // takes no initial prompt; the harness types it.
                let home = self.prepare_zcode_home(proxy_port)?;
                for (key, value) in zcode_isolated_environment(&home) {
                    cmd.env(key, value);
                }
                cmd.arg("--cwd");
                cmd.arg(&self.working_dir);
                cmd.arg("--mode");
                cmd.arg("yolo");
            }
            AgentType::MinimaxCode => {
                // MiniMax Code native TUI in the per-test HOME: the data dir's
                // config.yaml (written by the production adapter's
                // `config_yaml`) routes an anthropic-messages custom provider
                // to the mock proxy and bypasses approvals, as Grok's
                // `--always-approve` does.
                let data_dir = self.prepare_minimax_code_home()?;
                cmd.env("HOME", &self.working_dir);
                cmd.env("USERPROFILE", &self.working_dir);
                cmd.env("MINIMAX_DATA_DIR", &data_dir);
                cmd.env("AH_AGENT_WORKING_DIR", &self.working_dir);
            }
            AgentType::MockAgent => {
                // MockAgent doesn't have a native TUI mode
                anyhow::bail!("MockAgent does not support native TUI mode");
            }
        }

        // Pin the workspace here rather than at the PTY spawn, so the builder
        // this function returns is complete and the invariant is assertable
        // without opening a PTY or starting a real agent.
        apply_isolated_pty_working_dir(&mut cmd, &self.working_dir);

        Ok(cmd)
    }

    /// Build a shell command string for launching the agent in native TUI mode.
    ///
    /// This is used when spawning via `ah agent record`, which takes a shell command
    /// string rather than a structured command. The command string includes all
    /// necessary environment variables and arguments.
    ///
    /// # Returns
    ///
    /// A shell command string that can be passed to `sh -c` to launch the agent.
    ///
    /// # Agent-Specific Behavior
    ///
    /// - **OpenCode**: Uses `opencode-local` with config environment variable
    /// - **ClaudeCode**: Uses `claude` with Anthropic API environment variables
    /// - **Codex**: Uses the real `codex` TUI with an isolated Responses provider
    /// - **Goose**: Uses `goose-local` with OpenAI-style environment variables
    /// - **MockAgent**: Returns an error (native TUI mode not supported)
    ///
    /// When a pinned launch is set ([`Self::agent_launch_override`]) the branch
    /// must spell the agent through [`Self::agent_launch_words`] rather than as
    /// a bare name; [`Self::threads_pinned_launch`] records which ones do, and
    /// the guard below refuses a pin for the rest instead of dropping it.
    fn build_agent_command_string(&self) -> Result<String> {
        let proxy_port = self.effective_proxy_port();
        // Backstop for the whole pinning mechanism: never let a pin be accepted
        // and then silently ignored. A branch that still bakes in a bare agent
        // name would run whatever the ambient PATH resolves while the test
        // reported a pinned version — strictly worse than failing here.
        if self.agent_launch_override.is_some() && !Self::threads_pinned_launch(self.agent_type) {
            anyhow::bail!(
                "native-TUI harness cannot pin {:?}: its recorder command string still names the \
                 agent by bare name, so the pinned launch ({}) would be dropped and the ambient \
                 PATH build would run instead. Thread the agent through \
                 `agent_launch_words()` in `build_agent_command_string` and add it to \
                 `threads_pinned_launch` to support it.",
                self.agent_type,
                self.agent_launch_override
                    .as_ref()
                    .map(ResolvedAgentLaunch::describe)
                    .unwrap_or_default(),
            );
        }
        match self.agent_type {
            AgentType::OpenCode => {
                // OpenCode needs its config file, which was generated in build_agent_command
                let config_path = self
                    .opencode_config_path
                    .lock()
                    .unwrap()
                    .clone()
                    .context("OpenCode config path not set - call build_agent_command first")?;

                let env_prefix = config_gen::opencode_test_env(&config_path)
                    .into_iter()
                    .chain(std::iter::once((
                        "HOME".to_string(),
                        self.working_dir.to_string_lossy().to_string(),
                    )))
                    .chain(self.opencode_xdg_env())
                    .map(|(key, value)| format!("{key}={}", shell_escape::escape(value.into())))
                    .collect::<Vec<_>>()
                    .join(" ");

                Ok(format!(
                    "{} {}",
                    env_prefix,
                    self.agent_launch_words(self.agent_type.binary_name())
                ))
            }
            AgentType::ClaudeCode => Ok(self.native_claude_launch()?.shell_command()),
            AgentType::Codex => Ok(self.native_codex_launch()?.shell_command()),
            AgentType::Gemini => Ok(self.native_gemini_launch()?.shell_command()),
            AgentType::Goose => {
                // Goose needs OpenAI-style environment.
                //
                // RA-Goose native-TUI consent round-trip: when driven under the
                // recorder's native-TUI auto-answer pipe, force `GOOSE_MODE=approve`
                // so goose GATES tool execution and renders its interactive
                // tool-confirmation prompt — "Goose would like to call the above
                // tool, do you allow?" with a cliclack select of
                // Allow / Deny / Cancel / Always Allow (goose-cli's genuine native
                // consent surface; strings captured first-hand from the goose 1.28.0
                // binary). That is the surface the recorder pipe recognizes
                // (`recognize_goose_tool_confirmation`) + answers. In the plain
                // native path (no recorder) goose keeps its default mode so the
                // session completes without a dialog.
                let host = format!("http://localhost:{proxy_port}");
                seed_goose_first_run_config(&self.working_dir)?;
                let isolated_environment = goose_isolated_shell_prefix(&self.working_dir);
                if self.use_recorder && self.native_tui_auto_answer {
                    // RA-Goose consent round-trip. First-hand from goose 1.28.0
                    // (goose-cli/src/session/mod.rs): the on-screen cliclack
                    // tool-confirmation ("Goose would like to call the above tool, do
                    // you allow?") is rendered ONLY on the INTERACTIVE code path
                    // (`if interactive { prompt_tool_confirmation(...) }`). In the
                    // non-interactive `goose run` path with GOOSE_MODE=approve goose
                    // ERRORS ("Tool approval required in non-interactive mode … invalid
                    // configuration") and never draws a dialog. And `goose session`
                    // exposes no initial-prompt flag (its input is a rustyline
                    // `readline("> ")`), so a blind PTY inject races the composer.
                    //
                    // The reliable surface is `goose run --interactive --text
                    // "<prompt>"` (cli.rs `handle_run_command`: when `interactive` is
                    // set it calls `session.interactive(Some(prompt))`, which
                    // `run_interactive` runs as a REAL first turn — the mock LLM's
                    // scripted `runCmd` tool call fires — and THEN stays in the
                    // interactive readline loop). Under GOOSE_MODE=approve goose GATES
                    // that shell tool and draws its cliclack confirmation, which the
                    // recorder's `--native-tui-auto-answer` pipe recognizes
                    // (`recognize_goose_tool_confirmation`) and answers "Allow" (a bare
                    // Enter on the default-focused item). goose then runs the shell
                    // tool → notes.md gains the marker.
                    //
                    // The prompt was captured at the top of `send_prompt` (before the
                    // agent spawned) so it can be baked into the launch command line;
                    // fall back to a benign prompt if somehow unset. HOME is pinned to
                    // the per-test working dir so goose's session/config state stays
                    // isolated across runs. AH_CMDTRACE_LOG=0 keeps the recorder's
                    // command-trace shim from flooding goose's PTY paint (same lesson
                    // as the amp/cursor arms).
                    let prompt = self
                        .initial_prompt
                        .lock()
                        .unwrap()
                        .clone()
                        .unwrap_or_else(|| "Proceed with the task.".to_string());
                    // GOOSE_TELEMETRY_OFF=1 is LOAD-BEARING. Verified first-hand under
                    // a PTY: on a FRESH HOME (every test uses a fresh working dir),
                    // `goose run --interactive` FIRST renders an opt-in telemetry
                    // consent dialog ("Share anonymous usage data to help improve
                    // goose?" — cli.rs `configure_telemetry_consent_dialog`, gated on
                    // `interactive && get_telemetry_choice().is_none()`) that BLOCKS
                    // before the session starts, so the scripted turn never runs and
                    // no tool-confirmation is ever drawn. `GOOSE_TELEMETRY_OFF=1` makes
                    // `get_telemetry_choice()` return `Some(false)` (goose posthog.rs),
                    // so the consent dialog is skipped and goose goes straight to the
                    // session — where the mock's scripted `runCmd` fires and the
                    // "Goose would like to call the above tool, do you allow?" cliclack
                    // select renders for the recorder pipe to answer "Allow".
                    Ok(format!(
                        "{isolated_environment} GOOSE_MODE=approve GOOSE_TELEMETRY_OFF=1 AH_CMDTRACE_LOG=0 \
                         GOOSE_PROVIDER={GOOSE_NATIVE_SMOKE_PROVIDER} \
                         GOOSE_MODEL={GOOSE_NATIVE_SMOKE_MODEL} OPENAI_HOST={host} \
                         OPENAI_API_KEY=test-session {bin} run --interactive --text {prompt}",
                        host = shell_escape::escape(host.into()),
                        bin = self.agent_launch_words(self.agent_type.binary_name()),
                        prompt = shell_escape::escape(prompt.into()),
                    ))
                } else {
                    Ok(format!(
                        "{isolated_environment} GOOSE_TELEMETRY_OFF=1 \
                         GOOSE_PROVIDER={GOOSE_NATIVE_SMOKE_PROVIDER} \
                         GOOSE_MODEL={GOOSE_NATIVE_SMOKE_MODEL} OPENAI_HOST={} \
                         OPENAI_API_KEY=test-session {}",
                        shell_escape::escape(host.into()),
                        self.agent_launch_words(self.agent_type.binary_name())
                    ))
                }
            }
            AgentType::Grok => {
                let proxy_base_url = format!("http://localhost:{proxy_port}/v1");
                let grok_home = self.prepare_grok_home()?;
                let home_str = self.working_dir.to_string_lossy().to_string();
                let mut env_parts = vec![
                    (
                        "GROK_CLI_CHAT_PROXY_BASE_URL".to_string(),
                        proxy_base_url.clone(),
                    ),
                    ("GROK_MODELS_BASE_URL".to_string(), proxy_base_url),
                    (
                        "GROK_HOME".to_string(),
                        grok_home.to_string_lossy().into_owned(),
                    ),
                    ("HOME".to_string(), home_str.clone()),
                    ("USERPROFILE".to_string(), home_str.clone()),
                    ("AH_AGENT_WORKING_DIR".to_string(), home_str.clone()),
                ];
                env_parts.extend(
                    grok_local_proxy_auth_env()
                        .into_iter()
                        .map(|(key, value)| (key.to_string(), value.to_string())),
                );
                let env_prefix = env_parts
                    .into_iter()
                    .map(|(key, value)| format!("{key}={}", shell_escape::escape(value.into())))
                    .collect::<Vec<_>>()
                    .join(" ");
                Ok(format!(
                    "{} {} --cwd {} --no-alt-screen --always-approve --no-subagents",
                    env_prefix,
                    self.agent_type.binary_name(),
                    shell_escape::escape(home_str.into()),
                ))
            }
            AgentType::Qwen => Ok(self.native_qwen_launch()?.shell_command()),
            AgentType::Copilot => {
                // Copilot native TUI over BYOK (no GitHub auth) under the recorder.
                // The base URL MUST end in `/v1` (the proxy serves
                // `/v1/chat/completions`). Config/onboarding (folder-trust) is
                // isolated + skipped under the per-test HOME's ~/.copilot. Launched
                // WITHOUT --allow-all-tools so copilot's on-screen tool-approval
                // prompt renders for the recorder pipe to recognize + answer; only
                // --allow-all-paths skips the file-path gate. --no-color keeps the
                // vt100 stream clean for the recognizer.
                let base_url = format!("http://localhost:{proxy_port}/v1");
                if let Err(e) = write_copilot_onboarding_skip(&self.working_dir) {
                    warn!("Failed to pre-write copilot onboarding-skip config: {}", e);
                }
                let isolated_environment = copilot_isolated_environment(&self.working_dir)?
                    .into_iter()
                    .map(|(key, value)| format!("{key}={}", shell_escape::escape(value.into())))
                    .collect::<Vec<_>>()
                    .join(" ");
                Ok(format!(
                    "{isolated_environment} COPILOT_PROVIDER_BASE_URL={} \
                     COPILOT_PROVIDER_API_KEY=test COPILOT_MODEL={COPILOT_NATIVE_SMOKE_MODEL} \
                     COPILOT_PROVIDER_WIRE_API=completions COPILOT_OFFLINE=true \
                     {} --allow-all-paths --no-color",
                    shell_escape::escape(base_url.into()),
                    self.agent_launch_words("copilot"),
                ))
            }
            AgentType::Amp => {
                // Amp native TUI under the recorder (RA-Amp). Point amp at the mock
                // proxy's amp RivetKit backend via AMP_URL, write the amp settings
                // (gate Bash → `ask` + skip the welcome splash) into the per-test
                // HOME, isolate amp's data under it, and launch the interactive amp
                // TUI. The proxy leases a `Bash: touch <marker>` tool over the
                // thread-actor protocol so real amp renders its native "Approval
                // Required" dialog for the recorder pipe to recognize + answer.
                let amp_url = format!("http://localhost:{proxy_port}");
                let settings_path = write_amp_settings(&self.working_dir, &amp_url)
                    .context("write amp settings")?;
                let home_str = self.working_dir.to_string_lossy().to_string();
                let amp_home = self.working_dir.join(".amp").to_string_lossy().to_string();
                let settings_str = settings_path.to_string_lossy().to_string();
                // Set the shim-disable + log-silence vars INLINE in the command
                // (the recorder builds the PTY child's env from the `--` command's
                // own assignments, so recorder-process `cmd.env` overrides do NOT
                // reach amp — the inline form is the reliable path). RA-Amp does not
                // need command-trace rewriting; disabling the LD_PRELOAD shim keeps
                // amp's PTY clean and its Bun/RivetKit bootstrap fast enough to reach
                // its native dialog within the drive window.
                // Emit amp's internal debug log to the per-test working dir so the
                // RA-Amp round-trip's bootstrap/composer timing can be inspected
                // first-hand (engine WS connect, executor bootstrap) when diagnosing
                // a drive failure. `--no-monitoring` (RecorderOptions) already
                // suppresses the LD_PRELOAD command-trace shim, so these are purely
                // diagnostic.
                let amp_log =
                    self.working_dir.join("amp-internal.log").to_string_lossy().to_string();
                // AMP_SKIP_UPDATE_CHECK=1 matches the standalone POC's env (its
                // `/bin/amp` Nix wrapper sets it): the test amp binary lives at a
                // "non-standard binary path" (a Nix store libexec), so amp's first-run
                // update checker would otherwise render an interactive update WARNING.
                // Setting it removes that variable from the drive so the ONLY residual
                // is amp's Ink render loop (see `send_amp_prompt_readiness_gated` and
                // the RA-Amp (None,_) skip in matrix_native_tui.rs for the true,
                // first-hand-characterized residual: amp's Ink TUI stalls on its
                // startup splash under the recorder's headless PTY — the SAME binary +
                // backend reach the composer + Approval dialog + marker under a bare
                // `pty.fork()`).
                // NO_ANIMATION=1 is a REAL amp env var (verified in the binary:
                // detectAnimationSupport() returns "disabled" when it is set). Under
                // the recorder's headless portable_pty PTS, amp's frame-delta welcome
                // ANIMATION never converges (Bug #1, verified first-hand) so its Ink
                // TUI stalls on the "Orb" splash and never mounts the composer. With
                // the animation DISABLED, amp paints a static welcome and mounts the
                // interactive composer ("? for shortcuts" appears) under the SAME
                // recorder PTY — the prerequisite for the prompt to be accepted +
                // submitted (client_append_user_msg) and the Approval dialog to render.
                Ok(format!(
                    "AH_CMDTRACE_DISABLE_SHIM=1 STACKABLE_HOOKS_LOG=0 AH_CMDTRACE_LOG=0 \
                     AMP_SKIP_UPDATE_CHECK=1 NO_ANIMATION=1 \
                     AMP_LOG_LEVEL=debug AMP_LOG_FILE={} \
                     HOME={} USERPROFILE={} AMP_HOME={} AMP_URL={} \
                     AMP_API_KEY=test-session \
                     amp --no-ide --no-notifications --settings-file {}",
                    shell_escape::escape(amp_log.into()),
                    shell_escape::escape(home_str.clone().into()),
                    shell_escape::escape(home_str.into()),
                    shell_escape::escape(amp_home.into()),
                    shell_escape::escape(amp_url.into()),
                    shell_escape::escape(settings_str.into()),
                ))
            }
            AgentType::Cursor => {
                // RA-Cursor native-TUI launch. Cursor renders its on-screen Ink
                // "Run this command?" approval dialog ONLY when (a) it reaches the
                // cursor_proto mock via the CONNECT-REDIRECT MITM (raw-tls-mitm-launch
                // + Node connect shim + per-session CA + file-creds + CURSOR_AUTH_TOKEN)
                // and (b) the prompt is TYPED into its interactive composer (a CLI-arg
                // prompt auto-runs and skips the dialog).
                //
                // Both halves are now wired here:
                //   * The MITM connect-redirect is assembled by the production
                //     `ah agent start --agent cursor` launcher (which engages
                //     `raw-tls-mitm-launch` when `AH_REQUEST_CAPTURE=1` is on its
                //     process env) — the recorder wraps this two-hop, keeping the
                //     production request-capture path.
                //   * `AH_CURSOR_TYPED_PROMPT=1` (read by
                //     `crates/ah-agents/src/cursor.rs::prepare_launch`) tells cursor's
                //     INTERACTIVE launch NOT to append the prompt as a positional CLI
                //     arg, so the composer stays interactive; the harness then TYPES
                //     the prompt via the recorder (screen-gated, like the amp arm).
                //
                // We launch cursor INTERACTIVELY (no `--non-interactive`, NO `--prompt`
                // → cursor's composer stays live) with `--model gpt-4o`, in-place
                // working copy (so cursor's self-exec'd marker lands in the harness
                // working dir the test asserts on), and pre-seed file-creds +
                // cli-config (gate ON) + workspace-trust marker into the isolated home
                // `ah agent start` runs cursor under (`$AH_HOME/agents/cursor-cli`).
                use ah_domain_types::agent::AgentSoftware;

                let ah_bin = crate::workspace_binaries::resolve_or_build_binary("ah")
                    .context("resolve workspace ah binary for cursor native-TUI launch")?;
                let proxy_bin = crate::workspace_binaries::resolve_or_build_binary("llm-api-proxy")
                    .context("resolve workspace llm-api-proxy binary for cursor native-TUI")?;

                // Per-test AH_HOME so `ah agent start`'s isolated cursor home is
                // predictable + seedable. The cursor CONFIG home is
                // `$AH_HOME/agents/cursor-cli` (see AhAgentStart::build_home_dir).
                let ah_home = self.working_dir.join(".ah-home");
                let agent_home = ah_home.join("agents").join("cursor-cli");
                fs::create_dir_all(&agent_home).context("create cursor isolated home")?;

                let api_key = format!("test-session-{}", uuid::Uuid::new_v4().as_simple());
                let preload_path =
                    write_cursor_native_tui_config(&agent_home, &self.working_dir, &api_key)
                        .context("seed cursor native-TUI file-creds/trust config")?;

                // Request-capture out-dir for the raw-tls-mitm-launch CA material.
                let capture_out_dir = self.working_dir.join("cursor-request-capture");
                fs::create_dir_all(&capture_out_dir).ok();

                // Connect-redirect routes: cursor's REAL provider host (api2.cursor.sh)
                // → the loopback MITM upstream + the scripted scenario backend (BOTH
                // the same loopback test-server that mounts the cursor_proto routes),
                // so nothing escapes to the real provider. Derived from the single
                // source of truth (AgentSoftware::provider_model), mirroring the ACP
                // matrix's `capture_routes`.
                let backend = format!("http://127.0.0.1:{proxy_port}");
                let routes = AgentSoftware::CursorCli
                    .provider_model()
                    .connect_redirect_hosts()
                    .iter()
                    .map(|h| {
                        if h.host.starts_with("auth.") {
                            format!("{}={backend}", h.host)
                        } else {
                            format!("{}={backend},backend={backend}", h.host)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(";");

                // The Node connect-redirect shim (cursor redirects connect(2) in JS).
                let node_shim = crate::workspace_binaries::workspace_root()
                    .join("scripts")
                    .join("ah_node_connect_redirect.cjs");

                let esc = |s: String| shell_escape::escape(s.into()).into_owned();
                // Inline env assignments on the `ah agent start` PROCESS: these are
                // read by `ah_cli::agent_launchers::wrap_command_with_transparent_request_capture`
                // (engages raw-tls-mitm-launch) and by `cursor.rs::prepare_launch`
                // (CURSOR_AUTH_TOKEN → --auth-token, FILE_CREDENTIALS/HTTP1 → file
                // creds + mock cli-config, TYPED_PROMPT → keep composer interactive).
                let env_pairs: Vec<(String, String)> = vec![
                    ("AH_HOME".into(), ah_home.to_string_lossy().into_owned()),
                    ("AH_REQUEST_CAPTURE".into(), "1".into()),
                    ("AH_REQUEST_CAPTURE_BACKEND".into(), backend.clone()),
                    ("AH_REQUEST_CAPTURE_ROUTES".into(), routes),
                    (
                        "AH_REQUEST_CAPTURE_OUT_DIR".into(),
                        capture_out_dir.to_string_lossy().into_owned(),
                    ),
                    (
                        "AH_LLM_API_PROXY_BIN".into(),
                        proxy_bin.to_string_lossy().into_owned(),
                    ),
                    (
                        "AH_NODE_CONNECT_SHIM_PATH".into(),
                        node_shim.to_string_lossy().into_owned(),
                    ),
                    // cursor auth + file-credential path selection (mirrors the ACP
                    // cell's request_capture_process_env cursor arm).
                    ("CURSOR_AUTH_TOKEN".into(), api_key.clone()),
                    ("CURSOR_API_KEY".into(), api_key),
                    ("AH_CURSOR_FORCE_FILE_CREDENTIALS".into(), "1".into()),
                    ("AH_CURSOR_FORCE_HTTP1_AGENT".into(), "1".into()),
                    // Keep cursor's composer interactive for a TYPED prompt (do NOT
                    // append the prompt as a positional CLI arg → no auto-run).
                    ("AH_CURSOR_TYPED_PROMPT".into(), "1".into()),
                    // Silence the LD_PRELOADed command-trace/MITM shim's stderr
                    // logging on the cursor process: cursor uniquely needs the
                    // connect-redirect MITM (raw-tls-mitm-launch) to reach the mock,
                    // and the shim's INFO logs otherwise flood cursor's PTY and
                    // corrupt the Ink "Run this command?" dialog capture under the
                    // recorder. AH_CMDTRACE_LOG=0 gates the shim's tracing subscriber.
                    ("AH_CMDTRACE_LOG".into(), "0".into()),
                    ("STACKABLE_HOOKS_LOG".into(), "0".into()),
                    // Force the XDG file-credential path (Linux) via the Node preload.
                    (
                        "NODE_OPTIONS".into(),
                        format!("--require={}", preload_path.display()),
                    ),
                ];
                let env_prefix = env_pairs
                    .into_iter()
                    .map(|(k, v)| format!("{k}={}", esc(v)))
                    .collect::<Vec<_>>()
                    .join(" ");

                // `ah agent start --agent cursor-cli` INTERACTIVE (no
                // --non-interactive, NO --prompt), --model gpt-4o, in-place working
                // copy. The `--agent` clap token for Cursor is `cursor-cli` (NOT the
                // bare `cursor`; verified first-hand from `ah agent start`'s
                // "invalid value 'cursor'" error decoded from the recorder .ahr). The
                // recorder's request-capture target detector accepts both spellings
                // (`agent_start_args_have_request_capture_target`), so the MITM still
                // engages. The prompt is TYPED into cursor's composer by the harness
                // after this launches.
                let cursor_model = ah_domain_types::model_defaults::provider_model("cursor");
                Ok(format!(
                    "{env_prefix} {ah} agent start --agent cursor-cli --model {cursor_model} \
                     --working-copy in-place --home-isolation isolated",
                    ah = esc(ah_bin.to_string_lossy().into_owned()),
                    cursor_model = esc(cursor_model),
                ))
            }
            AgentType::AntiGravity => {
                // Mirrors the Cursor arm: agy has no endpoint override, so the
                // mock provider is reached through `ah agent start`'s
                // transparent request-capture connect-redirect. GEMINI_DIR (the
                // only relocation knob agy honours) points its state at the
                // per-test working dir so runs stay isolated.
                let ah_bin = crate::workspace_binaries::resolve_or_build_binary("ah")
                    .context("resolve workspace ah binary for agy native-TUI launch")?;
                let proxy_bin = crate::workspace_binaries::resolve_or_build_binary("llm-api-proxy")
                    .context("resolve workspace llm-api-proxy binary for agy native-TUI")?;
                let esc = |s: String| shell_escape::escape(s.into()).into_owned();

                use ah_domain_types::agent::AgentSoftware;

                let home_str = self.working_dir.to_string_lossy().to_string();
                let ah_home = self.working_dir.join(".ah-home");
                let agent_home = ah_home.join("agents").join("agy");
                let gemini_dir = agent_home.join(".gemini");
                crate::test_credentials::write_antigravity_oauth_fixture(&agent_home)
                    .context("seed agy structured OAuth fixture")?;
                let capture_out_dir = self.working_dir.join("agy-request-capture");
                fs::create_dir_all(&capture_out_dir)
                    .context("create agy request-capture directory")?;
                let backend = format!("http://127.0.0.1:{proxy_port}");
                let routes = AgentSoftware::AntiGravity
                    .provider_model()
                    .connect_redirect_hosts()
                    .iter()
                    .map(|provider_host| {
                        if provider_host.forward_only {
                            // Never send the synthetic test credential to a real
                            // Google auth or user-info endpoint.
                            format!("{}={backend}", provider_host.host)
                        } else {
                            format!(
                                "{}=https://{},backend={backend}",
                                provider_host.host, provider_host.host
                            )
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(";");
                let node_shim = crate::workspace_binaries::workspace_root()
                    .join("scripts")
                    .join("ah_node_connect_redirect.cjs");
                Ok(format!(
                    "AH_HOME={} AH_REQUEST_CAPTURE=required \
                     AH_REQUEST_CAPTURE_BACKEND={} AH_REQUEST_CAPTURE_ROUTES={} \
                     AH_REQUEST_CAPTURE_ORIGINS=127.0.0.1:443 \
                     AH_REQUEST_CAPTURE_OUT_DIR={} AH_LLM_API_PROXY_BIN={} \
                     AH_NODE_CONNECT_SHIM_PATH={} GEMINI_DIR={} HOME={} USERPROFILE={} \
                     {} agent start --agent agy --model agent-harbor-test \
                     --llm-api {} \
                     --working-copy in-place --home-isolation isolated",
                    esc(ah_home.to_string_lossy().into_owned()),
                    esc(backend.clone()),
                    esc(routes),
                    esc(capture_out_dir.to_string_lossy().into_owned()),
                    esc(proxy_bin.to_string_lossy().into_owned()),
                    esc(node_shim.to_string_lossy().into_owned()),
                    esc(gemini_dir.to_string_lossy().into_owned()),
                    esc(home_str.clone()),
                    esc(home_str),
                    esc(ah_bin.to_string_lossy().into_owned()),
                    esc(backend),
                ))
            }
            AgentType::Zcode => {
                // As the direct launch above: an isolated data root routed to
                // the proxy, `--mode yolo`, the prompt typed by the harness.
                let home = self.prepare_zcode_home(proxy_port)?;
                let env_prefix = zcode_isolated_environment(&home)
                    .into_iter()
                    .map(|(key, value)| {
                        format!("{key}={}", shell_escape::escape(value.to_string_lossy()))
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                Ok(format!(
                    "{env_prefix} {} --cwd {} --mode yolo",
                    self.agent_type.binary_name(),
                    shell_escape::escape(self.working_dir.to_string_lossy()),
                ))
            }
            AgentType::MinimaxCode => {
                let data_dir = self.prepare_minimax_code_home()?;
                let home_str = self.working_dir.to_string_lossy().to_string();
                let env_prefix = [
                    ("HOME", home_str.clone()),
                    ("USERPROFILE", home_str.clone()),
                    ("MINIMAX_DATA_DIR", data_dir.to_string_lossy().into_owned()),
                    ("AH_AGENT_WORKING_DIR", home_str.clone()),
                ]
                .into_iter()
                .map(|(key, value)| format!("{key}={}", shell_escape::escape(value.into())))
                .collect::<Vec<_>>()
                .join(" ");
                Ok(format!("{} {}", env_prefix, self.agent_type.binary_name()))
            }
            AgentType::MockAgent => {
                anyhow::bail!("MockAgent does not support native TUI mode")
            }
        }
    }

    /// Check if the harness is using recorder mode.
    ///
    /// # Returns
    ///
    /// `true` if `ah agent record` wrapper is being used for PTY management.
    pub fn is_using_recorder(&self) -> bool {
        self.use_recorder
    }

    /// Get the path to the .ahr output file (if recording).
    ///
    /// # Returns
    ///
    /// `Some(path)` if recording is enabled and a file path was specified,
    /// `None` otherwise.
    pub fn ahr_output_file(&self) -> Option<&Path> {
        self.ahr_output_file.as_deref()
    }

    /// Encode a canonical workspace exactly like Qwen's
    /// `packages/core/src/utils/paths.ts::sanitizeCwd`.
    fn qwen_project_slug(workspace: &Path) -> Result<String> {
        let workspace =
            workspace.to_str().context("canonical Qwen workspace path is not valid UTF-8")?;
        #[cfg(windows)]
        let workspace = workspace.to_lowercase();
        #[cfg(not(windows))]
        let workspace = workspace.to_string();
        Ok(workspace
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() {
                    character
                } else {
                    '-'
                }
            })
            .collect())
    }

    fn qwen_session_file_path(&self) -> Result<PathBuf> {
        let workspace = dunce::canonicalize(&self.working_dir).with_context(|| {
            format!("canonicalize Qwen workspace {}", self.working_dir.display())
        })?;
        Ok(workspace
            .join(".qwen/projects")
            .join(Self::qwen_project_slug(&workspace)?)
            .join("chats")
            .join(format!("{}.jsonl", self.qwen_session_id)))
    }

    /// Build the one isolated native Qwen launch used by direct PTY and
    /// recorder transports.
    ///
    /// Qwen reads global configuration from `QWEN_HOME`, while
    /// `QWEN_RUNTIME_DIR` is the output base below which it appends `projects`,
    /// `tmp`, and `history`. Both point at the same validated state root here.
    /// Explicit provider flags pin route and model. The credential remains in
    /// the validated settings file, and empty environment overrides plus the
    /// local `.env` boundary prevent ambient state from selecting another
    /// provider.
    /// Prepare ZCode's isolated data root under the workspace: the
    /// `provider_config.json` that routes it to the scenario proxy (one
    /// Anthropic Messages provider, the adapter's own shape) and the runtime
    /// config with the English locale the recognizers read. Returns the root.
    fn prepare_zcode_home(&self, proxy_port: u16) -> Result<PathBuf> {
        use ah_agents::zcode::{PROVIDER_CONFIG, RUNTIME_CONFIG, ZcodeAgent};
        let home = self.working_dir.join(ZCODE_HOME_DIR);
        let provider = ZcodeAgent::provider_config_json(
            &format!("http://localhost:{proxy_port}"),
            "test-session",
            ZCODE_NATIVE_SMOKE_MODEL,
        );
        let runtime = ZcodeAgent::runtime_config_json(None, &[], None)
            .map_err(|e| anyhow::anyhow!("ZCode runtime config: {e}"))?;
        for (relative, value) in [(PROVIDER_CONFIG, provider), (RUNTIME_CONFIG, runtime)] {
            let path = home.join(relative);
            std::fs::create_dir_all(path.parent().context("ZCode config has a parent")?)
                .with_context(|| format!("create {}", path.display()))?;
            std::fs::write(&path, value.to_string())
                .with_context(|| format!("write {}", path.display()))?;
        }
        Ok(home)
    }

    fn native_qwen_launch(&self) -> Result<NativeAgentLaunch> {
        let native_program = self
            .agent_type
            .native_tui_binary()
            .context("Qwen has no native TUI executable")?;
        anyhow::ensure!(
            native_program == "qwen",
            "Qwen native executable contract changed unexpectedly: {native_program}"
        );

        self.working_dir
            .to_str()
            .context("native Qwen workspace path is not valid UTF-8")?;
        let canonical_workspace = dunce::canonicalize(&self.working_dir).with_context(|| {
            format!("canonicalize Qwen workspace {}", self.working_dir.display())
        })?;
        let resolved_launch = self.pinned_qwen_launch()?;
        let program = resolved_launch
            .program
            .to_str()
            .context("Qwen launch program path is not valid UTF-8")?
            .to_string();
        let mut created_state_directories = Vec::new();
        let mut created_state_files = Vec::new();
        let state_setup = (|| -> Result<PathBuf> {
            let qwen_dir = Self::ensure_qwen_state_directory(
                &canonical_workspace.join(".qwen"),
                "isolated Qwen state directory",
                &mut created_state_directories,
            )?;
            anyhow::ensure!(
                qwen_dir.starts_with(&canonical_workspace),
                "isolated Qwen state escaped its workspace: state={} workspace={}",
                qwen_dir.display(),
                canonical_workspace.display()
            );
            let projects = Self::ensure_qwen_state_directory(
                &qwen_dir.join("projects"),
                "isolated Qwen projects directory",
                &mut created_state_directories,
            )?;
            let project = Self::ensure_qwen_state_directory(
                &projects.join(Self::qwen_project_slug(&canonical_workspace)?),
                "isolated Qwen project directory",
                &mut created_state_directories,
            )?;
            Self::ensure_qwen_state_directory(
                &project.join("chats"),
                "isolated Qwen chats directory",
                &mut created_state_directories,
            )?;
            for (relative, description) in [
                ("tmp", "isolated Qwen temp directory"),
                ("history", "isolated Qwen history directory"),
            ] {
                Self::ensure_qwen_state_directory(
                    &qwen_dir.join(relative),
                    description,
                    &mut created_state_directories,
                )?;
            }
            // Validate pre-existing state before writing settings into it.
            Self::validate_real_state_tree(&qwen_dir, "Qwen")?;
            write_qwen_onboarding_skip(&canonical_workspace, &mut created_state_files)
                .with_context(|| {
                    format!("write Qwen onboarding config in {}", qwen_dir.display())
                })?;
            Ok(qwen_dir)
        })();
        let qwen_dir = match state_setup {
            Ok(qwen_dir) => qwen_dir,
            Err(setup_error) => {
                let mut rollback_failures = Vec::new();
                if let Err(error) = Self::rollback_qwen_state_files(&mut created_state_files) {
                    rollback_failures.push(format!("files: {error:#}"));
                }
                if let Err(error) =
                    Self::rollback_qwen_state_directories(&mut created_state_directories)
                {
                    rollback_failures.push(format!("directories: {error:#}"));
                }
                if !rollback_failures.is_empty() {
                    anyhow::bail!(
                        "Qwen state setup failed: {setup_error:#}; rollback failed: {}",
                        rollback_failures.join("; ")
                    );
                }
                return Err(setup_error).context("roll back partial Qwen state setup");
            }
        };

        let qwen_home = qwen_dir
            .to_str()
            .context("canonical Qwen state path is not valid UTF-8")?
            .to_string();
        let base_url = format!("http://127.0.0.1:{}/v1", self.effective_proxy_port());
        let mut environment = vec![
            ("HOME".to_string(), qwen_home.clone()),
            ("USERPROFILE".to_string(), qwen_home.clone()),
            ("QWEN_HOME".to_string(), qwen_home.clone()),
            ("QWEN_RUNTIME_DIR".to_string(), qwen_home),
            ("TERM".to_string(), "xterm-256color".to_string()),
            // An empty value is false in Qwen's `process.env["NO_COLOR"]`
            // branch and overrides the test runner's inherited `NO_COLOR=1`.
            // Qwen otherwise crashes its startup gradient before Ink
            // can mount the composer.
            ("NO_COLOR".to_string(), String::new()),
            ("OPENAI_BASE_URL".to_string(), base_url.clone()),
            (
                "OPENAI_MODEL".to_string(),
                QWEN_NATIVE_SMOKE_MODEL.to_string(),
            ),
            ("QWEN_DEFAULT_AUTH_TYPE".to_string(), "openai".to_string()),
            ("QWEN_CODE_NO_RELAUNCH".to_string(), "true".to_string()),
            // Qwen 0.19.9 otherwise starts a cosmetic provider side query
            // after the semantic answer. Keep the isolated smoke turn to one
            // bounded request and prevent background work during cleanup.
            ("QWEN_DISABLE_AUTO_TITLE".to_string(), "1".to_string()),
            (
                "QWEN_CODE_SUPPRESS_YOLO_WARNING".to_string(),
                "1".to_string(),
            ),
            ("GEMINI_CLI_TRUST_WORKSPACE".to_string(), "true".to_string()),
            ("AH_CMDTRACE_LOG".to_string(), "0".to_string()),
            ("STACKABLE_HOOKS_LOG".to_string(), "0".to_string()),
        ];
        for key in [
            "OPENAI_API_KEY",
            "QWEN_OAUTH",
            "DASHSCOPE_API_KEY",
            "QWEN_API_KEY",
            "QWEN_BASE_URL",
            "OPENAI_API_BASE",
            "OPENAI_ORG_ID",
            "OPENAI_PROJECT_ID",
            "OPENAI_WEBHOOK_SECRET",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_MODEL",
            "GEMINI_API_KEY",
            "GEMINI_MODEL",
            "GOOGLE_API_KEY",
            "GOOGLE_MODEL",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "google_application_credentials",
            "GOOGLE_CLOUD_ACCESS_TOKEN",
            "GOOGLE_CLOUD_PROJECT",
            "GOOGLE_CLOUD_PROJECT_ID",
            "GOOGLE_CLOUD_QUOTA_PROJECT",
            "GOOGLE_CLOUD_LOCATION",
            "GOOGLE_GENAI_USE_VERTEXAI",
            "GOOGLE_GENAI_USE_GCA",
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "TAVILY_API_KEY",
            "GOOGLE_SEARCH_ENGINE_ID",
            "QWEN_CODE_TRUSTED_FOLDERS_PATH",
            "QWEN_SANDBOX",
            "QWEN_SANDBOX_IMAGE",
            "QWEN_SANDBOX_PROXY_COMMAND",
            "SANDBOX",
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            environment.push((key.to_string(), String::new()));
        }
        environment.extend([
            ("NO_PROXY".to_string(), "*".to_string()),
            ("no_proxy".to_string(), "*".to_string()),
        ]);

        let mut arguments = resolved_launch
            .prefix_args
            .iter()
            .map(|argument| {
                argument
                    .to_str()
                    .context("Qwen launch prefix argument is not valid UTF-8")
                    .map(str::to_owned)
            })
            .collect::<Result<Vec<_>>>()?;
        arguments.extend([
            "--chat-recording".to_string(),
            "--approval-mode".to_string(),
            "yolo".to_string(),
            "--auth-type".to_string(),
            "openai".to_string(),
            "--openai-base-url".to_string(),
            base_url,
            "--model".to_string(),
            QWEN_NATIVE_SMOKE_MODEL.to_string(),
            "--session-id".to_string(),
            self.qwen_session_id.clone(),
        ]);
        Ok(NativeAgentLaunch {
            program,
            environment,
            arguments,
        })
    }

    /// Build the one isolated native Gemini launch used by the direct PTY and
    /// `ah agent record` transports.
    ///
    /// Gemini derives both its project registry key and transcript hash from
    /// the process working directory string. Canonicalizing once here ensures
    /// HOME, USERPROFILE, cwd, registry ownership, and watcher discovery all
    /// describe exactly the same workspace.
    fn native_gemini_launch(&self) -> Result<NativeAgentLaunch> {
        let native_program = self
            .agent_type
            .native_tui_binary()
            .context("Gemini has no native TUI executable")?;
        anyhow::ensure!(
            native_program == "gemini",
            "Gemini native executable contract changed unexpectedly: {native_program}"
        );

        self.working_dir
            .to_str()
            .context("native Gemini workspace path is not valid UTF-8")?;
        let canonical_workspace = dunce::canonicalize(&self.working_dir).with_context(|| {
            format!(
                "canonicalize Gemini workspace {}",
                self.working_dir.display()
            )
        })?;
        // Validate the executable before creating any launch state. A bad pin
        // must leave the workspace untouched so initialization can roll back
        // without having to distinguish pre-existing state from partial setup.
        let (program, mut arguments) = match &self.agent_launch_override {
            Some(launch) => {
                let pinned_program = launch.single_program_path();
                let canonical_program = dunce::canonicalize(pinned_program).with_context(|| {
                    format!(
                        "canonicalize pinned Gemini program {}",
                        pinned_program.display()
                    )
                })?;
                let metadata = fs::metadata(&canonical_program).with_context(|| {
                    format!(
                        "inspect pinned Gemini program {}",
                        canonical_program.display()
                    )
                })?;
                anyhow::ensure!(
                    metadata.is_file(),
                    "pinned Gemini program is not a regular file: {}",
                    canonical_program.display()
                );

                if launch.is_node_wrapped() {
                    anyhow::ensure!(
                        launch.program == Path::new("node") && launch.prefix_args.len() == 1,
                        "pinned Gemini node launch has an unexpected shape: {}",
                        launch.describe()
                    );
                    (
                        "node".to_string(),
                        vec![
                            canonical_program
                                .to_str()
                                .context("pinned Gemini JavaScript entry is not valid UTF-8")?
                                .to_string(),
                        ],
                    )
                } else {
                    (
                        canonical_program
                            .to_str()
                            .context("pinned Gemini executable path is not valid UTF-8")?
                            .to_string(),
                        Vec::new(),
                    )
                }
            }
            None => (native_program.to_string(), Vec::new()),
        };
        let home = canonical_workspace
            .to_str()
            .context("canonical Gemini workspace path is not valid UTF-8")?
            .to_string();
        let canonical_gemini_dir = Self::ensure_real_state_directory(
            &canonical_workspace.join(".gemini"),
            "isolated Gemini state directory",
        )?;
        anyhow::ensure!(
            canonical_gemini_dir.starts_with(&canonical_workspace),
            "isolated Gemini state directory escaped its workspace: state={} workspace={}",
            canonical_gemini_dir.display(),
            canonical_workspace.display()
        );
        for (relative, description) in [
            ("tmp", "isolated Gemini project temp directory"),
            ("history", "isolated Gemini project history directory"),
        ] {
            let directory = Self::ensure_real_state_directory(
                &canonical_gemini_dir.join(relative),
                description,
            )?;
            anyhow::ensure!(
                directory.starts_with(&canonical_gemini_dir),
                "{description} escaped Gemini state: directory={} state={}",
                directory.display(),
                canonical_gemini_dir.display()
            );
        }
        write_gemini_onboarding_skip(&canonical_workspace).with_context(|| {
            format!(
                "write Gemini onboarding config in {}",
                canonical_gemini_dir.display()
            )
        })?;
        Self::validate_real_state_tree(&canonical_gemini_dir, "Gemini")?;

        let environment = vec![
            ("HOME".to_string(), home.clone()),
            ("USERPROFILE".to_string(), home.clone()),
            // In 0.40.1 this is a homedir override, not the `.gemini`
            // directory itself; Storage appends `.gemini` to this value.
            ("GEMINI_CLI_HOME".to_string(), home),
            ("GEMINI_API_KEY".to_string(), "test-session".to_string()),
            // Gemini's SDK prefers GOOGLE_API_KEY over GEMINI_API_KEY. Explicit
            // empty overrides also prevent a workspace `.env` from restoring
            // ambient cloud credentials or selecting Vertex/ADC auth.
            ("GOOGLE_API_KEY".to_string(), String::new()),
            ("GOOGLE_APPLICATION_CREDENTIALS".to_string(), String::new()),
            ("google_application_credentials".to_string(), String::new()),
            ("GOOGLE_CLOUD_ACCESS_TOKEN".to_string(), String::new()),
            ("GOOGLE_CLOUD_PROJECT".to_string(), String::new()),
            ("GOOGLE_CLOUD_PROJECT_ID".to_string(), String::new()),
            ("GOOGLE_CLOUD_QUOTA_PROJECT".to_string(), String::new()),
            ("GOOGLE_CLOUD_LOCATION".to_string(), String::new()),
            ("GOOGLE_CLOUD_REGION".to_string(), String::new()),
            ("GOOGLE_CLOUD_UNIVERSE_DOMAIN".to_string(), String::new()),
            ("GCLOUD_PROJECT".to_string(), String::new()),
            ("gcloud_project".to_string(), String::new()),
            ("google_cloud_project".to_string(), String::new()),
            ("GOOGLE_GENAI_USE_VERTEXAI".to_string(), String::new()),
            ("GOOGLE_GENAI_USE_GCA".to_string(), String::new()),
            ("GEMINI_CLI_USE_COMPUTE_ADC".to_string(), String::new()),
            ("CLOUD_SHELL".to_string(), String::new()),
            ("GOOGLE_VERTEX_BASE_URL".to_string(), String::new()),
            (
                "GEMINI_DEFAULT_AUTH_TYPE".to_string(),
                "gemini-api-key".to_string(),
            ),
            (
                "GEMINI_API_KEY_AUTH_MECHANISM".to_string(),
                "x-goog-api-key".to_string(),
            ),
            ("GOOGLE_GENAI_API_VERSION".to_string(), "v1beta".to_string()),
            ("GEMINI_CLI_CUSTOM_HEADERS".to_string(), String::new()),
            ("GEMINI_CLI_SYSTEM_SETTINGS_PATH".to_string(), String::new()),
            (
                "GOOGLE_GEMINI_BASE_URL".to_string(),
                format!("http://localhost:{}", self.effective_proxy_port()),
            ),
            ("HTTP_PROXY".to_string(), String::new()),
            ("http_proxy".to_string(), String::new()),
            ("HTTPS_PROXY".to_string(), String::new()),
            ("https_proxy".to_string(), String::new()),
            ("ALL_PROXY".to_string(), String::new()),
            ("all_proxy".to_string(), String::new()),
            ("NO_PROXY".to_string(), "127.0.0.1,localhost".to_string()),
            ("no_proxy".to_string(), "127.0.0.1,localhost".to_string()),
            ("GEMINI_CLI_TRUST_WORKSPACE".to_string(), "true".to_string()),
            // The recorder's command-trace preload remains active so its native
            // Gemini session watcher and monitoring contract are unchanged. Its
            // hook diagnostics must stay off the PTY, however: Ink positions the
            // cursor inside the composer and those lines otherwise overwrite the
            // rendered input placeholder before readiness can be established.
            ("AH_CMDTRACE_LOG".to_string(), "0".to_string()),
            ("STACKABLE_HOOKS_LOG".to_string(), "0".to_string()),
        ];
        arguments.extend([
            "--yolo".to_string(),
            "--model".to_string(),
            GEMINI_NATIVE_SMOKE_MODEL.to_string(),
        ]);

        Ok(NativeAgentLaunch {
            program,
            environment,
            arguments,
        })
    }

    /// Build the one isolated native Claude launch used by the direct PTY and
    /// `ah agent record` transports. Keeping argv and environment in this
    /// structured form prevents the recorder path from silently using a
    /// different config root, model, or permission/onboarding contract.
    fn native_claude_launch(&self) -> Result<NativeAgentLaunch> {
        let program = self
            .agent_type
            .native_tui_binary()
            .context("Claude Code has no native TUI executable")?
            .to_string();
        anyhow::ensure!(
            program == "claude",
            "Claude native executable contract changed unexpectedly: {program}"
        );

        self.working_dir
            .to_str()
            .context("native Claude workspace path is not valid UTF-8")?;
        let canonical_workspace = dunce::canonicalize(&self.working_dir).with_context(|| {
            format!(
                "canonicalize Claude workspace {}",
                self.working_dir.display()
            )
        })?;
        let home = canonical_workspace
            .to_str()
            .context("native Claude workspace path is not valid UTF-8")?
            .to_string();
        let canonical_config_dir = Self::ensure_real_state_directory(
            &canonical_workspace.join(".claude"),
            "isolated CLAUDE_CONFIG_DIR",
        )?;
        anyhow::ensure!(
            canonical_config_dir.starts_with(&canonical_workspace),
            "isolated CLAUDE_CONFIG_DIR escaped its workspace: config={} workspace={}",
            canonical_config_dir.display(),
            canonical_workspace.display()
        );
        let canonical_projects = Self::ensure_real_state_directory(
            &canonical_config_dir.join("projects"),
            "isolated Claude projects directory",
        )?;
        anyhow::ensure!(
            canonical_projects.starts_with(&canonical_config_dir),
            "isolated Claude projects directory escaped CLAUDE_CONFIG_DIR: projects={} config={}",
            canonical_projects.display(),
            canonical_config_dir.display()
        );
        let claude_version = crate::version_matrix::nix_scalar_pin("claude-code-default")
            .context("read claude-code-default pin for onboarding seed")?;
        write_claude_onboarding_skip(
            &canonical_config_dir,
            &canonical_workspace,
            "test-session",
            &claude_version,
        )
        .with_context(|| {
            format!(
                "write Claude onboarding config in {}",
                canonical_config_dir.display()
            )
        })?;
        Self::validate_real_state_tree(&canonical_config_dir, "Claude")?;

        let config_dir = canonical_config_dir
            .to_str()
            .context("native CLAUDE_CONFIG_DIR path is not valid UTF-8")?
            .to_string();
        let mut environment = vec![
            (
                "ANTHROPIC_BASE_URL".to_string(),
                format!("http://localhost:{}", self.effective_proxy_port()),
            ),
            ("ANTHROPIC_API_KEY".to_string(), "test-session".to_string()),
            (
                "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".to_string(),
                "1".to_string(),
            ),
            // Claude Code marks every process it spawns with
            // `CLAUDE_CODE_CHILD_SESSION`, and a launch that inherits the
            // marker turns transcript persistence OFF ("Transcript saving is
            // off — inherited CLAUDE_CODE_CHILD_SESSION marker"). Running this
            // suite from inside a Claude Code session would then leave
            // `$CLAUDE_CONFIG_DIR/projects` empty and every session-file
            // assertion would fail for an ambient reason. Neutralize it the
            // same way the Gemini launch neutralizes `NO_COLOR`: an empty
            // value, which survives both PTY transports (the recorder forwards
            // `NAME=` structurally through `--env`) and which Claude Code
            // treats as unset.
            ("CLAUDE_CODE_CHILD_SESSION".to_string(), String::new()),
            ("CLAUDE_CONFIG_DIR".to_string(), config_dir),
            ("HOME".to_string(), home.clone()),
            ("USERPROFILE".to_string(), home),
        ];
        if std::env::var_os("CLAUDE_CODE_EXECUTABLE").is_none() {
            if let Some(path) = crate::agent_launcher::find_compatible_claude_binary() {
                environment.push((
                    "CLAUDE_CODE_EXECUTABLE".to_string(),
                    path.to_string_lossy().into_owned(),
                ));
            }
        }

        let arguments = vec![
            "--dangerously-skip-permissions".to_string(),
            "--model".to_string(),
            self.claude_model().to_string(),
        ];
        Ok(NativeAgentLaunch {
            program,
            environment,
            arguments,
        })
    }

    /// Build the single isolated native Codex launch used by both PTY transports.
    fn native_codex_launch(&self) -> Result<NativeAgentLaunch> {
        let program = self
            .agent_type
            .native_tui_binary()
            .context("Codex has no native TUI executable")?
            .to_string();
        anyhow::ensure!(
            program == "codex",
            "Codex native executable contract changed unexpectedly: {program}"
        );

        // Reject non-UTF-8 input before even canonicalizing it. Besides keeping
        // failure side-effect free, this avoids platform `realpath` variants
        // that report an opaque EILSEQ before we can explain Codex's string-only
        // environment/config requirement.
        self.working_dir
            .to_str()
            .context("native Codex workspace path is not valid UTF-8")?;
        let canonical_workspace = dunce::canonicalize(&self.working_dir).with_context(|| {
            format!(
                "canonicalize Codex workspace {}",
                self.working_dir.display()
            )
        })?;
        // Environment variables and Codex `-c` values are UTF-8 strings. Reject
        // an unrepresentable workspace before creating or rewriting any state
        // beneath it, so a failed launch is side-effect free.
        let home = canonical_workspace
            .to_str()
            .context("native Codex workspace path is not valid UTF-8")?
            .to_string();
        let base_url = format!("http://localhost:{}/v1", self.effective_proxy_port());
        let canonical_codex_home = Self::ensure_real_state_directory(
            &canonical_workspace.join(".codex"),
            "isolated CODEX_HOME",
        )?;
        anyhow::ensure!(
            canonical_codex_home.starts_with(&canonical_workspace),
            "isolated CODEX_HOME escaped its workspace: home={} workspace={}",
            canonical_codex_home.display(),
            canonical_workspace.display()
        );
        let canonical_sessions = Self::ensure_real_state_directory(
            &canonical_codex_home.join("sessions"),
            "isolated Codex sessions directory",
        )?;
        anyhow::ensure!(
            canonical_sessions.starts_with(&canonical_codex_home),
            "isolated Codex sessions directory escaped CODEX_HOME: sessions={} home={}",
            canonical_sessions.display(),
            canonical_codex_home.display()
        );
        self.write_codex_trust_config(&canonical_workspace, &canonical_codex_home)?;
        Self::validate_real_state_tree(&canonical_codex_home, "Codex")?;

        let codex_home = canonical_codex_home
            .to_str()
            .context("native CODEX_HOME path is not valid UTF-8")?
            .to_string();
        let environment = vec![
            ("OPENAI_BASE_URL".to_string(), base_url.clone()),
            ("OPENAI_API_BASE".to_string(), base_url.clone()),
            ("CODEX_API_BASE".to_string(), base_url.clone()),
            ("OPENAI_API_KEY".to_string(), "test-session".to_string()),
            ("CODEX_API_KEY".to_string(), "test-session".to_string()),
            ("CODEX_HOME".to_string(), codex_home),
            ("HOME".to_string(), home.clone()),
            ("USERPROFILE".to_string(), home),
        ];

        let mut arguments = Vec::new();
        for config in ah_agents::codex::interactive_custom_api_config_overrides(&base_url) {
            arguments.push("-c".to_string());
            arguments.push(config);
        }
        arguments.extend([
            "--model".to_string(),
            self.codex_model().to_string(),
            "--ask-for-approval".to_string(),
            "never".to_string(),
            "--sandbox".to_string(),
            "danger-full-access".to_string(),
            "--no-alt-screen".to_string(),
        ]);
        // Preserve capability-model launch flags used by the native question
        // flow. Ordinary smoke scenarios resolve to an empty suffix.
        arguments.extend(self.resolved_launch_flag_args());

        Ok(NativeAgentLaunch {
            program,
            environment,
            arguments,
        })
    }

    /// Create or validate one real directory in an isolated native-agent state tree.
    ///
    /// `symlink_metadata` is deliberate: following a pre-existing symlink here
    /// could route session/config writes into the developer's real home.
    fn ensure_real_state_directory(path: &Path, description: &str) -> Result<PathBuf> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                anyhow::bail!("refusing symlinked {description}: {}", path.display());
            }
            Ok(metadata) if !metadata.is_dir() => {
                anyhow::bail!("{description} is not a directory: {}", path.display());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(path)
                    .with_context(|| format!("create {description} at {}", path.display()))?;
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect {description} at {}", path.display()));
            }
        }
        dunce::canonicalize(path)
            .with_context(|| format!("canonicalize {description} at {}", path.display()))
    }

    /// Create one Qwen state directory while retaining exact rollback ownership.
    fn ensure_qwen_state_directory(
        path: &Path,
        description: &str,
        created: &mut Vec<PathBuf>,
    ) -> Result<PathBuf> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                anyhow::bail!("refusing symlinked {description}: {}", path.display());
            }
            Ok(metadata) if !metadata.is_dir() => {
                anyhow::bail!("{description} is not a directory: {}", path.display());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(path)
                    .with_context(|| format!("create {description} at {}", path.display()))?;
                created.push(path.to_path_buf());
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect {description} at {}", path.display()));
            }
        }
        dunce::canonicalize(path)
            .with_context(|| format!("canonicalize {description} at {}", path.display()))
    }

    fn rollback_qwen_state_directories(created: &mut Vec<PathBuf>) -> Result<()> {
        let mut failures = Vec::new();
        while let Some(path) = created.pop() {
            match fs::remove_dir(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => failures.push(format!("{}: {error}", path.display())),
            }
        }
        anyhow::ensure!(
            failures.is_empty(),
            "failed to roll back Qwen state directories: {}",
            failures.join("; ")
        );
        Ok(())
    }

    fn rollback_qwen_state_files(created: &mut Vec<PathBuf>) -> Result<()> {
        let mut failures = Vec::new();
        while let Some(path) = created.pop() {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => failures.push(format!("{}: {error}", path.display())),
            }
        }
        anyhow::ensure!(
            failures.is_empty(),
            "failed to roll back Qwen state files: {}",
            failures.join("; ")
        );
        Ok(())
    }

    /// Reject links and special files anywhere in a pre-existing isolated tree.
    ///
    /// Native clients create nested session directories and read other state such
    /// as auth/history/config files. Validating only the top-level session path
    /// would still let a nested directory or state file redirect reads/writes into
    /// the developer's real home.
    fn validate_real_state_tree(directory: &Path, owner: &str) -> Result<()> {
        for entry in fs::read_dir(directory)
            .with_context(|| format!("inspect isolated {owner} state at {}", directory.display()))?
        {
            let entry = entry.with_context(|| {
                format!(
                    "read isolated {owner} state entry in {}",
                    directory.display()
                )
            })?;
            let path = entry.path();
            let file_type = entry.file_type().with_context(|| {
                format!("inspect isolated {owner} state entry {}", path.display())
            })?;
            anyhow::ensure!(
                !file_type.is_symlink(),
                "refusing symlinked isolated {owner} state entry: {}",
                path.display()
            );
            if file_type.is_dir() {
                Self::validate_real_state_tree(&path, owner)?;
            } else {
                anyhow::ensure!(
                    file_type.is_file(),
                    "isolated {owner} state entry is not a regular file: {}",
                    path.display()
                );
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    let metadata = entry.metadata().with_context(|| {
                        format!("inspect isolated {owner} regular file {}", path.display())
                    })?;
                    anyhow::ensure!(
                        metadata.nlink() == 1,
                        "refusing hard-linked isolated {owner} state entry: {}",
                        path.display()
                    );
                }
            }
        }
        Ok(())
    }

    /// Write a codex `config.toml` into `codex_home` that marks the harness
    /// working directory as a trusted project, so current Codex skips its startup
    /// trust dialog. The recorder spawns codex with `cwd = working_dir`, so the
    /// project key must match that path (canonicalized to survive symlinked temp
    /// roots). Any `-c` overrides on the command line still merge over this file.
    ///
    /// Two Windows-specific details are load-bearing, both verified first-hand on
    /// Windows 11 (2026-08-17):
    ///
    /// * The key must be SERIALIZED through `toml`, never string-formatted into a
    ///   TOML *basic* string. Inside `"…"` every backslash introduces an escape,
    ///   so a Windows project path such as `C:\Users\…` contains `\U`, which TOML
    ///   reads as the start of a `\UXXXXXXXX` code point and rejects. Codex then
    ///   fails to load its config and exits 1 during startup — printing nothing
    ///   beyond its unrelated "could not create PATH aliases" warning, which is
    ///   why this looked for a long time like a codex-side PATH-alias defect.
    ///   `toml` emits the escapes correctly on every platform.
    /// * `dunce::canonicalize`, not `Path::canonicalize`: the latter returns the
    ///   `\\?\`-prefixed verbatim form on Windows, which never equals the plain
    ///   cwd codex compares against, so the trust entry would silently not match
    ///   and codex would sit on its trust dialog. `dunce` still resolves symlinks
    ///   (needed on macOS, where the temp root is `/var` -> `/private/var`).
    fn write_codex_trust_config(&self, workspace: &Path, codex_home: &Path) -> Result<()> {
        let contents = codex_trust_config_contents(workspace)?;
        let config_path = codex_home.join("config.toml");
        match fs::symlink_metadata(&config_path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                anyhow::bail!(
                    "refusing symlinked isolated Codex config: {}",
                    config_path.display()
                );
            }
            Ok(metadata) if !metadata.is_file() => {
                anyhow::bail!(
                    "isolated Codex config is not a regular file: {}",
                    config_path.display()
                );
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("inspect isolated Codex config {}", config_path.display())
                });
            }
        }

        // Stage in the already-validated CODEX_HOME and atomically replace the
        // directory entry. This never follows the destination and also avoids
        // modifying an external inode if a regular hard link was planted here.
        let mut staged = tempfile::NamedTempFile::new_in(codex_home)
            .with_context(|| format!("stage codex trust config in {}", codex_home.display()))?;
        staged.write_all(contents.as_bytes()).with_context(|| {
            format!(
                "write staged codex trust config for {}",
                config_path.display()
            )
        })?;
        staged.as_file().sync_all().with_context(|| {
            format!(
                "sync staged codex trust config for {}",
                config_path.display()
            )
        })?;
        #[cfg(windows)]
        if config_path.exists() {
            // Windows rename does not replace an existing destination. Unlink
            // the validated directory entry itself; never open/follow it.
            fs::remove_file(&config_path).with_context(|| {
                format!(
                    "replace existing codex trust config {}",
                    config_path.display()
                )
            })?;
        }
        staged
            .persist(&config_path)
            .map_err(|error| error.error)
            .with_context(|| format!("install codex trust config at {}", config_path.display()))?;
        Ok(())
    }

    /// Write the MiniMax Code data dir (`<home>/.minimax`) a native launch
    /// uses: the production adapter's `config.yaml`, routing to the mock proxy
    /// with approvals bypassed. Returns the data dir.
    fn prepare_minimax_code_home(&self) -> Result<PathBuf> {
        use ah_agents::minimax_code::{CONFIG_FILE, MinimaxCodeAgent};
        let base_url = format!("http://localhost:{}", self.effective_proxy_port());
        let model = ah_domain_types::model_defaults::provider_model("minimax");
        let yaml = MinimaxCodeAgent::config_yaml(
            None,
            Some((&base_url, "agent-harbor-placeholder", &model)),
            true,
        )
        .map_err(|e| anyhow::anyhow!("MiniMax Code config.yaml: {e}"))?;
        let config_path = self.working_dir.join(CONFIG_FILE);
        if let Some(parent) = config_path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        }
        fs::write(&config_path, serde_yaml::to_string(&yaml)?)
            .with_context(|| format!("write {}", config_path.display()))?;
        Ok(self.working_dir.join(".minimax"))
    }

    fn prepare_grok_home(&self) -> Result<PathBuf> {
        let grok_home = self.working_dir.join(".grok");
        fs::create_dir_all(&grok_home)
            .with_context(|| format!("Failed to create GROK_HOME at {}", grok_home.display()))?;

        let config_path = grok_home.join("config.toml");
        let proxy_base_url = format!("http://localhost:{}/v1", self.effective_proxy_port());
        let config = format!(
            "{GROK_MINIMAL_CONFIG_TOML}\n\
             [endpoints]\n\
             models_base_url = \"{proxy_base_url}\"\n\n\
             [models]\n\
             default = \"grok-build\"\n\n\
             [model.grok-build]\n\
             base_url = \"{proxy_base_url}\"\n\
             api_backend = \"responses\"\n\
             env_key = \"XAI_API_KEY\"\n"
        );
        fs::write(&config_path, config).with_context(|| {
            format!(
                "Failed to write Grok automation config at {}",
                config_path.display()
            )
        })?;

        Ok(grok_home)
    }

    /// Start the session file watcher.
    ///
    /// This method first gets the session directory for the agent, then polls
    /// for a session file to appear in that directory. Once a session file is
    /// found, it creates the appropriate watcher for that file.
    async fn start_session_watcher(&self) -> Result<()> {
        // Amp has no watchable transcript file the RA-Amp round-trip depends on
        // (it caches threads under ~/.local/share/amp/threads only after a turn
        // commits, which does not happen within the drive window). The round-trip
        // asserts on the recorder `.ahr` + the leased tool's marker + the proxy
        // framelog, so skip the (up-to-90s) session-file wait entirely and run
        // without an event stream — the `send_prompt` caller treats this as
        // non-fatal under native-TUI auto-answer.
        if matches!(self.agent_type, AgentType::Amp) {
            anyhow::bail!(
                "Amp has no watchable session-transcript file for the RA-Amp round-trip; \
                 proceeding without an event stream (asserts on .ahr / marker / framelog)"
            );
        }
        if matches!(self.agent_type, AgentType::Cursor) {
            anyhow::bail!(
                "Cursor's native chat cache is not written within the RA-Cursor drive window; \
                 proceeding without an event stream (asserts on .ahr / marker)"
            );
        }
        // RA-Goose consent round-trip: assert on the recorder `.ahr` (approval
        // rendered + answered) + the notes.md marker, NOT session-file events. Skip
        // the up-to-90s session-file wait entirely — under the recorder goose runs
        // `goose run --interactive` and its `.jsonl` session (under
        // `$HOME/.local/share/goose/sessions`) is not reliably flushed within the
        // drive window; blocking 90s on it burns the harness timeout before the
        // .ahr-based dwell (where the pipe answers the confirmation) even starts.
        // The `send_prompt` caller treats this bail as non-fatal under native-TUI
        // auto-answer and proceeds straight to the .ahr/marker dwell.
        if matches!(self.agent_type, AgentType::Goose)
            && self.use_recorder
            && self.native_tui_auto_answer
        {
            anyhow::bail!(
                "Goose native-TUI consent round-trip asserts on the .ahr + notes.md marker, not \
                 session-file events; proceeding without an event stream (skip the 90s session-file wait)"
            );
        }

        // Determine the session directory based on agent type
        let session_dir = self.get_session_directory()?;

        info!(
            "Looking for session file in directory: {}",
            session_dir.display()
        );

        // Wait for the agent to create a session file. The timeout is generous
        // because a real native-TUI agent (esp. Claude) loads its full TUI, calls
        // the mock LLM, and only THEN writes its first session `.jsonl` — and on a
        // heavily loaded CI/dev host (build farms can push load past 100) that
        // whole path runs many× slower. A tight 30s bound turns a slow-but-healthy
        // startup into a spurious "Failed to find session file" skip.
        let session_file = self
            .find_session_file(&session_dir, Duration::from_secs(90))
            .await
            .context("Failed to find session file")?;

        info!(
            "Starting session file watcher for: {}",
            session_file.display()
        );

        // Create the watcher. The native-TUI auto-answer (Manager) path asserts on
        // the recorder `.ahr` + the scenario's file effect, NOT on session-watcher
        // events, and some agents have no registered session-file watcher. In
        // that mode a watcher-creation failure is non-fatal: log it and proceed
        // without an event stream rather than aborting the whole round-trip.
        let (mut watcher, agent_type) = match create_watcher_for_path(&session_file).await {
            Ok(pair) => pair,
            Err(e) if self.native_tui_auto_answer => {
                warn!(
                    "No session-file watcher for {} ({e}); proceeding without an event \
                     stream (native-TUI auto-answer asserts on the .ahr, not events)",
                    session_file.display()
                );
                return Ok(());
            }
            Err(e) => return Err(e).context("Failed to create session watcher"),
        };

        debug!("Created watcher for agent type: {:?}", agent_type);

        // Start watching from the beginning of the session file, not from the end.
        // This is safe because we only watch session files created after agent_spawned_at
        // (filtered in find_newest_session_file), so we won't pick up stale events from
        // previous runs. Reading from the beginning is necessary because agents like
        // OpenCode using `opencode run` may complete the entire interaction before the
        // watcher starts (within the 3s settle delay in send_prompt), so their events
        // are already written to the session file by the time we begin watching.
        let rx = watcher.start(false).await.context("Failed to start session watcher")?;

        *self.session_watcher.lock().unwrap() = Some(watcher);
        *self.event_rx.lock().await = Some(rx);

        Ok(())
    }

    /// Find a session file in the given directory.
    ///
    /// This method polls the directory for a session file matching the expected
    /// pattern for the agent type. It returns the path to the newest matching file.
    ///
    /// # Arguments
    ///
    /// * `session_dir` - The directory to search for session files
    /// * `timeout` - Maximum time to wait for a session file to appear
    ///
    /// # Returns
    ///
    /// The path to the newest session file, or an error if timeout is reached.
    async fn find_session_file(&self, session_dir: &Path, timeout: Duration) -> Result<PathBuf> {
        let start = Instant::now();

        loop {
            if matches!(self.agent_type, AgentType::Gemini | AgentType::Qwen) {
                self.ensure_ink_runtime_alive("while discovering its owned session").await?;
            }
            if start.elapsed() > timeout {
                // Diagnostic: dump what the agent ACTUALLY wrote under its projects
                // root, so a path-encoding mismatch (expected dir vs the dir the
                // agent chose) is distinguishable from "agent never started a turn".
                if let Some(projects_root) = session_dir.parent() {
                    let siblings: Vec<String> = std::fs::read_dir(projects_root)
                        .into_iter()
                        .flatten()
                        .flatten()
                        .map(|e| e.file_name().to_string_lossy().to_string())
                        .collect();
                    warn!(
                        expected = %session_dir.display(),
                        projects_root = %projects_root.display(),
                        actual_dirs = ?siblings,
                        "session-file timeout: projects-root contents (path-encoding check)"
                    );
                }
                anyhow::bail!(
                    "Timeout waiting for session file in {} (waited {:?})",
                    session_dir.display(),
                    timeout
                );
            }

            // Create directory if it doesn't exist (some agents create it on first use)
            if !session_dir.exists() {
                debug!(
                    "Session directory does not exist yet: {}",
                    session_dir.display()
                );
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }

            // Find the newest matching file based on agent type
            match self.find_newest_session_file(session_dir) {
                Ok(Some(file)) => {
                    info!("Found session file: {}", file.display());
                    return Ok(file);
                }
                Ok(None) => {
                    trace!(
                        "No session file found yet in {}, waiting...",
                        session_dir.display()
                    );
                }
                Err(error)
                    if matches!(
                        self.agent_type,
                        AgentType::ClaudeCode
                            | AgentType::Codex
                            | AgentType::Gemini
                            | AgentType::Qwen
                    ) =>
                {
                    return Err(error).with_context(|| {
                        format!(
                            "securely discover {:?} session beneath {}",
                            self.agent_type,
                            session_dir.display()
                        )
                    });
                }
                Err(e) => {
                    warn!(
                        "Error scanning session directory {}: {}",
                        session_dir.display(),
                        e
                    );
                }
            }

            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Find the newest session file in the given directory.
    ///
    /// This method searches for files matching the expected pattern for the
    /// agent type and returns the one with the most recent modification time.
    ///
    /// # Session File Patterns
    ///
    /// - OpenCode 1.1.x: `ses_*.json` in `{projectID}/` subdirectories
    /// - ClaudeCode: `*.jsonl`
    /// - Codex: `*.rollout.jsonl`
    /// - Goose 1.28+: `sessions.db`; legacy Goose: `*.jsonl`
    ///
    /// # OpenCode Subdirectory Search
    ///
    /// OpenCode 1.1.x organizes sessions by project ID subdirectories under
    /// `storage/session/`. This method searches all subdirectories for the
    /// newest session file.
    fn find_newest_session_file(&self, session_dir: &Path) -> Result<Option<PathBuf>> {
        let mut newest_file: Option<(PathBuf, std::time::SystemTime)> = None;
        let mut owned_claude_sessions = Vec::new();

        // For agents with nested session directories, search the data root and
        // child directories where the actual transcript files are written.
        let search_dirs: Vec<PathBuf> = match self.agent_type {
            AgentType::OpenCode => {
                let mut dirs = vec![session_dir.to_path_buf()];
                for relative in ["storage/session", "sessions"] {
                    collect_session_search_dirs(&session_dir.join(relative), &mut dirs);
                }
                dirs
            }
            AgentType::Grok => {
                let mut dirs = Vec::new();
                collect_session_search_dirs(session_dir, &mut dirs);
                dirs
            }
            // MiniMax Code nests each session four levels below the sessions
            // root (date, then the session directory).
            AgentType::MinimaxCode => {
                let mut dirs = Vec::new();
                collect_session_search_dirs(session_dir, &mut dirs);
                dirs
            }
            AgentType::Codex => {
                let mut dirs = Vec::new();
                collect_isolated_session_search_dirs(session_dir, &mut dirs, 0)?;
                dirs
            }
            AgentType::ClaudeCode => {
                let mut dirs = Vec::new();
                collect_isolated_session_search_dirs(session_dir, &mut dirs, 0)?;
                dirs
            }
            AgentType::Gemini => {
                return self.find_owned_gemini_session_file(session_dir);
            }
            AgentType::Qwen => {
                return self.find_owned_qwen_session_file(session_dir);
            }
            AgentType::AntiGravity => {
                // agy nests each transcript below
                // brain/<conversation>/.system_generated/logs/.
                let mut dirs = vec![session_dir.to_path_buf()];
                collect_session_search_dirs(session_dir, &mut dirs);
                dirs
            }
            AgentType::Copilot => {
                // Copilot nests per-session state under
                // ~/.copilot/session-state/<uuid>/; search the root and child dirs.
                let mut dirs = vec![session_dir.to_path_buf()];
                collect_session_search_dirs(session_dir, &mut dirs);
                dirs
            }
            _ => vec![session_dir.to_path_buf()],
        };
        let mut search_dirs = search_dirs;
        // Sort by modification time (newest first) to find recent sessions faster
        search_dirs.sort_by(|a, b| {
            let a_time =
                std::fs::metadata(a).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            let b_time =
                std::fs::metadata(b).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            b_time.cmp(&a_time)
        });

        // Search through all relevant directories
        for dir in search_dirs {
            let entries = match std::fs::read_dir(&dir) {
                Ok(e) => e,
                Err(_) => continue,
            };

            for entry in entries.flatten() {
                let path = entry.path();

                if matches!(self.agent_type, AgentType::Codex | AgentType::ClaudeCode) {
                    // Isolated Codex and Claude discovery must never follow a
                    // transcript symlink or ingest a special file.
                    if !entry.file_type().is_ok_and(|file_type| file_type.is_file()) {
                        continue;
                    }
                } else if path.is_dir() {
                    // Preserve the established discovery behavior for other
                    // agents; their state-root policies are outside this Codex
                    // milestone.
                    continue;
                }

                // Check if the file matches the expected pattern for this agent
                if !self.matches_session_file_pattern(&path) {
                    continue;
                }

                // Get modification time
                let modified = match entry.metadata().and_then(|m| m.modified()) {
                    Ok(t) => t,
                    Err(_) => continue,
                };

                // Skip files modified before the agent was spawned (they're from previous sessions)
                if let Some(spawned_at) = *self.agent_spawned_at.lock().unwrap() {
                    if modified < spawned_at {
                        trace!(
                            "Skipping session file (created before agent spawn): {}",
                            path.display()
                        );
                        continue;
                    }
                }

                if matches!(self.agent_type, AgentType::ClaudeCode)
                    && !self.claude_session_belongs_to_workspace(session_dir, &path)?
                {
                    trace!(
                        "Skipping Claude transcript without current-workspace ownership: {}",
                        path.display()
                    );
                    continue;
                }
                if matches!(self.agent_type, AgentType::ClaudeCode) {
                    owned_claude_sessions.push(path.clone());
                }

                // Update newest file if this one is more recent
                match &newest_file {
                    None => newest_file = Some((path, modified)),
                    Some((_, prev_modified)) if modified > *prev_modified => {
                        newest_file = Some((path, modified));
                    }
                    _ => {}
                }
            }
        }

        anyhow::ensure!(
            !matches!(self.agent_type, AgentType::ClaudeCode) || owned_claude_sessions.len() <= 1,
            "ambiguous current-workspace Claude transcripts in isolated root {}: {:?}",
            session_dir.display(),
            owned_claude_sessions
        );
        let newest_file = newest_file.map(|(path, _)| path);
        if matches!(self.agent_type, AgentType::AntiGravity) {
            // agy writes the same steps to the lossy `transcript.jsonl` and the
            // complete `transcript_full.jsonl` within a millisecond, so the
            // newest match may be either; read the complete one when present.
            return Ok(newest_file.and_then(|path| {
                path.parent().and_then(|logs_dir| {
                    ah_agents::agy_session::source::preferred_transcript_in_logs_dir(
                        logs_dir,
                        Path::is_file,
                    )
                })
            }));
        }
        Ok(newest_file)
    }

    /// Resolve only the transcript named by the launch-owned Qwen session UUID
    /// and bind its first complete record to the exact canonical workspace and
    /// prompt. Qwen writes this user record before making the provider request.
    fn find_owned_qwen_session_file(&self, chats_dir: &Path) -> Result<Option<PathBuf>> {
        let expected_path = self.qwen_session_file_path()?;
        let expected_chats =
            expected_path.parent().context("Qwen session path omitted chats directory")?;
        let chats_metadata = fs::symlink_metadata(chats_dir).with_context(|| {
            format!(
                "inspect isolated Qwen chats directory {}",
                chats_dir.display()
            )
        })?;
        anyhow::ensure!(
            chats_metadata.is_dir() && !chats_metadata.file_type().is_symlink(),
            "Qwen chats root is not a real directory: {}",
            chats_dir.display()
        );
        anyhow::ensure!(
            dunce::canonicalize(chats_dir)? == expected_chats,
            "Qwen chats root does not match launch-owned project: actual={} expected={}",
            chats_dir.display(),
            expected_chats.display()
        );

        let Some(transcript) = open_isolated_regular_file(&expected_path)? else {
            return Ok(None);
        };
        #[cfg_attr(windows, allow(unused_variables))]
        let opened_metadata = transcript
            .metadata()
            .with_context(|| format!("inspect Qwen transcript {}", expected_path.display()))?;
        // Captured BEFORE `transcript` is consumed by the reader below, so the
        // post-read comparison can prove the handle we actually read from is
        // still the file at `expected_path`.
        #[cfg(windows)]
        let opened_identity = windows_file_identity(&transcript)
            .with_context(|| format!("inspect Qwen transcript {}", expected_path.display()))?;
        let mut line = Vec::new();
        std::io::BufReader::new(transcript)
            .take(QWEN_OWNERSHIP_RECORD_BYTE_LIMIT.saturating_add(1))
            .read_until(b'\n', &mut line)
            .with_context(|| format!("read Qwen ownership record {}", expected_path.display()))?;
        if line.is_empty()
            || line.len() as u64 > QWEN_OWNERSHIP_RECORD_BYTE_LIMIT
            || line.last() != Some(&b'\n')
        {
            return Ok(None);
        }
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }

        let path_metadata = fs::symlink_metadata(&expected_path)
            .with_context(|| format!("reinspect Qwen transcript {}", expected_path.display()))?;
        anyhow::ensure!(
            path_metadata.is_file() && !path_metadata.file_type().is_symlink(),
            "Qwen transcript changed to a linked or special file: {}",
            expected_path.display()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            anyhow::ensure!(
                opened_metadata.nlink() == 1
                    && path_metadata.nlink() == 1
                    && opened_metadata.dev() == path_metadata.dev()
                    && opened_metadata.ino() == path_metadata.ino(),
                "Qwen transcript identity changed during bounded read: {}",
                expected_path.display()
            );
        }
        // The Windows counterpart was missing entirely — only the `cfg(unix)`
        // arm above existed, so this guard silently did not run on Windows and
        // a swapped or hard-linked transcript would have gone undetected.
        #[cfg(windows)]
        {
            let current_identity = windows_file_identity(
                &windows_open_no_follow(&expected_path).with_context(|| {
                    format!("reinspect Qwen transcript {}", expected_path.display())
                })?,
            )
            .with_context(|| format!("reinspect Qwen transcript {}", expected_path.display()))?;
            anyhow::ensure!(
                opened_identity.number_of_links == 1
                    && current_identity.number_of_links == 1
                    && opened_identity.volume_serial_number
                        == current_identity.volume_serial_number
                    && opened_identity.file_index == current_identity.file_index,
                "Qwen transcript identity changed during bounded read: {}",
                expected_path.display()
            );
        }

        let record: serde_json::Value = serde_json::from_slice(&line)
            .with_context(|| format!("parse Qwen ownership record {}", expected_path.display()))?;
        let expected_prompt = self
            .initial_prompt
            .lock()
            .unwrap()
            .clone()
            .context("Qwen launch prompt was not captured before session discovery")?;
        let declared_cwd = record
            .get("cwd")
            .and_then(serde_json::Value::as_str)
            .context("Qwen ownership record omitted cwd")?;
        let canonical_workspace = dunce::canonicalize(&self.working_dir)?;
        let declared_workspace =
            dunce::canonicalize(declared_cwd).context("canonicalize Qwen ownership-record cwd")?;
        let record_text = record
            .get("message")
            .and_then(|message| message.get("parts"))
            .map(Self::gemini_content_text)
            .unwrap_or_default();
        let timestamp = record
            .get("timestamp")
            .and_then(serde_json::Value::as_str)
            .context("Qwen ownership record omitted timestamp")?;
        let record_uuid = record
            .get("uuid")
            .and_then(serde_json::Value::as_str)
            .context("Qwen ownership record omitted uuid")?;
        anyhow::ensure!(
            record.get("type") == Some(&serde_json::json!("user"))
                && record.get("parentUuid").is_some_and(serde_json::Value::is_null)
                && record.get("sessionId").and_then(serde_json::Value::as_str)
                    == Some(self.qwen_session_id.as_str())
                && record
                    .get("message")
                    .and_then(|message| message.get("role"))
                    .and_then(serde_json::Value::as_str)
                    == Some("user")
                && declared_workspace == canonical_workspace
                && Self::qwen_project_slug(&declared_workspace)?
                    == expected_chats
                        .parent()
                        .and_then(Path::file_name)
                        .and_then(|name| name.to_str())
                        .context("Qwen project directory name is not UTF-8")?
                && record_text == expected_prompt
                && uuid::Uuid::parse_str(record_uuid).is_ok()
                && chrono::DateTime::parse_from_rfc3339(timestamp).is_ok()
                && record
                    .get("version")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|version| !version.trim().is_empty()),
            "Qwen transcript did not match its exact launch-owned session/workspace/prompt: {}",
            expected_path.display()
        );
        Ok(Some(expected_path))
    }

    fn gemini_content_text(content: &serde_json::Value) -> String {
        match content {
            serde_json::Value::String(text) => text.clone(),
            serde_json::Value::Object(_) => content
                .get("text")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            serde_json::Value::Array(parts) => {
                parts.iter().map(Self::gemini_content_text).collect::<Vec<_>>().join("")
            }
            _ => String::new(),
        }
    }

    /// Bind a production-validated Gemini transcript to the first complete user
    /// record. Malformed records and oversized prefixes fail closed; a partial
    /// trailing line is retried on the next discovery poll.
    fn gemini_session_has_exact_first_prompt(&self, path: &Path) -> Result<bool> {
        let Some(transcript) = open_isolated_regular_file(path)? else {
            return Ok(false);
        };
        let mut contents = Vec::new();
        transcript
            .take(GEMINI_OWNERSHIP_PROMPT_BYTE_LIMIT.saturating_add(1))
            .read_to_end(&mut contents)
            .with_context(|| format!("read Gemini transcript prefix {}", path.display()))?;
        if contents.len() as u64 > GEMINI_OWNERSHIP_PROMPT_BYTE_LIMIT {
            return Ok(false);
        }
        let Some(last_newline) = contents.iter().rposition(|byte| *byte == b'\n') else {
            return Ok(false);
        };
        let mut lines = contents[..last_newline].split(|byte| *byte == b'\n');
        if lines.next().is_none() {
            return Ok(false);
        }

        let expected_prompt = self
            .initial_prompt
            .lock()
            .unwrap()
            .clone()
            .context("Gemini session discovery has no current prompt identity")?;
        for line in lines {
            let Ok(record) = serde_json::from_slice::<serde_json::Value>(line) else {
                return Ok(false);
            };
            if record.get("type").and_then(serde_json::Value::as_str) == Some("user") {
                return Ok(
                    record.get("content").map(Self::gemini_content_text).as_deref()
                        == Some(expected_prompt.as_str()),
                );
            }
        }
        Ok(false)
    }

    fn find_owned_gemini_session_file(&self, session_root: &Path) -> Result<Option<PathBuf>> {
        let canonical_workspace = dunce::canonicalize(&self.working_dir).with_context(|| {
            format!(
                "canonicalize Gemini workspace {} for session discovery",
                self.working_dir.display()
            )
        })?;
        let canonical_root = dunce::canonicalize(session_root).with_context(|| {
            format!(
                "canonicalize isolated Gemini session root {}",
                session_root.display()
            )
        })?;
        anyhow::ensure!(
            canonical_root == canonical_workspace.join(".gemini/tmp"),
            "Gemini session root did not belong to the canonical workspace: root={} workspace={}",
            canonical_root.display(),
            canonical_workspace.display()
        );
        let launch_started_at = self
            .agent_spawned_at
            .lock()
            .unwrap()
            .context("Gemini session discovery has no launch timestamp")?;
        let agent = ah_core::observed_events::AgentType::Gemini;
        let mut owned_sessions = Vec::new();
        let mut scanned_entries = 0usize;
        for project_entry in fs::read_dir(&canonical_root).with_context(|| {
            format!(
                "read isolated Gemini projects root {}",
                canonical_root.display()
            )
        })? {
            scanned_entries = scanned_entries.saturating_add(1);
            anyhow::ensure!(
                scanned_entries <= GEMINI_OWNERSHIP_SCAN_ENTRY_LIMIT,
                "isolated Gemini state exceeded {GEMINI_OWNERSHIP_SCAN_ENTRY_LIMIT} entries: {}",
                canonical_root.display()
            );
            let project_entry = project_entry.with_context(|| {
                format!("read Gemini project entry in {}", canonical_root.display())
            })?;
            if !project_entry
                .file_type()
                .with_context(|| {
                    format!(
                        "inspect Gemini project entry {}",
                        project_entry.path().display()
                    )
                })?
                .is_dir()
            {
                continue;
            }
            let project_dir = project_entry.path();
            let canonical_project = dunce::canonicalize(&project_dir).with_context(|| {
                format!("canonicalize Gemini project dir {}", project_dir.display())
            })?;
            anyhow::ensure!(
                canonical_project == project_dir && canonical_project.starts_with(&canonical_root),
                "Gemini project state escaped its isolated root: project={} root={}",
                canonical_project.display(),
                canonical_root.display()
            );

            let marker_path = canonical_project.join(".project_root");
            if fs::symlink_metadata(&marker_path)
                .is_ok_and(|metadata| metadata.file_type().is_symlink())
            {
                anyhow::bail!(
                    "Gemini project marker is a symbolic link: {}",
                    marker_path.display()
                );
            }
            let chats = canonical_project.join("chats");
            let chats_metadata = match fs::symlink_metadata(&chats) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("inspect Gemini chats dir {}", chats.display()));
                }
            };
            anyhow::ensure!(
                chats_metadata.is_dir() && !chats_metadata.file_type().is_symlink(),
                "Gemini chats state is not a real directory: {}",
                chats.display()
            );
            let canonical_chats = dunce::canonicalize(&chats)
                .with_context(|| format!("canonicalize Gemini chats dir {}", chats.display()))?;
            anyhow::ensure!(
                canonical_chats == chats && canonical_chats.starts_with(&canonical_project),
                "Gemini chats state escaped its project: chats={} project={}",
                canonical_chats.display(),
                canonical_project.display()
            );

            for chat_entry in fs::read_dir(&canonical_chats).with_context(|| {
                format!("read owned Gemini chats dir {}", canonical_chats.display())
            })? {
                scanned_entries = scanned_entries.saturating_add(1);
                anyhow::ensure!(
                    scanned_entries <= GEMINI_OWNERSHIP_SCAN_ENTRY_LIMIT,
                    "isolated Gemini state exceeded {GEMINI_OWNERSHIP_SCAN_ENTRY_LIMIT} entries: {}",
                    canonical_root.display()
                );
                let chat_entry = chat_entry.with_context(|| {
                    format!("read Gemini chat entry in {}", canonical_chats.display())
                })?;
                let path = chat_entry.path();
                if !chat_entry
                    .file_type()
                    .with_context(|| format!("inspect Gemini chat entry {}", path.display()))?
                    .is_file()
                    || !self.matches_session_file_pattern(&path)
                {
                    continue;
                }
                if ah_agents::session_watchers::recorder_ingest::native_session_file_matching_metadata(
                    &path,
                    &agent,
                    &canonical_workspace,
                    launch_started_at,
                )
                .is_none()
                {
                    continue;
                }
                if !self.gemini_session_has_exact_first_prompt(&path)? {
                    continue;
                }
                // Re-run the descriptor-based production proof after reading the
                // prompt so an atomic replacement cannot retain ownership.
                if ah_agents::session_watchers::recorder_ingest::native_session_file_matching_metadata(
                    &path,
                    &agent,
                    &canonical_workspace,
                    launch_started_at,
                )
                .is_none()
                {
                    continue;
                }
                owned_sessions.push(path);
            }
        }
        anyhow::ensure!(
            owned_sessions.len() <= 1,
            "ambiguous current-workspace Gemini transcripts in isolated root {}: {:?}",
            session_root.display(),
            owned_sessions
        );
        Ok(owned_sessions.pop())
    }

    /// Require a Claude main transcript to prove its own identity and canonical
    /// working directory before it can feed the direct harness watcher. Sidecar
    /// and subagent files share the same extension, so filename recency alone is
    /// not an ownership boundary.
    fn claude_session_belongs_to_workspace(
        &self,
        session_root: &Path,
        path: &Path,
    ) -> Result<bool> {
        let canonical_root = dunce::canonicalize(session_root).with_context(|| {
            format!(
                "canonicalize isolated Claude session root {}",
                session_root.display()
            )
        })?;
        let canonical_path = dunce::canonicalize(path)
            .with_context(|| format!("canonicalize Claude transcript {}", path.display()))?;
        anyhow::ensure!(
            canonical_path.starts_with(&canonical_root),
            "Claude transcript escaped isolated projects root: transcript={} root={}",
            canonical_path.display(),
            canonical_root.display()
        );
        let expected_session_id = path.file_stem().and_then(|name| name.to_str());
        let Some(expected_session_id) = expected_session_id else {
            return Ok(false);
        };
        if uuid::Uuid::parse_str(expected_session_id).is_err() {
            return Ok(false);
        }
        let canonical_workspace = dunce::canonicalize(&self.working_dir).with_context(|| {
            format!(
                "canonicalize Claude workspace {} for transcript ownership",
                self.working_dir.display()
            )
        })?;
        let Some(mut transcript) = open_isolated_regular_file(path)? else {
            return Ok(false);
        };
        let canonical_path_after_open = dunce::canonicalize(path)
            .with_context(|| format!("recanonicalize Claude transcript {}", path.display()))?;
        anyhow::ensure!(
            canonical_path_after_open == canonical_path,
            "Claude transcript changed while it was opened: {}",
            path.display()
        );
        let mut contents = String::new();
        transcript
            .read_to_string(&mut contents)
            .with_context(|| format!("read Claude transcript {}", canonical_path.display()))?;
        for line in contents.lines() {
            let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
                // Claude appends live JSONL. A partially written trailing record
                // is not ownership evidence; a later polling pass will retry.
                continue;
            };
            let session_matches = record.get("sessionId").and_then(serde_json::Value::as_str)
                == Some(expected_session_id);
            let cwd_matches = record
                .get("cwd")
                .and_then(serde_json::Value::as_str)
                .and_then(|cwd| dunce::canonicalize(Path::new(cwd)).ok())
                .is_some_and(|cwd| cwd == canonical_workspace);
            let semantic_record = matches!(
                record.get("type").and_then(serde_json::Value::as_str),
                Some("user" | "assistant")
            );
            let main_session =
                record.get("isSidechain").and_then(serde_json::Value::as_bool) == Some(false);
            if session_matches && cwd_matches && semantic_record && main_session {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Check if a file path matches the expected session file pattern for this agent.
    fn matches_session_file_pattern(&self, path: &Path) -> bool {
        let file_name = path.file_name().map(|s| s.to_string_lossy()).unwrap_or_default();

        match self.agent_type {
            AgentType::OpenCode => {
                // Current OpenCode stores live session data in SQLite. The
                // OpenCodeSessionWatcher detects the SQLite format from the
                // `.db` extension and reads message/part rows directly.
                //
                // Keep the older 1.1.x metadata-file pattern for compatibility
                // with older locally-pinned OpenCode builds.
                matches!(file_name.as_ref(), "opencode.db" | "opencode-stable.db")
                    || (file_name.starts_with("ses_") && file_name.ends_with(".json"))
            }
            AgentType::ClaudeCode => {
                // ClaudeCode: *.jsonl
                file_name.ends_with(".jsonl")
            }
            AgentType::Codex => {
                // Codex 0.128 writes rollout files named
                // `rollout-<timestamp>-<uuid>.jsonl` under
                // `$CODEX_HOME/sessions/YYYY/MM/DD/`. Older codex builds used the
                // `<id>.rollout.jsonl` suffix; accept both.
                (file_name.starts_with("rollout-") && file_name.ends_with(".jsonl"))
                    || file_name.ends_with(".rollout.jsonl")
            }
            AgentType::Goose => {
                // Goose 1.28 writes one shared SQLite/WAL store. Retain the
                // per-session JSONL importer surface for older installations.
                file_name == GOOSE_SESSIONS_DB_FILE || file_name.ends_with(".jsonl")
            }
            AgentType::Grok => {
                // Grok: chat_history.jsonl under ~/.grok/sessions/<encoded-cwd>/<uuid>/
                file_name == "chat_history.jsonl"
            }
            AgentType::Gemini => {
                // Gemini CLI 0.40.x writes resumable main chats as
                // `session-<minute timestamp>-<UUID prefix>.jsonl`. Registry,
                // checkpoint, and project-marker JSON must never become watcher
                // inputs.
                file_name.starts_with("session-") && file_name.ends_with(".jsonl")
            }
            AgentType::Qwen => file_name == format!("{}.jsonl", self.qwen_session_id),
            AgentType::Copilot => {
                // Copilot 1.0.40's authoritative semantic stream is the exact
                // per-session `events.jsonl`. `workspace.yaml`, checkpoints,
                // and session.db contain metadata or task state and must never
                // win newest-file selection over the conversation log.
                file_name == "events.jsonl"
            }
            AgentType::Amp => {
                // Amp caches threads under ~/.local/share/amp/threads/T-*.json.
                // The RA-Amp round-trip proves the flow via the authoritative
                // filesystem effect (the leased tool's marker) + the recorder's
                // .ahr, not via session-file watching, so this pattern is
                // best-effort (the auto-answer path treats a missing watcher as
                // non-fatal).
                file_name.starts_with("T-") && file_name.ends_with(".json")
            }
            AgentType::Cursor => {
                // Cursor caches chats under ~/.cursor. The RA-Cursor round-trip
                // proves the flow via the recorder's .ahr (approval rendered +
                // answered) + the leased shell tool's marker, not via session-file
                // watching, so this pattern is best-effort (a missing watcher is
                // non-fatal under native-TUI auto-answer).
                file_name.ends_with(".jsonl") || file_name.ends_with(".json")
            }
            // Both transcripts match; discovery then reads the full one when
            // both exist (`preferred_transcript_in_logs_dir`).
            AgentType::AntiGravity => {
                ah_agents::agy_session::source::is_transcript_file_name(&file_name)
            }
            // ZCode keeps every session of its home in one SQLite store.
            AgentType::Zcode => file_name == "db.sqlite",
            AgentType::MinimaxCode => file_name == "messages.jsonl",
            AgentType::MockAgent => false,
        }
    }

    /// Get the expected session directory for the agent.
    ///
    /// This method returns the directory where the agent stores its session files.
    /// The actual session file names are generated by the agent and typically include
    /// a session ID or timestamp.
    ///
    /// # Session Directory Locations
    ///
    /// - OpenCode current SQLite: `~/.local/share/opencode/opencode.db`
    /// - OpenCode stable-channel SQLite: `~/.local/share/opencode/opencode-stable.db`
    /// - OpenCode 1.1.x: `~/.local/share/opencode/storage/session/` (multi-directory structure)
    /// - ClaudeCode: `~/.claude/projects/<encoded-path>/`
    /// - Codex: `~/.codex/sessions/YYYY/MM/DD/`
    /// - Goose: isolated `<working-dir>/.local/share/goose/sessions/` on unix
    ///   (platform-equivalent path on Windows)
    ///
    /// # OpenCode 1.1.x Storage Format
    ///
    /// OpenCode 1.1.x changed its storage format significantly:
    /// - Sessions: `storage/session/{projectID}/ses_*.json` (metadata only)
    /// - Messages: `storage/message/{sessionID}/msg_*.json`
    /// - Parts: `storage/part/{messageID}/prt_*.json` (actual content)
    ///
    /// The session files now only contain metadata, not message content.
    /// For a "global" project (no specific working directory), sessions go to
    /// `storage/session/global/`.
    ///
    /// See `crates/ah-agents/src/session_watchers/mod.rs` for session file patterns.
    fn get_session_directory(&self) -> Result<PathBuf> {
        let path = match self.agent_type {
            AgentType::OpenCode => self.working_dir.join(".local/share/opencode"),
            AgentType::ClaudeCode => {
                // Claude Code: $CLAUDE_CONFIG_DIR/projects/<encoded-path>/<session-id>.jsonl.
                // The current client owns the project-directory encoding, which
                // has changed across releases. Search only the recursively bounded,
                // link-resistant projects root exported by `native_claude_launch`,
                // then require transcript UUID/canonical-cwd ownership records.
                dunce::canonicalize(&self.working_dir)
                    .with_context(|| {
                        format!(
                            "canonicalize Claude session workspace {}",
                            self.working_dir.display()
                        )
                    })?
                    .join(".claude/projects")
            }
            AgentType::Codex => {
                // Codex: $CODEX_HOME/sessions/YYYY/MM/DD/rollout-*.jsonl.
                // Both the PTY launch (`build_agent_command`) and the recorder
                // command string set `CODEX_HOME=<working_dir>/.codex` (and
                // `HOME=<working_dir>`) so each test is isolated, so we must look
                // under the per-test working dir — NOT the harness process's real
                // $HOME. Search recursively instead of predicting the calendar
                // directory: Codex uses local date components while rollout
                // metadata timestamps are UTC, so UTC-derived discovery fails
                // around local midnight.
                // `dunce::canonicalize`, NOT `Path::canonicalize`, exactly as the
                // Claude and Gemini arms above/below do: on Windows the std call
                // returns the `\\?\C:\...` VERBATIM spelling, which no agent ever
                // writes, so the discovery root never matched what Codex created.
                dunce::canonicalize(&self.working_dir)
                    .with_context(|| {
                        format!(
                            "canonicalize Codex session workspace {}",
                            self.working_dir.display()
                        )
                    })?
                    .join(".codex/sessions")
            }
            AgentType::Goose => {
                // Goose's session directory is PLATFORM-SPECIFIC (XDG on unix,
                // `%APPDATA%\Block\goose\data\sessions` on Windows) — derive it
                // from the single shared helper the launcher and the recorder
                // watch roots use. See `ah_core::agent_paths`.
                goose_sessions_dir_under_path_root(&goose_isolated_path_root(&self.working_dir))
            }
            AgentType::Grok => {
                // Grok: ~/.grok/sessions/<url-encoded-cwd>/<session-uuid>/
                let encoded_cwd = url_encode_absolute_path(&self.working_dir);
                self.working_dir.join(".grok/sessions").join(encoded_cwd)
            }
            AgentType::Gemini => {
                // The registry maps this canonical workspace to exactly one
                // project slug beneath the isolated root. Discovery resolves and
                // verifies that mapping instead of recursively scanning all state.
                dunce::canonicalize(&self.working_dir)
                    .with_context(|| {
                        format!(
                            "canonicalize Gemini session workspace {}",
                            self.working_dir.display()
                        )
                    })?
                    .join(".gemini/tmp")
            }
            AgentType::Qwen => self
                .qwen_session_file_path()?
                .parent()
                .context("Qwen session path omitted chats directory")?
                .to_path_buf(),
            AgentType::Copilot => {
                // Copilot stores per-session state under
                // ~/.copilot/session-state/<session-uuid>/ (HOME = per-test
                // working_dir). find_newest_session_file searches child dirs
                // under this root for the authoritative events.jsonl stream.
                self.working_dir.join(".copilot/session-state")
            }
            AgentType::Amp => {
                // Amp caches threads under ~/.local/share/amp/threads/ (data root
                // set via AMP_HOME/HOME = per-test working_dir). The RA-Amp
                // continuation proof is the leased tool's marker + the recorder's
                // .ahr, not the thread cache, so this is a best-effort location and a
                // missing watcher is non-fatal under native-TUI auto-answer.
                self.working_dir.join(".local/share/amp/threads")
            }
            AgentType::Cursor => {
                // Cursor stores its chat state under ~/.cursor (HOME = per-test
                // working_dir). The RA-Cursor continuation proof is the leased shell
                // tool's marker + the recorder's .ahr, not the chat cache, so this is
                // a best-effort location and a missing watcher is non-fatal under
                // native-TUI auto-answer.
                self.working_dir.join(".cursor")
            }
            AgentType::AntiGravity => {
                self.working_dir.join(".ah-home/agents/agy/.gemini/antigravity-cli/brain")
            }
            // `<data root>/.zcode/cli/db/db.sqlite`.
            AgentType::Zcode => self.working_dir.join(ZCODE_HOME_DIR).join(".zcode/cli/db"),
            // MiniMax Code: <data-dir>/v2/sessions/<YYYY>/<MM>/<DD>/<time>-session_<b64>/
            // (`ah_agents::session_watchers::minimax_code`).
            AgentType::MinimaxCode => self.working_dir.join(".minimax/v2/sessions"),
            AgentType::MockAgent => {
                anyhow::bail!("MockAgent does not have a session directory");
            }
        };

        Ok(path)
    }

    fn opencode_xdg_env(&self) -> Vec<(String, String)> {
        vec![
            (
                "XDG_CONFIG_HOME".to_string(),
                self.working_dir.join(".config").to_string_lossy().to_string(),
            ),
            (
                "XDG_DATA_HOME".to_string(),
                self.working_dir.join(".local/share").to_string_lossy().to_string(),
            ),
            (
                "XDG_STATE_HOME".to_string(),
                self.working_dir.join(".local/state").to_string_lossy().to_string(),
            ),
        ]
    }

    /// Send input to the agent via PTY (or via command for OpenCode).
    ///
    /// For most agents, this sends text through the PTY. For OpenCode, we use
    /// the `opencode run` command which is more reliable than PTY input to the TUI.
    ///
    /// # Recorder Mode
    ///
    /// When using the recorder wrapper, input is injected via the IPC socket
    /// instead of directly through the PTY.
    fn send_pty_input(&self, input: &str) -> Result<()> {
        anyhow::ensure!(
            !matches!(self.agent_type, AgentType::Gemini | AgentType::Qwen),
            "Gemini/Qwen input must use the rendered bracketed-paste commit gate"
        );

        // If using recorder, inject input via IPC
        if self.use_recorder {
            return self.send_recorder_input(input);
        }

        // OpenCode: Use `opencode run` command instead of PTY input
        // The TUI mode has complex input handling that's unreliable for automated testing
        if matches!(self.agent_type, AgentType::OpenCode) {
            return self.send_opencode_run_command(input);
        }

        if matches!(self.agent_type, AgentType::Grok) {
            return self.send_grok_prompt_command(input);
        }

        let mut writer_guard = self.pty_writer.lock().unwrap();
        if let Some(ref mut writer) = *writer_guard {
            if matches!(
                self.agent_type,
                AgentType::Codex | AgentType::ClaudeCode | AgentType::Copilot
            ) {
                // Current Codex, Claude, and Copilot composers distinguish
                // Ctrl+J (LF) from terminal Enter (CR). LF inserts a composer
                // newline without sending an HTTP request; CR submits the turn.
                // Flush the text as one input event, let the composer render
                // it, then deliver Enter as a distinct key event. A live
                // 0.144.1 run showed that batching text and CR into the same
                // flush leaves the prompt parked in the multiline composer;
                // this mirrors the recorder's established split injection.
                //
                // Goose used to be in this list with a blind 500 ms gap between
                // the text and the CR. It no longer reaches here: every Goose
                // path now either types through the rendered-composer gate
                // (`send_screen_gated_prompt`, which performs the same split
                // write but waits for the ECHO instead of guessing) or, for
                // RA-Goose, delivers the prompt as a launch argument.
                write_all_pty(
                    writer.as_mut(),
                    input.as_bytes(),
                    &format!("Failed to write {:?} prompt to PTY", self.agent_type),
                )?;
                flush_pty(
                    writer.as_mut(),
                    &format!("Failed to flush {:?} prompt text to PTY", self.agent_type),
                )?;
                std::thread::sleep(Duration::from_millis(500));
                write_all_pty(
                    writer.as_mut(),
                    b"\r",
                    &format!("Failed to submit {:?} prompt to PTY", self.agent_type),
                )?;
            } else {
                // Preserve the established input convention for other agents;
                // their native composers are outside these evidenced
                // composer-specific fixes.
                let mut line = input.as_bytes().to_vec();
                line.push(b'\n');
                write_all_pty(writer.as_mut(), &line, "Failed to write to PTY")?;
            }
            flush_pty(writer.as_mut(), "Failed to flush PTY")?;
            debug!("Sent input to PTY: {}", input);
            Ok(())
        } else {
            anyhow::bail!("PTY writer not available");
        }
    }

    fn terminal_prompt_text(input: &str) -> Result<Vec<u8>> {
        anyhow::ensure!(
            input.chars().all(|character| !character.is_control()),
            "native Ink prompt contains a terminal control character"
        );
        Ok(input.as_bytes().to_vec())
    }

    fn ink_bracketed_paste(input: &str) -> Result<Vec<u8>> {
        let input = Self::terminal_prompt_text(input)?;
        let mut bytes = Vec::with_capacity(input.len() + 12);
        bytes.extend_from_slice(b"\x1b[200~");
        bytes.extend_from_slice(&input);
        bytes.extend_from_slice(b"\x1b[201~");
        Ok(bytes)
    }

    fn ink_prompt_input(agent_type: AgentType, input: &str) -> Result<Vec<u8>> {
        anyhow::ensure!(
            matches!(agent_type, AgentType::Gemini | AgentType::Qwen),
            "Ink prompt input is unsupported for {:?}",
            agent_type
        );
        Self::ink_bracketed_paste(input)
    }

    fn write_ink_input_bytes(&self, input: &[u8], action: &str) -> Result<()> {
        anyhow::ensure!(
            matches!(self.agent_type, AgentType::Gemini | AgentType::Qwen),
            "Ink input is unsupported for {:?}",
            self.agent_type
        );
        let label = if matches!(self.agent_type, AgentType::Qwen) {
            "Qwen"
        } else {
            "Gemini"
        };
        if self.use_recorder {
            self.inject_bytes_via_recorder(input.to_vec())?;
            debug!("Sent {label} {action} via recorder");
            return Ok(());
        }

        let mut writer_guard = self.pty_writer.lock().unwrap();
        let writer = writer_guard
            .as_mut()
            .with_context(|| format!("{label} PTY writer not available"))?;
        write_all_pty(
            writer.as_mut(),
            input,
            &format!("Failed to write {label} {action} to PTY"),
        )?;
        flush_pty(
            writer.as_mut(),
            &format!("Failed to flush {label} {action}"),
        )?;
        debug!("Sent {label} {action} to direct PTY");
        Ok(())
    }

    fn write_ink_prompt_paste(&self, input: &str) -> Result<()> {
        let paste = Self::ink_prompt_input(self.agent_type, input)?;
        self.write_ink_input_bytes(&paste, "bracketed prompt paste")
    }

    fn write_gemini_paste_ack_suffix(&self) -> Result<()> {
        anyhow::ensure!(
            matches!(self.agent_type, AgentType::Gemini),
            "paste acknowledgement is only supported for Gemini"
        );
        self.write_ink_input_bytes(GEMINI_PASTE_ACK_SUFFIX.as_bytes(), "paste acknowledgement")
    }

    fn erase_gemini_paste_ack_suffix(&self) -> Result<()> {
        anyhow::ensure!(
            matches!(self.agent_type, AgentType::Gemini),
            "paste acknowledgement is only supported for Gemini"
        );
        self.write_ink_input_bytes(INK_BACKSPACE, "paste acknowledgement backspace")
    }

    fn submit_ink_prompt(&self) -> Result<()> {
        self.write_ink_input_bytes(b"\r", "terminal Enter")
    }

    fn gemini_acknowledged_prompt(input: &str) -> String {
        let mut acknowledged = String::with_capacity(input.len() + GEMINI_PASTE_ACK_SUFFIX.len());
        acknowledged.push_str(input);
        acknowledged.push_str(GEMINI_PASTE_ACK_SUFFIX);
        acknowledged
    }

    fn ink_paste_ack_guard(agent_type: AgentType) -> Duration {
        if matches!(agent_type, AgentType::Gemini) {
            GEMINI_PASTE_ACK_GUARD
        } else {
            Duration::ZERO
        }
    }

    fn ink_submit_guard(agent_type: AgentType) -> Duration {
        if matches!(agent_type, AgentType::Gemini) {
            GEMINI_TYPED_SUBMIT_GUARD
        } else {
            Duration::ZERO
        }
    }

    async fn wait_for_ink_prompt_render(
        &self,
        label: &str,
        visible: &str,
        absent: Option<&str>,
        deadline: Instant,
        phase: &str,
    ) -> Result<()> {
        loop {
            let screen = self.current_terminal_screen_text().unwrap_or_default();
            let visible_now = Self::rendered_prompt_visible(&screen, visible);
            let absent_now =
                absent.map(|text| !Self::rendered_prompt_visible(&screen, text)).unwrap_or(true);
            if visible_now && absent_now {
                return Ok(());
            }
            self.ensure_ink_runtime_alive(phase).await?;
            if Instant::now() >= deadline {
                anyhow::bail!(
                    "{label} did not render its {phase} within 15s; latest screen:\n{screen}"
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn acknowledge_gemini_paste(&self, input: &str, deadline: Instant) -> Result<()> {
        let guard = Self::ink_paste_ack_guard(self.agent_type);
        tokio::time::sleep(guard).await;
        self.ensure_ink_runtime_alive("after its unsafe-paste quarantine").await?;
        let screen = self.current_terminal_screen_text().unwrap_or_default();
        anyhow::ensure!(
            Self::rendered_prompt_visible(&screen, input),
            "Gemini changed its composer during the unsafe-paste quarantine; latest screen:\n{screen}"
        );

        let acknowledged = Self::gemini_acknowledged_prompt(input);
        self.write_gemini_paste_ack_suffix()?;
        self.wait_for_ink_prompt_render(
            "Gemini",
            &acknowledged,
            None,
            deadline,
            "paste acknowledgement suffix",
        )
        .await?;
        self.erase_gemini_paste_ack_suffix()?;
        self.wait_for_ink_prompt_render(
            "Gemini",
            input,
            Some(&acknowledged),
            deadline,
            "restored prompt after paste acknowledgement",
        )
        .await?;
        Ok(())
    }

    /// Resolve the scenario's native mode-transition events
    /// (`enterPlanMode` / `enterMode`, Agent-Capability-Model CM0) against the
    /// agent this harness is driving, returning the native entry mechanisms to
    /// execute (in timeline order) BEFORE the scripted turn.
    ///
    /// Each event's agent-restriction metadata is resolved through the capability
    /// model ([`EnterModeData::dispatch`]): an agent that matches AND offers the
    /// mode yields its native entry mechanism; an agent that does not match the
    /// restriction or genuinely lacks the mode is a benign SKIP (no-op); an agent
    /// that should have the mode but has no known entry is a hard failure.
    fn resolved_native_mode_entries(
        &self,
    ) -> Result<Vec<ah_scenario_format::agent_question::ModeEntryMechanism>> {
        use ah_scenario_format::{EnterModeDispatch, TimelineEvent};

        let Some((agent, version)) = self.agent_type.registry_agent() else {
            return Ok(Vec::new());
        };

        let mut mechanisms = Vec::new();
        for tagged in &self.scenario.timeline {
            let (data, is_plan_sugar) = match &tagged.event {
                TimelineEvent::EnterPlanMode {
                    enter_plan_mode, ..
                } => (enter_plan_mode, true),
                TimelineEvent::EnterMode { enter_mode, .. } => (enter_mode, false),
                _ => continue,
            };
            match data.dispatch(is_plan_sugar, agent, Some(version)) {
                EnterModeDispatch::Drive { mode_id, mechanism } => {
                    info!(
                        "native-TUI mode entry (CM0): driving {:?} into `{}` via {:?}",
                        self.agent_type, mode_id, mechanism
                    );
                    mechanisms.push(mechanism);
                }
                EnterModeDispatch::Skip { reason } => {
                    info!(
                        "native-TUI mode entry (CM0) skipped for {:?}: {}",
                        self.agent_type, reason
                    );
                }
                EnterModeDispatch::Fail { reason } => {
                    anyhow::bail!(
                        "native-TUI mode entry (CM0) failed for {:?}: {}",
                        self.agent_type,
                        reason
                    );
                }
            }
        }
        Ok(mechanisms)
    }

    /// Resolve the scenario's native mode-transition events and return only the
    /// [`ModeEntryMechanism::LaunchFlag`] entries, split into the argv tokens to
    /// append to the agent's launch command line (Agent-Capability-Model CM0).
    ///
    /// A `LaunchFlag` mode-entry (e.g. Codex's
    /// `-c features.default_mode_request_user_input=true`) is applied when
    /// SPAWNING the agent — NOT injected into the running PTY like a
    /// `SlashCommand`/`KeyChord`. This is called by the command builders so the
    /// flag is present on the process argv from the start.
    fn resolved_launch_flag_args(&self) -> Vec<String> {
        use ah_scenario_format::agent_question::ModeEntryMechanism;
        let mechanisms = match self.resolved_native_mode_entries() {
            Ok(m) => m,
            Err(_) => return Vec::new(),
        };
        let mut args = Vec::new();
        for mechanism in mechanisms {
            if let ModeEntryMechanism::LaunchFlag(flag) = mechanism {
                // A launch flag may carry multiple whitespace-separated argv
                // tokens (e.g. `-c key=value`); split them so the caller can add
                // each as a distinct argument.
                args.extend(flag.split_whitespace().map(str::to_string));
            }
        }
        args
    }

    /// Execute a resolved native mode-entry mechanism by injecting it into the
    /// agent's PTY (Agent-Capability-Model CM0 playback in the native-TUI path).
    ///
    /// Only `SlashCommand`/`KeyChord`/`AcpSetMode` are handled here; a
    /// `LaunchFlag` mechanism is applied at agent-spawn time (see
    /// [`Self::resolved_launch_flag_args`]) and is a no-op during PTY playback.
    async fn inject_mode_entry(
        &self,
        mechanism: &ah_scenario_format::agent_question::ModeEntryMechanism,
    ) -> Result<()> {
        use ah_scenario_format::agent_question::ModeEntryMechanism;
        match mechanism {
            // Type the slash command into the composer, followed by Enter
            // (send_pty_input / recorder inject append the newline).
            ModeEntryMechanism::SlashCommand(cmd) => {
                info!("injecting native mode-entry slash command: {}", cmd);
                if matches!(self.agent_type, AgentType::Gemini | AgentType::Qwen) {
                    self.wait_for_native_composer().await?;
                    self.send_ink_prompt(cmd).await
                } else {
                    self.send_pty_input(cmd)
                }
            }
            // Raw key-chord escape sequence (e.g. Shift+Tab) — inject verbatim.
            ModeEntryMechanism::KeyChord(bytes) => {
                let seq = String::from_utf8_lossy(bytes).to_string();
                info!(
                    "injecting native mode-entry key chord ({} bytes)",
                    bytes.len()
                );
                self.send_recorder_input_raw(&seq)
            }
            // A launch flag is applied at spawn time (resolved_launch_flag_args),
            // not injected mid-session — a no-op during PTY playback.
            ModeEntryMechanism::LaunchFlag(flag) => {
                debug!(
                    "native mode-entry launch flag {:?} already applied at agent spawn; \
                     nothing to inject at playback time",
                    flag
                );
                Ok(())
            }
            // ACP set_mode has no native-TUI analogue.
            ModeEntryMechanism::AcpSetMode(mode) => {
                warn!(
                    "native mode-entry via ACP set_mode ({:?}) is not applicable to the \
                     native-TUI path; ignoring",
                    mode
                );
                Ok(())
            }
        }
    }

    /// Inject raw bytes (no trailing newline) into the agent's PTY via the
    /// recorder session socket (or the direct PTY writer when not using the
    /// recorder).
    fn send_recorder_input_raw(&self, input: &str) -> Result<()> {
        if self.use_recorder {
            return self.inject_bytes_via_recorder(input.as_bytes().to_vec());
        }
        let mut writer_guard = self.pty_writer.lock().unwrap();
        if let Some(ref mut writer) = *writer_guard {
            writer.write_all(input.as_bytes()).context("Failed to write raw PTY input")?;
            writer.flush().context("Failed to flush PTY")?;
            Ok(())
        } else {
            anyhow::bail!("PTY writer not available for raw injection");
        }
    }

    /// Send a prompt to the agent via the recorder's session socket, then submit
    /// it with a SEPARATE Enter keystroke after a short pause.
    ///
    /// This injects through the current `ah agent record` wire protocol (a
    /// length-prefixed SSZ `TaskManagerMessage::InjectInput` frame written to the
    /// recorder's `--session-socket`, forwarded to the agent's PTY). The text and
    /// the submit key are sent as TWO separate injections — mirroring the
    /// recorder's own `--initial-input` handling (`split_initial_input_submit` in
    /// record.rs). A native TUI composer (e.g. codex) treats a single paste that
    /// ends in a newline as a literal newline in the composer rather than a turn
    /// submit; only a distinct Enter (`\r`) keystroke after the text has settled
    /// actually submits the turn. It blocks until both injections complete.
    fn send_recorder_input(&self, input: &str) -> Result<()> {
        debug!("Sending input via recorder session socket: {}", input);
        // 1) the prompt text (no trailing newline)
        self.inject_bytes_via_recorder(input.as_bytes().to_vec())?;
        // 2) let the composer render the pasted text, then submit with Enter
        std::thread::sleep(Duration::from_millis(500));
        self.inject_bytes_via_recorder(vec![b'\r'])?;
        debug!("Sent input + submit via recorder: {}", input);
        Ok(())
    }

    /// Inject raw bytes into the wrapped agent's PTY through the recorder's
    /// `--session-socket`, using the current length-prefixed SSZ
    /// `TaskManagerMessage::InjectInput` protocol.
    ///
    /// `send_pty_input` (and thus this method) is called from a SYNC context that
    /// may already be running inside the test's tokio runtime, so we must not
    /// `block_on` the current runtime thread (that panics with "Cannot start a
    /// runtime from within a runtime"). We resolve the socket path, then perform
    /// the connect+write on a DEDICATED OS thread with its own current-thread
    /// runtime, joining for the result — safe regardless of the caller's runtime
    /// flavor.
    fn inject_bytes_via_recorder(&self, bytes: Vec<u8>) -> Result<()> {
        let (socket_path, recorder_output_hint) = {
            let guard = self.recorder.lock().unwrap();
            let recorder = guard.as_ref().context("Recorder not available")?;
            (
                recorder.session_socket().to_path_buf(),
                recorder.output_log_hint(),
            )
        };
        let frame = ah_core::task_manager_wire::TaskManagerMessage::InjectInput(bytes);

        std::thread::spawn(move || -> Result<()> {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .context("build recorder-inject runtime")?;
            rt.block_on(send_recorder_command(
                &socket_path,
                &recorder_output_hint,
                frame,
                "InjectInput",
            ))
        })
        .join()
        .map_err(|_| anyhow::anyhow!("recorder-inject thread panicked"))?
    }

    /// Deliver a human answer (Agent-Question-Automation M14 human path) to the
    /// currently PARKED native-TUI question, through the recorder's
    /// `--session-socket` via `TaskManagerMessage::DeliverQuestionAnswer`. The
    /// recorder routes it to the native-TUI question pipe's `deliver_answer`
    /// (recognize → drive → confirm), so `answer` is the option LABEL (e.g.
    /// `"JWT"`), not keystrokes. Requires recorder mode (`native_tui_auto_answer`
    /// OFF so the pipe parks for a human).
    ///
    /// This is `async` (unlike the sync `inject_bytes_via_recorder`) so the whole
    /// delivery is cancellable at await points by an enclosing `tokio::time::timeout`
    /// — a blocking `thread::join` here would be un-cancellable and could hang the
    /// test under host load if the socket connect/drain stalled.
    pub async fn deliver_human_answer(&self, answer: &str) -> Result<()> {
        let (socket_path, recorder_output_hint) = {
            let guard = self.recorder.lock().unwrap();
            let recorder = guard.as_ref().context("Recorder not available")?;
            (
                recorder.session_socket().to_path_buf(),
                recorder.output_log_hint(),
            )
        };
        send_recorder_command(
            &socket_path,
            &recorder_output_hint,
            ah_core::task_manager_wire::TaskManagerMessage::DeliverQuestionAnswer(
                answer.as_bytes().to_vec(),
            ),
            "DeliverQuestionAnswer",
        )
        .await
    }

    /// Reconstruct the recorder's current terminal screen and run the same
    /// production recognizer used by the live question pipe. A live recording
    /// can temporarily end in a partial block, so callers retry read errors until
    /// their operation deadline rather than treating one partial read as absence.
    fn current_recorded_question(
        &self,
    ) -> Result<Option<ah_scenario_format::agent_question::tui::RecognizedQuestion>> {
        use ah_agents::native_tui_question::{ScreenSize, recognize_from_bytes};

        let ahr_path = self
            .ahr_output_file
            .as_deref()
            .context("native-TUI question flow has no AHR output path")?;
        let (question_agent, _) = self
            .agent_type
            .registry_agent()
            .context("native-TUI agent has no question recognizer identity")?;
        let mut reader = ah_recorder::AhrReader::new(ahr_path)
            .with_context(|| format!("open live recording {}", ahr_path.display()))?;
        let events = reader
            .read_all_events()
            .with_context(|| format!("read live recording {}", ahr_path.display()))?;
        let mut terminal_bytes = Vec::new();
        let mut size = ScreenSize::default();
        for event in events {
            match event {
                ah_recorder::AhrEvent::Resize { cols, rows, .. } => {
                    size = ScreenSize::new(cols, rows);
                }
                ah_recorder::AhrEvent::Data { data, .. } => terminal_bytes.extend(data),
                _ => {}
            }
        }
        if terminal_bytes.is_empty() {
            return Ok(None);
        }
        Ok(recognize_from_bytes(question_agent, &terminal_bytes, size))
    }

    /// Build the single-turn `opencode run <prompt>` command.
    ///
    /// Kept separate from [`Self::send_opencode_run_command`] so the launch
    /// contract — isolated workspace, hermetic config/XDG roots — is assertable
    /// without spawning a real agent.
    fn build_opencode_run_command(&self, prompt: &str) -> Result<std::process::Command> {
        use std::process::Command;

        // Get the config file path that was generated in spawn_agent_pty
        let config_path = self
            .opencode_config_path
            .lock()
            .unwrap()
            .clone()
            .context("OpenCode config path not set - was spawn_agent_pty called?")?;

        // Resolve via PATHEXT-aware `which::which` so the Windows DIY `.cmd`
        // shim is found. `Command::new("opencode-local")` alone fails on
        // Windows because std doesn't traverse PATHEXT.
        let opencode_path = crate::agent_types::AgentType::OpenCode
            .resolve_binary()
            .context("opencode-local not on PATH")?;
        let mut cmd = Command::new(opencode_path);
        // `--print-logs` makes opencode emit its own service log (config
        // resolution, instance/project directory, provider selection, session
        // and snapshot lifecycle) onto stderr, which the harness persists. This
        // path has no PTY and therefore no recorder `.ahr`, so that log is the
        // only first-hand account of what the agent did; the ACP launch command
        // (`config_gen::opencode_acp_launch_command`) passes it for the same
        // reason.
        cmd.arg("run").arg("--print-logs").arg(prompt);
        apply_isolated_working_dir(&mut cmd, &self.working_dir);
        // `opencode run` reads stdin to EOF whenever stdin is not a TTY, to
        // support `echo prompt | opencode run`. Inheriting the harness's stdin
        // hands it a non-TTY pipe whose write end never closes, so the read
        // never sees EOF and opencode wedges right after `init` — verified
        // first-hand against the real 1.15.4 binary. Give it an immediate-EOF
        // stdin instead, mirroring the production launcher (which sets stdin
        // explicitly rather than inheriting) and the same fix already applied to
        // the resume-from-AHR OpenCode cells.
        cmd.stdin(std::process::Stdio::null());
        cmd.env("HOME", &self.working_dir);
        for (key, value) in config_gen::opencode_test_env(&config_path) {
            cmd.env(key, value);
        }
        for (key, value) in self.opencode_xdg_env() {
            cmd.env(key, value);
        }
        Ok(cmd)
    }

    /// Send a prompt to OpenCode using the `run` command.
    ///
    /// This spawns `opencode run <prompt>` as a subprocess, which is more reliable
    /// than trying to send input through the TUI's PTY interface. The `run` command
    /// still creates session files that we can watch for events.
    fn send_opencode_run_command(&self, prompt: &str) -> Result<()> {
        info!("Sending prompt via opencode run: {}", prompt);

        let config_path = self
            .opencode_config_path
            .lock()
            .unwrap()
            .clone()
            .context("OpenCode config path not set - was spawn_agent_pty called?")?;
        let mut cmd = self.build_opencode_run_command(prompt)?;

        // Persist opencode's own stdout/stderr instead of dropping them into
        // pipes nobody drains. See `opencode_run_output_log_paths` for why both
        // halves of that matter (diagnosability, and not wedging the child on a
        // full pipe buffer).
        let (stdout_log_path, stderr_log_path) = opencode_run_output_log_paths()?;
        let stdout_log = std::fs::File::create(&stdout_log_path).with_context(|| {
            format!(
                "create opencode run stdout log {}",
                stdout_log_path.display()
            )
        })?;
        let stderr_log = std::fs::File::create(&stderr_log_path).with_context(|| {
            format!(
                "create opencode run stderr log {}",
                stderr_log_path.display()
            )
        })?;

        info!(
            "Spawning: opencode-local run '{}' with config {} (stdout log {}; stderr log {})",
            prompt,
            config_path.display(),
            stdout_log_path.display(),
            stderr_log_path.display()
        );

        // Spawn and wait for completion in the background
        // The session file watcher will capture events
        let child = cmd
            .stdout(std::process::Stdio::from(stdout_log))
            .stderr(std::process::Stdio::from(stderr_log))
            .spawn()
            .context("Failed to spawn opencode run")?;

        *self.opencode_run_logs.lock().unwrap() = Some((stdout_log_path, stderr_log_path));

        let pid = child.id();

        // Store the child process so it can be cleaned up
        // Note: We're not waiting for it to complete here - the session watcher
        // will collect events as they appear
        *self.pty_child.lock().unwrap() = Some(Box::new(WaitableChild::new(child)));

        info!("opencode run command spawned with PID: {}", pid);
        Ok(())
    }

    /// Path to the amp proxy framelog (`AMP_POC_FRAMELOG`) the harness points the
    /// proxy's amp backend at (see `start_proxy`, `AgentType::Amp` branch). Every
    /// thread-actor WS frame amp exchanges with the proxy is appended here as one
    /// JSON line, so the harness can gate on amp's protocol progress first-hand.
    fn amp_framelog_path(&self) -> PathBuf {
        self.working_dir.join("amp-framelog.jsonl")
    }

    fn proxy_request_log_path(&self) -> PathBuf {
        self.working_dir.join(NATIVE_TUI_PROXY_REQUEST_LOG)
    }

    fn proxy_process_log_path(&self) -> PathBuf {
        self.working_dir.join("llm-api-proxy-process.log")
    }

    fn proxy_received_agent_request(&self) -> bool {
        fs::metadata(self.proxy_request_log_path())
            .map(|metadata| metadata.len() > 0)
            .unwrap_or(false)
    }

    /// Count framelog lines whose JSON contains `needle` (a frame `kind`/`method`
    /// substring). Missing/short framelog reads as 0. Used to detect amp's engine
    /// connect (`engine-init`) and the user-message submit (`client_append_user_msg`).
    fn amp_framelog_contains(&self, needle: &str) -> bool {
        std::fs::read_to_string(self.amp_framelog_path())
            .map(|s| s.lines().any(|l| l.contains(needle)))
            .unwrap_or(false)
    }

    /// Reconstruct the CURRENT vt100 screen text from the recorder's live `.ahr`
    /// file (the recorder writes `Data`/`Resize` records incrementally as the
    /// wrapped agent paints its PTY). Returns the screen as plain text so the
    /// harness can gate injection on WHAT AMP ACTUALLY RENDERED (a SCREEN gate),
    /// mirroring `drive_amp.py`'s "wait until the composer is visible" gate rather
    /// than a protocol-only (framelog) gate. Empty/absent `.ahr` reads as `None`.
    fn terminal_screen_text(
        bytes: &[u8],
        size: ah_agents::native_tui_question::ScreenSize,
    ) -> Option<String> {
        use ah_agents::native_tui_question::screen_from_bytes;

        if bytes.is_empty() {
            return None;
        }
        Some(screen_from_bytes(bytes, size).screen().contents())
    }

    fn recorder_screen_text(&self) -> Option<String> {
        use ah_agents::native_tui_question::ScreenSize;
        let ahr = self.ahr_output_file.as_ref()?;
        let mut reader = ah_recorder::AhrReader::new(ahr).ok()?;
        let events = reader.read_all_events().ok()?;
        let mut acc: Vec<u8> = Vec::new();
        let mut size = ScreenSize::default();
        for event in events {
            match event {
                ah_recorder::AhrEvent::Resize { cols, rows, .. } => {
                    size = ScreenSize::new(cols, rows);
                }
                ah_recorder::AhrEvent::Data { data, .. } => acc.extend_from_slice(&data),
                _ => {}
            }
        }
        Self::terminal_screen_text(&acc, size)
    }

    fn current_terminal_screen_text(&self) -> Option<String> {
        if self.use_recorder {
            self.recorder_screen_text()
        } else {
            self.direct_screen_text()
        }
    }

    fn direct_screen_text(&self) -> Option<String> {
        use ah_agents::native_tui_question::ScreenSize;

        self.drain_pty_output();
        let bytes = self.captured_output_bytes.lock().unwrap().iter().copied().collect::<Vec<_>>();
        Self::terminal_screen_text(&bytes, ScreenSize::new(DEFAULT_COLS, DEFAULT_ROWS))
    }

    fn qwen_composer_ready_on_screen(screen: &str) -> bool {
        let lower = screen.to_ascii_lowercase();
        let approval_mode = if cfg!(windows) {
            "YOLO mode (tab to cycle)"
        } else {
            "YOLO mode (shift + tab to cycle)"
        };
        let rejected = [
            "initializing",
            "how would you like to authenticate",
            "select login method",
            "authentication failed",
            "error authenticating",
            "invalid api key",
            "failed to initialize",
            "trusting a folder",
            "do you trust the files",
            "choose a theme",
            "resuming session",
            "select a session",
            "no sessions found",
            "relaunching",
        ];
        screen.contains(">_ Qwen Code (v")
            && screen.contains(&format!("API Key | {QWEN_NATIVE_SMOKE_MODEL}"))
            && screen.contains("Type your message or @path/to/file")
            && screen.contains(approval_mode)
            && rejected.iter().all(|message| !lower.contains(message))
    }

    fn antigravity_composer_ready_on_screen(screen: &str) -> bool {
        let lower = screen.to_ascii_lowercase();
        lower.contains("antigravity cli")
            && lower.contains("? for shortcuts")
            && !lower.contains("signing in")
    }

    fn antigravity_composer_visible(&self) -> bool {
        self.recorder_screen_text()
            .as_deref()
            .map(Self::antigravity_composer_ready_on_screen)
            .unwrap_or(false)
    }

    fn gemini_composer_ready_on_screen(screen: &str) -> bool {
        let lower = screen.to_ascii_lowercase();
        let rejected = [
            "initializing",
            "how would you like to authenticate",
            "logging in with google",
            "terms of services and privacy notice",
            "trusting a folder allows gemini cli",
            "gemini cli is restarting",
            "resuming session",
            "sign in again to continue",
            "select login method",
            "authentication failed",
            "invalid api key",
            "error when talking to gemini api",
            "failed to initialize",
        ];
        screen.contains("Type your message or @path/to/file")
            && (screen.contains("? for shortcuts") || screen.contains("press tab twice for more"))
            && rejected.iter().all(|message| !lower.contains(message))
    }

    fn rendered_prompt_visible(screen: &str, input: &str) -> bool {
        let compact = |text: &str| {
            text.chars().filter(|character| !character.is_whitespace()).collect::<String>()
        };
        let input = compact(input);
        !input.is_empty() && compact(screen).contains(&input)
    }

    /// Bracket-paste through the agent's validated Ink input path, then submit
    /// only after the current rendered screen proves that Ink committed the
    /// exact text. Gemini additionally performs a rendered suffix/backspace
    /// acknowledgement after its unsafe-paste quarantine; Qwen has no such
    /// quarantine in the pinned client and retains the direct rendered gate.
    async fn send_ink_prompt(&self, input: &str) -> Result<()> {
        let label = if matches!(self.agent_type, AgentType::Qwen) {
            "Qwen"
        } else {
            "Gemini"
        };
        self.write_ink_prompt_paste(input)?;
        let deadline = Instant::now() + Duration::from_secs(15);
        self.wait_for_ink_prompt_render(label, input, None, deadline, "bracketed-paste prompt")
            .await?;

        if matches!(self.agent_type, AgentType::Gemini) {
            self.acknowledge_gemini_paste(input, deadline).await?;
        }

        let submit_guard = Self::ink_submit_guard(self.agent_type);
        if !submit_guard.is_zero() {
            tokio::time::sleep(submit_guard).await;
            self.ensure_ink_runtime_alive("after its restored-prompt submit guard").await?;
            let guarded_screen = self.current_terminal_screen_text().unwrap_or_default();
            anyhow::ensure!(
                Self::rendered_prompt_visible(&guarded_screen, input),
                "{label} changed its composer before the restored prompt became submittable; \
                 latest screen:\n{guarded_screen}"
            );
        }
        self.submit_ink_prompt()
    }

    fn codex_composer_ready_for_model(output: &str, model: &str) -> bool {
        output.contains("OpenAI Codex")
            && output.contains(model)
            && output.contains('›')
            && !output.contains("Do you trust the contents")
            && !output.contains("Shutting down...")
    }

    /// The name Claude Code's banner shows for a model id it knows
    /// (`claude-sonnet-4-5` → `Sonnet 4.5`); an id it does not know (the smoke
    /// `test-model`) is shown as it is.
    fn claude_banner_model_name(model: &str) -> Option<String> {
        let rest = model.strip_prefix("claude-")?;
        let mut parts = rest.split('-');
        let family = parts.next()?;
        if !matches!(family, "opus" | "sonnet" | "haiku") {
            return None;
        }
        let major = parts.next().filter(|p| p.chars().all(|c| c.is_ascii_digit()))?;
        let minor = parts.next().filter(|p| p.len() <= 2 && p.chars().all(|c| c.is_ascii_digit()));
        let mut name = family[..1].to_ascii_uppercase() + &family[1..];
        name.push(' ');
        name.push_str(major);
        if let Some(minor) = minor {
            name.push('.');
            name.push_str(minor);
        }
        Some(name)
    }

    fn claude_composer_ready_for_model(output: &str, model: &str) -> bool {
        let lower = output.to_ascii_lowercase();
        output.contains("Claude")
            && output.contains("Code")
            && (output.contains(model)
                || Self::claude_banner_model_name(model).is_some_and(|name| output.contains(&name)))
            && output.contains('❯')
            && output.contains("bypass")
            && output.contains("permissions")
            && !lower.contains("no conversation found to continue")
            && !lower.contains("choose the text style")
            && !lower.contains("welcome to claude code")
            && !lower.contains("select login method")
            && !lower.contains("authentication failed")
            && !lower.contains("invalid api key")
            && !lower.contains("error:")
    }

    /// Whether a Copilot frame shows the mounted composer of the build the
    /// harness PROVED it is driving.
    ///
    /// `version` is threaded rather than baked in because the pinned Copilot
    /// differs by host (nixpkgs' `github-copilot-cli` on a Nix shell, the
    /// `copilot-default` pin on the Windows DIY sync), and Copilot renders its
    /// own version in the banner — a literal here silently gates readiness on a
    /// build this host never runs, which presents as "composer did not become
    /// ready" rather than as a version mismatch.
    ///
    /// The composer's own evidence differs between those builds and both forms
    /// are accepted: 1.0.4x renders the `Describe a task to get started.`
    /// placeholder, while 1.0.70 (captured first-hand under `ah agent record`
    /// on Windows) renders the bare `❯` prompt glyph with the placeholder gone.
    /// Everything else is required of both: the exact version banner, both
    /// footer affordances, the pinned model, and no blocking dialog or error.
    fn copilot_composer_ready_in_output(output: &str, version: &str) -> bool {
        let lower = output.to_ascii_lowercase();
        output.contains(&format!("Copilot v{version}"))
            && (output.contains("Describe a task to get started.") || output.contains('❯'))
            && output.contains("/ commands")
            && output.contains("? help")
            && output.contains(COPILOT_NATIVE_SMOKE_MODEL)
            && !lower.contains("confirm folder trust")
            && !lower.contains("do you trust the files")
            && !lower.contains("authentication failed")
            && !lower.contains("error:")
    }

    /// Whether a Goose frame shows a MOUNTED, EMPTY composer.
    ///
    /// Captured first-hand from the pinned goose 1.50.1 (`goose-default`) under
    /// a 120x40 PTY with the harness's own isolated environment. Goose paints
    /// its startup in four frames, and only the last one accepts input:
    ///
    /// ```text
    ///     __( O)>  ● new session · openai gpt-4o      <- frame 1 (+1.515s)
    ///    \____)      20261002_1 · <cwd>
    ///      L L       goose is ready
    ///   ⏳ loading extensions in background...
    ///   ╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌ 0% 0/128k                 <- frame 2 (+1.578s)
    ///                                                  <- frame 3: ESC[?2004h
    /// > Enter to send · Ctrl+J newline                 <- frame 4 (+1.581s)
    /// ```
    ///
    /// All four signals are required, and the composer row is the one that
    /// matters: the banner alone is painted ~65 ms before the composer exists,
    /// and bytes typed before frame 4 are lost. The first paint itself lands
    /// 1.5 s after spawn on an IDLE host, which is why the blind 2 s settle
    /// this gate replaces failed under load (`.goose-path-root` sessions.db
    /// created with `messages: []`, zero proxy requests, 60 s event timeout).
    ///
    /// `Enter to send` is the empty-composer PLACEHOLDER: the moment anything
    /// is typed the row becomes `> What is 2+2?` and the placeholder is gone,
    /// so this predicate cannot mistake a composer that already holds text for
    /// a fresh one.
    ///
    /// The provider/model pair comes from the constants the harness launches
    /// with, so a drifting launch configuration fails the gate rather than
    /// silently gating on a model this host never ran.
    ///
    /// Goose 1.28.0 (the nixpkgs build this repo drove before `goose-default`
    /// was honored) painted the same banner but started its extensions in the
    /// FOREGROUND (`◐ starting 7 extensions: …`) and used a different composer
    /// glyph. Only the pinned build is described here; a future rewording
    /// fails this gate loudly instead of silently typing into nothing.
    /// ZCode 0.18.0's prompt box is mounted and empty: the framed box titled
    /// with the permission mode (`╭─ Yolo ─…`) holds the `Type a prompt`
    /// placeholder (measured; specs/3rd-Party-Agents/Zai-ZCode.md § Measured
    /// behaviour).
    /// MiniMax Code's composer is mounted once its empty-prompt placeholder is
    /// drawn, which 0.7.9 does only after its "Starting server..." spinner.
    /// Input written before that reaches a PTY still in cooked mode, where
    /// the line discipline turns the submit `\r` into `\n` (MiniMax Code's
    /// Ctrl+J newline), so the prompt lands as a two-line "Long draft" and is
    /// never sent.
    fn minimax_code_composer_ready_on_screen(screen: &str) -> bool {
        screen.contains("Ask Mcode to do anything") && !screen.contains("Starting server")
    }

    fn zcode_composer_ready_on_screen(screen: &str) -> bool {
        screen.contains("\u{256d}\u{2500} Yolo") && screen.contains("Type a prompt")
    }

    fn goose_composer_ready_on_screen(screen: &str) -> bool {
        let banner_ready = screen.contains("( O)>")
            && screen.contains("new session")
            && screen.contains(&format!(
                "{GOOSE_NATIVE_SMOKE_PROVIDER} {GOOSE_NATIVE_SMOKE_MODEL}"
            ));
        if !banner_ready {
            return false;
        }
        screen
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .map(str::trim_start)
            .is_some_and(|composer| composer.starts_with('>') && composer.contains("Enter to send"))
    }

    fn native_composer_visible(&self) -> bool {
        // Copilot's banner carries its version, so readiness is only decidable
        // once the launch has been resolved. An unresolved version is NOT ready.
        let copilot_version = self.copilot_version();
        let ready = |output: &str| match self.agent_type {
            AgentType::Codex => Self::codex_composer_ready_for_model(output, self.codex_model()),
            AgentType::ClaudeCode => {
                Self::claude_composer_ready_for_model(output, self.claude_model())
            }
            AgentType::Gemini => Self::gemini_composer_ready_on_screen(output),
            AgentType::Qwen => Self::qwen_composer_ready_on_screen(output),
            AgentType::Copilot => copilot_version
                .as_deref()
                .is_some_and(|version| Self::copilot_composer_ready_in_output(output, version)),
            AgentType::Goose => Self::goose_composer_ready_on_screen(output),
            AgentType::Zcode => Self::zcode_composer_ready_on_screen(output),
            AgentType::MinimaxCode => Self::minimax_code_composer_ready_on_screen(output),
            _ => false,
        };
        self.current_terminal_screen_text().as_deref().map(ready).unwrap_or(false)
    }

    fn ensure_screen_gated_runtime_alive(&self, label: &str, phase: &str) -> Result<()> {
        if self.use_recorder {
            let failure = {
                let mut recorder = self.recorder.lock().unwrap();
                match recorder.as_mut() {
                    Some(recorder) => {
                        if recorder.is_running() {
                            None
                        } else {
                            Some(format!(
                                "{label} recorder exited {phase}; {}",
                                recorder.output_log_hint()
                            ))
                        }
                    }
                    None => Some(format!("{label} recorder handle disappeared {phase}")),
                }
            };
            if let Some(failure) = failure {
                let screen = self.recorder_screen_text().unwrap_or_default();
                anyhow::bail!(
                    "{failure}\nAHR: {}\nlatest recorder screen:\n{screen}",
                    self.ahr_output_file
                        .as_deref()
                        .map(Path::display)
                        .map(|path| path.to_string())
                        .unwrap_or_else(|| "<not configured>".to_string())
                );
            }
            return Ok(());
        }

        let child_status = {
            let mut child = self.pty_child.lock().unwrap();
            child
                .as_mut()
                .map(|child| child.try_wait())
                .transpose()
                .with_context(|| format!("poll native {label} child {phase}"))?
                .flatten()
        };
        if let Some(status) = child_status {
            self.drain_pty_output();
            let output = self.captured_output.lock().unwrap().join("\n");
            anyhow::bail!(
                "native {label} exited {phase}: {status:?}\ncaptured terminal output:\n{output}"
            );
        }

        if let Some(reader_status) = self.pty_output_status.lock().unwrap().clone() {
            self.drain_pty_output();
            let output = self.captured_output.lock().unwrap().join("\n");
            match reader_status {
                Ok(()) => anyhow::bail!(
                    "native {label} PTY output closed {phase}\ncaptured terminal output:\n{output}"
                ),
                Err(error) => anyhow::bail!(
                    "native {label} PTY reader failed {phase}: {error}\n\
                     captured terminal output:\n{output}"
                ),
            }
        }
        Ok(())
    }

    fn write_screen_gated_prompt_text(&self, input: &str) -> Result<()> {
        if self.use_recorder {
            return self.inject_bytes_via_recorder(input.as_bytes().to_vec());
        }

        let mut writer_guard = self.pty_writer.lock().unwrap();
        let writer = writer_guard.as_mut().context("screen-gated PTY writer not available")?;
        write_all_pty(
            writer.as_mut(),
            input.as_bytes(),
            "write screen-gated prompt text",
        )?;
        flush_pty(writer.as_mut(), "flush screen-gated prompt text")
    }

    fn submit_screen_gated_prompt(&self) -> Result<()> {
        if self.use_recorder {
            return self.inject_bytes_via_recorder(vec![b'\r']);
        }

        let mut writer_guard = self.pty_writer.lock().unwrap();
        let writer = writer_guard.as_mut().context("screen-gated PTY writer not available")?;
        write_all_pty(writer.as_mut(), b"\r", "submit screen-gated prompt")?;
        flush_pty(writer.as_mut(), "flush screen-gated prompt submit")
    }

    /// Type into a mounted Codex/Claude/Copilot/AntiGravity/Goose composer and
    /// submit only after the current rendered screen proves the complete prompt
    /// was accepted.
    async fn send_screen_gated_prompt(&self, input: &str) -> Result<()> {
        self.send_screen_gated_prompt_until(input, Instant::now() + Duration::from_secs(15))
            .await
    }

    async fn send_screen_gated_prompt_until(
        &self,
        input: &str,
        operation_deadline: Instant,
    ) -> Result<()> {
        anyhow::ensure!(
            matches!(
                self.agent_type,
                AgentType::Codex
                    | AgentType::ClaudeCode
                    | AgentType::Copilot
                    | AgentType::AntiGravity
                    | AgentType::Goose
                    | AgentType::Zcode
                    | AgentType::MinimaxCode
            ),
            "rendered prompt gate is unsupported for {:?}",
            self.agent_type
        );
        let label = match self.agent_type {
            AgentType::Codex => "Codex",
            AgentType::ClaudeCode => "Claude",
            AgentType::Copilot => "Copilot",
            AgentType::AntiGravity => "AntiGravity",
            AgentType::Goose => "Goose",
            AgentType::Zcode => "ZCode",
            AgentType::MinimaxCode => "MiniMax Code",
            _ => unreachable!("validated screen-gated prompt agent"),
        };
        self.write_screen_gated_prompt_text(input)?;

        let deadline = std::cmp::min(operation_deadline, Instant::now() + Duration::from_secs(15));
        let wait_budget = deadline.saturating_duration_since(Instant::now());
        loop {
            let screen = self.current_terminal_screen_text().unwrap_or_default();
            if Self::rendered_prompt_visible(&screen, input) {
                self.submit_screen_gated_prompt()?;
                info!("{label} rendered the complete prompt before terminal Enter submission");
                return Ok(());
            }
            self.ensure_screen_gated_runtime_alive(
                label,
                "before the typed prompt became visible",
            )?;
            if Instant::now() >= deadline {
                anyhow::bail!(
                    "{label} did not render the complete typed prompt within {wait_budget:?}; \
                     latest screen:\n{screen}"
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Wait until a supported native TUI has mounted its composer.
    /// Input sent during initialization is silently dropped, so a
    /// rendered-screen gate is the reliable submission boundary.
    async fn wait_for_native_composer(&self) -> Result<()> {
        self.wait_for_native_composer_until(Instant::now() + Duration::from_secs(45))
            .await
    }

    async fn wait_for_native_composer_until(&self, deadline: Instant) -> Result<()> {
        // Share the screen-gated set with the builder's `.ahr` retention rule,
        // so an agent can never be gated on a screen the harness does not keep.
        // See [`uses_recorder_screen_gate`].
        anyhow::ensure!(
            uses_recorder_screen_gate(self.agent_type),
            "native composer gate is unsupported for {:?}",
            self.agent_type
        );
        let label = match self.agent_type {
            AgentType::Codex => "Codex",
            AgentType::ClaudeCode => "Claude",
            AgentType::Gemini => "Gemini",
            AgentType::Qwen => "Qwen",
            AgentType::Copilot => "Copilot",
            AgentType::Goose => "Goose",
            // AntiGravity is screen-gated too, but through its own dedicated
            // wait (`wait_for_antigravity_composer`) rather than this one.
            AgentType::AntiGravity => "AntiGravity",
            AgentType::Zcode => "ZCode",
            AgentType::MinimaxCode => "MiniMax Code",
            _ => unreachable!("validated composer-gated agent"),
        };
        let wait_budget = deadline.saturating_duration_since(Instant::now());
        loop {
            if self.native_composer_visible() {
                info!("{label} native-TUI composer is mounted and ready for input");
                return Ok(());
            }

            if matches!(self.agent_type, AgentType::Gemini | AgentType::Qwen) {
                self.ensure_ink_runtime_alive("before composer readiness").await?;
            } else {
                self.ensure_screen_gated_runtime_alive(label, "before composer readiness")?;
            }

            if Instant::now() >= deadline {
                if self.use_recorder {
                    let screen = self.recorder_screen_text().unwrap_or_default();
                    let recorder_hint = self
                        .recorder
                        .lock()
                        .unwrap()
                        .as_ref()
                        .map(RecorderHandle::output_log_hint)
                        .unwrap_or_else(|| "recorder handle unavailable".to_string());
                    anyhow::bail!(
                        "native {label} recorder composer did not become ready within {wait_budget:?}; \
                         {recorder_hint}\nAHR: {}\nlatest recorder screen:\n{screen}",
                        self.ahr_output_file
                            .as_deref()
                            .map(Path::display)
                            .map(|path| path.to_string())
                            .unwrap_or_else(|| "<not configured>".to_string())
                    );
                } else {
                    self.drain_pty_output();
                    let output = self.captured_output.lock().unwrap().join("\n");
                    anyhow::bail!(
                        "native {label} composer did not become ready within {wait_budget:?}\n\
                         captured terminal output:\n{output}"
                    );
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Fail promptly if any process responsible for a Gemini/Qwen Ink
    /// interaction has
    /// exited. The reader is part of that contract: without it the harness can
    /// no longer prove what screen accepted the next keystroke.
    async fn ensure_ink_runtime_alive(&self, phase: &str) -> Result<()> {
        anyhow::ensure!(
            matches!(self.agent_type, AgentType::Gemini | AgentType::Qwen),
            "Ink lifecycle check used for {:?}",
            self.agent_type
        );
        let label = if matches!(self.agent_type, AgentType::Qwen) {
            "Qwen"
        } else {
            "Gemini"
        };
        if !self.external_proxy {
            let proxy = self
                .proxy
                .lock()
                .unwrap()
                .clone()
                .with_context(|| format!("{label} local provider proxy handle disappeared"))?;
            anyhow::ensure!(
                proxy.is_running().await,
                "{label} local provider proxy exited {phase}; process_log={}",
                self.proxy_process_log_path().display()
            );
        }
        if self.use_recorder {
            let failure = {
                let mut recorder = self.recorder.lock().unwrap();
                match recorder.as_mut() {
                    Some(recorder) => {
                        if recorder.is_running() {
                            None
                        } else {
                            Some(format!(
                                "{label} recorder exited {phase}; {}",
                                recorder.output_log_hint()
                            ))
                        }
                    }
                    None => Some(format!("{label} recorder handle disappeared {phase}")),
                }
            };
            if let Some(failure) = failure {
                let screen = self.recorder_screen_text().unwrap_or_default();
                anyhow::bail!("{failure}\nlatest recorder screen:\n{screen}");
            }
            return Ok(());
        }

        let child_status = {
            let mut child = self.pty_child.lock().unwrap();
            let child = child
                .as_mut()
                .with_context(|| format!("{label} PTY child handle disappeared"))?;
            child.try_wait().with_context(|| format!("poll {label} child {phase}"))?
        };
        if let Some(status) = child_status {
            self.drain_pty_output();
            let output = self.captured_output.lock().unwrap().join("\n");
            anyhow::bail!(
                "{label} child exited {phase}: {status:?}\ncaptured terminal output:\n{output}"
            );
        }
        if let Some(reader_status) = self.pty_output_status.lock().unwrap().clone() {
            self.drain_pty_output();
            let output = self.captured_output.lock().unwrap().join("\n");
            match reader_status {
                Ok(()) => anyhow::bail!(
                    "{label} PTY output closed {phase}\ncaptured terminal output:\n{output}"
                ),
                Err(error) => anyhow::bail!(
                    "{label} PTY reader failed {phase}: {error}\n\
                     captured terminal output:\n{output}"
                ),
            }
        }
        Ok(())
    }

    /// Wait for the semantic Gemini request to reach the deterministic local
    /// provider before discovering a transcript. This proves both that Enter
    /// submitted the mounted composer and that no ambient external endpoint was
    /// used; a metadata-only session file is not sufficient evidence.
    async fn wait_for_ink_provider_request(&self) -> Result<()> {
        let label = if matches!(self.agent_type, AgentType::Qwen) {
            "Qwen"
        } else {
            "Gemini"
        };
        let deadline = Instant::now() + self.timeout.min(Duration::from_secs(45));
        loop {
            if self.proxy_received_agent_request() {
                info!(
                    request_log = %self.proxy_request_log_path().display(),
                    "{label} prompt reached the deterministic local provider"
                );
                return Ok(());
            }
            self.ensure_ink_runtime_alive("before the first provider request").await?;
            if Instant::now() >= deadline {
                let screen = if self.use_recorder {
                    self.recorder_screen_text().unwrap_or_default()
                } else {
                    self.direct_screen_text().unwrap_or_default()
                };
                anyhow::bail!(
                    "{label} produced no local provider request within {:?}; request_log={}\n\
                     latest rendered screen:\n{screen}",
                    self.timeout.min(Duration::from_secs(45)),
                    self.proxy_request_log_path().display()
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// The real agy process can spend more than ten seconds starting its
    /// language server and completing OAuth bootstrap. Input delivered before
    /// its composer mounts is silently discarded, so gate on the rendered
    /// signed-in composer instead of sleeping for a guessed duration.
    async fn wait_for_antigravity_composer(&self) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            if self.antigravity_composer_visible() {
                info!("AntiGravity native-TUI composer is mounted and ready for input");
                return Ok(());
            }
            self.ensure_screen_gated_runtime_alive(
                "AntiGravity",
                "before its composer became ready",
            )?;
            if Instant::now() >= deadline {
                let screen = self.recorder_screen_text().unwrap_or_default();
                anyhow::bail!(
                    "AntiGravity native-TUI composer did not become ready within 45s \
                     (ahr={}, request_capture={})\nlatest recorder screen:\n{screen}",
                    self.ahr_output_file
                        .as_deref()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "<none>".to_string()),
                    self.working_dir.join("agy-request-capture").display(),
                );
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Wait for Qwen's real Ink composer to finish mounting. The caller owns the
    /// deadline so startup readiness and question recognition share one bounded
    /// interaction budget instead of stacking independent waits.
    async fn wait_for_qwen_composer_until(&self, deadline: Instant) -> Result<()> {
        anyhow::ensure!(
            matches!(self.agent_type, AgentType::Qwen),
            "Qwen composer deadline used for {:?}",
            self.agent_type
        );
        self.wait_for_native_composer_until(deadline).await
    }

    /// True when the recorder's live screen shows amp's MOUNTED interactive
    /// composer — the point at which typed keystrokes reach the input box and a
    /// separate Enter submits the turn. amp's composer footer renders
    /// "? for shortcuts" (and a context indicator) once mounted; the input box
    /// prompt glyph `›` is also a mounted-composer marker.
    fn amp_composer_visible(&self) -> bool {
        self.recorder_screen_text()
            .map(|s| {
                let l = s.to_lowercase();
                l.contains("for shortcuts") || s.contains('›') || s.contains('▌')
            })
            .unwrap_or(false)
    }

    /// RA-Cursor: true when cursor's interactive composer/prompt area appears to be
    /// rendered — used after answering the workspace-trust dialog to confirm the
    /// composer is ready before typing the prompt. The trust dialog is a full-screen
    /// prompt; once it clears, cursor's main UI shows its bordered composer chrome
    /// (box-drawing) and/or the shortcut hint. Takes the already-lowercased screen.
    fn composer_or_prompt_area(screen_lower: &str) -> bool {
        screen_lower.contains('│')
            || screen_lower.contains('╭')
            || screen_lower.contains('▌')
            || screen_lower.contains("for shortcuts")
    }

    /// RA-Amp: inject the prompt into amp's Ink composer GATED on amp's actual
    /// composer readiness, using the harness's STANDARD input path
    /// (`send_pty_input` → `send_recorder_input`), NOT a custom injector.
    ///
    /// Root cause of the historical drop (verified first-hand by decoding the
    /// `.ahr`): amp's Bun/RivetKit bootstrap only connects its engine WS + opens
    /// its composer several seconds in (longer under host contention), so a single
    /// blind inject at a fixed offset races the bootstrap and is silently dropped.
    ///
    /// Strategy — gate on amp's OWN protocol signals from the proxy framelog:
    ///   1. Wait for `engine-init` (amp's userActor engine WS connected) with a
    ///      generous cap — the earliest point the composer can be near-ready.
    ///   2. A short settle + a few bare Space keystrokes to clear any first-run
    ///      splash/animation overlay that would otherwise swallow the first line.
    ///   3. Inject the prompt via the standard path, then poll the framelog for
    ///      `client_append_user_msg` — the DEFINITIVE proof amp accepted the line
    ///      and submitted the turn (the backend then leases the tool → Approval
    ///      dialog). If it does not appear, RE-INJECT (bounded retries) to cover
    ///      composer-not-ready-yet timing. This readiness-gated retry replaces the
    ///      blind fixed sleep.
    async fn send_amp_prompt_readiness_gated(&self, prompt: &str) -> Result<()> {
        // (1) Wait for amp's engine WS to connect (framelog `engine-init`). Cap
        // generously: under host contention amp's Bun bootstrap can take well over
        // a minute; a blind sleep would be either too short (drop) or wastefully
        // long. Poll cheaply until the signal or the cap.
        let engine_cap = Duration::from_secs(90);
        let started = std::time::Instant::now();
        while !self.amp_framelog_contains("engine-init") && started.elapsed() < engine_cap {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        if self.amp_framelog_contains("engine-init") {
            info!(
                "RA-Amp: amp engine connected after {:?}; composer nearing ready",
                started.elapsed()
            );
        } else {
            warn!(
                "RA-Amp: amp engine did not connect within {engine_cap:?}; injecting anyway \
                 (the SCREEN gate below waits for the composer to actually render)"
            );
        }
        // (2) SCREEN gate (best-effort): wait until the recorder's live vt100
        // screen actually shows amp's MOUNTED composer (its "? for shortcuts"
        // footer / input-box glyph) — a WHAT-AMP-RENDERED gate, not merely a
        // protocol/framelog signal. This mirrors `drive_amp.py`, which types the
        // prompt only after the welcome is gone and the composer is visible.
        //
        // With NO_ANIMATION=1 (set in the amp launch env) amp's frame-delta welcome
        // animation is disabled, so amp paints a STATIC welcome and DOES mount the
        // interactive composer under the recorder's headless PTY — verified
        // first-hand by decoding the .ahr: the recording shows the mounted composer
        // ("Welcome to Amp", "? for shortcuts") echoing the injected prompt, then
        // the "Approval Required" dialog. (Under the OLD animated welcome the Ink
        // loop never converged and the composer never mounted — Bug #1.)
        //
        // Caveat (verified): the recorder's `AhrWriter` buffers PTY output into
        // blocks and flushes only when a block fills, so the live .ahr on disk LAGS
        // amp's real screen by a few seconds. This gate therefore reads a slightly
        // stale screen and may not observe the composer within the cap even though
        // amp has mounted it. That is fine: it is a settle-wait, and the
        // AUTHORITATIVE submit proof is the framelog `client_append_user_msg` gate
        // in step (3), which retries until amp accepts + submits the turn.
        let composer_cap = Duration::from_secs(30);
        let composer_started = std::time::Instant::now();
        while !self.amp_composer_visible() && composer_started.elapsed() < composer_cap {
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        if self.amp_composer_visible() {
            info!(
                "RA-Amp: amp composer VISIBLE on the recorder screen after {:?}; injecting prompt",
                composer_started.elapsed()
            );
        } else {
            warn!(
                "RA-Amp: amp composer not yet visible on the (buffered, lagging) live .ahr within \
                 {composer_cap:?}; injecting anyway — the framelog submit gate below retries until \
                 amp accepts + submits the turn (client_append_user_msg)"
            );
        }

        // (3) Inject the prompt via the STANDARD path, then confirm it landed by
        // watching for amp's `client_append_user_msg` in the framelog. Between
        // attempts keep driving a Space to keep amp's loop alive, and clear any
        // partially-typed composer content (Ctrl-U) so retries never accumulate text.
        // Retry until amp accepts the line (composer ready) or the cap.
        let submit_cap = Duration::from_secs(60);
        let submit_started = std::time::Instant::now();
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            info!("RA-Amp: injecting prompt into amp composer (attempt {attempt})");
            // Clear any partially-typed composer content from a prior attempt
            // (Ctrl-U kills the line) so retries never accumulate text.
            if attempt > 1 {
                let _ = self.send_recorder_input_raw("\u{15}");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            self.send_pty_input(prompt)?;
            // Wait for amp to submit the turn (framelog `client_append_user_msg`),
            // polling for a few seconds before re-injecting.
            let wait_deadline = std::time::Instant::now() + Duration::from_secs(6);
            while std::time::Instant::now() < wait_deadline {
                if self.amp_framelog_contains("client_append_user_msg") {
                    info!(
                        "RA-Amp: amp accepted the prompt + submitted the turn after \
                         {attempt} attempt(s), {:?}",
                        submit_started.elapsed()
                    );
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            if submit_started.elapsed() >= submit_cap {
                warn!(
                    "RA-Amp: amp did not submit a turn (no client_append_user_msg) after \
                     {attempt} injection attempt(s) in {:?}; proceeding — the .ahr/framelog \
                     verdict will report the true residual",
                    submit_started.elapsed()
                );
                return Ok(());
            }
        }
    }

    /// True when the recorder's live screen shows cursor's MOUNTED interactive
    /// composer (the point at which typed keystrokes reach the input box). cursor's
    /// Ink TUI paints a bordered composer with a `>`/`›` prompt glyph and a
    /// footer/hint line once ready; treat any of those markers as "composer ready".
    fn cursor_composer_visible(&self) -> bool {
        self.recorder_screen_text()
            .map(|s| {
                let l = s.to_lowercase();
                s.contains('›')
                    || s.contains('▌')
                    || l.contains("for shortcuts")
                    || l.contains("cursor agent")
                    || l.contains("send a message")
                    || l.contains("ctrl+")
            })
            .unwrap_or(false)
    }

    /// RA-Cursor: type the prompt into cursor's live Ink composer, GATED on the
    /// composer actually rendering on the recorder's live screen (WHAT CURSOR
    /// RENDERED, not a blind sleep), then confirm cursor started its turn by
    /// watching the recorder screen for narration / the approval dialog. Retries
    /// the injection a bounded number of times to cover composer-not-ready-yet
    /// timing. Mirrors the amp readiness-gated injector but uses cursor's own
    /// screen markers.
    ///
    /// cursor's composer stays interactive (rather than auto-running the prompt)
    /// because `ah agent start --agent cursor` is launched with
    /// `AH_CURSOR_TYPED_PROMPT=1` (see the `build_agent_command_string` Cursor arm
    /// and `crates/ah-agents/src/cursor.rs::prepare_launch`), so the prompt is NOT
    /// appended as a positional CLI arg — the composer awaits typed input.
    async fn send_cursor_prompt_screen_gated(&self, prompt: &str) -> Result<()> {
        // (0) TRUST gate: cursor's interactive TUI renders a "⚠ Workspace Trust
        // Required — Do you trust the contents of this directory? [a] Trust this
        // workspace / [q] Quit" prompt in a fresh workspace BEFORE it exposes the
        // composer (verified first-hand by decoding the recorder .ahr). It cannot be
        // skipped by a flag (cursor's `--trust` is `--print`-only) and its config
        // marker path is a hashed per-project slug we don't replicate, so ANSWER the
        // dialog directly: when the screen shows the trust prompt, inject `a` to
        // trust the workspace, then wait for the dialog to clear. Bounded retries
        // cover render/settle timing.
        // Cursor renders the workspace-trust dialog first; answer it with 'a'
        // ([a] Trust this workspace), then wait for its "⏳ Trusting workspace…"
        // spinner to resolve into the composer. Two subtleties, both verified
        // first-hand by decoding the recorder .ahr: (1) inject 'a' ONLY while the
        // trust GATE is up and NOT already "trusting" — over-injecting (the .ahr
        // screen lags, so a blind loop fires many times) leaks stray 'a's into the
        // composer (seen as "aaaa…Please create a marker"); (2) the trust spinner
        // takes several seconds. Finally clear any stray input with Ctrl-U before
        // the prompt is typed.
        for attempt in 0..5 {
            let lower = self.recorder_screen_text().unwrap_or_default().to_lowercase();
            let gate = lower.contains("workspace trust required")
                || lower.contains("do you trust the contents");
            let trusting = lower.contains("trusting workspace");
            if !gate && !trusting && Self::composer_or_prompt_area(&lower) {
                break;
            }
            if gate && !trusting {
                info!("RA-Cursor: injecting 'a' to trust the workspace (attempt {attempt})");
                let _ = self.send_recorder_input_raw("a");
            }
            tokio::time::sleep(Duration::from_millis(1500)).await;
        }
        // Wait for "⏳ Trusting workspace…" to resolve into the composer.
        for _ in 0..12 {
            let lower = self.recorder_screen_text().unwrap_or_default().to_lowercase();
            if !lower.contains("trusting workspace")
                && !lower.contains("workspace trust required")
                && Self::composer_or_prompt_area(&lower)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1000)).await;
        }
        // Clear any stray keystrokes that leaked into the composer during trust.
        let _ = self.send_recorder_input_raw("\u{15}"); // Ctrl-U (clear line)
        tokio::time::sleep(Duration::from_millis(400)).await;

        // (1) SCREEN gate: wait until cursor's composer is visible on the live
        // (buffered, slightly lagging) .ahr screen before typing. The recorder's
        // AhrWriter buffers PTY output, so this screen lags cursor's real screen by
        // a few seconds; treat it as a best-effort settle and inject anyway on
        // timeout (step 2 retries against the turn-started gate).
        // Under the request-capture MITM + recorder the .ahr screen lags cursor's
        // real composer by many seconds, and cursor's own startup (auth exchange +
        // model bootstrap over the connect-redirected loopback) varies with host
        // load. Give the composer-readiness gate a bounded-but-generous cap so we do
        // NOT type the prompt into a not-yet-ready composer (which drops it and
        // leaves the turn un-started — observed first-hand as a buffer frozen at the
        // banner), while keeping the whole cell bounded (anti-runaway).
        let composer_cap = Duration::from_secs(30);
        let composer_started = std::time::Instant::now();
        while !self.cursor_composer_visible() && composer_started.elapsed() < composer_cap {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        if self.cursor_composer_visible() {
            info!(
                "RA-Cursor: cursor composer VISIBLE on the recorder screen after {:?}; typing prompt",
                composer_started.elapsed()
            );
        } else {
            warn!(
                "RA-Cursor: cursor composer not yet visible on the (buffered, lagging) live .ahr \
                 within {composer_cap:?}; typing anyway — the turn-started gate below retries"
            );
        }

        // (2) Type the prompt, then watch the recorder screen for cursor's turn to
        // start: it narrates ("I will run the command…") and then renders its
        // "Run this command?" approval dialog. Retry the injection (clearing any
        // partially-typed composer content with Ctrl-U first) until the turn starts
        // or the cap.
        // cursor's FULL interactive Ink turn (prompt → RunSSE → gated shell frame →
        // "Run this command?" dialog) takes tens of seconds under the recorder +
        // request-capture MITM, longer than a single short retry window. Re-typing
        // (Ctrl-U + retype) while a turn is already in flight CANCELS it and pushes
        // the dialog even later, so: (a) once the prompt is echoed / cursor is
        // narrating / thinking, treat the turn as IN PROGRESS and STOP re-typing —
        // just wait for the dialog; (b) use a generous per-attempt window so the
        // first clean submit has time to reach the dialog before any retry. Bounded
        // (anti-runaway): the overall cell must stay well within the nextest budget.
        let submit_cap = Duration::from_secs(50);
        let submit_started = std::time::Instant::now();
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            info!("RA-Cursor: typing prompt into cursor composer (attempt {attempt})");
            if attempt > 1 {
                // Ctrl-U kills the composer line so retries never accumulate text.
                let _ = self.send_recorder_input_raw("\u{15}");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            self.send_pty_input(prompt)?;

            // Wait up to 30s for THIS submit to either reach the dialog (done) or at
            // least start a turn (prompt echoed / narrating), in which case we do NOT
            // retype — we keep waiting for the dialog under the same in-flight turn.
            let attempt_deadline = std::time::Instant::now() + Duration::from_secs(30);
            let mut turn_in_flight = false;
            while std::time::Instant::now() < attempt_deadline {
                if let Some(screen) = self.recorder_screen_text() {
                    let l = screen.to_lowercase();
                    if l.contains("run this command")
                        || l.contains("not in allowlist")
                        || l.contains("run (once)")
                    {
                        info!(
                            "RA-Cursor: cursor rendered its approval dialog after {attempt} \
                             attempt(s), {:?}",
                            submit_started.elapsed()
                        );
                        return Ok(());
                    }
                    // Turn IN FLIGHT: cursor is actually narrating/working on the
                    // turn (NOT merely the prompt echoed in the composer, which does
                    // NOT mean the turn was submitted). Only these markers mean the
                    // Enter landed and a turn is running, so it is safe to stop
                    // re-typing and just wait for the dialog.
                    if l.contains("i will run the command")
                        || l.contains("thinking")
                        || l.contains("working")
                        || l.contains("generating")
                        || l.contains("esc to interrupt")
                    {
                        turn_in_flight = true;
                    }
                }
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
            if turn_in_flight {
                // A turn is in flight (prompt accepted); keep waiting for the dialog
                // WITHOUT re-typing (which would cancel it), up to the overall cap.
                while submit_started.elapsed() < submit_cap {
                    if let Some(screen) = self.recorder_screen_text() {
                        let l = screen.to_lowercase();
                        if l.contains("run this command")
                            || l.contains("not in allowlist")
                            || l.contains("run (once)")
                        {
                            info!(
                                "RA-Cursor: cursor rendered its approval dialog (in-flight turn) \
                                 after {:?}",
                                submit_started.elapsed()
                            );
                            return Ok(());
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
            if submit_started.elapsed() >= submit_cap {
                warn!(
                    "RA-Cursor: cursor did not visibly render its approval dialog after {attempt} \
                     typed-prompt attempt(s) in {:?}; proceeding — the .ahr verdict reports the true \
                     residual",
                    submit_started.elapsed()
                );
                return Ok(());
            }
        }
    }

    /// Send a prompt to Grok using its native non-interactive CLI mode.
    ///
    /// The fully-interactive Grok TUI does not reliably accept a plain newline
    /// prompt through portable-pty in CI, but `grok -p` is still a native Grok
    /// CLI path and writes the same `chat_history.jsonl` session files that M12
    /// needs to exercise.
    fn send_grok_prompt_command(&self, prompt: &str) -> Result<()> {
        use std::process::{Command, Stdio};

        info!("Sending prompt via grok -p: {}", prompt);

        let grok_home = self.prepare_grok_home()?;
        let proxy_base_url = format!("http://localhost:{}/v1", self.effective_proxy_port());
        let grok_path = crate::agent_types::AgentType::Grok
            .resolve_binary()
            .context("grok not on PATH")?;

        let mut cmd = Command::new(grok_path);
        cmd.arg("-p")
            .arg(prompt)
            .arg("--cwd")
            .arg(&self.working_dir)
            .arg("--no-subagents")
            .arg("--max-turns")
            .arg("1")
            .arg("--output-format")
            .arg("plain")
            .arg("--always-approve")
            .env("GROK_CLI_CHAT_PROXY_BASE_URL", &proxy_base_url)
            .env("GROK_MODELS_BASE_URL", &proxy_base_url)
            .env("GROK_HOME", &grok_home)
            .env("HOME", &self.working_dir)
            .env("USERPROFILE", &self.working_dir)
            .env("AH_AGENT_WORKING_DIR", &self.working_dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // The other non-PTY single-turn launch: same isolation invariant as the
        // `opencode run` child. Grok already pins its workspace with `--cwd`, so
        // this only removes the latent disagreement between the OS cwd and the
        // inherited `PWD` (see `apply_isolated_working_dir`).
        apply_isolated_working_dir(&mut cmd, &self.working_dir);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        for (key, value) in grok_local_proxy_auth_env() {
            cmd.env(key, value);
        }

        let mut child = cmd.spawn().context("Failed to spawn grok -p")?;
        let pid = child.id();
        let stdout_reader = child.stdout.take().map(|pipe| spawn_pipe_reader(pipe, "grok stdout"));
        let stderr_reader = child.stderr.take().map(|pipe| spawn_pipe_reader(pipe, "grok stderr"));
        let status = match child.wait_timeout(self.timeout).context("Failed to wait for grok -p")? {
            Some(status) => status,
            None => {
                terminate_grok_process_group(&mut child, pid);
                let stdout = join_pipe_reader(stdout_reader, "grok stdout");
                let stderr = join_pipe_reader(stderr_reader, "grok stderr");
                self.capture_grok_output(&stdout, &stderr);
                if grok_timed_out_after_plain_output(&stdout, &stderr) {
                    warn!(
                        "grok -p produced plain output but did not exit after {:?}; \
                         terminated pid={pid} and continuing to session/output validation",
                        self.timeout
                    );
                    return Ok(());
                }
                anyhow::bail!(
                    "grok -p timed out after {:?} (pid={pid})\nstdout:\n{stdout}\nstderr:\n{stderr}",
                    self.timeout
                );
            }
        };
        terminate_grok_descendants(pid);

        let stdout = join_pipe_reader(stdout_reader, "grok stdout");
        let stderr = join_pipe_reader(stderr_reader, "grok stderr");
        self.capture_grok_output(&stdout, &stderr);

        if !status.success() {
            anyhow::bail!(
                "grok -p exited with status {status} (pid={pid})\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }

        info!("grok -p completed successfully with PID: {}", pid);
        Ok(())
    }

    fn capture_grok_output(&self, stdout: &str, stderr: &str) {
        let mut output = self.captured_output.lock().unwrap();
        for line in stdout.lines().chain(stderr.lines()) {
            trace!("Captured grok line: {}", line);
            output.push(line.to_string());
        }
    }

    /// Collect events from the session watcher.
    async fn collect_events(&self) -> Result<Vec<TestEvent>> {
        let mut rx_guard = self.event_rx.lock().await;
        // No event stream: the native-TUI auto-answer path may run without a
        // registered session-file watcher. It asserts on the recorder `.ahr`,
        // not events, so an empty stream is fine.
        let Some(rx) = rx_guard.as_mut() else {
            if self.native_tui_auto_answer {
                // No session-file event stream (for example, Amp): the round-trip
                // asserts on the recorder `.ahr` / marker, not events. But the
                // recorder pipe answers the native
                // dialog ASYNCHRONOUSLY as it observes the PTY, so we must still
                // DWELL here to give the real agent its window to (a) reach the
                // dialog and (b) continue after the pipe injects the answer. Amp in
                // particular needs its RivetKit bootstrap + tool-lease + tool-run to
                // complete. Hold for the harness `timeout` before tearing down.
                drop(rx_guard);
                info!(
                    "native-TUI auto-answer without an event stream: dwelling up to {:?} to let the \
                     recorder pipe detect + answer the dialog and the agent continue",
                    self.timeout
                );
                // Poll for the round-trip's COMPLETION evidence and return as soon
                // as it lands, instead of always sleeping the full `timeout`. For
                // Amp the definitive completion is: the leased tool ran — the marker
                // file exists AND the proxy framelog carries amp's own
                // `executor_tool_result` (status done). Exiting early once that
                // evidence is present keeps the test bounded (the full flat sleep
                // otherwise burns the whole `timeout` even though the round-trip
                // finished seconds after the pipe answered). If the evidence never
                // appears we still dwell the full window so the caller's .ahr/marker
                // verdict reports the true residual.
                let deadline = std::time::Instant::now() + self.timeout;
                let marker_path = self.working_dir.join("amp-marker");
                // RA-Cursor completion evidence: the SAME real cursor ran the gated
                // shell tool after the pipe answered "Run (once)" — its self-exec'd
                // marker file lands LOCALLY in the recorder working dir. Exit the
                // dwell as soon as it appears so the test stays bounded.
                let cursor_marker_path = self.working_dir.join("cursor-marker.txt");
                // RA-Goose completion evidence: after the recorder pipe answers
                // "Allow", the SAME real goose runs the gated `developer__shell` tool,
                // which appends the marker line to notes.md (the scenario seeds
                // notes.md in the working dir). As soon as that marker lands the
                // round-trip is done — exit the dwell early so the test stays bounded
                // (goose otherwise stays in its post-turn interactive readline loop
                // and never exits on its own).
                let goose_notes_path = self.working_dir.join("notes.md");
                loop {
                    let amp_done = matches!(self.agent_type, AgentType::Amp)
                        && marker_path.exists()
                        && self.amp_framelog_contains("executor_tool_result");
                    let cursor_done =
                        matches!(self.agent_type, AgentType::Cursor) && cursor_marker_path.exists();
                    let goose_done = matches!(self.agent_type, AgentType::Goose)
                        && std::fs::read_to_string(&goose_notes_path)
                            .map(|s| s.contains("Implementing JWT authentication"))
                            .unwrap_or(false);
                    if amp_done || cursor_done || goose_done {
                        info!(
                            "native-TUI auto-answer: round-trip completion evidence present \
                             (marker landed); ending dwell early"
                        );
                        break;
                    }
                    if std::time::Instant::now() >= deadline {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                return Ok(Vec::new());
            }
            anyhow::bail!("Event receiver not available");
        };

        let mut events = Vec::new();
        let start = Instant::now();
        let mut last_event_at = start;
        let mut saw_event = false;

        info!(
            "Collecting events with timeout: {:?}, idle_timeout: {:?}",
            self.timeout, self.idle_timeout
        );

        let overall_deadline = start + self.timeout;

        loop {
            let now = Instant::now();
            let idle_deadline = if saw_event {
                last_event_at + self.idle_timeout
            } else {
                overall_deadline
            };
            let next_deadline = std::cmp::min(overall_deadline, idle_deadline);

            if now >= next_deadline {
                if now >= overall_deadline {
                    warn!(
                        "Overall timeout reached while collecting events ({}ms elapsed)",
                        start.elapsed().as_millis()
                    );
                } else {
                    info!(
                        "Idle timeout reached after last event ({}ms since last event)",
                        last_event_at.elapsed().as_millis()
                    );
                }
                break;
            }

            let wait_duration = if matches!(self.agent_type, AgentType::Gemini | AgentType::Qwen) {
                next_deadline.saturating_duration_since(now).min(Duration::from_millis(100))
            } else {
                next_deadline.saturating_duration_since(now)
            };
            let event_result = tokio::time::timeout(wait_duration, rx.recv()).await;

            match event_result {
                Ok(Some(session_event)) => {
                    let now = Instant::now();
                    debug!(
                        "Received session event: {:?} ({}ms since last)",
                        session_event.entry_type,
                        now.duration_since(last_event_at).as_millis()
                    );
                    last_event_at = now;
                    saw_event = true;

                    // Drain PTY output if capturing
                    if self.capture_terminal_output {
                        self.drain_pty_output();
                    }

                    // Convert SessionFileEvent to TestEvent
                    if let Some(test_event) = Self::convert_session_event(&session_event) {
                        events.push(test_event.clone());

                        // Check if this is a terminal status event
                        if let TestEvent::Status { state, .. } = &test_event {
                            if state.is_terminal() {
                                info!("Received terminal state: {:?}", state);
                                break;
                            }
                        }
                    }
                }
                Ok(None) => {
                    if matches!(self.agent_type, AgentType::Gemini | AgentType::Qwen)
                        && events.is_empty()
                    {
                        anyhow::bail!(
                            "Gemini/Qwen session watcher exited before projecting a semantic event"
                        );
                    }
                    info!("Session watcher channel closed");
                    break;
                }
                Err(_) => {
                    // Timeout, drain PTY output if capturing
                    if self.capture_terminal_output {
                        self.drain_pty_output();
                    }
                    if matches!(self.agent_type, AgentType::Gemini | AgentType::Qwen)
                        && events.is_empty()
                    {
                        self.ensure_ink_runtime_alive(
                            "while waiting for its first projected session event",
                        )
                        .await?;
                    }
                    continue;
                }
            }
        }

        info!("Collected {} events", events.len());
        anyhow::ensure!(
            !matches!(self.agent_type, AgentType::Gemini | AgentType::Qwen) || !events.is_empty(),
            "Gemini/Qwen completed the local provider turn without a projected session event"
        );
        Ok(events)
    }

    /// Convert a SessionFileEvent to a TestEvent.
    fn convert_session_event(event: &SessionFileEvent) -> Option<TestEvent> {
        let ts = event.detected_at;

        match &event.entry_type {
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } => {
                if *is_thinking {
                    Some(TestEvent::Thinking {
                        content: content.clone(),
                        ts,
                    })
                } else {
                    Some(TestEvent::Text {
                        content: content.clone(),
                        ts,
                    })
                }
            }
            SessionEntryType::UserMessage { .. } => {
                // We don't emit user messages as test events
                None
            }
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => Some(TestEvent::ToolUse {
                name: tool_name.clone(),
                args: args.clone(),
                execution_id: tool_id.clone().unwrap_or_else(|| event.event_id.clone()),
                ts,
            }),
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error: _,
            } => Some(TestEvent::ToolResult {
                name: String::new(), // Session file doesn't include tool name in result
                output: content.clone(),
                execution_id: tool_id.clone(),
                ts,
            }),
            SessionEntryType::SessionHeader { .. } => {
                // Session headers are metadata, not test events
                None
            }
            SessionEntryType::Unknown { description } => {
                debug!("Unknown session entry: {}", description);
                None
            }
        }
    }

    /// Kill the agent process.
    ///
    /// If running in recorder mode, this kills the recorder (which also kills
    /// the agent). Otherwise, it kills the PTY child directly.
    async fn kill_agent(&self) -> Result<()> {
        // If using recorder, kill the recorder instead of the PTY child
        if self.use_recorder {
            let recorder_result = self.kill_recorder().await;
            // ...but the recorder is ITSELF spawned in a PTY: the spawn path
            // sets `pty_child` and `pty_output_thread` together, and
            // `kill_recorder` only owns `self.recorder`. Returning early here
            // stranded all four PTY handles — the reader thread was never
            // stopped, joined, or cleared, leaking it for the harness's
            // lifetime. On Windows that was EVERY run: the ConPTY workaround
            // forces recorder mode for every agent except OpenCode/Grok.
            let pty_result = self.release_pty_handles();
            return match (recorder_result, pty_result) {
                (Ok(()), Ok(())) => Ok(()),
                (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
                (Err(recorder), Err(pty)) => {
                    Err(anyhow::anyhow!("recorder: {recorder:#}; pty: {pty:#}"))
                }
            };
        }

        // Take every owned handle up front so teardown continues even when one
        // process operation fails. This prevents a `?` on signal/wait from
        // stranding the PTY reader or writer.
        let mut child = self.pty_child.lock().unwrap().take();
        let master = self.pty_master.lock().unwrap().take();
        let writer = self.pty_writer.lock().unwrap().take();
        let reader_thread = self.pty_output_thread.lock().unwrap().take();
        let mut failures = Vec::new();

        if let Some(child) = child.as_mut() {
            let pid = child.process_id();
            debug!(?pid, "Stopping agent process tree");

            #[cfg(unix)]
            let terminate_result = if let Some(pid) = pid {
                if let Err(error) = ah_recorder::signal_pty_process(pid, libc::SIGTERM) {
                    if error.raw_os_error() == Some(libc::ESRCH) {
                        Ok(())
                    } else {
                        child.kill()
                    }
                } else {
                    Ok(())
                }
            } else {
                child.kill()
            };
            #[cfg(not(unix))]
            let terminate_result = child.kill();
            if let Err(error) = terminate_result {
                failures.push(format!("terminate agent: {error}"));
            }

            let graceful_deadline = Instant::now() + Duration::from_secs(2);
            let mut exited = false;
            while Instant::now() < graceful_deadline {
                match child.try_wait() {
                    Ok(Some(_)) => {
                        exited = true;
                        break;
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                    Err(error) => {
                        failures.push(format!("poll agent after SIGTERM: {error}"));
                        break;
                    }
                }
            }

            if !exited {
                #[cfg(unix)]
                let force_result = if let Some(pid) = pid {
                    if let Err(error) = ah_recorder::signal_pty_process(pid, libc::SIGKILL) {
                        if error.raw_os_error() == Some(libc::ESRCH) {
                            Ok(())
                        } else {
                            child.kill()
                        }
                    } else {
                        Ok(())
                    }
                } else {
                    child.kill()
                };
                #[cfg(not(unix))]
                let force_result = child.kill();
                match force_result {
                    Ok(()) => {
                        if let Err(error) = child.wait() {
                            failures.push(format!("reap force-killed agent: {error}"));
                        }
                    }
                    Err(error) => failures.push(format!("force-kill agent: {error}")),
                }
            }
        }
        if let Some(reader_thread) = reader_thread.as_ref() {
            reader_thread.request_stop();
        }
        drop(child);
        drop(master);
        drop(writer);

        if let Some(reader_thread) = reader_thread {
            // Never drop a live JoinHandle: that detaches the thread. Unix PTY
            // reads are nonblocking and observe the cancellation flag; ConPTY
            // readers are released by the handle closure immediately above.
            if let Err(error) = reader_thread.join() {
                failures.push(format!("join PTY output reader: {error:#}"));
            }
        }
        // The reader may have published the child's final paint while teardown
        // was in progress. Drain only after it has stopped, then drop the
        // thread handle, so diagnostics never lose the last chunks.
        self.drain_pty_output();
        if !failures.is_empty() {
            anyhow::bail!("direct PTY agent cleanup failed: {}", failures.join("; "));
        }
        Ok(())
    }

    /// Release the PTY handles this harness owns and join the output reader.
    ///
    /// Used by the recorder path, where process termination is `kill_recorder`'s
    /// job and only the PTY plumbing is left. The ORDER mirrors the direct-PTY
    /// path and is load-bearing: signal the reader, then drop the master (which
    /// is what releases a ConPTY read blocked in the reader thread), and only
    /// then join. Joining first would deadlock on Windows. Draining last keeps
    /// the child's final paint in the diagnostics.
    fn release_pty_handles(&self) -> Result<()> {
        let child = self.pty_child.lock().unwrap().take();
        let master = self.pty_master.lock().unwrap().take();
        let writer = self.pty_writer.lock().unwrap().take();
        let reader_thread = self.pty_output_thread.lock().unwrap().take();

        if let Some(reader_thread) = reader_thread.as_ref() {
            reader_thread.request_stop();
        }
        drop(child);
        drop(master);
        drop(writer);

        let mut failures = Vec::new();
        if let Some(reader_thread) = reader_thread {
            // Never drop a live JoinHandle: that detaches the thread.
            if let Err(error) = reader_thread.join() {
                failures.push(format!("join PTY output reader: {error:#}"));
            }
        }
        self.drain_pty_output();
        if !failures.is_empty() {
            anyhow::bail!("recorder PTY cleanup failed: {}", failures.join("; "));
        }
        Ok(())
    }

    /// Kill the recorder process.
    ///
    /// This kills the `ah agent record` process, which also terminates the
    /// wrapped agent. The recorder's IPC socket is cleaned up automatically.
    async fn kill_recorder(&self) -> Result<()> {
        // Take the recorder out of the mutex to avoid holding the lock across await
        let recorder = self.recorder.lock().unwrap().take();
        if let Some(mut recorder) = recorder {
            debug!("Killing recorder process");
            recorder.kill().await.context("stop and reap recorder process tree")?;
        }
        Ok(())
    }

    /// Stop the session watcher.
    async fn stop_watcher(&self) -> Result<()> {
        // Take the watcher out of the mutex to avoid holding the lock across await
        let watcher = self.session_watcher.lock().unwrap().take();
        let stop_result = if let Some(mut watcher) = watcher {
            debug!("Stopping session watcher");
            watcher.stop().await.context("stop native-TUI session watcher")
        } else {
            Ok(())
        };
        // The receiver is owned independently of the watcher. Clear it even if
        // the watcher's own shutdown reports an error so cleanup has no hidden
        // live channel/state after returning a failure.
        *self.event_rx.lock().await = None;
        stop_result
    }

    /// Kill the proxy.
    async fn kill_proxy(&self) -> Result<()> {
        // Take the proxy out of the mutex to avoid holding the lock across await
        let proxy = self.proxy.lock().unwrap().take();
        if let Some(proxy) = proxy {
            debug!("Killing LLM API Proxy");
            proxy.kill().await.context("stop native-TUI LLM proxy")?;
        }
        Ok(())
    }
}

#[async_trait(?Send)]
impl TestHarness for NativeTuiHarness {
    async fn send_prompt(&mut self, prompt: &str) -> Result<Vec<TestEvent>> {
        info!("NativeTuiHarness: send_prompt({})", prompt);

        let qwen_interaction_deadline =
            matches!(self.agent_type, AgentType::Qwen).then(|| Instant::now() + self.timeout);
        // Capture the initial prompt BEFORE spawning the agent so command builders
        // that bake the prompt into the launch command line (RA-Goose:
        // `goose run --interactive --text "<prompt>"`) can read it. Only the first
        // prompt is relevant for these single-turn native-TUI round-trips.
        {
            let mut slot = self.initial_prompt.lock().unwrap();
            if slot.is_none() {
                *slot = Some(prompt.to_string());
            }
        }

        // Ensure harness is initialized
        self.initialize().await?;

        // Agent-Capability-Model CM0: execute any native mode-transition events
        // (enterPlanMode / enterMode) the scenario declares for THIS agent BEFORE
        // the scripted turn, so e.g. real Codex is in Plan mode when the mocked
        // LLM emits its Plan-mode-only request_user_input question. Non-matching
        // agents resolve to a benign skip and inject nothing.
        let mode_entries = self.resolved_native_mode_entries()?;
        for mechanism in &mode_entries {
            self.inject_mode_entry(mechanism).await?;
            // Give the agent time to switch modes / redraw before the next input.
            tokio::time::sleep(Duration::from_millis(1200)).await;
        }

        // RA-Amp: gate the prompt injection on amp's COMPOSER READINESS instead of a
        // blind fixed sleep. amp is a Bun/Ink TUI whose composer only accepts input
        // AFTER its engine WS connects + the executor bootstrap completes (~7-12s
        // standalone, longer under host contention). A single blind inject at a
        // fixed offset races that bootstrap and is silently dropped — leaving amp's
        // composer empty and no turn started (framelog frozen at engine-init, no
        // `client_append_user_msg`). See `send_amp_prompt_readiness_gated`.
        if matches!(self.agent_type, AgentType::Amp) {
            self.send_amp_prompt_readiness_gated(prompt).await?;
        } else if matches!(self.agent_type, AgentType::Cursor) {
            // RA-Cursor: cursor's composer stays interactive (AH_CURSOR_TYPED_PROMPT),
            // so TYPE the prompt into it, GATED on the composer actually rendering on
            // the recorder screen (like the amp arm), instead of a blind inject.
            self.send_cursor_prompt_screen_gated(prompt).await?;
        } else if matches!(self.agent_type, AgentType::Gemini | AgentType::Qwen) {
            if matches!(self.agent_type, AgentType::Qwen) {
                self.wait_for_qwen_composer_until(
                    qwen_interaction_deadline
                        .context("Qwen interaction deadline was not initialized")?,
                )
                .await?;
            } else {
                self.wait_for_native_composer().await?;
            }
            self.send_ink_prompt(prompt).await?;
        } else if matches!(
            self.agent_type,
            AgentType::Codex
                | AgentType::ClaudeCode
                | AgentType::Copilot
                | AgentType::Zcode
                | AgentType::MinimaxCode
        ) {
            self.wait_for_native_composer().await?;
            self.send_screen_gated_prompt(prompt).await?;
        } else if matches!(self.agent_type, AgentType::AntiGravity) {
            self.wait_for_antigravity_composer().await?;
            self.send_screen_gated_prompt(prompt).await?;
        } else if matches!(self.agent_type, AgentType::Goose)
            && self.use_recorder
            && self.native_tui_auto_answer
        {
            // RA-Goose: the prompt was already delivered to real goose as the
            // `goose run --interactive --text "<prompt>"` LAUNCH argument (see the
            // Goose arm of `build_agent_command_string`), so goose runs its first turn
            // (mock LLM → gated shell tool → cliclack confirmation) on its own. Do NOT
            // re-inject it into goose's post-turn readline loop — that would type the
            // whole task text as a SECOND user message after the round-trip. The
            // recorder's auto-answer pipe handles the confirmation; nothing to send
            // here. (The `.ahr` + notes.md marker are the authoritative verdict.)
            info!(
                "RA-Goose: initial prompt delivered via `goose run --interactive --text`; \
                 skipping the redundant PTY inject"
            );
        } else if matches!(self.agent_type, AgentType::Goose) {
            // Every non-RA Goose path (direct PTY, and the recorder without
            // auto-answer) types into goose's own composer. Goose paints its
            // banner ~65 ms BEFORE that composer exists and its first byte only
            // ~1.5 s after spawn on an idle host, so the blind settle this
            // replaces dropped the prompt under load: the session row was
            // created, `messages` stayed empty, the proxy saw no request at all,
            // and the test died on its 60 s event timeout.
            self.wait_for_native_composer().await?;
            self.send_screen_gated_prompt(prompt).await?;
        } else {
            // Send the prompt to the agent via PTY
            self.send_pty_input(prompt)?;
        }

        // Wait for the agent to start processing and create a session file.
        // Some agents (like OpenCode 1.1.x) only create session files when they
        // receive a user message, so we need to wait after sending the prompt.
        // TUI applications may need extra time to:
        // 1. Process the PTY input
        // 2. Send the request to the LLM API
        // 3. Create/update session files
        if matches!(self.agent_type, AgentType::Gemini | AgentType::Qwen) {
            self.wait_for_ink_provider_request().await?;
        } else {
            tokio::time::sleep(Duration::from_millis(3000)).await;
        }

        // Start the session file watcher if not already running.
        // This is done lazily because session files may not exist until after
        // the agent receives its first prompt.
        //
        // Under native-TUI auto-answer, the round-trip asserts on the recorder's
        // `.ahr` (and, for RA-Amp, the leased tool's marker + the proxy framelog),
        // NOT on session-file events — and some agents (Amp) never write a
        // watchable transcript file in time (amp caches threads under
        // ~/.local/share/amp/threads only after a turn commits). A session-file
        // timeout must therefore NOT abort the drive: proceed without an event
        // stream so the recorder pipe still gets its window to detect + answer the
        // native dialog. Mirrors the non-fatal watcher-creation handling in
        // `start_session_watcher`.
        if self.session_watcher.lock().unwrap().is_none() {
            match self.start_session_watcher().await {
                Ok(()) => {}
                Err(e) if self.native_tui_auto_answer => {
                    warn!(
                        "No session file for the native-TUI auto-answer drive ({e}); proceeding \
                         without an event stream (the round-trip asserts on the .ahr / marker, \
                         not session events)"
                    );
                }
                Err(e) => return Err(e),
            }
        }

        // Collect events from the session watcher
        let events = self.collect_events().await?;

        // Store events
        self.all_events.lock().unwrap().extend(events.clone());

        // Extract stop reason from final status if present
        if let Some(TestEvent::Status { state, .. }) = events.last() {
            *self.last_stop_reason.lock().unwrap() = Some(match state {
                TestState::Completed => StopReason::EndTurn,
                TestState::Failed => StopReason::EndTurn,
                TestState::Cancelled => StopReason::Cancelled,
                _ => StopReason::EndTurn,
            });
        }

        Ok(events)
    }

    fn last_stop_reason(&self) -> Option<StopReason> {
        *self.last_stop_reason.lock().unwrap()
    }

    async fn cleanup(&mut self) -> Result<()> {
        info!("NativeTuiHarness: cleanup");

        // Attempt every owned component even when an earlier shutdown fails.
        // Returning on the first error used to strand the remaining children.
        let mut failures = Vec::new();
        if let Err(error) = self.stop_watcher().await {
            failures.push(format!("watcher: {error:#}"));
        }
        if let Err(error) = self.kill_agent().await {
            failures.push(format!("agent: {error:#}"));
        }
        if self.capture_terminal_output && self.use_recorder {
            if let Err(error) = self.project_finalized_recorder_output() {
                failures.push(format!("recorder output projection: {error:#}"));
            }
        }
        if let Err(error) = self.kill_proxy().await {
            failures.push(format!("proxy: {error:#}"));
        }

        // A dynamically assigned port belongs to the terminated child. Restore
        // the requested value so any later initialization starts from port 0
        // rather than exposing or attempting to reuse a stale ephemeral port.
        self.effective_proxy_port.store(self.requested_proxy_port, Ordering::Release);

        self.initialized.store(false, Ordering::Relaxed);

        if !failures.is_empty() {
            anyhow::bail!("native-TUI cleanup failed: {}", failures.join("; "));
        }

        info!("NativeTuiHarness cleanup complete");
        Ok(())
    }
}

impl NativeTuiHarness {
    /// Start only the deterministic `llm-api-proxy test-server` for this
    /// harness's agent type and scenario file, returning the bound loopback
    /// port. Used by real-terminal (`tmux`) parity tests that drive the agent
    /// directly in an external terminal emulator instead of an in-process PTY.
    pub async fn start_scenario_proxy(&self) -> Result<u16> {
        self.start_proxy().await?;
        Ok(self.effective_proxy_port())
    }

    /// Stop the deterministic `llm-api-proxy test-server` started by
    /// [`Self::start_scenario_proxy`].
    pub async fn stop_scenario_proxy(&self) -> Result<()> {
        self.kill_proxy().await?;
        self.effective_proxy_port.store(self.requested_proxy_port, Ordering::Release);
        Ok(())
    }

    /// Start the agent's native TUI without typing anything into it (the
    /// native-cast driver's idle recording, tests/native_cast.rs). An agent
    /// whose launch carries its first prompt starts with none.
    pub async fn start_native_tui(&self) -> Result<()> {
        self.initialize().await
    }

    /// Type `text` into the running native TUI one character at a time, a
    /// keystroke every `per_char`, without submitting it.
    pub async fn type_into_native_tui(&self, text: &str, per_char: Duration) -> Result<()> {
        for ch in text.chars() {
            self.send_recorder_input_raw(ch.encode_utf8(&mut [0; 4]))?;
            tokio::time::sleep(per_char).await;
        }
        Ok(())
    }

    /// The native TUI's screen as the recording has it so far (the recorder
    /// flushes in chunks, so it can lag the live terminal by a moment).
    pub fn native_tui_screen(&self) -> Option<String> {
        self.current_terminal_screen_text()
    }

    /// Whether the recorder (and so the agent under it) is still running.
    pub fn native_tui_is_running(&self) -> bool {
        self.recorder
            .lock()
            .unwrap()
            .as_mut()
            .is_some_and(|recorder| recorder.is_running())
    }

    /// Path to the proxy's recorded request trace for diagnostics.
    pub fn proxy_request_log(&self) -> PathBuf {
        self.proxy_request_log_path()
    }

    /// Path to the proxy's stdout/stderr process log for diagnostics.
    pub fn proxy_process_log(&self) -> PathBuf {
        self.proxy_process_log_path()
    }

    /// Prepare all isolated home/config/credential fixtures for `self.agent_type`
    /// pointed at the active proxy port and return the shell command string that
    /// launches the agent in interactive native-TUI mode.
    pub fn prepare_isolated_native_command_string(&self) -> Result<String> {
        if matches!(self.agent_type, AgentType::OpenCode) {
            let needs_config = self.opencode_config_path.lock().unwrap().is_none();
            if needs_config {
                let config_path = config_gen::generate_opencode_config_with_options(
                    &self.working_dir,
                    &config_gen::ConfigOptions::new()
                        .with_proxy_port(self.effective_proxy_port())
                        .with_session_id(uuid::Uuid::new_v4().to_string())
                        .with_api_style(self.agent_type.preferred_api_style())
                        .with_gate_permissions(false),
                )
                .context("generate isolated OpenCode config for native TUI parity")?;
                *self.opencode_config_path.lock().unwrap() = Some(config_path);
            }
            let cmd = self.build_agent_command_string()?;
            return Ok(format!("OPENCODE_DISABLE_DEFAULT_PLUGINS=true {cmd}"));
        }
        self.build_agent_command_string()
    }

    /// Return `true` when `screen` (captured from a real terminal or `vt100`
    /// buffer) shows a mounted, ready interactive composer for `self.agent_type`.
    pub fn is_composer_ready_on_screen(&self, screen: &str) -> bool {
        let lower = screen.to_ascii_lowercase();
        match self.agent_type {
            AgentType::Codex => Self::codex_composer_ready_for_model(screen, self.codex_model()),
            AgentType::ClaudeCode => {
                Self::claude_composer_ready_for_model(screen, self.claude_model())
            }
            AgentType::Gemini => Self::gemini_composer_ready_on_screen(screen),
            AgentType::Qwen => Self::qwen_composer_ready_on_screen(screen),
            AgentType::AntiGravity => {
                Self::antigravity_composer_ready_on_screen(screen)
                    || (screen.contains("Antigravity CLI")
                        && screen.contains('>')
                        && !lower.contains("signing in"))
            }
            AgentType::Copilot => {
                if let Some(version) = self.copilot_version() {
                    Self::copilot_composer_ready_in_output(screen, &version)
                } else {
                    screen.contains("Copilot")
                        && (screen.contains("Describe a task to get started.")
                            || screen.contains('❯'))
                        && !lower.contains("confirm folder trust")
                }
            }
            AgentType::Goose => Self::goose_composer_ready_on_screen(screen),
            AgentType::Zcode => Self::zcode_composer_ready_on_screen(screen),
            AgentType::Amp => {
                lower.contains("for shortcuts") || screen.contains('›') || screen.contains('▌')
            }
            AgentType::Cursor => {
                !lower.contains("do you trust")
                    && !lower.contains("trust this workspace")
                    && (screen.contains("Plan, search, build anything")
                        || (screen.contains("Cursor Agent") && screen.contains('→'))
                        || Self::composer_or_prompt_area(&lower))
            }
            AgentType::Grok => {
                !screen.trim().is_empty()
                    && (screen.contains('❯')
                        || screen.contains('›')
                        || screen.contains('>')
                        || lower.contains("type your message")
                        || lower.contains("ask anything"))
            }
            AgentType::OpenCode => {
                !screen.trim().is_empty()
                    && (lower.contains("ask anything")
                        || lower.contains("opencode")
                        || lower.contains("ctrl+p")
                        || screen.contains('┃')
                        || screen.contains('❯'))
            }
            AgentType::MinimaxCode => Self::minimax_code_composer_ready_on_screen(screen),
            AgentType::MockAgent => false,
        }
    }

    /// M14 human path: send `prompt`, wait for the agent to render + PARK its
    /// native-TUI question, then deliver `answer` (option label) as a HUMAN answer
    /// through the recorder's `deliver_answer` seam, and collect events until the
    /// same agent continues. Requires recorder mode with `native_tui_auto_answer`
    /// OFF (so the pipe parks for a human rather than auto-answering).
    ///
    /// The answer is delivered a few times across a window because the harness
    /// cannot observe the pipe's park state over the fire-and-forget socket:
    /// `deliver_answer` is a no-op until the question is parked, so re-sending
    /// covers render/park timing under host load without double-answering (once
    /// resumed, the pipe is Idle and further deliveries are no-ops).
    pub async fn send_prompt_delivering_human_answer(
        &mut self,
        prompt: &str,
        answer: &str,
    ) -> Result<Vec<TestEvent>> {
        info!("NativeTuiHarness: send_prompt_delivering_human_answer({prompt}, {answer})");
        anyhow::ensure!(
            self.use_recorder && self.native_tui_question_flow && !self.native_tui_auto_answer,
            "human native-TUI answer delivery requires recorder-backed question flow with auto-answer disabled"
        );
        let deadline = Instant::now() + self.timeout;
        self.initialize().await?;

        let mode_entries = self.resolved_native_mode_entries()?;
        for mechanism in &mode_entries {
            self.inject_mode_entry(mechanism).await?;
            tokio::time::sleep(Duration::from_millis(1200)).await;
        }

        if matches!(self.agent_type, AgentType::Gemini | AgentType::Qwen) {
            self.wait_for_native_composer_until(deadline).await?;
            self.send_ink_prompt(prompt).await?;
        } else if matches!(
            self.agent_type,
            AgentType::Codex | AgentType::ClaudeCode | AgentType::MinimaxCode
        ) {
            self.wait_for_native_composer_until(deadline).await?;
            self.send_screen_gated_prompt_until(prompt, deadline).await?;
        } else {
            self.send_pty_input(prompt)?;
        }

        // The AHR stream is the authoritative surface for this flow. Wait until
        // the production recognizer sees the parked question, deliver the answer,
        // and finish as soon as the current screen advances away from it. This
        // replaces the unrelated 90-second transcript search and fixed retry
        // sleeps that previously consumed the matrix timeout.
        let mut saw_proxy_request = false;
        let mut saw_question = false;
        let mut delivered_answer = false;
        let mut next_delivery_at = Instant::now();
        loop {
            saw_proxy_request |= self.proxy_received_agent_request();
            let read_error = match self.current_recorded_question() {
                Ok(Some(question)) => {
                    if !saw_question {
                        info!(
                            recognized_prompt = %question.prompt,
                            "human native-TUI question rendered and parked"
                        );
                    }
                    saw_question = true;
                    if Instant::now() >= next_delivery_at {
                        self.deliver_human_answer(answer)
                            .await
                            .context("deliver answer to parked native-TUI question")?;
                        delivered_answer = true;
                        next_delivery_at = Instant::now() + Duration::from_millis(300);
                    }
                    None
                }
                Ok(None) if saw_question && delivered_answer && saw_proxy_request => {
                    info!(
                        "human native-TUI prompt reached the proxy, question rendered, answer was \
                         delivered, and the question surface advanced"
                    );
                    return Ok(Vec::new());
                }
                Ok(None) => None,
                Err(error) => Some(error),
            };

            if Instant::now() >= deadline {
                let detail = read_error
                    .map(|error| format!("; last live-recording error: {error:#}"))
                    .unwrap_or_default();
                let phase = if saw_proxy_request {
                    "question-render-or-recognition (proxy received an agent request)"
                } else {
                    "agent-startup-or-input (proxy received no agent request; parser detection was not reached)"
                };
                anyhow::bail!(
                    "native-TUI human question did not complete within {:?} \
                     (proxy_request={saw_proxy_request}, rendered={saw_question}, \
                      answer_delivered={delivered_answer}, phase={phase}){detail}",
                    self.timeout,
                );
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// Builder for NativeTuiHarness.
///
/// # Recorder Integration
///
/// The builder supports using `ah agent record` as a PTY wrapper for improved
/// testing capabilities:
///
/// ```rust,ignore
/// let harness = NativeTuiHarnessBuilder::new(scenario_path)
///     .agent_type(AgentType::OpenCode)
///     .use_recorder(true)
///     .ahr_output_file("/tmp/test.ahr")
///     .build()
///     .await?;
/// ```
///
/// When recorder is enabled:
/// - Agent runs under `ah agent record` wrapper
/// - PTY input/output is captured with byte-perfect accuracy
/// - Snapshot boundaries can be recorded to .ahr file
/// - Events can be streamed via task manager socket
pub struct NativeTuiHarnessBuilder {
    scenario_path: PathBuf,
    agent_type: AgentType,
    working_dir: Option<PathBuf>,
    timeout: Duration,
    idle_timeout: Duration,
    proxy_port: Option<u16>,
    capture_terminal_output: bool,

    /// Enable `ah agent record` wrapper for PTY management.
    ///
    /// When enabled, the agent is spawned under `ah agent record` which provides:
    /// - Byte-perfect PTY capture with vt100 parsing
    /// - IPC socket for snapshot notifications and input injection
    /// - .ahr file output for replay/debugging
    /// - Event streaming via task manager socket
    use_recorder: bool,

    /// Path for .ahr output file when using recorder.
    ///
    /// If not set, recording is disabled but the recorder wrapper is still used
    /// for its IPC and event streaming capabilities.
    ahr_output_file: Option<PathBuf>,

    /// Task manager socket path for event streaming when using recorder.
    task_manager_socket: Option<PathBuf>,

    /// When set, the harness assumes a proxy is already listening on
    /// `proxy_port` and skips its own `start_proxy()` step. Configured via
    /// [`Self::with_external_proxy`].
    external_proxy: bool,

    /// Enable the recorder's unattended native-TUI question pipe
    /// (Agent-Question-Automation M12). Requires `use_recorder`.
    native_tui_auto_answer: bool,

    /// Enable the recorder-backed native question command/session setup for
    /// either Manager auto-answer or human answer delivery.
    native_tui_question_flow: bool,

    /// Optional recorder PTY geometry (cols, rows). When set, overrides the
    /// default 120x40 recorder size. Only meaningful with `use_recorder`.
    recorder_size: Option<(u16, u16)>,
    /// See [`Self::recorder_llm_traffic`].
    recorder_notification_socket: Option<PathBuf>,
    recorder_session_id: Option<String>,
    /// The model the native Codex / Claude launch asks for, instead of the
    /// smoke constants (see [`NativeTuiHarnessBuilder::native_model`]).
    native_model: Option<String>,

    /// Optional pinned agent launch (a specific installed version). See
    /// [`NativeTuiHarness::agent_launch_override`]. Set via
    /// [`Self::agent_launch_override`]; only takes effect with `use_recorder`.
    agent_launch_override: Option<ResolvedAgentLaunch>,
}

impl NativeTuiHarnessBuilder {
    /// Create a new builder with the scenario path.
    pub fn new(scenario_path: PathBuf) -> Self {
        Self {
            scenario_path,
            agent_type: AgentType::OpenCode,
            working_dir: None,
            timeout: DEFAULT_TIMEOUT,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            proxy_port: None,
            capture_terminal_output: false,
            use_recorder: false,
            ahr_output_file: None,
            task_manager_socket: None,
            external_proxy: false,
            native_tui_auto_answer: false,
            native_tui_question_flow: false,
            recorder_size: None,
            recorder_notification_socket: None,
            recorder_session_id: None,
            native_model: None,
            agent_launch_override: None,
        }
    }

    /// Pin the agent to a specific installed version (Agent-Test-Matrix-
    /// Completion M8 native-TUI latest-version matrix).
    ///
    /// `launch` is a resolved per-version launch from
    /// [`crate::version_matrix::resolve_agent_launch_in_install`] — either a
    /// native binary (`<install_dir>/bin/gemini`) or an npm node-wrap (`node
    /// <install_dir>/node_modules/.../cli.js`). The harness substitutes it for
    /// the bare agent name in the recorder's command string, so the pinned build
    /// runs with no PATH lookup in between. Only takes effect with
    /// `use_recorder` (implied by `native_tui_auto_answer`).
    pub fn agent_launch_override(mut self, launch: ResolvedAgentLaunch) -> Self {
        self.agent_launch_override = Some(launch);
        self
    }

    /// Keep the session's LLM traffic in the `.ahr`: the recorder connects to
    /// the forwarding proxy's notification socket (the proxy runs with
    /// `--record-llm-traffic-in-ahr`, typically as the
    /// [`Self::with_external_proxy`]), and records under `session_id`.
    pub fn recorder_llm_traffic(
        mut self,
        notification_socket: impl Into<PathBuf>,
        session_id: impl Into<String>,
    ) -> Self {
        self.recorder_notification_socket = Some(notification_socket.into());
        self.recorder_session_id = Some(session_id.into());
        self
    }

    /// The model the native Codex / Claude launch asks for (e.g. the model a
    /// scenario's mock serves), instead of the smoke constants.
    pub fn native_model(mut self, model: impl Into<String>) -> Self {
        self.native_model = Some(model.into());
        self
    }

    /// Pin the recorder PTY geometry (columns, rows) used when spawning under
    /// `ah agent record`. Only meaningful with `use_recorder`.
    pub fn recorder_size(mut self, cols: u16, rows: u16) -> Self {
        self.recorder_size = Some((cols, rows));
        self
    }

    /// Set the agent type.
    pub fn agent_type(mut self, agent_type: AgentType) -> Self {
        self.agent_type = agent_type;
        self
    }

    /// Set the working directory.
    pub fn working_dir(mut self, dir: PathBuf) -> Self {
        self.working_dir = Some(dir);
        self
    }

    /// Set the timeout.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Set the idle timeout.
    pub fn idle_timeout(mut self, idle_timeout: Duration) -> Self {
        self.idle_timeout = idle_timeout;
        self
    }

    /// Set a proxy port explicitly.
    ///
    /// When omitted, an internally managed proxy binds port 0 and reports the
    /// OS-assigned port after it owns the listener. A nonzero explicit port
    /// retains fixed-port behavior; explicitly passing zero also requests a
    /// child-assigned port.
    pub fn proxy_port(mut self, port: u16) -> Self {
        self.proxy_port = Some(port);
        self
    }

    /// Point the harness at an externally-managed LLM API Proxy already
    /// listening on `port`. The harness will spawn the agent with its API
    /// endpoint pointed at that port but will NOT spawn or stop its own
    /// proxy process; lifecycle ownership stays with the caller.
    ///
    /// Use this when you need to wire a custom proxy topology, e.g., a
    /// chained MITM-style proxy in front of a scenario-driven backend.
    /// The scenario file you pass to the builder is still used for session
    /// seeding and event matching, but is NOT served by an internal proxy.
    pub fn with_external_proxy(mut self, port: u16) -> Self {
        self.proxy_port = Some(port);
        self.external_proxy = true;
        self
    }

    /// Enable terminal output capture for output matcher comparison.
    ///
    /// When enabled, the harness will capture terminal output and make it
    /// available for processing through the output matcher. This is useful
    /// for parity testing between session watcher events and output matcher
    /// events.
    pub fn capture_terminal_output(mut self, capture: bool) -> Self {
        self.capture_terminal_output = capture;
        self
    }

    /// Enable `ah agent record` wrapper for PTY management.
    ///
    /// When enabled, the agent is spawned under `ah agent record` which provides:
    /// - Byte-perfect PTY capture with vt100 parsing
    /// - IPC socket for snapshot notifications and input injection
    /// - .ahr file output for replay/debugging
    /// - Event streaming via task manager socket
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let harness = NativeTuiHarnessBuilder::new(scenario_path)
    ///     .use_recorder(true)
    ///     .ahr_output_file("/tmp/test.ahr")
    ///     .build()
    ///     .await?;
    /// ```
    pub fn use_recorder(mut self, use_recorder: bool) -> Self {
        self.use_recorder = use_recorder;
        self
    }

    /// Enable the recorder's unattended native-TUI question pipe
    /// (Agent-Question-Automation M12). Implies (and requires) `use_recorder`:
    /// the agent runs under `ah agent record --native-tui-auto-answer`, so a
    /// question the real agent renders on its terminal is detected, parked, and
    /// answered by the Manager injecting the selection keystrokes into the PTY.
    pub fn native_tui_auto_answer(mut self, enabled: bool) -> Self {
        self.native_tui_auto_answer = enabled;
        if enabled {
            self.use_recorder = true;
            self.native_tui_question_flow = true;
        }
        self
    }

    /// Enable the recorder-backed native-TUI question flow without enabling
    /// unattended answering. This is the human-answer mode: the recorder parks
    /// the rendered question until `DeliverQuestionAnswer` arrives.
    pub fn native_tui_question_flow(mut self, enabled: bool) -> Self {
        self.native_tui_question_flow = enabled;
        if enabled {
            self.use_recorder = true;
        } else {
            self.native_tui_auto_answer = false;
        }
        self
    }

    /// Set the path for .ahr output file when using recorder.
    ///
    /// This enables recording to the specified file. The .ahr file contains:
    /// - PTY output stream (byte-perfect)
    /// - Snapshot records with vt100 state
    /// - Timing information
    ///
    /// Relative paths are resolved against the harness working directory, the
    /// same base used by the recorder child.
    ///
    /// Use this for:
    /// - Debugging test failures with replay
    /// - Snapshot boundary verification
    /// - Cross-source event consistency testing
    pub fn ahr_output_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.ahr_output_file = Some(path.into());
        self
    }

    /// Set the task manager socket path for event streaming when using recorder.
    ///
    /// Events will be streamed to this socket in addition to being recorded
    /// in the .ahr file. This enables real-time event processing during tests.
    pub fn task_manager_socket(mut self, path: impl Into<PathBuf>) -> Self {
        self.task_manager_socket = Some(path.into());
        self
    }

    /// Build the harness.
    pub async fn build(self) -> Result<NativeTuiHarness> {
        if !self.agent_type.supports_native_tui() {
            anyhow::bail!("{:?} does not support NativeTuiHarness", self.agent_type);
        }

        if matches!(self.agent_type, AgentType::Grok)
            && get_matcher_for_agent(&self.agent_type.to_ah_core_type()).is_none()
        {
            anyhow::bail!("Grok NativeTuiHarness requires a Grok output matcher");
        }

        // Load scenario
        let scenario =
            Scenario::from_file(&self.scenario_path).context("Failed to load scenario")?;

        // Determine working directory
        let working_dir = self
            .working_dir
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

        // Let an internally managed proxy bind port 0 itself by default. Picking
        // and releasing a temporary listener here creates a TOCTOU window where
        // another full-suite test can claim the selected port before the child
        // starts.
        let requested_proxy_port = self.proxy_port.unwrap_or(0);

        // On Windows, agents that are driven through a real PTY go via the
        // recorder wrapper to work around ConPTY EOF issues where the PTY reader
        // returns immediately. The `ah agent record` wrapper handles this with a
        // direct spawn bypass.
        //
        // OpenCode and Grok are exempt because their direct path never opens a
        // PTY at all: `spawn_agent_pty` returns early for them and `send_prompt`
        // instead runs a single-turn native CLI command (`opencode run` /
        // `grok -p`) over ordinary piped stdio. That piped stdio is what fills
        // `captured_output` (see `capture_grok_output`). Forcing them onto the
        // recorder diverts them away from that path, so the terminal output the
        // tests assert on is never captured — while the ConPTY rationale above
        // does not apply to them in the first place.
        let windows_needs_recorder =
            cfg!(windows) && !matches!(self.agent_type, AgentType::OpenCode | AgentType::Grok);
        let use_recorder = windows_needs_recorder
            || self.use_recorder
            || self.agent_type.native_tui_requires_recorder();

        // Composer-driven prompt injection is gated on the recorder's live
        // vt100 screen for Codex, Claude, AntiGravity, and Goose.
        // Always retain an AHR for that gate, including implicit Windows
        // recorder fallback paths whose callers did not request a recording.
        // The generated path is unique and remains inside the isolated test
        // workspace. Normalize every relative recorder path against the same
        // canonical cwd that RecorderHandle applies to its child; otherwise the
        // recorder and readiness reader resolve two different files.
        let ahr_output_file = match self.ahr_output_file {
            Some(path) if use_recorder && path.is_relative() => {
                let canonical_working_dir =
                    dunce::canonicalize(&working_dir).with_context(|| {
                        format!(
                            "canonicalize recorder working directory {} for relative AHR output",
                            working_dir.display()
                        )
                    })?;
                Some(canonical_working_dir.join(path))
            }
            Some(path) => Some(path),
            None if use_recorder
                && (uses_recorder_screen_gate(self.agent_type) || self.capture_terminal_output) =>
            {
                let canonical_working_dir =
                    dunce::canonicalize(&working_dir).with_context(|| {
                        format!(
                            "canonicalize composer-gated recorder working directory {}",
                            working_dir.display()
                        )
                    })?;
                Some(canonical_working_dir.join(format!(
                    ".native-tui-{}-readiness-{}.ahr",
                    self.agent_type.proxy_agent_type(),
                    uuid::Uuid::new_v4()
                )))
            }
            None => None,
        };

        let mut harness = NativeTuiHarness::new(
            self.agent_type,
            scenario,
            self.scenario_path,
            working_dir,
            self.timeout,
            self.idle_timeout,
            requested_proxy_port,
            self.capture_terminal_output,
            use_recorder,
            ahr_output_file,
            self.task_manager_socket,
            self.external_proxy,
        );
        harness.set_native_tui_auto_answer(self.native_tui_auto_answer);
        harness.set_native_tui_question_flow(self.native_tui_question_flow);
        harness.set_agent_launch_override(self.agent_launch_override);
        if let Some((cols, rows)) = self.recorder_size {
            harness.set_recorder_size(cols, rows);
        }
        harness
            .set_recorder_llm_traffic(self.recorder_notification_socket, self.recorder_session_id);
        harness.set_native_model(self.native_model);
        Ok(harness)
    }
}

/// Send one command frame to a recorder's session socket at `socket_path` and
/// keep the connection until the recorder acknowledges it
/// ([`ah_core::session_control::send_acknowledged`]).
///
/// Closing right after the write lost frames two ways: on macOS the recorder
/// refuses a peer that has already closed when it is accepted (it attests
/// peers by a pid the kernel stops reporting then; `specs/Auto-Daemonization.md`, the session socket's steering rule),
/// and a Windows named pipe can discard bytes its reader had not consumed when
/// the writing end is closed. Waiting for the answer avoids both, and replaces
/// the backlog drain and the half-close these clients used before.
///
/// A refused or unapplied frame is an error; an unconfirmed one (a recorder
/// that predates acknowledgements, or no answer in time) is logged and
/// accepted.
async fn send_recorder_command(
    socket_path: &std::path::Path,
    recorder_output_hint: &str,
    frame: ah_core::task_manager_wire::TaskManagerMessage,
    what: &str,
) -> Result<()> {
    let mut socket = ah_ipc::connect(socket_path).await.with_context(|| {
        format!(
            "connect recorder session socket {}; {recorder_output_hint}",
            socket_path.display()
        )
    })?;
    let outcome = ah_core::session_control::send_acknowledged(
        &mut socket,
        std::slice::from_ref(&frame),
        ah_core::session_control::SESSION_CONTROL_ACK_TIMEOUT,
    )
    .await
    .with_context(|| format!("send {what} frame; {recorder_output_hint}"))?
    .into_result()
    .with_context(|| format!("{what} frame dropped; {recorder_output_hint}"))?;
    if let ah_core::session_control::SessionControlOutcome::Unconfirmed(reason) = outcome {
        tracing::warn!(%reason, what, "recorder did not confirm a session-socket command");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A prompt MiniMax Code receives while its "Starting server..." spinner
    /// runs becomes a two-line "Long draft" that is never sent, and a bare
    /// `>`/`›` (the banner, a typed draft) is no proof of a mounted composer.
    /// Only the empty-prompt placeholder with the spinner gone counts.
    #[test]
    fn minimax_code_composer_ready_only_after_server_start() {
        let starting = "\u{2827} Starting server...\n\u{203a} Ask Mcode to do anything\n";
        let ready = "Start \u{b7} @ file or Plugin \u{b7} / autocomplete\n\
                     \u{203a} Ask Mcode to do anything\n~ \u{2502} Full access\n";
        let typed = "Prompt \u{b7} Enter send\n\u{203a} Add authentication to the API\n";
        let banner_only = "\u{256d}\u{2500} v0.7.9 \u{2500} \u{25cf} Ready \u{2500}\u{256e}\n>";
        assert!(!NativeTuiHarness::minimax_code_composer_ready_on_screen(
            starting
        ));
        assert!(NativeTuiHarness::minimax_code_composer_ready_on_screen(
            ready
        ));
        assert!(!NativeTuiHarness::minimax_code_composer_ready_on_screen(
            typed
        ));
        assert!(!NativeTuiHarness::minimax_code_composer_ready_on_screen(
            banner_only
        ));
        assert!(uses_recorder_screen_gate(AgentType::MinimaxCode));
    }

    #[test]
    fn claude_onboarding_seed_carries_caller_supplied_release_version() {
        let log =
            NativeTuiTestLog::new("claude_onboarding_seed_carries_caller_supplied_release_version")
                .expect("unique test log");
        let home = TempDir::new().expect("temp home");
        let repo = TempDir::new().expect("temp repo");
        write_claude_onboarding_skip(home.path(), repo.path(), "test-session", "9.9.9-test")
            .expect("seed onboarding config");
        let raw = fs::read_to_string(home.path().join(".claude.json")).expect("read seed");
        let _ = log.append(format!("seed={raw}"));
        let config: serde_json::Value = serde_json::from_str(&raw).expect("seed is JSON");
        // A stale hardcoded pair presents every newer release as an update and
        // parks the PTY on post-update dialogs (2.1.272: "Try the new
        // fullscreen renderer?"), so the seeded release must be exactly what
        // the caller passed — the version assertion proves the driven binary
        // to be — never a literal.
        assert_eq!(config["lastOnboardingVersion"], "9.9.9-test");
        assert_eq!(config["lastReleaseNotesSeen"], "9.9.9-test");
        assert_eq!(config["hasCompletedOnboarding"], true);
    }

    // Only the `cfg(unix)` Gemini discovery test hashes a workspace path or
    // names `Uuid` unqualified, so both imports are gated the same way their
    // uses are. (The log helper below spells `uuid::Uuid::new_v4()` in full and
    // so does not depend on the import.)
    #[cfg(unix)]
    use sha2::{Digest as _, Sha256};
    use std::sync::atomic::AtomicUsize;
    use tempfile::TempDir;
    #[cfg(unix)]
    use uuid::Uuid;

    struct NativeTuiTestLog {
        path: PathBuf,
    }

    impl NativeTuiTestLog {
        fn new(test_name: &str) -> Result<Self> {
            let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target")
                .join("test-logs")
                .join("native_tui_harness");
            fs::create_dir_all(&log_dir)
                .with_context(|| format!("create test log directory {}", log_dir.display()))?;
            let path = log_dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
            let mut file = std::fs::File::create(&path)
                .with_context(|| format!("create unique test log {}", path.display()))?;
            std::io::Write::write_all(&mut file, format!("test={test_name}\n").as_bytes())
                .with_context(|| format!("initialize test log {}", path.display()))?;
            Ok(Self { path })
        }

        fn append(&self, line: impl AsRef<str>) -> Result<()> {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&self.path)
                .with_context(|| format!("open test log {}", self.path.display()))?;
            std::io::Write::write_all(&mut file, line.as_ref().as_bytes())
                .with_context(|| format!("append test log {}", self.path.display()))?;
            std::io::Write::write_all(&mut file, b"\n")
                .with_context(|| format!("finish test log line {}", self.path.display()))?;
            Ok(())
        }

        fn failure_hint(&self) -> String {
            let size = fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} ({} bytes)", self.path.display(), size)
        }
    }

    impl Drop for NativeTuiTestLog {
        #[allow(clippy::disallowed_methods)] // Test output reports the full-log path and size.
        fn drop(&mut self) {
            println!("test log: {}", self.failure_hint());
        }
    }

    struct WouldBlockReader {
        dropped: Arc<AtomicBool>,
        reads: Arc<AtomicUsize>,
    }

    impl Read for WouldBlockReader {
        fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            Err(std::io::Error::from(std::io::ErrorKind::WouldBlock))
        }
    }

    impl Drop for WouldBlockReader {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::Release);
        }
    }

    #[derive(Debug)]
    struct FailingCleanupChild;

    impl portable_pty::ChildKiller for FailingCleanupChild {
        fn kill(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("injected child kill failure"))
        }

        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            Box::new(Self)
        }
    }

    impl portable_pty::Child for FailingCleanupChild {
        fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
            Err(std::io::Error::other("injected child wait failure"))
        }

        fn wait(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
            Err(std::io::Error::other("injected child wait failure"))
        }

        fn process_id(&self) -> Option<u32> {
            None
        }

        #[cfg(windows)]
        fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
            None
        }
    }

    struct FailingStopWatcher {
        path: PathBuf,
        stop_called: Arc<AtomicBool>,
    }

    #[async_trait]
    impl SessionFileWatcher for FailingStopWatcher {
        fn agent_type(&self) -> ah_core::observed_events::AgentType {
            ah_core::observed_events::AgentType::Codex
        }

        fn session_path(&self) -> &Path {
            &self.path
        }

        async fn start(
            &mut self,
            _start_from_end: bool,
        ) -> ah_agents::session_watchers::SessionWatcherResult<mpsc::Receiver<SessionFileEvent>>
        {
            Err(ah_agents::session_watchers::SessionWatcherError::Io(
                std::io::Error::other("injected watcher start failure"),
            ))
        }

        async fn stop(&mut self) -> ah_agents::session_watchers::SessionWatcherResult<()> {
            self.stop_called.store(true, Ordering::Release);
            Err(ah_agents::session_watchers::SessionWatcherError::Io(
                std::io::Error::other("injected watcher stop failure"),
            ))
        }

        fn is_running(&self) -> bool {
            true
        }

        fn current_offset(&self) -> u64 {
            0
        }
    }

    /// Persist both success and the full error before a regression propagates
    /// it to nextest, whose console should only need the log path/size hint.
    fn logged_test_result<T>(
        log: &NativeTuiTestLog,
        operation: &str,
        result: Result<T>,
    ) -> Result<T> {
        match result {
            Ok(value) => {
                log.append(format!("{operation}=ok"))?;
                Ok(value)
            }
            Err(error) => {
                log.append(format!("{operation}=error\n{error:#}"))?;
                Err(error).with_context(|| format!("{operation} failed; {}", log.failure_hint()))
            }
        }
    }

    fn scenarios_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("tests")
            .join("scenarios")
    }

    fn command_environment_value(command: &str, key: &str) -> Result<Option<String>> {
        let prefix = format!("{key}=");
        Ok(shell_words::split(command)?
            .into_iter()
            .find_map(|token| token.strip_prefix(&prefix).map(str::to_owned)))
    }

    /// REGRESSION: the codex trust `config.toml` must PARSE and its project key
    /// must round-trip to the exact directory codex is launched in.
    ///
    /// The previous `format!("[projects.\"{project}\"]")` produced a TOML *basic*
    /// string, in which every backslash of a Windows path is an escape introducer:
    /// `C:\Users\…` carries `\U`, which TOML reads as the start of a
    /// `\UXXXXXXXX` code point and rejects. Real codex-cli 0.144.1 then failed to
    /// load its config and exited 1 during startup under `ah agent record`,
    /// leaving only its unrelated "could not create PATH aliases" warning on the
    /// terminal — the whole `e2e_native_tui_question_human_path_codex` leg was
    /// gated on Windows for that misattributed symptom.
    ///
    /// Asserting a round-trip (rather than the exact bytes) keeps this honest on
    /// every platform: it fails both if the key stops parsing and if it parses to
    /// a path codex would not match against its cwd.
    #[test]
    fn codex_trust_config_key_round_trips_for_the_launch_directory() -> Result<()> {
        let temp = TempDir::new()?;
        let working_dir = temp.path().join("project dir");
        fs::create_dir_all(&working_dir)?;

        let contents = codex_trust_config_contents(&working_dir)?;
        let parsed: toml::Value =
            toml::from_str(&contents).with_context(|| format!("codex trust config: {contents}"))?;

        let projects = parsed
            .get("projects")
            .and_then(toml::Value::as_table)
            .context("codex trust config has no [projects] table")?;
        let (key, entry) =
            projects.iter().next().context("codex trust config has no project entry")?;

        // The key must be the very path the recorder passes as the child's cwd —
        // never the `\\?\` verbatim form, which codex would not match.
        let expected = dunce::canonicalize(&working_dir)
            .unwrap_or_else(|_| working_dir.clone())
            .to_string_lossy()
            .to_string();
        assert_eq!(key.as_str(), expected, "codex trust project key");
        assert!(
            !key.starts_with(r"\\?\"),
            "codex trust project key must not be a Windows verbatim path: {key}"
        );
        assert_eq!(
            entry.get("trust_level").and_then(toml::Value::as_str),
            Some("trusted"),
            "codex trust level"
        );
        Ok(())
    }

    fn utf8_command_argv(command: &CommandBuilder) -> Result<Vec<String>> {
        command
            .get_argv()
            .iter()
            .map(|argument| {
                argument
                    .to_str()
                    .map(str::to_owned)
                    .context("native command argument was not UTF-8")
            })
            .collect()
    }

    fn assert_codex_native_argv(
        argv: &[String],
        base_url: &str,
        log: &NativeTuiTestLog,
    ) -> Result<()> {
        log.append(format!("base_url={base_url}\nargv={argv:?}"))?;
        anyhow::ensure!(
            argv.first().map(String::as_str) == Some("codex")
                && !argv.iter().any(|argument| argument.contains("codex-acp")),
            "native Codex argv launched an ACP wrapper; {}",
            log.failure_hint()
        );
        for config in ah_agents::codex::interactive_custom_api_config_overrides(base_url) {
            anyhow::ensure!(
                argv.windows(2).any(|pair| pair[0] == "-c" && pair[1] == config),
                "native Codex argv omitted Responses-provider config {config:?}; {}",
                log.failure_hint()
            );
        }
        let config_values = argv
            .windows(2)
            .filter(|pair| pair[0] == "-c")
            .map(|pair| pair[1].as_str())
            .collect::<Vec<_>>();
        anyhow::ensure!(
            config_values
                .iter()
                .any(|config| *config == format!("openai_base_url=\"{base_url}\""))
                && config_values.iter().any(|config| {
                    config.starts_with("model_providers.agent_harbor=")
                        && config.contains(&format!("base_url = \"{base_url}\""))
                        && config.contains("env_key = \"OPENAI_API_KEY\"")
                        && config.contains("wire_api = \"responses\"")
                })
                && config_values.contains(&"model_provider=\"agent_harbor\""),
            "native Codex argv did not independently satisfy the current Responses-provider \
             contract; {}",
            log.failure_hint()
        );
        for (flag, value) in [
            ("--model", CODEX_NATIVE_SMOKE_MODEL),
            ("--ask-for-approval", "never"),
            ("--sandbox", "danger-full-access"),
        ] {
            anyhow::ensure!(
                argv.windows(2).any(|pair| pair[0] == flag && pair[1] == value),
                "native Codex argv omitted {flag} {value}; {}",
                log.failure_hint()
            );
        }
        anyhow::ensure!(
            argv.iter().any(|argument| argument == "--no-alt-screen"),
            "native Codex argv omitted inline TUI mode; {}",
            log.failure_hint()
        );
        Ok(())
    }

    fn assert_codex_trust_config(workspace: &Path, log: &NativeTuiTestLog) -> Result<()> {
        let config_path = workspace.join(".codex/config.toml");
        let contents = fs::read_to_string(&config_path)
            .with_context(|| format!("read Codex trust config; {}", log.failure_hint()))?;
        log.append(format!(
            "trust_config_path={}\ntrust_config={contents:?}",
            config_path.display()
        ))?;
        let config: toml::Value = toml::from_str(&contents)
            .with_context(|| format!("parse Codex trust config; {}", log.failure_hint()))?;
        // Required, not `unwrap_or_else(|_| workspace)`: swallowing the error
        // silently compared against a THIRD spelling, turning a canonicalize
        // failure into a confusing key mismatch. `dunce` so the key matches the
        // ordinary `C:\...` spelling Codex writes, not `\\?\C:\...`.
        let canonical_workspace = dunce::canonicalize(workspace).with_context(|| {
            format!(
                "canonicalize Codex trust workspace {}; {}",
                workspace.display(),
                log.failure_hint()
            )
        })?;
        let project_key = canonical_workspace.to_string_lossy();
        let projects = config
            .get("projects")
            .and_then(toml::Value::as_table)
            .context("Codex trust config omitted projects table")?;
        anyhow::ensure!(
            projects.len() == 1
                && projects
                    .get(project_key.as_ref())
                    .and_then(|project| project.get("trust_level"))
                    .and_then(toml::Value::as_str)
                    == Some("trusted"),
            "Codex trust config did not trust exactly the canonical workspace; {}",
            log.failure_hint()
        );
        Ok(())
    }

    /// Both Gemini transports must execute one exact argv/environment contract
    /// rooted at the canonical workspace. Fresh launch setup may seed config
    /// directories, but it must not invent resume/history arguments or sessions.
    #[tokio::test]
    async fn gemini_native_launch_is_shared_isolated_and_fresh() -> Result<()> {
        let log = NativeTuiTestLog::new("gemini_native_launch_is_shared_isolated_and_fresh")?;
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path().join("workspace with spaces;$(quoted)'name");
        fs::create_dir(&workspace)?;
        let pinned = temp_dir.path().join("gemini");
        fs::write(&pinned, "packaged-gemini-fixture")?;
        let canonical_pinned = dunce::canonicalize(&pinned)?;
        let harness =
            NativeTuiHarnessBuilder::new(scenarios_dir().join("basic/simple_text_short.yaml"))
                .agent_type(AgentType::Gemini)
                .working_dir(workspace.clone())
                .proxy_port(12_359)
                .agent_launch_override(ResolvedAgentLaunch::native(pinned))
                .build()
                .await?;
        let direct = harness.build_agent_command()?;
        let direct_argv = utf8_command_argv(&direct)?;
        let recorder = harness.build_agent_command_string()?;
        let (recorder_environment, recorder_argv) =
            crate::recorder_handle::split_recorder_command(&recorder)?;
        let launch = harness.native_gemini_launch()?;
        let canonical_workspace = dunce::canonicalize(&workspace)?;
        let home = canonical_workspace.to_string_lossy().into_owned();
        let expected_environment = vec![
            ("HOME".to_string(), home.clone()),
            ("USERPROFILE".to_string(), home.clone()),
            ("GEMINI_CLI_HOME".to_string(), home),
            ("GEMINI_API_KEY".to_string(), "test-session".to_string()),
            ("GOOGLE_API_KEY".to_string(), String::new()),
            ("GOOGLE_APPLICATION_CREDENTIALS".to_string(), String::new()),
            ("google_application_credentials".to_string(), String::new()),
            ("GOOGLE_CLOUD_ACCESS_TOKEN".to_string(), String::new()),
            ("GOOGLE_CLOUD_PROJECT".to_string(), String::new()),
            ("GOOGLE_CLOUD_PROJECT_ID".to_string(), String::new()),
            ("GOOGLE_CLOUD_QUOTA_PROJECT".to_string(), String::new()),
            ("GOOGLE_CLOUD_LOCATION".to_string(), String::new()),
            ("GOOGLE_CLOUD_REGION".to_string(), String::new()),
            ("GOOGLE_CLOUD_UNIVERSE_DOMAIN".to_string(), String::new()),
            ("GCLOUD_PROJECT".to_string(), String::new()),
            ("gcloud_project".to_string(), String::new()),
            ("google_cloud_project".to_string(), String::new()),
            ("GOOGLE_GENAI_USE_VERTEXAI".to_string(), String::new()),
            ("GOOGLE_GENAI_USE_GCA".to_string(), String::new()),
            ("GEMINI_CLI_USE_COMPUTE_ADC".to_string(), String::new()),
            ("CLOUD_SHELL".to_string(), String::new()),
            ("GOOGLE_VERTEX_BASE_URL".to_string(), String::new()),
            (
                "GEMINI_DEFAULT_AUTH_TYPE".to_string(),
                "gemini-api-key".to_string(),
            ),
            (
                "GEMINI_API_KEY_AUTH_MECHANISM".to_string(),
                "x-goog-api-key".to_string(),
            ),
            ("GOOGLE_GENAI_API_VERSION".to_string(), "v1beta".to_string()),
            ("GEMINI_CLI_CUSTOM_HEADERS".to_string(), String::new()),
            ("GEMINI_CLI_SYSTEM_SETTINGS_PATH".to_string(), String::new()),
            (
                "GOOGLE_GEMINI_BASE_URL".to_string(),
                "http://localhost:12359".to_string(),
            ),
            ("HTTP_PROXY".to_string(), String::new()),
            ("http_proxy".to_string(), String::new()),
            ("HTTPS_PROXY".to_string(), String::new()),
            ("https_proxy".to_string(), String::new()),
            ("ALL_PROXY".to_string(), String::new()),
            ("all_proxy".to_string(), String::new()),
            ("NO_PROXY".to_string(), "127.0.0.1,localhost".to_string()),
            ("no_proxy".to_string(), "127.0.0.1,localhost".to_string()),
            ("GEMINI_CLI_TRUST_WORKSPACE".to_string(), "true".to_string()),
            ("AH_CMDTRACE_LOG".to_string(), "0".to_string()),
            ("STACKABLE_HOOKS_LOG".to_string(), "0".to_string()),
        ];
        let expected_argv = vec![
            canonical_pinned.to_string_lossy().into_owned(),
            "--yolo".to_string(),
            "--model".to_string(),
            GEMINI_NATIVE_SMOKE_MODEL.to_string(),
        ];
        let settings_path = canonical_workspace.join(".gemini/settings.json");
        let settings: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&settings_path)?)?;
        let session_root = harness.get_session_directory()?;
        let failed_workspace = temp_dir.path().join("failed workspace");
        fs::create_dir(&failed_workspace)?;
        let failed_harness =
            NativeTuiHarnessBuilder::new(scenarios_dir().join("basic/simple_text_short.yaml"))
                .agent_type(AgentType::Gemini)
                .working_dir(failed_workspace.clone())
                .agent_launch_override(ResolvedAgentLaunch::native(
                    temp_dir.path().join("missing-gemini"),
                ))
                .build()
                .await?;
        let failed_launch = failed_harness.native_gemini_launch();
        log.append(format!(
            "workspace={}\npinned={}\ndirect_argv={direct_argv:?}\nrecorder={recorder:?}\n\
             recorder_environment={recorder_environment:?}\nrecorder_argv={recorder_argv:?}\n\
             launch={launch:?}\nsettings_path={}\nsettings={settings:#?}\nsession_root={}\n\
             version_program={:?}\nfailed_launch={failed_launch:#?}\nfailed_state_exists={}",
            canonical_workspace.display(),
            canonical_pinned.display(),
            settings_path.display(),
            session_root.display(),
            harness
                .agent_launch_override
                .as_ref()
                .map(ResolvedAgentLaunch::single_program_path),
            failed_workspace.join(".gemini").exists()
        ))?;
        anyhow::ensure!(
            direct_argv == expected_argv
                && recorder_argv == expected_argv
                && launch.program == expected_argv[0]
                && launch.arguments == expected_argv[1..]
                && launch.environment == expected_environment
                && recorder_environment == expected_environment
                && harness
                    .agent_launch_override
                    .as_ref()
                    .map(ResolvedAgentLaunch::single_program_path)
                    == Some(canonical_pinned.as_path())
                && expected_environment.iter().all(|(key, value)| {
                    direct.get_env(key) == Some(std::ffi::OsStr::new(value))
                })
                && !expected_argv
                    .iter()
                    .any(|argument| matches!(argument.as_str(), "--resume" | "--continue"))
                && session_root == canonical_workspace.join(".gemini/tmp")
                && canonical_workspace.join(".gemini/history").is_dir()
                && !canonical_workspace.join(".gemini/projects.json").exists()
                && settings["security"]["auth"]["selectedType"] == "gemini-api-key"
                && settings["general"]["disableAutoUpdate"] == true
                && settings["general"]["disableUpdateNag"] == true
                && settings["ide"]["enabled"] == false
                && settings["ui"]["hideTips"] == true
                && failed_launch.is_err()
                && !failed_workspace.join(".gemini").exists(),
            "Gemini direct/recorder launch contract drifted or introduced implicit history; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    fn gemini_composer_readiness_rejects_bootstrap_auth_and_error_frames() -> Result<()> {
        let log = NativeTuiTestLog::new(
            "gemini_composer_readiness_rejects_bootstrap_auth_and_error_frames",
        )?;
        let ready = "Gemini CLI\n? for shortcuts\n> Type your message or @path/to/file";
        let compact_ready = "press tab twice for more\n> Type your message or @path/to/file";
        let exact_paste = NativeTuiHarness::ink_bracketed_paste("What is 2+2?")?;
        let gemini_paste_guard = NativeTuiHarness::ink_paste_ack_guard(AgentType::Gemini);
        let gemini_submit_guard = NativeTuiHarness::ink_submit_guard(AgentType::Gemini);
        let qwen_paste_guard = NativeTuiHarness::ink_paste_ack_guard(AgentType::Qwen);
        let qwen_submit_guard = NativeTuiHarness::ink_submit_guard(AgentType::Qwen);
        let wrapped_prompt = "Gemini CLI\n> What is 2+\n2?\n? for shortcuts";
        let control_prompts = [
            "unsafe\u{1b}[201~suffix",
            "two\nturns",
            "carriage\rreturn",
            "nul\0byte",
            "tab\tkey",
            "c1\u{009b}sequence",
        ];
        let control_results = control_prompts.map(NativeTuiHarness::ink_bracketed_paste);
        let rejected = [
            "Gemini CLI\n? for shortcuts",
            "Gemini CLI\n> Type your message or @path/to/file",
            "Initializing\n? for shortcuts\n> Type your message or @path/to/file",
            "How would you like to authenticate for this project?\n> Type your message or @path/to/file\n? for shortcuts",
            "Logging in with Google... Restarting Gemini CLI to continue.\n> Type your message or @path/to/file\n? for shortcuts",
            "Terms of Services and Privacy Notice for Gemini CLI\n> Type your message or @path/to/file\n? for shortcuts",
            "Trusting a folder allows Gemini CLI to load local configuration\n> Type your message or @path/to/file\n? for shortcuts",
            "Resuming session...\n> Type your message or @path/to/file\n? for shortcuts",
            "Authentication failed: invalid API key\n> Type your message or @path/to/file\n? for shortcuts",
            "Error when talking to Gemini API\n> Type your message or @path/to/file\n? for shortcuts",
        ];
        log.append(format!(
            "ready={ready:?}\ncompact_ready={compact_ready:?}\nwrapped_prompt={wrapped_prompt:?}\n\
             rejected={rejected:?}\nexact_paste={exact_paste:?}\n\
             gemini_paste_guard={gemini_paste_guard:?}\n\
             gemini_submit_guard={gemini_submit_guard:?}\n\
             qwen_paste_guard={qwen_paste_guard:?}\n\
             qwen_submit_guard={qwen_submit_guard:?}\ncontrol_results={control_results:#?}"
        ))?;
        anyhow::ensure!(
            NativeTuiHarness::gemini_composer_ready_on_screen(ready)
                && NativeTuiHarness::gemini_composer_ready_on_screen(compact_ready)
                && rejected
                    .iter()
                    .all(|frame| !NativeTuiHarness::gemini_composer_ready_on_screen(frame))
                && exact_paste == b"\x1b[200~What is 2+2?\x1b[201~"
                && gemini_paste_guard == GEMINI_PASTE_ACK_GUARD
                && gemini_submit_guard == GEMINI_TYPED_SUBMIT_GUARD
                && qwen_paste_guard.is_zero()
                && qwen_submit_guard.is_zero()
                && NativeTuiHarness::rendered_prompt_visible(wrapped_prompt, "What is 2+2?")
                && !NativeTuiHarness::rendered_prompt_visible(wrapped_prompt, "What is 2+3?")
                && control_results.iter().all(Result::is_err),
            "Gemini readiness or terminal-interaction contract drifted; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    fn gemini_bracketed_paste_acknowledges_submit_races() -> Result<()> {
        let log = NativeTuiTestLog::new("gemini_bracketed_paste_acknowledges_submit_races")?;
        let prompt = "What is 2+2? punctuation !?[]{}";
        let gemini_paste = NativeTuiHarness::ink_prompt_input(AgentType::Gemini, prompt)?;
        let qwen_paste = NativeTuiHarness::ink_prompt_input(AgentType::Qwen, prompt)?;
        let bracketed = NativeTuiHarness::ink_bracketed_paste(prompt)?;
        let acknowledged = NativeTuiHarness::gemini_acknowledged_prompt(prompt);
        let gemini_paste_guard = NativeTuiHarness::ink_paste_ack_guard(AgentType::Gemini);
        let gemini_submit_guard = NativeTuiHarness::ink_submit_guard(AgentType::Gemini);
        let acknowledged_screen = format!("Gemini CLI\n* {acknowledged}\nYOLO Ctrl+Y");
        let restored_screen = format!("Gemini CLI\n* {prompt}\nYOLO Ctrl+Y");
        let rejected_controls = ["line\nbreak", "escape\u{1b}[201~", "tab\tkey"]
            .map(|input| NativeTuiHarness::ink_prompt_input(AgentType::Gemini, input));

        log.append(format!(
            "prompt={prompt:?}\ngemini_paste={gemini_paste:?}\nqwen_paste={qwen_paste:?}\n\
             bracketed={bracketed:?}\nacknowledged={acknowledged:?}\n\
             acknowledged_screen={acknowledged_screen:?}\nrestored_screen={restored_screen:?}\n\
             unsafe_paste_timeout={GEMINI_UNSAFE_PASTE_TIMEOUT:?}\n\
             gemini_paste_guard={gemini_paste_guard:?}\n\
             fast_return_timeout={GEMINI_FAST_RETURN_TIMEOUT:?}\n\
             gemini_submit_guard={gemini_submit_guard:?}\n\
             acknowledgement_suffix={GEMINI_PASTE_ACK_SUFFIX:?}\n\
             acknowledgement_backspace={INK_BACKSPACE:?}\n\
             rejected_controls={rejected_controls:#?}"
        ))?;
        anyhow::ensure!(
            gemini_paste == bracketed
                && qwen_paste == bracketed
                && acknowledged == format!("{prompt}{GEMINI_PASTE_ACK_SUFFIX}")
                && GEMINI_PASTE_ACK_SUFFIX.chars().all(|character| !character.is_control())
                && INK_BACKSPACE == b"\x7f"
                && NativeTuiHarness::rendered_prompt_visible(&acknowledged_screen, &acknowledged,)
                && NativeTuiHarness::rendered_prompt_visible(&restored_screen, prompt)
                && !NativeTuiHarness::rendered_prompt_visible(&restored_screen, &acknowledged)
                && gemini_paste_guard > GEMINI_UNSAFE_PASTE_TIMEOUT
                && gemini_submit_guard > GEMINI_FAST_RETURN_TIMEOUT
                && rejected_controls.iter().all(Result::is_err),
            "Gemini paste acknowledgement could race unsafe-paste or fast-return state; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[tokio::test]
    async fn ink_runtime_liveness_includes_local_provider_proxy() -> Result<()> {
        let log = NativeTuiTestLog::new("ink_runtime_liveness_includes_local_provider_proxy")?;
        let temp_dir = TempDir::new()?;
        for (agent, label) in [(AgentType::Gemini, "Gemini"), (AgentType::Qwen, "Qwen")] {
            let workspace = temp_dir.path().join(label.to_ascii_lowercase());
            fs::create_dir(&workspace)?;
            let harness =
                NativeTuiHarnessBuilder::new(scenarios_dir().join("basic/simple_text_short.yaml"))
                    .agent_type(agent)
                    .working_dir(workspace)
                    .build()
                    .await?;
            harness.start_proxy().await?;
            let proxy = harness
                .proxy
                .lock()
                .unwrap()
                .clone()
                .with_context(|| format!("{label} test proxy was not retained"))?;
            proxy.kill().await?;
            let liveness = harness.ensure_ink_runtime_alive("during proxy-exit regression").await;
            let cleanup = harness.kill_proxy().await;
            log.append(format!(
                "agent={agent:?}\nliveness={liveness:#?}\ncleanup={cleanup:#?}\nprocess_log={}",
                harness.proxy_process_log_path().display()
            ))?;
            cleanup?;
            let expected =
                format!("{label} local provider proxy exited during proxy-exit regression");
            anyhow::ensure!(
                liveness.is_err_and(|error| error.to_string().contains(&expected)),
                "{label} lifecycle did not fail promptly when its local provider exited; {}",
                log.failure_hint()
            );
        }
        log.append("result=ok")?;
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn qwen_runtime_liveness_detects_reader_child_and_recorder_exit() -> Result<()> {
        use std::os::unix::fs::PermissionsExt as _;

        let log =
            NativeTuiTestLog::new("qwen_runtime_liveness_detects_reader_child_and_recorder_exit")?;
        let temp_dir = TempDir::new()?;
        let scenario = scenarios_dir().join("basic/simple_text_short.yaml");
        let write_executable = |path: &Path, contents: &str| -> Result<()> {
            fs::write(path, contents)?;
            let mut permissions = fs::metadata(path)?.permissions();
            permissions.set_mode(0o700);
            fs::set_permissions(path, permissions)?;
            Ok(())
        };

        let reader_workspace = temp_dir.path().join("reader-workspace");
        fs::create_dir(&reader_workspace)?;
        let sleeping_qwen = temp_dir.path().join("sleeping-qwen");
        write_executable(&sleeping_qwen, "#!/bin/sh\nsleep 30\n")?;
        let reader_harness = NativeTuiHarnessBuilder::new(scenario.clone())
            .agent_type(AgentType::Qwen)
            .working_dir(reader_workspace)
            .with_external_proxy(12_391)
            .agent_launch_override(ResolvedAgentLaunch::native(sleeping_qwen))
            .build()
            .await?;
        reader_harness.spawn_agent_pty().await?;
        *reader_harness.pty_output_status.lock().unwrap() =
            Some(Err("injected Qwen PTY reader failure".to_string()));
        let reader_liveness =
            reader_harness.ensure_ink_runtime_alive("during reader-exit regression").await;
        let reader_cleanup = reader_harness.kill_agent().await;

        let child_workspace = temp_dir.path().join("child-workspace");
        fs::create_dir(&child_workspace)?;
        let exiting_qwen = temp_dir.path().join("exiting-qwen");
        write_executable(&exiting_qwen, "#!/bin/sh\nexit 23\n")?;
        let child_harness = NativeTuiHarnessBuilder::new(scenario.clone())
            .agent_type(AgentType::Qwen)
            .working_dir(child_workspace)
            .with_external_proxy(12_392)
            .agent_launch_override(ResolvedAgentLaunch::native(exiting_qwen))
            .build()
            .await?;
        child_harness.spawn_agent_pty().await?;
        let child_exit_status = child_harness
            .pty_child
            .lock()
            .unwrap()
            .as_mut()
            .context("Qwen child-exit regression omitted PTY child")?
            .wait()?;
        let child_liveness =
            child_harness.ensure_ink_runtime_alive("during child-exit regression").await;
        let child_cleanup = child_harness.kill_agent().await;

        let recorder_workspace = temp_dir.path().join("recorder-workspace");
        fs::create_dir(&recorder_workspace)?;
        let recorder_harness = NativeTuiHarnessBuilder::new(scenario)
            .agent_type(AgentType::Qwen)
            .working_dir(recorder_workspace)
            .with_external_proxy(12_393)
            .use_recorder(true)
            .build()
            .await?;
        let recorder_liveness = recorder_harness
            .ensure_ink_runtime_alive("during recorder-exit regression")
            .await;
        log.append(format!(
            "reader_liveness={reader_liveness:#?}\nreader_cleanup={reader_cleanup:#?}\n\
             child_exit_status={child_exit_status:?}\nchild_liveness={child_liveness:#?}\n\
             child_cleanup={child_cleanup:#?}\n\
             recorder_liveness={recorder_liveness:#?}"
        ))?;
        reader_cleanup?;
        child_cleanup?;
        anyhow::ensure!(
            reader_liveness.is_err_and(|error| error
                .to_string()
                .contains("Qwen PTY reader failed during reader-exit regression"))
                && child_liveness.is_err_and(|error| {
                    let message = error.to_string();
                    message.contains("Qwen child exited during child-exit regression")
                        || message.contains("Qwen PTY output closed during child-exit regression")
                })
                && recorder_liveness.is_err_and(|error| error
                    .to_string()
                    .contains("Qwen recorder handle disappeared during recorder-exit regression")),
            "Qwen lifecycle did not promptly detect a reader, child, or recorder exit; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn gemini_session_discovery_is_owned_link_resistant_and_unambiguous() -> Result<()> {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::{FileTypeExt, symlink};

        let log = NativeTuiTestLog::new(
            "gemini_session_discovery_is_owned_link_resistant_and_unambiguous",
        )?;
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path().join("workspace");
        fs::create_dir(&workspace)?;
        let harness =
            NativeTuiHarnessBuilder::new(scenarios_dir().join("basic/simple_text_short.yaml"))
                .agent_type(AgentType::Gemini)
                .working_dir(workspace.clone())
                .build()
                .await?;
        harness.build_agent_command()?;
        *harness.initial_prompt.lock().unwrap() = Some("What is 2+2?".to_string());
        *harness.agent_spawned_at.lock().unwrap() = Some(
            std::time::SystemTime::now()
                .checked_sub(Duration::from_secs(1))
                .context("construct Gemini fixture launch time")?,
        );
        let canonical_workspace = dunce::canonicalize(&workspace)?;
        let workspace_text = canonical_workspace.to_string_lossy().into_owned();
        let project_hash = format!("{:x}", Sha256::digest(workspace_text.as_bytes()));
        let session_started = Utc::now();
        let session_started_text =
            session_started.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let session_filename_timestamp = session_started.format("%Y-%m-%dT%H-%M").to_string();
        let session_root = harness.get_session_directory()?;
        let project_dir = session_root.join("workspace");
        let chats = project_dir.join("chats");
        fs::create_dir_all(&chats)?;
        fs::write(project_dir.join(".project_root"), &workspace_text)?;
        let mut registry = serde_json::json!({ "projects": {} });
        registry["projects"]
            .as_object_mut()
            .context("construct Gemini project-registry fixture")?
            .insert(workspace_text.clone(), serde_json::json!("workspace"));
        fs::write(
            canonical_workspace.join(".gemini/projects.json"),
            serde_json::to_vec_pretty(&registry)?,
        )?;

        let write_session = |path: &Path, session_id: Uuid, hash: &str, prompt: &str| {
            fs::write(
                path,
                format!(
                    "{}\n{}\n",
                    serde_json::json!({
                        "sessionId": session_id,
                        "projectHash": hash,
                        "startTime": session_started_text.as_str(),
                        "lastUpdated": session_started_text.as_str(),
                        "kind": "main"
                    }),
                    serde_json::json!({
                        "id": Uuid::new_v4(),
                        "timestamp": "2026-08-16T00:00:01.000Z",
                        "type": "user",
                        "content": prompt
                    })
                ),
            )
        };
        let session_path = |session_id: Uuid| {
            chats.join(format!(
                "session-{session_filename_timestamp}-{}.jsonl",
                &session_id.to_string()[..8]
            ))
        };

        let owned_id = Uuid::new_v4();
        let owned = session_path(owned_id);
        write_session(&owned, owned_id, &project_hash, "What is 2+2?")?;
        let foreign_id = Uuid::new_v4();
        let foreign = session_path(foreign_id);
        write_session(&foreign, foreign_id, &"f".repeat(64), "What is 2+2?")?;
        let wrong_prompt_id = Uuid::new_v4();
        let wrong_prompt = session_path(wrong_prompt_id);
        write_session(
            &wrong_prompt,
            wrong_prompt_id,
            &project_hash,
            "foreign prompt",
        )?;

        let linked_id = Uuid::new_v4();
        let external = temp_dir.path().join("external-gemini-session.jsonl");
        write_session(&external, linked_id, &project_hash, "What is 2+2?")?;
        let linked = session_path(linked_id);
        symlink(&external, &linked)?;
        let hard_linked_id = Uuid::new_v4();
        let external_hard_link = temp_dir.path().join("external-hard-linked-gemini.jsonl");
        write_session(
            &external_hard_link,
            hard_linked_id,
            &project_hash,
            "What is 2+2?",
        )?;
        let hard_linked = session_path(hard_linked_id);
        fs::hard_link(&external_hard_link, &hard_linked)?;
        let special_id = Uuid::new_v4();
        let special = session_path(special_id);
        let special_c = std::ffi::CString::new(special.as_os_str().as_bytes())?;
        anyhow::ensure!(
            unsafe { libc::mkfifo(special_c.as_ptr(), 0o600) } == 0,
            "create Gemini special-file fixture: {}",
            std::io::Error::last_os_error()
        );

        let discovered = harness.find_newest_session_file(&session_root)?;
        let second_id = Uuid::new_v4();
        let second = session_path(second_id);
        write_session(&second, second_id, &project_hash, "What is 2+2?")?;
        let ambiguous = harness.find_newest_session_file(&session_root);
        fs::remove_file(&second)?;
        let marker_path = project_dir.join(".project_root");
        fs::remove_file(&marker_path)?;
        let external_marker = temp_dir.path().join("external-project-root");
        fs::write(&external_marker, &workspace_text)?;
        symlink(&external_marker, &marker_path)?;
        let linked_marker = harness.find_newest_session_file(&session_root);
        let external_after = fs::read_to_string(&external)?;
        let external_hard_link_after = fs::read_to_string(&external_hard_link)?;
        let special_preserved = fs::symlink_metadata(&special)?.file_type().is_fifo();
        log.append(format!(
            "session_root={}\nowned={}\nforeign={}\nwrong_prompt={}\nlinked={}\n\
             hard_linked={}\nspecial={}\ndiscovered={discovered:?}\nambiguous={ambiguous:#?}\n\
             linked_marker={linked_marker:#?}\nexternal_after={external_after:?}\n\
             external_hard_link_after={external_hard_link_after:?}\n\
             special_preserved={special_preserved}",
            session_root.display(),
            owned.display(),
            foreign.display(),
            wrong_prompt.display(),
            linked.display(),
            hard_linked.display(),
            special.display()
        ))?;
        anyhow::ensure!(
            discovered.as_deref() == Some(owned.as_path())
                && ambiguous.as_ref().is_err_and(|error| error
                    .to_string()
                    .contains("ambiguous current-workspace Gemini transcripts"))
                && linked_marker.is_err()
                && external_after.contains("What is 2+2?")
                && external_hard_link_after.contains("What is 2+2?")
                && special_preserved,
            "Gemini discovery accepted foreign/link/special state or hid ambiguity; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Both PTY transports must use the same fresh native Claude argv and
    /// canonical state root. In particular, a scenario `sessionStart` marker is
    /// proxy timeline control and must never become an implicit `--continue`.
    #[tokio::test]
    async fn claude_native_launch_is_shared_isolated_and_fresh() -> Result<()> {
        let log = NativeTuiTestLog::new("claude_native_launch_is_shared_isolated_and_fresh")?;
        let temp_dir = TempDir::new().context("create Claude launch root")?;
        let workspace = temp_dir.path().join("workspace with spaces;$(not-a-command)'quoted");
        fs::create_dir(&workspace)?;
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::ClaudeCode)
            .working_dir(workspace.clone())
            .proxy_port(12_358)
            .build()
            .await?;
        let direct = harness.build_agent_command()?;
        let direct_argv = utf8_command_argv(&direct)?;
        let recorder = harness.build_agent_command_string()?;
        let (recorder_environment, recorder_argv) =
            crate::recorder_handle::split_recorder_command(&recorder)?;
        let canonical_workspace = dunce::canonicalize(&workspace)?;
        let config_dir = canonical_workspace.join(".claude");
        let session_root = harness.get_session_directory()?;
        let launch = harness.native_claude_launch()?;
        let mut expected_environment = vec![
            (
                "ANTHROPIC_BASE_URL".to_string(),
                "http://localhost:12358".to_string(),
            ),
            ("ANTHROPIC_API_KEY".to_string(), "test-session".to_string()),
            (
                "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".to_string(),
                "1".to_string(),
            ),
            ("CLAUDE_CODE_CHILD_SESSION".to_string(), String::new()),
            (
                "CLAUDE_CONFIG_DIR".to_string(),
                config_dir.to_string_lossy().into_owned(),
            ),
            (
                "HOME".to_string(),
                canonical_workspace.to_string_lossy().into_owned(),
            ),
            (
                "USERPROFILE".to_string(),
                canonical_workspace.to_string_lossy().into_owned(),
            ),
        ];
        if std::env::var_os("CLAUDE_CODE_EXECUTABLE").is_none() {
            if let Some(path) = crate::agent_launcher::find_compatible_claude_binary() {
                expected_environment.push((
                    "CLAUDE_CODE_EXECUTABLE".to_string(),
                    path.to_string_lossy().into_owned(),
                ));
            }
        }
        // The seeded onboarding state is only worth anything if Claude Code can
        // find it. It keys `projects` by the POSIX-separator spelling of the
        // workspace on every platform and looks the entry up by exact string
        // match, so a Windows key spelled `C:\...` (or the `\\?\C:\...`
        // verbatim form) silently misses and the workspace trust dialog blocks
        // the PTY forever. Assert the seeded key is the one Claude reads.
        let expected_project_key = ah_agents::claude::claude_project_key(&canonical_workspace);
        let seeded_config: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(config_dir.join(".claude.json"))?)
                .context("parse seeded Claude onboarding config")?;
        let seeded_project = seeded_config.get("projects").and_then(|projects| {
            projects.as_object().and_then(|projects| projects.get(&expected_project_key))
        });
        log.append(format!(
            "workspace={}\ndirect_argv={direct_argv:?}\nrecorder={recorder:?}\n\
             recorder_environment={recorder_environment:?}\nrecorder_argv={recorder_argv:?}\n\
             launch_environment={:?}\nexpected_environment={expected_environment:?}\n\
             direct_HOME={:?}\ndirect_CLAUDE_CONFIG_DIR={:?}\nsession_root={}\n\
             expected_project_key={expected_project_key}\nseeded_project={seeded_project:#?}",
            workspace.display(),
            launch.environment,
            direct.get_env("HOME"),
            direct.get_env("CLAUDE_CONFIG_DIR"),
            session_root.display()
        ))?;
        let expected_argv = vec![
            "claude".to_string(),
            "--dangerously-skip-permissions".to_string(),
            "--model".to_string(),
            CLAUDE_NATIVE_SMOKE_MODEL.to_string(),
        ];
        anyhow::ensure!(
            direct_argv == expected_argv
                && recorder_argv == expected_argv
                && launch.program == expected_argv[0]
                && launch.arguments == expected_argv[1..]
                && launch.environment == expected_environment
                && recorder_environment == expected_environment
                && expected_environment.iter().all(|(key, value)| {
                    direct.get_env(key) == Some(std::ffi::OsStr::new(value))
                })
                && !direct_argv.iter().any(|argument| argument == "--continue")
                && !recorder_argv.iter().any(|argument| argument == "--continue")
                && session_root == config_dir.join("projects")
                && config_dir.join(".claude.json").is_file()
                && !expected_project_key.contains('\\')
                && seeded_project.and_then(|project| project.get("hasTrustDialogAccepted"))
                    == Some(&serde_json::Value::Bool(true)),
            "Claude direct/recorder launch contract drifted or resumed implicit history; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    fn claude_composer_readiness_rejects_bootstrap_and_missing_model() -> Result<()> {
        use ah_agents::native_tui_question::ScreenSize;

        let log =
            NativeTuiTestLog::new("claude_composer_readiness_rejects_bootstrap_and_missing_model")?;
        let ready = format!(
            "Claude Code v2.1.220\n{CLAUDE_NATIVE_SMOKE_MODEL} · API Usage Billing\n❯ \n\
             ⏵⏵ bypass permissions on"
        );
        let rejected = [
            format!("Claude Code\n{CLAUDE_NATIVE_SMOKE_MODEL}\n❯"),
            "Claude Code\n❯\nbypass permissions on".to_string(),
            format!(
                "Claude Code\n{CLAUDE_NATIVE_SMOKE_MODEL}\n❯\nbypass permissions on\n\
                 No conversation found to continue"
            ),
            format!(
                "Welcome to Claude Code\n{CLAUDE_NATIVE_SMOKE_MODEL}\n❯\nbypass permissions on"
            ),
            format!(
                "Claude Code\n{CLAUDE_NATIVE_SMOKE_MODEL}\n❯\nbypass permissions on\n\
                 Select login method"
            ),
            format!(
                "Claude Code\n{CLAUDE_NATIVE_SMOKE_MODEL}\n❯\nbypass permissions on\n\
                 Authentication failed: invalid API key"
            ),
        ];
        let split_across_frames = format!(
            "Claude Code\n{CLAUDE_NATIVE_SMOKE_MODEL}\nbypass permissions on\x1b[2J\x1b[H❯"
        );
        let current_split_screen = NativeTuiHarness::terminal_screen_text(
            split_across_frames.as_bytes(),
            ScreenSize::new(DEFAULT_COLS, DEFAULT_ROWS),
        )
        .context("render split-frame Claude readiness fixture")?;
        log.append(format!(
            "ready={ready:?}\nrejected={rejected:?}\nsplit_across_frames={split_across_frames:?}\n\
             current_split_screen={current_split_screen:?}"
        ))?;
        anyhow::ensure!(
            NativeTuiHarness::claude_composer_ready_for_model(&ready, CLAUDE_NATIVE_SMOKE_MODEL)
                && rejected.iter().all(|frame| !NativeTuiHarness::claude_composer_ready_for_model(
                    frame,
                    CLAUDE_NATIVE_SMOKE_MODEL
                ))
                && NativeTuiHarness::claude_composer_ready_for_model(
                    &split_across_frames,
                    CLAUDE_NATIVE_SMOKE_MODEL
                )
                && !NativeTuiHarness::claude_composer_ready_for_model(
                    &current_split_screen,
                    CLAUDE_NATIVE_SMOKE_MODEL
                ),
            "Claude readiness predicate accepted a bootstrap/incomplete frame; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Claude discovery may recurse the current project layout, but it must
    /// accept only one regular UUID transcript whose own records prove the
    /// canonical workspace. Foreign sessions, links, and special files are not
    /// candidates, while two owned sessions are a fatal ambiguity.
    #[cfg(unix)]
    #[tokio::test]
    async fn claude_session_discovery_is_owned_link_resistant_and_unambiguous() -> Result<()> {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::FileTypeExt;
        use std::os::unix::fs::symlink;

        let log = NativeTuiTestLog::new(
            "claude_session_discovery_is_owned_link_resistant_and_unambiguous",
        )?;
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path().join("workspace");
        fs::create_dir(&workspace)?;
        let harness =
            NativeTuiHarnessBuilder::new(scenarios_dir().join("basic/simple_text_short.yaml"))
                .agent_type(AgentType::ClaudeCode)
                .working_dir(workspace.clone())
                .build()
                .await?;
        harness.build_agent_command()?;
        let session_root = harness.get_session_directory()?;
        let project_dir = session_root.join("current-encoded-layout/nested");
        fs::create_dir_all(&project_dir)?;
        let canonical_workspace = dunce::canonicalize(&workspace)?;
        let owned_id = Uuid::new_v4().to_string();
        let owned = project_dir.join(format!("{owned_id}.jsonl"));
        fs::write(
            &owned,
            format!(
                "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"owned\"}},\"cwd\":{},\"sessionId\":{},\"isSidechain\":false}}\n",
                serde_json::to_string(&canonical_workspace.to_string_lossy())?,
                serde_json::to_string(&owned_id)?
            ),
        )?;
        let foreign_id = Uuid::new_v4().to_string();
        let foreign = project_dir.join(format!("{foreign_id}.jsonl"));
        fs::write(
            &foreign,
            format!(
                "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"foreign\"}},\"cwd\":\"/foreign/workspace\",\"sessionId\":{},\"isSidechain\":false}}\n",
                serde_json::to_string(&foreign_id)?
            ),
        )?;
        let sidechain_id = Uuid::new_v4().to_string();
        let sidechain = project_dir.join(format!("{sidechain_id}.jsonl"));
        fs::write(
            &sidechain,
            format!(
                "{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":\"sidechain\"}},\"cwd\":{},\"sessionId\":{},\"isSidechain\":true}}\n",
                serde_json::to_string(&canonical_workspace.to_string_lossy())?,
                serde_json::to_string(&sidechain_id)?
            ),
        )?;
        let missing_sidechain_id = Uuid::new_v4().to_string();
        let missing_sidechain = project_dir.join(format!("{missing_sidechain_id}.jsonl"));
        fs::write(
            &missing_sidechain,
            format!(
                "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"missing-sidechain-marker\"}},\"cwd\":{},\"sessionId\":{}}}\n",
                serde_json::to_string(&canonical_workspace.to_string_lossy())?,
                serde_json::to_string(&missing_sidechain_id)?
            ),
        )?;
        let linked_id = Uuid::new_v4().to_string();
        let external = temp_dir.path().join("developer-session.jsonl");
        let external_contents = format!(
            "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"linked\"}},\"cwd\":{},\"sessionId\":{},\"isSidechain\":false}}\n",
            serde_json::to_string(&canonical_workspace.to_string_lossy())?,
            serde_json::to_string(&linked_id)?
        );
        fs::write(&external, &external_contents)?;
        symlink(&external, project_dir.join(format!("{linked_id}.jsonl")))?;
        let hard_linked_id = Uuid::new_v4().to_string();
        let external_hard_link = temp_dir.path().join("developer-hard-linked-session.jsonl");
        let external_hard_link_contents = format!(
            "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"hard-linked\"}},\"cwd\":{},\"sessionId\":{},\"isSidechain\":false}}\n",
            serde_json::to_string(&canonical_workspace.to_string_lossy())?,
            serde_json::to_string(&hard_linked_id)?
        );
        fs::write(&external_hard_link, &external_hard_link_contents)?;
        let hard_linked = project_dir.join(format!("{hard_linked_id}.jsonl"));
        fs::hard_link(&external_hard_link, &hard_linked)?;
        let special_path = project_dir.join(format!("{}.jsonl", Uuid::new_v4()));
        let special_path_c = std::ffi::CString::new(special_path.as_os_str().as_bytes())?;
        let mkfifo_result = unsafe { libc::mkfifo(special_path_c.as_ptr(), 0o600) };
        anyhow::ensure!(
            mkfifo_result == 0,
            "create special-file Claude discovery fixture: {}",
            std::io::Error::last_os_error()
        );

        let discovered = harness.find_newest_session_file(&session_root)?;
        let second_id = Uuid::new_v4().to_string();
        let second = project_dir.join(format!("{second_id}.jsonl"));
        fs::write(
            &second,
            format!(
                "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"second\"}},\"cwd\":{},\"sessionId\":{},\"isSidechain\":false}}\n",
                serde_json::to_string(&canonical_workspace.to_string_lossy())?,
                serde_json::to_string(&second_id)?
            ),
        )?;
        let ambiguous = harness.find_newest_session_file(&session_root);
        let external_after = fs::read_to_string(&external)?;
        let external_hard_link_after = fs::read_to_string(&external_hard_link)?;
        let special_file_preserved = fs::symlink_metadata(&special_path)?.file_type().is_fifo();
        log.append(format!(
            "session_root={}\nowned={}\nforeign={}\nsidechain={}\nmissing_sidechain={}\n\
             hard_linked={}\ndiscovered={discovered:?}\nambiguous={ambiguous:#?}\n\
             external_after={external_after:?}\nexternal_hard_link_after={external_hard_link_after:?}\n\
             special_file_preserved={special_file_preserved}",
            session_root.display(),
            owned.display(),
            foreign.display(),
            sidechain.display(),
            missing_sidechain.display(),
            hard_linked.display()
        ))?;
        anyhow::ensure!(
            discovered.as_deref() == Some(owned.as_path())
                && ambiguous.as_ref().is_err_and(|error| error
                    .to_string()
                    .contains("ambiguous current-workspace Claude transcripts"))
                && external_after == external_contents
                && external_hard_link_after == external_hard_link_contents
                && special_file_preserved,
            "Claude discovery accepted foreign/sidechain/link/special state or hid ambiguity; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// State validation happens after the proxy starts in `initialize`. Exercise
    /// both direct and recorder routes: either failure must return only after all
    /// proxy/PTY/reader/recorder handles are cleared and reinitialization state is
    /// restored.
    #[cfg(unix)]
    #[tokio::test]
    async fn claude_state_failure_rolls_back_direct_and_recorder_initialization() -> Result<()> {
        use std::os::unix::fs::symlink;

        let log = NativeTuiTestLog::new(
            "claude_state_failure_rolls_back_direct_and_recorder_initialization",
        )?;
        for use_recorder in [false, true] {
            let temp_dir = TempDir::new()?;
            let workspace = temp_dir.path().join("workspace");
            let config_dir = workspace.join(".claude");
            fs::create_dir_all(&config_dir)?;
            let external_projects = temp_dir.path().join("external-projects");
            fs::create_dir(&external_projects)?;
            symlink(&external_projects, config_dir.join("projects"))?;
            let mut harness =
                NativeTuiHarnessBuilder::new(scenarios_dir().join("basic/simple_text_short.yaml"))
                    .agent_type(AgentType::ClaudeCode)
                    .working_dir(workspace)
                    .proxy_port(0)
                    .use_recorder(use_recorder)
                    .build()
                    .await?;
            let initialize_result =
                tokio::time::timeout(Duration::from_secs(30), harness.initialize())
                    .await
                    .context("Claude initialization rollback timed out")?;
            let state = (
                harness.proxy.lock().unwrap().is_none(),
                harness.pty_child.lock().unwrap().is_none(),
                harness.pty_output_thread.lock().unwrap().is_none(),
                harness.recorder.lock().unwrap().is_none(),
                harness.effective_proxy_port(),
                harness.initialized.load(Ordering::Acquire),
            );
            let cleanup_result = harness.cleanup().await;
            log.append(format!(
                "use_recorder={use_recorder}\ninitialize_result={initialize_result:#?}\n\
                 state={state:?}\ncleanup_result={cleanup_result:#?}"
            ))?;
            anyhow::ensure!(
                initialize_result.as_ref().is_err_and(|error| error
                    .to_string()
                    .contains("symlinked isolated Claude projects directory"))
                    && state == (true, true, true, true, 0, false)
                    && cleanup_result.is_ok(),
                "Claude {use_recorder:?} initialization failure leaked owned state; {}",
                log.failure_hint()
            );
        }
        log.append("result=ok")?;
        Ok(())
    }

    /// The most hostile workspace directory name this platform actually permits.
    ///
    /// The point of the name is to prove that a workspace path is SERIALIZED
    /// into trust TOML and command lines, never interpolated as executable or
    /// config syntax. Which bytes are hostile is platform-specific, and two of
    /// the POSIX ones cannot appear in a Windows filename at all:
    /// `"` is outright illegal (`< > : " / \ | ? *` are reserved), and `\` is
    /// the path separator, so `..\back\slash` silently creates NESTED
    /// directories rather than a literal name. Using the POSIX spelling on
    /// Windows therefore failed at `create_dir_all` with os error 123 — the
    /// test never reached the behaviour it exists to check.
    ///
    /// The Windows spelling keeps every metacharacter that IS legal (space,
    /// `;`, `$(...)`, `'`) and adds the vectors that actually matter to
    /// `cmd.exe` and PowerShell — `%VAR%` expansion, `^` escape, `&` command
    /// separator, backtick escape, and `!` delayed expansion. That is a
    /// strictly larger injection surface for this host, not a reduced one.
    fn metacharacter_workspace_name() -> &'static str {
        if cfg!(windows) {
            "workspace with spaces;$(not-a-command)'quoted^caret&amp%PATH%!bang`tick"
        } else {
            "workspace with spaces;$(not-a-command)'quoted\"back\\slash"
        }
    }

    /// The direct PTY path must launch the packaged native executable with the
    /// same isolated Responses-provider contract as production Codex. The
    /// metacharacter-bearing workspace also proves trust TOML is serialized,
    /// rather than interpolated as executable/config syntax.
    #[tokio::test]
    async fn codex_direct_pty_uses_isolated_native_responses_launch() -> Result<()> {
        let log = NativeTuiTestLog::new("codex_direct_pty_uses_isolated_native_responses_launch")?;
        let temp_dir = TempDir::new().context("create Codex direct launch root")?;
        let workspace = temp_dir.path().join(metacharacter_workspace_name());
        fs::create_dir_all(&workspace).context("create metacharacter Codex workspace")?;
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
        let harness = logged_test_result(
            &log,
            "build_direct_codex_harness",
            NativeTuiHarnessBuilder::new(scenario_path)
                .agent_type(AgentType::Codex)
                .working_dir(workspace.clone())
                .proxy_port(12_347)
                .build()
                .await,
        )?;

        let command = logged_test_result(
            &log,
            "build_direct_codex_command",
            harness.build_agent_command(),
        )?;
        let argv = utf8_command_argv(&command)?;
        let base_url = "http://localhost:12347/v1";
        log.append(format!(
            "workspace={}\nargv={argv:?}\nHOME={:?}\nUSERPROFILE={:?}\nCODEX_HOME={:?}",
            workspace.display(),
            command.get_env("HOME"),
            command.get_env("USERPROFILE"),
            command.get_env("CODEX_HOME")
        ))?;
        assert_codex_native_argv(&argv, base_url, &log)?;

        let expected_home = workspace.as_os_str();
        let expected_codex_home = workspace.join(".codex");
        for key in ["HOME", "USERPROFILE"] {
            anyhow::ensure!(
                command.get_env(key) == Some(expected_home),
                "direct Codex {key} escaped isolation: {:?}; {}",
                command.get_env(key),
                log.failure_hint()
            );
        }
        anyhow::ensure!(
            command.get_env("CODEX_HOME") == Some(expected_codex_home.as_os_str())
                && command.get_env("CODEX_CONFIG_DIR").is_none(),
            "direct Codex did not use CODEX_HOME-only isolation; CODEX_HOME={:?} CODEX_CONFIG_DIR={:?}; {}",
            command.get_env("CODEX_HOME"),
            command.get_env("CODEX_CONFIG_DIR"),
            log.failure_hint()
        );
        for key in ["OPENAI_BASE_URL", "OPENAI_API_BASE", "CODEX_API_BASE"] {
            anyhow::ensure!(
                command.get_env(key) == Some(std::ffi::OsStr::new(base_url)),
                "direct Codex {key} omitted mock proxy: {:?}; {}",
                command.get_env(key),
                log.failure_hint()
            );
        }
        for key in ["OPENAI_API_KEY", "CODEX_API_KEY"] {
            anyhow::ensure!(
                command.get_env(key) == Some(std::ffi::OsStr::new("test-session")),
                "direct Codex {key} omitted its mock credential: {:?}; {}",
                command.get_env(key),
                log.failure_hint()
            );
        }
        assert_codex_trust_config(&workspace, &log)?;
        log.append("result=ok")?;
        Ok(())
    }

    /// Relative builder paths must be resolved before they are exported. If a
    /// relative `CODEX_HOME` is passed to a child whose cwd is that workspace,
    /// Codex resolves it twice and silently writes to `<workspace>/<workspace>`.
    #[tokio::test]
    async fn codex_native_launch_canonicalizes_relative_isolated_roots() -> Result<()> {
        let log =
            NativeTuiTestLog::new("codex_native_launch_canonicalizes_relative_isolated_roots")?;
        // `dunce` on both sides of every comparison in this test: the harness
        // exports the ordinary `C:\...` spelling, so building the EXPECTED value
        // with `Path::canonicalize` (which yields `\\?\C:\...` on Windows) would
        // fail the assertion on spelling alone rather than on behaviour.
        let current_dir = dunce::canonicalize(std::env::current_dir()?)?;
        let temp_dir = tempfile::Builder::new()
            .prefix("native-codex-relative-")
            .tempdir_in(&current_dir)?;
        let canonical_workspace = temp_dir.path().join("relative workspace");
        fs::create_dir(&canonical_workspace)?;
        let relative_workspace = canonical_workspace
            .strip_prefix(&current_dir)
            .context("temporary Codex workspace was not below current directory")?
            .to_path_buf();
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
        let harness = logged_test_result(
            &log,
            "build_relative_codex_harness",
            NativeTuiHarnessBuilder::new(scenario_path)
                .agent_type(AgentType::Codex)
                .working_dir(relative_workspace.clone())
                .proxy_port(12_350)
                .build()
                .await,
        )?;
        let command = logged_test_result(
            &log,
            "build_relative_codex_command",
            harness.build_agent_command(),
        )?;
        let discovered_root = logged_test_result(
            &log,
            "discover_relative_codex_session_root",
            harness.get_session_directory(),
        )?;
        let canonical_workspace = dunce::canonicalize(&canonical_workspace)?;
        let canonical_codex_home = canonical_workspace.join(".codex");
        log.append(format!(
            "relative_workspace={}\ncanonical_workspace={}\nHOME={:?}\nCODEX_HOME={:?}\ndiscovered_root={}",
            relative_workspace.display(),
            canonical_workspace.display(),
            command.get_env("HOME"),
            command.get_env("CODEX_HOME"),
            discovered_root.display()
        ))?;

        for key in ["HOME", "USERPROFILE"] {
            anyhow::ensure!(
                command.get_env(key) == Some(canonical_workspace.as_os_str()),
                "relative Codex launch did not export canonical {key}; {}",
                log.failure_hint()
            );
        }
        anyhow::ensure!(
            command.get_env("CODEX_HOME") == Some(canonical_codex_home.as_os_str())
                && command.get_env("CODEX_CONFIG_DIR").is_none(),
            "relative Codex launch did not export canonical CODEX_HOME-only state; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            discovered_root == canonical_codex_home.join("sessions"),
            "relative Codex watcher root drifted from canonical CODEX_HOME; {}",
            log.failure_hint()
        );
        assert_codex_trust_config(&canonical_workspace, &log)?;
        log.append("result=ok")?;
        Ok(())
    }

    /// Recorder output paths use the recorder child's cwd as their relative
    /// base. Store an absolute path so the live readiness reader opens the same
    /// file for both explicit and auto-generated AHRs.
    #[tokio::test]
    async fn codex_recorder_canonicalizes_relative_ahr_paths() -> Result<()> {
        let log = NativeTuiTestLog::new("codex_recorder_canonicalizes_relative_ahr_paths")?;
        // `dunce` on both sides of every comparison in this test: the harness
        // exports the ordinary `C:\...` spelling, so building the EXPECTED value
        // with `Path::canonicalize` (which yields `\\?\C:\...` on Windows) would
        // fail the assertion on spelling alone rather than on behaviour.
        let current_dir = dunce::canonicalize(std::env::current_dir()?)?;
        let temp_dir = tempfile::Builder::new()
            .prefix("native-codex-relative-recorder-")
            .tempdir_in(&current_dir)?;
        let canonical_workspace = temp_dir.path().join("relative recorder workspace");
        fs::create_dir(&canonical_workspace)?;
        let relative_workspace = canonical_workspace
            .strip_prefix(&current_dir)
            .context("temporary Codex recorder workspace was not relative to current directory")?
            .to_path_buf();
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
        let explicit = logged_test_result(
            &log,
            "build_explicit_relative_ahr_harness",
            NativeTuiHarnessBuilder::new(scenario_path.clone())
                .agent_type(AgentType::Codex)
                .working_dir(relative_workspace.clone())
                .use_recorder(true)
                .ahr_output_file("explicit-relative.ahr")
                .build()
                .await,
        )?;
        let generated = logged_test_result(
            &log,
            "build_generated_relative_ahr_harness",
            NativeTuiHarnessBuilder::new(scenario_path)
                .agent_type(AgentType::Codex)
                .working_dir(relative_workspace.clone())
                .use_recorder(true)
                .build()
                .await,
        )?;
        log.append(format!(
            "explicit_ahr_option={:?}\ngenerated_ahr_option={:?}",
            explicit.ahr_output_file(),
            generated.ahr_output_file()
        ))?;
        let explicit_ahr = explicit.ahr_output_file().with_context(|| {
            format!(
                "explicit relative recorder AHR was lost; {}",
                log.failure_hint()
            )
        })?;
        let generated_ahr = generated.ahr_output_file().with_context(|| {
            format!(
                "auto-generated relative-workspace recorder AHR was lost; {}",
                log.failure_hint()
            )
        })?;
        let canonical_workspace = dunce::canonicalize(&canonical_workspace)?;
        log.append(format!(
            "relative_workspace={}\ncanonical_workspace={}\nexplicit_ahr={}\ngenerated_ahr={}",
            relative_workspace.display(),
            canonical_workspace.display(),
            explicit_ahr.display(),
            generated_ahr.display()
        ))?;
        anyhow::ensure!(
            explicit_ahr == canonical_workspace.join("explicit-relative.ahr")
                && generated_ahr.is_absolute()
                && generated_ahr.starts_with(&canonical_workspace)
                && generated_ahr.extension() == Some(std::ffi::OsStr::new("ahr")),
            "recorder AHR paths did not resolve against the canonical workspace; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// String-valued Codex environment/config surfaces cannot represent a
    /// non-UTF-8 workspace. Reject it before creating `.codex` rather than
    /// partially mutating a launch that cannot succeed.
    #[cfg(unix)]
    #[tokio::test]
    async fn codex_native_launch_rejects_non_utf8_workspace_without_state_writes() -> Result<()> {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let log = NativeTuiTestLog::new(
            "codex_native_launch_rejects_non_utf8_workspace_without_state_writes",
        )?;
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path().join(OsString::from_vec(b"codex-workspace-\xff".to_vec()));
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Codex)
            .working_dir(workspace.clone())
            .proxy_port(12_354)
            .build()
            .await?;
        let command_result = harness.build_agent_command();
        let state_created = workspace.join(".codex").exists();
        log.append(format!(
            "workspace={workspace:?}\ncommand_result={command_result:#?}\nstate_created={state_created}"
        ))?;
        anyhow::ensure!(
            command_result
                .as_ref()
                .is_err_and(|error| error.to_string().contains("not valid UTF-8"))
                && !state_created,
            "non-UTF-8 Codex workspace was mutated or not rejected early; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Regression: the single-turn `opencode run` child must be pinned to the
    /// isolated workspace by BOTH the OS cwd and `PWD`.
    ///
    /// `opencode run` bootstraps an instance for `process.cwd()` and then creates
    /// a second instance for `$PWD`, and runs the turn in the latter. Before this
    /// was fixed the command set only `current_dir`, so the inherited `PWD` —
    /// the agent-harbor checkout the test runner was launched from — won: real
    /// opencode opened its session against the monorepo, initialized VCS on the
    /// developer's branch, and started a whole-worktree snapshot that never
    /// finished inside the collect window. The turn produced only a user message,
    /// so `test_native_tui_multi_agent` reported "prompt completed without
    /// producing session events" for OpenCode alone.
    ///
    /// This asserts the launch contract directly, so the regression cannot come
    /// back without a live agent, a proxy, or a 15-second round trip.
    #[tokio::test]
    async fn opencode_run_command_pins_workspace_through_cwd_and_pwd() -> Result<()> {
        let log = NativeTuiTestLog::new("opencode_run_command_pins_workspace_through_cwd_and_pwd")?;
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path().join("opencode-workspace");
        fs::create_dir_all(&workspace)?;
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::OpenCode)
            .working_dir(workspace.clone())
            .proxy_port(12_361)
            .build()
            .await?;
        // Generates and stores the hermetic config the run command carries.
        harness.build_agent_command()?;

        let command = match harness.build_opencode_run_command("What is 2+2?") {
            Ok(command) => command,
            // The command builder resolves the real binary; without it there is
            // nothing to assert about, and that is an environment gap rather
            // than a contract violation.
            Err(error) if AgentType::OpenCode.resolve_binary().is_none() => {
                log.append(format!("opencode-local unavailable: {error:#}"))?;
                return Ok(());
            }
            Err(error) => return Err(error),
        };

        let current_dir = command.get_current_dir().map(Path::to_path_buf);
        let pwd = command.get_envs().find_map(|(key, value)| {
            (key == std::ffi::OsStr::new("PWD")).then(|| value.map(PathBuf::from))
        });
        log.append(format!(
            "workspace={}\ncurrent_dir={current_dir:?}\npwd={pwd:?}",
            workspace.display()
        ))?;

        anyhow::ensure!(
            current_dir.as_deref() == Some(workspace.as_path()),
            "opencode run must be launched into the isolated workspace; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            pwd == Some(Some(workspace.clone())),
            "opencode run must advertise the isolated workspace through PWD (an inherited PWD \
             sends real opencode to the launcher's directory instead); {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Regression: the **PTY** native-TUI launch must pin the workspace through
    /// BOTH the OS cwd and `PWD` too.
    ///
    /// `bc9492dc3` fixed only the two PTY-less single-turn launches (`opencode
    /// run`, `grok -p`). Every other native-TUI agent — claude, codex, gemini,
    /// qwen, copilot, amp, agy — goes through `build_agent_command()` and a
    /// `portable_pty::CommandBuilder`, which seeds its environment from the
    /// launching process and so carried the test runner's `PWD` (the agent-harbor
    /// checkout) into the agent while `cwd()` pointed at the isolated workspace.
    /// That is the same divergence, one code path over.
    ///
    /// Asserted on `build_agent_command()` rather than on a spawned agent because
    /// the pin now lives in that function's tail, which is the single point every
    /// PTY agent passes through. Gemini is the vehicle only because it takes a
    /// launch override and therefore needs no installed binary; the assertion is
    /// about code shared by all of them.
    ///
    /// Against the old code `get_env("PWD")` is the launcher's directory (or
    /// absent), never the workspace.
    #[tokio::test]
    async fn native_tui_pty_command_pins_workspace_through_cwd_and_pwd() -> Result<()> {
        let log =
            NativeTuiTestLog::new("native_tui_pty_command_pins_workspace_through_cwd_and_pwd")?;
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path().join("pty-workspace");
        fs::create_dir(&workspace)?;
        let pinned = temp_dir.path().join("gemini");
        fs::write(&pinned, "packaged-gemini-fixture")?;
        let harness =
            NativeTuiHarnessBuilder::new(scenarios_dir().join("basic/simple_text_short.yaml"))
                .agent_type(AgentType::Gemini)
                .working_dir(workspace.clone())
                .proxy_port(12_362)
                .agent_launch_override(ResolvedAgentLaunch::native(pinned))
                .build()
                .await?;

        let command = harness.build_agent_command()?;
        let expected = harness.working_dir().to_path_buf();
        let cwd = command.get_cwd().map(PathBuf::from);
        let pwd = command.get_env("PWD").map(PathBuf::from);
        log.append(format!(
            "expected={}\ncwd={cwd:?}\npwd={pwd:?}",
            expected.display()
        ))?;

        anyhow::ensure!(
            cwd.as_deref() == Some(expected.as_path()),
            "the PTY agent command must be launched into the isolated workspace; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            pwd.as_deref() == Some(expected.as_path()),
            "the PTY agent command must also advertise the isolated workspace \
             through PWD — CommandBuilder inherits the launching process's \
             environment, so without an explicit override the agent sees the \
             test runner's checkout; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            pwd != std::env::current_dir().ok(),
            "the fixture is meaningless if the workspace equals this process's \
             own cwd; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Native command construction must not follow nested state symlinks into
    /// the developer's real Codex home.
    #[cfg(unix)]
    #[tokio::test]
    async fn codex_native_launch_rejects_nested_state_symlinks() -> Result<()> {
        use std::os::unix::fs::symlink;

        let log = NativeTuiTestLog::new("codex_native_launch_rejects_nested_state_symlinks")?;
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");

        let config_workspace = temp_dir.path().join("config-workspace");
        let config_home = config_workspace.join(".codex");
        fs::create_dir_all(&config_home)?;
        let external_config = temp_dir.path().join("developer-config.toml");
        fs::write(&external_config, "developer-state-must-survive\n")?;
        symlink(&external_config, config_home.join("config.toml"))?;
        let config_harness = NativeTuiHarnessBuilder::new(scenario_path.clone())
            .agent_type(AgentType::Codex)
            .working_dir(config_workspace)
            .proxy_port(12_351)
            .build()
            .await?;
        let config_result = config_harness.build_agent_command();
        log.append(format!("config_command_result={config_result:#?}"))?;
        let config_error = config_result.err().with_context(|| {
            format!(
                "symlinked Codex config unexpectedly produced a native command; {}",
                log.failure_hint()
            )
        })?;
        let external_config_after = fs::read_to_string(&external_config)?;

        let sessions_workspace = temp_dir.path().join("sessions-workspace");
        let sessions_home = sessions_workspace.join(".codex");
        fs::create_dir_all(&sessions_home)?;
        let external_sessions = temp_dir.path().join("developer-sessions");
        fs::create_dir(&external_sessions)?;
        let external_rollout = external_sessions.join("rollout-must-not-be-read.jsonl");
        fs::write(&external_rollout, "developer-session-must-survive\n")?;
        symlink(&external_sessions, sessions_home.join("sessions"))?;
        let sessions_harness = NativeTuiHarnessBuilder::new(scenario_path.clone())
            .agent_type(AgentType::Codex)
            .working_dir(sessions_workspace)
            .proxy_port(12_352)
            .build()
            .await?;
        let sessions_result = sessions_harness.build_agent_command();
        log.append(format!("sessions_command_result={sessions_result:#?}"))?;
        let sessions_error = sessions_result.err().with_context(|| {
            format!(
                "symlinked Codex sessions unexpectedly produced a native command; {}",
                log.failure_hint()
            )
        })?;
        let external_rollout_after = fs::read_to_string(&external_rollout)?;

        let calendar_workspace = temp_dir.path().join("calendar-workspace");
        let calendar_sessions = calendar_workspace.join(".codex/sessions");
        fs::create_dir_all(&calendar_sessions)?;
        let external_calendar = temp_dir.path().join("developer-calendar");
        fs::create_dir(&external_calendar)?;
        let external_calendar_marker = external_calendar.join("must-not-be-touched");
        fs::write(
            &external_calendar_marker,
            "developer-calendar-must-survive\n",
        )?;
        symlink(&external_calendar, calendar_sessions.join("2026"))?;
        let calendar_harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Codex)
            .working_dir(calendar_workspace)
            .proxy_port(12_353)
            .build()
            .await?;
        let calendar_result = calendar_harness.build_agent_command();
        log.append(format!("calendar_command_result={calendar_result:#?}"))?;
        let calendar_error = calendar_result.err().with_context(|| {
            format!(
                "nested symlinked Codex calendar unexpectedly produced a native command; {}",
                log.failure_hint()
            )
        })?;
        let external_calendar_after = fs::read_to_string(&external_calendar_marker)?;
        log.append(format!(
            "config_error={config_error:#}\nsessions_error={sessions_error:#}\n\
             calendar_error={calendar_error:#}\n\
             external_config_after={external_config_after:?}\n\
             external_rollout_after={external_rollout_after:?}\n\
             external_calendar_after={external_calendar_after:?}"
        ))?;

        anyhow::ensure!(
            config_error.to_string().contains("symlinked isolated Codex config")
                && external_config_after == "developer-state-must-survive\n",
            "symlinked config was not rejected without mutation; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            calendar_error.to_string().contains("symlinked isolated Codex state entry")
                && external_calendar_after == "developer-calendar-must-survive\n",
            "nested symlinked Codex calendar was not rejected without mutation; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            sessions_error
                .to_string()
                .contains("symlinked isolated Codex sessions directory")
                && external_rollout_after == "developer-session-must-survive\n",
            "symlinked sessions directory was not rejected without mutation; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Regular hard links are not detectable as links via `symlink_metadata`.
    /// Replacing the config directory entry atomically must leave the external
    /// inode untouched while giving Codex its own trust file.
    #[cfg(unix)]
    #[tokio::test]
    async fn codex_trust_config_replaces_hard_link_without_mutating_external_inode() -> Result<()> {
        use std::os::unix::fs::MetadataExt;

        let log = NativeTuiTestLog::new(
            "codex_trust_config_replaces_hard_link_without_mutating_external_inode",
        )?;
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path().join("hard-link-workspace");
        let codex_home = workspace.join(".codex");
        fs::create_dir_all(&codex_home)?;
        let external = temp_dir.path().join("developer-config.toml");
        fs::write(&external, "developer-state-must-survive\n")?;
        let config_path = codex_home.join("config.toml");
        fs::hard_link(&external, &config_path)?;
        let shared_inode = fs::metadata(&external)?.ino();

        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Codex)
            .working_dir(workspace.clone())
            .proxy_port(12_355)
            .build()
            .await?;
        let command_result = harness.build_agent_command();
        let external_after = fs::read_to_string(&external)?;
        let config_inode_after = fs::metadata(&config_path)?.ino();
        log.append(format!(
            "command_result={command_result:#?}\nshared_inode={shared_inode}\nconfig_inode_after={config_inode_after}\nexternal_after={external_after:?}"
        ))?;
        command_result.with_context(|| {
            format!(
                "hard-linked config could not be replaced safely; {}",
                log.failure_hint()
            )
        })?;
        anyhow::ensure!(
            external_after == "developer-state-must-survive\n"
                && config_inode_after != shared_inode,
            "Codex trust config mutated an external hard-linked inode; {}",
            log.failure_hint()
        );
        assert_codex_trust_config(&workspace, &log)?;
        log.append("result=ok")?;
        Ok(())
    }

    /// Validate nested file links and Unix special files independently from
    /// directory links. Neither external content nor a live socket endpoint may
    /// be followed, replaced, or removed while rejecting the launch.
    #[cfg(unix)]
    #[tokio::test]
    async fn codex_native_launch_rejects_nested_file_links_and_special_files() -> Result<()> {
        use std::os::unix::fs::{FileTypeExt, symlink};
        use std::os::unix::net::UnixListener;

        let log = NativeTuiTestLog::new(
            "codex_native_launch_rejects_nested_file_links_and_special_files",
        )?;
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");

        let linked_workspace = temp_dir.path().join("nested-file-link-workspace");
        let linked_calendar = linked_workspace.join(".codex/sessions/2026/08/16");
        fs::create_dir_all(&linked_calendar)?;
        let external = temp_dir.path().join("developer-history.jsonl");
        fs::write(&external, "developer-history-must-survive\n")?;
        symlink(&external, linked_calendar.join("history.jsonl"))?;
        let linked_harness = NativeTuiHarnessBuilder::new(scenario_path.clone())
            .agent_type(AgentType::Codex)
            .working_dir(linked_workspace)
            .proxy_port(12_356)
            .build()
            .await?;
        let linked_result = linked_harness.build_agent_command();
        let external_after = fs::read_to_string(&external)?;

        let special_workspace = temp_dir.path().join("special-file-workspace");
        let special_sessions = special_workspace.join(".codex/sessions");
        fs::create_dir_all(&special_sessions)?;
        let socket_path = special_sessions.join("state.sock");
        let listener = UnixListener::bind(&socket_path)?;
        let special_harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Codex)
            .working_dir(special_workspace)
            .proxy_port(12_357)
            .build()
            .await?;
        let special_result = special_harness.build_agent_command();
        let socket_is_live = listener.local_addr().is_ok()
            && fs::symlink_metadata(&socket_path)?.file_type().is_socket();
        log.append(format!(
            "linked_result={linked_result:#?}\nexternal_after={external_after:?}\n\
             special_result={special_result:#?}\nsocket_is_live={socket_is_live}"
        ))?;

        anyhow::ensure!(
            linked_result.as_ref().is_err_and(|error| error
                .to_string()
                .contains("symlinked isolated Codex state entry"))
                && external_after == "developer-history-must-survive\n",
            "nested Codex state file link was followed or not rejected; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            special_result
                .as_ref()
                .is_err_and(|error| error.to_string().contains("is not a regular file"))
                && socket_is_live,
            "special Codex state file was mutated or not rejected; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Initialization starts the proxy before constructing the native command.
    /// A state-validation error must therefore roll back that already-running
    /// child and restore reinitialization state before returning the error.
    #[cfg(unix)]
    #[tokio::test]
    async fn codex_initialization_error_rolls_back_proxy_and_process_state() -> Result<()> {
        use std::os::unix::fs::symlink;

        let log =
            NativeTuiTestLog::new("codex_initialization_error_rolls_back_proxy_and_process_state")?;
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path().join("initialization-rollback-workspace");
        let codex_home = workspace.join(".codex");
        fs::create_dir_all(&codex_home)?;
        let external_sessions = temp_dir.path().join("external-sessions");
        fs::create_dir(&external_sessions)?;
        symlink(&external_sessions, codex_home.join("sessions"))?;
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
        let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Codex)
            .working_dir(workspace)
            .proxy_port(0)
            .build()
            .await?;

        let initialize_result = tokio::time::timeout(Duration::from_secs(30), harness.initialize())
            .await
            .context("Codex initialization rollback timed out")?;
        let state = (
            harness.proxy.lock().unwrap().is_none(),
            harness.pty_child.lock().unwrap().is_none(),
            harness.pty_output_thread.lock().unwrap().is_none(),
            harness.recorder.lock().unwrap().is_none(),
            harness.effective_proxy_port(),
            harness.initialized.load(Ordering::Acquire),
        );
        let cleanup_result = harness.cleanup().await;
        log.append(format!(
            "initialize_result={initialize_result:#?}\nstate={state:?}\ncleanup_result={cleanup_result:#?}"
        ))?;
        anyhow::ensure!(
            initialize_result.as_ref().is_err_and(|error| error
                .to_string()
                .contains("symlinked isolated Codex sessions directory"))
                && state == (true, true, true, true, 0, false)
                && cleanup_result.is_ok(),
            "failed Codex initialization left proxy/process/reinitialization state behind; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    fn codex_readiness_only_capture_keeps_a_bounded_suffix() -> Result<()> {
        let log = NativeTuiTestLog::new("codex_readiness_only_capture_keeps_a_bounded_suffix")?;
        let input = (0..COMPOSER_READINESS_CAPTURE_LIMIT + 31)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        let mut bounded = VecDeque::new();
        append_pty_output(&mut bounded, &input, Some(COMPOSER_READINESS_CAPTURE_LIMIT));
        let bounded_bytes = bounded.iter().copied().collect::<Vec<_>>();
        let expected = &input[input.len() - COMPOSER_READINESS_CAPTURE_LIMIT..];
        let mut full = VecDeque::new();
        append_pty_output(&mut full, &input, None);
        log.append(format!(
            "input_len={}\nbounded_len={}\nfull_len={}\nexpected_suffix_len={}",
            input.len(),
            bounded.len(),
            full.len(),
            expected.len()
        ))?;
        anyhow::ensure!(
            bounded_bytes == expected && full.len() == input.len(),
            "Codex readiness capture did not bound only the implicit stream; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// A silent PTY used to wedge the async interaction path in a blocking
    /// `Read::read`. Keep the real Unix master open while cancellation runs: a
    /// reader that still relies on EOF will miss the deadline. The master is
    /// then dropped before joining on failure so this regression never leaves a
    /// detached test thread behind.
    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn codex_silent_pty_reader_is_cancellable_without_closing_master() -> Result<()> {
        let log =
            NativeTuiTestLog::new("codex_silent_pty_reader_is_cancellable_without_closing_master")?;
        let pair = portable_pty::native_pty_system().openpty(PtySize {
            rows: DEFAULT_ROWS,
            cols: DEFAULT_COLS,
            pixel_width: 0,
            pixel_height: 0,
        })?;
        configure_cancellable_pty_reader(pair.master.as_ref())?;
        let reader = pair.master.try_clone_reader()?;
        let output = Arc::new(Mutex::new(VecDeque::new()));
        let status = Arc::new(Mutex::new(None));
        let reader_thread = spawn_pty_output_reader(
            "native-tui-codex-cancellation-regression".to_string(),
            reader,
            Arc::clone(&output),
            Arc::clone(&status),
            Some(COMPOSER_READINESS_CAPTURE_LIMIT),
        )?;

        // This timer runs on a single-thread Tokio runtime while the PTY is
        // silent. It would not fire if terminal reading moved back onto the
        // async executor.
        tokio::time::timeout(
            Duration::from_millis(250),
            tokio::time::sleep(Duration::from_millis(25)),
        )
        .await
        .context("silent PTY read blocked the current-thread async runtime")?;
        reader_thread.request_stop();
        let deadline = Instant::now() + Duration::from_millis(500);
        while !reader_thread.thread.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let stopped_while_master_open = reader_thread.thread.is_finished();
        log.append(format!(
            "stopped_while_master_open={stopped_while_master_open}\nstatus={:?}\noutput_len={}",
            status.lock().unwrap(),
            output.lock().unwrap().len()
        ))?;

        // Release the kernel endpoint before joining even on assertion failure.
        drop(pair);
        reader_thread.join()?;
        anyhow::ensure!(
            stopped_while_master_open && matches!(&*status.lock().unwrap(), Some(Ok(()))),
            "silent PTY reader did not stop cooperatively; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Reader teardown must still finish when child signaling and polling both
    /// fail. This directly guards against the former timeout branch that
    /// returned an error after silently detaching the reader JoinHandle.
    #[tokio::test]
    async fn direct_pty_cleanup_joins_reader_when_child_cleanup_fails() -> Result<()> {
        let log =
            NativeTuiTestLog::new("direct_pty_cleanup_joins_reader_when_child_cleanup_fails")?;
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
        let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Codex)
            .working_dir(temp_dir.path().to_path_buf())
            .build()
            .await?;
        // Pin the DIRECT path: this case injects a synthetic child and asserts
        // the direct-PTY teardown branch, which exists on every platform.
        // `build()` computes `windows_needs_recorder || self.use_recorder || …`,
        // so the builder setter cannot turn recorder mode OFF on Windows — the
        // field has to be cleared here. Without it, `kill_agent` took the
        // recorder branch, never called the injected child's failing
        // `kill`/`wait`, and the case silently stopped exercising its subject.
        //
        // The forcing exists for the ConPTY EOF problem when launching a REAL
        // agent; this harness launches nothing, so that rationale does not apply.
        harness.use_recorder = false;

        let dropped = Arc::new(AtomicBool::new(false));
        let reads = Arc::new(AtomicUsize::new(0));
        let reader = Box::new(WouldBlockReader {
            dropped: Arc::clone(&dropped),
            reads: Arc::clone(&reads),
        });
        let reader_thread = spawn_pty_output_reader(
            "native-tui-codex-failing-cleanup-regression".to_string(),
            reader,
            Arc::clone(&harness.captured_output_bytes),
            Arc::clone(&harness.pty_output_status),
            Some(COMPOSER_READINESS_CAPTURE_LIMIT),
        )?;
        *harness.pty_child.lock().unwrap() = Some(Box::new(FailingCleanupChild));
        *harness.pty_output_thread.lock().unwrap() = Some(reader_thread);

        let read_deadline = Instant::now() + Duration::from_millis(500);
        while reads.load(Ordering::Acquire) == 0 && Instant::now() < read_deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let started = reads.load(Ordering::Acquire) > 0;
        let cleanup_started = Instant::now();
        let cleanup_result = harness.kill_agent().await;
        let cleanup_elapsed = cleanup_started.elapsed();
        let reader_status = harness.pty_output_status.lock().unwrap().clone();
        log.append(format!(
            "started={started}\ncleanup_elapsed={cleanup_elapsed:?}\ncleanup_result={cleanup_result:#?}\nreader_status={reader_status:?}\nreader_dropped={}",
            dropped.load(Ordering::Acquire)
        ))?;

        let cleanup_error = cleanup_result.context("injected child cleanup unexpectedly succeeded");
        anyhow::ensure!(
            cleanup_error.is_err()
                && started
                && cleanup_elapsed < Duration::from_secs(1)
                && dropped.load(Ordering::Acquire)
                && matches!(reader_status, Some(Ok(())))
                && harness.pty_output_thread.lock().unwrap().is_none(),
            "failed child cleanup did not synchronously join the PTY reader; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// A watcher error must not short-circuit any later cleanup step. Exercise
    /// the top-level teardown with a live proxy and reader so the regression
    /// proves all independently owned state is released before the aggregated
    /// watcher failure is returned.
    #[tokio::test]
    async fn cleanup_continues_after_watcher_error_and_clears_all_state() -> Result<()> {
        let log =
            NativeTuiTestLog::new("cleanup_continues_after_watcher_error_and_clears_all_state")?;
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
        let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Codex)
            .working_dir(temp_dir.path().to_path_buf())
            .proxy_port(0)
            .build()
            .await?;
        harness.start_proxy().await?;
        harness.initialized.store(true, Ordering::Release);

        let stop_called = Arc::new(AtomicBool::new(false));
        *harness.session_watcher.lock().unwrap() = Some(Box::new(FailingStopWatcher {
            path: temp_dir.path().join("rollout.jsonl"),
            stop_called: Arc::clone(&stop_called),
        }));
        let (_tx, rx) = mpsc::channel(1);
        *harness.event_rx.lock().await = Some(rx);

        let reader_dropped = Arc::new(AtomicBool::new(false));
        let reads = Arc::new(AtomicUsize::new(0));
        let reader_thread = spawn_pty_output_reader(
            "native-tui-cleanup-after-watcher-error".to_string(),
            Box::new(WouldBlockReader {
                dropped: Arc::clone(&reader_dropped),
                reads: Arc::clone(&reads),
            }),
            Arc::clone(&harness.captured_output_bytes),
            Arc::clone(&harness.pty_output_status),
            Some(COMPOSER_READINESS_CAPTURE_LIMIT),
        )?;
        *harness.pty_output_thread.lock().unwrap() = Some(reader_thread);
        let read_deadline = Instant::now() + Duration::from_millis(500);
        while reads.load(Ordering::Acquire) == 0 && Instant::now() < read_deadline {
            std::thread::sleep(Duration::from_millis(5));
        }

        let cleanup_result = harness.cleanup().await;
        let watcher_cleared = harness.session_watcher.lock().unwrap().is_none();
        let receiver_cleared = harness.event_rx.lock().await.is_none();
        let reader_cleared = harness.pty_output_thread.lock().unwrap().is_none();
        let proxy_cleared = harness.proxy.lock().unwrap().is_none();
        log.append(format!(
            "cleanup_result={cleanup_result:#?}\nstop_called={}\nwatcher_cleared={watcher_cleared}\n\
             receiver_cleared={receiver_cleared}\nreader_cleared={reader_cleared}\n\
             reader_dropped={}\nproxy_cleared={proxy_cleared}\neffective_proxy_port={}\n\
             initialized={}",
            stop_called.load(Ordering::Acquire),
            reader_dropped.load(Ordering::Acquire),
            harness.effective_proxy_port(),
            harness.initialized.load(Ordering::Acquire),
        ))?;
        anyhow::ensure!(
            cleanup_result.as_ref().is_err_and(|error| {
                let message = error.to_string();
                message.contains("watcher:") && message.contains("injected watcher stop failure")
            }) && stop_called.load(Ordering::Acquire)
                && watcher_cleared
                && receiver_cleared
                && reader_cleared
                && reader_dropped.load(Ordering::Acquire)
                && proxy_cleared
                && harness.effective_proxy_port() == 0
                && !harness.initialized.load(Ordering::Acquire),
            "watcher failure short-circuited full harness cleanup; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// The recorder and its native-session watcher must receive the same
    /// isolated Codex roots as the `sh -c` child. Keeping these assignments only
    /// inside the shell command makes the watcher fall back to the host's global
    /// Codex history and can exhaust the recorder's descriptor limit.
    #[tokio::test]
    async fn codex_recorder_extracts_isolated_roots_as_structured_environment() -> Result<()> {
        let log = NativeTuiTestLog::new(
            "codex_recorder_extracts_isolated_roots_as_structured_environment",
        )?;
        let temp_dir = TempDir::new().context("create isolated Codex recorder root")?;
        let workspace = temp_dir.path().join("recorder workspace;$(not-a-command)'quoted");
        fs::create_dir_all(&workspace).context("create metacharacter Codex recorder workspace")?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");
        let harness = logged_test_result(
            &log,
            "build_codex_recorder_harness",
            NativeTuiHarnessBuilder::new(scenario_path)
                .agent_type(AgentType::Codex)
                .working_dir(workspace.clone())
                .proxy_port(12_348)
                .use_recorder(true)
                .build()
                .await,
        )?;
        let command = logged_test_result(
            &log,
            "build_codex_recorder_command",
            harness.build_agent_command_string(),
        )?;
        let (structured_environment, recorder_argv) = logged_test_result(
            &log,
            "split_codex_recorder_command",
            crate::recorder_handle::split_recorder_command(&command),
        )?;
        let direct_command = logged_test_result(
            &log,
            "build_matching_direct_codex_command",
            harness.build_agent_command(),
        )?;
        let direct_argv = utf8_command_argv(&direct_command)?;
        log.append(format!(
            "structured_environment={structured_environment:?}\nrecorder_argv={recorder_argv:?}\ndirect_argv={direct_argv:?}"
        ))?;

        let environment =
            structured_environment.into_iter().collect::<std::collections::HashMap<_, _>>();
        let expected_home = dunce::canonicalize(&workspace).unwrap_or_else(|_| workspace.clone());
        let expected_codex_home = expected_home.join(".codex");

        // Compare the PATHS, not their spelling. The command string is consumed
        // by `sh -c`, so it writes `CODEX_HOME={home}/.codex` with a POSIX
        // separator, while `Path::join` yields `\` on Windows. Both name the
        // same directory and Windows accepts either, so a byte comparison
        // asserts the platform rather than the contract. `Path::components()`
        // normalizes the separator, so this holds on every platform and cannot
        // drift if the command string's spelling changes.
        let same_path = |actual: Option<&String>, expected: &std::path::Path| {
            actual.is_some_and(|value| {
                std::path::Path::new(value).components().eq(expected.components())
            })
        };
        for key in ["HOME", "USERPROFILE"] {
            anyhow::ensure!(
                same_path(environment.get(key), &expected_home),
                "structured recorder {key} did not match its isolated child: {:?}; {}",
                environment.get(key),
                log.failure_hint()
            );
        }
        anyhow::ensure!(
            same_path(environment.get("CODEX_HOME"), &expected_codex_home)
                && !environment.contains_key("CODEX_CONFIG_DIR"),
            "structured recorder did not preserve CODEX_HOME-only isolation: CODEX_HOME={:?} CODEX_CONFIG_DIR={:?}; {}",
            environment.get("CODEX_HOME"),
            environment.get("CODEX_CONFIG_DIR"),
            log.failure_hint()
        );
        let base_url = "http://localhost:12348/v1";
        for key in ["OPENAI_BASE_URL", "OPENAI_API_BASE", "CODEX_API_BASE"] {
            anyhow::ensure!(
                environment.get(key).map(String::as_str) == Some(base_url),
                "structured recorder environment lost {key}: {:?}; {}",
                environment.get(key),
                log.failure_hint()
            );
        }
        for key in ["OPENAI_API_KEY", "CODEX_API_KEY"] {
            anyhow::ensure!(
                environment.get(key).map(String::as_str) == Some("test-session"),
                "structured recorder environment lost {key}: {:?}; {}",
                environment.get(key),
                log.failure_hint()
            );
        }
        anyhow::ensure!(
            !environment.contains_key("model_provider"),
            "shell assignments after the Codex executable were misclassified as environment: {environment:?}; {}",
            log.failure_hint()
        );
        assert_codex_native_argv(&recorder_argv, base_url, &log)?;
        anyhow::ensure!(
            recorder_argv == direct_argv,
            "direct and recorder Codex argv drifted: direct={direct_argv:?} recorder={recorder_argv:?}; {}",
            log.failure_hint()
        );
        assert_codex_trust_config(&workspace, &log)?;
        log.append("result=ok")?;
        Ok(())
    }

    /// Goose 1.50.1's startup paint, captured first-hand under a 120x40 PTY
    /// with the harness's own isolated environment, split at the exact read
    /// boundaries the capture recorded. Only the workspace path and window
    /// title are replaced with neutral placeholders; every byte that the
    /// readiness predicate reads is verbatim.
    ///
    /// | frame | offset | at     | adds                                      |
    /// |-------|--------|--------|-------------------------------------------|
    /// | 1     | 0      | +1.515 | banner, `goose is ready`, extensions line |
    /// | 2     | 390    | +1.578 | the context-budget row                    |
    /// | 3     | 493    | +1.579 | bracketed-paste enable (nothing visible)  |
    /// | 4     | 501    | +1.581 | the composer row — input is accepted HERE |
    /// | 5     | 567    | +4.196 | the echo of a typed prompt                |
    const GOOSE_1_50_1_STARTUP_FRAMES: [&str; 5] = [
        concat!(
            "\x1b]0;\u{1fabf} goose-smoke\x07\r\n  \x1b[37m  __( O)>\x1b[0m  \x1b[32m\u{25cf}",
            "\x1b[0m \x1b[2mnew session\x1b[0m \x1b[2m\u{b7}\x1b[0m \x1b[2mopenai\x1b[0m \x1b",
            "[36mgpt-4o\x1b[0m\r\n  \x1b[37m \\____)\x1b[0m  \x1b[2m \x1b[0m \x1b[2m20261002_",
            "1\x1b[0m \x1b[2m\u{b7} /workspace/goose-smoke\x1b[0m\r\n  \x1b[37m   L L\x1b[0m ",
            " \x1b[37m   goose is ready\x1b[0m\r\n  \x1b[2m\u{23f3} loading extensions in bac",
            "kground...\x1b[0m\r\n",
        ),
        concat!(
            "  \x1b[32m\x1b[2m\u{254c}\u{254c}\u{254c}\u{254c}\u{254c}\u{254c}\u{254c}",
            "\u{254c}\u{254c}\u{254c}\u{254c}\u{254c}\u{254c}\u{254c}\u{254c}\u{254c}\u{254c}",
            "\u{254c}\u{254c}\u{254c}\x1b[0m \x1b[2m0%\x1b[0m \x1b[2m0/128k\x1b[0m\r\n",
        ),
        "\x1b[?2004h",
        concat!(
            "\x1b[?2026h\r\x1b[K> \x1b[2mEnter to send \u{b7} Ctrl+J newline\x1b[0m\r\x1b[2C",
            "\x1b[?2026l",
        ),
        "\x1b[?2026h\r\x1b[K> W\r\x1b[3C\x1b[?2026lhat is 2+2?",
    ];

    /// The screen the harness would read after `frames` of the Goose startup
    /// paint, emulated exactly as `current_terminal_screen_text` does.
    fn goose_screen_after(frames: usize) -> String {
        use ah_agents::native_tui_question::ScreenSize;
        let bytes = GOOSE_1_50_1_STARTUP_FRAMES[..frames].concat().into_bytes();
        NativeTuiHarness::terminal_screen_text(&bytes, ScreenSize::new(DEFAULT_COLS, DEFAULT_ROWS))
            .expect("Goose startup bytes render to a screen")
    }

    /// Goose's banner is painted BEFORE its composer exists, so a banner-only
    /// frame must not be treated as ready.
    ///
    /// This is the whole defect: the harness used to wait a blind 2 s and type,
    /// and under load the typed bytes arrived before frame 4 and were lost —
    /// goose created its session row, stored no message, issued no request, and
    /// the test died on its 60 s event timeout.
    #[test]
    fn goose_composer_readiness_accepts_rendered_prompt_and_rejects_startup_frames() -> Result<()> {
        let log = NativeTuiTestLog::new("goose_composer_readiness_accepts_rendered_prompt")?;
        for frames in 1..=3 {
            let screen = goose_screen_after(frames);
            log.append(format!("frames={frames}\nscreen=\n{screen}"))?;
            anyhow::ensure!(
                !NativeTuiHarness::goose_composer_ready_on_screen(&screen),
                "Goose startup frame {frames} has no composer row yet, but readiness accepted \
                 it; {}",
                log.failure_hint()
            );
        }

        let ready = goose_screen_after(4);
        log.append(format!("frames=4\nscreen=\n{ready}"))?;
        anyhow::ensure!(
            NativeTuiHarness::goose_composer_ready_on_screen(&ready),
            "Goose's mounted empty composer was not recognized as ready; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            !NativeTuiHarness::rendered_prompt_visible(&ready, "What is 2+2?"),
            "the empty composer must not already satisfy the rendered-prompt gate; {}",
            log.failure_hint()
        );

        // Once the prompt is typed the placeholder is replaced by the text, so
        // the submit gate fires and readiness stops claiming an empty composer.
        let typed = goose_screen_after(5);
        log.append(format!("frames=5\nscreen=\n{typed}"))?;
        anyhow::ensure!(
            NativeTuiHarness::rendered_prompt_visible(&typed, "What is 2+2?"),
            "Goose's composer echo must satisfy the rendered-prompt submit gate; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            !NativeTuiHarness::goose_composer_ready_on_screen(&typed),
            "a composer that already holds text is not an EMPTY mounted composer; {}",
            log.failure_hint()
        );

        // Each banner signal is load-bearing: a frame missing any of them is a
        // different build or a different launch configuration, not readiness.
        for (label, missing) in [
            ("banner glyph", ready.replace("( O)>", "( o)>")),
            (
                "new session",
                ready.replace("new session", "resumed session"),
            ),
            (
                "pinned provider/model",
                ready.replace("openai gpt-4o", "anthropic claude"),
            ),
        ] {
            anyhow::ensure!(
                !NativeTuiHarness::goose_composer_ready_on_screen(&missing),
                "readiness accepted a frame without its {label}; {}",
                log.failure_hint()
            );
        }
        log.append("result=ok")?;
        Ok(())
    }

    /// Goose's prompt injection now reads a rendered screen, so both of its
    /// transports must expose one: the recorder path needs a retained AHR even
    /// when the caller only asked for recorder IPC, and the direct-PTY path
    /// needs its output reader.
    #[tokio::test]
    async fn goose_recorder_allocates_readiness_ahr_and_direct_path_captures_pty() -> Result<()> {
        let log =
            NativeTuiTestLog::new("goose_recorder_allocates_readiness_ahr_and_direct_captures")?;
        let temp_dir = TempDir::new().context("create Goose recorder-readiness workspace")?;
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");

        let first = NativeTuiHarnessBuilder::new(scenario_path.clone())
            .agent_type(AgentType::Goose)
            .working_dir(temp_dir.path().to_path_buf())
            .use_recorder(true)
            .build()
            .await
            .with_context(|| format!("build first Goose harness; {}", log.failure_hint()))?;
        let second = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Goose)
            .working_dir(temp_dir.path().to_path_buf())
            .use_recorder(true)
            .build()
            .await
            .with_context(|| format!("build second Goose harness; {}", log.failure_hint()))?;
        let first_ahr = first.ahr_output_file().with_context(|| {
            format!(
                "recorder-backed Goose harness omitted its readiness AHR, so the composer gate \
                 would poll an empty screen forever; {}",
                log.failure_hint()
            )
        })?;
        let second_ahr = second.ahr_output_file().with_context(|| {
            format!(
                "second recorder-backed Goose harness omitted its readiness AHR; {}",
                log.failure_hint()
            )
        })?;
        log.append(format!(
            "first_ahr={}\nsecond_ahr={}",
            first_ahr.display(),
            second_ahr.display()
        ))?;
        anyhow::ensure!(
            first_ahr.starts_with(temp_dir.path())
                && second_ahr.starts_with(temp_dir.path())
                && first_ahr.extension() == Some(std::ffi::OsStr::new("ahr"))
                && second_ahr != first_ahr,
            "generated Goose readiness AHRs were not unique workspace-contained files: \
             first={} second={}; {}",
            first_ahr.display(),
            second_ahr.display(),
            log.failure_hint()
        );

        // The screen gate and the retained AHR are one decision; see
        // `uses_recorder_screen_gate`.
        anyhow::ensure!(
            uses_recorder_screen_gate(AgentType::Goose),
            "Goose must be in the recorder screen-gate set; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Every recorder-backed Codex process needs a live AHR screen for the
    /// readiness gate, including callers that only requested recorder IPC.
    #[tokio::test]
    async fn codex_recorder_allocates_unique_workspace_readiness_ahr() -> Result<()> {
        let log = NativeTuiTestLog::new("codex_recorder_allocates_unique_workspace_readiness_ahr")?;
        let temp_dir = TempDir::new().context("create Codex recorder-readiness workspace")?;
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");

        let first = logged_test_result(
            &log,
            "build_first_codex_readiness_ahr_harness",
            NativeTuiHarnessBuilder::new(scenario_path.clone())
                .agent_type(AgentType::Codex)
                .working_dir(temp_dir.path().to_path_buf())
                .use_recorder(true)
                .build()
                .await,
        )?;
        let second = logged_test_result(
            &log,
            "build_second_codex_readiness_ahr_harness",
            NativeTuiHarnessBuilder::new(scenario_path)
                .agent_type(AgentType::Codex)
                .working_dir(temp_dir.path().to_path_buf())
                .use_recorder(true)
                .build()
                .await,
        )?;
        log.append(format!(
            "first_ahr_option={:?}\nsecond_ahr_option={:?}",
            first.ahr_output_file(),
            second.ahr_output_file()
        ))?;
        let first_ahr = first.ahr_output_file().with_context(|| {
            format!(
                "first recorder-backed Codex harness omitted readiness AHR; {}",
                log.failure_hint()
            )
        })?;
        let second_ahr = second.ahr_output_file().with_context(|| {
            format!(
                "second recorder-backed Codex harness omitted readiness AHR; {}",
                log.failure_hint()
            )
        })?;
        log.append(format!(
            "first_ahr={}\nsecond_ahr={}",
            first_ahr.display(),
            second_ahr.display()
        ))?;
        anyhow::ensure!(
            first_ahr.starts_with(temp_dir.path())
                && second_ahr.starts_with(temp_dir.path())
                && first_ahr.extension() == Some(std::ffi::OsStr::new("ahr"))
                && second_ahr.extension() == Some(std::ffi::OsStr::new("ahr"))
                && first_ahr != second_ahr,
            "generated Codex readiness AHRs were not unique workspace-contained files: \
             first={} second={}; {}",
            first_ahr.display(),
            second_ahr.display(),
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// The AntiGravity session-file discovery matches both transcripts and
    /// reads `transcript_full.jsonl` when both exist, even when the lossy
    /// `transcript.jsonl` is the newer file; the lossy one alone still works.
    #[tokio::test]
    async fn antigravity_session_discovery_prefers_full_transcript() -> Result<()> {
        use ah_agents::agy_session::source::{TRANSCRIPT_FILE_NAME, TRANSCRIPT_FULL_FILE_NAME};

        let log = NativeTuiTestLog::new("antigravity_session_discovery_prefers_full_transcript")?;
        let temp_dir = TempDir::new().context("create AntiGravity discovery workspace")?;
        let harness =
            NativeTuiHarnessBuilder::new(scenarios_dir().join("basic/simple_text_short.yaml"))
                .agent_type(AgentType::AntiGravity)
                .working_dir(temp_dir.path().to_path_buf())
                .build()
                .await
                .with_context(|| format!("build AntiGravity harness; {}", log.failure_hint()))?;
        let brain = harness.get_session_directory()?;
        let both = brain.join("3f2b8c1e-0000-4e9b-8c2d-000000000001/.system_generated/logs");
        let lossy_only = brain.join("3f2b8c1e-0000-4e9b-8c2d-000000000002/.system_generated/logs");

        fs::create_dir_all(&both)?;
        fs::write(both.join(TRANSCRIPT_FULL_FILE_NAME), "{}\n")?;
        std::thread::sleep(Duration::from_millis(20));
        fs::write(both.join(TRANSCRIPT_FILE_NAME), "{}\n")?;
        let found_both = harness.find_newest_session_file(&brain)?;
        fs::remove_dir_all(brain.join("3f2b8c1e-0000-4e9b-8c2d-000000000001"))?;
        fs::create_dir_all(&lossy_only)?;
        fs::write(lossy_only.join(TRANSCRIPT_FILE_NAME), "{}\n")?;
        let found_lossy = harness.find_newest_session_file(&brain)?;
        log.append(format!("both={found_both:?}\nlossy_only={found_lossy:?}"))?;

        anyhow::ensure!(
            found_both.as_deref() == Some(both.join(TRANSCRIPT_FULL_FILE_NAME).as_path()),
            "discovery did not prefer transcript_full.jsonl: {found_both:?}; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            found_lossy.as_deref() == Some(lossy_only.join(TRANSCRIPT_FILE_NAME).as_path()),
            "discovery lost the lossy fallback: {found_lossy:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// AntiGravity always uses the recorder two-hop, and its prompt driver reads
    /// that recorder's live screen. An omitted explicit output path must still
    /// allocate the AHR that makes the readiness predicate observable.
    #[tokio::test]
    async fn antigravity_recorder_allocates_unique_workspace_readiness_ahr() -> Result<()> {
        let log =
            NativeTuiTestLog::new("antigravity_recorder_allocates_unique_workspace_readiness_ahr")?;
        let temp_dir = TempDir::new().context("create AntiGravity recorder-readiness workspace")?;
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");

        let first = NativeTuiHarnessBuilder::new(scenario_path.clone())
            .agent_type(AgentType::AntiGravity)
            .working_dir(temp_dir.path().to_path_buf())
            .build()
            .await
            .with_context(|| format!("build first AntiGravity harness; {}", log.failure_hint()))?;
        let second = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::AntiGravity)
            .working_dir(temp_dir.path().to_path_buf())
            .build()
            .await
            .with_context(|| format!("build second AntiGravity harness; {}", log.failure_hint()))?;
        let first_ahr = first.ahr_output_file().with_context(|| {
            format!(
                "first recorder-backed AntiGravity harness omitted readiness AHR; {}",
                log.failure_hint()
            )
        })?;
        let second_ahr = second.ahr_output_file().with_context(|| {
            format!(
                "second recorder-backed AntiGravity harness omitted readiness AHR; {}",
                log.failure_hint()
            )
        })?;
        log.append(format!(
            "first_ahr={}\nsecond_ahr={}",
            first_ahr.display(),
            second_ahr.display()
        ))?;
        anyhow::ensure!(
            first_ahr.starts_with(temp_dir.path())
                && second_ahr.starts_with(temp_dir.path())
                && first_ahr.extension() == Some(std::ffi::OsStr::new("ahr"))
                && second_ahr.extension() == Some(std::ffi::OsStr::new("ahr"))
                && first_ahr != second_ahr,
            "generated AntiGravity readiness AHRs were not unique workspace-contained files: \
             first={} second={}; {}",
            first_ahr.display(),
            second_ahr.display(),
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    fn codex_composer_readiness_rejects_partial_or_blocked_frames() -> Result<()> {
        let log =
            NativeTuiTestLog::new("codex_composer_readiness_rejects_partial_or_blocked_frames")?;
        let ready = format!(
            "OpenAI Codex (v0.144.1)\nmodel: {CODEX_NATIVE_SMOKE_MODEL}\n› Implement {{feature}}"
        );
        let inserted_prompt = "Add authentication to the API - pick the approach you think is best";
        let prompt_screen = format!(
            "OpenAI Codex (v0.144.1)\nmodel: {CODEX_NATIVE_SMOKE_MODEL}\n› {inserted_prompt}"
        );
        let rejected = [
            "OpenAI Codex\n›".to_string(),
            format!("model: {CODEX_NATIVE_SMOKE_MODEL}\n›"),
            format!("OpenAI Codex\nmodel: {CODEX_NATIVE_SMOKE_MODEL}"),
            format!(
                "OpenAI Codex\nmodel: {CODEX_NATIVE_SMOKE_MODEL}\n›\nDo you trust the contents"
            ),
            format!("OpenAI Codex\nmodel: {CODEX_NATIVE_SMOKE_MODEL}\n›\nShutting down..."),
        ];
        log.append(format!(
            "ready={ready:?}\nprompt_screen={prompt_screen:?}\nrejected={rejected:?}"
        ))?;
        anyhow::ensure!(
            NativeTuiHarness::codex_composer_ready_for_model(&ready, CODEX_NATIVE_SMOKE_MODEL)
                && !NativeTuiHarness::rendered_prompt_visible(&ready, inserted_prompt)
                && NativeTuiHarness::rendered_prompt_visible(&prompt_screen, inserted_prompt)
                && rejected.iter().all(|frame| !NativeTuiHarness::codex_composer_ready_for_model(
                    frame,
                    CODEX_NATIVE_SMOKE_MODEL
                )),
            "Codex readiness predicate accepted an incomplete/blocked frame; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    fn copilot_composer_readiness_rejects_partial_or_blocked_frames() -> Result<()> {
        let log =
            NativeTuiTestLog::new("copilot_composer_readiness_rejects_partial_or_blocked_frames")?;
        // The 1.0.4x splash (`GitHub Copilot v<version>` + the placeholder) and
        // the 1.0.70 splash (`Copilot v<version> uses AI.` + the bare `❯`
        // prompt, captured first-hand under `ah agent record` on Windows) are
        // both accepted, and each must be rejected when it is missing a piece or
        // carries a blocking dialog.
        let version = "1.0.40";
        let other_version = "1.0.70";
        let ready = format!(
            "GitHub Copilot v{version}\nDescribe a task to get started.\n\
             / commands\n? help\n{COPILOT_NATIVE_SMOKE_MODEL}"
        );
        let ready_current = format!(
            "╰─╯╰─╯ Copilot v{other_version} uses AI.\n❯\n\
             / commands · ? help · → next tab\n{COPILOT_NATIVE_SMOKE_MODEL}"
        );
        let prompt = "What is 2+2?";
        let prompt_screen = format!("{ready}\n{prompt}");
        let rejected = [
            format!(
                "Describe a task to get started.\n/ commands\n? help\n\
                 {COPILOT_NATIVE_SMOKE_MODEL}"
            ),
            format!("GitHub Copilot v{version}\nDescribe a task to get started."),
            format!(
                "GitHub Copilot v{version}\nDescribe a task to get started.\n/ commands\n\
                 ? help\n{COPILOT_NATIVE_SMOKE_MODEL}\nConfirm folder trust"
            ),
            format!(
                "GitHub Copilot v{version}\nDescribe a task to get started.\n/ commands\n\
                 ? help\n{COPILOT_NATIVE_SMOKE_MODEL}\nAuthentication failed"
            ),
            format!(
                "GitHub Copilot v{version}\nDescribe a task to get started.\n/ commands\n\
                 ? help\n{COPILOT_NATIVE_SMOKE_MODEL}\nError: provider unavailable"
            ),
            // The banner names a DIFFERENT build than the one this launch
            // resolved — the exact failure the hard-coded literal used to hide.
            format!(
                "Copilot v1.0.80 uses AI.\n❯\n/ commands · ? help\n\
                 {COPILOT_NATIVE_SMOKE_MODEL}"
            ),
            // Splash present, composer not yet mounted.
            format!(
                "╰─╯╰─╯ Copilot v{other_version} uses AI.\n\
                 / commands · ? help\n{COPILOT_NATIVE_SMOKE_MODEL}"
            ),
        ];
        log.append(format!(
            "ready={ready:?}\nready_current={ready_current:?}\n\
             prompt_screen={prompt_screen:?}\nrejected={rejected:?}"
        ))?;
        anyhow::ensure!(
            NativeTuiHarness::copilot_composer_ready_in_output(&ready, version)
                && NativeTuiHarness::copilot_composer_ready_in_output(
                    &ready_current,
                    other_version
                )
                && !NativeTuiHarness::rendered_prompt_visible(&ready, prompt)
                && NativeTuiHarness::rendered_prompt_visible(&prompt_screen, prompt)
                && rejected.iter().all(|frame| {
                    !NativeTuiHarness::copilot_composer_ready_in_output(frame, version)
                        && !NativeTuiHarness::copilot_composer_ready_in_output(frame, other_version)
                }),
            "Copilot readiness predicate accepted an incomplete/blocked frame; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// The shared native launcher must retain Codex's capability-model launch
    /// flag when the recorder drives the genuine question flow.
    #[tokio::test]
    async fn codex_recorder_question_flow_preserves_launch_flag() -> Result<()> {
        let log = NativeTuiTestLog::new("codex_recorder_question_flow_preserves_launch_flag")?;
        let temp_dir = TempDir::new().context("create Codex question-flow workspace")?;
        let scenario_path = scenarios_dir().join("e2e/native_tui_request_user_input.yaml");
        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Codex)
            .working_dir(temp_dir.path().to_path_buf())
            .proxy_port(12_349)
            .use_recorder(true)
            .native_tui_question_flow(true)
            .build()
            .await
            .with_context(|| {
                format!("build Codex question-flow harness; {}", log.failure_hint())
            })?;

        let command = harness.build_agent_command_string().with_context(|| {
            format!(
                "build Codex question-flow recorder command; {}",
                log.failure_hint()
            )
        })?;
        let (_, argv) =
            crate::recorder_handle::split_recorder_command(&command).with_context(|| {
                format!(
                    "split Codex question-flow recorder command; {}",
                    log.failure_hint()
                )
            })?;
        log.append(format!("command={command:?}\nargv={argv:?}"))?;
        assert_codex_native_argv(&argv, "http://localhost:12349/v1", &log)?;
        let launch_flag_count = argv
            .windows(2)
            .filter(|pair| {
                pair[0] == "-c" && pair[1] == "features.default_mode_request_user_input=true"
            })
            .count();
        anyhow::ensure!(
            launch_flag_count == 1,
            "Codex question flow lost or duplicated its request_user_input launch flag: \
             argv={argv:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[tokio::test]
    async fn codex_session_discovery_recurses_calendar_directories() -> Result<()> {
        let log = NativeTuiTestLog::new("codex_session_discovery_recurses_calendar_directories")?;
        let temp_dir = TempDir::new().context("create Codex discovery workspace")?;
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Codex)
            .working_dir(temp_dir.path().to_path_buf())
            .build()
            .await?;
        let session_root = harness.get_session_directory()?;
        let rollout_directory = session_root.join("1900/01/02");
        fs::create_dir_all(&rollout_directory)?;
        let rollout = rollout_directory.join("rollout-local-calendar-test.jsonl");
        fs::write(&rollout, "{}\n")?;

        let discovered = harness.find_newest_session_file(&session_root)?;
        log.append(format!(
            "session_root={}\nrollout={}\ndiscovered={discovered:?}",
            session_root.display(),
            rollout.display()
        ))?;
        anyhow::ensure!(
            session_root == temp_dir.path().join(".codex/sessions")
                && discovered.as_deref() == Some(rollout.as_path()),
            "Codex direct discovery did not recurse its isolated calendar tree: \
             root={} discovered={discovered:?}; {}",
            session_root.display(),
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Discovery must not follow a rollout-shaped file symlink out of the
    /// isolated sessions tree.
    #[cfg(unix)]
    #[tokio::test]
    async fn codex_session_discovery_rejects_symlinked_rollout_files() -> Result<()> {
        use std::os::unix::fs::symlink;

        let log = NativeTuiTestLog::new("codex_session_discovery_rejects_symlinked_rollout_files")?;
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path().join("workspace");
        fs::create_dir(&workspace)?;
        let harness =
            NativeTuiHarnessBuilder::new(scenarios_dir().join("basic/simple_text_short.yaml"))
                .agent_type(AgentType::Codex)
                .working_dir(workspace)
                .build()
                .await?;
        harness.build_agent_command()?;
        let session_root = harness.get_session_directory()?;
        let calendar_directory = session_root.join("1900/01/02");
        fs::create_dir_all(&calendar_directory)?;
        let external_rollout = temp_dir.path().join("developer-rollout.jsonl");
        fs::write(&external_rollout, "developer-state-must-not-be-read\n")?;
        let linked_rollout = calendar_directory.join("rollout-symlink.jsonl");
        symlink(&external_rollout, &linked_rollout)?;

        let discovered = harness.find_newest_session_file(&session_root)?;
        log.append(format!(
            "session_root={}\nlinked_rollout={}\nexternal_rollout={}\ndiscovered={discovered:?}",
            session_root.display(),
            linked_rollout.display(),
            external_rollout.display()
        ))?;
        anyhow::ensure!(
            discovered.is_none(),
            "Codex discovery followed a symlinked rollout file; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// The direct PTY child, recorder shell child, watcher discovery, and
    /// session-directory calculation must all agree on one isolated Goose
    /// state tree. This catches both host XDG leakage and regressions back to
    /// the legacy-only `*.jsonl` matcher.
    #[tokio::test]
    async fn goose_native_tui_uses_isolated_sqlite_session_store() -> Result<()> {
        let log = NativeTuiTestLog::new("goose_native_tui_uses_isolated_sqlite_session_store")?;
        let temp_dir = TempDir::new().context("create isolated Goose workspace")?;
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Goose)
            .working_dir(temp_dir.path().to_path_buf())
            .proxy_port(12_350)
            .build()
            .await
            .with_context(|| format!("build Goose harness; {}", log.failure_hint()))?;

        let direct = harness
            .build_agent_command()
            .with_context(|| format!("build direct Goose command; {}", log.failure_hint()))?;
        let expected_environment = goose_isolated_home_env(temp_dir.path());
        for (key, expected) in &expected_environment {
            anyhow::ensure!(
                direct.get_env(key) == Some(expected.as_os_str()),
                "direct Goose command retained a host value for {key}: {:?}; {}",
                direct.get_env(key),
                log.failure_hint()
            );
        }
        let expected_path_root = goose_isolated_path_root(temp_dir.path());
        anyhow::ensure!(
            direct.get_env(GOOSE_PATH_ROOT_ENV_VAR) == Some(expected_path_root.as_os_str()),
            "direct Goose command did not override GOOSE_PATH_ROOT: {:?}; {}",
            direct.get_env(GOOSE_PATH_ROOT_ENV_VAR),
            log.failure_hint()
        );

        let recorder_command = harness
            .build_agent_command_string()
            .with_context(|| format!("build recorder Goose command; {}", log.failure_hint()))?;
        let (recorder_environment, recorder_argv) =
            crate::recorder_handle::split_recorder_command(&recorder_command)
                .with_context(|| format!("parse recorder Goose command; {}", log.failure_hint()))?;
        let recorder_environment =
            recorder_environment.into_iter().collect::<std::collections::HashMap<_, _>>();
        for (key, expected) in &expected_environment {
            anyhow::ensure!(
                recorder_environment.get(*key).map(String::as_str)
                    == Some(expected.to_string_lossy().as_ref()),
                "recorder Goose command retained a host value for {key}: {:?}; {}",
                recorder_environment.get(*key),
                log.failure_hint()
            );
        }
        anyhow::ensure!(
            recorder_environment.get(GOOSE_PATH_ROOT_ENV_VAR).map(String::as_str)
                == Some(expected_path_root.to_string_lossy().as_ref()),
            "recorder Goose child did not override GOOSE_PATH_ROOT: {:?}; {}",
            recorder_environment.get(GOOSE_PATH_ROOT_ENV_VAR),
            log.failure_hint()
        );
        anyhow::ensure!(
            recorder_argv.first().map(String::as_str) == Some(AgentType::Goose.binary_name())
                && !recorder_argv.iter().any(|argument| argument == "env"),
            "recorder Goose argv retained a platform-specific env wrapper: {recorder_argv:?}; {}",
            log.failure_hint()
        );

        let expected_sessions = goose_sessions_dir_under_path_root(&expected_path_root);
        let actual_sessions = harness
            .get_session_directory()
            .with_context(|| format!("resolve Goose session directory; {}", log.failure_hint()))?;
        anyhow::ensure!(
            actual_sessions == expected_sessions,
            "Goose watcher escaped isolated state: expected={} actual={}; {}",
            expected_sessions.display(),
            actual_sessions.display(),
            log.failure_hint()
        );
        let database = actual_sessions.join(GOOSE_SESSIONS_DB_FILE);
        anyhow::ensure!(
            harness.matches_session_file_pattern(&database),
            "native-TUI discovery rejected Goose sessions.db; {}",
            log.failure_hint()
        );
        let (_, inferred) = create_watcher_for_path(&database)
            .await
            .with_context(|| format!("create Goose SQLite watcher; {}", log.failure_hint()))?;
        anyhow::ensure!(
            inferred == ah_core::observed_events::AgentType::Goose,
            "generic watcher inferred sessions.db as {inferred:?}; {}",
            log.failure_hint()
        );

        for agent in [
            AgentType::OpenCode,
            AgentType::Codex,
            AgentType::ClaudeCode,
            AgentType::Goose,
            AgentType::Grok,
            AgentType::Gemini,
            AgentType::Qwen,
            AgentType::Copilot,
            AgentType::Amp,
            AgentType::Cursor,
            AgentType::AntiGravity,
        ] {
            let expected = ah_domain_types::AgentSoftware::try_from(agent)
                .map_err(anyhow::Error::msg)?
                .cli_arg();
            anyhow::ensure!(
                canonical_recorder_agent_software(agent).as_deref() == Some(expected),
                "recorder identity followed an executable/proxy alias for {agent:?}; {}",
                log.failure_hint()
            );
        }

        log.append(format!(
            "direct_environment={expected_environment:#?}\n\
             recorder_command={recorder_command}\n\
             recorder_argv={recorder_argv:?}\n\
             sessions_db={}",
            database.display()
        ))?;
        log.append("result=ok")?;
        Ok(())
    }

    /// Direct and recorder transports must materialize one exact pinned Qwen
    /// launch, including fresh-session, local-provider, and isolated-state
    /// controls. Empty environment values deliberately override ambient state.
    #[tokio::test]
    async fn qwen_native_launch_is_shared_pinned_isolated_and_fresh() -> Result<()> {
        let log = NativeTuiTestLog::new("qwen_native_launch_is_shared_pinned_isolated_and_fresh")?;
        let temp_dir = TempDir::new().context("create Qwen launch regression workspace")?;
        let workspace = temp_dir.path().join("workspace with spaces;$(quoted)'name");
        fs::create_dir(&workspace).context("create Qwen launch workspace")?;
        let ambient_env = "OPENAI_API_KEY=ambient-credential-must-not-load\n\
                           OPENAI_BASE_URL=https://ambient.invalid/v1\n\
                           OPENAI_MODEL=ambient-model\n\
                           HTTPS_PROXY=https://ambient-proxy.invalid\n\
                           NO_COLOR=1\n";
        fs::write(workspace.join(".env"), ambient_env)?;
        let pinned = temp_dir.path().join("qwen-packaged-cli.js");
        fs::write(&pinned, "packaged-qwen-fixture")?;
        let canonical_pinned = dunce::canonicalize(&pinned)?;
        let harness =
            NativeTuiHarnessBuilder::new(scenarios_dir().join("basic/simple_text_short.yaml"))
                .agent_type(AgentType::Qwen)
                .working_dir(workspace.clone())
                .proxy_port(12_349)
                .agent_launch_override(ResolvedAgentLaunch::native(pinned))
                .build()
                .await
                .with_context(|| format!("build Qwen harness; {}", log.failure_hint()))?;
        let launch = harness.native_qwen_launch()?;
        let direct = harness
            .build_agent_command()
            .with_context(|| format!("build direct Qwen command; {}", log.failure_hint()))?;
        let direct_argv = utf8_command_argv(&direct)?;
        let recorder_command = harness
            .build_agent_command_string()
            .with_context(|| format!("build Qwen recorder command; {}", log.failure_hint()))?;
        let (recorder_environment, recorder_argv) =
            crate::recorder_handle::split_recorder_command(&recorder_command)?;
        let expected_argv = std::iter::once(launch.program.clone())
            .chain(launch.arguments.iter().cloned())
            .collect::<Vec<_>>();
        let canonical_workspace = dunce::canonicalize(&workspace)?;
        let qwen_dir = canonical_workspace.join(".qwen");
        let settings: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(qwen_dir.join("settings.json"))?)?;
        let qwen_env = fs::read(qwen_dir.join(".env"))?;
        let mut logged_settings = settings.clone();
        logged_settings["security"]["auth"]["apiKey"] = "<redacted>".into();
        let session_root = harness.get_session_directory()?;
        let session_id = harness.qwen_session_id().context("Qwen session ID unavailable")?;
        let empty_overrides = [
            "OPENAI_API_KEY",
            "QWEN_OAUTH",
            "DASHSCOPE_API_KEY",
            "QWEN_API_KEY",
            "QWEN_BASE_URL",
            "OPENAI_API_BASE",
            "ANTHROPIC_API_KEY",
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "AWS_ACCESS_KEY_ID",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
        ];
        let unique_environment_keys = launch
            .environment
            .iter()
            .map(|(key, _)| key)
            .collect::<std::collections::HashSet<_>>()
            .len()
            == launch.environment.len();
        log.append(format!(
            "workspace={}\npinned={}\nlaunch={launch:#?}\ndirect_argv={direct_argv:?}\n\
             recorder_command={recorder_command}\nrecorder_environment={recorder_environment:#?}\n\
             recorder_argv={recorder_argv:?}\nsession_root={}\nsession_id={session_id}\n\
             settings={logged_settings:#?}\nqwen_env={qwen_env:?}",
            canonical_workspace.display(),
            canonical_pinned.display(),
            session_root.display()
        ))?;
        anyhow::ensure!(
            launch.program == canonical_pinned.to_string_lossy()
                && direct_argv == expected_argv
                && recorder_argv == expected_argv
                && recorder_environment == launch.environment
                && launch.environment.iter().all(|(key, value)| {
                    direct.get_env(key) == Some(std::ffi::OsStr::new(value))
                })
                && unique_environment_keys
                && launch.environment.iter().any(|(key, value)| {
                    key == "HOME" && value == qwen_dir.to_string_lossy().as_ref()
                })
                && launch.environment.iter().any(|(key, value)| {
                    key == "USERPROFILE" && value == qwen_dir.to_string_lossy().as_ref()
                })
                && launch.environment.iter().any(|(key, value)| {
                    key == "QWEN_HOME" && value == qwen_dir.to_string_lossy().as_ref()
                })
                && launch.environment.iter().any(|(key, value)| {
                    key == "QWEN_RUNTIME_DIR" && value == qwen_dir.to_string_lossy().as_ref()
                })
                && launch
                    .environment
                    .iter()
                    .any(|(key, value)| key == "NO_COLOR" && value.is_empty())
                && launch
                    .environment
                    .iter()
                    .any(|(key, value)| { key == "QWEN_CODE_NO_RELAUNCH" && value == "true" })
                && launch
                    .environment
                    .iter()
                    .any(|(key, value)| key == "QWEN_DISABLE_AUTO_TITLE" && value == "1")
                && launch
                    .environment
                    .iter()
                    .any(|(key, value)| key == "AH_CMDTRACE_LOG" && value == "0")
                && launch
                    .environment
                    .iter()
                    .any(|(key, value)| key == "STACKABLE_HOOKS_LOG" && value == "0")
                && !launch.environment.iter().any(|(key, _)| key == "AH_CMDTRACE_DISABLE_SHIM")
                && empty_overrides.iter().all(|expected_key| {
                    launch
                        .environment
                        .iter()
                        .any(|(key, value)| key == expected_key && value.is_empty())
                })
                && launch
                    .arguments
                    .windows(2)
                    .any(|pair| { pair[0] == "--session-id" && pair[1] == session_id })
                && launch.arguments.windows(2).any(|pair| {
                    pair[0] == "--openai-base-url" && pair[1] == "http://127.0.0.1:12349/v1"
                })
                && !launch.arguments.iter().any(|argument| argument == "--openai-api-key")
                && !launch.arguments.iter().any(|argument| argument == QWEN_NATIVE_TEST_CREDENTIAL)
                && !launch
                    .environment
                    .iter()
                    .any(|(_, value)| value == QWEN_NATIVE_TEST_CREDENTIAL)
                && !direct_argv.iter().any(|argument| argument == QWEN_NATIVE_TEST_CREDENTIAL)
                && !recorder_command.contains(QWEN_NATIVE_TEST_CREDENTIAL)
                && !recorder_command.contains("ambient-credential-must-not-load")
                && !recorder_command.contains("ambient.invalid")
                && launch
                    .arguments
                    .windows(2)
                    .any(|pair| { pair[0] == "--model" && pair[1] == QWEN_NATIVE_SMOKE_MODEL })
                && !launch
                    .arguments
                    .iter()
                    .any(|argument| matches!(argument.as_str(), "--continue" | "--resume"))
                && session_root
                    == harness
                        .qwen_session_file_path()?
                        .parent()
                        .context("Qwen fixture session path omitted parent")?
                && fs::read_dir(&session_root)?.next().is_none()
                && settings["general"]["chatRecording"] == true
                && settings["security"]["auth"]["selectedType"] == "openai"
                && settings["security"]["auth"]["apiKey"] == QWEN_NATIVE_TEST_CREDENTIAL
                && settings["memory"]["enableManagedAutoMemory"] == false
                && settings["memory"]["enableManagedAutoDream"] == false
                && settings["memory"]["enableAutoSkill"] == false
                && settings["memory"]["enableTeamMemory"] == false
                && settings["memory"]["enableTeamMemorySync"] == false
                && settings["security"]["folderTrust"]["enabled"] == false
                && settings["tools"]["approvalMode"] == "yolo"
                && qwen_env == QWEN_ENV_BOUNDARY
                && fs::read_to_string(canonical_workspace.join(".env"))? == ambient_env,
            "Qwen direct/recorder launch contract drifted or admitted ambient state; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn qwen_launch_rejects_linked_state_and_rolls_back_partial_setup() -> Result<()> {
        use std::os::unix::fs::symlink;

        let log =
            NativeTuiTestLog::new("qwen_launch_rejects_linked_state_and_rolls_back_partial_setup")?;
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path().join("workspace");
        let qwen_dir = workspace.join(".qwen");
        fs::create_dir(&workspace)?;
        fs::create_dir(&qwen_dir)?;
        let external_settings = temp_dir.path().join("external-settings.json");
        fs::write(
            &external_settings,
            "developer-settings-must-remain-unchanged",
        )?;
        let settings_link = qwen_dir.join("settings.json");
        symlink(&external_settings, &settings_link)?;
        let pinned = temp_dir.path().join("qwen-packaged-cli.js");
        fs::write(&pinned, "packaged-qwen-fixture")?;
        let harness =
            NativeTuiHarnessBuilder::new(scenarios_dir().join("basic/simple_text_short.yaml"))
                .agent_type(AgentType::Qwen)
                .working_dir(workspace)
                .agent_launch_override(ResolvedAgentLaunch::native(pinned.clone()))
                .build()
                .await?;

        let launch = harness.native_qwen_launch();
        let mut remaining = fs::read_dir(&qwen_dir)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        remaining.sort();
        let external_contents = fs::read_to_string(&external_settings)?;
        log.append(format!(
            "launch={launch:#?}\nqwen_dir={}\nremaining={remaining:?}\nexternal_contents={external_contents:?}",
            qwen_dir.display()
        ))?;
        anyhow::ensure!(
            launch.is_err()
                && remaining == vec![settings_link]
                && external_contents == "developer-settings-must-remain-unchanged"
                && !qwen_dir.join("projects").exists()
                && !qwen_dir.join("tmp").exists()
                && !qwen_dir.join("history").exists(),
            "Qwen linked-state rejection followed a link or left partial launch state; {}",
            log.failure_hint()
        );

        // A late failure after settings creation must remove that owned file
        // before the newly created directories are rolled back.
        let file_rollback_workspace = temp_dir.path().join("file-rollback-workspace");
        let file_rollback_qwen = file_rollback_workspace.join(".qwen");
        let env_directory = file_rollback_qwen.join(".env");
        fs::create_dir_all(&env_directory)?;
        let file_rollback_harness =
            NativeTuiHarnessBuilder::new(scenarios_dir().join("basic/simple_text_short.yaml"))
                .agent_type(AgentType::Qwen)
                .working_dir(file_rollback_workspace)
                .agent_launch_override(ResolvedAgentLaunch::native(pinned))
                .build()
                .await?;
        let file_rollback_launch = file_rollback_harness.native_qwen_launch();
        let mut file_rollback_remaining = fs::read_dir(&file_rollback_qwen)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        file_rollback_remaining.sort();
        log.append(format!(
            "file_rollback_launch={file_rollback_launch:#?}\n\
             file_rollback_remaining={file_rollback_remaining:?}"
        ))?;
        anyhow::ensure!(
            file_rollback_launch.is_err()
                && file_rollback_remaining == vec![env_directory]
                && !file_rollback_qwen.join("settings.json").exists()
                && !file_rollback_qwen.join("projects").exists()
                && !file_rollback_qwen.join("tmp").exists()
                && !file_rollback_qwen.join("history").exists(),
            "Qwen late state failure left an owned file or directory behind; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// The failed Qwen recording contained only recorder hook diagnostics. That
    /// must never count as input readiness; prompt injection is allowed only
    /// after Qwen's own composer marker is present and initialization has ended.
    #[test]
    fn qwen_prompt_readiness_requires_completed_real_composer_frame() -> Result<()> {
        let log =
            NativeTuiTestLog::new("qwen_prompt_readiness_requires_completed_real_composer_frame")?;
        let hook_only = "[stackable-hooks] resolving hook chain\nShim Ready\nQwen - workspace";
        let approval_mode = if cfg!(windows) {
            "YOLO mode (tab to cycle)"
        } else {
            "YOLO mode (shift + tab to cycle)"
        };
        let still_initializing = ">_ Qwen Code (v0.19.9)\nInitializing...\n\
                                  Type your message or @path/to/file";
        let ready = format!(
            ">_ Qwen Code (v0.19.9)\nAPI Key | qwen3.5-plus\n\
             Type your message or @path/to/file\n{approval_mode}"
        );
        let ready_with_retained_initializing = format!(
            ">_ Qwen Code (v0.19.9)\nInitializing...\n\
             API Key | qwen3.5-plus\nType your message or @path/to/file\n{approval_mode}"
        );
        let exact_paste = NativeTuiHarness::ink_bracketed_paste("Qwen punctuation !?[]{}")?;
        let wrapped_prompt = "> Qwen punctuation !?\n[]{}\nYOLO mode";
        let control_results = [
            "unsafe\u{1b}[201~suffix",
            "two\nturns",
            "carriage\rreturn",
            "nul\0byte",
            "tab\tkey",
            "c1\u{009b}sequence",
        ]
        .map(NativeTuiHarness::ink_bracketed_paste);
        log.append(format!("hook_only={hook_only:?}"))?;
        log.append(format!("still_initializing={still_initializing:?}"))?;
        log.append(format!("ready={ready:?}"))?;
        log.append(format!(
            "ready_with_retained_initializing={ready_with_retained_initializing:?}\n\
             exact_paste={exact_paste:?}\nwrapped_prompt={wrapped_prompt:?}\n\
             control_results={control_results:#?}"
        ))?;

        anyhow::ensure!(
            !NativeTuiHarness::qwen_composer_ready_on_screen(hook_only),
            "recorder wrapper output was mistaken for a Qwen composer; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            !NativeTuiHarness::qwen_composer_ready_on_screen(still_initializing),
            "Qwen's initializing frame was mistaken for input readiness; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            NativeTuiHarness::qwen_composer_ready_on_screen(&ready),
            "completed Qwen composer frame was not recognized; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            !NativeTuiHarness::qwen_composer_ready_on_screen(&ready_with_retained_initializing),
            "Qwen readiness accepted a current screen that still showed initialization; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            exact_paste == b"\x1b[200~Qwen punctuation !?[]{}\x1b[201~"
                && NativeTuiHarness::rendered_prompt_visible(
                    wrapped_prompt,
                    "Qwen punctuation !?[]{}"
                )
                && !NativeTuiHarness::rendered_prompt_visible(
                    wrapped_prompt,
                    "Qwen punctuation !?[]()"
                )
                && control_results.iter().all(Result::is_err),
            "Qwen bracketed-paste/render/control-sequence contract drifted; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[test]
    fn antigravity_prompt_readiness_requires_signed_in_composer() -> Result<()> {
        let log =
            NativeTuiTestLog::new("antigravity_prompt_readiness_requires_signed_in_composer")?;
        let wrapper_only = "[stackable-hooks] resolved connect\nWhat is 2+2?";
        let signing_in = "Welcome to the Antigravity CLI. You are currently not signed in.\n\
                          Signing in...";
        let ready = "Antigravity CLI 1.1.10\nagent-harbor@example.invalid\n\
                     Agent Harbor Test\n>\n? for shortcuts";
        let prompt = "What is 2+2?";
        let prompt_screen = format!(
            "Antigravity CLI 1.1.10\nagent-harbor@example.invalid\n\
             Agent Harbor Test\n> {prompt}\n? for shortcuts"
        );
        log.append(format!("wrapper_only={wrapper_only:?}"))?;
        log.append(format!("signing_in={signing_in:?}"))?;
        log.append(format!("ready={ready:?}"))?;
        log.append(format!("prompt_screen={prompt_screen:?}"))?;

        anyhow::ensure!(
            !NativeTuiHarness::antigravity_composer_ready_on_screen(wrapper_only),
            "recorder diagnostics were mistaken for agy's composer; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            !NativeTuiHarness::antigravity_composer_ready_on_screen(signing_in),
            "agy's OAuth bootstrap frame was mistaken for its composer; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            NativeTuiHarness::antigravity_composer_ready_on_screen(ready)
                && !NativeTuiHarness::rendered_prompt_visible(ready, prompt)
                && NativeTuiHarness::rendered_prompt_visible(&prompt_screen, prompt),
            "agy's signed-in composer/prompt screen was not recognized; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Regression for a full-suite race in which the portpicker-selected port
    /// was released before `llm-api-proxy` could bind it. The internally managed
    /// proxy must own an OS-assigned port before that value reaches agent config;
    /// explicitly fixed and externally managed ports retain their old semantics.
    #[tokio::test(flavor = "multi_thread")]
    async fn default_internal_proxy_publishes_child_bound_port_before_agent_configuration()
    -> Result<()> {
        let log = NativeTuiTestLog::new(
            "default_internal_proxy_publishes_child_bound_port_before_agent_configuration",
        )?;
        let temp_dir = TempDir::new().context("create native-TUI proxy regression workspace")?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");
        log.append(format!("scenario={}", scenario_path.display()))?;
        anyhow::ensure!(
            scenario_path.exists(),
            "test scenario does not exist: {}; {}",
            scenario_path.display(),
            log.failure_hint()
        );

        let dynamic_dir = temp_dir.path().join("dynamic");
        fs::create_dir_all(&dynamic_dir).context("create dynamic proxy workspace")?;
        let mut dynamic_harness = NativeTuiHarnessBuilder::new(scenario_path.clone())
            .agent_type(AgentType::Codex)
            .working_dir(dynamic_dir)
            .build()
            .await
            .with_context(|| format!("build dynamic harness; {}", log.failure_hint()))?;
        log.append(format!(
            "dynamic_before_start requested={} effective={}",
            dynamic_harness.requested_proxy_port,
            dynamic_harness.effective_proxy_port()
        ))?;
        anyhow::ensure!(
            dynamic_harness.requested_proxy_port == 0,
            "default internal proxy must request child-owned port 0; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            dynamic_harness.effective_proxy_port() == 0,
            "dynamic effective port must remain unpublished before startup; {}",
            log.failure_hint()
        );

        dynamic_harness
            .start_proxy()
            .await
            .with_context(|| format!("start dynamic proxy; {}", log.failure_hint()))?;
        let effective_port = dynamic_harness.effective_proxy_port();
        let owned_port = dynamic_harness
            .proxy
            .lock()
            .unwrap()
            .as_ref()
            .map(ProxyHandle::port)
            .unwrap_or(0);
        let command = dynamic_harness
            .build_agent_command_string()
            .with_context(|| format!("build Codex command; {}", log.failure_hint()))?;
        log.append(format!(
            "dynamic_after_start effective={effective_port} owned={owned_port}"
        ))?;
        log.append(format!("dynamic_codex_command={command}"))?;

        let dynamic_verification = (|| -> Result<()> {
            anyhow::ensure!(
                effective_port > 0,
                "proxy child did not publish a real port; {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                effective_port == owned_port,
                "harness effective port {effective_port} differs from owned proxy port \
                 {owned_port}; {}",
                log.failure_hint()
            );
            let expected_url = format!("http://localhost:{effective_port}/v1");
            let configured_url = command_environment_value(&command, "OPENAI_BASE_URL")
                .with_context(|| format!("parse Codex command; {}", log.failure_hint()))?;
            anyhow::ensure!(
                configured_url.as_deref() == Some(expected_url.as_str()),
                "Codex command proxy URL {configured_url:?} does not equal {expected_url}; {}",
                log.failure_hint()
            );
            anyhow::ensure!(
                !command.contains("localhost:0/"),
                "Codex command retained the requested port 0; {}",
                log.failure_hint()
            );
            Ok(())
        })();

        let cleanup_result = dynamic_harness
            .cleanup()
            .await
            .with_context(|| format!("clean up dynamic harness; {}", log.failure_hint()));
        log.append(format!(
            "dynamic_after_cleanup effective={}",
            dynamic_harness.effective_proxy_port()
        ))?;
        dynamic_verification?;
        cleanup_result?;
        anyhow::ensure!(
            dynamic_harness.effective_proxy_port() == 0,
            "cleanup did not restore the dynamic requested port; {}",
            log.failure_hint()
        );

        let fixed_dir = temp_dir.path().join("fixed");
        fs::create_dir_all(&fixed_dir).context("create fixed proxy workspace")?;
        let fixed_harness = NativeTuiHarnessBuilder::new(scenario_path.clone())
            .agent_type(AgentType::Codex)
            .working_dir(fixed_dir)
            .proxy_port(12_346)
            .build()
            .await
            .with_context(|| format!("build fixed-port harness; {}", log.failure_hint()))?;
        let fixed_command = fixed_harness
            .build_agent_command_string()
            .with_context(|| format!("build fixed Codex command; {}", log.failure_hint()))?;
        let fixed_url = command_environment_value(&fixed_command, "OPENAI_BASE_URL")
            .with_context(|| format!("parse fixed Codex command; {}", log.failure_hint()))?;
        log.append(format!("fixed_codex_command={fixed_command}"))?;
        anyhow::ensure!(
            fixed_harness.requested_proxy_port == 12_346
                && fixed_harness.effective_proxy_port() == 12_346
                && fixed_url.as_deref() == Some("http://localhost:12346/v1"),
            "explicit fixed proxy port semantics changed; {}",
            log.failure_hint()
        );

        let external_dir = temp_dir.path().join("external");
        fs::create_dir_all(&external_dir).context("create external proxy workspace")?;
        let external_harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Codex)
            .working_dir(external_dir)
            .with_external_proxy(12_347)
            .build()
            .await
            .with_context(|| format!("build external-proxy harness; {}", log.failure_hint()))?;
        let external_command = external_harness
            .build_agent_command_string()
            .with_context(|| format!("build external Codex command; {}", log.failure_hint()))?;
        let external_url = command_environment_value(&external_command, "OPENAI_BASE_URL")
            .with_context(|| format!("parse external Codex command; {}", log.failure_hint()))?;
        log.append(format!("external_codex_command={external_command}"))?;
        anyhow::ensure!(
            external_harness.external_proxy
                && external_harness.requested_proxy_port == 12_347
                && external_harness.effective_proxy_port() == 12_347
                && external_url.as_deref() == Some("http://localhost:12347/v1"),
            "external proxy port semantics changed; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;

        Ok(())
    }

    /// Tests NativeTuiHarnessBuilder sets agent type and timeout.
    #[tokio::test]
    async fn test_native_tui_harness_builder() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

        // Skip if scenario doesn't exist
        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::OpenCode)
            .working_dir(temp_dir.path().to_path_buf())
            .timeout(Duration::from_secs(10))
            .idle_timeout(Duration::from_secs(2))
            .proxy_port(18099)
            .build()
            .await?;

        assert_eq!(harness.agent_type, AgentType::OpenCode);
        assert_eq!(harness.timeout, Duration::from_secs(10));
        assert_eq!(harness.idle_timeout, Duration::from_secs(2));
        assert_eq!(harness.requested_proxy_port, 18099);
        assert_eq!(harness.effective_proxy_port(), 18099);
        assert!(harness.working_dir.exists());

        Ok(())
    }

    /// Verifies MockAgent is rejected for native TUI mode.
    #[tokio::test]
    async fn test_mock_agent_not_supported() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

        // Skip if scenario doesn't exist
        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let result = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::MockAgent)
            .working_dir(temp_dir.path().to_path_buf())
            .build()
            .await;
        assert!(
            result.is_err(),
            "MockAgent should not support native TUI mode"
        );

        Ok(())
    }

    /// Tests NativeTuiHarnessBuilder correctly configures recorder mode.
    #[tokio::test]
    async fn test_native_tui_harness_builder_with_recorder() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

        // Skip if scenario doesn't exist
        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let ahr_path = temp_dir.path().join("test.ahr");
        let socket_path = temp_dir.path().join("events.sock");

        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::ClaudeCode)
            .working_dir(temp_dir.path().to_path_buf())
            .use_recorder(true)
            .ahr_output_file(&ahr_path)
            .task_manager_socket(&socket_path)
            .build()
            .await?;

        // Verify recorder configuration is set
        assert!(harness.is_using_recorder());
        assert_eq!(harness.ahr_output_file(), Some(ahr_path.as_path()));
        assert_eq!(harness.task_manager_socket, Some(socket_path));

        Ok(())
    }

    /// Tests that recorder mode is disabled by default.
    #[tokio::test]
    async fn test_native_tui_harness_recorder_disabled_by_default() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

        // Skip if scenario doesn't exist
        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::ClaudeCode)
            .working_dir(temp_dir.path().to_path_buf())
            .build()
            .await?;

        // On Unix, recorder is disabled by default. On Windows, the ConPTY
        // workaround force-enables recorder mode and the composer readiness
        // gate therefore owns a unique workspace-local AHR.
        if cfg!(windows) {
            assert!(harness.is_using_recorder());
            let ahr_path = harness
                .ahr_output_file()
                .context("Windows Claude recorder fallback omitted readiness AHR")?;
            assert!(ahr_path.is_absolute());
            assert!(ahr_path.starts_with(dunce::canonicalize(temp_dir.path())?));
            assert_eq!(ahr_path.extension(), Some(std::ffi::OsStr::new("ahr")));
        } else {
            assert!(!harness.is_using_recorder());
            assert!(harness.ahr_output_file().is_none());
        }

        Ok(())
    }

    #[tokio::test]
    async fn test_opencode_session_file_discovery_finds_project_scoped_storage_file() -> Result<()>
    {
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::OpenCode)
            .working_dir(temp_dir.path().to_path_buf())
            .build()
            .await?;

        let session_dir = temp_dir.path().join(".local/share/opencode");
        let project_dir = session_dir.join("storage/session/project-hash");
        std::fs::create_dir_all(&project_dir)?;
        let session_file = project_dir.join("ses_current.json");
        std::fs::write(&session_file, "{}")?;

        let found = harness.find_newest_session_file(&session_dir)?;
        assert_eq!(found.as_deref(), Some(session_file.as_path()));
        assert_eq!(
            harness.opencode_xdg_env(),
            vec![
                (
                    "XDG_CONFIG_HOME".to_string(),
                    temp_dir.path().join(".config").to_string_lossy().to_string()
                ),
                (
                    "XDG_DATA_HOME".to_string(),
                    temp_dir.path().join(".local/share").to_string_lossy().to_string()
                ),
                (
                    "XDG_STATE_HOME".to_string(),
                    temp_dir.path().join(".local/state").to_string_lossy().to_string()
                ),
            ]
        );

        Ok(())
    }

    #[tokio::test]
    async fn test_opencode_session_file_discovery_finds_current_sqlite_db() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::OpenCode)
            .working_dir(temp_dir.path().to_path_buf())
            .build()
            .await?;

        let session_dir = temp_dir.path().join(".local/share/opencode");
        std::fs::create_dir_all(&session_dir)?;
        let session_file = session_dir.join("opencode.db");
        std::fs::write(
            &session_file,
            b"SQLite format is parsed by OpenCodeSessionWatcher",
        )?;

        let found = harness.find_newest_session_file(&session_dir)?;
        assert_eq!(found.as_deref(), Some(session_file.as_path()));

        Ok(())
    }

    #[tokio::test]
    async fn test_grok_session_directory_uses_synthetic_grok_home() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Grok)
            .working_dir(temp_dir.path().to_path_buf())
            .build()
            .await?;

        let session_dir = harness.get_session_directory()?;
        assert!(
            session_dir.starts_with(temp_dir.path().join(".grok/sessions")),
            "Grok session discovery must use synthetic GROK_HOME, got {}",
            session_dir.display()
        );
        // The cwd path separator gets URL-encoded on both platforms — POSIX
        // `/` becomes `%2F`, Windows `\` becomes `%5C`. Accept either so
        // the same test binary works on both hosts.
        assert!(
            session_dir
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.contains("%2F") || name.contains("%5C")),
            "Grok session discovery must use encoded cwd, got {}",
            session_dir.display()
        );

        Ok(())
    }

    #[test]
    fn grok_timeout_after_plain_stdout_can_continue_to_validation() {
        assert!(grok_timed_out_after_plain_output("The answer is 4.\n", ""));
        assert!(!grok_timed_out_after_plain_output("", ""));
        assert!(!grok_timed_out_after_plain_output(
            "The answer is 4.\n",
            "error\n"
        ));
    }

    #[tokio::test]
    async fn grok_command_output_survives_empty_pty_projection() -> Result<()> {
        let log = NativeTuiTestLog::new("grok_command_output_survives_empty_pty_projection")?;
        let temp_dir = TempDir::new().context("create Grok command-output workspace")?;
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Grok)
            .working_dir(temp_dir.path().to_path_buf())
            .capture_terminal_output(true)
            .build()
            .await
            .with_context(|| format!("build Grok output harness; {}", log.failure_hint()))?;

        harness.capture_grok_output("The answer is 4.\n", "");
        let captured = harness.get_captured_output();
        let matcher_events = harness.get_output_matcher_events();
        log.append(format!(
            "captured={captured:?}\nmatcher_events={matcher_events:#?}"
        ))?;
        anyhow::ensure!(
            captured == ["The answer is 4."]
                && matcher_events.iter().any(|event| {
                    matches!(event, TestEvent::Text { content, .. } if content.contains("The answer is 4."))
                }),
            "Grok's piped command output was erased or not matched; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[tokio::test]
    async fn grok_capture_reset_discards_output_from_the_previous_run() -> Result<()> {
        let log =
            NativeTuiTestLog::new("grok_capture_reset_discards_output_from_the_previous_run")?;
        let temp_dir = TempDir::new().context("create Grok capture-reset workspace")?;
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Grok)
            .working_dir(temp_dir.path().to_path_buf())
            .capture_terminal_output(true)
            .build()
            .await
            .with_context(|| format!("build Grok capture-reset harness; {}", log.failure_hint()))?;

        harness.capture_grok_output("stale first-run output\n", "");
        harness.reset_terminal_capture();
        harness.capture_grok_output("The answer is 4.\n", "");
        let captured = harness.get_captured_output();
        let matcher_events = harness.get_output_matcher_events();
        log.append(format!(
            "captured={captured:?}\nmatcher_events={matcher_events:#?}"
        ))?;
        anyhow::ensure!(
            captured == ["The answer is 4."]
                && matcher_events.iter().any(|event| {
                    matches!(event, TestEvent::Text { content, .. } if content.contains("The answer is 4."))
                }),
            "Grok capture reset retained stale output or lost the new run; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[tokio::test]
    async fn recorder_ahr_output_projects_into_antigravity_matcher() -> Result<()> {
        let log = NativeTuiTestLog::new("recorder_ahr_output_projects_into_antigravity_matcher")?;
        let temp_dir = TempDir::new().context("create recorder projection workspace")?;
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
        let ahr_path = temp_dir.path().join("recorder-output-projection.ahr");
        let mut writer =
            ah_recorder::AhrWriter::create(&ahr_path, ah_recorder::WriterConfig::default())
                .with_context(|| format!("create projection AHR; {}", log.failure_hint()))?;
        writer.append_record(ah_recorder::Record::Resize(
            ah_recorder::format::RecResize::new(1, 80, 24),
        ))?;
        writer.append_record(ah_recorder::Record::Data(ah_recorder::RecData::new(
            2,
            0,
            b"\x1b[?1049h\x1b[2J\x1b[H\x1b[32m\xe2\x8f\xba The answer i\x1b[0m".to_vec(),
        )))?;
        writer.append_record(ah_recorder::Record::Data(ah_recorder::RecData::new(
            3,
            42,
            b"\r\x1b[2K\x1b[32m\xe2\x8f\xba The answer is 4.\x1b[0m".to_vec(),
        )))?;
        writer.append_record(ah_recorder::Record::Data(ah_recorder::RecData::new(
            4,
            87,
            b"\x1b[?1049l\r\nResume with -c".to_vec(),
        )))?;
        writer.finalize()?;

        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::AntiGravity)
            .working_dir(temp_dir.path().to_path_buf())
            .use_recorder(true)
            .capture_terminal_output(true)
            .ahr_output_file(&ahr_path)
            .build()
            .await
            .with_context(|| {
                format!("build recorder projection harness; {}", log.failure_hint())
            })?;
        let line_count = harness
            .project_finalized_recorder_output()
            .with_context(|| format!("project recorder output; {}", log.failure_hint()))?;
        let captured = harness.get_captured_output();
        let matcher_events = harness.get_output_matcher_events();
        log.append(format!(
            "line_count={line_count}\ncaptured={captured:?}\nmatcher_events={matcher_events:#?}"
        ))?;
        anyhow::ensure!(
            line_count >= 2
                && captured.iter().any(|line| line.contains("⏺ The answer is 4."))
                && captured.iter().all(|line| line.trim() != "⏺ The answer i")
                && matcher_events.iter().any(|event| {
                    matches!(event, TestEvent::Text { content, .. } if content == "The answer is 4.")
                }),
            "finalized recorder bytes did not reach the AntiGravity output matcher; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_unclosed_harness_terminates_direct_child() -> Result<()> {
        use std::os::unix::process::CommandExt;

        let log = NativeTuiTestLog::new("dropping_unclosed_harness_terminates_direct_child")?;
        let temp_dir = TempDir::new().context("create drop-fallback workspace")?;
        let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Codex)
            .working_dir(temp_dir.path().to_path_buf())
            .build()
            .await
            .with_context(|| format!("build drop-fallback harness; {}", log.failure_hint()))?;
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "exec sleep 30"]).process_group(0);
        let child = command.spawn().context("spawn drop-fallback child")?;
        let pid = child.id();
        *harness.pty_child.lock().unwrap() = Some(Box::new(WaitableChild::new(child)));
        drop(harness);

        let probe = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid as i32), None);
        log.append(format!("pid={pid}\npost_drop_probe={probe:?}"))?;
        anyhow::ensure!(
            matches!(probe, Err(nix::errno::Errno::ESRCH)),
            "NativeTuiHarness Drop left direct child {pid} alive; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    #[tokio::test]
    async fn test_grok_session_discovery_finds_nested_chat_history() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Grok)
            .working_dir(temp_dir.path().to_path_buf())
            .build()
            .await?;

        let session_dir = harness.get_session_directory()?;
        let chat_history = session_dir
            .join("019f1a91-3764-7903-870a-c12cf9b2a1a4")
            .join("chat_history.jsonl");
        std::fs::create_dir_all(chat_history.parent().expect("chat history parent"))?;
        std::fs::write(
            &chat_history,
            "{\"type\":\"user\",\"content\":\"What is 2+2?\"}\n",
        )?;

        let discovered = harness.find_newest_session_file(&session_dir)?;
        assert_eq!(
            discovered.as_deref(),
            Some(chat_history.as_path()),
            "Grok discovery must search session UUID subdirectories for chat_history.jsonl"
        );

        Ok(())
    }

    #[tokio::test]
    async fn test_grok_native_tui_command_writes_config_and_auth_env() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Grok)
            .working_dir(temp_dir.path().to_path_buf())
            .proxy_port(12348)
            .build()
            .await?;

        let command = harness.build_agent_command_string()?;
        assert!(command.contains("GROK_CLI_CHAT_PROXY_BASE_URL="));
        assert!(command.contains("localhost:12348"));
        assert!(command.contains("GROK_HOME="));
        assert!(command.contains("XAI_API_KEY=agent-harbor-local-proxy-grok-dummy-key"));
        assert!(command.contains("GROK_CODE_XAI_API_KEY=agent-harbor-local-proxy-grok-dummy-key"));
        assert!(command.contains("--cwd "));
        assert!(command.contains("--no-alt-screen"));
        assert!(command.contains("--always-approve"));

        let config_path = temp_dir.path().join(".grok/config.toml");
        let config = std::fs::read_to_string(&config_path)
            .with_context(|| format!("reading {}", config_path.display()))?;
        assert!(config.contains("project_picker_disabled = true"));
        assert!(config.contains("models_base_url = \"http://localhost:12348/v1\""));
        assert!(config.contains("base_url = \"http://localhost:12348/v1\""));
        assert!(config.contains("api_backend = \"responses\""));

        Ok(())
    }

    /// Tests build_agent_command_string for ClaudeCode agent.
    #[tokio::test]
    async fn test_build_agent_command_string_claude_code() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

        // Skip if scenario doesn't exist
        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::ClaudeCode)
            .working_dir(temp_dir.path().to_path_buf())
            .proxy_port(12345)
            .build()
            .await?;

        let cmd_string = harness.build_agent_command_string()?;

        // Should contain Anthropic environment variables
        assert!(cmd_string.contains("ANTHROPIC_BASE_URL="));
        assert!(cmd_string.contains("ANTHROPIC_API_KEY=test-session"));
        assert!(cmd_string.contains("claude"));
        assert!(cmd_string.contains("12345"));

        Ok(())
    }

    /// Tests build_agent_command_string for Codex agent.
    #[tokio::test]
    async fn test_build_agent_command_string_codex() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

        // Skip if scenario doesn't exist
        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Codex)
            .working_dir(temp_dir.path().to_path_buf())
            .proxy_port(12346)
            .build()
            .await?;

        let cmd_string = harness.build_agent_command_string()?;

        // Should contain OpenAI environment variables
        assert!(cmd_string.contains("OPENAI_BASE_URL="));
        assert!(cmd_string.contains("CODEX_API_KEY=test-session"));
        assert!(cmd_string.contains("12346"));

        Ok(())
    }

    /// Tests build_agent_command_string for Goose agent.
    #[tokio::test]
    async fn test_build_agent_command_string_goose() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

        // Skip if scenario doesn't exist
        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Goose)
            .working_dir(temp_dir.path().to_path_buf())
            .proxy_port(12347)
            .build()
            .await?;

        let cmd_string = harness.build_agent_command_string()?;

        // Should contain Goose-specific environment variables
        assert!(cmd_string.contains("GOOSE_PROVIDER=openai"));
        assert!(cmd_string.contains("GOOSE_MODEL=gpt-4o"));
        assert!(cmd_string.contains("OPENAI_HOST="));
        assert!(cmd_string.contains("OPENAI_API_KEY=test-session"));
        assert!(cmd_string.contains("12347"));

        Ok(())
    }

    /// Tests build_agent_command_string fails for MockAgent.
    #[tokio::test]
    async fn test_build_agent_command_string_mock_agent_fails() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

        // Skip if scenario doesn't exist
        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        let result = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::MockAgent)
            .working_dir(temp_dir.path().to_path_buf())
            .build()
            .await;

        // MockAgent should fail because it doesn't support native TUI mode.
        let Err(err) = result else {
            panic!("MockAgent should not build a NativeTuiHarness");
        };
        assert!(err.to_string().contains("MockAgent does not support NativeTuiHarness"));

        Ok(())
    }

    /// Build a harness for `agent_type` and return the argv its recorder command
    /// string reduces to, using the SAME parse the Windows recorder path applies
    /// (`split_recorder_command`) so the assertion sees exactly the program and
    /// arguments `ah agent record` would be handed.
    async fn pinned_command_argv(
        agent_type: AgentType,
        auto_answer: bool,
        launch: Option<ResolvedAgentLaunch>,
    ) -> Result<Vec<String>> {
        let temp_dir = TempDir::new()?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");
        let mut builder = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(agent_type)
            .working_dir(temp_dir.path().to_path_buf())
            .proxy_port(12399)
            .native_tui_auto_answer(auto_answer);
        if let Some(launch) = launch {
            builder = builder.agent_launch_override(launch);
        }
        let harness = builder.build().await?;
        // The OpenCode branch reads a config path that `build_agent_command`
        // normally generates; this test only exercises the string builder.
        if matches!(agent_type, AgentType::OpenCode) {
            *harness.opencode_config_path.lock().unwrap() =
                Some(temp_dir.path().join("opencode.json"));
        }
        let command = harness.build_agent_command_string()?;
        let (_, argv) = crate::recorder_handle::split_recorder_command(&command)?;
        Ok(argv)
    }

    /// A pinned NODE-WRAPPED launch (the shape every npm-installed agent
    /// resolves to) must reach the recorder as `node <js entry>` — program AND
    /// argument prefix — for every agent the harness claims to pin.
    ///
    /// This is the regression guard for the whole pinning mechanism: an agent
    /// listed in `threads_pinned_launch` whose branch still bakes in a bare name
    /// would run the ambient PATH build while the matrix reported a pinned
    /// version. Here that shows up as `argv[0]` being the agent name instead of
    /// `node`.
    #[tokio::test]
    async fn pinned_node_wrapped_launch_reaches_the_recorder_as_node_plus_entry() -> Result<()> {
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");
        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        // A path with native separators and a space: proves the launch survives
        // the POSIX re-split intact (an unescaped Windows path would lose its
        // separators, an unquoted space would split into two argv entries).
        //
        // This must be a REAL file. The pinned-launch branches deliberately
        // canonicalize the program and require a regular file before creating
        // any launch state, so that a bad pin leaves the workspace untouched —
        // a synthetic path fails that validation and the case never reaches the
        // argv construction it exists to check. `install dir` supplies the
        // space; the temp root supplies the separators (backslashes on Windows,
        // where a literal `\` cannot appear in a name at all).
        let entry_root = TempDir::new().context("create pinned node-wrap fixture root")?;
        let js_entry = entry_root
            .path()
            .join("install dir")
            .join("node_modules")
            .join("pkg")
            .join("cli.js");
        fs::create_dir_all(js_entry.parent().expect("cli.js has a parent"))
            .context("create pinned node-wrap fixture tree")?;
        fs::write(&js_entry, "#!/usr/bin/env node\n")
            .context("write pinned node-wrap fixture entry")?;
        // Compare against the canonical spelling the launch reports: a Windows
        // temp root can carry an 8.3 short component that canonicalization
        // expands.
        let js_entry = dunce::canonicalize(&js_entry).with_context(|| {
            format!(
                "canonicalize pinned node-wrap fixture {}",
                js_entry.display()
            )
        })?;
        assert!(
            js_entry.to_string_lossy().contains("install dir"),
            "fixture must retain the space-bearing component; js_entry={}",
            js_entry.display()
        );
        let launch = ResolvedAgentLaunch::node_wrapped(js_entry.clone());

        for (agent_type, auto_answer) in [
            (AgentType::Gemini, true),
            (AgentType::Qwen, true),
            (AgentType::Copilot, true),
            (AgentType::Goose, true),  // `goose run --interactive` branch
            (AgentType::Goose, false), // plain branch
            (AgentType::OpenCode, true),
        ] {
            assert!(
                NativeTuiHarness::threads_pinned_launch(agent_type),
                "{agent_type:?} must be declared pinnable for this case to be meaningful"
            );
            let argv = pinned_command_argv(agent_type, auto_answer, Some(launch.clone())).await?;
            assert_eq!(
                argv.first().map(String::as_str),
                Some("node"),
                "{agent_type:?} (auto_answer={auto_answer}) must launch the PINNED node-wrap, not \
                 a bare agent name resolved from PATH; argv={argv:?}"
            );
            assert_eq!(
                argv.get(1).map(String::as_str),
                Some(js_entry.to_string_lossy().as_ref()),
                "{agent_type:?} (auto_answer={auto_answer}) dropped or mangled the node-wrap's \
                 argument prefix; argv={argv:?}"
            );
        }

        Ok(())
    }

    /// Without a pin, every branch must keep naming the agent exactly as it
    /// always has — the unpinned command string (i.e. every other test in the
    /// suite, on every platform) is untouched by the pinning mechanism.
    #[tokio::test]
    async fn unpinned_launch_still_names_the_agent_by_its_bare_name() -> Result<()> {
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");
        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        // Qwen is deliberately NOT bare-named, on any platform: `pinned_qwen_launch`
        // resolves it from PATH exactly once and retains the canonicalized
        // absolute path so every launch surface runs the identical build. The
        // invariant this case protects is that an ABSENT pin changes nothing —
        // not that the argv is a bare word — so Qwen's expectation is that same
        // ambient PATH resolution, which is what "unpinned" means for it.
        let unpinned_qwen =
            dunce::canonicalize(which::which("qwen").context("resolve ambient Qwen from PATH")?)
                .context("canonicalize ambient Qwen")?
                .to_string_lossy()
                .into_owned();

        for (agent_type, auto_answer, expected) in [
            (AgentType::Gemini, true, "gemini".to_string()),
            (AgentType::Qwen, true, unpinned_qwen.clone()),
            (AgentType::Copilot, true, "copilot".to_string()),
            (
                AgentType::Goose,
                true,
                AgentType::Goose.binary_name().to_string(),
            ),
            (
                AgentType::Goose,
                false,
                AgentType::Goose.binary_name().to_string(),
            ),
            (
                AgentType::OpenCode,
                true,
                AgentType::OpenCode.binary_name().to_string(),
            ),
        ] {
            let argv = pinned_command_argv(agent_type, auto_answer, None).await?;
            assert_eq!(
                argv.first().map(String::as_str),
                Some(expected.as_str()),
                "unpinned {agent_type:?} (auto_answer={auto_answer}) must name the ambient build \
                 exactly as it does without the pinning mechanism; argv={argv:?}"
            );
        }

        Ok(())
    }

    /// An agent whose branch does not thread the pinned launch must REFUSE the
    /// pin rather than silently ignore it and run the ambient build.
    #[tokio::test]
    async fn pinning_an_unthreaded_agent_fails_loudly() -> Result<()> {
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");
        if !scenario_path.exists() {
            info!("SKIP: Scenario file not found");
            return Ok(());
        }

        assert!(
            !NativeTuiHarness::threads_pinned_launch(AgentType::ClaudeCode),
            "this case needs an agent that does NOT thread the pin"
        );
        let launch = ResolvedAgentLaunch::native(PathBuf::from(r"D:\installs\2.0.0\claude.exe"));
        let result = pinned_command_argv(AgentType::ClaudeCode, true, Some(launch)).await;

        let Err(error) = result else {
            panic!("pinning an unthreaded agent must not silently succeed");
        };
        let message = error.to_string();
        assert!(
            message.contains("cannot pin") && message.contains("would be dropped"),
            "the refusal must explain that the pin would be dropped; got: {message}"
        );

        Ok(())
    }
}
