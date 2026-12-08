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
//! port. [`SessionWorkspaceTools`] is the port's implementation
//! (`milestones/2026-11-17-TUI-Workspace-Tools.milestones.org` M3): it builds
//! the tool's command from the `[workspace-tools]` configuration
//! (`specs/Configuration.md`), runs it through `ah session run` in the
//! session's runtime and places it in the multiplexer the viewer runs in (a
//! new window, or the viewer's side split), or, with no external
//! multiplexer, asks the viewer to host it as a view of its own
//! ([`ToolOpened::InViewer`]). [`UnconfiguredWorkspaceTools`] reports every
//! tool not configured; it is the default of a viewer no launcher gave a
//! port.

use std::fmt;
use std::path::{Path, PathBuf};

use ah_config_types::workspace_tools::{
    TemplateValues, WorkspaceToolPlacement, WorkspaceTools as ResolvedWorkspaceTools,
    expand_template,
};
use ah_domain_types::SplitMode;
use ah_mux_core::Multiplexer;
use ah_tui_multiplexer::{
    ToolOpeningMode, ToolPaneCommand, ToolPaneLayout, WorkspaceToolRequest,
    open_or_focus_workspace_tool, split_direction_for_split_mode, tool_pane_command_line,
    tool_pane_script,
};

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

    /// The tool's name in its pane marker (`@ah_workspace_tool=<session>:<tool>`,
    /// TWT-AREQ2) and its window title: the last part of its configuration
    /// key.
    pub fn marker_name(self) -> &'static str {
        match self {
            WorkspaceTool::Terminal => "terminal",
            WorkspaceTool::Changes => "changes",
            WorkspaceTool::Editor => "editor",
        }
    }

    /// The same tool in the configuration's terms.
    fn configured_tool(self) -> ah_config_types::workspace_tools::WorkspaceTool {
        use ah_config_types::workspace_tools::WorkspaceTool as Configured;
        match self {
            WorkspaceTool::Terminal => Configured::Terminal,
            WorkspaceTool::Changes => Configured::Changes,
            WorkspaceTool::Editor => Configured::Editor,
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

/// What an opening that succeeded did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolOpened {
    /// The port opened or focused the tool itself, in the multiplexer the
    /// viewer runs in.
    Placed,
    /// The port opened the tool in the multiplexer, but marking its pane
    /// failed: the tool runs, but its key cannot find it again (it opens
    /// another). The viewer says so in the status row
    /// ([`unmarked_tool_notice`]; TWT-AREQ2, operator decision 2026-12-03);
    /// the failure is in the log too.
    PlacedUnmarked,
    /// There is no external multiplexer to open it in: the viewer hosts the
    /// tool as a view of its own (TWT-AREQ2: "a full-screen `ah-mux-ah` view
    /// reached through the status-bar view switcher", or its side split).
    InViewer(HostedTool),
}

/// What the status row says, in the notice's place, for a tool that opened
/// in the multiplexer but whose pane could not be marked
/// ([`ToolOpened::PlacedUnmarked`]).
pub fn unmarked_tool_notice(tool: WorkspaceTool) -> String {
    format!(
        "{} opened, but cannot be refocused: its pane could not be marked",
        tool.name()
    )
}

/// A tool the viewer runs in a pane of its own built-in multiplexer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedTool {
    /// Which tool: the viewer focuses this view when the tool's key is
    /// pressed again while it is open.
    pub tool: WorkspaceTool,
    /// The view's title in the view switcher.
    pub title: String,
    /// The program the pane runs, and its arguments.
    pub program: String,
    pub args: Vec<String>,
    /// `none` for a full-screen view (`placement = new-window`), else the
    /// side split's direction (`placement = split`).
    pub split_mode: SplitMode,
}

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
    /// handed on; a tool's own run and exit are the implementation's. A tool
    /// the viewer is to host itself is returned as [`ToolOpened::InViewer`].
    fn open(
        &mut self,
        tool: WorkspaceTool,
        opening: ToolOpening,
    ) -> Result<ToolOpened, WorkspaceToolError>;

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
) -> Result<ToolOpened, WorkspaceToolError> {
    if tools.is_configured(tool) {
        tools.open(tool, opening)
    } else {
        Err(WorkspaceToolError::NotConfigured(tool))
    }
}

/// The port with no tool configured: every tool reports
/// [`WorkspaceToolError::NotConfigured`]. A viewer that no launcher gave a
/// port runs with it.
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
    ) -> Result<ToolOpened, WorkspaceToolError> {
        Err(WorkspaceToolError::NotConfigured(tool))
    }
}

/// Where [`SessionWorkspaceTools`] opens a tool.
pub enum ToolTarget {
    /// The external multiplexer the viewer runs in (tmux, zellij, …): the
    /// tool opens in a new window or the viewer's side split there, marked
    /// so that it is found again.
    Multiplexer(Box<dyn Multiplexer + Send + Sync>),
    /// No external multiplexer (or Agent Harbor's own): the viewer hosts the
    /// tool itself ([`ToolOpened::InViewer`]).
    Viewer,
}

impl fmt::Debug for ToolTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ToolTarget::Multiplexer(mux) => write!(f, "Multiplexer({})", mux.id()),
            ToolTarget::Viewer => f.write_str("Viewer"),
        }
    }
}

/// What [`SessionWorkspaceTools`] knows of the session it opens tools for.
#[derive(Debug, Clone)]
pub struct ToolSession {
    /// The session id: `ah session run <id>`, the marker's first half and
    /// `{session}`.
    pub session_id: String,
    /// The session's workspace: `{workspace}`, and where `{branch}` is read.
    pub workspace: PathBuf,
    /// The `editor` key (`{editor}`).
    pub editor: String,
    /// The `ah` executable that runs `ah session run`.
    pub ah: PathBuf,
}

/// The [`WorkspaceTools`] port over `[workspace-tools]`
/// (`specs/TUI-PRD.md` § Task Window and Workspace Tools; M3 of the
/// TUI-Workspace-Tools plan).
///
/// A tool is configured when its command resolves (the terminal and the
/// editor always do, through their defaults; the changes viewer only when
/// `workspace-tools.changes` is set). Opening one expands its template
/// (`{workspace}`, `{branch}`, `{session}`, `{editor}`) and runs it as
/// `ah session run <session> --tty -- <command>`, which runs it in the
/// session's runtime with the user's own rights, in a pane that closes on
/// status 0 and otherwise shows the status until a key is pressed
/// ([`ah_tui_multiplexer::tool_pane_script`]). Under an external multiplexer
/// the pane is marked `<session>:<tool>`; the tool's key focuses the marked
/// pane when there is one, so nothing is remembered here and a restarted
/// TUI finds it too.
#[derive(Debug)]
pub struct SessionWorkspaceTools {
    tools: ResolvedWorkspaceTools,
    session: ToolSession,
    target: ToolTarget,
    /// The side split's direction (`session-viewer.side-split-direction`).
    split_mode: SplitMode,
}

impl SessionWorkspaceTools {
    /// The port for `session`, opening the `tools` [`WorkspaceToolsKeys::resolve`]d
    /// from the configuration at `target`, splitting in `split_mode`.
    ///
    /// [`WorkspaceToolsKeys::resolve`]: ah_config_types::workspace_tools::WorkspaceToolsKeys::resolve
    pub fn new(
        tools: ResolvedWorkspaceTools,
        session: ToolSession,
        target: ToolTarget,
        split_mode: SplitMode,
    ) -> Self {
        Self {
            tools,
            session,
            target,
            split_mode,
        }
    }

    /// The tool's command line: its template with the session's values.
    /// `{branch}` is read from the workspace only when the template names it.
    fn tool_command(&self, template: &str) -> String {
        let branch = if template.contains("{branch}") {
            workspace_branch(&self.session.workspace)
        } else {
            String::new()
        };
        let workspace = self.session.workspace.to_string_lossy();
        expand_template(
            template,
            &TemplateValues {
                workspace: &workspace,
                branch: &branch,
                session: &self.session.session_id,
                editor: &self.session.editor,
            },
        )
    }
}

/// The port for the session `session_id` whose workspace is `workspace`, as
/// the session TUI running in this terminal opens tools: `[workspace-tools]`
/// from the merged configuration (`specs/Configuration.md` §
/// `[workspace-tools]`; `tui-user-shell` as the terminal's alias), the
/// `editor` key and the side split's direction from `settings`, the
/// running `ah` executable for `ah session run`, and the external
/// multiplexer this process runs in, if any ([`ToolTarget`]).
///
/// A configuration that does not load leaves the section's defaults (a
/// terminal and an editor, no changes viewer): the TUI itself reports the
/// configuration's fault, and a tool is still a key away.
pub fn workspace_tools_for_this_terminal(
    settings: &crate::Settings,
    session_id: &str,
    workspace: PathBuf,
) -> SessionWorkspaceTools {
    use ah_config_types::workspace_tools::{WorkspaceToolsKeys, login_shell_from_env};
    let keys = config_core::load_all(&config_core::paths::discover_paths(None), None)
        .map_err(|error| anyhow::anyhow!("{error}"))
        .and_then(|resolved| config_core::extract::get::<WorkspaceToolsKeys>(&resolved.json))
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "[workspace-tools] not read; using its defaults");
            WorkspaceToolsKeys::default()
        });
    let ah = std::env::current_exe().unwrap_or_else(|error| {
        tracing::warn!(%error, "the running executable is unknown; tools run `ah` from PATH");
        PathBuf::from("ah")
    });
    SessionWorkspaceTools::new(
        keys.resolve(&login_shell_from_env()),
        ToolSession {
            session_id: session_id.to_string(),
            workspace,
            editor: settings.editor_program(),
            ah,
        },
        this_terminals_tool_target(),
        settings.side_split_direction(),
    )
}

/// The port a viewer of the session `session_id`, whose workspace is
/// `workspace`, opens its tools through: [`workspace_tools_for_this_terminal`],
/// or [`UnconfiguredWorkspaceTools`] when the viewer knows no session (a
/// recording with no session id has no session to run a tool in) or no
/// workspace, so every tool then reports that it is not configured.
pub fn workspace_tools_for_session(
    settings: &crate::Settings,
    session_id: Option<&str>,
    workspace: Option<PathBuf>,
) -> Box<dyn WorkspaceTools> {
    match (session_id, workspace) {
        (Some(session_id), Some(workspace)) => Box::new(workspace_tools_for_this_terminal(
            settings, session_id, workspace,
        )),
        (session_id, workspace) => {
            tracing::debug!(
                has_session_id = session_id.is_some(),
                has_workspace = workspace.is_some(),
                "workspace tools unavailable to this viewer"
            );
            Box::new(UnconfiguredWorkspaceTools)
        }
    }
}

/// Where tools open from this terminal: the external multiplexer this
/// process runs in (inside tmux, the tmux server and session of this pane,
/// not Agent Harbor's dashboard server), else the viewer itself.
fn this_terminals_tool_target() -> ToolTarget {
    use ah_tui_multiplexer::{
        MultiplexerChoice, build_user_multiplexer, determine_multiplexer_choice,
    };
    let choice = determine_multiplexer_choice(&ah_mux::detection::detect_terminal_environments());
    match choice {
        MultiplexerChoice::InSupportedMultiplexer(kind)
            if kind != ah_domain_types::MultiplexerType::Ah =>
        {
            match build_user_multiplexer(kind.clone()) {
                Ok(mux) => ToolTarget::Multiplexer(mux),
                Err(error) => {
                    tracing::warn!(%error, ?kind, "tools open in the viewer: no multiplexer");
                    ToolTarget::Viewer
                }
            }
        }
        _ => ToolTarget::Viewer,
    }
}

/// The branch checked out in `workspace`, or empty when there is none to read
/// (a detached head, or no repository): `{branch}` then expands to `''`.
fn workspace_branch(workspace: &Path) -> String {
    match ah_repo::VcsRepo::new(workspace).and_then(|repo| repo.current_branch()) {
        Ok(branch) => branch,
        Err(error) => {
            tracing::debug!(%error, workspace = %workspace.display(), "no branch for {{branch}}");
            String::new()
        }
    }
}

impl WorkspaceTools for SessionWorkspaceTools {
    fn is_configured(&self, tool: WorkspaceTool) -> bool {
        self.tools.command(tool.configured_tool()).is_some()
    }

    fn open(
        &mut self,
        tool: WorkspaceTool,
        opening: ToolOpening,
    ) -> Result<ToolOpened, WorkspaceToolError> {
        let template = self
            .tools
            .command(tool.configured_tool())
            .ok_or(WorkspaceToolError::NotConfigured(tool))?;
        let tool_command = self.tool_command(template);
        // Where the tool opens: the outer multiplexer, unless it is a side
        // split under one that cannot split a chosen pane (GNU screen, and
        // zellij older than 0.44), which
        // the split routine treats as no multiplexer that can split and lays
        // out in the viewer's built-in split
        // (`ah_tui_multiplexer::outer_multiplexer_can_split`;
        // `specs/Clickable-Identifiers.md` § Split routine).
        let outer = match &self.target {
            ToolTarget::Multiplexer(mux)
                if self.tools.placement == WorkspaceToolPlacement::NewWindow
                    || ah_tui_multiplexer::outer_multiplexer_can_split(&**mux) =>
            {
                Some(mux)
            }
            _ => None,
        };
        let pane = ToolPaneCommand {
            ah: &self.session.ah,
            session_id: &self.session.session_id,
            tool_name: tool.name(),
            tool_command: &tool_command,
            multiplexer: outer.map(|mux| mux.id()),
        };
        match outer {
            Some(mux) => {
                let command = tool_pane_command_line(&pane);
                let layout = match self.tools.placement {
                    WorkspaceToolPlacement::NewWindow => ToolPaneLayout::NewWindow,
                    WorkspaceToolPlacement::Split => {
                        ToolPaneLayout::Split(split_direction_for_split_mode(self.split_mode))
                    }
                };
                let mode = match opening {
                    ToolOpening::OpenOrFocus => ToolOpeningMode::OpenOrFocus,
                    ToolOpening::OpenNew => ToolOpeningMode::OpenNew,
                };
                open_or_focus_workspace_tool(
                    &**mux,
                    &WorkspaceToolRequest {
                        session_id: &self.session.session_id,
                        tool: tool.marker_name(),
                        command: &command,
                        layout,
                        mode,
                    },
                )
                .map(|placed| {
                    tracing::debug!(?placed, tool = tool.marker_name(), "workspace tool placed");
                    match placed {
                        // The placement logged the failure; the viewer
                        // tells the user.
                        ah_tui_multiplexer::WorkspaceToolPlacement::Opened {
                            marking_failed: true,
                            ..
                        } => ToolOpened::PlacedUnmarked,
                        _ => ToolOpened::Placed,
                    }
                })
                .map_err(|error| WorkspaceToolError::Failed {
                    tool,
                    message: format!("{} could not open it: {error}", mux.id()),
                })
            }
            None => Ok(ToolOpened::InViewer(HostedTool {
                tool,
                title: tool.label().to_string(),
                program: "/bin/sh".to_string(),
                args: vec!["-c".to_string(), tool_pane_script(&pane)],
                split_mode: match self.tools.placement {
                    WorkspaceToolPlacement::NewWindow => SplitMode::None,
                    // A side split always splits, whatever the direction.
                    WorkspaceToolPlacement::Split => match self.split_mode {
                        SplitMode::None => SplitMode::Auto,
                        mode => mode,
                    },
                },
            })),
        }
    }
}

/// The recorded session's workspace: the `--repo` path, else the working
/// directory, canonicalized. It is the workspace tools' `{workspace}` and
/// working directory (`specs/TUI-PRD.md` § Task Window and Workspace Tools:
/// "the task's workspace"), in the live recorder and in its post-record
/// viewer alike, so both open a tool in the same directory, and the root the
/// post-record viewer resolves clicked paths against.
pub(crate) fn recorded_session_workspace(repo: Option<&str>) -> Option<PathBuf> {
    repo.map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .and_then(|path| path.canonicalize().ok())
}

#[cfg(test)]
mod recorded_session_workspace_tests {
    use super::recorded_session_workspace;

    /// `--repo` names the workspace even when the recorder runs elsewhere;
    /// without it the working directory does. Both canonicalized.
    #[test]
    fn the_repo_flag_names_the_workspace_before_the_working_directory() {
        let repo = tempfile::tempdir().expect("tempdir");
        let dotted = repo.path().join(".");
        assert_eq!(
            recorded_session_workspace(Some(&dotted.to_string_lossy())),
            Some(repo.path().canonicalize().expect("canonical"))
        );
        assert_eq!(
            recorded_session_workspace(None),
            std::env::current_dir().ok().and_then(|cwd| cwd.canonicalize().ok())
        );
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
        ) -> Result<ToolOpened, WorkspaceToolError> {
            self.opened.push((tool, opening));
            Ok(ToolOpened::Placed)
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
            Ok(ToolOpened::Placed)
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

    use ah_config_types::workspace_tools::WorkspaceToolsKeys;
    use ah_mux_core::{
        CommandOptions, MuxError, PaneId, SplitDirection, TaggedPane, WindowId, WindowOptions,
    };
    use std::sync::{Arc, Mutex};

    /// What the fake multiplexer was asked: the windows it opened (title,
    /// command), the splits (direction, command) and the markers it set.
    #[derive(Default)]
    struct Asked {
        windows: Vec<(String, String)>,
        splits: Vec<(SplitDirection, String)>,
        tags: Vec<(PaneId, String, String)>,
        /// Answer `false` to `can_split_a_chosen_pane`, as GNU screen does.
        cannot_split: bool,
    }

    /// An in-memory multiplexer. A fake, because these tests pin what the
    /// port hands a multiplexer (the command line, the placement, the
    /// marker); the real tmux server is driven end to end by
    /// `crates/ah-cli/tests/workspace_tools_e2e.rs`.
    #[derive(Clone, Default)]
    struct FakeMux(Arc<Mutex<Asked>>);

    impl Multiplexer for FakeMux {
        fn id(&self) -> &'static str {
            "tmux"
        }
        fn is_available(&self) -> bool {
            true
        }
        fn version(&self) -> Option<String> {
            None
        }
        fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
            let mut asked = self.0.lock().expect("lock");
            asked.windows.push((
                opts.title.unwrap_or_default().to_string(),
                opts.init_command.unwrap_or_default().to_string(),
            ));
            Ok(format!("w{}", asked.windows.len()))
        }
        fn split_pane(
            &self,
            _window: Option<&WindowId>,
            _target: Option<&PaneId>,
            dir: SplitDirection,
            _percent: Option<u8>,
            _opts: &CommandOptions,
            initial_cmd: Option<&str>,
        ) -> Result<PaneId, MuxError> {
            let mut asked = self.0.lock().expect("lock");
            asked.splits.push((dir, initial_cmd.unwrap_or_default().to_string()));
            Ok(format!("s{}.0", asked.splits.len()))
        }
        fn run_command(&self, _: &PaneId, _: &str, _: &CommandOptions) -> Result<(), MuxError> {
            Ok(())
        }
        fn focus_window(&self, _: &WindowId) -> Result<(), MuxError> {
            Ok(())
        }
        fn focus_pane(&self, _: &PaneId) -> Result<(), MuxError> {
            Ok(())
        }
        fn list_windows(&self, _: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
            Ok(Vec::new())
        }
        fn list_panes(&self, window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
            Ok(vec![format!("{window}.0")])
        }
        fn tag_pane(&self, pane: &PaneId, key: &str, value: &str) -> Result<(), MuxError> {
            self.0.lock().expect("lock").tags.push((pane.clone(), key.into(), value.into()));
            Ok(())
        }
        fn find_tagged_panes(&self, key: &str, value: &str) -> Result<Vec<TaggedPane>, MuxError> {
            Ok(self
                .0
                .lock()
                .expect("lock")
                .tags
                .iter()
                .filter(|(_, k, v)| k == key && v == value)
                .map(|(pane, _, _)| TaggedPane {
                    window: pane.split('.').next().unwrap_or_default().to_string(),
                    pane: pane.clone(),
                })
                .collect())
        }
        fn can_split_a_chosen_pane(&self) -> bool {
            !self.0.lock().expect("lock").cannot_split
        }
    }

    fn resolved(toml_section: serde_json::Value) -> ResolvedWorkspaceTools {
        let keys: WorkspaceToolsKeys =
            serde_json::from_value(serde_json::json!({ "workspace-tools": toml_section }))
                .expect("keys");
        keys.resolve("/bin/zsh")
    }

    fn session() -> ToolSession {
        ToolSession {
            session_id: "s-1".to_string(),
            workspace: PathBuf::from("/work/my repo"),
            editor: "nvim".to_string(),
            ah: PathBuf::from("/opt/ah"),
        }
    }

    /// Configured-ness follows the resolved section: the terminal and the
    /// editor have defaults, the changes viewer only when it is set.
    #[test]
    fn the_changes_viewer_is_configured_only_when_set() {
        let unset = SessionWorkspaceTools::new(
            resolved(serde_json::json!({})),
            session(),
            ToolTarget::Viewer,
            SplitMode::Auto,
        );
        assert_eq!(
            unset.configured(),
            vec![WorkspaceTool::Terminal, WorkspaceTool::Editor]
        );
        let set = SessionWorkspaceTools::new(
            resolved(serde_json::json!({ "changes": "lazygit" })),
            session(),
            ToolTarget::Viewer,
            SplitMode::Auto,
        );
        assert_eq!(set.configured(), WorkspaceTool::ALL.to_vec());
    }

    /// Under a multiplexer, the editor opens in a window named after the
    /// session and the tool, running `ah session run <session> --tty --` the
    /// expanded template, and its pane is marked `<session>:editor`; the key
    /// again focuses it instead of opening another, and Open another opens a
    /// second.
    #[test]
    fn a_tool_opens_in_a_marked_window_through_ah_session_run() {
        let mux = FakeMux::default();
        let mut port = SessionWorkspaceTools::new(
            resolved(serde_json::json!({ "editor": "{editor} {workspace} # {session}" })),
            session(),
            ToolTarget::Multiplexer(Box::new(mux.clone())),
            SplitMode::Vertical,
        );
        assert_eq!(
            port.open(WorkspaceTool::Editor, ToolOpening::OpenOrFocus),
            Ok(ToolOpened::Placed)
        );
        {
            let asked = mux.0.lock().expect("lock");
            assert_eq!(asked.windows.len(), 1);
            let (title, command) = &asked.windows[0];
            assert_eq!(title, "ah-editor-s-1");
            let script = shell_words::split(command).expect("one sh -c line");
            assert_eq!(script[..2], ["/bin/sh".to_string(), "-c".to_string()]);
            assert!(
                script[2].contains(
                    "'/opt/ah' session run 's-1' --tty -- 'nvim '\\''/work/my repo'\\'' # s-1'"
                ),
                "{}",
                script[2]
            );
            assert!(script[2].starts_with("tmux set-option -p remain-on-exit off"));
            assert_eq!(
                asked.tags,
                vec![(
                    "w1.0".to_string(),
                    "ah_workspace_tool".to_string(),
                    "s-1:editor".to_string()
                )]
            );
        }
        port.open(WorkspaceTool::Editor, ToolOpening::OpenOrFocus).expect("focus");
        assert_eq!(
            mux.0.lock().expect("lock").windows.len(),
            1,
            "focused, not opened"
        );
        port.open(WorkspaceTool::Editor, ToolOpening::OpenNew).expect("another");
        assert_eq!(
            mux.0.lock().expect("lock").windows.len(),
            2,
            "Open another opens one"
        );
    }

    /// `placement = split` splits beside the viewer in the side split's
    /// direction and opens no window.
    #[test]
    fn split_placement_splits_beside_the_viewer() {
        let mux = FakeMux::default();
        let mut port = SessionWorkspaceTools::new(
            resolved(serde_json::json!({ "placement": "split" })),
            session(),
            ToolTarget::Multiplexer(Box::new(mux.clone())),
            SplitMode::Horizontal,
        );
        port.open(WorkspaceTool::Terminal, ToolOpening::OpenOrFocus).expect("split");
        let asked = mux.0.lock().expect("lock");
        assert!(asked.windows.is_empty());
        assert_eq!(asked.splits.len(), 1);
        assert_eq!(asked.splits[0].0, SplitDirection::Horizontal);
        // The tool's marker; the split routine may add its side-split marker
        // too when the test runs inside a pane (`$TMUX_PANE`).
        assert!(
            asked
                .tags
                .iter()
                .any(|(_, key, value)| key == "ah_workspace_tool" && value == "s-1:terminal"),
            "{:?}",
            asked.tags
        );
    }

    /// Under a multiplexer that cannot split a chosen pane (GNU screen), a
    /// side split is laid out in the viewer's built-in split, as with no
    /// multiplexer, and the multiplexer is not split; a new window still
    /// opens in the multiplexer (`specs/Clickable-Identifiers.md` § Split
    /// routine: "under an outer multiplexer that can split").
    #[test]
    fn a_split_under_a_multiplexer_that_cannot_split_is_hosted_by_the_viewer() {
        let mux = FakeMux::default();
        mux.0.lock().expect("lock").cannot_split = true;
        let mut port = SessionWorkspaceTools::new(
            resolved(serde_json::json!({ "terminal": "bash -l", "placement": "split" })),
            session(),
            ToolTarget::Multiplexer(Box::new(mux.clone())),
            SplitMode::Vertical,
        );
        let Ok(ToolOpened::InViewer(hosted)) =
            port.open(WorkspaceTool::Terminal, ToolOpening::OpenOrFocus)
        else {
            panic!("the viewer hosts the side split");
        };
        assert_eq!(hosted.split_mode, SplitMode::Vertical);
        assert!(
            !hosted.args.iter().any(|arg| arg.contains("remain-on-exit")),
            "a hosted pane's script has no multiplexer line: {:?}",
            hosted.args
        );
        {
            let asked = mux.0.lock().expect("lock");
            assert!(asked.splits.is_empty(), "the multiplexer is not split");
            assert!(asked.windows.is_empty());
        }

        let mut windows = SessionWorkspaceTools::new(
            resolved(serde_json::json!({ "terminal": "bash -l", "placement": "new-window" })),
            session(),
            ToolTarget::Multiplexer(Box::new(mux.clone())),
            SplitMode::Vertical,
        );
        assert!(matches!(
            windows.open(WorkspaceTool::Terminal, ToolOpening::OpenOrFocus),
            Ok(ToolOpened::Placed)
        ));
        assert_eq!(
            mux.0.lock().expect("lock").windows.len(),
            1,
            "a window still opens there"
        );
    }

    /// With no external multiplexer the viewer hosts the tool: full screen
    /// for `new-window`, its side split for `split`; the pane's script runs
    /// the tool through `ah session run` with no tmux option in it.
    #[test]
    fn without_a_multiplexer_the_viewer_hosts_the_tool() {
        for (placement, split_mode, expected) in [
            ("new-window", SplitMode::Vertical, SplitMode::None),
            ("split", SplitMode::Vertical, SplitMode::Vertical),
            ("split", SplitMode::None, SplitMode::Auto),
        ] {
            let mut port = SessionWorkspaceTools::new(
                resolved(serde_json::json!({ "terminal": "bash -l", "placement": placement })),
                session(),
                ToolTarget::Viewer,
                split_mode,
            );
            let Ok(ToolOpened::InViewer(hosted)) =
                port.open(WorkspaceTool::Terminal, ToolOpening::OpenOrFocus)
            else {
                panic!("the viewer hosts the tool");
            };
            assert_eq!(hosted.tool, WorkspaceTool::Terminal);
            assert_eq!(hosted.split_mode, expected, "{placement}");
            assert_eq!(hosted.program, "/bin/sh");
            assert_eq!(hosted.args[0], "-c");
            assert!(
                hosted.args[1].contains("'/opt/ah' session run 's-1' --tty -- 'bash -l'"),
                "{}",
                hosted.args[1]
            );
            assert!(!hosted.args[1].contains("remain-on-exit"));
        }
    }

    /// An unconfigured changes viewer is reported, not opened.
    #[test]
    fn an_unconfigured_tool_is_not_opened() {
        let mux = FakeMux::default();
        let mut port = SessionWorkspaceTools::new(
            resolved(serde_json::json!({})),
            session(),
            ToolTarget::Multiplexer(Box::new(mux.clone())),
            SplitMode::Auto,
        );
        assert_eq!(
            open_workspace_tool(&mut port, WorkspaceTool::Changes, ToolOpening::OpenOrFocus),
            Err(WorkspaceToolError::NotConfigured(WorkspaceTool::Changes))
        );
        assert!(mux.0.lock().expect("lock").windows.is_empty());
    }
}
