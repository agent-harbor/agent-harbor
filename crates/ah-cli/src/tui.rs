// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TUI command handling for the CLI

use crate::SubcommandOverrides;
use crate::repo::resolve_repository_path;
use ah_config_types::repositories::{LocalProviderConfig, RepositoriesConfig};
use ah_core::{
    DefaultWorkspaceTermsEnumerator, EmptyWorkspaceFilesEnumerator, RemoteWorkspaceFilesEnumerator,
    WorkspaceFilesEnumerator, WorkspaceTermsEnumerator,
};
use ah_domain_types::ExperimentalFeature;
use ah_domain_types::task::{TaskExecution, TaskInfo};
use ah_mux::detection;
use ah_mux_core::{Multiplexer, WindowOptions};
use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
use ah_repo::VcsRepo;
use ah_repo_providers::LocalProvider;
use ah_rest_client::AuthConfig;
use ah_tui::dashboard_loop::run_dashboard;
use ah_tui::settings::Settings;
use ah_tui::tui_config::TuiConfig;
use ah_tui::view::TuiDependencies;
use ah_tui_multiplexer::{MultiplexerChoice, determine_multiplexer_choice};
use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};
use anyhow::{Context, Result};
use async_trait::async_trait;
use clap::{Args, Subcommand, ValueEnum};
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::IsTerminal;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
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
    /// Native Agent Harbor multiplexer (built-in, no external dependency)
    Ah,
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
    Copy,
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
// Every AgentHarborFS variant pins its clap `name` and serde `rename`
// explicitly instead of inheriting the derived kebab-case form.
//
// clap's `ValueEnum` and serde's `rename_all` both kebab-case the *Rust
// identifier*, so `AgentHarborFsFuse` derives `agent-harbor-fs-fuse`.  Nothing
// else in the tree spells it that way: `as_config_str()` below returns
// `agentharborfs-fuse`, the doc comments document `agentharborfs-fuse` /
// `agentharborfs-winfsp`, and `bench/ah_bench.py` passes `agentharborfs-fuse`.
// When the variants were renamed from `AgentFs*`, the derived spellings changed
// with them and every AgentHarborFS bench cell began failing in ~22ms with
// `error: invalid value 'agentharborfs-fuse' for '--fs-snapshots'` — the CLI
// had stopped accepting the only spelling the rest of the tree uses.
//
// The pre-rename `agentfs-*` spellings are kept as aliases so existing configs
// and scripts keep working.  `fs_snapshots_accepts_documented_spellings` pins
// all of this.
pub enum FsSnapshotsType {
    /// Auto-detect the best available snapshot provider
    #[default]
    Auto,
    /// ZFS filesystem snapshots
    Zfs,
    /// Btrfs filesystem snapshots
    Btrfs,
    /// AgentHarborFS overlay filesystem (auto-selects best mode for
    /// platform: FSKit on macOS 15.4+, WinFSP on Windows, FUSE on
    /// Linux).
    #[value(name = "agentharborfs", alias = "agentfs")]
    #[serde(rename = "agentharborfs", alias = "agentfs")]
    AgentHarborFs,
    /// AgentHarborFS using the kernel-mount overlay backend: libfuse on
    /// Linux, macFUSE on macOS, **WinFSP on Windows**.  The
    /// `agentharborfs-winfsp` spelling is accepted as a Windows-friendly
    /// alias and decodes to this variant.
    ///
    /// The alias attribute is NOT `cfg_attr`-gated: `clap::ValueEnum`
    /// is derived unconditionally above and this crate has no `clap`
    /// Cargo feature, so a `#[cfg_attr(feature = "clap", ...)]` gate
    /// compiled the alias away entirely and
    /// `--fs-snapshots agentharborfs-winfsp` was rejected with "invalid
    /// value" despite being the documented Windows spelling (and the
    /// name of the `sandbox-agentharborfs-winfsp` bench-nim cells).
    #[value(
        name = "agentharborfs-fuse",
        alias = "agentharborfs-winfsp",
        alias = "agentfs-fuse",
        alias = "agentfs-winfsp"
    )]
    #[serde(
        rename = "agentharborfs-fuse",
        alias = "agentharborfs-winfsp",
        alias = "agentfs-fuse"
    )]
    AgentHarborFsFuse,
    /// AgentHarborFS using interpose / library injection (macOS and Linux;
    /// Detours-based DLL injection on Windows is implemented but
    /// has materially higher per-syscall cost than WinFSP — prefer
    /// `agentharborfs-winfsp` on Windows).
    #[value(name = "agentharborfs-interpose", alias = "agentfs-interpose")]
    #[serde(rename = "agentharborfs-interpose", alias = "agentfs-interpose")]
    AgentHarborFsInterpose,
    /// AgentHarborFS using FSKit (macOS 15.4+ only, Apple's native filesystem framework)
    #[value(name = "agentharborfs-fskit", alias = "agentfs-fskit")]
    #[serde(rename = "agentharborfs-fskit", alias = "agentfs-fskit")]
    AgentHarborFsFskit,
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
            FsSnapshotsType::AgentHarborFs => "agentharborfs",
            FsSnapshotsType::AgentHarborFsFuse => "agentharborfs-fuse",
            FsSnapshotsType::AgentHarborFsInterpose => "agentharborfs-interpose",
            FsSnapshotsType::AgentHarborFsFskit => "agentharborfs-fskit",
            FsSnapshotsType::Git => "git",
            FsSnapshotsType::Disable => "disable",
        }
    }

    /// Map the CLI-facing selector onto the provider kind the
    /// `ah-fs-snapshots` selection algorithm understands.
    ///
    /// This is a pure mapping: `Auto` maps to
    /// [`SnapshotProviderKind::Auto`], which
    /// [`ah_fs_snapshots::provider_for_kind`] resolves by delegating to
    /// `provider_for`. The four AgentHarborFS spellings differ only in which
    /// backend they request and all select the one AgentHarborFS provider.
    pub fn provider_kind(&self) -> ah_fs_snapshots::SnapshotProviderKind {
        use ah_fs_snapshots::SnapshotProviderKind;
        match self {
            FsSnapshotsType::Auto => SnapshotProviderKind::Auto,
            FsSnapshotsType::Zfs => SnapshotProviderKind::Zfs,
            FsSnapshotsType::Btrfs => SnapshotProviderKind::Btrfs,
            FsSnapshotsType::AgentHarborFs
            | FsSnapshotsType::AgentHarborFsFuse
            | FsSnapshotsType::AgentHarborFsInterpose
            | FsSnapshotsType::AgentHarborFsFskit => SnapshotProviderKind::AgentHarborFs,
            FsSnapshotsType::Git => SnapshotProviderKind::Git,
            FsSnapshotsType::Disable => SnapshotProviderKind::Disable,
        }
    }

    /// Check if this is any AgentHarborFS variant
    pub fn is_agentharborfs(&self) -> bool {
        matches!(
            self,
            FsSnapshotsType::AgentHarborFs
                | FsSnapshotsType::AgentHarborFsFuse
                | FsSnapshotsType::AgentHarborFsInterpose
                | FsSnapshotsType::AgentHarborFsFskit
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
            TerminalMultiplexer::Ah => "AH Native",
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
            TerminalMultiplexer::Ah => Some(ah_domain_types::MultiplexerType::Ah),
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

    /// Make this dashboard the primary one (M11, AUL-AREQ2): `surface=tui`
    /// links go to it until it exits or another dashboard claims.
    ///
    /// Without it, the earliest running dashboard with a window on this
    /// machine is primary (`specs/Handling-AH-URL-Scheme.md` § "The primary
    /// dashboard").
    #[arg(
        long,
        help = "Make this dashboard the one agent-harbor:// links with surface=tui open in"
    )]
    pub(crate) primary: bool,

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

        /// Claim primary (propagated from the parent `tui --primary`).
        #[arg(
            long,
            help = "Make this dashboard the primary one for surface=tui links"
        )]
        primary: bool,
    },
    /// Show a task, a shared session or a page in the user's primary dashboard
    /// (M11; what the `agent-harbor://` handler runs for a `surface=tui` link)
    Open(TuiOpenArgs),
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

        /// Hand the agent this process's stdin and stdout instead of driving
        /// it as an ACP client: the caller speaks ACP to the agent directly.
        /// Used by `ah agent start --acp-stdio`. Refuses `--prompt` and
        /// `--model`: the caller opens the sessions, so it prompts them and
        /// chooses their models itself.
        #[arg(long = "stdio-bridge", conflicts_with_all = ["prompt", "model"])]
        stdio_bridge: bool,
    },
}

/// `ah tui open`: what to show in the primary dashboard. Exactly one of
/// `--task`, `--shared` (with `--st`) and `--portal`.
#[derive(Args, Debug, Clone)]
#[command(group(
    clap::ArgGroup::new("target").required(true).args(["task", "shared", "portal"])
))]
pub struct TuiOpenArgs {
    /// Show this task's window.
    #[arg(long, value_name = "TASK_ID")]
    pub task: Option<String>,
    /// Join this shared session (`ah session join`) in the dashboard's terminal.
    #[arg(long, value_name = "SESSION_ID", requires = "st")]
    pub shared: Option<String>,
    /// The share token of `--shared` (the link's `st`).
    #[arg(long, value_name = "TOKEN", requires = "shared")]
    pub st: Option<String>,
    /// The origin of the server that holds the share (the link's `host`).
    #[arg(long, value_name = "ORIGIN", requires = "shared")]
    pub host: Option<String>,
    /// Open this page (one the TUI has, such as `account-limits`).
    #[arg(long, value_name = "PAGE")]
    pub portal: Option<String>,
    /// Print the outcome as one JSON object (for the link handler).
    #[arg(long)]
    pub json: bool,
}

impl TuiOpenArgs {
    /// The target these arguments name.
    pub fn target(&self) -> Result<ah_core::dashboard_wire::OpenTarget> {
        use ah_core::dashboard_wire::OpenTarget;
        let target = match (&self.task, &self.shared, &self.portal) {
            (Some(task_id), None, None) => OpenTarget::Task {
                task_id: task_id.clone(),
            },
            (None, Some(session_id), None) => OpenTarget::Shared {
                session_id: session_id.clone(),
                share_token: self.st.clone().unwrap_or_default(),
                host: self.host.clone(),
            },
            (None, None, Some(page)) => OpenTarget::Portal { page: page.clone() },
            _ => anyhow::bail!("name exactly one of --task, --shared and --portal"),
        };
        target.validate().map_err(anyhow::Error::msg)?;
        Ok(target)
    }

    /// Delivers the target. Exit status: success when it was delivered; an
    /// error ("no dashboard is running") when no dashboard is primary, so a
    /// script can tell, and the JSON says the same for the link handler.
    pub async fn run(&self) -> Result<()> {
        use ah_core::dashboard_wire::OpenOutcome;
        let target = self.target()?;
        let control_sock = ah_server::paths::control_socket_path_from_env_or_default();
        let outcome = crate::dashboard_lease::open_on_primary(&control_sock, target)
            .await
            .map_err(anyhow::Error::msg)?;
        if self.json {
            #[allow(clippy::disallowed_methods)] // the command's one line of output
            {
                println!("{}", serde_json::to_string(&outcome)?);
            }
        }
        match outcome {
            OpenOutcome::Delivered { dashboard } => {
                if !self.json {
                    #[allow(clippy::disallowed_methods)]
                    {
                        println!("Opened in the dashboard {}.", dashboard.title_beacon);
                    }
                }
                Ok(())
            }
            OpenOutcome::NoPrimary => {
                anyhow::bail!("No dashboard is running; start one with `ah tui`")
            }
        }
    }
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
                TerminalMultiplexer::Ah => "ah",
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
                    primary: _,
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
                TuiSubcommands::Open(_) => {
                    // Sends a target to a running dashboard; no configuration.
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

/// Whether and how a dashboard registers with the user's daemon (M11,
/// AUL-AREQ2; [`crate::dashboard_lease`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DashboardRegistration {
    /// The dashboard uses the local daemon (no `--remote-server`). A
    /// dashboard of a remote server has no local daemon to register with.
    local_daemon: bool,
    /// `--primary` was given.
    claim_primary: bool,
}

impl DashboardRegistration {
    fn new(local_daemon: bool, claim_primary: bool) -> Self {
        Self {
            local_daemon,
            claim_primary,
        }
    }

    /// Registers the running dashboard, or logs why it did not. Registration
    /// never stops the dashboard from starting: it only makes this dashboard a
    /// target for `surface=tui` links.
    async fn register(self) -> Option<crate::dashboard_lease::DashboardLease> {
        if !self.local_daemon {
            if self.claim_primary {
                tracing::warn!("--primary has no effect on a dashboard of a remote server");
            }
            return None;
        }
        let control_sock = ah_server::paths::control_socket_path_from_env_or_default();
        let session_kind =
            crate::dashboard_lease::session_kind_from_env(|key| std::env::var(key).ok());
        // Bounded: the dashboard must not wait on a daemon that does not answer.
        let attempt = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            crate::dashboard_lease::register(&control_sock, session_kind, self.claim_primary),
        )
        .await;
        match attempt {
            Ok(Ok(lease)) => {
                tracing::info!(
                    dashboard = %lease.current().id,
                    primary_claimed = self.claim_primary,
                    "registered the dashboard with the daemon"
                );
                Some(lease)
            }
            Ok(Err(reason)) => {
                tracing::warn!(%reason, "the dashboard is not registered with the daemon");
                None
            }
            Err(_) => {
                tracing::warn!("the daemon did not answer the dashboard registration in 5 s");
                None
            }
        }
    }
}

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

/// The repository, branch and agent catalogues of a headless recording
/// ([`TuiArgs::get_headless_record_dependencies`]), which the recorder never
/// consults: each lists nothing. `TuiDependencies` requires the three; a real
/// one would cost a database and its migrations on every launch (RA-M8).
struct UnconsultedCatalog;

/// What the stand-ins report as their description.
const UNCONSULTED_CATALOG: &str = "headless recording (not consulted)";

#[async_trait::async_trait]
impl ah_core::RepositoriesEnumerator for UnconsultedCatalog {
    async fn list_repositories(&self) -> Vec<ah_domain_types::Repository> {
        Vec::new()
    }

    fn description(&self) -> &str {
        UNCONSULTED_CATALOG
    }
}

#[async_trait::async_trait]
impl ah_core::BranchesEnumerator for UnconsultedCatalog {
    async fn list_branches(&self, _repository_id: &str) -> Vec<ah_domain_types::Branch> {
        Vec::new()
    }

    fn description(&self) -> &str {
        UNCONSULTED_CATALOG
    }
}

#[async_trait::async_trait]
impl ah_core::AgentsEnumerator for UnconsultedCatalog {
    async fn enumerate_agents(
        &self,
    ) -> ah_core::agent_catalog::AgentCatalogResult<ah_domain_types::AgentCatalog> {
        Ok(empty_agent_catalog())
    }

    async fn refresh(
        &self,
    ) -> ah_core::agent_catalog::AgentCatalogResult<ah_domain_types::AgentCatalog> {
        Ok(empty_agent_catalog())
    }
}

fn empty_agent_catalog() -> ah_domain_types::AgentCatalog {
    ah_domain_types::AgentCatalog {
        agents: Vec::new(),
        last_updated: None,
        source: Some(UNCONSULTED_CATALOG.to_string()),
    }
}

impl TuiArgs {
    /// Build the default TUI entrypoint used by bare `ah` when `ui = "tui"`.
    pub fn default_entrypoint() -> Self {
        Self {
            remote_server: None,
            api_key: None,
            bearer_token: None,
            multiplexer: None,
            name: None,
            primary: false,
            subcommand: None,
        }
    }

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
        // The interface language, once per process, before anything renders
        // (specs/Localization.md § TUI). A refused catalog entry is logged and
        // its text falls back to the next provider or English.
        for refusal in ah_tui::l10n::init(
            tui_config.locale.as_deref(),
            tui_config
                .l10n
                .as_ref()
                .and_then(|l| l.dir.as_ref())
                .map(std::path::PathBuf::from),
        ) {
            tracing::warn!(%refusal, "localization catalog entry refused");
        }
        let repositories_config = config.repositories().cloned();
        match self.subcommand {
            Some(TuiSubcommands::Dashboard {
                ref remote_server,
                ref api_key,
                ref bearer_token,
                ref name,
                primary,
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
                Self::run_dashboard_with_tmux_runtime_bindings(
                    deps,
                    DashboardRegistration::new(remote_server.is_none(), primary),
                )
                .await
            }
            Some(TuiSubcommands::Open(ref args)) => args.run().await,
            Some(TuiSubcommands::AcpClient {
                acp_agent_cmd,
                model,
                prompt,
                non_interactive,
                output_format,
                session_home,
                task_manager_socket,
                stdio_bridge,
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
                    stdio_bridge,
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
                Self::run_dashboard_with_tmux_runtime_bindings(
                    deps,
                    DashboardRegistration::new(self.remote_server.is_none(), self.primary),
                )
                .await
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
                Self::run_dashboard_with_tmux_runtime_bindings(
                    deps,
                    DashboardRegistration::new(self.remote_server.is_none(), self.primary),
                )
                .await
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
                        "ah" => Some(TerminalMultiplexer::Ah),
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
            #[cfg(unix)]
            Some(TerminalMultiplexer::Ah) => Ok(Box::new(ah_mux::AhMultiplexer::new()?)),
            #[cfg(not(unix))]
            Some(TerminalMultiplexer::Ah) => Err(anyhow::anyhow!(
                "AH native multiplexer is only available on Unix"
            )),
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
        repo: Option<String>,
        multiplexer: &dyn Multiplexer,
        fs_snapshots: FsSnapshotsType,
        tui_config: TuiConfig,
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
            let termname = Self::tmux_client_termname().or_else(|| std::env::var("TERM").ok())?;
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

        // Create a new window with the dashboard command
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

        // Derive the session name from the effective instance name (either
        // explicit --name or auto-generated) so each dashboard gets its own
        // tmux session.
        let session_name = match effective_name {
            Some(n) => format!("agent-harbor-{n}"),
            None => "agent-harbor".to_string(),
        };

        // Pre-attach truecolor: ensure the tmux server has `terminal-features`
        // entries for all common terminal types BEFORE any client connects.
        //
        // `start_session()` creates a detached session and then calls
        // `attach-session` which evaluates terminal capabilities at connect
        // time. If `terminal-features` is only set inside the dashboard
        // process (via `install_tmux_truecolor_support`), there is a race:
        // the client attaches before the dashboard has a chance to set the
        // option, so tmux evaluates the client's TERM without RGB and falls
        // back to 256 colours (visually "grayer" / washed-out colours).
        //
        // By starting the server and setting the option here, the setting is
        // already in place when the first client attaches.
        if is_tmux {
            Self::install_tmux_truecolor_pre_attach();
        }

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

        // tmux `start_session()` already attaches and blocks when we launch from a normal shell.
        // Only run the custom switch-client path when we started inside tmux, where
        // `start_session()` returns immediately without re-attaching.
        if is_tmux {
            if !Self::should_post_attach_to_tmux(started_inside_tmux) {
                return Ok(());
            }

            let window_target = match Self::tmux_current_window_target(&session_name) {
                Ok(target) => target,
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        session_name = %session_name,
                        "Failed to resolve tmux dashboard window target"
                    );
                    None
                }
            };
            let Some(window_target) = window_target else {
                tracing::warn!(
                    session_name = %session_name,
                    "Skipping tmux post-attach: dashboard window target unavailable"
                );
                return Ok(());
            };

            if let Err(err) = Self::install_tmux_truecolor_support(&session_name) {
                tracing::warn!(error = %err, "Failed to enable tmux truecolor support");
            }
            if let Err(err) = Self::install_tmux_dashboard_shortcut(&session_name, &window_target) {
                tracing::warn!(error = %err, "Failed to install tmux dashboard shortcut");
            }
            if let Err(err) = Self::install_tmux_mouse_pane_navigation_bindings(&session_name) {
                tracing::warn!(error = %err, "Failed to install tmux mouse navigation bindings");
            }
            let tmux_target = window_target;
            tracing::info!(
                multiplexer_id = %multiplexer.id(),
                session_name = %session_name,
                tmux_target = %tmux_target,
                "Attaching to tmux session"
            );

            let stdin_tty = std::io::stdin().is_terminal();
            let stdout_tty = std::io::stdout().is_terminal();
            let tty_path = std::env::var("SSH_TTY").ok().filter(|val| !val.is_empty());
            let tty = OpenOptions::new().read(true).write(true).open("/dev/tty").ok();
            let tty_available = tty.as_ref().is_some_and(|tty| tty.is_terminal());
            let has_any_tty = stdin_tty || stdout_tty || tty_available || tty_path.is_some();
            if !has_any_tty {
                tracing::warn!(
                    multiplexer_id = %multiplexer.id(),
                    session_name,
                    manual_attach_cmd = %Self::manual_tmux_attach_command(&tmux_socket, &tmux_target),
                    "Skipping tmux attach: no usable TTY available"
                );
                #[allow(clippy::disallowed_methods)]
                {
                    eprintln!("tmux auto-attach skipped: no usable TTY available");
                    eprintln!(
                        "Run: {}",
                        Self::manual_tmux_attach_command(&tmux_socket, &tmux_target)
                    );
                }
                return Ok(());
            }

            #[derive(Clone, Debug)]
            enum TtyTarget {
                Inherit,
                DevTty,
                Path(String),
            }

            let open_tty = |path: &str| -> Result<File> {
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(path)
                    .with_context(|| format!("Failed to open tty {}", path))
            };

            let inside_tmux = std::env::var_os("TMUX").is_some();
            let tmux_action = if inside_tmux {
                "switch-client"
            } else {
                "attach-session"
            };
            let run_tmux_with_bin = |tmux_bin: &std::ffi::OsStr,
                                     target: TtyTarget,
                                     set_ctty: bool,
                                     term_override: Option<&str>|
             -> Result<std::process::Output> {
                let mut cmd = std::process::Command::new(tmux_bin);
                cmd.args([
                    "-L",
                    tmux_socket.as_str(),
                    tmux_action,
                    "-t",
                    tmux_target.as_str(),
                ]);
                if let Some(term) = term_override {
                    cmd.env("TERM", term);
                }
                match target {
                    TtyTarget::Inherit => {
                        cmd.stdin(Stdio::inherit()).stdout(Stdio::inherit());
                    }
                    TtyTarget::DevTty => {
                        let tty = open_tty("/dev/tty")?;
                        let stdin = tty.try_clone().context("Failed to clone /dev/tty")?;
                        let stdout = tty.try_clone().context("Failed to clone /dev/tty")?;
                        cmd.stdin(Stdio::from(stdin)).stdout(Stdio::from(stdout));
                    }
                    TtyTarget::Path(path) => {
                        let tty = open_tty(&path)?;
                        let stdin = tty.try_clone().context("Failed to clone tty")?;
                        let stdout = tty.try_clone().context("Failed to clone tty")?;
                        cmd.stdin(Stdio::from(stdin)).stdout(Stdio::from(stdout));
                    }
                }
                if set_ctty {
                    #[cfg(unix)]
                    unsafe {
                        cmd.pre_exec(|| {
                            let sid = libc::setsid();
                            if sid == -1 {
                                let err = std::io::Error::last_os_error();
                                if err.raw_os_error() != Some(libc::EPERM) {
                                    return Err(err);
                                }
                            }
                            if libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0) == -1 {
                                let err = std::io::Error::last_os_error();
                                // EPERM means we already have a controlling terminal; keep going.
                                if err.raw_os_error() != Some(libc::EPERM) {
                                    return Err(err);
                                }
                            }
                            Ok(())
                        });
                    }
                }
                cmd.stderr(Stdio::piped())
                    .spawn()
                    .with_context(|| {
                        if inside_tmux {
                            "Failed to switch tmux client"
                        } else {
                            "Failed to attach to tmux session"
                        }
                    })?
                    .reliable_wait_with_output()
                    .with_context(|| {
                        if inside_tmux {
                            "Failed to wait for tmux switch"
                        } else {
                            "Failed to wait for tmux attach"
                        }
                    })
            };
            let run_tmux = |target: TtyTarget,
                            set_ctty: bool,
                            term_override: Option<&str>|
             -> Result<std::process::Output> {
                run_tmux_with_bin(
                    std::ffi::OsStr::new("tmux"),
                    target,
                    set_ctty,
                    term_override,
                )
            };
            let (primary_tty_target, primary_set_ctty) = if stdin_tty && stdout_tty {
                (TtyTarget::Inherit, false)
            } else if tty_available {
                (TtyTarget::DevTty, false)
            } else if let Some(path) = tty_path.as_ref() {
                (TtyTarget::Path(path.clone()), true)
            } else {
                (TtyTarget::Inherit, false)
            };

            let output = run_tmux(primary_tty_target.clone(), primary_set_ctty, None);

            let output = match output {
                Ok(output) => output,
                Err(err) if Self::is_terminal_attach_unavailable_error(&err) => {
                    tracing::warn!(
                        multiplexer_id = %multiplexer.id(),
                        session_name,
                        error = %err,
                        "Skipping tmux attach: terminal unavailable"
                    );
                    #[allow(clippy::disallowed_methods)]
                    {
                        eprintln!("tmux auto-attach skipped: {err}");
                        eprintln!(
                            "Run: {}",
                            Self::manual_tmux_attach_command(&tmux_socket, &tmux_target)
                        );
                    }
                    return Ok(());
                }
                Err(err) => return Err(err),
            };

            if !output.status.success() {
                let mut stderr = String::from_utf8_lossy(&output.stderr).to_string();
                let mut terminal_error = Self::is_tmux_terminal_attach_error(&stderr);
                if terminal_error {
                    let original_stderr = stderr.clone();

                    // Some terminals don't have terminfo entries available to tmux.
                    // Retry with a conservative TERM before attempting ctty recovery.
                    if Self::is_tmux_terminal_capability_error(&stderr) {
                        // Preserve truecolor rendering when we must attach through xterm-256color.
                        if let Err(err) = Self::ensure_tmux_terminal_rgb_feature("xterm-256color") {
                            tracing::warn!(
                                error = %err,
                                "Failed to set tmux terminal-features RGB for xterm-256color"
                            );
                        }
                        match run_tmux(
                            primary_tty_target.clone(),
                            primary_set_ctty,
                            Some("xterm-256color"),
                        ) {
                            Ok(fallback) => {
                                if fallback.status.success() {
                                    return Ok(());
                                }
                                let fallback_stderr =
                                    String::from_utf8_lossy(&fallback.stderr).to_string();
                                if !fallback_stderr.trim().is_empty() {
                                    stderr = fallback_stderr;
                                }
                                terminal_error = Self::is_tmux_terminal_attach_error(&stderr);
                            }
                            Err(err) if Self::is_terminal_attach_unavailable_error(&err) => {
                                // Preserve the original tmux stderr if it is more actionable.
                                if stderr.trim().is_empty() {
                                    stderr = err.to_string();
                                }
                                terminal_error = true;
                            }
                            Err(err) => return Err(err),
                        }
                    }

                    // Some wrappers (especially on macOS) launch us without a controlling
                    // terminal. Retry by explicitly setting ctty only for tty-control errors.
                    if terminal_error
                        && Self::is_tmux_tty_attach_error(&stderr)
                        && tty_path.is_some()
                    {
                        if let Some(path) = tty_path.as_ref() {
                            match run_tmux(TtyTarget::Path(path.clone()), true, None) {
                                Ok(fallback) => {
                                    if fallback.status.success() {
                                        return Ok(());
                                    }
                                    let fallback_stderr =
                                        String::from_utf8_lossy(&fallback.stderr).to_string();
                                    if !fallback_stderr.trim().is_empty() {
                                        stderr = fallback_stderr;
                                    }
                                    terminal_error = Self::is_tmux_terminal_attach_error(&stderr);
                                }
                                Err(err) if Self::is_terminal_attach_unavailable_error(&err) => {
                                    if stderr.trim().is_empty() {
                                        stderr = err.to_string();
                                    }
                                    terminal_error = true;
                                }
                                Err(err) => return Err(err),
                            }
                        }
                    } else if terminal_error
                        && Self::is_tmux_tty_attach_error(&stderr)
                        && tty_available
                    {
                        match run_tmux(TtyTarget::Path("/dev/tty".to_string()), true, None) {
                            Ok(fallback) => {
                                if fallback.status.success() {
                                    return Ok(());
                                }
                                let fallback_stderr =
                                    String::from_utf8_lossy(&fallback.stderr).to_string();
                                if !fallback_stderr.trim().is_empty() {
                                    stderr = fallback_stderr;
                                }
                                terminal_error = Self::is_tmux_terminal_attach_error(&stderr);
                            }
                            Err(err) if Self::is_terminal_attach_unavailable_error(&err) => {
                                if stderr.trim().is_empty() {
                                    stderr = err.to_string();
                                }
                                terminal_error = true;
                            }
                            Err(err) => return Err(err),
                        }
                    } else if terminal_error {
                        // Keep first stderr for hint selection when fallbacks don't apply.
                        stderr = original_stderr;
                    }
                }

                // tmux client/server version mismatch can manifest as `open terminal failed: not a terminal`
                // when attaching to an old tmux server after upgrading tmux. Detect this case and
                // retry using the tmux binary that is currently running the server (when available).
                let mut tmux_mismatch_hint: Option<String> = None;
                let mut tmux_mismatch_attach_cmd: Option<String> = None;
                if terminal_error && stderr.contains("not a terminal") {
                    let client_version = Self::tmux_client_version();
                    let server_version = Self::tmux_server_version(&tmux_target);
                    if let (Some(client_version), Some(server_version)) =
                        (client_version.as_ref(), server_version.as_ref())
                    {
                        if client_version != server_version {
                            tmux_mismatch_hint = Some(format!(
                                "Hint: tmux client/server versions differ (client {client_version}, server {server_version}). \
This often happens after upgrading tmux without restarting the long-running tmux server. \
Either restart the tmux server (`tmux kill-server`) or attach using the server's tmux binary."
                            ));
                            if let Some(server_tmux) = Self::tmux_server_executable(&tmux_target)
                                .or_else(|| {
                                    Self::tmux_binary_from_path_matching_version(server_version)
                                })
                            {
                                match run_tmux_with_bin(
                                    server_tmux.as_os_str(),
                                    primary_tty_target.clone(),
                                    primary_set_ctty,
                                    None,
                                ) {
                                    Ok(fallback) => {
                                        if fallback.status.success() {
                                            return Ok(());
                                        }
                                        stderr =
                                            String::from_utf8_lossy(&fallback.stderr).to_string();
                                        if Self::is_tmux_terminal_capability_error(&stderr) {
                                            if let Err(err) = Self::ensure_tmux_terminal_rgb_feature(
                                                "xterm-256color",
                                            ) {
                                                tracing::warn!(
                                                    error = %err,
                                                    "Failed to set tmux terminal-features RGB for xterm-256color"
                                                );
                                            }
                                            match run_tmux_with_bin(
                                                server_tmux.as_os_str(),
                                                primary_tty_target.clone(),
                                                primary_set_ctty,
                                                Some("xterm-256color"),
                                            ) {
                                                Ok(fallback_term) => {
                                                    if fallback_term.status.success() {
                                                        return Ok(());
                                                    }
                                                    let fallback_term_stderr =
                                                        String::from_utf8_lossy(
                                                            &fallback_term.stderr,
                                                        )
                                                        .to_string();
                                                    if !fallback_term_stderr.trim().is_empty() {
                                                        stderr = fallback_term_stderr;
                                                    }
                                                }
                                                Err(err)
                                                    if Self::is_terminal_attach_unavailable_error(
                                                        &err,
                                                    ) =>
                                                {
                                                    if stderr.trim().is_empty() {
                                                        stderr = err.to_string();
                                                    }
                                                }
                                                Err(err) => return Err(err),
                                            }
                                        }
                                        terminal_error =
                                            Self::is_tmux_terminal_attach_error(&stderr);
                                        tmux_mismatch_attach_cmd = Some(format!(
                                            "{} -L {} attach-session -t {}",
                                            server_tmux.display(),
                                            tmux_socket,
                                            tmux_target
                                        ));
                                    }
                                    Err(err)
                                        if Self::is_terminal_attach_unavailable_error(&err) =>
                                    {
                                        stderr = err.to_string();
                                        terminal_error = true;
                                        tmux_mismatch_attach_cmd = Some(format!(
                                            "{} -L {} attach-session -t {}",
                                            server_tmux.display(),
                                            tmux_socket,
                                            tmux_target
                                        ));
                                    }
                                    Err(err) => return Err(err),
                                }
                            }
                        }
                    }
                }
                if terminal_error {
                    let hint = if stderr.contains("not a terminal") {
                        tmux_mismatch_hint.as_deref().unwrap_or(
                            "Hint: reconnect with `ssh -tt -o RequestTTY=force` to ensure a \
controlling TTY is available for tmux.",
                        )
                    } else if Self::is_tmux_terminal_capability_error(&stderr) {
                        "Hint: install terminfo for your terminal (e.g. Ghostty), or attach with \
`TERM=xterm-256color tmux -L <socket> attach-session -t <target>`."
                    } else {
                        ""
                    };
                    tracing::warn!(
                        multiplexer_id = %multiplexer.id(),
                        session_name,
                        stderr = %stderr.trim(),
                        "Skipping tmux attach: terminal unavailable"
                    );
                    #[allow(clippy::disallowed_methods)]
                    {
                        eprintln!("tmux auto-attach skipped: {}", stderr.trim());
                        if !hint.is_empty() {
                            eprintln!("{hint}");
                        }
                        if let Some(cmd) = tmux_mismatch_attach_cmd.as_deref() {
                            eprintln!("Run: {cmd}");
                        } else {
                            eprintln!(
                                "Run: {}",
                                Self::manual_tmux_attach_command(&tmux_socket, &tmux_target)
                            );
                        }
                    }
                    return Ok(());
                }
                anyhow::bail!(
                    "tmux attach failed with status: {} ({})",
                    output.status,
                    stderr.trim()
                );
            }

            return Ok(());
        }

        // For development, just run the dashboard directly
        let deps = Self::create_dashboard_dependencies(
            repo,
            self.remote_server.clone(),
            self.api_key.clone(),
            self.bearer_token.clone(),
            self.multiplexer.as_ref().and_then(|m| m.to_core_type()),
            Some(fs_snapshots),
            Some(vec![]), // Default to no experimental features for development mode
            None,
            tui_config.clone(),
        )
        .await?;
        Self::run_dashboard_with_tmux_runtime_bindings(
            deps,
            DashboardRegistration::new(self.remote_server.is_none(), self.primary),
        )
        .await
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

        // The dashboard process is the one that registers with the daemon
        // (the daemon takes its pid from the connection), so the claim has to
        // be made there.
        if self.primary {
            cmd.push_str(" --primary");
        }

        cmd
    }

    async fn run_dashboard_with_tmux_runtime_bindings(
        deps: TuiDependencies,
        registration: DashboardRegistration,
    ) -> Result<()> {
        if let Err(err) = Self::install_tmux_runtime_bindings_for_current_window() {
            tracing::warn!(error = %err, "Failed to install tmux runtime dashboard bindings");
        }
        // Held for as long as the dashboard runs; dropping it deregisters.
        let lease = registration.register().await;
        let mut deps = deps;
        // The targets of `surface=tui` links reach the dashboard's event loop.
        deps.open_targets = lease.as_ref().and_then(|lease| lease.take_targets());
        run_dashboard(deps).await.map_err(|e| anyhow::anyhow!("TUI error: {}", e))
    }

    fn install_tmux_runtime_bindings_for_current_window() -> Result<()> {
        if std::env::var_os("TMUX").is_none() {
            return Ok(());
        }

        let output = ah_mux::tmux::tmux_command()
            .args(["display-message", "-p", "#{session_name}:#{window_index}"])
            .reliable_output()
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

        // Explicitly name the dashboard window so it appears as "ah-dashboard" in
        // the tmux status bar. `start_session` creates the initial window with
        // `new-session -d -s <session>` which inherits the default shell name;
        // the `WindowOptions.title` (`-n`) is only applied by `open_window`.
        let _ = ah_mux::tmux::tmux_command()
            .args(["rename-window", "-t", &dashboard_target, "ah-dashboard"])
            .status();

        if let Err(err) = Self::install_tmux_truecolor_support(session_name) {
            tracing::warn!(error = %err, "Failed to enable tmux truecolor support");
        }
        Self::install_tmux_dashboard_shortcut(session_name, &dashboard_target)?;
        Self::install_tmux_mouse_pane_navigation_bindings(session_name)?;
        Ok(())
    }

    fn install_tmux_dashboard_shortcut(session_name: &str, window_id: &str) -> Result<()> {
        let dashboard_target = if window_id.contains(':') {
            window_id.to_string()
        } else {
            format!("{session_name}:{window_id}")
        };

        let status = ah_mux::tmux::tmux_command()
            .args([
                "set-option",
                "-t",
                session_name,
                "@ah_dashboard_window",
                &dashboard_target,
            ])
            .status()
            .context("Failed to set tmux dashboard window option")?;
        if !status.success() {
            anyhow::bail!("tmux set-option failed for dashboard window");
        }

        // Keep a global fallback so F1 still works after switching to another session.
        // The global option is the AUTHORITATIVE source — `build_dashboard_switch_command`
        // queries it first.
        let _ = ah_mux::tmux::tmux_command()
            .args([
                "set-option",
                "-g",
                "@ah_dashboard_window",
                &dashboard_target,
            ])
            .status();

        // Best-effort: remove stale `@ah_dashboard_window` from OTHER sessions left
        // over by previous dashboard runs. Without this, the session-scoped option on
        // a stale session (e.g. "ah:3") takes precedence over the correct global value
        // when `show-options -v` is called from that session's context.
        if let Ok(output) = ah_mux::tmux::tmux_command()
            .args(["list-sessions", "-F", "#{session_name}"])
            .reliable_output()
        {
            let sessions = String::from_utf8_lossy(&output.stdout);
            for session in sessions.lines() {
                let session = session.trim();
                if session.is_empty() || session == session_name {
                    continue;
                }
                let _ = ah_mux::tmux::tmux_command()
                    .args(["set-option", "-u", "-t", session, "@ah_dashboard_window"])
                    .reliable_output();
            }
        }

        // Best-effort: keep the dashboard window name stable so keybindings and heuristics
        // work even when tmux automatic renaming is enabled.
        let _ = ah_mux::tmux::tmux_command()
            .args([
                "set-window-option",
                "-t",
                &dashboard_target,
                "automatic-rename",
                "off",
            ])
            .status();
        let _ = ah_mux::tmux::tmux_command()
            .args([
                "set-window-option",
                "-t",
                &dashboard_target,
                "allow-rename",
                "off",
            ])
            .status();

        // NOTE: We intentionally use a `run-shell` wrapper instead of tmux format expansion in the
        // `select-window -t ...` argument. In practice, tmux doesn't reliably expand `#{@user_opts}`
        // in key-bound commands, resulting in errors like:
        //   "command select-window: -t expects an argument"
        // The shell wrapper reads the option via `show-option` and falls back to the dashboard
        // window name in the current session.
        //
        // All `tmux` invocations use `-L <socket>` because `run-shell` executes
        // outside any pane context — `$TMUX` is not set, so bare `tmux` would
        // connect to the default server instead of the Agent Harbor server.
        //
        // Uses the same `build_dashboard_switch_command` logic as the Rust fallback
        // in `session_viewer_model.rs`. The shell command explicitly discovers the
        // client via `list-clients` and passes `-c <client>` to `switch-client`,
        // because `run-shell` spawns a shell whose inner `tmux` invocations are
        // new client connections without implicit session/client context. Without
        // `-c`, `switch-client` silently fails.
        //
        // Important: `bind-key` eagerly expands tmux formats in command strings.
        // We must escape `#` as `##` so formats survive bind installation and are
        // evaluated at keypress time instead of being frozen to install-time values.
        // See: b43f7624 — fix(tui): use explicit client in switch-client
        let socket = ah_mux::tmux::resolve_tmux_socket();
        let shell_cmd_raw =
            ah_tui::view_model::session_viewer_model::build_dashboard_switch_command(&socket);
        let shell_cmd = Self::escape_tmux_formats_for_binding(&shell_cmd_raw);
        let status = ah_mux::tmux::tmux_command()
            .args(["bind-key", "-n", "F1", "run-shell", &shell_cmd])
            .status()
            .context("Failed to bind tmux dashboard key")?;
        if !status.success() {
            anyhow::bail!("tmux bind-key failed for dashboard shortcut");
        }

        // ESC fallback for dead panes:
        // - If the current pane is dead (`remain-on-exit on`), switch the client
        //   back to the dashboard window so users don't get stuck on the frozen pane.
        // - Otherwise forward a literal ESC to the active pane, preserving in-pane
        //   ESC behavior (interrupt/search dismissal/etc.).
        //
        // This complements the recorder's in-process ESC handling. Dead panes have no
        // process to consume keyboard input, so tmux must handle this case at root-table level.
        let esc_shell_cmd_raw = format!(
            r#"pane="$(tmux -L {socket} display-message -p '#{{pane_id}}' 2>/dev/null)"; dead="$(tmux -L {socket} display-message -p '#{{pane_dead}}' 2>/dev/null)"; if [ "$dead" = "1" ]; then {switch_cmd}; else if [ -n "$pane" ]; then tmux -L {socket} send-keys -t "$pane" Escape 2>/dev/null; else tmux -L {socket} send-keys Escape 2>/dev/null; fi; fi"#,
            socket = socket,
            switch_cmd = shell_cmd_raw,
        );
        // Never surface noisy "returned 1" messages from this fallback binding.
        let esc_shell_cmd = format!(
            "{}; true",
            Self::escape_tmux_formats_for_binding(&esc_shell_cmd_raw)
        );
        let status = ah_mux::tmux::tmux_command()
            .args([
                "bind-key",
                "-T",
                "root",
                "Escape",
                "run-shell",
                &esc_shell_cmd,
            ])
            .status()
            .context("Failed to bind tmux Escape dead-pane fallback")?;
        if !status.success() {
            anyhow::bail!("tmux bind-key failed for Escape dead-pane fallback");
        }

        Ok(())
    }

    fn escape_tmux_formats_for_binding(cmd: &str) -> String {
        cmd.replace('#', "##")
    }

    fn install_tmux_truecolor_support(_session_name: &str) -> Result<()> {
        // Many modern TUIs (including agent CLIs) render with 24-bit (RGB) colours. When tmux
        // doesn't know that the *client terminal* supports RGB, it will downgrade colours to the
        // nearest 256-colour palette, which often shows up as harsh "black patches" in pane UIs.
        //
        // Best-effort enable the `RGB` terminal feature for the current client terminal type.
        // This is server-global, but scoped by terminal type pattern, so it should not affect
        // clients with a different TERM.
        //
        // Ref: https://man7.org/linux/man-pages/man1/tmux.1.html#terminal-features

        // Determine whether the environment hints at truecolor support.
        let colorterm = std::env::var("COLORTERM").unwrap_or_default();
        let colorterm_lower = colorterm.to_ascii_lowercase();
        let hinted_truecolor = colorterm_lower == "truecolor"
            || colorterm_lower == "24bit"
            || colorterm_lower == "24-bit";

        // Try to resolve the exact client terminal name. When this runs inside a
        // freshly created detached session (common for secondary `--name` instances),
        // no client is attached yet and `#{client_termname}` returns empty. In that
        // case we fall back to $TERM (the pane's TERM, e.g. "tmux-256color").
        let client_termname = Self::tmux_client_termname();
        let got_real_client = client_termname.is_some();
        let client_termname =
            client_termname.or_else(|| std::env::var("TERM").ok()).unwrap_or_default();
        let client_termname = client_termname.trim().to_string();
        if client_termname.is_empty() && !hinted_truecolor {
            return Ok(());
        }

        let client_term_lower = client_termname.to_ascii_lowercase();
        let term_likely_truecolor = hinted_truecolor
            || client_term_lower.contains("xterm")
            || client_term_lower.contains("tmux")
            || client_term_lower.contains("screen")
            || client_term_lower.contains("kitty")
            || client_term_lower.contains("wezterm")
            || client_term_lower.contains("ghostty")
            || client_term_lower.contains("alacritty")
            || client_term_lower.contains("foot");
        if !term_likely_truecolor {
            return Ok(());
        }

        Self::ensure_tmux_terminal_rgb_feature(&client_termname)?;

        // If we had to fallback attach via `TERM=xterm-256color`, keep RGB colors there too.
        let high_confidence_truecolor = hinted_truecolor
            || (got_real_client
                && (client_term_lower.contains("kitty")
                    || client_term_lower.contains("wezterm")
                    || client_term_lower.contains("ghostty")
                    || client_term_lower.contains("alacritty")
                    || client_term_lower.contains("foot")));
        if high_confidence_truecolor && client_term_lower != "xterm-256color" {
            let _ = Self::ensure_tmux_terminal_rgb_feature("xterm-256color");
        }

        Ok(())
    }

    fn ensure_tmux_terminal_rgb_feature(termname: &str) -> Result<()> {
        let termname = termname.trim();
        if termname.is_empty() {
            return Ok(());
        }
        let desired_entry = format!("{termname}:RGB");

        let output = ah_mux::tmux::tmux_command()
            .args(["show-options", "-s", "terminal-features"])
            .reliable_output()
            .context("Failed to read tmux terminal-features")?;
        if output.status.success() {
            let current = String::from_utf8_lossy(&output.stdout);
            if current.contains(&desired_entry) {
                return Ok(());
            }
        }

        let status = ah_mux::tmux::tmux_command()
            .args(["set-option", "-as", "terminal-features", &desired_entry])
            .status()
            .context("Failed to set tmux terminal-features RGB")?;
        if !status.success() {
            anyhow::bail!("tmux set-option failed for terminal-features RGB");
        }

        Ok(())
    }

    /// Set `terminal-features` for all common truecolor-capable terminal types
    /// on the tmux server **before** any client attaches.
    ///
    /// Called from the launcher process (outside tmux) before `start_session()`.
    /// This prevents the race condition where `attach-session` evaluates the
    /// client's terminal capabilities before the inner dashboard has a chance
    /// to call `install_tmux_truecolor_support()`.
    ///
    /// The function starts the tmux server (no-op if already running) and then
    /// appends `:RGB` entries for all common terminal types. Because
    /// `terminal-features` is a server-global option, the setting is already
    /// in place when the first client connects via `attach-session`.
    fn install_tmux_truecolor_pre_attach() {
        // Ensure the tmux server is running on the AH socket. `start-server`
        // is a no-op if the server already exists.
        let _ = ah_mux::tmux::tmux_command().args(["start-server"]).status();

        // Common terminal types that support truecolor (24-bit RGB).
        // We set RGB for all of them because at this point we don't know
        // which TERM the attaching client will use.
        const COMMON_TRUECOLOR_TERMS: &[&str] = &[
            "xterm-256color",
            "xterm-direct",
            "tmux-256color",
            "screen-256color",
            "xterm-kitty",
            "wezterm",
            "xterm-ghostty",
            "alacritty",
            "foot",
        ];

        let current = ah_mux::tmux::tmux_command()
            .args(["show-options", "-s", "terminal-features"])
            .reliable_output()
            .ok()
            .and_then(|o| {
                if o.status.success() {
                    Some(String::from_utf8_lossy(&o.stdout).to_string())
                } else {
                    None
                }
            })
            .unwrap_or_default();

        for term in COMMON_TRUECOLOR_TERMS {
            let entry = format!("{term}:RGB");
            if current.contains(&entry) {
                continue;
            }
            let status = ah_mux::tmux::tmux_command()
                .args(["set-option", "-as", "terminal-features", &entry])
                .status();
            if let Ok(s) = status {
                if !s.success() {
                    tracing::warn!(
                        "Pre-attach: tmux set-option failed for terminal-features entry: {}",
                        entry
                    );
                }
            }
        }
    }

    fn manual_tmux_attach_command(tmux_socket: &str, tmux_target: &str) -> String {
        format!("tmux -L {} attach-session -t {}", tmux_socket, tmux_target)
    }

    fn should_post_attach_to_tmux(started_inside_tmux: bool) -> bool {
        started_inside_tmux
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
            .reliable_output()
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

    fn is_tmux_terminal_attach_error(stderr: &str) -> bool {
        stderr.contains("not a terminal")
            || stderr.contains("open terminal failed")
            || stderr.contains("missing or unsuitable terminal")
            || stderr.contains("can't use /dev/tty")
    }

    fn is_tmux_terminal_capability_error(stderr: &str) -> bool {
        stderr.contains("missing or unsuitable terminal")
            || stderr.contains("terminal does not support clear")
    }

    fn is_tmux_tty_attach_error(stderr: &str) -> bool {
        stderr.contains("not a terminal") || stderr.contains("can't use /dev/tty")
    }

    fn is_terminal_attach_unavailable_error(err: &anyhow::Error) -> bool {
        err.chain()
            .find_map(|cause| {
                cause.downcast_ref::<std::io::Error>().filter(|io_err| {
                    io_err.kind() == std::io::ErrorKind::PermissionDenied || {
                        #[cfg(unix)]
                        {
                            io_err.raw_os_error() == Some(libc::EPERM)
                                || io_err.raw_os_error() == Some(libc::ENOTTY)
                                || io_err.raw_os_error() == Some(libc::EIO)
                        }
                        #[cfg(not(unix))]
                        false
                    }
                })
            })
            .is_some()
    }

    fn tmux_client_termname() -> Option<String> {
        std::env::var_os("TMUX")?;

        let output = std::process::Command::new("tmux")
            .args(["display-message", "-p", "#{client_termname}"])
            .reliable_output()
            .ok()?;
        if !output.status.success() {
            return None;
        }

        let termname = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if termname.is_empty() {
            None
        } else {
            Some(termname)
        }
    }

    fn tmux_client_version() -> Option<String> {
        let mut probe = std::process::Command::new("tmux");
        probe.arg("-V");
        let output = crate::tool_probe::probe_tool(probe)?;
        if !output.status.success() {
            return None;
        }
        let rendered = String::from_utf8_lossy(&output.stdout);
        let version = rendered.split_whitespace().nth(1)?.trim();
        if version.is_empty() {
            None
        } else {
            Some(version.to_string())
        }
    }

    fn tmux_server_version(target: &str) -> Option<String> {
        let output = ah_mux::tmux::tmux_command()
            .args(["display-message", "-p", "-t", target, "#{version}"])
            .reliable_output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if version.is_empty() {
            None
        } else {
            Some(version)
        }
    }

    #[cfg(target_os = "linux")]
    fn tmux_server_pid(target: &str) -> Option<u32> {
        let output = ah_mux::tmux::tmux_command()
            .args(["display-message", "-p", "-t", target, "#{pid}"])
            .reliable_output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let pid = String::from_utf8_lossy(&output.stdout).trim().to_string();
        pid.parse::<u32>().ok()
    }

    fn tmux_server_executable(target: &str) -> Option<PathBuf> {
        #[cfg(target_os = "linux")]
        {
            let pid = Self::tmux_server_pid(target)?;
            let exe_link = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
            // When the executable has been removed on disk, Linux appends " (deleted)".
            // Strip it so we can best-effort re-run the server binary if it still exists.
            let exe_rendered = exe_link.to_string_lossy();
            let cleaned = exe_rendered.strip_suffix(" (deleted)").unwrap_or(&exe_rendered);
            let cleaned = cleaned.trim();
            if cleaned.is_empty() {
                None
            } else {
                Some(PathBuf::from(cleaned))
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = target;
            None
        }
    }

    fn tmux_binary_from_path_matching_version(version: &str) -> Option<PathBuf> {
        let target_version = version.trim();
        if target_version.is_empty() {
            return None;
        }

        let path = std::env::var_os("PATH")?;
        let mut seen = HashSet::new();
        let mut candidates = Vec::new();
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join("tmux");
            if seen.insert(candidate.clone()) {
                candidates.push(candidate);
            }
        }

        // PATH can be Nix-only while a running legacy tmux server comes from Homebrew/MacPorts.
        // Probe common install paths as a best-effort fallback.
        for absolute_candidate in [
            PathBuf::from("/opt/homebrew/bin/tmux"),
            PathBuf::from("/usr/local/bin/tmux"),
            PathBuf::from("/opt/local/bin/tmux"),
        ] {
            if seen.insert(absolute_candidate.clone()) {
                candidates.push(absolute_candidate);
            }
        }

        for candidate in candidates {
            if !Self::is_executable_file(&candidate) {
                continue;
            }
            if Self::tmux_binary_version_for_path(&candidate).as_deref() == Some(target_version) {
                return Some(candidate);
            }
        }

        None
    }

    fn tmux_binary_version_for_path(tmux_bin: &Path) -> Option<String> {
        let mut probe = std::process::Command::new(tmux_bin);
        probe.arg("-V");
        let output = crate::tool_probe::probe_tool(probe)?;
        if !output.status.success() {
            return None;
        }
        let rendered = String::from_utf8_lossy(&output.stdout);
        let version = rendered.split_whitespace().nth(1)?.trim();
        if version.is_empty() {
            None
        } else {
            Some(version.to_string())
        }
    }

    fn is_executable_file(path: &Path) -> bool {
        let metadata = match std::fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(_) => return false,
        };
        if !metadata.is_file() {
            return false;
        }

        #[cfg(unix)]
        {
            metadata.permissions().mode() & 0o111 != 0
        }

        #[cfg(not(unix))]
        {
            true
        }
    }

    fn install_tmux_mouse_pane_navigation_bindings(session_name: &str) -> Result<()> {
        // Enable tmux mouse mode for pane navigation, copy-mode text selection, and
        // scrollback browsing. The HeadlessPaneFilter (record.rs) strips mouse tracking
        // and alternate screen DEC private modes from agent pane output, so tmux sees
        // these panes as having NO application mouse tracking. This means:
        //
        //   - Clicks are NOT forwarded to the agent program (no in-pane modal triggers).
        //   - tmux's default mouse handlers fire instead: pane selection on click,
        //     copy-mode entry on drag, word selection on double-click, line selection
        //     on triple-click.
        //
        // IMPORTANT: We must NOT override MouseDown1Pane in the root key table. A
        // custom MouseDown1Pane binding replaces tmux's internal handler which sets up
        // drag-tracking state. Without that state, MouseDrag1Pane never fires and
        // drag-to-select is broken. Since the HeadlessPaneFilter already prevents click
        // forwarding, the default handler gives us both pane selection AND working
        // drag-to-highlight. Similarly, DoubleClick1Pane and TripleClick1Pane are left
        // at their defaults (word / line selection in copy-mode) because the filter
        // prevents them from reaching the agent.
        //
        // Previous overrides for MouseDown1Pane, DoubleClick1Pane, TripleClick1Pane
        // are explicitly unbound below to clean up stale bindings from earlier runs
        // that persist in the tmux server.
        //
        // When the TUI dashboard is the active pane, crossterm mouse capture is ON,
        // so tmux bindings never fire (crossterm intercepts first). When an agent pane
        // is focused, the dashboard toggles crossterm capture OFF
        // (via `suspend_dashboard_mouse_input_for_tmux_focus`), letting tmux handle
        // mouse events directly.
        //
        // Note: key bindings and mouse mode are set server-globally (`-g`) because
        // agent-harbor uses multiple tmux sessions on the same server: the dashboard
        // session (`agent-harbor-<name>`) and the agent window session (`ah`).
        // Per-session `-t <session>` would only cover the dashboard session, leaving
        // agent windows without the mouse bindings they rely on.
        //
        // Ref: https://man7.org/linux/man-pages/man1/tmux.1.html

        // Enable tmux mouse mode so wheel/drag events reach tmux even when agent panes
        // have mouse tracking disabled (our keyboard-first mode). This lets tmux handle
        // scrollback and selection via copy-mode while the application keeps mouse
        // capture off to preserve native scrollback/history.
        let status = ah_mux::tmux::tmux_command()
            .args(["set-option", "-g", "mouse", "on"])
            .status()
            .context("Failed to enable tmux mouse mode")?;
        if !status.success() {
            anyhow::bail!("tmux set-option failed for mouse mode");
        }

        // Remove stale overrides from previous runs that broke drag-to-select.
        // After unbinding, tmux's default handlers provide:
        //   MouseDown1Pane   → select pane + set up drag tracking
        //   DoubleClick1Pane → enter copy-mode, select word
        //   TripleClick1Pane → enter copy-mode, select line
        //
        // unbind-key returns success even if the key was never bound, so these are
        // safe to call unconditionally.
        for key in &["MouseDown1Pane", "DoubleClick1Pane", "TripleClick1Pane"] {
            let status = ah_mux::tmux::tmux_command()
                .args(["unbind-key", "-T", "root", key])
                .status()
                .with_context(|| format!("Failed to unbind tmux {key}"))?;
            if !status.success() {
                anyhow::bail!("tmux unbind-key failed for {key}");
            }
        }

        // MouseDragEnd1Pane: copy selection and exit copy-mode immediately.
        //
        // `copy-selection-and-cancel` copies the selected text to the tmux paste buffer
        // and immediately exits copy-mode. This is critical because copy-mode freezes
        // the pane's display — new output from the agent is buffered but not rendered
        // until copy-mode exits. Staying in copy-mode (as `copy-selection-no-clear`
        // does) would block the agent's live output from appearing.
        //
        // The trade-off is that the visual highlight disappears on mouse-up, but this
        // matches standard terminal behaviour (e.g. iTerm2, Alacritty) and avoids
        // freezing the agent pane.
        //
        // History: DS-089/DS-161 used plain `copy-selection` which stayed in copy-mode
        // without visible highlight, trapping users. `copy-selection-and-cancel` avoids
        // both the invisible-trap and the rendering-freeze failure modes.
        //
        // Ref: tmux(1) — COPY MODE section, `copy-selection-and-cancel` command
        for table in &["copy-mode", "copy-mode-vi"] {
            let status = ah_mux::tmux::tmux_command()
                .args([
                    "bind-key",
                    "-T",
                    table,
                    "MouseDragEnd1Pane",
                    "send-keys",
                    "-X",
                    "copy-selection-and-cancel",
                ])
                .status()
                .with_context(|| format!("Failed to bind tmux MouseDragEnd1Pane in {table}"))?;
            if !status.success() {
                anyhow::bail!("tmux bind-key failed for MouseDragEnd1Pane in {table}");
            }
        }

        // WheelUpPane / WheelDownPane: scroll support for panes WITHOUT application
        // mouse tracking (mouse_any_flag=0). Panes with mouse tracking get scroll events
        // forwarded directly by tmux, bypassing these bindings entirely.
        //
        // The HeadlessPaneFilter strips alternate screen sequences so agent panes
        // normally have alternate_on=0 (primary screen). The alternate_on check is
        // kept as a safety net for non-headless panes or edge cases.
        //
        // Dead panes (pane_dead=1) cannot process keystrokes, so sending C-Up/Down
        // to them is useless. The condition guards against this: C-Up/Down is only
        // sent when alternate_on=1 AND the pane is alive.
        //
        // Priority:
        //   1. Alternate screen + alive pane → send Ctrl+Up/Down to the application.
        //   2. Already in copy-mode → replay scroll into copy-mode.
        //   3. Otherwise (dead pane, normal pane) → enter copy-mode and replay for
        //      tmux scrollback navigation.
        //
        // Ref: tmux(1) — #{alternate_on}, #{pane_dead} format variables
        let status = ah_mux::tmux::tmux_command()
            .args([
                "bind-key",
                "-T",
                "root",
                "WheelUpPane",
                "if-shell",
                "-F",
                "#{&&:#{alternate_on},#{?#{pane_dead},0,1}}",
                "send-keys C-Up",
                "if-shell -F '#{pane_in_mode}' 'send-keys -M' 'select-pane -t =; copy-mode -e; send-keys -M'",
            ])
            .status()
            .context("Failed to bind tmux WheelUpPane")?;
        if !status.success() {
            anyhow::bail!("tmux bind-key failed for WheelUpPane");
        }

        let status = ah_mux::tmux::tmux_command()
            .args([
                "bind-key",
                "-T",
                "root",
                "WheelDownPane",
                "if-shell",
                "-F",
                "#{&&:#{alternate_on},#{?#{pane_dead},0,1}}",
                "send-keys C-Down",
                "if-shell -F '#{pane_in_mode}' 'send-keys -M' 'select-pane -t =; copy-mode -e; send-keys -M'",
            ])
            .status()
            .context("Failed to bind tmux WheelDownPane")?;
        if !status.success() {
            anyhow::bail!("tmux bind-key failed for WheelDownPane");
        }

        // Reduce escape-time to prevent paste delays in agent panes.
        // The default 500ms causes tmux to pause on every ESC character encountered
        // during paste (bracketed paste markers contain ESC), producing truncation and
        // input freezes for large pastes (~2-5 KB).
        // 10ms is the standard recommendation (fast enough for paste throughput, high
        // enough to catch legitimate escape sequences over slow SSH connections).
        // Ref: https://github.com/tmux/tmux/wiki/FAQ#what-is-the-escape-time-option
        let status = ah_mux::tmux::tmux_command()
            .args(["set-option", "-t", session_name, "escape-time", "10"])
            .status()
            .context("Failed to set tmux escape-time")?;
        if !status.success() {
            anyhow::bail!("tmux set-option failed for escape-time");
        }

        // Forward SSH_AUTH_SOCK to the session environment so that agent panes created
        // by any code path (not just those using the `-e` flag) can perform
        // SSH-authenticated git operations. Without this, tmux inherits the environment
        // from session creation time and never updates it, causing "Permission denied
        // (publickey)" when the agent tries `git push` via SSH.
        //
        // The `-e` flag on `new-window` already forwards SSH_AUTH_SOCK for explicitly
        // created windows, but `set-environment` covers the session-level fallback and
        // any future code paths that create windows without explicit env injection.
        //
        // Ref: DS-133 (SSH_AUTH_SOCK forwarding gap)
        if let Ok(sock) = std::env::var("SSH_AUTH_SOCK") {
            let _ = ah_mux::tmux::tmux_command()
                .args([
                    "set-environment",
                    "-t",
                    session_name,
                    "SSH_AUTH_SOCK",
                    &sock,
                ])
                .status();
        }

        Ok(())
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
            .context("failed to create database manager for TUI dependencies")?;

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
                // Remote mode: the local TUI still drives the multiplexer
                // pane (M13e2 will build the SessionLauncher with the local
                // user-terminal multiplexer here). Until then, leaving the
                // launcher as `None` is fine — the dashboard's Go button
                // routes through `RpcTaskManager`-mediated flows that don't
                // require a local launcher.
                session_launcher: None,
                repositories_enumerator,
                branches_enumerator,
                agents_enumerator: agents_enumerator.clone(),
                settings: Settings::from_config().unwrap_or_else(|_| Settings::default()),
                tui_config,
                current_repository,
                experimental_features,
                terminal_config: None,
                account_limits: account_limits_source(),
                // The remote server's inbox, over the dashboard's own client.
                inbox: Some(Arc::new(rest_client.clone())
                    as ah_tui::view_model::dashboard_inbox::InboxSource),
                // The remote server's account picker, over the same client.
                account_picker: Some(Arc::new(rest_client.clone())
                    as ah_tui::view_model::account_picker::AccountPickerSource),
                open_targets: None,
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
                        let choice =
                            ah_tui_multiplexer::determine_multiplexer_choice(&terminal_envs);
                        match choice {
                            ah_tui_multiplexer::MultiplexerChoice::InSupportedMultiplexer(
                                multiplexer_type,
                            ) => {
                                tracing::info!(
                                    multiplexer_type = ?multiplexer_type,
                                    "Auto-detected multiplexer for task manager"
                                );
                                multiplexer_type
                            }
                            ah_tui_multiplexer::MultiplexerChoice::InSupportedTerminal => {
                                tracing::info!(
                                    "Auto-detected supported terminal, using tmux for task manager"
                                );
                                ah_domain_types::MultiplexerType::Tmux
                            }
                            ah_tui_multiplexer::MultiplexerChoice::UnsupportedEnvironment => {
                                tracing::warn!(
                                    "Unsupported terminal environment, defaulting to tmux for task manager"
                                );
                                ah_domain_types::MultiplexerType::Tmux
                            }
                        }
                    }
                }
            };

            let _ = recording_disabled;

            // M13c Pass D: build the multiplexer and wrap it in a
            // SessionLauncher. The dashboard owns the launcher and uses it
            // when the user clicks Go; the daemon's RpcTaskManager remains
            // the source of truth for task state. Errors from
            // `build_multiplexer` are surfaced as `None` so unsupported
            // environments still let the dashboard render — the launch
            // button will just produce a clear "session launcher not
            // configured" error if used.
            let session_launcher: Option<
                std::sync::Arc<ah_tui::view_model::dashboard_model::DashboardSessionLauncher>,
            > = match ah_tui_multiplexer::build_multiplexer(multiplexer_preference) {
                Ok(mux) => Some(std::sync::Arc::new(
                    ah_tui_multiplexer::SessionLauncher::new(mux, None),
                )),
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "Failed to build multiplexer for SessionLauncher; launch button disabled"
                    );
                    None
                }
            };

            // SC2 (B): prefer the new `server.pid` location; fall back to
            // `daemon.pid` if a pre-SC2 daemon is still running locally.
            let pid_file_path = if std::env::var_os("AH_DAEMON_PID_FILE").is_some() {
                ah_server::paths::pid_file_path_from_env_or_default()
            } else {
                let new_path = ah_server::paths::default_pid_file_path();
                if new_path.exists() {
                    new_path
                } else {
                    let legacy = ah_server::paths::legacy_default_pid_file_path();
                    if legacy.exists() { legacy } else { new_path }
                }
            };
            let control_sock_path = ah_server::paths::control_socket_path_from_env_or_default();
            let exe =
                std::env::var_os("AH_BIN").map(PathBuf::from).map(Ok).unwrap_or_else(|| {
                    std::env::current_exe().context("locating current executable for daemon spawn")
                })?;
            let log_file = ah_logging::daemon_log_path();
            if let Some(parent) = log_file.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            // The on-demand spawn's argv (`specs/Auto-Daemonization.md`
            // AD-AREQ7): the hidden `ah daemon serve`, whose `--daemon-child`
            // keeps the deprecation banner meant for a person out of the
            // daemon's log.
            let spawn_args: Vec<std::ffi::OsString> = vec![
                exe.clone().into(),
                "--log-file".into(),
                log_file.into(),
                "daemon".into(),
                "serve".into(),
                "--daemon-child".into(),
            ];
            let payload_version = crate::daemon::payload_version_for_executable(&exe);
            let mut spawn_env: Vec<(std::ffi::OsString, std::ffi::OsString)> =
                std::env::vars_os().collect();
            spawn_env.retain(|(key, _)| key != std::ffi::OsStr::new("AH_DAEMON_PAYLOAD_VERSION"));
            spawn_env.push((
                std::ffi::OsString::from("AH_DAEMON_PAYLOAD_VERSION"),
                std::ffi::OsString::from(&payload_version),
            ));
            let opts = ah_server::client::EnsureDaemonOptions {
                pid_file_path,
                control_sock_path,
                spawn_args,
                spawn_env,
                expected_version: Some(payload_version),
                version_match: ah_server::client::PayloadVersionMatch::Exact,
                // Generous: a cold daemon start under load runs migrations +
                // binds sockets and can take tens of seconds while making
                // progress; giving up early fails to reach a healthy daemon.
                overall_timeout: ah_server::client::daemon_discovery_timeout(),
                launchd_registration: None,
            };
            let stream = crate::daemon::launchd_start::ensure_daemon_running(opts)
                .await
                .context("ensuring unified daemon is running")?;
            let rpc = ah_server::rpc::client::RpcTaskManager::connect(stream)
                .await
                .context("connecting RpcTaskManager to daemon control socket")?;
            let task_manager: Arc<dyn ah_core::TaskManager> = rpc;
            if mcp_config_path.is_some() {
                task_manager.set_mcp_config_path(mcp_config_path);
            }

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
                session_launcher,
                repositories_enumerator,
                branches_enumerator,
                agents_enumerator: agents_enumerator.clone(),
                settings,
                tui_config,
                current_repository,
                experimental_features,
                terminal_config: None,
                account_limits: account_limits_source(),
                inbox: local_daemon_inbox_source(),
                account_picker: Some(Arc::new(LocalDaemonAccountPicker::default())),
                open_targets: None,
            })
        };
        deps
    }

    /// Lightweight dependency builder for headless recordings where no TUI viewer is rendered.
    /// Avoids multiplexer/LocalTaskManager initialization that requires terminal remote control.
    pub async fn get_headless_record_dependencies(
        repo: Option<String>,
        experimental_features: Option<Vec<ExperimentalFeature>>,
        tui_config: ah_tui::tui_config::TuiConfig,
    ) -> Result<TuiDependencies> {
        let experimental_features = experimental_features.unwrap_or_default();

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

        // A recording reads only the workspace files, workflows and terms
        // (its viewer's autocompletion), the settings and the TUI
        // configuration (`ah_tui::record::execute`). It never renders the
        // repository or branch picker, launches no task and chooses no agent,
        // so those catalogues are empty stand-ins, and no database is built
        // for them: an in-memory one ran all of `ah-local-db`'s migrations on
        // every launch, 0.55-0.72 s (`specs/Auto-Daemonization.md` R8, RA-M8).
        // A viewer that attaches later builds its own dependencies.
        let catalog = Arc::new(UnconsultedCatalog);
        let agents_enumerator: Arc<dyn ah_core::AgentsEnumerator> = catalog.clone();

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

        let repositories_enumerator: Arc<dyn ah_core::RepositoriesEnumerator> = catalog.clone();
        let branches_enumerator: Arc<dyn ah_core::BranchesEnumerator> = catalog;

        let task_manager: Arc<dyn ah_core::TaskManager> = NullTaskManager::new();

        Ok(TuiDependencies {
            workspace_files,
            workspace_workflows,
            workspace_terms,
            task_manager,
            // Headless record dependencies don't render the dashboard
            // (and don't surface a Go button), so no SessionLauncher is
            // required here.
            session_launcher: None,
            repositories_enumerator,
            branches_enumerator,
            agents_enumerator,
            settings: Settings::from_config().unwrap_or_else(|_| Settings::default()),
            tui_config,
            current_repository,
            experimental_features,
            terminal_config: None,
            // Headless recording shows no dashboard.
            account_limits: None,
            inbox: None,
            account_picker: None,
            open_targets: None,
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

/// The local daemon's inbox for the dashboard (Inbox-Prioritization M7): its
/// `GET /api/v1/inbox`, which merges the inboxes of the servers it is
/// connected to into its own. The daemon is running by now (the dashboard's
/// task manager just connected to it); `None`, and the dashboard's own order,
/// when its REST address cannot be found.
fn local_daemon_inbox_source() -> Option<ah_tui::view_model::dashboard_inbox::InboxSource> {
    let base_url = match crate::rest_cli::discover_local_daemon_rest_base_url() {
        Ok(base_url) => base_url,
        Err(error) => {
            tracing::warn!(error = %error, "the dashboard shows no inbox order: no daemon REST address");
            return None;
        }
    };
    match ah_rest_client::RestClient::from_url(&base_url, AuthConfig::default()) {
        Ok(client) => Some(Arc::new(client)),
        Err(error) => {
            tracing::warn!(error = %error, "the dashboard shows no inbox order");
            None
        }
    }
}

/// The account picker's source in local mode (ACCP-AREQ1): the local
/// daemon's `GET /api/v1/account-picker`.
///
/// The picker lists account names, plans and usage, which is the
/// `account-limits` source's data, so the daemon serves it only to a data
/// credential (SDS5: never the unauthenticated single-user fallback the inbox
/// takes). The credential is the connection-bound GUI token the CLI's other
/// daemon-backed reads use ([`crate::data_access_cmd::DaemonUiClient`]): minted
/// on the first use, valid while the control connection that minted it is
/// open, and kept for the rest of the dashboard's run so every open of the
/// picker reuses it.
#[derive(Default)]
struct LocalDaemonAccountPicker {
    connection: tokio::sync::Mutex<Option<DaemonDataConnection>>,
}

/// What [`LocalDaemonAccountPicker`] holds once it has a credential.
struct DaemonDataConnection {
    base: String,
    token: zeroize::Zeroizing<String>,
    http: reqwest::Client,
    /// Keeps the credential alive; never read.
    _control: ah_ipc::BoxedIpcStream,
}

#[async_trait::async_trait]
impl ah_tui::view_model::account_picker::AccountPickerApi for LocalDaemonAccountPicker {
    async fn items(
        &self,
        agent: &str,
        session_id: Option<&str>,
        repo: Option<&str>,
    ) -> Result<ah_rest_api_contract::AccountPickerItems, String> {
        // Connect on the first use; the request itself needs only the base
        // URL, the token and the HTTP client, copied out so the control
        // stream (which is not `Sync`) is not borrowed across the request.
        let (base, token, http) = {
            let mut connection = self.connection.lock().await;
            if connection.is_none() {
                let (base, token, control) = crate::webui::cli_ui_credential(
                    ah_core::control_plane_wire::UI_CREDENTIAL_CONNECTION_GUI_TOKEN,
                )
                .await
                .map_err(|error| format!("{error:#}"))?;
                let http = reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .map_err(|error| format!("building the HTTP client: {error}"))?;
                *connection = Some(DaemonDataConnection {
                    base,
                    token: zeroize::Zeroizing::new(token),
                    http,
                    _control: control,
                });
            }
            let connected = connection.as_ref().expect("connected above");
            (
                connected.base.clone(),
                connected.token.clone(),
                connected.http.clone(),
            )
        };
        let mut path =
            url::Url::parse("http://localhost/api/v1/account-picker").expect("static path parses");
        {
            let mut pairs = path.query_pairs_mut();
            pairs.append_pair("agent", agent);
            if let Some(session_id) = session_id {
                pairs.append_pair("sessionId", session_id);
            }
            if let Some(repo) = repo {
                pairs.append_pair("repo", repo);
            }
        }
        let url = format!(
            "{base}{}?{}",
            path.path().trim_start_matches('/'),
            path.query().unwrap_or_default()
        );
        let response = http
            .get(&url)
            .header("Authorization", format!("AhUiToken {}", token.as_str()))
            .send()
            .await
            .map_err(|error| format!("calling the daemon: {error}"))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            let detail = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|body| body.get("detail").and_then(|d| d.as_str().map(str::to_string)));
            return Err(match detail {
                Some(detail) => format!("the daemon answered {status}: {detail}"),
                None => format!("the daemon answered {status}"),
            });
        }
        serde_json::from_str(&text).map_err(|error| format!("unreadable answer: {error}"))
    }
}

/// The dashboard's account limits source (milestone AL43;
/// `specs/Account-Limits-Dashboard.md` § "TUI limits page"): the hub-view
/// reader `ah account-limits` reads through
/// ([`crate::credentials::hub_view::display_reader`]), the sort order kept
/// in `tui-state.toml`. `None` (no "Limits" button) only when the
/// configuration cannot be read, which is logged.
fn account_limits_source() -> Option<ah_tui::account_limits::page::AccountLimitsSource> {
    let reader = crate::config::load_config(None, None, None)
        .and_then(|config| crate::credentials::commands::credentials_config_for(&config))
        .and_then(|credentials| crate::credentials::hub_view::display_reader(&credentials));
    let reader = match reader {
        Ok(reader) => reader,
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "account limits: the limits page has no source");
            return None;
        }
    };
    let prefs: Arc<dyn ah_tui::account_limits::prefs::OrderPreference> =
        match ah_tui::account_limits::prefs::TuiStateFile::for_user() {
            Some(file) => Arc::new(file),
            None => Arc::new(ah_tui::account_limits::prefs::MemoryOrder::default()),
        };
    Some(ah_tui::account_limits::page::AccountLimitsSource::new(
        Arc::new(ah_tui::account_limits::HubAccountLimitsApi::new(reader)),
        prefs,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::RepositoriesEnumerator;
    use ah_local_db::connection::Database;
    use clap::CommandFactory;
    // Only consumed by the `#[cfg(unix)]` `FakeTmuxSessionMultiplexer`
    // `Multiplexer` impl below; gate to match.
    #[cfg(unix)]
    use ah_mux_core::{CommandOptions, PaneId, WindowId};
    // Mutex/OnceLock back the tmux test env lock, which only the Unix-gated
    // tmux tests use (those tests drive a real `tmux` subprocess).
    #[cfg(unix)]
    use std::sync::{Mutex, OnceLock};

    const AGENTHARBORFS_WIRE_VALUES: [(&str, FsSnapshotsType); 4] = [
        ("agentharborfs", FsSnapshotsType::AgentHarborFs),
        ("agentharborfs-fuse", FsSnapshotsType::AgentHarborFsFuse),
        (
            "agentharborfs-interpose",
            FsSnapshotsType::AgentHarborFsInterpose,
        ),
        ("agentharborfs-fskit", FsSnapshotsType::AgentHarborFsFskit),
    ];

    const ACCIDENTAL_SPLIT_AGENTHARBORFS_VALUES: [&str; 4] = [
        "agent-harbor-fs",
        "agent-harbor-fs-fuse",
        "agent-harbor-fs-interpose",
        "agent-harbor-fs-fskit",
    ];

    #[test]
    #[serial_test::parallel(env)]
    fn fs_snapshots_type_parses_documented_agentharborfs_cli_values() {
        for (wire_value, expected) in AGENTHARBORFS_WIRE_VALUES {
            assert_eq!(
                FsSnapshotsType::from_str(wire_value, false),
                Ok(expected),
                "documented --fs-snapshots value {wire_value:?} must remain stable"
            );
        }

        assert_eq!(
            FsSnapshotsType::from_str("agentharborfs-winfsp", false),
            Ok(FsSnapshotsType::AgentHarborFsFuse),
            "the documented WinFSP compatibility alias must remain accepted"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn fs_snapshots_help_exposes_canonical_agentharborfs_values() {
        // Built on the stack `ah` runs Clap on (`crate::on_ah_main_stack`).
        let possible_values: Vec<String> = crate::on_ah_main_stack(|| {
            let command = crate::Cli::command();
            let fs_snapshots_arg = command
                .get_arguments()
                .find(|argument| argument.get_long() == Some("fs-snapshots"))
                .expect("root CLI must expose --fs-snapshots");
            fs_snapshots_arg
                .get_possible_values()
                .into_iter()
                .map(|value| value.get_name().to_owned())
                .collect()
        });

        for (wire_value, _) in AGENTHARBORFS_WIRE_VALUES {
            assert!(
                possible_values.iter().any(|value| value == wire_value),
                "--fs-snapshots possible values must include {wire_value:?}: {possible_values:?}"
            );
        }
        for accidental_value in ACCIDENTAL_SPLIT_AGENTHARBORFS_VALUES {
            assert!(
                possible_values.iter().all(|value| value != accidental_value),
                "--fs-snapshots possible values must not expose accidental Rust identifier spelling {accidental_value:?}: {possible_values:?}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn fs_snapshots_type_serde_preserves_agentharborfs_wire_values() {
        for (wire_value, variant) in AGENTHARBORFS_WIRE_VALUES {
            assert_eq!(
                serde_json::to_string(&variant).expect("serialize FsSnapshotsType"),
                format!("\"{wire_value}\""),
                "serialized FsSnapshotsType value must remain stable"
            );
            assert_eq!(
                serde_json::from_str::<FsSnapshotsType>(&format!("\"{wire_value}\""))
                    .expect("deserialize documented FsSnapshotsType value"),
                variant,
                "documented FsSnapshotsType value {wire_value:?} must deserialize"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn fs_snapshots_type_rejects_accidental_split_agentharborfs_values() {
        for accidental_value in ACCIDENTAL_SPLIT_AGENTHARBORFS_VALUES {
            assert!(
                FsSnapshotsType::from_str(accidental_value, false).is_err(),
                "accidental CLI spelling {accidental_value:?} must not become public API"
            );
            assert!(
                serde_json::from_str::<FsSnapshotsType>(&format!("\"{accidental_value}\""))
                    .is_err(),
                "accidental Serde spelling {accidental_value:?} must not become public API"
            );
        }
    }

    #[cfg(unix)]
    use std::os::unix::io::FromRawFd;

    #[cfg(unix)]
    static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    /// The tmux tests' environment lock. They are also
    /// `#[serial_test::serial(env)]`, which excludes every other test that
    /// changes or depends on the environment; this lock is what their
    /// helpers share. A test that fails while holding it poisons it, and that
    /// failure is its own: the next test takes the lock anyway rather than
    /// failing with "env lock: PoisonError" for a defect it does not have.
    #[cfg(unix)]
    fn lock_env() -> std::sync::MutexGuard<'static, ()> {
        ENV_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    // Only used by Unix-gated tmux tests that mutate process environment.
    #[cfg(unix)]
    struct EnvVarGuard {
        key: &'static str,
        previous: Option<String>,
    }

    #[cfg(unix)]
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

    #[cfg(unix)]
    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            if let Some(previous) = &self.previous {
                std::env::set_var(self.key, previous);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    // Only used by Unix-gated tests: installs a bash shell-script `tmux` stub.
    #[cfg(unix)]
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
        ah_test_process_tree::write_executable(&fake_tmux_bin, fake_tmux_script)
            .expect("write fake tmux script");

        let path_with_fake_tmux = match std::env::var("PATH") {
            Ok(existing_path) => format!("{}:{}", fake_tmux_dir.display(), existing_path),
            Err(_) => fake_tmux_dir.display().to_string(),
        };
        let path_guard = EnvVarGuard::set("PATH", &path_with_fake_tmux);
        let fake_log_path = fake_tmux_log.display().to_string();
        let fake_log_guard = EnvVarGuard::set("FAKE_TMUX_LOG_FILE", &fake_log_path);

        (fake_tmux_dir, fake_tmux_log, path_guard, fake_log_guard)
    }

    // Only used by Unix-gated tests that drive a real `tmux` subprocess.
    #[cfg(unix)]
    struct FakeTmuxSessionMultiplexer;

    #[cfg(unix)]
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

    #[cfg(unix)]
    fn write_fake_tmux_with_version(dir: &std::path::Path, version: &str) -> std::path::PathBuf {
        let tmux_path = dir.join("tmux");
        let script = format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [ "${{1:-}}" = "-V" ]; then
  echo "tmux {version}"
  exit 0
fi
exit 0
"#
        );
        ah_test_process_tree::write_executable(&tmux_path, script)
            .expect("write fake tmux version script");
        tmux_path
    }

    #[test]
    #[serial_test::parallel(env)]
    fn manual_tmux_attach_command_includes_socket() {
        let cmd = TuiArgs::manual_tmux_attach_command("ah-test", "ah:1");
        assert_eq!(cmd, "tmux -L ah-test attach-session -t ah:1");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn tmux_post_attach_only_runs_when_launcher_started_inside_tmux() {
        assert!(
            !TuiArgs::should_post_attach_to_tmux(false),
            "launcher must not re-attach after start_session already blocked outside tmux"
        );
        assert!(
            TuiArgs::should_post_attach_to_tmux(true),
            "launcher must switch clients when start_session returned immediately inside tmux"
        );
    }

    // Unix-only: drives a real `tmux` subprocess. `setup_fake_tmux` installs a
    // bash shell-script stub on PATH, which Windows cannot execute as a binary.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn tmux_current_window_target_reads_tmux_display_message() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _env_guard = lock_env();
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

    // Unix-only: drives a real `tmux` subprocess via the `setup_fake_tmux`
    // bash shell-script stub, which Windows cannot execute as a binary.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn create_and_enter_multiplexer_session_outside_tmux_skips_post_attach() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _env_guard = lock_env();
        let (fake_tmux_dir, fake_tmux_log, _path_guard, _fake_log_guard) = setup_fake_tmux();
        let _tmux_guard = EnvVarGuard::unset("TMUX");
        let _tmux_pane_guard = EnvVarGuard::unset("TMUX_PANE");
        let _ah_socket_guard = EnvVarGuard::set("AH_TMUX_SOCKET", "agent-harbor-35");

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
                Some("35"),
            )
            .await
        });
        assert!(
            result.is_ok(),
            "expected session launch to succeed: {result:?}"
        );

        let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
        let log_size = std::fs::metadata(&fake_tmux_log).map(|meta| meta.len()).unwrap_or(0);
        let log_hint = format!("{} ({} bytes)", fake_tmux_log.display(), log_size);

        assert!(
            tmux_log.contains("start-server"),
            "expected pre-attach tmux setup to run before session start (log: {log_hint})"
        );
        assert!(
            !tmux_log.contains("@ah_dashboard_window"),
            "post-attach dashboard shortcut install must not run outside tmux (log: {log_hint})"
        );
        assert!(
            !tmux_log.contains("bind-key -n F1"),
            "post-attach key binding install must not run outside tmux (log: {log_hint})"
        );
        assert!(
            !tmux_log.contains("attach-session -t"),
            "launcher must not issue a second tmux attach after start_session returns (log: {log_hint})"
        );
        assert!(
            !tmux_log.contains("switch-client -t"),
            "launcher must not issue tmux switch-client outside tmux (log: {log_hint})"
        );

        let _ = std::fs::remove_dir_all(&fake_tmux_dir);
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn create_and_enter_multiplexer_session_inside_tmux_uses_named_session_target() {
        let _env = crate::test_env::EnvSnapshot::take();
        ci_skip_tracker::skip_in_ci!("Requires TTY for tmux switch-client path");
        // The switch-client code path requires a TTY; nextest captures output
        // so /dev/tty is typically unavailable. Skip when that's the case.
        if !std::io::stdin().is_terminal()
            && std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty").is_err()
        {
            tracing::info!("skipping: no usable TTY available (test runner captures output)");
            return;
        }
        let _env_guard = lock_env();
        let (fake_tmux_dir, fake_tmux_log, _path_guard, _fake_log_guard) = setup_fake_tmux();
        let _display_guard =
            EnvVarGuard::set("FAKE_TMUX_DISPLAY_MESSAGE_OUTPUT", "agent-harbor-35:7");
        let _tmux_guard = EnvVarGuard::set("TMUX", "/tmp/tmux-1018/default,123,0");
        let _tmux_pane_guard = EnvVarGuard::set("TMUX_PANE", "%1");
        let _ah_socket_guard = EnvVarGuard::set("AH_TMUX_SOCKET", "agent-harbor-35");
        // Allocate a real PTY so the SSH_TTY path points to an actual terminal
        // device.  This lets the TTY availability check and the TIOCSCTTY
        // ioctl succeed even when stdin/stdout are captured by cargo-nextest.
        let (_pty_master, pty_slave_path) = unsafe {
            let mut master: libc::c_int = 0;
            let mut slave: libc::c_int = 0;
            assert_eq!(
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                ),
                0,
                "openpty failed"
            );
            let slave_name = libc::ttyname(slave);
            assert!(!slave_name.is_null(), "ttyname failed");
            let path = std::ffi::CStr::from_ptr(slave_name).to_str().unwrap().to_owned();
            libc::close(slave);
            (std::fs::File::from_raw_fd(master), path)
        };
        let _ssh_tty_guard = EnvVarGuard::set("SSH_TTY", &pty_slave_path);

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
                Some("35"),
            )
            .await
        });
        assert!(
            result.is_ok(),
            "expected session launch to succeed: {result:?}"
        );

        let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
        let log_size = std::fs::metadata(&fake_tmux_log).map(|meta| meta.len()).unwrap_or(0);
        let log_hint = format!("{} ({} bytes)", fake_tmux_log.display(), log_size);

        assert!(
            tmux_log
                .contains("set-option -t agent-harbor-35 @ah_dashboard_window agent-harbor-35:7"),
            "named session must install dashboard shortcut for its own session target (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("switch-client -t agent-harbor-35:7"),
            "named session must switch to the resolved tmux window target instead of hardcoded :0 (log: {log_hint})"
        );
        assert!(
            !tmux_log
                .contains("set-option -t agent-harbor-35 @ah_dashboard_window agent-harbor-35:0"),
            "named session setup must not fall back to a hardcoded :0 target (log: {log_hint})"
        );

        let _ = std::fs::remove_dir_all(&fake_tmux_dir);
    }

    // Unix-only: drives a real `tmux` subprocess via the `setup_fake_tmux`
    // bash shell-script stub, which Windows cannot execute as a binary.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn create_and_enter_multiplexer_session_inside_tmux_skips_switch_when_target_missing() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _env_guard = lock_env();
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

    #[test]
    #[serial_test::serial(env)]
    #[cfg(unix)]
    fn tmux_binary_from_path_matching_version_prefers_matching_candidate() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _env_guard = lock_env();
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("valid system time")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ah-cli-tmux-version-test-{}-{}",
            std::process::id(),
            unique
        ));
        let v35_dir = root.join("v35");
        let v36_dir = root.join("v36");
        std::fs::create_dir_all(&v35_dir).expect("create v35 directory");
        std::fs::create_dir_all(&v36_dir).expect("create v36 directory");

        let v35_tmux = write_fake_tmux_with_version(&v35_dir, "3.5a");
        let v36_tmux = write_fake_tmux_with_version(&v36_dir, "3.6a");
        let existing_path = std::env::var("PATH").unwrap_or_default();
        let path_guard = EnvVarGuard::set(
            "PATH",
            &format!(
                "{}:{}:{}",
                v35_dir.display(),
                v36_dir.display(),
                existing_path
            ),
        );

        let matched = TuiArgs::tmux_binary_from_path_matching_version("3.6a")
            .expect("expected 3.6a tmux candidate");
        assert_eq!(matched, v36_tmux);
        assert_ne!(matched, v35_tmux);
        assert!(TuiArgs::tmux_binary_from_path_matching_version("9.9").is_none());

        drop(path_guard);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn terminal_attach_error_detects_dev_tty_failure() {
        assert!(TuiArgs::is_tmux_terminal_attach_error(
            "open terminal failed: can't use /dev/tty"
        ));
        assert!(TuiArgs::is_tmux_terminal_attach_error(
            "missing or unsuitable terminal: xterm-ghostty"
        ));
        assert!(!TuiArgs::is_tmux_terminal_attach_error(
            "some unrelated attach failure"
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn terminal_capability_error_detects_terminfo_failures() {
        assert!(TuiArgs::is_tmux_terminal_capability_error(
            "open terminal failed: terminal does not support clear"
        ));
        assert!(TuiArgs::is_tmux_terminal_capability_error(
            "missing or unsuitable terminal: xterm-ghostty"
        ));
        assert!(!TuiArgs::is_tmux_terminal_capability_error(
            "open terminal failed: can't use /dev/tty"
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn terminal_tty_error_detects_tty_control_failures() {
        assert!(TuiArgs::is_tmux_tty_attach_error(
            "open terminal failed: can't use /dev/tty"
        ));
        assert!(TuiArgs::is_tmux_tty_attach_error(
            "open terminal failed: not a terminal"
        ));
        assert!(!TuiArgs::is_tmux_tty_attach_error(
            "missing or unsuitable terminal: xterm-ghostty"
        ));
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn terminal_attach_unavailable_error_detects_eio() {
        use anyhow::Context as _;

        let eio_error = anyhow::Error::from(std::io::Error::from_raw_os_error(libc::EIO));
        assert!(TuiArgs::is_terminal_attach_unavailable_error(&eio_error));

        let wrapped_eio_error =
            Err::<(), std::io::Error>(std::io::Error::from_raw_os_error(libc::EIO))
                .context("Failed to attach to tmux session")
                .expect_err("context-wrapped error");
        assert!(TuiArgs::is_terminal_attach_unavailable_error(
            &wrapped_eio_error
        ));

        let permission_denied_error = anyhow::Error::from(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        ));
        assert!(TuiArgs::is_terminal_attach_unavailable_error(
            &permission_denied_error
        ));

        let unrelated_error = anyhow::Error::from(std::io::Error::from_raw_os_error(libc::EPIPE));
        assert!(!TuiArgs::is_terminal_attach_unavailable_error(
            &unrelated_error
        ));
    }

    /// Verifies tmux dashboard shortcut installs both local/global targets and binds F1 fallback logic.
    // Unix-only: drives a real `tmux` subprocess via the `setup_fake_tmux`
    // bash shell-script stub, which Windows cannot execute as a binary.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn install_tmux_dashboard_shortcut_sets_global_fallback_and_f1_binding() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _env_guard = lock_env();
        let (fake_tmux_dir, fake_tmux_log, _path_guard, _fake_log_guard) = setup_fake_tmux();

        let result = TuiArgs::install_tmux_dashboard_shortcut("sess", "1");
        assert!(result.is_ok(), "expected install to succeed: {result:?}");

        let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
        let log_size = std::fs::metadata(&fake_tmux_log).map(|meta| meta.len()).unwrap_or(0);
        let log_hint = format!("{} ({} bytes)", fake_tmux_log.display(), log_size);

        assert!(
            tmux_log.contains("set-option -t sess @ah_dashboard_window sess:1"),
            "expected session-scoped dashboard target set (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("set-option -g @ah_dashboard_window sess:1"),
            "expected global fallback dashboard target set (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("bind-key -n F1 run-shell"),
            "expected F1 run-shell binding to be installed (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("bind-key -T root Escape run-shell"),
            "expected Escape dead-pane fallback binding to be installed (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("show-options -v @ah_dashboard_window"),
            "expected session option lookup in F1 binding (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("show-options -gv @ah_dashboard_window"),
            "expected global option fallback in F1 binding (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("list-windows -a -F '##S:##I:##W'"),
            "expected F1 binding fallback to dashboard window-name scan (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("ah-dashboard"),
            "expected F1 binding fallback to scan for 'ah-dashboard' window name (log: {log_hint})"
        );
        // The F1 binding's inner tmux calls must use `-L <socket>` because
        // `run-shell` executes outside any pane — bare `tmux` would target
        // the default server instead of the Agent Harbor server.
        let socket = ah_mux::tmux::resolve_tmux_socket();
        let expected_inner_tmux = format!("tmux -L {socket} show-options");
        assert!(
            tmux_log.contains(&expected_inner_tmux),
            "expected F1 binding inner tmux calls to use -L {socket} (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("list-clients"),
            "expected F1 binding to discover client via list-clients (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("switch-client -c \"$client\" -t \"$target\""),
            "expected F1 binding to switch-client with explicit -c client (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("display-message -p '##{pane_dead}'"),
            "expected Escape binding to check pane_dead before switching (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("send-keys -t \"$pane\" Escape"),
            "expected Escape binding to forward ESC to live panes (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("; true"),
            "expected Escape fallback binding to always return success (log: {log_hint})"
        );

        let _ = std::fs::remove_dir_all(&fake_tmux_dir);
    }

    /// Verifies tmux mouse bindings enable drag-to-select, scroll, and copy-mode
    /// while relying on HeadlessPaneFilter to prevent click forwarding to agents.
    ///
    /// Regression: DS-240 — custom MouseDown1Pane broke drag tracking because it
    /// replaced tmux's internal handler that sets up drag state. The fix unbinds
    /// MouseDown1Pane (and DoubleClick/TripleClick) so tmux's defaults fire.
    // Unix-only: drives a real `tmux` subprocess via the `setup_fake_tmux`
    // bash shell-script stub, which Windows cannot execute as a binary.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn install_tmux_mouse_bindings_enable_drag_to_select() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _env_guard = lock_env();
        let (fake_tmux_dir, fake_tmux_log, _path_guard, _fake_log_guard) = setup_fake_tmux();

        let result = TuiArgs::install_tmux_mouse_pane_navigation_bindings("sess");
        assert!(result.is_ok(), "expected install to succeed: {result:?}");

        let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
        let log_size = std::fs::metadata(&fake_tmux_log).map(|meta| meta.len()).unwrap_or(0);
        let log_hint = format!("{} ({} bytes)", fake_tmux_log.display(), log_size);

        // Mouse mode must be enabled globally so tmux receives wheel/drag events in
        // agent panes and can apply the root/copy-mode bindings installed above.
        assert!(
            tmux_log.contains("set-option -g mouse on"),
            "expected mouse mode enabled globally for tmux mouse bindings (log: {log_hint})"
        );

        // MouseDown1Pane, DoubleClick1Pane, TripleClick1Pane must be UNBOUND so
        // tmux's default handlers fire. The defaults provide:
        //   - MouseDown1Pane:   select pane + set up drag tracking (critical!)
        //   - DoubleClick1Pane: enter copy-mode, select word
        //   - TripleClick1Pane: enter copy-mode, select line
        // The HeadlessPaneFilter prevents these from being forwarded to agents.
        assert!(
            tmux_log.contains("unbind-key -T root MouseDown1Pane"),
            "expected MouseDown1Pane unbound to restore drag tracking (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("unbind-key -T root DoubleClick1Pane"),
            "expected DoubleClick1Pane unbound for word selection (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("unbind-key -T root TripleClick1Pane"),
            "expected TripleClick1Pane unbound for line selection (log: {log_hint})"
        );

        // Verify NO bind-key for MouseDown1Pane exists (the old override).
        // Match "bind-key -T root MouseDown1Pane " (trailing space) to avoid
        // false-matching the "unbind-key -T root MouseDown1Pane" line.
        assert!(
            !tmux_log.contains("bind-key -T root MouseDown1Pane "),
            "MouseDown1Pane must NOT be bound — would break drag tracking (log: {log_hint})"
        );

        // WheelUpPane: uses #{&&:#{alternate_on},#{?#{pane_dead},0,1}} to detect
        // alternate-screen panes that are alive. Dead panes always fall through to
        // copy-mode regardless of alternate_on.
        assert!(
            tmux_log.contains("bind-key -T root WheelUpPane if-shell -F #{&&:#{alternate_on},#{?#{pane_dead},0,1}}"),
            "expected WheelUpPane to check alternate_on AND pane_dead (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("send-keys C-Up"),
            "expected WheelUpPane to send C-Up for alive alternate-screen panes (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("copy-mode -e; send-keys -M"),
            "expected WheelUpPane fallback to enter copy-mode for normal/dead panes (log: {log_hint})"
        );

        // WheelDownPane: same #{&&:...} guard as WheelUpPane.
        assert!(
            tmux_log.contains("bind-key -T root WheelDownPane if-shell -F #{&&:#{alternate_on},#{?#{pane_dead},0,1}}"),
            "expected WheelDownPane to check alternate_on AND pane_dead (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("send-keys C-Down"),
            "expected WheelDownPane to send C-Down for alive alternate-screen panes (log: {log_hint})"
        );

        // MouseDragEnd1Pane: copy selection and exit copy-mode (copy-selection-and-cancel).
        // Exits copy-mode immediately so the agent pane resumes rendering live output.
        assert!(
            tmux_log.contains(
                "bind-key -T copy-mode MouseDragEnd1Pane send-keys -X copy-selection-and-cancel"
            ),
            "expected MouseDragEnd1Pane in copy-mode to use copy-selection-and-cancel (log: {log_hint})"
        );
        assert!(
            tmux_log.contains(
                "bind-key -T copy-mode-vi MouseDragEnd1Pane send-keys -X copy-selection-and-cancel"
            ),
            "expected MouseDragEnd1Pane in copy-mode-vi to use copy-selection-and-cancel (log: {log_hint})"
        );

        let _ = std::fs::remove_dir_all(&fake_tmux_dir);
    }

    /// When the real client terminal name is unavailable (e.g., detached session
    /// during secondary `--name` launch), install_tmux_truecolor_support should
    /// set RGB terminal-features for all common terminal types so the eventual
    /// client gets truecolor regardless of its TERM.
    // Unix-only: drives a real `tmux` subprocess via the `setup_fake_tmux`
    // bash shell-script stub, which Windows cannot execute as a binary.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn install_truecolor_sets_multiple_entries_when_no_client_attached() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _env_guard = lock_env();
        let (fake_tmux_dir, fake_tmux_log, _path_guard, _fake_log_guard) = setup_fake_tmux();

        // Simulate running inside a detached tmux session: $TMUX is set (pane
        // context exists) but tmux_client_termname() will return empty because
        // the fake tmux's display-message output is empty. The fallback $TERM
        // gives "tmux-256color" (typical for inner pane), and COLORTERM hints
        // that the outer terminal supports truecolor.
        let _tmux_guard = EnvVarGuard::set("TMUX", "/tmp/fake-tmux-socket,12345,0");
        let _term_guard = EnvVarGuard::set("TERM", "tmux-256color");
        let _colorterm_guard = EnvVarGuard::set("COLORTERM", "truecolor");

        let result = TuiArgs::install_tmux_truecolor_support("sess");
        assert!(result.is_ok(), "expected install to succeed: {result:?}");

        let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
        let log_size = std::fs::metadata(&fake_tmux_log).map(|meta| meta.len()).unwrap_or(0);
        let log_hint = format!("{} ({} bytes)", fake_tmux_log.display(), log_size);

        // When detached with COLORTERM=truecolor, the fallback $TERM
        // (tmux-256color) and xterm-256color should both get RGB.
        assert!(
            tmux_log.contains("tmux-256color:RGB"),
            "expected tmux-256color:RGB entry for fallback TERM (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("xterm-256color:RGB"),
            "expected xterm-256color:RGB entry (high-confidence truecolor via COLORTERM) (log: {log_hint})"
        );

        let _ = std::fs::remove_dir_all(&fake_tmux_dir);
    }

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
            primary: false,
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
            primary: false,
            subcommand: None,
        }
    }

    /// Verifies that the dashboard command always starts with the `tui dashboard`
    /// subcommand and never includes `--multiplexer`.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_build_dashboard_command_omits_multiplexer_none() {
        // None represents auto-detection (no --multiplexer flag)
        let args = make_tui_args(None, None, None, None);
        let cmd =
            args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, args.name.as_deref());

        assert!(!cmd.contains("--multiplexer"));
    }

    /// Verifies that `--multiplexer` is omitted when the explicit Auto variant is used.
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_dashboard_command_omits_multiplexer_auto() {
        let args = make_tui_args(None, None, None, Some(TerminalMultiplexer::Auto));
        let cmd =
            args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, args.name.as_deref());

        assert!(!cmd.contains("--multiplexer"));
    }

    /// Verifies that `--multiplexer` is omitted when no multiplexer is set.
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_dashboard_command_no_multiplexer_set() {
        let args = make_tui_args(None, None, None, None);
        let cmd =
            args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, args.name.as_deref());

        assert!(cmd.contains("tui dashboard"));
        assert!(!cmd.contains("--multiplexer"));
    }

    /// Verifies that `--remote-server` is forwarded to the dashboard command.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn validate_instance_name_rejects_empty() {
        let err = validate_instance_name("").unwrap_err();
        assert!(
            err.to_string().contains("must not be empty"),
            "expected empty rejection, got: {err}"
        );
    }

    /// Verifies that instance names exceeding the max length are rejected.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn derive_instance_socket_with_name() {
        assert_eq!(derive_instance_socket(Some("dev")), "agent-harbor-dev");
        assert_eq!(
            derive_instance_socket(Some("my-test_1")),
            "agent-harbor-my-test_1"
        );
    }

    /// Verifies that derive_instance_socket returns the default when no name is given.
    #[test]
    #[serial_test::parallel(env)]
    fn derive_instance_socket_without_name() {
        assert_eq!(
            derive_instance_socket(None),
            ah_mux::tmux::DEFAULT_TMUX_SOCKET
        );
    }

    // -- build_dashboard_command --name propagation tests -----------------------

    /// Verifies that --name is propagated to the dashboard subcommand.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn build_dashboard_command_omits_name_when_none() {
        let args = make_tui_args_with_name(None);
        let cmd =
            args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, args.name.as_deref());

        assert!(
            !cmd.contains("--name"),
            "command must NOT include --name when not set, got: {cmd}"
        );
    }

    /// M11: `ah tui --primary` reaches the dashboard process, which is the one
    /// that registers with the daemon and claims.
    #[test]
    #[serial_test::parallel(env)]
    fn build_dashboard_command_propagates_primary_only_when_asked() {
        let mut args = make_tui_args_with_name(None);
        let without = args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, None);
        assert!(!without.contains("--primary"), "got: {without}");
        args.primary = true;
        let with = args.build_dashboard_command_with_globals(&FsSnapshotsType::Auto, None);
        assert!(with.ends_with(" --primary"), "got: {with}");
    }

    /// M11: the flag parses on both `ah tui` and `ah tui dashboard`.
    #[test]
    #[serial_test::parallel(env)]
    fn the_primary_flag_parses_on_tui_and_its_dashboard_subcommand() {
        use clap::Parser;
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            tui: TuiArgs,
        }
        let parsed = Wrapper::try_parse_from(["ah", "--primary"]).expect("parse --primary");
        assert!(parsed.tui.primary);
        let parsed = Wrapper::try_parse_from(["ah", "dashboard", "--primary"])
            .expect("parse dashboard --primary");
        match parsed.tui.subcommand {
            Some(TuiSubcommands::Dashboard { primary, .. }) => assert!(primary),
            _ => panic!("expected the dashboard subcommand"),
        }
    }

    /// `acp-client --stdio-bridge` opens no ACP session, so it refuses a
    /// `--model` (it would be dropped) and a `--prompt`; without the bridge
    /// both parse (specs/CLI/tui.md).
    #[test]
    #[serial_test::parallel(env)]
    fn the_stdio_bridge_refuses_a_model_and_a_prompt() {
        use clap::Parser;
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            tui: TuiArgs,
        }
        let base = ["ah", "acp-client", "--acp-agent-cmd", "claude-code-acp"];
        let parse = |extra: &[&str]| {
            Wrapper::try_parse_from(base.iter().chain(extra.iter()).copied()).map(|_| ())
        };
        assert!(parse(&["--stdio-bridge"]).is_ok());
        assert!(parse(&["--model", "opus", "--prompt", "hi"]).is_ok());
        for extra in [&["--model", "opus"][..], &["--prompt", "hi"][..]] {
            let bridged: Vec<&str> = ["--stdio-bridge"].iter().chain(extra).copied().collect();
            let error = parse(&bridged).expect_err("refused with --stdio-bridge");
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{extra:?}: {error}"
            );
        }
    }

    // -- auto-generated instance name tests ------------------------------------

    /// Verifies that `find_next_available_instance_name` returns either a valid
    /// numeric string starting at 2 (or higher if earlier slots are occupied),
    /// or the `pid-<PID>` fallback when all 98 numeric slots are occupied
    /// (e.g. from stale tmux sockets left by previous test runs).
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
        // The local provider canonicalizes discovered paths with
        // `dunce::canonicalize`, which (unlike `std::fs::canonicalize`) does not
        // add the Windows `\\?\` extended-length prefix. Mirror that here so the
        // expected path matches the discovered one on every platform.
        let expected_path = dunce::canonicalize(&repo_dir)
            .expect("canonical repo path")
            .to_string_lossy()
            .to_string();
        assert!(
            repositories.iter().any(|repo| repo.path == expected_path),
            "expected startup scan to include configured repository path"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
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

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn headless_record_dependencies_do_not_require_default_database() {
        let _env = crate::test_env::EnvSnapshot::take();
        let invalid_home = tempfile::NamedTempFile::new().expect("invalid AH_HOME file");
        let invalid_home = invalid_home.path().to_string_lossy().to_string();
        let _ah_home_guard = EnvVarGuard::set("AH_HOME", &invalid_home);
        let _ah_dev_mode_guard = EnvVarGuard::unset("AH_DEV_MODE");

        TuiArgs::get_headless_record_dependencies(
            None,
            None,
            ah_tui::tui_config::TuiConfig::default(),
        )
        .await
        .expect("headless recording should not depend on the default on-disk AH database");
    }

    // -- is_auto_mode tests ---------------------------------------------------

    /// When no CLI flag and no config preference, auto-detection is active.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    /// `--fs-snapshots` must accept exactly the spellings the rest of the tree
    /// uses, and every variant must round-trip through `as_config_str()`.
    ///
    /// Regression guard for the rename that broke the whole AgentHarborFS bench
    /// matrix.  clap's `ValueEnum` and serde's `rename_all` derive kebab-case
    /// from the *Rust identifier*, so renaming `AgentFsFuse` ->
    /// `AgentHarborFsFuse` silently changed the accepted CLI value from
    /// `agentfs-fuse` to `agent-harbor-fs-fuse` — a spelling nothing else
    /// produces.  `as_config_str()` still returned `agentharborfs-fuse`, the doc
    /// comments still documented `agentharborfs-fuse`, and `bench/ah_bench.py`
    /// still passed `agentharborfs-fuse`, so all six AgentHarborFS cells failed
    /// in ~22ms with `error: invalid value 'agentharborfs-fuse'` before any
    /// sandbox was created.
    ///
    /// Asserting via `as_config_str()` rather than a hand-written list means a
    /// future rename cannot drift the two apart without failing here.
    #[test]
    #[serial_test::parallel(env)]
    fn fs_snapshots_accepts_documented_spellings() {
        use clap::ValueEnum as _;

        // 1. Every variant's canonical CLI value equals its config string.
        for variant in crate::tui::FsSnapshotsType::value_variants() {
            let config = variant.as_config_str();
            let parsed = crate::tui::FsSnapshotsType::from_str(config, true).unwrap_or_else(|e| {
                panic!(
                    "`--fs-snapshots {config}` is rejected by clap ({e}), but \
                         `as_config_str()` returns exactly that string.  The CLI \
                         and the rest of the tree disagree about how to spell \
                         {variant:?}; pin the variant's `#[value(name = ...)]`."
                )
            });
            assert_eq!(
                parsed, *variant,
                "`{config}` parsed to {parsed:?} but `as_config_str()` produced \
                 it from {variant:?}"
            );
        }

        // 2. The spellings the bench matrix and the docs use, explicitly — so a
        //    reader can see the contract without deriving it.
        let expected = [
            ("agentharborfs", crate::tui::FsSnapshotsType::AgentHarborFs),
            (
                "agentharborfs-fuse",
                crate::tui::FsSnapshotsType::AgentHarborFsFuse,
            ),
            (
                "agentharborfs-winfsp",
                crate::tui::FsSnapshotsType::AgentHarborFsFuse,
            ),
            (
                "agentharborfs-interpose",
                crate::tui::FsSnapshotsType::AgentHarborFsInterpose,
            ),
            (
                "agentharborfs-fskit",
                crate::tui::FsSnapshotsType::AgentHarborFsFskit,
            ),
        ];
        for (spelling, want) in expected {
            let got = crate::tui::FsSnapshotsType::from_str(spelling, true).unwrap_or_else(|e| {
                panic!("`--fs-snapshots {spelling}` must be accepted, got: {e}")
            });
            assert_eq!(got, want, "`{spelling}` must decode to {want:?}");
        }

        // 3. The pre-rename spellings stay accepted so existing configs and
        //    scripts do not break.
        let legacy = [
            ("agentfs", crate::tui::FsSnapshotsType::AgentHarborFs),
            (
                "agentfs-fuse",
                crate::tui::FsSnapshotsType::AgentHarborFsFuse,
            ),
            (
                "agentfs-winfsp",
                crate::tui::FsSnapshotsType::AgentHarborFsFuse,
            ),
            (
                "agentfs-interpose",
                crate::tui::FsSnapshotsType::AgentHarborFsInterpose,
            ),
            (
                "agentfs-fskit",
                crate::tui::FsSnapshotsType::AgentHarborFsFskit,
            ),
        ];
        for (spelling, want) in legacy {
            let got = crate::tui::FsSnapshotsType::from_str(spelling, true).unwrap_or_else(|e| {
                panic!("legacy `--fs-snapshots {spelling}` must still work, got: {e}")
            });
            assert_eq!(got, want, "legacy `{spelling}` must decode to {want:?}");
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

#[cfg(test)]
mod headless_record_dependencies_tests {
    /// A recording's dependencies carry no catalogue it does not read and
    /// build no database for one (RA-M8, `specs/Auto-Daemonization.md` R8):
    /// the repository, branch and agent catalogues are the unconsulted
    /// stand-ins, which list nothing, while the workspace files the viewer's
    /// autocompletion reads are the repository's own.
    #[tokio::test]
    async fn a_recording_builds_no_catalogue_it_does_not_read() {
        let dir = tempfile::tempdir().expect("scratch");
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .expect("git init");
        assert!(status.success());
        let deps = super::TuiArgs::get_headless_record_dependencies(
            Some(dir.path().to_string_lossy().into_owned()),
            None,
            ah_tui::tui_config::TuiConfig::default(),
        )
        .await
        .expect("the headless dependencies");
        assert_eq!(
            deps.repositories_enumerator.description(),
            super::UNCONSULTED_CATALOG
        );
        assert_eq!(
            deps.branches_enumerator.description(),
            super::UNCONSULTED_CATALOG
        );
        assert!(deps.repositories_enumerator.list_repositories().await.is_empty());
        assert!(deps.branches_enumerator.list_branches("any").await.is_empty());
        let agents = deps.agents_enumerator.enumerate_agents().await.expect("the catalogue");
        assert!(agents.agents.is_empty());
        assert_eq!(agents.source.as_deref(), Some(super::UNCONSULTED_CATALOG));
        assert!(
            deps.current_repository.is_some(),
            "the repository is still detected"
        );
    }
}
