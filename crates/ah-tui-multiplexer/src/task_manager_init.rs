// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task manager initialization utilities.
//!
//! Constructs a headless `GenericLocalTaskManager` (no multiplexer) along with
//! the multiplexer-selection helpers needed by the TUI to drive a
//! `SessionLauncher` later in the launch flow.

use ah_core::TaskManager;
use ah_core::agent_executor::AgentExecutionConfig;
use ah_core::local_task_manager::GenericLocalTaskManager;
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

/// Configuration for task manager initialization
#[derive(Clone)]
pub struct TaskManagerConfig {
    pub recording_disabled: bool,
    pub config_file: Option<String>,
    pub mcp_config_path: Option<String>,
    pub tui_user_shell: Option<String>,
    pub snapshot_provider: Option<std::sync::Arc<dyn ah_fs_snapshots_traits::FsSnapshotProvider>>,
    /// Whether the task manager stays alive until the sessions it prepares
    /// end, so it can remove their Git worktrees itself and finish, at its
    /// next start, what a restart interrupted (Git-Based-Snapshots.md §
    /// Cleanup, "Task session worktrees"). The daemon's task manager does;
    /// `ah task`'s in-process one exits with the CLI right after the launch,
    /// on a private recorder socket the daemon never sees. Only a task manager
    /// that outlives its sessions records the removal obligation durably: a
    /// record left by one that does not would be reaped at the next daemon
    /// start — whose live-session view is its own recorder's — while the
    /// agent may still be running in the worktree.
    pub outlives_sessions: bool,
}

impl std::fmt::Debug for TaskManagerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskManagerConfig")
            .field("recording_disabled", &self.recording_disabled)
            .field("config_file", &self.config_file)
            .field("mcp_config_path", &self.mcp_config_path)
            .field("tui_user_shell", &self.tui_user_shell)
            .field("outlives_sessions", &self.outlives_sessions)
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
    InSupportedMultiplexer(MultiplexerType),
    InSupportedTerminal,
    UnsupportedEnvironment,
}

/// Determine multiplexer choice based on terminal environments.
pub fn determine_multiplexer_choice(terminal_envs: &[TerminalEnvironment]) -> MultiplexerChoice {
    for env in terminal_envs.iter().rev() {
        match env {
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
            #[cfg(feature = "kitty")]
            TerminalEnvironment::Emulator(TerminalEmulator::Kitty) => {
                return MultiplexerChoice::InSupportedMultiplexer(MultiplexerType::Kitty);
            }
            #[cfg(feature = "wezterm")]
            TerminalEnvironment::Emulator(TerminalEmulator::WezTerm) => {
                return MultiplexerChoice::InSupportedMultiplexer(MultiplexerType::WezTerm);
            }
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
                // Ghostty: treat as unsupported so we fall back to tmux.
            }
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
            #[cfg(not(feature = "zellij"))]
            TerminalEnvironment::Multiplexer(TerminalMultiplexer::Zellij) => {}
            #[cfg(not(feature = "screen"))]
            TerminalEnvironment::Multiplexer(TerminalMultiplexer::Screen) => {}
            #[cfg(not(feature = "kitty"))]
            TerminalEnvironment::Emulator(TerminalEmulator::Kitty) => {}
            #[cfg(not(feature = "wezterm"))]
            TerminalEnvironment::Emulator(TerminalEmulator::WezTerm) => {}
            #[cfg(not(all(feature = "iterm2", target_os = "macos")))]
            TerminalEnvironment::Emulator(TerminalEmulator::ITerm2) => {}
            #[cfg(not(all(feature = "tilix", target_os = "linux")))]
            TerminalEnvironment::Emulator(TerminalEmulator::Tilix) => {}
            #[cfg(not(feature = "windows-terminal"))]
            TerminalEnvironment::Emulator(TerminalEmulator::WindowsTerminal) => {}
            #[cfg(not(feature = "vim"))]
            TerminalEnvironment::Emulator(TerminalEmulator::Vim) => {}
            #[cfg(not(feature = "neovim"))]
            TerminalEnvironment::Emulator(TerminalEmulator::Neovim) => {}
            #[cfg(not(feature = "emacs"))]
            TerminalEnvironment::Emulator(TerminalEmulator::Emacs) => {}
        }
    }

    MultiplexerChoice::UnsupportedEnvironment
}

/// Construct a multiplexer instance for the given preference.
///
/// Returned as `Box<dyn Multiplexer + Send + Sync>` so callers (typically
/// the TUI building a `SessionLauncher`) can hold a single trait object
/// regardless of the concrete multiplexer kind.
pub fn build_multiplexer(
    multiplexer_preference: MultiplexerType,
) -> Result<Box<dyn Multiplexer + Send + Sync>, String> {
    match multiplexer_preference {
        MultiplexerType::Tmux => Ok(Box::new(TmuxMultiplexer::default())),
        #[cfg(all(feature = "iterm2", target_os = "macos"))]
        MultiplexerType::ITerm2 => ITerm2Multiplexer::new()
            .map(|m| Box::new(m) as Box<dyn Multiplexer + Send + Sync>)
            .map_err(|e| format!("iTerm2 multiplexer is not available: {}", e)),
        #[cfg(not(all(feature = "iterm2", target_os = "macos")))]
        MultiplexerType::ITerm2 => Err(
            "iTerm2 multiplexer is only available on macOS with the iterm2 feature enabled"
                .to_string(),
        ),
        #[cfg(feature = "kitty")]
        MultiplexerType::Kitty => KittyMultiplexer::new()
            .map(|m| Box::new(m) as Box<dyn Multiplexer + Send + Sync>)
            .map_err(|e| format!("Kitty multiplexer is not available: {}", e)),
        #[cfg(not(feature = "kitty"))]
        MultiplexerType::Kitty => Err("Kitty multiplexer feature is not enabled".to_string()),
        #[cfg(feature = "wezterm")]
        MultiplexerType::WezTerm => WezTermMultiplexer::new()
            .map(|m| Box::new(m) as Box<dyn Multiplexer + Send + Sync>)
            .map_err(|e| format!("WezTerm multiplexer is not available: {}", e)),
        #[cfg(not(feature = "wezterm"))]
        MultiplexerType::WezTerm => Err("WezTerm multiplexer feature is not enabled".to_string()),
        #[cfg(feature = "zellij")]
        MultiplexerType::Zellij => ZellijMultiplexer::new()
            .map(|m| Box::new(m) as Box<dyn Multiplexer + Send + Sync>)
            .map_err(|e| format!("Zellij multiplexer is not available: {}", e)),
        #[cfg(not(feature = "zellij"))]
        MultiplexerType::Zellij => Err("Zellij multiplexer feature is not enabled".to_string()),
        #[cfg(feature = "screen")]
        MultiplexerType::Screen => ScreenMultiplexer::new()
            .map(|m| Box::new(m) as Box<dyn Multiplexer + Send + Sync>)
            .map_err(|e| format!("Screen multiplexer is not available: {}", e)),
        #[cfg(not(feature = "screen"))]
        MultiplexerType::Screen => Err("Screen multiplexer feature is not enabled".to_string()),
        #[cfg(all(feature = "tilix", target_os = "linux"))]
        MultiplexerType::Tilix => TilixMultiplexer::new()
            .map(|m| Box::new(m) as Box<dyn Multiplexer + Send + Sync>)
            .map_err(|e| format!("Tilix multiplexer is not available: {}", e)),
        #[cfg(not(all(feature = "tilix", target_os = "linux")))]
        MultiplexerType::Tilix => Err(
            "Tilix multiplexer is only available on Linux with the tilix feature enabled"
                .to_string(),
        ),
        #[cfg(feature = "windows-terminal")]
        MultiplexerType::WindowsTerminal => WindowsTerminalMultiplexer::new()
            .map(|m| Box::new(m) as Box<dyn Multiplexer + Send + Sync>)
            .map_err(|e| format!("Windows Terminal multiplexer is not available: {}", e)),
        #[cfg(not(feature = "windows-terminal"))]
        MultiplexerType::WindowsTerminal => {
            Err("Windows Terminal multiplexer feature is not enabled".to_string())
        }
        #[cfg(feature = "ghostty")]
        MultiplexerType::Ghostty => GhosttyMultiplexer::new()
            .map(|m| Box::new(m) as Box<dyn Multiplexer + Send + Sync>)
            .map_err(|e| format!("Ghostty multiplexer is not available: {}", e)),
        #[cfg(not(feature = "ghostty"))]
        MultiplexerType::Ghostty => Err("Ghostty multiplexer feature is not enabled".to_string()),
        #[cfg(feature = "vim")]
        MultiplexerType::Vim => VimMultiplexer::new()
            .map(|m| Box::new(m) as Box<dyn Multiplexer + Send + Sync>)
            .map_err(|e| format!("Vim multiplexer is not available: {}", e)),
        #[cfg(not(feature = "vim"))]
        MultiplexerType::Vim => Err("Vim multiplexer feature is not enabled".to_string()),
        #[cfg(feature = "neovim")]
        MultiplexerType::Neovim => NeovimMultiplexer::new()
            .map(|m| Box::new(m) as Box<dyn Multiplexer + Send + Sync>)
            .map_err(|e| format!("Neovim multiplexer is not available: {}", e)),
        #[cfg(not(feature = "neovim"))]
        MultiplexerType::Neovim => Err("Neovim multiplexer feature is not enabled".to_string()),
        #[cfg(feature = "emacs")]
        MultiplexerType::Emacs => EmacsMultiplexer::new()
            .map(|m| Box::new(m) as Box<dyn Multiplexer + Send + Sync>)
            .map_err(|e| format!("Emacs multiplexer is not available: {}", e)),
        #[cfg(not(feature = "emacs"))]
        MultiplexerType::Emacs => Err("Emacs multiplexer feature is not enabled".to_string()),
        #[cfg(all(unix, feature = "ah-native"))]
        MultiplexerType::Ah => AhMultiplexer::new()
            .map(|m| Box::new(m) as Box<dyn Multiplexer + Send + Sync>)
            .map_err(|e| format!("AH Native multiplexer is not available: {}", e)),
        #[cfg(not(all(unix, feature = "ah-native")))]
        MultiplexerType::Ah => Err("AH native multiplexer feature is not enabled".to_string()),
    }
}

/// Which multiplexer a placement in **the user's** multiplexer goes to
/// (Self-Hosted-Fleet.md §3.5): the one named explicitly, else the configured
/// one (`terminal-multiplexer` / `multiplexer`; `auto` counts as unset), else
/// the one this process runs in.
///
/// Unlike the dashboard, there is no silent default: a placement opened in a
/// multiplexer the user is not looking at would be invisible, so a terminal
/// that runs in none is an error that says how to choose one.
pub fn resolve_user_multiplexer_type(
    explicit: Option<MultiplexerType>,
    configured: Option<&str>,
    detected: &MultiplexerChoice,
) -> Result<MultiplexerType, String> {
    if let Some(explicit) = explicit {
        return Ok(explicit);
    }
    if let Some(configured) = configured.map(str::trim).filter(|value| !value.is_empty()) {
        if !configured.eq_ignore_ascii_case("auto") {
            return configured.parse::<MultiplexerType>().map_err(|err| {
                format!("the configured terminal multiplexer {configured:?} is not valid: {err}")
            });
        }
    }
    match detected {
        MultiplexerChoice::InSupportedMultiplexer(found) => Ok(found.clone()),
        MultiplexerChoice::InSupportedTerminal | MultiplexerChoice::UnsupportedEnvironment => Err(
            "this terminal does not run inside a supported multiplexer; run the command inside \
             one (tmux, zellij, screen, WezTerm, kitty, …), pass --multiplexer <NAME>, or set \
             terminal-multiplexer in the configuration"
                .to_string(),
        ),
    }
}

/// Build the adapter for `multiplexer` that targets **the user's** instance.
///
/// The difference from [`build_multiplexer`] is tmux: inside tmux this targets
/// the server and session the process runs in
/// ([`TmuxMultiplexer::for_current_client`]) instead of Agent Harbor's private
/// dashboard socket, so a window it opens appears where the user is looking.
/// Outside tmux it is the dashboard's server, exactly as `build_multiplexer`.
pub fn build_user_multiplexer(
    multiplexer: MultiplexerType,
) -> Result<Box<dyn Multiplexer + Send + Sync>, String> {
    if multiplexer == MultiplexerType::Tmux {
        if let Some(current) = TmuxMultiplexer::for_current_client()
            .map_err(|err| format!("could not reach the tmux server of this terminal: {err}"))?
        {
            return Ok(Box::new(current));
        }
    }
    build_multiplexer(multiplexer)
}

/// Construct a headless `GenericLocalTaskManager` (no multiplexer).
///
/// In M13c the task manager itself is multiplexer-agnostic; the multiplexer
/// preference is consulted only when constructing a `SessionLauncher` for
/// the TUI launch path. This helper preserves the legacy entry point used
/// by the daemon and CLI.
pub async fn create_local_task_manager(
    config: TaskManagerConfig,
) -> Result<Arc<dyn TaskManager>, String> {
    create_local_task_manager_with_multiplexer(config, MultiplexerType::Tmux).await
}

pub async fn create_dashboard_task_manager() -> Result<Arc<dyn TaskManager>, String> {
    create_local_task_manager(TaskManagerConfig {
        recording_disabled: false,
        config_file: None,
        mcp_config_path: None,
        tui_user_shell: None,
        snapshot_provider: None,
        outlives_sessions: true,
    })
    .await
}

pub async fn create_session_viewer_task_manager() -> Result<Arc<dyn TaskManager>, String> {
    create_local_task_manager(TaskManagerConfig {
        recording_disabled: false,
        config_file: None,
        mcp_config_path: None,
        tui_user_shell: None,
        snapshot_provider: None,
        outlives_sessions: true,
    })
    .await
}

pub async fn create_local_task_manager_with_multiplexer(
    config: TaskManagerConfig,
    _multiplexer_preference: MultiplexerType,
) -> Result<Arc<dyn TaskManager>, String> {
    let TaskManagerConfig {
        recording_disabled,
        config_file,
        mcp_config_path,
        tui_user_shell,
        snapshot_provider,
        outlives_sessions,
    } = config;
    let agent_config = AgentExecutionConfig {
        config_file,
        mcp_config_path,
        recording_disabled,
    };

    if snapshot_provider.is_some() {
        tracing::info!("Arena COW workspace isolation enabled via snapshot provider");
    }

    GenericLocalTaskManager::new_with_snapshot_provider(
        agent_config,
        tui_user_shell,
        snapshot_provider,
    )
    .await
    .map(|tm| {
        if outlives_sessions {
            tm
        } else {
            tm.without_durable_workspace_obligations()
        }
    })
    .map(|tm| Arc::new(tm) as Arc<dyn TaskManager>)
    .map_err(|e| format!("Failed to create local task manager: {}", e))
}

pub async fn create_task_manager_no_recording() -> Result<Arc<dyn TaskManager>, String> {
    create_local_task_manager(TaskManagerConfig {
        recording_disabled: true,
        config_file: None,
        mcp_config_path: None,
        tui_user_shell: None,
        snapshot_provider: None,
        // `ah task` exits right after the launch; see `outlives_sessions`.
        outlives_sessions: false,
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EnvVarGuard {
        key: &'static str,
        original: Option<String>,
    }

    impl EnvVarGuard {
        fn set_path(key: &'static str, path: &std::path::Path) -> Self {
            let original = std::env::var(key).ok();
            std::env::set_var(key, path);
            Self { key, original }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            if let Some(value) = &self.original {
                std::env::set_var(self.key, value);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    struct TestAgentHarborHome {
        _test_home: EnvVarGuard,
        _ah_home: EnvVarGuard,
        _root: tempfile::TempDir,
    }

    impl TestAgentHarborHome {
        fn new() -> Self {
            let root = tempfile::TempDir::new().expect("create isolated Agent Harbor test root");
            let fake_home = root.path().join(".test-home");
            let ah_state = root.path().join(".test-ah-state");
            std::fs::create_dir_all(&fake_home).expect("create isolated test home");
            std::fs::create_dir_all(&ah_state).expect("create isolated AH_HOME");

            Self {
                _test_home: EnvVarGuard::set_path("_AH_TEST_HOME", &fake_home),
                _ah_home: EnvVarGuard::set_path("AH_HOME", &ah_state),
                _root: root,
            }
        }
    }

    #[tokio::test]
    async fn test_explicit_tmux_selection() {
        let _agent_harbor_home = TestAgentHarborHome::new();
        let config = TaskManagerConfig {
            recording_disabled: true,
            config_file: None,
            mcp_config_path: None,
            tui_user_shell: None,
            snapshot_provider: None,
            outlives_sessions: true,
        };

        let result =
            create_local_task_manager_with_multiplexer(config.clone(), MultiplexerType::Tmux).await;
        match result {
            Ok(_) => {}
            Err(e) => {
                assert!(
                    e.contains("local task manager"),
                    "Expected error about task manager construction, got: {}",
                    e
                );
            }
        }
    }

    #[tokio::test]
    async fn test_auto_detection_works() {
        let _agent_harbor_home = TestAgentHarborHome::new();
        let config = TaskManagerConfig {
            recording_disabled: true,
            config_file: None,
            mcp_config_path: None,
            tui_user_shell: None,
            snapshot_provider: None,
            outlives_sessions: true,
        };

        let result =
            create_local_task_manager_with_multiplexer(config, MultiplexerType::Tmux).await;
        match result {
            Ok(_) => {}
            Err(_e) => {}
        }
    }

    #[tokio::test]
    async fn test_all_multiplexer_variants_handled() {
        let _agent_harbor_home = TestAgentHarborHome::new();
        let config = TaskManagerConfig {
            recording_disabled: true,
            config_file: None,
            mcp_config_path: None,
            tui_user_shell: None,
            snapshot_provider: None,
            outlives_sessions: true,
        };

        let variants = vec![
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
            let result =
                create_local_task_manager_with_multiplexer(config.clone(), variant.clone()).await;
            match result {
                Ok(_) => {}
                Err(e) => {
                    assert!(!e.is_empty(), "Variant {:?} returned empty error", variant);
                }
            }
        }
    }

    #[test]
    fn test_environment_detection_mapping() {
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
                MultiplexerChoice::InSupportedMultiplexer(_) => {}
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

    #[test]
    fn test_ghostty_maps_to_unsupported_environment() {
        let choice = determine_multiplexer_choice(&[TerminalEnvironment::Emulator(
            TerminalEmulator::Ghostty,
        )]);
        assert_eq!(choice, MultiplexerChoice::UnsupportedEnvironment);
    }

    #[test]
    fn test_nested_environment_detection() {
        #[cfg(feature = "kitty")]
        {
            let envs = vec![
                TerminalEmulator::Kitty.into(),
                TerminalMultiplexer::Tmux.into(),
            ];
            let choice = determine_multiplexer_choice(&envs);
            match choice {
                MultiplexerChoice::InSupportedMultiplexer(MultiplexerType::Tmux) => {}
                _ => panic!("Failed to select innermost Tmux from {:?}", envs),
            }
        }

        let envs = vec![TerminalMultiplexer::Tmux.into()];
        let choice = determine_multiplexer_choice(&envs);
        match choice {
            MultiplexerChoice::InSupportedMultiplexer(MultiplexerType::Tmux) => {}
            _ => panic!("Failed to select Tmux from {:?}", envs),
        }
    }
}

#[cfg(test)]
mod user_multiplexer_tests {
    use super::*;

    fn inside(found: MultiplexerType) -> MultiplexerChoice {
        MultiplexerChoice::InSupportedMultiplexer(found)
    }

    /// `--multiplexer` beats the configuration, which beats detection.
    #[test]
    fn explicit_then_configured_then_detected() {
        assert_eq!(
            resolve_user_multiplexer_type(
                Some(MultiplexerType::Screen),
                Some("zellij"),
                &inside(MultiplexerType::Tmux)
            ),
            Ok(MultiplexerType::Screen)
        );
        assert_eq!(
            resolve_user_multiplexer_type(None, Some("zellij"), &inside(MultiplexerType::Tmux)),
            Ok(MultiplexerType::Zellij)
        );
        assert_eq!(
            resolve_user_multiplexer_type(None, None, &inside(MultiplexerType::Tmux)),
            Ok(MultiplexerType::Tmux)
        );
    }

    /// `auto` and blank configuration values mean "detect".
    #[test]
    fn auto_configuration_means_detect() {
        for configured in ["auto", "AUTO", "  "] {
            assert_eq!(
                resolve_user_multiplexer_type(
                    None,
                    Some(configured),
                    &inside(MultiplexerType::WezTerm)
                ),
                Ok(MultiplexerType::WezTerm),
                "{configured:?}"
            );
        }
    }

    /// No silent default: outside any multiplexer the error names the ways
    /// to choose one, and a misspelled configuration is reported as such.
    #[test]
    fn nothing_to_place_into_is_an_error_that_says_what_to_do() {
        let err =
            resolve_user_multiplexer_type(None, None, &MultiplexerChoice::InSupportedTerminal)
                .expect_err("no multiplexer");
        assert!(
            err.contains("--multiplexer") && err.contains("terminal-multiplexer"),
            "{err}"
        );
        let err =
            resolve_user_multiplexer_type(None, Some("tmuxx"), &inside(MultiplexerType::Tmux))
                .expect_err("invalid configuration");
        assert!(err.contains("tmuxx"), "{err}");
    }
}
