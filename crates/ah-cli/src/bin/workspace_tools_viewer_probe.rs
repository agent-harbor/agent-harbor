// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A test helper reports its own failure on stderr.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]

//! Test helper for `crates/ah-cli/tests/workspace_tools_e2e.rs`
//! (`e2e_workspace_tool_found_after_tui_restart`): a fresh session-viewer
//! process with a new workspace-tools port for an existing session.
//!
//! The session TUI that carries the port, the live recorder, hosts its
//! agent's terminal and cannot restart while its session runs
//! (`specs/Live-Upgrades.md` § Process Model Today), so the test stands in
//! for a restart with this process, as the operator decided on 2026-12-01.
//! It builds the live recorder's `SwitchableSession` the way `record.rs`
//! does and gives it the production port
//! (`ah_tui::workspace_tools::workspace_tools_for_this_terminal`) for the
//! session named on its command line, then reads keys from its terminal and
//! routes them through the live recorder's key router
//! (`SwitchableSession::handle_live_key`). It shares no memory with the viewer
//! that opened a tool before it: whatever it finds, it finds through the
//! multiplexer's pane markers.
//!
//! Usage: `workspace_tools_viewer_probe <SESSION_ID>`, run in the session's
//! workspace inside a multiplexer pane. It prints `PROBE-READY` once it
//! reads keys, and `PROBE-KEY` after each key it handled; it ends on
//! end of input or a signal.
//!
//! A second mode, `workspace_tools_viewer_probe split-tools <SESSION_ID>
//! <OUT>`, run inside a zellij pane (the viewer's pane, the split routine's
//! anchor), is the viewer side of
//! `crates/ah-cli/tests/split_routine_zellij.rs`: it opens four tools with
//! `placement = split` through the production placement
//! (`ah_tui_multiplexer::open_or_focus_workspace_tool`, which calls the
//! split routine `split_beside_viewer`), the terminal, the editor, the
//! changes viewer and another terminal, with the zellij backend, from inside
//! the pane as a viewer does. Before each it focuses its own pane, as the
//! user does by working in the viewer. After each it appends one JSON line
//! to `<OUT>`: the tool, what the placement answered, and the session's
//! pane listing (`zellij action list-panes --json --all`). It then appends
//! `DONE` and waits to be stopped, so its pane stays.

use std::cell::RefCell;
use std::io::Write as _;
use std::rc::Rc;
use std::sync::Arc;

use ah_core::WorkspaceFilesEnumerator;
use ah_recorder::TerminalState;
use ah_tui::settings::Settings;
use ah_tui::switchable::{SwitchableSession, TerminalModeSwitch};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};

const WIDTH: u16 = 120;
const HEIGHT: u16 = 30;

/// The probe draws nothing, so terminal mode changes are not applied.
struct NoModeSwitch;

impl TerminalModeSwitch for NoModeSwitch {
    fn set_alternate_screen(&mut self, _on: bool) -> std::io::Result<()> {
        Ok(())
    }
    fn set_mouse_capture(&mut self, _on: bool) -> std::io::Result<()> {
        Ok(())
    }
    fn set_bracketed_paste(&mut self, _on: bool) -> std::io::Result<()> {
        Ok(())
    }
}

fn live_session(
    settings: &Settings,
    workspace: &std::path::Path,
) -> Result<SwitchableSession, String> {
    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> = Arc::new(
        ah_repo::VcsRepo::new(workspace)
            .map_err(|error| format!("workspace repository: {error}"))?,
    );
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let autocomplete = Arc::new(AutocompleteDependencies {
        workspace_files,
        workspace_workflows,
        workspace_terms,
        settings: settings.clone(),
    });
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &autocomplete,
        "tools-probe",
        None,
        &Theme::default(),
    );
    let native = SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(TerminalState::new_with_scrollback(
            HEIGHT, WIDTH, 1_000,
        ))),
        WIDTH,
        HEIGHT,
        autocomplete,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    );
    let activity = AgentSessionViewModel::new(
        "tools-probe",
        Vec::new(),
        20,
        settings.clone(),
        None,
        Theme::default(),
    );
    Ok(SwitchableSession::for_live_recording(
        native,
        activity,
        TerminalConfig {
            alternate_screen: false,
            mouse_capture: false,
            bracketed_paste: false,
            ..TerminalConfig::minimal()
        },
        settings.clone(),
        Theme::default(),
        None,
    ))
}

/// The `split-tools` mode (see the module documentation).
fn split_tools(session_id: &str, out: &std::path::Path) -> Result<(), String> {
    use ah_mux_core::{Multiplexer, SplitDirection};
    use ah_process_output::ReliableOutput as _;
    use ah_tui_multiplexer::{
        ToolOpeningMode, ToolPaneLayout, WorkspaceToolRequest, open_or_focus_workspace_tool,
    };
    let mux =
        ah_mux::ZellijMultiplexer::new().map_err(|error| format!("zellij backend: {error}"))?;
    let anchor = mux
        .current_pane()
        .map_err(|error| format!("current pane: {error}"))?
        .ok_or("not inside a zellij pane")?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(out)
        .map_err(|error| format!("{}: {error}", out.display()))?;
    let steps = [
        ("terminal", ToolOpeningMode::OpenOrFocus),
        ("editor", ToolOpeningMode::OpenOrFocus),
        ("changes", ToolOpeningMode::OpenOrFocus),
        ("terminal", ToolOpeningMode::OpenNew),
    ];
    for (tool, mode) in steps {
        // The user works in the viewer before pressing the tool's key.
        let focused = mux.focus_pane(&anchor);
        let placed = open_or_focus_workspace_tool(
            &mux,
            &WorkspaceToolRequest {
                session_id,
                tool,
                command: "sleep 900",
                layout: ToolPaneLayout::Split(SplitDirection::Vertical),
                mode,
            },
        );
        std::thread::sleep(std::time::Duration::from_millis(500));
        let listing = ah_mux::zellij_command()
            .args(["action", "list-panes", "--json", "--all"])
            .stdin(std::process::Stdio::null())
            .reliable_output()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
        let panes: serde_json::Value =
            serde_json::from_str(&listing).unwrap_or(serde_json::Value::Null);
        let line = serde_json::json!({
            "anchor": anchor,
            "tool": tool,
            "focused_anchor": format!("{focused:?}"),
            "placed": format!("{placed:?}"),
            "panes": panes,
        });
        writeln!(file, "{line}").map_err(|error| format!("write: {error}"))?;
    }
    writeln!(file, "DONE").map_err(|error| format!("write: {error}"))?;
    loop {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    if let Some("split-tools") = std::env::args().nth(1).as_deref() {
        args.next();
        let session_id = args.next().ok_or("usage: split-tools <SESSION_ID> <OUT>")?;
        let out = args.next().ok_or("usage: split-tools <SESSION_ID> <OUT>")?;
        return split_tools(&session_id, std::path::Path::new(&out));
    }
    let session_id = std::env::args()
        .nth(1)
        .ok_or("usage: workspace_tools_viewer_probe <SESSION_ID>")?;
    let workspace =
        std::env::current_dir().map_err(|error| format!("working directory: {error}"))?;
    let settings = Settings::from_config().unwrap_or_default();
    let mut session = live_session(&settings, &workspace)?;
    // A new port: nothing of the viewer that opened the tool is here.
    session.set_workspace_tools(Box::new(
        ah_tui::workspace_tools::workspace_tools_for_this_terminal(
            &settings,
            &session_id,
            workspace,
        ),
    ));

    crossterm::terminal::enable_raw_mode().map_err(|error| format!("raw mode: {error}"))?;
    let mut out = std::io::stdout();
    let _ = write!(out, "PROBE-READY\r\n");
    let _ = out.flush();
    let mut switch = NoModeSwitch;
    let result = loop {
        match crossterm::event::read() {
            Ok(crossterm::event::Event::Key(key)) => {
                let outcome = session.handle_live_key(key, false, &mut switch);
                let _ = write!(out, "PROBE-KEY {outcome:?}\r\n");
                let _ = out.flush();
            }
            Ok(_) => {}
            Err(error) => break Err(format!("reading keys: {error}")),
        }
    };
    let _ = crossterm::terminal::disable_raw_mode();
    result
}

fn main() {
    if let Err(error) = run() {
        eprintln!("workspace_tools_viewer_probe: {error}");
        std::process::exit(1);
    }
}
