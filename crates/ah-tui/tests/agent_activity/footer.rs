// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Footer rendering tests.
//!
//! This module verifies that the unified footer renders correctly:
//! - Left side: the session-health metrics (spend, context, halts prevented, changes recorded · disk)
//! - Right side: `N% ctx` (the last main request over its window, while a usage source is attached) + the runtime switch-affordance slot
//! - Context percentage uses color thresholds: <80% normal, 80-94% warning, >=95% error
//!
//! The vi-style mode indicator, the `Target: main` label, and the inline shortcut
//! chips were removed from the bar in the footer redesign; the shortcuts now live
//! in the `?` help modal.
//!
//! See M10 in `specs/Agent-Activity-TUI-Tests.status.org`.
//!
//! ## Context Percentage Color Thresholds
//!
//! The context percentage indicator uses three color states:
//! 1. **Normal** (<80%): Uses theme.text color
//! 2. **Warning** (80-94%): Uses theme.warning color
//! 3. **Critical/Error** (>=95%): Uses theme.error color
//!
//! ## Shortcuts moved to the `?` help modal
//!
//! The card-selection / fork chords (Alt+↑↓ Select, Ctrl+↑↓ Fork), F1 Dashboard,
//! F2 Context, and the view-switch controls (F4/F6/Ctrl+Shift+T) are listed in the
//! `?` help modal rather than inline in the footer.

use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::{AgentSessionViewModel, FocusArea};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Color, Modifier};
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
    // Freeze the render clock so snapshot elapsed times are deterministic (always 00:00).
    vm.set_render_now(Some(std::time::Instant::now()));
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
            // One char per cell: the column is the char count before the
            // match, not its byte offset (the row has multi-byte glyphs).
            return Some((line[..idx].chars().count() as u16, y));
        }
    }
    None
}

/// Helper function to get the foreground color at a position in the buffer.
fn get_fg_color_at(buffer: &Buffer, x: u16, y: u16) -> Option<Color> {
    buffer.cell((x, y)).and_then(|cell| cell.style().fg)
}

/// Helper function to get the style at a position in the buffer.
fn style_at(buffer: &Buffer, x: u16, y: u16) -> ratatui::style::Style {
    buffer.cell((x, y)).unwrap().style()
}

/// Create sample events for footer testing.
fn create_sample_events() -> Vec<ah_core::SessionEvent> {
    vec![
        ah_core::SessionEvent::UserInput {
            author: "you".into(),
            content: "Help me fix this bug".into(),
            ts: chrono::Utc::now(),
        },
        ah_core::SessionEvent::Thought {
            thought: "I will analyze the codebase to find the issue.".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        ah_core::SessionEvent::ToolUse {
            tool_name: "grep -r 'bug' src/".into(),
            tool_execution_id: "grep-1".into(),
            tool_args: "{}".into(),
            status: ah_domain_types::task::ToolStatus::Completed,
            ts: chrono::Utc::now(),
        },
    ]
}

// --------------------------------------------------------------------------
// Context Percentage Color Threshold Tests
// --------------------------------------------------------------------------

/// Test 1: Verify context percentage under 80% uses normal text color.
///
/// According to the PRD specification:
/// - Context usage <80% should use theme.text (normal) color
#[test]
fn test_context_percentage_normal_color() {
    let theme = Theme::default();
    let mut vm = vm_with_events("footer-normal-ctx", create_sample_events(), 4);

    // Set context percentage below 80%
    vm.set_context_percent(45);

    let buffer = render_buffer(&vm, 80, 24, &theme);

    // Find the context percentage text
    let ctx_pos = find_text(&buffer, "45% ctx");
    assert!(
        ctx_pos.is_some(),
        "Footer should display context percentage text"
    );

    let (x, y) = ctx_pos.unwrap();
    let style = style_at(&buffer, x, y);

    // Context under 80% should use theme.text color
    assert_eq!(
        style.fg,
        Some(theme.text),
        "Context percentage <80% should use theme.text color. Got {:?}, expected {:?}",
        style.fg,
        Some(theme.text)
    );
}

/// Test 2: Verify context percentage at exactly 79% uses normal color (boundary test).
///
/// Tests the upper boundary of the normal range.
#[test]
fn test_context_percentage_79_normal_color() {
    let theme = Theme::default();
    let mut vm = vm_with_events("footer-79-ctx", create_sample_events(), 4);

    // Set context percentage at exactly 79% (just under warning threshold)
    vm.set_context_percent(79);

    let buffer = render_buffer(&vm, 80, 24, &theme);

    let ctx_pos = find_text(&buffer, "79% ctx");
    assert!(
        ctx_pos.is_some(),
        "Footer should display context percentage text"
    );

    let (x, y) = ctx_pos.unwrap();
    let style = style_at(&buffer, x, y);

    assert_eq!(
        style.fg,
        Some(theme.text),
        "Context percentage at 79% should use theme.text color (boundary of normal range)"
    );
}

/// Test 3: Verify context percentage at 80% uses warning color (boundary test).
///
/// According to the PRD specification:
/// - Context usage 80-94% should use theme.warning color
#[test]
fn test_context_percentage_80_warning_color() {
    let theme = Theme::default();
    let mut vm = vm_with_events("footer-80-ctx", create_sample_events(), 4);

    // Set context percentage at exactly 80% (warning threshold)
    vm.set_context_percent(80);

    let buffer = render_buffer(&vm, 80, 24, &theme);

    let ctx_pos = find_text(&buffer, "80% ctx");
    assert!(
        ctx_pos.is_some(),
        "Footer should display context percentage text"
    );

    let (x, y) = ctx_pos.unwrap();
    let style = style_at(&buffer, x, y);

    assert_eq!(
        style.fg,
        Some(theme.warning),
        "Context percentage at 80% should use theme.warning color"
    );
}

/// Test 4: Verify context percentage in warning range (85%) uses warning color.
///
/// Tests a value in the middle of the warning range (80-94%).
#[test]
fn test_context_percentage_warning_color() {
    let theme = Theme::default();
    let mut vm = vm_with_events("footer-warning-ctx", create_sample_events(), 4);

    // Set context percentage in warning range
    vm.set_context_percent(85);

    let buffer = render_buffer(&vm, 80, 24, &theme);

    let ctx_pos = find_text(&buffer, "85% ctx");
    assert!(
        ctx_pos.is_some(),
        "Footer should display context percentage text"
    );

    let (x, y) = ctx_pos.unwrap();
    let style = style_at(&buffer, x, y);

    assert_eq!(
        style.fg,
        Some(theme.warning),
        "Context percentage at 85% should use theme.warning color"
    );
}

/// Test 5: Verify context percentage at 94% uses warning color (upper boundary).
///
/// Tests the upper boundary of the warning range.
#[test]
fn test_context_percentage_94_warning_color() {
    let theme = Theme::default();
    let mut vm = vm_with_events("footer-94-ctx", create_sample_events(), 4);

    // Set context percentage at exactly 94% (just under error threshold)
    vm.set_context_percent(94);

    let buffer = render_buffer(&vm, 80, 24, &theme);

    let ctx_pos = find_text(&buffer, "94% ctx");
    assert!(
        ctx_pos.is_some(),
        "Footer should display context percentage text"
    );

    let (x, y) = ctx_pos.unwrap();
    let style = style_at(&buffer, x, y);

    assert_eq!(
        style.fg,
        Some(theme.warning),
        "Context percentage at 94% should use theme.warning color (boundary of warning range)"
    );
}

/// Test 6: Verify context percentage at 95% uses error color (boundary test).
///
/// According to the PRD specification:
/// - Context usage >=95% should use theme.error color
#[test]
fn test_context_percentage_95_error_color() {
    let theme = Theme::default();
    let mut vm = vm_with_events("footer-95-ctx", create_sample_events(), 4);

    // Set context percentage at exactly 95% (error threshold)
    vm.set_context_percent(95);

    let buffer = render_buffer(&vm, 80, 24, &theme);

    let ctx_pos = find_text(&buffer, "95% ctx");
    assert!(
        ctx_pos.is_some(),
        "Footer should display context percentage text"
    );

    let (x, y) = ctx_pos.unwrap();
    let style = style_at(&buffer, x, y);

    assert_eq!(
        style.fg,
        Some(theme.error),
        "Context percentage at 95% should use theme.error color"
    );
}

/// Test 7: Verify context percentage at 96% (critical) uses error color.
///
/// Tests a value in the critical/error range (>=95%).
#[test]
fn test_context_percentage_critical_error_color() {
    let theme = Theme::default();
    let mut vm = vm_with_events("footer-critical-ctx", create_sample_events(), 4);

    // Set context percentage in critical range
    vm.set_context_percent(96);

    let buffer = render_buffer(&vm, 80, 24, &theme);

    let ctx_pos = find_text(&buffer, "96% ctx");
    assert!(
        ctx_pos.is_some(),
        "Footer should display context percentage text"
    );

    let (x, y) = ctx_pos.unwrap();
    let style = style_at(&buffer, x, y);

    assert_eq!(
        style.fg,
        Some(theme.error),
        "Context percentage at 96% should use theme.error color"
    );
}

/// Test 8: Verify context percentage at 100% uses error color.
///
/// Tests the maximum value (100%) still uses error color.
#[test]
fn test_context_percentage_100_error_color() {
    let theme = Theme::default();
    let mut vm = vm_with_events("footer-100-ctx", create_sample_events(), 4);

    // Set context percentage at maximum
    vm.set_context_percent(100);

    let buffer = render_buffer(&vm, 80, 24, &theme);

    let ctx_pos = find_text(&buffer, "100% ctx");
    assert!(
        ctx_pos.is_some(),
        "Footer should display context percentage text"
    );

    let (x, y) = ctx_pos.unwrap();
    let style = style_at(&buffer, x, y);

    assert_eq!(
        style.fg,
        Some(theme.error),
        "Context percentage at 100% should use theme.error color"
    );
}

/// Test 9: Verify context percentage at 0% uses normal color.
///
/// Tests the minimum value (0%) uses normal color.
#[test]
fn test_context_percentage_0_normal_color() {
    let theme = Theme::default();
    let mut vm = vm_with_events("footer-0-ctx", create_sample_events(), 4);

    // Set context percentage at minimum
    vm.set_context_percent(0);

    let buffer = render_buffer(&vm, 80, 24, &theme);

    let ctx_pos = find_text(&buffer, "0% ctx");
    assert!(
        ctx_pos.is_some(),
        "Footer should display context percentage text"
    );

    let (x, y) = ctx_pos.unwrap();
    let style = style_at(&buffer, x, y);

    assert_eq!(
        style.fg,
        Some(theme.text),
        "Context percentage at 0% should use theme.text color"
    );
}

// --------------------------------------------------------------------------
// Context Percentage Color Tests for High Contrast Theme
// --------------------------------------------------------------------------

/// Test 10: Verify context percentage colors in high contrast theme.
///
/// Tests that the color thresholds work correctly with the high contrast theme.
#[test]
fn test_context_percentage_colors_high_contrast() {
    let theme = Theme::high_contrast();
    let events = create_sample_events();

    // Test normal (50%)
    let mut vm_normal = vm_with_events("footer-hc-normal", events.clone(), 4);
    vm_normal.set_context_percent(50);
    let buffer_normal = render_buffer(&vm_normal, 80, 24, &theme);
    let pos_normal = find_text(&buffer_normal, "50% ctx");
    assert!(pos_normal.is_some(), "Should find context text (normal)");
    let (x, y) = pos_normal.unwrap();
    assert_eq!(
        get_fg_color_at(&buffer_normal, x, y),
        Some(theme.text),
        "High contrast: 50% should use theme.text"
    );

    // Test warning (85%)
    let mut vm_warning = vm_with_events("footer-hc-warning", events.clone(), 4);
    vm_warning.set_context_percent(85);
    let buffer_warning = render_buffer(&vm_warning, 80, 24, &theme);
    let pos_warning = find_text(&buffer_warning, "85% ctx");
    assert!(pos_warning.is_some(), "Should find context text (warning)");
    let (x, y) = pos_warning.unwrap();
    assert_eq!(
        get_fg_color_at(&buffer_warning, x, y),
        Some(theme.warning),
        "High contrast: 85% should use theme.warning"
    );

    // Test error (98%)
    let mut vm_error = vm_with_events("footer-hc-error", events.clone(), 4);
    vm_error.set_context_percent(98);
    let buffer_error = render_buffer(&vm_error, 80, 24, &theme);
    let pos_error = find_text(&buffer_error, "98% ctx");
    assert!(pos_error.is_some(), "Should find context text (error)");
    let (x, y) = pos_error.unwrap();
    assert_eq!(
        get_fg_color_at(&buffer_error, x, y),
        Some(theme.error),
        "High contrast: 98% should use theme.error"
    );
}

// --------------------------------------------------------------------------
// Footer Content Tests
// --------------------------------------------------------------------------

/// Test 11: Verify the unified footer no longer shows the target-branch label.
///
/// The footer redesign dropped `Target: main` from the bar; the bar now carries
/// only the session-health metrics (left) and `N% ctx` (right).
#[test]
fn test_footer_omits_target_branch() {
    let theme = Theme::default();
    let mut vm = vm_with_events("footer-target-branch", create_sample_events(), 4);
    // The live recorder's usage feed is attached (SVSB-AREQ3: `N% ctx` is
    // shown whenever a usage source is).
    vm.attach_usage_source();

    // Wide enough for the full labels beside `? All shortcuts`
    // (SVSB-AREQ14).
    let buffer = render_buffer(&vm, 160, 24, &theme);

    assert!(
        find_text(&buffer, "Target: main").is_none(),
        "the unified footer must not display the target branch"
    );
    // The health spine and `N% ctx` remain.
    assert!(find_text(&buffer, "halts prevented").is_some());
    assert!(find_text(&buffer, "changes recorded").is_some());
    assert!(find_text(&buffer, "0% ctx").is_some());
}

/// Test 12: Verify the shortcut hints are no longer inline in the footer bar and
/// now live in the `?` help modal.
#[test]
fn test_footer_omits_inline_shortcuts_moved_to_help_modal() {
    let theme = Theme::default();
    let mut vm = vm_with_events("footer-shortcuts", create_sample_events(), 4);

    // The footer bar itself no longer carries the shortcut chips.
    let buffer = render_buffer(&vm, 80, 24, &theme);
    assert!(
        find_text(&buffer, "Select Card").is_none() && find_text(&buffer, "F1 Dashboard").is_none(),
        "the footer bar must not display inline shortcut chips"
    );

    // `?` (from the timeline focus) opens the help modal listing them.
    vm.set_focus_area(FocusArea::Timeline);
    vm.handle_key_with_minor_modes(key(KeyCode::Char('?')));
    assert!(vm.show_shortcut_help());
    let modal = render_buffer(&vm, 80, 24, &theme);
    assert!(find_text(&modal, "Keyboard Shortcuts").is_some());
    let has_shortcuts = find_text(&modal, "Alt+").is_some()
        || find_text(&modal, "Ctrl+").is_some()
        || find_text(&modal, "F1").is_some();
    assert!(has_shortcuts, "help modal should list keyboard shortcuts");
}

/// Test 13: Verify footer shows on the last row of the viewport.
///
/// The footer should always be rendered at the bottom of the screen.
#[test]
fn test_footer_position_at_bottom() {
    let theme = Theme::default();
    let mut vm = vm_with_events("footer-position", create_sample_events(), 4);
    // The live recorder's usage feed is attached (SVSB-AREQ3: `N% ctx` is
    // shown whenever a usage source is).
    vm.attach_usage_source();

    let buffer = render_buffer(&vm, 80, 24, &theme);
    let last_row = buffer.area().height - 1;

    // Find context percentage which should be on the footer line
    let ctx_pos = find_text(&buffer, "0% ctx");
    assert!(ctx_pos.is_some(), "Should find context text");

    let (_, y) = ctx_pos.unwrap();
    assert_eq!(
        y, last_row,
        "Context percentage should be on the last row (footer). Found at row {}, expected row {}",
        y, last_row
    );
}

// --------------------------------------------------------------------------
// Context-Sensitive Shortcuts Tests
// --------------------------------------------------------------------------

/// Test 14: Verify the `?` help modal (opened from Timeline focus) lists the
/// navigation shortcuts that used to be inline in the footer.
#[test]
fn test_shortcut_help_lists_navigation_from_timeline() {
    let theme = Theme::default();
    let events = create_sample_events();
    let mut vm = vm_with_events("footer-timeline-focus", events, 4);

    // From the Timeline focus, `?` opens the help modal (not a literal char).
    vm.set_focus_area(FocusArea::Timeline);
    vm.handle_key_with_minor_modes(key(KeyCode::Char('?')));
    assert!(vm.show_shortcut_help());

    let buffer = render_buffer(&vm, 90, 24, &theme);
    // The card-selection / fork chords are listed in the modal.
    let has_select_card = find_text(&buffer, "Select activity card").is_some();
    let has_fork = find_text(&buffer, "Fork").is_some();
    assert!(
        has_select_card && has_fork,
        "help modal should list card selection and fork shortcuts"
    );
}

/// Test 15: Verify footer shortcuts when focus is on Instructions.
///
/// When the focus area is Instructions, the footer may show different shortcuts.
#[test]
fn test_footer_shortcuts_instructions_focus() {
    let theme = Theme::default();
    let events = create_sample_events();
    let mut vm = vm_with_events("footer-instructions-focus", events, 4);
    // The live recorder's usage feed is attached (SVSB-AREQ3: `N% ctx` is
    // shown whenever a usage source is).
    vm.attach_usage_source();

    // Set focus to Instructions (default focus area)
    vm.set_focus_area(FocusArea::Instructions);

    let buffer = render_buffer(&vm, 80, 24, &theme);

    // Footer should be present regardless of focus
    let ctx_pos = find_text(&buffer, "0% ctx");
    assert!(
        ctx_pos.is_some(),
        "Footer should be visible when focus is on Instructions"
    );
}

/// Test 16: Verify footer shortcuts when focus is on Control.
///
/// When the focus area is Control (Copy, Expand, Stop), the footer should show relevant shortcuts.
#[test]
fn test_footer_shortcuts_control_focus() {
    use ah_tui::view_model::agent_session_model::ControlFocus;

    let theme = Theme::default();
    let events = create_sample_events();
    let mut vm = vm_with_events("footer-control-focus", events, 4);
    // The live recorder's usage feed is attached (SVSB-AREQ3: `N% ctx` is
    // shown whenever a usage source is).
    vm.attach_usage_source();

    // Set focus to Control (Copy button)
    vm.set_focus_area(FocusArea::Control(ControlFocus::Copy));

    let buffer = render_buffer(&vm, 80, 24, &theme);

    // Footer should be present regardless of focus
    let ctx_pos = find_text(&buffer, "0% ctx");
    assert!(
        ctx_pos.is_some(),
        "Footer should be visible when focus is on Control"
    );
}

/// Test 17: Verify focus area can be changed programmatically.
///
/// Tests that the focus area state is correctly managed.
#[test]
fn test_focus_area_state_management() {
    use ah_tui::view_model::agent_session_model::ControlFocus;

    let events = create_sample_events();
    let mut vm = vm_with_events("footer-focus-state", events, 4);

    // Default focus should be Instructions
    assert_eq!(
        vm.focus(),
        FocusArea::Instructions,
        "Default focus should be Instructions"
    );

    // Change to Timeline
    vm.set_focus_area(FocusArea::Timeline);
    assert_eq!(
        vm.focus(),
        FocusArea::Timeline,
        "Focus should change to Timeline"
    );

    // Change to Control (Expand)
    vm.set_focus_area(FocusArea::Control(ControlFocus::Expand));
    assert_eq!(
        vm.focus(),
        FocusArea::Control(ControlFocus::Expand),
        "Focus should change to Control(Expand)"
    );

    // Change back to Instructions
    vm.set_focus_area(FocusArea::Instructions);
    assert_eq!(
        vm.focus(),
        FocusArea::Instructions,
        "Focus should change back to Instructions"
    );
}

/// Test 18: Verify Tab key cycles through focus areas.
///
/// Tests keyboard navigation between focus areas.
#[test]
fn test_tab_cycles_focus_areas() {
    let events = create_sample_events();
    let mut vm = vm_with_events("footer-tab-cycle", events, 4);

    // Default focus is Instructions
    assert_eq!(vm.focus(), FocusArea::Instructions);

    // Tab should move focus
    apply_keys(&mut vm, &[key(KeyCode::Tab)]);

    // Focus should have changed (the exact cycle depends on implementation)
    // Just verify it changed from Instructions
    let new_focus = vm.focus();
    assert_ne!(
        new_focus,
        FocusArea::Instructions,
        "Tab should change focus from Instructions"
    );
}

// --------------------------------------------------------------------------
// Visual Snapshot Tests
// --------------------------------------------------------------------------

/// Snapshot test: Footer with normal context percentage.
///
/// Tests the visual appearance when context percentage is in normal range.
#[test]
fn test_footer_normal_context_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = create_sample_events();
    let mut vm = vm_with_events("footer-snap-normal", events, 4);
    vm.set_context_percent(45);

    assert_snapshots_all_sizes_and_themes("footer_context_normal", &vm);
}

/// Snapshot test: Footer with warning context percentage.
///
/// Tests the visual appearance when context percentage is in warning range (80-94%).
#[test]
fn test_footer_warning_context_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = create_sample_events();
    let mut vm = vm_with_events("footer-snap-warning", events, 4);
    vm.set_context_percent(85);

    assert_snapshots_all_sizes_and_themes("footer_context_warning", &vm);
}

/// Snapshot test: Footer with critical/error context percentage.
///
/// Tests the visual appearance when context percentage is critical (>=95%).
#[test]
fn test_footer_critical_context_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = create_sample_events();
    let mut vm = vm_with_events("footer-snap-critical", events, 4);
    vm.set_context_percent(96);

    assert_snapshots_all_sizes_and_themes("footer_context_critical", &vm);
}

/// Snapshot test: Footer with timeline focus.
///
/// Tests the visual appearance when focus is on the timeline.
#[test]
fn test_footer_timeline_focus_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = create_sample_events();
    let mut vm = vm_with_events("footer-snap-timeline", events, 4);
    vm.set_focus_area(FocusArea::Timeline);
    vm.set_context_percent(50);

    assert_snapshots_all_sizes_and_themes("footer_timeline_focus", &vm);
}

/// Snapshot test: Footer with instructions focus.
///
/// Tests the visual appearance when focus is on the instructions/task entry.
#[test]
fn test_footer_instructions_focus_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = create_sample_events();
    let mut vm = vm_with_events("footer-snap-instructions", events, 4);
    vm.set_focus_area(FocusArea::Instructions);
    vm.set_context_percent(50);

    assert_snapshots_all_sizes_and_themes("footer_instructions_focus", &vm);
}

/// Snapshot test: Footer with all context percentage thresholds.
///
/// Creates a comparison of all three context states in one test.
#[test]
fn test_footer_all_context_thresholds_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = create_sample_events();

    // Test boundary values: 79 (normal), 80 (warning), 95 (error)
    for pct in [79u8, 80, 95] {
        let mut vm = vm_with_events(&format!("footer-threshold-{pct}"), events.clone(), 4);
        vm.set_context_percent(pct);

        let category = if pct < 80 {
            "normal"
        } else if pct < 95 {
            "warning"
        } else {
            "error"
        };

        let base_name = format!("footer_threshold_{category}_{pct}");
        assert_snapshots_all_sizes_and_themes(&base_name, &vm);
    }
}
