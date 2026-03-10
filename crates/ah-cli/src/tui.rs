// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TUI command handling for the CLI

use crate::SubcommandOverrides;
use crate::repo::resolve_repository_path;
use ah_config_types::repositories::{LocalProviderConfig, RepositoriesConfig};
use ah_core::{
    DefaultWorkspaceTermsEnumerator, EmptyWorkspaceFilesEnumerator, MultiplexerChoice,
    RemoteWorkspaceFilesEnumerator, WorkspaceFilesEnumerator, WorkspaceTermsEnumerator,
    determine_multiplexer_choice,
};
use ah_domain_types::ExperimentalFeature;
use ah_domain_types::task::{TaskExecution, TaskInfo};
use ah_mux::detection;
use ah_mux_core::{AttachOutcome, Multiplexer, SessionSetupOptions, WindowOptions};
use ah_repo::VcsRepo;
use ah_repo_providers::LocalProvider;
use ah_rest_client::AuthConfig;
use ah_tui::dashboard_loop::run_dashboard;
use ah_tui::settings::Settings;
use ah_tui::tui_config::TuiConfig;
use ah_tui::view::TuiDependencies;
use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};
use anyhow::{Context, Result};
use async_trait::async_trait;
use clap::{Args, Subcommand, ValueEnum};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::broadcast;

/// Terminal multiplexer types accepted by the `--multiplexer` CLI flag.
///
/// When the flag is omitted **or** set to `Auto`, the CLI auto-detects the
/// best available multiplexer at runtime.
#[derive(Clone, Debug, PartialEq, ValueEnum)]
pub enum TerminalMultiplexer {
    /// Auto-detect the best available multiplexer
    Auto,
    /// tmux terminal multiplexer
    Tmux,
    /// zellij terminal multiplexer
    Zellij,
    /// GNU screen
    Screen,
}

/// Terminal emulators and editors with embedded terminal support.
///
/// These are detected at runtime but are **not** valid values for
/// `--multiplexer`; they are used internally when auto-detection determines
/// the current environment.
#[derive(Clone, Debug, PartialEq, ValueEnum)]
pub enum TerminalEmulator {
    /// kitty terminal emulator
    Kitty,
    /// iTerm2 terminal emulator (macOS)
    #[value(name = "iterm2")]
    ITerm2,
    /// WezTerm terminal emulator
    Wezterm,
    /// Tilix terminal emulator (Linux only)
    Tilix,
    /// Windows Terminal (Windows only)
    #[value(name = "windows-terminal")]
    WindowsTerminal,
    /// Ghostty terminal emulator
    Ghostty,
    /// Neovim editor
    Neovim,
    /// Vim editor
    Vim,
    /// Emacs editor
    Emacs,
}

/// Filesystem snapshot provider type
#[derive(
    Clone,
    Debug,
    PartialEq,
    Eq,
    clap::ValueEnum,
    serde::Serialize,
    serde::Deserialize,
    schemars::JsonSchema,
    Default,
)]
#[serde(rename_all = "kebab-case")]
pub enum FsSnapshotsType {
    /// Auto-detect the best available snapshot provider
    #[default]
    Auto,
    /// ZFS filesystem snapshots
    Zfs,
    /// Btrfs filesystem snapshots
    Btrfs,
    /// AgentFS overlay filesystem (auto-selects best mode for platform)
    Agentfs,
    /// AgentFS using FUSE (requires libfuse on Linux or macFUSE on macOS)
    AgentfsFuse,
    /// AgentFS using interpose/DYLD injection (macOS only)
    AgentfsInterpose,
    /// AgentFS using FSKit (macOS 15.4+ only, Apple's native filesystem framework)
    AgentfsFskit,
    /// Git shadow commits
    Git,
    /// Disable filesystem snapshots
    Disable,
}

impl FsSnapshotsType {
    /// Convert to string representation that matches configuration keys
    pub fn as_config_str(&self) -> &'static str {
        match self {
            FsSnapshotsType::Auto => "auto",
            FsSnapshotsType::Zfs => "zfs",
            FsSnapshotsType::Btrfs => "btrfs",
            FsSnapshotsType::Agentfs => "agentfs",
            FsSnapshotsType::AgentfsFuse => "agentfs-fuse",
            FsSnapshotsType::AgentfsInterpose => "agentfs-interpose",
            FsSnapshotsType::AgentfsFskit => "agentfs-fskit",
            FsSnapshotsType::Git => "git",
            FsSnapshotsType::Disable => "disable",
        }
    }

    /// Check if this is any AgentFS variant
    pub fn is_agentfs(&self) -> bool {
        matches!(
            self,
            FsSnapshotsType::Agentfs
                | FsSnapshotsType::AgentfsFuse
                | FsSnapshotsType::AgentfsInterpose
                | FsSnapshotsType::AgentfsFskit
        )
    }
}

impl TerminalMultiplexer {
    /// Get a human-readable display name for the multiplexer type
    pub fn display_name(&self) -> &'static str {
        match self {
            TerminalMultiplexer::Auto => "auto-detected",
            TerminalMultiplexer::Tmux => "Tmux",
            TerminalMultiplexer::Zellij => "Zellij",
            TerminalMultiplexer::Screen => "GNU Screen",
        }
    }

    /// Returns `true` when this variant represents auto-detection rather than
    /// an explicit multiplexer choice.
    pub fn is_auto(&self) -> bool {
        matches!(self, TerminalMultiplexer::Auto)
    }

    /// Convert CLI multiplexer argument to the core domain `MultiplexerType`.
    ///
    /// Returns `None` for `Auto` because the concrete type is determined at
    /// runtime via environment detection.
    pub fn to_core_type(&self) -> Option<ah_domain_types::MultiplexerType> {
        match self {
            TerminalMultiplexer::Auto => None,
            TerminalMultiplexer::Tmux => Some(ah_domain_types::MultiplexerType::Tmux),
            TerminalMultiplexer::Zellij => Some(ah_domain_types::MultiplexerType::Zellij),
            TerminalMultiplexer::Screen => Some(ah_domain_types::MultiplexerType::Screen),
        }
    }
}

impl TerminalEmulator {
    /// Get a human-readable display name for the terminal emulator
    pub fn display_name(&self) -> &'static str {
        match self {
            TerminalEmulator::Kitty => "Kitty",
            TerminalEmulator::ITerm2 => "iTerm2",
            TerminalEmulator::Wezterm => "WezTerm",
            TerminalEmulator::Tilix => "Tilix",
            TerminalEmulator::WindowsTerminal => "Windows Terminal",
            TerminalEmulator::Ghostty => "Ghostty",
            TerminalEmulator::Neovim => "Neovim",
            TerminalEmulator::Vim => "Vim",
            TerminalEmulator::Emacs => "Emacs",
        }
    }

    /// Convert CLI emulator argument to the core domain `MultiplexerType`
    pub fn to_core_type(&self) -> ah_domain_types::MultiplexerType {
        match self {
            TerminalEmulator::Kitty => ah_domain_types::MultiplexerType::Kitty,
            TerminalEmulator::ITerm2 => ah_domain_types::MultiplexerType::ITerm2,
            TerminalEmulator::Wezterm => ah_domain_types::MultiplexerType::WezTerm,
            TerminalEmulator::Tilix => ah_domain_types::MultiplexerType::Tilix,
            TerminalEmulator::WindowsTerminal => ah_domain_types::MultiplexerType::WindowsTerminal,
            TerminalEmulator::Ghostty => ah_domain_types::MultiplexerType::Ghostty,
            TerminalEmulator::Neovim => ah_domain_types::MultiplexerType::Neovim,
            TerminalEmulator::Vim => ah_domain_types::MultiplexerType::Vim,
            TerminalEmulator::Emacs => ah_domain_types::MultiplexerType::Emacs,
        }
    }
}

/// Helper to get display name for core MultiplexerType
#[allow(dead_code)]
fn multiplexer_display_name(mux_type: &ah_domain_types::MultiplexerType) -> &'static str {
    mux_type.display_name()
}

/// Arguments for the TUI command
#[derive(Args)]
pub struct TuiArgs {
    /// Remote server URL for REST API connectivity
    #[arg(long, help = "URL of the remote agent-harbor REST service")]
    pub(crate) remote_server: Option<String>,

    /// API key for authentication with remote server
    #[arg(long, help = "API key for authenticating with the remote server")]
    pub(crate) api_key: Option<String>,

    /// Bearer token for authentication with remote server
    #[arg(
        long,
        help = "JWT bearer token for authenticating with the remote server"
    )]
    pub(crate) bearer_token: Option<String>,

    /// Which multiplexer to use (omit for auto-detection)
    #[arg(
        long,
        help = "Multiplexer to use for session management (omit for auto-detection)"
    )]
    pub(crate) multiplexer: Option<TerminalMultiplexer>,

    /// Named instance for multi-dashboard isolation.
    ///
    /// Derives a separate tmux socket (`agent-harbor-<name>`), session name, and
    /// log file so multiple dashboards can run side-by-side without interference.
    /// For example, `--name dev` creates a fully isolated dev dashboard alongside
    /// the default one.
    #[arg(
        long,
        help = "Named instance for running multiple isolated dashboards (e.g. --name dev)"
    )]
    pub(crate) name: Option<String>,

    #[command(subcommand)]
    pub subcommand: Option<TuiSubcommands>,
}

/// TUI subcommands
#[derive(Subcommand)]
pub enum TuiSubcommands {
    /// Launch the TUI dashboard directly (for use within multiplexer windows)
    Dashboard {
        /// Remote server URL for REST API connectivity
        #[arg(long, help = "URL of the remote agent-harbor REST service")]
        remote_server: Option<String>,

        /// API key for authentication with remote server
        #[arg(long, help = "API key for authenticating with the remote server")]
        api_key: Option<String>,

        /// Bearer token for authentication with remote server
        #[arg(
            long,
            help = "JWT bearer token for authenticating with the remote server"
        )]
        bearer_token: Option<String>,

        /// Named instance (propagated from parent `tui --name`).
        ///
        /// When set, `AH_TMUX_SOCKET` and `AH_INSTANCE_NAME` are injected into the
        /// environment so that log files and tmux socket resolution honour the instance
        /// name even when the dashboard subcommand is invoked directly.
        #[arg(long, help = "Named instance for multi-dashboard isolation")]
        name: Option<String>,
    },
    /// Run the ACP client TUI that wraps an external ACP binary
    AcpClient {
        /// Full command used to launch the ACP-compliant agent
        #[arg(long = "acp-agent-cmd", env = "AH_ACP_AGENT_CMD")]
        acp_agent_cmd: String,
        /// Optional model id to set for the ACP session (sent via `session/set_model`).
        #[arg(long)]
        model: Option<String>,
        /// Optional initial prompt to send
        #[arg(long)]
        prompt: Option<String>,
        /// Non-interactive mode: exit after first agent turn completes.
        /// When combined with TUI mode (text output), hides the task entry card
        /// and shows only agent activity rows.
        #[arg(long)]
        non_interactive: bool,
        /// Output format: text (TUI), json (JSON only), stream-json, basic-text
        #[arg(long, default_value = "text")]
        output_format: ah_domain_types::OutputFormat,
        /// Session-specific HOME directory for the ACP agent.
        ///
        /// When provided, the actual ACP agent binary (e.g., claude-code-acp, codex-acp)
        /// will be spawned with HOME set to this directory. This enables credential
        /// isolation per session.
        ///
        /// Note: This does NOT affect `ah tui acp-client` itself - it continues to use
        /// the user's actual HOME to discover its configuration files.
        #[arg(long = "session-home")]
        session_home: Option<std::path::PathBuf>,
        /// Path to task manager socket for direct event forwarding
        ///
        /// When specified, ACP SessionEvents will be forwarded to this socket for
        /// integration with LocalTaskManager or RestTaskManager
        #[arg(long = "task-manager-socket", env = "AH_TASK_MANAGER_SOCKET")]
        task_manager_socket: Option<std::path::PathBuf>,
    },
}

impl SubcommandOverrides for TuiArgs {
    fn config_path(&self) -> &'static str {
        "tui"
    }

    fn to_config_json(&self) -> serde_json::Value {
        let mut config = serde_json::Map::new();

        // Only include options that were explicitly provided
        if let Some(ref remote_server) = self.remote_server {
            config.insert(
                "remote-server".to_string(),
                serde_json::Value::String(remote_server.clone()),
            );
        }

        if let Some(ref api_key) = self.api_key {
            config.insert(
                "api-key".to_string(),
                serde_json::Value::String(api_key.clone()),
            );
        }

        if let Some(ref bearer_token) = self.bearer_token {
            config.insert(
                "bearer-token".to_string(),
                serde_json::Value::String(bearer_token.clone()),
            );
        }

        if let Some(ref multiplexer) = self.multiplexer {
            let multiplexer_str = match multiplexer {
                TerminalMultiplexer::Auto => "auto",
                TerminalMultiplexer::Tmux => "tmux",
                TerminalMultiplexer::Zellij => "zellij",
                TerminalMultiplexer::Screen => "screen",
            };
            config.insert(
                "multiplexer".to_string(),
                serde_json::Value::String(multiplexer_str.to_string()),
            );
        }

        // Handle subcommand options if present
        if let Some(ref subcommand) = self.subcommand {
            match subcommand {
                TuiSubcommands::Dashboard {
                    remote_server,
                    api_key,
                    bearer_token,
                    name: _,
                } => {
                    // Dashboard subcommand inherits TUI config path
                    if let Some(ref rs) = remote_server {
                        config.insert(
                            "remote-server".to_string(),
                            serde_json::Value::String(rs.clone()),
                        );
                    }
                    if let Some(ref ak) = api_key {
                        config.insert("api-key".to_string(), serde_json::Value::String(ak.clone()));
                    }
                    if let Some(ref bt) = bearer_token {
                        config.insert(
                            "bearer-token".to_string(),
                            serde_json::Value::String(bt.clone()),
                        );
                    }
                }
                TuiSubcommands::AcpClient { .. } => {
                    // ACP client doesn't override any config
                }
            }
        }

        if config.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::Value::Object(config)
        }
    }
}

fn load_repositories_config() -> RepositoriesConfig {
    crate::config::load_config(None, None, None)
        .ok()
        .and_then(|config_result| config_result.resolved_json.get("repositories").cloned())
        .and_then(|value| serde_json::from_value::<RepositoriesConfig>(value).ok())
        .unwrap_or_default()
}

fn create_local_provider(config: &LocalProviderConfig) -> LocalProvider {
    let scan_paths = if config.scan_paths.is_empty() {
        vec![
            dirs::home_dir().unwrap_or_else(|| PathBuf::from("~")).join("code"),
            dirs::home_dir().unwrap_or_else(|| PathBuf::from("~")).join("projects"),
        ]
    } else {
        config.scan_paths.iter().map(PathBuf::from).collect()
    };

    let mut provider = LocalProvider::new(scan_paths);
    provider = provider.with_max_depth(config.max_depth);
    provider = provider.with_exclude_patterns(config.exclude_patterns.clone());
    provider = provider.with_follow_symlinks(config.follow_symlinks);
    provider
}

async fn create_local_repositories_enumerator(
    db_manager: &ah_core::DatabaseManager,
    repositories_config: &RepositoriesConfig,
) -> Result<ah_core::LocalRepositoriesEnumerator> {
    let registry_config = ah_core::RepositoryRegistryConfig {
        cache_ttl: repositories_config.cache_ttl(),
        max_cached_repos: repositories_config.max_cached_repos,
        max_cached_vcs_repos: repositories_config.max_cached_vcs_repos,
    };

    let registry = ah_core::RepositoryRegistry::new(db_manager.database().clone(), registry_config)
        .map_err(|err| anyhow::anyhow!("Failed to create local repository registry: {err}"))?;

    if repositories_config.local.enabled {
        let provider = create_local_provider(&repositories_config.local);
        registry.register_provider(Arc::new(provider));

        if repositories_config.local.scan_on_startup {
            match registry.discover_all().await {
                Ok(discovered_count) => {
                    tracing::info!(discovered_count, "Repository startup scan completed");
                }
                Err(err) => {
                    tracing::warn!(?err, "Repository startup scan failed");
                }
            }
        }
    }

    Ok(ah_core::LocalRepositoriesEnumerator::new(Arc::new(
        registry,
    )))
}

/// Maximum allowed length for a `--name` instance identifier.
const MAX_INSTANCE_NAME_LEN: usize = 32;

/// Validate a `--name` instance identifier.
///
/// Accepted: non-empty, alphanumeric plus hyphens and underscores, max 32 characters.
/// The name is used to derive tmux socket names and log filenames, so it must be
/// filesystem-safe and reasonably short.
pub fn validate_instance_name(name: &str) -> Result<()> {
    if name.is_empty() {
        anyhow::bail!("--name must not be empty");
    }
    if name.len() > MAX_INSTANCE_NAME_LEN {
        anyhow::bail!(
            "--name must be at most {} characters (got {})",
            MAX_INSTANCE_NAME_LEN,
            name.len()
        );
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        anyhow::bail!(
            "--name may only contain ASCII alphanumeric characters, hyphens, and underscores"
        );
    }
    Ok(())
}

/// Derive the tmux socket name for a given instance name.
///
/// Returns `agent-harbor-<name>` when a name is provided, or the default
/// `agent-harbor` socket name otherwise.
pub fn derive_instance_socket(name: Option<&str>) -> String {
    match name {
        Some(n) => format!("agent-harbor-{n}"),
        None => ah_mux::tmux::DEFAULT_TMUX_SOCKET.to_string(),
    }
}

/// Environment variable holding the active instance name.
///
/// When set, logging and other subsystems append this name to resource
/// identifiers (e.g. log filenames) to avoid collisions between concurrent
/// dashboards.
pub const AH_INSTANCE_NAME_ENV: &str = "AH_INSTANCE_NAME";

/// Find the next available auto-generated instance name for multi-dashboard
/// isolation.
///
/// Iterates `"2"`, `"3"`, ... `"99"` and returns the first whose derived
/// socket (`agent-harbor-<N>`) has no active tmux server. Falls back to
/// `"pid-<PID>"` if all 2–99 are occupied (practically impossible).
fn find_next_available_instance_name() -> String {
    for n in 2..100 {
        let candidate = n.to_string();
        let socket = derive_instance_socket(Some(&candidate));
        if !ah_mux::tmux::has_session_on_socket(&socket) {
            return candidate;
        }
    }
    // Extremely unlikely fallback — use PID for guaranteed uniqueness.
    format!("pid-{}", std::process::id())
}

impl TuiArgs {
    /// Run the TUI command
    pub async fn run(
        self,
        repo: Option<String>,
        fs_snapshots: Option<FsSnapshotsType>,
        experimental_features: Option<Vec<ExperimentalFeature>>,
        config: &crate::config::Config,
    ) -> Result<()> {
        // Prefer a healthy tmux binary on PATH before any tmux interactions.
        // This is best-effort and never fails; if no healthy candidate is found,
        // later tmux commands will report their own errors.
        crate::tmux_binary::prefer_healthy_tmux_binary_on_path();

        let tui_config = config.tui().clone();
        let repositories_config = config.repositories().cloned();
        match self.subcommand {
            Some(TuiSubcommands::Dashboard {
                ref remote_server,
                ref api_key,
                ref bearer_token,
                ref name,
            }) => {
                // If --name was passed (either directly or propagated from the
                // parent `ah tui --name`), inject the instance isolation env vars
                // so that log paths and tmux socket resolution pick them up.
                if let Some(ref instance_name) = name {
                    validate_instance_name(instance_name)?;
                    let socket = derive_instance_socket(Some(instance_name));
                    #[allow(clippy::disallowed_methods)]
                    {
                        std::env::set_var("AH_TMUX_SOCKET", &socket);
                        std::env::set_var(AH_INSTANCE_NAME_ENV, instance_name);
                    }
                }

                // Run dashboard directly
                let deps = Self::create_dashboard_dependencies(
                    repo,
                    remote_server.clone(),
                    api_key.clone(),
                    bearer_token.clone(),
                    None,
                    fs_snapshots,
                    experimental_features,
                    repositories_config.clone(),
                    tui_config,
                )
                .await?;
                Self::run_dashboard_with_runtime_bindings(deps).await
            }
            Some(TuiSubcommands::AcpClient {
                acp_agent_cmd,
                model,
                prompt,
                non_interactive,
                output_format,
                session_home,
                task_manager_socket,
            }) => {
                let acp_command =
                    ah_domain_types::AcpLaunchCommand::from_command_string(&acp_agent_cmd)
                        .map_err(anyhow::Error::msg)
                        .context("invalid --acp-agent-cmd")?;
                let cfg = ah_tui::acp_client::AcpClientConfig {
                    acp_command,
                    model_id: model,
                    prompt,
                    non_interactive,
                    output_format,
                    session_home,
                    task_manager_socket,
                };
                ah_tui::acp_client::run_acp_client(cfg).await
            }
            None => {
                // Main TUI command - handle multiplexer session management
                self.run_with_multiplexer(
                    repo,
                    fs_snapshots,
                    experimental_features,
                    repositories_config,
                    tui_config,
                )
                .await
            }
        }
    }

    /// Resolve whether auto-detection mode is active, considering both the
    /// CLI `--multiplexer` flag and the config file's `multiplexer` preference.
    ///
    /// Returns `true` when the resolution should rely on environment detection
    /// (auto mode), and `false` when a concrete multiplexer has been selected
    /// either via the CLI flag or the config file.
    ///
    /// Resolution order:
    /// 1. Explicit CLI flag (not `Auto`) → explicit mode.
    /// 2. Config `multiplexer` value (not "auto") → explicit mode.
    /// 3. Otherwise → auto-detection mode.
    fn is_auto_mode(&self, tui_config: &TuiConfig) -> bool {
        // An explicit CLI flag always takes us out of auto mode
        if let Some(ref m) = self.multiplexer {
            if !m.is_auto() {
                return false;
            }
        }

        // CLI is absent or Auto: check config for a concrete preference.
        // `ValueEnum::from_str` handles case-insensitive parsing of the config
        // string into a `TerminalMultiplexer` variant.
        let has_config_preference = tui_config
            .multiplexer
            .as_ref()
            .and_then(|s| TerminalMultiplexer::from_str(s, true).ok())
            .is_some_and(|m| !m.is_auto());

        !has_config_preference
    }

    /// Run the main TUI command with multiplexer session management
    async fn run_with_multiplexer(
        &self,
        repo: Option<String>,
        fs_snapshots: Option<FsSnapshotsType>,
        experimental_features: Option<Vec<ExperimentalFeature>>,
        repositories_config: Option<RepositoriesConfig>,
        tui_config: TuiConfig,
    ) -> Result<()> {
        // Ensure TERM is set to a value with a valid terminfo entry BEFORE
        // any tmux interaction.  tmux rejects sessions when TERM points to
        // a missing terminfo entry (e.g. `xterm-ghostty` on hosts that lack
        // Ghostty's terminfo).  Doing this early prevents the "missing or
        // unsuitable terminal" error from tmux new-session/start-server.
        ah_tui::terminal::ensure_term_is_set();

        // Validate and apply --name isolation before any multiplexer/env detection.
        // Setting AH_TMUX_SOCKET early ensures `resolve_tmux_socket()` picks up the
        // derived socket in all downstream paths. AH_INSTANCE_NAME is read by the
        // logging subsystem to isolate log files.
        if let Some(ref instance_name) = self.name {
            validate_instance_name(instance_name)?;
            let socket = derive_instance_socket(Some(instance_name));
            #[allow(clippy::disallowed_methods)]
            {
                std::env::set_var("AH_TMUX_SOCKET", &socket);
                std::env::set_var(AH_INSTANCE_NAME_ENV, instance_name);
            }
        }

        // Auto-detect when the default session already exists.
        //
        // When --name is NOT given and any session exists on the default tmux
        // socket, auto-generate a unique instance name ("2", "3", ...) so the
        // new dashboard runs on an isolated socket. This covers both attached
        // and detached sessions — every `ah tui` without `--name` gets a fresh
        // instance whenever a prior default session is present.
        let auto_name: Option<String> = if self.name.is_none()
            && ah_mux::tmux::has_session_on_socket(ah_mux::tmux::DEFAULT_TMUX_SOCKET)
        {
            let name = find_next_available_instance_name();
            let socket = derive_instance_socket(Some(&name));
            tracing::info!(
                instance_name = %name,
                socket = %socket,
                "Default dashboard session exists — starting isolated instance"
            );
            #[allow(clippy::disallowed_methods)]
            {
                std::env::set_var("AH_TMUX_SOCKET", &socket);
                std::env::set_var(AH_INSTANCE_NAME_ENV, &name);
            }
            Some(name)
        } else {
            None
        };

        let fs_snapshots = fs_snapshots.unwrap_or(FsSnapshotsType::Auto);
        let experimental_features = experimental_features.unwrap_or_default();

        // Detect the current terminal environment stack
        let terminal_envs = detection::detect_terminal_environments();

        // Determine which multiplexer to use based on terminal environment detection
        let multiplexer_choice = determine_multiplexer_choice(&terminal_envs);

        // Resolve auto-detection mode: the CLI flag, the config file's
        // `multiplexer` preference, and finally environment detection.  When
        // the config carries a concrete multiplexer value (not "auto"), that
        // preference takes priority over environment detection and the flow
        // behaves as if the user had passed the flag explicitly.
        let is_auto = self.is_auto_mode(&tui_config);

        // Log when a config preference is overriding auto-detection.
        if !is_auto && self.multiplexer.as_ref().is_none_or(|m| m.is_auto()) {
            tracing::info!(
                configured_multiplexer = tui_config.multiplexer.as_deref().unwrap_or("?"),
                "Config specifies multiplexer preference, overriding auto-detection"
            );
        }

        match (is_auto, &multiplexer_choice) {
            // Auto mode: inside user's own tmux (not AH's) — create a
            // dedicated AH session instead of running directly in the
            // user's pane.  Without this, task management targets
            // `tmux -L agent-harbor` (a different server) and
            // Open/Interrupt/state-update all miss.
            (true, MultiplexerChoice::InSupportedMultiplexer(ref mux_type))
                if matches!(mux_type, ah_domain_types::MultiplexerType::Tmux)
                    && !ah_mux::tmux::is_in_ah_tmux() =>
            {
                tracing::info!(
                    "Inside user's tmux session (not agent-harbor) — \
                     creating dedicated AH tmux session"
                );
                // Clear tmux env vars so the session-creation path does
                // not short-circuit with "already inside tmux".
                #[allow(clippy::disallowed_methods)]
                {
                    std::env::remove_var("TMUX");
                    std::env::remove_var("TMUX_PANE");
                }
                let multiplexer = self.create_multiplexer(&tui_config)?;
                self.create_and_enter_multiplexer_session(
                    repo,
                    &*multiplexer,
                    fs_snapshots,
                    tui_config.clone(),
                    auto_name.as_deref(),
                )
                .await
            }
            // Auto mode: inside AH's own tmux (or another supported
            // multiplexer) — run the dashboard directly.
            (true, MultiplexerChoice::InSupportedMultiplexer(multiplexer_type)) => {
                tracing::info!(
                   multiplexer_type = ?multiplexer_type,
                   "Detected multiplexer environment, launching dashboard directly"
                );
                // Use the detected multiplexer for task management
                let multiplexer_type = Some(multiplexer_type.clone());
                let deps = Self::create_dashboard_dependencies(
                    repo.clone(),
                    self.remote_server.clone(),
                    self.api_key.clone(),
                    self.bearer_token.clone(),
                    multiplexer_type,
                    Some(fs_snapshots),
                    Some(experimental_features),
                    repositories_config.clone(),
                    tui_config,
                )
                .await?;
                Self::run_dashboard_with_runtime_bindings(deps).await
            }
            (true, MultiplexerChoice::InSupportedTerminal) => {
                tracing::info!(
                    "Detected supported terminal environment, launching dashboard directly"
                );
                let deps = Self::create_dashboard_dependencies(
                    repo.clone(),
                    self.remote_server.clone(),
                    self.api_key.clone(),
                    self.bearer_token.clone(),
                    None,
                    Some(fs_snapshots),
                    Some(experimental_features),
                    repositories_config.clone(),
                    tui_config,
                )
                .await?;
                Self::run_dashboard_with_runtime_bindings(deps).await
            }
            (true, MultiplexerChoice::UnsupportedEnvironment) => {
                // Not in a supported environment, create a multiplexer session
                let multiplexer = self.create_multiplexer(&tui_config)?;
                self.create_and_enter_multiplexer_session(
                    repo,
                    &*multiplexer,
                    fs_snapshots,
                    tui_config.clone(),
                    auto_name.as_deref(),
                )
                .await
            }
            // Explicit multiplexer type specified (via CLI flag or config
            // preference) — always create/manage a multiplexer session.
            (false, _) => {
                let multiplexer = self.create_multiplexer(&tui_config)?;
                self.create_and_enter_multiplexer_session(
                    repo,
                    &*multiplexer,
                    fs_snapshots,
                    tui_config.clone(),
                    auto_name.as_deref(),
                )
                .await
            }
        }
    }

    /// Create the appropriate multiplexer instance based on configuration.
    ///
    /// Resolution order:
    /// 1. Explicit `--multiplexer` CLI flag (if not `Auto`).
    /// 2. `multiplexer` key in the TUI config file.
    /// 3. Auto-detection fallback (defaults to tmux).
    fn create_multiplexer(&self, config: &TuiConfig) -> Result<Box<dyn Multiplexer>> {
        // Resolve the effective multiplexer: skip Auto (treat like absent) and
        // fall back to config file, then finally to auto-detection.
        let selection: Option<TerminalMultiplexer> =
            self.multiplexer.clone().filter(|m| !m.is_auto()).or_else(|| {
                config.multiplexer.as_ref().and_then(|mux_name| {
                    match mux_name.to_lowercase().as_str() {
                        "tmux" => Some(TerminalMultiplexer::Tmux),
                        "zellij" => Some(TerminalMultiplexer::Zellij),
                        "screen" => Some(TerminalMultiplexer::Screen),
                        // "auto" and unrecognized values fall through to auto-detection
                        _ => None,
                    }
                })
            });

        match selection {
            None | Some(TerminalMultiplexer::Auto) => {
                // Auto-detection: default to tmux (highest priority)
                Ok(Box::new(ah_mux::TmuxMultiplexer::default()))
            }
            Some(TerminalMultiplexer::Tmux) => Ok(Box::new(ah_mux::TmuxMultiplexer::default())),
            Some(TerminalMultiplexer::Zellij) => Ok(Box::new(ah_mux::ZellijMultiplexer::new()?)),
            Some(TerminalMultiplexer::Screen) => Ok(Box::new(ah_mux::ScreenMultiplexer::new()?)),
        }
    }

    /// Create a new multiplexer session and enter it.
    ///
    /// Delegates to [`Multiplexer::start_session`] which:
    /// - For session-based multiplexers (tmux, screen, zellij): creates a
    ///   named session, runs the dashboard command inside it, and attaches
    ///   the current terminal. The call blocks until the user detaches.
    ///
    /// `auto_name` overrides `self.name` when the caller auto-generated an
    /// instance name for multi-dashboard isolation (see auto-detection in
    /// `run_with_multiplexer`).
    async fn create_and_enter_multiplexer_session(
        &self,
        _repo: Option<String>,
        multiplexer: &dyn Multiplexer,
        fs_snapshots: FsSnapshotsType,
        _tui_config: TuiConfig,
        auto_name: Option<&str>,
    ) -> Result<()> {
        if !multiplexer.is_available() {
            anyhow::bail!(
                "Multiplexer '{}' is not available on this system",
                multiplexer.id()
            );
        }

        tracing::info!(
            multiplexer_id = %multiplexer.id(),
            "Starting multiplexer session for agent-harbor"
        );

        // Resolve the effective instance name: auto-generated name takes
        // priority over the explicit --name flag (the latter is already None
        // when auto-detection kicked in).
        let effective_name: Option<&str> = auto_name.or(self.name.as_deref());

        let dashboard_cmd =
            self.build_dashboard_command_with_globals(&fs_snapshots, effective_name);
        let is_tmux = multiplexer.id() == "tmux";
        let started_inside_tmux = is_tmux && std::env::var_os("TMUX").is_some();
        let cwd = std::env::current_dir()?;

        // Capture selected env vars to inject into the multiplexer session.
        //
        // This keeps the launched dashboard aligned with the current shell context even when the
        // tmux server is long-lived and has stale environment values.
        let path_var = std::env::var("PATH").ok();
        let colorterm_var = std::env::var("COLORTERM").ok().and_then(|val| {
            let trimmed = val.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        });
        let colorterm_var = colorterm_var.or_else(|| {
            let termname = ah_mux::TmuxMultiplexer::default()
                .client_termname()
                .or_else(|| std::env::var("TERM").ok())?;
            let termname = termname.trim();
            if termname.is_empty() {
                return None;
            }
            let term_lower = termname.to_ascii_lowercase();
            let likely_truecolor = term_lower.contains("xterm")
                || term_lower.contains("tmux")
                || term_lower.contains("screen")
                || term_lower.contains("kitty")
                || term_lower.contains("wezterm")
                || term_lower.contains("ghostty")
                || term_lower.contains("alacritty")
                || term_lower.contains("foot");
            likely_truecolor.then_some("truecolor".to_string())
        });
        let mut env_owned: Vec<(String, String)> = Vec::new();
        let mut env_seen = std::collections::HashSet::new();
        let mut push_env = |key: &str, value: String| {
            let value = value.trim().to_string();
            if value.is_empty() {
                return;
            }
            if env_seen.insert(key.to_string()) {
                env_owned.push((key.to_string(), value));
            }
        };

        // Preserve binary discovery and terminal color capabilities.
        if let Some(path) = path_var {
            push_env("PATH", path);
        }
        if let Some(colorterm) = colorterm_var {
            push_env("COLORTERM", colorterm);
        }

        // Preserve user/session context so downstream agent CLIs can find local login state.
        for key in [
            "HOME",
            "USER",
            "LOGNAME",
            "SHELL",
            // TERM must reach the tmux session so crossterm/ratatui can
            // detect color capabilities. Without it, fresh SSH sessions
            // crash because TERM is unset.
            "TERM",
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_RUNTIME_DIR",
            // Desktop/session bus vars needed for OAuth/keyring-backed auth flows.
            "DBUS_SESSION_BUS_ADDRESS",
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "XAUTHORITY",
            "XDG_CURRENT_DESKTOP",
            "BROWSER",
            "SSH_AUTH_SOCK",
        ] {
            if let Ok(value) = std::env::var(key) {
                push_env(key, value);
            }
        }
        // Ensure AH_TMUX_SOCKET is set so the dashboard child process (and its
        // `ah_mux::tmux::resolve_tmux_socket()`) uses the same named socket as the
        // launcher. The `AH_*` loop below will pick it up automatically.
        let tmux_socket = ah_mux::tmux::resolve_tmux_socket();
        #[allow(clippy::disallowed_methods)]
        {
            std::env::set_var("AH_TMUX_SOCKET", &tmux_socket);
        }

        for (key, value) in std::env::vars() {
            if key.starts_with("AH_") || key.starts_with("CLAUDE_") || key.starts_with("CODEX_") {
                push_env(&key, value);
            }
        }

        let env_refs: Vec<(&str, &str)> =
            env_owned.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();

        // Derive the session name from the effective instance name (either
        // explicit --name or auto-generated) so each dashboard gets its own
        // tmux session.
        let session_name = match effective_name {
            Some(n) => format!("agent-harbor-{n}"),
            None => "agent-harbor".to_string(),
        };

        // Pre-session setup: let each multiplexer implementation handle its
        // own preparation (tmux: truecolor pre-attach; Zellij: KDL config
        // generation; others: no-op by default).
        let setup_opts = SessionSetupOptions {
            dashboard_command: Some(&dashboard_cmd),
            cwd: Some(&cwd),
            env: if env_refs.is_empty() {
                None
            } else {
                Some(&env_refs)
            },
        };
        let setup_result = multiplexer
            .prepare_session(&session_name, &setup_opts)
            .map_err(|e| anyhow::anyhow!("Failed to prepare multiplexer session: {}", e))?;

        // Merge extra env vars from prepare_session (e.g. Zellij config path)
        // into the session environment, deduplicating against what we already have.
        for (key, value) in &setup_result.extra_env {
            if env_seen.insert(key.clone()) {
                env_owned.push((key.clone(), value.clone()));
            }
        }

        // Rebuild the env_refs slice after merging extra_env from prepare_session.
        let env_refs: Vec<(&str, &str)> =
            env_owned.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();

        // Rebuild WindowOptions with the updated env_refs.
        let window_opts = WindowOptions {
            title: Some("ah-dashboard"),
            cwd: Some(&cwd),
            profile: None,
            init_command: if is_tmux {
                Some(dashboard_cmd.as_str())
            } else {
                None
            },
            focus: true,
            env: if env_refs.is_empty() {
                None
            } else {
                Some(&env_refs)
            },
        };

        // Start (or attach to) the multiplexer session with the dashboard
        // command.  For session-based multiplexers this blocks until the
        // user detaches; for terminal emulators it returns immediately.
        multiplexer
            .start_session(&session_name, Some(&dashboard_cmd), &window_opts)
            .map_err(|e| anyhow::anyhow!("Failed to start multiplexer session: {}", e))?;

        tracing::info!(
            multiplexer_id = %multiplexer.id(),
            "Multiplexer session ended"
        );

        // Post-start attach/switch: each multiplexer handles its own
        // attach logic (tmux: TTY attach with fallbacks; Zellij: already
        // blocked in start_session; others: NotApplicable).
        if Self::should_post_attach(multiplexer, started_inside_tmux) {
            let window_target = match Self::tmux_current_window_target(&session_name) {
                Ok(target) => target,
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        session_name = %session_name,
                        "Failed to resolve multiplexer dashboard window target"
                    );
                    None
                }
            };
            let dashboard_target = window_target.unwrap_or_else(|| session_name.clone());

            tracing::info!(
                multiplexer_id = %multiplexer.id(),
                session_name = %session_name,
                dashboard_target = %dashboard_target,
                "Attaching to multiplexer session"
            );

            match multiplexer.attach_or_switch_session(&session_name, &dashboard_target) {
                Ok(AttachOutcome::Attached) => {
                    tracing::info!("Multiplexer session attached and then detached");
                }
                Ok(AttachOutcome::Skipped(msg)) => {
                    tracing::warn!(%msg, "Multiplexer attach skipped");
                    #[allow(clippy::disallowed_methods)]
                    {
                        eprintln!("{msg}");
                    }
                }
                Ok(AttachOutcome::NotApplicable) => {
                    // Multiplexer handled attach inside start_session (e.g. Zellij).
                }
                Err(err) => {
                    return Err(anyhow::anyhow!("Failed to attach to multiplexer session: {}", err));
                }
            }
        }

        // Keep temp_guards alive until after the session ends. Dropping them
        // here (after start_session + attach_or_switch_session have both
        // returned) is safe because the session is no longer running.
        drop(setup_result.temp_guards);

        Ok(())
    }

    /// Build the command to run the dashboard inside a multiplexer session.
    ///
    /// The returned command uses the `tui dashboard` subcommand which
    /// launches the TUI directly without multiplexer session management.
    /// The multiplexer flag is intentionally **not** included because:
    ///
    /// 1. The `dashboard` subcommand does not accept `--multiplexer`.
    /// 2. The dashboard running inside the session auto-detects the
    ///    multiplexer environment (e.g. `$TMUX`, `$ZELLIJ_SESSION_NAME`).
    /// 3. Including `--multiplexer` would trigger another
    ///    `create_and_enter_multiplexer_session` call, creating an
    ///    infinite nesting loop.
    ///
    /// `effective_name` overrides `self.name` — it carries either the explicit
    /// `--name` flag or the auto-generated instance name for multi-dashboard
    /// isolation.
    fn build_dashboard_command_with_globals(
        &self,
        fs_snapshots: &FsSnapshotsType,
        effective_name: Option<&str>,
    ) -> String {
        let mut cmd = format!(
            "{} --fs-snapshots {} tui dashboard",
            std::env::current_exe().unwrap().display(),
            fs_snapshots.as_config_str()
        );

        if let Some(ref remote_server) = self.remote_server {
            cmd.push_str(&format!(" --remote-server {}", remote_server));
        }

        if let Some(ref api_key) = self.api_key {
            cmd.push_str(&format!(" --api-key {}", api_key));
        }

        if let Some(ref bearer_token) = self.bearer_token {
            cmd.push_str(&format!(" --bearer-token {}", bearer_token));
        }

        // Propagate --name so the dashboard subprocess inherits instance identity
        // and can set its own AH_TMUX_SOCKET / AH_INSTANCE_NAME on startup.
        if let Some(instance_name) = effective_name {
            cmd.push_str(&format!(" --name {}", instance_name));
        }

        cmd
    }

    /// Run the dashboard with runtime bindings for the active multiplexer.
    ///
    /// Detects the active multiplexer from environment variables (`$TMUX`,
    /// `$ZELLIJ_SESSION_NAME`) and calls `install_runtime_bindings()` through
    /// the `Multiplexer` trait before launching the dashboard. This ensures
    /// key/mouse bindings, truecolor settings, and other runtime configuration
    /// are installed regardless of which multiplexer is in use.
    async fn run_dashboard_with_runtime_bindings(deps: TuiDependencies) -> Result<()> {
        if let Err(err) = Self::install_runtime_bindings_for_active_multiplexer() {
            tracing::warn!(error = %err, "Failed to install multiplexer runtime dashboard bindings");
        }
        run_dashboard(deps).await.map_err(|e| anyhow::anyhow!("TUI error: {}", e))
    }

    /// Detect the active multiplexer from the environment and install runtime bindings.
    ///
    /// Checks `$TMUX` for tmux, `$ZELLIJ_SESSION_NAME` for Zellij. Returns `Ok(())`
    /// silently when no multiplexer is detected (e.g. running in a plain terminal).
    fn install_runtime_bindings_for_active_multiplexer() -> Result<()> {
        if std::env::var_os("TMUX").is_some() {
            // Inside tmux: resolve session:window target and install bindings.
            let output = ah_mux::tmux::tmux_command()
                .args(["display-message", "-p", "#{session_name}:#{window_index}"])
                .output()
                .context("Failed to query current tmux window target")?;
            if !output.status.success() {
                anyhow::bail!("tmux display-message failed while discovering dashboard window");
            }

            let dashboard_target = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if dashboard_target.is_empty() {
                anyhow::bail!("tmux returned an empty dashboard target");
            }

            let session_name = dashboard_target.split(':').next().unwrap_or("").trim();
            if session_name.is_empty() {
                anyhow::bail!(
                    "failed to parse tmux session name from {}",
                    dashboard_target
                );
            }

            let mux = ah_mux::TmuxMultiplexer::default();
            mux.install_runtime_bindings(session_name, &dashboard_target)
                .map_err(|e| anyhow::anyhow!("Failed to install tmux runtime bindings: {}", e))?;

            return Ok(());
        }

        if std::env::var_os("ZELLIJ_SESSION_NAME").is_some() {
            // Inside Zellij: use session name from env and install bindings.
            let session_name =
                std::env::var("ZELLIJ_SESSION_NAME").unwrap_or_else(|_| String::new());
            if session_name.is_empty() {
                anyhow::bail!("ZELLIJ_SESSION_NAME is set but empty");
            }

            // Zellij doesn't have a window:index target concept like tmux;
            // pass the session name as the dashboard target.
            let mux = ah_mux::ZellijMultiplexer::new()
                .map_err(|e| anyhow::anyhow!("Failed to create Zellij multiplexer: {}", e))?;
            mux.install_runtime_bindings(&session_name, &session_name)
                .map_err(|e| anyhow::anyhow!("Failed to install Zellij runtime bindings: {}", e))?;

            return Ok(());
        }

        // No recognized multiplexer environment detected; skip silently.
        Ok(())
    }


    /// Determine whether post-start attach/switch is needed.
    ///
    /// For tmux: only needed when we were already inside tmux (nested launch),
    /// because `start_session` in that case creates a detached session and
    /// returns immediately without blocking.
    /// For other multiplexers (Zellij, screen): `start_session` already blocks
    /// until the user detaches, so post-attach is not needed.
    fn should_post_attach(multiplexer: &dyn Multiplexer, started_inside_tmux: bool) -> bool {
        multiplexer.id() == "tmux" && started_inside_tmux
    }

    fn tmux_current_window_target(session_name: &str) -> Result<Option<String>> {
        let output = ah_mux::tmux::tmux_command()
            .args([
                "display-message",
                "-p",
                "-t",
                session_name,
                "#{session_name}:#{window_index}",
            ])
            .output()
            .with_context(|| {
                format!("Failed to query tmux current window target for session {session_name}")
            })?;
        if !output.status.success() {
            return Ok(None);
        }

        let target = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if target.is_empty() {
            Ok(None)
        } else {
            Ok(Some(target))
        }
    }


    #[allow(clippy::too_many_arguments)]
    pub async fn get_tui_dependencies(
        repo: Option<String>,
        remote_server: Option<String>,
        api_key: Option<String>,
        bearer_token: Option<String>,
        multiplexer: Option<ah_domain_types::MultiplexerType>,
        fs_snapshots: Option<FsSnapshotsType>,
        experimental_features: Option<Vec<ExperimentalFeature>>,
        repositories_config: Option<RepositoriesConfig>,
        tui_config: ah_tui::tui_config::TuiConfig,
    ) -> Result<TuiDependencies> {
        let fs_snapshots = fs_snapshots.unwrap_or(FsSnapshotsType::Auto);
        let experimental_features = experimental_features.unwrap_or_default();
        let repositories_config = repositories_config.unwrap_or_else(load_repositories_config);

        // Validate arguments
        if api_key.is_some() && bearer_token.is_some() {
            anyhow::bail!("Cannot specify both --api-key and --bearer-token");
        }

        if (api_key.is_some() || bearer_token.is_some()) && remote_server.is_none() {
            anyhow::bail!("--remote-server is required when using authentication");
        }

        // Resolve repository path via registry with filesystem fallback
        // Note: Registry-based resolution is now handled through DatabaseManager,
        // so we pass None here and fall back to filesystem resolution
        let workspace_dir =
            resolve_repository_path(None, repo.as_deref()).await.unwrap_or_else(|_| {
                // Fallback to filesystem path if resolution fails
                repo.as_ref().map(std::path::PathBuf::from).unwrap_or_else(|| {
                    std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
                })
            });

        // Detect repository — gracefully handle non-repo directories so the
        // dashboard can launch from any working directory.
        let vcs_repo = VcsRepo::new(&workspace_dir).ok();
        let current_repository = vcs_repo.as_ref().map(|r| r.root().to_string_lossy().to_string());

        if vcs_repo.is_none() {
            tracing::info!(
                workspace = %workspace_dir.display(),
                "No git repository detected — launching with empty workspace files"
            );
        }

        // Create database manager for enumerators
        let db_manager = ah_core::DatabaseManager::new()
            .await
            .expect("Failed to create database manager");

        // Register the detected repository in the database (if present).
        // Ignore errors — repository might already be registered.
        if let Some(ref repo) = vcs_repo {
            let _ = db_manager.get_or_create_repo(repo).await;
            // Ensure the repo is also in the repository_catalog table so the
            // repository selector modal can find it.
            let _ = db_manager.ensure_in_repository_catalog(repo).await;
        }

        // Create agent catalogs
        let remote_catalog = if let Some(server_url) = remote_server.clone() {
            let remote_config = ah_core::RemoteAgentCatalogConfig {
                rest_server_url: server_url,
                cache_ttl: std::time::Duration::from_secs(300), // 5 minutes
                max_retries: 3,
                retry_delay: std::time::Duration::from_millis(500),
            };
            Some(Arc::new(ah_core::RemoteAgentCatalog::new(remote_config)))
        } else {
            None
        };

        let local_config = ah_core::LocalAgentCatalogConfig {
            executable_paths: vec![], // Use PATH
            health_check_timeout: std::time::Duration::from_secs(5),
            query_third_party_apis: false,                  // For now
            cache_ttl: std::time::Duration::from_secs(300), // 5 minutes
            experimental_features: experimental_features.clone(),
        };
        let local_catalog = Arc::new(ah_core::LocalAgentCatalog::new(local_config));

        // Create enumerator - use remote catalog if available, otherwise local
        let agents_enumerator: Arc<dyn ah_core::AgentsEnumerator> =
            if let Some(remote) = remote_catalog {
                remote as Arc<dyn ah_core::AgentsEnumerator>
            } else {
                local_catalog as Arc<dyn ah_core::AgentsEnumerator>
            };

        // Create service dependencies based on remote server configuration
        let deps = if let Some(server_url) = remote_server {
            // Remote server mode
            tracing::info!(server_url = %server_url, "Connecting to remote server");

            // Create authentication config
            let auth = if let Some(api_key) = api_key {
                AuthConfig::with_api_key(api_key)
            } else if let Some(bearer_token) = bearer_token {
                AuthConfig::with_bearer(bearer_token)
            } else {
                AuthConfig::default()
            };

            // Create REST client
            let rest_client = ah_rest_client::RestClient::from_url(&server_url, auth)?;

            // Use RestTaskManager for remote mode
            let task_manager: Arc<dyn ah_core::TaskManager> = Arc::new(
                ah_core::rest_task_manager::GenericRestTaskManager::new(rest_client.clone()),
            );

            // Use RemoteWorkspaceFilesEnumerator for remote mode
            let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
                Arc::new(RemoteWorkspaceFilesEnumerator::new(
                    rest_client.clone(),
                    current_repository.clone().unwrap_or_else(|| "unknown".to_string()),
                ));
            let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
                Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
            let workspace_terms: Arc<dyn WorkspaceTermsEnumerator> = Arc::new(
                DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
            );

            // Create remote enumerators for remote mode
            let repositories_enumerator: Arc<dyn ah_core::RepositoriesEnumerator> = Arc::new(
                ah_core::RemoteRepositoriesEnumerator::new(rest_client.clone(), server_url.clone()),
            );
            let branches_enumerator: Arc<dyn ah_core::BranchesEnumerator> = Arc::new(
                ah_core::RemoteBranchesEnumerator::new(rest_client.clone(), server_url.clone()),
            );
            Ok(TuiDependencies {
                workspace_files,
                workspace_workflows,
                workspace_terms,
                task_manager,
                repositories_enumerator,
                branches_enumerator,
                agents_enumerator: agents_enumerator.clone(),
                settings: Settings::from_config().unwrap_or_else(|_| Settings::default()),
                tui_config,
                current_repository,
                experimental_features,
                terminal_config: None,
            })
        } else {
            // Local mode
            tracing::info!("Running in local mode");

            // Create local service dependencies
            let workspace_dir =
                std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));

            // Detect current repository — use EmptyWorkspaceFilesEnumerator
            // when outside a git repo so the dashboard still launches.
            let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
                match VcsRepo::new(&workspace_dir) {
                    Ok(vcs_repo) => Arc::new(vcs_repo),
                    Err(_) => Arc::new(EmptyWorkspaceFilesEnumerator),
                };
            let config = WorkflowConfig::default();
            let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> = Arc::new(
                WorkflowProcessor::for_repo(config, &workspace_dir)
                    .unwrap_or_else(|_| WorkflowProcessor::new(WorkflowConfig::default())),
            );
            let workspace_terms: Arc<dyn WorkspaceTermsEnumerator> = Arc::new(
                DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
            );

            // Load settings early to get MCP config path for task manager
            let settings = Settings::from_config().unwrap_or_else(|_| Settings::default());
            let mcp_config_path = settings.mcp_config_path();

            // Use shared task manager initialization
            let recording_disabled = matches!(fs_snapshots, FsSnapshotsType::Disable);
            let multiplexer_preference = match multiplexer {
                Some(multiplexer_type) => multiplexer_type,
                None => {
                    // Check TUI config for preferred multiplexer.
                    // `to_core_type()` returns None for Auto, so flatten with
                    // `and_then` to fall through to auto-detection in that case.
                    let configured_mux = tui_config
                        .multiplexer
                        .as_ref()
                        .and_then(|s| TerminalMultiplexer::from_str(s, true).ok())
                        .and_then(|arg| arg.to_core_type());

                    if let Some(mux) = configured_mux {
                        tracing::info!(multiplexer = ?mux, "Using configured multiplexer");
                        mux
                    } else {
                        // Auto detection: run detection logic
                        let terminal_envs = detection::detect_terminal_environments();
                        let choice = ah_core::determine_multiplexer_choice(&terminal_envs);
                        match choice {
                            ah_core::MultiplexerChoice::InSupportedMultiplexer(
                                multiplexer_type,
                            ) => {
                                tracing::info!(
                                    multiplexer_type = ?multiplexer_type,
                                    "Auto-detected multiplexer for task manager"
                                );
                                multiplexer_type
                            }
                            ah_core::MultiplexerChoice::InSupportedTerminal => {
                                tracing::info!(
                                    "Auto-detected supported terminal, using tmux for task manager"
                                );
                                ah_domain_types::MultiplexerType::Tmux
                            }
                            ah_core::MultiplexerChoice::UnsupportedEnvironment => {
                                tracing::warn!(
                                    "Unsupported terminal environment, defaulting to tmux for task manager"
                                );
                                ah_domain_types::MultiplexerType::Tmux
                            }
                        }
                    }
                }
            };

            #[allow(clippy::disallowed_methods)]
            let task_manager = ah_core::create_local_task_manager_with_multiplexer(
                ah_core::TaskManagerConfig {
                    recording_disabled,
                    config_file: None, // Use default configuration
                    mcp_config_path,
                    tui_user_shell: tui_config.editor.clone(),
                    snapshot_provider: None,
                },
                multiplexer_preference,
            )
            .await
            .unwrap_or_else(|e| {
                // Handle multi-line error messages properly by printing each line
                eprintln!("Failed to create local task manager:");
                for line in e.split('\n') {
                    eprintln!("  {}", line);
                }
                std::process::exit(1);
            });

            // Create local enumerators for local mode. This wires local provider discovery
            // into dashboard startup so scan_paths/scan_on_startup are honored.
            let repositories_enumerator: Arc<dyn ah_core::RepositoriesEnumerator> = Arc::new(
                create_local_repositories_enumerator(&db_manager, &repositories_config).await?,
            );
            let branches_enumerator: Arc<dyn ah_core::BranchesEnumerator> =
                Arc::new(ah_core::LocalBranchesEnumerator::new(db_manager.clone()));

            Ok(TuiDependencies {
                workspace_files,
                workspace_workflows,
                workspace_terms,
                task_manager,
                repositories_enumerator,
                branches_enumerator,
                agents_enumerator: agents_enumerator.clone(),
                settings,
                tui_config,
                current_repository,
                experimental_features,
                terminal_config: None,
            })
        };
        deps
    }

    /// Lightweight dependency builder for headless recordings where no TUI viewer is rendered.
    /// Avoids multiplexer/LocalTaskManager initialization that requires terminal remote control.
    pub async fn get_headless_record_dependencies(
        repo: Option<String>,
        experimental_features: Option<Vec<ExperimentalFeature>>,
        repositories_config: Option<RepositoriesConfig>,
        tui_config: ah_tui::tui_config::TuiConfig,
    ) -> Result<TuiDependencies> {
        let experimental_features = experimental_features.unwrap_or_default();
        let repositories_config = repositories_config.unwrap_or_else(load_repositories_config);

        // Get workspace directory for repository detection
        let workspace_dir = if let Some(repo_path) = repo {
            std::path::PathBuf::from(repo_path)
        } else {
            std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
        };

        // Detect repository — gracefully handle non-repo directories.
        let vcs_repo = VcsRepo::new(&workspace_dir).ok();
        let current_repository = vcs_repo.as_ref().map(|r| r.root().to_string_lossy().to_string());

        if vcs_repo.is_none() {
            tracing::info!(
                workspace = %workspace_dir.display(),
                "No git repository detected — headless recording with empty workspace files"
            );
        }

        // Create database manager for enumerators and register repo (if present)
        let db_manager = ah_core::DatabaseManager::new()
            .await
            .expect("Failed to create database manager");
        if let Some(ref repo) = vcs_repo {
            let _ = db_manager.get_or_create_repo(repo).await;
            let _ = db_manager.ensure_in_repository_catalog(repo).await;
        }

        // Local agent catalog (matches behaviour of normal local mode, but without mux)
        let local_config = ah_core::LocalAgentCatalogConfig {
            executable_paths: vec![], // Use PATH
            health_check_timeout: std::time::Duration::from_secs(5),
            query_third_party_apis: false,
            cache_ttl: std::time::Duration::from_secs(300),
            experimental_features: experimental_features.clone(),
        };
        let local_catalog = Arc::new(ah_core::LocalAgentCatalog::new(local_config));
        let agents_enumerator: Arc<dyn ah_core::AgentsEnumerator> = local_catalog;

        let workspace_files: Arc<dyn WorkspaceFilesEnumerator> = match vcs_repo {
            Some(repo) => Arc::new(repo),
            None => Arc::new(EmptyWorkspaceFilesEnumerator),
        };
        let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> = Arc::new(
            WorkflowProcessor::for_repo(WorkflowConfig::default(), &workspace_dir)
                .unwrap_or_else(|_| WorkflowProcessor::new(WorkflowConfig::default())),
        );
        let workspace_terms: Arc<dyn WorkspaceTermsEnumerator> = Arc::new(
            DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
        );

        let repositories_enumerator: Arc<dyn ah_core::RepositoriesEnumerator> = Arc::new(
            create_local_repositories_enumerator(&db_manager, &repositories_config).await?,
        );
        let branches_enumerator: Arc<dyn ah_core::BranchesEnumerator> =
            Arc::new(ah_core::LocalBranchesEnumerator::new(db_manager.clone()));

        let task_manager: Arc<dyn ah_core::TaskManager> = NullTaskManager::new();

        Ok(TuiDependencies {
            workspace_files,
            workspace_workflows,
            workspace_terms,
            task_manager,
            repositories_enumerator,
            branches_enumerator,
            agents_enumerator,
            settings: Settings::from_config().unwrap_or_else(|_| Settings::default()),
            tui_config,
            current_repository,
            experimental_features,
            terminal_config: None,
        })
    }

    /// Create TUI dependencies for the dashboard
    #[allow(clippy::too_many_arguments)]
    async fn create_dashboard_dependencies(
        repo: Option<String>,
        remote_server: Option<String>,
        api_key: Option<String>,
        bearer_token: Option<String>,
        multiplexer: Option<ah_domain_types::MultiplexerType>,
        fs_snapshots: Option<FsSnapshotsType>,
        experimental_features: Option<Vec<ExperimentalFeature>>,
        repositories_config: Option<RepositoriesConfig>,
        tui_config: ah_tui::tui_config::TuiConfig,
    ) -> Result<TuiDependencies> {
        Self::get_tui_dependencies(
            repo,
            remote_server,
            api_key,
            bearer_token,
            multiplexer,
            fs_snapshots,
            experimental_features,
            repositories_config,
            tui_config,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::RepositoriesEnumerator;
    use ah_local_db::connection::Database;
    use ah_mux_core::{CommandOptions, PaneId, WindowId};
    use std::sync::{Mutex, OnceLock};

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    fn env_lock() -> &'static Mutex<()> {
        ENV_LOCK.get_or_init(|| Mutex::new(()))
    }

    struct EnvVarGuard {
        key: &'static str,
        previous: Option<String>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let previous = std::env::var(key).ok();
            std::env::set_var(key, value);
            Self { key, previous }
        }

        fn unset(key: &'static str) -> Self {
            let previous = std::env::var(key).ok();
            std::env::remove_var(key);
            Self { key, previous }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            if let Some(previous) = &self.previous {
                std::env::set_var(self.key, previous);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    fn setup_fake_tmux() -> (
        std::path::PathBuf,
        std::path::PathBuf,
        EnvVarGuard,
        EnvVarGuard,
    ) {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("valid system time")
            .as_nanos();
        let fake_tmux_dir = std::env::temp_dir().join(format!(
            "ah-cli-fake-tmux-{}-{}",
            std::process::id(),
            unique
        ));
        std::fs::create_dir_all(&fake_tmux_dir).expect("create fake tmux directory");

        let fake_tmux_log = fake_tmux_dir.join("tmux.log");
        let fake_tmux_bin = fake_tmux_dir.join("tmux");
        let fake_tmux_script = r#"#!/usr/bin/env bash
set -euo pipefail
: "${FAKE_TMUX_LOG_FILE:?}"
printf '%s\n' "$*" >> "$FAKE_TMUX_LOG_FILE"
if [[ " $* " == *" display-message "* ]]; then
  status="${FAKE_TMUX_DISPLAY_MESSAGE_STATUS:-0}"
  if [ "$status" != "0" ]; then
    exit "$status"
  fi
  if [ -n "${FAKE_TMUX_DISPLAY_MESSAGE_OUTPUT:-}" ]; then
    printf '%s\n' "$FAKE_TMUX_DISPLAY_MESSAGE_OUTPUT"
  fi
  exit 0
fi
"#;
        std::fs::write(&fake_tmux_bin, fake_tmux_script).expect("write fake tmux script");
        #[cfg(unix)]
        {
            let mut perms =
                std::fs::metadata(&fake_tmux_bin).expect("fake tmux metadata").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&fake_tmux_bin, perms).expect("set fake tmux permissions");
        }

        let path_with_fake_tmux = match std::env::var("PATH") {
            Ok(existing_path) => format!("{}:{}", fake_tmux_dir.display(), existing_path),
            Err(_) => fake_tmux_dir.display().to_string(),
        };
        let path_guard = EnvVarGuard::set("PATH", &path_with_fake_tmux);
        let fake_log_path = fake_tmux_log.display().to_string();
        let fake_log_guard = EnvVarGuard::set("FAKE_TMUX_LOG_FILE", &fake_log_path);

        (fake_tmux_dir, fake_tmux_log, path_guard, fake_log_guard)
    }

    struct FakeTmuxSessionMultiplexer;

    impl Multiplexer for FakeTmuxSessionMultiplexer {
        fn id(&self) -> &'static str {
            "tmux"
        }

        fn is_available(&self) -> bool {
            true
        }

        fn version(&self) -> Option<String> {
            None
        }

        fn open_window(&self, _opts: &WindowOptions) -> Result<WindowId, ah_mux_core::MuxError> {
            Err(ah_mux_core::MuxError::NotAvailable("tmux"))
        }

        fn split_pane(
            &self,
            _window: Option<&WindowId>,
            _target: Option<&PaneId>,
            _dir: ah_mux_core::SplitDirection,
            _percent: Option<u8>,
            _opts: &CommandOptions,
            _initial_cmd: Option<&str>,
        ) -> Result<PaneId, ah_mux_core::MuxError> {
            Err(ah_mux_core::MuxError::NotAvailable("tmux"))
        }

        fn run_command(
            &self,
            _pane: &PaneId,
            _cmd: &str,
            _opts: &CommandOptions,
        ) -> Result<(), ah_mux_core::MuxError> {
            Err(ah_mux_core::MuxError::NotAvailable("tmux"))
        }

        fn focus_window(&self, _window: &WindowId) -> Result<(), ah_mux_core::MuxError> {
            Err(ah_mux_core::MuxError::NotAvailable("tmux"))
        }

        fn focus_pane(&self, _pane: &PaneId) -> Result<(), ah_mux_core::MuxError> {
            Err(ah_mux_core::MuxError::NotAvailable("tmux"))
        }

        fn list_windows(
            &self,
            _title_substr: Option<&str>,
        ) -> Result<Vec<WindowId>, ah_mux_core::MuxError> {
            Err(ah_mux_core::MuxError::NotAvailable("tmux"))
        }

        fn list_panes(&self, _window: &WindowId) -> Result<Vec<PaneId>, ah_mux_core::MuxError> {
            Err(ah_mux_core::MuxError::NotAvailable("tmux"))
        }

        fn start_session(
            &self,
            _session_name: &str,
            _command: Option<&str>,
            _opts: &WindowOptions,
        ) -> Result<(), ah_mux_core::MuxError> {
            Ok(())
        }
    }

    #[test]
    fn post_attach_only_runs_for_tmux_nested_launch() {
        let tmux_mux = ah_mux::TmuxMultiplexer::default();
        assert!(
            !TuiArgs::should_post_attach(&tmux_mux, false),
            "launcher must not re-attach after start_session already blocked outside tmux"
        );
        assert!(
            TuiArgs::should_post_attach(&tmux_mux, true),
            "launcher must switch clients when start_session returned immediately inside tmux"
        );

        // Non-tmux multiplexers should never need post-attach regardless of
        // the started_inside flag.
        let zellij_mux =
            ah_mux::ZellijMultiplexer::new().expect("zellij multiplexer creation");
        assert!(
            !TuiArgs::should_post_attach(&zellij_mux, false),
            "Zellij should not post-attach (start_session blocks)"
        );
        assert!(
            !TuiArgs::should_post_attach(&zellij_mux, true),
            "Zellij should not post-attach even when started inside tmux"
        );
    }

    #[test]
    fn tmux_current_window_target_reads_tmux_display_message() {
        let _env_guard = env_lock().lock().expect("env lock");
        let (fake_tmux_dir, fake_tmux_log, _path_guard, _fake_log_guard) = setup_fake_tmux();
        let _display_guard =
            EnvVarGuard::set("FAKE_TMUX_DISPLAY_MESSAGE_OUTPUT", "agent-harbor-35:7");

        let target = TuiArgs::tmux_current_window_target("agent-harbor-35")
            .expect("tmux current window query must succeed");
        assert_eq!(target.as_deref(), Some("agent-harbor-35:7"));

        let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
        assert!(
            tmux_log
                .contains("display-message -p -t agent-harbor-35 #{session_name}:#{window_index}"),
            "expected tmux display-message query in fake log"
        );

        let _ = std::fs::remove_dir_all(&fake_tmux_dir);
    }

    #[test]
    fn create_and_enter_multiplexer_session_outside_tmux_skips_post_attach() {
        let _env_guard = env_lock().lock().expect("env lock");
        let (_fake_tmux_dir, _fake_tmux_log, _path_guard, _fake_log_guard) = setup_fake_tmux();
        let _tmux_guard = EnvVarGuard::unset("TMUX");
        let _tmux_pane_guard = EnvVarGuard::unset("TMUX_PANE");
        let _ah_socket_guard = EnvVarGuard::set("AH_TMUX_SOCKET", "agent-harbor-35");

        let args = make_tui_args_with_name(None);
        let mux = FakeTmuxSessionMultiplexer;

        // When not inside tmux ($TMUX is unset), should_post_attach must return false
        // so the orchestrator does NOT attempt attach_or_switch_session after start_session.
        assert!(
            !TuiArgs::should_post_attach(&mux, false),
            "should_post_attach must return false when launched outside tmux"
        );

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build current-thread runtime");
        let result = runtime.block_on(async {
            args.create_and_enter_multiplexer_session(
                None,
                &mux,
                FsSnapshotsType::Auto,
                TuiConfig::default(),
                Some("35"),
            )
            .await
        });
        assert!(
            result.is_ok(),
            "expected session launch to succeed: {result:?}"
        );

        let _ = std::fs::remove_dir_all(&_fake_tmux_dir);
    }

    /// Verifies that when launched inside tmux (nested), the orchestrator resolves
    /// the dashboard window target and calls attach_or_switch_session through the
    /// Multiplexer trait. The FakeTmuxSessionMultiplexer returns NotApplicable
    /// (default trait impl), so the orchestrator completes without error.
    #[test]
    fn create_and_enter_multiplexer_session_inside_tmux_delegates_to_trait() {
        let _env_guard = env_lock().lock().expect("env lock");
        let (fake_tmux_dir, fake_tmux_log, _path_guard, _fake_log_guard) = setup_fake_tmux();
        let _display_guard =
            EnvVarGuard::set("FAKE_TMUX_DISPLAY_MESSAGE_OUTPUT", "agent-harbor-35:7");
        let _tmux_guard = EnvVarGuard::set("TMUX", "/tmp/tmux-1018/default,123,0");
        let _tmux_pane_guard = EnvVarGuard::set("TMUX_PANE", "%1");
        let _ah_socket_guard = EnvVarGuard::set("AH_TMUX_SOCKET", "agent-harbor-35");

        let args = make_tui_args_with_name(None);
        let mux = FakeTmuxSessionMultiplexer;

        // When inside tmux, should_post_attach must return true so that
        // attach_or_switch_session is called through the trait.
        assert!(
            TuiArgs::should_post_attach(&mux, true),
            "should_post_attach must return true for tmux when started inside tmux"
        );

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build current-thread runtime");
        let result = runtime.block_on(async {
            args.create_and_enter_multiplexer_session(
                None,
                &mux,
                FsSnapshotsType::Auto,
                TuiConfig::default(),
                Some("35"),
            )
            .await
        });
        assert!(
            result.is_ok(),
            "expected session launch to succeed: {result:?}"
        );

        // The orchestrator resolves the dashboard window target by calling
        // tmux display-message. With FakeTmuxSessionMultiplexer (default trait
        // impls), attach_or_switch_session returns NotApplicable and the
        // orchestrator completes without issuing additional tmux commands.
        let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
        let log_size = std::fs::metadata(&fake_tmux_log).map(|meta| meta.len()).unwrap_or(0);
        let log_hint = format!("{} ({} bytes)", fake_tmux_log.display(), log_size);

        assert!(
            tmux_log.contains("display-message -p -t agent-harbor-35"),
            "orchestrator must query the tmux dashboard window target (log: {log_hint})"
        );

        let _ = std::fs::remove_dir_all(&fake_tmux_dir);
    }

    #[test]
    fn create_and_enter_multiplexer_session_inside_tmux_skips_switch_when_target_missing() {
        let _env_guard = env_lock().lock().expect("env lock");
        let (fake_tmux_dir, fake_tmux_log, _path_guard, _fake_log_guard) = setup_fake_tmux();
        let _display_status_guard = EnvVarGuard::set("FAKE_TMUX_DISPLAY_MESSAGE_STATUS", "1");
        let _display_output_guard = EnvVarGuard::unset("FAKE_TMUX_DISPLAY_MESSAGE_OUTPUT");
        let _tmux_guard = EnvVarGuard::set("TMUX", "/tmp/tmux-1018/default,123,0");
        let _tmux_pane_guard = EnvVarGuard::set("TMUX_PANE", "%1");
        let _ah_socket_guard = EnvVarGuard::set("AH_TMUX_SOCKET", "agent-harbor-dev");

        let args = make_tui_args_with_name(None);
        let mux = FakeTmuxSessionMultiplexer;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build current-thread runtime");
        let result = runtime.block_on(async {
            args.create_and_enter_multiplexer_session(
                None,
                &mux,
                FsSnapshotsType::Auto,
                TuiConfig::default(),
                Some("dev"),
            )
            .await
        });
        assert!(
            result.is_ok(),
            "expected session launch to succeed even when target session is missing: {result:?}"
        );

        let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
        let log_size = std::fs::metadata(&fake_tmux_log).map(|meta| meta.len()).unwrap_or(0);
        let log_hint = format!("{} ({} bytes)", fake_tmux_log.display(), log_size);

        assert!(
            tmux_log
                .contains("display-message -p -t agent-harbor-dev #{session_name}:#{window_index}"),
            "inside-tmux launch must probe the target window before switching clients (log: {log_hint})"
        );
        assert!(
            !tmux_log.contains("switch-client -t agent-harbor-dev"),
            "launcher must not switch to a session target that tmux never created (log: {log_hint})"
        );
        assert!(
            !tmux_log.contains("@ah_dashboard_window"),
            "dashboard shortcut install must be skipped when the target session is unavailable (log: {log_hint})"
        );

        let _ = std::fs::remove_dir_all(&fake_tmux_dir);
    }

    // Tests for tmux-specific helper functions (install_dashboard_shortcut,
    // install_mouse_bindings, install_truecolor_support, terminal error
    // detection, binary version matching) have been moved to the ah-mux
    // crate where those functions now live. See crates/ah-mux/src/tmux.rs.

    // -- build_dashboard_command_with_globals tests ----------------------------

    /// Helper to create a minimal `TuiArgs` with the given overrides.
    fn make_tui_args(
        remote_server: Option<&str>,
        api_key: Option<&str>,
        bearer_token: Option<&str>,
        multiplexer: Option<TerminalMultiplexer>,
    ) -> TuiArgs {
        TuiArgs {
            remote_server: remote_server.map(|s| s.to_string()),
            api_key: api_key.map(|s| s.to_string()),
            bearer_token: bearer_token.map(|s| s.to_string()),
            multiplexer,
            name: None,
            subcommand: None,
        }
    }

    /// Helper to create `TuiArgs` with an instance name.
    fn make_tui_args_with_name(name: Option<&str>) -> TuiArgs {
        TuiArgs {
            remote_server: None,
            api_key: None,
            bearer_token: None,
            multiplexer: None,
            name: name.map(|s| s.to_string()),
            subcommand: None,
        }
    }

    /// Verifies that the dashboard command always starts with the `tui dashboard`
    /// subcommand and never includes `--multiplexer`.
    #[test]
    fn test_build_dashboard_command_omits_multiplexer_flag() {
        let args = make_tui_args(None, None, None, Some(TerminalMultiplexer::Tmux));
        let cmd =
            args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, args.name.as_deref());

        assert!(
            cmd.contains("tui dashboard"),
            "command must use the `tui dashboard` subcommand"
        );
        assert!(
            !cmd.contains("--multiplexer"),
            "command must NOT include --multiplexer (would cause clap error or infinite loop)"
        );
    }

    /// Verifies that `--multiplexer` is omitted when auto-detection is used (None).
    #[test]
    fn test_build_dashboard_command_omits_multiplexer_none() {
        // None represents auto-detection (no --multiplexer flag)
        let args = make_tui_args(None, None, None, None);
        let cmd =
            args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, args.name.as_deref());

        assert!(!cmd.contains("--multiplexer"));
    }

    /// Verifies that `--multiplexer` is omitted when the explicit Auto variant is used.
    #[test]
    fn test_build_dashboard_command_omits_multiplexer_auto() {
        let args = make_tui_args(None, None, None, Some(TerminalMultiplexer::Auto));
        let cmd =
            args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, args.name.as_deref());

        assert!(!cmd.contains("--multiplexer"));
    }

    /// Verifies that `--multiplexer` is omitted when no multiplexer is set.
    #[test]
    fn test_build_dashboard_command_no_multiplexer_set() {
        let args = make_tui_args(None, None, None, None);
        let cmd =
            args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, args.name.as_deref());

        assert!(cmd.contains("tui dashboard"));
        assert!(!cmd.contains("--multiplexer"));
    }

    /// Verifies that `--remote-server` is forwarded to the dashboard command.
    #[test]
    fn test_build_dashboard_command_includes_remote_server() {
        let args = make_tui_args(Some("https://example.com"), None, None, None);
        let cmd =
            args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, args.name.as_deref());

        assert!(
            cmd.contains("--remote-server https://example.com"),
            "command must forward --remote-server"
        );
    }

    /// Verifies that `--api-key` is forwarded to the dashboard command.
    #[test]
    fn test_build_dashboard_command_includes_api_key() {
        let args = make_tui_args(None, Some("secret-key-123"), None, None);
        let cmd =
            args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, args.name.as_deref());

        assert!(
            cmd.contains("--api-key secret-key-123"),
            "command must forward --api-key"
        );
    }

    /// Verifies that `--bearer-token` is forwarded to the dashboard command.
    #[test]
    fn test_build_dashboard_command_includes_bearer_token() {
        let args = make_tui_args(None, None, Some("tok_abc"), None);
        let cmd =
            args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, args.name.as_deref());

        assert!(
            cmd.contains("--bearer-token tok_abc"),
            "command must forward --bearer-token"
        );
    }

    /// Verifies that all dashboard-specific flags are forwarded while
    /// `--multiplexer` is still excluded.
    #[test]
    fn test_build_dashboard_command_all_flags_combined() {
        let args = make_tui_args(
            Some("https://srv.io"),
            Some("key-xyz"),
            None,
            Some(TerminalMultiplexer::Zellij),
        );
        let cmd =
            args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, args.name.as_deref());

        assert!(cmd.contains("tui dashboard"));
        assert!(cmd.contains("--remote-server https://srv.io"));
        assert!(cmd.contains("--api-key key-xyz"));
        assert!(
            !cmd.contains("--multiplexer"),
            "multiplexer must never appear in the dashboard command"
        );
    }

    // -- validate_instance_name tests -------------------------------------------

    /// Verifies that valid instance names are accepted by the validator.
    #[test]
    fn validate_instance_name_accepts_valid_names() {
        assert!(validate_instance_name("dev").is_ok());
        assert!(validate_instance_name("my-test_1").is_ok());
        assert!(validate_instance_name("PROD").is_ok());
        assert!(validate_instance_name("a").is_ok());
        // Max length (32 chars)
        let max_name = "a".repeat(MAX_INSTANCE_NAME_LEN);
        assert!(validate_instance_name(&max_name).is_ok());
    }

    /// Verifies that empty instance names are rejected.
    #[test]
    fn validate_instance_name_rejects_empty() {
        let err = validate_instance_name("").unwrap_err();
        assert!(
            err.to_string().contains("must not be empty"),
            "expected empty rejection, got: {err}"
        );
    }

    /// Verifies that instance names exceeding the max length are rejected.
    #[test]
    fn validate_instance_name_rejects_too_long() {
        let long_name = "a".repeat(MAX_INSTANCE_NAME_LEN + 1);
        let err = validate_instance_name(&long_name).unwrap_err();
        assert!(
            err.to_string().contains("at most"),
            "expected length rejection, got: {err}"
        );
    }

    /// Verifies that instance names with special characters are rejected.
    #[test]
    fn validate_instance_name_rejects_special_chars() {
        for bad in &["has space", "foo/bar", "foo.bar", "foo@bar", "café"] {
            let err = validate_instance_name(bad).unwrap_err();
            assert!(
                err.to_string().contains("alphanumeric"),
                "expected char rejection for '{bad}', got: {err}"
            );
        }
    }

    // -- derive_instance_socket tests -------------------------------------------

    /// Verifies that derive_instance_socket produces the correct socket name.
    #[test]
    fn derive_instance_socket_with_name() {
        assert_eq!(derive_instance_socket(Some("dev")), "agent-harbor-dev");
        assert_eq!(
            derive_instance_socket(Some("my-test_1")),
            "agent-harbor-my-test_1"
        );
    }

    /// Verifies that derive_instance_socket returns the default when no name is given.
    #[test]
    fn derive_instance_socket_without_name() {
        assert_eq!(
            derive_instance_socket(None),
            ah_mux::tmux::DEFAULT_TMUX_SOCKET
        );
    }

    // -- build_dashboard_command --name propagation tests -----------------------

    /// Verifies that --name is propagated to the dashboard subcommand.
    #[test]
    fn build_dashboard_command_propagates_name() {
        let args = make_tui_args_with_name(Some("dev"));
        let cmd =
            args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, args.name.as_deref());

        assert!(
            cmd.contains("--name dev"),
            "command must include --name dev, got: {cmd}"
        );
    }

    /// Verifies that --name is absent when no instance name is set.
    #[test]
    fn build_dashboard_command_omits_name_when_none() {
        let args = make_tui_args_with_name(None);
        let cmd =
            args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, args.name.as_deref());

        assert!(
            !cmd.contains("--name"),
            "command must NOT include --name when not set, got: {cmd}"
        );
    }

    // -- auto-generated instance name tests ------------------------------------

    /// Verifies that `find_next_available_instance_name` returns either a valid
    /// numeric string starting at 2 (or higher if earlier slots are occupied),
    /// or the `pid-<PID>` fallback when all 98 numeric slots are occupied
    /// (e.g. from stale tmux sockets left by previous test runs).
    #[test]
    fn find_next_available_instance_name_returns_valid_number() {
        let name = find_next_available_instance_name();
        if let Some(pid_str) = name.strip_prefix("pid-") {
            // Fallback path: all numeric slots 2–99 are occupied.
            let _pid: u32 = pid_str
                .parse()
                .unwrap_or_else(|_| panic!("pid fallback must be 'pid-<number>', got: {name}"));
        } else {
            let n: u32 = name
                .parse()
                .unwrap_or_else(|_| panic!("expected numeric name or pid-<N>, got: {name}"));
            assert!(n >= 2, "auto-generated name must be >= 2, got: {n}");
        }
        // The returned socket must NOT already have a tmux server.
        let socket = derive_instance_socket(Some(&name));
        assert!(
            !ah_mux::tmux::has_session_on_socket(&socket),
            "socket {socket} should be available"
        );
    }

    /// Verifies that `build_dashboard_command_with_globals` propagates an
    /// auto-generated effective name via `--name`, overriding `self.name`.
    #[test]
    fn build_dashboard_command_propagates_auto_name() {
        let args = make_tui_args_with_name(None);
        // Simulate auto-detection providing effective_name = "3".
        let cmd = args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, Some("3"));

        assert!(
            cmd.contains("--name 3"),
            "command must include --name 3 when auto_name is set, got: {cmd}"
        );
    }

    /// Verifies that an explicit `--name` is overridden by `effective_name`
    /// (auto-generated name takes priority in the call chain).
    #[test]
    fn build_dashboard_command_effective_name_overrides_self_name() {
        let args = make_tui_args_with_name(Some("dev"));
        // effective_name = "5" should appear instead of "dev".
        let cmd = args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, Some("5"));

        assert!(
            cmd.contains("--name 5"),
            "effective_name must take priority over self.name, got: {cmd}"
        );
        assert!(
            !cmd.contains("--name dev"),
            "self.name must NOT appear when effective_name is set, got: {cmd}"
        );
    }

    // -- DS-211: default socket and session name ----------------------------------

    /// Verifies that the default dashboard (no --name) uses the default tmux
    /// socket and derives the session name `"agent-harbor"`.
    #[test]
    fn default_dashboard_uses_default_socket_and_session() {
        // derive_instance_socket(None) must return the well-known default.
        assert_eq!(
            derive_instance_socket(None),
            ah_mux::tmux::DEFAULT_TMUX_SOCKET,
            "default socket must match DEFAULT_TMUX_SOCKET"
        );
        assert_eq!(
            ah_mux::tmux::DEFAULT_TMUX_SOCKET,
            "agent-harbor",
            "DEFAULT_TMUX_SOCKET must be 'agent-harbor'"
        );

        // The dashboard command with no name must NOT contain --name.
        let args = make_tui_args_with_name(None);
        let cmd = args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, None);
        assert!(
            !cmd.contains("--name"),
            "default dashboard command must not contain --name, got: {cmd}"
        );
    }

    // -- DS-212: named instance socket and session --------------------------------

    /// Verifies that `--name dev` creates a distinct socket `agent-harbor-dev`
    /// and propagates the name to the dashboard subprocess.
    #[test]
    fn named_instance_creates_distinct_socket_and_session() {
        assert_eq!(
            derive_instance_socket(Some("dev")),
            "agent-harbor-dev",
            "socket must be 'agent-harbor-dev'"
        );

        let args = make_tui_args_with_name(Some("dev"));
        let cmd =
            args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, args.name.as_deref());
        assert!(
            cmd.contains("--name dev"),
            "named dashboard command must include --name dev, got: {cmd}"
        );
    }

    // -- DS-214: auto-detect skips when no session exists -------------------------

    /// Verifies the auto-detection guard condition: when `has_session_on_socket`
    /// returns false for a nonexistent socket, the auto-generation branch is
    /// not taken and `auto_name` remains `None`.
    ///
    /// We use a bogus socket name that is guaranteed not to exist, which
    /// makes this test environment-independent (works whether or not a real
    /// dashboard is running).
    #[test]
    fn auto_detect_skips_when_no_session_exists() {
        let bogus_socket = "ah-test-nonexistent-ds214";

        // Precondition: the bogus socket must report no session.
        assert!(
            !ah_mux::tmux::has_session_on_socket(bogus_socket),
            "nonexistent socket must report no session"
        );

        // Simulate the tui.rs guard condition against the bogus socket.
        // When no session exists on the socket, auto-name must be None
        // (no auto-generation needed — this is a fresh start on the default socket).
        let auto_name: Option<String> = if ah_mux::tmux::has_session_on_socket(bogus_socket) {
            Some(find_next_available_instance_name())
        } else {
            None
        };

        assert!(
            auto_name.is_none(),
            "auto_name must be None when no session exists on the socket"
        );
    }

    // -- DS-223: fuzz instance names produce unique sockets -----------------------

    /// Fuzz test using a hardcoded corpus of ~20 instance names covering
    /// alphanumeric, hyphens, underscores, single-char, max-length, numeric-only,
    /// and mixed case. Asserts all names pass validation, all derived sockets
    /// are unique and non-empty, and all follow the `agent-harbor-<name>` format.
    #[test]
    fn fuzz_instance_names_produce_unique_sockets() {
        let corpus = [
            "dev",
            "prod",
            "staging",
            "a",
            "Z",
            "2",
            "99",
            "my-test",
            "my_test",
            "PROD",
            "MiXeD-CaSe",
            "a-b-c",
            "x_y_z",
            "test123",
            "123test",
            "a1b2c3",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", // 31 chars (under 32 max)
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", // 32 chars (exactly max)
            "ab",
            "cd-ef_gh",
        ];

        let mut sockets = std::collections::HashSet::new();

        for name in &corpus {
            // All corpus names must pass validation.
            validate_instance_name(name).unwrap_or_else(|e| {
                panic!("validate_instance_name({name:?}) should succeed, got: {e}")
            });

            let socket = derive_instance_socket(Some(name));

            // Socket must be non-empty and follow the naming convention.
            assert!(!socket.is_empty(), "socket for {name:?} must be non-empty");
            assert_eq!(
                socket,
                format!("agent-harbor-{name}"),
                "socket must follow agent-harbor-<name> convention"
            );

            // Collect for uniqueness check.
            assert!(
                sockets.insert(socket.clone()),
                "duplicate socket detected: {socket} (from name {name:?})"
            );
        }

        // Paranoia: ensure we tested all corpus entries.
        assert_eq!(sockets.len(), corpus.len());
    }

    // -- DS-224: fuzz build_dashboard_command with random names --------------------

    /// Fuzz test verifying `build_dashboard_command_with_globals` produces a valid
    /// command containing `tui dashboard` and `--name <name>` for each name in a
    /// hardcoded corpus, and no `--name` when `None` is provided.
    #[test]
    fn fuzz_build_dashboard_command_with_random_names() {
        let corpus = [
            "dev",
            "prod",
            "2",
            "99",
            "my-test_1",
            "a",
            "MiXeD",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "ab-cd",
            "x_y",
            "UPPER",
            "test123",
            "123",
            "a1",
            "Z",
        ];

        for name in &corpus {
            let args = make_tui_args_with_name(None);
            let cmd = args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, Some(name));

            assert!(
                cmd.contains("tui dashboard"),
                "command must contain 'tui dashboard' for name {name:?}, got: {cmd}"
            );
            let expected_flag = format!("--name {name}");
            assert!(
                cmd.contains(&expected_flag),
                "command must contain '{expected_flag}' for name {name:?}, got: {cmd}"
            );
        }

        // None case: no --name in output.
        let args = make_tui_args_with_name(None);
        let cmd = args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, None);
        assert!(
            cmd.contains("tui dashboard"),
            "command must contain 'tui dashboard' when name is None, got: {cmd}"
        );
        assert!(
            !cmd.contains("--name"),
            "command must NOT contain --name when effective_name is None, got: {cmd}"
        );
    }

    #[tokio::test]
    async fn startup_scan_discovers_local_repositories_from_configured_paths() {
        let scan_root = tempfile::tempdir().expect("scan root");
        let repo_dir = scan_root.path().join("repo-a");
        std::fs::create_dir_all(&repo_dir).expect("create repo directory");
        ah_repo::test_helpers::initialize_git_repo(&repo_dir).expect("initialize git repo");

        let db = Database::open_in_memory().await.expect("open in-memory db");
        let db_manager = ah_core::DatabaseManager::with_database(db);

        let mut repositories_config = RepositoriesConfig::default();
        repositories_config.local.enabled = true;
        repositories_config.local.scan_on_startup = true;
        repositories_config.local.scan_paths = vec![scan_root.path().display().to_string()];
        repositories_config.local.max_depth = 3;

        let enumerator = create_local_repositories_enumerator(&db_manager, &repositories_config)
            .await
            .expect("create enumerator");

        let repositories = enumerator.list_repositories().await;
        let expected_path = repo_dir
            .canonicalize()
            .expect("canonical repo path")
            .to_string_lossy()
            .to_string();
        assert!(
            repositories.iter().any(|repo| repo.path == expected_path),
            "expected startup scan to include configured repository path"
        );
    }

    #[tokio::test]
    async fn startup_scan_can_be_disabled() {
        let scan_root = tempfile::tempdir().expect("scan root");
        let repo_dir = scan_root.path().join("repo-b");
        std::fs::create_dir_all(&repo_dir).expect("create repo directory");
        ah_repo::test_helpers::initialize_git_repo(&repo_dir).expect("initialize git repo");

        let db = Database::open_in_memory().await.expect("open in-memory db");
        let db_manager = ah_core::DatabaseManager::with_database(db);

        let mut repositories_config = RepositoriesConfig::default();
        repositories_config.local.enabled = true;
        repositories_config.local.scan_on_startup = false;
        repositories_config.local.scan_paths = vec![scan_root.path().display().to_string()];
        repositories_config.local.max_depth = 3;

        let enumerator = create_local_repositories_enumerator(&db_manager, &repositories_config)
            .await
            .expect("create enumerator");

        assert!(
            enumerator.list_repositories().await.is_empty(),
            "expected no repositories when startup scanning is disabled"
        );
    }

    // -- is_auto_mode tests ---------------------------------------------------

    /// When no CLI flag and no config preference, auto-detection is active.
    #[test]
    fn test_is_auto_mode_no_cli_no_config() {
        let args = make_tui_args(None, None, None, None);
        let config = TuiConfig::default();
        assert!(
            args.is_auto_mode(&config),
            "should be auto when nothing is configured"
        );
    }

    /// Explicit `--multiplexer auto` with no config preference stays in auto mode.
    #[test]
    fn test_is_auto_mode_auto_cli_no_config() {
        let args = make_tui_args(None, None, None, Some(TerminalMultiplexer::Auto));
        let config = TuiConfig::default();
        assert!(
            args.is_auto_mode(&config),
            "explicit Auto should behave like omitted flag"
        );
    }

    /// When CLI is auto but config specifies a concrete multiplexer, auto mode
    /// is disabled in favour of the configured preference.
    #[test]
    fn test_is_auto_mode_auto_cli_config_tmux() {
        let args = make_tui_args(None, None, None, Some(TerminalMultiplexer::Auto));
        let config = TuiConfig {
            multiplexer: Some("tmux".to_string()),
            ..TuiConfig::default()
        };
        assert!(
            !args.is_auto_mode(&config),
            "config 'tmux' should override auto-detection"
        );
    }

    /// Config value "auto" does not override auto-detection.
    #[test]
    fn test_is_auto_mode_auto_cli_config_auto() {
        let args = make_tui_args(None, None, None, Some(TerminalMultiplexer::Auto));
        let config = TuiConfig {
            multiplexer: Some("auto".to_string()),
            ..TuiConfig::default()
        };
        assert!(
            args.is_auto_mode(&config),
            "config 'auto' should not override auto-detection"
        );
    }

    /// An explicit CLI flag always wins, regardless of config.
    #[test]
    fn test_is_auto_mode_explicit_cli_overrides_config() {
        let args = make_tui_args(None, None, None, Some(TerminalMultiplexer::Tmux));
        let config = TuiConfig {
            multiplexer: Some("zellij".to_string()),
            ..TuiConfig::default()
        };
        assert!(
            !args.is_auto_mode(&config),
            "explicit CLI flag should not be auto regardless of config"
        );
    }

    /// No CLI flag but config specifies zellij: auto mode disabled.
    #[test]
    fn test_is_auto_mode_no_cli_config_zellij() {
        let args = make_tui_args(None, None, None, None);
        let config = TuiConfig {
            multiplexer: Some("zellij".to_string()),
            ..TuiConfig::default()
        };
        assert!(
            !args.is_auto_mode(&config),
            "config 'zellij' should override auto-detection when CLI is omitted"
        );
    }

    /// No CLI flag but config specifies screen: auto mode disabled.
    #[test]
    fn test_is_auto_mode_no_cli_config_screen() {
        let args = make_tui_args(None, None, None, None);
        let config = TuiConfig {
            multiplexer: Some("screen".to_string()),
            ..TuiConfig::default()
        };
        assert!(
            !args.is_auto_mode(&config),
            "config 'screen' should override auto-detection when CLI is omitted"
        );
    }

    /// Unrecognized config value falls through to auto-detection.
    #[test]
    fn test_is_auto_mode_config_unrecognized_value() {
        let args = make_tui_args(None, None, None, None);
        let config = TuiConfig {
            multiplexer: Some("unknown-mux".to_string()),
            ..TuiConfig::default()
        };
        assert!(
            args.is_auto_mode(&config),
            "unrecognized config value should fall through to auto-detection"
        );
    }

    /// Config value is case-insensitive (e.g. "Tmux" or "TMUX" should work).
    #[test]
    fn test_is_auto_mode_config_case_insensitive() {
        let args = make_tui_args(None, None, None, None);

        for value in &["Tmux", "TMUX", "tMuX", "Zellij", "SCREEN"] {
            let config = TuiConfig {
                multiplexer: Some(value.to_string()),
                ..TuiConfig::default()
            };
            assert!(
                !args.is_auto_mode(&config),
                "config value '{}' should be recognised (case-insensitive)",
                value
            );
        }
    }
}

/// Minimal TaskManager used for headless recording where no UI-driven task launches occur.
/// Provides empty streams and rejects launch/save operations.
#[derive(Debug)]
struct NullTaskManager {
    tx: broadcast::Sender<ah_core::task_manager::SessionEvent>,
}

impl NullTaskManager {
    fn new() -> Arc<Self> {
        let (tx, _rx) = broadcast::channel(1);
        Arc::new(Self { tx })
    }
}

#[async_trait]
impl ah_core::TaskManager for NullTaskManager {
    fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {
        // Null task manager doesn't need to store MCP config path
    }

    async fn launch_task(
        &self,
        _params: ah_core::task_manager::TaskLaunchParams,
    ) -> ah_core::task_manager::TaskLaunchResult {
        ah_core::task_manager::TaskLaunchResult::Failure {
            error: "task launching disabled in headless recorder".into(),
        }
    }

    fn task_events_receiver(
        &self,
        _task_id: &str,
    ) -> tokio::sync::broadcast::Receiver<ah_core::task_manager::SessionEvent> {
        self.tx.subscribe()
    }

    async fn get_initial_tasks(&self) -> (Vec<TaskInfo>, Vec<TaskExecution>) {
        (Vec::new(), Vec::new())
    }

    async fn save_draft_task(
        &self,
        _draft_id: &str,
        _description: &str,
        _repository: &str,
        _branch: &str,
        _models: &[ah_domain_types::AgentChoice],
    ) -> ah_core::task_manager::SaveDraftResult {
        ah_core::task_manager::SaveDraftResult::Failure {
            error: "draft saving disabled in headless recorder".into(),
        }
    }

    async fn stop_task(&self, _task_id: &str) -> ah_core::task_manager::TaskStopResult {
        ah_core::task_manager::TaskStopResult::Failure {
            error: "task stopping disabled in headless recorder".into(),
        }
    }

    fn description(&self) -> &str {
        "null-task-manager"
    }
}
