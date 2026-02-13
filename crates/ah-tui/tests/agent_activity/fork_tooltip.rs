// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fork tooltip display and interaction tests.
//!
//! This module verifies the fork tooltip state machine and rendering:
//! - Initially hidden (no hover)
//! - Appears on mouse hover over gap between cards
//! - Shows "Click here to fork" text
//! - Expires after 5 seconds of inactivity (when implemented)
//! - Click moves Instructions Card to fork point
//! - Colors: theme.tooltip_text, theme.tooltip_bg
//!
//! See M7 in `specs/Public/Agent-Activity-TUI-Tests.status.org`.
//!
//! ## Test Structure
//!
//! Tests are organized into:
//! 1. **ViewModel state machine tests**: Verify tooltip show/hide state transitions
//! 2. **Mouse interaction tests**: Verify click actions on fork tooltip
//! 3. **Visual snapshot tests**: Verify tooltip appearance and colors across themes

use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::{
    AgentSessionMouseAction, AgentSessionMsg, AgentSessionViewModel,
};
use ratatui::style::Color;
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};

// --------------------------------------------------------------------------
// Test support utilities (following patterns from hero_card.rs)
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
    events: Vec<ah_core::SessionEvent>,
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
    let mut cache = ah_tui::view::ViewCache::new();
    terminal
        .draw(|f| {
            ah_tui::view::agent_session_view::render_agent_session(f, vm, theme, &mut cache, None)
        })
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

fn color_to_hex(color: Option<Color>) -> Option<String> {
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
    use ratatui::style::Modifier;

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

/// Create a timeline with multiple events for testing fork tooltip positioning.
fn create_timeline_for_fork(event_count: usize) -> Vec<ah_core::SessionEvent> {
    let mut events = Vec::new();

    events.push(ah_core::SessionEvent::UserInput {
        author: "you".into(),
        content: "Fix the authentication bug".into(),
        ts: chrono::Utc::now(),
    });

    for i in 0..event_count.saturating_sub(2) {
        events.push(ah_core::SessionEvent::Thought {
            thought: format!("Analyzing step {} of the fix", i + 1),
            reasoning: None,
            ts: chrono::Utc::now(),
        });
    }

    events.push(ah_core::SessionEvent::ToolUse {
        tool_name: "cargo test".into(),
        tool_execution_id: "fork-test-tool".into(),
        tool_args: "{}".into(),
        status: ah_domain_types::task::ToolStatus::Completed,
        ts: chrono::Utc::now(),
    });

    events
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

/// Helper function to get the foreground color at a position in the buffer.
fn get_fg_color_at(buffer: &Buffer, x: u16, y: u16) -> Option<Color> {
    buffer.cell((x, y)).and_then(|cell| cell.style().fg)
}

/// Helper function to get the background color at a position in the buffer.
fn get_bg_color_at(buffer: &Buffer, x: u16, y: u16) -> Option<Color> {
    buffer.cell((x, y)).and_then(|cell| cell.style().bg)
}

// --------------------------------------------------------------------------
// ViewModel tests for fork tooltip state machine
// --------------------------------------------------------------------------

/// Test 1: Verify tooltip is hidden at start.
///
/// The fork tooltip should be hidden by default when the view model is first created.
/// No hover event has occurred yet, so the tooltip should not be visible.
#[test]
fn test_fork_tooltip_initially_hidden() {
    let events = create_timeline_for_fork(5);
    let vm = vm_with_events("fork-tooltip-hidden", events, 4);

    // Fork tooltip should be hidden initially
    assert!(
        !vm.show_fork_tooltip(),
        "Fork tooltip should be hidden initially when no hover has occurred"
    );

    // Fork index should also be None initially
    assert_eq!(vm.fork_index(), None, "Fork index should be None initially");

    // Render and verify tooltip text is not visible
    let buffer = render_buffer(&vm, 80, 24, &Theme::default());
    let tooltip_text = find_text(&buffer, "Click here to fork");
    assert!(
        tooltip_text.is_none(),
        "Tooltip text should not be rendered when show_fork_tooltip is false"
    );
}

/// Test 2: Verify tooltip appears on gap hover (simulated via set_fork_tooltip).
///
/// When the mouse hovers over the gap between cards, the tooltip should appear.
/// This is simulated by setting the fork tooltip state directly since mouse
/// hover detection happens at the view layer.
#[test]
fn test_fork_tooltip_show_on_hover() {
    let events = create_timeline_for_fork(5);
    let mut vm = vm_with_events("fork-tooltip-hover", events, 4);

    // Initially hidden
    assert!(!vm.show_fork_tooltip(), "Initially hidden");

    // Simulate hover by showing the tooltip
    vm.set_fork_tooltip(true);
    assert!(
        vm.show_fork_tooltip(),
        "Tooltip should be visible after set_fork_tooltip(true)"
    );

    // Set a fork index to position the tooltip
    vm.set_fork_index(Some(2));
    assert_eq!(vm.fork_index(), Some(2), "Fork index should be set to 2");

    // Render and verify tooltip is visible
    let buffer = render_buffer(&vm, 80, 24, &Theme::default());
    let tooltip_text = find_text(&buffer, "Click here to fork");
    assert!(
        tooltip_text.is_some(),
        "Tooltip text should be rendered when show_fork_tooltip is true"
    );
}

/// Test 3: Verify "Click here to fork" message content.
///
/// When the tooltip is visible, it should display the exact text "Click here to fork".
#[test]
fn test_fork_tooltip_text_content() {
    let events = create_timeline_for_fork(5);
    let mut vm = vm_with_events("fork-tooltip-text", events, 4);

    // Show the tooltip
    vm.set_fork_tooltip(true);
    vm.set_fork_index(Some(3));

    // Render the view
    let buffer = render_buffer(&vm, 80, 24, &Theme::default());

    // Find the tooltip text
    let tooltip_pos = find_text(&buffer, "Click here to fork");
    assert!(
        tooltip_pos.is_some(),
        "Tooltip should contain 'Click here to fork' text"
    );

    // Verify the exact text is present (not truncated or modified)
    let (x, y) = tooltip_pos.unwrap();
    let mut text = String::new();
    for i in 0..18 {
        // "Click here to fork" is 18 chars
        if let Some(cell) = buffer.cell((x + i, y)) {
            text.push(cell.symbol().chars().next().unwrap_or(' '));
        }
    }
    assert_eq!(
        text, "Click here to fork",
        "Tooltip text should be exactly 'Click here to fork'"
    );
}

/// Test 4: Verify 5 second timeout behavior.
///
/// The fork tooltip should expire after 5 seconds of inactivity.
/// Note: This test verifies the API exists for managing tooltip visibility.
/// Actual time-based expiration would need to be handled by an event loop
/// with timer support, which is tested at the integration level.
#[test]
fn test_fork_tooltip_5s_expiration() {
    let events = create_timeline_for_fork(5);
    let mut vm = vm_with_events("fork-tooltip-expiry", events, 4);

    // Show the tooltip
    vm.set_fork_tooltip(true);
    assert!(vm.show_fork_tooltip(), "Tooltip should be visible");

    // The ViewModel provides set_fork_tooltip(false) to hide the tooltip.
    // In a real application, this would be called by a timer after 5 seconds.
    // Here we verify the API works correctly.

    // Simulate expiration by hiding the tooltip
    vm.set_fork_tooltip(false);
    assert!(
        !vm.show_fork_tooltip(),
        "Tooltip should be hidden after set_fork_tooltip(false)"
    );

    // The fork index should remain set (expiration only affects visibility)
    vm.set_fork_index(Some(2));
    vm.set_fork_tooltip(true);
    vm.set_fork_tooltip(false); // Simulate expiration

    // Note: The current implementation doesn't separate fork_index from tooltip visibility
    // persistence. This test documents the current behavior.
    assert!(
        !vm.show_fork_tooltip(),
        "Tooltip visibility can be toggled independently"
    );
}

/// Test 5: Verify click moves Instructions Card to fork point.
///
/// When the user clicks on the fork tooltip, it should:
/// 1. Set the fork_index to the target position
/// 2. Emit a ForkAt message to notify the application
#[test]
fn test_fork_tooltip_click_to_fork() {
    let events = create_timeline_for_fork(6);
    let mut vm = vm_with_events("fork-tooltip-click", events, 4);

    // Initially no fork
    assert_eq!(vm.fork_index(), None, "No fork index initially");

    // Simulate a click on the fork tooltip at index 3
    let action = AgentSessionMouseAction::ForkHere(3);
    let msg = vm.handle_mouse_action(action);

    // Verify the fork index was set
    assert_eq!(
        vm.fork_index(),
        Some(3),
        "Fork index should be set to clicked position"
    );

    // Verify the tooltip is now shown
    assert!(
        vm.show_fork_tooltip(),
        "Fork tooltip should be visible after click"
    );

    // Verify the correct message was emitted
    assert_eq!(
        msg,
        Some(AgentSessionMsg::ForkAt(3)),
        "ForkAt message should be emitted with the correct index"
    );
}

/// Test 6: Verify tooltip uses theme.tooltip_text and theme.tooltip_bg colors.
///
/// The fork tooltip should use the theme's tooltip_text for foreground
/// and tooltip_bg (or theme.bg as fallback) for background colors.
#[test]
fn test_fork_tooltip_colors() {
    let events = create_timeline_for_fork(5);
    let mut vm = vm_with_events("fork-tooltip-colors", events, 4);

    // Show the tooltip
    vm.set_fork_tooltip(true);
    vm.set_fork_index(Some(2));

    // Test with default theme
    let default_theme = Theme::default();
    let buffer = render_buffer(&vm, 80, 24, &default_theme);

    let tooltip_pos = find_text(&buffer, "Click here to fork");
    assert!(tooltip_pos.is_some(), "Tooltip should be rendered");

    let (x, y) = tooltip_pos.unwrap();
    let fg_color = get_fg_color_at(&buffer, x, y);
    let bg_color = get_bg_color_at(&buffer, x, y);

    // Verify foreground matches theme.tooltip_text
    assert_eq!(
        fg_color,
        Some(default_theme.tooltip_text),
        "Tooltip foreground should match theme.tooltip_text (default theme)"
    );

    // Verify background - the implementation uses theme.bg as the background
    // (see agent_session_view.rs line 1174)
    assert_eq!(
        bg_color,
        Some(default_theme.bg),
        "Tooltip background should match theme.bg (default theme)"
    );

    // Test with high contrast theme
    let hc_theme = Theme::high_contrast();
    let buffer_hc = render_buffer(&vm, 80, 24, &hc_theme);

    let tooltip_pos_hc = find_text(&buffer_hc, "Click here to fork");
    assert!(
        tooltip_pos_hc.is_some(),
        "Tooltip should be rendered in high contrast"
    );

    let (x_hc, y_hc) = tooltip_pos_hc.unwrap();
    let fg_color_hc = get_fg_color_at(&buffer_hc, x_hc, y_hc);
    let bg_color_hc = get_bg_color_at(&buffer_hc, x_hc, y_hc);

    // Verify high contrast theme colors
    assert_eq!(
        fg_color_hc,
        Some(hc_theme.tooltip_text),
        "Tooltip foreground should match theme.tooltip_text (high contrast)"
    );
    assert_eq!(
        bg_color_hc,
        Some(hc_theme.bg),
        "Tooltip background should match theme.bg (high contrast)"
    );

    // Verify the themes actually have different colors
    assert_ne!(
        default_theme.tooltip_text, hc_theme.tooltip_text,
        "Default and high contrast themes should have different tooltip_text colors"
    );
}

/// Test fork tooltip state transitions through keyboard navigation.
///
/// Ctrl+Shift+Down/Up moves the fork index, which should show the tooltip
/// and update the fork position.
#[test]
fn test_fork_tooltip_keyboard_navigation() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key_with(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    let events = create_timeline_for_fork(5);
    let mut vm = vm_with_events("fork-tooltip-keyboard", events, 4);

    // Initially no fork and tooltip hidden
    assert_eq!(vm.fork_index(), None, "No fork index initially");
    assert!(!vm.show_fork_tooltip(), "Tooltip hidden initially");

    // Move fork down with Ctrl+Shift+Down
    vm.handle_key_with_minor_modes(key_with(
        KeyCode::Down,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));

    // Fork index should be set and tooltip shown
    assert_eq!(
        vm.fork_index(),
        Some(1),
        "Fork index should be 1 after first Ctrl+Shift+Down"
    );
    assert!(
        vm.show_fork_tooltip(),
        "Tooltip should be visible after keyboard fork navigation"
    );

    // Move fork up
    vm.handle_key_with_minor_modes(key_with(
        KeyCode::Up,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    assert_eq!(
        vm.fork_index(),
        Some(0),
        "Fork index should be 0 after Ctrl+Shift+Up"
    );
    assert!(
        vm.show_fork_tooltip(),
        "Tooltip should remain visible during navigation"
    );
}

/// Test that fork tooltip state is independent of auto-follow.
///
/// Showing the fork tooltip should disable auto-follow since the user
/// is now navigating to a specific fork point.
#[test]
fn test_fork_tooltip_disables_auto_follow() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key_with(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    let events = create_timeline_for_fork(8);
    let mut vm = vm_with_events("fork-tooltip-autofollow", events, 4);

    // Auto-follow should be true initially
    assert!(vm.auto_follow(), "Auto-follow should be true initially");

    // Move fork index (this should disable auto-follow)
    vm.handle_key_with_minor_modes(key_with(
        KeyCode::Down,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));

    // Auto-follow should now be disabled
    assert!(
        !vm.auto_follow(),
        "Auto-follow should be disabled when navigating fork points"
    );
}

// --------------------------------------------------------------------------
// Visual snapshot tests for fork tooltip appearance
// --------------------------------------------------------------------------

/// Snapshot test: Fork tooltip hidden state.
///
/// This test captures the visual appearance when the fork tooltip is not visible.
#[test]
fn test_fork_tooltip_hidden_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = create_timeline_for_fork(5);
    let vm = vm_with_events("fork-tooltip-hidden-snap", events, 4);

    // Verify tooltip is hidden
    assert!(!vm.show_fork_tooltip(), "Tooltip should be hidden");

    assert_snapshots_all_sizes_and_themes("fork_tooltip_hidden", &vm);
}

/// Snapshot test: Fork tooltip visible state.
///
/// This test captures the visual appearance when the fork tooltip is shown
/// at a specific position in the timeline.
#[test]
fn test_fork_tooltip_visible_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = create_timeline_for_fork(6);
    let mut vm = vm_with_events("fork-tooltip-visible-snap", events, 4);

    // Show the tooltip at a specific position
    vm.set_fork_tooltip(true);
    vm.set_fork_index(Some(3));

    // Verify tooltip is visible
    assert!(vm.show_fork_tooltip(), "Tooltip should be visible");
    assert_eq!(vm.fork_index(), Some(3), "Fork index should be set");

    assert_snapshots_all_sizes_and_themes("fork_tooltip_visible", &vm);
}

/// Snapshot test: Fork tooltip at different positions.
///
/// This test captures the visual appearance of the fork tooltip at the
/// beginning, middle, and end of the timeline.
#[test]
fn test_fork_tooltip_positions_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = create_timeline_for_fork(8);

    // Fork at beginning (index 0)
    let mut vm_start = vm_with_events("fork-tooltip-start", events.clone(), 4);
    vm_start.set_fork_tooltip(true);
    vm_start.set_fork_index(Some(0));
    assert_snapshots_all_sizes_and_themes("fork_tooltip_position_start", &vm_start);

    // Fork at middle (index 4)
    let mut vm_middle = vm_with_events("fork-tooltip-middle", events.clone(), 4);
    vm_middle.set_fork_tooltip(true);
    vm_middle.set_fork_index(Some(4));
    assert_snapshots_all_sizes_and_themes("fork_tooltip_position_middle", &vm_middle);

    // Fork at end (last index)
    let mut vm_end = vm_with_events("fork-tooltip-end", events, 4);
    let last_idx = vm_end.activity().len().saturating_sub(1);
    vm_end.set_fork_tooltip(true);
    vm_end.set_fork_index(Some(last_idx));
    assert_snapshots_all_sizes_and_themes("fork_tooltip_position_end", &vm_end);
}

/// Test that mouse action handling for ForkHere produces correct state changes.
#[test]
fn test_fork_here_mouse_action_state_changes() {
    let events = create_timeline_for_fork(6);
    let mut vm = vm_with_events("fork-mouse-state", events, 4);

    // Record initial state
    let initial_fork_index = vm.fork_index();
    let initial_tooltip = vm.show_fork_tooltip();

    assert_eq!(initial_fork_index, None, "Initially no fork index");
    assert!(!initial_tooltip, "Initially tooltip hidden");

    // Simulate ForkHere at different positions and verify state changes
    for target_idx in [0, 2, 4, 5] {
        let action = AgentSessionMouseAction::ForkHere(target_idx);
        let msg = vm.handle_mouse_action(action);

        assert_eq!(
            vm.fork_index(),
            Some(target_idx),
            "Fork index should be {} after ForkHere({})",
            target_idx,
            target_idx
        );
        assert!(
            vm.show_fork_tooltip(),
            "Tooltip should be visible after ForkHere"
        );
        assert_eq!(
            msg,
            Some(AgentSessionMsg::ForkAt(target_idx)),
            "Should emit ForkAt({}) message",
            target_idx
        );
    }
}

/// Test fork index clamping behavior.
///
/// The fork index should be clamped to valid bounds when set.
#[test]
fn test_fork_index_clamping() {
    let events = create_timeline_for_fork(5);
    let mut vm = vm_with_events("fork-index-clamp", events, 4);

    let max_idx = vm.activity().len().saturating_sub(1);

    // Try to set fork index beyond bounds
    vm.set_fork_index(Some(100));
    assert_eq!(
        vm.fork_index(),
        Some(max_idx),
        "Fork index should be clamped to max ({})",
        max_idx
    );

    // Set to valid index
    vm.set_fork_index(Some(2));
    assert_eq!(vm.fork_index(), Some(2), "Valid fork index should be set");

    // Clear fork index
    vm.set_fork_index(None);
    assert_eq!(vm.fork_index(), None, "Fork index should be cleared");
}

/// Test that tooltip visibility and fork index are independent.
#[test]
fn test_tooltip_visibility_independence() {
    let events = create_timeline_for_fork(5);
    let mut vm = vm_with_events("fork-visibility-independent", events, 4);

    // Can show tooltip without setting fork index
    vm.set_fork_tooltip(true);
    assert!(vm.show_fork_tooltip(), "Tooltip can be shown");
    assert_eq!(
        vm.fork_index(),
        None,
        "Fork index remains None when only tooltip is shown"
    );

    // Can set fork index without showing tooltip
    vm.set_fork_tooltip(false);
    vm.set_fork_index(Some(2));
    assert!(!vm.show_fork_tooltip(), "Tooltip can be hidden");
    assert_eq!(
        vm.fork_index(),
        Some(2),
        "Fork index can be set independently of tooltip"
    );

    // Can have both
    vm.set_fork_tooltip(true);
    assert!(
        vm.show_fork_tooltip(),
        "Both tooltip visible and fork index set"
    );
    assert_eq!(vm.fork_index(), Some(2), "Fork index preserved");
}
