// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Click-to-open-file end-to-end harness (Session-Viewer-UI-Extensions M5).
//!
//! Runs the **real** production session-viewer loop (`run_session_viewer` →
//! `run_agent_activity_loop_sync` → `SwitchableSession`) in a PTY. Clicking a
//! cited path (driven by the `tui-testing` `click_text` primitive in the E2E
//! tests) exercises the chain from the recorder's marks to the open: span →
//! hit zone → open, and — with `file-open-split-mode = none` — hosts the
//! opened file full-screen so the E2E can assert the file's content is now on
//! screen.
//!
//! What it shows:
//!
//! - `--file <path>`: a terminal seeded with a line that cites `<path>`, with
//!   the source map the **real** annotation stage of the recorder makes over
//!   that terminal (this mode stands in for the recorder).
//! - `--ahr <recording>`: a recording. It replays the recording's terminal and
//!   places the file marks the recorder's annotation stage wrote into it (the
//!   recorded `LinkSpans` batches), as a viewer of the recording does; it
//!   recognizes nothing itself (`specs/Clickable-Identifiers.md` §
//!   "Transport": replaying a recording reproduces the native TUI and its
//!   marks). Its session events reach the Agent Activity view as a live
//!   session's do in `ah session view`: converted for the Activity model on
//!   the session-event channel, and unconverted on the mark-event channel,
//!   which carries the stage's marks on event text to the cards.
//!   `--view activity` starts the viewer in the Agent Activity view.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;

use ah_domain_types::SplitMode;
use ah_recorder::format::EVENT_TAG_LINK_SPANS;
use ah_recorder::{AnnotationStage, StageConfig, TerminalState};
use ah_rest_api_contract::{LinkSpan, SPAN_TERMINAL, SessionEvent};
use ah_tui::session_viewer_deps::{AgentSessionDependencies, AgentSessionUiMode};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::event_text_marks::deliver_wire_event;
use ah_tui::viewer::ViewerConfig;
use clap::Parser;

/// The view the viewer starts in.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum View {
    /// The native-TUI view (the agent's own terminal).
    Native,
    /// The Agent Activity view (the session's events as cards).
    Activity,
}

#[derive(Parser)]
struct Args {
    /// Workspace root (contains the cited file).
    #[arg(long)]
    workspace: PathBuf,
    /// Workspace-relative path the seeded terminal line cites.
    #[arg(long, required_unless_present = "ahr")]
    file: Option<String>,
    /// A recording to show instead of the seeded line, with its recorded
    /// marks.
    #[arg(long, conflicts_with = "file")]
    ahr: Option<PathBuf>,
    /// PTY columns / rows.
    #[arg(long, default_value_t = 60)]
    cols: u16,
    #[arg(long, default_value_t = 12)]
    rows: u16,
    /// The view to start in.
    #[arg(long, value_enum, default_value = "native")]
    view: View,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();

    let shown = match (&args.ahr, &args.file) {
        (Some(ahr), _) => recorded_session(ahr)?,
        (None, Some(file)) => seeded_terminal(&args, file)?,
        (None, None) => anyhow::bail!("--file or --ahr is required"),
    };

    // The recording's session events, delivered as `ah session view`
    // delivers a session's (`deliver_wire_event`): converted for the Activity
    // model, and the events that carry the stage's marks on event text also
    // unconverted, on the mark-event channel. The senders are dropped once
    // the events are queued, so each channel ends after them.
    let (live_session_event_rx, live_mark_event_rx) = if shown.events.is_empty() {
        (None, None)
    } else {
        let (tx, rx) = crossbeam_channel::unbounded();
        let (mark_tx, mark_rx) = crossbeam_channel::unbounded();
        for event in shown.events {
            // Both receivers are held right here; a send cannot fail.
            deliver_wire_event(event, &tx, Some(&mark_tx));
        }
        (Some(rx), Some(mark_rx))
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
        recording_terminal_state: shown.terminal_state,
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
        ui_mode: match args.view {
            View::Native => AgentSessionUiMode::SessionViewer,
            View::Activity => AgentSessionUiMode::AgentActivity,
        },
        activity_entries: Vec::new(),
        live_activity_rx: None,
        prompt_tx: None,
        show_task_entry: false,
        terminal_link_spans: shown.terminal_link_spans,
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
        live_session_event_rx,
        live_mark_event_rx,
        shared_view_banner: None,
        has_native_view: true,
        recorded_replay: None,
    };

    ah_tui::agent_session_loop::run_session_viewer(deps).await
}

/// What the viewer shows: a terminal, its file marks, and session events for
/// the Agent Activity view.
struct Shown {
    terminal_state: Rc<RefCell<TerminalState>>,
    terminal_link_spans: Vec<LinkSpan>,
    events: Vec<SessionEvent>,
}

/// A terminal whose (visible) line cites `file`, with the marks the
/// recorder's real annotation stage makes on it.
fn seeded_terminal(args: &Args, file: &str) -> anyhow::Result<Shown> {
    // Leading blank lines keep the cited line off row 0 so it stays visible
    // under the viewer's bottom-anchored auto-follow.
    let seed = format!("\r\n\r\n\r\nOpened path: {file} in the log\r\n");
    let terminal_state = Rc::new(RefCell::new(TerminalState::new_with_scrollback(
        args.rows, args.cols, 100_000,
    )));
    terminal_state.borrow_mut().process_data(seed.as_bytes());

    // The recorder's real annotation stage over the seeded terminal (the
    // same call the recorder makes for its post-record viewer): it loads the
    // workspace into its registry and marks the file citations on every held
    // line, producing SPAN_TERMINAL link spans keyed by absolute line index.
    let terminal_link_spans = AnnotationStage::new(StageConfig::for_workspace(&args.workspace))?
        .link_spans_for_held_lines(&terminal_state.borrow());
    Ok(Shown {
        terminal_state,
        terminal_link_spans,
        events: Vec::new(),
    })
}

/// The recording's terminal at its end, the terminal file marks the
/// recorder wrote into it, and its session events.
///
/// The marks of a line are the spans of the last `LinkSpans` batch that
/// placed marks on it: the stage writes a line's batch again when the line's
/// text or row changes, so a later batch for a line replaces the earlier one.
/// Every recorded event that is a session event goes to the Agent Activity
/// view, in recorded order.
fn recorded_session(ahr: &std::path::Path) -> anyhow::Result<Shown> {
    let replay = ah_recorder::replay::replay_ahr_file(ahr)?;
    let mut state =
        TerminalState::new_with_scrollback(replay.initial_rows, replay.initial_cols, 100_000);
    let mut by_line: BTreeMap<u32, Vec<LinkSpan>> = BTreeMap::new();
    let mut events = Vec::new();
    for event in &replay.events {
        match event {
            ah_recorder::AhrEvent::Data { data, .. } => state.process_data(data),
            ah_recorder::AhrEvent::Resize { cols, rows, .. } => state.resize(*cols, *rows),
            ah_recorder::AhrEvent::AgentEvent {
                event_kind_tag,
                payload,
                ..
            } => {
                // Records that are not session events (request captures and
                // the like) carry other payloads; they are not shown.
                let Ok(session_event) = serde_json::from_slice::<SessionEvent>(payload) else {
                    continue;
                };
                if *event_kind_tag == EVENT_TAG_LINK_SPANS {
                    if let SessionEvent::LinkSpans(batch) = &session_event {
                        if batch.source == SPAN_TERMINAL {
                            let mut lines: BTreeMap<u32, Vec<LinkSpan>> = BTreeMap::new();
                            for span in &batch.spans {
                                lines.entry(span.line).or_default().push(span.clone());
                            }
                            by_line.extend(lines);
                        }
                    }
                }
                events.push(session_event);
            }
            _ => {}
        }
    }
    Ok(Shown {
        terminal_state: Rc::new(RefCell::new(state)),
        terminal_link_spans: by_line.into_values().flatten().collect(),
        events,
    })
}
