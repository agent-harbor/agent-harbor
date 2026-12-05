// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `terminal` theme paints with the terminal's own palette
//! (`specs/TUI-Color-Theme.md` TCT-AREQ2): a frame of the session viewer, in
//! the Agent Activity view and in the native view, drawn the way the viewer
//! loop draws it, carries no RGB colour and no colour index above 15, and its
//! muted text is the default foreground with the dim attribute.

use std::cell::RefCell;
use std::rc::Rc;

use ah_tui::switchable::{ActiveUi, SwitchableSession, WriterModeSwitch};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::{TerminalBackground, Theme};
use ah_tui::viewer::ViewerConfig;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

/// A session with a card of each common kind: a prompt, a thought, a
/// finished and a running tool, a file edit, an error log.
fn events() -> Vec<ah_core::SessionEvent> {
    let ts = chrono::Utc::now();
    vec![
        ah_core::SessionEvent::UserInput {
            author: "user".into(),
            content: "Add a parser for the config file.".into(),
            ts,
        },
        ah_core::SessionEvent::Thought {
            thought: "I will read the config module first.".into(),
            reasoning: None,
            ts,
        },
        ah_core::SessionEvent::ToolUse {
            tool_name: "Read".into(),
            tool_execution_id: "t1".into(),
            tool_args: "{\"file_path\":\"src/config.rs\"}".into(),
            status: ah_domain_types::task::ToolStatus::Started,
            ts,
        },
        ah_core::SessionEvent::ToolResult {
            tool_name: "Read".into(),
            tool_execution_id: "t1".into(),
            tool_output: "pub struct Config {}".into(),
            status: ah_domain_types::task::ToolStatus::Completed,
            ts,
        },
        ah_core::SessionEvent::FileEdit {
            file_path: "src/config.rs".into(),
            lines_added: 12,
            lines_removed: 3,
            description: Some("Parse the file".into()),
            ts,
        },
        ah_core::SessionEvent::Log {
            message: "error: the build failed".into(),
            tool_execution_id: None,
            level: ah_domain_types::task::LogLevel::Error,
            ts,
        },
        ah_core::SessionEvent::ToolUse {
            tool_name: "Bash".into(),
            tool_execution_id: "t2".into(),
            tool_args: "{\"command\":\"cargo test\"}".into(),
            status: ah_domain_types::task::ToolStatus::Started,
            ts,
        },
    ]
}

/// The switchable session the viewer loop drives, over a native terminal
/// that printed a line, with `events` folded into the Activity model.
fn session(theme: &Theme, cols: u16, rows: u16) -> SwitchableSession {
    let config = ViewerConfig {
        terminal_cols: cols,
        terminal_rows: rows,
        scrollback: 1000,
        is_replay_mode: true,
    };
    let state = Rc::new(RefCell::new(
        ah_recorder::TerminalState::new_with_scrollback(rows, cols, 1000),
    ));
    state.borrow_mut().process_data(b"agent output\r\n$ ");
    let native = ah_tui::viewer::build_session_viewer_view_model(state, &config, None, theme);
    let activity = ah_tui::agent_session_loop::build_agent_activity_view_model(
        &config,
        ah_tui::settings::Settings::default(),
        None,
        theme.clone(),
    );
    let mut session = SwitchableSession::new(
        ActiveUi::Activity,
        native,
        activity,
        TerminalConfig::minimal(),
        TerminalConfig::minimal(),
        ah_tui::settings::Settings::default(),
        theme.clone(),
        true,
    );
    session.set_agent_display_name(Some("Claude".into()));
    for event in events() {
        session.feed_session_event(&event);
    }
    session.activity_mut().set_render_now(Some(std::time::Instant::now()));
    // A replay shows no composer; every card has the room.
    session.activity_mut().set_show_task_entry(false);
    session
}

/// Every cell that is not an ANSI colour 0-15 or a default colour.
fn non_ansi_cells(buffer: &Buffer) -> Vec<String> {
    let ansi = |color: Color| match color {
        Color::Rgb(..) => false,
        Color::Indexed(index) => index < 16,
        _ => true,
    };
    let area = buffer.area;
    let mut bad = Vec::new();
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = &buffer[(x, y)];
            if !ansi(cell.fg) || !ansi(cell.bg) {
                bad.push(format!(
                    "({x},{y}) {:?} fg {:?} bg {:?}",
                    cell.symbol(),
                    cell.fg,
                    cell.bg
                ));
            }
        }
    }
    bad
}

fn dim_cells(buffer: &Buffer) -> usize {
    buffer
        .content
        .iter()
        .filter(|cell| cell.modifier.contains(Modifier::DIM) && cell.symbol().trim() != "")
        .count()
}

/// Under `terminal-dark` and `terminal-light`, the Activity view and the
/// native view (its status row and chrome) emit only ANSI colours 0-15 and
/// the default colours, and muted text is dim.
///
/// @spec specs/TUI-Color-Theme.md#tct-areq2-the-terminal-theme-paints-with-the-terminals-own-palette
#[test]
fn terminal_theme_frames_carry_no_rgb() {
    for background in [TerminalBackground::Dark, TerminalBackground::Light] {
        let theme = Theme::terminal(background);
        let (cols, rows) = (100, 60);
        let mut session = session(&theme, cols, rows);
        let mut terminal = Terminal::new(TestBackend::new(cols, rows)).expect("terminal");

        session.render(&mut terminal).expect("render the Activity view");
        let activity = terminal.backend().buffer().clone();
        let rows: Vec<String> = (0..rows)
            .map(|y| (0..cols).map(|x| activity[(x, y)].symbol().to_string()).collect())
            .collect();
        assert!(
            rows.iter().any(|row| row.contains("build failed"))
                && rows.iter().any(|row| row.contains("parser for the config file")),
            "{background:?}: the Activity view shows the session's cards:\n{}",
            rows.join("\n")
        );
        let bad = non_ansi_cells(&activity);
        assert!(bad.is_empty(), "{background:?} Activity view: {bad:#?}");
        assert!(
            dim_cells(&activity) > 0,
            "{background:?}: muted text is drawn dim"
        );

        let mut switch_out = Vec::new();
        session
            .set_active(ActiveUi::Native, &mut WriterModeSwitch(&mut switch_out))
            .expect("switch to the native view");
        session.render(&mut terminal).expect("render the native view");
        let native = terminal.backend().buffer().clone();
        let bad = non_ansi_cells(&native);
        assert!(bad.is_empty(), "{background:?} native view: {bad:#?}");
    }
}

/// The check above can fail: the same session under an RGB theme carries
/// RGB cells.
#[test]
fn an_rgb_theme_frame_is_caught() {
    let theme = Theme::default();
    let mut session = session(&theme, 100, 30);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("terminal");
    session.render(&mut terminal).expect("render");
    assert!(!non_ansi_cells(terminal.backend().buffer()).is_empty());
}
