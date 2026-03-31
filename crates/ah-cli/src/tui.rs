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
use ah_mux_core::{Multiplexer, WindowOptions};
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
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::IsTerminal;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::broadcast;
use tokio::time::{Duration, sleep};
use uuid::Uuid;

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
        value_parser = parse_instance_name_arg,
        help = "Named instance for running multiple isolated dashboards (e.g. --name dev)"
    )]
    pub(crate) name: Option<String>,

    /// Explicit live dashboard control socket path.
    ///
    /// For live-QA automation, this takes precedence over `--name` and the
    /// default instance when resolving the dashboard control socket.
    #[arg(
        long = "dashboard-socket",
        value_name = "PATH",
        help = "Explicit live dashboard control socket path (takes precedence over --name)"
    )]
    pub(crate) dashboard_socket: Option<PathBuf>,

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
        #[arg(long, value_parser = parse_instance_name_arg, help = "Named instance for multi-dashboard isolation")]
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
    /// Send keystrokes to an agent session's PTY.
    ///
    /// Routes input through the TUI control socket when a dashboard is running,
    /// or falls back to direct tmux `send-keys` when no dashboard is available.
    /// This enables external agents to interact with running agent sessions.
    #[command(name = "send-keys")]
    SendKeys(SendKeysArgs),
    /// Normalize the live dashboard draft set.
    #[command(name = "reset-drafts")]
    ResetDrafts(ResetDraftsArgs),
    /// Replace the selected agent set on a live dashboard draft.
    #[command(name = "set-draft-agents")]
    SetDraftAgents(SetDraftAgentsArgs),
    /// Inspect the current live dashboard state.
    Inspect(InspectArgs),
    /// Send a click to the live dashboard.
    Click(ClickArgs),
    /// Capture the dashboard pane, active pane, or a session pane.
    Capture(CaptureArgs),
    /// Explore the live dashboard through a reproducible action policy.
    Explore(Box<ExploreArgs>),
}

#[derive(Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum InspectScope {
    Summary,
    Targets,
    Capture,
    All,
}

impl InspectScope {
    fn as_str(&self) -> &'static str {
        match self {
            InspectScope::Summary => "summary",
            InspectScope::Targets => "targets",
            InspectScope::Capture => "capture",
            InspectScope::All => "all",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum LiveTarget {
    Dashboard,
    Active,
}

#[derive(Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum CaptureTarget {
    Dashboard,
    Active,
    Session,
}

#[derive(Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum CaptureFormat {
    Plain,
    Ansi,
    Json,
}

impl CaptureFormat {
    fn as_str(&self) -> &'static str {
        match self {
            CaptureFormat::Plain => "plain",
            CaptureFormat::Ansi => "ansi",
            CaptureFormat::Json => "json",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum MouseButtonArg {
    Left,
    Right,
    Middle,
}

impl MouseButtonArg {
    fn as_str(&self) -> &'static str {
        match self {
            MouseButtonArg::Left => "left",
            MouseButtonArg::Right => "right",
            MouseButtonArg::Middle => "middle",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveClickRoute {
    TtyMouse,
    TmuxSynthetic,
    DashboardControlSocket,
}

fn resolve_active_click_route(
    active_pane: &str,
    dashboard_pane: &str,
    has_explicit_coords: bool,
) -> ActiveClickRoute {
    if has_explicit_coords {
        ActiveClickRoute::TtyMouse
    } else if active_pane != dashboard_pane {
        ActiveClickRoute::TmuxSynthetic
    } else {
        ActiveClickRoute::DashboardControlSocket
    }
}

/// Arguments for sending keystrokes to a live dashboard or agent session.
#[derive(Args)]
pub struct SendKeysArgs {
    /// Session ID to send keys to
    #[arg(long, value_name = "SESSION_ID")]
    pub session_id: Option<String>,

    /// Send keys to the dashboard pane or the active pane in the dashboard session.
    #[arg(long, value_enum)]
    pub target: Option<LiveTarget>,

    /// Send literal text instead of symbolic key tokens.
    #[arg(long, value_name = "TEXT")]
    pub literal: Option<String>,

    /// Replace the contents of the dashboard draft textarea instead of sending tmux keystrokes.
    ///
    /// Requires `--target dashboard --literal ...` and routes through the live
    /// control socket for deterministic automation.
    #[arg(long)]
    pub replace: bool,

    /// Draft index to update when using `--replace`.
    #[arg(long, default_value_t = 0)]
    pub draft_index: usize,

    /// Key sequence(s) to send (e.g. "Hello" or "C-c" or "Enter").
    ///
    /// tmux-style key names (C-c, Enter, Escape, etc.) are interpreted by the
    /// tmux routing path.
    #[arg(value_name = "KEYS", num_args = 0..)]
    pub keys: Vec<String>,

    /// Emit JSON output instead of human-readable text
    #[arg(long)]
    pub json: bool,
}

impl SendKeysArgs {
    /// Send keystrokes to a live dashboard target or agent session.
    #[allow(clippy::disallowed_methods)] // CLI command prints to stdout
    pub async fn run(
        self,
        name: Option<&str>,
        dashboard_socket: Option<&Path>,
    ) -> anyhow::Result<()> {
        let session_id = self.session_id.clone();
        let live_target = self.target.clone();
        let literal = self.literal.clone();
        let json = self.json;
        let keys = self.keys.clone();

        let selector_count = usize::from(session_id.is_some()) + usize::from(live_target.is_some());
        if selector_count != 1 {
            if json {
                crate::exit_json_error(
                    crate::CliExitCode::ValidationError,
                    "Exactly one of --session-id or --target must be provided",
                );
            }
            anyhow::bail!("Exactly one of --session-id or --target must be provided");
        }

        if literal.is_some() && !keys.is_empty() {
            if json {
                crate::exit_json_error(
                    crate::CliExitCode::ValidationError,
                    "--literal cannot be combined with symbolic key arguments",
                );
            }
            anyhow::bail!("--literal cannot be combined with symbolic key arguments");
        }
        if literal.is_none() && keys.is_empty() {
            if json {
                crate::exit_json_error(
                    crate::CliExitCode::ValidationError,
                    "Provide either --literal <TEXT> or at least one KEY token",
                );
            }
            anyhow::bail!("Provide either --literal <TEXT> or at least one KEY token");
        }

        if self.replace
            && !matches!(live_target, Some(LiveTarget::Dashboard))
            && session_id.is_none()
        {
            if json {
                crate::exit_json_error(
                    crate::CliExitCode::ValidationError,
                    "--replace is only supported with --target dashboard",
                );
            }
            anyhow::bail!("--replace is only supported with --target dashboard");
        }
        if self.replace && literal.is_none() {
            if json {
                crate::exit_json_error(
                    crate::CliExitCode::ValidationError,
                    "--replace requires --literal <TEXT>",
                );
            }
            anyhow::bail!("--replace requires --literal <TEXT>");
        }
        if self.replace && session_id.is_some() {
            if json {
                crate::exit_json_error(
                    crate::CliExitCode::ValidationError,
                    "--replace cannot be used with --session-id",
                );
            }
            anyhow::bail!("--replace cannot be used with --session-id");
        }

        if let Some(session_id) = session_id {
            let socket = tmux_socket_name_for_instance(name);
            if let Some(literal) = literal {
                let response = if let Some(path) = dashboard_socket {
                    crate::tui_bridge::call_path(
                        path,
                        "session.inject_input",
                        serde_json::json!({"session_id": session_id, "input": literal}),
                    )
                    .await
                } else {
                    crate::tui_bridge::session_inject_input_named(name, &session_id, &literal).await
                };
                if let Some(resp) = response {
                    if let Some(ref err) = resp.error {
                        if json {
                            crate::exit_json_error(
                                crate::CliExitCode::RuntimeError,
                                &format!("Control socket error: {}", err.message),
                            );
                        }
                        anyhow::bail!("Control socket error: {}", err.message);
                    }

                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "sent": true,
                                "route": "control_socket",
                                "target": "session",
                                "session_id": session_id,
                                "literal": literal,
                            }))?
                        );
                    } else {
                        println!("Sent literal input to session '{}'", session_id);
                    }
                    return Ok(());
                }
            }

            let target = resolve_session_pane_target(&socket, &session_id).await?;
            send_tmux_keys(&socket, &target, self.literal.as_deref(), &self.keys)?;
            emit_send_keys_result(
                json,
                serde_json::json!({
                    "sent": true,
                    "route": "tmux",
                    "target": "session",
                    "session_id": session_id,
                    "tmux_target": target,
                    "keys": self.keys,
                    "literal": self.literal,
                }),
                "Sent keys to session target",
            )?;
            return Ok(());
        }

        let live_target = live_target.expect("validated target");
        if self.replace {
            let literal = literal.expect("validated literal for replace");
            let response = if let Some(path) = dashboard_socket {
                crate::tui_bridge::set_tui_draft_text_path(path, self.draft_index, &literal).await
            } else {
                crate::tui_bridge::set_tui_draft_text_named(name, self.draft_index, &literal).await
            }
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Dashboard draft replacement requires a live dashboard control socket"
                )
            })?;

            if let Some(err) = response.error {
                if json {
                    crate::exit_json_error(
                        crate::CliExitCode::RuntimeError,
                        &format!("Control socket error: {}", err.message),
                    );
                }
                anyhow::bail!("Control socket error: {}", err.message);
            }

            emit_send_keys_result(
                json,
                serde_json::json!({
                    "sent": true,
                    "route": "control_socket",
                    "target": "dashboard_draft",
                    "draft_index": self.draft_index,
                    "replace": true,
                    "literal": self.literal,
                }),
                "Updated dashboard draft text",
            )?;
            return Ok(());
        }

        let snapshot = load_dashboard_snapshot(name, dashboard_socket).await?;
        let socket = tmux_socket_name_for_snapshot(&snapshot, name);
        let dashboard_target = resolve_dashboard_pane_target(&snapshot)?;
        let session_name = dashboard_session_name(&snapshot)?;
        let active_client = if matches!(live_target, LiveTarget::Active) {
            resolve_active_client_target(&socket, &session_name)?
        } else {
            None
        };
        let active_target = if matches!(live_target, LiveTarget::Active) {
            Some(
                active_client
                    .as_ref()
                    .map(|client| client.pane_id.clone())
                    .unwrap_or(resolve_active_pane_target(&socket, &session_name)?),
            )
        } else {
            None
        };

        if matches!(live_target, LiveTarget::Active)
            && keys_match_dashboard_shortcut(literal.as_deref(), &keys)
        {
            let client_name = active_client
                .as_ref()
                .map(|client| client.client_name.as_str())
                .filter(|name| !name.trim().is_empty())
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "No tmux client name could be resolved for the active pane F1 shortcut"
                    )
                })?;

            switch_tmux_client_to_target(&socket, client_name, &dashboard_target)?;
            emit_send_keys_result(
                json,
                serde_json::json!({
                    "sent": true,
                    "route": "tmux_client",
                    "target": "active",
                    "shortcut": "F1",
                    "client_name": client_name,
                    "tmux_target": dashboard_target,
                    "keys": self.keys,
                    "literal": self.literal,
                }),
                "Switched the active tmux client back to the dashboard",
            )?;
            return Ok(());
        }

        let use_dashboard_control_socket = matches!(live_target, LiveTarget::Dashboard)
            || active_target.as_deref() == Some(dashboard_target.as_str());

        if use_dashboard_control_socket {
            let response = if let Some(path) = dashboard_socket {
                crate::tui_bridge::send_tui_keys_path(path, literal.as_deref(), &keys).await
            } else {
                crate::tui_bridge::send_tui_keys_named(name, literal.as_deref(), &keys).await
            };
            if let Some(response) = response {
                if let Some(err) = response.error {
                    if json {
                        crate::exit_json_error(
                            crate::CliExitCode::RuntimeError,
                            &format!("Control socket error: {}", err.message),
                        );
                    }
                    anyhow::bail!("Control socket error: {}", err.message);
                }

                emit_send_keys_result(
                    json,
                    serde_json::json!({
                        "sent": true,
                        "route": "control_socket",
                        "target": match live_target {
                            LiveTarget::Dashboard => "dashboard",
                            LiveTarget::Active => "active",
                        },
                        "keys": self.keys,
                        "literal": self.literal,
                    }),
                    "Sent keys to live target",
                )?;
                return Ok(());
            }
        }

        let target = match live_target {
            LiveTarget::Dashboard => dashboard_target,
            LiveTarget::Active => active_target.expect("validated active target"),
        };

        send_tmux_keys(&socket, &target, self.literal.as_deref(), &self.keys)?;
        emit_send_keys_result(
            json,
            serde_json::json!({
                "sent": true,
                "route": "tmux",
                "target": match live_target {
                    LiveTarget::Dashboard => "dashboard",
                    LiveTarget::Active => "active",
                },
                "tmux_target": target,
                "keys": self.keys,
                "literal": self.literal,
            }),
            "Sent keys to live target",
        )?;

        Ok(())
    }
}

#[derive(Args)]
pub struct ResetDraftsArgs {
    /// Number of draft cards to keep.
    #[arg(long, default_value_t = 1)]
    pub keep: usize,

    /// Clear the kept draft's textarea contents after pruning.
    #[arg(long)]
    pub clear: bool,

    /// Emit JSON output instead of human-readable text
    #[arg(long)]
    pub json: bool,
}

impl ResetDraftsArgs {
    #[allow(clippy::disallowed_methods)]
    pub async fn run(
        self,
        name: Option<&str>,
        dashboard_socket: Option<&Path>,
    ) -> anyhow::Result<()> {
        let response = if let Some(path) = dashboard_socket {
            crate::tui_bridge::reset_tui_drafts_path(path, self.keep, self.clear).await
        } else {
            crate::tui_bridge::reset_tui_drafts_named(name, self.keep, self.clear).await
        }
        .ok_or_else(|| {
            anyhow::anyhow!("Dashboard draft reset requires a live dashboard control socket")
        })?;

        if let Some(err) = response.error {
            if self.json {
                crate::exit_json_error(
                    crate::CliExitCode::RuntimeError,
                    &format!("Control socket error: {}", err.message),
                );
            }
            anyhow::bail!("Control socket error: {}", err.message);
        }

        if self.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "reset": true,
                    "route": "control_socket",
                    "target": "dashboard_drafts",
                    "keep": self.keep.max(1),
                    "clear_text": self.clear,
                }))?
            );
        } else {
            println!(
                "Reset dashboard drafts to {} clean card{}",
                self.keep.max(1),
                if self.keep.max(1) == 1 { "" } else { "s" }
            );
        }
        Ok(())
    }
}

#[derive(Args)]
pub struct SetDraftAgentsArgs {
    /// Draft card index to update.
    #[arg(long, default_value_t = 0)]
    pub draft_index: usize,

    /// Agent display name(s) to apply to the draft. Repeat for arena mode.
    #[arg(long = "agent", required = true)]
    pub agents: Vec<String>,

    /// Emit JSON output instead of human-readable text
    #[arg(long)]
    pub json: bool,
}

impl SetDraftAgentsArgs {
    #[allow(clippy::disallowed_methods)]
    pub async fn run(
        self,
        name: Option<&str>,
        dashboard_socket: Option<&Path>,
    ) -> anyhow::Result<()> {
        let response = if let Some(path) = dashboard_socket {
            crate::tui_bridge::set_tui_draft_agents_path(path, self.draft_index, &self.agents).await
        } else {
            crate::tui_bridge::set_tui_draft_agents_named(name, self.draft_index, &self.agents)
                .await
        }
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Dashboard draft agent replacement requires a live dashboard control socket"
            )
        })?;

        if let Some(err) = response.error {
            if self.json {
                crate::exit_json_error(
                    crate::CliExitCode::RuntimeError,
                    &format!("Control socket error: {}", err.message),
                );
            }
            anyhow::bail!("Control socket error: {}", err.message);
        }

        if self.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "updated": true,
                    "route": "control_socket",
                    "target": "dashboard_draft_agents",
                    "draft_index": self.draft_index,
                    "model_names": self.agents,
                }))?
            );
        } else {
            println!(
                "Updated dashboard draft {} agents to {}",
                self.draft_index,
                self.agents.join(", ")
            );
        }

        Ok(())
    }
}

#[derive(Args)]
pub struct InspectArgs {
    /// Output detail level
    #[arg(long, value_enum, default_value = "summary")]
    pub scope: InspectScope,

    /// Emit JSON output instead of human-readable text
    #[arg(long)]
    pub json: bool,
}

impl InspectArgs {
    #[allow(clippy::disallowed_methods)]
    pub async fn run(
        self,
        name: Option<&str>,
        dashboard_socket: Option<&Path>,
    ) -> anyhow::Result<()> {
        let result =
            load_dashboard_snapshot_with_scope(name, dashboard_socket, self.scope.as_str()).await?;
        if self.json {
            println!("{}", serde_json::to_string_pretty(&result)?);
        } else {
            let instance =
                result.get("instance").and_then(|value| value.as_str()).unwrap_or("default");
            let focus = result
                .pointer("/dashboard/focus/kind")
                .and_then(|value| value.as_str())
                .unwrap_or("unknown");
            let modal = result
                .pointer("/dashboard/active_modal/kind")
                .and_then(|value| value.as_str())
                .unwrap_or("none");
            let target_count = result
                .pointer("/dashboard/targets")
                .and_then(|value| value.as_array())
                .map(|targets| targets.len())
                .unwrap_or_default();
            println!("Instance: {instance}");
            println!("Focus:    {focus}");
            println!("Modal:    {modal}");
            println!("Targets:  {target_count}");
        }
        Ok(())
    }
}

#[derive(Args)]
pub struct ClickArgs {
    /// Click target
    #[arg(long, value_enum, default_value = "dashboard")]
    pub target: LiveTarget,

    /// Resolve coordinates from a stable target ID exposed by `ah tui inspect --json`
    #[arg(long, value_name = "TARGET_ID")]
    pub target_id: Option<String>,

    /// Explicit terminal column
    #[arg(long)]
    pub col: Option<u16>,

    /// Explicit terminal row
    #[arg(long)]
    pub row: Option<u16>,

    /// Mouse button
    #[arg(long, value_enum, default_value = "left")]
    pub button: MouseButtonArg,

    /// Click count
    #[arg(long, default_value = "1")]
    pub count: u8,

    /// Emit JSON output instead of human-readable text
    #[arg(long)]
    pub json: bool,
}

impl ClickArgs {
    #[allow(clippy::disallowed_methods)]
    pub async fn run(
        self,
        name: Option<&str>,
        dashboard_socket: Option<&Path>,
    ) -> anyhow::Result<()> {
        if self.target_id.is_none() && (self.col.is_none() || self.row.is_none()) {
            if self.json {
                crate::exit_json_error(
                    crate::CliExitCode::ValidationError,
                    "Click requires --target-id or both --col and --row",
                );
            }
            anyhow::bail!("Click requires --target-id or both --col and --row");
        }

        if self.target == LiveTarget::Active {
            let snapshot = load_dashboard_snapshot(name, dashboard_socket).await?;
            let socket = tmux_socket_name_for_snapshot(&snapshot, name);
            let session_name = dashboard_session_name(&snapshot)?;
            let active_client = resolve_active_client_target(&socket, &session_name)?;
            let active_pane = if let Some(client) = active_client.as_ref() {
                client.pane_id.clone()
            } else {
                resolve_active_pane_target(&socket, &session_name)?
            };
            let dashboard_pane = resolve_dashboard_pane_target(&snapshot)?;
            let active_route = resolve_active_click_route(
                &active_pane,
                &dashboard_pane,
                self.col.is_some() && self.row.is_some(),
            );
            match active_route {
                ActiveClickRoute::TtyMouse => {
                    let button = self.button.clone();
                    let (col, row) = (
                        self.col.expect("validated col"),
                        self.row.expect("validated row"),
                    );
                    let injected_col = col.saturating_add(1);
                    let injected_row = row.saturating_add(1);
                    dispatch_tmux_mouse_click(
                        &socket,
                        &active_pane,
                        button.clone(),
                        self.count,
                        injected_col,
                        injected_row,
                    )?;
                    let result = serde_json::json!({
                    "clicked": true,
                    "route": "tty_mouse",
                    "target": "active",
                    "tmux_target": active_pane,
                    "synthetic": false,
                    "button": button.as_str(),
                    "count": self.count,
                    "col": col,
                    "row": row,
                    "injected_col": injected_col,
                    "injected_row": injected_row,
                    });
                    if self.json {
                        println!("{}", serde_json::to_string_pretty(&result)?);
                    } else {
                        println!("Injected live mouse click into active pane");
                    }
                    return Ok(());
                }
                ActiveClickRoute::TmuxSynthetic => {
                    let button = self.button.clone();
                    dispatch_tmux_active_pane_click(
                        &socket,
                        &active_pane,
                        button.clone(),
                        self.count,
                    )?;
                    let result = serde_json::json!({
                        "clicked": true,
                        "route": "tmux",
                        "target": "active",
                        "tmux_target": active_pane,
                        "synthetic": true,
                        "button": button.as_str(),
                        "count": self.count,
                    });
                    if self.json {
                        println!("{}", serde_json::to_string_pretty(&result)?);
                    } else {
                        println!("Dispatched synthetic tmux click to active pane");
                    }
                    return Ok(());
                }
                ActiveClickRoute::DashboardControlSocket => {}
            }
        }

        let mut params = serde_json::Map::new();
        if let Some(target_id) = &self.target_id {
            params.insert(
                "target_id".into(),
                serde_json::Value::String(target_id.clone()),
            );
        }
        if let Some(col) = self.col {
            params.insert("col".into(), serde_json::json!(col));
        }
        if let Some(row) = self.row {
            params.insert("row".into(), serde_json::json!(row));
        }
        params.insert(
            "button".into(),
            serde_json::Value::String(self.button.as_str().to_string()),
        );
        params.insert("count".into(), serde_json::json!(self.count));

        let response = if let Some(path) = dashboard_socket {
            crate::tui_bridge::click_tui_path(path, serde_json::Value::Object(params)).await
        } else {
            crate::tui_bridge::click_tui_named(name, serde_json::Value::Object(params)).await
        }
        .ok_or_else(|| anyhow::anyhow!("No live dashboard control socket is available"))?;

        if let Some(error) = response.error {
            if self.json {
                crate::exit_json_error(crate::CliExitCode::RuntimeError, &error.message);
            }
            anyhow::bail!("{}", error.message);
        }

        let result = response
            .result
            .ok_or_else(|| anyhow::anyhow!("Dashboard click returned no result"))?;
        if self.json {
            println!("{}", serde_json::to_string_pretty(&result)?);
        } else {
            println!("Dashboard click dispatched");
        }
        Ok(())
    }
}

#[derive(Args)]
pub struct CaptureArgs {
    /// Capture target
    #[arg(long, value_enum, default_value = "dashboard")]
    pub target: CaptureTarget,

    /// Session ID to capture when `--target session`
    #[arg(long, value_name = "SESSION_ID")]
    pub session_id: Option<String>,

    /// Capture format
    #[arg(long, value_enum, default_value = "plain")]
    pub format: CaptureFormat,

    /// Optional file path to write the capture body to
    #[arg(long, value_name = "PATH")]
    pub output: Option<PathBuf>,

    /// Emit JSON metadata instead of human-readable text
    #[arg(long)]
    pub json: bool,
}

impl CaptureArgs {
    #[allow(clippy::disallowed_methods)]
    pub async fn run(
        self,
        name: Option<&str>,
        dashboard_socket: Option<&Path>,
    ) -> anyhow::Result<()> {
        if self.target == CaptureTarget::Session && self.session_id.is_none() {
            if self.json {
                crate::exit_json_error(
                    crate::CliExitCode::ValidationError,
                    "--session-id is required when --target session",
                );
            }
            anyhow::bail!("--session-id is required when --target session");
        }

        let snapshot = if matches!(
            self.target,
            CaptureTarget::Dashboard | CaptureTarget::Active
        ) {
            Some(load_dashboard_snapshot(name, dashboard_socket).await?)
        } else {
            None
        };
        let socket = snapshot
            .as_ref()
            .map(|snapshot| tmux_socket_name_for_snapshot(snapshot, name))
            .unwrap_or_else(|| tmux_socket_name_for_instance(name));

        let tmux_target = match self.target {
            CaptureTarget::Dashboard => {
                resolve_dashboard_pane_target(snapshot.as_ref().expect("snapshot for dashboard"))?
            }
            CaptureTarget::Active => {
                let session_name =
                    dashboard_session_name(snapshot.as_ref().expect("snapshot for active"))?;
                resolve_active_pane_target(&socket, &session_name)?
            }
            CaptureTarget::Session => {
                resolve_session_pane_target(&socket, self.session_id.as_deref().unwrap()).await?
            }
        };

        let capture = capture_tmux_pane(&socket, &tmux_target, &self.format)?;

        if let Some(output) = &self.output {
            if let Some(parent) = output.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("Failed to create {}", parent.display()))?;
            }
            std::fs::write(output, &capture.body)
                .with_context(|| format!("Failed to write capture to {}", output.display()))?;
        }

        let target_name = match self.target {
            CaptureTarget::Dashboard => "dashboard",
            CaptureTarget::Active => "active",
            CaptureTarget::Session => "session",
        };

        if self.json {
            let mut obj = serde_json::json!({
                "captured": true,
                "route": "tmux",
                "target": target_name,
                "format": self.format.as_str(),
                "tmux_target": tmux_target,
                "line_count": capture.line_count,
            });
            if let Some(session_id) = &self.session_id {
                obj["session_id"] = serde_json::Value::String(session_id.clone());
            }
            if let Some(output) = &self.output {
                obj["output_path"] = serde_json::Value::String(output.display().to_string());
            } else {
                obj["body"] = match self.format {
                    CaptureFormat::Json => serde_json::from_str(&capture.body)
                        .unwrap_or_else(|_| serde_json::Value::String(capture.body.clone())),
                    _ => serde_json::Value::String(capture.body.clone()),
                };
            }
            println!("{}", serde_json::to_string_pretty(&obj)?);
        } else if self.output.is_none() {
            println!("{}", capture.body);
        } else if let Some(output) = &self.output {
            println!("{}", output.display());
        }

        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum ExplorePolicyKind {
    Random,
    Mixed,
    #[value(name = "llm-command")]
    LlmCommand,
    #[value(name = "llm-openai")]
    LlmOpenai,
}

impl ExplorePolicyKind {
    fn as_str(&self) -> &'static str {
        match self {
            ExplorePolicyKind::Random => "random",
            ExplorePolicyKind::Mixed => "mixed",
            ExplorePolicyKind::LlmCommand => "llm-command",
            ExplorePolicyKind::LlmOpenai => "llm-openai",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum ExploreEpisodeKind {
    DraftAuthoring,
    LaunchOptions,
    AgentSelection,
    OpponentSelection,
    TaskLifecycle,
    TaskInfo,
}

impl ExploreEpisodeKind {
    fn as_str(&self) -> &'static str {
        match self {
            ExploreEpisodeKind::DraftAuthoring => "draft_authoring",
            ExploreEpisodeKind::LaunchOptions => "launch_options",
            ExploreEpisodeKind::AgentSelection => "agent_selection",
            ExploreEpisodeKind::OpponentSelection => "opponent_selection",
            ExploreEpisodeKind::TaskLifecycle => "task_lifecycle",
            ExploreEpisodeKind::TaskInfo => "task_info",
        }
    }

    fn all() -> &'static [ExploreEpisodeKind] {
        &[
            ExploreEpisodeKind::DraftAuthoring,
            ExploreEpisodeKind::LaunchOptions,
            ExploreEpisodeKind::AgentSelection,
            ExploreEpisodeKind::OpponentSelection,
            ExploreEpisodeKind::TaskLifecycle,
            ExploreEpisodeKind::TaskInfo,
        ]
    }
}

#[derive(Args, Clone, Debug)]
#[command(after_help = r#"EXAMPLES:
  # Reproducible seeded exploration against a named dashboard instance
  ah tui --name checkcheck16 explore --seed 42 --steps 80 --allow-launches

  # LLM-guided exploration using an external command that reads the policy prompt on stdin
  ah tui --name checkcheck16 explore \
    --policy llm-command \
    --llm-command 'codex exec --json -'

  # Mixed local/LLM exploration that keeps routine navigation local and
  # escalates to the configured LLM for higher-value modal or repeated states
  ah tui --name checkcheck16 explore \
    --policy mixed \
    --llm-command 'codex exec --json -' \
    --allow-launches

  # LLM-guided exploration using OpenAI Responses API
  OPENAI_API_KEY=... ah tui --name checkcheck16 explore \
    --policy llm-openai \
    --openai-model gpt-5.4-mini \
    --allow-launches
"#)]
pub struct ExploreArgs {
    /// Action-selection policy.
    #[arg(long, value_enum, default_value = "random")]
    pub policy: ExplorePolicyKind,

    /// Random seed used for candidate sampling and artifact naming.
    #[arg(long)]
    pub seed: Option<u64>,

    /// Number of exploration steps to execute.
    #[arg(long, default_value_t = 64)]
    pub steps: usize,

    /// Delay after each action before re-inspecting the dashboard.
    #[arg(long, default_value_t = 350)]
    pub settle_ms: u64,

    /// Maximum number of visible task cards before launch actions are filtered out.
    #[arg(long, default_value_t = 4)]
    pub max_visible_tasks: usize,

    /// Allow the explorer to click the draft GO action and launch real tasks.
    #[arg(long)]
    pub allow_launches: bool,

    /// Stop immediately on the first recorded failure instead of collecting more.
    #[arg(long)]
    pub stop_on_failure: bool,

    /// Maximum number of recorded failures before the run aborts.
    #[arg(long, default_value_t = 5)]
    pub max_failures: usize,

    /// Sliding window of recent steps included in LLM policy prompts.
    #[arg(long, default_value_t = 8)]
    pub history_window: usize,

    /// Number of steps per episode before the explorer rotates to a different seeded focus area.
    #[arg(long, default_value_t = 16)]
    pub episode_length: usize,

    /// Output directory for manifests, action logs, prompts, and captures.
    #[arg(long, value_name = "DIR")]
    pub out_dir: Option<PathBuf>,

    /// Optional newline-delimited or JSON-array prompt corpus for draft replacement actions.
    #[arg(long, value_name = "PATH")]
    pub prompt_file: Option<PathBuf>,

    /// Command used by `--policy llm-command`; receives the policy prompt on stdin and must emit JSON with `action_id`.
    #[arg(long, value_name = "CMD")]
    pub llm_command: Option<String>,

    /// Working directory used for `--llm-command`.
    ///
    /// Defaults to an isolated temp directory so tools like `codex exec`
    /// don't snapshot the whole repository on every policy turn.
    #[arg(long, value_name = "DIR")]
    pub llm_command_cwd: Option<PathBuf>,

    /// OpenAI API key used by `--policy llm-openai`.
    #[arg(long, env = "OPENAI_API_KEY")]
    pub openai_api_key: Option<String>,

    /// OpenAI model used by `--policy llm-openai`.
    #[arg(long, default_value = "gpt-5.4-mini")]
    pub openai_model: String,

    /// OpenAI-compatible base URL used by `--policy llm-openai`.
    #[arg(long, default_value = "https://api.openai.com/v1")]
    pub openai_base_url: String,

    /// Timeout applied to each LLM policy query.
    #[arg(long, default_value_t = 120)]
    pub llm_timeout_secs: u64,

    /// Emit a machine-readable JSON summary.
    #[arg(long)]
    pub json: bool,
}

#[derive(Clone, Debug)]
struct ExplorePromptTemplate {
    id: String,
    text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize)]
struct ExploreStateSignature {
    focus_kind: String,
    focus_element: Option<String>,
    modal_kind: Option<String>,
    visible_task_count: usize,
    task_statuses: Vec<String>,
    selected_task_actions: Vec<String>,
    draft_filled: bool,
    arena_enabled: bool,
    arena_non_interactive: bool,
    sandbox_profile: Option<String>,
    working_copy_mode: Option<String>,
    fs_snapshots: Option<String>,
    provider_families: Vec<String>,
    status_class: Option<String>,
}

#[derive(Clone, Debug, serde::Serialize)]
struct ExploreCoverageStateStat {
    visits: usize,
    signature: ExploreStateSignature,
}

#[derive(Clone, Debug, serde::Serialize)]
struct ExploreCoverageSummary {
    distinct_states: usize,
    distinct_transitions: usize,
    most_visited_states: Vec<ExploreCoverageStateStat>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ExploreDecisionCacheKey {
    episode: ExploreEpisodeKind,
    state_signature: ExploreStateSignature,
    candidate_ids: Vec<String>,
}

#[derive(Clone, Debug)]
struct ExploreCachedDecision {
    action_id: String,
    reason: Option<String>,
    reuse_count: usize,
}

#[derive(Default)]
struct ExploreDecisionCache {
    entries: HashMap<ExploreDecisionCacheKey, ExploreCachedDecision>,
}

const EXPLORE_DECISION_CACHE_REUSE_LIMIT: usize = 2;

impl ExploreDecisionCache {
    fn insert(&mut self, key: ExploreDecisionCacheKey, action_id: String, reason: Option<String>) {
        self.entries.insert(
            key,
            ExploreCachedDecision {
                action_id,
                reason,
                reuse_count: 0,
            },
        );
    }

    fn take_reusable(
        &mut self,
        key: &ExploreDecisionCacheKey,
        actions: &[ExploreAction],
    ) -> Option<ExploreCachedDecision> {
        let action_id = self.entries.get(key)?.action_id.clone();
        if !actions.iter().any(|candidate| candidate.id() == action_id) {
            return None;
        }

        let entry = self.entries.get_mut(key)?;
        if entry.reuse_count >= EXPLORE_DECISION_CACHE_REUSE_LIMIT {
            return None;
        }

        entry.reuse_count += 1;
        Some(entry.clone())
    }

    fn remove(&mut self, key: &ExploreDecisionCacheKey) {
        self.entries.remove(key);
    }
}

#[derive(Default)]
struct ExploreLlmBackoffMap {
    blocked_keys: HashSet<ExploreDecisionCacheKey>,
}

impl ExploreLlmBackoffMap {
    fn is_blocked(&self, key: &ExploreDecisionCacheKey) -> bool {
        self.blocked_keys.contains(key)
    }

    fn block(&mut self, key: &ExploreDecisionCacheKey) {
        self.blocked_keys.insert(key.clone());
    }
}

#[derive(Default)]
struct ExploreCoverageMap {
    visit_counts: HashMap<ExploreStateSignature, usize>,
    action_counts: HashMap<(ExploreStateSignature, String), usize>,
    transitions: HashMap<(ExploreStateSignature, String, ExploreStateSignature), usize>,
}

impl ExploreCoverageMap {
    fn record_visit(&mut self, signature: &ExploreStateSignature) {
        *self.visit_counts.entry(signature.clone()).or_insert(0) += 1;
    }

    fn record_transition(
        &mut self,
        signature: &ExploreStateSignature,
        action_id: &str,
        after_signature: &ExploreStateSignature,
    ) {
        *self
            .action_counts
            .entry((signature.clone(), action_id.to_string()))
            .or_insert(0) += 1;
        *self
            .transitions
            .entry((
                signature.clone(),
                action_id.to_string(),
                after_signature.clone(),
            ))
            .or_insert(0) += 1;
    }

    fn visit_count(&self, signature: &ExploreStateSignature) -> usize {
        self.visit_counts.get(signature).copied().unwrap_or_default()
    }

    fn transition_count(&self, signature: &ExploreStateSignature, action_id: &str) -> usize {
        self.action_counts
            .get(&(signature.clone(), action_id.to_string()))
            .copied()
            .unwrap_or_default()
    }

    fn novelty_bonus(&self, signature: &ExploreStateSignature, action_id: &str) -> f64 {
        (1.0 / (1.0 + self.transition_count(signature, action_id) as f64)).max(0.1)
    }

    fn no_progress_count(&self, signature: &ExploreStateSignature, action_id: &str) -> usize {
        self.transitions
            .get(&(signature.clone(), action_id.to_string(), signature.clone()))
            .copied()
            .unwrap_or_default()
    }

    fn no_progress_penalty(&self, signature: &ExploreStateSignature, action_id: &str) -> f64 {
        (1.0 / (1.0 + self.no_progress_count(signature, action_id) as f64)).max(0.05)
    }

    fn summary(&self) -> ExploreCoverageSummary {
        let mut most_visited_states = self
            .visit_counts
            .iter()
            .map(|(signature, visits)| ExploreCoverageStateStat {
                visits: *visits,
                signature: signature.clone(),
            })
            .collect::<Vec<_>>();
        most_visited_states.sort_by(|left, right| {
            right
                .visits
                .cmp(&left.visits)
                .then_with(|| left.signature.focus_kind.cmp(&right.signature.focus_kind))
        });
        most_visited_states.truncate(5);

        ExploreCoverageSummary {
            distinct_states: self.visit_counts.len(),
            distinct_transitions: self.transitions.len(),
            most_visited_states,
        }
    }
}

#[derive(Clone, Debug, serde::Serialize)]
struct ExploreActionEvaluation {
    novelty_bonus: f64,
    no_progress_penalty: f64,
    episode_bonus: f64,
    effective_weight: f64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ExploreClickSelector {
    DraftAction {
        action: String,
    },
    TaskCard {
        task_id: String,
    },
    TaskAction {
        task_id: String,
        action: String,
    },
    ModalButton {
        modal_kind: String,
        action: String,
    },
    ModalField {
        modal_kind: String,
        field_slug: String,
        occurrence: usize,
    },
    ModalEntry {
        modal_kind: Option<String>,
        entry_kind: String,
        text: String,
        occurrence: usize,
    },
    StableTarget {
        target_id: String,
    },
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ExploreAction {
    ClickTarget {
        id: String,
        label: String,
        weight: u32,
        selector: ExploreClickSelector,
    },
    DashboardKeys {
        id: String,
        label: String,
        weight: u32,
        keys: Vec<String>,
    },
    ActiveKeys {
        id: String,
        label: String,
        weight: u32,
        keys: Vec<String>,
    },
    ReplaceDraftText {
        id: String,
        label: String,
        weight: u32,
        text: String,
    },
    DashboardLiteral {
        id: String,
        label: String,
        weight: u32,
        text: String,
    },
}

impl ExploreClickSelector {
    fn policy_hint(&self) -> String {
        match self {
            ExploreClickSelector::DraftAction { action } => format!("draft:{action}"),
            ExploreClickSelector::TaskCard { task_id } => {
                format!("task-card:{}", &task_id[..task_id.len().min(8)])
            }
            ExploreClickSelector::TaskAction { task_id, action } => {
                format!("task:{}/{}", &task_id[..task_id.len().min(8)], action)
            }
            ExploreClickSelector::ModalButton { modal_kind, action } => {
                format!("modal:{modal_kind}/button:{action}")
            }
            ExploreClickSelector::ModalField {
                modal_kind,
                field_slug,
                occurrence,
            } => format!("modal:{modal_kind}/field:{field_slug}#{occurrence}"),
            ExploreClickSelector::ModalEntry {
                modal_kind,
                entry_kind,
                text,
                occurrence,
            } => format!(
                "modal:{}/{}:{}#{}",
                modal_kind.as_deref().unwrap_or("unknown"),
                entry_kind,
                truncate_for_policy(text, 48),
                occurrence
            ),
            ExploreClickSelector::StableTarget { target_id } => {
                format!("stable:{}", truncate_for_policy(target_id, 48))
            }
        }
    }
}

impl ExploreAction {
    fn id(&self) -> &str {
        match self {
            ExploreAction::ClickTarget { id, .. }
            | ExploreAction::DashboardKeys { id, .. }
            | ExploreAction::ActiveKeys { id, .. }
            | ExploreAction::ReplaceDraftText { id, .. }
            | ExploreAction::DashboardLiteral { id, .. } => id,
        }
    }

    fn label(&self) -> &str {
        match self {
            ExploreAction::ClickTarget { label, .. }
            | ExploreAction::DashboardKeys { label, .. }
            | ExploreAction::ActiveKeys { label, .. }
            | ExploreAction::ReplaceDraftText { label, .. }
            | ExploreAction::DashboardLiteral { label, .. } => label,
        }
    }

    fn weight(&self) -> u32 {
        match self {
            ExploreAction::ClickTarget { weight, .. }
            | ExploreAction::DashboardKeys { weight, .. }
            | ExploreAction::ActiveKeys { weight, .. }
            | ExploreAction::ReplaceDraftText { weight, .. }
            | ExploreAction::DashboardLiteral { weight, .. } => *weight,
        }
    }

    fn summary_value(&self, evaluation: Option<&ExploreActionEvaluation>) -> serde_json::Value {
        serde_json::json!({
            "id": self.id(),
            "label": self.label(),
            "weight": self.weight(),
            "evaluation": evaluation,
            "hint": self.policy_hint(),
        })
    }

    fn policy_hint(&self) -> String {
        match self {
            ExploreAction::ClickTarget { selector, .. } => selector.policy_hint(),
            ExploreAction::DashboardKeys { keys, .. } => {
                format!("dashboard_keys:{}", keys.join("+"))
            }
            ExploreAction::ActiveKeys { keys, .. } => format!("active_keys:{}", keys.join("+")),
            ExploreAction::ReplaceDraftText { text, .. } => {
                format!("replace_draft:{}", truncate_for_policy(text, 64))
            }
            ExploreAction::DashboardLiteral { text, .. } => {
                format!("dashboard_literal:{}", truncate_for_policy(text, 64))
            }
        }
    }
}

#[derive(Clone, Debug, serde::Serialize)]
struct ExploreRecentStep {
    step: usize,
    episode: String,
    action_id: String,
    label: String,
    before_fingerprint: String,
    after_fingerprint: String,
    notes: Vec<String>,
}

#[derive(Clone, Debug, serde::Serialize)]
struct ExplorePolicyRequest {
    run_id: String,
    step: usize,
    seed: u64,
    policy: String,
    episode: String,
    state: serde_json::Value,
    state_signature: ExploreStateSignature,
    coverage: ExploreCoverageSummary,
    recent_steps: Vec<ExploreRecentStep>,
    candidate_actions: Vec<serde_json::Value>,
}

#[derive(Clone, Debug)]
struct ExploreDecision {
    action_id: String,
    source: String,
    reason: Option<String>,
    prompt_text: Option<String>,
    raw_output: Option<String>,
    llm_timeout_fallback: bool,
}

#[derive(Clone, Debug, serde::Serialize)]
struct ExploreFailure {
    code: String,
    message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    scenarios: Vec<ExploreScenarioReference>,
}

impl ExploreFailure {
    fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            scenarios: Vec::new(),
        }
    }

    fn from_scenarios(
        code: impl Into<String>,
        message: impl Into<String>,
        scenarios: Vec<ExploreScenarioReference>,
    ) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            scenarios,
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, PartialEq, Eq)]
struct ExploreScenarioReference {
    id: String,
    description: String,
}

#[derive(Clone, Debug, serde::Serialize)]
struct ExploreOracleManifest {
    status_file: String,
    master_scenarios_file: String,
    active_scenarios: Vec<ExploreScenarioReference>,
    intentionally_skipped_ids: Vec<String>,
}

#[derive(Clone, Debug)]
struct ExploreOracleCatalog {
    status_file: PathBuf,
    master_scenarios_file: PathBuf,
    active_scenarios: Vec<ExploreScenarioReference>,
    active_descriptions: BTreeMap<String, String>,
    intentionally_skipped_ids: Vec<String>,
}

impl ExploreOracleCatalog {
    fn manifest(&self) -> ExploreOracleManifest {
        ExploreOracleManifest {
            status_file: self.status_file.display().to_string(),
            master_scenarios_file: self.master_scenarios_file.display().to_string(),
            active_scenarios: self.active_scenarios.clone(),
            intentionally_skipped_ids: self.intentionally_skipped_ids.clone(),
        }
    }

    fn has_scenario(&self, scenario_id: &str) -> bool {
        self.active_descriptions.contains_key(scenario_id)
    }

    fn scenario_refs(&self, scenario_ids: &[&str]) -> Vec<ExploreScenarioReference> {
        scenario_ids
            .iter()
            .filter_map(|scenario_id| {
                self.active_descriptions.get(*scenario_id).map(|description| {
                    ExploreScenarioReference {
                        id: (*scenario_id).to_string(),
                        description: description.clone(),
                    }
                })
            })
            .collect()
    }
}

#[derive(Clone, Debug, serde::Serialize)]
struct ExploreStepRecord {
    step: usize,
    policy: String,
    episode: String,
    decision_source: Option<String>,
    chosen_action_id: Option<String>,
    chosen_action_label: Option<String>,
    decision_reason: Option<String>,
    before_state_signature: ExploreStateSignature,
    after_state_signature: Option<ExploreStateSignature>,
    before_fingerprint: String,
    after_fingerprint: Option<String>,
    before_snapshot_path: String,
    after_snapshot_path: Option<String>,
    policy_request_path: Option<String>,
    policy_response_path: Option<String>,
    notes: Vec<String>,
    failures: Vec<ExploreFailure>,
}

#[derive(Clone, Debug, serde::Serialize)]
struct ExploreManifest {
    run_id: String,
    started_at_utc: String,
    policy: String,
    seed: u64,
    steps_requested: usize,
    settle_ms: u64,
    allow_launches: bool,
    max_visible_tasks: usize,
    history_window: usize,
    episode_length: usize,
    stop_on_failure: bool,
    max_failures: usize,
    instance_name: Option<String>,
    dashboard_socket: Option<String>,
    llm_command_cwd: Option<String>,
    out_dir: String,
    prompt_file: Option<String>,
    oracle: ExploreOracleManifest,
}

#[derive(Clone, Debug, serde::Serialize)]
struct ExploreSummary {
    run_id: String,
    policy: String,
    seed: u64,
    steps_requested: usize,
    steps_completed: usize,
    failure_count: usize,
    stopped_early: bool,
    oracle_active_scenario_count: usize,
    coverage: ExploreCoverageSummary,
    episodes_visited: Vec<String>,
    out_dir: String,
    action_log_path: String,
    summary_path: String,
}

struct ExploreDecisionInputs<'a> {
    run_id: &'a str,
    step: usize,
    seed: u64,
    snapshot: &'a serde_json::Value,
    recent_steps: &'a VecDeque<ExploreRecentStep>,
    actions: &'a [ExploreAction],
    state_signature: &'a ExploreStateSignature,
    coverage: &'a ExploreCoverageMap,
    episode: ExploreEpisodeKind,
    decision_cache_key: &'a ExploreDecisionCacheKey,
    decision_cache: &'a mut ExploreDecisionCache,
    llm_backoff: &'a ExploreLlmBackoffMap,
}

// The explorer loads its active oracle surface from the same spec documents that
// define the frozen live pack and the canonical scenario catalog. That keeps
// the random walker aligned with the current live QA contract instead of
// inventing generic invariants that the product never promised.
fn load_explore_oracle_catalog() -> anyhow::Result<ExploreOracleCatalog> {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .context("Failed to resolve the repository root for explorer specs")?;
    let status_file = repo_root.join("specs/Public/TUI-Live-QA-Automation.status.md");
    let master_scenarios_file = repo_root.join("specs/Public/TUI-Dashboard-Test-Scenarios.md");

    let status_body = std::fs::read_to_string(&status_file)
        .with_context(|| format!("Failed to read {}", status_file.display()))?;
    let master_body = std::fs::read_to_string(&master_scenarios_file)
        .with_context(|| format!("Failed to read {}", master_scenarios_file.display()))?;

    let frozen_live_pack_ids = parse_frozen_live_pack_ids(&status_body)?;
    let intentionally_skipped_ids = parse_intentionally_skipped_scenario_ids(&status_body)?;
    let master_descriptions = parse_master_scenario_descriptions(&master_body);

    let active_scenarios = frozen_live_pack_ids
        .into_iter()
        .filter(|scenario_id| !intentionally_skipped_ids.contains(scenario_id))
        .filter_map(|scenario_id| {
            master_descriptions
                .get(&scenario_id)
                .map(|description| ExploreScenarioReference {
                    id: scenario_id.clone(),
                    description: description.clone(),
                })
        })
        .collect::<Vec<_>>();

    if active_scenarios.is_empty() {
        anyhow::bail!(
            "The explorer oracle resolved zero active scenarios from {} and {}",
            status_file.display(),
            master_scenarios_file.display()
        );
    }

    let active_descriptions = active_scenarios
        .iter()
        .map(|scenario| (scenario.id.clone(), scenario.description.clone()))
        .collect::<BTreeMap<_, _>>();

    Ok(ExploreOracleCatalog {
        status_file,
        master_scenarios_file,
        active_scenarios,
        active_descriptions,
        intentionally_skipped_ids,
    })
}

fn parse_frozen_live_pack_ids(status_body: &str) -> anyhow::Result<Vec<String>> {
    let frozen_section = status_body
        .split("## Frozen Live Pack Inventory")
        .nth(1)
        .ok_or_else(|| anyhow::anyhow!("Frozen live pack section not found in status file"))?;
    let kept_families = frozen_section
        .split("- Default-kept live families:")
        .nth(1)
        .ok_or_else(|| anyhow::anyhow!("Default-kept live families block not found"))?;
    let kept_only = kept_families
        .split("- Demoted from default live execution:")
        .next()
        .unwrap_or(kept_families);
    Ok(extract_scenario_ids(kept_only))
}

fn parse_intentionally_skipped_scenario_ids(status_body: &str) -> anyhow::Result<Vec<String>> {
    let skipped_section = status_body
        .split("### Wired But Intentionally Skipped Or Deferred In The Current Linux Flow")
        .nth(1)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Intentionally skipped/deferred section not found in live QA status file"
            )
        })?;
    let skipped_only = skipped_section.split("\n### ").next().unwrap_or(skipped_section);
    Ok(extract_scenario_ids(skipped_only))
}

fn parse_master_scenario_descriptions(master_body: &str) -> BTreeMap<String, String> {
    let mut descriptions = BTreeMap::new();

    for line in master_body.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("- `DS-") else {
            continue;
        };
        let Some(id_end) = rest.find('`') else {
            continue;
        };

        let scenario_id = format!("DS-{}", &rest[..id_end]);
        let mut description = rest[id_end + 1..].trim().to_string();
        for marker in [" `AUTO-PASS`", " `MANUAL-PENDING`", " `GAP`"] {
            if let Some((prefix, _)) = description.split_once(marker) {
                description = prefix.trim().to_string();
                break;
            }
        }

        if !description.is_empty() {
            descriptions.entry(scenario_id).or_insert(description);
        }
    }

    descriptions
}

fn extract_scenario_ids(body: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut seen = HashSet::new();

    for token in body.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-') {
        if token.len() == 6
            && token.starts_with("DS-")
            && token[3..].chars().all(|ch| ch.is_ascii_digit())
            && seen.insert(token.to_string())
        {
            ids.push(token.to_string());
        }
    }

    ids
}

impl ExploreArgs {
    fn resolved_llm_command_cwd(&self) -> anyhow::Result<PathBuf> {
        let cwd = self
            .llm_command_cwd
            .clone()
            .unwrap_or_else(|| std::env::temp_dir().join("ah-tui-explore-llm"));
        std::fs::create_dir_all(&cwd)
            .with_context(|| format!("Failed to create llm command cwd {}", cwd.display()))?;
        Ok(cwd)
    }

    #[allow(clippy::disallowed_methods)]
    async fn run(self, name: Option<&str>, dashboard_socket: Option<&Path>) -> anyhow::Result<()> {
        self.validate()?;
        let oracle = load_explore_oracle_catalog()?;
        let llm_command_cwd = if matches!(
            self.policy,
            ExplorePolicyKind::Mixed | ExplorePolicyKind::LlmCommand
        ) && self.llm_command.is_some()
        {
            Some(self.resolved_llm_command_cwd()?)
        } else {
            None
        };

        let seed = self.seed.unwrap_or_else(|| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            now.as_secs() ^ u64::from(now.subsec_nanos())
        });
        let run_id = Uuid::new_v4().to_string();
        let out_dir = self.out_dir.clone().unwrap_or_else(|| {
            std::env::temp_dir().join(format!(
                "ah-tui-explore-{}-{}",
                chrono::Utc::now().format("%Y%m%d-%H%M%S"),
                &run_id[..8]
            ))
        });
        let snapshots_dir = out_dir.join("snapshots");
        let policy_dir = out_dir.join("policy");
        let captures_dir = out_dir.join("captures");
        std::fs::create_dir_all(&snapshots_dir)
            .with_context(|| format!("Failed to create {}", snapshots_dir.display()))?;
        std::fs::create_dir_all(&policy_dir)
            .with_context(|| format!("Failed to create {}", policy_dir.display()))?;
        std::fs::create_dir_all(&captures_dir)
            .with_context(|| format!("Failed to create {}", captures_dir.display()))?;

        let manifest = ExploreManifest {
            run_id: run_id.clone(),
            started_at_utc: chrono::Utc::now().to_rfc3339(),
            policy: self.policy.as_str().to_string(),
            seed,
            steps_requested: self.steps,
            settle_ms: self.settle_ms,
            allow_launches: self.allow_launches,
            max_visible_tasks: self.max_visible_tasks,
            history_window: self.history_window,
            episode_length: self.episode_length.max(1),
            stop_on_failure: self.stop_on_failure,
            max_failures: self.max_failures,
            instance_name: name.map(str::to_string),
            dashboard_socket: dashboard_socket.map(|path| path.display().to_string()),
            llm_command_cwd: llm_command_cwd.as_ref().map(|path| path.display().to_string()),
            out_dir: out_dir.display().to_string(),
            prompt_file: self.prompt_file.as_ref().map(|path| path.display().to_string()),
            oracle: oracle.manifest(),
        };
        write_json_file(&out_dir.join("manifest.json"), &manifest)?;

        let prompts = load_explore_prompt_templates(self.prompt_file.as_deref())?;
        let mut rng = StdRng::seed_from_u64(seed);
        let mut recent_steps: VecDeque<ExploreRecentStep> = VecDeque::new();
        let action_log_path = out_dir.join("actions.jsonl");
        let mut action_log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&action_log_path)
            .with_context(|| format!("Failed to create {}", action_log_path.display()))?;
        let mut completed_steps = 0usize;
        let mut failure_count = 0usize;
        let mut stopped_early = false;
        let mut coverage = ExploreCoverageMap::default();
        let mut decision_cache = ExploreDecisionCache::default();
        let mut llm_backoff = ExploreLlmBackoffMap::default();
        let mut episodes_visited = HashSet::new();

        for step in 0..self.steps {
            let before_snapshot = load_dashboard_snapshot(name, dashboard_socket).await?;
            let before_fingerprint = snapshot_fingerprint(&before_snapshot);
            let before_state_signature = compute_state_signature(&before_snapshot);
            coverage.record_visit(&before_state_signature);
            let episode = current_episode_kind(seed, step, self.episode_length);
            episodes_visited.insert(episode.as_str().to_string());
            let active_client_available =
                active_client_available_for_snapshot(&before_snapshot, name);
            let before_snapshot_path =
                snapshots_dir.join(format!("step-{step:04}-before.inspect.json"));
            write_json_file(&before_snapshot_path, &before_snapshot)?;

            let mut failures = evaluate_snapshot_oracle(&before_snapshot, &oracle);
            let actions = enumerate_explore_actions(
                &before_snapshot,
                &prompts,
                self.allow_launches,
                self.max_visible_tasks,
                active_client_available,
            );
            let decision_cache_key =
                build_explore_decision_cache_key(&before_state_signature, episode, &actions);
            if actions.is_empty() {
                failures.push(ExploreFailure::new(
                    "no_actions",
                    "No safe exploration actions were available from the current snapshot",
                ));
            }

            let mut policy_request_path = None;
            let mut policy_response_path = None;
            let mut chosen_action: Option<ExploreAction> = None;
            let mut decision_reason = None;
            let mut decision_source = None;
            let mut notes = extract_interesting_signals(&before_snapshot, None, None);
            let mut after_snapshot_path = None;
            let mut after_fingerprint = None;
            let mut after_state_signature = None;

            if failures.is_empty() {
                match self
                    .choose_action(
                        ExploreDecisionInputs {
                            run_id: &run_id,
                            step,
                            seed,
                            snapshot: &before_snapshot,
                            recent_steps: &recent_steps,
                            actions: &actions,
                            state_signature: &before_state_signature,
                            coverage: &coverage,
                            episode,
                            decision_cache_key: &decision_cache_key,
                            decision_cache: &mut decision_cache,
                            llm_backoff: &llm_backoff,
                        },
                        &mut rng,
                        llm_command_cwd.as_deref(),
                    )
                    .await
                {
                    Ok(decision) => {
                        if let Some(prompt_text) = decision.prompt_text.as_ref() {
                            let path = policy_dir.join(format!("step-{step:04}.request.txt"));
                            std::fs::write(&path, prompt_text)
                                .with_context(|| format!("Failed to write {}", path.display()))?;
                            policy_request_path = Some(path);
                        }
                        if let Some(raw_output) = decision.raw_output.as_ref() {
                            let path = policy_dir.join(format!("step-{step:04}.response.txt"));
                            std::fs::write(&path, raw_output)
                                .with_context(|| format!("Failed to write {}", path.display()))?;
                            policy_response_path = Some(path);
                        }
                        decision_reason = decision.reason.clone();
                        decision_source = Some(decision.source.clone());
                        if decision.llm_timeout_fallback {
                            notes.push("llm_timeout_fallback".to_string());
                            llm_backoff.block(&decision_cache_key);
                        }

                        if let Some(action) = actions
                            .iter()
                            .find(|candidate| candidate.id() == decision.action_id.as_str())
                        {
                            chosen_action = Some(action.clone());
                            if let Err(err) = execute_explore_action(
                                action,
                                name,
                                dashboard_socket,
                                &before_snapshot,
                            )
                            .await
                            {
                                failures.push(ExploreFailure::new(
                                    "action_dispatch",
                                    format!("Failed to execute action '{}': {err:#}", action.id()),
                                ));
                            }
                        } else {
                            failures.push(ExploreFailure::new(
                                "policy_invalid_action",
                                format!(
                                    "Policy selected '{}' which was not in the candidate set",
                                    decision.action_id
                                ),
                            ));
                        }
                    }
                    Err(err) => failures.push(ExploreFailure::new(
                        "policy_error",
                        format!("Failed to choose the next action: {err:#}"),
                    )),
                }
            }

            if chosen_action.is_some() {
                sleep(Duration::from_millis(self.settle_ms)).await;
            }

            match load_dashboard_snapshot(name, dashboard_socket).await {
                Ok(after_snapshot) => {
                    let after_path =
                        snapshots_dir.join(format!("step-{step:04}-after.inspect.json"));
                    write_json_file(&after_path, &after_snapshot)?;
                    after_fingerprint = Some(snapshot_fingerprint(&after_snapshot));
                    let after_signature = compute_state_signature(&after_snapshot);
                    if after_signature == before_state_signature {
                        notes.push("semantic_state_unchanged".to_string());
                    }
                    after_state_signature = Some(after_signature.clone());
                    after_snapshot_path = Some(after_path.display().to_string());
                    notes.extend(extract_interesting_signals(
                        &after_snapshot,
                        Some(&before_fingerprint),
                        after_fingerprint.as_deref(),
                    ));
                    failures.extend(evaluate_snapshot_oracle(&after_snapshot, &oracle));
                    if let Some(action) = chosen_action.as_ref() {
                        coverage.record_transition(
                            &before_state_signature,
                            action.id(),
                            &after_signature,
                        );
                        failures.extend(evaluate_transition_invariants(
                            action,
                            &before_state_signature,
                            &after_signature,
                            &before_snapshot,
                            &after_snapshot,
                            &oracle,
                        ));
                    }
                }
                Err(err) => failures.push(ExploreFailure::new(
                    "inspect_after_action",
                    format!("Failed to reload the dashboard snapshot: {err:#}"),
                )),
            }

            if !failures.is_empty() {
                failure_count += failures.len();
                notes.extend(
                    capture_explore_failure_state(&captures_dir, step, name, dashboard_socket)
                        .await,
                );
            }

            let step_record = ExploreStepRecord {
                step,
                policy: self.policy.as_str().to_string(),
                episode: episode.as_str().to_string(),
                decision_source: decision_source.clone(),
                chosen_action_id: chosen_action.as_ref().map(|action| action.id().to_string()),
                chosen_action_label: chosen_action
                    .as_ref()
                    .map(|action| action.label().to_string()),
                decision_reason: decision_reason.clone(),
                before_state_signature: before_state_signature.clone(),
                after_state_signature: after_state_signature.clone(),
                before_fingerprint: before_fingerprint.clone(),
                after_fingerprint: after_fingerprint.clone(),
                before_snapshot_path: before_snapshot_path.display().to_string(),
                after_snapshot_path,
                policy_request_path: policy_request_path.map(|path| path.display().to_string()),
                policy_response_path: policy_response_path.map(|path| path.display().to_string()),
                notes: notes.clone(),
                failures: failures.clone(),
            };
            append_jsonl_record(&mut action_log, &step_record)?;

            if let Some(action) = chosen_action.as_ref() {
                let timed_out_llm = failures.iter().any(|failure| {
                    failure.code == "policy_error"
                        && failure.message.contains("Timed out while waiting for the llm command")
                });
                let semantic_progress = failures.is_empty()
                    && after_state_signature
                        .as_ref()
                        .is_some_and(|after| after != &before_state_signature);
                if timed_out_llm {
                    llm_backoff.block(&decision_cache_key);
                }

                if decision_source.as_deref() == Some("decision-cache") && !semantic_progress {
                    decision_cache.remove(&decision_cache_key);
                } else if semantic_progress && decision_source.as_deref() != Some("decision-cache")
                {
                    decision_cache.insert(
                        decision_cache_key.clone(),
                        action.id().to_string(),
                        decision_reason.clone(),
                    );
                }
            }

            if let (Some(action), Some(after)) =
                (chosen_action.as_ref(), after_fingerprint.as_ref())
            {
                recent_steps.push_back(ExploreRecentStep {
                    step,
                    episode: episode.as_str().to_string(),
                    action_id: action.id().to_string(),
                    label: action.label().to_string(),
                    before_fingerprint,
                    after_fingerprint: after.clone(),
                    notes,
                });
                while recent_steps.len() > self.history_window.max(1) {
                    recent_steps.pop_front();
                }
            }

            completed_steps = step + 1;
            if failure_count >= self.max_failures || (self.stop_on_failure && !failures.is_empty())
            {
                stopped_early = true;
                break;
            }
        }

        let summary = ExploreSummary {
            run_id,
            policy: self.policy.as_str().to_string(),
            seed,
            steps_requested: self.steps,
            steps_completed: completed_steps,
            failure_count,
            stopped_early,
            oracle_active_scenario_count: oracle.active_scenarios.len(),
            coverage: coverage.summary(),
            episodes_visited: {
                let mut values = episodes_visited.into_iter().collect::<Vec<_>>();
                values.sort();
                values
            },
            out_dir: out_dir.display().to_string(),
            action_log_path: action_log_path.display().to_string(),
            summary_path: out_dir.join("summary.json").display().to_string(),
        };
        write_json_file(&out_dir.join("summary.json"), &summary)?;

        if self.json {
            println!("{}", serde_json::to_string_pretty(&summary)?);
        } else {
            println!(
                "Explorer run {} completed: {} steps, {} recorded failures. Artifacts: {}",
                summary.run_id, summary.steps_completed, summary.failure_count, summary.out_dir
            );
        }

        Ok(())
    }

    fn validate(&self) -> anyhow::Result<()> {
        if self.steps == 0 {
            anyhow::bail!("--steps must be greater than 0");
        }
        if self.episode_length == 0 {
            anyhow::bail!("--episode-length must be greater than 0");
        }
        if self.max_failures == 0 {
            anyhow::bail!("--max-failures must be greater than 0");
        }
        match self.policy {
            ExplorePolicyKind::Random => {}
            ExplorePolicyKind::Mixed => {
                if self
                    .llm_command
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .is_none()
                    && self
                        .openai_api_key
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .is_none()
                {
                    anyhow::bail!(
                        "--policy mixed requires either --llm-command or --openai-api-key / OPENAI_API_KEY"
                    );
                }
            }
            ExplorePolicyKind::LlmCommand => {
                if self
                    .llm_command
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .is_none()
                {
                    anyhow::bail!("--policy llm-command requires --llm-command");
                }
            }
            ExplorePolicyKind::LlmOpenai => {
                if self
                    .openai_api_key
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .is_none()
                {
                    anyhow::bail!(
                        "--policy llm-openai requires --openai-api-key or OPENAI_API_KEY"
                    );
                }
            }
        }
        Ok(())
    }

    fn mixed_llm_backend(&self) -> anyhow::Result<ExplorePolicyKind> {
        if self
            .llm_command
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .is_some()
        {
            return Ok(ExplorePolicyKind::LlmCommand);
        }
        if self
            .openai_api_key
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .is_some()
        {
            return Ok(ExplorePolicyKind::LlmOpenai);
        }
        anyhow::bail!(
            "--policy mixed requires either --llm-command or --openai-api-key / OPENAI_API_KEY"
        )
    }

    async fn choose_action(
        &self,
        inputs: ExploreDecisionInputs<'_>,
        rng: &mut StdRng,
        llm_command_cwd: Option<&Path>,
    ) -> anyhow::Result<ExploreDecision> {
        if inputs.step.is_multiple_of(self.episode_length.max(1)) {
            if let Some(action) = maybe_choose_episode_setup_action(
                inputs.actions,
                inputs.snapshot,
                inputs.episode,
                self.allow_launches,
            ) {
                return Ok(ExploreDecision {
                    action_id: action.id().to_string(),
                    source: "episode-setup".to_string(),
                    reason: Some(format!(
                        "seeded episode preamble for {}",
                        inputs.episode.as_str()
                    )),
                    prompt_text: None,
                    raw_output: None,
                    llm_timeout_fallback: false,
                });
            }
        }

        if inputs.llm_backoff.is_blocked(inputs.decision_cache_key)
            || inputs.coverage.visit_count(inputs.state_signature) >= 3
        {
            if let Some(cached) =
                inputs.decision_cache.take_reusable(inputs.decision_cache_key, inputs.actions)
            {
                return Ok(ExploreDecision {
                    action_id: cached.action_id,
                    source: "decision-cache".to_string(),
                    reason: cached.reason.or_else(|| {
                        Some("reused cached decision for a repeated dashboard state".to_string())
                    }),
                    prompt_text: None,
                    raw_output: None,
                    llm_timeout_fallback: false,
                });
            }
        }

        let coverage_summary = inputs.coverage.summary();
        let request = ExplorePolicyRequest {
            run_id: inputs.run_id.to_string(),
            step: inputs.step,
            seed: inputs.seed,
            policy: self.policy.as_str().to_string(),
            episode: inputs.episode.as_str().to_string(),
            state: summarize_snapshot_for_policy(inputs.snapshot),
            state_signature: inputs.state_signature.clone(),
            coverage: coverage_summary,
            recent_steps: inputs.recent_steps.iter().cloned().collect(),
            candidate_actions: summarize_candidate_actions_for_policy(
                inputs.actions,
                inputs.coverage,
                inputs.state_signature,
                inputs.episode,
                inputs.snapshot,
            ),
        };

        match self.policy {
            ExplorePolicyKind::Random => {
                let action = choose_weighted_random_action(
                    inputs.actions,
                    rng,
                    inputs.coverage,
                    inputs.state_signature,
                    inputs.episode,
                    inputs.snapshot,
                )?;
                Ok(ExploreDecision {
                    action_id: action.id().to_string(),
                    source: "random".to_string(),
                    reason: Some(format!(
                        "selected by seeded weighted random policy (weight={})",
                        action.weight()
                    )),
                    prompt_text: None,
                    raw_output: None,
                    llm_timeout_fallback: false,
                })
            }
            ExplorePolicyKind::Mixed => {
                if should_use_llm_for_step(
                    inputs.snapshot,
                    inputs.state_signature,
                    inputs.coverage,
                    inputs.episode,
                    inputs.actions,
                    inputs.decision_cache_key,
                    inputs.llm_backoff,
                ) {
                    let prompt_text = build_llm_policy_prompt(&request)?;
                    let decision = match self.mixed_llm_backend()? {
                        ExplorePolicyKind::LlmCommand => {
                            query_llm_command_policy(
                                self.llm_command.as_deref().expect("validated llm command"),
                                llm_command_cwd,
                                &prompt_text,
                                inputs.actions,
                                self.llm_timeout_secs,
                            )
                            .await
                        }
                        ExplorePolicyKind::LlmOpenai => {
                            query_openai_policy(
                                self.openai_api_key.as_deref().expect("validated api key"),
                                &self.openai_base_url,
                                &self.openai_model,
                                &prompt_text,
                                inputs.actions,
                                self.llm_timeout_secs,
                            )
                            .await
                        }
                        ExplorePolicyKind::Random | ExplorePolicyKind::Mixed => {
                            unreachable!("mixed_llm_backend only returns llm policies")
                        }
                    };
                    match decision {
                        Ok(mut decision) => {
                            decision.source = "mixed-llm".to_string();
                            Ok(decision)
                        }
                        Err(err) if is_llm_timeout_error(&err) => {
                            let action = choose_weighted_random_action(
                                inputs.actions,
                                rng,
                                inputs.coverage,
                                inputs.state_signature,
                                inputs.episode,
                                inputs.snapshot,
                            )?;
                            Ok(ExploreDecision {
                                action_id: action.id().to_string(),
                                source: "mixed-local-timeout-fallback".to_string(),
                                reason: Some(
                                    "llm policy timed out; fell back to local weighted choice"
                                        .to_string(),
                                ),
                                prompt_text: Some(prompt_text),
                                raw_output: None,
                                llm_timeout_fallback: true,
                            })
                        }
                        Err(err) => Err(err),
                    }
                } else {
                    let action = choose_weighted_random_action(
                        inputs.actions,
                        rng,
                        inputs.coverage,
                        inputs.state_signature,
                        inputs.episode,
                        inputs.snapshot,
                    )?;
                    Ok(ExploreDecision {
                        action_id: action.id().to_string(),
                        source: "mixed-local".to_string(),
                        reason: Some(format!(
                            "mixed policy kept routine navigation local during {}",
                            inputs.episode.as_str()
                        )),
                        prompt_text: None,
                        raw_output: None,
                        llm_timeout_fallback: false,
                    })
                }
            }
            ExplorePolicyKind::LlmCommand => {
                let prompt_text = build_llm_policy_prompt(&request)?;
                query_llm_command_policy(
                    self.llm_command.as_deref().expect("validated llm command"),
                    llm_command_cwd,
                    &prompt_text,
                    inputs.actions,
                    self.llm_timeout_secs,
                )
                .await
            }
            ExplorePolicyKind::LlmOpenai => {
                let prompt_text = build_llm_policy_prompt(&request)?;
                query_openai_policy(
                    self.openai_api_key.as_deref().expect("validated api key"),
                    &self.openai_base_url,
                    &self.openai_model,
                    &prompt_text,
                    inputs.actions,
                    self.llm_timeout_secs,
                )
                .await
            }
        }
    }
}

fn append_jsonl_record(file: &mut File, value: &impl serde::Serialize) -> anyhow::Result<()> {
    use std::io::Write;

    serde_json::to_writer(&mut *file, value)?;
    writeln!(file)?;
    file.flush()?;
    Ok(())
}

fn write_json_file(path: &Path, value: &impl serde::Serialize) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    let body = serde_json::to_string_pretty(value)?;
    std::fs::write(path, body).with_context(|| format!("Failed to write {}", path.display()))
}

fn snapshot_fingerprint(snapshot: &serde_json::Value) -> String {
    let bytes = serde_json::to_vec(snapshot).unwrap_or_default();
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

fn truncate_for_policy(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let truncated = chars.by_ref().take(max_chars).collect::<String>();
    if chars.next().is_some() {
        format!("{truncated}...")
    } else {
        truncated
    }
}

fn build_explore_decision_cache_key(
    state_signature: &ExploreStateSignature,
    episode: ExploreEpisodeKind,
    actions: &[ExploreAction],
) -> ExploreDecisionCacheKey {
    let mut candidate_ids =
        actions.iter().map(|action| action.id().to_string()).collect::<Vec<_>>();
    candidate_ids.sort();
    ExploreDecisionCacheKey {
        episode,
        state_signature: state_signature.clone(),
        candidate_ids,
    }
}

fn load_explore_prompt_templates(
    path: Option<&Path>,
) -> anyhow::Result<Vec<ExplorePromptTemplate>> {
    if let Some(path) = path {
        let body = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read prompt corpus {}", path.display()))?;
        if path.extension().and_then(|ext| ext.to_str()) == Some("json") {
            let prompts = serde_json::from_str::<Vec<String>>(&body).with_context(|| {
                format!("Failed to parse JSON prompt corpus {}", path.display())
            })?;
            return Ok(prompts
                .into_iter()
                .enumerate()
                .map(|(index, text)| ExplorePromptTemplate {
                    id: format!("file-{}", index + 1),
                    text,
                })
                .collect());
        }

        let prompts = body
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .enumerate()
            .map(|(index, line)| ExplorePromptTemplate {
                id: format!("file-{}", index + 1),
                text: line.to_string(),
            })
            .collect::<Vec<_>>();
        if prompts.is_empty() {
            anyhow::bail!(
                "Prompt corpus {} did not contain any usable prompts",
                path.display()
            );
        }
        return Ok(prompts);
    }

    Ok(vec![
        ExplorePromptTemplate {
            id: "reply-ready".to_string(),
            text: "Reply ONLY READY.".to_string(),
        },
        ExplorePromptTemplate {
            id: "reply-ok".to_string(),
            text: "Reply ONLY OK.".to_string(),
        },
        ExplorePromptTemplate {
            id: "repo-risk".to_string(),
            text: "Name one live dashboard flake risk in one sentence.".to_string(),
        },
        ExplorePromptTemplate {
            id: "workspace-contract".to_string(),
            text: "Reply with the current working copy mode and snapshot provider in one sentence."
                .to_string(),
        },
        ExplorePromptTemplate {
            id: "qa-ideas".to_string(),
            text: "List two short QA ideas for the current repo and stop.".to_string(),
        },
    ])
}

fn selected_draft_snapshot(snapshot: &serde_json::Value) -> Option<&serde_json::Value> {
    snapshot
        .pointer("/dashboard/drafts/0")
        .or_else(|| snapshot.pointer("/dashboard/selected_draft_task"))
}

fn dashboard_status_text(snapshot: &serde_json::Value) -> Option<String> {
    if let Some(text) = snapshot
        .pointer("/dashboard/status_bar_text")
        .and_then(|value| value.as_str())
        .filter(|text| !text.trim().is_empty())
    {
        return Some(text.trim().to_string());
    }

    snapshot
        .pointer("/dashboard/status_bar")
        .and_then(|value| value.as_object())
        .and_then(|status| {
            status
                .get("error_message")
                .and_then(|value| value.as_str())
                .filter(|text| !text.trim().is_empty())
                .or_else(|| {
                    status
                        .get("status_message")
                        .and_then(|value| value.as_str())
                        .filter(|text| !text.trim().is_empty())
                })
        })
        .map(str::to_string)
}

fn classify_dashboard_status(snapshot: &serde_json::Value) -> Option<String> {
    let text = dashboard_status_text(snapshot)?;
    let lower = text.to_ascii_lowercase();
    let class = if lower.contains("error")
        || lower.contains("failed")
        || lower.contains("unknown")
        || lower.contains("must be")
    {
        "error"
    } else if lower.contains("launch")
        || lower.contains("running")
        || lower.contains("loading")
        || lower.contains("saving")
    {
        "busy"
    } else if lower.contains("ready")
        || lower.contains("restored")
        || lower.contains("completed")
        || lower.contains("ok")
    {
        "info"
    } else {
        "status"
    };
    Some(class.to_string())
}

fn provider_family_for_label(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    if lower.contains("claude") {
        "anthropic".to_string()
    } else if lower.contains("gemini") || lower.contains("google") {
        "google".to_string()
    } else if lower.contains("copilot") || lower.contains("github") {
        "github".to_string()
    } else if lower.contains("gpt") || lower.contains("codex") || lower.contains("openai") {
        "openai".to_string()
    } else if lower.contains("qwen") {
        "qwen".to_string()
    } else {
        lower.split_whitespace().next().unwrap_or("unknown").to_string()
    }
}

fn selected_task_actions_for_signature(snapshot: &serde_json::Value) -> Vec<String> {
    let focus_task_id =
        snapshot.pointer("/dashboard/focus/task_id").and_then(|value| value.as_str());

    let mut actions = snapshot
        .pointer("/dashboard/selected_task/actions")
        .and_then(|value| value.as_array())
        .map(|actions| {
            actions
                .iter()
                .filter_map(|action| action.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if !actions.is_empty() {
        actions.sort();
        actions.dedup();
        return actions;
    }

    if let Some(task_id) = focus_task_id {
        if let Some(task_actions) = snapshot
            .pointer("/dashboard/visible_tasks")
            .and_then(|value| value.as_array())
            .and_then(|tasks| {
                tasks.iter().find_map(|task| {
                    (task.get("task_id").and_then(|value| value.as_str()) == Some(task_id)).then(
                        || {
                            task.get("actions").and_then(|value| value.as_array()).map(|actions| {
                                actions
                                    .iter()
                                    .filter_map(|action| action.as_str().map(str::to_string))
                                    .collect::<Vec<_>>()
                            })
                        },
                    )?
                })
            })
        {
            actions = task_actions;
        }
    }

    actions.sort();
    actions.dedup();
    actions
}

fn compute_state_signature(snapshot: &serde_json::Value) -> ExploreStateSignature {
    let focus_kind = snapshot
        .pointer("/dashboard/focus/kind")
        .and_then(|value| value.as_str())
        .unwrap_or("unknown")
        .to_string();
    let focus_element = snapshot
        .pointer("/dashboard/focus/element")
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .or_else(|| {
            snapshot
                .pointer("/dashboard/focus/task_id")
                .and_then(|value| value.as_str())
                .map(|task_id| format!("task:{task_id}"))
        });
    let modal_kind = snapshot
        .pointer("/dashboard/active_modal/kind")
        .and_then(|value| value.as_str())
        .map(str::to_string);
    let visible_task_count = snapshot
        .pointer("/dashboard/visible_tasks")
        .and_then(|value| value.as_array())
        .map(Vec::len)
        .unwrap_or_default();
    let mut task_statuses = snapshot
        .pointer("/dashboard/visible_tasks")
        .and_then(|value| value.as_array())
        .map(|tasks| {
            tasks
                .iter()
                .filter_map(|task| task.get("status").and_then(|value| value.as_str()))
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    task_statuses.sort();

    let draft = selected_draft_snapshot(snapshot);
    let mut provider_families = draft
        .and_then(|draft| draft.get("selected_agents").and_then(|value| value.as_array()))
        .map(|agents| {
            agents
                .iter()
                .filter_map(|agent| agent.as_str())
                .map(provider_family_for_label)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    provider_families.sort();
    provider_families.dedup();

    ExploreStateSignature {
        focus_kind,
        focus_element,
        modal_kind,
        visible_task_count,
        task_statuses,
        selected_task_actions: selected_task_actions_for_signature(snapshot),
        draft_filled: draft
            .and_then(|draft| draft.get("description").and_then(|value| value.as_str()))
            .is_some_and(|value| !value.trim().is_empty()),
        arena_enabled: draft
            .and_then(|draft| draft.get("arena_mode_enabled").and_then(|value| value.as_bool()))
            .unwrap_or(false),
        arena_non_interactive: draft
            .and_then(|draft| draft.get("arena_non_interactive").and_then(|value| value.as_bool()))
            .unwrap_or(false),
        sandbox_profile: draft
            .and_then(|draft| draft.get("sandbox_profile").and_then(|value| value.as_str()))
            .map(str::to_string),
        working_copy_mode: draft
            .and_then(|draft| draft.get("working_copy_mode").and_then(|value| value.as_str()))
            .map(str::to_string),
        fs_snapshots: draft
            .and_then(|draft| draft.get("fs_snapshots").and_then(|value| value.as_str()))
            .map(str::to_string),
        provider_families,
        status_class: classify_dashboard_status(snapshot),
    }
}

fn current_episode_kind(seed: u64, step: usize, episode_length: usize) -> ExploreEpisodeKind {
    let kinds = ExploreEpisodeKind::all();
    let episode_length = episode_length.max(1);
    let offset = (seed as usize) % kinds.len();
    kinds[(offset + (step / episode_length)) % kinds.len()]
}

fn normalize_explore_text(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn slugify_explore_id_fragment(value: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in value.chars().flat_map(|ch| ch.to_lowercase()) {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        "item".to_string()
    } else {
        slug
    }
}

fn dashboard_target_id_set(snapshot: &serde_json::Value) -> HashSet<String> {
    snapshot
        .pointer("/dashboard/targets")
        .and_then(|value| value.as_array())
        .map(|targets| {
            targets
                .iter()
                .filter_map(|target| target.get("id").and_then(|value| value.as_str()))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn modal_scoped_target(target_id: &str) -> bool {
    target_id.starts_with("modal-button:") || target_id.starts_with("modal-field:")
}

fn active_client_available_for_snapshot(snapshot: &serde_json::Value, name: Option<&str>) -> bool {
    let socket = tmux_socket_name_for_snapshot(snapshot, name);
    let Ok(session_name) = dashboard_session_name(snapshot) else {
        return false;
    };
    resolve_active_client_target(&socket, &session_name)
        .map(|client| client.is_some())
        .unwrap_or(false)
}

fn enumerate_explore_actions(
    snapshot: &serde_json::Value,
    prompts: &[ExplorePromptTemplate],
    allow_launches: bool,
    max_visible_tasks: usize,
    active_client_available: bool,
) -> Vec<ExploreAction> {
    let mut actions = Vec::new();
    let mut seen = HashSet::new();
    let target_id_set = dashboard_target_id_set(snapshot);
    let active_modal_kind = snapshot
        .pointer("/dashboard/active_modal/kind")
        .and_then(|value| value.as_str());
    let description = snapshot
        .pointer("/dashboard/drafts/0/description")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    let visible_task_count = snapshot
        .pointer("/dashboard/visible_tasks")
        .and_then(|value| value.as_array())
        .map(Vec::len)
        .unwrap_or_default();

    if let Some(targets) = snapshot.pointer("/dashboard/targets").and_then(|value| value.as_array())
    {
        let mut modal_field_occurrences = HashMap::new();
        for target in targets {
            let Some(target_id) = target.get("id").and_then(|value| value.as_str()) else {
                continue;
            };
            if target_id.starts_with("modal-option:") || target_id.starts_with("modal-group:") {
                continue;
            }
            if active_modal_kind.is_some() && !modal_scoped_target(target_id) {
                continue;
            }
            if !is_safe_explore_target(target_id, allow_launches) {
                continue;
            }

            let weight = weight_for_target_id(
                target_id,
                description,
                visible_task_count,
                max_visible_tasks,
                active_modal_kind,
            );
            let selector = click_selector_for_target_id(target_id, &mut modal_field_occurrences);
            let action_id = click_action_id_for_selector(&selector);
            if weight == 0 || !seen.insert(action_id.clone()) {
                continue;
            }
            actions.push(ExploreAction::ClickTarget {
                id: action_id,
                label: describe_click_selector(&selector),
                weight,
                selector,
            });
        }
    }

    if let Some(options) = snapshot
        .pointer("/dashboard/active_modal/options")
        .and_then(|value| value.as_array())
    {
        let mut option_occurrences = HashMap::new();
        for option in options {
            let Some(target_id) = option.get("id").and_then(|value| value.as_str()) else {
                continue;
            };
            if !target_id_set.contains(target_id) {
                continue;
            }
            if !is_safe_explore_target(target_id, allow_launches) {
                continue;
            }

            let option_kind =
                option.get("kind").and_then(|value| value.as_str()).unwrap_or("option");
            let option_text =
                option.get("text").and_then(|value| value.as_str()).unwrap_or(target_id);
            let occurrence = next_occurrence_index(
                &mut option_occurrences,
                &format!(
                    "{}:{}:{}",
                    active_modal_kind.unwrap_or("modal"),
                    option_kind,
                    normalize_explore_text(option_text)
                ),
            );
            let selector = ExploreClickSelector::ModalEntry {
                modal_kind: active_modal_kind.map(str::to_string),
                entry_kind: option_kind.to_string(),
                text: option_text.to_string(),
                occurrence,
            };
            let weight = if option_kind == "option" { 8 } else { 2 };
            let action_id = click_action_id_for_selector(&selector);
            if !seen.insert(action_id.clone()) {
                continue;
            }
            actions.push(ExploreAction::ClickTarget {
                id: action_id,
                label: describe_click_selector(&selector),
                weight,
                selector,
            });
        }
    }

    if active_modal_kind.is_none() {
        for prompt in prompts.iter().take(3) {
            let action_id = format!("replace-draft:{}", prompt.id);
            if !seen.insert(action_id.clone()) {
                continue;
            }
            actions.push(ExploreAction::ReplaceDraftText {
                id: action_id,
                label: format!("Replace draft text with '{}'", prompt.id),
                weight: if description.trim().is_empty() { 8 } else { 3 },
                text: prompt.text.clone(),
            });
        }
    }

    if let Some(modal_kind) = active_modal_kind.filter(|kind| modal_accepts_literal_input(kind)) {
        for (index, query) in modal_query_candidates(snapshot).into_iter().take(3).enumerate() {
            let action_id = format!("modal-query:{modal_kind}:{}", index + 1);
            if !seen.insert(action_id.clone()) {
                continue;
            }
            actions.push(ExploreAction::DashboardLiteral {
                id: action_id,
                label: format!("Type '{}' into {}", query, modal_kind),
                weight: 4,
                text: query,
            });
        }
    }

    for (id, label, weight, keys) in dashboard_navigation_actions(active_modal_kind) {
        if seen.insert(id.to_string()) {
            actions.push(ExploreAction::DashboardKeys {
                id: id.to_string(),
                label: label.to_string(),
                weight,
                keys: keys.iter().map(|key| (*key).to_string()).collect(),
            });
        }
    }

    if active_client_available && seen.insert("active:F1".to_string()) {
        actions.push(ExploreAction::ActiveKeys {
            id: "active:F1".to_string(),
            label: "Return the active client to the dashboard (F1)".to_string(),
            weight: if visible_task_count > 0 { 3 } else { 1 },
            keys: vec!["F1".to_string()],
        });
    }

    actions.sort_by(|left, right| left.id().cmp(right.id()));
    actions
}

fn next_occurrence_index(counts: &mut HashMap<String, usize>, key: &str) -> usize {
    let value = counts.entry(key.to_string()).or_insert(0);
    let current = *value;
    *value += 1;
    current
}

fn click_selector_for_target_id(
    target_id: &str,
    modal_field_occurrences: &mut HashMap<String, usize>,
) -> ExploreClickSelector {
    if let Some(action) = target_id.strip_prefix("draft-action:") {
        return ExploreClickSelector::DraftAction {
            action: action.to_string(),
        };
    }
    if let Some(task_id) = target_id.strip_prefix("task-card:") {
        return ExploreClickSelector::TaskCard {
            task_id: task_id.to_string(),
        };
    }
    if let Some(rest) = target_id.strip_prefix("task-action:") {
        let mut parts = rest.split(':');
        let task_id = parts.next().unwrap_or_default();
        let action = parts.next().unwrap_or_default();
        return ExploreClickSelector::TaskAction {
            task_id: task_id.to_string(),
            action: action.to_string(),
        };
    }
    if let Some(rest) = target_id.strip_prefix("modal-button:") {
        let mut parts = rest.split(':');
        let modal_kind = parts.next().unwrap_or_default();
        let action = parts.next().unwrap_or_default();
        return ExploreClickSelector::ModalButton {
            modal_kind: modal_kind.to_string(),
            action: action.to_string(),
        };
    }
    if let Some(rest) = target_id.strip_prefix("modal-field:") {
        let parts = rest.split(':').collect::<Vec<_>>();
        if parts.len() >= 3 {
            let modal_kind = parts[0];
            let field_slug = parts.last().copied().unwrap_or_default();
            let occurrence = next_occurrence_index(
                modal_field_occurrences,
                &format!("{}:{}", modal_kind, field_slug),
            );
            return ExploreClickSelector::ModalField {
                modal_kind: modal_kind.to_string(),
                field_slug: field_slug.to_string(),
                occurrence,
            };
        }
    }
    ExploreClickSelector::StableTarget {
        target_id: target_id.to_string(),
    }
}

fn click_action_id_for_selector(selector: &ExploreClickSelector) -> String {
    match selector {
        ExploreClickSelector::DraftAction { action } => format!("click:draft-action:{action}"),
        ExploreClickSelector::TaskCard { task_id } => format!("click:task-card:{task_id}"),
        ExploreClickSelector::TaskAction { task_id, action } => {
            format!("click:task-action:{task_id}:{action}")
        }
        ExploreClickSelector::ModalButton { modal_kind, action } => {
            format!("click:modal-button:{modal_kind}:{action}")
        }
        ExploreClickSelector::ModalField {
            modal_kind,
            field_slug,
            occurrence,
        } => {
            if *occurrence == 0 {
                format!("click:modal-field:{modal_kind}:{field_slug}")
            } else {
                format!("click:modal-field:{modal_kind}:{field_slug}:{occurrence}")
            }
        }
        ExploreClickSelector::ModalEntry {
            modal_kind,
            entry_kind,
            text,
            occurrence,
        } => {
            let modal_kind = modal_kind.as_deref().unwrap_or("modal");
            let slug = slugify_explore_id_fragment(text);
            if *occurrence == 0 {
                format!("click:modal-{entry_kind}:{modal_kind}:{slug}")
            } else {
                format!("click:modal-{entry_kind}:{modal_kind}:{slug}:{occurrence}")
            }
        }
        ExploreClickSelector::StableTarget { target_id } => format!("click:{target_id}"),
    }
}

fn describe_click_selector(selector: &ExploreClickSelector) -> String {
    match selector {
        ExploreClickSelector::DraftAction { action } => {
            format!("draft action {}", action.replace('-', " "))
        }
        ExploreClickSelector::TaskCard { task_id } => {
            format!("Select task card {}", short_identifier(task_id))
        }
        ExploreClickSelector::TaskAction { task_id, action } => {
            format!(
                "{} task {}",
                action.replace('-', " "),
                short_identifier(task_id)
            )
        }
        ExploreClickSelector::ModalButton { modal_kind, action } => {
            format!("{} button in {}", action.replace('-', " "), modal_kind)
        }
        ExploreClickSelector::ModalField {
            modal_kind,
            field_slug,
            ..
        } => format!(
            "Focus {} field in {}",
            field_slug.replace('-', " "),
            modal_kind
        ),
        ExploreClickSelector::ModalEntry {
            modal_kind,
            entry_kind,
            text,
            ..
        } => format!(
            "Select {} '{}' in {}",
            entry_kind,
            normalize_explore_text(text),
            modal_kind.as_deref().unwrap_or("modal")
        ),
        ExploreClickSelector::StableTarget { target_id } => describe_target_id(target_id),
    }
}

fn is_safe_explore_target(target_id: &str, allow_launches: bool) -> bool {
    if target_id == "draft-action:go" && !allow_launches {
        return false;
    }
    if target_id == "modal-button:settings:accept"
        || target_id == "modal-button:branch_selector:create-new"
    {
        return false;
    }

    let lower = target_id.to_ascii_lowercase();
    if lower.contains("uninstall")
        || lower.contains("disconnect")
        || lower.contains("signout")
        || lower.contains("logout")
        || lower.contains("remove")
        || lower.contains("delete")
    {
        return target_id.starts_with("task-action:") && target_id.ends_with(":clear");
    }

    true
}

fn weight_for_target_id(
    target_id: &str,
    description: &str,
    visible_task_count: usize,
    max_visible_tasks: usize,
    active_modal_kind: Option<&str>,
) -> u32 {
    match target_id {
        "draft-action:new-task" => 3,
        "draft-action:arena" => 4,
        "draft-action:repository" => 2,
        "draft-action:branch" => 2,
        "draft-action:agent" | "draft-action:opponent-agent" => 5,
        "draft-action:advanced" => 5,
        "draft-action:go" => {
            if description.trim().is_empty() || visible_task_count >= max_visible_tasks {
                0
            } else {
                9
            }
        }
        "modal-button:launch_options:accept" => 7,
        "modal-button:launch_options:cancel" => 3,
        "modal-button:settings:cancel" => 4,
        _ if target_id.starts_with("task-card:") => 4,
        _ if target_id.starts_with("task-action:") && target_id.ends_with(":open") => 4,
        _ if target_id.starts_with("task-action:") && target_id.ends_with(":info") => 4,
        _ if target_id.starts_with("task-action:") && target_id.ends_with(":stop") => 2,
        _ if target_id.starts_with("task-action:") && target_id.ends_with(":clear") => {
            if visible_task_count > max_visible_tasks {
                7
            } else {
                3
            }
        }
        _ if target_id.starts_with("modal-option:") => 7,
        _ if target_id.starts_with("modal-group:") => 2,
        _ if active_modal_kind.is_some() => 2,
        _ => 1,
    }
}

fn describe_target_id(target_id: &str) -> String {
    if let Some(task_id) = target_id.strip_prefix("task-card:") {
        return format!("Select task card {}", short_identifier(task_id));
    }
    if let Some(rest) = target_id.strip_prefix("task-action:") {
        let mut parts = rest.split(':');
        let task_id = parts.next().unwrap_or_default();
        let action = parts.next().unwrap_or_default();
        return format!(
            "{} task {}",
            action.replace('-', " "),
            short_identifier(task_id)
        );
    }
    if let Some(rest) = target_id.strip_prefix("modal-option:") {
        return format!("Select modal option {rest}");
    }
    if let Some(rest) = target_id.strip_prefix("modal-group:") {
        return format!("Toggle modal group {rest}");
    }
    target_id.replace(':', " ")
}

fn short_identifier(value: &str) -> String {
    value.chars().take(8).collect()
}

fn modal_accepts_literal_input(kind: &str) -> bool {
    matches!(
        kind,
        "task_search" | "repository_selector" | "branch_selector" | "agent_selector"
    )
}

fn modal_query_candidates(snapshot: &serde_json::Value) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut queries = Vec::new();
    if let Some(options) = snapshot
        .pointer("/dashboard/active_modal/options")
        .and_then(|value| value.as_array())
    {
        for option in options {
            let Some(text) = option.get("text").and_then(|value| value.as_str()) else {
                continue;
            };
            let query = text
                .split(|ch: char| {
                    !ch.is_ascii_alphanumeric() && ch != '-' && ch != '_' && ch != '.'
                })
                .find(|segment| segment.len() >= 3)
                .unwrap_or_default()
                .trim();
            if query.is_empty() {
                continue;
            }
            let query = query.chars().take(24).collect::<String>();
            if seen.insert(query.clone()) {
                queries.push(query);
            }
        }
    }
    queries
}

fn dashboard_navigation_actions(
    active_modal_kind: Option<&str>,
) -> Vec<(&'static str, &'static str, u32, &'static [&'static str])> {
    let mut actions = vec![
        ("dashboard:Tab", "Send Tab to dashboard", 2, &["Tab"][..]),
        (
            "dashboard:S-Tab",
            "Send Shift-Tab to dashboard",
            2,
            &["S-Tab"][..],
        ),
        ("dashboard:Down", "Send Down to dashboard", 2, &["Down"][..]),
        ("dashboard:Up", "Send Up to dashboard", 2, &["Up"][..]),
    ];

    if active_modal_kind.is_some() {
        actions.push((
            "dashboard:Escape",
            "Send Escape to dashboard",
            4,
            &["Escape"][..],
        ));
    }

    if active_modal_kind.is_none()
        || !matches!(
            active_modal_kind,
            Some("settings" | "task_info" | "shortcut_help" | "branch_creation")
        )
    {
        actions.push((
            "dashboard:Enter",
            "Send Enter to dashboard",
            3,
            &["Enter"][..],
        ));
    }

    actions
}

fn episode_bonus_for_action(
    episode: ExploreEpisodeKind,
    action: &ExploreAction,
    snapshot: &serde_json::Value,
) -> f64 {
    let active_modal_kind = snapshot
        .pointer("/dashboard/active_modal/kind")
        .and_then(|value| value.as_str());
    let focus_element =
        snapshot.pointer("/dashboard/focus/element").and_then(|value| value.as_str());
    match episode {
        ExploreEpisodeKind::DraftAuthoring => match action {
            ExploreAction::ReplaceDraftText { .. } => 3.2,
            ExploreAction::ClickTarget { selector, .. } => match selector {
                ExploreClickSelector::DraftAction { action }
                    if matches!(
                        action.as_str(),
                        "new-task" | "arena" | "repository" | "branch"
                    ) =>
                {
                    2.8
                }
                _ => 1.0,
            },
            _ => 1.0,
        },
        ExploreEpisodeKind::LaunchOptions => match action {
            ExploreAction::ClickTarget { selector, .. } => match selector {
                ExploreClickSelector::DraftAction { action } if action == "advanced" => 3.5,
                ExploreClickSelector::ModalButton { modal_kind, .. }
                | ExploreClickSelector::ModalField { modal_kind, .. }
                    if modal_kind == "launch_options" =>
                {
                    3.0
                }
                _ => 1.0,
            },
            _ => 1.0,
        },
        ExploreEpisodeKind::AgentSelection => match action {
            ExploreAction::ClickTarget { selector, .. } => match selector {
                ExploreClickSelector::DraftAction { action } if action == "agent" => 3.5,
                ExploreClickSelector::ModalEntry { modal_kind, .. }
                    if modal_kind.as_deref() == Some("agent_selector")
                        && focus_element != Some("ArenaOpponentModelSelector") =>
                {
                    3.0
                }
                _ => 1.0,
            },
            _ => 1.0,
        },
        ExploreEpisodeKind::OpponentSelection => match action {
            ExploreAction::ClickTarget { selector, .. } => match selector {
                ExploreClickSelector::DraftAction { action }
                    if matches!(action.as_str(), "arena" | "opponent-agent") =>
                {
                    3.5
                }
                ExploreClickSelector::ModalEntry { modal_kind, .. }
                    if modal_kind.as_deref() == Some("agent_selector")
                        && focus_element == Some("ArenaOpponentModelSelector") =>
                {
                    3.2
                }
                _ => 1.0,
            },
            _ => 1.0,
        },
        ExploreEpisodeKind::TaskLifecycle => match action {
            ExploreAction::ClickTarget { selector, .. } => match selector {
                ExploreClickSelector::TaskCard { .. } | ExploreClickSelector::TaskAction { .. } => {
                    2.8
                }
                ExploreClickSelector::DraftAction { action } if action == "go" => 3.0,
                _ => 1.0,
            },
            ExploreAction::ActiveKeys { .. } => 1.8,
            _ => 1.0,
        },
        ExploreEpisodeKind::TaskInfo => match action {
            ExploreAction::ClickTarget { selector, .. } => match selector {
                ExploreClickSelector::TaskAction { action, .. } if action == "info" => 3.5,
                ExploreClickSelector::TaskCard { .. } => 1.6,
                _ => 1.0,
            },
            ExploreAction::DashboardKeys { id, .. }
                if id == "dashboard:Escape" && active_modal_kind == Some("task_info") =>
            {
                3.0
            }
            _ => 1.0,
        },
    }
}

fn evaluate_action(
    action: &ExploreAction,
    coverage: &ExploreCoverageMap,
    state_signature: &ExploreStateSignature,
    episode: ExploreEpisodeKind,
    snapshot: &serde_json::Value,
) -> ExploreActionEvaluation {
    let novelty_bonus = coverage.novelty_bonus(state_signature, action.id());
    let no_progress_penalty = coverage.no_progress_penalty(state_signature, action.id());
    let episode_bonus = episode_bonus_for_action(episode, action, snapshot);
    ExploreActionEvaluation {
        novelty_bonus,
        no_progress_penalty,
        episode_bonus,
        effective_weight: f64::from(action.weight().max(1))
            * novelty_bonus
            * no_progress_penalty
            * episode_bonus,
    }
}

fn should_use_llm_for_step(
    snapshot: &serde_json::Value,
    state_signature: &ExploreStateSignature,
    coverage: &ExploreCoverageMap,
    episode: ExploreEpisodeKind,
    actions: &[ExploreAction],
    decision_cache_key: &ExploreDecisionCacheKey,
    llm_backoff: &ExploreLlmBackoffMap,
) -> bool {
    if llm_backoff.is_blocked(decision_cache_key) {
        return false;
    }

    let active_modal_kind = snapshot
        .pointer("/dashboard/active_modal/kind")
        .and_then(|value| value.as_str());
    if active_modal_kind == Some("task_info") {
        return false;
    }

    let has_high_value_action =
        actions.iter().any(|action| is_high_value_llm_action(action, active_modal_kind));
    if !has_high_value_action {
        return false;
    }

    if state_signature.status_class.as_deref() == Some("error") {
        return true;
    }
    if coverage.visit_count(state_signature) >= 4 {
        return true;
    }
    if matches!(active_modal_kind, Some("launch_options" | "agent_selector")) {
        return true;
    }
    matches!(
        episode,
        ExploreEpisodeKind::LaunchOptions
            | ExploreEpisodeKind::AgentSelection
            | ExploreEpisodeKind::OpponentSelection
    )
}

fn is_high_value_llm_action(action: &ExploreAction, active_modal_kind: Option<&str>) -> bool {
    match action {
        ExploreAction::ClickTarget { selector, .. } => match selector {
            ExploreClickSelector::DraftAction { action } => {
                matches!(
                    action.as_str(),
                    "advanced" | "agent" | "opponent-agent" | "arena"
                )
            }
            ExploreClickSelector::ModalButton { modal_kind, .. }
            | ExploreClickSelector::ModalField { modal_kind, .. } => {
                matches!(modal_kind.as_str(), "launch_options" | "agent_selector")
            }
            ExploreClickSelector::ModalEntry { modal_kind, .. } => {
                matches!(
                    modal_kind.as_deref(),
                    Some("launch_options") | Some("agent_selector")
                )
            }
            _ => false,
        },
        ExploreAction::DashboardKeys { id, .. } => {
            id == "dashboard:Escape"
                && matches!(active_modal_kind, Some("launch_options" | "agent_selector"))
        }
        _ => false,
    }
}

fn summarize_candidate_actions_for_policy(
    actions: &[ExploreAction],
    coverage: &ExploreCoverageMap,
    state_signature: &ExploreStateSignature,
    episode: ExploreEpisodeKind,
    snapshot: &serde_json::Value,
) -> Vec<serde_json::Value> {
    let mut candidates = actions
        .iter()
        .map(|action| {
            let evaluation = evaluate_action(action, coverage, state_signature, episode, snapshot);
            (
                evaluation.effective_weight,
                action.summary_value(Some(&evaluation)),
            )
        })
        .collect::<Vec<_>>();
    candidates
        .sort_by(|left, right| right.0.partial_cmp(&left.0).unwrap_or(std::cmp::Ordering::Equal));
    candidates.into_iter().take(12).map(|(_, value)| value).collect()
}

fn maybe_choose_episode_setup_action<'a>(
    actions: &'a [ExploreAction],
    snapshot: &serde_json::Value,
    episode: ExploreEpisodeKind,
    allow_launches: bool,
) -> Option<&'a ExploreAction> {
    let active_modal_kind = snapshot
        .pointer("/dashboard/active_modal/kind")
        .and_then(|value| value.as_str());
    let focus_element =
        snapshot.pointer("/dashboard/focus/element").and_then(|value| value.as_str());
    let visible_task_count = snapshot
        .pointer("/dashboard/visible_tasks")
        .and_then(|value| value.as_array())
        .map(Vec::len)
        .unwrap_or_default();

    let close_modal_action = || {
        actions
            .iter()
            .find(|action| {
                matches!(
                    action,
                    ExploreAction::ClickTarget {
                        selector: ExploreClickSelector::ModalButton { action, .. },
                        ..
                    } if action == "cancel"
                )
            })
            .or_else(|| actions.iter().find(|action| action.id() == "dashboard:Escape"))
    };

    match (episode, active_modal_kind) {
        (ExploreEpisodeKind::LaunchOptions, Some("launch_options"))
        | (ExploreEpisodeKind::AgentSelection, Some("agent_selector"))
        | (ExploreEpisodeKind::OpponentSelection, Some("agent_selector"))
        | (ExploreEpisodeKind::TaskInfo, Some("task_info")) => {}
        (_, Some(_)) => return close_modal_action(),
        _ => {}
    }

    match episode {
        ExploreEpisodeKind::DraftAuthoring => actions
            .iter()
            .find(|action| matches!(action, ExploreAction::ReplaceDraftText { .. })),
        ExploreEpisodeKind::LaunchOptions if active_modal_kind != Some("launch_options") => {
            actions.iter().find(|action| action.id() == "click:draft-action:advanced")
        }
        ExploreEpisodeKind::AgentSelection
            if active_modal_kind != Some("agent_selector")
                || focus_element == Some("TaskDescription") =>
        {
            actions.iter().find(|action| action.id() == "click:draft-action:agent")
        }
        ExploreEpisodeKind::OpponentSelection if active_modal_kind != Some("agent_selector") => {
            actions
                .iter()
                .find(|action| action.id() == "click:draft-action:opponent-agent")
                .or_else(|| actions.iter().find(|action| action.id() == "click:draft-action:arena"))
        }
        ExploreEpisodeKind::TaskLifecycle if visible_task_count == 0 && allow_launches => actions
            .iter()
            .find(|action| action.id() == "click:draft-action:go")
            .or_else(|| {
                actions
                    .iter()
                    .find(|action| matches!(action, ExploreAction::ReplaceDraftText { .. }))
            }),
        ExploreEpisodeKind::TaskLifecycle => actions.iter().find(|action| {
            matches!(
                action,
                ExploreAction::ClickTarget {
                    selector: ExploreClickSelector::TaskCard { .. }
                        | ExploreClickSelector::TaskAction { .. },
                    ..
                }
            )
        }),
        ExploreEpisodeKind::TaskInfo if active_modal_kind != Some("task_info") => actions
            .iter()
            .find(|action| {
                matches!(
                    action,
                    ExploreAction::ClickTarget {
                        selector: ExploreClickSelector::TaskAction { action, .. },
                        ..
                    } if action == "info"
                )
            })
            .or_else(|| {
                actions.iter().find(|action| {
                    matches!(
                        action,
                        ExploreAction::ClickTarget {
                            selector: ExploreClickSelector::TaskCard { .. },
                            ..
                        }
                    )
                })
            }),
        _ => None,
    }
}

fn choose_weighted_random_action<'a>(
    actions: &'a [ExploreAction],
    rng: &mut StdRng,
    coverage: &ExploreCoverageMap,
    state_signature: &ExploreStateSignature,
    episode: ExploreEpisodeKind,
    snapshot: &serde_json::Value,
) -> anyhow::Result<&'a ExploreAction> {
    let total_weight = actions
        .iter()
        .map(|action| {
            let evaluation = evaluate_action(action, coverage, state_signature, episode, snapshot);
            evaluation.effective_weight.ceil().max(1.0) as u64
        })
        .sum::<u64>();
    if total_weight == 0 {
        anyhow::bail!("The candidate action set had zero total weight");
    }

    let mut remaining = rng.gen_range(0..total_weight);
    for action in actions {
        let weight = evaluate_action(action, coverage, state_signature, episode, snapshot)
            .effective_weight
            .ceil()
            .max(1.0) as u64;
        if remaining < weight {
            return Ok(action);
        }
        remaining = remaining.saturating_sub(weight);
    }

    actions.last().ok_or_else(|| anyhow::anyhow!("No actions were available"))
}

fn summarize_snapshot_for_policy(snapshot: &serde_json::Value) -> serde_json::Value {
    let focus = snapshot
        .pointer("/dashboard/focus")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let status_bar = dashboard_status_text(snapshot)
        .map(serde_json::Value::String)
        .unwrap_or(serde_json::Value::Null);
    let draft = summarize_draft_for_policy(selected_draft_snapshot(snapshot));
    let modal = summarize_modal_for_policy(snapshot.pointer("/dashboard/active_modal"));
    let visible_tasks = snapshot
        .pointer("/dashboard/visible_tasks")
        .and_then(|value| value.as_array())
        .map(|tasks| {
            tasks
                .iter()
                .take(4)
                .map(|task| {
                    serde_json::json!({
                        "task_id": task.get("task_id"),
                        "title": task
                            .get("title")
                            .and_then(|value| value.as_str())
                            .map(|value| truncate_for_policy(value, 72)),
                        "status": task.get("status"),
                        "session_count": task.get("session_count"),
                        "actions": task.get("actions"),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    serde_json::json!({
        "instance": snapshot.get("instance"),
        "focus": focus,
        "status_bar": status_bar,
        "draft": draft,
        "active_modal": modal,
        "visible_tasks": visible_tasks,
    })
}

fn summarize_draft_for_policy(draft: Option<&serde_json::Value>) -> serde_json::Value {
    let Some(draft) = draft else {
        return serde_json::json!({});
    };
    serde_json::json!({
        "description": draft
            .get("description")
            .and_then(|value| value.as_str())
            .map(|value| truncate_for_policy(value, 96)),
        "repository": draft.get("repository"),
        "branch": draft.get("branch"),
        "selected_agents": draft.get("selected_agents"),
        "arena_mode_enabled": draft.get("arena_mode_enabled"),
        "arena_non_interactive": draft.get("arena_non_interactive"),
        "arena_opponent": draft.get("arena_opponent"),
        "working_copy_mode": draft.get("working_copy_mode"),
        "fs_snapshots": draft.get("fs_snapshots"),
        "sandbox_profile": draft.get("sandbox_profile"),
    })
}

fn summarize_modal_for_policy(modal: Option<&serde_json::Value>) -> serde_json::Value {
    let Some(modal) = modal else {
        return serde_json::Value::Null;
    };

    let selected_index =
        modal.get("selected_index").and_then(|value| value.as_u64()).unwrap_or_default() as usize;
    let options = modal
        .get("options")
        .and_then(|value| value.as_array())
        .map(|options| {
            options
                .iter()
                .enumerate()
                .filter(|(index, _)| index.abs_diff(selected_index) <= 2)
                .map(|(_, option)| {
                    serde_json::json!({
                        "kind": option.get("kind"),
                        "text": option
                            .get("text")
                            .and_then(|value| value.as_str())
                            .map(|value| truncate_for_policy(value, 72)),
                        "selected": option.get("selected"),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    serde_json::json!({
        "kind": modal.get("kind"),
        "title": modal
            .get("title")
            .and_then(|value| value.as_str())
            .map(|value| truncate_for_policy(value, 72)),
        "selected_index": modal.get("selected_index"),
        "option_count": modal.get("option_count"),
        "input_value": modal
            .get("input_value")
            .and_then(|value| value.as_str())
            .map(|value| truncate_for_policy(value, 72)),
        "message": modal
            .get("message")
            .and_then(|value| value.as_str())
            .map(|value| truncate_for_policy(value, 72)),
        "restriction_hint": modal
            .get("restriction_hint")
            .and_then(|value| value.as_str())
            .map(|value| truncate_for_policy(value, 72)),
        "options_near_selection": options,
    })
}

fn build_llm_policy_prompt(request: &ExplorePolicyRequest) -> anyhow::Result<String> {
    Ok(format!(
        "You are choosing the next valid action for a live TUI dashboard exploration run.\n\
Return JSON only with this schema: {{\"action_id\":\"<candidate id>\",\"reason\":\"short reason\"}}.\n\
Choose exactly one action from the provided candidate list.\n\
Prefer legal state transitions, high novelty bonus, the current episode focus, and actions with high effective_weight.\n\
Avoid repetitive no-ops and low-signal loops.\n\
Do not ask for more context or propose actions outside the candidate list.\n\n\
Exploration state:\n{}\n",
        serde_json::to_string_pretty(request)?
    ))
}

fn is_llm_timeout_error(err: &anyhow::Error) -> bool {
    err.to_string().contains("Timed out while waiting for the llm command")
}

async fn query_llm_command_policy(
    command: &str,
    current_dir: Option<&Path>,
    prompt_text: &str,
    actions: &[ExploreAction],
    timeout_secs: u64,
) -> anyhow::Result<ExploreDecision> {
    let mut child = tokio::process::Command::new("bash");
    child
        .args(["-lc", command])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(current_dir) = current_dir {
        child.current_dir(current_dir);
    }
    let mut child = child
        .spawn()
        .with_context(|| format!("Failed to spawn llm command `{command}`"))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("Failed to open llm command stdin"))?;
    stdin.write_all(prompt_text.as_bytes()).await?;
    drop(stdin);

    let mut stdout_reader = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("Failed to open llm command stdout"))?;
    let stdout_task = tokio::spawn(async move {
        let mut bytes = Vec::new();
        stdout_reader.read_to_end(&mut bytes).await?;
        Ok::<Vec<u8>, std::io::Error>(bytes)
    });

    let mut stderr_reader = child
        .stderr
        .take()
        .ok_or_else(|| anyhow::anyhow!("Failed to open llm command stderr"))?;
    let stderr_task = tokio::spawn(async move {
        let mut bytes = Vec::new();
        stderr_reader.read_to_end(&mut bytes).await?;
        Ok::<Vec<u8>, std::io::Error>(bytes)
    });

    let status = match tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait()).await {
        Ok(status) => status.context("Failed to wait for the llm command")?,
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let stdout =
                stdout_task.await.context("Failed to collect timed-out llm command stdout")??;
            let stderr =
                stderr_task.await.context("Failed to collect timed-out llm command stderr")??;
            let stdout = String::from_utf8_lossy(&stdout);
            let stderr = String::from_utf8_lossy(&stderr);
            let mut detail = format!(
                "Timed out while waiting for the llm command after {}s",
                timeout_secs
            );
            if !stdout.trim().is_empty() {
                detail.push_str("; partial stdout captured");
            }
            if !stderr.trim().is_empty() {
                detail.push_str(&format!("; stderr: {}", stderr.trim()));
            }
            anyhow::bail!(detail);
        }
    };

    let stdout = stdout_task.await.context("Failed to collect llm command stdout")??;
    let stderr = stderr_task.await.context("Failed to collect llm command stderr")??;

    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr);
        anyhow::bail!("llm command failed: {}", stderr.trim());
    }

    let stdout = String::from_utf8_lossy(&stdout).to_string();
    let action_id = parse_policy_action_id(&stdout, actions)?;
    let reason = parse_policy_reason(&stdout);
    Ok(ExploreDecision {
        action_id,
        source: "llm-command".to_string(),
        reason,
        prompt_text: Some(prompt_text.to_string()),
        raw_output: Some(stdout),
        llm_timeout_fallback: false,
    })
}

async fn query_openai_policy(
    api_key: &str,
    base_url: &str,
    model: &str,
    prompt_text: &str,
    actions: &[ExploreAction],
    timeout_secs: u64,
) -> anyhow::Result<ExploreDecision> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .context("Failed to build the OpenAI HTTP client")?;
    let endpoint = format!("{}/responses", base_url.trim_end_matches('/'));
    let body = serde_json::json!({
        "model": model,
        "instructions": "Choose the next dashboard action. Reply with JSON only.",
        "input": [{
            "type": "message",
            "role": "user",
            "content": [{
                "type": "input_text",
                "text": prompt_text,
            }],
        }],
        "max_output_tokens": 200,
        "temperature": 0.2,
    });
    let response = client
        .post(endpoint)
        .bearer_auth(api_key)
        .json(&body)
        .send()
        .await
        .context("OpenAI policy request failed")?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        anyhow::bail!("OpenAI Responses API returned {status}: {body}");
    }

    let response_text = extract_openai_output_text(&body)?;
    let action_id = parse_policy_action_id(&response_text, actions)?;
    let reason = parse_policy_reason(&response_text);
    Ok(ExploreDecision {
        action_id,
        source: "llm-openai".to_string(),
        reason,
        prompt_text: Some(prompt_text.to_string()),
        raw_output: Some(body),
        llm_timeout_fallback: false,
    })
}

fn extract_openai_output_text(body: &str) -> anyhow::Result<String> {
    let value: serde_json::Value =
        serde_json::from_str(body).context("Failed to parse the OpenAI response body")?;
    let mut parts = Vec::new();
    if let Some(output_items) = value.get("output").and_then(|value| value.as_array()) {
        for item in output_items {
            if let Some(content_items) = item.get("content").and_then(|value| value.as_array()) {
                for content in content_items {
                    if content.get("type").and_then(|value| value.as_str()) == Some("output_text") {
                        if let Some(text) = content.get("text").and_then(|value| value.as_str()) {
                            parts.push(text.to_string());
                        }
                    }
                }
            }
        }
    }
    if parts.is_empty() {
        anyhow::bail!("OpenAI policy response did not contain any output_text items");
    }
    Ok(parts.join("\n"))
}

fn parse_policy_action_id(body: &str, actions: &[ExploreAction]) -> anyhow::Result<String> {
    let parsed = parse_embedded_json_object(body).with_context(|| {
        format!(
            "Policy output did not contain a JSON object: {}",
            body.trim()
        )
    })?;
    let action_id = parsed
        .get("action_id")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("Policy output did not contain a non-empty action_id"))?;
    if !actions.iter().any(|candidate| candidate.id() == action_id) {
        anyhow::bail!("Policy chose unknown action_id `{action_id}`");
    }
    Ok(action_id.to_string())
}

fn parse_policy_reason(body: &str) -> Option<String> {
    parse_embedded_json_object(body)
        .ok()
        .and_then(|json| json.get("reason").and_then(|value| value.as_str()).map(str::to_string))
}

fn parse_json_object_from_text(body: &str) -> anyhow::Result<serde_json::Value> {
    let trimmed = body.trim();
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if value.is_object() {
            return Ok(value);
        }
    }

    let Some(start) = trimmed.find('{') else {
        anyhow::bail!("No JSON object start found");
    };
    let Some(end) = trimmed.rfind('}') else {
        anyhow::bail!("No JSON object end found");
    };
    serde_json::from_str(&trimmed[start..=end]).context("Failed to parse embedded JSON object")
}

fn extract_policy_json_object_from_value(
    value: &serde_json::Value,
) -> anyhow::Result<Option<serde_json::Value>> {
    if value.get("action_id").is_some() {
        return Ok(Some(value.clone()));
    }

    if let Some(item) = value.get("item") {
        if let Some(extracted) = extract_policy_json_object_from_value(item)? {
            return Ok(Some(extracted));
        }
    }

    if let Some(text) = value.get("text").and_then(|value| value.as_str()) {
        if let Ok(extracted) = parse_json_object_from_text(text) {
            if extracted.get("action_id").is_some() {
                return Ok(Some(extracted));
            }
        }
    }

    Ok(None)
}

fn extract_policy_json_object_from_event_stream(
    body: &str,
) -> anyhow::Result<Option<serde_json::Value>> {
    let mut candidate = None;

    for line in body.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if let Some(extracted) = extract_policy_json_object_from_value(&value)? {
            candidate = Some(extracted);
        }
    }

    Ok(candidate)
}

fn parse_embedded_json_object(body: &str) -> anyhow::Result<serde_json::Value> {
    let trimmed = body.trim();
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let Some(extracted) = extract_policy_json_object_from_value(&value)? {
            return Ok(extracted);
        }
        return Ok(value);
    }

    if let Some(extracted) = extract_policy_json_object_from_event_stream(trimmed)? {
        return Ok(extracted);
    }

    parse_json_object_from_text(trimmed)
}

async fn execute_explore_action(
    action: &ExploreAction,
    name: Option<&str>,
    dashboard_socket: Option<&Path>,
    snapshot: &serde_json::Value,
) -> anyhow::Result<()> {
    match action {
        ExploreAction::ClickTarget { selector, .. } => {
            match dispatch_explore_click(name, dashboard_socket, selector, snapshot).await {
                Ok(()) => Ok(()),
                Err(error) => {
                    let error_message = error.to_string();
                    if should_retry_task_action_click(selector, &error_message) {
                        if let Some(task_card_selector) =
                            task_card_selector_for_task_action(selector)
                        {
                            dispatch_explore_click(
                                name,
                                dashboard_socket,
                                &task_card_selector,
                                snapshot,
                            )
                            .await
                                .with_context(|| {
                                    format!(
                                        "Failed to re-focus task card '{task_card_selector:?}' before retrying '{}'",
                                        click_action_id_for_selector(selector)
                                    )
                                })?;
                            sleep(Duration::from_millis(100)).await;
                            let latest_snapshot =
                                load_dashboard_snapshot(name, dashboard_socket).await?;
                            dispatch_explore_click(
                                name,
                                dashboard_socket,
                                selector,
                                &latest_snapshot,
                            )
                            .await
                            .with_context(|| {
                                format!(
                                    "Failed to retry focus-sensitive task action '{}'",
                                    click_action_id_for_selector(selector)
                                )
                            })?;
                            return Ok(());
                        }
                    }
                    anyhow::bail!("{error_message}");
                }
            }
        }
        ExploreAction::DashboardKeys { keys, .. } => {
            send_explore_dashboard_keys(name, dashboard_socket, keys).await
        }
        ExploreAction::ActiveKeys { keys, .. } => send_explore_active_keys(name, snapshot, keys),
        ExploreAction::ReplaceDraftText { text, .. } => {
            let response = if let Some(path) = dashboard_socket {
                crate::tui_bridge::set_tui_draft_text_path(path, 0, text).await
            } else {
                crate::tui_bridge::set_tui_draft_text_named(name, 0, text).await
            }
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Dashboard draft replacement requires a live dashboard control socket"
                )
            })?;
            if let Some(error) = response.error {
                anyhow::bail!("{}", error.message);
            }
            Ok(())
        }
        ExploreAction::DashboardLiteral { text, .. } => {
            let response = if let Some(path) = dashboard_socket {
                crate::tui_bridge::send_tui_keys_path(path, Some(text.as_str()), &[]).await
            } else {
                crate::tui_bridge::send_tui_keys_named(name, Some(text.as_str()), &[]).await
            }
            .ok_or_else(|| anyhow::anyhow!("No live dashboard control socket is available"))?;
            if let Some(error) = response.error {
                anyhow::bail!("{}", error.message);
            }
            Ok(())
        }
    }
}

async fn dispatch_explore_click(
    name: Option<&str>,
    dashboard_socket: Option<&Path>,
    selector: &ExploreClickSelector,
    snapshot: &serde_json::Value,
) -> anyhow::Result<()> {
    let current_snapshot = load_dashboard_snapshot(name, dashboard_socket)
        .await
        .unwrap_or_else(|_| snapshot.clone());
    let target_id = resolve_click_target_id(selector, &current_snapshot)
        .or_else(|_| resolve_click_target_id(selector, snapshot))?;
    let params = serde_json::json!({
        "target_id": target_id,
        "button": "left",
        "count": 1,
    });
    let response = if let Some(path) = dashboard_socket {
        crate::tui_bridge::click_tui_path(path, params).await
    } else {
        crate::tui_bridge::click_tui_named(name, params).await
    }
    .ok_or_else(|| anyhow::anyhow!("No live dashboard control socket is available"))?;
    if let Some(error) = response.error {
        anyhow::bail!("{}", error.message);
    }
    Ok(())
}

fn resolve_click_target_id(
    selector: &ExploreClickSelector,
    snapshot: &serde_json::Value,
) -> anyhow::Result<String> {
    let target_ids = dashboard_target_id_set(snapshot);

    let exact_match = |target_id: String| -> anyhow::Result<String> {
        if target_ids.contains(&target_id) {
            Ok(target_id)
        } else {
            anyhow::bail!("Unknown dashboard target_id '{target_id}'")
        }
    };

    match selector {
        ExploreClickSelector::DraftAction { action } => {
            exact_match(format!("draft-action:{action}"))
        }
        ExploreClickSelector::TaskCard { task_id } => exact_match(format!("task-card:{task_id}")),
        ExploreClickSelector::TaskAction { task_id, action } => {
            exact_match(format!("task-action:{task_id}:{action}"))
        }
        ExploreClickSelector::ModalButton { modal_kind, action } => {
            exact_match(format!("modal-button:{modal_kind}:{action}"))
        }
        ExploreClickSelector::ModalField {
            modal_kind,
            field_slug,
            occurrence,
        } => {
            let mut matches = target_ids
                .iter()
                .filter(|target_id| {
                    target_id.starts_with(&format!("modal-field:{modal_kind}:"))
                        && target_id.ends_with(&format!(":{field_slug}"))
                })
                .cloned()
                .collect::<Vec<_>>();
            matches.sort();
            matches.get(*occurrence).cloned().ok_or_else(|| {
                anyhow::anyhow!(
                    "Unknown semantic modal field '{}:{}'",
                    modal_kind,
                    field_slug
                )
            })
        }
        ExploreClickSelector::ModalEntry {
            modal_kind,
            entry_kind,
            text,
            occurrence,
        } => {
            let mut matches = snapshot
                .pointer("/dashboard/active_modal/options")
                .and_then(|value| value.as_array())
                .map(|options| {
                    options
                        .iter()
                        .filter_map(|option| {
                            let target_id = option.get("id").and_then(|value| value.as_str())?;
                            if !target_ids.contains(target_id) {
                                return None;
                            }
                            let option_kind = option
                                .get("kind")
                                .and_then(|value| value.as_str())
                                .unwrap_or("option");
                            let option_text = option
                                .get("text")
                                .and_then(|value| value.as_str())
                                .unwrap_or(target_id);
                            let option_modal_kind = snapshot
                                .pointer("/dashboard/active_modal/kind")
                                .and_then(|value| value.as_str());
                            (option_kind == entry_kind
                                && modal_kind.as_deref() == option_modal_kind
                                && normalize_explore_text(option_text)
                                    == normalize_explore_text(text))
                            .then(|| target_id.to_string())
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if matches.is_empty() {
                let modal_kind = modal_kind.as_deref().unwrap_or("modal");
                let slug = slugify_explore_id_fragment(text);
                matches = target_ids
                    .iter()
                    .filter(|target_id| {
                        target_id.starts_with(&format!("modal-{entry_kind}:{modal_kind}:"))
                            && (target_id.ends_with(&format!(":{slug}"))
                                || target_id
                                    .strip_prefix(&format!("modal-{entry_kind}:{modal_kind}:"))
                                    .is_some_and(|rest| rest == slug))
                    })
                    .cloned()
                    .collect::<Vec<_>>();
            }
            matches.sort();
            matches.get(*occurrence).cloned().ok_or_else(|| {
                anyhow::anyhow!(
                    "Unknown semantic modal entry '{}' in {}",
                    normalize_explore_text(text),
                    modal_kind.as_deref().unwrap_or("modal")
                )
            })
        }
        ExploreClickSelector::StableTarget { target_id } => exact_match(target_id.clone()),
    }
}

fn should_retry_task_action_click(selector: &ExploreClickSelector, error_message: &str) -> bool {
    matches!(selector, ExploreClickSelector::TaskAction { .. })
        && error_message.contains("Unknown dashboard target_id")
        && task_card_selector_for_task_action(selector).is_some()
}

fn task_card_selector_for_task_action(
    selector: &ExploreClickSelector,
) -> Option<ExploreClickSelector> {
    match selector {
        ExploreClickSelector::TaskAction { task_id, .. } if !task_id.trim().is_empty() => {
            Some(ExploreClickSelector::TaskCard {
                task_id: task_id.clone(),
            })
        }
        _ => None,
    }
}

async fn send_explore_dashboard_keys(
    name: Option<&str>,
    dashboard_socket: Option<&Path>,
    keys: &[String],
) -> anyhow::Result<()> {
    if let Some(response) = if let Some(path) = dashboard_socket {
        crate::tui_bridge::send_tui_keys_path(path, None, keys).await
    } else {
        crate::tui_bridge::send_tui_keys_named(name, None, keys).await
    } {
        if let Some(error) = response.error {
            anyhow::bail!("{}", error.message);
        }
        return Ok(());
    }

    let snapshot = load_dashboard_snapshot(name, dashboard_socket).await?;
    let socket = tmux_socket_name_for_snapshot(&snapshot, name);
    let target = resolve_dashboard_pane_target(&snapshot)?;
    send_tmux_keys(&socket, &target, None, keys)
}

fn send_explore_active_keys(
    name: Option<&str>,
    snapshot: &serde_json::Value,
    keys: &[String],
) -> anyhow::Result<()> {
    if !matches!(keys, [key] if key.eq_ignore_ascii_case("F1")) {
        anyhow::bail!("The current explorer only supports F1 on the active target");
    }
    let socket = tmux_socket_name_for_snapshot(snapshot, name);
    let session_name = dashboard_session_name(snapshot)?;
    let dashboard_target = resolve_dashboard_pane_target(snapshot)?;
    let active_client = resolve_active_client_target(&socket, &session_name)?
        .ok_or_else(|| anyhow::anyhow!("No active tmux client could be resolved"))?;
    switch_tmux_client_to_target(&socket, &active_client.client_name, &dashboard_target)
}

fn evaluate_snapshot_oracle(
    snapshot: &serde_json::Value,
    oracle: &ExploreOracleCatalog,
) -> Vec<ExploreFailure> {
    let mut failures = Vec::new();

    let target_ids = snapshot
        .pointer("/dashboard/targets")
        .and_then(|value| value.as_array())
        .map(|targets| {
            targets
                .iter()
                .filter_map(|target| target.get("id").and_then(|value| value.as_str()))
                .collect::<HashSet<_>>()
        })
        .unwrap_or_default();

    if oracle.has_scenario("DS-292")
        && snapshot
            .pointer("/dashboard/active_modal/kind")
            .and_then(|value| value.as_str())
            == Some("agent_selector")
        && snapshot
            .pointer("/dashboard/active_modal/options")
            .and_then(|value| value.as_array())
            .is_none_or(Vec::is_empty)
    {
        failures.push(ExploreFailure::from_scenarios(
            "agent_selector_missing_options",
            "Agent Selection modal was open but did not expose any options",
            oracle.scenario_refs(&["DS-292"]),
        ));
    }

    if let Some(tasks) =
        snapshot.pointer("/dashboard/visible_tasks").and_then(|value| value.as_array())
    {
        for task in tasks {
            let Some(target_id) = task.get("target_id").and_then(|value| value.as_str()) else {
                continue;
            };
            if !target_ids.contains(target_id)
                && (oracle.has_scenario("DS-105") || oracle.has_scenario("DS-110"))
            {
                failures.push(ExploreFailure::from_scenarios(
                    "missing_task_card_target",
                    format!(
                        "Visible task {} referenced missing target_id `{}`",
                        task.get("task_id").and_then(|value| value.as_str()).unwrap_or("<unknown>"),
                        target_id
                    ),
                    oracle.scenario_refs(&["DS-105", "DS-110"]),
                ));
            }
        }
    }

    failures
}

fn draft_arena_opponent(snapshot: &serde_json::Value) -> Option<String> {
    selected_draft_snapshot(snapshot)
        .and_then(|draft| draft.get("arena_opponent").and_then(|value| value.as_str()))
        .map(str::to_string)
}

fn evaluate_transition_invariants(
    action: &ExploreAction,
    before_signature: &ExploreStateSignature,
    after_signature: &ExploreStateSignature,
    before_snapshot: &serde_json::Value,
    after_snapshot: &serde_json::Value,
    oracle: &ExploreOracleCatalog,
) -> Vec<ExploreFailure> {
    let mut failures = Vec::new();

    match action {
        ExploreAction::ClickTarget {
            selector: ExploreClickSelector::TaskCard { task_id },
            ..
        } if oracle.has_scenario("DS-105") || oracle.has_scenario("DS-110") => {
            let focused_task_id = after_snapshot
                .pointer("/dashboard/focus/task_id")
                .and_then(|value| value.as_str());
            if after_signature.focus_kind != "task_card"
                || focused_task_id != Some(task_id.as_str())
            {
                failures.push(ExploreFailure::from_scenarios(
                    "transition_task_card_focus_mismatch",
                    format!(
                        "Selecting task card {} did not focus that task card in inspect output",
                        short_identifier(task_id)
                    ),
                    oracle.scenario_refs(&["DS-105", "DS-110"]),
                ));
            }
        }
        ExploreAction::ClickTarget {
            selector: ExploreClickSelector::TaskAction { action, .. },
            ..
        } if action == "info" && oracle.has_scenario("DS-281") => {
            if after_signature.modal_kind.as_deref() != Some("task_info") {
                failures.push(ExploreFailure::from_scenarios(
                    "transition_task_info_not_opened",
                    "Task Info action did not open the Task Info modal",
                    oracle.scenario_refs(&["DS-281"]),
                ));
            }
        }
        ExploreAction::DashboardKeys { id, .. }
            if id == "dashboard:Escape"
                && before_signature.modal_kind.as_deref() == Some("task_info")
                && oracle.has_scenario("DS-281") =>
        {
            if after_signature.modal_kind.is_some() {
                failures.push(ExploreFailure::from_scenarios(
                    "transition_escape_task_info_stuck",
                    "Escape did not close the Task Info modal",
                    oracle.scenario_refs(&["DS-281"]),
                ));
            }
        }
        ExploreAction::ClickTarget {
            selector: ExploreClickSelector::DraftAction { action },
            ..
        } if action == "agent"
            && before_signature.modal_kind.is_none()
            && oracle.has_scenario("DS-292") =>
        {
            if after_signature.modal_kind.as_deref() != Some("agent_selector") {
                failures.push(ExploreFailure::from_scenarios(
                    "transition_agent_selector_not_opened",
                    "Primary agent selection did not open the Agent Selection modal",
                    oracle.scenario_refs(&["DS-292"]),
                ));
            }
        }
        ExploreAction::ClickTarget {
            selector: ExploreClickSelector::DraftAction { action },
            ..
        } if action == "opponent-agent"
            && before_signature.modal_kind.is_none()
            && oracle.has_scenario("DS-286") =>
        {
            if after_signature.modal_kind.as_deref() != Some("agent_selector") {
                failures.push(ExploreFailure::from_scenarios(
                    "transition_opponent_selector_not_opened",
                    "Opponent selection did not open the Agent Selection modal",
                    oracle.scenario_refs(&["DS-286"]),
                ));
            }
        }
        ExploreAction::ClickTarget {
            selector: ExploreClickSelector::ModalButton { modal_kind, action },
            ..
        } if modal_kind == "launch_options"
            && action == "accept"
            && (oracle.has_scenario("DS-260") || oracle.has_scenario("DS-281")) =>
        {
            if after_signature.modal_kind.as_deref() == Some("launch_options")
                && after_signature.status_class.as_deref() != Some("error")
            {
                failures.push(ExploreFailure::from_scenarios(
                    "transition_launch_options_accept_stuck",
                    "Accept on Launch Options left the modal open without surfacing a validation error",
                    oracle.scenario_refs(&["DS-260", "DS-281"]),
                ));
            }
        }
        ExploreAction::ClickTarget {
            selector:
                ExploreClickSelector::ModalEntry {
                    modal_kind,
                    entry_kind,
                    ..
                },
            ..
        } if modal_kind.as_deref() == Some("agent_selector")
            && entry_kind == "option"
            && before_snapshot
                .pointer("/dashboard/focus/element")
                .and_then(|value| value.as_str())
                == Some("ArenaOpponentModelSelector")
            && oracle.has_scenario("DS-286") =>
        {
            let before_opponent = draft_arena_opponent(before_snapshot);
            let after_opponent = draft_arena_opponent(after_snapshot);
            let status_text = dashboard_status_text(after_snapshot).unwrap_or_default();
            if before_opponent == after_opponent
                && status_text.contains("Arena opponent must be a different provider")
            {
                failures.push(ExploreFailure::from_scenarios(
                    "transition_arena_opponent_visible_option_rejected",
                    "Arena opponent picker exposed an option that the draft then rejected as same-provider",
                    oracle.scenario_refs(&["DS-286"]),
                ));
            }
        }
        _ => {}
    }

    failures
}

fn extract_interesting_signals(
    snapshot: &serde_json::Value,
    before_fingerprint: Option<&str>,
    after_fingerprint: Option<&str>,
) -> Vec<String> {
    let mut notes = Vec::new();
    if let (Some(before), Some(after)) = (before_fingerprint, after_fingerprint) {
        if before == after {
            notes.push("state_unchanged".to_string());
        }
    }

    if let Some(error_message) = snapshot
        .pointer("/dashboard/status_bar/error_message")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
    {
        notes.push(format!("status_error:{error_message}"));
    }
    if let Some(status_message) = snapshot
        .pointer("/dashboard/status_bar/status_message")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
    {
        let lower = status_message.to_ascii_lowercase();
        if lower.contains("failed")
            || lower.contains("restored")
            || lower.contains("not available")
            || lower.contains("retry")
        {
            notes.push(format!("status_message:{status_message}"));
        }
    }
    notes
}

async fn capture_explore_failure_state(
    captures_dir: &Path,
    step: usize,
    name: Option<&str>,
    dashboard_socket: Option<&Path>,
) -> Vec<String> {
    let mut notes = Vec::new();
    let snapshot = match load_dashboard_snapshot(name, dashboard_socket).await {
        Ok(snapshot) => snapshot,
        Err(err) => {
            notes.push(format!("capture_error:dashboard_snapshot:{err:#}"));
            return notes;
        }
    };
    let socket = tmux_socket_name_for_snapshot(&snapshot, name);

    match resolve_dashboard_pane_target(&snapshot)
        .and_then(|target| capture_tmux_pane(&socket, &target, &CaptureFormat::Plain))
    {
        Ok(capture) => {
            let path = captures_dir.join(format!("step-{step:04}-dashboard.txt"));
            if std::fs::write(&path, capture.body).is_ok() {
                notes.push(format!("dashboard_capture:{}", path.display()));
            }
        }
        Err(err) => notes.push(format!("capture_error:dashboard:{err:#}")),
    }

    match dashboard_session_name(&snapshot)
        .and_then(|session| resolve_active_pane_target(&socket, &session))
        .and_then(|target| capture_tmux_pane(&socket, &target, &CaptureFormat::Plain))
    {
        Ok(capture) => {
            let path = captures_dir.join(format!("step-{step:04}-active.txt"));
            if std::fs::write(&path, capture.body).is_ok() {
                notes.push(format!("active_capture:{}", path.display()));
            }
        }
        Err(err) => notes.push(format!("capture_error:active:{err:#}")),
    }

    notes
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
                TuiSubcommands::SendKeys(_) => {
                    // send-keys doesn't override any config
                }
                TuiSubcommands::ResetDrafts(_)
                | TuiSubcommands::SetDraftAgents(_)
                | TuiSubcommands::Inspect(_)
                | TuiSubcommands::Click(_)
                | TuiSubcommands::Capture(_)
                | TuiSubcommands::Explore(_) => {
                    // automation helpers don't override any config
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

fn parse_instance_name_arg(value: &str) -> std::result::Result<String, String> {
    validate_instance_name(value)
        .map(|_| value.to_string())
        .map_err(|err| err.to_string())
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
        let instance_name = self.name.clone();
        if let Some(ref instance_name) = instance_name {
            validate_instance_name(instance_name)?;
        }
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
                Self::run_dashboard_with_tmux_runtime_bindings(deps).await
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
            Some(TuiSubcommands::SendKeys(args)) => {
                args.run(instance_name.as_deref(), self.dashboard_socket.as_deref()).await
            }
            Some(TuiSubcommands::ResetDrafts(args)) => {
                args.run(instance_name.as_deref(), self.dashboard_socket.as_deref()).await
            }
            Some(TuiSubcommands::SetDraftAgents(args)) => {
                args.run(instance_name.as_deref(), self.dashboard_socket.as_deref()).await
            }
            Some(TuiSubcommands::Inspect(args)) => {
                args.run(instance_name.as_deref(), self.dashboard_socket.as_deref()).await
            }
            Some(TuiSubcommands::Click(args)) => {
                args.run(instance_name.as_deref(), self.dashboard_socket.as_deref()).await
            }
            Some(TuiSubcommands::Capture(args)) => {
                args.run(instance_name.as_deref(), self.dashboard_socket.as_deref()).await
            }
            Some(TuiSubcommands::Explore(args)) => {
                args.run(instance_name.as_deref(), self.dashboard_socket.as_deref()).await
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
                Self::run_dashboard_with_tmux_runtime_bindings(deps).await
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
                Self::run_dashboard_with_tmux_runtime_bindings(deps).await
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

        // For tmux, auto-attach/switch to the session so the user immediately lands inside the
        // multiplexer environment. This is required for split-view workflows to work since
        // they depend on `current_pane()` and `current_window()`.
        if is_tmux {
            let window_id = "agent-harbor:0".to_string();
            let session_name = window_id.split(':').next().unwrap_or("ah");
            if let Err(err) = Self::install_tmux_truecolor_support(session_name) {
                tracing::warn!(error = %err, "Failed to enable tmux truecolor support");
            }
            if let Err(err) = Self::install_tmux_dashboard_shortcut(session_name, &window_id) {
                tracing::warn!(error = %err, "Failed to install tmux dashboard shortcut");
            }
            if let Err(err) = Self::install_tmux_mouse_pane_navigation_bindings(session_name) {
                tracing::warn!(error = %err, "Failed to install tmux mouse navigation bindings");
            }
            let tmux_target = if window_id.contains(':') {
                window_id.clone()
            } else {
                session_name.to_string()
            };
            tracing::info!(
                multiplexer_id = %multiplexer.id(),
                session_name,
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
                    .wait_with_output()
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
        Self::run_dashboard_with_tmux_runtime_bindings(deps).await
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
            "env -u NO_COLOR {} --fs-snapshots {} tui dashboard",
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

    async fn run_dashboard_with_tmux_runtime_bindings(deps: TuiDependencies) -> Result<()> {
        if let Err(err) = Self::install_tmux_runtime_bindings_for_current_window() {
            tracing::warn!(error = %err, "Failed to install tmux runtime dashboard bindings");
        }
        run_dashboard(deps).await.map_err(|e| anyhow::anyhow!("TUI error: {}", e))
    }

    fn install_tmux_runtime_bindings_for_current_window() -> Result<()> {
        if std::env::var_os("TMUX").is_none() {
            return Ok(());
        }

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
            .output()
        {
            let sessions = String::from_utf8_lossy(&output.stdout);
            for session in sessions.lines() {
                let session = session.trim();
                if session.is_empty() || session == session_name {
                    continue;
                }
                let _ = ah_mux::tmux::tmux_command()
                    .args(["set-option", "-u", "-t", session, "@ah_dashboard_window"])
                    .output();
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
            .output()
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
            .output()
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
                    io_err.kind() == std::io::ErrorKind::PermissionDenied
                        || io_err.raw_os_error() == Some(libc::EPERM)
                        || io_err.raw_os_error() == Some(libc::ENOTTY)
                        || io_err.raw_os_error() == Some(libc::EIO)
                })
            })
            .is_some()
    }

    fn tmux_client_termname() -> Option<String> {
        std::env::var_os("TMUX")?;

        let output = std::process::Command::new("tmux")
            .args(["display-message", "-p", "#{client_termname}"])
            .output()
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
        let output = std::process::Command::new("tmux").arg("-V").output().ok()?;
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
            .output()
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
            .output()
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
        let output = std::process::Command::new(tmux_bin).arg("-V").output().ok()?;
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
        //   - Clicks should switch panes immediately in split agent windows.
        //   - Drags should still enter/use tmux copy-mode for selection.
        //   - Double/triple click should still follow tmux's word/line-selection
        //     behavior.
        //
        // Live arena verification (DS-287) showed that leaving MouseDown1Pane
        // effectively unset in the root table made split-pane clicks inert on fresh
        // tmux servers. So we now install an explicit root-table MouseDown1Pane
        // binding that forwards to mouse-tracking applications and otherwise selects
        // the pane under the mouse. Drag selection still relies on MouseDrag1Pane /
        // MouseDragEnd1Pane below, and DoubleClick1Pane / TripleClick1Pane remain
        // unbound in root so tmux's built-in word/line selection behavior stays
        // available.
        //
        // Previous overrides are explicitly unbound below to clean up stale bindings
        // from earlier runs that persist in the tmux server.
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

        // Remove stale overrides before installing the current contract. unbind-key
        // returns success even if the key was never bound, so these are safe to call
        // unconditionally.
        for key in &["MouseDown1Pane", "DoubleClick1Pane", "TripleClick1Pane"] {
            let status = ah_mux::tmux::tmux_command()
                .args(["unbind-key", "-T", "root", key])
                .status()
                .with_context(|| format!("Failed to unbind tmux {key}"))?;
            if !status.success() {
                anyhow::bail!("tmux unbind-key failed for {key}");
            }
        }

        // Root-table plain click: select the pane under the mouse unless the
        // application explicitly requested mouse events. This restores split-pane
        // click switching while still respecting mouse-aware TUIs.
        let status = ah_mux::tmux::tmux_command()
            .args([
                "bind-key",
                "-T",
                "root",
                "MouseDown1Pane",
                "if-shell",
                "-F",
                "#{mouse_any_flag}",
                "send-keys -M",
                "select-pane -t =",
            ])
            .status()
            .context("Failed to bind tmux MouseDown1Pane in root")?;
        if !status.success() {
            anyhow::bail!("tmux bind-key failed for root MouseDown1Pane");
        }

        // MouseDown1Pane in copy-mode: select the clicked pane and exit copy-mode.
        //
        // tmux's default copy-mode binding for MouseDown1Pane only calls
        // `select-pane`, which leaves copy-mode active after keyboard-initiated
        // selection. Live DS-303 expects a plain click after selection to restore the
        // live pane immediately without requiring Escape/Enter/Space.
        //
        // Once copy-mode is already active we explicitly cancel it on click after
        // selecting the pane under the mouse.
        for table in &["copy-mode", "copy-mode-vi"] {
            let status = ah_mux::tmux::tmux_command()
                .args([
                    "bind-key",
                    "-T",
                    table,
                    "MouseDown1Pane",
                    "select-pane",
                    "\\;",
                    "send-keys",
                    "-X",
                    "cancel",
                ])
                .status()
                .with_context(|| format!("Failed to bind tmux MouseDown1Pane in {table}"))?;
            if !status.success() {
                anyhow::bail!("tmux bind-key failed for MouseDown1Pane in {table}");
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

#[derive(Debug, Clone)]
struct CapturedPane {
    body: String,
    line_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveClientTarget {
    pane_id: String,
    tty_path: Option<PathBuf>,
    activity: u64,
    focused: bool,
    line_idx: usize,
    session_name: String,
    client_name: String,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TmuxPaneGeometry {
    left: u16,
    top: u16,
    width: u16,
    height: u16,
}

#[cfg(test)]
impl TmuxPaneGeometry {
    fn absolute_mouse_cell(self, col: u16, row: u16) -> anyhow::Result<(u16, u16)> {
        if self.width == 0 || self.height == 0 {
            anyhow::bail!("Pane geometry is empty; cannot inject mouse input");
        }

        let clamped_col = col.min(self.width.saturating_sub(1));
        let clamped_row = row.min(self.height.saturating_sub(1));
        Ok((
            self.left.saturating_add(clamped_col).saturating_add(1),
            self.top.saturating_add(clamped_row).saturating_add(1),
        ))
    }
}

fn tmux_socket_name_for_instance(name: Option<&str>) -> String {
    derive_instance_socket(name)
}

fn tmux_command_for_socket(socket: &str) -> Command {
    let mut command = Command::new("tmux");
    command.args(["-L", socket]);
    command
}

fn dashboard_socket_label(name: Option<&str>, dashboard_socket: Option<&Path>) -> String {
    dashboard_socket
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| name.unwrap_or("default").to_string())
}

async fn load_dashboard_snapshot(
    name: Option<&str>,
    dashboard_socket: Option<&Path>,
) -> anyhow::Result<serde_json::Value> {
    load_dashboard_snapshot_with_scope(name, dashboard_socket, "all").await
}

async fn load_dashboard_snapshot_with_scope(
    name: Option<&str>,
    dashboard_socket: Option<&Path>,
    scope: &str,
) -> anyhow::Result<serde_json::Value> {
    let snapshot = if let Some(path) = dashboard_socket {
        crate::tui_bridge::inspect_tui_path(path, scope).await
    } else {
        crate::tui_bridge::inspect_tui_named(name, scope).await
    };
    snapshot.ok_or_else(|| {
        anyhow::anyhow!(
            "No live dashboard control socket is available for '{}'",
            dashboard_socket_label(name, dashboard_socket)
        )
    })
}

fn dashboard_session_name(snapshot: &serde_json::Value) -> anyhow::Result<String> {
    snapshot
        .pointer("/tmux/session_name")
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| anyhow::anyhow!("Dashboard inspect snapshot is missing tmux.session_name"))
}

fn tmux_socket_name_for_snapshot(
    snapshot: &serde_json::Value,
    fallback_name: Option<&str>,
) -> String {
    snapshot
        .pointer("/tmux/socket_name")
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| tmux_socket_name_for_instance(fallback_name))
}

fn resolve_dashboard_pane_target(snapshot: &serde_json::Value) -> anyhow::Result<String> {
    if let Some(pane_id) = snapshot.pointer("/tmux/pane_id").and_then(|value| value.as_str()) {
        if !pane_id.is_empty() {
            return Ok(pane_id.to_string());
        }
    }

    let session_name = dashboard_session_name(snapshot)?;
    let window_index = snapshot
        .pointer("/tmux/window_index")
        .and_then(|value| value.as_u64())
        .ok_or_else(|| {
            anyhow::anyhow!("Dashboard inspect snapshot is missing tmux.window_index")
        })?;

    Ok(format!("{session_name}:{window_index}"))
}

fn select_active_client_target(
    output: &str,
    preferred_session: &str,
) -> Option<ActiveClientTarget> {
    let mut best: Option<ActiveClientTarget> = None;

    for (line_idx, line) in output.lines().enumerate() {
        let fields = line.split('\t').collect::<Vec<_>>();
        if fields.len() < 4 {
            continue;
        }

        let activity = fields[0].trim().parse::<u64>().unwrap_or(0);
        let session_name = fields[1].trim().to_string();
        let pane_id = fields[2].trim();
        if pane_id.is_empty() {
            continue;
        }

        let tty_path = fields[3]
            .split_whitespace()
            .next()
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);

        let client_name = fields.get(4).map(|value| value.trim().to_string()).unwrap_or_default();
        let focused = fields
            .get(5)
            .map(|value| value.split(',').any(|flag| flag.trim() == "focused"))
            .unwrap_or(false);

        let candidate = ActiveClientTarget {
            pane_id: pane_id.to_string(),
            tty_path,
            activity,
            focused,
            line_idx,
            session_name,
            client_name,
        };

        let should_replace = match &best {
            Some(current) => {
                let current_matches = current.session_name == preferred_session;
                let candidate_matches = candidate.session_name == preferred_session;
                candidate_matches && !current_matches
                    || (candidate_matches == current_matches
                        && ((candidate.focused && !current.focused)
                            || (candidate.focused == current.focused
                                && (candidate.activity > current.activity
                                    || (candidate.activity == current.activity
                                        && candidate.line_idx < current.line_idx)))))
            }
            None => true,
        };

        if should_replace {
            best = Some(candidate);
        }
    }

    best
}

fn resolve_active_client_target(
    socket: &str,
    preferred_session: &str,
) -> anyhow::Result<Option<ActiveClientTarget>> {
    let output = tmux_command_for_socket(socket)
        .args([
            "list-clients",
            "-F",
            "#{client_activity}\t#{session_name}\t#{pane_id}\t#{client_tty}\t#{client_name}\t#{client_flags}",
        ])
        .output()
        .context("Failed to list tmux clients while resolving the active pane target")?;

    ensure_tmux_success(&output, "list-clients for active pane target resolution")?;
    Ok(select_active_client_target(
        &String::from_utf8_lossy(&output.stdout),
        preferred_session,
    ))
}

fn resolve_active_pane_target(socket: &str, session_name: &str) -> anyhow::Result<String> {
    if let Some(client) = resolve_active_client_target(socket, session_name)? {
        return Ok(client.pane_id);
    }

    let output = tmux_command_for_socket(socket)
        .args([
            "list-panes",
            "-t",
            session_name,
            "-F",
            "#{pane_active}\t#{pane_id}",
        ])
        .output()
        .with_context(|| format!("Failed to list tmux panes for session '{session_name}'"))?;

    ensure_tmux_success(
        &output,
        &format!("list-panes for tmux session '{session_name}'"),
    )?;

    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut parts = line.splitn(2, '\t');
        let pane_active = parts.next().unwrap_or_default().trim();
        let pane_id = parts.next().unwrap_or_default().trim();
        if pane_active == "1" && !pane_id.is_empty() {
            return Ok(pane_id.to_string());
        }
    }

    anyhow::bail!("No active pane was found in tmux session '{session_name}'");
}

async fn resolve_session_pane_target(socket: &str, session_id: &str) -> anyhow::Result<String> {
    let output = tmux_command_for_socket(socket)
        .args([
            "list-panes",
            "-a",
            "-F",
            "#{pane_id}\t#{pane_dead}\t#{pane_title}\t#{pane_start_command}\t#{@ah_task_id}\t#{@ah_session_id}",
        ])
        .output()
        .context("Failed to enumerate tmux panes while resolving session target")?;

    ensure_tmux_success(&output, "list-panes for session target resolution")?;

    let mut dead_match: Option<String> = None;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let fields = line.split('\t').collect::<Vec<_>>();
        if fields.len() < 6 {
            continue;
        }

        let pane_id = fields[0].trim();
        let pane_dead = fields[1].trim() == "1";
        let tagged_session_id = fields[5].trim();
        if pane_id.is_empty() || tagged_session_id != session_id {
            continue;
        }

        if !pane_dead {
            return Ok(pane_id.to_string());
        }
        if dead_match.is_none() {
            dead_match = Some(pane_id.to_string());
        }
    }

    if let Some(pane_id) = dead_match {
        return Ok(pane_id);
    }

    let db = ah_local_db::Database::open_default().await?;
    let tenant_ctx = ah_local_db::TenantContext::default();
    let session_store = ah_local_db::SessionStore::new(db.pool(), &tenant_ctx);
    let session = session_store
        .get(session_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("Session '{session_id}' was not found"))?;

    if let Some(pane_id) = session
        .pane_left
        .clone()
        .filter(|pane_id| !pane_id.is_empty())
        .or_else(|| session.pane_right.clone().filter(|pane_id| !pane_id.is_empty()))
    {
        return Ok(pane_id);
    }

    if let (Some(mux_session), Some(mux_window)) = (session.mux_session, session.mux_window) {
        return Ok(format!("{mux_session}:{mux_window}"));
    }

    anyhow::bail!("No tmux pane target could be resolved for session '{session_id}'");
}

fn send_tmux_keys(
    socket: &str,
    target: &str,
    literal: Option<&str>,
    keys: &[String],
) -> anyhow::Result<()> {
    let mut command = tmux_command_for_socket(socket);
    command.args(["send-keys", "-t", target]);

    if let Some(text) = literal {
        command.arg("-l");
        command.arg(text);
    } else if matches!(keys, [key] if key.eq_ignore_ascii_case("Shift-Enter")) {
        // tmux does not reliably synthesize Shift-Enter across terminals, but
        // the live dashboard contract uses it as newline insertion inside the
        // active agent prompt.
        command.arg("C-j");
    } else {
        command.args(keys);
    }

    let output = command
        .output()
        .with_context(|| format!("Failed to send tmux keys to target '{target}'"))?;
    ensure_tmux_success(&output, &format!("send-keys to tmux target '{target}'"))
}

fn switch_tmux_client_to_target(
    socket: &str,
    client_name: &str,
    target: &str,
) -> anyhow::Result<()> {
    let mut command = tmux_command_for_socket(socket);
    command.arg("switch-client");

    if !client_name.trim().is_empty() {
        command.args(["-c", client_name]);
    }

    command.args(["-t", target]);

    let output = command.output().with_context(|| {
        format!(
            "Failed to switch tmux client '{}' to target '{}'",
            client_name, target
        )
    })?;
    ensure_tmux_success(&output, &format!("switch-client to tmux target '{target}'"))?;

    let mut refresh = tmux_command_for_socket(socket);
    refresh.arg("refresh-client");
    if !client_name.trim().is_empty() {
        refresh.args(["-t", client_name]);
    }

    let refresh_output = refresh.output().with_context(|| {
        format!(
            "Failed to refresh tmux client '{}' after switching to '{}'",
            client_name, target
        )
    })?;
    ensure_tmux_success(
        &refresh_output,
        &format!("refresh-client after switching to tmux target '{target}'"),
    )
}

fn keys_match_dashboard_shortcut(literal: Option<&str>, keys: &[String]) -> bool {
    literal.is_none() && matches!(keys, [key] if key.eq_ignore_ascii_case("F1"))
}

fn dispatch_tmux_active_pane_click(
    socket: &str,
    target: &str,
    button: MouseButtonArg,
    count: u8,
) -> anyhow::Result<()> {
    if button != MouseButtonArg::Left {
        anyhow::bail!("Synthetic active-pane clicks currently support only the left mouse button");
    }
    if count == 0 || count > 2 {
        anyhow::bail!("Synthetic active-pane clicks support only single and double clicks");
    }

    // Agent panes are owned by tmux once dashboard mouse capture is handed off.
    // For automation, selecting the pane is enough to ensure the dashboard does
    // not receive the click and that subsequent `--target active` operations hit
    // the same pane.
    let output = tmux_command_for_socket(socket)
        .args(["select-pane", "-t", target])
        .output()
        .with_context(|| format!("Failed to select tmux pane '{target}'"))?;
    ensure_tmux_success(&output, &format!("select-pane for tmux target '{target}'"))
}

fn sgr_mouse_button_code(button: MouseButtonArg) -> u8 {
    match button {
        MouseButtonArg::Left => 0,
        MouseButtonArg::Middle => 1,
        MouseButtonArg::Right => 2,
    }
}

#[cfg(test)]
fn build_sgr_mouse_click_bytes(
    button: MouseButtonArg,
    count: u8,
    absolute_col: u16,
    absolute_row: u16,
) -> anyhow::Result<Vec<u8>> {
    if count == 0 || count > 2 {
        anyhow::bail!("Active-pane mouse injection supports only single and double clicks");
    }

    let button_code = sgr_mouse_button_code(button);
    let mut bytes = Vec::new();
    for _ in 0..count {
        bytes.extend_from_slice(
            format!("\x1b[<{};{};{}M", button_code, absolute_col, absolute_row).as_bytes(),
        );
        bytes.extend_from_slice(
            format!("\x1b[<{};{};{}m", button_code, absolute_col, absolute_row).as_bytes(),
        );
    }
    Ok(bytes)
}

fn dispatch_tmux_mouse_click(
    socket: &str,
    target: &str,
    button: MouseButtonArg,
    count: u8,
    absolute_col: u16,
    absolute_row: u16,
) -> anyhow::Result<()> {
    if count == 0 || count > 2 {
        anyhow::bail!("Active-pane mouse injection supports only single and double clicks");
    }

    let button_code = sgr_mouse_button_code(button);
    let press = format!("\x1b[<{};{};{}M", button_code, absolute_col, absolute_row);
    let release = format!("\x1b[<{};{};{}m", button_code, absolute_col, absolute_row);

    for _ in 0..count {
        for literal in [&press, &release] {
            let output = tmux_command_for_socket(socket)
                .args(["send-keys", "-t", target, "-l", literal])
                .output()
                .with_context(|| {
                    format!("Failed to inject mouse input into tmux target '{target}'")
                })?;
            ensure_tmux_success(
                &output,
                &format!("send-keys mouse input to tmux target '{target}'"),
            )?;
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    Ok(())
}

fn capture_tmux_pane(
    socket: &str,
    target: &str,
    format: &CaptureFormat,
) -> anyhow::Result<CapturedPane> {
    let mut command = tmux_command_for_socket(socket);
    command.args(["capture-pane", "-t", target, "-p"]);
    if matches!(format, CaptureFormat::Ansi) {
        command.arg("-e");
    }

    let output = command
        .output()
        .with_context(|| format!("Failed to capture tmux pane '{target}'"))?;
    ensure_tmux_success(&output, &format!("capture-pane for tmux target '{target}'"))?;

    let captured_text = String::from_utf8_lossy(&output.stdout).into_owned();
    let line_count = captured_text.lines().count();

    let body = match format {
        CaptureFormat::Plain | CaptureFormat::Ansi => captured_text,
        CaptureFormat::Json => {
            let lines = captured_text.lines().map(str::to_string).collect::<Vec<_>>();
            serde_json::to_string_pretty(&serde_json::json!({
                "text": captured_text,
                "lines": lines,
            }))?
        }
    };

    Ok(CapturedPane { body, line_count })
}

#[allow(clippy::disallowed_methods)] // CLI helper prints to stdout
fn emit_send_keys_result(
    json: bool,
    value: serde_json::Value,
    message: &str,
) -> anyhow::Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        println!("{message}");
    }
    Ok(())
}

fn ensure_tmux_success(output: &std::process::Output, action: &str) -> anyhow::Result<()> {
    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if stderr.is_empty() {
        anyhow::bail!("tmux {action} failed");
    }
    anyhow::bail!("tmux {action} failed: {stderr}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::RepositoriesEnumerator;
    use ah_local_db::connection::Database;
    use std::sync::{Mutex, OnceLock};

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    /// Tests CLI parsing for `ah tui send-keys --session-id <id> <keys...>`.
    #[test]
    fn test_send_keys_cli_parsing() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from([
            "ah",
            "tui",
            "send-keys",
            "--session-id",
            "sess-abc",
            "Hello",
            "Enter",
        ])
        .unwrap();
        match cli.command {
            crate::Commands::Tui(tui_args) => match tui_args.subcommand {
                Some(TuiSubcommands::SendKeys(args)) => {
                    assert_eq!(args.session_id.as_deref(), Some("sess-abc"));
                    assert_eq!(args.target, None);
                    assert_eq!(args.literal, None);
                    assert_eq!(args.keys, vec!["Hello", "Enter"]);
                    assert!(!args.json);
                }
                _ => panic!("Expected SendKeys subcommand, got different variant"),
            },
            _ => panic!("Expected Tui command, got different variant"),
        }
    }

    /// Tests CLI parsing for `ah tui send-keys --session-id <id> --json C-c`.
    #[test]
    fn test_send_keys_cli_parsing_json_mode() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from([
            "ah",
            "tui",
            "send-keys",
            "--session-id",
            "sess-abc",
            "--json",
            "C-c",
        ])
        .unwrap();
        match cli.command {
            crate::Commands::Tui(tui_args) => match tui_args.subcommand {
                Some(TuiSubcommands::SendKeys(args)) => {
                    assert_eq!(args.session_id.as_deref(), Some("sess-abc"));
                    assert_eq!(args.target, None);
                    assert_eq!(args.literal, None);
                    assert_eq!(args.keys, vec!["C-c"]);
                    assert!(args.json);
                }
                _ => panic!("Expected SendKeys subcommand, got different variant"),
            },
            _ => panic!("Expected Tui command, got different variant"),
        }
    }

    /// Tests CLI parsing for `ah tui --name qa send-keys --target dashboard --literal`.
    #[test]
    fn test_send_keys_cli_parsing_dashboard_literal_target() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from([
            "ah",
            "tui",
            "--name",
            "qa",
            "send-keys",
            "--target",
            "dashboard",
            "--literal",
            "new task",
        ])
        .unwrap();
        match cli.command {
            crate::Commands::Tui(tui_args) => {
                assert_eq!(tui_args.name.as_deref(), Some("qa"));
                match tui_args.subcommand {
                    Some(TuiSubcommands::SendKeys(args)) => {
                        assert_eq!(args.session_id, None);
                        assert_eq!(args.target, Some(LiveTarget::Dashboard));
                        assert_eq!(args.literal.as_deref(), Some("new task"));
                        assert!(args.keys.is_empty());
                    }
                    _ => panic!("Expected SendKeys subcommand, got different variant"),
                }
            }
            _ => panic!("Expected Tui command, got different variant"),
        }
    }

    #[test]
    fn test_send_keys_cli_parsing_dashboard_replace_mode() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from([
            "ah",
            "tui",
            "send-keys",
            "--target",
            "dashboard",
            "--literal",
            "replace me",
            "--replace",
            "--draft-index",
            "2",
        ])
        .unwrap();
        match cli.command {
            crate::Commands::Tui(tui_args) => match tui_args.subcommand {
                Some(TuiSubcommands::SendKeys(args)) => {
                    assert_eq!(args.session_id, None);
                    assert_eq!(args.target, Some(LiveTarget::Dashboard));
                    assert_eq!(args.literal.as_deref(), Some("replace me"));
                    assert!(args.replace);
                    assert_eq!(args.draft_index, 2);
                    assert!(args.keys.is_empty());
                }
                _ => panic!("Expected SendKeys subcommand, got different variant"),
            },
            _ => panic!("Expected Tui command, got different variant"),
        }
    }

    #[test]
    fn test_reset_drafts_cli_parsing() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from([
            "ah",
            "tui",
            "--name",
            "qa-dev-loop",
            "reset-drafts",
            "--keep",
            "2",
            "--clear",
            "--json",
        ])
        .unwrap();
        match cli.command {
            crate::Commands::Tui(tui_args) => {
                assert_eq!(tui_args.name.as_deref(), Some("qa-dev-loop"));
                match tui_args.subcommand {
                    Some(TuiSubcommands::ResetDrafts(args)) => {
                        assert_eq!(args.keep, 2);
                        assert!(args.clear);
                        assert!(args.json);
                    }
                    _ => panic!("Expected ResetDrafts subcommand, got different variant"),
                }
            }
            _ => panic!("Expected Tui command, got different variant"),
        }
    }

    #[test]
    fn test_set_draft_agents_cli_parsing() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from([
            "ah",
            "tui",
            "--name",
            "qa-dev-loop",
            "set-draft-agents",
            "--draft-index",
            "1",
            "--agent",
            "GPT-5.2 Codex (medium)",
            "--agent",
            "Claude Opus 4.6",
            "--json",
        ])
        .unwrap();
        match cli.command {
            crate::Commands::Tui(tui_args) => {
                assert_eq!(tui_args.name.as_deref(), Some("qa-dev-loop"));
                match tui_args.subcommand {
                    Some(TuiSubcommands::SetDraftAgents(args)) => {
                        assert_eq!(args.draft_index, 1);
                        assert_eq!(
                            args.agents,
                            vec![
                                "GPT-5.2 Codex (medium)".to_string(),
                                "Claude Opus 4.6".to_string()
                            ]
                        );
                        assert!(args.json);
                    }
                    _ => panic!("Expected SetDraftAgents subcommand, got different variant"),
                }
            }
            _ => panic!("Expected Tui command, got different variant"),
        }
    }

    #[test]
    fn select_active_client_target_prefers_matching_session_over_newer_other_session() {
        let output = "\
12\tagent-harbor-qa\t%0\t/dev/pts/1\tclient-1\n\
42\tah:1\t%2\t/dev/pts/2\tclient-2\n\
18\tagent-harbor-qa\t%1\t/dev/pts/3\tclient-3\n";

        let selected =
            select_active_client_target(output, "agent-harbor-qa").expect("selected client");
        assert_eq!(selected.pane_id, "%1");
        assert_eq!(selected.client_name, "client-3");
        assert_eq!(
            selected.tty_path.as_deref(),
            Some(std::path::Path::new("/dev/pts/3"))
        );
    }

    #[test]
    fn select_active_client_target_ignores_clients_without_panes() {
        let output = "\
99\tagent-harbor-qa\t\t/dev/pts/1\tclient-a\n\
42\tagent-harbor-qa\t%3\t/dev/pts/2\tclient-b\n";

        let selected =
            select_active_client_target(output, "agent-harbor-qa").expect("selected client");
        assert_eq!(selected.pane_id, "%3");
        assert_eq!(selected.client_name, "client-b");
        assert_eq!(
            selected.tty_path.as_deref(),
            Some(std::path::Path::new("/dev/pts/2"))
        );
    }

    #[test]
    fn select_active_client_target_prefers_focused_matching_client() {
        let output = "\
88\tagent-harbor-qa\t%0\t/dev/pts/1\tclient-a\tattached,UTF-8\n\
12\tagent-harbor-qa\t%3\t/dev/pts/2\tclient-b\tattached,focused,UTF-8\n";

        let selected =
            select_active_client_target(output, "agent-harbor-qa").expect("selected client");
        assert_eq!(selected.pane_id, "%3");
        assert_eq!(selected.client_name, "client-b");
        assert!(selected.focused);
        assert_eq!(
            selected.tty_path.as_deref(),
            Some(std::path::Path::new("/dev/pts/2"))
        );
    }

    #[test]
    fn switch_tmux_client_to_target_uses_explicit_client_name() {
        let _env_guard = env_lock().lock().expect("env lock");
        let (fake_tmux_dir, fake_tmux_log, _path_guard, _fake_log_guard) = setup_fake_tmux();

        let result = switch_tmux_client_to_target("qa-dev-loop", "client-7", "qa:0");
        assert!(
            result.is_ok(),
            "expected switch-client to succeed: {result:?}"
        );

        let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
        let log_size = std::fs::metadata(&fake_tmux_log).map(|meta| meta.len()).unwrap_or(0);
        let log_hint = format!("{} ({} bytes)", fake_tmux_log.display(), log_size);

        assert!(
            tmux_log.contains("-L qa-dev-loop switch-client -c client-7 -t qa:0"),
            "expected switch-client to use the explicit active client (log: {log_hint})"
        );

        let _ = std::fs::remove_dir_all(&fake_tmux_dir);
    }

    #[test]
    fn send_tmux_keys_maps_shift_enter_to_ctrl_j() {
        let _env_guard = env_lock().lock().expect("env lock");
        let (fake_tmux_dir, fake_tmux_log, _path_guard, _fake_log_guard) = setup_fake_tmux();

        let result = send_tmux_keys("qa-dev-loop", "%42", None, &[String::from("Shift-Enter")]);
        assert!(
            result.is_ok(),
            "expected send_tmux_keys to succeed: {result:?}"
        );

        let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
        let log_size = std::fs::metadata(&fake_tmux_log).map(|meta| meta.len()).unwrap_or(0);
        let log_hint = format!("{} ({} bytes)", fake_tmux_log.display(), log_size);

        assert!(
            tmux_log.contains("-L qa-dev-loop send-keys -t %42 C-j"),
            "expected Shift-Enter to map to C-j for tmux send-keys (log: {log_hint})"
        );

        let _ = std::fs::remove_dir_all(&fake_tmux_dir);
    }

    #[test]
    fn resolve_active_click_route_prefers_tty_mouse_when_dashboard_has_coords() {
        assert_eq!(
            resolve_active_click_route("%0", "%0", true),
            ActiveClickRoute::TtyMouse
        );
        assert_eq!(
            resolve_active_click_route("%7", "%0", false),
            ActiveClickRoute::TmuxSynthetic
        );
        assert_eq!(
            resolve_active_click_route("%0", "%0", false),
            ActiveClickRoute::DashboardControlSocket
        );
    }

    /// Tests CLI parsing for `ah tui inspect --scope all --json`.
    #[test]
    fn test_inspect_cli_parsing() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from(["ah", "tui", "inspect", "--scope", "all", "--json"])
            .unwrap();
        match cli.command {
            crate::Commands::Tui(tui_args) => match tui_args.subcommand {
                Some(TuiSubcommands::Inspect(args)) => {
                    assert_eq!(args.scope, InspectScope::All);
                    assert!(args.json);
                }
                _ => panic!("Expected Inspect subcommand, got different variant"),
            },
            _ => panic!("Expected Tui command, got different variant"),
        }
    }

    #[test]
    fn test_inspect_cli_parsing_with_dashboard_socket() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from([
            "ah",
            "tui",
            "--dashboard-socket",
            "/tmp/ah.sock",
            "--name",
            "wrong",
            "inspect",
            "--scope",
            "all",
            "--json",
        ])
        .unwrap();
        match cli.command {
            crate::Commands::Tui(tui_args) => {
                assert_eq!(
                    tui_args.dashboard_socket.as_deref(),
                    Some(std::path::Path::new("/tmp/ah.sock"))
                );
                assert_eq!(tui_args.name.as_deref(), Some("wrong"));
                match tui_args.subcommand {
                    Some(TuiSubcommands::Inspect(args)) => {
                        assert_eq!(args.scope, InspectScope::All);
                        assert!(args.json);
                    }
                    _ => panic!("Expected Inspect subcommand, got different variant"),
                }
            }
            _ => panic!("Expected Tui command, got different variant"),
        }
    }

    /// Tests CLI parsing for `ah tui click --target dashboard --target-id ...`.
    #[test]
    fn test_click_cli_parsing() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from([
            "ah",
            "tui",
            "click",
            "--target",
            "dashboard",
            "--target-id",
            "draft-action:go",
            "--count",
            "2",
        ])
        .unwrap();
        match cli.command {
            crate::Commands::Tui(tui_args) => match tui_args.subcommand {
                Some(TuiSubcommands::Click(args)) => {
                    assert_eq!(args.target, LiveTarget::Dashboard);
                    assert_eq!(args.target_id.as_deref(), Some("draft-action:go"));
                    assert_eq!(args.col, None);
                    assert_eq!(args.row, None);
                    assert_eq!(args.button, MouseButtonArg::Left);
                    assert_eq!(args.count, 2);
                }
                _ => panic!("Expected Click subcommand, got different variant"),
            },
            _ => panic!("Expected Tui command, got different variant"),
        }
    }

    /// Tests CLI parsing for `ah tui capture --target session --session-id ... --format ansi`.
    #[test]
    fn test_capture_cli_parsing() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from([
            "ah",
            "tui",
            "capture",
            "--target",
            "session",
            "--session-id",
            "sess-abc",
            "--format",
            "ansi",
            "--json",
        ])
        .unwrap();
        match cli.command {
            crate::Commands::Tui(tui_args) => match tui_args.subcommand {
                Some(TuiSubcommands::Capture(args)) => {
                    assert_eq!(args.target, CaptureTarget::Session);
                    assert_eq!(args.session_id.as_deref(), Some("sess-abc"));
                    assert_eq!(args.format, CaptureFormat::Ansi);
                    assert!(args.json);
                }
                _ => panic!("Expected Capture subcommand, got different variant"),
            },
            _ => panic!("Expected Tui command, got different variant"),
        }
    }

    #[test]
    fn test_explore_cli_parsing_random_policy() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from([
            "ah",
            "tui",
            "--name",
            "checkcheck16",
            "explore",
            "--seed",
            "42",
            "--steps",
            "25",
            "--allow-launches",
            "--json",
        ])
        .unwrap();
        match cli.command {
            crate::Commands::Tui(tui_args) => {
                assert_eq!(tui_args.name.as_deref(), Some("checkcheck16"));
                match tui_args.subcommand {
                    Some(TuiSubcommands::Explore(args)) => {
                        assert_eq!(args.policy, ExplorePolicyKind::Random);
                        assert_eq!(args.seed, Some(42));
                        assert_eq!(args.steps, 25);
                        assert!(args.allow_launches);
                        assert!(args.json);
                    }
                    _ => panic!("Expected Explore subcommand, got different variant"),
                }
            }
            _ => panic!("Expected Tui command, got different variant"),
        }
    }

    #[test]
    fn test_explore_cli_parsing_llm_command_policy() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from([
            "ah",
            "tui",
            "explore",
            "--policy",
            "llm-command",
            "--llm-command",
            "codex exec --json -",
            "--history-window",
            "12",
        ])
        .unwrap();
        match cli.command {
            crate::Commands::Tui(tui_args) => match tui_args.subcommand {
                Some(TuiSubcommands::Explore(args)) => {
                    assert_eq!(args.policy, ExplorePolicyKind::LlmCommand);
                    assert_eq!(args.llm_command.as_deref(), Some("codex exec --json -"));
                    assert_eq!(args.history_window, 12);
                }
                _ => panic!("Expected Explore subcommand, got different variant"),
            },
            _ => panic!("Expected Tui command, got different variant"),
        }
    }

    #[test]
    fn test_explore_cli_parsing_mixed_policy() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from([
            "ah",
            "tui",
            "explore",
            "--policy",
            "mixed",
            "--llm-command",
            "codex exec --json -",
            "--episode-length",
            "12",
        ])
        .unwrap();
        match cli.command {
            crate::Commands::Tui(tui_args) => match tui_args.subcommand {
                Some(TuiSubcommands::Explore(args)) => {
                    assert_eq!(args.policy, ExplorePolicyKind::Mixed);
                    assert_eq!(args.llm_command.as_deref(), Some("codex exec --json -"));
                    assert_eq!(args.episode_length, 12);
                }
                _ => panic!("Expected Explore subcommand, got different variant"),
            },
            _ => panic!("Expected Tui command, got different variant"),
        }
    }

    #[test]
    fn enumerate_explore_actions_blocks_go_without_allow_launches() {
        let snapshot = sample_explorer_snapshot();
        let prompts = vec![ExplorePromptTemplate {
            id: "quick".to_string(),
            text: "Reply ONLY READY.".to_string(),
        }];

        let blocked = enumerate_explore_actions(&snapshot, &prompts, false, 4, false);
        assert!(
            blocked.iter().all(|action| action.id() != "click:draft-action:go"),
            "GO should be filtered without --allow-launches"
        );
        assert!(
            blocked
                .iter()
                .any(|action| matches!(action, ExploreAction::ReplaceDraftText { .. })),
            "draft replacement should remain available"
        );

        let allowed = enumerate_explore_actions(&snapshot, &prompts, true, 4, false);
        assert!(
            allowed.iter().any(|action| action.id() == "click:draft-action:go"),
            "GO should be present when launches are allowed"
        );
    }

    #[test]
    fn enumerate_explore_actions_hides_background_click_targets_while_modal_is_open() {
        let snapshot = serde_json::json!({
            "dashboard": {
                "focus": {"kind": "task_card", "task_id": "abc12345", "task_index": 0},
                "drafts": [{
                    "description": "Reply ONLY OK.",
                }],
                "targets": [
                    {"id": "draft-action:agent"},
                    {"id": "task-card:abc12345"},
                    {"id": "modal-button:task_info:cancel"}
                ],
                "active_modal": {
                    "kind": "task_info",
                    "title": "Task Info",
                    "options": []
                },
                "visible_tasks": [{
                    "task_id": "abc12345",
                    "target_id": "task-card:abc12345",
                    "status": "running"
                }]
            }
        });

        let actions = enumerate_explore_actions(&snapshot, &[], true, 4, false);
        assert!(
            actions.iter().all(|action| {
                action.id() != "click:draft-action:agent"
                    && action.id() != "click:task-card:abc12345"
            }),
            "background draft/task clicks should be suppressed while a modal is open"
        );
        assert!(
            actions
                .iter()
                .any(|action| action.id() == "click:modal-button:task_info:cancel"),
            "modal controls should remain available"
        );
    }

    #[test]
    fn enumerate_explore_actions_only_offers_active_f1_when_an_active_client_exists() {
        let snapshot = sample_explorer_snapshot();

        let without_active = enumerate_explore_actions(&snapshot, &[], true, 4, false);
        assert!(
            without_active.iter().all(|action| action.id() != "active:F1"),
            "synthetic F1 should stay hidden when no active client is available"
        );

        let with_active = enumerate_explore_actions(&snapshot, &[], true, 4, true);
        assert!(
            with_active.iter().any(|action| action.id() == "active:F1"),
            "synthetic F1 should remain available when an active client exists"
        );
    }

    #[test]
    fn compute_state_signature_extracts_fields() {
        let signature = compute_state_signature(&sample_explorer_snapshot());
        assert_eq!(signature.focus_kind, "draft_task");
        assert_eq!(signature.focus_element.as_deref(), Some("TaskDescription"));
        assert_eq!(signature.modal_kind, None);
        assert_eq!(signature.visible_task_count, 1);
        assert_eq!(signature.task_statuses, vec!["running".to_string()]);
        assert!(
            signature.selected_task_actions.is_empty(),
            "draft-focused snapshot should not report selected task actions"
        );
        assert!(signature.draft_filled);
        assert!(!signature.arena_enabled);
        assert_eq!(signature.sandbox_profile.as_deref(), Some("local"));
        assert_eq!(signature.working_copy_mode.as_deref(), Some("in-place"));
        assert_eq!(signature.fs_snapshots.as_deref(), Some("auto"));
        assert_eq!(signature.provider_families, vec!["openai".to_string()]);
        assert_eq!(signature.status_class.as_deref(), Some("info"));
    }

    #[test]
    fn coverage_map_novelty_decreases_with_visits() {
        let signature = compute_state_signature(&sample_explorer_snapshot());
        let mut coverage = ExploreCoverageMap::default();
        assert_eq!(coverage.novelty_bonus(&signature, "dashboard:Enter"), 1.0);
        coverage.record_transition(&signature, "dashboard:Enter", &signature);
        assert!(coverage.novelty_bonus(&signature, "dashboard:Enter") < 1.0);
        coverage.record_transition(&signature, "dashboard:Enter", &signature);
        assert!(
            coverage.novelty_bonus(&signature, "dashboard:Enter")
                < coverage.novelty_bonus(&signature, "dashboard:Escape")
        );
    }

    #[test]
    fn coverage_summary_counts_destination_aware_transitions() {
        let before = compute_state_signature(&sample_explorer_snapshot());
        let mut launch_options = before.clone();
        launch_options.modal_kind = Some("launch_options".to_string());
        let mut agent_selector = before.clone();
        agent_selector.modal_kind = Some("agent_selector".to_string());

        let mut coverage = ExploreCoverageMap::default();
        coverage.record_transition(&before, "click:draft-action:advanced", &launch_options);
        coverage.record_transition(&before, "click:draft-action:advanced", &launch_options);
        coverage.record_transition(&before, "click:draft-action:advanced", &agent_selector);

        let summary = coverage.summary();
        assert_eq!(summary.distinct_transitions, 2);
        assert_eq!(
            coverage.transition_count(&before, "click:draft-action:advanced"),
            3
        );
    }

    #[test]
    fn coverage_map_penalizes_semantic_self_loops() {
        let before = compute_state_signature(&sample_explorer_snapshot());
        let mut progressed = before.clone();
        progressed.modal_kind = Some("launch_options".to_string());

        let mut coverage = ExploreCoverageMap::default();
        assert_eq!(coverage.no_progress_penalty(&before, "dashboard:Tab"), 1.0);
        coverage.record_transition(&before, "dashboard:Tab", &before);
        coverage.record_transition(&before, "dashboard:Tab", &before);
        coverage.record_transition(&before, "dashboard:Enter", &progressed);

        assert!(
            coverage.no_progress_penalty(&before, "dashboard:Tab")
                < coverage.no_progress_penalty(&before, "dashboard:Enter"),
            "actions that repeatedly preserve the same semantic state should lose weight"
        );
    }

    #[test]
    fn load_explore_oracle_catalog_filters_frozen_pack_against_current_skips() {
        let oracle = load_explore_oracle_catalog().expect("repo specs should load");
        assert!(oracle.has_scenario("DS-278"));
        assert!(oracle.has_scenario("DS-281"));
        assert!(!oracle.has_scenario("DS-109"));
        assert!(!oracle.has_scenario("DS-304"));
    }

    #[test]
    fn evaluate_snapshot_oracle_allows_modal_ids_shared_with_dashboard_targets() {
        let snapshot = serde_json::json!({
            "dashboard": {
                "targets": [
                    {"id": "draft-action:advanced"},
                    {"id": "modal-option:agent_selector:0"},
                    {"id": "modal-group:agent_selector:1"}
                ],
                "active_modal": {
                    "kind": "agent_selector",
                    "option_count": 2,
                    "options": [
                        {"id": "modal-option:agent_selector:0", "kind": "option", "text": "GPT-5.4 Mini"},
                        {"id": "modal-group:agent_selector:1", "kind": "group", "text": "▾ Codex"}
                    ]
                },
                "visible_tasks": []
            }
        });
        let oracle = sample_explore_oracle_catalog();

        let failures = evaluate_snapshot_oracle(&snapshot, &oracle);
        assert!(
            failures.is_empty(),
            "spec-backed oracle should not treat duplicated inspect surfaces as product failures"
        );
    }

    #[test]
    fn evaluate_snapshot_oracle_flags_missing_task_card_target_with_scenario_refs() {
        let snapshot = serde_json::json!({
            "dashboard": {
                "targets": [
                    {"id": "draft-action:advanced"}
                ],
                "active_modal": null,
                "visible_tasks": [{
                    "task_id": "abc12345",
                    "target_id": "task-card:abc12345"
                }]
            }
        });
        let oracle = sample_explore_oracle_catalog();

        let failures = evaluate_snapshot_oracle(&snapshot, &oracle);
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].code, "missing_task_card_target");
        assert_eq!(
            failures[0].scenarios,
            vec![
                ExploreScenarioReference {
                    id: "DS-105".to_string(),
                    description: "Open task window from dashboard and return with F1.".to_string(),
                },
                ExploreScenarioReference {
                    id: "DS-110".to_string(),
                    description: "Allowed task-card buttons stay clickable.".to_string(),
                }
            ]
        );
    }

    #[test]
    fn enumerate_explore_actions_skips_modal_options_without_click_targets() {
        let snapshot = serde_json::json!({
            "dashboard": {
                "drafts": [{
                    "description": "Reply ONLY OK.",
                }],
                "targets": [
                    {"id": "draft-action:repository"}
                ],
                "active_modal": {
                    "kind": "repository_selector",
                    "option_count": 2,
                    "options": [
                        {"id": "modal-option:repository_selector:10:path-a", "kind": "option", "text": "/tmp/path-a"},
                        {"id": "modal-option:repository_selector:11:path-b", "kind": "option", "text": "/tmp/path-b"}
                    ]
                },
                "visible_tasks": []
            }
        });

        let actions = enumerate_explore_actions(&snapshot, &[], true, 4, false);
        assert!(
            actions
                .iter()
                .all(|action| !action.id().starts_with("click:modal-option:repository_selector:")),
            "modal options without corresponding dashboard targets should not become click actions"
        );
    }

    #[test]
    fn resolve_click_target_id_uses_live_modal_entry_text() {
        let snapshot = serde_json::json!({
            "dashboard": {
                "targets": [
                    {"id": "draft-action:opponent-agent"},
                    {"id": "modal-option:agent_selector:22:google-gemini-gemini-2-5-pro"}
                ],
                "active_modal": {
                    "kind": "agent_selector",
                    "options": [
                        {
                            "id": "modal-option:agent_selector:22:google-gemini-gemini-2-5-pro",
                            "kind": "option",
                            "text": "Google Gemini gemini-2.5-pro"
                        }
                    ]
                }
            }
        });
        let selector = ExploreClickSelector::ModalEntry {
            modal_kind: Some("agent_selector".to_string()),
            entry_kind: "option".to_string(),
            text: "Google Gemini gemini-2.5-pro".to_string(),
            occurrence: 0,
        };

        assert_eq!(
            resolve_click_target_id(&selector, &snapshot).expect("selector should resolve"),
            "modal-option:agent_selector:22:google-gemini-gemini-2-5-pro"
        );
    }

    #[test]
    fn resolve_click_target_id_falls_back_to_modal_target_slug() {
        let snapshot = serde_json::json!({
            "dashboard": {
                "targets": [
                    {"id": "modal-option:agent_selector:8:github-copilot-claude-sonnet-4-5"}
                ],
                "active_modal": {
                    "kind": "agent_selector",
                    "options": []
                }
            }
        });
        let selector = ExploreClickSelector::ModalEntry {
            modal_kind: Some("agent_selector".to_string()),
            entry_kind: "option".to_string(),
            text: "GitHub Copilot (Claude Sonnet 4.5)".to_string(),
            occurrence: 0,
        };

        assert_eq!(
            resolve_click_target_id(&selector, &snapshot).expect("selector should resolve by slug"),
            "modal-option:agent_selector:8:github-copilot-claude-sonnet-4-5"
        );
    }

    #[test]
    fn parse_embedded_json_object_accepts_markdown_wrapped_json() {
        let body = "```json\n{\"action_id\":\"click:draft-action:advanced\",\"reason\":\"open options\"}\n```";
        let parsed = parse_embedded_json_object(body).expect("policy JSON should parse");
        assert_eq!(
            parsed.get("action_id").and_then(|value| value.as_str()),
            Some("click:draft-action:advanced")
        );
    }

    #[test]
    fn parse_embedded_json_object_accepts_codex_json_event_stream() {
        let body = concat!(
            "{\"type\":\"thread.started\",\"thread_id\":\"thread-123\"}\n",
            "{\"type\":\"turn.started\"}\n",
            "{\"type\":\"item.completed\",\"item\":{\"id\":\"item_2\",\"type\":\"agent_message\",\"text\":\"{\\\"action_id\\\":\\\"click:draft-action:go\\\",\\\"reason\\\":\\\"Launch the configured draft.\\\"}\"}}\n",
            "{\"type\":\"turn.completed\"}\n"
        );

        let parsed = parse_embedded_json_object(body).expect("event stream JSON should parse");
        assert_eq!(
            parsed.get("action_id").and_then(|value| value.as_str()),
            Some("click:draft-action:go")
        );
        assert_eq!(
            parsed.get("reason").and_then(|value| value.as_str()),
            Some("Launch the configured draft.")
        );
    }

    #[tokio::test]
    async fn llm_command_timeout_kills_the_child_process() {
        let heartbeats_dir = tempfile::tempdir().expect("heartbeats dir");
        let heartbeat_path = heartbeats_dir.path().join("heartbeat.log");
        let escaped_path = heartbeat_path.display().to_string().replace('\'', "'\\''");
        let command = format!(
            "HEARTBEAT_FILE='{escaped_path}'; \
             while true; do printf 'tick\\n' >> \"$HEARTBEAT_FILE\"; sleep 0.1; done"
        );

        let err = query_llm_command_policy(&command, None, "{}", &[], 1)
            .await
            .expect_err("the heartbeat command should time out");
        assert!(
            err.to_string().contains("Timed out while waiting for the llm command after 1s"),
            "timeout error should mention the llm command timeout, got: {err:#}"
        );

        let initial_size =
            std::fs::metadata(&heartbeat_path).expect("heartbeat file should exist").len();
        assert!(
            initial_size > 0,
            "timed out command should have written heartbeats"
        );

        tokio::time::sleep(Duration::from_millis(400)).await;

        let later_size = std::fs::metadata(&heartbeat_path)
            .expect("heartbeat file should still exist")
            .len();
        assert_eq!(
            later_size, initial_size,
            "timed out llm-command child should be terminated instead of continuing to write"
        );
    }

    #[tokio::test]
    async fn llm_command_policy_uses_explicit_workdir() {
        let workdir = tempfile::tempdir().expect("temp workdir");
        let actions = vec![ExploreAction::DashboardKeys {
            id: "dashboard:Enter".to_string(),
            label: "Enter".to_string(),
            weight: 1,
            keys: vec!["Enter".to_string()],
        }];

        let decision = query_llm_command_policy(
            "python - <<'PY'\nimport json, os\nprint(json.dumps({\"action_id\":\"dashboard:Enter\",\"reason\":os.getcwd()}))\nPY",
            Some(workdir.path()),
            "{}",
            &actions,
            5,
        )
        .await
        .expect("llm command should succeed");

        assert_eq!(decision.action_id, "dashboard:Enter");
        assert!(
            decision
                .raw_output
                .as_deref()
                .unwrap_or_default()
                .contains(workdir.path().to_string_lossy().as_ref()),
            "raw output should reflect the configured llm command cwd"
        );
    }

    #[test]
    fn task_action_unknown_target_errors_retry_via_parent_task_card() {
        let selector = ExploreClickSelector::TaskAction {
            task_id: "fb2e10a0-cfa5-4c22-8c59-66672fc03a94".to_string(),
            action: "info".to_string(),
        };
        let error_message =
            "Unknown dashboard target_id 'task-action:fb2e10a0-cfa5-4c22-8c59-66672fc03a94:info'";

        assert!(should_retry_task_action_click(&selector, error_message));
        assert_eq!(
            task_card_selector_for_task_action(&selector),
            Some(ExploreClickSelector::TaskCard {
                task_id: "fb2e10a0-cfa5-4c22-8c59-66672fc03a94".to_string()
            })
        );
    }

    #[test]
    fn extract_openai_output_text_collects_output_text_items() {
        let body = serde_json::json!({
            "output": [{
                "content": [
                    {"type": "output_text", "text": "{\"action_id\":\"dashboard:Enter\"}"},
                    {"type": "output_text", "text": "{\"reason\":\"advance focus\"}"}
                ]
            }]
        })
        .to_string();

        let text = extract_openai_output_text(&body).expect("output_text should extract");
        assert!(text.contains("\"action_id\":\"dashboard:Enter\""));
        assert!(text.contains("\"reason\":\"advance focus\""));
    }

    #[test]
    fn build_llm_policy_prompt_embeds_state_history_and_candidates() {
        let state_signature = compute_state_signature(&sample_explorer_snapshot());
        let coverage = ExploreCoverageMap::default().summary();
        let request = ExplorePolicyRequest {
            run_id: "run-123".to_string(),
            step: 4,
            seed: 42,
            policy: "llm-command".to_string(),
            episode: ExploreEpisodeKind::LaunchOptions.as_str().to_string(),
            state: summarize_snapshot_for_policy(&sample_explorer_snapshot()),
            state_signature,
            coverage,
            recent_steps: vec![ExploreRecentStep {
                step: 3,
                episode: ExploreEpisodeKind::DraftAuthoring.as_str().to_string(),
                action_id: "dashboard:Enter".to_string(),
                label: "Send Enter to dashboard".to_string(),
                before_fingerprint: "aaaa".to_string(),
                after_fingerprint: "bbbb".to_string(),
                notes: vec!["state_unchanged".to_string()],
            }],
            candidate_actions: vec![serde_json::json!({
                "id": "click:draft-action:advanced",
                "label": "Open options",
            })],
        };

        let prompt = build_llm_policy_prompt(&request).expect("prompt should render");
        assert!(prompt.contains("run-123"));
        assert!(prompt.contains("\"episode\""));
        assert!(prompt.contains("\"recent_steps\""));
        assert!(prompt.contains("\"candidate_actions\""));
        assert!(prompt.contains("click:draft-action:advanced"));
    }

    #[test]
    fn summarize_snapshot_for_policy_compacts_modal_options() {
        let snapshot = serde_json::json!({
            "instance": "qa",
            "dashboard": {
                "focus": {"kind": "task_card", "task_id": "abc12345"},
                "status_bar": {"error_message": null, "status_message": "Ready"},
                "drafts": [{
                    "description": "This is a deliberately long prompt that should be shortened when rendered into the LLM prompt payload for the policy chooser.",
                    "repository": "/tmp/repo",
                    "branch": "main",
                    "selected_agents": ["Claude Opus 4.6", "GPT-5.4"],
                    "working_copy_mode": "auto",
                    "fs_snapshots": "auto",
                    "sandbox_profile": "disabled",
                    "arena_mode_enabled": true,
                    "arena_non_interactive": false,
                    "arena_opponent": "GPT-5.4",
                }],
                "active_modal": {
                    "kind": "task_info",
                    "title": "Task Information",
                    "selected_index": 4,
                    "option_count": 20,
                    "options": [
                        {"kind": "option", "text": "row-0"},
                        {"kind": "option", "text": "row-1"},
                        {"kind": "option", "text": "row-2"},
                        {"kind": "option", "text": "row-3"},
                        {"kind": "option", "text": "row-4"},
                        {"kind": "option", "text": "row-5"},
                        {"kind": "option", "text": "row-6"},
                        {"kind": "option", "text": "row-7"}
                    ]
                },
                "visible_tasks": []
            }
        });

        let summary = summarize_snapshot_for_policy(&snapshot);
        let options = summary
            .pointer("/active_modal/options_near_selection")
            .and_then(|value| value.as_array())
            .expect("modal summary should include nearby options");
        assert!(
            options.len() <= 5,
            "policy modal summary should include only nearby options"
        );
        assert!(
            summary.to_string().contains("..."),
            "policy summary should truncate long text fields"
        );
        assert!(
            summary.pointer("/target_ids").is_none(),
            "policy summary should omit the bulky raw target id dump"
        );
    }

    #[test]
    fn should_use_llm_for_step_skips_task_info_modal() {
        let snapshot = serde_json::json!({
            "dashboard": {
                "active_modal": {
                    "kind": "task_info"
                }
            }
        });
        let state_signature = ExploreStateSignature {
            focus_kind: "task_card".to_string(),
            focus_element: Some("task:abc12345".to_string()),
            modal_kind: Some("task_info".to_string()),
            visible_task_count: 1,
            task_statuses: vec!["paused".to_string()],
            selected_task_actions: vec!["info".to_string(), "open".to_string()],
            draft_filled: true,
            arena_enabled: false,
            arena_non_interactive: false,
            sandbox_profile: Some("disabled".to_string()),
            working_copy_mode: Some("auto".to_string()),
            fs_snapshots: Some("auto".to_string()),
            provider_families: vec!["openai".to_string()],
            status_class: Some("status".to_string()),
        };
        let actions = vec![
            ExploreAction::DashboardKeys {
                id: "dashboard:Escape".to_string(),
                label: "Escape".to_string(),
                weight: 2,
                keys: vec!["Escape".to_string()],
            },
            ExploreAction::ClickTarget {
                id: "click:modal-button:task_info:cancel".to_string(),
                label: "Close task info".to_string(),
                weight: 2,
                selector: ExploreClickSelector::ModalButton {
                    modal_kind: "task_info".to_string(),
                    action: "cancel".to_string(),
                },
            },
        ];
        let key = build_explore_decision_cache_key(
            &state_signature,
            ExploreEpisodeKind::TaskInfo,
            &actions,
        );

        assert!(
            !should_use_llm_for_step(
                &snapshot,
                &state_signature,
                &ExploreCoverageMap::default(),
                ExploreEpisodeKind::TaskInfo,
                &actions,
                &key,
                &ExploreLlmBackoffMap::default(),
            ),
            "task_info modal should stay on the local policy path"
        );
    }

    #[tokio::test]
    async fn mixed_policy_timeout_falls_back_to_local() {
        let snapshot = launch_options_snapshot();
        let state_signature = compute_state_signature(&snapshot);
        let actions = enumerate_explore_actions(&snapshot, &[], true, 4, false);
        let key = build_explore_decision_cache_key(
            &state_signature,
            ExploreEpisodeKind::LaunchOptions,
            &actions,
        );
        let args = ExploreArgs {
            policy: ExplorePolicyKind::Mixed,
            seed: Some(7),
            steps: 10,
            settle_ms: 0,
            max_visible_tasks: 4,
            allow_launches: true,
            stop_on_failure: false,
            max_failures: 5,
            history_window: 4,
            episode_length: 16,
            out_dir: None,
            prompt_file: None,
            llm_command: Some("sleep 2".to_string()),
            llm_command_cwd: None,
            openai_api_key: None,
            openai_model: "gpt-5.4-mini".to_string(),
            openai_base_url: "https://api.openai.com/v1".to_string(),
            llm_timeout_secs: 1,
            json: false,
        };
        let recent_steps = VecDeque::new();
        let coverage = ExploreCoverageMap::default();
        let mut decision_cache = ExploreDecisionCache::default();
        let llm_backoff = ExploreLlmBackoffMap::default();
        let mut rng = StdRng::seed_from_u64(7);
        let llm_cwd = std::env::temp_dir();

        let decision = args
            .choose_action(
                ExploreDecisionInputs {
                    run_id: "run-123",
                    step: 1,
                    seed: 7,
                    snapshot: &snapshot,
                    recent_steps: &recent_steps,
                    actions: &actions,
                    state_signature: &state_signature,
                    coverage: &coverage,
                    episode: ExploreEpisodeKind::LaunchOptions,
                    decision_cache_key: &key,
                    decision_cache: &mut decision_cache,
                    llm_backoff: &llm_backoff,
                },
                &mut rng,
                Some(llm_cwd.as_path()),
            )
            .await
            .expect("mixed policy should fall back locally on timeout");

        assert_eq!(decision.source, "mixed-local-timeout-fallback");
        assert!(decision.llm_timeout_fallback);
    }

    #[tokio::test]
    async fn choose_action_limits_decision_cache_reuse() {
        let snapshot = sample_explorer_snapshot();
        let state_signature = compute_state_signature(&snapshot);
        let actions = vec![ExploreAction::DashboardKeys {
            id: "dashboard:Enter".to_string(),
            label: "Enter".to_string(),
            weight: 1,
            keys: vec!["Enter".to_string()],
        }];
        let key = build_explore_decision_cache_key(
            &state_signature,
            ExploreEpisodeKind::DraftAuthoring,
            &actions,
        );
        let args = ExploreArgs {
            policy: ExplorePolicyKind::Random,
            seed: Some(7),
            steps: 10,
            settle_ms: 0,
            max_visible_tasks: 4,
            allow_launches: true,
            stop_on_failure: false,
            max_failures: 5,
            history_window: 4,
            episode_length: 16,
            out_dir: None,
            prompt_file: None,
            llm_command: None,
            llm_command_cwd: None,
            openai_api_key: None,
            openai_model: "gpt-5.4-mini".to_string(),
            openai_base_url: "https://api.openai.com/v1".to_string(),
            llm_timeout_secs: 1,
            json: false,
        };
        let recent_steps = VecDeque::new();
        let mut coverage = ExploreCoverageMap::default();
        for _ in 0..3 {
            coverage.record_visit(&state_signature);
        }
        let mut decision_cache = ExploreDecisionCache::default();
        decision_cache.insert(
            key.clone(),
            "dashboard:Enter".to_string(),
            Some("cached choice".to_string()),
        );
        let llm_backoff = ExploreLlmBackoffMap::default();
        let mut rng = StdRng::seed_from_u64(7);

        let first = args
            .choose_action(
                ExploreDecisionInputs {
                    run_id: "run-123",
                    step: 1,
                    seed: 7,
                    snapshot: &snapshot,
                    recent_steps: &recent_steps,
                    actions: &actions,
                    state_signature: &state_signature,
                    coverage: &coverage,
                    episode: ExploreEpisodeKind::DraftAuthoring,
                    decision_cache_key: &key,
                    decision_cache: &mut decision_cache,
                    llm_backoff: &llm_backoff,
                },
                &mut rng,
                None,
            )
            .await
            .expect("first decision should succeed");
        let second = args
            .choose_action(
                ExploreDecisionInputs {
                    run_id: "run-123",
                    step: 1,
                    seed: 7,
                    snapshot: &snapshot,
                    recent_steps: &recent_steps,
                    actions: &actions,
                    state_signature: &state_signature,
                    coverage: &coverage,
                    episode: ExploreEpisodeKind::DraftAuthoring,
                    decision_cache_key: &key,
                    decision_cache: &mut decision_cache,
                    llm_backoff: &llm_backoff,
                },
                &mut rng,
                None,
            )
            .await
            .expect("second decision should succeed");
        let third = args
            .choose_action(
                ExploreDecisionInputs {
                    run_id: "run-123",
                    step: 1,
                    seed: 7,
                    snapshot: &snapshot,
                    recent_steps: &recent_steps,
                    actions: &actions,
                    state_signature: &state_signature,
                    coverage: &coverage,
                    episode: ExploreEpisodeKind::DraftAuthoring,
                    decision_cache_key: &key,
                    decision_cache: &mut decision_cache,
                    llm_backoff: &llm_backoff,
                },
                &mut rng,
                None,
            )
            .await
            .expect("third decision should succeed");

        assert_eq!(first.source, "decision-cache");
        assert_eq!(second.source, "decision-cache");
        assert_eq!(third.source, "random");
    }

    #[test]
    fn choose_weighted_random_action_is_seeded() {
        let actions = vec![
            ExploreAction::DashboardKeys {
                id: "dashboard:Enter".to_string(),
                label: "Enter".to_string(),
                weight: 1,
                keys: vec!["Enter".to_string()],
            },
            ExploreAction::ClickTarget {
                id: "click:draft-action:advanced".to_string(),
                label: "Open options".to_string(),
                weight: 9,
                selector: ExploreClickSelector::DraftAction {
                    action: "advanced".to_string(),
                },
            },
        ];
        let snapshot = sample_explorer_snapshot();
        let state_signature = compute_state_signature(&snapshot);
        let coverage = ExploreCoverageMap::default();
        let mut left = StdRng::seed_from_u64(7);
        let mut right = StdRng::seed_from_u64(7);

        let left_choice = choose_weighted_random_action(
            &actions,
            &mut left,
            &coverage,
            &state_signature,
            ExploreEpisodeKind::LaunchOptions,
            &snapshot,
        )
        .expect("left choice")
        .id()
        .to_string();
        let right_choice = choose_weighted_random_action(
            &actions,
            &mut right,
            &coverage,
            &state_signature,
            ExploreEpisodeKind::LaunchOptions,
            &snapshot,
        )
        .expect("right choice")
        .id()
        .to_string();
        assert_eq!(
            left_choice, right_choice,
            "seeded choice must be reproducible"
        );
    }

    #[test]
    fn choose_weighted_random_prefers_novel_transitions() {
        let actions = vec![
            ExploreAction::DashboardKeys {
                id: "dashboard:Enter".to_string(),
                label: "Enter".to_string(),
                weight: 5,
                keys: vec!["Enter".to_string()],
            },
            ExploreAction::DashboardKeys {
                id: "dashboard:Escape".to_string(),
                label: "Escape".to_string(),
                weight: 5,
                keys: vec!["Escape".to_string()],
            },
        ];
        let snapshot = sample_explorer_snapshot();
        let state_signature = compute_state_signature(&snapshot);
        let mut coverage = ExploreCoverageMap::default();
        for _ in 0..30 {
            coverage.record_transition(&state_signature, "dashboard:Enter", &state_signature);
        }
        let mut rng = StdRng::seed_from_u64(17);
        let mut enter = 0usize;
        let mut escape = 0usize;
        for _ in 0..200 {
            let choice = choose_weighted_random_action(
                &actions,
                &mut rng,
                &coverage,
                &state_signature,
                ExploreEpisodeKind::DraftAuthoring,
                &snapshot,
            )
            .expect("choice")
            .id()
            .to_string();
            if choice == "dashboard:Enter" {
                enter += 1;
            } else {
                escape += 1;
            }
        }
        assert!(
            escape > enter,
            "novel transition should be preferred over heavily repeated transition"
        );
    }

    #[test]
    fn evaluate_transition_invariants_flags_visible_opponent_option_rejected() {
        let before_snapshot = serde_json::json!({
            "dashboard": {
                "focus": {"kind": "draft_task", "draft_index": 0, "element": "ArenaOpponentModelSelector"},
                "status_bar_text": null,
                "drafts": [{
                    "description": "Name one live dashboard flake risk in one sentence.",
                    "selected_agents": ["GPT-5.2 Codex (high)", "Claude Sonnet 4.5"],
                    "arena_mode_enabled": true,
                    "arena_non_interactive": false,
                    "arena_opponent": "Claude Sonnet 4.5",
                    "working_copy_mode": "auto",
                    "fs_snapshots": "auto",
                    "sandbox_profile": "disabled"
                }],
                "active_modal": {
                    "kind": "agent_selector",
                    "options": [{
                        "id": "modal-option:agent_selector:22:google-gemini-gemini-2-5-pro",
                        "kind": "option",
                        "text": "Google Gemini gemini-2.5-pro"
                    }]
                },
                "targets": [{"id": "modal-option:agent_selector:22:google-gemini-gemini-2-5-pro"}],
                "visible_tasks": []
            }
        });
        let after_snapshot = serde_json::json!({
            "dashboard": {
                "focus": {"kind": "draft_task", "draft_index": 0, "element": "ArenaOpponentModelSelector"},
                "status_bar_text": "Arena opponent must be a different provider",
                "drafts": [{
                    "description": "Name one live dashboard flake risk in one sentence.",
                    "selected_agents": ["GPT-5.2 Codex (high)", "Claude Sonnet 4.5"],
                    "arena_mode_enabled": true,
                    "arena_non_interactive": false,
                    "arena_opponent": "Claude Sonnet 4.5",
                    "working_copy_mode": "auto",
                    "fs_snapshots": "auto",
                    "sandbox_profile": "disabled"
                }],
                "active_modal": {"kind": "agent_selector", "options": []},
                "targets": [],
                "visible_tasks": []
            }
        });
        let action = ExploreAction::ClickTarget {
            id: "click:modal-option:agent_selector:google-gemini-gemini-2-5-pro".to_string(),
            label: "Select option".to_string(),
            weight: 8,
            selector: ExploreClickSelector::ModalEntry {
                modal_kind: Some("agent_selector".to_string()),
                entry_kind: "option".to_string(),
                text: "Google Gemini gemini-2.5-pro".to_string(),
                occurrence: 0,
            },
        };
        let oracle = sample_explore_oracle_catalog();

        let failures = evaluate_transition_invariants(
            &action,
            &compute_state_signature(&before_snapshot),
            &compute_state_signature(&after_snapshot),
            &before_snapshot,
            &after_snapshot,
            &oracle,
        );
        assert_eq!(failures.len(), 1);
        assert_eq!(
            failures[0].code,
            "transition_arena_opponent_visible_option_rejected"
        );
        assert_eq!(failures[0].scenarios[0].id, "DS-286");
    }

    #[test]
    fn evaluate_transition_invariants_ignores_selector_open_checks_when_another_modal_is_open() {
        let before_snapshot = serde_json::json!({
            "dashboard": {
                "focus": {"kind": "task_card", "task_id": "abc12345", "task_index": 0},
                "status_bar": {"error_message": null, "status_message": "Ready"},
                "drafts": [{
                    "description": "Reply ONLY OK.",
                    "selected_agents": ["GPT-5.4 Mini"],
                    "arena_mode_enabled": false,
                    "arena_non_interactive": false
                }],
                "active_modal": {"kind": "task_info", "options": []},
                "targets": [{"id": "modal-button:task_info:cancel"}],
                "visible_tasks": [{
                    "task_id": "abc12345",
                    "target_id": "task-card:abc12345",
                    "status": "running"
                }]
            }
        });
        let after_snapshot = before_snapshot.clone();
        let action = ExploreAction::ClickTarget {
            id: "click:draft-action:agent".to_string(),
            label: "draft action agent".to_string(),
            weight: 5,
            selector: ExploreClickSelector::DraftAction {
                action: "agent".to_string(),
            },
        };

        let failures = evaluate_transition_invariants(
            &action,
            &compute_state_signature(&before_snapshot),
            &compute_state_signature(&after_snapshot),
            &before_snapshot,
            &after_snapshot,
            &sample_explore_oracle_catalog(),
        );

        assert!(
            failures
                .iter()
                .all(|failure| failure.code != "transition_agent_selector_not_opened"),
            "selector-open invariants should not fire while another modal is already open"
        );
    }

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

    fn sample_explorer_snapshot() -> serde_json::Value {
        serde_json::json!({
            "instance": "qa",
            "dashboard": {
                "focus": {"kind": "draft_task", "draft_index": 0, "element": "TaskDescription"},
                "status_bar": {"error_message": null, "status_message": "Ready"},
                "drafts": [{
                    "description": "Investigate one dashboard state transition.",
                    "repository": "/tmp/repo",
                    "branch": "main",
                    "selected_agents": ["GPT-5.4 Mini"],
                    "working_copy_mode": "in-place",
                    "fs_snapshots": "auto",
                    "sandbox_profile": "local",
                    "arena_mode_enabled": false,
                    "arena_non_interactive": false,
                }],
                "active_modal": null,
                "targets": [
                    {"id": "draft-action:new-task"},
                    {"id": "draft-action:advanced"},
                    {"id": "draft-action:go"},
                    {"id": "task-card:abc12345"}
                ],
                "visible_tasks": [{
                    "task_id": "abc12345",
                    "target_id": "task-card:abc12345",
                    "title": "Investigate one dashboard state transition.",
                    "status": "running",
                    "session_count": 1
                }]
            },
            "tmux": {
                "session_name": "agent-harbor-qa",
                "socket_name": "agent-harbor-qa",
                "window_index": 0,
                "pane_id": "%0"
            }
        })
    }

    fn launch_options_snapshot() -> serde_json::Value {
        serde_json::json!({
            "instance": "qa",
            "dashboard": {
                "focus": {"kind": "draft_task", "draft_index": 0, "element": "WorkingCopyModeButton"},
                "status_bar": {"error_message": null, "status_message": "Ready"},
                "drafts": [{
                    "description": "Reply ONLY READY.",
                    "repository": "/tmp/repo",
                    "branch": "main",
                    "selected_agents": ["GPT-5.4 Mini"],
                    "working_copy_mode": "auto",
                    "fs_snapshots": "auto",
                    "sandbox_profile": "disabled",
                    "arena_mode_enabled": false,
                    "arena_non_interactive": false
                }],
                "active_modal": {
                    "kind": "launch_options",
                    "title": "Launch Options",
                    "selected_index": 0,
                    "option_count": 2,
                    "options": [
                        {
                            "kind": "option",
                            "selected": true,
                            "text": "Working copy mode"
                        },
                        {
                            "kind": "option",
                            "selected": false,
                            "text": "FS snapshots"
                        }
                    ]
                },
                "targets": [
                    {"id": "modal-field:launch_options:working_copy_mode:auto"},
                    {"id": "modal-button:launch_options:accept"},
                    {"id": "modal-button:launch_options:cancel"}
                ],
                "visible_tasks": []
            }
        })
    }

    fn sample_explore_oracle_catalog() -> ExploreOracleCatalog {
        let active_scenarios = vec![
            ExploreScenarioReference {
                id: "DS-105".to_string(),
                description: "Open task window from dashboard and return with F1.".to_string(),
            },
            ExploreScenarioReference {
                id: "DS-110".to_string(),
                description: "Allowed task-card buttons stay clickable.".to_string(),
            },
            ExploreScenarioReference {
                id: "DS-281".to_string(),
                description: "Task Info reflects selected launch options.".to_string(),
            },
            ExploreScenarioReference {
                id: "DS-286".to_string(),
                description: "Arena draft populates two distinct authenticated participants."
                    .to_string(),
            },
            ExploreScenarioReference {
                id: "DS-292".to_string(),
                description: "Agent picker discovers the authenticated catalog.".to_string(),
            },
        ];

        ExploreOracleCatalog {
            status_file: PathBuf::from("/tmp/status.md"),
            master_scenarios_file: PathBuf::from("/tmp/master.md"),
            active_descriptions: active_scenarios
                .iter()
                .map(|scenario| (scenario.id.clone(), scenario.description.clone()))
                .collect(),
            active_scenarios,
            intentionally_skipped_ids: vec!["DS-109".to_string()],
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
        std::fs::write(&tmux_path, script).expect("write fake tmux version script");
        let mut perms =
            std::fs::metadata(&tmux_path).expect("fake tmux version metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&tmux_path, perms).expect("set fake tmux version permissions");
        tmux_path
    }

    #[test]
    fn manual_tmux_attach_command_includes_socket() {
        let cmd = TuiArgs::manual_tmux_attach_command("ah-test", "ah:1");
        assert_eq!(cmd, "tmux -L ah-test attach-session -t ah:1");
    }

    #[test]
    fn active_pane_click_falls_back_to_tmux_select_pane() {
        let _env_guard = env_lock().lock().expect("env lock");
        let (fake_tmux_dir, fake_tmux_log, _path_guard, _fake_log_guard) = setup_fake_tmux();

        let result = dispatch_tmux_active_pane_click("qa-dev-loop", "%42", MouseButtonArg::Left, 2);
        assert!(
            result.is_ok(),
            "expected synthetic click to succeed: {result:?}"
        );

        let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
        let log_size = std::fs::metadata(&fake_tmux_log).map(|meta| meta.len()).unwrap_or(0);
        let log_hint = format!("{} ({} bytes)", fake_tmux_log.display(), log_size);

        assert!(
            tmux_log.contains("-L qa-dev-loop select-pane -t %42"),
            "expected synthetic active-pane click to select the target pane (log: {log_hint})"
        );

        let _ = std::fs::remove_dir_all(&fake_tmux_dir);
    }

    #[test]
    fn pane_geometry_translates_relative_coordinates_to_absolute_cells() {
        let geometry = TmuxPaneGeometry {
            left: 40,
            top: 12,
            width: 80,
            height: 24,
        };

        assert_eq!(
            geometry.absolute_mouse_cell(20, 10).expect("absolute mouse coordinates"),
            (61, 23)
        );
        assert_eq!(
            geometry.absolute_mouse_cell(200, 200).expect("clamped coordinates"),
            (120, 36)
        );
    }

    #[test]
    fn build_sgr_mouse_click_bytes_emits_double_click_press_release_pairs() {
        let bytes = build_sgr_mouse_click_bytes(MouseButtonArg::Left, 2, 61, 23)
            .expect("mouse click bytes");
        assert_eq!(
            String::from_utf8(bytes).expect("utf8"),
            "\u{1b}[<0;61;23M\u{1b}[<0;61;23m\u{1b}[<0;61;23M\u{1b}[<0;61;23m"
        );
    }

    #[test]
    fn inject_terminal_mouse_click_sends_literal_sgr_bytes_through_tmux() {
        let _env_guard = env_lock().lock().expect("env lock");
        let (fake_tmux_dir, fake_tmux_log, _path_guard, _fake_log_guard) = setup_fake_tmux();

        dispatch_tmux_mouse_click("qa-dev-loop", "%42", MouseButtonArg::Left, 2, 61, 23)
            .expect("inject terminal mouse click");

        let tmux_log = std::fs::read_to_string(&fake_tmux_log).expect("read fake tmux log");
        let log_size = std::fs::metadata(&fake_tmux_log).map(|meta| meta.len()).unwrap_or(0);
        let log_hint = format!("{} ({} bytes)", fake_tmux_log.display(), log_size);

        assert!(
            tmux_log.contains("send-keys -t %42 -l"),
            "mouse injection should use tmux send-keys -l against the active pane (log: {log_hint})"
        );
        assert!(
            tmux_log.matches("\u{1b}[<0;61;23M").count() == 2
                && tmux_log.matches("\u{1b}[<0;61;23m").count() == 2,
            "mouse injection should preserve the literal SGR press/release bytes across both clicks (log: {log_hint})"
        );

        let _ = std::fs::remove_dir_all(&fake_tmux_dir);
    }

    #[test]
    #[cfg(unix)]
    fn tmux_binary_from_path_matching_version_prefers_matching_candidate() {
        let _env_guard = env_lock().lock().expect("env lock");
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

    #[test]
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
    #[test]
    fn install_tmux_dashboard_shortcut_sets_global_fallback_and_f1_binding() {
        let _env_guard = env_lock().lock().expect("env lock");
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
    #[test]
    fn install_tmux_mouse_bindings_enable_drag_to_select() {
        let _env_guard = env_lock().lock().expect("env lock");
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

        // Root-table MouseDown1Pane must explicitly select the clicked pane when the
        // pane is not consuming mouse input itself. This keeps split-pane mouse
        // switching live for arena/task windows.
        assert!(
            tmux_log.contains(
                "bind-key -T root MouseDown1Pane if-shell -F #{mouse_any_flag} send-keys -M select-pane -t ="
            ),
            "expected MouseDown1Pane bound in root to forward app-mouse panes or select the clicked pane (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("unbind-key -T root DoubleClick1Pane"),
            "expected DoubleClick1Pane unbound for word selection (log: {log_hint})"
        );
        assert!(
            tmux_log.contains("unbind-key -T root TripleClick1Pane"),
            "expected TripleClick1Pane unbound for line selection (log: {log_hint})"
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
                "bind-key -T copy-mode MouseDown1Pane select-pane \\; send-keys -X cancel"
            ),
            "expected MouseDown1Pane in copy-mode to select the pane and exit copy-mode (log: {log_hint})"
        );
        assert!(
            tmux_log.contains(
                "bind-key -T copy-mode-vi MouseDown1Pane select-pane \\; send-keys -X cancel"
            ),
            "expected MouseDown1Pane in copy-mode-vi to select the pane and exit copy-mode (log: {log_hint})"
        );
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
    #[test]
    fn install_truecolor_sets_multiple_entries_when_no_client_attached() {
        let _env_guard = env_lock().lock().expect("env lock");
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
            dashboard_socket: None,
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
            dashboard_socket: None,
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
            cmd.starts_with("env -u NO_COLOR "),
            "dashboard command must clear NO_COLOR before launching the interactive TUI"
        );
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

    #[test]
    fn tui_subcommands_reject_invalid_instance_names_at_parse_time() {
        use clap::Parser;

        let empty_err =
            crate::Cli::try_parse_from(["ah", "tui", "--name", "", "inspect", "--json"])
                .err()
                .expect("empty --name should fail to parse");
        assert!(
            empty_err.to_string().contains("must not be empty"),
            "expected empty --name rejection, got: {empty_err}"
        );

        let invalid_err =
            crate::Cli::try_parse_from(["ah", "tui", "--name", "bad*name", "inspect", "--json"])
                .err()
                .expect("invalid --name should fail to parse");
        assert!(
            invalid_err.to_string().contains("alphanumeric"),
            "expected invalid-char rejection, got: {invalid_err}"
        );

        let long_name = "x".repeat(MAX_INSTANCE_NAME_LEN + 1);
        let too_long_err =
            crate::Cli::try_parse_from(["ah", "tui", "--name", &long_name, "inspect", "--json"])
                .err()
                .expect("overlong --name should fail to parse");
        assert!(
            too_long_err.to_string().contains("at most"),
            "expected length rejection, got: {too_long_err}"
        );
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

    /// Verifies that live CLI operations honor the tmux socket advertised by
    /// the dashboard snapshot when the caller uses an explicit control socket.
    #[test]
    fn tmux_socket_name_for_snapshot_prefers_reported_socket() {
        let snapshot = serde_json::json!({
            "tmux": {
                "socket_name": "ah-qa",
                "session_name": "ah-qa"
            }
        });

        assert_eq!(
            tmux_socket_name_for_snapshot(&snapshot, None),
            "ah-qa",
            "snapshot tmux.socket_name should override the default unnamed tmux socket"
        );
    }

    /// Verifies that socket derivation falls back to the instance-derived
    /// tmux socket when the inspect snapshot does not report one.
    #[test]
    fn tmux_socket_name_for_snapshot_falls_back_to_instance_name() {
        let snapshot = serde_json::json!({
            "tmux": {
                "session_name": "agent-harbor-dev"
            }
        });

        assert_eq!(
            tmux_socket_name_for_snapshot(&snapshot, Some("dev")),
            "agent-harbor-dev",
            "missing tmux.socket_name should fall back to the instance-derived socket"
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
                cmd.starts_with("env -u NO_COLOR "),
                "command must clear NO_COLOR for name {name:?}, got: {cmd}"
            );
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
            cmd.starts_with("env -u NO_COLOR "),
            "command must clear NO_COLOR when name is None, got: {cmd}"
        );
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
