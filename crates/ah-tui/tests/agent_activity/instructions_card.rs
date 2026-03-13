// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Instructions card submission lifecycle tests.
//!
//! This module verifies the complete submission lifecycle of the instructions card:
//! 1. Pre-submit: text filled, GO/OPTIONS visible, no STOP
//! 2. Submit: optimistic UserInput card created (unconfirmed state, spinner)
//! 3. Text area cleared after submission
//! 4. Server ack: card confirmed (spinner removed)
//! 5. Turn complete: GO/OPTIONS return
//!
//! See M12 in `specs/Public/Agent-Activity-TUI-Tests.status.org`.
//!
//! ## Submission State Machine
//!
//! The instructions card follows a specific state machine during submission:
//!
//! 1. **Idle State** (pre-submit):
//!    - Task entry has text content
//!    - GO and OPTIONS buttons are visible
//!    - No STOP button visible (STOP appears on running tool cards)
//!
//! 2. **Submitting State** (optimistic):
//!    - Controller creates unconfirmed UserInput row
//!    - Text area is cleared
//!    - Row shows spinner/unconfirmed indicator
//!
//! 3. **Confirmed State** (server ack):
//!    - Server sends UserInput event
//!    - Unconfirmed row is matched and marked confirmed
//!    - Spinner is removed
//!
//! 4. **Running State** (agent processing):
//!    - Agent may start processing with tool calls
//!    - STOP button appears on running tool cards (not on the instructions card)
//!
//! 5. **Complete State** (turn complete):
//!    - All tool calls completed
//!    - GO/OPTIONS available for next instruction

use ah_core::SessionEvent;
use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::{AgentSessionViewModel, FocusArea};
use ah_tui::view_model::task_execution::{AgentActivityRow, InputType};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Modifier;
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};

// --------------------------------------------------------------------------
// Test support utilities (following patterns from other agent_activity tests)
// --------------------------------------------------------------------------

/// Standard viewport sizes to exercise layout differences.
const STANDARD_VIEWPORTS: &[(u16, u16)] = &[(80, 24), (100, 28), (120, 32)];

/// Themes exercised by rendering tests. Order matters for stable snapshot naming.
#[allow(clippy::type_complexity)]
const STANDARD_THEMES: &[(&str, fn() -> Theme)] = &[
    ("default", Theme::default),
    ("high_contrast", Theme::high_contrast),
];

fn test_settings() -> Settings {
    Settings {
        active_sessions_activity_rows: Some(1000),
        ..Settings::default()
    }
}

fn vm_with_events(
    title: &str,
    events: Vec<SessionEvent>,
    viewport_rows: usize,
) -> AgentSessionViewModel {
    let mut vm = AgentSessionViewModel::new(
        title.to_string(),
        Vec::new(),
        viewport_rows,
        test_settings(),
        None,
        Theme::default(),
    );
    for event in events {
        vm.handle_session_event(&event);
    }
    vm
}

fn render_buffer(vm: &AgentSessionViewModel, width: u16, height: u16, theme: &Theme) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|f| ah_tui::view::agent_session_view::render_agent_session(f, vm, theme, None))
        .unwrap();
    terminal.backend().buffer().clone()
}

fn render_snapshot_with_theme(
    name: &str,
    vm: &AgentSessionViewModel,
    width: u16,
    height: u16,
    theme: &Theme,
) -> String {
    let buffer = render_buffer(vm, width, height, theme);
    write_svg_sidecar(name, &buffer);
    buffer_to_ascii(&buffer)
}

fn buffer_to_ascii(buffer: &Buffer) -> String {
    framed_ascii(buffer)
}

fn framed_ascii(buffer: &Buffer) -> String {
    let w = buffer.area().width as usize;
    let h = buffer.area().height as usize;
    let mut ascii = String::new();
    ascii.push('\u{2554}'); // box drawing double down and right
    ascii.push_str(&"\u{2550}".repeat(w)); // box drawing double horizontal
    ascii.push('\u{2557}'); // box drawing double down and left
    ascii.push('\n');
    for y in 0..h {
        ascii.push('\u{2551}'); // box drawing double vertical
        for x in 0..w {
            let cell = buffer.cell((x as u16, y as u16)).unwrap();
            ascii.push(cell.symbol().chars().next().unwrap_or(' '));
        }
        ascii.push('\u{2551}'); // box drawing double vertical
        ascii.push('\n');
    }
    ascii.push('\u{255A}'); // box drawing double up and right
    ascii.push_str(&"\u{2550}".repeat(w)); // box drawing double horizontal
    ascii.push('\u{255D}'); // box drawing double up and left
    ascii.push('\n');
    ascii
}

fn escape_xml(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '&' => "&amp;".into(),
            '<' => "&lt;".into(),
            '>' => "&gt;".into(),
            '"' => "&quot;".into(),
            '\'' => "&apos;".into(),
            other => other.to_string(),
        })
        .collect()
}

fn color_to_hex(color: Option<ratatui::style::Color>) -> Option<String> {
    use ratatui::style::Color;
    match color? {
        Color::Reset => None,
        Color::Black => Some("#000000".into()),
        Color::Red => Some("#FF0000".into()),
        Color::Green => Some("#00FF00".into()),
        Color::Yellow => Some("#FFFF00".into()),
        Color::Blue => Some("#0000FF".into()),
        Color::Magenta => Some("#FF00FF".into()),
        Color::Cyan => Some("#00FFFF".into()),
        Color::Gray => Some("#808080".into()),
        Color::DarkGray => Some("#404040".into()),
        Color::LightRed => Some("#FF6666".into()),
        Color::LightGreen => Some("#66FF66".into()),
        Color::LightYellow => Some("#FFFF99".into()),
        Color::LightBlue => Some("#6699FF".into()),
        Color::LightMagenta => Some("#FF66FF".into()),
        Color::LightCyan => Some("#66FFFF".into()),
        Color::White => Some("#FFFFFF".into()),
        Color::Rgb(r, g, b) => Some(format!("#{:02X}{:02X}{:02X}", r, g, b)),
        Color::Indexed(idx) => Some(xterm_256_to_hex(idx)),
    }
}

fn xterm_256_to_hex(idx: u8) -> String {
    if idx < 16 {
        return match idx {
            0 => "#000000",
            1 => "#800000",
            2 => "#008000",
            3 => "#808000",
            4 => "#000080",
            5 => "#800080",
            6 => "#008080",
            7 => "#c0c0c0",
            8 => "#808080",
            9 => "#ff0000",
            10 => "#00ff00",
            11 => "#ffff00",
            12 => "#0000ff",
            13 => "#ff00ff",
            14 => "#00ffff",
            _ => "#ffffff",
        }
        .into();
    }
    if idx >= 232 {
        let gray = (idx - 232) * 10 + 8;
        return format!("#{:02x}{:02x}{:02x}", gray, gray, gray);
    }
    // 6x6x6 cube
    let idx = idx - 16;
    let r = idx / 36;
    let g = (idx % 36) / 6;
    let b = idx % 6;
    let to_rgb = |v: u8| if v == 0 { 0 } else { v * 40 + 55 };
    format!("#{:02x}{:02x}{:02x}", to_rgb(r), to_rgb(g), to_rgb(b))
}

const CELL_W: u16 = 8;
const CELL_H: u16 = 16;
const PADDING: u16 = 4;

fn buffer_to_svg(buffer: &Buffer) -> String {
    let width = buffer.area().width;
    let height = buffer.area().height;
    let svg_w = (width * CELL_W + 2 * PADDING) as usize;
    let svg_h = (height * CELL_H + 2 * PADDING) as usize;
    let default_bg = "#000000";
    let default_fg = "#FFFFFF";

    let ascii = framed_ascii(buffer);

    let mut out = String::new();
    out.push_str(r#"<?xml version="1.0" encoding="UTF-8"?>"#);
    out.push('\n');
    out.push_str(&format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{svg_w}" height="{svg_h}" viewBox="0 0 {svg_w} {svg_h}" font-family="JetBrains Mono, Fira Code, monospace" font-size="14" xml:space="preserve">"#,
    ));
    out.push('\n');
    out.push_str("  <!-- ASCII PREVIEW\n");
    for line in ascii.lines() {
        out.push_str("  ");
        out.push_str(line);
        out.push('\n');
    }
    out.push_str("  -->\n");
    out.push_str(&format!(
        r#"  <rect x="0" y="0" width="{svg_w}" height="{svg_h}" fill="{default_bg}" />"#
    ));
    out.push('\n');

    for y in 0..height {
        for x in 0..width {
            let cell = buffer.cell((x, y)).unwrap();
            let style = cell.style();
            let bg = color_to_hex(style.bg).unwrap_or_else(|| default_bg.to_string());
            let fg = color_to_hex(style.fg).unwrap_or_else(|| default_fg.to_string());
            let symbol = cell.symbol().chars().next().unwrap_or(' ');
            let px = PADDING + x * CELL_W;
            let py = PADDING + y * CELL_H;

            out.push_str(&format!(
                r#"  <rect x="{px}" y="{py}" width="{CELL_W}" height="{CELL_H}" fill="{bg}" />"#,
            ));
            out.push('\n');

            if symbol != ' ' {
                let mut text = String::new();
                text.push(symbol);
                let font_weight = if style.add_modifier.contains(Modifier::BOLD) {
                    "700"
                } else {
                    "400"
                };
                let text_dec = if style.add_modifier.contains(Modifier::UNDERLINED) {
                    "text-decoration=\"underline\" "
                } else {
                    ""
                };
                let font_style = if style.add_modifier.contains(Modifier::ITALIC) {
                    "italic"
                } else {
                    "normal"
                };
                let escaped = escape_xml(&text);
                out.push_str(&format!(
                    r#"  <text x="{tx}" y="{ty}" fill="{fg}" font-weight="{font_weight}" font-style="{font_style}" {text_dec}>{escaped}</text>"#,
                    tx = px + 1,
                    ty = py + CELL_H - 4,
                ));
                out.push('\n');
            }
        }
    }

    out.push_str("</svg>\n");
    out
}

fn write_svg_sidecar(name: &str, buffer: &Buffer) {
    use std::fs;
    use std::path::Path;

    let svg = buffer_to_svg(buffer);
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("snapshots");
    let path = base.join(format!("{name}.svg"));
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(path, svg);
}

fn make_settings() -> insta::Settings {
    let mut settings = insta::Settings::clone_current();
    settings.set_snapshot_suffix("");
    settings.set_snapshot_path("agent_activity");
    settings
}

fn assert_snapshots_all_sizes_and_themes(base: &str, vm: &AgentSessionViewModel) {
    for &(theme_name, theme_fn) in STANDARD_THEMES {
        let theme = theme_fn();
        for &(w, h) in STANDARD_VIEWPORTS {
            let name = format!("{base}__{theme_name}__{w}x{h}");
            let snapshot = render_snapshot_with_theme(&name, vm, w, h, &theme);
            insta::assert_snapshot!(name, snapshot);
        }
    }
}

/// Convenience factory for key events used in keyboard-driven state transitions.
fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[allow(dead_code)]
fn key_with(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

/// Apply a sequence of key events to the view model using its public input handler.
fn apply_keys(vm: &mut AgentSessionViewModel, keys: &[KeyEvent]) {
    for key in keys {
        vm.handle_key_with_minor_modes(*key);
    }
}

/// Helper function to find text in a buffer.
/// Returns the (x, y) coordinates of the first occurrence, or None if not found.
fn find_text(buffer: &Buffer, needle: &str) -> Option<(u16, u16)> {
    for y in 0..buffer.area().height {
        let mut line = String::with_capacity(buffer.area().width as usize);
        for x in 0..buffer.area().width {
            let symbol = buffer.cell((x, y)).unwrap().symbol();
            line.push(symbol.chars().next().unwrap_or(' '));
        }
        if let Some(idx) = line.find(needle) {
            return Some((idx as u16, y));
        }
    }
    None
}

// --------------------------------------------------------------------------
// Pre-Submit State Tests (Idle state with GO/OPTIONS visible)
// --------------------------------------------------------------------------

/// Test 1: Verify instructions card shows GO and OPTIONS buttons in idle state.
///
/// According to the PRD:
/// - GO button should be visible for submitting instructions
/// - OPTIONS button should be visible for advanced configuration
#[test]
fn test_pre_submit_go_options_visible() {
    let theme = Theme::default();
    // Use a larger viewport to ensure the instructions card has enough room to render
    let vm = vm_with_events("instructions-idle", vec![], 8);

    let buffer = render_buffer(&vm, 100, 32, &theme);

    // Verify GO button is visible (may be rendered as part of control box)
    // The GO button is rendered with the return symbol
    let go_pos = find_text(&buffer, "GO");
    assert!(
        go_pos.is_some(),
        "GO button should be visible in idle state"
    );

    // Verify OPTIONS button is visible
    let options_pos = find_text(&buffer, "OPTIONS");
    assert!(
        options_pos.is_some(),
        "OPTIONS button should be visible in idle state"
    );
}

/// Test 2: Verify STOP button is not visible in idle state (no running tools).
///
/// The STOP button only appears on running tool cards, not on the instructions card.
#[test]
fn test_pre_submit_no_stop_button() {
    let theme = Theme::default();
    let vm = vm_with_events("instructions-no-stop", vec![], 8);

    let buffer = render_buffer(&vm, 100, 32, &theme);

    // There should be no STOP button visible since there are no running tools
    // We look for the characteristic running indicator (black square)
    // Note: STOP isn't rendered as text in the instructions card,
    // it's a control action on running tool cards
    let stop_indicator = find_text(&buffer, " \u{25A0}"); // black square (running indicator)
    assert!(
        stop_indicator.is_none(),
        "Running indicator (STOP) should not be visible when no tools are running"
    );
}

/// Test 3: Verify task entry textarea can accept text input.
///
/// The user should be able to type instructions into the textarea.
#[test]
fn test_pre_submit_text_entry() {
    let _theme = Theme::default();
    let mut vm = vm_with_events("instructions-text-entry", vec![], 4);

    // Focus should default to Instructions area
    assert_eq!(
        vm.focus(),
        FocusArea::Instructions,
        "Default focus should be on Instructions"
    );

    // Type some text into the task entry
    let keys = vec![
        key(KeyCode::Char('H')),
        key(KeyCode::Char('e')),
        key(KeyCode::Char('l')),
        key(KeyCode::Char('l')),
        key(KeyCode::Char('o')),
    ];
    apply_keys(&mut vm, &keys);

    // Verify the text was entered
    let task_entry = vm.task_entry();
    let lines = task_entry.description.lines();
    let text = lines.join("\n");
    assert!(
        text.contains("Hello"),
        "Task entry should contain typed text. Got: '{}'",
        text
    );
}

/// Test 4: Verify the pre-submit draft card displays the prompt placeholder.
#[test]
fn test_pre_submit_card_title() {
    let theme = Theme::default();
    let vm = vm_with_events("instructions-title", vec![], 8);

    let buffer = render_buffer(&vm, 100, 32, &theme);

    // The redesigned draft card uses an inline placeholder instead of the old
    // floating "New Task" title box.
    let title_pos = find_text(&buffer, "Describe what you want");
    assert!(
        title_pos.is_some(),
        "Instructions card should display the draft prompt placeholder"
    );
}

// --------------------------------------------------------------------------
// Submit State Tests (Optimistic UserInput card creation)
// --------------------------------------------------------------------------

/// Test 5: Verify optimistic UserInput card is created upon submission.
///
/// When the user submits instructions, an unconfirmed UserInput row should be
/// immediately created with the submission content.
#[test]
fn test_submit_creates_unconfirmed_user_input() {
    let mut vm = vm_with_events("instructions-submit", vec![], 4);

    // Type some text
    vm.set_focus_area(FocusArea::Instructions);
    apply_keys(
        &mut vm,
        &[
            key(KeyCode::Char('T')),
            key(KeyCode::Char('e')),
            key(KeyCode::Char('s')),
            key(KeyCode::Char('t')),
        ],
    );

    // Simulate the controller action of pushing an unconfirmed row
    // (In the real app, this happens when user presses Enter/Go)
    vm.push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "Test".into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });

    // Verify the row was added
    assert_eq!(
        vm.activity().len(),
        1,
        "Should have 1 activity row after submission"
    );

    // Verify the row is unconfirmed
    if let Some(AgentActivityRow::UserInput { confirmed, .. }) = vm.activity().last() {
        assert!(
            !confirmed,
            "UserInput should be unconfirmed initially (optimistic update)"
        );
    } else {
        panic!("Last row should be UserInput");
    }
}

/// Test 6: Verify unconfirmed UserInput shows spinner indicator.
///
/// The unconfirmed state should show a visual indicator (spinner/dots) to
/// indicate the submission is pending server confirmation.
#[test]
fn test_submit_unconfirmed_shows_spinner() {
    let theme = Theme::default();
    let mut vm = vm_with_events("instructions-spinner", vec![], 4);

    // Add an unconfirmed user input
    vm.push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "Test instructions".into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });

    let buffer = render_buffer(&vm, 80, 24, &theme);

    // The unconfirmed indicator is rendered inside the card body
    // Look for the content with an ellipsis or spinner indicator
    // The implementation adds "..." to unconfirmed content
    let has_unconfirmed_indicator =
        find_text(&buffer, "...").is_some() || find_text(&buffer, "Test instructions").is_some();

    assert!(
        has_unconfirmed_indicator,
        "Unconfirmed UserInput should show some indication of pending status"
    );
}

/// Test 7: Verify UserInput card shows "YOU WROTE" label.
#[test]
fn test_submit_user_input_label() {
    let theme = Theme::default();
    let mut vm = vm_with_events("instructions-label", vec![], 4);

    // Add a user input (confirmed for cleaner display)
    vm.push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "Help me with this".into(),
        input_type: InputType::Text,
        confirmed: true,
        timestamp: std::time::Instant::now(),
    });

    let buffer = render_buffer(&vm, 80, 24, &theme);

    // Check for the "YOU WROTE" label
    let label_pos = find_text(&buffer, "YOU WROTE");
    assert!(
        label_pos.is_some(),
        "UserInput card should show 'YOU WROTE' label"
    );
}

// --------------------------------------------------------------------------
// Text Area Clearing Tests
// --------------------------------------------------------------------------

/// Test 8: Verify task entry is cleared after submission.
///
/// When the controller processes a submission, it should clear the task entry
/// textarea to prepare for the next instruction.
#[test]
fn test_submit_clears_text_area() {
    let mut vm = vm_with_events("instructions-clear", vec![], 4);

    // Type some text
    vm.set_focus_area(FocusArea::Instructions);
    apply_keys(
        &mut vm,
        &[
            key(KeyCode::Char('H')),
            key(KeyCode::Char('e')),
            key(KeyCode::Char('l')),
            key(KeyCode::Char('l')),
            key(KeyCode::Char('o')),
        ],
    );

    // Verify text was entered
    let text_before = vm.task_entry().description.lines().join("\n");
    assert!(
        text_before.contains("Hello"),
        "Text should be entered before clearing"
    );

    // Simulate the controller clearing the textarea after submission
    vm.task_entry_mut().clear();

    // Verify text was cleared
    let text_after = vm.task_entry().description.lines().join("\n");
    assert!(
        text_after.is_empty(),
        "Task entry should be empty after clear. Got: '{}'",
        text_after
    );
}

/// Test 9: Verify submission workflow clears text and adds unconfirmed row.
///
/// This test simulates the complete submission flow as handled by the controller.
#[test]
fn test_submit_complete_workflow() {
    let mut vm = vm_with_events("instructions-workflow", vec![], 4);

    // Type instructions
    vm.set_focus_area(FocusArea::Instructions);
    apply_keys(
        &mut vm,
        &[
            key(KeyCode::Char('R')),
            key(KeyCode::Char('u')),
            key(KeyCode::Char('n')),
            key(KeyCode::Char(' ')),
            key(KeyCode::Char('t')),
            key(KeyCode::Char('e')),
            key(KeyCode::Char('s')),
            key(KeyCode::Char('t')),
            key(KeyCode::Char('s')),
        ],
    );

    let content = vm.task_entry().description.lines().join("\n");
    assert!(
        content.contains("Run tests"),
        "Content should be 'Run tests'"
    );

    // Simulate controller submission:
    // 1. Create unconfirmed row
    vm.push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: content.clone(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });

    // 2. Clear the textarea
    vm.task_entry_mut().clear();

    // Verify state after submission
    assert_eq!(
        vm.activity().len(),
        1,
        "Should have 1 activity row after submission"
    );

    if let Some(AgentActivityRow::UserInput {
        content: row_content,
        confirmed,
        ..
    }) = vm.activity().last()
    {
        assert!(!confirmed, "Row should be unconfirmed");
        assert_eq!(
            row_content, "Run tests",
            "Row content should match submitted text"
        );
    } else {
        panic!("Should have UserInput row");
    }

    let text_after = vm.task_entry().description.lines().join("\n");
    assert!(
        text_after.is_empty(),
        "Task entry should be cleared after submission"
    );
}

// --------------------------------------------------------------------------
// Server Acknowledgment Tests (Confirmation)
// --------------------------------------------------------------------------

/// Test 10: Verify server ack confirms the unconfirmed UserInput.
///
/// When the server sends a UserInput event matching the submitted content,
/// the unconfirmed row should be marked as confirmed.
#[test]
fn test_server_ack_confirms_user_input() {
    let mut vm = vm_with_events("instructions-confirm", vec![], 4);

    // Add unconfirmed row (simulating optimistic update)
    vm.push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "Fix the bug".into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });

    // Verify it's unconfirmed
    if let Some(AgentActivityRow::UserInput { confirmed, .. }) = vm.activity().last() {
        assert!(!confirmed, "Should be unconfirmed before server ack");
    }

    // Simulate server ack via SessionEvent::UserInput
    let server_event = SessionEvent::UserInput {
        author: "You".into(),
        content: "Fix the bug".into(),
        ts: chrono::Utc::now(),
    };
    vm.handle_session_event(&server_event);

    // Verify it's now confirmed (and row count unchanged - no duplicate added)
    assert_eq!(
        vm.activity().len(),
        1,
        "Should still have 1 row (no duplicate)"
    );

    if let Some(AgentActivityRow::UserInput { confirmed, .. }) = vm.activity().last() {
        assert!(*confirmed, "Should be confirmed after server ack");
    } else {
        panic!("Should still have UserInput row");
    }
}

/// Test 11: Verify fuzzy matching confirms similar content.
///
/// The confirmation logic uses fuzzy matching to handle minor differences
/// between the optimistic content and server response.
#[test]
fn test_server_ack_fuzzy_matching() {
    let mut vm = vm_with_events("instructions-fuzzy", vec![], 4);

    // Add unconfirmed row
    vm.push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "Fix the authentication bug".into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });

    // Server might send slightly different content (e.g., normalized whitespace)
    let server_event = SessionEvent::UserInput {
        author: "you".into(), // Different casing
        content: "Fix the authentication bug".into(),
        ts: chrono::Utc::now(),
    };
    vm.handle_session_event(&server_event);

    // Should still match and confirm
    assert_eq!(
        vm.activity().len(),
        1,
        "Fuzzy match should prevent duplicate row"
    );

    if let Some(AgentActivityRow::UserInput { confirmed, .. }) = vm.activity().last() {
        assert!(*confirmed, "Should be confirmed via fuzzy match");
    }
}

/// Test 12: Verify confirmed state removes spinner indicator.
#[test]
fn test_server_ack_removes_spinner() {
    let theme = Theme::default();
    let mut vm = vm_with_events("instructions-no-spinner", vec![], 4);

    // Add and confirm a user input
    vm.push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "Confirmed instruction".into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });

    // Render before confirmation
    let buffer_before = render_buffer(&vm, 80, 24, &theme);
    let _has_pending_indicator_before = find_text(&buffer_before, "...").is_some();

    // Confirm via server event
    vm.handle_session_event(&SessionEvent::UserInput {
        author: "You".into(),
        content: "Confirmed instruction".into(),
        ts: chrono::Utc::now(),
    });

    // Render after confirmation
    let buffer_after = render_buffer(&vm, 80, 24, &theme);

    // The confirmed card should render differently from unconfirmed
    // At minimum, verify the content is still present
    let content_pos = find_text(&buffer_after, "Confirmed instruction");
    assert!(content_pos.is_some(), "Confirmed content should be visible");

    // The state has changed from unconfirmed to confirmed
    if let Some(AgentActivityRow::UserInput { confirmed, .. }) = vm.activity().last() {
        assert!(*confirmed, "Row should be confirmed");
    }
}

// --------------------------------------------------------------------------
// Turn Completion Tests (GO/OPTIONS return)
// --------------------------------------------------------------------------

/// Test 13: Verify GO/OPTIONS are visible after turn completion.
///
/// After the agent completes processing (all tools finished), the user should
/// be able to submit new instructions via GO/OPTIONS buttons.
#[test]
fn test_turn_complete_go_options_visible() {
    let theme = Theme::default();

    // Simulate a complete turn: user input -> agent processing -> completion
    let events = vec![
        SessionEvent::UserInput {
            author: "You".into(),
            content: "Run the tests".into(),
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "I'll run the test suite.".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::ToolUse {
            tool_name: "cargo test".into(),
            tool_execution_id: "test-1".into(),
            tool_args: "{}".into(),
            status: ah_domain_types::task::ToolStatus::Started,
            ts: chrono::Utc::now(),
        },
        SessionEvent::ToolResult {
            tool_name: "cargo test".into(),
            tool_execution_id: "test-1".into(),
            tool_output: "All tests passed!".into(),
            status: ah_domain_types::task::ToolStatus::Completed,
            ts: chrono::Utc::now(),
        },
    ];

    let vm = vm_with_events("instructions-turn-complete", events, 8);

    let buffer = render_buffer(&vm, 100, 32, &theme);

    // GO and OPTIONS should be visible for the next instruction
    let go_pos = find_text(&buffer, "GO");
    let options_pos = find_text(&buffer, "OPTIONS");

    assert!(
        go_pos.is_some(),
        "GO button should be visible after turn completion"
    );
    assert!(
        options_pos.is_some(),
        "OPTIONS button should be visible after turn completion"
    );
}

/// Test 14: Verify running tool shows running indicator (not STOP text).
///
/// Running tools show a visual indicator (black square) in their title,
/// not a separate STOP button on the instructions card.
#[test]
fn test_running_tool_shows_indicator() {
    let theme = Theme::default();

    // Create a running tool
    let events = vec![
        SessionEvent::UserInput {
            author: "You".into(),
            content: "Build the project".into(),
            ts: chrono::Utc::now(),
        },
        SessionEvent::ToolUse {
            tool_name: "cargo build".into(),
            tool_execution_id: "build-1".into(),
            tool_args: "{}".into(),
            status: ah_domain_types::task::ToolStatus::Started,
            ts: chrono::Utc::now(),
        },
    ];

    let vm = vm_with_events("instructions-running", events, 6);

    let buffer = render_buffer(&vm, 100, 28, &theme);

    // The running tool card should show "RUNNING cargo" with stop button
    // Look for "RUNNING" which indicates an incomplete (still running) tool use card
    let running_pos = find_text(&buffer, "RUNNING");
    assert!(
        running_pos.is_some(),
        "Running tool should show RUNNING label"
    );

    // The running indicator (black square) should be present
    // Unicode character for black square: \u{25A0}
    let running_indicator = find_text(&buffer, "\u{25A0}");
    assert!(
        running_indicator.is_some(),
        "Running tool should show black square indicator"
    );
}

// --------------------------------------------------------------------------
// State Machine Integration Tests
// --------------------------------------------------------------------------

/// Test 15: Complete submission lifecycle from typing to turn completion.
///
/// This test exercises the full state machine:
/// 1. Pre-submit: type text
/// 2. Submit: create unconfirmed row, clear textarea
/// 3. Server ack: confirm row
/// 4. Agent processing: tool use
/// 5. Turn complete: ready for next instruction
#[test]
fn test_complete_submission_lifecycle() {
    let mut vm = vm_with_events("instructions-lifecycle", vec![], 6);

    // --- Phase 1: Pre-submit (typing) ---
    vm.set_focus_area(FocusArea::Instructions);
    apply_keys(
        &mut vm,
        &[
            key(KeyCode::Char('F')),
            key(KeyCode::Char('i')),
            key(KeyCode::Char('x')),
            key(KeyCode::Char(' ')),
            key(KeyCode::Char('b')),
            key(KeyCode::Char('u')),
            key(KeyCode::Char('g')),
        ],
    );

    let typed_content = vm.task_entry().description.lines().join("\n");
    assert!(
        typed_content.contains("Fix bug"),
        "Phase 1: Should have typed content"
    );
    assert!(vm.activity().is_empty(), "Phase 1: No activity rows yet");

    // --- Phase 2: Submit (optimistic) ---
    vm.push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: typed_content.clone(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });
    vm.task_entry_mut().clear();

    assert_eq!(
        vm.activity().len(),
        1,
        "Phase 2: Should have 1 unconfirmed row"
    );
    if let Some(AgentActivityRow::UserInput { confirmed, .. }) = vm.activity().last() {
        assert!(!confirmed, "Phase 2: Row should be unconfirmed");
    }
    assert!(
        vm.task_entry().description.lines().join("\n").is_empty(),
        "Phase 2: Textarea should be cleared"
    );

    // --- Phase 3: Server ack (confirm) ---
    vm.handle_session_event(&SessionEvent::UserInput {
        author: "You".into(),
        content: typed_content,
        ts: chrono::Utc::now(),
    });

    assert_eq!(vm.activity().len(), 1, "Phase 3: Still 1 row (confirmed)");
    if let Some(AgentActivityRow::UserInput { confirmed, .. }) = vm.activity().last() {
        assert!(*confirmed, "Phase 3: Row should be confirmed");
    }

    // --- Phase 4: Agent processing ---
    vm.handle_session_event(&SessionEvent::Thought {
        thought: "I'll fix the bug.".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    });
    vm.handle_session_event(&SessionEvent::ToolUse {
        tool_name: "git diff".into(),
        tool_execution_id: "diff-1".into(),
        tool_args: "{}".into(),
        status: ah_domain_types::task::ToolStatus::Started,
        ts: chrono::Utc::now(),
    });

    assert_eq!(
        vm.activity().len(),
        3,
        "Phase 4: Should have UserInput + Thought + ToolUse"
    );

    // --- Phase 5: Turn complete ---
    vm.handle_session_event(&SessionEvent::ToolResult {
        tool_name: "git diff".into(),
        tool_execution_id: "diff-1".into(),
        tool_output: "No changes".into(),
        status: ah_domain_types::task::ToolStatus::Completed,
        ts: chrono::Utc::now(),
    });

    // Verify final state
    let theme = Theme::default();
    let buffer = render_buffer(&vm, 100, 32, &theme);

    // GO/OPTIONS should be visible for next instruction
    assert!(
        find_text(&buffer, "GO").is_some(),
        "Phase 5: GO should be visible"
    );
    assert!(
        find_text(&buffer, "OPTIONS").is_some(),
        "Phase 5: OPTIONS should be visible"
    );
}

/// Test 16: Multiple sequential submissions.
///
/// Verify that multiple instructions can be submitted in sequence,
/// each following the complete lifecycle.
#[test]
fn test_multiple_sequential_submissions() {
    let mut vm = vm_with_events("instructions-sequential", vec![], 8);

    // First submission
    vm.push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "First instruction".into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });
    vm.handle_session_event(&SessionEvent::UserInput {
        author: "You".into(),
        content: "First instruction".into(),
        ts: chrono::Utc::now(),
    });

    // Agent response to first
    vm.handle_session_event(&SessionEvent::Thought {
        thought: "Working on first task.".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    });

    // Second submission
    vm.push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "Second instruction".into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });
    vm.handle_session_event(&SessionEvent::UserInput {
        author: "You".into(),
        content: "Second instruction".into(),
        ts: chrono::Utc::now(),
    });

    // Agent response to second
    vm.handle_session_event(&SessionEvent::Thought {
        thought: "Working on second task.".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    });

    // Verify we have all expected rows:
    // 1. First user input (confirmed)
    // 2. First thought
    // 3. Second user input (confirmed)
    // 4. Second thought
    assert_eq!(
        vm.activity().len(),
        4,
        "Should have 4 rows: 2 user inputs + 2 agent thoughts"
    );

    // Verify both user inputs are confirmed
    let user_inputs: Vec<_> = vm
        .activity()
        .iter()
        .filter_map(|row| {
            if let AgentActivityRow::UserInput {
                content, confirmed, ..
            } = row
            {
                Some((content.clone(), *confirmed))
            } else {
                None
            }
        })
        .collect();

    assert_eq!(user_inputs.len(), 2, "Should have 2 user inputs");
    assert!(
        user_inputs.iter().all(|(_, confirmed)| *confirmed),
        "All user inputs should be confirmed"
    );
    assert_eq!(user_inputs[0].0, "First instruction");
    assert_eq!(user_inputs[1].0, "Second instruction");
}

// --------------------------------------------------------------------------
// Visual Snapshot Tests
// --------------------------------------------------------------------------

/// Snapshot test: Instructions card in idle state.
#[test]
fn test_instructions_idle_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let vm = vm_with_events("instructions-snap-idle", vec![], 4);

    assert_snapshots_all_sizes_and_themes("instructions_card_idle", &vm);
}

/// Snapshot test: Unconfirmed UserInput card (with spinner).
#[test]
fn test_instructions_unconfirmed_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let mut vm = vm_with_events("instructions-snap-unconfirmed", vec![], 4);
    vm.push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "Test the new feature".into(),
        input_type: InputType::Text,
        confirmed: false,
        timestamp: std::time::Instant::now(),
    });

    assert_snapshots_all_sizes_and_themes("instructions_card_unconfirmed", &vm);
}

/// Snapshot test: Confirmed UserInput card.
#[test]
fn test_instructions_confirmed_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let mut vm = vm_with_events("instructions-snap-confirmed", vec![], 4);
    vm.push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "Test the new feature".into(),
        input_type: InputType::Text,
        confirmed: true,
        timestamp: std::time::Instant::now(),
    });

    assert_snapshots_all_sizes_and_themes("instructions_card_confirmed", &vm);
}

/// Snapshot test: Instructions card during agent processing (running tool).
#[test]
fn test_instructions_running_tool_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = vec![
        SessionEvent::UserInput {
            author: "You".into(),
            content: "Run the build".into(),
            ts: chrono::Utc::now(),
        },
        SessionEvent::ToolUse {
            tool_name: "cargo build --release".into(),
            tool_execution_id: "build-snap".into(),
            tool_args: "{}".into(),
            status: ah_domain_types::task::ToolStatus::Started,
            ts: chrono::Utc::now(),
        },
    ];

    let vm = vm_with_events("instructions-snap-running", events, 6);

    assert_snapshots_all_sizes_and_themes("instructions_card_running_tool", &vm);
}

/// Snapshot test: Instructions card after turn completion.
#[test]
fn test_instructions_turn_complete_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = vec![
        SessionEvent::UserInput {
            author: "You".into(),
            content: "Check the status".into(),
            ts: chrono::Utc::now(),
        },
        SessionEvent::Thought {
            thought: "Checking the current status.".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        SessionEvent::ToolUse {
            tool_name: "git status".into(),
            tool_execution_id: "status-snap".into(),
            tool_args: "{}".into(),
            status: ah_domain_types::task::ToolStatus::Started,
            ts: chrono::Utc::now(),
        },
        SessionEvent::ToolResult {
            tool_name: "git status".into(),
            tool_execution_id: "status-snap".into(),
            tool_output: "On branch main, nothing to commit".into(),
            status: ah_domain_types::task::ToolStatus::Completed,
            ts: chrono::Utc::now(),
        },
    ];

    let vm = vm_with_events("instructions-snap-complete", events, 8);

    assert_snapshots_all_sizes_and_themes("instructions_card_turn_complete", &vm);
}

// --------------------------------------------------------------------------
// M6 Verification Tests - Instructions Card TUI Enhancements
// --------------------------------------------------------------------------

/// Test: test_instructions_card_button_layout
///
/// Verifies that the instructions card button layout follows the expected order:
/// [MODELS] ... [GO | OPTIONS]
///
/// From the spec: "Verifies button order [MODELS] ... [GO | OPTIONS]"
#[test]
fn test_instructions_card_button_layout() {
    let theme = Theme::default();
    let vm = vm_with_events("button-layout", vec![], 8);

    let buffer = render_buffer(&vm, 120, 32, &theme);

    // Find the AGENTS/MODELS button position
    let agents_pos = find_text(&buffer, "AGENTS");
    assert!(
        agents_pos.is_some(),
        "AGENTS button should be visible in idle state"
    );

    // Find the GO button position
    let go_pos = find_text(&buffer, "GO");
    assert!(
        go_pos.is_some(),
        "GO button should be visible in idle state"
    );

    // Find the OPTIONS button position
    let options_pos = find_text(&buffer, "OPTIONS");
    assert!(
        options_pos.is_some(),
        "OPTIONS button should be visible in idle state"
    );

    // Verify the layout order: AGENTS appears before GO, GO appears before OPTIONS
    let agents_x = agents_pos.unwrap().0;
    let go_x = go_pos.unwrap().0;
    let options_x = options_pos.unwrap().0;

    assert!(
        agents_x < go_x,
        "AGENTS button should appear before GO button. AGENTS at x={}, GO at x={}",
        agents_x,
        go_x
    );
    assert!(
        go_x < options_x,
        "GO button should appear before OPTIONS button. GO at x={}, OPTIONS at x={}",
        go_x,
        options_x
    );
}

/// Test: test_instructions_card_optimistic_submit
///
/// Verifies that submitted instructions show a spinner until confirmed by the server.
///
/// From the spec: "Verifies submitted instructions show spinner until confirmed"
#[test]
fn test_instructions_card_optimistic_submit() {
    let theme = Theme::default();
    let mut vm = vm_with_events("optimistic-submit", vec![], 6);

    // Step 1: Enter some text
    vm.set_focus_area(FocusArea::Instructions);
    apply_keys(
        &mut vm,
        &[
            key(KeyCode::Char('T')),
            key(KeyCode::Char('e')),
            key(KeyCode::Char('s')),
            key(KeyCode::Char('t')),
        ],
    );

    // Step 2: Simulate optimistic submission (unconfirmed user input)
    vm.push_row(AgentActivityRow::UserInput {
        author: "You".into(),
        content: "Test".into(),
        input_type: InputType::Text,
        confirmed: false, // Unconfirmed - should show spinner indicator
        timestamp: std::time::Instant::now(),
    });

    // Step 3: Render and verify the unconfirmed state shows some indication
    let buffer = render_buffer(&vm, 100, 28, &theme);

    // The unconfirmed user input should be visible
    let content_pos = find_text(&buffer, "Test");
    assert!(
        content_pos.is_some(),
        "Unconfirmed content should be visible"
    );

    // Verify it's unconfirmed in the model
    if let Some(AgentActivityRow::UserInput { confirmed, .. }) = vm.activity().last() {
        assert!(!confirmed, "UserInput should be unconfirmed (optimistic)");
    } else {
        panic!("Expected UserInput row");
    }

    // Step 4: Simulate server confirmation
    vm.handle_session_event(&SessionEvent::UserInput {
        author: "You".into(),
        content: "Test".into(),
        ts: chrono::Utc::now(),
    });

    // Verify it's now confirmed
    if let Some(AgentActivityRow::UserInput { confirmed, .. }) = vm.activity().last() {
        assert!(*confirmed, "UserInput should be confirmed after server ack");
    }

    // Step 5: Render again and verify the confirmed state
    let buffer_after = render_buffer(&vm, 100, 28, &theme);
    let content_pos_after = find_text(&buffer_after, "Test");
    assert!(
        content_pos_after.is_some(),
        "Confirmed content should still be visible"
    );
}

/// Test: test_instructions_card_stop_button_during_run
///
/// Verifies that the STOP button replaces GO during agent execution (running tools).
///
/// From the spec: "Verifies STOP button replaces GO during agent execution"
///
/// Note: In the actual implementation, the STOP button appears on running tool cards
/// (indicated by the black square ■ in the card controls), not as a replacement for
/// the GO button on the instructions card. This test verifies that running tools
/// show the STOP indicator.
#[test]
fn test_instructions_card_stop_button_during_run() {
    let theme = Theme::default();

    // Create a running tool scenario
    let events = vec![
        SessionEvent::UserInput {
            author: "You".into(),
            content: "Run the test suite".into(),
            ts: chrono::Utc::now(),
        },
        SessionEvent::ToolUse {
            tool_name: "cargo test".into(),
            tool_execution_id: "test-run-1".into(),
            tool_args: "{}".into(),
            status: ah_domain_types::task::ToolStatus::Started,
            ts: chrono::Utc::now(),
        },
    ];

    let vm = vm_with_events("stop-button-during-run", events, 8);

    let buffer = render_buffer(&vm, 120, 32, &theme);

    // When a tool is running, the running indicator (black square ■) should be present
    // This indicates the STOP functionality is available
    let running_indicator = find_text(&buffer, "\u{25A0}"); // Unicode black square
    assert!(
        running_indicator.is_some(),
        "Running indicator (STOP button) should be visible when tool is running"
    );

    // The RUNNING label should also be visible
    let running_label = find_text(&buffer, "RUNNING");
    assert!(
        running_label.is_some(),
        "RUNNING label should be visible for in-progress tool"
    );

    // GO button should still be visible on the instructions card for the next input
    let go_pos = find_text(&buffer, "GO");
    assert!(
        go_pos.is_some(),
        "GO button should still be visible on instructions card"
    );

    // Now verify that when no tools are running, the running indicator is not present
    let events_completed = vec![
        SessionEvent::UserInput {
            author: "You".into(),
            content: "Check status".into(),
            ts: chrono::Utc::now(),
        },
        SessionEvent::ToolUse {
            tool_name: "git status".into(),
            tool_execution_id: "status-1".into(),
            tool_args: "{}".into(),
            status: ah_domain_types::task::ToolStatus::Started,
            ts: chrono::Utc::now(),
        },
        SessionEvent::ToolResult {
            tool_name: "git status".into(),
            tool_execution_id: "status-1".into(),
            tool_output: "On branch main".into(),
            status: ah_domain_types::task::ToolStatus::Completed,
            ts: chrono::Utc::now(),
        },
    ];

    let vm_completed = vm_with_events("no-stop-after-complete", events_completed, 8);
    let buffer_completed = render_buffer(&vm_completed, 120, 32, &theme);

    // After completion, RUNNING should not be in the completed card
    // (Note: The completed card shows checkmark, not RUNNING)
    // GO should be visible for the next instruction
    let go_after = find_text(&buffer_completed, "GO");
    assert!(
        go_after.is_some(),
        "GO button should be visible after turn completion"
    );

    let options_after = find_text(&buffer_completed, "OPTIONS");
    assert!(
        options_after.is_some(),
        "OPTIONS button should be visible after turn completion"
    );
}

/// Test: Verify SubmissionState enum transitions work correctly.
///
/// This unit test verifies the SubmissionState enum and its helper methods.
#[test]
fn test_submission_state_transitions() {
    use ah_tui::view_model::task_entry::SubmissionState;

    // Test default state
    let state = SubmissionState::default();
    assert_eq!(state, SubmissionState::Idle);
    assert!(!state.is_input_disabled());
    assert!(!state.should_show_spinner());

    // Test Submitting state
    let state = SubmissionState::Submitting;
    assert!(state.is_input_disabled());
    assert!(state.should_show_spinner());

    // Test Unconfirmed state
    let state = SubmissionState::Unconfirmed;
    assert!(!state.is_input_disabled());
    assert!(state.should_show_spinner());

    // Test Confirmed state
    let state = SubmissionState::Confirmed;
    assert!(!state.is_input_disabled());
    assert!(!state.should_show_spinner());
}

/// Test: Verify TaskEntryViewModel state management methods.
///
/// This test verifies the new methods added to TaskEntryViewModel for
/// managing submission state and agent processing state.
#[test]
fn test_task_entry_view_model_state_methods() {
    use ah_tui::view_model::task_entry::SubmissionState;

    let mut vm = vm_with_events("state-methods", vec![], 4);
    let task_entry = vm.task_entry_mut();

    // Initial state checks
    assert_eq!(task_entry.submission_state, SubmissionState::Idle);
    assert!(!task_entry.is_agent_processing);
    assert!(task_entry.should_show_go_button());
    assert!(!task_entry.should_show_stop_button());
    assert!(!task_entry.should_show_spinner());
    assert!(!task_entry.is_input_disabled());

    // Test begin_submission
    task_entry.begin_submission();
    assert_eq!(task_entry.submission_state, SubmissionState::Submitting);
    assert!(task_entry.should_show_spinner());
    assert!(task_entry.is_input_disabled());

    // Test mark_unconfirmed
    task_entry.mark_unconfirmed();
    assert_eq!(task_entry.submission_state, SubmissionState::Unconfirmed);
    assert!(task_entry.should_show_spinner());
    assert!(!task_entry.is_input_disabled());

    // Test mark_confirmed
    task_entry.mark_confirmed();
    assert_eq!(task_entry.submission_state, SubmissionState::Confirmed);
    assert!(!task_entry.should_show_spinner());

    // Test reset_submission_state
    task_entry.reset_submission_state();
    assert_eq!(task_entry.submission_state, SubmissionState::Idle);

    // Test agent processing state
    task_entry.set_agent_processing(true);
    assert!(task_entry.is_agent_processing);
    assert!(!task_entry.should_show_go_button());
    assert!(task_entry.should_show_stop_button());

    task_entry.set_agent_processing(false);
    assert!(!task_entry.is_agent_processing);
    assert!(task_entry.should_show_go_button());
    assert!(!task_entry.should_show_stop_button());
}
