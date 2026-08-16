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
use crate::test_harness::{TestEvent, TestHarness, TestState};
use agent_client_protocol::StopReason;
use ah_agents::grok::MINIMAL_CONFIG_TOML as GROK_MINIMAL_CONFIG_TOML;
use ah_agents::output_matchers::{AgentOutputMatcher, get_matcher_for_agent};
use ah_agents::session_watchers::{
    SessionEntryType, SessionFileEvent, SessionFileWatcher, create_watcher_for_path,
};
use ah_core::agent_paths::{
    GOOSE_PATH_ROOT_ENV_VAR, GOOSE_SESSIONS_DB_FILE, goose_isolated_home_env,
    goose_isolated_path_root, goose_sessions_dir_under_path_root,
};
use ah_scenario_format::Scenario;
use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize};
use std::fs;
use std::io::{Read, Write};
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
/// here rather than depending on the agent type's internal API. The same
/// `.claude.json` shape is also used by the project's
/// `scripts/manual-test-agent-start.py`.
///
/// `home_dir` may be either a conventional HOME (where Claude reads
/// `<home>/.claude.json`) or the directory named by `CLAUDE_CONFIG_DIR` (where
/// newer Claude Code releases read `<config-dir>/.claude.json`).
pub fn write_claude_onboarding_skip(
    home_dir: &Path,
    repo_dir: &Path,
    api_key: &str,
) -> std::io::Result<()> {
    let claude_dir = home_dir.join(".claude");
    fs::create_dir_all(&claude_dir)?;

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

    let canonical_repo_dir = repo_dir.canonicalize().unwrap_or_else(|_| repo_dir.to_path_buf());
    let project_key = canonical_repo_dir.to_string_lossy().to_string();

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
        "hasCompletedOnboarding": true,
        "lastOnboardingVersion": "2.1.138",
        "hasOpusPlanDefault": false,
        "lastReleaseNotesSeen": "2.1.138",
        "hasIdeOnboardingBeenShown": { "cursor": true },
        "isQualifiedForDataSharing": false,
        "fallbackAvailableWarningThreshold": 0.5,
        "bypassPermissionsModeAccepted": true
    });

    let config_path = home_dir.join(".claude.json");
    fs::write(&config_path, serde_json::to_string_pretty(&config)?)?;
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
    fs::create_dir_all(&gemini_dir)?;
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
    fs::write(
        gemini_dir.join("settings.json"),
        serde_json::to_string_pretty(&settings)?,
    )?;
    Ok(())
}

/// Seed `<home>/.qwen/settings.json` so real qwen-code skips its first-run
/// onboarding (theme picker + auth-method selection) and starts straight at the
/// composer. qwen-code is a fork of Gemini CLI, so it reads the same nested
/// `settings.json` shape — just under `~/.qwen/` instead of `~/.gemini/` (relative
/// to `HOME`, which the per-test HOME isolates). Mirrors `write_gemini_onboarding_skip`
/// but adapts auth: qwen authenticates via the OpenAI-compatible surface
/// (`OPENAI_BASE_URL`/`OPENAI_API_KEY`), so `security.auth.selectedType` is pinned
/// to `openai` to skip the interactive "How would you like to authenticate?" picker.
fn write_qwen_onboarding_skip(home_dir: &Path) -> std::io::Result<()> {
    let qwen_dir = home_dir.join(".qwen");
    fs::create_dir_all(&qwen_dir)?;
    // qwen-code inherits Gemini 0.40.x's NESTED settings.json sections; the auth
    // method is `security.auth.selectedType` — NOT a flat `selectedAuthType`.
    // Pinning it to `openai` (qwen's OpenAI-compatible auth) skips the interactive
    // "How would you like to authenticate?" picker (which otherwise blocks before
    // the composer and even false-matches as a question).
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
                "selectedType": "openai",
            },
        },
    });
    fs::write(
        qwen_dir.join("settings.json"),
        serde_json::to_string_pretty(&settings)?,
    )?;
    Ok(())
}

/// Qwen 0.14.5's `NoColorTheme` exposes an empty gradient. Its startup header
/// passes that empty array to `ink-gradient`, which rejects fewer than two color
/// stops before Qwen can paint its composer or send an LLM request. Native-TUI
/// tests run under `NO_COLOR=1`, so remove the inherited variable for Qwen's PTY
/// child while leaving the test runner and every other child unchanged.
fn enable_qwen_tui_colors(command: &mut CommandBuilder) {
    command.env_remove("NO_COLOR");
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
    let canonical = working_dir.canonicalize().unwrap_or_else(|_| working_dir.to_path_buf());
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

    /// PTY reader for capturing output (wrapped in Mutex for Sync bound)
    pty_reader: Mutex<Option<Box<dyn Read + Send>>>,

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

    /// Output matcher for parsing terminal output (optional)
    output_matcher: Option<Box<dyn AgentOutputMatcher>>,

    /// Timestamp when the agent was spawned (used to find new session files)
    agent_spawned_at: Mutex<Option<std::time::SystemTime>>,

    /// Path to the generated OpenCode config file (for `opencode run` mode)
    opencode_config_path: Mutex<Option<PathBuf>>,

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

    /// Session ID from seeded historical events (for session continuation testing)
    ///
    /// When a scenario contains a `sessionStart` boundary marker, events before
    /// the boundary are pre-written to the agent's session file. This ID is then
    /// used with `--continue`/`--resume` flags to load the historical context.
    seeded_session_id: Option<String>,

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
        seeded_session_id: Option<String>,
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
            pty_reader: Mutex::new(None),
            session_watcher: Mutex::new(None),
            event_rx: tokio::sync::Mutex::new(None),
            all_events: Mutex::new(Vec::new()),
            last_stop_reason: Mutex::new(None),
            initialized: Arc::new(AtomicBool::new(false)),
            capture_terminal_output,
            captured_output: Mutex::new(Vec::new()),
            output_matcher,
            agent_spawned_at: Mutex::new(None),
            opencode_config_path: Mutex::new(None),
            initial_prompt: Mutex::new(None),
            seeded_session_id,
            use_recorder,
            ahr_output_file,
            task_manager_socket,
            recorder: Mutex::new(None),
            external_proxy,
            native_tui_auto_answer: false,
            native_tui_question_flow: false,
            rec_cols: DEFAULT_COLS,
            rec_rows: DEFAULT_ROWS,
            agent_launch_override: None,
        }
    }

    /// Pin the agent to a specific installed version's launch. See
    /// [`Self::agent_launch_override`]. Set by the builder; only takes effect
    /// with `use_recorder` (the native-TUI question/consent path).
    pub fn set_agent_launch_override(&mut self, launch: Option<ResolvedAgentLaunch>) {
        self.agent_launch_override = launch;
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
        self.captured_output.lock().unwrap().clone()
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

        // Spawn the agent in native TUI mode
        self.spawn_agent_pty().await?;

        // Note: Session watcher is started lazily in send_prompt()

        self.initialized.store(true, Ordering::Relaxed);

        info!("NativeTuiHarness initialized successfully");
        Ok(())
    }

    /// Start the LLM API Proxy in test-server mode.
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

        // A question test that records terminal bytes but never reaches the
        // proxy failed during agent startup/input, before parser detection was
        // possible. Keep a unique per-workspace request trace so timeout errors
        // and persisted artifacts can state which side of that boundary failed.
        if self.native_tui_question_flow {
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
        // model is version-EXACT for some agents (e.g. Claude `AskUserQuestion` is
        // absent from `-acp` builds, so the registry only marks specific CLI
        // versions Supported). Without the version the proxy resolves it to
        // "unknown", `classify(...)` returns Invalid, and the scripted question tool
        // call is NEVER emitted — the agent silently skips straight to the follow-up,
        // so a native-TUI question round-trip can appear to "continue" without any
        // real question ever being asked. Detect it from the native binary.
        //
        // The probe MUST use the same launch the agent will actually run under:
        // with a pinned build (M8 latest-version matrix) probing the bare name
        // would report the AMBIENT version, so the proxy would be told about a
        // build that never runs.
        let version_probe = match &self.agent_launch_override {
            Some(launch) => Some(launch.clone()),
            None => self
                .agent_type
                .native_tui_binary()
                .map(|name| ResolvedAgentLaunch::native(PathBuf::from(name))),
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
        if std::env::var("AH_DEBUG_AHR").is_ok() {
            std_cmd.arg("--log-responses").arg("--log-body");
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

        // Spawn the proxy
        let proxy =
            ProxyHandle::spawn(std_cmd, requested_proxy_port, self.scenario_path.clone()).await?;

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

        // Build the command based on agent type
        let mut cmd = self.build_agent_command()?;

        // Set the current directory
        cmd.cwd(&self.working_dir);

        // Spawn the child process
        let child = pair.slave.spawn_command(cmd).context("Failed to spawn agent in PTY")?;

        info!(
            "Agent spawned in PTY (cols={}, rows={})",
            DEFAULT_COLS, DEFAULT_ROWS
        );

        // Take the writer for sending input
        let writer = pair.master.take_writer().context("Failed to get PTY writer")?;

        // Optionally take the reader for capturing output
        if self.capture_terminal_output {
            let reader = pair.master.try_clone_reader().context("Failed to get PTY reader")?;
            *self.pty_reader.lock().unwrap() = Some(reader);
        }

        *self.pty_master.lock().unwrap() = Some(pair.master);
        *self.pty_child.lock().unwrap() = Some(child);
        *self.pty_writer.lock().unwrap() = Some(writer);

        // Give the agent time to start up and render its UI.
        // TUI applications need time to initialize their terminal state before
        // they can accept input.
        tokio::time::sleep(Duration::from_millis(2000)).await;

        // If capturing output, start reading from the PTY
        if self.capture_terminal_output {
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
        // RA-Goose: silence the recorder's LD_PRELOAD command-trace shim logging so
        // it does not flood goose's PTY paint with `Socket path configured` /
        // `Shim Ready` / `self-reported` INFO lines. (`--no-monitoring` is NOT used
        // for goose: verified first-hand that suppressing the shim injection entirely
        // also suppresses goose's PTY capture — the recorder then writes a 64-byte
        // header-only .ahr with no goose output. Keeping monitoring on but silencing
        // the shim logging preserves capture while cleaning the paint.)
        if matches!(self.agent_type, AgentType::Goose)
            && self.use_recorder
            && self.native_tui_auto_answer
        {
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

        // Give the agent time to start up and render its UI before any input is
        // injected. Codex 0.128's native TUI loads skills/config and paints its
        // composer over several seconds; injecting the prompt before it is ready
        // drops the keystrokes and no turn (and no session file) is ever started.
        // Claude Code likewise loads its full TUI (marketplace/plugins banner,
        // model line) after clearing the onboarding-skip gates before its composer
        // accepts input — under the recorder it needs the same generous settle, or
        // the prompt is dropped and no session `.jsonl` is ever created ("Failed to
        // find session file").
        let startup_wait = match self.agent_type {
            // Gemini's Ink TUI does auth + MCP init + sandbox setup before its
            // composer accepts input; it needs a longer settle than Codex/Claude or
            // the injected prompt is dropped and the composer stays empty. Qwen
            // (Gemini-CLI fork) has the same Ink startup cost, so it gets the same
            // generous settle.
            AgentType::Gemini => Duration::from_millis(12000),
            // Qwen no longer relies on a guessed startup delay. Both recorder
            // prompt paths gate on its actual mounted composer before injecting.
            AgentType::Qwen => Duration::from_millis(2000),
            // Copilot's Ink TUI runs offline detection, workspace init (session
            // store), IDE-lock scan, and skill/LSP setup before its composer
            // accepts input; under the recorder it needs a generous settle or the
            // injected prompt is dropped and no turn is ever started.
            AgentType::Copilot => Duration::from_millis(12000),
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
            AgentType::Codex | AgentType::ClaudeCode => Duration::from_millis(5000),
            _ => Duration::from_millis(2000),
        };
        tokio::time::sleep(startup_wait).await;

        Ok(())
    }

    /// Drain available output from the PTY and store it.
    ///
    /// This method reads any available output from the PTY reader without
    /// blocking and stores it for later processing by the output matcher.
    fn drain_pty_output(&self) {
        let mut reader_guard = self.pty_reader.lock().unwrap();
        if let Some(ref mut reader) = *reader_guard {
            let mut buffer = [0u8; 4096];
            loop {
                // Try to read without blocking
                match reader.read(&mut buffer) {
                    Ok(0) => break, // EOF
                    Ok(n) => {
                        let text = String::from_utf8_lossy(&buffer[..n]);
                        let mut output = self.captured_output.lock().unwrap();
                        for line in text.lines() {
                            trace!("Captured PTY line: {}", line);
                            output.push(line.to_string());
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => {
                        trace!("Error reading PTY: {}", e);
                        break;
                    }
                }
            }
        }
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
                // Codex native mode
                let base_url = format!("http://localhost:{proxy_port}/v1");
                let codex_home = self.working_dir.join(".codex");
                fs::create_dir_all(&codex_home).context("Failed to create CODEX_HOME directory")?;
                cmd.env("OPENAI_BASE_URL", &base_url);
                cmd.env("OPENAI_API_BASE", &base_url);
                cmd.env("CODEX_API_BASE", &base_url);
                cmd.env("OPENAI_API_KEY", "test-session");
                cmd.env("CODEX_API_KEY", "test-session");
                cmd.env("CODEX_HOME", &codex_home);
                cmd.env("HOME", &self.working_dir);
            }
            AgentType::ClaudeCode => {
                // Claude Code native mode - use native `claude` binary
                // Note: claude-agent-acp is the ACP wrapper, native is just `claude`
                let base_url = format!("http://localhost:{proxy_port}");
                // Pre-populate `.claude.json` in the per-test HOME so claude
                // skips the interactive onboarding / trust-dialog /
                // API-key-approval screens. Without this, claude under PTY
                // sits on the welcome screen indefinitely and the harness
                // hangs before any HTTP request flows. Mirrors
                // `ah-agents::claude::setup_onboarding_skip`.
                if let Err(e) = write_claude_onboarding_skip(
                    &self.working_dir,
                    &self.working_dir,
                    "test-session",
                ) {
                    warn!(
                        "Failed to pre-write claude onboarding-skip config; \
                         claude may hang on the welcome screen: {}",
                        e
                    );
                }
                cmd = CommandBuilder::new("claude");
                cmd.env("ANTHROPIC_BASE_URL", &base_url);
                cmd.env("ANTHROPIC_API_KEY", "test-session");
                // claude-code's startup makes a slow blocking call to its
                // statsig/telemetry endpoint (api.anthropic.com is not
                // reachable through the test proxy). Without this kill
                // switch, claude sits ~120s on that request before
                // responding to the first prompt — and the test watchdog
                // kills the run long before any HTTP request reaches the
                // proxy. See agent_launcher::spawn_claude_code_agent for
                // the original commentary; the same workaround applies
                // verbatim here.
                cmd.env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
                // Give each Claude invocation its own HOME so per-session
                // state files under ~/.claude/ don't contend across runs.
                // Claude reads `~/.claude` from `HOME` on Unix and from
                // `USERPROFILE` on Windows; set both for isolation.
                cmd.env("HOME", &self.working_dir);
                cmd.env("USERPROFILE", &self.working_dir);
                // Defensive override for the Nix dev-shell's wrapper bug
                // (see agent_launcher.rs for the long-form explanation).
                if std::env::var_os("CLAUDE_CODE_EXECUTABLE").is_none() {
                    if let Some(path) = crate::agent_launcher::find_compatible_claude_binary() {
                        cmd.env("CLAUDE_CODE_EXECUTABLE", path);
                    }
                }

                // If we have a seeded session, use --continue to load it
                // This enables session continuation testing where historical events
                // are pre-written to the session file
                if let Some(ref session_id) = self.seeded_session_id {
                    info!("Using seeded session for Claude Code: {}", session_id);
                    cmd.arg("--continue");
                    cmd.arg(session_id);
                }
            }
            AgentType::Goose => {
                // Goose native mode. HOME alone is insufficient: etcetera
                // honors ambient XDG/APPDATA values, and Goose 1.28 gives
                // GOOSE_PATH_ROOT even higher precedence. Mirror the production
                // Goose launcher so the live harness can never touch developer
                // session state.
                let host = format!("http://localhost:{proxy_port}");
                cmd.env("GOOSE_PROVIDER", "openai");
                cmd.env("GOOSE_MODEL", "gpt-4o");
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
                // Gemini native TUI: point at the mock proxy, isolate config under
                // the per-test HOME, and skip onboarding + workspace trust.
                let base_url = format!("http://localhost:{proxy_port}");
                if let Err(e) = write_gemini_onboarding_skip(&self.working_dir) {
                    warn!("Failed to pre-write gemini onboarding-skip settings: {}", e);
                }
                cmd = CommandBuilder::new("gemini");
                cmd.env("HOME", &self.working_dir);
                cmd.env("USERPROFILE", &self.working_dir);
                cmd.env("GEMINI_API_KEY", "test-session");
                cmd.env("GOOGLE_GEMINI_BASE_URL", &base_url);
                cmd.env("GEMINI_CLI_TRUST_WORKSPACE", "true");
            }
            AgentType::Qwen => {
                // Qwen native TUI (Gemini-CLI fork): point at the mock proxy, isolate
                // config under the per-test HOME, and skip onboarding + workspace
                // trust. Unlike Gemini's native `generateContent`, qwen-code speaks
                // an OpenAI-compatible API and reads OPENAI_BASE_URL/OPENAI_API_KEY.
                // The base URL MUST include the `/v1` suffix (OpenAI clients append
                // `/chat/completions`): the mock proxy serves `/v1/chat/completions`
                // (and aliases qwen/DashScope's `/compatible-mode/v1/...`), so a bare
                // host yields 404s (mirrors Codex's `.../v1`).
                let base_url = format!("http://localhost:{proxy_port}/v1");
                if let Err(e) = write_qwen_onboarding_skip(&self.working_dir) {
                    warn!("Failed to pre-write qwen onboarding-skip settings: {}", e);
                }
                cmd = CommandBuilder::new("qwen");
                enable_qwen_tui_colors(&mut cmd);
                cmd.env("HOME", &self.working_dir);
                cmd.env("USERPROFILE", &self.working_dir);
                cmd.env("OPENAI_API_KEY", "test-session");
                cmd.env("OPENAI_BASE_URL", &base_url);
                cmd.env("GEMINI_CLI_TRUST_WORKSPACE", "true");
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
                cmd.env("HOME", &self.working_dir);
                cmd.env("USERPROFILE", &self.working_dir);
                cmd.env("COPILOT_PROVIDER_BASE_URL", &base_url);
                cmd.env("COPILOT_PROVIDER_API_KEY", "test");
                cmd.env("COPILOT_MODEL", "gpt-4o");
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
            AgentType::MockAgent => {
                // MockAgent doesn't have a native TUI mode
                anyhow::bail!("MockAgent does not support native TUI mode");
            }
        }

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
    /// - **Codex**: Uses `codex-acp` with OpenAI API environment variables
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
            AgentType::ClaudeCode => {
                // Claude Code needs Anthropic API environment, plus the
                // anti-hang env vars described in the matching branch of
                // `build_agent_command` above (telemetry kill-switch,
                // per-test HOME, and the Nix-wrapper executable override).
                //
                // CRITICAL: the recorder path (this string builder) does NOT go
                // through `build_agent_command`, so it must write the
                // onboarding-skip `.claude.json` itself. Without it, real claude
                // launches into a FRESH config and blocks on the theme picker →
                // API-key approval → login menu, never reaching the actual
                // AskUserQuestion (and the recognizer can even false-match the
                // numbered theme menu as a "question").
                //
                // Claude Code IGNORES `HOME` for its config/session storage — it
                // uses `CLAUDE_CONFIG_DIR` (falling back to the developer's REAL
                // ~/.claude). So HOME-based isolation silently leaks into (and
                // reads onboarding state from) the real ~/.claude. We isolate via
                // `CLAUDE_CONFIG_DIR=<working_dir>/.claude`: the onboarding-skip
                // config is written INSIDE it (`.claude.json`), the trust/project
                // key is the CWD (`working_dir`), and sessions land in
                // `<working_dir>/.claude/projects/<encoded-cwd>` where
                // `get_session_directory` looks. HOME is still set for good measure.
                let config_dir = self.working_dir.join(".claude");
                if let Err(e) =
                    write_claude_onboarding_skip(&config_dir, &self.working_dir, "test-session")
                {
                    warn!(
                        "Failed to pre-write claude onboarding-skip config; \
                         claude may hang on the welcome/login screen: {}",
                        e
                    );
                }
                let base_url = format!("http://localhost:{proxy_port}");
                let home_str = self.working_dir.to_string_lossy().to_string();
                let config_dir_str = config_dir.to_string_lossy().to_string();
                let executable_env =
                    if let Some(path) = crate::agent_launcher::find_compatible_claude_binary() {
                        format!(
                            " CLAUDE_CODE_EXECUTABLE={}",
                            shell_escape::escape(path.to_string_lossy().into_owned().into())
                        )
                    } else {
                        String::new()
                    };
                // `--dangerously-skip-permissions`: after real Claude answers the
                // AskUserQuestion it proceeds to the scripted post-answer `runCmd`
                // (a Bash tool call), which Claude otherwise GATES behind a
                // tool-permission prompt ("Do you want to proceed? 1. Yes / 2. …").
                // That gate is NOT the agent question under test — it blocks the
                // continuation-proof command from ever running (notes.md stays
                // unwritten → continued=false). Skipping tool permissions lets the
                // genuine AskUserQuestion round-trip complete end-to-end; the
                // question itself is unaffected (it is a genuine question, not a
                // permission gate).
                let mut cmd = format!(
                    "ANTHROPIC_BASE_URL={} ANTHROPIC_API_KEY=test-session \
                     CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 CLAUDE_CONFIG_DIR={} \
                     HOME={} USERPROFILE={}{} claude --dangerously-skip-permissions",
                    shell_escape::escape(base_url.into()),
                    shell_escape::escape(config_dir_str.into()),
                    shell_escape::escape(home_str.clone().into()),
                    shell_escape::escape(home_str.into()),
                    executable_env,
                );

                // Add session continuation flag if we have a seeded session
                if let Some(ref session_id) = self.seeded_session_id {
                    cmd.push_str(&format!(
                        " --continue {}",
                        shell_escape::escape(session_id.into())
                    ));
                }

                Ok(cmd)
            }
            AgentType::Codex => {
                let base_url = format!("http://localhost:{proxy_port}/v1");
                if self.native_tui_question_flow {
                    // Native-TUI question path (Agent-Question-Automation M12): launch
                    // the REAL native `codex` interactive TUI (NOT `codex-acp`, which
                    // is a stdio ACP JSON-RPC server with no terminal UI and therefore
                    // can never render a question). Point it at the mock proxy via a
                    // custom OpenAI-compatible model provider (the same shape
                    // ah-agents::codex uses), and disable approvals/sandbox so it runs
                    // unattended under the recorder. Plan-mode entry is driven
                    // separately by the CM0 enterPlanMode event
                    // (resolved_native_mode_entries / inject_mode_entry).
                    let codex_home = self.working_dir.join(".codex");
                    let _ = fs::create_dir_all(&codex_home);
                    // Pre-trust the working directory so codex 0.128 skips its
                    // interactive "Do you trust the contents of this directory?"
                    // startup dialog — otherwise codex sits on that prompt under
                    // the recorder PTY, never sends a request to the mock proxy,
                    // and no session/rollout file is ever written.
                    self.write_codex_trust_config(&codex_home)?;
                    let home = self.working_dir.to_string_lossy().to_string();
                    let provider = format!(
                        "model_providers.aharbor={{ name = \"aharbor\", base_url = \"{base_url}\", \
                         env_key = \"OPENAI_API_KEY\", wire_api = \"responses\" }}"
                    );
                    // Apply any resolved LaunchFlag mode-entry (Agent-Capability-Model
                    // CM0) on the codex command line — for Codex this is
                    // `-c features.default_mode_request_user_input=true`, which makes
                    // `request_user_input` available in the default collaboration mode
                    // (codex-cli 0.128.0). Applied at LAUNCH, not injected into the PTY.
                    let launch_flags = self.resolved_launch_flag_args();
                    let launch_flag_suffix = if launch_flags.is_empty() {
                        String::new()
                    } else {
                        format!(
                            " {}",
                            launch_flags
                                .into_iter()
                                .map(|arg| shell_escape::escape(arg.into()).into_owned())
                                .collect::<Vec<_>>()
                                .join(" ")
                        )
                    };
                    Ok(format!(
                        "OPENAI_API_KEY=test-session CODEX_API_KEY=test-session \
                         OPENAI_BASE_URL={base} CODEX_HOME={home_esc}/.codex HOME={home_esc} codex \
                         -c {provider} \
                         -c model_provider=\"aharbor\" \
                         -c model=\"gpt-5.2-codex\" \
                         -c approval_policy=\"never\" \
                         -c sandbox_mode=\"danger-full-access\"{launch_flag_suffix}",
                        base = shell_escape::escape(base_url.clone().into()),
                        home_esc = shell_escape::escape(home.clone().into()),
                        provider = shell_escape::escape(provider.into()),
                    ))
                } else {
                    // Non-question native path keeps the historical codex-acp wrapper.
                    Ok(format!(
                        "OPENAI_BASE_URL={} CODEX_API_KEY=test-session {}",
                        shell_escape::escape(base_url.into()),
                        self.agent_type.binary_name()
                    ))
                }
            }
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
                         GOOSE_PROVIDER=openai GOOSE_MODEL=gpt-4o OPENAI_HOST={host} \
                         OPENAI_API_KEY=test-session {bin} run --interactive --text {prompt}",
                        host = shell_escape::escape(host.into()),
                        bin = self.agent_launch_words(self.agent_type.binary_name()),
                        prompt = shell_escape::escape(prompt.into()),
                    ))
                } else {
                    Ok(format!(
                        "{isolated_environment} GOOSE_TELEMETRY_OFF=1 GOOSE_PROVIDER=openai \
                         GOOSE_MODEL=gpt-4o OPENAI_HOST={} OPENAI_API_KEY=test-session \
                         {}",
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
            AgentType::Gemini => {
                // Gemini native TUI: mock-proxy base URL, isolated config under the
                // per-test HOME, onboarding + workspace-trust skipped.
                //
                // Approval mode `--yolo` (source-backed against gemini-cli v0.40.1):
                // yolo does NOT blanket-auto-answer `ask_user`. Its policy
                // (`packages/core/src/policy/policies/yolo.toml`) has an EXPLICIT
                // high-priority rule keeping `ask_user` interactive even in YOLO
                // ("Ask-user tool always requires user interaction", decision
                // =ask_user=, interactive=true), so the genuine `ask_user` picker
                // still RENDERS for the recorder pipe to answer — while every OTHER
                // tool falls to the `*` → allow rule, so the post-answer
                // `run_shell_command` (the echo → notes.md) is AUTO-APPROVED with no
                // second consent surface. Under `--approval-mode auto_edit` `ask_user`
                // also renders, but the echo raises a `run_shell_command` approval the
                // pipe must additionally answer; `--yolo` removes that second surface
                // so the round-trip's continuation (notes.md write) is deterministic.
                // (The earlier "yolo auto-answers ask_user" observation predated the
                // `kind`→`type` args fix, when `ask_user` could not render in ANY mode.)
                let base_url = format!("http://localhost:{proxy_port}");
                if let Err(e) = write_gemini_onboarding_skip(&self.working_dir) {
                    warn!("Failed to pre-write gemini onboarding-skip settings: {}", e);
                }
                let home_str = self.working_dir.to_string_lossy().to_string();
                Ok(format!(
                    "HOME={} USERPROFILE={} GEMINI_API_KEY=test-session \
                     GOOGLE_GEMINI_BASE_URL={} GEMINI_CLI_TRUST_WORKSPACE=true \
                     {} --yolo",
                    shell_escape::escape(home_str.clone().into()),
                    shell_escape::escape(home_str.into()),
                    shell_escape::escape(base_url.into()),
                    self.agent_launch_words("gemini"),
                ))
            }
            AgentType::Qwen => {
                // Qwen native TUI (Gemini-CLI fork): mock-proxy base URL over the
                // OpenAI-compatible surface (OPENAI_BASE_URL/OPENAI_API_KEY, NOT
                // Gemini's GOOGLE_GEMINI_BASE_URL), isolated config under the
                // per-test HOME, onboarding + workspace-trust skipped.
                //
                // Approval mode `--yolo` (inherited from gemini-cli): yolo does NOT
                // blanket-auto-answer `ask_user`. The Gemini-lineage policy keeps
                // `ask_user` interactive even in YOLO ("Ask-user tool always requires
                // user interaction"), so the genuine `ask_user` picker still RENDERS
                // for the recorder pipe to answer — while every OTHER tool falls to
                // the `*` → allow rule, so the post-answer `run_shell_command` (the
                // echo → notes.md) is AUTO-APPROVED with no second consent surface.
                // `--yolo` thus removes the second shell-approval surface so the
                // round-trip's continuation (notes.md write) is deterministic.
                // Base URL MUST include `/v1` (OpenAI clients append
                // `/chat/completions`); the proxy serves `/v1/chat/completions`,
                // so a bare host 404s. Mirrors Codex's `.../v1`.
                let base_url = format!("http://localhost:{proxy_port}/v1");
                if let Err(e) = write_qwen_onboarding_skip(&self.working_dir) {
                    warn!("Failed to pre-write qwen onboarding-skip settings: {}", e);
                }
                let home_str = self.working_dir.to_string_lossy().to_string();
                Ok(format!(
                    "NO_COLOR= HOME={} USERPROFILE={} OPENAI_API_KEY=test-session \
                     OPENAI_BASE_URL={} GEMINI_CLI_TRUST_WORKSPACE=true \
                     {} --yolo",
                    shell_escape::escape(home_str.clone().into()),
                    shell_escape::escape(home_str.into()),
                    shell_escape::escape(base_url.into()),
                    self.agent_launch_words("qwen"),
                ))
            }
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
                let home_str = self.working_dir.to_string_lossy().to_string();
                Ok(format!(
                    "HOME={} USERPROFILE={} COPILOT_PROVIDER_BASE_URL={} \
                     COPILOT_PROVIDER_API_KEY=test COPILOT_MODEL=gpt-4o \
                     COPILOT_PROVIDER_WIRE_API=completions COPILOT_OFFLINE=true \
                     {} --allow-all-paths --no-color",
                    shell_escape::escape(home_str.clone().into()),
                    shell_escape::escape(home_str.into()),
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
                Ok(format!(
                    "{env_prefix} {ah} agent start --agent cursor-cli --model gpt-4o \
                     --working-copy in-place --home-isolation isolated",
                    ah = esc(ah_bin.to_string_lossy().into_owned()),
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

    /// Write a codex `config.toml` into `codex_home` that marks the harness
    /// working directory as a trusted project, so codex 0.128 skips its startup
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
    fn write_codex_trust_config(&self, codex_home: &Path) -> Result<()> {
        let contents = codex_trust_config_contents(&self.working_dir)?;
        let config_path = codex_home.join("config.toml");
        fs::write(&config_path, contents)
            .with_context(|| format!("write codex trust config at {}", config_path.display()))?;
        Ok(())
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
        // events, and some agents (e.g. Gemini) have no registered session-file
        // watcher. In that mode a watcher-creation failure is non-fatal: log it and
        // proceed without an event stream rather than aborting the whole round-trip.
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
            AgentType::Gemini => {
                // Gemini nests chat logs under ~/.gemini/tmp/<project-hash>/; search
                // the tmp root and its child dirs.
                let mut dirs = vec![session_dir.to_path_buf()];
                collect_session_search_dirs(session_dir, &mut dirs);
                dirs
            }
            AgentType::Qwen => {
                // Qwen (Gemini-CLI fork) nests chat logs under
                // ~/.qwen/tmp/<project-hash>/ mirroring Gemini; search the tmp root
                // and its child dirs.
                let mut dirs = vec![session_dir.to_path_buf()];
                collect_session_search_dirs(session_dir, &mut dirs);
                dirs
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

                // Skip directories
                if path.is_dir() {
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

                // When we have a seeded session, always use that session file
                // (it was created before spawning, so we can't filter by timestamp)
                if let Some(ref session_id) = self.seeded_session_id {
                    let expected_name = format!("{}.jsonl", session_id);
                    let file_name =
                        path.file_name().map(|s| s.to_string_lossy()).unwrap_or_default();
                    if file_name == expected_name {
                        debug!("Found seeded session file: {}", path.display());
                        return Ok(Some(path));
                    }
                }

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

        Ok(newest_file.map(|(path, _)| path))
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
                // Gemini CLI writes chat logs/checkpoints under ~/.gemini/tmp/<hash>/.
                // Best-effort pattern; the session-file-timeout diagnostic dumps the
                // actual layout on the first live run so this can be tightened.
                file_name.ends_with(".json") || file_name.ends_with(".jsonl")
            }
            AgentType::Qwen => {
                // Qwen (Gemini-CLI fork) writes chat logs/checkpoints under
                // ~/.qwen/tmp/<hash>/ mirroring Gemini. Best-effort pattern; the
                // session-file-timeout diagnostic dumps the actual layout on the
                // first live run so this can be tightened.
                file_name.ends_with(".json") || file_name.ends_with(".jsonl")
            }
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
            AgentType::AntiGravity => file_name == "transcript.jsonl",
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
                // Claude IGNORES `HOME` for its config/session storage and uses
                // `CLAUDE_CONFIG_DIR` (falling back to the REAL ~/.claude) — so the
                // recorder command sets `CLAUDE_CONFIG_DIR=<working_dir>/.claude` to
                // isolate each test (mirroring the Codex `CODEX_HOME` handling
                // below). We must therefore look under that per-test config dir, NOT
                // the harness process's real $HOME/.claude (which would never
                // contain this run's freshly-created session and also pollutes the
                // developer's real ~/.claude/projects).
                // Claude's project-dir encoding replaces BOTH '/' and '.' with '-'
                // (e.g. `/home/u/.aht/.tmpX` → `-home-u--aht--tmpX`), so a dotted
                // temp path like `/…/.aht-…/.tmpXXXX` becomes `…--aht-…--tmpXXXX`.
                // Encoding only '/' misses the dotted segments and the watcher never
                // finds the freshly-created session file.
                let encoded_path = self.working_dir.to_string_lossy().replace(['/', '.'], "-");
                self.working_dir.join(".claude/projects").join(encoded_path)
            }
            AgentType::Codex => {
                // Codex: $CODEX_HOME/sessions/YYYY/MM/DD/<session-id>.rollout.jsonl.
                // Both the PTY launch (`build_agent_command`) and the recorder
                // command string set `CODEX_HOME=<working_dir>/.codex` (and
                // `HOME=<working_dir>`) so each test is isolated, so we must look
                // under the per-test working dir — NOT the harness process's real
                // $HOME.
                let now = chrono::Utc::now();
                self.working_dir.join(".codex/sessions").join(format!(
                    "{}/{:02}/{:02}",
                    now.format("%Y"),
                    now.format("%m"),
                    now.format("%d")
                ))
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
                // Gemini CLI stores per-project chat logs/checkpoints under
                // ~/.gemini/tmp/<project-hash>/ (HOME = per-test working_dir). The
                // exact <hash> is discovered from the first live run's diagnostic;
                // find_newest_session_file searches child dirs under this root.
                self.working_dir.join(".gemini/tmp")
            }
            AgentType::Qwen => {
                // Qwen (Gemini-CLI fork) stores per-project chat logs/checkpoints
                // under ~/.qwen/tmp/<project-hash>/ (HOME = per-test working_dir),
                // mirroring Gemini. The exact <hash> is discovered from the first
                // live run's diagnostic; find_newest_session_file searches child dirs
                // under this root.
                self.working_dir.join(".qwen/tmp")
            }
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
            if matches!(self.agent_type, AgentType::Goose | AgentType::Copilot) {
                // Goose 1.28's rustyline editor and Copilot 1.0.40's Ink input
                // handler both distinguish Ctrl+J (LF) from terminal Enter
                // (CR). `writeln!` therefore leaves text parked in their
                // multiline composers while session metadata may still appear,
                // creating a false impression that a turn was submitted.
                // Write terminal Enter immediately after the prompt: both are
                // ordinary bytes in the same PTY input stream, so no timing
                // boundary is needed between them.
                // https://github.com/block/goose/blob/v1.28.0/crates/goose-cli/src/session/input.rs
                writer.write_all(input.as_bytes()).with_context(|| {
                    format!("Failed to write {:?} prompt to PTY", self.agent_type)
                })?;
                writer.write_all(b"\r").with_context(|| {
                    format!("Failed to submit {:?} prompt to PTY", self.agent_type)
                })?;
            } else {
                // Preserve the established input convention for other agents;
                // their native composers are outside these evidenced
                // composer-specific fixes.
                writeln!(writer, "{}", input).context("Failed to write to PTY")?;
            }
            writer.flush().context("Failed to flush PTY")?;
            debug!("Sent input to PTY: {}", input);
            Ok(())
        } else {
            anyhow::bail!("PTY writer not available");
        }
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
    fn inject_mode_entry(
        &self,
        mechanism: &ah_scenario_format::agent_question::ModeEntryMechanism,
    ) -> Result<()> {
        use ah_scenario_format::agent_question::ModeEntryMechanism;
        match mechanism {
            // Type the slash command into the composer, followed by Enter
            // (send_pty_input / recorder inject append the newline).
            ModeEntryMechanism::SlashCommand(cmd) => {
                info!("injecting native mode-entry slash command: {}", cmd);
                self.send_pty_input(cmd)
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

        let frame = ah_core::task_manager_wire::TaskManagerMessage::InjectInput(bytes)
            .to_length_prefixed_bytes();

        std::thread::spawn(move || -> Result<()> {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .context("build recorder-inject runtime")?;
            rt.block_on(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut socket = ah_ipc::connect(&socket_path).await.with_context(|| {
                    format!(
                        "connect recorder session socket {}; {recorder_output_hint}",
                        socket_path.display()
                    )
                })?;
                socket
                    .write_all(&frame)
                    .await
                    .with_context(|| format!("write InjectInput frame; {recorder_output_hint}"))?;
                socket
                    .flush()
                    .await
                    .with_context(|| format!("flush InjectInput frame; {recorder_output_hint}"))?;
                // The recorder's session-socket handler (record.rs
                // `setup_session_socket`) streams the buffered PTY backlog to every
                // follower BEFORE it enters its read loop for injected frames. If we
                // close immediately without reading, that backlog write fails and the
                // handler returns BEFORE consuming our InjectInput frame — so the
                // keystrokes never reach the agent's PTY. Drain (and discard) the
                // backlog for a short grace period so the recorder's writer completes,
                // it reaches the read loop, and our frame is delivered.
                let mut scratch = [0u8; 8192];
                let _ = tokio::time::timeout(Duration::from_millis(800), async {
                    loop {
                        match socket.read(&mut scratch).await {
                            Ok(0) => break,
                            Ok(_) => continue,
                            Err(_) => break,
                        }
                    }
                })
                .await;
                Ok(())
            })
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
        use tokio::io::AsyncWriteExt;
        let (socket_path, recorder_output_hint) = {
            let guard = self.recorder.lock().unwrap();
            let recorder = guard.as_ref().context("Recorder not available")?;
            (
                recorder.session_socket().to_path_buf(),
                recorder.output_log_hint(),
            )
        };
        let frame = ah_core::task_manager_wire::TaskManagerMessage::DeliverQuestionAnswer(
            answer.as_bytes().to_vec(),
        )
        .to_length_prefixed_bytes();

        let mut socket = ah_ipc::connect(&socket_path).await.with_context(|| {
            format!(
                "connect recorder session socket {}; {recorder_output_hint}",
                socket_path.display()
            )
        })?;
        socket.write_all(&frame).await.with_context(|| {
            format!("write DeliverQuestionAnswer frame; {recorder_output_hint}")
        })?;
        socket.flush().await.with_context(|| {
            format!("flush DeliverQuestionAnswer frame; {recorder_output_hint}")
        })?;
        // Half-close instead of dropping the connection outright. A Windows
        // named pipe is not a socket: `CloseHandle` on the writing end can
        // discard bytes the reader has not consumed yet, and the recorder is
        // busy replaying its PTY backlog to this brand-new follower before it
        // gets to our frame. `shutdown` ends the write direction in an ordered
        // way, so the already-written frame stays readable.
        socket.shutdown().await.with_context(|| {
            format!("half-close after DeliverQuestionAnswer; {recorder_output_hint}")
        })?;
        Ok(())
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

    /// Send a prompt to OpenCode using the `run` command.
    ///
    /// This spawns `opencode run <prompt>` as a subprocess, which is more reliable
    /// than trying to send input through the TUI's PTY interface. The `run` command
    /// still creates session files that we can watch for events.
    fn send_opencode_run_command(&self, prompt: &str) -> Result<()> {
        use std::process::Command;

        info!("Sending prompt via opencode run: {}", prompt);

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
        cmd.arg("run").arg(prompt).current_dir(&self.working_dir);
        cmd.env("HOME", &self.working_dir);
        for (key, value) in config_gen::opencode_test_env(&config_path) {
            cmd.env(key, value);
        }
        for (key, value) in self.opencode_xdg_env() {
            cmd.env(key, value);
        }

        info!(
            "Spawning: opencode-local run '{}' with config {}",
            prompt,
            config_path.display()
        );

        // Spawn and wait for completion in the background
        // The session file watcher will capture events
        let child = cmd
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .context("Failed to spawn opencode run")?;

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
    fn recorder_screen_text(&self) -> Option<String> {
        use ah_agents::native_tui_question::{ScreenSize, screen_from_bytes};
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
        if acc.is_empty() {
            return None;
        }
        Some(screen_from_bytes(&acc, size).screen().contents())
    }

    fn qwen_composer_ready_on_screen(screen: &str) -> bool {
        const COMPOSER: &str = "Type your message or @path/to/file";
        let composer_frames = screen.matches(COMPOSER).count();
        composer_frames > 0 && (!screen.contains("Initializing") || composer_frames > 1)
    }

    fn qwen_composer_visible(&self) -> bool {
        self.recorder_screen_text()
            .as_deref()
            .map(Self::qwen_composer_ready_on_screen)
            .unwrap_or(false)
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
            if Instant::now() >= deadline {
                anyhow::bail!(
                    "AntiGravity native-TUI composer did not become ready within 45s \
                     (ahr={}, request_capture={})",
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
        loop {
            if self.qwen_composer_visible() {
                info!("Qwen native-TUI composer is mounted and ready for input");
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                anyhow::bail!(
                    "Qwen native-TUI composer did not become ready before the interaction \
                     deadline (proxy_received_request={}, ahr={}, request_log={})",
                    self.proxy_received_agent_request(),
                    self.ahr_output_file
                        .as_deref()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "<none>".to_string()),
                    self.proxy_request_log_path().display(),
                );
            }
            tokio::time::sleep(std::cmp::min(
                Duration::from_millis(100),
                deadline.saturating_duration_since(now),
            ))
            .await;
        }
    }

    /// True when real Claude Code's native TUI has MOUNTED its input composer.
    ///
    /// Claude paints its welcome banner ("Welcome back!", the tips panel, the
    /// model line) several seconds before the composer exists, and keystrokes
    /// delivered in that window are silently discarded: the composer stays empty,
    /// no turn ever starts, and the proxy never sees a request. The composer's
    /// prompt glyph `❯` — drawn between the two full-width rules of the input box
    /// — is the first on-screen evidence that input is accepted. Captured
    /// first-hand from claude-code 2.1.220 driven under `ah agent record` on
    /// Windows 11 (2026-08-17), where the blind 5s settle lost the race and the
    /// final screen showed the banner with an EMPTY composer.
    fn claude_composer_ready_on_screen(screen: &str) -> bool {
        screen.contains('❯')
    }

    fn claude_composer_visible(&self) -> bool {
        self.recorder_screen_text()
            .as_deref()
            .map(Self::claude_composer_ready_on_screen)
            .unwrap_or(false)
    }

    /// Wait for real Claude's composer to finish mounting before injecting the
    /// prompt. The caller owns the deadline so startup readiness and question
    /// recognition share ONE bounded interaction budget instead of stacking
    /// independent waits (same contract as [`Self::wait_for_qwen_composer_until`]).
    async fn wait_for_claude_composer_until(&self, deadline: Instant) -> Result<()> {
        loop {
            if self.claude_composer_visible() {
                info!("Claude native-TUI composer is mounted and ready for input");
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                anyhow::bail!(
                    "Claude native-TUI composer did not become ready before the interaction \
                     deadline (proxy_received_request={}, ahr={}, request_log={})",
                    self.proxy_received_agent_request(),
                    self.ahr_output_file
                        .as_deref()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "<none>".to_string()),
                    self.proxy_request_log_path().display(),
                );
            }
            tokio::time::sleep(std::cmp::min(
                Duration::from_millis(100),
                deadline.saturating_duration_since(now),
            ))
            .await;
        }
    }

    /// Inject `prompt` and CONFIRM the agent actually started a turn, re-injecting
    /// on a bounded schedule until it does.
    ///
    /// A native TUI can silently swallow injected keystrokes even after its
    /// composer has painted: nothing echoes, no turn starts, and the recording
    /// simply stops growing. Observed first-hand for real claude-code 2.1.220
    /// under `ah agent record` on Windows 11 (2026-08-17) — the composer was
    /// mounted (its `❯` glyph on screen), the recorder accepted the `InjectInput`
    /// frames, and claude neither echoed the text nor called the LLM. The same
    /// binary, command line and injection timing work on the sibling drive, so
    /// this is a delivery race rather than a readiness one, and an extra settle
    /// does NOT fix it (verified with a 10s extra settle).
    ///
    /// The authoritative proof that the prompt landed is the mock LLM proxy
    /// receiving the agent's request — the same signal the drive's failure
    /// message already reports as `phase`. Re-injecting is safe precisely because
    /// it is gated on that signal being ABSENT: if nothing reached the model, no
    /// turn is in flight to duplicate.
    async fn send_prompt_until_agent_requests(
        &self,
        prompt: &str,
        deadline: Instant,
    ) -> Result<()> {
        // Long enough to cover a healthy inject → submit → first request (~3s for
        // claude on this host) without stalling the shared interaction budget.
        const ATTEMPT_WINDOW: Duration = Duration::from_secs(8);
        let mut attempt = 0usize;
        loop {
            attempt += 1;
            self.send_pty_input(prompt)?;
            let window_end = std::cmp::min(Instant::now() + ATTEMPT_WINDOW, deadline);
            loop {
                if self.proxy_received_agent_request() {
                    if attempt > 1 {
                        info!(
                            attempt,
                            "prompt injection started a turn after re-injection"
                        );
                    }
                    return Ok(());
                }
                let now = Instant::now();
                if now >= window_end {
                    break;
                }
                tokio::time::sleep(std::cmp::min(
                    Duration::from_millis(200),
                    window_end.saturating_duration_since(now),
                ))
                .await;
            }
            if Instant::now() >= deadline {
                anyhow::bail!(
                    "{:?} did not start a turn after {attempt} prompt injection(s) before the \
                     interaction deadline (request_log={})",
                    self.agent_type,
                    self.proxy_request_log_path().display(),
                );
            }
            warn!(
                attempt,
                agent = ?self.agent_type,
                "injected prompt did not start a turn (no agent request); re-injecting"
            );
        }
    }

    /// Whether this harness can observe the agent's live screen at all — the
    /// recorder must be in use AND writing an `.ahr`, since
    /// [`Self::recorder_screen_text`] replays that file. Screen-gated readiness
    /// waits must be skipped otherwise, or they would spin to their deadline on
    /// the plain (non-recorder) paths that other native-TUI tests drive.
    fn can_observe_recorder_screen(&self) -> bool {
        self.use_recorder && self.ahr_output_file.is_some()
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
            .current_dir(&self.working_dir)
            .env("GROK_CLI_CHAT_PROXY_BASE_URL", &proxy_base_url)
            .env("GROK_MODELS_BASE_URL", &proxy_base_url)
            .env("GROK_HOME", &grok_home)
            .env("HOME", &self.working_dir)
            .env("USERPROFILE", &self.working_dir)
            .env("AH_AGENT_WORKING_DIR", &self.working_dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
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
        // session-file watcher (agents with no registered watcher, e.g. Gemini) —
        // it asserts on the recorder `.ahr`, not events, so an empty stream is fine.
        let Some(rx) = rx_guard.as_mut() else {
            if self.native_tui_auto_answer {
                // No session-file event stream (agents with no watcher, e.g.
                // Gemini/Amp): the round-trip asserts on the recorder `.ahr` /
                // marker, not events. But the recorder pipe answers the native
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

            let wait_duration = next_deadline.saturating_duration_since(now);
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
                    info!("Session watcher channel closed");
                    break;
                }
                Err(_) => {
                    // Timeout, drain PTY output if capturing
                    if self.capture_terminal_output {
                        self.drain_pty_output();
                    }
                    continue;
                }
            }
        }

        info!("Collected {} events", events.len());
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
            return self.kill_recorder().await;
        }

        let mut child_guard = self.pty_child.lock().unwrap();
        if let Some(ref mut child) = *child_guard {
            let pid = child.process_id();
            debug!(?pid, "Stopping agent process tree");

            #[cfg(unix)]
            if let Some(pid) = pid {
                if let Err(error) = ah_recorder::signal_pty_process(pid, libc::SIGTERM) {
                    if error.raw_os_error() != Some(libc::ESRCH) {
                        child.kill().context("Failed to terminate agent")?;
                    }
                }
            } else {
                child.kill().context("Failed to terminate agent")?;
            }
            #[cfg(not(unix))]
            child.kill().context("Failed to terminate agent")?;

            let graceful_deadline = Instant::now() + Duration::from_secs(2);
            let mut exited = false;
            while Instant::now() < graceful_deadline {
                if child.try_wait().context("poll agent after SIGTERM")?.is_some() {
                    exited = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }

            if !exited {
                #[cfg(unix)]
                if let Some(pid) = pid {
                    if let Err(error) = ah_recorder::signal_pty_process(pid, libc::SIGKILL) {
                        if error.raw_os_error() != Some(libc::ESRCH) {
                            child.kill().context("Failed to force-kill agent")?;
                        }
                    }
                } else {
                    child.kill().context("Failed to force-kill agent")?;
                }
                #[cfg(not(unix))]
                child.kill().context("Failed to force-kill agent")?;
                child.wait().context("Failed to reap force-killed agent")?;
            }
        }
        *child_guard = None;
        *self.pty_master.lock().unwrap() = None;
        *self.pty_writer.lock().unwrap() = None;
        *self.pty_reader.lock().unwrap() = None;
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
        if let Some(mut watcher) = watcher {
            debug!("Stopping session watcher");
            watcher.stop().await.context("stop native-TUI session watcher")?;
        }
        *self.event_rx.lock().await = None;
        Ok(())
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
        let claude_interaction_deadline =
            matches!(self.agent_type, AgentType::ClaudeCode).then(|| Instant::now() + self.timeout);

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
            self.inject_mode_entry(mechanism)?;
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
        } else if matches!(self.agent_type, AgentType::AntiGravity) {
            self.wait_for_antigravity_composer().await?;
            self.send_pty_input(prompt)?;
        } else if matches!(self.agent_type, AgentType::Qwen) {
            self.wait_for_qwen_composer_until(
                qwen_interaction_deadline
                    .context("Qwen interaction deadline was not initialized")?,
            )
            .await?;
            self.send_pty_input(prompt)?;
        } else if matches!(self.agent_type, AgentType::ClaudeCode)
            && self.can_observe_recorder_screen()
        {
            // Real Claude's composer mounts several seconds after its banner is
            // painted; a blind settle races that and the prompt is dropped (empty
            // composer, no turn, no proxy request). Gate on the composer the same
            // way the amp/cursor/qwen arms do.
            self.wait_for_claude_composer_until(
                claude_interaction_deadline
                    .context("Claude interaction deadline was not initialized")?,
            )
            .await?;
            self.send_pty_input(prompt)?;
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
        tokio::time::sleep(Duration::from_millis(3000)).await;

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
            self.inject_mode_entry(mechanism)?;
            tokio::time::sleep(Duration::from_millis(1200)).await;
        }

        if matches!(self.agent_type, AgentType::Qwen) {
            self.wait_for_qwen_composer_until(deadline).await?;
            self.send_pty_input(prompt)?;
        } else if matches!(self.agent_type, AgentType::ClaudeCode)
            && self.can_observe_recorder_screen()
        {
            // Real Claude needs BOTH gates: its composer mounts after the banner
            // (readiness), and even a mounted composer can silently swallow the
            // injected keystrokes (delivery). See
            // `send_prompt_until_agent_requests`.
            self.wait_for_claude_composer_until(deadline).await?;
            self.send_prompt_until_agent_requests(prompt, deadline).await?;
        } else {
            self.send_pty_input(prompt)?;
        }

        // The AHR stream is the authoritative surface for this flow. Wait until
        // the production recognizer sees the parked question, deliver the answer,
        // and finish as soon as the current screen advances away from it. This
        // replaces the unrelated 90-second transcript search and fixed retry
        // sleeps that previously consumed the matrix timeout.
        let mut saw_question = false;
        let mut next_delivery_at = Instant::now();
        loop {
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
                        next_delivery_at = Instant::now() + Duration::from_millis(300);
                    }
                    None
                }
                Ok(None) if saw_question => {
                    info!("human native-TUI answer accepted; question surface advanced");
                    return Ok(Vec::new());
                }
                Ok(None) => None,
                Err(error) => Some(error),
            };

            if Instant::now() >= deadline {
                let detail = read_error
                    .map(|error| format!("; last live-recording error: {error:#}"))
                    .unwrap_or_default();
                let phase = if self.proxy_received_agent_request() {
                    "question-render-or-recognition (proxy received an agent request)"
                } else {
                    "agent-startup-or-input (proxy received no agent request; parser detection was not reached)"
                };
                anyhow::bail!(
                    "native-TUI human question did not complete within {:?} \
                     (rendered={saw_question}, phase={phase}){detail}",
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
        use crate::session_seeding::SessionSeeder;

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

        // Perform session seeding for agents that support it
        // If the scenario has historical events (before sessionStart), seed them.
        //
        // The native-TUI auto-answer question flow is a LIVE interaction: real
        // claude must start a FRESH conversation, receive the prompt over the
        // PTY, call the (mock) LLM, and render its genuine AskUserQuestion — the
        // SAME shape as the Codex native-TUI path (which is never seeded). Seeding
        // here would launch `claude --continue <id>` against the per-test HOME,
        // which has no such conversation ("No conversation found to continue"),
        // so the agent exits before ever asking. Skip seeding in that mode.
        let seeded_session_id = match self.agent_type {
            AgentType::ClaudeCode if !self.native_tui_question_flow => {
                let seeder = SessionSeeder::new(&working_dir);
                seeder
                    .seed_claude_code_session(&scenario)
                    .context("Failed to seed Claude Code session")?
            }
            // Other agents: session seeding not yet implemented
            _ => None,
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
            seeded_session_id,
            use_recorder,
            self.ahr_output_file,
            self.task_manager_socket,
            self.external_proxy,
        );
        harness.set_native_tui_auto_answer(self.native_tui_auto_answer);
        harness.set_native_tui_question_flow(self.native_tui_question_flow);
        harness.set_agent_launch_override(self.agent_launch_override);
        if let Some((cols, rows)) = self.recorder_size {
            harness.set_recorder_size(cols, rows);
        }
        Ok(harness)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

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

    /// The recorder and its native-session watcher must receive the same
    /// isolated Codex roots as the `sh -c` child. Keeping these assignments only
    /// inside the shell command makes the watcher fall back to the host's global
    /// Codex history and can exhaust the recorder's descriptor limit.
    #[tokio::test]
    async fn codex_recorder_extracts_isolated_roots_as_structured_environment() -> Result<()> {
        let log = NativeTuiTestLog::new(
            "codex_recorder_extracts_isolated_roots_as_structured_environment",
        )?;
        let temp_dir = TempDir::new().context("create isolated Codex recorder workspace")?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");
        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Codex)
            .working_dir(temp_dir.path().to_path_buf())
            .proxy_port(12_348)
            .native_tui_question_flow(true)
            .build()
            .await
            .with_context(|| format!("build Codex recorder harness; {}", log.failure_hint()))?;
        let command = harness
            .build_agent_command_string()
            .with_context(|| format!("build Codex recorder command; {}", log.failure_hint()))?;
        let structured_environment = leading_shell_environment(&command).with_context(|| {
            format!("extract leading Codex environment; {}", log.failure_hint())
        })?;
        log.append(format!("structured_environment={structured_environment:?}"))?;

        let environment =
            structured_environment.into_iter().collect::<std::collections::HashMap<_, _>>();
        let expected_home = temp_dir.path().to_path_buf();
        let expected_codex_home = temp_dir.path().join(".codex");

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
        anyhow::ensure!(
            same_path(environment.get("HOME"), &expected_home),
            "structured recorder HOME did not match its isolated child: {:?}; {}",
            environment.get("HOME"),
            log.failure_hint()
        );
        anyhow::ensure!(
            same_path(environment.get("CODEX_HOME"), &expected_codex_home),
            "structured recorder CODEX_HOME did not match its isolated child: {:?}; {}",
            environment.get("CODEX_HOME"),
            log.failure_hint()
        );
        anyhow::ensure!(
            environment.get("OPENAI_BASE_URL").map(String::as_str)
                == Some("http://localhost:12348/v1"),
            "structured recorder environment lost the child proxy endpoint: {:?}; {}",
            environment.get("OPENAI_BASE_URL"),
            log.failure_hint()
        );
        anyhow::ensure!(
            !environment.contains_key("model_provider"),
            "shell assignments after the Codex executable were misclassified as environment: {environment:?}; {}",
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

    /// Regression for Qwen 0.14.5 aborting its Ink UI before the first proxy
    /// request when the Nix test shell's `NO_COLOR=1` selected an empty gradient.
    /// Exercise both launch paths: the direct PTY command removes the inherited
    /// variable, while the recorder shell command overrides it with an empty
    /// value (which is false in Qwen's `process.env["NO_COLOR"]` check).
    #[tokio::test]
    async fn qwen_native_tui_neutralizes_no_color_before_startup() -> Result<()> {
        let log = NativeTuiTestLog::new("qwen_native_tui_neutralizes_no_color_before_startup")?;
        let temp_dir = TempDir::new().context("create Qwen launch regression workspace")?;
        let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");
        log.append(format!("scenario={}", scenario_path.display()))?;
        anyhow::ensure!(
            scenario_path.exists(),
            "test scenario does not exist: {}; {}",
            scenario_path.display(),
            log.failure_hint()
        );

        let mut inherited_command = CommandBuilder::new("qwen");
        inherited_command.env("NO_COLOR", "1");
        anyhow::ensure!(
            inherited_command.get_env("NO_COLOR") == Some(std::ffi::OsStr::new("1")),
            "regression fixture did not model inherited NO_COLOR; {}",
            log.failure_hint()
        );
        enable_qwen_tui_colors(&mut inherited_command);
        anyhow::ensure!(
            inherited_command.get_env("NO_COLOR").is_none(),
            "direct Qwen PTY command retained inherited NO_COLOR; {}",
            log.failure_hint()
        );

        let harness = NativeTuiHarnessBuilder::new(scenario_path)
            .agent_type(AgentType::Qwen)
            .working_dir(temp_dir.path().to_path_buf())
            .proxy_port(12_349)
            .build()
            .await
            .with_context(|| format!("build Qwen harness; {}", log.failure_hint()))?;
        let direct_command = harness
            .build_agent_command()
            .with_context(|| format!("build direct Qwen command; {}", log.failure_hint()))?;
        anyhow::ensure!(
            direct_command.get_env("NO_COLOR").is_none(),
            "built direct Qwen PTY command retained inherited NO_COLOR; {}",
            log.failure_hint()
        );
        let recorder_command = harness
            .build_agent_command_string()
            .with_context(|| format!("build Qwen recorder command; {}", log.failure_hint()))?;
        let no_color = command_environment_value(&recorder_command, "NO_COLOR")
            .with_context(|| format!("parse Qwen recorder command; {}", log.failure_hint()))?;
        log.append(format!("recorder_command={recorder_command}"))?;
        anyhow::ensure!(
            no_color.as_deref() == Some(""),
            "recorder Qwen command did not neutralize inherited NO_COLOR: {no_color:?}; {}",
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
        let still_initializing = ">_ Qwen Code (v0.14.5)\nInitializing...\n\
                                  Type your message or @path/to/file";
        let ready = ">_ Qwen Code (v0.14.5)\nAPI Key | qwen3.5-plus\n\
                     Type your message or @path/to/file\nYOLO mode";
        let ready_with_retained_initializing = ">_ Qwen Code (v0.14.5)\nInitializing...\n\
             Type your message or @path/to/file\nYOLO mode\n\
             Type your message or @path/to/file\nYOLO mode";
        log.append(format!("hook_only={hook_only:?}"))?;
        log.append(format!("still_initializing={still_initializing:?}"))?;
        log.append(format!("ready={ready:?}"))?;
        log.append(format!(
            "ready_with_retained_initializing={ready_with_retained_initializing:?}"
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
            NativeTuiHarness::qwen_composer_ready_on_screen(ready),
            "completed Qwen composer frame was not recognized; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            NativeTuiHarness::qwen_composer_ready_on_screen(ready_with_retained_initializing),
            "Qwen redraw after initialization was hidden by retained terminal history; {}",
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
        let ready = "Antigravity CLI 1.0.15\nagent-harbor@example.invalid\n\
                     Agent Harbor Test\n>\n? for shortcuts";
        log.append(format!("wrapper_only={wrapper_only:?}"))?;
        log.append(format!("signing_in={signing_in:?}"))?;
        log.append(format!("ready={ready:?}"))?;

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
            NativeTuiHarness::antigravity_composer_ready_on_screen(ready),
            "agy's signed-in composer was not recognized; {}",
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

        // On Unix, recorder is disabled by default.
        // On Windows, recorder is always force-enabled (ConPTY workaround),
        // but ahr_output_file remains None unless explicitly set by the builder.
        if cfg!(windows) {
            assert!(harness.is_using_recorder());
        } else {
            assert!(!harness.is_using_recorder());
        }
        assert!(harness.ahr_output_file().is_none());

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

        // A path with a backslash and a space: proves the launch survives the
        // POSIX re-split intact (an unescaped Windows path would lose its
        // separators, an unquoted space would split into two argv entries).
        let js_entry = PathBuf::from(r"D:\install dir\node_modules\pkg\cli.js");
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

        for (agent_type, auto_answer, expected) in [
            (AgentType::Gemini, true, "gemini"),
            (AgentType::Qwen, true, "qwen"),
            (AgentType::Copilot, true, "copilot"),
            (AgentType::Goose, true, AgentType::Goose.binary_name()),
            (AgentType::Goose, false, AgentType::Goose.binary_name()),
            (AgentType::OpenCode, true, AgentType::OpenCode.binary_name()),
        ] {
            let argv = pinned_command_argv(agent_type, auto_answer, None).await?;
            assert_eq!(
                argv.first().map(String::as_str),
                Some(expected),
                "unpinned {agent_type:?} (auto_answer={auto_answer}) must keep its bare name; \
                 argv={argv:?}"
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
