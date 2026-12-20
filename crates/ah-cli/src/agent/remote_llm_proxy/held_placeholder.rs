// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device side of a login the remote proxy holds
//! (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § What the device's agent sees, decisions
//! Q20 and Q27).
//!
//! When the capture session selects an account whose login the proxy host
//! holds (a Codex ChatGPT or `grok login` OIDC login), the proxy's `201`
//! answer carries a `placeholder` descriptor. The launch then differs from an
//! ordinary remote-mode launch in three ways:
//!
//! 1. The agent adapter is given **no** API key, not even the placeholder one
//!    ([`held_login_config`]): Codex prefers `CODEX_API_KEY` /
//!    `OPENAI_API_KEY` over `auth.json`, and an API-key placeholder would put
//!    it in API-key mode against `api.openai.com` instead of ChatGPT mode
//!    against the ChatGPT backend the held login is for.
//! 2. A **session-scoped** configuration directory is made for the agent
//!    ([`write_placeholder_home`]) and the agent's configuration variable
//!    (`CODEX_HOME`, `GROK_HOME`) points at it. It holds the placeholder login
//!    in the agent's own format and a symbolic link to every other entry of
//!    the directory the adapter prepared, so the agent's settings, skills and
//!    session history are the usual ones. The persistent AH-managed home is
//!    never written: its login lineage belongs to the device's own non-remote
//!    launches, and a placeholder there would be re-imported.
//! 3. Every credential variable is **removed** from the agent's environment
//!    ([`held_login_environment_removals`]) instead of being set to the
//!    placeholder.
//!
//! agy's Google login (decision Q32) is not held, but the proxy serves and
//! refreshes it, so the device's agy runs the same way with a placeholder
//! `StoredToken`. agy reads its login from `antigravity-oauth-token` in its
//! app data directory, `$HOME/.gemini/<--app_data_dir, else
//! antigravity-cli>`, whatever `GEMINI_DIR` says (observed with agy 1.2.3 to
//! 1.4.7), so for agy the session-scoped directory is a whole `HOME`
//! ([`write_placeholder_home`]): it links every entry of the prepared home
//! except the token files of every app data directory the launch's
//! arguments may select (decision Q58), which hold the placeholder, and
//! agy's keyring-unavailable markers, which are fresh, so agy reads neither
//! the managed home's login nor the OS keyring.
//!
//! Gemini CLI's Google login (decision Q48) is served the same way. Gemini
//! CLI reads its login from `oauth_creds.json` and its auth type from
//! `settings.json`, both in `.gemini` of `GEMINI_CLI_HOME` (else `HOME`), so
//! its session-scoped directory is a whole `HOME` too
//! ([`write_gemini_placeholder_home`]): every entry of the prepared home is
//! linked except `.gemini`, which links every entry except the login, the
//! cached account and the settings; the login is the placeholder, the
//! settings a copy of the prepared ones selecting the Google login, and the
//! cached account absent (it belongs to the device's own login).
//!
//! The placeholder carries no secret: its refresh token is
//! `ah-proxy-managed`, which the proxy answers itself on the intercepted
//! token endpoint hosts, and its tokens are unsigned JWT-shaped placeholders a
//! year from expiry, so the agent never refreshes proactively.

use std::path::{Path, PathBuf};

use ah_agents::AgentLaunchConfig;
use ah_agents::llm_credentials::AGENT_CREDENTIAL_ENV_VARS;
use ah_credentials::held_placeholder::PlaceholderDescriptor;
use ah_domain_types::AgentSoftware;
use anyhow::Context as _;

/// The session-scoped configuration directory of an agent whose login the
/// proxy holds (or, for agy, refreshes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlaceholderHome {
    /// The directory.
    pub(crate) dir: PathBuf,
    /// The variables the agent's environment gets: its configuration
    /// variable (`CODEX_HOME`, `GROK_HOME`) pointing at [`Self::dir`]; for
    /// agy `HOME`, `USERPROFILE` and `GEMINI_DIR`.
    pub(crate) vars: Vec<(&'static str, PathBuf)>,
}

/// Test seam: the lifetime, in seconds, of the placeholder tokens instead of
/// a year. The real-binary checks set it below an agent's refresh window to
/// drive the agent's own refresh of its placeholder (which the proxy
/// answers); it is not a setting. It can only shorten the lifetime: a value
/// that is not a positive number of seconds below
/// [`ah_credentials::held_placeholder::PLACEHOLDER_LIFETIME`] is ignored. The
/// placeholder carries no secret either way, so a shorter one only makes the
/// agent refresh through the proxy sooner.
pub(crate) const PLACEHOLDER_LIFETIME_TEST_ENV: &str = "_AH_TEST_HELD_PLACEHOLDER_LIFETIME_SECS";

/// [`PLACEHOLDER_LIFETIME_TEST_ENV`], when set to a positive number of seconds
/// shorter than the production lifetime.
fn placeholder_lifetime_override() -> Option<std::time::Duration> {
    parse_placeholder_lifetime_override(&std::env::var(PLACEHOLDER_LIFETIME_TEST_ENV).ok()?)
}

/// Parse a [`PLACEHOLDER_LIFETIME_TEST_ENV`] value (see there).
fn parse_placeholder_lifetime_override(value: &str) -> Option<std::time::Duration> {
    let production = ah_credentials::held_placeholder::PLACEHOLDER_LIFETIME.as_secs();
    value
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|seconds| *seconds > 0 && *seconds < production)
        .map(std::time::Duration::from_secs)
}

/// The agent's configuration-directory variable and its default directory
/// under `HOME`, for the agents a login can be held for.
fn config_dir_of(agent: AgentSoftware) -> Option<(&'static str, &'static str)> {
    match agent {
        AgentSoftware::Codex => Some(("CODEX_HOME", ".codex")),
        AgentSoftware::Grok => Some(("GROK_HOME", ".grok")),
        // Claude Code reads its login from `.credentials.json` of its
        // secure-storage directory, which `CLAUDE_SECURESTORAGE_CONFIG_DIR`
        // moves without moving the rest of its configuration (`~/.claude`,
        // `.claude.json`, its session transcripts); Claude Code 2.1.146 and
        // later honour it. On macOS the variable also names the Keychain item
        // Claude Code tries first (`Claude Code-credentials-<hash of the
        // directory>`), which no other login uses, so it falls back to the
        // file (decision Q40). The directory is per placeholder shape, not
        // per session, so that item is one item (decision Q43).
        AgentSoftware::Claude => Some((CLAUDE_SECURE_STORAGE_DIR_ENV, ".claude")),
        _ => None,
    }
}

// Claude Code's secure-storage directory variable.
use ah_agents::claude::CLAUDE_SECURE_STORAGE_DIR_ENV;

/// The variables a Claude Code held-login launch removes besides the
/// credential variables: each would take Claude Code's login or its refresh
/// elsewhere than the placeholder and `platform.claude.com` (another OAuth
/// server, client, scope set, a refresh token or a token handed over on a
/// file descriptor; Claude Code 2.1.300).
const CLAUDE_HELD_LOGIN_REMOVALS: &[&str] = &[
    "CLAUDE_CODE_CUSTOM_OAUTH_URL",
    "CLAUDE_CODE_OAUTH_CLIENT_ID",
    "CLAUDE_CODE_OAUTH_SCOPES",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
];

/// agy's login stack token file, relative to `HOME` (older releases read it;
/// `specs/3rd-Party-Agents/AntiGravity.md` § Where `agy` keeps its login).
const AGY_JETSKI_TOKEN_FILE: &str = "jetski-standalone-oauth-token";

/// agy's state file in an app data directory (agy 1.5.18): among other
/// things, the onboarding steps the user has finished.
const AGY_STATE_FILE: &str = "jetski_state.pbtxt";

/// agy's settings file in an app data directory.
const AGY_SETTINGS_FILE: &str = "settings.json";

/// agy's onboarding cache in an app data directory's `cache`.
const AGY_ONBOARDING_FILE: &str = "onboarding.json";

/// The state file a held-login agy home is seeded with: every onboarding
/// step finished, so agy opens no first-run dialog (whose data-sharing
/// consent is pre-ticked yes), and nothing else: no installation id, no
/// account (`specs/Remote-LLM-Proxy-Google-Logins.md`, agy's session-scoped
/// home).
const AGY_SEEDED_STATE: &str = "post_onboarding: {
  completed_steps: POST_ONBOARDING_STEP_TYPE_MANAGER_WELCOME
  completed_steps: POST_ONBOARDING_STEP_TYPE_USAGE_MODE
  completed_steps: POST_ONBOARDING_STEP_TYPE_AGENT_CONFIGURATION
  completed_steps: POST_ONBOARDING_STEP_TYPE_ADD_WORKSPACE
}
";

/// The onboarding cache a held-login agy home is seeded with, as Agent
/// Harbor seeds a home it owns (`ah_agents::antigravity`).
const AGY_SEEDED_ONBOARDING: &str = r#"{
  "consumerOnboardingComplete": true,
  "enterpriseOnboardingComplete": false,
  "onboardingComplete": true
}
"#;

/// The settings of a held-login agy home's app data directory: telemetry
/// (agy's usage-data sharing) off. The prepared directory's own settings
/// (`source`) are kept only when the prepared home is one Agent Harbor owns
/// (`owned`), which holds the launch's non-interactive settings; the
/// device's own home's settings are never copied.
fn agy_session_settings(source: &Path, owned: bool) -> anyhow::Result<Vec<u8>> {
    let mut settings = owned
        .then(|| std::fs::read(source).ok())
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    if let Some(settings) = settings.as_object_mut() {
        settings.insert(
            "enableTelemetry".to_string(),
            serde_json::Value::Bool(false),
        );
    }
    serde_json::to_vec_pretty(&settings).context("serialise the session's agy settings")
}

/// The environment of a device's OpenCode running with `descriptor`, at
/// `now`: `OPENCODE_AUTH_CONTENT` holding the placeholder in OpenCode's
/// `auth.json` layout
/// ([`PlaceholderDescriptor::opencode_auth_content_expiring`];
/// `specs/Remote-LLM-Proxy-Coverage.md` G5). OpenCode reads its logins from
/// that variable instead of `auth.json`, so nothing is written to the
/// agent's home, and the device's own OpenCode logins there are not read.
/// Fails when the descriptor does not serve OpenCode.
pub(crate) fn opencode_placeholder_env(
    descriptor: &PlaceholderDescriptor,
    now: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<Vec<(&'static str, String)>> {
    descriptor.validate_for(AgentSoftware::Opencode).context(
        "the remote LLM proxy described a login OpenCode cannot use; the launch is refused",
    )?;
    let lifetime = placeholder_lifetime_override()
        .unwrap_or(ah_credentials::held_placeholder::PLACEHOLDER_LIFETIME);
    let content = descriptor.opencode_auth_content_expiring(now, lifetime).ok_or_else(|| {
        anyhow::anyhow!(
            "the remote LLM proxy described a {} login, which OpenCode cannot use",
            descriptor.shape()
        )
    })?;
    Ok(vec![(
        ah_credentials::opencode_login::AUTH_CONTENT_ENV,
        content.to_string(),
    )])
}

/// The environment of a device's Claude Code on a static subscription token
/// the proxy presents ([`PlaceholderDescriptor::ClaudeOauthToken`]): the
/// placeholder in `CLAUDE_CODE_OAUTH_TOKEN`. Claude Code 2.1.300 takes that
/// variable as a claude.ai bearer with no refresh token, so it runs in
/// subscription mode (no "API Usage Billing" label, no "claude.ai connectors
/// are disabled because ANTHROPIC_API_KEY or another auth source is set"
/// notice), never refreshes and writes nothing; the proxy replaces the
/// bearer with the account's token. Nothing is written to any home, so a
/// launch with the caller's own HOME leaves the user's `~/.claude` alone.
/// Fails when the descriptor is not that shape.
pub(crate) fn claude_oauth_token_env(
    descriptor: &PlaceholderDescriptor,
) -> anyhow::Result<Vec<(&'static str, String)>> {
    descriptor.validate_for(AgentSoftware::Claude).context(
        "the remote LLM proxy described a login Claude Code cannot use; the launch is refused",
    )?;
    anyhow::ensure!(
        matches!(descriptor, PlaceholderDescriptor::ClaudeOauthToken {}),
        "the remote LLM proxy described a {} login, which Claude Code does not take in its \
         environment",
        descriptor.shape()
    );
    Ok(vec![(
        ah_credentials::login_driver::CLAUDE_SETUP_TOKEN_ENV,
        ah_credentials::held_placeholder::PLACEHOLDER_REFRESH_TOKEN.to_string(),
    )])
}

/// Whether the agent of a session with `descriptor` takes its placeholder
/// login in its environment rather than from a file: OpenCode's
/// `OPENCODE_AUTH_CONTENT`, and Claude Code's `CLAUDE_CODE_OAUTH_TOKEN` on a
/// static subscription token.
pub(crate) fn login_is_environment_only(
    agent: AgentSoftware,
    descriptor: &PlaceholderDescriptor,
) -> bool {
    agent == AgentSoftware::Opencode
        || matches!(descriptor, PlaceholderDescriptor::ClaudeOauthToken {})
}

/// The environment-only placeholder login of `agent` for `descriptor`, at
/// `now` ([`login_is_environment_only`]).
pub(crate) fn placeholder_login_env(
    agent: AgentSoftware,
    descriptor: &PlaceholderDescriptor,
    now: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<Vec<(&'static str, String)>> {
    match agent {
        AgentSoftware::Opencode => opencode_placeholder_env(descriptor, now),
        _ => claude_oauth_token_env(descriptor),
    }
}

/// The placeholder login a devcontainer or VM guest's `agent` runs with for
/// `descriptor`, at `now` (decision Q65,
/// `specs/Remote-LLM-Proxy-Launch.md` § Devcontainer and VM guests): the
/// login file's path relative to the guest agent's home and its contents.
///
/// The guest agent's home is fresh, so the placeholder goes where the agent
/// reads its login by default (`.codex/auth.json`, `.grok/auth.json`,
/// `.claude/.credentials.json`); no session-scoped directory is needed. Only
/// Codex's ChatGPT, grok's OIDC and Claude Code's claude.ai logins have such
/// a single-file form; every other login fails here and the guest launch is
/// refused.
pub(crate) fn guest_login_file(
    agent: AgentSoftware,
    descriptor: &PlaceholderDescriptor,
    now: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<(String, Vec<u8>)> {
    descriptor.validate_for(agent).context(
        "the remote LLM proxy described a held login this agent cannot use; the launch is \
         refused",
    )?;
    let single_file = matches!(
        (agent, descriptor),
        (
            AgentSoftware::Codex,
            PlaceholderDescriptor::CodexChatgpt { .. }
        ) | (AgentSoftware::Grok, PlaceholderDescriptor::GrokOidc { .. })
            | (
                AgentSoftware::Claude,
                PlaceholderDescriptor::ClaudeAiOauth { .. }
            )
    );
    let (_, default_dir) = config_dir_of(agent).filter(|_| single_file).ok_or_else(|| {
        anyhow::anyhow!(
            "remote LLM proxy mode cannot yet give `{}` its {} placeholder login in a \
             devcontainer or VM guest; the launch is refused rather than sent to the provider \
             directly",
            agent.cli_arg(),
            descriptor.shape()
        )
    })?;
    let login = match placeholder_lifetime_override() {
        Some(lifetime) => descriptor.native_login_expiring(now, lifetime),
        None => descriptor.native_login(now),
    };
    let bytes = serde_json::to_vec_pretty(&login).context("serialise the placeholder login")?;
    Ok((
        format!("{default_dir}/{}", descriptor.native_login_file()),
        bytes,
    ))
}

/// The adapter configuration for a held login: no API key of any kind (not
/// the remote-mode placeholder key either), no credential copying, and no
/// settings-level credential helper (Claude Code's `apiKeyHelper` outranks
/// its stored login; decision Q44), so the agent starts from the placeholder
/// login alone.
pub(crate) fn held_login_config(mut config: AgentLaunchConfig) -> AgentLaunchConfig {
    config.api_key = None;
    config.api_key_is_placeholder = false;
    config.copy_credentials(false).credential_helpers_disabled(true)
}

/// The variables a held-login launch of `agent` removes from the agent's
/// environment: every provider credential the operator may have exported, so
/// nothing outranks the placeholder login (Codex reads `CODEX_API_KEY`
/// before `auth.json`; Claude Code prefers `ANTHROPIC_API_KEY`,
/// `ANTHROPIC_AUTH_TOKEN` and `CLAUDE_CODE_OAUTH_TOKEN` to its login), and
/// for Claude Code the variables that would move its login or its refresh
/// ([`CLAUDE_HELD_LOGIN_REMOVALS`]).
pub(crate) fn held_login_environment_removals(agent: AgentSoftware) -> Vec<&'static str> {
    let mut removals = AGENT_CREDENTIAL_ENV_VARS.to_vec();
    if agent == AgentSoftware::Claude {
        removals.extend(CLAUDE_HELD_LOGIN_REMOVALS);
    }
    removals
}

/// The value of `name` in `command`'s environment as it will be spawned:
/// its own setting, else (unless it removes it) the process environment.
fn command_env(command: &std::process::Command, name: &str) -> Option<std::ffi::OsString> {
    for (key, value) in command.get_envs() {
        if key == name {
            return value.map(std::ffi::OsStr::to_os_string);
        }
    }
    std::env::var_os(name)
}

/// The configuration directory the adapter prepared for `agent` in
/// `prepared`: its `CODEX_HOME` / `GROK_HOME`, else the agent's default
/// under the command's `HOME`.
///
/// Only called from the `#[cfg(unix)]` linking step of
/// [`write_placeholder_home`] (see [`link_entries`]), so it is itself
/// `#[cfg(unix)]`: on other platforms nothing is linked and the function
/// would otherwise be dead code.
#[cfg(unix)]
fn prepared_config_dir(prepared: &std::process::Command, agent: AgentSoftware) -> Option<PathBuf> {
    let (var, default) = config_dir_of(agent)?;
    command_env(prepared, var)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| command_env(prepared, "HOME").map(|home| PathBuf::from(home).join(default)))
}

/// Make the session-scoped configuration directory for `agent` and write
/// the placeholder login described by `descriptor` into it, at `now`.
///
/// The directory (`held-login-<uuid>`, mode `0700`) links every entry of the
/// directory the adapter prepared in `prepared` except the agent's login file
/// and its lock, then holds the placeholder login (mode `0600`). Fails when
/// the descriptor is not for `agent`.
///
/// It is created under the agent's isolated session `HOME` (in
/// `.agent-harbor/held-login/`, next to, never inside, the agent's own
/// configuration directory), because Codex refuses to set up its helper
/// commands (the `apply_patch` alias on `PATH`) for a `CODEX_HOME` under the
/// system temporary directory (`codex-rs/arg0/src/lib.rs`,
/// `prepare_path_entry_for_codex_aliases`), where the relay directory
/// usually is. Directories of earlier sessions there are removed after
/// [`STALE_SESSION_DIR_AGE`]. A launch that runs the agent in the caller's
/// own home uses `out_dir` (the launch's relay directory) instead, so the
/// operator's home gains nothing.
///
/// Claude Code's secure-storage directory is the exception (decision Q43):
/// it is not per session but per placeholder shape
/// ([`claude_secure_storage_dir_name`]), holds nothing but the placeholder
/// `.credentials.json` (nothing is linked into it), and is reused, the
/// placeholder replaced atomically, by every later session with the same
/// descriptor, so that on macOS the Keychain item Claude Code names after it
/// is one item, not one per session.
pub(crate) fn write_placeholder_home(
    prepared: &std::process::Command,
    agent: AgentSoftware,
    descriptor: &PlaceholderDescriptor,
    out_dir: &Path,
    now: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<PlaceholderHome> {
    descriptor.validate_for(agent).context(
        "the remote LLM proxy described a held login this agent cannot use; the launch is \
         refused",
    )?;
    if agent == AgentSoftware::Goose {
        return write_goose_placeholder_home(prepared, descriptor, out_dir, now);
    }
    let login = match placeholder_lifetime_override() {
        Some(lifetime) => descriptor.native_login_expiring(now, lifetime),
        None => descriptor.native_login(now),
    };
    let bytes = serde_json::to_vec_pretty(&login).context("serialise the placeholder login")?;
    if agent == AgentSoftware::AntiGravity {
        return write_agy_placeholder_home(prepared, descriptor, &bytes, out_dir);
    }
    if agent == AgentSoftware::Gemini {
        return write_gemini_placeholder_home(prepared, descriptor, &bytes, out_dir);
    }
    let (var, _) = config_dir_of(agent)
        .ok_or_else(|| anyhow::anyhow!("no login can be held for `{}`", agent.cli_arg()))?;
    let login_file = descriptor.native_login_file();
    let root = session_root(prepared, out_dir);
    if agent == AgentSoftware::Claude {
        let dir = root.join(claude_secure_storage_dir_name(descriptor)?);
        ensure_private_dir(&dir)?;
        replace_private_file(&dir.join(login_file), &bytes)?;
        return Ok(PlaceholderHome {
            vars: vec![(var, dir.clone())],
            dir,
        });
    }
    let dir = root.join(format!("held-login-{}", uuid::Uuid::new_v4().simple()));
    create_private_dir(&dir)?;

    // Codex's and grok's configuration directories hold their settings too.
    #[cfg(unix)]
    if let Some(source) = prepared_config_dir(prepared, agent) {
        link_entries(&source, &dir, |name| name.starts_with(login_file))?;
    }
    #[cfg(not(unix))]
    let _ = prepared;

    write_private_file(&dir.join(login_file), &bytes)?;
    Ok(PlaceholderHome {
        vars: vec![(var, dir.clone())],
        dir,
    })
}

/// The Codex arguments `args` of `prepared`, with the user's hook trust
/// carried into the session-scoped directory `home` (decision Q101).
///
/// Codex keys a hook's trust by the path of the file declaring it
/// (`$CODEX_HOME/hooks.json`, `$CODEX_HOME/config.toml`), and the linked
/// files of `home` are new paths, so without this every hook the user
/// trusted would be "new" and an interactive Codex would open its hooks
/// review at start ([`ah_agents::codex_hook_trust`]). The trust is read by
/// [`carried_codex_hook_trust`] and travels in the session-flags layer;
/// nothing is written.
pub(crate) fn codex_args_with_carried_hook_trust(
    prepared: &std::process::Command,
    home: &PlaceholderHome,
    args: Vec<std::ffi::OsString>,
) -> Vec<std::ffi::OsString> {
    ah_agents::codex_hook_trust::merge_hook_states_into_args(
        args,
        &carried_codex_hook_trust(prepared, home),
    )
}

/// The `CODEX_CONFIG` value for an ACP client whose agent is Codex bridged
/// through `codex-acp` (decision Q96), with the user's hook trust carried
/// into the session-scoped directory `home` (decision Q127), or `None` to
/// leave the variable as `prepared` has it.
///
/// The bridge's command line is the client's own `--acp-agent-cmd`, and the
/// bridge passes none of it to Codex: it starts `codex app-server` and sends
/// the JSON object in `CODEX_CONFIG` with every thread, which Codex applies
/// in the same session-flags layer as a `-c` override. The trust is the one
/// [`codex_args_with_carried_hook_trust`] carries, merged into the value
/// `prepared` sets (the ACP adapter's own carry for an isolated home) or
/// else the one this process inherited, whose entries win
/// ([`ah_agents::codex_hook_trust::merge_hook_states_into_codex_acp_config`]).
pub(crate) fn codex_acp_config_with_carried_hook_trust(
    prepared: &std::process::Command,
    home: &PlaceholderHome,
) -> Option<std::ffi::OsString> {
    let name = ah_agents::codex_hook_trust::CODEX_ACP_CONFIG_ENV;
    let existing = match prepared.get_envs().find(|(key, _)| *key == name) {
        Some((_, value)) => value.map(std::ffi::OsStr::to_os_string),
        None => std::env::var_os(name),
    };
    ah_agents::codex_hook_trust::merge_hook_states_into_codex_acp_config(
        existing.as_deref(),
        &carried_codex_hook_trust(prepared, home),
    )
}

/// The user's Codex hook trust re-keyed onto the session-scoped directory
/// `home` ([`ah_agents::codex_hook_trust::relocated_hook_states`]): the
/// trust recorded for the directory the links point into (the prepared
/// configuration directory) and for the user's own `~/.codex` (whose
/// `config.toml` an isolated session home copies), hashes unchanged.
fn carried_codex_hook_trust(
    prepared: &std::process::Command,
    home: &PlaceholderHome,
) -> toml::Table {
    #[cfg(unix)]
    let origins: Vec<PathBuf> = prepared_config_dir(prepared, AgentSoftware::Codex)
        .into_iter()
        .chain(ah_core::resolve_real_user_home().map(|real| real.join(".codex")))
        .collect();
    // Nothing is linked into the directory on other platforms (see
    // `write_placeholder_home`), so it holds no configuration to re-key.
    #[cfg(not(unix))]
    let origins: Vec<PathBuf> = {
        let _ = prepared;
        Vec::new()
    };
    ah_agents::codex_hook_trust::relocated_hook_states(&home.dir, &origins)
}

/// Goose's variable relocating its configuration, data and state directories
/// to `<root>/config`, `<root>/data` and `<root>/state` (Goose 1.50.1
/// `config/paths.rs`).
pub(crate) const GOOSE_PATH_ROOT_ENV: &str = "GOOSE_PATH_ROOT";

/// [`write_placeholder_home`] for Goose on a held ChatGPT or SuperGrok login
/// (decision Q57): a session-scoped `GOOSE_PATH_ROOT` whose `config`
/// directory links every entry of the configuration directory the adapter
/// prepared except the logins of Goose's `chatgpt_codex` and `xai_oauth`
/// providers, and holds the placeholder `tokens.json` of the login's
/// provider; `data` and `state` link the prepared data and state
/// directories, so Goose's sessions and logs stay where they were.
fn write_goose_placeholder_home(
    prepared: &std::process::Command,
    descriptor: &PlaceholderDescriptor,
    out_dir: &Path,
    now: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<PlaceholderHome> {
    let lifetime = placeholder_lifetime_override()
        .unwrap_or(ah_credentials::held_placeholder::PLACEHOLDER_LIFETIME);
    let (provider, tokens) = descriptor.goose_tokens_expiring(now, lifetime).ok_or_else(|| {
        anyhow::anyhow!(
            "the remote LLM proxy described a {} login, which Goose cannot use",
            descriptor.shape()
        )
    })?;
    let bytes = serde_json::to_vec_pretty(&tokens).context("serialise the placeholder login")?;
    #[cfg(unix)]
    let home = command_env(prepared, "HOME").filter(|home| !home.is_empty()).map(PathBuf::from);
    #[cfg(unix)]
    let xdg = |name: &str, default: &str| {
        command_env(prepared, name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .or_else(|| home.as_ref().map(|home| home.join(default)))
            .map(|dir| dir.join("goose"))
    };
    let root = session_root(prepared, out_dir);
    let dir = root.join(format!("held-login-{}", uuid::Uuid::new_v4().simple()));
    create_private_dir(&dir)?;
    let config = dir.join("config");
    create_private_dir(&config)?;
    #[cfg(unix)]
    {
        if let Some(source) = xdg("XDG_CONFIG_HOME", ".config") {
            link_entries(&source, &config, |name| {
                [
                    ah_credentials::goose_login::CHATGPT_PROVIDER,
                    ah_credentials::goose_login::XAI_PROVIDER,
                ]
                .contains(&name)
            })?;
        }
        for (name, variable, default) in [
            ("data", "XDG_DATA_HOME", ".local/share"),
            ("state", "XDG_STATE_HOME", ".local/state"),
        ] {
            if let Some(source) = xdg(variable, default) {
                std::fs::create_dir_all(&source)
                    .with_context(|| format!("create {}", source.display()))?;
                std::os::unix::fs::symlink(&source, dir.join(name)).with_context(|| {
                    format!("link {} into the session Goose root", source.display())
                })?;
            }
        }
    }
    let provider_dir = config.join(provider);
    create_private_dir(&provider_dir)?;
    write_private_file(
        &provider_dir.join(ah_credentials::goose_login::TOKENS_FILE),
        &bytes,
    )?;
    Ok(PlaceholderHome {
        vars: vec![(GOOSE_PATH_ROOT_ENV, dir.clone())],
        dir,
    })
}

/// The app data directories, relative to `HOME`, that the agy of
/// `prepared` may read its login from: its default
/// ([`ah_agents::antigravity::AGY_STATE_SUBDIR`]) and the directory each
/// `--app_data_dir` among its arguments names (decision Q58). agy reads the
/// last one, but every one is served, so an argument this scan reads
/// differently from agy (an option of a later release that takes a value)
/// can only add a directory, never miss the one agy reads.
///
/// An absolute value is passed over: agy refuses to start with it (`must not
/// be absolute`), so it reads no login there. A value leading out of `HOME`
/// is refused: agy would read its login from outside the session-scoped home,
/// where no placeholder can be written without writing into a directory the
/// session does not own.
fn agy_login_dirs(prepared: &std::process::Command) -> anyhow::Result<Vec<PathBuf>> {
    use ah_agents::antigravity::{AgyAppDataDir, app_data_dir_under_home, app_data_dir_values};
    let args: Vec<&std::ffi::OsStr> = prepared.get_args().collect();
    let mut dirs = vec![PathBuf::from(ah_agents::antigravity::AGY_STATE_SUBDIR)];
    for value in app_data_dir_values(&args) {
        match app_data_dir_under_home(&value) {
            AgyAppDataDir::UnderHome(dir) => {
                if !dirs.contains(&dir) {
                    dirs.push(dir);
                }
            }
            AgyAppDataDir::Absolute => {}
            AgyAppDataDir::OutsideHome => anyhow::bail!(
                "agy's `--app_data_dir {value}` names a directory outside its home; through the \
                 remote LLM proxy agy runs with a placeholder login in a session-scoped home, \
                 which cannot hold it. The launch is refused: name a directory under \
                 ~/.gemini instead (for example `--app_data_dir=antigravity`)"
            ),
        }
    }
    Ok(dirs)
}

/// The directories of agy's session-scoped `HOME` that are rebuilt rather
/// than linked, each with the entries of its counterpart that are not linked
/// into it, for the app data directories `login_dirs` (relative to `HOME`).
///
/// Always: `HOME` itself (its `.gemini` and the session directories'
/// `.agent-harbor` are not linked), `.gemini` (its `cache` and the jetski
/// token file) and `.gemini/cache` (the login stack's marker). For each app
/// data directory: every directory between `HOME` and it (the next directory
/// on the way down), the directory itself (its login file and `cache`) and
/// its `cache` (its marker). A `BTreeMap` orders a directory before those
/// inside it.
fn agy_rebuilt_dirs(
    login_dirs: &[PathBuf],
    login_file: &str,
) -> std::collections::BTreeMap<PathBuf, std::collections::BTreeSet<String>> {
    let marker = ah_agents::antigravity::AGY_KEYRING_UNAVAILABLE_MARKER_NAME;
    let mut rebuilt: std::collections::BTreeMap<PathBuf, std::collections::BTreeSet<String>> =
        std::collections::BTreeMap::new();
    let mut skip = |dir: PathBuf, names: &[&str]| {
        rebuilt
            .entry(dir)
            .or_default()
            .extend(names.iter().map(|name| (*name).to_string()));
    };
    skip(PathBuf::new(), &[".gemini", ".agent-harbor"]);
    skip(PathBuf::from(".gemini"), &["cache", AGY_JETSKI_TOKEN_FILE]);
    skip(PathBuf::from(".gemini/cache"), &[marker]);
    for dir in login_dirs {
        let mut parent = PathBuf::new();
        for component in dir.components() {
            let name = component.as_os_str().to_string_lossy().into_owned();
            skip(parent.clone(), &[name.as_str()]);
            parent.push(&name);
        }
        skip(
            dir.clone(),
            &["cache", login_file, AGY_STATE_FILE, AGY_SETTINGS_FILE],
        );
        skip(dir.join("cache"), &[marker, AGY_ONBOARDING_FILE]);
    }
    rebuilt
}

/// [`write_placeholder_home`] for agy: a session-scoped `HOME` mirroring the
/// prepared one (module documentation). The directories of
/// [`agy_rebuilt_dirs`] are real directories linking every entry of their
/// counterparts except the ones on the way to an app data directory, the
/// token files and the markers; everything else is a link. `login` (the
/// placeholder `StoredToken`) is written to the login file of every app data
/// directory agy may read ([`agy_login_dirs`]: its default, and each
/// `--app_data_dir` among the prepared arguments, decision Q58) and to the
/// jetski token file, and every keyring-unavailable marker is fresh. The
/// prepared home is never written: a login of the device's own in any of
/// those directories is neither linked nor changed.
fn write_agy_placeholder_home(
    prepared: &std::process::Command,
    descriptor: &PlaceholderDescriptor,
    login: &[u8],
    out_dir: &Path,
) -> anyhow::Result<PlaceholderHome> {
    let login_dirs = agy_login_dirs(prepared)?;
    let source_home =
        command_env(prepared, "HOME").filter(|home| !home.is_empty()).map(PathBuf::from);
    let root = session_root(prepared, out_dir);
    let dir = root.join(format!("held-login-{}", uuid::Uuid::new_v4().simple()));
    create_private_dir(&dir)?;
    let cli_login = descriptor.native_login_file();
    for (relative, skipped) in agy_rebuilt_dirs(&login_dirs, cli_login) {
        let target = if relative.as_os_str().is_empty() {
            dir.clone()
        } else {
            let target = dir.join(&relative);
            create_private_dir(&target)?;
            target
        };
        #[cfg(unix)]
        if let Some(source) = &source_home {
            link_entries(&source.join(&relative), &target, |name| {
                skipped
                    .iter()
                    .any(|skip| name == skip.as_str() || name.starts_with(&format!("{skip}.")))
            })?;
        }
        #[cfg(not(unix))]
        let _ = (&source_home, skipped, &target);
    }
    // The source home is the device's own when the launch runs on it; its
    // agy settings are then never copied.
    let owned_source = source_home
        .as_deref()
        .is_some_and(|home| home.is_absolute() && !ah_core::is_callers_own_home(home));
    for login_dir in &login_dirs {
        let app_data = dir.join(login_dir);
        write_private_file(&app_data.join(cli_login), login)?;
        // Its own onboarding state and settings, never links to the prepared
        // ones: a session never writes through to the device's own agy
        // profile, and agy opens no first-run dialog.
        write_private_file(&app_data.join(AGY_STATE_FILE), AGY_SEEDED_STATE.as_bytes())?;
        let prepared_settings =
            source_home.as_deref().map(|home| home.join(login_dir).join(AGY_SETTINGS_FILE));
        write_private_file(
            &app_data.join(AGY_SETTINGS_FILE),
            &agy_session_settings(
                prepared_settings.as_deref().unwrap_or(Path::new("")),
                owned_source && prepared_settings.is_some(),
            )?,
        )?;
        write_private_file(
            &app_data.join("cache").join(AGY_ONBOARDING_FILE),
            AGY_SEEDED_ONBOARDING.as_bytes(),
        )?;
    }
    write_private_file(&dir.join(".gemini").join(AGY_JETSKI_TOKEN_FILE), login)?;
    let markers: std::collections::BTreeSet<PathBuf> = login_dirs
        .iter()
        .map(|login_dir| {
            dir.join(login_dir)
                .join("cache")
                .join(ah_agents::antigravity::AGY_KEYRING_UNAVAILABLE_MARKER_NAME)
        })
        .chain(ah_agents::antigravity::keyring_unavailable_marker_paths(
            &dir,
        ))
        .collect();
    for marker in markers {
        write_private_file(&marker, b"")?;
    }
    Ok(PlaceholderHome {
        vars: vec![
            ("HOME", dir.clone()),
            ("USERPROFILE", dir.clone()),
            ("GEMINI_DIR", dir.join(".gemini")),
        ],
        dir,
    })
}

/// Gemini CLI's cached Google account (`google_accounts.json`): the
/// device's own login's e-mail, which a session on the proxy's login must
/// not inherit.
#[cfg(unix)]
const GEMINI_ACCOUNTS_FILE: &str = "google_accounts.json";

/// Gemini CLI's settings file in `.gemini`.
const GEMINI_SETTINGS_FILE: &str = "settings.json";

/// The prepared Gemini `settings.json` at `source` (an empty object when it
/// is missing or not a JSON object) with `security.auth.selectedType` set to
/// the Google login: Gemini CLI takes the auth type from its settings before
/// its environment, so a session the adapter prepared for an API key (or
/// none) would not read the placeholder login otherwise.
fn gemini_session_settings(source: Option<&Path>) -> anyhow::Result<Vec<u8>> {
    let mut settings = source
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    let security = settings
        .as_object_mut()
        .map(|root| root.entry("security").or_insert_with(|| serde_json::json!({})))
        .filter(|security| security.is_object());
    let Some(security) = security else {
        anyhow::bail!("the prepared Gemini settings' `security` is not an object");
    };
    let auth = security
        .as_object_mut()
        .map(|security| security.entry("auth").or_insert_with(|| serde_json::json!({})));
    match auth.and_then(serde_json::Value::as_object_mut) {
        Some(auth) => {
            auth.insert(
                "selectedType".to_string(),
                serde_json::Value::String(
                    ah_agents::gemini::LOGIN_WITH_GOOGLE_AUTH_TYPE.to_string(),
                ),
            );
        }
        None => anyhow::bail!("the prepared Gemini settings' `security.auth` is not an object"),
    }
    serde_json::to_vec_pretty(&settings).context("serialise the session's Gemini settings")
}

/// [`write_placeholder_home`] for Gemini CLI: a session-scoped `HOME`
/// mirroring the prepared one (module documentation). `.gemini` is a real
/// directory linking every entry of its counterpart except
/// `oauth_creds.json`, `google_accounts.json` and `settings.json`; `login`
/// (the placeholder `oauth_creds.json`) and the session's settings
/// ([`gemini_session_settings`]) are written there. `HOME`, `USERPROFILE`
/// and `GEMINI_CLI_HOME` point at the directory.
fn write_gemini_placeholder_home(
    prepared: &std::process::Command,
    descriptor: &PlaceholderDescriptor,
    login: &[u8],
    out_dir: &Path,
) -> anyhow::Result<PlaceholderHome> {
    let source_home =
        command_env(prepared, "HOME").filter(|home| !home.is_empty()).map(PathBuf::from);
    let root = session_root(prepared, out_dir);
    let dir = root.join(format!("held-login-{}", uuid::Uuid::new_v4().simple()));
    create_private_dir(&dir)?;
    let gemini_dir = dir.join(".gemini");
    create_private_dir(&gemini_dir)?;
    let login_file = descriptor.native_login_file();
    #[cfg(unix)]
    if let Some(source) = &source_home {
        link_entries(source, &dir, |name| {
            name == ".gemini" || name == ".agent-harbor"
        })?;
        let skipped = [login_file, GEMINI_ACCOUNTS_FILE, GEMINI_SETTINGS_FILE];
        link_entries(&source.join(".gemini"), &gemini_dir, |name| {
            skipped
                .iter()
                .any(|skip| name == *skip || name.starts_with(&format!("{skip}.")))
        })?;
    }
    let settings = gemini_session_settings(
        source_home
            .as_ref()
            .map(|home| home.join(".gemini").join(GEMINI_SETTINGS_FILE))
            .as_deref(),
    )?;
    write_private_file(&gemini_dir.join(GEMINI_SETTINGS_FILE), &settings)?;
    write_private_file(&gemini_dir.join(login_file), login)?;
    Ok(PlaceholderHome {
        vars: vec![
            ("HOME", dir.clone()),
            ("USERPROFILE", dir.clone()),
            ("GEMINI_CLI_HOME", dir.clone()),
        ],
        dir,
    })
}

/// How long a session's configuration directory under the agent's session
/// `HOME` is kept before a later launch removes it. It holds no secret (the
/// placeholder login and links), so this only bounds clutter; it is far
/// longer than any session.
pub(crate) const STALE_SESSION_DIR_AGE: std::time::Duration =
    std::time::Duration::from_secs(7 * 24 * 60 * 60);

/// Where the session directories go: `.agent-harbor/held-login/` under the
/// agent's isolated session `HOME` (stale ones there are removed first), else
/// `out_dir` (see [`write_placeholder_home`]).
fn session_root(prepared: &std::process::Command, out_dir: &Path) -> PathBuf {
    let home = command_env(prepared, "HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .filter(|home| home.is_absolute() && !ah_core::is_callers_own_home(home));
    match home {
        Some(home) => {
            let root = home.join(".agent-harbor").join("held-login");
            remove_stale_session_dirs(&root);
            root
        }
        None => out_dir.to_path_buf(),
    }
}

/// Remove the `held-login-*` directories under `root` last modified more
/// than [`STALE_SESSION_DIR_AGE`] ago. Best effort: a failure is logged and
/// the launch goes on. The directories hold links, which are removed, never
/// followed.
fn remove_stale_session_dirs(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry.file_name().to_string_lossy().starts_with("held-login-")
            && entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age > STALE_SESSION_DIR_AGE);
        if stale {
            if let Err(error) = std::fs::remove_dir_all(entry.path()) {
                tracing::debug!(
                    path = %entry.path().display(),
                    %error,
                    "cannot remove a stale held-login session directory"
                );
            }
        }
    }
}

/// Create `dir` (and its parents), owner-only.
fn create_private_dir(dir: &Path) -> anyhow::Result<()> {
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt as _;
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder
    };
    #[cfg(not(unix))]
    let builder = std::fs::DirBuilder::new();
    builder.create(dir).with_context(|| {
        format!(
            "create the session configuration directory {}",
            dir.display()
        )
    })
}

/// Write `bytes` to a new file at `path`, owner-only.
fn write_private_file(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("create the placeholder login {}", path.display()))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .with_context(|| format!("write the placeholder login {}", path.display()))
}

/// Prefix of Claude Code's placeholder secure-storage directories
/// ([`claude_secure_storage_dir_name`]). Unlike the `held-login-*` session
/// directories, they are never removed as stale: they are reused by every
/// later session with the same placeholder.
pub(crate) const CLAUDE_SECURE_STORAGE_DIR_PREFIX: &str = "claude-login-";

/// The name of the secure-storage directory a device's Claude Code runs with
/// for `descriptor`: [`CLAUDE_SECURE_STORAGE_DIR_PREFIX`] and the first 16
/// hex digits of the SHA-256 of the descriptor's JSON.
///
/// The name is **stable** (decision Q43): on macOS Claude Code names the
/// Keychain item it stores a refreshed login in after this directory
/// (`Claude Code-credentials-<hash of the directory>`), so a directory per
/// session would leave one Keychain item behind per session whose Claude
/// Code ever refreshed its placeholder. One directory per descriptor keeps
/// it to one item per placeholder shape. Sessions with the same descriptor
/// share the directory, which is safe: the descriptor (scopes, plan, rate
/// tier) is the whole content of the placeholder apart from its timestamps,
/// it carries no secret and no account name, and every write of the file is
/// an atomic replacement ([`replace_private_file`]).
pub(crate) fn claude_secure_storage_dir_name(
    descriptor: &PlaceholderDescriptor,
) -> anyhow::Result<String> {
    use sha2::Digest as _;
    let canonical =
        serde_json::to_vec(descriptor).context("serialise the placeholder descriptor")?;
    let digest = sha2::Sha256::digest(&canonical);
    Ok(format!(
        "{CLAUDE_SECURE_STORAGE_DIR_PREFIX}{}",
        &hex::encode(digest)[..16]
    ))
}

/// Create `dir` owner-only unless it exists, and check that it is a real
/// directory (not a symbolic link) that only its owner can reach. A
/// directory another launch created concurrently is accepted.
fn ensure_private_dir(dir: &Path) -> anyhow::Result<()> {
    if std::fs::symlink_metadata(dir).is_err() {
        if let Err(error) = create_private_dir(dir) {
            // Another launch may have created it in between.
            if std::fs::symlink_metadata(dir).is_err() {
                return Err(error);
            }
        }
    }
    let metadata =
        std::fs::symlink_metadata(dir).with_context(|| format!("inspect {}", dir.display()))?;
    anyhow::ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "{} is not a directory; the placeholder login is not written through it",
        dir.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        anyhow::ensure!(
            metadata.uid() == nix::unistd::geteuid().as_raw(),
            "{} belongs to another user; the placeholder login is not written there",
            dir.display()
        );
        if metadata.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                .with_context(|| format!("restrict {}", dir.display()))?;
        }
    }
    Ok(())
}

/// Replace the file at `path` with `bytes`, owner-only and atomically: the
/// bytes go to a new temporary file next to it, which is then renamed over
/// `path`, so a concurrent reader (another session's agent sharing the
/// directory) sees the old file or the new one, never a partial one.
fn replace_private_file(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("{} names no file", path.display()))?
        .to_string_lossy()
        .into_owned();
    let temporary = path.with_file_name(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    write_private_file(&temporary, bytes)?;
    std::fs::rename(&temporary, path).map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        anyhow::Error::new(error)
            .context(format!("replace the placeholder login {}", path.display()))
    })
}

/// Link every entry of `source` into `target`, except those `skip` names
/// (the login file and files named after it: its lock, a retired copy). A
/// missing `source` links nothing.
#[cfg(unix)]
fn link_entries(source: &Path, target: &Path, skip: impl Fn(&str) -> bool) -> anyhow::Result<()> {
    let entries = match std::fs::read_dir(source) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("read {}", source.display()));
        }
    };
    for entry in entries {
        let entry = entry.with_context(|| format!("read {}", source.display()))?;
        let name = entry.file_name();
        if skip(&name.to_string_lossy()) {
            continue;
        }
        std::os::unix::fs::symlink(entry.path(), target.join(&name)).with_context(|| {
            format!(
                "link {} into the session configuration directory",
                entry.path().display()
            )
        })?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    //! No mocks: real directories and the real placeholder format.

    use super::*;
    use ah_credentials::held_placeholder::{PLACEHOLDER_REFRESH_TOKEN, is_placeholder_login};
    use std::os::unix::fs::PermissionsExt as _;

    fn now() -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn codex_placeholder_home_links_the_prepared_home_but_never_its_login() {
        let temp = tempfile::tempdir().expect("tempdir");
        let managed = temp.path().join("managed/.codex");
        std::fs::create_dir_all(managed.join("sessions")).expect("sessions");
        std::fs::write(managed.join("config.toml"), "model = \"x\"\n").expect("config");
        // A login of the device's own non-remote launches: never linked.
        std::fs::write(
            managed.join("auth.json"),
            "{\"tokens\":{\"refresh_token\":\"own\"}}",
        )
        .expect("own login");
        let mut prepared = std::process::Command::new("codex");
        prepared.env("CODEX_HOME", &managed);
        let descriptor = PlaceholderDescriptor::CodexChatgpt {
            account_id: Some("workspace-1".into()),
            plan_type: Some("plus".into()),
        };
        let out = temp.path().join("out");
        let home =
            write_placeholder_home(&prepared, AgentSoftware::Codex, &descriptor, &out, now())
                .expect("placeholder home");
        assert_eq!(home.vars, vec![("CODEX_HOME", home.dir.clone())]);
        assert!(home.dir.starts_with(&out));
        assert_eq!(
            std::fs::metadata(&home.dir).expect("dir").permissions().mode() & 0o777,
            0o700
        );
        let login_path = home.dir.join("auth.json");
        assert!(!std::fs::symlink_metadata(&login_path).expect("login").is_symlink());
        assert_eq!(
            std::fs::metadata(&login_path).expect("login").permissions().mode() & 0o777,
            0o600
        );
        let login: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&login_path).expect("read")).expect("json");
        assert!(is_placeholder_login(AgentSoftware::Codex, &login));
        assert_eq!(login["tokens"]["refresh_token"], PLACEHOLDER_REFRESH_TOKEN);
        for linked in ["config.toml", "sessions"] {
            let target = std::fs::read_link(home.dir.join(linked)).expect("link");
            assert_eq!(target, managed.join(linked));
        }
        // The device's own login is untouched.
        assert!(std::fs::read_to_string(managed.join("auth.json")).expect("own").contains("own"));
        // A second launch gets its own directory.
        let second =
            write_placeholder_home(&prepared, AgentSoftware::Codex, &descriptor, &out, now())
                .expect("second");
        assert_ne!(second.dir, home.dir);
    }

    /// Decision Q57: a Goose session on a held ChatGPT login gets a
    /// session-scoped `GOOSE_PATH_ROOT` whose `config` links the prepared
    /// Goose configuration but never Goose's own `chatgpt_codex` or
    /// `xai_oauth` logins, holds the placeholder `tokens.json` (mode `0600`),
    /// and whose `data` and `state` are the prepared directories.
    #[test]
    #[serial_test::parallel(env)]
    fn goose_placeholder_root_holds_the_placeholder_and_never_the_own_logins() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home_dir = temp.path().join("home");
        let config = home_dir.join(".config/goose");
        std::fs::create_dir_all(config.join("chatgpt_codex")).expect("own login dir");
        std::fs::write(config.join("config.yaml"), "GOOSE_MODE: auto\n").expect("config");
        std::fs::write(
            config.join("chatgpt_codex/tokens.json"),
            "{\"refresh_token\":\"own\"}",
        )
        .expect("own login");
        let mut prepared = std::process::Command::new("goose");
        prepared
            .env("HOME", &home_dir)
            .env("XDG_CONFIG_HOME", home_dir.join(".config"))
            .env("XDG_DATA_HOME", home_dir.join(".local/share"))
            .env("XDG_STATE_HOME", home_dir.join(".local/state"));
        let descriptor = PlaceholderDescriptor::CodexChatgpt {
            account_id: Some("workspace-1".into()),
            plan_type: None,
        };
        let out = temp.path().join("out");
        let root =
            write_placeholder_home(&prepared, AgentSoftware::Goose, &descriptor, &out, now())
                .expect("goose root");
        assert_eq!(root.vars, vec![(GOOSE_PATH_ROOT_ENV, root.dir.clone())]);
        let tokens_path = root.dir.join("config/chatgpt_codex/tokens.json");
        assert!(!std::fs::symlink_metadata(&tokens_path).expect("tokens").is_symlink());
        assert_eq!(
            std::fs::metadata(&tokens_path).expect("tokens").permissions().mode() & 0o777,
            0o600
        );
        let tokens: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&tokens_path).expect("read")).expect("json");
        assert_eq!(tokens["refresh_token"], PLACEHOLDER_REFRESH_TOKEN);
        assert_eq!(tokens["account_id"], "workspace-1");
        assert!(is_placeholder_login(AgentSoftware::Goose, &tokens));
        assert_eq!(
            std::fs::read_link(root.dir.join("config/config.yaml")).expect("link"),
            config.join("config.yaml")
        );
        for (name, target) in [
            ("data", home_dir.join(".local/share/goose")),
            ("state", home_dir.join(".local/state/goose")),
        ] {
            assert_eq!(
                std::fs::read_link(root.dir.join(name)).expect("link"),
                target
            );
            assert!(target.is_dir());
        }
        // The device's own login is untouched and never linked.
        assert_eq!(
            std::fs::read_to_string(config.join("chatgpt_codex/tokens.json")).expect("own"),
            "{\"refresh_token\":\"own\"}"
        );
        // An xAI login gets its own provider's file; another login none.
        let grok = PlaceholderDescriptor::GrokOidc {
            issuer: "https://auth.x.ai".into(),
            client_id: "client".into(),
        };
        let root = write_placeholder_home(&prepared, AgentSoftware::Goose, &grok, &out, now())
            .expect("xai root");
        assert!(root.dir.join("config/xai_oauth/tokens.json").is_file());
        assert!(
            write_placeholder_home(
                &prepared,
                AgentSoftware::Goose,
                &PlaceholderDescriptor::agy_google(),
                &out,
                now()
            )
            .is_err()
        );
    }

    /// Decision Q48: Gemini CLI's session home links the prepared home and
    /// its `.gemini` (history, extensions) but never the device's own login
    /// or cached account; its login is the placeholder, its settings the
    /// prepared ones with the Google login selected, and `HOME`,
    /// `USERPROFILE` and `GEMINI_CLI_HOME` point at it.
    #[test]
    #[serial_test::parallel(env)]
    fn gemini_placeholder_home_selects_the_google_login_and_never_links_the_own_login() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home_dir = temp.path().join("home");
        let gemini = home_dir.join(".gemini");
        std::fs::create_dir_all(gemini.join("tmp")).expect("gemini tmp");
        std::fs::create_dir_all(home_dir.join(".config")).expect("config");
        std::fs::write(
            gemini.join("settings.json"),
            r#"{"security":{"auth":{"selectedType":"gemini-api-key"}},"general":{"disableAutoUpdate":true}}"#,
        )
        .expect("settings");
        std::fs::write(
            gemini.join("oauth_creds.json"),
            r#"{"refresh_token":"own"}"#,
        )
        .expect("own login");
        std::fs::write(gemini.join("google_accounts.json"), r#"{"active":"own"}"#)
            .expect("own account");
        let mut prepared = std::process::Command::new("gemini");
        prepared.env("HOME", &home_dir);
        let home = write_placeholder_home(
            &prepared,
            AgentSoftware::Gemini,
            &PlaceholderDescriptor::gemini_google(),
            temp.path(),
            now(),
        )
        .expect("placeholder home");
        assert_eq!(
            home.vars,
            vec![
                ("HOME", home.dir.clone()),
                ("USERPROFILE", home.dir.clone()),
                ("GEMINI_CLI_HOME", home.dir.clone()),
            ]
        );
        assert!(home.dir.starts_with(home_dir.join(".agent-harbor/held-login")));
        let session_gemini = home.dir.join(".gemini");
        assert!(!std::fs::symlink_metadata(&session_gemini).expect(".gemini").is_symlink());
        let login: serde_json::Value = serde_json::from_slice(
            &std::fs::read(session_gemini.join("oauth_creds.json")).expect("login"),
        )
        .expect("json");
        assert!(is_placeholder_login(AgentSoftware::Gemini, &login));
        assert_eq!(
            std::fs::metadata(session_gemini.join("oauth_creds.json"))
                .expect("login")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let settings: serde_json::Value = serde_json::from_slice(
            &std::fs::read(session_gemini.join("settings.json")).expect("settings"),
        )
        .expect("json");
        assert_eq!(
            settings["security"]["auth"]["selectedType"],
            "oauth-personal"
        );
        assert_eq!(settings["general"]["disableAutoUpdate"], true);
        assert!(
            std::fs::symlink_metadata(session_gemini.join("google_accounts.json")).is_err(),
            "the device's cached account is not inherited"
        );
        assert_eq!(
            std::fs::read_link(session_gemini.join("tmp")).expect("tmp link"),
            gemini.join("tmp")
        );
        assert_eq!(
            std::fs::read_link(home.dir.join(".config")).expect("config link"),
            home_dir.join(".config")
        );
        // The managed home's own files are untouched.
        assert!(
            std::fs::read_to_string(gemini.join("oauth_creds.json"))
                .expect("own")
                .contains("own")
        );
        assert!(
            std::fs::read_to_string(gemini.join("settings.json"))
                .expect("own settings")
                .contains("gemini-api-key")
        );

        // No prepared settings: the session's select the Google login alone.
        let bare = gemini_session_settings(None).expect("settings");
        let bare: serde_json::Value = serde_json::from_slice(&bare).expect("json");
        assert_eq!(
            bare,
            serde_json::json!({ "security": { "auth": { "selectedType": "oauth-personal" } } })
        );
        // A descriptor for another agent is refused.
        assert!(
            write_placeholder_home(
                &prepared,
                AgentSoftware::Gemini,
                &PlaceholderDescriptor::agy_google(),
                temp.path(),
                now(),
            )
            .is_err()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn grok_placeholder_home_defaults_to_home_and_skips_the_lock() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home_dir = temp.path().join("home");
        std::fs::create_dir_all(home_dir.join(".grok")).expect("grok home");
        std::fs::write(home_dir.join(".grok/auth.json.lock"), "").expect("lock");
        std::fs::write(home_dir.join(".grok/config.toml"), "").expect("config");
        let mut prepared = std::process::Command::new("grok");
        prepared.env("HOME", &home_dir).env_remove("GROK_HOME");
        let descriptor = PlaceholderDescriptor::GrokOidc {
            issuer: "https://auth.x.ai".into(),
            client_id: "fake-client".into(),
        };
        let home = write_placeholder_home(
            &prepared,
            AgentSoftware::Grok,
            &descriptor,
            temp.path(),
            now(),
        )
        .expect("placeholder home");
        assert_eq!(home.vars, vec![("GROK_HOME", home.dir.clone())]);
        // Under the isolated session HOME, never inside `.grok` itself.
        assert!(
            home.dir.starts_with(home_dir.join(".agent-harbor/held-login")),
            "{}",
            home.dir.display()
        );
        assert!(home.dir.join("config.toml").is_symlink());
        assert!(!home.dir.join("auth.json.lock").exists());
        let login: serde_json::Value =
            serde_json::from_slice(&std::fs::read(home.dir.join("auth.json")).expect("read"))
                .expect("json");
        assert!(login.get("https://auth.x.ai::fake-client").is_some());
    }

    /// Decision Q32: agy's placeholder home mirrors the managed home through
    /// links, holds the placeholder in both token files and fresh keyring
    /// markers, and never writes or links the managed home's own login.
    #[test]
    #[serial_test::parallel(env)]
    fn agy_placeholder_home_mirrors_the_managed_home_but_never_its_login() {
        let temp = tempfile::tempdir().expect("tempdir");
        let managed = temp.path().join("managed");
        let cli = managed.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(cli.join("conversations")).expect("conversations");
        std::fs::create_dir_all(cli.join("cache")).expect("cache");
        std::fs::create_dir_all(managed.join(".gemini/cache")).expect("login cache");
        std::fs::create_dir_all(managed.join(".config")).expect("config");
        std::fs::write(cli.join("settings.json"), "{}").expect("settings");
        std::fs::write(cli.join("cache/onboarding.json"), "{}").expect("onboarding");
        // The device's own login and a stale marker: never linked.
        let own = "{\"auth_method\":\"consumer\",\"token\":{\"refresh_token\":\"own\"}}";
        std::fs::write(cli.join("antigravity-oauth-token"), own).expect("own login");
        std::fs::write(managed.join(".gemini/jetski-standalone-oauth-token"), own)
            .expect("own jetski login");
        std::fs::write(
            cli.join("cache")
                .join(ah_agents::antigravity::AGY_KEYRING_UNAVAILABLE_MARKER_NAME),
            "",
        )
        .expect("old marker");
        let mut prepared = std::process::Command::new("agy");
        prepared.env("HOME", &managed).env("GEMINI_DIR", managed.join(".gemini"));
        let home = write_placeholder_home(
            &prepared,
            AgentSoftware::AntiGravity,
            &PlaceholderDescriptor::agy_google(),
            temp.path(),
            now(),
        )
        .expect("placeholder home");
        assert!(home.dir.starts_with(managed.join(".agent-harbor/held-login")));
        assert_eq!(
            home.vars,
            vec![
                ("HOME", home.dir.clone()),
                ("USERPROFILE", home.dir.clone()),
                ("GEMINI_DIR", home.dir.join(".gemini")),
            ]
        );
        let session_cli = home.dir.join(".gemini/antigravity-cli");
        for login_path in [
            session_cli.join("antigravity-oauth-token"),
            home.dir.join(".gemini/jetski-standalone-oauth-token"),
        ] {
            assert!(!std::fs::symlink_metadata(&login_path).expect("login").is_symlink());
            let login: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&login_path).expect("read")).expect("json");
            assert!(is_placeholder_login(AgentSoftware::AntiGravity, &login));
        }
        for marker in ah_agents::antigravity::keyring_unavailable_marker_paths(&home.dir) {
            let metadata = std::fs::symlink_metadata(&marker).expect("marker");
            assert!(!metadata.is_symlink(), "{}", marker.display());
            assert!(metadata.modified().expect("mtime").elapsed().expect("age").as_secs() < 60);
        }
        for linked in [home.dir.join(".config"), session_cli.join("conversations")] {
            assert!(
                std::fs::symlink_metadata(&linked).expect("linked").is_symlink(),
                "{}",
                linked.display()
            );
        }
        // The session home does not contain itself.
        assert!(!home.dir.join(".agent-harbor").exists());
        // The managed home's login is untouched.
        assert_eq!(
            std::fs::read_to_string(cli.join("antigravity-oauth-token")).expect("own"),
            own
        );
    }

    /// A held-login agy home holds its own onboarding state, settings and
    /// onboarding cache, never links to the prepared home's: agy's state file
    /// records every onboarding step finished (so agy shows no first-run
    /// dialog, whose data-sharing consent is pre-ticked yes), the settings
    /// say telemetry off, and nothing of the prepared state file (its
    /// installation id) is copied. The prepared home's files are unchanged.
    #[test]
    #[serial_test::parallel(env)]
    fn agy_placeholder_home_seeds_its_own_onboarding_with_data_sharing_off() {
        let temp = tempfile::tempdir().expect("tempdir");
        let managed = temp.path().join("managed");
        let cli = managed.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(cli.join("cache")).expect("cache");
        std::fs::create_dir_all(managed.join(".gemini/cache")).expect("login cache");
        let prepared_settings = r#"{"toolPermission":"always-proceed","enableTelemetry":true}"#;
        std::fs::write(cli.join("settings.json"), prepared_settings).expect("settings");
        let prepared_state = "installation_uuid: \"fixture-installation\"\n";
        std::fs::write(cli.join("jetski_state.pbtxt"), prepared_state).expect("state");
        std::fs::write(cli.join("cache/onboarding.json"), "{}").expect("onboarding");
        let mut prepared = std::process::Command::new("agy");
        prepared.env("HOME", &managed).env("GEMINI_DIR", managed.join(".gemini"));
        let home = write_placeholder_home(
            &prepared,
            AgentSoftware::AntiGravity,
            &PlaceholderDescriptor::agy_google(),
            temp.path(),
            now(),
        )
        .expect("placeholder home");
        let session_cli = home.dir.join(".gemini/antigravity-cli");
        let own = |path: &Path| {
            let metadata = std::fs::symlink_metadata(path).expect("seeded");
            assert!(
                metadata.is_file() && !metadata.is_symlink(),
                "{}",
                path.display()
            );
            std::fs::read_to_string(path).expect("read")
        };

        let state = own(&session_cli.join("jetski_state.pbtxt"));
        for step in [
            "POST_ONBOARDING_STEP_TYPE_MANAGER_WELCOME",
            "POST_ONBOARDING_STEP_TYPE_USAGE_MODE",
            "POST_ONBOARDING_STEP_TYPE_AGENT_CONFIGURATION",
            "POST_ONBOARDING_STEP_TYPE_ADD_WORKSPACE",
        ] {
            assert!(
                state.contains(&format!("completed_steps: {step}")),
                "{step}: {state}"
            );
        }
        assert!(!state.contains("fixture-installation"), "{state}");

        let settings: serde_json::Value =
            serde_json::from_str(&own(&session_cli.join("settings.json"))).expect("json");
        assert_eq!(
            settings["enableTelemetry"],
            serde_json::json!(false),
            "{settings}"
        );
        assert_eq!(settings["toolPermission"], "always-proceed", "{settings}");

        let onboarding: serde_json::Value =
            serde_json::from_str(&own(&session_cli.join("cache/onboarding.json"))).expect("json");
        assert_eq!(onboarding["onboardingComplete"], serde_json::json!(true));

        assert_eq!(
            std::fs::read_to_string(cli.join("settings.json")).expect("prepared"),
            prepared_settings
        );
        assert_eq!(
            std::fs::read_to_string(cli.join("jetski_state.pbtxt")).expect("prepared"),
            prepared_state
        );
    }

    /// On the device's own home (the launch runs on it), a held-login agy
    /// home copies nothing of the device's agy settings: its settings are
    /// only `enableTelemetry` off, and its state file is the seeded one.
    #[test]
    #[serial_test::serial(env)]
    fn agy_placeholder_home_on_the_devices_own_home_copies_no_settings() {
        let _env = crate::test_env::EnvSnapshot::take();
        let temp = tempfile::tempdir().expect("tempdir");
        let own_home = temp.path().join("own-home");
        let cli = own_home.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(cli.join("cache")).expect("cache");
        std::fs::create_dir_all(own_home.join(".gemini/cache")).expect("login cache");
        let own_settings = r#"{"toolPermission":"always-proceed","model":"fixture-model"}"#;
        std::fs::write(cli.join("settings.json"), own_settings).expect("settings");
        // The launch runs on the device's own home.
        std::env::set_var("HOME", &own_home);
        assert!(ah_core::is_callers_own_home(&own_home));
        let mut prepared = std::process::Command::new("agy");
        prepared.env("HOME", &own_home).env("GEMINI_DIR", own_home.join(".gemini"));
        let home = write_placeholder_home(
            &prepared,
            AgentSoftware::AntiGravity,
            &PlaceholderDescriptor::agy_google(),
            temp.path(),
            now(),
        )
        .expect("placeholder home");
        assert!(!home.dir.starts_with(&own_home), "{}", home.dir.display());
        let settings_path = home.dir.join(".gemini/antigravity-cli/settings.json");
        assert!(!std::fs::symlink_metadata(&settings_path).expect("settings").is_symlink());
        let settings: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&settings_path).expect("read")).expect("json");
        assert_eq!(settings, serde_json::json!({"enableTelemetry": false}));
        assert_eq!(
            std::fs::read_to_string(cli.join("settings.json")).expect("own"),
            own_settings
        );
    }

    /// Decision Q58: agy reads its login from the app data directory its
    /// `--app_data_dir` names (`$HOME/.gemini/<value>`), so the placeholder
    /// is written there as well as in the default directory, in every
    /// directory the arguments may select. The prepared home's own login
    /// there is neither linked nor changed; the directory's other entries
    /// are links.
    #[test]
    #[serial_test::parallel(env)]
    fn agy_placeholder_follows_every_app_data_dir_the_arguments_name() {
        let temp = tempfile::tempdir().expect("tempdir");
        let managed = temp.path().join("managed");
        let named = managed.join(".gemini/antigravity");
        std::fs::create_dir_all(named.join("conversations")).expect("conversations");
        std::fs::create_dir_all(named.join("cache")).expect("cache");
        std::fs::write(named.join("settings.json"), "{}").expect("settings");
        std::fs::write(named.join("cache/onboarding.json"), "{}").expect("onboarding");
        std::fs::create_dir_all(managed.join(".gemini/sub/other")).expect("sibling");
        let own = "{\"auth_method\":\"consumer\",\"token\":{\"refresh_token\":\"own\"}}";
        std::fs::write(named.join("antigravity-oauth-token"), own).expect("own login");
        let mut prepared = std::process::Command::new("agy");
        prepared.env("HOME", &managed).env("GEMINI_DIR", managed.join(".gemini")).args([
            "--sandbox=false",
            // Another option's value: not an app data directory.
            "--add-dir",
            "--app_data_dir=not-one",
            "--app_data_dir=antigravity",
            // agy refuses an absolute value itself; it is passed over.
            "--app_data_dir=/srv/agy",
            "-app_data_dir",
            "sub/dir",
            "--print",
            "hi",
        ]);
        let home = write_placeholder_home(
            &prepared,
            AgentSoftware::AntiGravity,
            &PlaceholderDescriptor::agy_google(),
            temp.path(),
            now(),
        )
        .expect("placeholder home");
        for app_data_dir in [
            ".gemini/antigravity-cli",
            ".gemini/antigravity",
            ".gemini/sub/dir",
        ] {
            let session = home.dir.join(app_data_dir);
            let login_path = session.join("antigravity-oauth-token");
            assert!(
                !std::fs::symlink_metadata(&login_path).expect("login").is_symlink(),
                "{}",
                login_path.display()
            );
            let login: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&login_path).expect("read")).expect("json");
            assert!(
                is_placeholder_login(AgentSoftware::AntiGravity, &login),
                "{}",
                login_path.display()
            );
            let marker = session
                .join("cache")
                .join(ah_agents::antigravity::AGY_KEYRING_UNAVAILABLE_MARKER_NAME);
            let metadata = std::fs::symlink_metadata(&marker).expect("marker");
            assert!(!metadata.is_symlink(), "{}", marker.display());
            assert!(metadata.modified().expect("mtime").elapsed().expect("age").as_secs() < 60);
            assert_eq!(
                std::fs::metadata(&session).expect("dir").permissions().mode() & 0o777,
                0o700,
                "{}",
                session.display()
            );
        }
        // The named directory's other entries are the prepared home's own.
        let session_named = home.dir.join(".gemini/antigravity");
        for (linked, target) in [
            (
                session_named.join("conversations"),
                named.join("conversations"),
            ),
            (
                home.dir.join(".gemini/sub/other"),
                managed.join(".gemini/sub/other"),
            ),
        ] {
            assert_eq!(
                std::fs::read_link(&linked).ok(),
                Some(target),
                "{}",
                linked.display()
            );
        }
        // Every app data directory holds its own seeded state, settings and
        // onboarding cache, never links to the prepared ones.
        for seeded in [
            session_named.join("jetski_state.pbtxt"),
            session_named.join("settings.json"),
            session_named.join("cache/onboarding.json"),
        ] {
            let metadata = std::fs::symlink_metadata(&seeded).expect("seeded");
            assert!(
                metadata.is_file() && !metadata.is_symlink(),
                "{}",
                seeded.display()
            );
        }
        assert!(!home.dir.join(".gemini/not-one").exists());
        assert!(!home.dir.join(".gemini/srv").exists());
        // The prepared home's login is untouched.
        assert_eq!(
            std::fs::read_to_string(named.join("antigravity-oauth-token")).expect("own"),
            own
        );
    }

    /// Decision Q58: an `--app_data_dir` leading out of agy's home cannot
    /// hold a placeholder in the session-scoped home; the launch is refused
    /// before anything is written.
    #[test]
    #[serial_test::parallel(env)]
    fn agy_app_data_dir_outside_its_home_is_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        let managed = temp.path().join("managed");
        std::fs::create_dir_all(&managed).expect("managed");
        let mut prepared = std::process::Command::new("agy");
        prepared.env("HOME", &managed).arg("--app_data_dir=../../elsewhere");
        let error = write_placeholder_home(
            &prepared,
            AgentSoftware::AntiGravity,
            &PlaceholderDescriptor::agy_google(),
            temp.path(),
            now(),
        )
        .expect_err("refused");
        let message = format!("{error:#}");
        assert!(
            message.contains("--app_data_dir ../../elsewhere") && message.contains("outside"),
            "{message}"
        );
        assert!(!managed.join(".agent-harbor").exists());
    }

    /// Decision Q58, the edge values: `--app_data_dir=` (and `.`) make agy
    /// read its login from `.gemini` itself and `..` from `HOME` itself
    /// (traced with agy 1.4.7), so the placeholder goes there in the
    /// session home; and an app data directory that is a link in the managed
    /// home (to another home's agy directory) is rebuilt as a real directory,
    /// so nothing is written through the link. No login file or marker of
    /// the session home is a link, and the managed home gains nothing but
    /// the session directories.
    #[test]
    #[serial_test::parallel(env)]
    fn agy_placeholder_for_the_gemini_home_the_home_and_a_linked_dir_stays_in_the_session() {
        let temp = tempfile::tempdir().expect("tempdir");
        let managed = temp.path().join("managed");
        let elsewhere = temp.path().join("elsewhere");
        std::fs::create_dir_all(elsewhere.join("conversations")).expect("elsewhere");
        let own = "{\"auth_method\":\"consumer\",\"token\":{\"refresh_token\":\"own\"}}";
        std::fs::write(elsewhere.join("antigravity-oauth-token"), own).expect("own login");
        std::fs::create_dir_all(managed.join(".gemini")).expect("gemini");
        std::fs::create_dir_all(managed.join("cache")).expect("home cache");
        std::fs::write(managed.join("cache/kept"), "x").expect("home cache entry");
        std::os::unix::fs::symlink(&elsewhere, managed.join(".gemini/linked")).expect("link");
        let listing = |dir: &Path| {
            let mut names: Vec<String> = std::fs::read_dir(dir)
                .expect("read_dir")
                .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        let (managed_before, gemini_before, elsewhere_before) = (
            listing(&managed),
            listing(&managed.join(".gemini")),
            listing(&elsewhere),
        );
        let mut prepared = std::process::Command::new("agy");
        prepared.env("HOME", &managed).args([
            "--app_data_dir=linked",
            "--app_data_dir=",
            "--app_data_dir=.",
            "--app_data_dir=..",
        ]);
        let home = write_placeholder_home(
            &prepared,
            AgentSoftware::AntiGravity,
            &PlaceholderDescriptor::agy_google(),
            temp.path(),
            now(),
        )
        .expect("placeholder home");
        let marker = ah_agents::antigravity::AGY_KEYRING_UNAVAILABLE_MARKER_NAME;
        for app_data_dir in ["", ".gemini", ".gemini/linked", ".gemini/antigravity-cli"] {
            let session = home.dir.join(app_data_dir);
            for path in [
                session.join("antigravity-oauth-token"),
                session.join("cache").join(marker),
            ] {
                let metadata = std::fs::symlink_metadata(&path).expect("written");
                assert!(metadata.is_file(), "{}", path.display());
            }
            let login: serde_json::Value = serde_json::from_slice(
                &std::fs::read(session.join("antigravity-oauth-token")).expect("read"),
            )
            .expect("json");
            assert!(
                is_placeholder_login(AgentSoftware::AntiGravity, &login),
                "{}",
                session.display()
            );
        }
        // The linked directory's other entries are still reached; the
        // home's `cache` is rebuilt with its entries linked.
        assert_eq!(
            std::fs::read_link(home.dir.join(".gemini/linked/conversations")).ok(),
            Some(managed.join(".gemini/linked/conversations"))
        );
        assert_eq!(
            std::fs::read_link(home.dir.join("cache/kept")).ok(),
            Some(managed.join("cache/kept"))
        );
        // No login file or marker anywhere in the session home is a link.
        let mut pending = vec![home.dir.clone()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(&dir).expect("read_dir") {
                let entry = entry.expect("entry");
                let kind = entry.file_type().expect("file type");
                let name = entry.file_name().to_string_lossy().into_owned();
                if kind.is_dir() {
                    pending.push(entry.path());
                } else if kind.is_symlink() {
                    assert!(
                        !name.starts_with("antigravity-oauth-token")
                            && !name.starts_with("jetski-standalone-oauth-token")
                            && !name.starts_with(marker),
                        "{}",
                        entry.path().display()
                    );
                }
            }
        }
        // Nothing was written into the managed home or through its link.
        assert_eq!(
            std::fs::read_to_string(elsewhere.join("antigravity-oauth-token")).expect("own"),
            own
        );
        assert_eq!(listing(&elsewhere), elsewhere_before);
        assert_eq!(listing(&managed.join(".gemini")), gemini_before);
        let mut managed_after = listing(&managed);
        managed_after.retain(|name| name != ".agent-harbor");
        assert_eq!(managed_after, managed_before);
        assert_eq!(listing(&managed.join("cache")), vec!["kept".to_string()]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn stale_session_directories_are_removed_without_following_their_links() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home_dir = temp.path().join("home");
        let managed = home_dir.join(".codex");
        std::fs::create_dir_all(&managed).expect("codex home");
        std::fs::write(managed.join("config.toml"), "").expect("config");
        let root = home_dir.join(".agent-harbor/held-login");
        let stale = root.join("held-login-stale");
        let fresh = root.join("held-login-fresh");
        for dir in [&stale, &fresh] {
            std::fs::create_dir_all(dir).expect("session dir");
            std::os::unix::fs::symlink(managed.join("config.toml"), dir.join("config.toml"))
                .expect("link");
        }
        let old = std::time::SystemTime::now() - STALE_SESSION_DIR_AGE * 2;
        std::fs::File::open(&stale)
            .expect("open")
            .set_modified(old)
            .expect("age the directory");
        let mut prepared = std::process::Command::new("codex");
        prepared.env("HOME", &home_dir).env_remove("CODEX_HOME");
        let home = write_placeholder_home(
            &prepared,
            AgentSoftware::Codex,
            &PlaceholderDescriptor::CodexChatgpt {
                account_id: None,
                plan_type: None,
            },
            temp.path(),
            now(),
        )
        .expect("placeholder home");
        assert!(home.dir.starts_with(&root));
        assert!(!stale.exists(), "the stale session directory is removed");
        assert!(fresh.exists(), "a recent one is kept");
        assert!(
            managed.join("config.toml").exists(),
            "the link target is untouched"
        );
    }

    fn claude_descriptor(subscription_type: &str) -> PlaceholderDescriptor {
        PlaceholderDescriptor::ClaudeAiOauth {
            scopes: vec!["user:inference".into(), "user:profile".into()],
            subscription_type: Some(subscription_type.into()),
            rate_limit_tier: None,
        }
    }

    /// Decision Q43: Claude Code's secure-storage directory (which names its
    /// macOS Keychain item) is one per placeholder shape, reused by every
    /// session: a second launch with the same descriptor gets the same
    /// directory with the placeholder replaced in place, nothing else
    /// accumulates there, the stale sweep leaves it alone, and another shape
    /// gets a directory of its own.
    #[test]
    #[serial_test::parallel(env)]
    fn claude_secure_storage_directory_is_stable_per_placeholder_shape() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home_dir = temp.path().join("home");
        std::fs::create_dir_all(&home_dir).expect("home");
        let mut prepared = std::process::Command::new("claude");
        prepared.env("HOME", &home_dir);
        let out = temp.path().join("out");
        let descriptor = claude_descriptor("max");
        let first = write_placeholder_home(
            &prepared,
            AgentSoftware::Claude,
            &descriptor,
            &out,
            now() - chrono::Duration::days(1),
        )
        .expect("first launch");
        let root = home_dir.join(".agent-harbor/held-login");
        assert_eq!(
            first.dir,
            root.join(claude_secure_storage_dir_name(&descriptor).expect("name"))
        );
        assert_eq!(
            first.vars,
            vec![(CLAUDE_SECURE_STORAGE_DIR_ENV, first.dir.clone())]
        );
        let name = first.dir.file_name().expect("name").to_string_lossy().into_owned();
        assert!(name.starts_with(CLAUDE_SECURE_STORAGE_DIR_PREFIX), "{name}");
        assert_eq!(name.len(), CLAUDE_SECURE_STORAGE_DIR_PREFIX.len() + 16);
        let login_path = first.dir.join(".credentials.json");
        let first_login = std::fs::read(&login_path).expect("first login");

        // Age the directory past the stale-session sweep: it is not a
        // session directory and is kept.
        std::fs::File::open(&first.dir)
            .expect("open")
            .set_modified(std::time::SystemTime::now() - STALE_SESSION_DIR_AGE * 2)
            .expect("age the directory");
        let second =
            write_placeholder_home(&prepared, AgentSoftware::Claude, &descriptor, &out, now())
                .expect("second launch");
        assert_eq!(second.dir, first.dir, "the same shape reuses the directory");
        let entries: Vec<String> = std::fs::read_dir(&second.dir)
            .expect("dir")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![".credentials.json".to_string()]);
        let second_login = std::fs::read(&login_path).expect("second login");
        assert_ne!(first_login, second_login, "the placeholder was rewritten");
        let login: serde_json::Value = serde_json::from_slice(&second_login).expect("json");
        assert!(
            is_placeholder_login(AgentSoftware::Claude, &login),
            "{login}"
        );
        assert_eq!(login["claudeAiOauth"]["subscriptionType"], "max");
        assert_eq!(
            std::fs::metadata(&login_path).expect("login").permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&second.dir).expect("dir").permissions().mode() & 0o777,
            0o700
        );
        assert!(!out.exists(), "nothing is written to the launch directory");

        let other = write_placeholder_home(
            &prepared,
            AgentSoftware::Claude,
            &claude_descriptor("pro"),
            &out,
            now(),
        )
        .expect("another shape");
        assert_ne!(other.dir, first.dir);
        assert_eq!(std::fs::read_dir(&root).expect("root").count(), 2);
    }

    /// The shared directory is never written through a symbolic link, and a
    /// directory another user could reach is narrowed to its owner.
    #[test]
    #[serial_test::parallel(env)]
    fn claude_secure_storage_directory_refuses_a_link_and_narrows_its_mode() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home_dir = temp.path().join("home");
        let root = home_dir.join(".agent-harbor/held-login");
        std::fs::create_dir_all(&root).expect("root");
        let mut prepared = std::process::Command::new("claude");
        prepared.env("HOME", &home_dir);
        let descriptor = claude_descriptor("max");
        let name = claude_secure_storage_dir_name(&descriptor).expect("name");
        let elsewhere = temp.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).expect("elsewhere");
        std::os::unix::fs::symlink(&elsewhere, root.join(&name)).expect("link");
        let error = write_placeholder_home(
            &prepared,
            AgentSoftware::Claude,
            &descriptor,
            temp.path(),
            now(),
        )
        .expect_err("a link is refused");
        assert!(
            format!("{error:#}").contains("not a directory"),
            "{error:#}"
        );
        assert_eq!(std::fs::read_dir(&elsewhere).expect("elsewhere").count(), 0);

        std::fs::remove_file(root.join(&name)).expect("unlink");
        std::fs::create_dir(root.join(&name)).expect("dir");
        std::fs::set_permissions(root.join(&name), std::fs::Permissions::from_mode(0o755))
            .expect("chmod");
        let home = write_placeholder_home(
            &prepared,
            AgentSoftware::Claude,
            &descriptor,
            temp.path(),
            now(),
        )
        .expect("an existing directory is reused");
        assert_eq!(
            std::fs::metadata(&home.dir).expect("dir").permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_descriptor_for_another_agent_is_refused_before_anything_is_written() {
        let temp = tempfile::tempdir().expect("tempdir");
        let prepared = std::process::Command::new("grok");
        let error = write_placeholder_home(
            &prepared,
            AgentSoftware::Grok,
            &PlaceholderDescriptor::CodexChatgpt {
                account_id: None,
                plan_type: None,
            },
            temp.path(),
            now(),
        )
        .expect_err("wrong agent");
        assert!(format!("{error:#}").contains("cannot use"), "{error:#}");
        assert_eq!(std::fs::read_dir(temp.path()).expect("dir").count(), 0);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_test_lifetime_override_can_only_shorten_the_placeholder() {
        assert_eq!(
            parse_placeholder_lifetime_override(" 120 "),
            Some(std::time::Duration::from_secs(120))
        );
        let production = ah_credentials::held_placeholder::PLACEHOLDER_LIFETIME.as_secs();
        for ignored in [
            "0".to_string(),
            "-5".to_string(),
            "soon".to_string(),
            production.to_string(),
            (production * 10).to_string(),
            u64::MAX.to_string(),
        ] {
            assert_eq!(
                parse_placeholder_lifetime_override(&ignored),
                None,
                "{ignored}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn held_login_config_drops_every_api_key() {
        let config = AgentLaunchConfig::new(std::path::Path::new("/nonexistent-home"))
            .placeholder_api_key("ah-proxy-managed");
        let config = held_login_config(config);
        assert!(config.api_key.is_none());
        assert!(!config.api_key_is_placeholder);
        assert!(!config.copy_credentials);
        assert!(config.credential_helpers_disabled);
        for name in [
            "CODEX_API_KEY",
            "OPENAI_API_KEY",
            "XAI_API_KEY",
            "GROK_CODE_XAI_API_KEY",
        ] {
            assert!(
                held_login_environment_removals(AgentSoftware::Codex).contains(&name),
                "{name}"
            );
        }
    }

    /// G5: OpenCode receives its placeholder in `OPENCODE_AUTH_CONTENT`, in
    /// its own `auth.json` layout; an agy descriptor is refused for it.
    #[test]
    #[serial_test::parallel(env)]
    fn opencode_placeholder_is_delivered_in_opencode_auth_content() {
        let descriptor = PlaceholderDescriptor::CodexChatgpt {
            account_id: Some("workspace-1".into()),
            plan_type: None,
        };
        let env = opencode_placeholder_env(&descriptor, now()).expect("env");
        assert_eq!(env.len(), 1);
        assert_eq!(env[0].0, "OPENCODE_AUTH_CONTENT");
        let content: serde_json::Value = serde_json::from_str(&env[0].1).expect("json");
        assert_eq!(content["openai"]["refresh"], PLACEHOLDER_REFRESH_TOKEN);
        assert_eq!(content["openai"]["accountId"], "workspace-1");
        assert!(
            content["openai"]["expires"].as_i64().expect("expires")
                > (now() + chrono::Duration::days(300)).timestamp_millis()
        );
        assert!(is_placeholder_login(AgentSoftware::Opencode, &content));
        let zen = PlaceholderDescriptor::OpencodeKey {
            provider: "opencode".into(),
        };
        let env = opencode_placeholder_env(&zen, now()).expect("zen");
        let content: serde_json::Value = serde_json::from_str(&env[0].1).expect("json");
        assert_eq!(content["opencode"]["key"], PLACEHOLDER_REFRESH_TOKEN);
        assert!(opencode_placeholder_env(&PlaceholderDescriptor::agy_google(), now()).is_err());
    }

    /// RLP-AREQ5 (decision Q65): a guest's held login is a single placeholder
    /// file where the agent reads its login by default, holding the
    /// placeholder refresh token and nothing real; a login with no
    /// single-file form in a guest is refused, naming the agent.
    #[test]
    #[serial_test::parallel(env)]
    fn guest_login_file_is_the_placeholder_at_the_default_login_path() {
        let claude = PlaceholderDescriptor::ClaudeAiOauth {
            scopes: vec!["user:inference".into()],
            subscription_type: Some("max".into()),
            rate_limit_tier: None,
        };
        let codex = PlaceholderDescriptor::CodexChatgpt {
            account_id: Some("workspace-1".into()),
            plan_type: None,
        };
        let grok = PlaceholderDescriptor::GrokOidc {
            issuer: "https://auth.x.ai".into(),
            client_id: "fake-client".into(),
        };
        for (agent, descriptor, path) in [
            (AgentSoftware::Claude, &claude, ".claude/.credentials.json"),
            (AgentSoftware::Codex, &codex, ".codex/auth.json"),
            (AgentSoftware::Grok, &grok, ".grok/auth.json"),
        ] {
            let (relative, bytes) =
                guest_login_file(agent, descriptor, now()).expect("guest login file");
            assert_eq!(relative, path, "{agent}");
            let login: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
            assert!(is_placeholder_login(agent, &login), "{agent}: {login}");
        }
        // A descriptor for another agent, and a login with no single-file
        // form in a guest, are refused.
        assert!(guest_login_file(AgentSoftware::Codex, &grok, now()).is_err());
        let error = guest_login_file(
            AgentSoftware::AntiGravity,
            &PlaceholderDescriptor::agy_google(),
            now(),
        )
        .expect_err("agy has no single-file guest login");
        assert!(error.to_string().contains("agy"), "{error}");
    }

    /// Decision Q99: Claude Code on a static subscription token takes the
    /// placeholder in `CLAUDE_CODE_OAUTH_TOKEN` and nothing else, and the
    /// launch removes every credential variable that would outrank it (the
    /// remote-mode `ANTHROPIC_AUTH_TOKEN` placeholder above all) before it
    /// sets it. No other agent or shape gets it.
    #[test]
    #[serial_test::parallel(env)]
    fn claude_oauth_token_is_an_environment_only_placeholder() {
        let token = PlaceholderDescriptor::ClaudeOauthToken {};
        assert!(login_is_environment_only(AgentSoftware::Claude, &token));
        let env = placeholder_login_env(AgentSoftware::Claude, &token, now()).expect("env");
        assert_eq!(
            env,
            vec![("CLAUDE_CODE_OAUTH_TOKEN", "ah-proxy-managed".to_string())]
        );
        let removals = held_login_environment_removals(AgentSoftware::Claude);
        for outranking in [
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_API_KEY",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_SCOPES",
            "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
        ] {
            assert!(removals.contains(&outranking), "{outranking}");
        }
        // The held login is a file, never the environment.
        let held = PlaceholderDescriptor::ClaudeAiOauth {
            scopes: Vec::new(),
            subscription_type: None,
            rate_limit_tier: None,
        };
        assert!(!login_is_environment_only(AgentSoftware::Claude, &held));
        assert!(claude_oauth_token_env(&held).is_err());
        assert!(claude_oauth_token_env(&PlaceholderDescriptor::Copilot {}).is_err());
        // No file form in a guest either: the guest gets the variable.
        assert!(guest_login_file(AgentSoftware::Claude, &token, now()).is_err());
    }
}
