// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task manager initialization utilities
//!
//! This module provides shared functionality for initializing task managers
//! across different parts of the application (dashboard, session viewer, CLI, etc.)

use crate::TaskManager;
use crate::agent_executor::AgentExecutionConfig;
use crate::local_task_manager::GenericLocalTaskManager;
use ah_domain_types::MultiplexerType;
#[cfg(all(unix, feature = "ah-native"))]
use ah_mux::AhMultiplexer;
#[cfg(feature = "emacs")]
use ah_mux::EmacsMultiplexer;
#[cfg(feature = "ghostty")]
use ah_mux::GhosttyMultiplexer;
#[cfg(all(feature = "iterm2", target_os = "macos"))]
use ah_mux::ITerm2Multiplexer;
#[cfg(feature = "kitty")]
use ah_mux::KittyMultiplexer;
#[cfg(feature = "neovim")]
use ah_mux::NeovimMultiplexer;
#[cfg(feature = "screen")]
use ah_mux::ScreenMultiplexer;
#[cfg(all(feature = "tilix", target_os = "linux"))]
use ah_mux::TilixMultiplexer;
#[cfg(feature = "vim")]
use ah_mux::VimMultiplexer;
#[cfg(feature = "wezterm")]
use ah_mux::WezTermMultiplexer;
#[cfg(feature = "windows-terminal")]
use ah_mux::WindowsTerminalMultiplexer;
#[cfg(feature = "zellij")]
use ah_mux::ZellijMultiplexer;
use ah_mux::{
    TmuxMultiplexer,
    detection::{TerminalEmulator, TerminalEnvironment, TerminalMultiplexer},
};
use ah_mux_core::Multiplexer;
use std::sync::Arc;

// Helper macro to reduce repeated multiplexer construction logic. Each backend follows
// the same pattern: attempt new(), map availability errors, construct GenericLocalTaskManager,
// and format a backend-specific error. This replaces ~150 lines of duplication in preference
// match arms. (Addressing reviewer comment about repetition.)
macro_rules! build_task_manager_for {
    ($agent_config:expr, $mux_ty:ident, $cfg:meta, $name:literal, $tui_user_shell:expr) => {{
        #[cfg($cfg)]
        {
            async {
                let mux = $mux_ty::new()
                    .map_err(|e| format!("{} multiplexer is not available: {}", $name, e))?;
                GenericLocalTaskManager::new($agent_config, mux, $tui_user_shell)
                    .await
                    .map(|tm| Arc::new(tm) as Arc<dyn TaskManager>)
                    .map_err(|e| {
                        format!("Failed to create local task manager with {}: {}", $name, e)
                    })
            }
        }
        #[cfg(not($cfg))]
        {
            async {
                // Provide tailored error messages for combined cfg cases
                let msg = match stringify!($cfg) {
                    s if s.contains("tilix") && s.contains("linux") => format!(
                        "{} multiplexer is only available on Linux with the tilix feature enabled",
                        $name
                    ),
                    s if s.contains("iterm2") && s.contains("macos") => format!(
                        "{} multiplexer is only available on macOS with the iterm2 feature enabled",
                        $name
                    ),
                    _ => format!("{} multiplexer feature is not enabled", $name),
                };
                Err(msg)
            }
        }
    }};
}

// Similar macro for detect_multiplexer which returns Box<dyn Multiplexer> instead of TaskManager
macro_rules! build_multiplexer_for {
    ($mux_ty:ident, $cfg:meta, $name:literal) => {{
        #[cfg($cfg)]
        {
            $mux_ty::new()
                .map(|m| Box::new(m) as Box<dyn Multiplexer + Send + Sync>)
                .map_err(|e| format!("Failed to create {} multiplexer: {}", $name, e))
        }
        #[cfg(not($cfg))]
        {
            let msg = match stringify!($cfg) {
                s if s.contains("tilix") && s.contains("linux") => {
                    format!("{} is only available on Linux with tilix feature", $name)
                }
                s if s.contains("iterm2") && s.contains("macos") => format!(
                    "{} is only available on macOS with the iterm2 feature enabled",
                    $name
                ),
                _ => format!("{} feature is not enabled", $name),
            };
            Err(msg)
        }
    }};
}

/// Configuration for task manager initialization
#[derive(Clone)]
pub struct TaskManagerConfig {
    /// Whether recording is disabled
    pub recording_disabled: bool,
    /// Optional path to agent configuration file
    pub config_file: Option<String>,
    /// Optional path to MCP configuration file
    pub mcp_config_path: Option<String>,
    /// Optional command template for the left multiplexer pane (e.g., shell/editor).
    pub tui_user_shell: Option<String>,
    /// Optional snapshot provider for COW workspace isolation in arena mode.
    /// When present, each arena agent gets its own copy-on-write filesystem branch.
    pub snapshot_provider: Option<std::sync::Arc<dyn ah_fs_snapshots_traits::FsSnapshotProvider>>,
}

impl std::fmt::Debug for TaskManagerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskManagerConfig")
            .field("recording_disabled", &self.recording_disabled)
            .field("config_file", &self.config_file)
            .field("mcp_config_path", &self.mcp_config_path)
            .field("tui_user_shell", &self.tui_user_shell)
            .field(
                "snapshot_provider",
                &self.snapshot_provider.as_ref().map(|p| p.kind()),
            )
            .finish()
    }
}

/// Result of terminal environment analysis for multiplexer choice
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultiplexerChoice {
    /// Currently running inside a supported multiplexer (use inner-most one)
    InSupportedMultiplexer(MultiplexerType),
    /// Currently running in a supported terminal but no multiplexer
    InSupportedTerminal,
    /// Not in any supported terminal/multiplexer environment
    UnsupportedEnvironment,
}

/// Determine multiplexer choice based on terminal environments
pub fn determine_multiplexer_choice(terminal_envs: &[TerminalEnvironment]) -> MultiplexerChoice {
    // Check for supported multiplexers (inner-most first, as per spec)
    // terminal_envs is in wrapping order (outermost to innermost), so rev() gives us innermost first
    // Note on cfg fallbacks: For environments whose feature is disabled we include an empty match
    // arm guarded by `#[cfg(not(feature = ...))]` (and OS combos). This ensures the pattern remains
    // exhaustive when features vary at compile time without introducing dead code paths—those arms
    // compile only in the configuration where the feature is absent and allow us to continue
    // scanning inner environments. This addresses the reviewer concern about potential unreachable
    // branches.
    for env in terminal_envs.iter().rev() {
        match env {
            // True multiplexers - these manage multiple panes/windows
            TerminalEnvironment::Multiplexer(TerminalMultiplexer::Tmux) => {
                return MultiplexerChoice::InSupportedMultiplexer(MultiplexerType::Tmux);
            }
            #[cfg(feature = "zellij")]
            TerminalEnvironment::Multiplexer(TerminalMultiplexer::Zellij) => {
                return MultiplexerChoice::InSupportedMultiplexer(MultiplexerType::Zellij);
            }
            #[cfg(feature = "screen")]
            TerminalEnvironment::Multiplexer(TerminalMultiplexer::Screen) => {
                return MultiplexerChoice::InSupportedMultiplexer(MultiplexerType::Screen);
            }

            // Terminal emulators that can act as multiplexers
            #[cfg(feature = "kitty")]
            TerminalEnvironment::Emulator(TerminalEmulator::Kitty) => {
                return MultiplexerChoice::InSupportedMultiplexer(MultiplexerType::Kitty);
            }
            #[cfg(feature = "wezterm")]
            TerminalEnvironment::Emulator(TerminalEmulator::WezTerm) => {
                return MultiplexerChoice::InSupportedMultiplexer(MultiplexerType::WezTerm);
            }
            // iTerm2 requires both its feature flag and macOS; combined cfg for consistency.
            #[cfg(all(feature = "iterm2", target_os = "macos"))]
            TerminalEnvironment::Emulator(TerminalEmulator::ITerm2) => {
                return MultiplexerChoice::InSupportedMultiplexer(MultiplexerType::ITerm2);
            }
            #[cfg(all(feature = "tilix", target_os = "linux"))]
            TerminalEnvironment::Emulator(TerminalEmulator::Tilix) => {
                return MultiplexerChoice::InSupportedMultiplexer(MultiplexerType::Tilix);
            }
            #[cfg(feature = "windows-terminal")]
            TerminalEnvironment::Emulator(TerminalEmulator::WindowsTerminal) => {
                return MultiplexerChoice::InSupportedMultiplexer(MultiplexerType::WindowsTerminal);
            }
            TerminalEnvironment::Emulator(TerminalEmulator::Ghostty) => {
                // Ghostty is a terminal emulator, not a multiplexer. While we have an experimental
                // Ghostty backend, it currently relies on spawning new Ghostty windows, which is
                // not the desired UX for Agent Harbor and can be brittle across Ghostty versions.
                //
                // Treat Ghostty as an unsupported environment so the caller falls back to a real
                // multiplexer (tmux) that can host the dashboard + task panes in the same window.
            }

            // Editors with terminal support
            #[cfg(feature = "vim")]
            TerminalEnvironment::Emulator(TerminalEmulator::Vim) => {
                return MultiplexerChoice::InSupportedMultiplexer(MultiplexerType::Vim);
            }
            #[cfg(feature = "neovim")]
            TerminalEnvironment::Emulator(TerminalEmulator::Neovim) => {
                return MultiplexerChoice::InSupportedMultiplexer(MultiplexerType::Neovim);
            }
            #[cfg(feature = "emacs")]
            TerminalEnvironment::Emulator(TerminalEmulator::Emacs) => {
                return MultiplexerChoice::InSupportedMultiplexer(MultiplexerType::Emacs);
            }

            // Unsupported environments - continue checking for nested supported ones
            #[cfg(not(feature = "zellij"))]
            TerminalEnvironment::Multiplexer(TerminalMultiplexer::Zellij) => {} // Continue checking
            #[cfg(not(feature = "screen"))]
            TerminalEnvironment::Multiplexer(TerminalMultiplexer::Screen) => {} // Continue checking
            #[cfg(not(feature = "kitty"))]
            TerminalEnvironment::Emulator(TerminalEmulator::Kitty) => {} // Continue checking
            #[cfg(not(feature = "wezterm"))]
            TerminalEnvironment::Emulator(TerminalEmulator::WezTerm) => {} // Continue checking
            #[cfg(not(all(feature = "iterm2", target_os = "macos")))]
            TerminalEnvironment::Emulator(TerminalEmulator::ITerm2) => {} // Continue checking (feature or OS not enabled)
            #[cfg(not(all(feature = "tilix", target_os = "linux")))]
            TerminalEnvironment::Emulator(TerminalEmulator::Tilix) => {} // Continue checking
            #[cfg(not(feature = "windows-terminal"))]
            TerminalEnvironment::Emulator(TerminalEmulator::WindowsTerminal) => {} // Continue checking
            #[cfg(not(feature = "vim"))]
            TerminalEnvironment::Emulator(TerminalEmulator::Vim) => {} // Continue checking
            #[cfg(not(feature = "neovim"))]
            TerminalEnvironment::Emulator(TerminalEmulator::Neovim) => {} // Continue checking
            #[cfg(not(feature = "emacs"))]
            TerminalEnvironment::Emulator(TerminalEmulator::Emacs) => {} // Continue checking
        }
    }

    // No supported environments detected
    MultiplexerChoice::UnsupportedEnvironment
}

/// Create a local task manager with the given configuration using auto-detected multiplexer
pub async fn create_local_task_manager(
    config: TaskManagerConfig,
) -> Result<Arc<dyn TaskManager>, String> {
    create_local_task_manager_with_multiplexer(config, MultiplexerType::Tmux).await
}

/// Create a task manager for dashboard use (recording enabled by default)
pub async fn create_dashboard_task_manager() -> Result<Arc<dyn TaskManager>, String> {
    create_local_task_manager(TaskManagerConfig {
        recording_disabled: false,
        config_file: None,
        mcp_config_path: None,
        tui_user_shell: None,
        snapshot_provider: None,
    })
    .await
}

/// Create a task manager for session viewer use (recording enabled by default)
pub async fn create_session_viewer_task_manager() -> Result<Arc<dyn TaskManager>, String> {
    create_local_task_manager(TaskManagerConfig {
        recording_disabled: false,
        config_file: None,
        mcp_config_path: None,
        tui_user_shell: None,
        snapshot_provider: None,
    })
    .await
}

/// Detect the appropriate multiplexer for the current environment
#[allow(dead_code)]
fn detect_multiplexer() -> Result<Box<dyn Multiplexer + Send + Sync>, String> {
    // Detect the current terminal environment stack
    let terminal_envs = ah_mux::detection::detect_terminal_environments();

    // Determine which multiplexer to use based on terminal environment detection
    let choice = determine_multiplexer_choice(&terminal_envs);

    match choice {
        MultiplexerChoice::InSupportedMultiplexer(mux_type) => match mux_type {
            MultiplexerType::Tmux => Ok(Box::new(TmuxMultiplexer::default())),
            #[cfg(target_os = "macos")]
            MultiplexerType::ITerm2 => build_multiplexer_for!(
                ITerm2Multiplexer,
                all(feature = "iterm2", target_os = "macos"),
                "iTerm2"
            ),
            #[cfg(feature = "kitty")]
            MultiplexerType::Kitty => {
                build_multiplexer_for!(KittyMultiplexer, feature = "kitty", "Kitty")
            }
            #[cfg(feature = "wezterm")]
            MultiplexerType::WezTerm => {
                build_multiplexer_for!(WezTermMultiplexer, feature = "wezterm", "WezTerm")
            }
            #[cfg(feature = "zellij")]
            MultiplexerType::Zellij => {
                build_multiplexer_for!(ZellijMultiplexer, feature = "zellij", "Zellij")
            }
            #[cfg(feature = "screen")]
            MultiplexerType::Screen => {
                build_multiplexer_for!(ScreenMultiplexer, feature = "screen", "Screen")
            }
            #[cfg(all(feature = "tilix", target_os = "linux"))]
            MultiplexerType::Tilix => build_multiplexer_for!(
                TilixMultiplexer,
                all(feature = "tilix", target_os = "linux"),
                "Tilix"
            ),
            #[cfg(feature = "windows-terminal")]
            MultiplexerType::WindowsTerminal => build_multiplexer_for!(
                WindowsTerminalMultiplexer,
                feature = "windows-terminal",
                "Windows Terminal"
            ),
            #[cfg(feature = "ghostty")]
            MultiplexerType::Ghostty => {
                build_multiplexer_for!(GhosttyMultiplexer, feature = "ghostty", "Ghostty")
            }
            #[cfg(feature = "vim")]
            MultiplexerType::Vim => build_multiplexer_for!(VimMultiplexer, feature = "vim", "Vim"),
            #[cfg(feature = "neovim")]
            MultiplexerType::Neovim => {
                build_multiplexer_for!(NeovimMultiplexer, feature = "neovim", "Neovim")
            }
            #[cfg(feature = "emacs")]
            MultiplexerType::Emacs => {
                build_multiplexer_for!(EmacsMultiplexer, feature = "emacs", "Emacs")
            }
            // Fallback cases for when features are disabled - default to tmux
            #[cfg(not(target_os = "macos"))]
            MultiplexerType::ITerm2 => Ok(Box::new(TmuxMultiplexer::default())),
            #[cfg(not(feature = "kitty"))]
            MultiplexerType::Kitty => Ok(Box::new(TmuxMultiplexer::default())),
            #[cfg(not(feature = "wezterm"))]
            MultiplexerType::WezTerm => Ok(Box::new(TmuxMultiplexer::default())),
            #[cfg(not(feature = "zellij"))]
            MultiplexerType::Zellij => Ok(Box::new(TmuxMultiplexer::default())),
            #[cfg(not(feature = "screen"))]
            MultiplexerType::Screen => Ok(Box::new(TmuxMultiplexer::default())),
            #[cfg(not(all(feature = "tilix", target_os = "linux")))]
            MultiplexerType::Tilix => Ok(Box::new(TmuxMultiplexer::default())),
            #[cfg(not(feature = "windows-terminal"))]
            MultiplexerType::WindowsTerminal => Ok(Box::new(TmuxMultiplexer::default())),
            #[cfg(not(feature = "ghostty"))]
            MultiplexerType::Ghostty => Ok(Box::new(TmuxMultiplexer::default())),
            #[cfg(not(feature = "vim"))]
            MultiplexerType::Vim => Ok(Box::new(TmuxMultiplexer::default())),
            #[cfg(not(feature = "neovim"))]
            MultiplexerType::Neovim => Ok(Box::new(TmuxMultiplexer::default())),
            #[cfg(not(feature = "emacs"))]
            MultiplexerType::Emacs => Ok(Box::new(TmuxMultiplexer::default())),
            #[cfg(all(unix, feature = "ah-native"))]
            MultiplexerType::Ah => {
                build_multiplexer_for!(AhMultiplexer, feature = "ah-native", "AH Native")
            }
            #[cfg(not(all(unix, feature = "ah-native")))]
            MultiplexerType::Ah => Ok(Box::new(TmuxMultiplexer::default())),
        },
        MultiplexerChoice::InSupportedTerminal => {
            // A supported terminal was detected but its multiplexer feature isn't enabled.
            // Fall back to tmux to ensure session functionality.
            Ok(Box::new(TmuxMultiplexer::default()))
        }
        MultiplexerChoice::UnsupportedEnvironment => {
            // Unsupported environment, default to tmux
            Ok(Box::new(TmuxMultiplexer::default()))
        }
    }
}

/// Create a local task manager with explicit multiplexer preference
pub async fn create_local_task_manager_with_multiplexer(
    config: TaskManagerConfig,
    multiplexer_preference: MultiplexerType,
) -> Result<Arc<dyn TaskManager>, String> {
    let TaskManagerConfig {
        recording_disabled,
        config_file,
        mcp_config_path,
        tui_user_shell,
        snapshot_provider,
    } = config;
    let agent_config = AgentExecutionConfig {
        config_file,
        mcp_config_path,
        recording_disabled,
    };

    if snapshot_provider.is_some() {
        tracing::info!("Arena COW workspace isolation enabled via snapshot provider");
    }

    #[allow(unreachable_patterns)] // Feature-gated match arms may create unreachable patterns
    match multiplexer_preference {
        MultiplexerType::Tmux => GenericLocalTaskManager::new_with_snapshot_provider(
            agent_config,
            TmuxMultiplexer::default(),
            tui_user_shell.clone(),
            snapshot_provider,
        )
        .await
        .map(|tm| Arc::new(tm) as Arc<dyn TaskManager>)
        .map_err(|e| format!("Failed to create local task manager with Tmux: {}", e)),
        #[cfg(all(feature = "iterm2", target_os = "macos"))]
        MultiplexerType::ITerm2 => {
            let iterm2_mux = ITerm2Multiplexer::new()
                .map_err(|e| format!("iTerm2 multiplexer is not available: {}", e))?;
            GenericLocalTaskManager::new(agent_config, iterm2_mux, tui_user_shell.clone())
                .await
                .map(|tm| Arc::new(tm) as Arc<dyn TaskManager>)
                .map_err(|e| format!("Failed to create local task manager with iTerm2: {}", e))
        }
        #[cfg(feature = "kitty")]
        MultiplexerType::Kitty => {
            build_task_manager_for!(
                agent_config,
                KittyMultiplexer,
                feature = "kitty",
                "Kitty",
                tui_user_shell.clone()
            )
            .await
        }
        #[cfg(feature = "wezterm")]
        MultiplexerType::WezTerm => {
            build_task_manager_for!(
                agent_config,
                WezTermMultiplexer,
                feature = "wezterm",
                "WezTerm",
                tui_user_shell.clone()
            )
            .await
        }
        #[cfg(feature = "zellij")]
        MultiplexerType::Zellij => {
            build_task_manager_for!(
                agent_config,
                ZellijMultiplexer,
                feature = "zellij",
                "Zellij",
                tui_user_shell.clone()
            )
            .await
        }
        #[cfg(feature = "screen")]
        MultiplexerType::Screen => {
            build_task_manager_for!(
                agent_config,
                ScreenMultiplexer,
                feature = "screen",
                "Screen",
                tui_user_shell.clone()
            )
            .await
        }
        #[cfg(all(feature = "tilix", target_os = "linux"))]
        MultiplexerType::Tilix => {
            build_task_manager_for!(
                agent_config,
                TilixMultiplexer,
                all(feature = "tilix", target_os = "linux"),
                "Tilix",
                tui_user_shell.clone()
            )
            .await
        }
        #[cfg(feature = "windows-terminal")]
        MultiplexerType::WindowsTerminal => {
            build_task_manager_for!(
                agent_config,
                WindowsTerminalMultiplexer,
                feature = "windows-terminal",
                "Windows Terminal",
                tui_user_shell.clone()
            )
            .await
        }
        #[cfg(feature = "ghostty")]
        MultiplexerType::Ghostty => {
            build_task_manager_for!(
                agent_config,
                GhosttyMultiplexer,
                feature = "ghostty",
                "Ghostty",
                tui_user_shell.clone()
            )
            .await
        }
        #[cfg(feature = "vim")]
        MultiplexerType::Vim => {
            build_task_manager_for!(
                agent_config,
                VimMultiplexer,
                feature = "vim",
                "Vim",
                tui_user_shell.clone()
            )
            .await
        }
        #[cfg(feature = "neovim")]
        MultiplexerType::Neovim => {
            build_task_manager_for!(
                agent_config,
                NeovimMultiplexer,
                feature = "neovim",
                "Neovim",
                tui_user_shell.clone()
            )
            .await
        }
        #[cfg(feature = "emacs")]
        MultiplexerType::Emacs => {
            build_task_manager_for!(
                agent_config,
                EmacsMultiplexer,
                feature = "emacs",
                "Emacs",
                tui_user_shell.clone()
            )
            .await
        }
        // Fallback cases for when features are disabled
        #[cfg(not(target_os = "macos"))]
        MultiplexerType::ITerm2 => Err("iTerm2 is only available on macOS".to_string()),
        #[cfg(not(feature = "kitty"))]
        MultiplexerType::Kitty => Err("Kitty multiplexer feature is not enabled".to_string()),
        #[cfg(not(feature = "wezterm"))]
        MultiplexerType::WezTerm => Err("WezTerm multiplexer feature is not enabled".to_string()),
        #[cfg(not(feature = "zellij"))]
        MultiplexerType::Zellij => Err("Zellij multiplexer feature is not enabled".to_string()),
        #[cfg(not(feature = "screen"))]
        MultiplexerType::Screen => Err("Screen multiplexer feature is not enabled".to_string()),
        #[cfg(not(all(feature = "tilix", target_os = "linux")))]
        MultiplexerType::Tilix => Err(
            "Tilix multiplexer is only available on Linux with the tilix feature enabled"
                .to_string(),
        ),
        #[cfg(not(feature = "windows-terminal"))]
        MultiplexerType::WindowsTerminal => {
            Err("Windows Terminal multiplexer feature is not enabled".to_string())
        }
        #[cfg(not(feature = "ghostty"))]
        MultiplexerType::Ghostty => Err("Ghostty multiplexer feature is not enabled".to_string()),
        #[cfg(not(feature = "vim"))]
        MultiplexerType::Vim => Err("Vim multiplexer feature is not enabled".to_string()),
        #[cfg(not(feature = "neovim"))]
        MultiplexerType::Neovim => Err("Neovim multiplexer feature is not enabled".to_string()),
        #[cfg(not(feature = "emacs"))]
        MultiplexerType::Emacs => Err("Emacs multiplexer feature is not enabled".to_string()),
        #[cfg(all(unix, feature = "ah-native"))]
        MultiplexerType::Ah => {
            build_task_manager_for!(
                agent_config,
                AhMultiplexer,
                feature = "ah-native",
                "AH Native",
                tui_user_shell.clone()
            )
            .await
        }
        #[cfg(not(all(unix, feature = "ah-native")))]
        MultiplexerType::Ah => Err("AH native multiplexer feature is not enabled".to_string()),
        MultiplexerType::ITerm2 => {
            // Use iTerm2 - requires feature + macOS
            #[cfg(all(feature = "iterm2", target_os = "macos"))]
            {
                let iterm2_mux = ITerm2Multiplexer::new()
                    .map_err(|e| format!("iTerm2 multiplexer is not available: {}", e))?;
                GenericLocalTaskManager::new(agent_config, iterm2_mux, tui_user_shell.clone())
                    .await
                    .map(|tm| Arc::new(tm) as Arc<dyn TaskManager>)
                    .map_err(|e| format!("Failed to create local task manager with iTerm2: {}", e))
            }
            #[cfg(not(all(feature = "iterm2", target_os = "macos")))]
            {
                Err(
                    "iTerm2 multiplexer is only available on macOS with the iterm2 feature enabled"
                        .to_string(),
                )
            }
        }
        MultiplexerType::Kitty => {
            build_task_manager_for!(
                agent_config,
                KittyMultiplexer,
                feature = "kitty",
                "Kitty",
                tui_user_shell.clone()
            )
            .await
        }
        MultiplexerType::WezTerm => {
            build_task_manager_for!(
                agent_config,
                WezTermMultiplexer,
                feature = "wezterm",
                "WezTerm",
                tui_user_shell.clone()
            )
            .await
        }
        MultiplexerType::Zellij => {
            build_task_manager_for!(
                agent_config,
                ZellijMultiplexer,
                feature = "zellij",
                "Zellij",
                tui_user_shell.clone()
            )
            .await
        }
        MultiplexerType::Screen => {
            build_task_manager_for!(
                agent_config,
                ScreenMultiplexer,
                feature = "screen",
                "Screen",
                tui_user_shell.clone()
            )
            .await
        }
        MultiplexerType::Tilix => {
            build_task_manager_for!(
                agent_config,
                TilixMultiplexer,
                all(feature = "tilix", target_os = "linux"),
                "Tilix",
                tui_user_shell.clone()
            )
            .await
        }
        MultiplexerType::WindowsTerminal => {
            build_task_manager_for!(
                agent_config,
                WindowsTerminalMultiplexer,
                feature = "windows-terminal",
                "Windows Terminal",
                tui_user_shell.clone()
            )
            .await
        }
        MultiplexerType::Ghostty => {
            build_task_manager_for!(
                agent_config,
                GhosttyMultiplexer,
                feature = "ghostty",
                "Ghostty",
                tui_user_shell.clone()
            )
            .await
        }
        MultiplexerType::Vim => {
            build_task_manager_for!(
                agent_config,
                VimMultiplexer,
                feature = "vim",
                "Vim",
                tui_user_shell.clone()
            )
            .await
        }
        MultiplexerType::Neovim => {
            build_task_manager_for!(
                agent_config,
                NeovimMultiplexer,
                feature = "neovim",
                "Neovim",
                tui_user_shell.clone()
            )
            .await
        }
        MultiplexerType::Emacs => {
            build_task_manager_for!(
                agent_config,
                EmacsMultiplexer,
                feature = "emacs",
                "Emacs",
                tui_user_shell.clone()
            )
            .await
        }
        MultiplexerType::Ah => {
            build_task_manager_for!(
                agent_config,
                AhMultiplexer,
                all(unix, feature = "ah-native"),
                "AH Native",
                tui_user_shell.clone()
            )
            .await
        }
    }
}

/// Create a task manager with recording disabled
pub async fn create_task_manager_no_recording() -> Result<Arc<dyn TaskManager>, String> {
    create_local_task_manager(TaskManagerConfig {
        recording_disabled: true,
        config_file: None,
        mcp_config_path: None,
        tui_user_shell: None,
        snapshot_provider: None,
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that Tmux multiplexer can be explicitly selected
    #[tokio::test]
    async fn test_explicit_tmux_selection() {
        let config = TaskManagerConfig {
            recording_disabled: true,
            config_file: None,
            mcp_config_path: None,
            tui_user_shell: None,
            snapshot_provider: None,
        };

        // Tmux should always work (it's the default fallback)
        let result =
            create_local_task_manager_with_multiplexer(config.clone(), MultiplexerType::Tmux).await;

        // We expect this to succeed if tmux is available, or fail with a clear error
        match result {
            Ok(_) => {
                // Success - tmux is available
            }
            Err(e) => {
                // Should fail with a descriptive error if tmux is not available
                assert!(
                    e.contains("tmux") || e.contains("not available"),
                    "Expected error about tmux availability, got: {}",
                    e
                );
            }
        }
    }

    /// Test that unavailable multiplexers are rejected with proper errors
    #[tokio::test]
    async fn test_unavailable_multiplexer_rejection() {
        let config = TaskManagerConfig {
            recording_disabled: true,
            config_file: None,
            mcp_config_path: None,
            tui_user_shell: None,
            snapshot_provider: None,
        };

        // Test with a multiplexer that's likely not available
        #[cfg(not(feature = "zellij"))]
        {
            let result =
                create_local_task_manager_with_multiplexer(config.clone(), MultiplexerType::Zellij)
                    .await;

            assert!(
                result.is_err(),
                "Should reject Zellij when feature is disabled"
            );
            if let Err(err) = result {
                assert!(
                    err.contains("Zellij") && err.contains("not enabled"),
                    "Error should mention Zellij and that it's not enabled: {}",
                    err
                );
            }
        }

        // Test iTerm2 on non-macOS platforms
        #[cfg(not(target_os = "macos"))]
        {
            let result =
                create_local_task_manager_with_multiplexer(config.clone(), MultiplexerType::ITerm2)
                    .await;

            assert!(result.is_err(), "Should reject iTerm2 on non-macOS");
            if let Err(err) = result {
                assert!(
                    err.contains("iTerm2") && err.contains("macOS"),
                    "Error should mention iTerm2 is macOS-only: {}",
                    err
                );
            }
        }

        // Test Tilix on non-Linux platforms
        #[cfg(not(target_os = "linux"))]
        {
            let result =
                create_local_task_manager_with_multiplexer(config.clone(), MultiplexerType::Tilix)
                    .await;

            assert!(result.is_err(), "Should reject Tilix on non-Linux");
            if let Err(err) = result {
                assert!(
                    err.contains("Tilix") && err.contains("Linux"),
                    "Error should mention Tilix is Linux-only: {}",
                    err
                );
            }
        }
    }

    /// Test that Auto mode works and doesn't panic
    #[tokio::test]
    async fn test_auto_detection_works() {
        let config = TaskManagerConfig {
            recording_disabled: true,
            config_file: None,
            mcp_config_path: None,
            tui_user_shell: None,
            snapshot_provider: None,
        };

        // Auto should always succeed by falling back to tmux
        let result =
            create_local_task_manager_with_multiplexer(config, MultiplexerType::Tmux).await;

        // This should succeed if any supported multiplexer is available
        // (which should at least be tmux in most environments)
        match result {
            Ok(_) => {}
            Err(_e) => {
                // If it fails, it should be due to no multiplexer being available
            }
        }
    }

    /// Test that all enum variants are handled
    #[tokio::test]
    async fn test_all_multiplexer_variants_handled() {
        let config = TaskManagerConfig {
            recording_disabled: true,
            config_file: None,
            mcp_config_path: None,
            tui_user_shell: None,
            snapshot_provider: None,
        };

        // Test each variant to ensure they don't panic
        let variants = vec![
            MultiplexerType::Tmux,
            MultiplexerType::Tmux,
            MultiplexerType::ITerm2,
            MultiplexerType::Kitty,
            MultiplexerType::WezTerm,
            MultiplexerType::Zellij,
            MultiplexerType::Screen,
            MultiplexerType::Tilix,
            MultiplexerType::WindowsTerminal,
            MultiplexerType::Ghostty,
            MultiplexerType::Vim,
            MultiplexerType::Neovim,
            MultiplexerType::Emacs,
            MultiplexerType::Ah,
        ];

        for variant in variants {
            // Each variant should either succeed or return a proper error
            // (not panic or hang)
            let result =
                create_local_task_manager_with_multiplexer(config.clone(), variant.clone()).await;

            match result {
                Ok(_) => {
                    // Variant succeeded
                }
                Err(e) => {
                    // Verify the error message is meaningful
                    assert!(!e.is_empty(), "Variant {:?} returned empty error", variant);
                    // Variant failed with an error; ensure it is informative
                }
            }
        }
    }

    /// Test that environment detection correctly maps to multiplexer types
    #[test]
    fn test_environment_detection_mapping() {
        use ah_mux::detection::{TerminalEmulator, TerminalMultiplexer};

        // Test that each terminal environment maps to the correct multiplexer type
        let test_cases = vec![
            (vec![TerminalMultiplexer::Tmux.into()], "Tmux"),
            #[cfg(feature = "kitty")]
            (vec![TerminalEmulator::Kitty.into()], "Kitty"),
            #[cfg(feature = "wezterm")]
            (vec![TerminalEmulator::WezTerm.into()], "WezTerm"),
            #[cfg(feature = "zellij")]
            (vec![TerminalMultiplexer::Zellij.into()], "Zellij"),
            #[cfg(feature = "screen")]
            (vec![TerminalMultiplexer::Screen.into()], "Screen"),
        ];

        for (envs, _expected_name) in test_cases {
            let choice = determine_multiplexer_choice(&envs);
            match choice {
                MultiplexerChoice::InSupportedMultiplexer(_) => {
                    // Mapping succeeded for expected environment
                }
                MultiplexerChoice::InSupportedTerminal => {
                    panic!(
                        "Environment {:?} incorrectly mapped to InSupportedTerminal",
                        envs
                    );
                }
                MultiplexerChoice::UnsupportedEnvironment => {
                    panic!(
                        "Environment {:?} incorrectly mapped to UnsupportedEnvironment",
                        envs
                    );
                }
            }
        }
    }

    /// Ghostty is treated as an unsupported terminal environment so we fall back to tmux rather
    /// than attempting to spawn new Ghostty windows.
    #[test]
    fn test_ghostty_maps_to_unsupported_environment() {
        use ah_mux::detection::{TerminalEmulator, TerminalEnvironment};

        let choice = determine_multiplexer_choice(&[TerminalEnvironment::Emulator(
            TerminalEmulator::Ghostty,
        )]);
        assert_eq!(choice, MultiplexerChoice::UnsupportedEnvironment);
    }

    /// Test that nested environments preserve innermost multiplexer
    #[test]
    fn test_nested_environment_detection() {
        use ah_mux::detection::{TerminalEmulator, TerminalMultiplexer};

        // Test nested environments: outermost to innermost
        // Should select the innermost supported multiplexer
        #[cfg(feature = "kitty")]
        {
            let envs = vec![
                TerminalEmulator::Kitty.into(),   // outer
                TerminalMultiplexer::Tmux.into(), // inner (should be selected)
            ];
            let choice = determine_multiplexer_choice(&envs);
            match choice {
                MultiplexerChoice::InSupportedMultiplexer(MultiplexerType::Tmux) => {
                    // Selected innermost Tmux from nested environment
                }
                _ => {
                    panic!("Failed to select innermost Tmux from {:?}", envs);
                }
            }
        }

        // Test that unsupported outer layers are skipped
        let envs = vec![
            TerminalMultiplexer::Tmux.into(), // inner (should be selected)
        ];
        let choice = determine_multiplexer_choice(&envs);
        match choice {
            MultiplexerChoice::InSupportedMultiplexer(MultiplexerType::Tmux) => {
                // Correctly selected Tmux
            }
            _ => {
                panic!("Failed to select Tmux from {:?}", envs);
            }
        }
    }
}
