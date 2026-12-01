// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The workspace tools the session TUI opens beside a task: a terminal, the
//! configured VCS changes viewer and the configured editor, each in the
//! task's workspace (`specs/TUI-PRD.md` § Task Window and Workspace Tools,
//! TWT-AREQ2).
//!
//! The session TUI reaches them as the live recorder's leader followers `t`,
//! `g` and `e` (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ2), from its
//! command palette, which also offers "Open another …" for each, and from the
//! status row's `tools` chips in every session viewer
//! (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ13), all through
//! [`open_workspace_tool`]. It does not
//! know how a tool is started: it hands the request to a [`WorkspaceTools`]
//! port. The port's implementation builds the tool's command from the
//! `[workspace-tools]` configuration (`specs/Configuration.md`), runs it
//! through `ah session run` in the session's runtime and places it in a new
//! multiplexer window or the viewer's side split; that implementation is a
//! later milestone's (`milestones/2026-11-17-TUI-Workspace-Tools.milestones.org`
//! M3). Until it lands the live recorder is given
//! [`UnconfiguredWorkspaceTools`], under which every tool reports that it is
//! not configured.

use std::fmt;

use crate::settings::KeyboardOperation;

/// One of the three workspace tools (TWT-AREQ2's table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkspaceTool {
    /// An interactive shell in the task's workspace
    /// (`workspace-tools.terminal`).
    Terminal,
    /// A VCS changes viewer on the task's branch, e.g. `lazygit`
    /// (`workspace-tools.changes`).
    Changes,
    /// The configured editor on the workspace (`workspace-tools.editor`).
    Editor,
}

impl WorkspaceTool {
    /// Every tool, in the order the leader-mode row and the status row list
    /// them (`specs/Session-Viewer-Status-Bar.md` § Leader mode, SVSB-AREQ13).
    pub const ALL: [WorkspaceTool; 3] = [
        WorkspaceTool::Terminal,
        WorkspaceTool::Changes,
        WorkspaceTool::Editor,
    ];

    /// The configuration key that names the tool's command
    /// (`specs/Configuration.md` § `[workspace-tools]`): the key a "not
    /// configured" report tells the user to set.
    pub fn config_key(self) -> &'static str {
        match self {
            WorkspaceTool::Terminal => "workspace-tools.terminal",
            WorkspaceTool::Changes => "workspace-tools.changes",
            WorkspaceTool::Editor => "workspace-tools.editor",
        }
    }

    /// The tool's short label after its key in the leader-mode row and the
    /// `tools` chips (`t Shell`, `g Changes`, `e Editor`; SVSB-AREQ13).
    pub fn label(self) -> &'static str {
        match self {
            WorkspaceTool::Terminal => "Shell",
            WorkspaceTool::Changes => "Changes",
            WorkspaceTool::Editor => "Editor",
        }
    }

    /// The tool's name in a sentence ("Changes viewer not configured: …").
    pub fn name(self) -> &'static str {
        match self {
            WorkspaceTool::Terminal => "Terminal",
            WorkspaceTool::Changes => "Changes viewer",
            WorkspaceTool::Editor => "Editor",
        }
    }

    /// The operation that opens the tool, or focuses the one already open
    /// (`keys:open-workspace-*`, the leader followers `t`, `g`, `e`).
    pub fn open_operation(self) -> KeyboardOperation {
        match self {
            WorkspaceTool::Terminal => KeyboardOperation::OpenWorkspaceTerminal,
            WorkspaceTool::Changes => KeyboardOperation::OpenWorkspaceChanges,
            WorkspaceTool::Editor => KeyboardOperation::OpenWorkspaceEditor,
        }
    }

    /// The operation that opens another instance of the tool
    /// (`keys:open-new-workspace-*`, palette only, no default key).
    pub fn open_new_operation(self) -> KeyboardOperation {
        match self {
            WorkspaceTool::Terminal => KeyboardOperation::OpenNewWorkspaceTerminal,
            WorkspaceTool::Changes => KeyboardOperation::OpenNewWorkspaceChanges,
            WorkspaceTool::Editor => KeyboardOperation::OpenNewWorkspaceEditor,
        }
    }

    /// The tool and the kind of opening `operation` asks for; `None` for an
    /// operation that is not a workspace tool's.
    pub fn for_operation(operation: KeyboardOperation) -> Option<(WorkspaceTool, ToolOpening)> {
        WorkspaceTool::ALL.into_iter().find_map(|tool| {
            if operation == tool.open_operation() {
                Some((tool, ToolOpening::OpenOrFocus))
            } else if operation == tool.open_new_operation() {
                Some((tool, ToolOpening::OpenNew))
            } else {
                None
            }
        })
    }
}

/// How a tool is opened (TWT-AREQ2, "Pressing the key again focuses the tool
/// already open").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolOpening {
    /// The tool's key (`t`, `g`, `e`): focus the tool already open for this
    /// session, found again by its marker even after the session TUI
    /// restarted, or open it when none is.
    OpenOrFocus,
    /// The palette's "Open another …": open a further instance even when one
    /// is open.
    OpenNew,
}

/// Why a tool did not open. Its [`fmt::Display`] is what the status row says
/// in the notice's place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceToolError {
    /// No command is configured for the tool: "its key reports 'not
    /// configured' with the key to set" (TWT-AREQ2).
    NotConfigured(WorkspaceTool),
    /// The tool is configured, but opening or focusing it failed; `message`
    /// says why, for the user.
    Failed {
        tool: WorkspaceTool,
        message: String,
    },
}

impl fmt::Display for WorkspaceToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WorkspaceToolError::NotConfigured(tool) => {
                write!(
                    f,
                    "{} not configured: set {}",
                    tool.name(),
                    tool.config_key()
                )
            }
            WorkspaceToolError::Failed { tool, message } => {
                write!(f, "{} did not open: {message}", tool.name())
            }
        }
    }
}

impl std::error::Error for WorkspaceToolError {}

/// The port through which the session TUI opens the workspace tools
/// (TWT-AREQ2). The TUI owns the keys and what the status row says; the
/// implementation owns the configuration, the command and the placement.
///
/// The TUI asks [`Self::is_configured`] before it lists a tool (the
/// leader-mode row lists a tool's follower only while it is configured,
/// `specs/Session-Viewer-Status-Bar.md` § Leader mode) and before it opens
/// one: an unconfigured tool is reported as
/// [`WorkspaceToolError::NotConfigured`] without calling [`Self::open`].
pub trait WorkspaceTools: Send {
    /// Whether a command is configured for `tool` (`workspace-tools.<tool>`
    /// set, or its default resolved: the terminal and the editor have
    /// defaults, the changes viewer has none).
    fn is_configured(&self, tool: WorkspaceTool) -> bool;

    /// Open `tool` in the session's workspace as `opening` asks: focus the
    /// one already open or open it ([`ToolOpening::OpenOrFocus`]), or open
    /// another ([`ToolOpening::OpenNew`]). It returns once the request is
    /// handed on; a tool's own run and exit are the implementation's.
    fn open(&mut self, tool: WorkspaceTool, opening: ToolOpening)
    -> Result<(), WorkspaceToolError>;

    /// The configured tools, in [`WorkspaceTool::ALL`]'s order.
    fn configured(&self) -> Vec<WorkspaceTool> {
        WorkspaceTool::ALL
            .into_iter()
            .filter(|tool| self.is_configured(*tool))
            .collect()
    }
}

/// Open `tool` through `tools` as `opening` asks, the one way every entry
/// point of the session TUI does it: the live recorder's followers `t`, `g`,
/// `e` and its palette, and a click on a `tools` chip of the status row in
/// any viewer (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ13: "a click on
/// a chip does what its key does"). A tool with no command configured is not
/// handed to the port: it is reported as [`WorkspaceToolError::NotConfigured`]
/// (TWT-AREQ2), as is a failure the port reports. The caller says the error
/// in the status row.
pub fn open_workspace_tool(
    tools: &mut dyn WorkspaceTools,
    tool: WorkspaceTool,
    opening: ToolOpening,
) -> Result<(), WorkspaceToolError> {
    if tools.is_configured(tool) {
        tools.open(tool, opening)
    } else {
        Err(WorkspaceToolError::NotConfigured(tool))
    }
}

/// The port with no tool configured: every tool reports
/// [`WorkspaceToolError::NotConfigured`]. The live recorder runs with it until
/// the `[workspace-tools]` implementation is injected (the plan's M3).
#[derive(Debug, Clone, Copy, Default)]
pub struct UnconfiguredWorkspaceTools;

impl WorkspaceTools for UnconfiguredWorkspaceTools {
    fn is_configured(&self, _tool: WorkspaceTool) -> bool {
        false
    }

    fn open(
        &mut self,
        tool: WorkspaceTool,
        _opening: ToolOpening,
    ) -> Result<(), WorkspaceToolError> {
        Err(WorkspaceToolError::NotConfigured(tool))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each tool maps to its two operations and back, and nothing else maps
    /// to a tool.
    #[test]
    fn operations_round_trip() {
        for tool in WorkspaceTool::ALL {
            assert_eq!(
                WorkspaceTool::for_operation(tool.open_operation()),
                Some((tool, ToolOpening::OpenOrFocus))
            );
            assert_eq!(
                WorkspaceTool::for_operation(tool.open_new_operation()),
                Some((tool, ToolOpening::OpenNew))
            );
        }
        assert_eq!(
            WorkspaceTool::for_operation(KeyboardOperation::SwitchToAhTui),
            None
        );
    }

    /// The not-configured report names the key to set (TWT-AREQ2).
    #[test]
    fn not_configured_names_the_key() {
        assert_eq!(
            WorkspaceToolError::NotConfigured(WorkspaceTool::Changes).to_string(),
            "Changes viewer not configured: set workspace-tools.changes"
        );
        let mut tools = UnconfiguredWorkspaceTools;
        assert!(tools.configured().is_empty());
        assert_eq!(
            tools.open(WorkspaceTool::Editor, ToolOpening::OpenNew),
            Err(WorkspaceToolError::NotConfigured(WorkspaceTool::Editor))
        );
    }

    /// A port that configures only the terminal and counts its openings.
    struct TerminalOnly {
        opened: Vec<(WorkspaceTool, ToolOpening)>,
    }

    impl WorkspaceTools for TerminalOnly {
        fn is_configured(&self, tool: WorkspaceTool) -> bool {
            tool == WorkspaceTool::Terminal
        }

        fn open(
            &mut self,
            tool: WorkspaceTool,
            opening: ToolOpening,
        ) -> Result<(), WorkspaceToolError> {
            self.opened.push((tool, opening));
            Ok(())
        }
    }

    /// `open_workspace_tool` hands a configured tool to the port with the
    /// opening asked for, and reports an unconfigured one without calling
    /// the port (TWT-AREQ2).
    #[test]
    fn open_workspace_tool_asks_the_port_only_for_a_configured_tool() {
        let mut tools = TerminalOnly { opened: Vec::new() };
        assert_eq!(
            open_workspace_tool(
                &mut tools,
                WorkspaceTool::Terminal,
                ToolOpening::OpenOrFocus
            ),
            Ok(())
        );
        assert_eq!(
            open_workspace_tool(&mut tools, WorkspaceTool::Editor, ToolOpening::OpenOrFocus),
            Err(WorkspaceToolError::NotConfigured(WorkspaceTool::Editor))
        );
        assert_eq!(
            tools.opened,
            vec![(WorkspaceTool::Terminal, ToolOpening::OpenOrFocus)]
        );
        assert_eq!(tools.configured(), vec![WorkspaceTool::Terminal]);
    }
}
