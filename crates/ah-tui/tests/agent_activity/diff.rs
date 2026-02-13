// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Diff rendering tests with semantic colors and hunk header styling.
//!
//! This module verifies that diff content in FileEdit events renders with
//! correct semantic coloring:
//! - Added lines (+): `theme.accent` foreground (green)
//! - Removed lines (-): `theme.error` foreground (red)
//! - Hunk headers (@@): `theme.muted` foreground
//! - Header summary: "+N" in accent, "-N" in error
//!
//! See M5 in `specs/Public/Agent-Activity-TUI-Tests.status.org`.
//!
//! ## Reference Implementation
//!
//! The Python mockup (`scripts/tui_mockup.py:335-781`) defines the expected
//! diff rendering behavior. Key excerpts:
//! - Lines 490-500: diff_summary with `+N` in accent, `-N` in error
//! - Lines 365-366: `c_accent = "accent"`, `c_error = "error"` for diff coloring

use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, style::Style};

// --------------------------------------------------------------------------
// Test support utilities (following patterns from hero_card.rs and pipeline.rs)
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

/// Find the top-left coordinate of the first occurrence of `needle` in the buffer.
///
/// Returns the (x, y) position where the needle starts in the buffer.
/// Note: The buffer uses character (column) positions, but String::find returns
/// byte indices. This function converts byte indices to character indices to
/// correctly identify the buffer column.
fn find_text(buffer: &Buffer, needle: &str) -> Option<(u16, u16)> {
    for y in 0..buffer.area().height {
        let mut line = String::with_capacity(buffer.area().width as usize);
        for x in 0..buffer.area().width {
            let symbol = buffer.cell((x, y)).unwrap().symbol();
            line.push(symbol.chars().next().unwrap_or(' '));
        }
        if let Some(byte_idx) = line.find(needle) {
            // Convert byte index to character index for buffer coordinates
            // This is necessary because Unicode characters like box-drawing
            // characters (e.g., │) take multiple bytes but one column.
            let char_idx = line[..byte_idx].chars().count();
            return Some((char_idx as u16, y));
        }
    }
    None
}

/// Convenience to fetch the style of a cell (used for color assertions).
fn style_at(buffer: &Buffer, x: u16, y: u16) -> Style {
    buffer.cell((x, y)).unwrap().style()
}

// --------------------------------------------------------------------------
// Unit tests for diff line semantic colors
// --------------------------------------------------------------------------

/// Verifies added lines (+) use accent color, removed lines (-) use error color.
///
/// This is the core test for diff semantic coloring. It creates a FileEdit event
/// with a description containing both added and removed lines, then asserts that:
/// - Lines starting with `+` are rendered with `theme.accent` foreground
/// - Lines starting with `-` are rendered with `theme.error` foreground
///
/// Reference: `scripts/tui_mockup.py:365-366` defines `c_accent` and `c_error`.
#[test]
fn test_diff_line_semantic_colors() {
    let theme = Theme::default();

    // Create a FileEdit event with diff content containing added and removed lines
    let events = vec![ah_core::SessionEvent::FileEdit {
        file_path: "src/main.rs".into(),
        lines_added: 3,
        lines_removed: 1,
        description: Some("+ added line\n- removed line".into()),
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("diff-semantic-colors", events, 5);
    let buffer = render_buffer(&vm, 80, 20, &theme);

    // Find and verify the added line uses accent color
    let (ax, ay) = find_text(&buffer, "+ added").expect("added line should be visible");
    let add_style = style_at(&buffer, ax, ay);
    assert_eq!(
        add_style.fg,
        Some(theme.accent),
        "added lines (+) should use accent color (green)"
    );

    // Find and verify the removed line uses error color
    let (dx, dy) = find_text(&buffer, "- removed").expect("removed line should be visible");
    let del_style = style_at(&buffer, dx, dy);
    assert_eq!(
        del_style.fg,
        Some(theme.error),
        "removed lines (-) should use error color (red)"
    );
}

/// Verifies hunk headers (@@) use muted color.
///
/// Unified diff format includes hunk headers like:
/// `@@ -1,5 +1,7 @@`
///
/// These should be styled with `theme.muted` to visually distinguish them
/// from actual content changes.
///
/// Reference: `scripts/tui_mockup.py:441` shows muted color for separators.
#[test]
fn test_diff_hunk_header_muted() {
    let theme = Theme::default();

    // Create a FileEdit event with a hunk header in the description
    let events = vec![ah_core::SessionEvent::FileEdit {
        file_path: "src/lib.rs".into(),
        lines_added: 2,
        lines_removed: 1,
        description: Some("@@ -10,3 +10,4 @@\n context line\n+ added line\n- removed line".into()),
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("diff-hunk-header", events, 5);
    let buffer = render_buffer(&vm, 80, 20, &theme);

    // Find and verify the hunk header uses muted color
    let (hx, hy) = find_text(&buffer, "@@").expect("hunk header should be visible");
    let hunk_style = style_at(&buffer, hx, hy);
    assert_eq!(
        hunk_style.fg,
        Some(theme.muted),
        "hunk headers (@@) should use muted color"
    );
}

/// Verifies the diff summary header uses semantic colors for counts.
///
/// The summary line shows the filename and change counts:
/// `src/main.rs +3 -1`
///
/// The "+N" portion should use accent color (green) and the "-N" portion
/// should use error color (red), matching the diff line coloring.
///
/// Reference: `scripts/tui_mockup.py:494-500` shows summary with semantic colors.
#[test]
fn test_diff_summary_header_colors() {
    let theme = Theme::default();

    // Create a FileEdit event to verify header summary colors
    let events = vec![ah_core::SessionEvent::FileEdit {
        file_path: "src/config.rs".into(),
        lines_added: 5,
        lines_removed: 2,
        description: Some("+ new config option".into()),
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("diff-summary-header", events, 5);
    let buffer = render_buffer(&vm, 80, 20, &theme);

    // Find the "+5" in the summary and verify it uses accent color
    let (plus_x, plus_y) = find_text(&buffer, "+5").expect("+5 should be visible in summary");
    let plus_style = style_at(&buffer, plus_x, plus_y);
    assert_eq!(
        plus_style.fg,
        Some(theme.accent),
        "+N in summary should use accent color (green)"
    );

    // Find the "-2" in the summary and verify it uses error color
    let (minus_x, minus_y) = find_text(&buffer, "-2").expect("-2 should be visible in summary");
    let minus_style = style_at(&buffer, minus_x, minus_y);
    assert_eq!(
        minus_style.fg,
        Some(theme.error),
        "-N in summary should use error color (red)"
    );
}

/// Verifies context lines (no + or -) use default text color.
///
/// In unified diff format, lines without a prefix are context lines
/// showing unchanged content around the changes. These should use
/// the default text color, not accent or error.
#[test]
fn test_diff_context_lines_default_color() {
    let theme = Theme::default();

    // Create a FileEdit event with context lines in the description
    let events = vec![ah_core::SessionEvent::FileEdit {
        file_path: "src/utils.rs".into(),
        lines_added: 1,
        lines_removed: 0,
        description: Some(" context before\n+ added line\n context after".into()),
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("diff-context-lines", events, 5);
    let buffer = render_buffer(&vm, 80, 20, &theme);

    // Find context line and verify it uses default text color (no special styling)
    let (cx, cy) = find_text(&buffer, "context before").expect("context line should be visible");
    let context_style = style_at(&buffer, cx, cy);

    // Context lines should not have the accent or error color
    assert_ne!(
        context_style.fg,
        Some(theme.accent),
        "context lines should not use accent color"
    );
    assert_ne!(
        context_style.fg,
        Some(theme.error),
        "context lines should not use error color"
    );
}

/// Verifies diff rendering works correctly with the high contrast theme.
///
/// The high contrast theme uses different RGB values for accent and error,
/// so this test ensures the semantic coloring is theme-aware.
#[test]
fn test_diff_colors_high_contrast_theme() {
    let theme = Theme::high_contrast();

    let events = vec![ah_core::SessionEvent::FileEdit {
        file_path: "src/main.rs".into(),
        lines_added: 2,
        lines_removed: 1,
        description: Some("+ added\n- removed".into()),
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("diff-high-contrast", events, 5);
    let buffer = render_buffer(&vm, 80, 20, &theme);

    // Verify added line uses high contrast theme's accent
    let (ax, ay) = find_text(&buffer, "+ added").expect("added line visible");
    let add_style = style_at(&buffer, ax, ay);
    assert_eq!(
        add_style.fg,
        Some(theme.accent),
        "added lines should use high contrast accent color"
    );

    // Verify removed line uses high contrast theme's error
    let (dx, dy) = find_text(&buffer, "- removed").expect("removed line visible");
    let del_style = style_at(&buffer, dx, dy);
    assert_eq!(
        del_style.fg,
        Some(theme.error),
        "removed lines should use high contrast error color"
    );
}

// --------------------------------------------------------------------------
// Snapshot tests for diff rendering across themes and viewport sizes
// --------------------------------------------------------------------------

/// Snapshot test: Basic diff with added and removed lines.
///
/// Captures the visual appearance of a simple diff with one added and
/// one removed line across all theme/viewport combinations.
#[test]
fn test_diff_basic_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = vec![ah_core::SessionEvent::FileEdit {
        file_path: "src/main.rs".into(),
        lines_added: 3,
        lines_removed: 1,
        description: Some("+ added line 1\n+ added line 2\n+ added line 3\n- removed line".into()),
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("diff-basic", events, 6);

    assert_snapshots_all_sizes_and_themes("diff_basic", &vm);
}

/// Snapshot test: Diff with hunk headers.
///
/// Captures the visual appearance of a diff containing hunk headers
/// (@@ lines) which should be styled with muted color.
#[test]
fn test_diff_with_hunk_headers_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = vec![ah_core::SessionEvent::FileEdit {
        file_path: "src/lib.rs".into(),
        lines_added: 4,
        lines_removed: 2,
        description: Some(
            "@@ -10,5 +10,7 @@\n context\n+ new line 1\n+ new line 2\n- old line 1\n- old line 2\n context end"
                .into(),
        ),
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("diff-hunk-headers", events, 8);

    assert_snapshots_all_sizes_and_themes("diff_with_hunk_headers", &vm);
}

/// Snapshot test: Large diff with many changes.
///
/// Captures the visual appearance of a larger diff to verify
/// scrolling and truncation behavior.
#[test]
fn test_diff_large_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let mut diff_content = String::new();
    diff_content.push_str("@@ -1,10 +1,15 @@\n");
    for i in 0..5 {
        diff_content.push_str(&format!("+ added line {}\n", i + 1));
    }
    for i in 0..3 {
        diff_content.push_str(&format!("- removed line {}\n", i + 1));
    }
    diff_content.push_str(" context line\n");
    diff_content.push_str("+ final addition\n");

    let events = vec![ah_core::SessionEvent::FileEdit {
        file_path: "src/complex_module.rs".into(),
        lines_added: 6,
        lines_removed: 3,
        description: Some(diff_content),
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("diff-large", events, 10);

    assert_snapshots_all_sizes_and_themes("diff_large", &vm);
}

/// Snapshot test: Multiple file edits in sequence.
///
/// Captures the visual appearance when multiple FileEdit events
/// are displayed, showing diff rendering in a timeline context.
#[test]
fn test_diff_multiple_files_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = vec![
        ah_core::SessionEvent::FileEdit {
            file_path: "src/main.rs".into(),
            lines_added: 2,
            lines_removed: 1,
            description: Some("+ use crate::new_module;\n- use crate::old_module;".into()),
            ts: chrono::Utc::now(),
        },
        ah_core::SessionEvent::FileEdit {
            file_path: "src/lib.rs".into(),
            lines_added: 5,
            lines_removed: 0,
            description: Some("+ pub mod new_module;\n+ \n+ impl NewFeature {\n+     pub fn new() -> Self {\n+         Self {}".into()),
            ts: chrono::Utc::now(),
        },
        ah_core::SessionEvent::FileEdit {
            file_path: "Cargo.toml".into(),
            lines_added: 1,
            lines_removed: 0,
            description: Some("+ serde = \"1.0\"".into()),
            ts: chrono::Utc::now(),
        },
    ];

    let vm = vm_with_events("diff-multiple-files", events, 12);

    assert_snapshots_all_sizes_and_themes("diff_multiple_files", &vm);
}
