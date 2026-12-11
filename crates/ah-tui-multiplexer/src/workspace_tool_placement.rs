// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Placing a session's **workspace tool** (a terminal, the changes viewer or
//! the editor) in the multiplexer the session TUI runs in
//! (`specs/TUI-PRD.md` § Task Window and Workspace Tools, TWT-AREQ2;
//! `milestones/2026-11-17-TUI-Workspace-Tools.milestones.org` M3).
//!
//! What is specific to a tool, over the find-then-focus pattern attachments
//! use ([`crate::attach_placement`]):
//!
//! - **Identity.** The pane a tool opens in carries the pane marker
//!   [`WORKSPACE_TOOL_MARKER`] `= <session>:<tool>`
//!   ([`workspace_tool_marker_value`]; on tmux the pane option
//!   `@ah_workspace_tool`). Asking for the tool again finds that pane and
//!   focuses it; nothing is remembered in the TUI, so a session TUI that
//!   restarted finds it too. A backend whose markers are window titles
//!   (GNU screen) keeps the window's own title instead, which names the
//!   session and the tool ([`workspace_tool_window_title`]).
//! - **Open another.** [`ToolOpeningMode::OpenNew`] skips the lookup and opens
//!   a further, equally marked pane.
//! - **Placement.** `new-window` opens a window named after the session and
//!   the tool; `split` goes through the viewer's split routine
//!   ([`crate::view_placement::split_beside_viewer`], the one click-to-open
//!   uses).
//! - **The pane's command** ([`tool_pane_script`]): `ah session run <session>
//!   --tty -- <tool command>`, which runs the tool in the session's runtime,
//!   wrapped so that a status of 0 closes the pane and any other status keeps
//!   it open, showing the status and "press any key to close". The command
//!   line itself is the caller's; this module never logs it.

use std::path::Path;

use ah_mux_core::{Multiplexer, MuxError, PaneId, SplitDirection, WindowId, WindowOptions};

use crate::attach_placement::{find_marked_placement, focus_existing};
use crate::view_placement::split_beside_viewer;

/// The pane-marker key a workspace tool's pane carries; its value is
/// [`workspace_tool_marker_value`].
pub const WORKSPACE_TOOL_MARKER: &str = "ah_workspace_tool";

/// The marker value of `tool` opened for `session_id`: `<session>:<tool>`
/// (TWT-AREQ2: "on tmux the pane option `@ah_workspace_tool=<session>:<tool>`").
pub fn workspace_tool_marker_value(session_id: &str, tool: &str) -> String {
    format!("{session_id}:{tool}")
}

/// The title of a window opened for `tool` of `session_id`: "a new window
/// named after the session and tool" (TWT-AREQ2). It is also what finds the
/// window again on a backend whose pane markers are window titles.
pub fn workspace_tool_window_title(session_id: &str, tool: &str) -> String {
    format!("ah-{tool}-{session_id}")
}

/// Where a tool opens in the multiplexer (`workspace-tools.placement`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolPaneLayout {
    /// A new window named after the session and the tool.
    NewWindow,
    /// Beside the viewer, through the viewer's split routine, in this
    /// direction (`session-viewer.side-split-direction`).
    Split(SplitDirection),
}

/// Whether an already open tool is focused or another one is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolOpeningMode {
    /// The tool's key: focus the marked pane when there is one, else open.
    OpenOrFocus,
    /// The palette's "Open another …": always open another.
    OpenNew,
}

/// What to place.
#[derive(Debug, Clone)]
pub struct WorkspaceToolRequest<'a> {
    /// The session the tool works in (the first half of the marker).
    pub session_id: &'a str,
    /// The tool's name in the marker: `terminal`, `changes` or `editor`.
    pub tool: &'a str,
    /// The shell command line the new pane runs ([`tool_pane_command_line`]).
    pub command: &'a str,
    /// Where it opens.
    pub layout: ToolPaneLayout,
    /// Focus the open one, or open another.
    pub mode: ToolOpeningMode,
}

impl WorkspaceToolRequest<'_> {
    fn marker_value(&self) -> String {
        workspace_tool_marker_value(self.session_id, self.tool)
    }

    fn window_title(&self) -> String {
        workspace_tool_window_title(self.session_id, self.tool)
    }
}

/// What [`open_or_focus_workspace_tool`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceToolPlacement {
    /// The tool was already open: its pane (or window) was focused.
    Focused {
        window: WindowId,
        /// `None` when it was found by its window title only.
        pane: Option<PaneId>,
    },
    /// A new pane was opened.
    Opened {
        /// The new window, for a `new-window` placement.
        window: Option<WindowId>,
        pane: PaneId,
        /// Whether the pane carries the tool's marker. `false` on a backend
        /// without pane markers (a window placement is then found again by
        /// its title), or when marking failed.
        tagged: bool,
        /// Whether marking the pane failed: the backend has pane markers but
        /// `tag_pane` returned an error. The tool runs, but its key cannot
        /// find this pane again (it opens another); the session TUI tells
        /// the user so (TWT-AREQ2), and the failure is logged.
        marking_failed: bool,
    },
}

/// Focus the pane already showing the request's tool for its session, or
/// open one and mark it.
///
/// The lookup is by marker only ([`find_marked_placement`]), so it finds a
/// pane opened by an earlier run of the session TUI as well as by this one.
/// A backend that cannot list markers falls back to window titles; one that
/// fails to answer is an error, not a reason to open a duplicate.
pub fn open_or_focus_workspace_tool(
    mux: &(impl Multiplexer + ?Sized),
    request: &WorkspaceToolRequest<'_>,
) -> Result<WorkspaceToolPlacement, MuxError> {
    let marker = request.marker_value();
    let title = request.window_title();
    if request.mode == ToolOpeningMode::OpenOrFocus {
        if let Some(existing) = find_marked_placement(mux, WORKSPACE_TOOL_MARKER, &marker, &title)?
        {
            focus_existing(mux, &existing);
            let pane = (existing.pane != existing.window).then_some(existing.pane);
            return Ok(WorkspaceToolPlacement::Focused {
                window: existing.window,
                pane,
            });
        }
    }

    let (window, pane) = match request.layout {
        ToolPaneLayout::NewWindow => {
            let window = mux.open_window(&WindowOptions {
                title: Some(&title),
                init_command: Some(request.command),
                focus: true,
                ..WindowOptions::default()
            })?;
            // A new window holds exactly one pane, the tool's. A backend that
            // cannot list panes names its window by the same id (GNU screen).
            let pane = mux
                .list_panes(&window)
                .ok()
                .and_then(|panes| panes.into_iter().next())
                .unwrap_or_else(|| window.clone());
            (Some(window), pane)
        }
        ToolPaneLayout::Split(direction) => (
            None,
            split_beside_viewer(mux, direction, None, request.command)?,
        ),
    };

    // A window on a backend whose markers are window titles keeps the title
    // it was opened with: that title, which names the session and the tool,
    // is what finds it again.
    let keep_title = window.is_some() && mux.pane_markers_replace_window_titles();
    let (tagged, marking_failed) = if keep_title {
        (false, false)
    } else {
        match mux.tag_pane(&pane, WORKSPACE_TOOL_MARKER, &marker) {
            Ok(()) => (true, false),
            Err(MuxError::NotAvailable(_)) => (false, false),
            Err(err) => {
                // The tool runs regardless; only finding it again by its
                // marker is lost (a tool that already exited 0 has no pane
                // left to mark, which is not a fault either). The caller
                // also tells the user (`marking_failed`).
                tracing::warn!(
                    multiplexer = mux.id(),
                    pane = %pane,
                    error = %err,
                    "could not mark the workspace tool's pane; it will not be found again by marker"
                );
                (false, true)
            }
        }
    };
    Ok(WorkspaceToolPlacement::Opened {
        window,
        pane,
        tagged,
        marking_failed,
    })
}

/// What [`tool_pane_script`] runs.
#[derive(Debug, Clone)]
pub struct ToolPaneCommand<'a> {
    /// The `ah` executable that runs `ah session run`.
    pub ah: &'a Path,
    /// The session whose workspace and runtime the tool runs in.
    pub session_id: &'a str,
    /// The tool's name as the hold message says it ("Terminal", "Editor").
    pub tool_name: &'a str,
    /// The tool's command line, its `[workspace-tools]` template expanded.
    pub tool_command: &'a str,
    /// The multiplexer's id ([`Multiplexer::id`]), or `None` when the viewer
    /// hosts the pane itself.
    pub multiplexer: Option<&'a str>,
}

/// The message a tool's pane shows when the tool ended with a non-zero
/// status, before it waits for a key (TWT-AREQ2 "When the tool exits"):
/// `printf` arguments `<tool name>`, `<status>`.
pub const HOLD_MESSAGE_FORMAT: &str = "[%s exited with status %s] press any key to close";

/// The POSIX shell script a tool's pane runs.
///
/// It runs the tool through `ah session run <session> --tty -- <command>`
/// (`specs/CLI/session.md` § "ah session run"), which knows the session's
/// runtime and gives the command the workspace as its working directory, and
/// keeps its exit status. A status of 0 ends the script, which closes the
/// pane. Any other status (including 128+N for a signal) is shown with
/// "press any key to close" and the script waits for one key, read in
/// non-canonical mode so that any key does, before it ends.
///
/// tmux's adapter keeps a pane whose command ended (`remain-on-exit on`, so
/// that a launch that fails at once shows why); for a tool that is this
/// script's job, so on tmux the script turns the option off for its own pane
/// first and the pane then closes when the script ends.
pub fn tool_pane_script(command: &ToolPaneCommand<'_>) -> String {
    let mut script = String::new();
    if command.multiplexer == Some("tmux") {
        // `set-option -p` without `-t` addresses the pane the command runs in
        // (`$TMUX_PANE`), <https://man.openbsd.org/tmux.1#set-option>.
        script.push_str("tmux set-option -p remain-on-exit off 2>/dev/null\n");
    }
    script.push_str(&format!(
        "{} session run {} --tty -- {}\n",
        shell_word(&command.ah.to_string_lossy()),
        shell_word(command.session_id),
        shell_word(command.tool_command),
    ));
    script.push_str("status=$?\n");
    script.push_str("if [ \"$status\" -ne 0 ]; then\n");
    script.push_str(&format!(
        "  printf '\\r\\n{HOLD_MESSAGE_FORMAT}' {} \"$status\"\n",
        shell_word(command.tool_name)
    ));
    // `stty` fails harmlessly where there is no terminal; `dd` then reads
    // whatever stdin gives, or end of file, and the pane still closes.
    script.push_str("  stty -icanon -echo min 1 time 0 2>/dev/null\n");
    script.push_str("  dd bs=1 count=1 >/dev/null 2>&1\n");
    script.push_str("fi\n");
    script.push_str("exit 0\n");
    script
}

/// The command line a multiplexer runs for a tool's pane: `/bin/sh -c
/// <script>`. The script is handed to `/bin/sh` explicitly because a
/// multiplexer runs a pane's command with the user's shell (tmux's
/// `default-shell`), which need not be a POSIX one.
pub fn tool_pane_command_line(command: &ToolPaneCommand<'_>) -> String {
    format!("/bin/sh -c {}", shell_word(&tool_pane_script(command)))
}

/// `value` as one POSIX shell word.
fn shell_word(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_mux_core::{CommandOptions, TaggedPane};
    use std::cell::RefCell;

    /// An in-memory multiplexer recording what was asked of it. A fake rather
    /// than a real backend because these tests pin the decisions (look up,
    /// focus, open, mark) for every kind of backend, including those this
    /// host has no binary for; the real tmux path is covered end to end by
    /// `crates/ah-cli/tests/workspace_tools_e2e.rs`.
    #[derive(Default)]
    struct FakeMux {
        markers: bool,
        title_markers: bool,
        /// `tag_pane` fails (the backend has markers, but setting one did
        /// not work), while the lookup still answers.
        tag_fails: bool,
        windows: RefCell<Vec<(String, String, String)>>, // (id, title, command)
        splits: RefCell<Vec<(SplitDirection, String)>>,
        tags: RefCell<Vec<(String, String, String)>>, // (pane, key, value)
        focused: RefCell<Vec<String>>,
    }

    impl Multiplexer for FakeMux {
        fn id(&self) -> &'static str {
            "fake"
        }
        fn is_available(&self) -> bool {
            true
        }
        fn version(&self) -> Option<String> {
            None
        }
        fn open_window(&self, opts: &WindowOptions) -> Result<WindowId, MuxError> {
            let mut windows = self.windows.borrow_mut();
            let id = format!("w{}", windows.len());
            windows.push((
                id.clone(),
                opts.title.unwrap_or_default().to_string(),
                opts.init_command.unwrap_or_default().to_string(),
            ));
            Ok(id)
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
            let mut splits = self.splits.borrow_mut();
            splits.push((dir, initial_cmd.unwrap_or_default().to_string()));
            Ok(format!("s{}.0", splits.len()))
        }
        fn run_command(&self, _: &PaneId, _: &str, _: &CommandOptions) -> Result<(), MuxError> {
            Ok(())
        }
        fn focus_window(&self, window: &WindowId) -> Result<(), MuxError> {
            self.focused.borrow_mut().push(window.clone());
            Ok(())
        }
        fn focus_pane(&self, pane: &PaneId) -> Result<(), MuxError> {
            self.focused.borrow_mut().push(pane.clone());
            Ok(())
        }
        fn list_windows(&self, title: Option<&str>) -> Result<Vec<WindowId>, MuxError> {
            Ok(self
                .windows
                .borrow()
                .iter()
                .filter(|(_, t, _)| title.is_none_or(|title| t.contains(title)))
                .map(|(id, _, _)| id.clone())
                .collect())
        }
        fn list_windows_titled(&self, title: &str) -> Result<Vec<WindowId>, MuxError> {
            Ok(self
                .windows
                .borrow()
                .iter()
                .filter(|(_, t, _)| t == title)
                .map(|(id, _, _)| id.clone())
                .collect())
        }
        fn list_panes(&self, window: &WindowId) -> Result<Vec<PaneId>, MuxError> {
            Ok(vec![format!("{window}.0")])
        }
        fn tag_pane(&self, pane: &PaneId, key: &str, value: &str) -> Result<(), MuxError> {
            if !self.markers {
                return Err(MuxError::NotAvailable("fake"));
            }
            if self.tag_fails {
                return Err(MuxError::CommandFailed("fake: marking failed".into()));
            }
            self.tags.borrow_mut().push((pane.clone(), key.into(), value.into()));
            Ok(())
        }
        fn pane_markers_replace_window_titles(&self) -> bool {
            self.title_markers
        }
        fn find_tagged_panes(&self, key: &str, value: &str) -> Result<Vec<TaggedPane>, MuxError> {
            if !self.markers {
                return Err(MuxError::NotAvailable("fake"));
            }
            Ok(self
                .tags
                .borrow()
                .iter()
                .filter(|(_, k, v)| k == key && v == value)
                .map(|(pane, _, _)| TaggedPane {
                    window: pane.split('.').next().unwrap_or_default().to_string(),
                    pane: pane.clone(),
                })
                .collect())
        }
    }

    fn request(
        tool: &str,
        layout: ToolPaneLayout,
        mode: ToolOpeningMode,
    ) -> WorkspaceToolRequest<'_> {
        WorkspaceToolRequest {
            session_id: "s-1",
            tool,
            command: "/bin/sh -c 'tool'",
            layout,
            mode,
        }
    }

    /// The key opens a marked window the first time and focuses it the
    /// second; another tool of the same session is a pane of its own.
    #[test]
    fn the_key_opens_a_marked_window_once_then_focuses_it() {
        let mux = FakeMux {
            markers: true,
            ..FakeMux::default()
        };
        let req = request(
            "terminal",
            ToolPaneLayout::NewWindow,
            ToolOpeningMode::OpenOrFocus,
        );
        let first = open_or_focus_workspace_tool(&mux, &req).expect("open");
        assert_eq!(
            first,
            WorkspaceToolPlacement::Opened {
                window: Some("w0".into()),
                pane: "w0.0".into(),
                tagged: true,
                marking_failed: false
            }
        );
        assert_eq!(
            mux.windows.borrow()[0].1,
            "ah-terminal-s-1",
            "the window is named after the session and the tool"
        );
        assert_eq!(
            mux.tags.borrow().as_slice(),
            &[(
                "w0.0".to_string(),
                "ah_workspace_tool".to_string(),
                "s-1:terminal".to_string()
            )]
        );

        let second = open_or_focus_workspace_tool(&mux, &req).expect("focus");
        assert_eq!(
            second,
            WorkspaceToolPlacement::Focused {
                window: "w0".into(),
                pane: Some("w0.0".into())
            }
        );
        assert_eq!(mux.windows.borrow().len(), 1, "no second window");
        assert_eq!(mux.focused.borrow().as_slice(), &["w0", "w0.0"]);

        let editor = request(
            "editor",
            ToolPaneLayout::NewWindow,
            ToolOpeningMode::OpenOrFocus,
        );
        assert!(matches!(
            open_or_focus_workspace_tool(&mux, &editor).expect("open the editor"),
            WorkspaceToolPlacement::Opened { .. }
        ));
        assert_eq!(
            mux.windows.borrow().len(),
            2,
            "another tool opens its own window"
        );
    }

    /// Open another skips the lookup and marks the second pane the same way.
    #[test]
    fn open_new_opens_another_marked_pane() {
        let mux = FakeMux {
            markers: true,
            ..FakeMux::default()
        };
        for mode in [ToolOpeningMode::OpenOrFocus, ToolOpeningMode::OpenNew] {
            let req = request("terminal", ToolPaneLayout::NewWindow, mode);
            assert!(matches!(
                open_or_focus_workspace_tool(&mux, &req).expect("open"),
                WorkspaceToolPlacement::Opened { tagged: true, .. }
            ));
        }
        assert_eq!(mux.windows.borrow().len(), 2);
        assert!(mux.focused.borrow().is_empty(), "nothing was focused");
        assert_eq!(
            mux.find_tagged_panes(WORKSPACE_TOOL_MARKER, "s-1:terminal")
                .expect("find")
                .len(),
            2
        );
    }

    /// `split` goes through the viewer's split routine in the configured
    /// direction, opens no window, and marks the new pane.
    #[test]
    fn split_goes_through_the_split_routine() {
        let mux = FakeMux {
            markers: true,
            ..FakeMux::default()
        };
        let req = request(
            "changes",
            ToolPaneLayout::Split(SplitDirection::Vertical),
            ToolOpeningMode::OpenOrFocus,
        );
        assert_eq!(
            open_or_focus_workspace_tool(&mux, &req).expect("split"),
            WorkspaceToolPlacement::Opened {
                window: None,
                pane: "s1.0".into(),
                tagged: true,
                marking_failed: false
            }
        );
        assert!(mux.windows.borrow().is_empty());
        assert_eq!(
            mux.splits.borrow().as_slice(),
            &[(SplitDirection::Vertical, "/bin/sh -c 'tool'".to_string())]
        );
    }

    /// A split tool's pane carries both the split routine's marker and the
    /// tool's on every backend the routine splits: on zellij, which keeps one
    /// visible name per pane, the tool's marker is added to the side split's
    /// instead of erasing it. So the next tool finds the side split and
    /// subdivides it, and the tool's key finds its pane again. (GNU screen
    /// keeps one title per window too, but the routine does not split it;
    /// `test_marker_names_hold_several_markers` and screen's own `tag_pane`
    /// cover its merging.)
    #[test]
    fn split_tools_keep_the_side_split_marker_on_every_backend() {
        use crate::split_model::{Backend, SplitModel};
        use crate::view_placement::SIDE_SPLIT_MARKER;
        for backend in [Backend::Tmux, Backend::Zellij] {
            let mux = SplitModel::new(backend);
            let anchor = mux.anchor().clone();
            let split = |tool| {
                mux.user_focuses_the_anchor();
                let req = request(
                    tool,
                    ToolPaneLayout::Split(SplitDirection::Vertical),
                    ToolOpeningMode::OpenOrFocus,
                );
                open_or_focus_workspace_tool(&mux, &req).expect("place")
            };
            let WorkspaceToolPlacement::Opened {
                pane: terminal,
                tagged: true,
                ..
            } = split("terminal")
            else {
                panic!("{backend:?}: the terminal opens, marked");
            };
            for (key, value) in [
                (SIDE_SPLIT_MARKER, anchor.as_str()),
                (WORKSPACE_TOOL_MARKER, "s-1:terminal"),
            ] {
                let found = mux.find_tagged_panes(key, value).expect("find");
                assert_eq!(
                    found.iter().map(|p| p.pane.as_str()).collect::<Vec<_>>(),
                    [terminal.as_str()],
                    "{backend:?}: the terminal's pane keeps {key}"
                );
            }
            if backend != Backend::Tmux {
                assert_eq!(
                    mux.name_of(&terminal),
                    Some(format!(
                        "{SIDE_SPLIT_MARKER}={anchor},{WORKSPACE_TOOL_MARKER}=s-1:terminal"
                    )),
                    "{backend:?}"
                );
            }

            let WorkspaceToolPlacement::Opened { pane: editor, .. } = split("editor") else {
                panic!("{backend:?}: the editor opens");
            };
            assert_eq!(
                mux.find_tagged_panes(SIDE_SPLIT_MARKER, &anchor).expect("find").len(),
                2,
                "{backend:?}: both tools are in the side split"
            );
            assert_eq!(
                mux.divided(),
                [anchor.clone(), terminal.clone()],
                "{backend:?}: the editor subdivides the side split"
            );

            assert_eq!(
                split("terminal"),
                WorkspaceToolPlacement::Focused {
                    window: "w".into(),
                    pane: Some(terminal.clone())
                },
                "{backend:?}: the terminal's key focuses it again"
            );
            assert_eq!(mux.divided().len(), 2, "{backend:?}: nothing more opened");
            assert_ne!(editor, terminal);
        }
    }

    /// A pane that opened but whose marking failed is `Opened` with
    /// `marking_failed`, for a new window and a split alike, so the session
    /// TUI can say the tool cannot be refocused (TWT-AREQ2; operator
    /// decision 2026-12-03); the tool's key then opens another. A backend
    /// without markers is not a failure.
    #[test]
    fn a_pane_whose_marking_failed_is_reported() {
        for layout in [
            ToolPaneLayout::NewWindow,
            ToolPaneLayout::Split(SplitDirection::Vertical),
        ] {
            let mux = FakeMux {
                markers: true,
                tag_fails: true,
                ..FakeMux::default()
            };
            let req = request("terminal", layout, ToolOpeningMode::OpenOrFocus);
            let placed = open_or_focus_workspace_tool(&mux, &req).expect("opened");
            assert!(
                matches!(
                    placed,
                    WorkspaceToolPlacement::Opened {
                        tagged: false,
                        marking_failed: true,
                        ..
                    }
                ),
                "{layout:?}: {placed:?}"
            );

            let unmarked = FakeMux::default();
            let placed = open_or_focus_workspace_tool(&unmarked, &req).expect("opened");
            assert!(
                matches!(
                    placed,
                    WorkspaceToolPlacement::Opened {
                        tagged: false,
                        marking_failed: false,
                        ..
                    }
                ),
                "{layout:?}, a backend without markers: {placed:?}"
            );
        }
    }

    /// A split whose `zellij run` opened no pane (no id printed, no pane
    /// listed: a loaded machine) is an error from the split routine and from
    /// the tool's placement, not `Opened` with an unmarked pane: the user
    /// pressed the key and nothing opened, which must not read as success.
    /// The model answers with the zellij adapter's own decision
    /// (`ah_mux::zellij::pane_opened_by_run`), so this fails if the adapter
    /// reports an id for a pane it did not open.
    #[cfg(feature = "zellij")]
    #[test]
    fn a_split_that_opened_no_pane_is_an_error_not_opened() {
        use crate::split_model::{Backend, Op, SplitModel};
        use crate::view_placement::split_beside_viewer;
        let mux = SplitModel::new(Backend::Zellij);
        mux.run_opens_no_pane();

        let routine = split_beside_viewer(&mux, SplitDirection::Vertical, None, "tool");
        assert!(
            matches!(&routine, Err(MuxError::CommandFailed(m)) if m.contains("opened no pane")),
            "the split routine: {routine:?}"
        );

        let req = request(
            "terminal",
            ToolPaneLayout::Split(SplitDirection::Vertical),
            ToolOpeningMode::OpenOrFocus,
        );
        let placed = open_or_focus_workspace_tool(&mux, &req);
        assert!(
            matches!(&placed, Err(MuxError::CommandFailed(m)) if m.contains("opened no pane")),
            "the tool's placement: {placed:?}"
        );
        assert!(
            !mux.ops.borrow().iter().any(|op| matches!(op, Op::Tag(..))),
            "nothing is marked: {:?}",
            mux.ops.borrow()
        );
    }

    /// A backend whose markers are window titles (GNU screen) keeps the
    /// window's title, which then finds it again; a backend with no markers
    /// at all finds its window by title too.
    #[test]
    fn title_marker_backends_find_the_window_by_its_title() {
        for (markers, title_markers) in [(true, true), (false, false)] {
            let mux = FakeMux {
                markers,
                title_markers,
                ..FakeMux::default()
            };
            let req = request(
                "editor",
                ToolPaneLayout::NewWindow,
                ToolOpeningMode::OpenOrFocus,
            );
            assert!(matches!(
                open_or_focus_workspace_tool(&mux, &req).expect("open"),
                WorkspaceToolPlacement::Opened { tagged: false, .. }
            ));
            assert!(mux.tags.borrow().is_empty(), "the title is kept");
            assert_eq!(
                open_or_focus_workspace_tool(&mux, &req).expect("focus"),
                WorkspaceToolPlacement::Focused {
                    window: "w0".into(),
                    pane: None
                }
            );
            assert_eq!(mux.windows.borrow().len(), 1);
        }
    }

    /// The title lookup matches the whole title: session `s-1`'s editor is
    /// not the window `ah-editor-s-10` of session `s-10`, whose title
    /// contains `ah-editor-s-1`. The key opens `s-1`'s own window, and then
    /// finds that one.
    #[test]
    fn the_title_lookup_does_not_take_another_sessions_window() {
        for (markers, title_markers) in [(true, true), (false, false)] {
            let mux = FakeMux {
                markers,
                title_markers,
                ..FakeMux::default()
            };
            let editor_of = |session_id| WorkspaceToolRequest {
                session_id,
                tool: "editor",
                command: "/bin/sh -c 'tool'",
                layout: ToolPaneLayout::NewWindow,
                mode: ToolOpeningMode::OpenOrFocus,
            };
            assert!(matches!(
                open_or_focus_workspace_tool(&mux, &editor_of("s-10")).expect("open s-10"),
                WorkspaceToolPlacement::Opened { .. }
            ));
            let first = open_or_focus_workspace_tool(&mux, &editor_of("s-1")).expect("open s-1");
            assert!(
                matches!(&first, WorkspaceToolPlacement::Opened { window: Some(w), .. } if w == "w1"),
                "s-1's editor opens its own window, not s-10's: {first:?}"
            );
            assert!(
                mux.focused.borrow().is_empty(),
                "s-10's window was not focused"
            );
            assert_eq!(
                open_or_focus_workspace_tool(&mux, &editor_of("s-1")).expect("focus s-1"),
                WorkspaceToolPlacement::Focused {
                    window: "w1".into(),
                    pane: None
                }
            );
        }
    }

    /// The pane's script runs `ah session run` with the session, `--tty` and
    /// the tool's command as one argument, holds the pane on a non-zero
    /// status and turns tmux's remain-on-exit off only on tmux.
    #[test]
    fn the_pane_script_runs_the_tool_through_ah_session_run() {
        let command = ToolPaneCommand {
            ah: Path::new("/opt/ah bin/ah"),
            session_id: "s-1",
            tool_name: "Changes viewer",
            tool_command: "lazygit -p '/w s'",
            multiplexer: Some("tmux"),
        };
        let script = tool_pane_script(&command);
        assert!(
            script.starts_with("tmux set-option -p remain-on-exit off"),
            "{script}"
        );
        assert!(
            script.contains(
                "'/opt/ah bin/ah' session run 's-1' --tty -- 'lazygit -p '\\''/w s'\\'''\n"
            ),
            "{script}"
        );
        assert!(script.contains("press any key to close"), "{script}");
        assert!(script.contains("'Changes viewer' \"$status\""), "{script}");
        let hosted = tool_pane_script(&ToolPaneCommand {
            multiplexer: None,
            ..command.clone()
        });
        assert!(!hosted.contains("remain-on-exit"), "{hosted}");
        assert!(tool_pane_command_line(&command).starts_with("/bin/sh -c '"));
    }

    /// The script really holds on a non-zero status and ends at once on 0:
    /// run with a stand-in `ah` (a script that exits with the status its
    /// command names) under `/bin/sh`, with stdin at end of file standing in
    /// for the key.
    #[cfg(unix)]
    #[test]
    fn the_pane_script_holds_only_a_failed_tool() {
        use ah_process_output::ReliableOutput as _;
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let fake_ah = dir.path().join("ah");
        // `ah session run <id> --tty -- <line>`: the line is the 6th argument.
        std::fs::write(&fake_ah, "#!/bin/sh\nexec /bin/sh -c \"$6\"\n").expect("write");
        std::fs::set_permissions(&fake_ah, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        for (tool_command, holds) in [("exit 0", false), ("exit 3", true)] {
            let script = tool_pane_script(&ToolPaneCommand {
                ah: &fake_ah,
                session_id: "s-1",
                tool_name: "Terminal",
                tool_command,
                multiplexer: None,
            });
            let output = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(&script)
                .stdin(std::process::Stdio::null())
                .reliable_output()
                .expect("run the script");
            assert!(output.status.success(), "the pane's script ends with 0");
            let shown = String::from_utf8_lossy(&output.stdout);
            assert_eq!(
                shown.contains("[Terminal exited with status 3] press any key to close"),
                holds,
                "{tool_command}: {shown:?}"
            );
        }
    }
}
