// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session viewer keeps the text attributes the agent draws with
//! (issues/2026-11-03-the-session-viewer-drops-the-dim-attribute-so-claude-codes-suggestions-look-typed.org).
//!
//! Claude Code draws its input-box hints -- the empty prompt's `Try "..."`
//! placeholder and the grey `Continue with ...` suggestion after a turn --
//! with SGR 2 (dim). The viewer turned each recorded cell back into a ratatui
//! style but mapped only bold, italic, underline and reverse, so dim was lost
//! and a suggestion looked like text the user had typed.
//!
//! Layers (per `docs/contributors/Designing-Automated-Tests.md`): the rendered
//! view (the ratatui `TestBackend` buffer of `render_session_viewer` over a
//! recorder `TerminalState`), and the bytes that frame puts on the viewer's
//! terminal through the crossterm backend the live viewer draws with.
//!
//! @tag tui session-viewer
//! @spec specs/ah-agent-record.md

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use ah_recorder::TerminalState;
use ah_tui::theme::Theme;
use ah_tui::view::HitTestRegistry;
use ah_tui::view::session_viewer::render_session_viewer;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{
    SessionViewerMode, SessionViewerMouseAction, SessionViewerViewModel,
};
use ratatui::backend::{CrosstermBackend, TestBackend};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::{Terminal, TerminalOptions, Viewport};

const WIDTH: u16 = 60;
/// The agent's PTY height; the viewer is one row taller for its status row.
const PTY_ROWS: u16 = 6;
const VIEWER_ROWS: u16 = PTY_ROWS + 1;

/// The attributes the viewer maps from a recorded cell. Plain text carries
/// none of them.
const TEXT_ATTRIBUTES: Modifier = Modifier::BOLD
    .union(Modifier::DIM)
    .union(Modifier::ITALIC)
    .union(Modifier::UNDERLINED)
    .union(Modifier::REVERSED);

fn make_view_model() -> SessionViewerViewModel {
    use ah_core::WorkspaceFilesEnumerator;
    use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};

    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(ah_repo::VcsRepo::new(std::path::PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let autocomplete_deps = Arc::new(AutocompleteDependencies {
        workspace_files,
        workspace_workflows,
        workspace_terms,
        settings: ah_tui::settings::Settings::default(),
    });
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &autocomplete_deps,
        "text-attributes",
        None,
        &Theme::default(),
    );
    let terminal_state = TerminalState::new_with_scrollback(PTY_ROWS, WIDTH, 100);
    let mut vm = SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        WIDTH,
        VIEWER_ROWS,
        autocomplete_deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    );
    vm.hide_task_entry();
    vm
}

/// A viewer whose recorded terminal has received the agent's `bytes`.
fn viewer_with_agent_output(bytes: &[u8]) -> SessionViewerViewModel {
    let vm = make_view_model();
    vm.recording_terminal_state.borrow_mut().process_data(bytes);
    vm
}

/// Feed the agent's output, render one viewer frame and return its buffer.
fn render_agent_output(bytes: &[u8]) -> Buffer {
    let mut vm = viewer_with_agent_output(bytes);
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, VIEWER_ROWS)).expect("terminal");
    let mut hits = HitTestRegistry::<SessionViewerMouseAction>::new();
    terminal
        .draw(|f| render_session_viewer(f, &mut vm, &mut hits, &Theme::default()))
        .expect("render");
    terminal.backend().buffer().clone()
}

/// The text of row `y` (ASCII content only).
fn row_text(buffer: &Buffer, y: u16) -> String {
    (0..buffer.area().width).map(|x| buffer[(x, y)].symbol()).collect()
}

/// Assert that every cell of `word` on row `y` carries exactly `expected` of
/// the text attributes.
fn assert_word_attributes(buffer: &Buffer, y: u16, word: &str, expected: Modifier) {
    let text = row_text(buffer, y);
    let start = text.find(word).unwrap_or_else(|| panic!("row {y} {text:?} lacks {word:?}"));
    for x in start..start + word.len() {
        let modifier = buffer[(x as u16, y)].modifier & TEXT_ATTRIBUTES;
        assert_eq!(
            modifier, expected,
            "{word:?} at row {y} col {x}: expected {expected:?}, got {modifier:?}"
        );
    }
}

/// A dim placeholder after the prompt glyph renders dim, and the text after
/// the SGR 0 that ends it does not.
#[test]
fn dim_placeholder_renders_dim_and_the_text_after_it_does_not() {
    let buffer = render_agent_output(b"> \x1b[2mTry \"refactor\"\x1b[0m typed\r\n");

    assert_word_attributes(&buffer, 0, ">", Modifier::empty());
    assert_word_attributes(&buffer, 0, "Try \"refactor\"", Modifier::DIM);
    assert_word_attributes(&buffer, 0, "typed", Modifier::empty());

    // Cell-precise over the whole row: dim on the placeholder's cells and on
    // no other, including the space before the typed text and the blank cells
    // after it.
    let text = row_text(&buffer, 0);
    let placeholder = "Try \"refactor\"";
    let start = text.find(placeholder).expect("row has the placeholder");
    let dim_cols = start..start + placeholder.len();
    for x in 0..WIDTH {
        let expected = if dim_cols.contains(&usize::from(x)) {
            Modifier::DIM
        } else {
            Modifier::empty()
        };
        assert_eq!(
            buffer[(x, 0)].modifier & TEXT_ATTRIBUTES,
            expected,
            "row 0 col {x} of {text:?}"
        );
    }
}

/// Dim keeps the agent's 256-colour foreground (Claude Code's muted
/// suggestion), and SGR 22 ends dim without ending the colour.
#[test]
fn dim_keeps_the_256_colour_foreground_and_sgr_22_ends_it() {
    let buffer = render_agent_output(b"\x1b[38;5;246m\x1b[2mContinue\x1b[22m with\x1b[0m\r\n");

    assert_word_attributes(&buffer, 0, "Continue", Modifier::DIM);
    assert_word_attributes(&buffer, 0, "with", Modifier::empty());
    for x in 0.."Continue with".len() as u16 {
        assert_eq!(
            buffer[(x, 0)].fg,
            ratatui::style::Color::Indexed(246),
            "col {x} keeps the agent's 256-colour foreground"
        );
    }
}

/// Every attribute the recorder's terminal tracks reaches the viewer's
/// buffer, on its own word only.
#[test]
fn each_text_attribute_renders_on_its_own_word() {
    let buffer = render_agent_output(
        b"\x1b[1mbold\x1b[0m \x1b[2mdim\x1b[0m \x1b[3mitalic\x1b[0m \
          \x1b[4munder\x1b[0m \x1b[7mrev\x1b[0m plain\r\n\
          \x1b[1;3;4mmixed\x1b[0m",
    );

    assert_word_attributes(&buffer, 0, "bold", Modifier::BOLD);
    assert_word_attributes(&buffer, 0, "dim", Modifier::DIM);
    assert_word_attributes(&buffer, 0, "italic", Modifier::ITALIC);
    assert_word_attributes(&buffer, 0, "under", Modifier::UNDERLINED);
    assert_word_attributes(&buffer, 0, "rev", Modifier::REVERSED);
    assert_word_attributes(&buffer, 0, "plain", Modifier::empty());
    assert_word_attributes(
        &buffer,
        1,
        "mixed",
        Modifier::BOLD | Modifier::ITALIC | Modifier::UNDERLINED,
    );
}

/// The bytes the viewer writes to its terminal for the frame carry SGR 2
/// before the placeholder and leave dim (SGR 22 or SGR 0) before the typed
/// text: one `Terminal::draw` of `render_session_viewer` through the crossterm
/// backend the live viewer uses (a fixed viewport, so no tty is queried).
#[test]
fn viewer_terminal_output_carries_sgr_2_for_the_dim_placeholder() {
    let mut vm = viewer_with_agent_output(b"> \x1b[2mTry \"refactor\"\x1b[0m typed\r\n");

    let written = SharedBytes::default();
    let mut terminal = Terminal::with_options(
        CrosstermBackend::new(written.clone()),
        TerminalOptions {
            viewport: Viewport::Fixed(Rect::new(0, 0, WIDTH, VIEWER_ROWS)),
        },
    )
    .expect("terminal");
    let mut hits = HitTestRegistry::<SessionViewerMouseAction>::new();
    terminal
        .draw(|f| render_session_viewer(f, &mut vm, &mut hits, &Theme::default()))
        .expect("render");
    drop(terminal);
    let bytes = String::from_utf8(written.0.borrow().clone()).expect("utf-8 frame");

    let placeholder = bytes.find("Try").expect("frame has the placeholder");
    let typed = bytes.find("typed").expect("frame has the typed text");
    let before_placeholder = &bytes[..placeholder];
    let dim_on = before_placeholder.rfind("\x1b[2m").unwrap_or_else(|| {
        panic!(
            "no SGR 2 before the placeholder: {}",
            printable(before_placeholder)
        )
    });
    let dim_reset = |s: &str| s.contains("\x1b[22m") || s.contains("\x1b[0m");
    assert!(
        !dim_reset(&bytes[dim_on..placeholder]),
        "dim is reset before the placeholder: {}",
        printable(&bytes[dim_on..placeholder])
    );
    assert!(
        dim_reset(&bytes[placeholder..typed]),
        "dim is not reset before the typed text: {}",
        printable(&bytes[placeholder..typed])
    );
}

/// `s` with ESC spelled `^[` and other non-printables as `?`, for assertion
/// messages.
fn printable(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\x1b' => "^[".to_string(),
            c if c.is_ascii_graphic() || c == ' ' => c.to_string(),
            _ => "?".to_string(),
        })
        .collect()
}

/// A writer whose bytes stay readable after the backend that owns it has
/// written them.
#[derive(Clone, Default)]
struct SharedBytes(Rc<RefCell<Vec<u8>>>);

impl std::io::Write for SharedBytes {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
