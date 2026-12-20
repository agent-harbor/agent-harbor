// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Click-to-open-file end-to-end harness (Session-Viewer-UI-Extensions M5).
//!
//! Runs the **real** production session-viewer loop (`run_session_viewer` →
//! `run_agent_activity_loop_sync` → `SwitchableSession`) in a PTY, seeded with a
//! terminal line that cites a workspace file, and with the M4 source map produced
//! by the **real** executor-side link scanner over that same recorded terminal.
//! Clicking the cited path (driven by the `tui-testing` `click_text` primitive in
//! the E2E test) exercises the full chain: emission → span → hit zone → open,
//! and — with `file-open-split-mode = none` — hosts the opened file full-screen
//! so the E2E can assert the file's content is now on screen.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use ah_domain_types::SplitMode;
use ah_recorder::{LineIndex, LinkResolver, TerminalState, WorkspaceIndex};
use ah_tui::session_viewer_deps::{AgentSessionDependencies, AgentSessionUiMode};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::viewer::ViewerConfig;
use clap::Parser;

#[derive(Parser)]
struct Args {
    /// Workspace root (contains the cited file).
    #[arg(long)]
    workspace: PathBuf,
    /// Workspace-relative path the seeded terminal line cites.
    #[arg(long)]
    file: String,
    /// PTY columns / rows.
    #[arg(long, default_value_t = 60)]
    cols: u16,
    #[arg(long, default_value_t = 12)]
    rows: u16,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();

    // Seed a terminal whose (visible) line cites the workspace file. Leading
    // blank lines keep the cited line off row 0 so it stays visible under the
    // viewer's bottom-anchored auto-follow.
    let seed = format!("\r\n\r\n\r\nOpened path: {} in the log\r\n", args.file);
    let terminal_state = Rc::new(RefCell::new(TerminalState::new_with_scrollback(
        args.rows, args.cols, 100_000,
    )));
    terminal_state.borrow_mut().process_data(seed.as_bytes());

    // Real executor-side eager resolution over the recorded terminal (the same
    // path record.rs uses): build the workspace index and resolve each in-memory
    // line, producing SPAN_TERMINAL link spans keyed by absolute line index.
    let terminal_link_spans = {
        let index = WorkspaceIndex::build(&args.workspace)?;
        let resolver = LinkResolver::new(index, None, HashSet::new());
        let ts = terminal_state.borrow();
        // Absolute indices of the held lines: they start past any lines that
        // dropped off the top of the scrollback.
        let first = ts.first_line_index_in_memory().as_usize();
        let total = ts.total_output_lines_in_memory();
        let mut spans = Vec::new();
        for i in first..first + total {
            if let Some(content) = ts.line_content_by_line_index(LineIndex(i)) {
                spans.append(&mut resolver.resolve_terminal_line(&content, i as u32, 0));
            }
        }
        spans
    };

    // Click-to-open on; open files full-screen so the E2E can assert the file's
    // content dominates the screen. Per the spec the in-viewer case hosts the
    // editor **in the pane's PTY**; we point `editor.open-command` at a small
    // deterministic stand-in editor — `cat {file}` prints the file into the pane,
    // then a blocking `cat` keeps the process alive (like a real editor holding
    // the view) until the harness PTY closes. This proves the command really runs
    // inside the pane's PTY (the file content is produced by the spawned process,
    // not read into a static buffer).
    let settings = ah_tui::settings::Settings {
        click_to_open: Some(true),
        file_open_split_mode: Some(SplitMode::None),
        // `open-command` is parsed as argv and never interpreted implicitly by a
        // shell. Invoke one explicitly so the fixture prints the file and remains
        // alive for the real-PTY click assertion.
        editor_open_command: Some("sh -c 'cat \"$1\"; cat' sh {file}".to_string()),
        ..ah_tui::settings::Settings::default()
    };

    let deps = AgentSessionDependencies {
        recording_terminal_state: terminal_state,
        viewer_config: ViewerConfig {
            terminal_cols: args.cols,
            terminal_rows: args.rows,
            scrollback: 100_000,
            is_replay_mode: false,
        },
        task_manager: ah_tui_multiplexer::create_session_viewer_task_manager()
            .await
            .expect("task manager"),
        autocomplete: None,
        settings,
        theme: Theme::default(),
        terminal_config: TerminalConfig {
            alternate_screen: true,
            mouse_capture: true,
            bracketed_paste: true,
            ..TerminalConfig::minimal()
        },
        ui_mode: AgentSessionUiMode::SessionViewer,
        activity_entries: Vec::new(),
        live_activity_rx: None,
        prompt_tx: None,
        show_task_entry: false,
        terminal_link_spans,
        workspace_root: Some(args.workspace),
        workspace_tools_session_id: None,
        session_share_api: None,
        session_id: None,
        agent_display_name: None,
        status_row_facts: Default::default(),
        live_pty_rx: None,
        keystroke_tx: None,
        recording_moment_index: None,
        recording_seek_rpc: None,
        earliest_buffered_byte: 0,
        backlog_floor_rx: None,
        follower_updates_rx: None,
        live_session_event_rx: None,
        shared_view_banner: None,
        has_native_view: true,
        recorded_replay: None,
        recorded_session_events: Vec::new(),
    };

    ah_tui::agent_session_loop::run_session_viewer(deps).await
}
