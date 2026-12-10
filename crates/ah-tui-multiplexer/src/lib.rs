// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! agent-harbor specific multiplexer abstractions
//!
//! This crate provides AH-specific functionality on top of the low-level
//! multiplexer trait, including standard layouts and task management.

pub mod attach_placement;
pub mod session_launcher;
#[cfg(test)]
mod split_model;
pub mod task_manager_init;
#[cfg(all(test, unix))]
mod test_tmux;
pub mod view_placement;
pub mod workspace_tool_placement;

pub use attach_placement::{
    ATTACH_SESSION_MARKER, AttachPlacement, AttachPlacementRequest, attach_window_title,
    find_attach_placement, find_marked_placement, open_or_focus_attach,
};
pub use session_launcher::{LaunchedSession, SessionLauncher};
pub use task_manager_init::{
    MultiplexerChoice, TaskManagerConfig, build_multiplexer, build_user_multiplexer,
    create_dashboard_task_manager, create_local_task_manager,
    create_local_task_manager_with_multiplexer, create_session_viewer_task_manager,
    create_task_manager_no_recording, determine_multiplexer_choice, resolve_user_multiplexer_type,
};
pub use view_placement::{
    SIDE_SPLIT_MARKER, SideSplitTarget, ViewPlacement, outer_multiplexer_can_split,
    plan_side_split, split_beside_viewer, split_direction_for_split_mode,
    view_placement_for_split_mode, viewer_anchor_pane,
};
pub use workspace_tool_placement::{
    ToolOpeningMode, ToolPaneCommand, ToolPaneLayout, WORKSPACE_TOOL_MARKER,
    WorkspaceToolPlacement, WorkspaceToolRequest, open_or_focus_workspace_tool,
    tool_pane_command_line, tool_pane_script, workspace_tool_marker_value,
    workspace_tool_window_title,
};

use ah_mux_core::{SplitMode, *};
use std::collections::HashMap;

/// Handle to a multiplexer session with role-based pane management
#[derive(Debug, Clone)]
pub struct LayoutHandle {
    pub window_id: WindowId,
    pub panes: HashMap<PaneRole, PaneId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaneRole {
    Editor, // Left pane: editor or terminal
    Agent,  // Right pane: agent activity and logs
    Logs,   // Optional bottom pane for logs
}

/// Standard AH layout configuration
#[derive(Debug, Clone)]
pub struct LayoutConfig<'a> {
    pub task_id: &'a str,
    pub working_dir: &'a std::path::Path,
    pub editor_cmd: Option<&'a str>, // None disables the editor pane.
    pub agent_cmd: &'a str,
    pub log_cmd: Option<&'a str>, // Optional separate log command
    pub split_mode: SplitMode,    // How to split the view
    pub focus: bool,              // Whether to switch focus to the new task window/pane
    /// Environment variables to inject into the new panes.
    /// This is particularly important for PATH to ensure agent binaries are found.
    pub env: Option<Vec<(String, String)>>,
    /// Title of a newly opened window. `None` uses the task convention
    /// `ah-task-<task_id>`, which [`AwMultiplexer::find_task_layout`] searches
    /// for.
    pub title: Option<&'a str>,
}

impl LayoutConfig<'_> {
    /// The title a window opened for this layout gets.
    pub fn window_title(&self) -> String {
        self.title
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("ah-task-{}", self.task_id))
    }
}

/// The outcome of [`AwMultiplexer::place_task_layout`].
#[derive(Debug, Clone)]
pub struct PlacedLayout {
    pub layout: LayoutHandle,
    /// Why a requested split was not possible, when the layout was opened in
    /// a new window instead.
    pub split_fallback: Option<String>,
}

#[derive(thiserror::Error, Debug)]
pub enum AwMuxError {
    #[error("multiplexer error: {0}")]
    Mux(#[from] MuxError),
    #[error("layout error: {0}")]
    Layout(String),
    #[error("configuration error: {0}")]
    Config(String),
    /// A session id that would name a multiplexer window or pane is not
    /// shaped like one ([`ah_domain_types::session_id`]); nothing was placed.
    #[error(transparent)]
    InvalidSessionId(#[from] ah_domain_types::session_id::InvalidSessionId),
}

/// AH-specific multiplexer adapter
pub struct AwMultiplexer<M: Multiplexer> {
    mux: M,
}

impl<M: Multiplexer> AwMultiplexer<M> {
    pub fn new(mux: M) -> Self {
        Self { mux }
    }

    pub fn inner(&self) -> &M {
        &self.mux
    }

    pub fn inner_mut(&mut self) -> &mut M {
        &mut self.mux
    }

    /// Build CommandOptions with environment variables from LayoutConfig.
    /// Converts owned (String, String) pairs to borrowed (&str, &str) for CommandOptions.
    fn build_command_options<'a>(
        &self,
        config: &'a LayoutConfig<'a>,
        env_slice: &'a [(&'a str, &'a str)],
    ) -> CommandOptions<'a> {
        CommandOptions {
            cwd: Some(config.working_dir),
            env: if env_slice.is_empty() {
                None
            } else {
                Some(env_slice)
            },
        }
    }

    /// Place a layout the way the TUI dashboard's session launcher does — the
    /// one `SplitMode` → placement algorithm every caller shares (the
    /// dashboard launcher and `ah session attach --split`):
    ///
    /// - `None` opens a new full window titled [`LayoutConfig::window_title`];
    /// - `Horizontal` / `Vertical` / `Auto` split the window this process runs
    ///   in ([`view_placement_for_split_mode`] gives the direction);
    /// - a split that cannot be made (the process does not run inside a pane
    ///   of this multiplexer, the backend refused) falls back to a new window
    ///   rather than failing, and says why in [`PlacedLayout::split_fallback`].
    pub fn place_task_layout(&self, config: &LayoutConfig) -> Result<PlacedLayout, AwMuxError> {
        match self.create_task_layout(config) {
            Ok(layout) => Ok(PlacedLayout {
                layout,
                split_fallback: None,
            }),
            Err(err) if !matches!(config.split_mode, SplitMode::None) => {
                tracing::warn!(
                    task_id = %config.task_id,
                    error = %err,
                    "Split layout failed; falling back to a new window"
                );
                let fallback = LayoutConfig {
                    split_mode: SplitMode::None,
                    ..config.clone()
                };
                Ok(PlacedLayout {
                    layout: self.create_task_layout(&fallback)?,
                    split_fallback: Some(err.to_string()),
                })
            }
            Err(err) => Err(err),
        }
    }

    /// Create a standard AH task layout with optional editor and agent panes.
    /// The split_mode determines how the view is split.
    pub fn create_task_layout(&self, config: &LayoutConfig) -> Result<LayoutHandle, AwMuxError> {
        let title = config.window_title();
        let mux_id = self.mux.id();
        let is_tilix = mux_id == "tilix";

        // Tilix requires special handling because:
        // 1. It doesn't support run_command() on existing panes
        // 2. Commands must be specified at pane creation time via --command
        // 3. The first window must be created with the initial command
        if is_tilix {
            return self.create_task_layout_tilix(config);
        }

        if config.editor_cmd.is_none() {
            return self.create_agent_only_layout(config, &title);
        }

        // Convert owned env vars to borrowed slices for CommandOptions
        let env_owned: Vec<(String, String)> = config.env.clone().unwrap_or_default();
        let env_refs: Vec<(&str, &str)> =
            env_owned.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let env_slice: &[(&str, &str)] = &env_refs;
        let cmd_opts = self.build_command_options(config, env_slice);

        let (window_id, editor_pane) = match config.split_mode {
            SplitMode::None => {
                // Create new window with editor command via init_command
                // Using init_command ensures environment variables are properly injected
                let editor_cmd = config.editor_cmd.unwrap_or("bash");
                let window_opts = WindowOptions {
                    title: Some(&title),
                    cwd: Some(config.working_dir),
                    profile: None,
                    init_command: Some(editor_cmd),
                    focus: config.focus,
                    env: if env_slice.is_empty() {
                        None
                    } else {
                        Some(env_slice)
                    },
                };
                let window_id = self.mux.open_window(&window_opts)?;

                // The window_id is the initial pane ID for new windows
                let editor_pane = window_id.clone();

                (window_id, editor_pane)
            }
            SplitMode::Auto | SplitMode::Horizontal | SplitMode::Vertical => {
                // Get current pane to split from
                let current_pane = self.mux.current_pane()?.ok_or_else(|| {
                    AwMuxError::Layout(
                        "Not running in a multiplexer pane, cannot create split view".to_string(),
                    )
                })?;

                // Get the window that contains this pane
                let window_id = self.mux.current_window()?.ok_or_else(|| {
                    AwMuxError::Layout(
                        "Not running in a multiplexer window, cannot create split view".to_string(),
                    )
                })?;

                // Determine split direction for the editor pane
                let split_direction = match config.split_mode {
                    SplitMode::Horizontal => SplitDirection::Horizontal,
                    SplitMode::Vertical => SplitDirection::Vertical,
                    SplitMode::Auto => SplitDirection::Auto,
                    SplitMode::None => unreachable!(),
                };

                // Split from the current pane to create the editor pane
                let editor_cmd = config.editor_cmd.unwrap_or("bash");
                let editor_pane = self.mux.split_pane(
                    None,
                    Some(&current_pane), // Split from the current pane
                    split_direction,
                    Some(50), // 50/50 split initially
                    &cmd_opts,
                    Some(editor_cmd),
                )?;

                (window_id, editor_pane)
            }
        };

        let mut panes = HashMap::new();
        panes.insert(PaneRole::Editor, editor_pane.clone());

        // Split for agent pane from the editor pane
        let split_direction = match config.split_mode {
            SplitMode::Horizontal => SplitDirection::Horizontal,
            SplitMode::Vertical => SplitDirection::Vertical,
            SplitMode::Auto | SplitMode::None => SplitDirection::Auto,
        };

        let agent_pane = self.mux.split_pane(
            None,               // Split the current window
            Some(&editor_pane), // Split from the editor pane
            split_direction,
            Some(30), // 70% for editor, 30% for agent
            &cmd_opts,
            Some(config.agent_cmd),
        )?;
        panes.insert(PaneRole::Agent, agent_pane);

        // Optional log pane at bottom
        if let Some(log_cmd) = config.log_cmd {
            let log_pane = self.mux.split_pane(
                None, // Split the current window
                Some(&panes[&PaneRole::Agent]),
                SplitDirection::Vertical, // Always vertical for logs (bottom)
                Some(70),                 // 70% agent, 30% logs
                &cmd_opts,
                Some(log_cmd),
            )?;
            panes.insert(PaneRole::Logs, log_pane);
        }

        // Handle focus switching if requested
        if config.focus {
            // Focus on the agent pane by default for new tasks
            if let Some(agent_pane) = panes.get(&PaneRole::Agent) {
                let _ = self.mux.focus_pane(agent_pane);
            } else {
                // If no agent pane, focus the window
                let _ = self.mux.focus_window(&window_id);
            }
        }

        Ok(LayoutHandle { window_id, panes })
    }

    /// Create a task layout specifically for Tilix
    ///
    /// Tilix has special requirements:
    /// - Cannot run commands in existing panes (no run_command support)
    /// - Must specify commands at pane creation time via --command parameter
    fn create_task_layout_tilix(&self, config: &LayoutConfig) -> Result<LayoutHandle, AwMuxError> {
        let title = config.window_title();

        // Convert owned env vars to borrowed slices for CommandOptions
        let env_owned: Vec<(String, String)> = config.env.clone().unwrap_or_default();
        let env_refs: Vec<(&str, &str)> =
            env_owned.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let env_slice: &[(&str, &str)] = &env_refs;
        let cmd_opts = self.build_command_options(config, env_slice);

        if config.editor_cmd.is_none() {
            let mut panes = HashMap::new();
            let (window_id, _agent_pane) = match config.split_mode {
                SplitMode::None => {
                    let window_opts = WindowOptions {
                        title: Some(&title),
                        cwd: Some(config.working_dir),
                        profile: None,
                        init_command: Some(config.agent_cmd),
                        focus: config.focus,
                        env: if env_slice.is_empty() {
                            None
                        } else {
                            Some(env_slice)
                        },
                    };
                    let wid = self.mux.open_window(&window_opts)?;
                    let agent_pane = wid.clone();
                    panes.insert(PaneRole::Agent, agent_pane.clone());

                    (wid, agent_pane)
                }
                SplitMode::Auto | SplitMode::Horizontal | SplitMode::Vertical => {
                    let split_direction = match config.split_mode {
                        SplitMode::Horizontal => SplitDirection::Horizontal,
                        SplitMode::Vertical => SplitDirection::Vertical,
                        SplitMode::Auto => SplitDirection::Auto,
                        SplitMode::None => unreachable!(),
                    };

                    let agent_pane = self.mux.split_pane(
                        None,
                        None,
                        split_direction,
                        None,
                        &cmd_opts,
                        Some(config.agent_cmd),
                    )?;
                    panes.insert(PaneRole::Agent, agent_pane.clone());

                    (agent_pane.clone(), agent_pane)
                }
            };

            if let Some(log_cmd) = config.log_cmd {
                let log_pane = self.mux.split_pane(
                    None,
                    None,
                    SplitDirection::Vertical,
                    None,
                    &cmd_opts,
                    Some(log_cmd),
                )?;
                panes.insert(PaneRole::Logs, log_pane);
            }

            return Ok(LayoutHandle { window_id, panes });
        }

        let editor_cmd = config.editor_cmd.unwrap_or("bash");

        let mut panes = HashMap::new();

        // Handle split mode
        let window_id = match config.split_mode {
            SplitMode::None => {
                // Create a new window with the editor command
                let window_opts = WindowOptions {
                    title: Some(&title),
                    cwd: Some(config.working_dir),
                    profile: None,
                    init_command: Some(editor_cmd), // Use init_command for the initial command
                    focus: config.focus,
                    env: if env_slice.is_empty() {
                        None
                    } else {
                        Some(env_slice)
                    },
                };
                let wid = self.mux.open_window(&window_opts)?;

                // The first pane is the editor pane (window itself)
                let editor_pane = wid.clone();
                panes.insert(PaneRole::Editor, editor_pane);

                wid
            }
            SplitMode::Auto | SplitMode::Horizontal | SplitMode::Vertical => {
                // Determine split direction for editor pane
                let split_direction = match config.split_mode {
                    SplitMode::Horizontal => SplitDirection::Horizontal,
                    SplitMode::Vertical => SplitDirection::Vertical,
                    SplitMode::Auto => SplitDirection::Auto,
                    SplitMode::None => unreachable!(),
                };

                // Create editor pane via split with the editor command
                let editor_pane = self.mux.split_pane(
                    None,
                    None, // Split from the current active pane
                    split_direction,
                    None, // Tilix doesn't support percentage sizing via CLI
                    &cmd_opts,
                    Some(editor_cmd), // Must provide command at split time for Tilix
                )?;
                panes.insert(PaneRole::Editor, editor_pane.clone());

                editor_pane
            }
        };

        // Determine split direction
        let split_direction = match config.split_mode {
            SplitMode::Horizontal => SplitDirection::Horizontal,
            SplitMode::Vertical => SplitDirection::Vertical,
            SplitMode::Auto | SplitMode::None => SplitDirection::Auto,
        };

        // Split for agent pane with the agent command
        let agent_pane = self.mux.split_pane(
            None,
            None,
            split_direction,
            None, // Tilix doesn't support percentage sizing via CLI
            &cmd_opts,
            Some(config.agent_cmd), // Must provide command at split time for Tilix
        )?;
        panes.insert(PaneRole::Agent, agent_pane);

        // Optional log pane at bottom
        if let Some(log_cmd) = config.log_cmd {
            let log_pane = self.mux.split_pane(
                None,
                None,
                SplitDirection::Vertical, // Always vertical for logs (bottom)
                None,                     // Tilix doesn't support percentage sizing via CLI
                &cmd_opts,
                Some(log_cmd), // Must provide command at split time for Tilix
            )?;
            panes.insert(PaneRole::Logs, log_pane);
        }

        // Note: Tilix doesn't support programmatic pane/window focusing via CLI
        // Window manager handles focus, so we skip focus operations for Tilix

        Ok(LayoutHandle { window_id, panes })
    }
    /// Find an existing task layout by task ID
    pub fn find_task_layout(&self, task_id: &str) -> Result<Option<LayoutHandle>, AwMuxError> {
        let title_substr = format!("ah-task-{}", task_id);
        let windows = self.mux.list_windows(Some(&title_substr))?;

        if windows.is_empty() {
            return Ok(None);
        }

        // Use the first matching window
        let window_id = windows.into_iter().next().unwrap();
        let panes = self.mux.list_panes(&window_id)?;

        // Try to identify panes by role (this is best-effort)
        let mut pane_map = HashMap::new();

        if panes.len() == 1 {
            pane_map.insert(PaneRole::Agent, panes[0].clone());
            return Ok(Some(LayoutHandle {
                window_id,
                panes: pane_map,
            }));
        }

        // For now, assume standard layout: pane .1 = editor, .2 = agent
        for pane in panes {
            if pane.ends_with(".1") {
                pane_map.insert(PaneRole::Editor, pane);
            } else if pane.ends_with(".2") && !pane.ends_with(".3") {
                pane_map.insert(PaneRole::Agent, pane);
            } else if pane.ends_with(".3") {
                pane_map.insert(PaneRole::Logs, pane);
            }
        }

        Ok(Some(LayoutHandle {
            window_id,
            panes: pane_map,
        }))
    }

    /// Focus an existing task layout
    pub fn focus_task_layout(&self, layout: &LayoutHandle) -> Result<(), AwMuxError> {
        self.mux.focus_window(&layout.window_id)?;
        // Focus the agent pane by default
        if let Some(agent_pane) = layout.panes.get(&PaneRole::Agent) {
            self.mux.focus_pane(agent_pane)?;
        }
        Ok(())
    }

    /// Send text to a specific pane in a layout
    pub fn send_to_pane(
        &self,
        layout: &LayoutHandle,
        role: PaneRole,
        text: &str,
    ) -> Result<(), AwMuxError> {
        if let Some(pane_id) = layout.panes.get(&role) {
            self.mux.send_text(pane_id, text)?;
        }
        Ok(())
    }

    fn create_agent_only_layout(
        &self,
        config: &LayoutConfig,
        title: &str,
    ) -> Result<LayoutHandle, AwMuxError> {
        // Convert owned env vars to borrowed slices for CommandOptions and WindowOptions
        let env_owned: Vec<(String, String)> = config.env.clone().unwrap_or_default();
        let env_refs: Vec<(&str, &str)> =
            env_owned.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let env_slice: &[(&str, &str)] = &env_refs;
        let cmd_opts = self.build_command_options(config, env_slice);

        let (window_id, agent_pane) = match config.split_mode {
            SplitMode::None => {
                // Use init_command instead of run_command so environment variables are
                // properly injected via tmux's -e flag. run_command uses send-keys which
                // doesn't support environment injection.
                let window_opts = WindowOptions {
                    title: Some(title),
                    cwd: Some(config.working_dir),
                    profile: None,
                    init_command: Some(config.agent_cmd),
                    focus: config.focus,
                    env: if env_slice.is_empty() {
                        None
                    } else {
                        Some(env_slice)
                    },
                };
                let window_id = self.mux.open_window(&window_opts)?;

                // Resolve the real pane ID instead of using the window target directly.
                // A freshly created window has exactly one pane. Using the true pane ID
                // ensures that subsequent per-pane operations (tagging, remain-on-exit)
                // target the correct pane and are not subject to tmux's "active pane"
                // resolution, which can race when multiple agents start concurrently.
                //
                // A backend that cannot list panes (GNU screen, whose windows
                // are what its regions show) identifies the window's only
                // pane by the window itself; failing here would leave the
                // window just opened behind without reporting it.
                let agent_pane = match self.mux.list_panes(&window_id) {
                    Ok(panes) => panes.into_iter().next(),
                    Err(MuxError::NotAvailable(_)) => None,
                    Err(err) => return Err(err.into()),
                }
                .unwrap_or_else(|| window_id.clone());

                (window_id, agent_pane)
            }
            SplitMode::Auto | SplitMode::Horizontal | SplitMode::Vertical => {
                let current_pane = self.mux.current_pane()?.ok_or_else(|| {
                    AwMuxError::Layout(
                        "Not running in a multiplexer pane, cannot create split view".to_string(),
                    )
                })?;

                let window_id = self.mux.current_window()?.ok_or_else(|| {
                    AwMuxError::Layout(
                        "Not running in a multiplexer window, cannot create split view".to_string(),
                    )
                })?;

                let split_direction = match config.split_mode {
                    SplitMode::Horizontal => SplitDirection::Horizontal,
                    SplitMode::Vertical => SplitDirection::Vertical,
                    SplitMode::Auto => SplitDirection::Auto,
                    SplitMode::None => unreachable!(),
                };

                let agent_pane = self.mux.split_pane(
                    None,
                    Some(&current_pane),
                    split_direction,
                    Some(50),
                    &cmd_opts,
                    Some(config.agent_cmd),
                )?;

                (window_id, agent_pane)
            }
        };

        let mut panes = HashMap::new();
        panes.insert(PaneRole::Agent, agent_pane.clone());

        if let Some(log_cmd) = config.log_cmd {
            let log_pane = self.mux.split_pane(
                None,
                Some(&agent_pane),
                SplitDirection::Vertical,
                Some(70),
                &cmd_opts,
                Some(log_cmd),
            )?;
            panes.insert(PaneRole::Logs, log_pane);
        }

        if config.focus {
            if let Some(agent_pane) = panes.get(&PaneRole::Agent) {
                let _ = self.mux.focus_pane(agent_pane);
            } else {
                let _ = self.mux.focus_window(&window_id);
            }
        }

        Ok(LayoutHandle { window_id, panes })
    }
}

/// Get the default multiplexer for the current system
pub fn default_multiplexer() -> Result<Box<dyn Multiplexer + Send + Sync>, AwMuxError> {
    // This will be implemented when ah-mux provides the multiplexer implementations
    Err(AwMuxError::Config(
        "No multiplexer implementations available yet".to_string(),
    ))
}

/// Get a multiplexer by name
pub fn multiplexer_by_name(_name: &str) -> Result<Box<dyn Multiplexer + Send + Sync>, AwMuxError> {
    // This will be implemented when ah-mux provides the multiplexer implementations
    Err(AwMuxError::Config(
        "No multiplexer implementations available yet".to_string(),
    ))
}
