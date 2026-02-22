// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared helpers for authenticated live-agent tests.
//!
//! These helpers keep credential-gated tests concise and make failure artifacts
//! easy to inspect without flooding test output.

use crate::harness::LiveDashboardHarness;
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::time::sleep;

const DASHBOARD_READY_TIMEOUT: Duration = Duration::from_secs(30);
const MODAL_TIMEOUT: Duration = Duration::from_secs(30);
const AGENT_CATALOG_TIMEOUT: Duration = Duration::from_secs(180);
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const KEY_SETTLE_DELAY: Duration = Duration::from_millis(300);
const PROMPT_PASTE_ATTEMPTS: usize = 3;
const HISTORY_START_LINE: i32 = -200_000;
const TMUX_KEY_ESCAPE: &str = "Escape";
const CODEX_AUTH_REL: &str = ".codex/auth.json";
const CLAUDE_PRIMARY_REL: &str = ".claude/.credentials.json";
const CLAUDE_ALT_REL: &str = ".config/claude/.credentials.json";
const CLAUDE_JSON_REL: &str = ".claude.json";
const DEFAULT_WORKSPACE_OAUTH_HOME_ROOT_REL: &str = "target/tui-live-auth-homes";
const LIVE_AUTH_CONFIG_HOME_REL: &str = ".ah-live-auth-home";
const LIVE_AUTH_PROVIDER_MODE_ENV: &str = "AH_LIVE_AUTH_PROVIDER_MODE";

/// Provider selection for authenticated launch scenarios.
#[derive(Debug, Clone)]
pub struct AgentSelection {
    pub filter: &'static str,
    pub count: usize,
}

impl AgentSelection {
    pub const fn new(filter: &'static str, count: usize) -> Self {
        Self { filter, count }
    }
}

/// A specific tmux pane target (`window.pane`) for agent/dashboard interactions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneTarget {
    pub window: usize,
    pub pane: usize,
}

/// Sentinel matching configuration while polling live agent output.
#[derive(Debug, Clone, Copy)]
pub struct OutputSentinel<'a> {
    pub value: &'a str,
    pub required_occurrences: usize,
}

impl<'a> OutputSentinel<'a> {
    pub const fn new(value: &'a str, required_occurrences: usize) -> Self {
        Self {
            value,
            required_occurrences,
        }
    }
}

/// Launch topology discovered after submitting a prompt.
#[derive(Debug, Clone)]
pub struct LaunchWindows {
    pub dashboard_target: PaneTarget,
    pub agent_targets: Vec<PaneTarget>,
    pub agent_tmux_socket: String,
    pub agent_tmux_session: String,
}

#[derive(Debug, Clone)]
struct FilterRowControls {
    row: u16,
    minus_col: u16,
    plus_col: u16,
    count: usize,
    line_text: String,
}

#[derive(Debug, Clone)]
struct OAuthCredentialSources {
    codex_auth: PathBuf,
    claude_auth: Option<PathBuf>,
    candidates: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
struct AuthenticatedEnvironment {
    dashboard_env: Vec<(String, String)>,
    agent_tmux_socket: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LiveAuthProviderMode {
    Dual,
    CodexOnly,
}

impl LiveAuthProviderMode {
    fn current() -> Self {
        let value = std::env::var(LIVE_AUTH_PROVIDER_MODE_ENV).unwrap_or_default();
        if value.eq_ignore_ascii_case("codex-only") {
            Self::CodexOnly
        } else {
            Self::Dual
        }
    }

    fn requires_claude(self) -> bool {
        self == Self::Dual
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Dual => "dual",
            Self::CodexOnly => "codex-only",
        }
    }
}

/// Returns a skip reason if authenticated tests cannot run in this environment.
pub fn authenticated_skip_reason() -> Option<String> {
    if !crate::tmux_available() {
        return Some("tmux unavailable".to_string());
    }

    let dashboard_bin = crate::real_dashboard_binary_path();
    if !dashboard_bin.exists() {
        return Some(format!(
            "real dashboard binary missing at {}",
            dashboard_bin.display()
        ));
    }

    discover_oauth_sources(LiveAuthProviderMode::current())
        .err()
        .map(|err| format!("missing live OAuth credentials: {err:#}"))
}

/// Return true when valid OAuth credential sources are discoverable.
pub fn live_oauth_credentials_available() -> bool {
    discover_oauth_sources(LiveAuthProviderMode::current()).is_ok()
}

fn discover_oauth_sources(mode: LiveAuthProviderMode) -> Result<OAuthCredentialSources> {
    let candidates = candidate_home_dirs();
    if candidates.is_empty() {
        bail!("no candidate HOME directories discovered for OAuth credential lookup");
    }

    let mut codex_checked = Vec::new();
    let mut claude_checked = Vec::new();
    let mut codex_auth = None;
    let mut claude_auth = None;

    for home in &candidates {
        let codex_path = home.join(CODEX_AUTH_REL);
        codex_checked.push(codex_path.display().to_string());
        if codex_auth.is_none() && is_valid_codex_oauth_file(&codex_path) {
            codex_auth = Some(codex_path);
        }

        if !mode.requires_claude() {
            continue;
        }

        for rel in [CLAUDE_PRIMARY_REL, CLAUDE_ALT_REL, CLAUDE_JSON_REL] {
            let claude_path = home.join(rel);
            claude_checked.push(claude_path.display().to_string());
            if claude_auth.is_none() && is_valid_claude_oauth_file(&claude_path) {
                claude_auth = Some(claude_path);
                break;
            }
        }
    }

    let Some(codex_auth) = codex_auth else {
        bail!(
            "no valid Codex OAuth credential file found (checked: {})",
            codex_checked.join(", ")
        );
    };
    if mode.requires_claude() && claude_auth.is_none() {
        bail!(
            "no valid Claude OAuth credential file found (checked: {})",
            claude_checked.join(", ")
        );
    }

    Ok(OAuthCredentialSources {
        codex_auth,
        claude_auth,
        candidates,
    })
}

fn candidate_home_dirs() -> Vec<PathBuf> {
    let mut homes = Vec::new();
    let mut seen = HashSet::new();
    let mut push_unique = |path: PathBuf| {
        if !path.is_dir() {
            return;
        }
        let key = path.to_string_lossy().to_string();
        if seen.insert(key) {
            homes.push(path);
        }
    };

    if let Ok(home_var) = std::env::var("HOME") {
        let home = PathBuf::from(home_var);
        push_unique(home.clone());
        for ancestor in home.ancestors().skip(1) {
            if ancestor == Path::new("/") {
                break;
            }
            push_unique(ancestor.to_path_buf());
        }
    }

    if let Ok(user) = std::env::var("USER") {
        push_unique(PathBuf::from("/home").join(user));
    }

    homes
}

fn is_valid_codex_oauth_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) => {
            tracing::debug!(
                "ignore unreadable Codex OAuth candidate {}: {err:#}",
                path.display()
            );
            return false;
        }
    };
    let parsed: Value = match serde_json::from_str(&content) {
        Ok(parsed) => parsed,
        Err(err) => {
            tracing::debug!(
                "ignore malformed Codex OAuth candidate {}: {err:#}",
                path.display()
            );
            return false;
        }
    };

    let oauth_access = parsed
        .pointer("/oauth/access_token")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let oauth_id = parsed
        .pointer("/oauth/id_token")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());

    let tokens_access = parsed
        .pointer("/tokens/access_token")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let tokens_id = parsed
        .pointer("/tokens/id_token")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());

    (oauth_access && oauth_id) || (tokens_access && tokens_id)
}

fn is_valid_claude_oauth_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) => {
            tracing::debug!(
                "ignore unreadable Claude OAuth candidate {}: {err:#}",
                path.display()
            );
            return false;
        }
    };
    let parsed: Value = match serde_json::from_str(&content) {
        Ok(parsed) => parsed,
        Err(err) => {
            tracing::debug!(
                "ignore malformed Claude OAuth candidate {}: {err:#}",
                path.display()
            );
            return false;
        }
    };

    let camel = parsed
        .pointer("/claudeAiOauth/accessToken")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let snake = parsed
        .pointer("/claude_ai_oauth/access_token")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());

    camel || snake
}

fn prepare_oauth_home(
    artifact_dir: &Path,
    sources: &OAuthCredentialSources,
    mode: LiveAuthProviderMode,
) -> Result<AuthenticatedEnvironment> {
    let oauth_home = oauth_home_dir_for_artifact(artifact_dir)?;
    let codex_dst = oauth_home.join(CODEX_AUTH_REL);
    let claude_primary_dst = oauth_home.join(CLAUDE_PRIMARY_REL);
    let claude_alt_dst = oauth_home.join(CLAUDE_ALT_REL);
    let claude_json_dst = oauth_home.join(CLAUDE_JSON_REL);

    copy_oauth_file(&sources.codex_auth, &codex_dst)?;
    if let Some(claude_auth) = &sources.claude_auth {
        copy_oauth_file(claude_auth, &claude_primary_dst)?;
        copy_oauth_file(claude_auth, &claude_alt_dst)?;
        copy_oauth_file(claude_auth, &claude_json_dst)?;
    }
    let ah_home = write_live_auth_config(&oauth_home)?;

    let mut dashboard_env = Vec::new();
    dashboard_env.push(("AH_HOME".to_string(), ah_home.to_string_lossy().to_string()));
    let primary_home = if mode.requires_claude() {
        discover_primary_home_for_dashboard(&sources.candidates)
    } else {
        None
    };
    if let Some(home) = primary_home.clone() {
        dashboard_env.push(("HOME".to_string(), home.to_string_lossy().to_string()));
        dashboard_env.push((
            "XDG_CONFIG_HOME".to_string(),
            home.join(".config").to_string_lossy().to_string(),
        ));
    } else {
        dashboard_env.push(("HOME".to_string(), oauth_home.to_string_lossy().to_string()));
        dashboard_env.push((
            "XDG_CONFIG_HOME".to_string(),
            oauth_home.join(".config").to_string_lossy().to_string(),
        ));
    }
    if let Some(path) = build_dashboard_path_value(&sources.candidates) {
        dashboard_env.push(("PATH".to_string(), path));
    }
    dashboard_env.push((
        "AH_LOG_FILE".to_string(),
        artifact_dir.join("dashboard-runtime.log").to_string_lossy().to_string(),
    ));
    dashboard_env.push(("AH_LOG_LEVEL".to_string(), "debug".to_string()));
    let agent_tmux_socket = format!("ah-live-auth-{}", unix_nanos_now());
    dashboard_env.push(("AH_TMUX_SOCKET".to_string(), agent_tmux_socket.clone()));
    dashboard_env.push(("TMUX_TEST_SOCKET".to_string(), agent_tmux_socket.clone()));

    if let Some(path) = discover_preferred_local_binary(&sources.candidates, "codex") {
        dashboard_env.push((
            "AH_CODEX_BINARY".to_string(),
            path.to_string_lossy().to_string(),
        ));
    }
    if sources.claude_auth.is_some() {
        if let Some(path) = discover_preferred_local_binary(&sources.candidates, "claude") {
            let claude_binary =
                materialize_claude_wrapper_if_possible(primary_home.as_deref(), &oauth_home, &path)
                    .unwrap_or(path);
            dashboard_env.push((
                "AH_CLAUDE_BINARY".to_string(),
                claude_binary.to_string_lossy().to_string(),
            ));
        }
    } else if !mode.requires_claude() {
        // In codex-only live-auth mode, force-disable Claude binary discovery so
        // arena/default model probing does not attempt to launch an unauthenticated
        // Claude side.
        dashboard_env.push((
            "AH_CLAUDE_BINARY".to_string(),
            "/__ah_disabled__/claude".to_string(),
        ));
    }

    Ok(AuthenticatedEnvironment {
        dashboard_env,
        agent_tmux_socket,
    })
}

fn write_live_auth_config(oauth_home: &Path) -> Result<PathBuf> {
    let ah_home = oauth_home.join(LIVE_AUTH_CONFIG_HOME_REL);
    std::fs::create_dir_all(&ah_home)
        .with_context(|| format!("create AH_HOME for live auth at {}", ah_home.display()))?;
    let config_path = ah_home.join("config.toml");

    // Keep live-auth tests deterministic while matching project defaults regardless
    // of host user config.
    let config_toml = r#"[agent]
sandbox-profile = "disabled"
allow-network = false
output-format = "text"
agent-ui-style = "native"
record-sessions = false
arena-non-interactive = false
"#;

    std::fs::write(&config_path, config_toml)
        .with_context(|| format!("write live auth config {}", config_path.display()))?;
    Ok(ah_home)
}

fn oauth_home_dir_for_artifact(artifact_dir: &Path) -> Result<PathBuf> {
    if let Ok(dir) = std::env::var("AH_LIVE_AUTH_HOME_DIR") {
        return Ok(PathBuf::from(dir));
    }

    let workspace_root = workspace_root()?;
    let home_root = workspace_root.join(DEFAULT_WORKSPACE_OAUTH_HOME_ROOT_REL);
    let test_name = artifact_dir
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "unknown-test".to_string());
    let run_id = artifact_dir
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| format!("run-{}", unix_nanos_now()));

    Ok(home_root.join(test_name).join(run_id).join("oauth-home"))
}

fn workspace_root() -> Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent() // tests/e2e-tests
        .and_then(Path::parent) // tests
        .and_then(Path::parent) // workspace root
        .map(Path::to_path_buf)
        .with_context(|| "resolve workspace root from CARGO_MANIFEST_DIR".to_string())
}

fn unix_nanos_now() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}

fn build_dashboard_path_value(candidates: &[PathBuf]) -> Option<String> {
    let mut entries: Vec<PathBuf> = Vec::new();
    let mut seen = HashSet::new();
    let mut push_unique = |path: PathBuf| {
        if !path.is_dir() {
            return;
        }
        let key = path.to_string_lossy().to_string();
        if seen.insert(key) {
            entries.push(path);
        }
    };

    if let Some(node_dir) = discover_node_bin_dir() {
        push_unique(node_dir);
    }

    if let Some(home) = discover_primary_home_for_dashboard(candidates) {
        push_unique(home.join(".local").join("bin"));
    }
    for home in candidates {
        push_unique(home.join(".local").join("bin"));
        push_unique(home.join("bin"));
    }

    // Include common system profiles for tools launched by agent CLIs (git, sh, etc.).
    for dir in [
        "/run/current-system/sw/bin",
        "/nix/var/nix/profiles/default/bin",
        "/usr/local/bin",
        "/usr/bin",
        "/bin",
    ] {
        push_unique(PathBuf::from(dir));
    }

    if entries.is_empty() {
        return None;
    }

    std::env::join_paths(entries)
        .ok()
        .map(|joined| joined.to_string_lossy().to_string())
}

fn discover_node_bin_dir() -> Option<PathBuf> {
    discover_node_binary_path().and_then(|path| path.parent().map(Path::to_path_buf))
}

fn discover_node_binary_path() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("PATH") {
        for entry in std::env::split_paths(&path) {
            let candidate = entry.join("node");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    for candidate in [
        "/run/current-system/sw/bin/node",
        "/nix/var/nix/profiles/default/bin/node",
        "/usr/local/bin/node",
        "/usr/bin/node",
        "/bin/node",
    ] {
        let candidate = PathBuf::from(candidate);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    let output = std::process::Command::new("bash")
        .arg("-lc")
        .arg("command -v node")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let node_path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if node_path.is_empty() {
        return None;
    }

    Some(PathBuf::from(node_path))
}

fn materialize_claude_wrapper_if_possible(
    preferred_home: Option<&Path>,
    oauth_home: &Path,
    claude_binary: &Path,
) -> Option<PathBuf> {
    let node_binary = discover_node_binary_path()?;
    if !node_binary.is_file() || !claude_binary.is_file() {
        return None;
    }

    let wrapper_dir = preferred_home
        .map(|home| home.join(".local").join("bin"))
        .unwrap_or_else(|| oauth_home.join(".ah-live-auth-bin"));
    std::fs::create_dir_all(&wrapper_dir).ok()?;
    let wrapper_path = wrapper_dir.join("claude-ah-live-auth-wrapper");
    let script = format!(
        "#!/bin/sh\nexec \"{}\" \"{}\" \"$@\"\n",
        shell_double_quote_escape(&node_binary.to_string_lossy()),
        shell_double_quote_escape(&claude_binary.to_string_lossy()),
    );
    std::fs::write(&wrapper_path, script).ok()?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&wrapper_path).ok()?.permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&wrapper_path, permissions).ok()?;
    }

    Some(wrapper_path)
}

fn shell_double_quote_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn discover_preferred_local_binary(candidates: &[PathBuf], binary_name: &str) -> Option<PathBuf> {
    for home in candidates {
        let candidate = home.join(".local").join("bin").join(binary_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn discover_primary_home_for_dashboard(candidates: &[PathBuf]) -> Option<PathBuf> {
    for home in candidates {
        let has_claude = home.join(".local").join("bin").join("claude").is_file();
        let has_codex = home.join(".local").join("bin").join("codex").is_file();
        if has_claude && has_codex {
            return Some(home.clone());
        }
    }

    for home in candidates {
        let has_any = home.join(".local").join("bin").join("claude").is_file()
            || home.join(".local").join("bin").join("codex").is_file();
        if has_any {
            return Some(home.clone());
        }
    }

    candidates.first().cloned()
}

fn copy_oauth_file(src: &Path, dst: &Path) -> Result<()> {
    let Some(parent) = dst.parent() else {
        bail!("destination has no parent directory: {}", dst.display());
    };
    std::fs::create_dir_all(parent)
        .with_context(|| format!("create OAuth home dir {}", parent.display()))?;
    std::fs::copy(src, dst).with_context(|| {
        format!(
            "copy OAuth credential from {} to {}",
            src.display(),
            dst.display()
        )
    })?;
    Ok(())
}

/// Create a persistent artifact directory for one authenticated test run.
pub fn create_artifact_dir(test_name: &str) -> Result<PathBuf> {
    let root = std::env::var("AH_LIVE_AUTH_ARTIFACT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            std::env::temp_dir().join("agent-harbor-live-auth-artifacts").join(test_name)
        });
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let dir = root.join(format!("run-{stamp}"));
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("create artifact dir {}", dir.display()))?;
    Ok(dir)
}

/// Persist a text artifact and return the written path.
pub fn write_artifact_text(artifact_dir: &Path, file_name: &str, content: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(artifact_dir)
        .with_context(|| format!("create artifact dir {}", artifact_dir.display()))?;
    let path = artifact_dir.join(file_name);
    std::fs::write(&path, content).with_context(|| format!("write artifact {}", path.display()))?;
    Ok(path)
}

fn read_agent_tmux_socket(artifact_dir: &Path) -> Result<String> {
    let path = artifact_dir.join("agent-tmux-socket.txt");
    let socket = std::fs::read_to_string(&path)
        .with_context(|| format!("read agent tmux socket from {}", path.display()))?;
    let socket = socket.trim().to_string();
    if socket.is_empty() {
        bail!("agent tmux socket file is empty: {}", path.display());
    }
    Ok(socket)
}

/// Spawn authenticated `ah tui` dashboard if environment prerequisites are met.
pub async fn spawn_authenticated_dashboard(
    test_name: &str,
    artifact_dir: &Path,
) -> Result<Option<LiveDashboardHarness>> {
    spawn_authenticated_dashboard_with_tui_args(test_name, artifact_dir, &[]).await
}

/// Spawn authenticated `ah tui` dashboard with additional `tui` arguments.
pub async fn spawn_authenticated_dashboard_with_tui_args(
    test_name: &str,
    artifact_dir: &Path,
    tui_args: &[&str],
) -> Result<Option<LiveDashboardHarness>> {
    let mode = LiveAuthProviderMode::current();
    let auth_sources = match discover_oauth_sources(mode) {
        Ok(sources) => sources,
        Err(err) => {
            let reason = format!("missing live OAuth credentials: {err:#}");
            let _ = write_artifact_text(artifact_dir, "SKIPPED.txt", &reason);
            tracing::warn!("{reason}");
            return Ok(None);
        }
    };

    let auth_env = match prepare_oauth_home(artifact_dir, &auth_sources, mode) {
        Ok(env) => env,
        Err(err) => {
            let reason = format!("failed to prepare OAuth test home: {err:#}");
            let _ = write_artifact_text(artifact_dir, "SKIPPED.txt", &reason);
            tracing::warn!("{reason}");
            return Ok(None);
        }
    };

    if !crate::tmux_available() {
        let reason = "tmux unavailable".to_string();
        let _ = write_artifact_text(artifact_dir, "SKIPPED.txt", &reason);
        tracing::warn!("{reason}");
        return Ok(None);
    }

    let dashboard_bin = crate::real_dashboard_binary_path();
    if !dashboard_bin.exists() {
        let reason = format!(
            "real dashboard binary missing at {}",
            dashboard_bin.display()
        );
        let _ = write_artifact_text(artifact_dir, "SKIPPED.txt", &reason);
        tracing::warn!("{reason}");
        return Ok(None);
    }

    let env_refs: Vec<(&str, &str)> =
        auth_env.dashboard_env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();

    let _ = write_artifact_text(
        artifact_dir,
        "oauth-sources.txt",
        &format!(
            "auth_mode={}\ncodex_source={}\nclaude_source={}\nagent_tmux_socket={}\nextra_env={:?}\n",
            mode.as_str(),
            auth_sources.codex_auth.display(),
            auth_sources
                .claude_auth
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "<disabled>".to_string()),
            auth_env.agent_tmux_socket,
            auth_env.dashboard_env
        ),
    );
    let _ = write_artifact_text(
        artifact_dir,
        "agent-tmux-socket.txt",
        &auth_env.agent_tmux_socket,
    );

    let mut dashboard_args = Vec::with_capacity(1 + tui_args.len());
    dashboard_args.push("tui");
    dashboard_args.extend_from_slice(tui_args);

    let harness =
        LiveDashboardHarness::spawn_with_env(test_name, &dashboard_bin, &dashboard_args, &env_refs)
            .await
            .with_context(|| {
                format!(
                    "spawn authenticated dashboard with {} args {:?}",
                    dashboard_bin.display(),
                    dashboard_args
                )
            })?;

    let screen = wait_for_dashboard_ready(&harness, DASHBOARD_READY_TIMEOUT).await?;
    let _ = write_artifact_text(artifact_dir, "dashboard-ready.txt", &screen);
    Ok(Some(harness))
}

/// Launch N authenticated agent windows from dashboard draft prompt.
pub async fn launch_agents_with_prompt(
    harness: &LiveDashboardHarness,
    selections: &[AgentSelection],
    prompt: &str,
    artifact_dir: &Path,
) -> Result<LaunchWindows> {
    if selections.is_empty() {
        bail!("at least one agent selection is required");
    }

    let agent_tmux_socket = read_agent_tmux_socket(artifact_dir)?;
    set_external_tmux_history_limit(&agent_tmux_socket, "ah", 200_000)
        .context("set external tmux history-limit for live-auth copy validation")?;

    select_first_repository(harness).await?;

    let draft_pane = harness.capture_pane().unwrap_or_else(|_| "<pane unavailable>".to_string());
    let arena_enabled = draft_has_arena_opponent_selector(&draft_pane);

    let (expected_agents, requested_filters): (usize, Vec<&str>) = if arena_enabled {
        let (primary_filter, opponent_filter) =
            derive_arena_primary_and_opponent_filters(selections)?;
        set_arena_primary_and_opponent(harness, primary_filter, opponent_filter, artifact_dir)
            .await
            .with_context(|| {
                format!("configure arena primary/opponent to {primary_filter}/{opponent_filter}")
            })?;
        (2, vec![primary_filter, opponent_filter])
    } else {
        set_agent_counts(harness, selections, artifact_dir).await?;
        let expected = selections.iter().map(|s| s.count).sum::<usize>();
        let filters = selections
            .iter()
            .filter(|selection| selection.count > 0)
            .map(|selection| selection.filter)
            .collect::<Vec<_>>();
        (expected, filters)
    };

    if expected_agents == 0 {
        bail!("launch requested zero agents after selector configuration");
    }

    ensure_agent_selection_closed(harness).await?;
    paste_prompt_into_draft(harness, prompt, artifact_dir).await?;

    harness.send_key_sequence("Enter").context("launch prompt with Enter")?;
    sleep(KEY_SETTLE_DELAY).await;

    if is_agent_selection_modal_open(harness)? {
        harness
            .send_key_sequence(TMUX_KEY_ESCAPE)
            .context("dismiss unexpected Agent Selection modal before launch retry")?;
        let _ = harness
            .wait_for_text_absent("Agent Selection", MODAL_TIMEOUT)
            .await
            .context("wait for Agent Selection modal to close after launch retry dismiss")?;
        paste_prompt_into_draft(harness, prompt, artifact_dir).await?;
        harness.send_key_sequence("Enter").context("retry launch prompt with Enter")?;
        sleep(KEY_SETTLE_DELAY).await;

        if is_agent_selection_modal_open(harness)? {
            let pane = harness.capture_pane().unwrap_or_else(|_| "<pane unavailable>".to_string());
            let history = harness
                .capture_pane_history(HISTORY_START_LINE)
                .unwrap_or_else(|_| "<history unavailable>".to_string());
            let diag = format!("PANE:\n{pane}\n\nHISTORY:\n{history}\n");
            let diag_path =
                write_artifact_text(artifact_dir, "launch-enter-opened-agent-modal.txt", &diag)?;
            bail!(
                "launch Enter opened Agent Selection modal instead of launching task; diagnostics: {}",
                artifact_path_with_size(&diag_path)
            );
        }
    }

    let windows = wait_for_windows_after_launch(
        harness,
        &agent_tmux_socket,
        expected_agents,
        &requested_filters,
        Duration::from_secs(180),
        artifact_dir,
    )
    .await?;

    let _ = write_artifact_text(
        artifact_dir,
        "windows-after-launch.txt",
        &format!(
            "{windows:#?}\nagent_windows={:?}\nagent_panes={:?}\ndashboard_windows={:?}\ndashboard_panes={:?}",
            list_external_tmux_windows(&agent_tmux_socket, "ah").unwrap_or_default(),
            list_external_tmux_panes(&agent_tmux_socket, "ah").unwrap_or_default(),
            harness.list_windows().unwrap_or_default(),
            harness.list_panes().unwrap_or_default()
        ),
    );

    Ok(windows)
}

fn agent_tmux_target(session: &str, target: PaneTarget) -> String {
    format!("{session}:{}.{}", target.window, target.pane)
}

fn tmux_socket_output(socket: &str, args: &[&str]) -> Result<std::process::Output> {
    Command::new("tmux")
        .arg("-L")
        .arg(socket)
        .args(args)
        .output()
        .with_context(|| format!("run tmux -L {socket} {}", args.join(" ")))
}

fn tmux_socket_stdout(socket: &str, args: &[&str]) -> Result<String> {
    let output = tmux_socket_output(socket, args)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        bail!(
            "tmux -L {socket} {} failed: {}",
            args.join(" "),
            if stderr.is_empty() {
                "unknown error"
            } else {
                &stderr
            }
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn tmux_socket_ok(socket: &str, args: &[&str]) -> Result<()> {
    let output = tmux_socket_output(socket, args)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        bail!(
            "tmux -L {socket} {} failed: {}",
            args.join(" "),
            if stderr.is_empty() {
                "unknown error"
            } else {
                &stderr
            }
        );
    }
    Ok(())
}

fn set_external_tmux_history_limit(
    socket: &str,
    session: &str,
    history_limit: usize,
) -> Result<()> {
    let history_limit = history_limit.to_string();
    tmux_socket_ok(
        socket,
        &["set-option", "-g", "history-limit", &history_limit],
    )
    .with_context(|| format!("set tmux global history-limit={history_limit} on socket {socket}"))?;
    tmux_socket_ok(
        socket,
        &["set-window-option", "-g", "history-limit", &history_limit],
    )
    .with_context(|| {
        format!(
            "set tmux window history-limit={history_limit} on socket {socket} session {session}"
        )
    })?;
    tmux_socket_ok(
        socket,
        &[
            "set-window-option",
            "-t",
            session,
            "history-limit",
            &history_limit,
        ],
    )
    .with_context(|| {
        format!(
            "set tmux session history-limit={history_limit} on socket {socket} session {session}"
        )
    })?;
    Ok(())
}

fn capture_agent_pane(
    agent_tmux_socket: &str,
    agent_tmux_session: &str,
    target: PaneTarget,
    history_start: Option<i32>,
) -> Result<String> {
    let tmux_target = agent_tmux_target(agent_tmux_session, target);
    let mut cmd = Command::new("tmux");
    cmd.arg("-L")
        .arg(agent_tmux_socket)
        .arg("capture-pane")
        .arg("-t")
        .arg(&tmux_target)
        .arg("-p");
    if let Some(start) = history_start {
        cmd.arg("-S").arg(start.to_string());
    }
    let output = cmd.output().with_context(|| {
        format!(
            "capture pane {} on tmux socket {}",
            tmux_target, agent_tmux_socket
        )
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        bail!(
            "tmux capture-pane failed for {} on {}: {}",
            tmux_target,
            agent_tmux_socket,
            if stderr.is_empty() {
                "unknown error"
            } else {
                &stderr
            }
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn send_key_to_agent_pane(
    agent_tmux_socket: &str,
    agent_tmux_session: &str,
    target: PaneTarget,
    key: &str,
) -> Result<()> {
    let tmux_target = agent_tmux_target(agent_tmux_session, target);
    tmux_socket_ok(agent_tmux_socket, &["send-keys", "-t", &tmux_target, key])
}

fn copy_agent_pane_scrollback_to_buffer(
    agent_tmux_socket: &str,
    agent_tmux_session: &str,
    target: PaneTarget,
) -> Result<()> {
    let tmux_target = agent_tmux_target(agent_tmux_session, target);
    tmux_socket_ok(agent_tmux_socket, &["copy-mode", "-t", &tmux_target])?;
    tmux_socket_ok(
        agent_tmux_socket,
        &["send-keys", "-t", &tmux_target, "-X", "history-top"],
    )?;
    tmux_socket_ok(
        agent_tmux_socket,
        &["send-keys", "-t", &tmux_target, "-X", "begin-selection"],
    )?;
    tmux_socket_ok(
        agent_tmux_socket,
        &["send-keys", "-t", &tmux_target, "-X", "history-bottom"],
    )?;
    tmux_socket_ok(
        agent_tmux_socket,
        &[
            "send-keys",
            "-t",
            &tmux_target,
            "-X",
            "copy-selection-and-cancel",
        ],
    )?;
    Ok(())
}

/// Wait until output sentinel appears in an agent pane's tmux history.
pub async fn wait_for_output_sentinel(
    agent_tmux_socket: &str,
    agent_tmux_session: &str,
    target: PaneTarget,
    sentinel: OutputSentinel<'_>,
    timeout: Duration,
    artifact_dir: &Path,
    label: &str,
) -> Result<String> {
    let sentinel_value = sentinel.value;
    let required_occurrences = sentinel.required_occurrences.max(1);
    let start = Instant::now();
    let mut handled_codex_upgrade_prompt = false;
    let mut handled_claude_theme_prompt = false;
    let mut handled_claude_login_method_prompt = false;
    let mut observed_claude_bypass_permissions_hint = false;
    let mut last_history = capture_agent_pane(
        agent_tmux_socket,
        agent_tmux_session,
        target,
        Some(HISTORY_START_LINE),
    )
    .context("capture agent pane history while waiting for output sentinel")?;
    if history_contains_required_sentinel_occurrences(
        &last_history,
        sentinel_value,
        required_occurrences,
    ) {
        return Ok(last_history);
    }
    loop {
        if start.elapsed() > timeout {
            let path = write_artifact_text(
                artifact_dir,
                &format!("{label}-timeout-history.txt"),
                &last_history,
            )?;
            bail!(
                "timed out waiting for sentinel '{sentinel_value}' in {label}; history: {}",
                artifact_path_with_size(&path)
            );
        }
        sleep(POLL_INTERVAL).await;
        let history = capture_agent_pane(
            agent_tmux_socket,
            agent_tmux_session,
            target,
            Some(HISTORY_START_LINE),
        )
        .context("capture agent pane history while waiting for output sentinel")?;
        if history_contains_required_sentinel_occurrences(
            &history,
            sentinel_value,
            required_occurrences,
        ) {
            return Ok(history);
        }

        if looks_like_claude_oauth_expired_error(&history) {
            let path = write_artifact_text(
                artifact_dir,
                &format!("{label}-claude-oauth-expired.txt"),
                &history,
            )?;
            bail!(
                "detected expired Claude OAuth credentials while waiting for sentinel '{sentinel_value}' in {label}; refresh Claude login and retry; history: {}",
                artifact_path_with_size(&path)
            );
        }

        if !handled_codex_upgrade_prompt && looks_like_codex_upgrade_prompt(&history) {
            let _ = write_artifact_text(
                artifact_dir,
                &format!("{label}-codex-upgrade-prompt.txt"),
                &history,
            );
            send_key_to_agent_pane(agent_tmux_socket, agent_tmux_session, target, "Down")
                .context("select 'Use existing model' in Codex upgrade prompt")?;
            sleep(Duration::from_millis(120)).await;
            send_key_to_agent_pane(agent_tmux_socket, agent_tmux_session, target, "Enter")
                .context("confirm Codex upgrade prompt selection")?;
            handled_codex_upgrade_prompt = true;
            sleep(Duration::from_millis(300)).await;
            continue;
        }

        if !handled_claude_theme_prompt && looks_like_claude_theme_prompt(&history) {
            let _ = write_artifact_text(
                artifact_dir,
                &format!("{label}-claude-theme-prompt.txt"),
                &history,
            );
            send_key_to_agent_pane(agent_tmux_socket, agent_tmux_session, target, "Enter")
                .context("accept default Claude theme prompt in live-auth test")?;
            handled_claude_theme_prompt = true;
            sleep(Duration::from_millis(300)).await;
            continue;
        }

        if !handled_claude_login_method_prompt && looks_like_claude_login_method_prompt(&history) {
            let _ = write_artifact_text(
                artifact_dir,
                &format!("{label}-claude-login-method-prompt.txt"),
                &history,
            );
            send_key_to_agent_pane(agent_tmux_socket, agent_tmux_session, target, "Enter")
                .context("accept Claude login-method selector in live-auth test")?;
            handled_claude_login_method_prompt = true;
            sleep(Duration::from_millis(350)).await;
            continue;
        }

        if !observed_claude_bypass_permissions_hint
            && looks_like_claude_bypass_permissions_prompt(&history)
        {
            // This is a Claude status line shown while it is processing input.
            // It is not an actionable modal in this flow, so do not inject keys.
            let _ = write_artifact_text(
                artifact_dir,
                &format!("{label}-claude-bypass-permissions-hint.txt"),
                &history,
            );
            observed_claude_bypass_permissions_hint = true;
        }

        last_history = history;
    }
}

fn history_contains_required_sentinel_occurrences(
    history: &str,
    sentinel: &str,
    required_occurrences: usize,
) -> bool {
    history_sentinel_occurrence_count(history, sentinel) >= required_occurrences
}

fn history_sentinel_occurrence_count(history: &str, sentinel: &str) -> usize {
    if sentinel.contains('\n') {
        let trimmed_sentinel = sentinel.trim().trim_matches('\n').trim();
        if trimmed_sentinel.is_empty() {
            return history.match_indices(sentinel).count();
        }
        return history.lines().filter(|line| line.trim() == trimmed_sentinel).count();
    }
    history.match_indices(sentinel).count()
}

fn looks_like_codex_upgrade_prompt(history: &str) -> bool {
    let compact = compact_prompt_text(history);
    compact.contains("choosehowyoudlikecodextoproceed")
        || compact.contains("choosehowyoulikcodextoproceed")
        || (compact.contains("trynewmodel") && compact.contains("useexistingmodel"))
}

fn looks_like_claude_theme_prompt(history: &str) -> bool {
    let compact = compact_prompt_text(history);
    compact.contains("choosethetextstylethatlooksbestwithyourterminal")
        || (compact.contains("runtheme") && compact.contains("darkmode"))
}

fn looks_like_claude_login_method_prompt(history: &str) -> bool {
    let compact = compact_prompt_text(history);
    compact.contains("selectloginmethod")
        && compact.contains("claudeaccountwithsubscription")
        && compact.contains("anthropicconsoleaccount")
}

fn looks_like_claude_bypass_permissions_prompt(history: &str) -> bool {
    let compact = compact_prompt_text(history);
    compact.contains("bypasspermissionson")
        && (compact.contains("shifttabtocycle") || compact.contains("esc"))
}

fn looks_like_claude_oauth_expired_error(history: &str) -> bool {
    let compact = compact_prompt_text(history);
    compact.contains("oauthtokenhasexpired")
        && (compact.contains("pleaserunlogin")
            || compact.contains("authenticationerror")
            || compact.contains("claudeaccountwithsubscription"))
}

fn compact_prompt_text(text: &str) -> String {
    text.to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

/// Verify PageUp/PageDown changes viewport for an agent pane.
pub async fn assert_scroll_changes_viewport(
    agent_tmux_socket: &str,
    agent_tmux_session: &str,
    target: PaneTarget,
    artifact_dir: &Path,
    label: &str,
) -> Result<()> {
    let tmux_target = agent_tmux_target(agent_tmux_session, target);
    let before = capture_agent_pane(agent_tmux_socket, agent_tmux_session, target, None)
        .context("capture agent pane before PageUp")?;

    // In tmux mode, PageUp may be forwarded to the PTY; use copy-mode commands directly.
    tmux_socket_ok(agent_tmux_socket, &["copy-mode", "-t", &tmux_target])
        .context("enter tmux copy-mode for scroll assertion")?;
    tmux_socket_ok(
        agent_tmux_socket,
        &["send-keys", "-t", &tmux_target, "-X", "page-up"],
    )
    .context("send tmux copy-mode page-up for scroll assertion")?;
    sleep(Duration::from_millis(400)).await;
    let mut after_page_up = capture_agent_pane(agent_tmux_socket, agent_tmux_session, target, None)
        .context("capture agent pane after copy-mode page-up")?;

    if before == after_page_up {
        // Fallback to a guaranteed large jump if page-up didn't move the viewport.
        tmux_socket_ok(
            agent_tmux_socket,
            &["send-keys", "-t", &tmux_target, "-X", "history-top"],
        )
        .context("send tmux copy-mode history-top fallback for scroll assertion")?;
        sleep(Duration::from_millis(250)).await;
        after_page_up = capture_agent_pane(agent_tmux_socket, agent_tmux_session, target, None)
            .context("capture agent pane after copy-mode history-top fallback")?;
    }

    let _ = write_artifact_text(
        artifact_dir,
        &format!("{label}-scroll-captures.txt"),
        &format!("BEFORE:\n{before}\n\nAFTER_PAGE_UP:\n{after_page_up}\n"),
    );

    if before == after_page_up {
        let _ = tmux_socket_ok(
            agent_tmux_socket,
            &["send-keys", "-t", &tmux_target, "-X", "cancel"],
        );

        tmux_socket_ok(agent_tmux_socket, &["set-buffer", ""])
            .context("clear tmux buffer before scroll fallback copy")?;
        copy_agent_pane_scrollback_to_buffer(agent_tmux_socket, agent_tmux_session, target)
            .context("copy pane scrollback during scroll assertion fallback")?;
        let copied = tmux_socket_stdout(agent_tmux_socket, &["show-buffer"]).unwrap_or_default();
        let _ = write_artifact_text(
            artifact_dir,
            &format!("{label}-scroll-fallback-copied.txt"),
            &copied,
        );

        let visible_lines = before.lines().count();
        let copied_lines = copied.lines().count();
        if copied_lines > visible_lines {
            return Ok(());
        }

        bail!(
            "scroll assertion failed for {label}: page-up viewport unchanged and copy fallback captured no extra history"
        );
    }

    tmux_socket_ok(
        agent_tmux_socket,
        &["send-keys", "-t", &tmux_target, "-X", "history-bottom"],
    )
    .context("send tmux copy-mode history-bottom for scroll assertion cleanup")?;
    tmux_socket_ok(
        agent_tmux_socket,
        &["send-keys", "-t", &tmux_target, "-X", "cancel"],
    )
    .context("exit tmux copy-mode after scroll assertion cleanup")?;
    sleep(Duration::from_millis(400)).await;
    Ok(())
}

/// Copy full scrollback for an agent pane and persist artifact.
pub fn copy_full_scrollback(
    agent_tmux_socket: &str,
    agent_tmux_session: &str,
    target: PaneTarget,
    artifact_dir: &Path,
    label: &str,
) -> Result<String> {
    tmux_socket_ok(agent_tmux_socket, &["set-buffer", ""])
        .context("clear tmux copy buffer before full scrollback copy")?;
    copy_agent_pane_scrollback_to_buffer(agent_tmux_socket, agent_tmux_session, target)
        .context("copy full pane scrollback to tmux buffer")?;

    let mut copied = tmux_socket_stdout(agent_tmux_socket, &["show-buffer"]).unwrap_or_default();
    if copied.trim().is_empty() {
        // Retry once for tmux timing variance.
        copy_agent_pane_scrollback_to_buffer(agent_tmux_socket, agent_tmux_session, target)
            .context("retry copy full pane scrollback")?;
        copied = tmux_socket_stdout(agent_tmux_socket, &["show-buffer"]).unwrap_or_default();
    }

    if copied.trim().is_empty() {
        let history = capture_agent_pane(
            agent_tmux_socket,
            agent_tmux_session,
            target,
            Some(HISTORY_START_LINE),
        )
        .unwrap_or_else(|_| "<history unavailable>".to_string());
        let history_path = write_artifact_text(
            artifact_dir,
            &format!("{label}-empty-buffer-history.txt"),
            &history,
        )?;
        bail!(
            "copy buffer remained empty for {label}; history artifact: {}",
            artifact_path_with_size(&history_path)
        );
    }

    let copy_path = write_artifact_text(artifact_dir, &format!("{label}-copied.txt"), &copied)?;
    tracing::info!("copied payload for {label}: {}", copy_path.display());
    Ok(copied)
}

/// Copy a bounded top-of-history selection using tmux copy-mode selection commands.
///
/// This provides a deterministic approximation of mouse-drag selection semantics in
/// headless tmux sessions where raw pointer event injection is brittle.
pub fn copy_partial_selection_with_drag_semantics(
    agent_tmux_socket: &str,
    agent_tmux_session: &str,
    target: PaneTarget,
    select_down_lines: usize,
    artifact_dir: &Path,
    label: &str,
) -> Result<String> {
    let select_down_lines = select_down_lines.clamp(1, 2_000);
    let tmux_target = agent_tmux_target(agent_tmux_session, target);

    tmux_socket_ok(agent_tmux_socket, &["set-buffer", ""])
        .context("clear tmux copy buffer before drag-semantic selection copy")?;
    tmux_socket_ok(agent_tmux_socket, &["copy-mode", "-t", &tmux_target])
        .context("enter tmux copy-mode for drag-semantic selection copy")?;
    tmux_socket_ok(
        agent_tmux_socket,
        &["send-keys", "-t", &tmux_target, "-X", "history-top"],
    )
    .context("move to history top for drag-semantic selection copy")?;
    tmux_socket_ok(
        agent_tmux_socket,
        &["send-keys", "-t", &tmux_target, "-X", "start-of-line"],
    )
    .context("move to start-of-line for drag-semantic selection copy")?;
    tmux_socket_ok(
        agent_tmux_socket,
        &["send-keys", "-t", &tmux_target, "-X", "begin-selection"],
    )
    .context("begin selection for drag-semantic copy")?;

    for _ in 0..select_down_lines {
        tmux_socket_ok(
            agent_tmux_socket,
            &["send-keys", "-t", &tmux_target, "-X", "cursor-down"],
        )
        .context("extend drag-semantic selection down by one line")?;
    }

    tmux_socket_ok(
        agent_tmux_socket,
        &["send-keys", "-t", &tmux_target, "-X", "end-of-line"],
    )
    .context("move to end-of-line for drag-semantic selection copy")?;
    tmux_socket_ok(
        agent_tmux_socket,
        &[
            "send-keys",
            "-t",
            &tmux_target,
            "-X",
            "copy-selection-and-cancel",
        ],
    )
    .context("copy drag-semantic selection and exit copy-mode")?;

    let copied = tmux_socket_stdout(agent_tmux_socket, &["show-buffer"]).unwrap_or_default();
    if copied.trim().is_empty() {
        let history = capture_agent_pane(
            agent_tmux_socket,
            agent_tmux_session,
            target,
            Some(HISTORY_START_LINE),
        )
        .unwrap_or_else(|_| "<history unavailable>".to_string());
        let history_path = write_artifact_text(
            artifact_dir,
            &format!("{label}-drag-semantic-empty-buffer-history.txt"),
            &history,
        )?;
        bail!(
            "drag-semantic copy buffer remained empty for {label}; history artifact: {}",
            artifact_path_with_size(&history_path)
        );
    }

    let copy_path = write_artifact_text(
        artifact_dir,
        &format!("{label}-drag-semantic-copied.txt"),
        &copied,
    )?;
    tracing::info!(
        "drag-semantic copied payload for {label}: {}",
        copy_path.display()
    );
    Ok(copied)
}

/// Validate vertical numeric sequence appears contiguously in copied text.
pub fn contains_vertical_sequence(text: &str, start: u32, end: u32) -> bool {
    if end < start {
        return false;
    }
    let mut expected = start;
    for line in text.lines() {
        let Some(number) = parse_vertical_sequence_number(line) else {
            continue;
        };

        if number == expected {
            if expected == end {
                return true;
            }
            expected = expected.saturating_add(1);
            continue;
        }

        if number == start {
            expected = start.saturating_add(1);
        }
    }
    false
}

fn parse_vertical_sequence_number(line: &str) -> Option<u32> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Ok(number) = trimmed.parse::<u32>() {
        return Some(number);
    }

    // Live agents may prefix list rows with bullets (for example: "● 1").
    let stripped = trimmed
        .trim_start_matches(|c: char| {
            c.is_whitespace() || matches!(c, '•' | '●' | '◦' | '·' | '-' | '*' | '>' | '❯')
        })
        .trim_start();
    stripped.parse::<u32>().ok()
}

/// Paste copied payload back into dashboard and assert liveness.
pub async fn paste_back_liveness_check(
    harness: &LiveDashboardHarness,
    dashboard_target: PaneTarget,
    payload: &str,
    sentinel: &str,
    artifact_dir: &Path,
) -> Result<()> {
    harness
        .select_pane(dashboard_target.window, dashboard_target.pane)
        .context("select dashboard pane before paste-back")?;
    let _ = wait_for_dashboard_ready(harness, DASHBOARD_READY_TIMEOUT).await?;

    let paste_probe = format!("{payload}\n{sentinel}");
    harness
        .paste_text(&paste_probe)
        .context("paste copied payload back into dashboard")?;
    sleep(Duration::from_millis(900)).await;

    let history = harness
        .capture_pane_history(HISTORY_START_LINE)
        .context("capture dashboard history after paste-back")?;
    let history_path =
        write_artifact_text(artifact_dir, "dashboard-post-paste-history.txt", &history)?;
    if !history.contains(sentinel) {
        bail!(
            "paste-back sentinel '{sentinel}' missing; history: {}",
            artifact_path_with_size(&history_path)
        );
    }

    harness.send_key_sequence("Tab").context("send Tab after paste-back")?;
    harness.send_key_sequence("BTab").context("send Shift+Tab after paste-back")?;
    let capture = harness.capture_pane().context("capture dashboard after liveness keys")?;
    let _ = write_artifact_text(artifact_dir, "dashboard-post-paste-capture.txt", &capture);
    if capture.trim().is_empty() {
        bail!("dashboard became unresponsive after paste-back");
    }

    Ok(())
}

/// Persist harness log while tempdir is still alive.
pub fn persist_harness_log(harness: &LiveDashboardHarness, artifact_dir: &Path) {
    if let Ok(log_text) = std::fs::read_to_string(harness.log_path()) {
        let _ = write_artifact_text(artifact_dir, "harness.log", &log_text);
    }
}

async fn wait_for_dashboard_ready(
    harness: &LiveDashboardHarness,
    timeout: Duration,
) -> Result<String> {
    let start = Instant::now();
    let mut last_capture = String::new();
    while start.elapsed() < timeout {
        let screen =
            harness.capture_pane().context("capture pane while waiting dashboard ready")?;
        if screen_has_dashboard_anchor(&screen) {
            return Ok(screen);
        }
        last_capture = screen;
        sleep(POLL_INTERVAL).await;
    }
    let _ = std::fs::write(harness.log_path(), &last_capture);
    bail!(
        "dashboard did not become ready within {:?} (harness log: {})",
        timeout,
        harness.log_path().display()
    );
}

fn screen_has_dashboard_anchor(screen: &str) -> bool {
    screen.contains("Agent Harbor")
        || screen.contains("New Task")
        || screen.contains("Existing Tasks")
}

async fn focus_draft_textarea(harness: &LiveDashboardHarness) -> Result<()> {
    for (col, row) in [(6_u16, 4_u16), (10_u16, 4_u16), (6_u16, 5_u16)] {
        harness
            .send_keys_literal(&sgr_left_click_sequence(col, row))
            .with_context(|| format!("click draft textarea at {col},{row}"))?;
        sleep(Duration::from_millis(60)).await;
    }
    Ok(())
}

async fn select_first_repository(harness: &LiveDashboardHarness) -> Result<()> {
    const REPO_MARKERS: [&str; 3] = ["Select Repository", "Repository", "Select a Repository"];

    // Fast path: if a concrete repository is already selected on the draft card,
    // we can proceed without opening the selector modal.
    let initial_pane = harness.capture_pane().unwrap_or_default();
    if draft_has_selected_repository(&initial_pane) {
        return Ok(());
    }

    // First try direct mouse hit on the repository chip.
    for (col, row) in [(16_u16, 9_u16), (20_u16, 9_u16), (16_u16, 10_u16)] {
        harness
            .send_keys_literal(&sgr_left_click_sequence(col, row))
            .with_context(|| format!("click repository selector chip at {col},{row}"))?;
        if wait_for_any_text(harness, &REPO_MARKERS, Duration::from_secs(2)).await.is_ok() {
            harness.send_key_sequence("Enter").context("select first repository")?;
            sleep(KEY_SETTLE_DELAY).await;
            let _ = wait_for_dashboard_ready(harness, MODAL_TIMEOUT).await?;
            return Ok(());
        }
    }

    // Arena-enabled drafts can shift focus order (extra opponent field), so
    // probe multiple tab offsets before failing.
    for tab_count in [2_usize, 1, 3, 4] {
        focus_draft_textarea(harness).await?;
        for _ in 0..tab_count {
            harness
                .send_key_sequence("Tab")
                .with_context(|| format!("tab {tab_count}x towards repository selector"))?;
        }
        harness
            .send_key_sequence("Enter")
            .with_context(|| format!("open repository selector modal after {tab_count} tabs"))?;

        if wait_for_any_text(harness, &REPO_MARKERS, Duration::from_secs(2)).await.is_ok() {
            harness.send_key_sequence("Enter").context("select first repository")?;
            sleep(KEY_SETTLE_DELAY).await;
            let _ = wait_for_dashboard_ready(harness, MODAL_TIMEOUT).await?;
            return Ok(());
        }

        let pane = harness.capture_pane().unwrap_or_default();
        if pane.contains("Branch Selection") {
            harness
                .send_key_sequence(TMUX_KEY_ESCAPE)
                .context("dismiss branch selector while probing repository selector")?;
            let _ = harness.wait_for_text_absent("Branch Selection", MODAL_TIMEOUT).await.context(
                "wait for branch selector modal to close during repository selector probe",
            )?;
        } else if pane.contains("Agent Selection") {
            harness
                .send_key_sequence(TMUX_KEY_ESCAPE)
                .context("dismiss agent selector while probing repository selector")?;
            let _ = harness.wait_for_text_absent("Agent Selection", MODAL_TIMEOUT).await.context(
                "wait for agent selector modal to close during repository selector probe",
            )?;
        } else if pane.contains("Launch Options") {
            harness
                .send_key_sequence(TMUX_KEY_ESCAPE)
                .context("dismiss launch options while probing repository selector")?;
            let _ = harness.wait_for_text_absent("Launch Options", MODAL_TIMEOUT).await.context(
                "wait for launch options modal to close during repository selector probe",
            )?;
        }
        sleep(Duration::from_millis(90)).await;
    }

    let pane = harness.capture_pane().unwrap_or_else(|_| "<pane unavailable>".to_string());
    if draft_has_selected_repository(&pane) {
        tracing::warn!(
            "repository selector modal probe failed, but draft already has selected repository; continuing"
        );
        return Ok(());
    }
    bail!(
        "failed to open repository selector modal after probing tab offsets; dashboard pane:\n{pane}"
    )
}

fn draft_has_selected_repository(pane: &str) -> bool {
    pane.lines().any(|line| {
        line.contains("📁")
            && !line.contains("REPOS")
            && !line.contains("Select Repository")
            && !line.contains("Repository Selection")
    })
}

fn draft_has_arena_opponent_selector(pane: &str) -> bool {
    pane.contains("🆚") || pane.contains("Arena Opponent")
}

fn derive_arena_primary_and_opponent_filters(
    selections: &[AgentSelection],
) -> Result<(&'static str, &'static str)> {
    if selections.len() < 2 {
        bail!("arena launch requires at least two provider filters");
    }

    let primary = selections
        .iter()
        .find(|selection| selection.count > 0)
        .map(|selection| selection.filter)
        .unwrap_or(selections[0].filter);

    let opponent = selections
        .iter()
        .find(|selection| selection.filter != primary && selection.count == 0)
        .or_else(|| selections.iter().find(|selection| selection.filter != primary))
        .map(|selection| selection.filter)
        .with_context(|| {
            format!(
                "unable to derive arena opponent filter from selections: {:?}",
                selections
                    .iter()
                    .map(|selection| (selection.filter, selection.count))
                    .collect::<Vec<_>>()
            )
        })?;

    Ok((primary, opponent))
}

async fn set_agent_counts(
    harness: &LiveDashboardHarness,
    selections: &[AgentSelection],
    artifact_dir: &Path,
) -> Result<()> {
    focus_draft_textarea(harness).await?;
    for _ in 0..4 {
        harness.send_key_sequence("Tab").context("tab towards agent selector")?;
    }
    harness.send_key_sequence("Enter").context("open agent selection modal")?;
    wait_for_any_text(harness, &["Agent Selection"], MODAL_TIMEOUT).await?;

    for selection in selections {
        set_agent_count_for_open_modal(harness, selection.filter, selection.count, artifact_dir)
            .await
            .with_context(|| {
                format!(
                    "set agent count for filter '{}' to {}",
                    selection.filter, selection.count
                )
            })?;
    }

    close_agent_selection_modal(harness, artifact_dir, "agent-selection")
        .await
        .context("close agent selection modal after applying counts")?;
    Ok(())
}

async fn set_arena_primary_and_opponent(
    harness: &LiveDashboardHarness,
    primary_filter: &str,
    opponent_filter: &str,
    artifact_dir: &Path,
) -> Result<()> {
    open_agent_selection_modal_from_textarea(harness, &[4, 3, 5, 6], "arena-primary", artifact_dir)
        .await
        .context("open primary agent selector modal in arena mode")?;

    // Reset known providers to avoid stale selections from previous drafts/runs.
    for filter in ["claude", "codex", "gpt"] {
        set_agent_count_for_open_modal(harness, filter, 0, artifact_dir).await?;
    }
    set_agent_count_for_open_modal(harness, primary_filter, 1, artifact_dir).await?;
    close_agent_selection_modal(harness, artifact_dir, "arena-primary")
        .await
        .context("close primary selector modal in arena mode")?;

    open_agent_selection_modal_from_textarea(
        harness,
        &[5, 4, 6, 7],
        "arena-opponent",
        artifact_dir,
    )
    .await
    .context("open opponent selector modal in arena mode")?;
    for filter in ["claude", "codex", "gpt"] {
        set_agent_count_for_open_modal(harness, filter, 0, artifact_dir).await?;
    }
    set_agent_count_for_open_modal(harness, opponent_filter, 1, artifact_dir).await?;
    close_agent_selection_modal(harness, artifact_dir, "arena-opponent")
        .await
        .context("close opponent selector modal in arena mode")?;

    Ok(())
}

async fn open_agent_selection_modal_from_textarea(
    harness: &LiveDashboardHarness,
    tab_candidates: &[usize],
    stage: &str,
    artifact_dir: &Path,
) -> Result<()> {
    for tab_count in tab_candidates {
        focus_draft_textarea(harness).await?;
        for _ in 0..*tab_count {
            harness
                .send_key_sequence("Tab")
                .with_context(|| format!("{stage}: tab {tab_count}x toward agent selector"))?;
        }
        harness
            .send_key_sequence("Enter")
            .with_context(|| format!("{stage}: open agent selector after {tab_count} tabs"))?;

        if wait_for_any_text(harness, &["Agent Selection"], Duration::from_secs(2))
            .await
            .is_ok()
        {
            return Ok(());
        }

        let pane = harness.capture_pane().unwrap_or_default();
        for marker in [
            "Branch Selection",
            "Select Branch",
            "Repository Selection",
            "Select Repository",
            "Launch Options",
            "Advanced Launch Options",
        ] {
            if pane.contains(marker) {
                harness
                    .send_key_sequence(TMUX_KEY_ESCAPE)
                    .with_context(|| format!("{stage}: dismiss unexpected modal '{marker}'"))?;
                let _ = harness.wait_for_text_absent(marker, MODAL_TIMEOUT).await;
            }
        }
        sleep(Duration::from_millis(90)).await;
    }

    let pane = harness.capture_pane().unwrap_or_else(|_| "<pane unavailable>".to_string());
    let diag_path = write_artifact_text(
        artifact_dir,
        &format!("{stage}-open-agent-selection-timeout.txt"),
        &pane,
    )?;
    bail!(
        "{stage}: failed to open Agent Selection modal after tab probes {:?}; pane: {}",
        tab_candidates,
        artifact_path_with_size(&diag_path)
    );
}

async fn close_agent_selection_modal(
    harness: &LiveDashboardHarness,
    artifact_dir: &Path,
    stage: &str,
) -> Result<()> {
    harness
        .send_key_sequence("Enter")
        .with_context(|| format!("{stage}: apply selection and close Agent Selection"))?;
    if let Err(err) = harness.wait_for_text_absent("Agent Selection", MODAL_TIMEOUT).await {
        let pane = harness.capture_pane().unwrap_or_else(|_| "<pane unavailable>".to_string());
        let diag_path = write_artifact_text(
            artifact_dir,
            &format!("{stage}-agent-selection-close-fallback.txt"),
            &pane,
        )?;
        harness
            .send_key_sequence(TMUX_KEY_ESCAPE)
            .with_context(|| format!("{stage}: fallback Escape close for Agent Selection modal"))?;
        harness
            .wait_for_text_absent("Agent Selection", MODAL_TIMEOUT)
            .await
            .with_context(|| {
                format!(
                    "{stage}: wait for Agent Selection modal to close after fallback Escape; first close attempt failed: {err:#}; pane: {}",
                    artifact_path_with_size(&diag_path)
                )
            })?;
    }
    sleep(Duration::from_millis(120)).await;
    let _ = wait_for_dashboard_ready(harness, MODAL_TIMEOUT).await?;
    Ok(())
}

async fn set_agent_count_for_open_modal(
    harness: &LiveDashboardHarness,
    filter: &str,
    count: usize,
    artifact_dir: &Path,
) -> Result<()> {
    let Some(rows) = wait_for_filter_rows_optional(harness, filter, artifact_dir).await? else {
        if count == 0 {
            return Ok(());
        }
        bail!("timed out waiting for filter '{filter}' rows in Agent Selection");
    };

    // First normalize all matching rows to zero so stale counts do not leak
    // between models/providers sharing the same filter term.
    for row in &rows {
        for _ in 0..row.count {
            click_modal_cell(harness, row.minus_col, row.row)
                .with_context(|| format!("decrement count for '{filter}' at row {}", row.row))?;
            sleep(Duration::from_millis(50)).await;
        }
    }

    // Then apply the desired aggregate count to the first visible matching row.
    if count > 0 {
        let primary_row = choose_preferred_row_for_filter(&rows, &filter.to_ascii_lowercase())
            .with_context(|| format!("missing primary row for non-zero filter '{filter}'"))?;
        for _ in 0..count {
            click_modal_cell(harness, primary_row.plus_col, primary_row.row).with_context(
                || format!("increment count for '{filter}' at row {}", primary_row.row),
            )?;
            sleep(Duration::from_millis(50)).await;
        }
    }

    sleep(KEY_SETTLE_DELAY).await;
    wait_for_filter_total_count(harness, filter, count, artifact_dir).await?;
    Ok(())
}

async fn type_filter_text(harness: &LiveDashboardHarness, filter: &str) -> Result<()> {
    // Clear any stale query state defensively.
    for _ in 0..32 {
        harness
            .send_key_sequence("BSpace")
            .context("clear agent filter query with Backspace")?;
    }

    for ch in filter.chars() {
        match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' => {
                harness
                    .send_key_sequence(&ch.to_string())
                    .with_context(|| format!("type filter char '{ch}'"))?;
            }
            ' ' => {
                harness.send_key_sequence("Space").context("type filter space")?;
            }
            '-' => {
                harness.send_key_sequence("-").context("type filter dash")?;
            }
            '_' => {
                harness.send_key_sequence("_").context("type filter underscore")?;
            }
            _ => {
                harness
                    .send_keys_literal(&ch.to_string())
                    .with_context(|| format!("type filter literal '{ch}'"))?;
            }
        }
        sleep(Duration::from_millis(30)).await;
    }

    Ok(())
}

async fn wait_for_filter_rows_optional(
    harness: &LiveDashboardHarness,
    filter: &str,
    artifact_dir: &Path,
) -> Result<Option<Vec<FilterRowControls>>> {
    let start = Instant::now();
    let filter_lc = filter.to_ascii_lowercase();
    let _ = type_filter_text(harness, filter).await;
    sleep(Duration::from_millis(80)).await;

    loop {
        let pane = harness
            .capture_pane()
            .context("capture pane while waiting for filtered agent row")?;
        let rows = find_visible_filter_rows(&pane, &filter_lc);
        if !rows.is_empty() {
            return Ok(Some(rows));
        }

        if start.elapsed() > AGENT_CATALOG_TIMEOUT {
            let path = write_artifact_text(
                artifact_dir,
                &format!("agent-selection-filter-{filter}-row-timeout.txt"),
                &pane,
            )?;
            tracing::warn!(
                "timed out waiting for filter '{filter}' row in Agent Selection; pane: {}",
                artifact_path_with_size(&path)
            );
            return Ok(None);
        }

        harness
            .send_key_sequence("Up")
            .context("navigate Agent Selection upwards while seeking filter row")?;
        sleep(POLL_INTERVAL).await;
    }
}

fn find_visible_filter_rows(screen: &str, filter_lc: &str) -> Vec<FilterRowControls> {
    screen
        .lines()
        .enumerate()
        .filter_map(|(idx, line)| {
            if !line.to_ascii_lowercase().contains(filter_lc) {
                return None;
            }
            let (count, minus_col, plus_col) = parse_selector_count_with_controls(line)?;
            let row = u16::try_from(idx + 1).ok()?;
            Some(FilterRowControls {
                row,
                minus_col: u16::try_from(minus_col).ok()?,
                plus_col: u16::try_from(plus_col).ok()?,
                count,
                line_text: line.to_string(),
            })
        })
        .collect()
}

fn choose_preferred_row_for_filter(
    rows: &[FilterRowControls],
    filter_lc: &str,
) -> Option<FilterRowControls> {
    rows.iter().max_by_key(|row| filter_match_score(row, filter_lc)).cloned()
}

fn filter_match_score(row: &FilterRowControls, filter_lc: &str) -> i32 {
    let lower = row.line_text.to_ascii_lowercase();
    let mut score = 0_i32;

    if contains_word(&lower, filter_lc) {
        score += 100;
    }
    if lower.trim_start().starts_with(filter_lc) {
        score += 40;
    }
    if lower.contains(filter_lc) {
        score += 20;
    }
    // "gpt" appears in both codex and non-codex labels; prefer non-codex when available.
    if filter_lc == "gpt" && lower.contains("codex") {
        score -= 80;
    }
    score -= i32::try_from(lower.len() / 8).unwrap_or(0);
    score -= i32::from(row.row / 10);
    score
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    haystack.match_indices(needle).any(|(idx, _)| {
        let prev = haystack[..idx].chars().next_back();
        let next = haystack[idx + needle.len()..].chars().next();
        let prev_is_word = prev.is_some_and(|c| c.is_ascii_alphanumeric());
        let next_is_word = next.is_some_and(|c| c.is_ascii_alphanumeric());
        !prev_is_word && !next_is_word
    })
}

async fn wait_for_filter_total_count(
    harness: &LiveDashboardHarness,
    filter: &str,
    count: usize,
    artifact_dir: &Path,
) -> Result<()> {
    let start = Instant::now();
    let filter_lc = filter.to_ascii_lowercase();

    loop {
        let pane = harness
            .capture_pane()
            .context("capture pane while confirming filtered agent count")?;
        let rows = find_visible_filter_rows(&pane, &filter_lc);
        let observed_total = selector_rows_total_count(&rows);
        if observed_total == count {
            return Ok(());
        }

        if start.elapsed() > AGENT_CATALOG_TIMEOUT {
            let path = write_artifact_text(
                artifact_dir,
                &format!("agent-selection-filter-{filter}-count-timeout.txt"),
                &pane,
            )?;
            bail!(
                "timed out waiting for filter '{filter}' to show total count={count} (observed={observed_total}); pane: {}",
                artifact_path_with_size(&path)
            );
        }

        sleep(POLL_INTERVAL).await;
    }
}

fn selector_rows_total_count(rows: &[FilterRowControls]) -> usize {
    rows.iter().map(|row| row.count).sum()
}

fn parse_selector_count_with_controls(line: &str) -> Option<(usize, usize, usize)> {
    let plus_idx = line.rfind('+')?;
    let before_plus = &line[..plus_idx];
    let minus_idx = before_plus.rfind('-')?;
    let count_str = &before_plus[minus_idx + 1..];
    let count = count_str.trim().parse::<usize>().ok()?;
    let minus_col = line[..minus_idx].chars().count() + 1;
    let plus_col = line[..plus_idx].chars().count() + 1;
    Some((count, minus_col, plus_col))
}

async fn ensure_agent_selection_closed(harness: &LiveDashboardHarness) -> Result<()> {
    if is_agent_selection_modal_open(harness)? {
        harness
            .send_key_sequence(TMUX_KEY_ESCAPE)
            .context("dismiss Agent Selection modal before focusing draft textarea")?;
        let _ = harness
            .wait_for_text_absent("Agent Selection", MODAL_TIMEOUT)
            .await
            .context("wait for Agent Selection modal to close")?;
    }
    Ok(())
}

fn is_agent_selection_modal_open(harness: &LiveDashboardHarness) -> Result<bool> {
    Ok(harness
        .capture_pane()
        .context("capture pane while checking Agent Selection modal state")?
        .contains("Agent Selection"))
}

fn click_modal_cell(harness: &LiveDashboardHarness, col: u16, row: u16) -> Result<()> {
    harness
        .send_keys_literal(&sgr_left_click_sequence(col, row))
        .with_context(|| format!("click modal cell at {col},{row}"))
}

async fn paste_prompt_into_draft(
    harness: &LiveDashboardHarness,
    prompt: &str,
    artifact_dir: &Path,
) -> Result<()> {
    let probe = prompt_probe_fragment(prompt);
    for _ in 0..PROMPT_PASTE_ATTEMPTS {
        ensure_agent_selection_closed(harness).await?;
        focus_draft_textarea(harness).await?;

        harness.paste_text(prompt).context("paste prompt into dashboard draft")?;
        sleep(KEY_SETTLE_DELAY).await;

        let pane = harness.capture_pane().context("capture pane after prompt paste attempt")?;
        if !pane.contains("Agent Selection") && contains_case_insensitive(&pane, &probe) {
            return Ok(());
        }

        for _ in 0..6 {
            harness
                .send_key_sequence("BTab")
                .context("Shift+Tab while recovering draft focus after failed paste attempt")?;
        }
        sleep(Duration::from_millis(80)).await;
    }

    let pane = harness.capture_pane().unwrap_or_else(|_| "<pane unavailable>".to_string());
    let path = write_artifact_text(artifact_dir, "prompt-paste-focus-failure.txt", &pane)?;
    bail!(
        "failed to confirm prompt text appeared in draft textarea after {} attempts; pane: {}",
        PROMPT_PASTE_ATTEMPTS,
        artifact_path_with_size(&path)
    );
}

fn prompt_probe_fragment(prompt: &str) -> String {
    let first_non_empty = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or(prompt.trim());
    first_non_empty.chars().take(48).collect()
}

fn contains_case_insensitive(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    haystack.to_ascii_lowercase().contains(&needle.to_ascii_lowercase())
}

async fn wait_for_windows_after_launch(
    harness: &LiveDashboardHarness,
    agent_tmux_socket: &str,
    expected_agents: usize,
    requested_filters: &[&str],
    timeout: Duration,
    artifact_dir: &Path,
) -> Result<LaunchWindows> {
    const AGENT_TMUX_SESSION: &str = "ah";
    let start = Instant::now();
    loop {
        let panes = list_external_tmux_panes(agent_tmux_socket, AGENT_TMUX_SESSION)?;
        let mut agent_targets = infer_agent_targets_from_external_panes(&panes);
        let mut preferred_targets =
            infer_agent_targets_from_external_panes_for_filters(&panes, requested_filters);
        if preferred_targets.len() >= expected_agents {
            preferred_targets.truncate(expected_agents);
            agent_targets = preferred_targets;
        }
        if agent_targets.len() >= expected_agents {
            agent_targets.truncate(expected_agents);
            return Ok(LaunchWindows {
                dashboard_target: PaneTarget { window: 0, pane: 0 },
                agent_targets,
                agent_tmux_socket: agent_tmux_socket.to_string(),
                agent_tmux_session: AGENT_TMUX_SESSION.to_string(),
            });
        }

        if start.elapsed() > timeout {
            let windows_snapshot =
                list_external_tmux_windows(agent_tmux_socket, AGENT_TMUX_SESSION)
                    .unwrap_or_default();
            let panes_snapshot =
                list_external_tmux_panes(agent_tmux_socket, AGENT_TMUX_SESSION).unwrap_or_default();
            let pane = harness.capture_pane().unwrap_or_else(|_| "<pane unavailable>".to_string());
            let history = harness
                .capture_pane_history(HISTORY_START_LINE)
                .unwrap_or_else(|_| "<history unavailable>".to_string());
            let diag = format!(
                "expected_agents={expected_agents}\nagent_tmux_socket={agent_tmux_socket}\nagent_tmux_session={AGENT_TMUX_SESSION}\nobserved_windows={windows_snapshot:?}\nobserved_panes={panes_snapshot:?}\n\nDASHBOARD_PANE:\n{pane}\n\nDASHBOARD_HISTORY:\n{history}\n"
            );
            let diag_path =
                write_artifact_text(artifact_dir, "window-launch-timeout-diagnostics.txt", &diag)?;
            bail!(
                "timed out waiting for {expected_agents} agent panes after launch (timeout: {:?}); diagnostics: {}",
                timeout,
                artifact_path_with_size(&diag_path)
            );
        }

        sleep(POLL_INTERVAL).await;
    }
}

#[derive(Debug, Clone)]
struct ExternalTmuxPane {
    window_index: usize,
    pane_index: usize,
    pane_start_command: String,
    pane_current_command: String,
}

fn infer_agent_targets_from_external_panes(panes: &[ExternalTmuxPane]) -> Vec<PaneTarget> {
    let mut targets: Vec<PaneTarget> = panes
        .iter()
        .filter(|pane| {
            pane.pane_start_command.contains("ah agent record")
                || (pane.pane_start_command.contains("ah agent start")
                    && pane.pane_start_command.contains("--session-id"))
                || pane.pane_current_command == "ah"
        })
        .map(|pane| PaneTarget {
            window: pane.window_index,
            pane: pane.pane_index,
        })
        .collect();
    targets.sort_unstable_by_key(|target| (target.window, target.pane));
    targets.dedup();
    targets
}

fn infer_agent_targets_from_external_panes_for_filters(
    panes: &[ExternalTmuxPane],
    requested_filters: &[&str],
) -> Vec<PaneTarget> {
    if requested_filters.is_empty() {
        return Vec::new();
    }

    let requested_filters: Vec<String> = requested_filters
        .iter()
        .map(|filter| filter.trim().to_ascii_lowercase())
        .filter(|filter| !filter.is_empty())
        .collect();
    if requested_filters.is_empty() {
        return Vec::new();
    }

    let mut targets: Vec<PaneTarget> = panes
        .iter()
        .filter(|pane| {
            let start_command = pane.pane_start_command.to_ascii_lowercase();
            requested_filters
                .iter()
                .any(|filter| start_command.contains(&format!("--agent {filter}")))
        })
        .map(|pane| PaneTarget {
            window: pane.window_index,
            pane: pane.pane_index,
        })
        .collect();

    targets.sort_unstable_by_key(|target| (target.window, target.pane));
    targets.dedup();
    targets
}

fn list_external_tmux_windows(socket: &str, session: &str) -> Result<Vec<String>> {
    let output = tmux_socket_output(socket, &["list-windows", "-t", session])?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        if stderr.contains("can't find session") {
            return Ok(Vec::new());
        }
        bail!(
            "tmux -L {socket} list-windows -t {session} failed: {}",
            stderr.trim()
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout.lines().map(|line| line.to_string()).collect())
}

fn list_external_tmux_panes(socket: &str, session: &str) -> Result<Vec<ExternalTmuxPane>> {
    let output = tmux_socket_output(
        socket,
        &[
            "list-panes",
            "-a",
            "-t",
            session,
            "-F",
            "#{session_name}\t#{window_index}\t#{pane_index}\t#{pane_start_command}\t#{pane_current_command}",
        ],
    )?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        if stderr.contains("can't find session") {
            return Ok(Vec::new());
        }
        bail!(
            "tmux -L {socket} list-panes -t {session} failed: {}",
            stderr.trim()
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut panes = Vec::new();
    for line in stdout.lines() {
        let mut parts = line.splitn(5, '\t');
        let Some(session_name) = parts.next() else {
            continue;
        };
        if session_name != session {
            continue;
        }
        let Some(window_index) = parts.next() else {
            continue;
        };
        let Some(pane_index) = parts.next() else {
            continue;
        };
        let pane_start_command = parts.next().unwrap_or("").to_string();
        let pane_current_command = parts.next().unwrap_or("").to_string();

        let Ok(window_index) = window_index.parse::<usize>() else {
            continue;
        };
        let Ok(pane_index) = pane_index.parse::<usize>() else {
            continue;
        };

        panes.push(ExternalTmuxPane {
            window_index,
            pane_index,
            pane_start_command,
            pane_current_command,
        });
    }
    Ok(panes)
}

async fn wait_for_any_text(
    harness: &LiveDashboardHarness,
    needles: &[&str],
    timeout: Duration,
) -> Result<String> {
    let start = Instant::now();
    loop {
        let content =
            harness.capture_pane().context("capture pane while waiting for modal text")?;
        if needles.iter().any(|needle| content.contains(needle)) {
            return Ok(content);
        }
        if start.elapsed() > timeout {
            let _ = std::fs::write(harness.log_path(), &content);
            bail!(
                "timed out waiting for any modal marker {:?} after {:?} (harness log: {})",
                needles,
                timeout,
                harness.log_path().display()
            );
        }
        sleep(POLL_INTERVAL).await;
    }
}

fn sgr_left_click_sequence(col: u16, row: u16) -> String {
    format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m")
}

/// Render `path (N bytes)` for failure diagnostics.
pub fn artifact_path_with_size(path: &Path) -> String {
    match std::fs::metadata(path) {
        Ok(meta) => format!("{} ({} bytes)", path.display(), meta.len()),
        Err(_) => path.display().to_string(),
    }
}
