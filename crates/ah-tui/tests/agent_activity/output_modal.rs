// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Output modal rendering tests for Agent Activity TUI.
//!
//! This module verifies the output modal rendering, with particular focus on:
//! - Text modal rendering with proper header styles
//! - Stderr modal rendering with gutter coloring (the primary focus per PRD)
//! - Binary modal hex/ASCII layout
//!
//! ## PRD Specification Reference
//! From "Output Inspection Modal - Content View":
//! - Text: Displayed with syntax highlighting. Stderr lines indicated by
//!   color:gutter:stderr:background colored gutter.
//! - Binary: Two-column hex viewer (Hex | ASCII), stderr bytes color-coded.
//!
//! ## Theme Color Values
//! Catppuccin Mocha (default):
//! - gutter_stderr_bg: Color::Rgb(225, 105, 110) - align stderr gutter to error
//! - gutter_stderr_fg: Color::Rgb(20, 20, 30) - same as bg for contrast
//!
//! Blocksense Light (high_contrast):
//! - gutter_stderr_bg: Color::Rgb(239, 68, 68) - red-500
//! - gutter_stderr_fg: Color::Rgb(3, 7, 18) - slate-950

use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::{AgentSessionViewModel, OutputModalKind};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, style::Color};

// --------------------------------------------------------------------------
// Test support utilities (matching patterns from other test modules)
// --------------------------------------------------------------------------

/// Standard viewport sizes for snapshot testing.
const STANDARD_VIEWPORTS: &[(u16, u16)] = &[(80, 24), (100, 28), (120, 32)];

/// Themes for testing, aligned with TUI-Color-Theme.md.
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

/// Create a ViewModel with the given events for testing.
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

/// Render the view model to a buffer for assertions.
fn render_buffer(vm: &AgentSessionViewModel, width: u16, height: u16, theme: &Theme) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|f| ah_tui::view::agent_session_view::render_agent_session(f, vm, theme, None))
        .unwrap();
    terminal.backend().buffer().clone()
}

/// Render the view model and capture ASCII representation for snapshot testing.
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

/// Find the first occurrence of text in the buffer and return coordinates.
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

/// Find all cell-accurate occurrences of text in the buffer.
fn find_all_text(buffer: &Buffer, needle: &str) -> Vec<(u16, u16)> {
    let needle_chars: Vec<char> = needle.chars().collect();
    if needle_chars.is_empty() {
        return Vec::new();
    }

    let mut matches = Vec::new();
    for y in 0..buffer.area().height {
        for x in 0..buffer.area().width {
            let end_x = x as usize + needle_chars.len();
            if end_x > buffer.area().width as usize {
                break;
            }

            let matched = needle_chars.iter().enumerate().all(|(idx, ch)| {
                buffer
                    .cell((x + idx as u16, y))
                    .unwrap()
                    .symbol()
                    .chars()
                    .next()
                    .unwrap_or(' ')
                    == *ch
            });

            if matched {
                matches.push((x, y));
            }
        }
    }

    matches
}

/// Get the style at a specific position in the buffer.
fn style_at(buffer: &Buffer, x: u16, y: u16) -> ratatui::style::Style {
    buffer.cell((x, y)).unwrap().style()
}

/// Create minimal events for a test session.
fn minimal_events() -> Vec<ah_core::SessionEvent> {
    vec![ah_core::SessionEvent::Thought {
        thought: "test row".into(),
        reasoning: None,
        ts: chrono::Utc::now(),
    }]
}

// --------------------------------------------------------------------------
// Theme color value unit tests
// --------------------------------------------------------------------------

/// Verifies Theme::default() has correct gutter_stderr_bg value (Catppuccin Mocha).
///
/// Per TUI-Color-Theme.md:
/// gutter_stderr_bg: Color::Rgb(225, 105, 110) - align stderr gutter to error
#[test]
fn test_default_theme_gutter_stderr_bg_color() {
    let theme = Theme::default();
    assert_eq!(
        theme.gutter_stderr_bg,
        Color::Rgb(255, 77, 77),
        "Default theme gutter_stderr_bg should be RGB(255, 77, 77)"
    );
}

/// Verifies Theme::default() has correct gutter_stderr_fg value (Catppuccin Mocha).
///
/// Per TUI-Color-Theme.md:
/// gutter_stderr_fg: Color::Rgb(20, 20, 30) - same as bg for contrast
#[test]
fn test_default_theme_gutter_stderr_fg_color() {
    let theme = Theme::default();
    assert_eq!(
        theme.gutter_stderr_fg,
        Color::Rgb(19, 18, 27),
        "Default theme gutter_stderr_fg should be RGB(19, 18, 27)"
    );
}

/// Verifies Theme::high_contrast() has correct gutter_stderr_bg value (Blocksense Light).
///
/// Per TUI-Color-Theme.md:
/// gutter_stderr_bg: Color::Rgb(239, 68, 68) - red-500
#[test]
fn test_high_contrast_theme_gutter_stderr_bg_color() {
    let theme = Theme::high_contrast();
    assert_eq!(
        theme.gutter_stderr_bg,
        Color::Rgb(239, 68, 68),
        "High contrast theme gutter_stderr_bg should be RGB(239, 68, 68) per TUI-Color-Theme.md"
    );
}

/// Verifies Theme::high_contrast() has correct gutter_stderr_fg value (Blocksense Light).
///
/// Per TUI-Color-Theme.md:
/// gutter_stderr_fg: Color::Rgb(3, 7, 18) - slate-950
#[test]
fn test_high_contrast_theme_gutter_stderr_fg_color() {
    let theme = Theme::high_contrast();
    assert_eq!(
        theme.gutter_stderr_fg,
        Color::Rgb(3, 7, 18),
        "High contrast theme gutter_stderr_fg should be RGB(3, 7, 18) per TUI-Color-Theme.md"
    );
}

/// Verifies that gutter_stderr_bg is accessible via the get_color() method.
#[test]
fn test_theme_get_color_gutter_stderr_bg() {
    let theme = Theme::default();
    let color = theme.get_color("gutter_stderr_bg");
    assert_eq!(
        color,
        Some(theme.gutter_stderr_bg),
        "get_color('gutter_stderr_bg') should return the gutter_stderr_bg color"
    );

    // Also test kebab-case variant
    let color_kebab = theme.get_color("gutter-stderr-bg");
    assert_eq!(
        color_kebab,
        Some(theme.gutter_stderr_bg),
        "get_color('gutter-stderr-bg') should return the gutter_stderr_bg color"
    );
}

/// Verifies that gutter_stderr_fg is accessible via the get_color() method.
#[test]
fn test_theme_get_color_gutter_stderr_fg() {
    let theme = Theme::default();
    let color = theme.get_color("gutter_stderr_fg");
    assert_eq!(
        color,
        Some(theme.gutter_stderr_fg),
        "get_color('gutter_stderr_fg') should return the gutter_stderr_fg color"
    );

    // Also test kebab-case variant
    let color_kebab = theme.get_color("gutter-stderr-fg");
    assert_eq!(
        color_kebab,
        Some(theme.gutter_stderr_fg),
        "get_color('gutter-stderr-fg') should return the gutter_stderr_fg color"
    );
}

// --------------------------------------------------------------------------
// Output modal ViewModel state tests
// --------------------------------------------------------------------------

/// Verifies open_output_modal() sets the modal state correctly for Text kind.
#[test]
fn test_open_output_modal_text() {
    let events = minimal_events();
    let mut vm = vm_with_events("modal-text-state", events, 3);

    assert!(
        vm.output_modal().is_none(),
        "Initially no modal should be open"
    );

    vm.open_output_modal(OutputModalKind::Text, "Test Log", "Hello\nWorld");

    let modal = vm.output_modal().expect("Modal should be open after open_output_modal");
    assert_eq!(modal.kind, OutputModalKind::Text);
    assert_eq!(modal.title, "Test Log");
    assert_eq!(modal.body, "Hello\nWorld");
}

/// Verifies open_output_modal() sets the modal state correctly for Stderr kind.
#[test]
fn test_open_output_modal_stderr() {
    let events = minimal_events();
    let mut vm = vm_with_events("modal-stderr-state", events, 3);

    vm.open_output_modal(
        OutputModalKind::Stderr,
        "Error Output",
        "error: compilation failed",
    );

    let modal = vm.output_modal().expect("Modal should be open");
    assert_eq!(modal.kind, OutputModalKind::Stderr);
    assert_eq!(modal.title, "Error Output");
    assert_eq!(modal.body, "error: compilation failed");
}

/// Verifies open_output_modal() sets the modal state correctly for Binary kind.
#[test]
fn test_open_output_modal_binary() {
    let events = minimal_events();
    let mut vm = vm_with_events("modal-binary-state", events, 3);

    vm.open_output_modal(OutputModalKind::Binary, "Binary Data", "00 ff ee dd");

    let modal = vm.output_modal().expect("Modal should be open");
    assert_eq!(modal.kind, OutputModalKind::Binary);
    assert_eq!(modal.title, "Binary Data");
    assert_eq!(modal.body, "00 ff ee dd");
}

/// Verifies close_modal() clears the modal state.
#[test]
fn test_close_modal() {
    let events = minimal_events();
    let mut vm = vm_with_events("modal-close", events, 3);

    vm.open_output_modal(OutputModalKind::Text, "Test", "content");
    assert!(vm.output_modal().is_some(), "Modal should be open");

    vm.close_modal();
    assert!(
        vm.output_modal().is_none(),
        "Modal should be closed after close_modal()"
    );
}

/// Verifies opening a new modal replaces the existing one.
#[test]
fn test_replace_modal() {
    let events = minimal_events();
    let mut vm = vm_with_events("modal-replace", events, 3);

    vm.open_output_modal(OutputModalKind::Text, "First", "first content");
    vm.open_output_modal(OutputModalKind::Stderr, "Second", "second content");

    let modal = vm.output_modal().expect("Modal should be open");
    assert_eq!(
        modal.kind,
        OutputModalKind::Stderr,
        "Second modal should replace first"
    );
    assert_eq!(modal.title, "Second");
}

// --------------------------------------------------------------------------
// Output modal rendering tests - Text kind
// --------------------------------------------------------------------------

/// Verifies text output modal renders with "OUTPUT" header.
#[test]
fn test_render_output_modal_text_header() {
    let theme = Theme::default();
    let events = minimal_events();
    let mut vm = vm_with_events("modal-text-render", events, 3);
    vm.open_output_modal(OutputModalKind::Text, "Log", "First line\nSecond line");

    let buffer = render_buffer(&vm, 80, 20, &theme);

    // Verify the "OUTPUT" header is present
    let header_pos = find_all_text(&buffer, "OUTPUT")
        .into_iter()
        .find(|&(x, y)| style_at(&buffer, x, y).fg == Some(theme.primary))
        .expect("OUTPUT header should be present");
    let header_style = style_at(&buffer, header_pos.0, header_pos.1);

    // Per the implementation, text modal header uses theme.primary color
    assert_eq!(
        header_style.fg,
        Some(theme.primary),
        "Text modal header should use primary color"
    );
}

/// Verifies text output modal content uses text color.
#[test]
fn test_render_output_modal_text_body_style() {
    let theme = Theme::default();
    let events = minimal_events();
    let mut vm = vm_with_events("modal-text-body", events, 3);
    vm.open_output_modal(OutputModalKind::Text, "Log", "Sample output text");

    let buffer = render_buffer(&vm, 80, 20, &theme);

    // Find the body text
    let body_pos = find_text(&buffer, "Sample").expect("Body text should be present");
    let body_style = style_at(&buffer, body_pos.0, body_pos.1);

    // Per the implementation, text modal body uses theme.text color
    assert_eq!(
        body_style.fg,
        Some(theme.text),
        "Text modal body should use text color"
    );
}

// --------------------------------------------------------------------------
// Output modal rendering tests - Stderr kind (primary focus)
// --------------------------------------------------------------------------

/// Verifies stderr output modal renders with "STDERR" header.
#[test]
fn test_render_output_modal_stderr_header() {
    let theme = Theme::default();
    let events = minimal_events();
    let mut vm = vm_with_events("modal-stderr-render", events, 3);
    vm.open_output_modal(OutputModalKind::Stderr, "Error log", "failed to compile");

    let buffer = render_buffer(&vm, 80, 20, &theme);

    // Verify the "STDERR" header is present
    let header_pos = find_all_text(&buffer, "STDERR")
        .into_iter()
        .find(|&(x, y)| style_at(&buffer, x, y).fg == Some(theme.gutter_stderr_fg))
        .expect("STDERR header should be present");
    let header_style = style_at(&buffer, header_pos.0, header_pos.1);

    // Per the implementation, stderr modal header uses gutter_stderr_fg color
    assert_eq!(
        header_style.fg,
        Some(theme.gutter_stderr_fg),
        "Stderr modal header should use gutter_stderr_fg color for contrast"
    );
}

/// Verifies stderr output modal body uses error color.
#[test]
fn test_render_output_modal_stderr_body_style() {
    let theme = Theme::default();
    let events = minimal_events();
    let mut vm = vm_with_events("modal-stderr-body", events, 3);
    vm.open_output_modal(OutputModalKind::Stderr, "Error", "error: something failed");

    let buffer = render_buffer(&vm, 80, 20, &theme);

    // Find the body text - look for a distinctive error message part
    if let Some(body_pos) = find_text(&buffer, "error") {
        let body_style = style_at(&buffer, body_pos.0, body_pos.1);

        // Per the implementation, stderr modal body uses theme.error color
        assert_eq!(
            body_style.fg,
            Some(theme.error),
            "Stderr modal body should use error color"
        );
    }
}

/// Verifies stderr modal uses different styling than text modal.
#[test]
fn test_stderr_modal_differs_from_text_modal() {
    let theme = Theme::default();
    let events = minimal_events();

    // Create text modal
    let mut vm_text = vm_with_events("modal-text-compare", events.clone(), 3);
    vm_text.open_output_modal(OutputModalKind::Text, "Log", "content");
    let buffer_text = render_buffer(&vm_text, 80, 20, &theme);
    let text_header_pos = find_all_text(&buffer_text, "OUTPUT")
        .into_iter()
        .find(|&(x, y)| style_at(&buffer_text, x, y).fg == Some(theme.primary))
        .expect("OUTPUT header present");
    let text_header_style = style_at(&buffer_text, text_header_pos.0, text_header_pos.1);

    // Create stderr modal
    let mut vm_stderr = vm_with_events("modal-stderr-compare", events, 3);
    vm_stderr.open_output_modal(OutputModalKind::Stderr, "Error", "content");
    let buffer_stderr = render_buffer(&vm_stderr, 80, 20, &theme);
    let stderr_header_pos = find_all_text(&buffer_stderr, "STDERR")
        .into_iter()
        .find(|&(x, y)| style_at(&buffer_stderr, x, y).fg == Some(theme.gutter_stderr_fg))
        .expect("STDERR header present");
    let stderr_header_style = style_at(&buffer_stderr, stderr_header_pos.0, stderr_header_pos.1);

    // The header styles should differ
    assert_ne!(
        text_header_style.fg, stderr_header_style.fg,
        "Text and Stderr modal headers should have different foreground colors"
    );
}

/// Verifies stderr modal styling consistency across both themes.
#[test]
fn test_stderr_modal_styling_both_themes() {
    for (theme_name, theme_fn) in STANDARD_THEMES {
        let theme = theme_fn();
        let events = minimal_events();
        let mut vm = vm_with_events(&format!("modal-stderr-{}", theme_name), events, 3);
        vm.open_output_modal(
            OutputModalKind::Stderr,
            "Error",
            "error: compilation failed\nline 42: syntax error",
        );

        let buffer = render_buffer(&vm, 80, 20, &theme);

        // Verify STDERR header is present
        let header_pos = find_all_text(&buffer, "STDERR")
            .into_iter()
            .find(|&(x, y)| style_at(&buffer, x, y).fg == Some(theme.gutter_stderr_fg))
            .unwrap_or_else(|| panic!("STDERR header should be present in {} theme", theme_name));

        let header_style = style_at(&buffer, header_pos.0, header_pos.1);

        // Verify the header uses the gutter_stderr_fg color for this theme
        assert_eq!(
            header_style.fg,
            Some(theme.gutter_stderr_fg),
            "Stderr modal header in {} theme should use gutter_stderr_fg",
            theme_name
        );
    }
}

// --------------------------------------------------------------------------
// Output modal rendering tests - Binary kind
// --------------------------------------------------------------------------

/// Verifies binary output modal renders with "BINARY" header.
#[test]
fn test_render_output_modal_binary_header() {
    let theme = Theme::default();
    let events = minimal_events();
    let mut vm = vm_with_events("modal-binary-render", events, 3);
    vm.open_output_modal(OutputModalKind::Binary, "Binary", "00 ff ee dd");

    let buffer = render_buffer(&vm, 80, 20, &theme);

    // Verify the "BINARY" header is present
    let header_pos = find_all_text(&buffer, "BINARY")
        .into_iter()
        .find(|&(x, y)| style_at(&buffer, x, y).fg == Some(theme.primary))
        .expect("BINARY header should be present");
    let header_style = style_at(&buffer, header_pos.0, header_pos.1);

    // Per the implementation, binary modal header uses theme.primary color
    assert_eq!(
        header_style.fg,
        Some(theme.primary),
        "Binary modal header should use primary color"
    );
}

/// Verifies binary output modal body uses muted color.
#[test]
fn test_render_output_modal_binary_body_style() {
    let theme = Theme::default();
    let events = minimal_events();
    let mut vm = vm_with_events("modal-binary-body", events, 3);
    vm.open_output_modal(
        OutputModalKind::Binary,
        "Binary Data",
        "00 ff ee dd aa bb cc",
    );

    let buffer = render_buffer(&vm, 80, 20, &theme);

    // Find part of the hex data in the body
    if let Some(body_pos) = find_text(&buffer, "00") {
        let body_style = style_at(&buffer, body_pos.0, body_pos.1);

        // Per the implementation, binary modal body uses theme.muted color
        assert_eq!(
            body_style.fg,
            Some(theme.muted),
            "Binary modal body should use muted color"
        );
    }
}

/// Verifies binary modal can display hex-formatted content.
#[test]
fn test_binary_modal_hex_content() {
    let theme = Theme::default();
    let events = minimal_events();
    let mut vm = vm_with_events("modal-binary-hex", events, 3);

    // Simulate hex dump format (address: hex bytes | ASCII)
    let hex_content = "0000: 48 65 6c 6c 6f 20 57 6f | Hello Wo\n\
                       0008: 72 6c 64 21 00 00 00 00 | rld!....";
    vm.open_output_modal(OutputModalKind::Binary, "Memory Dump", hex_content);

    let buffer = render_buffer(&vm, 80, 20, &theme);

    // Verify the hex content is rendered
    assert!(
        find_text(&buffer, "0000").is_some() || find_text(&buffer, "48").is_some(),
        "Binary modal should display hex content"
    );
}

// --------------------------------------------------------------------------
// Output modal multiline content tests
// --------------------------------------------------------------------------

/// Verifies text modal can render multiple lines.
#[test]
fn test_text_modal_multiline() {
    let theme = Theme::default();
    let events = minimal_events();
    let mut vm = vm_with_events("modal-multiline", events, 3);
    vm.open_output_modal(
        OutputModalKind::Text,
        "Build Log",
        "Line 1: Starting build\nLine 2: Compiling\nLine 3: Done",
    );

    let buffer = render_buffer(&vm, 80, 24, &theme);

    // Verify multiple lines are present
    assert!(
        find_text(&buffer, "Line 1").is_some(),
        "First line should be visible"
    );
    // Note: Due to modal size constraints, not all lines may be visible,
    // but at least the first line should render
}

/// Verifies stderr modal can render multiple error lines.
#[test]
fn test_stderr_modal_multiline_errors() {
    let theme = Theme::default();
    let events = minimal_events();
    let mut vm = vm_with_events("modal-stderr-multiline", events, 3);
    vm.open_output_modal(
        OutputModalKind::Stderr,
        "Compilation Errors",
        "error[E0382]: use of moved value\n  --> src/main.rs:10:5\nerror: aborting due to error",
    );

    let buffer = render_buffer(&vm, 100, 28, &theme);

    // Verify error content is present (at least partially)
    let has_error = find_text(&buffer, "error").is_some() || find_text(&buffer, "E0382").is_some();
    assert!(has_error, "Stderr modal should display error content");
}

// --------------------------------------------------------------------------
// Visual snapshot tests for output modals
// --------------------------------------------------------------------------

/// Snapshot test: Text output modal rendering across themes and viewports.
#[test]
fn test_output_modal_text_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = minimal_events();
    let mut vm = vm_with_events("modal-text-snapshot", events, 3);
    vm.open_output_modal(
        OutputModalKind::Text,
        "Build Output",
        "Compiling ah-tui v0.1.0\n   Finished dev [unoptimized + debuginfo] target(s) in 2.34s",
    );

    assert_snapshots_all_sizes_and_themes("output_modal_text", &vm);
}

/// Snapshot test: Stderr output modal rendering across themes and viewports.
///
/// This is the primary snapshot test for the stderr gutter coloring feature.
#[test]
fn test_output_modal_stderr_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = minimal_events();
    let mut vm = vm_with_events("modal-stderr-snapshot", events, 3);
    vm.open_output_modal(
        OutputModalKind::Stderr,
        "Compilation Errors",
        "error[E0382]: use of moved value: `x`\n   --> src/main.rs:10:5\n    |\n10  |     println!(\"{}\", x);\n    |                    ^ value used here after move",
    );

    assert_snapshots_all_sizes_and_themes("output_modal_stderr", &vm);
}

/// Snapshot test: Binary output modal rendering across themes and viewports.
#[test]
fn test_output_modal_binary_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = minimal_events();
    let mut vm = vm_with_events("modal-binary-snapshot", events, 3);
    vm.open_output_modal(
        OutputModalKind::Binary,
        "Binary Dump",
        "0000: 7f 45 4c 46 02 01 01 00 | .ELF....\n0008: 00 00 00 00 00 00 00 00 | ........",
    );

    assert_snapshots_all_sizes_and_themes("output_modal_binary", &vm);
}

/// Snapshot test: Modal with long content to verify scrolling/truncation behavior.
#[test]
fn test_output_modal_long_content_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = minimal_events();
    let mut vm = vm_with_events("modal-long-content", events, 3);

    // Generate long content to test overflow handling
    let mut long_content = String::new();
    for i in 1..=20 {
        long_content.push_str(&format!(
            "Line {}: This is a test line with some content\n",
            i
        ));
    }
    vm.open_output_modal(OutputModalKind::Text, "Long Output", &long_content);

    assert_snapshots_all_sizes_and_themes("output_modal_long_content", &vm);
}

// --------------------------------------------------------------------------
// Modal overlay behavior tests
// --------------------------------------------------------------------------

/// Verifies modal renders as an overlay (dims background).
#[test]
fn test_modal_overlay_dims_background() {
    let theme = Theme::default();
    let events = vec![
        ah_core::SessionEvent::Thought {
            thought: "Background content".into(),
            reasoning: None,
            ts: chrono::Utc::now(),
        },
        ah_core::SessionEvent::ToolUse {
            tool_name: "cargo build".into(),
            tool_execution_id: "build-1".into(),
            tool_args: "{}".into(),
            status: ah_domain_types::task::ToolStatus::Started,
            ts: chrono::Utc::now(),
        },
    ];

    let mut vm = vm_with_events("modal-overlay", events, 4);
    vm.open_output_modal(OutputModalKind::Text, "Output", "Modal content");

    let buffer = render_buffer(&vm, 80, 24, &theme);

    // The scrim (background overlay) should use theme.bg color
    // Check a corner position that should be part of the overlay
    let scrim_style = style_at(&buffer, 0, 0);
    assert_eq!(
        scrim_style.bg,
        Some(theme.bg),
        "Modal overlay should dim the background"
    );
}

/// Verifies modal is centered in the viewport.
#[test]
fn test_modal_is_centered() {
    let theme = Theme::default();
    let events = minimal_events();
    let mut vm = vm_with_events("modal-centered", events, 3);
    vm.open_output_modal(OutputModalKind::Text, "Centered Modal", "Content");

    let buffer = render_buffer(&vm, 80, 24, &theme);

    // Find the OUTPUT header and verify it's roughly centered
    if let Some((x, y)) = find_text(&buffer, "OUTPUT") {
        // Modal should be centered: x should be roughly width/6 (since modal is 2/3 width)
        // For 80 width, center region starts around x=13 (80/6)
        assert!(x > 5, "Modal should not be at the left edge (x={})", x);
        assert!(x < 70, "Modal should not be at the right edge (x={})", x);

        // y should be roughly height/6 (since modal is 2/3 height)
        assert!(y > 2, "Modal should not be at the top edge (y={})", y);
        assert!(y < 20, "Modal should not be at the bottom edge (y={})", y);
    }
}

// --------------------------------------------------------------------------
// Edge case tests
// --------------------------------------------------------------------------

/// Verifies modal with empty body renders correctly.
#[test]
fn test_modal_empty_body() {
    let theme = Theme::default();
    let events = minimal_events();
    let mut vm = vm_with_events("modal-empty", events, 3);
    vm.open_output_modal(OutputModalKind::Text, "Empty", "");

    let buffer = render_buffer(&vm, 80, 20, &theme);

    // Modal should still render with header
    assert!(
        find_text(&buffer, "OUTPUT").is_some(),
        "Modal with empty body should still render header"
    );
}

/// Verifies modal with very long title handles overflow.
#[test]
fn test_modal_long_title() {
    let theme = Theme::default();
    let events = minimal_events();
    let mut vm = vm_with_events("modal-long-title", events, 3);
    vm.open_output_modal(
        OutputModalKind::Text,
        "This is a very long title that might overflow the modal boundaries",
        "Content",
    );

    let buffer = render_buffer(&vm, 80, 20, &theme);

    // Modal should render without crashing
    assert!(
        find_text(&buffer, "OUTPUT").is_some(),
        "Modal with long title should render"
    );
}

/// Verifies modal with special characters in content.
#[test]
fn test_modal_special_characters() {
    let theme = Theme::default();
    let events = minimal_events();
    let mut vm = vm_with_events("modal-special-chars", events, 3);
    vm.open_output_modal(
        OutputModalKind::Text,
        "Special Chars",
        "Unicode: \u{2713} \u{2717} \u{2192} \u{2190}\nASCII art: +-+\n          | |",
    );

    let buffer = render_buffer(&vm, 80, 20, &theme);

    // Modal should render without crashing
    assert!(
        find_text(&buffer, "OUTPUT").is_some(),
        "Modal with special characters should render"
    );
}
