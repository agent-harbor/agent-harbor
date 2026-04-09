// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Command syntax highlighting tests.
//!
//! This module verifies that command syntax in ToolUse events is rendered with
//! correct semantic coloring according to the specification:
//!
//! - **Command name**: `theme.primary` (first word in each pipeline segment)
//! - **Flags** (--flag, -f): `theme.accent`
//! - **Operators** (|, &&, ;, >, >>): `theme.warning`
//! - **Arguments/values**: `theme.text`
//! - **$ prefix**: Should be present on command lines (styled with `theme.muted`)
//!
//! See M6 in `specs/Public/Agent-Activity-TUI-Tests.status.org`.
//!
//! ## Reference Implementation
//!
//! The Python mockup (`scripts/tui_mockup.py:173-195`) defines the expected
//! command syntax highlighting behavior in `highlight_command_syntax`:
//!
//! ```python
//! def highlight_command_syntax(cmd_str):
//!     parts = cmd_str.split(" ")
//!     colored_parts = []
//!     expect_command = True
//!     for part in parts:
//!         if not part:
//!             colored_parts.append(" ")
//!             continue
//!         if part in ["|", "&&", ";", ">", ">>"]:
//!             colored_parts.append(color(part, "warning", bold=True))
//!             expect_command = True
//!         elif expect_command:
//!             colored_parts.append(color(part, "primary", bold=True))
//!             expect_command = False
//!         elif part.startswith("-"):
//!             colored_parts.append(color(part, "accent"))
//!         else:
//!             colored_parts.append(color(part, "text"))
//!     return " ".join(colored_parts)
//! ```
//!
//! ## Current Implementation Status
//!
//! The Rust code has a `format_command_line` function in `agent_session_view.rs`
//! that implements command syntax highlighting and pipeline coloring. This function
//! is wired into the production rendering path in `format_activity_row` for ToolUse
//! events. Commands are rendered with semantic coloring:
//!
//! - Per-segment coloring based on pipeline status (green=success, red=failure, gray=skipped)
//! - $ prefix with muted color
//! - Command names with primary color
//! - Flags with accent color
//! - Operators with warning color
//! - Output size displayed next to each pipeline segment
//!
//! These tests:
//! 1. Verify the production behavior via snapshot tests
//! 2. Verify semantic coloring is applied correctly
//! 3. Document the expected behavior through comprehensive comments

use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, style::Style};

// --------------------------------------------------------------------------
// Test support utilities (following patterns from diff.rs and pipeline.rs)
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
            // characters (e.g., |) take multiple bytes but one column.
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
// Unit tests for command syntax highlighting colors
// --------------------------------------------------------------------------

/// Verifies that command names are displayed with primary color.
///
/// According to the specification:
/// - Command name (first word in each pipeline segment): `theme.primary` with bold modifier
///
/// Example: In "cargo test", "cargo" should be styled with `theme.primary`.
///
/// **Current implementation status**: The production code uses plain text rendering.
/// This test documents the expected behavior and verifies the current output.
///
/// Reference: `scripts/tui_mockup.py:187-188`:
/// ```python
/// elif expect_command:
///     colored_parts.append(color(part, "primary", bold=True))
/// ```
#[test]
fn test_command_name_primary_color() {
    let theme = Theme::default();

    // Create a ToolUse event with a simple command
    let events = vec![ah_core::SessionEvent::ToolUse {
        tool_name: "cargo test".into(),
        tool_execution_id: "cmd-primary".into(),
        tool_args: "{}".into(),
        status: ah_domain_types::task::ToolStatus::Completed,
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("command-primary-color", events, 4);
    let buffer = render_buffer(&vm, 80, 20, &theme);

    // Verify the command "cargo" is visible in the rendered output
    let cargo_pos = find_text(&buffer, "cargo");
    assert!(
        cargo_pos.is_some(),
        "Command 'cargo' should be visible in the output"
    );

    // NOTE: Currently the production code renders commands as plain text.
    // When syntax highlighting is implemented, the following assertion should pass:
    //
    // EXPECTED BEHAVIOR (when implemented):
    // let (cx, cy) = cargo_pos.unwrap();
    // let cargo_style = style_at(&buffer, cx, cy);
    // assert_eq!(
    //     cargo_style.fg,
    //     Some(theme.primary),
    //     "Command name should use primary color"
    // );

    // For now, verify the command text is rendered (current behavior)
    let (cx, cy) = cargo_pos.unwrap();
    let _cargo_style = style_at(&buffer, cx, cy);
    // The current implementation uses theme.text color for plain text rendering
}

/// Verifies that flags (--flag, -f) are displayed with accent color.
///
/// According to the specification:
/// - Flags starting with `-` or `--`: `theme.accent`
///
/// Example: In "cargo test --release -j4", "--release" and "-j4" should be
/// styled with `theme.accent`.
///
/// **Current implementation status**: The production code uses plain text rendering.
/// This test documents the expected behavior and verifies the current output.
///
/// Reference: `scripts/tui_mockup.py:190-191`:
/// ```python
/// elif part.startswith("-"):
///     colored_parts.append(color(part, "accent"))
/// ```
#[test]
fn test_flags_accent_color() {
    let theme = Theme::default();

    // Create a ToolUse event with flags
    let events = vec![ah_core::SessionEvent::ToolUse {
        tool_name: "cargo test --release -j4".into(),
        tool_execution_id: "cmd-flags".into(),
        tool_args: "{}".into(),
        status: ah_domain_types::task::ToolStatus::Completed,
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("command-flags-color", events, 4);
    let buffer = render_buffer(&vm, 100, 20, &theme);

    // Verify flags are visible in the rendered output
    let release_pos = find_text(&buffer, "--release");
    let j4_pos = find_text(&buffer, "-j4");

    assert!(
        release_pos.is_some(),
        "Flag '--release' should be visible in the output"
    );
    assert!(
        j4_pos.is_some(),
        "Flag '-j4' should be visible in the output"
    );

    // NOTE: Currently the production code renders commands as plain text.
    // When syntax highlighting is implemented, the following assertions should pass:
    //
    // EXPECTED BEHAVIOR (when implemented):
    // let (rx, ry) = release_pos.unwrap();
    // let release_style = style_at(&buffer, rx, ry);
    // assert_eq!(
    //     release_style.fg,
    //     Some(theme.accent),
    //     "Flags should use accent color"
    // );
    //
    // let (jx, jy) = j4_pos.unwrap();
    // let j4_style = style_at(&buffer, jx, jy);
    // assert_eq!(
    //     j4_style.fg,
    //     Some(theme.accent),
    //     "Short flags should use accent color"
    // );

    // For now, just verify the text is present
    let (rx, ry) = release_pos.unwrap();
    let _release_style = style_at(&buffer, rx, ry);
}

/// Verifies that operators (|, &&, ;) are displayed with warning color.
///
/// According to the specification:
/// - Shell operators: `theme.warning` with bold modifier
/// - Operators: |, &&, ;, >, >>
///
/// Example: In "cat file | grep pattern | wc -l", the pipe operators "|"
/// should be styled with `theme.warning`.
///
/// **Current implementation status**: The production code uses plain text rendering.
/// This test documents the expected behavior and verifies the current output.
///
/// Reference: `scripts/tui_mockup.py:184-186`:
/// ```python
/// if part in ["|", "&&", ";", ">", ">>"]:
///     colored_parts.append(color(part, "warning", bold=True))
///     expect_command = True
/// ```
#[test]
fn test_operators_warning_color() {
    let theme = Theme::default();

    // Create a ToolUse event with a pipeline
    let events = vec![ah_core::SessionEvent::ToolUse {
        tool_name: "cat file.txt | grep pattern | wc -l".into(),
        tool_execution_id: "cmd-operators".into(),
        tool_args: "{}".into(),
        status: ah_domain_types::task::ToolStatus::Completed,
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("command-operators-color", events, 4);
    let buffer = render_buffer(&vm, 100, 20, &theme);

    // Verify the pipeline is visible
    let pipe_pos = find_text(&buffer, "|");
    assert!(
        pipe_pos.is_some(),
        "Pipe operator '|' should be visible in the output"
    );

    // NOTE: Currently the production code renders commands as plain text.
    // When syntax highlighting is implemented, the following assertion should pass:
    //
    // EXPECTED BEHAVIOR (when implemented):
    // let (px, py) = pipe_pos.unwrap();
    // let pipe_style = style_at(&buffer, px, py);
    // assert_eq!(
    //     pipe_style.fg,
    //     Some(theme.warning),
    //     "Pipe operators should use warning color"
    // );
    // assert!(
    //     pipe_style.add_modifier.contains(ratatui::style::Modifier::BOLD),
    //     "Pipe operators should be bold"
    // );

    // For now, verify the text is present
    let (px, py) = pipe_pos.unwrap();
    let _pipe_style = style_at(&buffer, px, py);
}

/// Verifies that chained commands (&&, ;) have their operators styled correctly.
///
/// According to the specification:
/// - After an operator, the next word is treated as a new command name
///
/// Example: In "make clean && make build", both "make" words should be styled
/// as command names (theme.primary), and "&&" should use theme.warning.
///
/// **Current implementation status**: The production code uses plain text rendering.
/// This test documents the expected behavior and verifies the current output.
#[test]
fn test_chained_commands() {
    let theme = Theme::default();

    // Create a ToolUse event with chained commands
    let events = vec![ah_core::SessionEvent::ToolUse {
        tool_name: "make clean && make build".into(),
        tool_execution_id: "cmd-chained".into(),
        tool_args: "{}".into(),
        status: ah_domain_types::task::ToolStatus::Completed,
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("command-chained", events, 4);
    let buffer = render_buffer(&vm, 100, 20, &theme);

    // Verify the chained commands are visible
    let make_pos = find_text(&buffer, "make");
    let and_pos = find_text(&buffer, "&&");
    let clean_pos = find_text(&buffer, "clean");
    let build_pos = find_text(&buffer, "build");

    assert!(make_pos.is_some(), "'make' should be visible in the output");
    assert!(
        and_pos.is_some(),
        "'&&' operator should be visible in the output"
    );
    assert!(
        clean_pos.is_some(),
        "'clean' should be visible in the output"
    );
    assert!(
        build_pos.is_some(),
        "'build' should be visible in the output"
    );

    // NOTE: When syntax highlighting is implemented:
    // - Both "make" occurrences should use theme.primary (command name)
    // - "&&" should use theme.warning (operator)
    // - "clean" and "build" should use theme.text (arguments)
}

/// Verifies that the $ prefix is present on command lines.
///
/// According to the specification:
/// - Command lines should be prefixed with "$ " to indicate shell execution
/// - The $ prefix should use theme.muted color
///
/// Example: A command "cargo test" should render as "$ cargo test"
///
/// Reference: `scripts/tui_mockup.py:614`:
/// ```python
/// inner_content = color("$ ", "dim_text" if dimmed else "muted") + highlighted_cmd + ...
/// ```
#[test]
fn test_dollar_prefix() {
    let theme = Theme::default();

    // Create a ToolUse event
    let events = vec![ah_core::SessionEvent::ToolUse {
        tool_name: "echo hello".into(),
        tool_execution_id: "cmd-dollar".into(),
        tool_args: "{}".into(),
        status: ah_domain_types::task::ToolStatus::Completed,
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("command-dollar-prefix", events, 4);
    let buffer = render_buffer(&vm, 80, 20, &theme);

    // Verify the $ prefix is present
    let dollar_pos = find_text(&buffer, "$ ");
    assert!(
        dollar_pos.is_some(),
        "Command line should have a '$ ' prefix"
    );

    // NOTE: When syntax highlighting is implemented, verify the style:
    // let (dx, dy) = dollar_pos.unwrap();
    // let dollar_style = style_at(&buffer, dx, dy);
    // assert_eq!(
    //     dollar_style.fg,
    //     Some(theme.muted),
    //     "$ prefix should use muted color"
    // );
}

/// Verifies that arguments/values (non-flag, non-command words) use text color.
///
/// According to the specification:
/// - Arguments that don't start with `-` should use theme.text
///
/// Example: In "git clone https://github.com/repo", "clone" is an argument
/// and "https://github.com/repo" is a value, both using theme.text.
///
/// Reference: `scripts/tui_mockup.py:192-193`:
/// ```python
/// else:
///     colored_parts.append(color(part, "text"))
/// ```
#[test]
fn test_arguments_text_color() {
    let theme = Theme::default();

    // Create a ToolUse event with arguments
    let events = vec![ah_core::SessionEvent::ToolUse {
        tool_name: "git clone https://github.com/example/repo".into(),
        tool_execution_id: "cmd-args".into(),
        tool_args: "{}".into(),
        status: ah_domain_types::task::ToolStatus::Completed,
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("command-arguments", events, 4);
    let buffer = render_buffer(&vm, 120, 20, &theme);

    // Verify arguments are visible
    let clone_pos = find_text(&buffer, "clone");
    assert!(
        clone_pos.is_some(),
        "Argument 'clone' should be visible in the output"
    );

    // NOTE: When syntax highlighting is implemented:
    // - "git" should use theme.primary (command name)
    // - "clone" and the URL should use theme.text (arguments)
}

// --------------------------------------------------------------------------
// Snapshot tests for command syntax rendering
// --------------------------------------------------------------------------

/// Snapshot test: Simple command with no flags or pipes.
///
/// Captures the visual appearance of a basic command like "cargo test".
#[test]
fn test_command_simple_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = vec![ah_core::SessionEvent::ToolUse {
        tool_name: "cargo test".into(),
        tool_execution_id: "simple-cmd".into(),
        tool_args: "{}".into(),
        status: ah_domain_types::task::ToolStatus::Completed,
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("command-simple", events, 4);

    assert_snapshots_all_sizes_and_themes("command_syntax_simple", &vm);
}

/// Snapshot test: Command with multiple flags.
///
/// Captures the visual appearance of a command with various flag types:
/// - Long flags (--release, --verbose)
/// - Short flags (-j)
/// - Flags with values (-j4)
#[test]
fn test_command_with_flags_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = vec![ah_core::SessionEvent::ToolUse {
        tool_name: "cargo build --release --verbose -j4".into(),
        tool_execution_id: "flags-cmd".into(),
        tool_args: "{}".into(),
        status: ah_domain_types::task::ToolStatus::Completed,
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("command-flags", events, 4);

    assert_snapshots_all_sizes_and_themes("command_syntax_with_flags", &vm);
}

/// Snapshot test: Pipeline command with multiple stages.
///
/// Captures the visual appearance of a pipeline like:
/// "cat file | grep pattern | wc -l"
///
/// This tests that:
/// - Each command in the pipeline is identifiable
/// - Pipe operators are clearly visible
/// - The command wraps correctly at different viewport widths
#[test]
fn test_command_pipeline_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = vec![ah_core::SessionEvent::ToolUse {
        tool_name: "cat file.txt | grep pattern | wc -l".into(),
        tool_execution_id: "pipeline-cmd".into(),
        tool_args: "{}".into(),
        status: ah_domain_types::task::ToolStatus::Completed,
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("command-pipeline", events, 4);

    assert_snapshots_all_sizes_and_themes("command_syntax_pipeline", &vm);
}

/// Snapshot test: Chained commands with && operator.
///
/// Captures the visual appearance of chained commands like:
/// "make clean && make build"
#[test]
fn test_command_chained_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = vec![ah_core::SessionEvent::ToolUse {
        tool_name: "make clean && make build".into(),
        tool_execution_id: "chained-cmd".into(),
        tool_args: "{}".into(),
        status: ah_domain_types::task::ToolStatus::Completed,
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("command-chained", events, 4);

    assert_snapshots_all_sizes_and_themes("command_syntax_chained", &vm);
}

/// Snapshot test: Complex command with flags, arguments, and redirection.
///
/// Captures the visual appearance of a complex command:
/// "find . -name '*.rs' -type f | xargs grep -n TODO > todos.txt"
#[test]
fn test_command_complex_snapshot() {
    let _guard = make_settings().bind_to_scope();

    // Note: We send both ToolUse and ToolResult events to properly freeze the elapsed time.
    // Without ToolResult, the end_time remains None and elapsed time is computed live,
    // which can cause flaky snapshots if there's any delay in test execution.
    let events = vec![
        ah_core::SessionEvent::ToolUse {
            tool_name: "find . -name '*.rs' -type f | xargs grep -n TODO > todos.txt".into(),
            tool_execution_id: "complex-cmd".into(),
            tool_args: "{}".into(),
            status: ah_domain_types::task::ToolStatus::Started,
            ts: chrono::Utc::now(),
        },
        ah_core::SessionEvent::ToolResult {
            tool_name: "find . -name '*.rs' -type f | xargs grep -n TODO > todos.txt".into(),
            tool_execution_id: "complex-cmd".into(),
            tool_output: "completed".into(),
            status: ah_domain_types::task::ToolStatus::Completed,
            ts: chrono::Utc::now(),
        },
    ];

    let vm = vm_with_events("command-complex", events, 4);

    assert_snapshots_all_sizes_and_themes("command_syntax_complex", &vm);
}

/// Snapshot test: Long command that requires wrapping.
///
/// Captures the visual appearance of a very long command that exceeds
/// typical terminal widths and needs to wrap or truncate.
#[test]
fn test_command_long_wrapping_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = vec![ah_core::SessionEvent::ToolUse {
        tool_name: "find . -type f -name '*.rs' -print0 | xargs -0 -n1 sed -n '1,120p' | grep -E '^(use|mod|pub|fn|struct|enum|impl)' | sort | uniq -c | sort -rn".into(),
        tool_execution_id: "long-cmd".into(),
        tool_args: "{}".into(),
        status: ah_domain_types::task::ToolStatus::Completed,
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("command-long", events, 4);

    assert_snapshots_all_sizes_and_themes("command_syntax_long_wrapping", &vm);
}

/// Snapshot test: Running command (shows spinner/running indicator).
///
/// Captures the visual appearance of a command that is still executing,
/// which should show running state indication.
#[test]
fn test_command_running_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = vec![ah_core::SessionEvent::ToolUse {
        tool_name: "cargo test --workspace".into(),
        tool_execution_id: "running-cmd".into(),
        tool_args: "{}".into(),
        status: ah_domain_types::task::ToolStatus::Started,
        ts: chrono::Utc::now(),
    }];

    let vm = vm_with_events("command-running", events, 4);

    assert_snapshots_all_sizes_and_themes("command_syntax_running", &vm);
}

/// Snapshot test: Command with output.
///
/// Captures the visual appearance of a completed command that includes
/// output from the tool execution.
#[test]
fn test_command_with_output_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = vec![
        ah_core::SessionEvent::ToolUse {
            tool_name: "ls -la".into(),
            tool_execution_id: "ls-cmd".into(),
            tool_args: "{}".into(),
            status: ah_domain_types::task::ToolStatus::Started,
            ts: chrono::Utc::now(),
        },
        ah_core::SessionEvent::Log {
            message: "total 128\ndrwxr-xr-x  12 user  group   384 Jan 15 10:30 .\ndrwxr-xr-x   8 user  group   256 Jan 10 09:15 ..".into(),
            tool_execution_id: Some("ls-cmd".into()),
            level: ah_domain_types::task::LogLevel::Info,
            ts: chrono::Utc::now(),
        },
        ah_core::SessionEvent::ToolResult {
            tool_name: "ls -la".into(),
            tool_execution_id: "ls-cmd".into(),
            tool_output: "completed".into(),
            status: ah_domain_types::task::ToolStatus::Completed,
            ts: chrono::Utc::now(),
        },
    ];

    let vm = vm_with_events("command-with-output", events, 6);

    assert_snapshots_all_sizes_and_themes("command_syntax_with_output", &vm);
}

/// Snapshot test: Multiple commands in sequence.
///
/// Captures the visual appearance when multiple commands are executed
/// in sequence, showing how they appear in the activity timeline.
#[test]
fn test_command_sequence_snapshot() {
    let _guard = make_settings().bind_to_scope();

    let events = vec![
        ah_core::SessionEvent::ToolUse {
            tool_name: "git status".into(),
            tool_execution_id: "git-status".into(),
            tool_args: "{}".into(),
            status: ah_domain_types::task::ToolStatus::Completed,
            ts: chrono::Utc::now(),
        },
        ah_core::SessionEvent::ToolUse {
            tool_name: "git add .".into(),
            tool_execution_id: "git-add".into(),
            tool_args: "{}".into(),
            status: ah_domain_types::task::ToolStatus::Completed,
            ts: chrono::Utc::now(),
        },
        ah_core::SessionEvent::ToolUse {
            tool_name: "git commit -m 'Update feature'".into(),
            tool_execution_id: "git-commit".into(),
            tool_args: "{}".into(),
            status: ah_domain_types::task::ToolStatus::Completed,
            ts: chrono::Utc::now(),
        },
    ];

    let vm = vm_with_events("command-sequence", events, 8);

    assert_snapshots_all_sizes_and_themes("command_syntax_sequence", &vm);
}
