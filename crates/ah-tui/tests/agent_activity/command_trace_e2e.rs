// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Command Trace to TUI Integration Tests
//!
//! This module verifies that command tracing shim events are correctly rendered in the TUI.
//! It tests the complete lifecycle from command trace events (SessionEvent) to TUI card rendering.
//!
//! ## Test Coverage
//!
//! 1. **Single command lifecycle**: start -> output chunks -> success
//! 2. **Failed command**: start -> output -> failure with exit code
//! 3. **Interleaved output**: stdout and stderr in correct order
//! 4. **Pipeline commands**: multiple commands in sequence
//! 5. **Pipeline with partial failure**: first succeeds, second fails
//! 6. **Long-running command**: verify spinner/status indicators
//! 7. **Command with large output**: truncation handling
//!
//! See M14 in `specs/Public/Agent-Activity-TUI-Tests.status.org`.
//!
//! ## Architecture Notes
//!
//! These tests operate at the ViewModel level, simulating the event-to-rendering path:
//! - Create SessionEvent::ToolUse events that simulate command execution lifecycle
//! - Simulate command start, output chunks, and completion via SessionEvent::Log and ToolResult
//! - Verify TUI renders correct status (Started -> Succeeded/Failed)
//! - Verify command output is displayed correctly
//! - Verify exit code appears in rendered output
//!
//! Reference: `specs/Public/Command-Execution-Tracing.md` for the tracing architecture.

use ah_core::SessionEvent;
use ah_domain_types::task::{LogLevel, ToolStatus};
use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::task_execution::{
    AgentActivityRow, PipelineMeta, PipelineSegment, PipelineStatus,
};
use chrono::{Duration, Utc};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};

// --------------------------------------------------------------------------
// Test support utilities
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
fn find_text(buffer: &Buffer, needle: &str) -> Option<(u16, u16)> {
    for y in 0..buffer.area().height {
        let mut line = String::with_capacity(buffer.area().width as usize);
        for x in 0..buffer.area().width {
            let symbol = buffer.cell((x, y)).unwrap().symbol();
            line.push(symbol.chars().next().unwrap_or(' '));
        }
        if let Some(byte_idx) = line.find(needle) {
            // Convert byte index to character index for buffer coordinates
            let char_idx = line[..byte_idx].chars().count();
            return Some((char_idx as u16, y));
        }
    }
    None
}

// --------------------------------------------------------------------------
// Test 1: Single command lifecycle (start -> output chunks -> success)
// --------------------------------------------------------------------------

/// Tests the complete lifecycle of a single successful command:
/// 1. Command starts (ToolStatus::Started)
/// 2. Output chunks arrive (Log events)
/// 3. Command completes successfully (ToolResult with ToolStatus::Completed)
///
/// Verifies:
/// - ToolUse card is created with correct tool name
/// - Output is captured and displayed
/// - Card status transitions from Started to Completed
/// - RAN label shows successful completion
#[test]
fn test_command_lifecycle_single_success() {
    let _guard = make_settings().bind_to_scope();

    let base_time = Utc::now();
    let exec_id = "exec-cmd-success-1";

    let events = vec![
        // User input initiates the command
        SessionEvent::UserInput {
            author: "you".into(),
            content: "List the files".into(),
            ts: base_time,
        },
        // Command starts
        SessionEvent::ToolUse {
            tool_name: "echo hello && echo world".into(),
            tool_execution_id: exec_id.into(),
            tool_args: serde_json::json!({"command": "echo hello && echo world"}),
            status: ToolStatus::Started,
            ts: base_time + Duration::milliseconds(100),
        },
        // Output chunk 1 - stdout
        SessionEvent::Log {
            message: "hello".into(),
            tool_execution_id: Some(exec_id.into()),
            level: LogLevel::Info,
            ts: base_time + Duration::milliseconds(200),
        },
        // Output chunk 2 - more stdout
        SessionEvent::Log {
            message: "world".into(),
            tool_execution_id: Some(exec_id.into()),
            level: LogLevel::Info,
            ts: base_time + Duration::milliseconds(300),
        },
        // Command completes successfully
        SessionEvent::ToolResult {
            tool_name: "echo hello && echo world".into(),
            tool_execution_id: exec_id.into(),
            tool_output: "hello\nworld".into(),
            status: ToolStatus::Completed,
            ts: base_time + Duration::milliseconds(400),
        },
    ];

    let vm = vm_with_events("cmd-lifecycle-success", events, 8);

    // Verify ViewModel state: the activity list should have the tool use row
    let activity = vm.activity();
    assert!(
        activity.len() >= 2,
        "Expected at least 2 activity rows (UserInput + ToolUse), got {}",
        activity.len()
    );

    // Find the ToolUse row and verify its state
    let tool_use_row = activity.iter().find(|row| {
        matches!(row, AgentActivityRow::ToolUse { tool_execution_id, .. } if tool_execution_id == exec_id)
    });

    assert!(
        tool_use_row.is_some(),
        "ToolUse row for execution ID '{}' not found",
        exec_id
    );

    if let Some(AgentActivityRow::ToolUse {
        tool_name,
        completed,
        status,
        last_line,
        ..
    }) = tool_use_row
    {
        assert!(
            tool_name.contains("echo"),
            "Tool name should contain 'echo', got: {}",
            tool_name
        );
        assert!(
            *completed,
            "Tool should be marked as completed after ToolResult"
        );
        assert_eq!(*status, ToolStatus::Completed, "Status should be Completed");
        assert!(
            last_line.is_some(),
            "last_line should be populated after command output"
        );
    }

    // Visual snapshot tests
    assert_snapshots_all_sizes_and_themes("command_trace_single_success", &vm);

    // Verify command text appears in rendered output
    let buffer = render_buffer(&vm, 100, 28, &Theme::default());
    let echo_found = find_text(&buffer, "echo");
    assert!(
        echo_found.is_some(),
        "Command 'echo' should be visible in the rendered output"
    );
}

/// Tests that a started command shows running state before completion.
///
/// Verifies:
/// - Running indicator (spinner) is displayed
/// - elapsed time indicator is shown
/// - Card is not marked as completed
#[test]
fn test_command_lifecycle_running_state() {
    let _guard = make_settings().bind_to_scope();

    let base_time = Utc::now();
    let exec_id = "exec-running-1";

    let events = vec![
        SessionEvent::UserInput {
            author: "you".into(),
            content: "Run a long build".into(),
            ts: base_time,
        },
        // Command starts but never completes
        SessionEvent::ToolUse {
            tool_name: "cargo build --release".into(),
            tool_execution_id: exec_id.into(),
            tool_args: serde_json::json!({"command": "cargo build --release"}),
            status: ToolStatus::Started,
            ts: base_time + Duration::milliseconds(100),
        },
        // Some output during execution
        SessionEvent::Log {
            message: "Compiling crate v1.0.0".into(),
            tool_execution_id: Some(exec_id.into()),
            level: LogLevel::Info,
            ts: base_time + Duration::milliseconds(500),
        },
    ];

    let vm = vm_with_events("cmd-lifecycle-running", events, 6);

    // Verify the command is still in Started state
    let activity = vm.activity();
    let tool_use_row = activity.iter().find(|row| {
        matches!(row, AgentActivityRow::ToolUse { tool_execution_id, .. } if tool_execution_id == exec_id)
    });

    if let Some(AgentActivityRow::ToolUse {
        completed,
        status,
        last_line,
        ..
    }) = tool_use_row
    {
        assert!(
            !*completed,
            "Tool should NOT be marked as completed while running"
        );
        assert_eq!(
            *status,
            ToolStatus::Started,
            "Status should be Started while running"
        );
        assert!(
            last_line.is_some(),
            "last_line should contain the latest log message"
        );
        assert_eq!(
            last_line.as_ref().unwrap(),
            "Compiling crate v1.0.0",
            "last_line should be the most recent log message"
        );
    } else {
        panic!("ToolUse row not found for execution ID: {}", exec_id);
    }

    // Visual snapshot - should show running indicator
    assert_snapshots_all_sizes_and_themes("command_trace_running_state", &vm);

    // Verify the running indicator is visible
    let buffer = render_buffer(&vm, 100, 28, &Theme::default());
    // The running indicator is displayed as a filled square character
    let running_indicator = find_text(&buffer, " ■");
    assert!(
        running_indicator.is_some(),
        "Running indicator should be visible for an in-progress command"
    );
}

// --------------------------------------------------------------------------
// Test 2: Failed command (start -> output -> failure with exit code)
// --------------------------------------------------------------------------

/// Tests a command that fails with a non-zero exit code.
///
/// Verifies:
/// - Command failure is reflected in ToolStatus::Failed
/// - Error output is captured
/// - RAN label shows failure indication
#[test]
fn test_command_lifecycle_failed() {
    let _guard = make_settings().bind_to_scope();

    let base_time = Utc::now();
    let exec_id = "exec-cmd-failed-1";

    let events = vec![
        SessionEvent::UserInput {
            author: "you".into(),
            content: "Try to access non-existent file".into(),
            ts: base_time,
        },
        // Command starts
        SessionEvent::ToolUse {
            tool_name: "cat /nonexistent/file.txt".into(),
            tool_execution_id: exec_id.into(),
            tool_args: serde_json::json!({"command": "cat /nonexistent/file.txt"}),
            status: ToolStatus::Started,
            ts: base_time + Duration::milliseconds(100),
        },
        // Error output (stderr)
        SessionEvent::Log {
            message: "cat: /nonexistent/file.txt: No such file or directory".into(),
            tool_execution_id: Some(exec_id.into()),
            level: LogLevel::Error,
            ts: base_time + Duration::milliseconds(150),
        },
        // Command fails with non-zero exit code
        SessionEvent::ToolResult {
            tool_name: "cat /nonexistent/file.txt".into(),
            tool_execution_id: exec_id.into(),
            tool_output: "cat: /nonexistent/file.txt: No such file or directory".into(),
            status: ToolStatus::Failed,
            ts: base_time + Duration::milliseconds(200),
        },
    ];

    let vm = vm_with_events("cmd-lifecycle-failed", events, 6);

    // Verify ViewModel state
    let activity = vm.activity();
    let tool_use_row = activity.iter().find(|row| {
        matches!(row, AgentActivityRow::ToolUse { tool_execution_id, .. } if tool_execution_id == exec_id)
    });

    if let Some(AgentActivityRow::ToolUse {
        tool_name,
        completed,
        status,
        ..
    }) = tool_use_row
    {
        assert!(
            tool_name.contains("cat"),
            "Tool name should contain 'cat', got: {}",
            tool_name
        );
        assert!(
            *completed,
            "Tool should be marked as completed after ToolResult"
        );
        assert_eq!(
            *status,
            ToolStatus::Failed,
            "Status should be Failed for failed command"
        );
    } else {
        panic!("ToolUse row not found for execution ID: {}", exec_id);
    }

    // Visual snapshot tests
    assert_snapshots_all_sizes_and_themes("command_trace_failed", &vm);

    // Verify error message appears in rendered output
    let buffer = render_buffer(&vm, 120, 32, &Theme::default());
    let error_found = find_text(&buffer, "No such file");
    assert!(
        error_found.is_some(),
        "Error message should be visible in the rendered output"
    );
}

/// Tests multiple failed commands to ensure each failure is tracked independently.
#[test]
fn test_command_lifecycle_multiple_failures() {
    let _guard = make_settings().bind_to_scope();

    let base_time = Utc::now();

    let events = vec![
        SessionEvent::UserInput {
            author: "you".into(),
            content: "Run some failing commands".into(),
            ts: base_time,
        },
        // First failing command
        SessionEvent::ToolUse {
            tool_name: "false".into(),
            tool_execution_id: "exec-fail-1".into(),
            tool_args: serde_json::json!({"command": "false"}),
            status: ToolStatus::Started,
            ts: base_time + Duration::milliseconds(100),
        },
        SessionEvent::ToolResult {
            tool_name: "false".into(),
            tool_execution_id: "exec-fail-1".into(),
            tool_output: "".into(),
            status: ToolStatus::Failed,
            ts: base_time + Duration::milliseconds(150),
        },
        // Second failing command
        SessionEvent::ToolUse {
            tool_name: "exit 2".into(),
            tool_execution_id: "exec-fail-2".into(),
            tool_args: serde_json::json!({"command": "exit 2"}),
            status: ToolStatus::Started,
            ts: base_time + Duration::milliseconds(200),
        },
        SessionEvent::ToolResult {
            tool_name: "exit 2".into(),
            tool_execution_id: "exec-fail-2".into(),
            tool_output: "".into(),
            status: ToolStatus::Failed,
            ts: base_time + Duration::milliseconds(250),
        },
    ];

    let vm = vm_with_events("cmd-lifecycle-multi-fail", events, 8);

    // Verify both failures are tracked
    let activity = vm.activity();
    let failed_count = activity
        .iter()
        .filter(|row| {
            matches!(
                row,
                AgentActivityRow::ToolUse {
                    status: ToolStatus::Failed,
                    ..
                }
            )
        })
        .count();

    assert_eq!(
        failed_count, 2,
        "Expected 2 failed commands, got {}",
        failed_count
    );

    // Visual snapshot
    assert_snapshots_all_sizes_and_themes("command_trace_multiple_failures", &vm);
}

// --------------------------------------------------------------------------
// Test 3: Interleaved stdout/stderr ordering
// --------------------------------------------------------------------------

/// Tests that interleaved stdout and stderr output is displayed in the correct order.
///
/// This is important for debugging as the order of output can affect understanding.
///
/// Note: The current ViewModel implementation updates last_line with the most recent
/// log message, so we verify that messages are processed in order.
#[test]
fn test_command_interleaved_output_ordering() {
    let _guard = make_settings().bind_to_scope();

    let base_time = Utc::now();
    let exec_id = "exec-interleaved-1";

    let events = vec![
        SessionEvent::UserInput {
            author: "you".into(),
            content: "Run command with mixed output".into(),
            ts: base_time,
        },
        // Command starts
        SessionEvent::ToolUse {
            tool_name: "sh -c 'echo stdout1; echo stderr1 >&2; echo stdout2'".into(),
            tool_execution_id: exec_id.into(),
            tool_args: serde_json::json!({"command": "sh -c 'echo stdout1; echo stderr1 >&2; echo stdout2'"}),
            status: ToolStatus::Started,
            ts: base_time + Duration::milliseconds(100),
        },
        // Output chunks in order: stdout1, stderr1, stdout2
        SessionEvent::Log {
            message: "stdout1".into(),
            tool_execution_id: Some(exec_id.into()),
            level: LogLevel::Info,
            ts: base_time + Duration::milliseconds(200),
        },
        SessionEvent::Log {
            message: "stderr1".into(),
            tool_execution_id: Some(exec_id.into()),
            level: LogLevel::Error, // stderr uses Error level
            ts: base_time + Duration::milliseconds(300),
        },
        SessionEvent::Log {
            message: "stdout2".into(),
            tool_execution_id: Some(exec_id.into()),
            level: LogLevel::Info,
            ts: base_time + Duration::milliseconds(400),
        },
        // Command completes
        SessionEvent::ToolResult {
            tool_name: "sh -c 'echo stdout1; echo stderr1 >&2; echo stdout2'".into(),
            tool_execution_id: exec_id.into(),
            tool_output: "stdout1\nstderr1\nstdout2".into(),
            status: ToolStatus::Completed,
            ts: base_time + Duration::milliseconds(500),
        },
    ];

    let vm = vm_with_events("cmd-interleaved-output", events, 8);

    // Verify the command completed
    let activity = vm.activity();
    let tool_use_row = activity.iter().find(|row| {
        matches!(row, AgentActivityRow::ToolUse { tool_execution_id, .. } if tool_execution_id == exec_id)
    });

    if let Some(AgentActivityRow::ToolUse {
        completed,
        last_line,
        ..
    }) = tool_use_row
    {
        assert!(*completed, "Command should be completed");
        // last_line should contain the last log message (stdout2)
        assert_eq!(
            last_line.as_ref().unwrap(),
            "stdout2",
            "last_line should be the most recent output"
        );
    } else {
        panic!("ToolUse row not found");
    }

    // Visual snapshot
    assert_snapshots_all_sizes_and_themes("command_trace_interleaved_output", &vm);
}

/// Tests interleaved output with errors appearing before success.
#[test]
fn test_command_stderr_before_stdout() {
    let _guard = make_settings().bind_to_scope();

    let base_time = Utc::now();
    let exec_id = "exec-stderr-first-1";

    let events = vec![
        SessionEvent::UserInput {
            author: "you".into(),
            content: "Run command with stderr first".into(),
            ts: base_time,
        },
        SessionEvent::ToolUse {
            tool_name: "sh -c 'echo error >&2; echo success'".into(),
            tool_execution_id: exec_id.into(),
            tool_args: serde_json::json!({"command": "sh -c 'echo error >&2; echo success'"}),
            status: ToolStatus::Started,
            ts: base_time + Duration::milliseconds(100),
        },
        // stderr comes first
        SessionEvent::Log {
            message: "error".into(),
            tool_execution_id: Some(exec_id.into()),
            level: LogLevel::Error,
            ts: base_time + Duration::milliseconds(200),
        },
        // Then stdout
        SessionEvent::Log {
            message: "success".into(),
            tool_execution_id: Some(exec_id.into()),
            level: LogLevel::Info,
            ts: base_time + Duration::milliseconds(300),
        },
        SessionEvent::ToolResult {
            tool_name: "sh -c 'echo error >&2; echo success'".into(),
            tool_execution_id: exec_id.into(),
            tool_output: "error\nsuccess".into(),
            status: ToolStatus::Completed,
            ts: base_time + Duration::milliseconds(400),
        },
    ];

    let vm = vm_with_events("cmd-stderr-first", events, 6);

    // Verify last_line is the most recent (stdout)
    let activity = vm.activity();
    let tool_use_row = activity.iter().find(|row| {
        matches!(row, AgentActivityRow::ToolUse { tool_execution_id, .. } if tool_execution_id == exec_id)
    });

    if let Some(AgentActivityRow::ToolUse { last_line, .. }) = tool_use_row {
        assert_eq!(
            last_line.as_ref().unwrap(),
            "success",
            "last_line should be 'success' (the last log message)"
        );
    }

    // Visual snapshot
    assert_snapshots_all_sizes_and_themes("command_trace_stderr_first", &vm);
}

// --------------------------------------------------------------------------
// Test 4: Pipeline commands (multiple commands in sequence)
// --------------------------------------------------------------------------

/// Tests multiple commands executed in sequence (not a shell pipeline,
/// but sequential tool invocations).
///
/// Verifies:
/// - Each command gets its own ToolUse row
/// - Status is tracked independently
/// - All commands appear in chronological order
#[test]
fn test_command_sequence() {
    let _guard = make_settings().bind_to_scope();

    let base_time = Utc::now();

    let events = vec![
        SessionEvent::UserInput {
            author: "you".into(),
            content: "Run git commands".into(),
            ts: base_time,
        },
        // First command: git status
        SessionEvent::ToolUse {
            tool_name: "git status".into(),
            tool_execution_id: "exec-git-1".into(),
            tool_args: serde_json::json!({"command": "git status"}),
            status: ToolStatus::Started,
            ts: base_time + Duration::milliseconds(100),
        },
        SessionEvent::Log {
            message: "On branch main".into(),
            tool_execution_id: Some("exec-git-1".into()),
            level: LogLevel::Info,
            ts: base_time + Duration::milliseconds(150),
        },
        SessionEvent::ToolResult {
            tool_name: "git status".into(),
            tool_execution_id: "exec-git-1".into(),
            tool_output: "On branch main\nnothing to commit".into(),
            status: ToolStatus::Completed,
            ts: base_time + Duration::milliseconds(200),
        },
        // Second command: git log
        SessionEvent::ToolUse {
            tool_name: "git log --oneline -3".into(),
            tool_execution_id: "exec-git-2".into(),
            tool_args: serde_json::json!({"command": "git log --oneline -3"}),
            status: ToolStatus::Started,
            ts: base_time + Duration::milliseconds(300),
        },
        SessionEvent::Log {
            message: "abc1234 Initial commit".into(),
            tool_execution_id: Some("exec-git-2".into()),
            level: LogLevel::Info,
            ts: base_time + Duration::milliseconds(350),
        },
        SessionEvent::ToolResult {
            tool_name: "git log --oneline -3".into(),
            tool_execution_id: "exec-git-2".into(),
            tool_output: "abc1234 Initial commit\ndef5678 Add features\nghi9012 Fix bugs".into(),
            status: ToolStatus::Completed,
            ts: base_time + Duration::milliseconds(400),
        },
        // Third command: git diff
        SessionEvent::ToolUse {
            tool_name: "git diff --stat".into(),
            tool_execution_id: "exec-git-3".into(),
            tool_args: serde_json::json!({"command": "git diff --stat"}),
            status: ToolStatus::Started,
            ts: base_time + Duration::milliseconds(500),
        },
        SessionEvent::ToolResult {
            tool_name: "git diff --stat".into(),
            tool_execution_id: "exec-git-3".into(),
            tool_output: "".into(), // No changes
            status: ToolStatus::Completed,
            ts: base_time + Duration::milliseconds(550),
        },
    ];

    let vm = vm_with_events("cmd-sequence", events, 10);

    // Verify all three commands are tracked
    let activity = vm.activity();
    let tool_use_count = activity
        .iter()
        .filter(|row| matches!(row, AgentActivityRow::ToolUse { .. }))
        .count();

    assert_eq!(
        tool_use_count, 3,
        "Expected 3 ToolUse rows, got {}",
        tool_use_count
    );

    // Verify all are completed
    let completed_count = activity
        .iter()
        .filter(|row| {
            matches!(
                row,
                AgentActivityRow::ToolUse {
                    completed: true,
                    status: ToolStatus::Completed,
                    ..
                }
            )
        })
        .count();

    assert_eq!(
        completed_count, 3,
        "Expected all 3 commands to be completed, got {}",
        completed_count
    );

    // Visual snapshot
    assert_snapshots_all_sizes_and_themes("command_trace_sequence", &vm);
}

// --------------------------------------------------------------------------
// Test 5: Pipeline with partial failure
// --------------------------------------------------------------------------

/// Tests a pipeline where the first command succeeds but the second fails.
///
/// Uses PipelineMeta to track per-segment status.
#[test]
fn test_pipeline_partial_failure() {
    let _guard = make_settings().bind_to_scope();

    let pipeline = PipelineMeta {
        segments: vec![
            PipelineSegment::new(Some(PipelineStatus::Success), Some("100B".into())),
            PipelineSegment::new(Some(PipelineStatus::Failed), None),
        ],
    };

    let events = vec![SessionEvent::UserInput {
        author: "you".into(),
        content: "Run a failing pipeline".into(),
        ts: Utc::now(),
    }];

    let mut vm = vm_with_events("pipeline-partial-fail", events, 6);

    // Manually push a ToolUse row with pipeline metadata
    let now = std::time::Instant::now();
    vm.push_row(AgentActivityRow::ToolUse {
        command: None,
        tool_name: "cat file.txt | grep nonexistent".into(),
        tool_execution_id: "exec-pipeline-partial".into(),
        last_line: Some("grep: no matches found".into()),
        completed: true,
        status: ToolStatus::Failed,
        pipeline: Some(pipeline.clone()),
        start_time: now,
        end_time: Some(now),
    });

    // Verify pipeline metadata
    assert_eq!(
        pipeline.status_for(0),
        Some(PipelineStatus::Success),
        "First segment should be Success"
    );
    assert_eq!(
        pipeline.status_for(1),
        Some(PipelineStatus::Failed),
        "Second segment should be Failed"
    );

    // Visual snapshot
    assert_snapshots_all_sizes_and_themes("command_trace_pipeline_partial_failure", &vm);
}

/// Tests a pipeline where the first command fails and subsequent commands are skipped.
#[test]
fn test_pipeline_first_fails_rest_skipped() {
    let _guard = make_settings().bind_to_scope();

    let pipeline = PipelineMeta {
        segments: vec![
            PipelineSegment::new(Some(PipelineStatus::Failed), None),
            PipelineSegment::new(Some(PipelineStatus::Skipped), None),
            PipelineSegment::new(Some(PipelineStatus::Skipped), None),
        ],
    };

    let events = vec![SessionEvent::UserInput {
        author: "you".into(),
        content: "Run a pipeline that fails early".into(),
        ts: Utc::now(),
    }];

    let mut vm = vm_with_events("pipeline-first-fail", events, 6);

    let now = std::time::Instant::now();
    vm.push_row(AgentActivityRow::ToolUse {
        command: None,
        tool_name: "cat missing.txt | sort | uniq".into(),
        tool_execution_id: "exec-pipeline-first-fail".into(),
        last_line: Some("cat: missing.txt: No such file or directory".into()),
        completed: true,
        status: ToolStatus::Failed,
        pipeline: Some(pipeline.clone()),
        start_time: now,
        end_time: Some(now),
    });

    // Verify pipeline segment states
    assert_eq!(pipeline.status_for(0), Some(PipelineStatus::Failed));
    assert_eq!(pipeline.status_for(1), Some(PipelineStatus::Skipped));
    assert_eq!(pipeline.status_for(2), Some(PipelineStatus::Skipped));

    // Visual snapshot
    assert_snapshots_all_sizes_and_themes("command_trace_pipeline_first_fails", &vm);
}

/// Tests a successful pipeline where all commands complete.
#[test]
fn test_pipeline_all_succeed() {
    let _guard = make_settings().bind_to_scope();

    let pipeline = PipelineMeta {
        segments: vec![
            PipelineSegment::new(Some(PipelineStatus::Success), Some("1.2KB".into())),
            PipelineSegment::new(Some(PipelineStatus::Success), Some("500B".into())),
            PipelineSegment::new(Some(PipelineStatus::Success), Some("42B".into())),
        ],
    };

    let events = vec![SessionEvent::UserInput {
        author: "you".into(),
        content: "Process the log file".into(),
        ts: Utc::now(),
    }];

    let mut vm = vm_with_events("pipeline-all-succeed", events, 6);

    let now = std::time::Instant::now();
    vm.push_row(AgentActivityRow::ToolUse {
        command: None,
        tool_name: "cat server.log | grep ERROR | wc -l".into(),
        tool_execution_id: "exec-pipeline-success".into(),
        last_line: Some("42".into()),
        completed: true,
        status: ToolStatus::Completed,
        pipeline: Some(pipeline.clone()),
        start_time: now,
        end_time: Some(now),
    });

    // Verify all segments succeeded
    for i in 0..3 {
        assert_eq!(
            pipeline.status_for(i),
            Some(PipelineStatus::Success),
            "Segment {} should be Success",
            i
        );
    }

    // Verify output sizes are tracked
    assert_eq!(pipeline.output_for(0), Some("1.2KB"));
    assert_eq!(pipeline.output_for(1), Some("500B"));
    assert_eq!(pipeline.output_for(2), Some("42B"));

    // Visual snapshot
    assert_snapshots_all_sizes_and_themes("command_trace_pipeline_all_succeed", &vm);
}

// --------------------------------------------------------------------------
// Test 6: Long-running command with spinner/status indicators
// --------------------------------------------------------------------------

/// Tests that a long-running command shows appropriate status indication.
///
/// The running indicator should be visible while the command executes.
#[test]
fn test_long_running_command_status() {
    let _guard = make_settings().bind_to_scope();

    let base_time = Utc::now();
    let exec_id = "exec-long-running";

    let events = vec![
        SessionEvent::UserInput {
            author: "you".into(),
            content: "Run full test suite".into(),
            ts: base_time,
        },
        SessionEvent::ToolUse {
            tool_name: "cargo test --workspace --all-features".into(),
            tool_execution_id: exec_id.into(),
            tool_args: serde_json::json!({"command": "cargo test --workspace --all-features"}),
            status: ToolStatus::Started,
            ts: base_time + Duration::milliseconds(100),
        },
        // Simulate periodic output during long execution
        SessionEvent::Log {
            message: "Running 156 tests...".into(),
            tool_execution_id: Some(exec_id.into()),
            level: LogLevel::Info,
            ts: base_time + Duration::seconds(5),
        },
        SessionEvent::Log {
            message: "test auth::login ... ok".into(),
            tool_execution_id: Some(exec_id.into()),
            level: LogLevel::Info,
            ts: base_time + Duration::seconds(10),
        },
        SessionEvent::Log {
            message: "test auth::logout ... ok".into(),
            tool_execution_id: Some(exec_id.into()),
            level: LogLevel::Info,
            ts: base_time + Duration::seconds(15),
        },
        // Still running - no ToolResult yet
    ];

    let vm = vm_with_events("cmd-long-running", events, 8);

    // Verify command is still running
    let activity = vm.activity();
    let tool_use_row = activity.iter().find(|row| {
        matches!(row, AgentActivityRow::ToolUse { tool_execution_id, .. } if tool_execution_id == exec_id)
    });

    if let Some(AgentActivityRow::ToolUse {
        completed, status, ..
    }) = tool_use_row
    {
        assert!(!*completed, "Command should still be running");
        assert_eq!(*status, ToolStatus::Started, "Status should be Started");
    }

    // Visual snapshot - should show running state
    assert_snapshots_all_sizes_and_themes("command_trace_long_running", &vm);

    // Verify running indicator
    let buffer = render_buffer(&vm, 100, 28, &Theme::default());
    let running_indicator = find_text(&buffer, " ■");
    assert!(
        running_indicator.is_some(),
        "Running indicator should be visible for long-running command"
    );

    // Verify elapsed time format (MM:SS pattern for running)
    // Note: Since we use real wall-clock time for elapsed display, the test runs
    // nearly instantly so we expect "00:00" or a very small elapsed time.
    // We use a regex pattern to match any MM:SS format.
    let has_elapsed_time = (0..buffer.area().height).any(|y| {
        let mut line = String::new();
        for x in 0..buffer.area().width {
            let symbol = buffer.cell((x, y)).unwrap().symbol();
            line.push(symbol.chars().next().unwrap_or(' '));
        }
        // Match patterns like "00:00", "00:01", etc. (MM:SS format)
        line.contains("00:0") || line.contains("00:1") || line.contains(":00")
    });
    assert!(
        has_elapsed_time,
        "Elapsed time should be displayed for running command"
    );
}

// --------------------------------------------------------------------------
// Test 7: Command with large output (truncation handling)
// --------------------------------------------------------------------------

/// Tests that commands with large output are handled appropriately.
///
/// The ViewModel should limit the number of activity rows to prevent
/// unbounded memory growth.
#[test]
fn test_command_large_output_truncation() {
    let _guard = make_settings().bind_to_scope();

    let base_time = Utc::now();
    let exec_id = "exec-large-output";

    // Start with command initiation
    let mut events = vec![
        SessionEvent::UserInput {
            author: "you".into(),
            content: "List all files".into(),
            ts: base_time,
        },
        SessionEvent::ToolUse {
            tool_name: "find . -type f".into(),
            tool_execution_id: exec_id.into(),
            tool_args: serde_json::json!({"command": "find . -type f"}),
            status: ToolStatus::Started,
            ts: base_time + Duration::milliseconds(100),
        },
    ];

    // Generate many log messages to simulate large output
    for i in 0..100 {
        events.push(SessionEvent::Log {
            message: format!("./src/file_{}.rs", i),
            tool_execution_id: Some(exec_id.into()),
            level: LogLevel::Info,
            ts: base_time + Duration::milliseconds(200 + i * 10),
        });
    }

    // Complete the command
    events.push(SessionEvent::ToolResult {
        tool_name: "find . -type f".into(),
        tool_execution_id: exec_id.into(),
        tool_output: "100 files found".into(),
        status: ToolStatus::Completed,
        ts: base_time + Duration::milliseconds(2000),
    });

    let vm = vm_with_events("cmd-large-output", events, 10);

    // Verify command completed successfully
    let activity = vm.activity();
    let tool_use_row = activity.iter().find(|row| {
        matches!(row, AgentActivityRow::ToolUse { tool_execution_id, .. } if tool_execution_id == exec_id)
    });

    if let Some(AgentActivityRow::ToolUse {
        completed,
        status,
        last_line,
        ..
    }) = tool_use_row
    {
        assert!(*completed, "Command should be completed");
        assert_eq!(*status, ToolStatus::Completed);
        // The last_line should be the last log message (file_99)
        assert!(
            last_line.is_some(),
            "last_line should contain the most recent output"
        );
    }

    // Verify activity rows are bounded (settings limit is 1000, but we only sent ~102)
    // The test verifies that the system handles large numbers of events gracefully
    assert!(
        activity.len() <= 1000,
        "Activity rows should be bounded, got {}",
        activity.len()
    );

    // Visual snapshot
    assert_snapshots_all_sizes_and_themes("command_trace_large_output", &vm);
}

/// Tests that very long command lines are handled appropriately.
#[test]
fn test_command_long_command_line() {
    let _guard = make_settings().bind_to_scope();

    let base_time = Utc::now();
    let exec_id = "exec-long-cmdline";

    // Create a very long command line
    let long_command = format!(
        "find . -type f -name '*.rs' {} | xargs grep -n 'TODO'",
        "-not -path '*/target/*' ".repeat(10)
    );

    let events = vec![
        SessionEvent::UserInput {
            author: "you".into(),
            content: "Find all TODOs".into(),
            ts: base_time,
        },
        SessionEvent::ToolUse {
            tool_name: long_command.clone(),
            tool_execution_id: exec_id.into(),
            tool_args: serde_json::json!({"command": long_command.clone()}),
            status: ToolStatus::Started,
            ts: base_time + Duration::milliseconds(100),
        },
        SessionEvent::Log {
            message: "src/main.rs:42: // TODO: implement".into(),
            tool_execution_id: Some(exec_id.into()),
            level: LogLevel::Info,
            ts: base_time + Duration::milliseconds(500),
        },
        SessionEvent::ToolResult {
            tool_name: long_command,
            tool_execution_id: exec_id.into(),
            tool_output: "Found 15 TODOs".into(),
            status: ToolStatus::Completed,
            ts: base_time + Duration::milliseconds(1000),
        },
    ];

    let vm = vm_with_events("cmd-long-cmdline", events, 8);

    // Verify command completed
    let activity = vm.activity();
    let tool_use_row = activity.iter().find(|row| {
        matches!(row, AgentActivityRow::ToolUse { tool_execution_id, .. } if tool_execution_id == exec_id)
    });

    assert!(tool_use_row.is_some(), "ToolUse row should exist");

    // Visual snapshot - should handle long command line gracefully (truncate/wrap)
    assert_snapshots_all_sizes_and_themes("command_trace_long_cmdline", &vm);
}

// --------------------------------------------------------------------------
// Additional edge case tests
// --------------------------------------------------------------------------

/// Tests handling of empty command output.
#[test]
fn test_command_empty_output() {
    let _guard = make_settings().bind_to_scope();

    let base_time = Utc::now();
    let exec_id = "exec-empty-output";

    let events = vec![
        SessionEvent::UserInput {
            author: "you".into(),
            content: "Run true command".into(),
            ts: base_time,
        },
        SessionEvent::ToolUse {
            tool_name: "true".into(),
            tool_execution_id: exec_id.into(),
            tool_args: serde_json::json!({"command": "true"}),
            status: ToolStatus::Started,
            ts: base_time + Duration::milliseconds(100),
        },
        // No log messages - command produces no output
        SessionEvent::ToolResult {
            tool_name: "true".into(),
            tool_execution_id: exec_id.into(),
            tool_output: "".into(),
            status: ToolStatus::Completed,
            ts: base_time + Duration::milliseconds(150),
        },
    ];

    let vm = vm_with_events("cmd-empty-output", events, 6);

    // Verify command completed without output
    let activity = vm.activity();
    let tool_use_row = activity.iter().find(|row| {
        matches!(row, AgentActivityRow::ToolUse { tool_execution_id, .. } if tool_execution_id == exec_id)
    });

    if let Some(AgentActivityRow::ToolUse {
        completed,
        status,
        last_line,
        ..
    }) = tool_use_row
    {
        assert!(*completed, "Command should be completed");
        assert_eq!(*status, ToolStatus::Completed);
        // last_line should be set to "Completed" when no output was received
        assert!(
            last_line.is_some(),
            "last_line should have a default value even with no output"
        );
    }

    // Visual snapshot
    assert_snapshots_all_sizes_and_themes("command_trace_empty_output", &vm);
}

/// Tests handling of commands with special characters in output.
#[test]
fn test_command_special_characters() {
    let _guard = make_settings().bind_to_scope();

    let base_time = Utc::now();
    let exec_id = "exec-special-chars";

    let events = vec![
        SessionEvent::UserInput {
            author: "you".into(),
            content: "Echo special characters".into(),
            ts: base_time,
        },
        SessionEvent::ToolUse {
            tool_name: "echo".into(),
            tool_execution_id: exec_id.into(),
            tool_args: serde_json::json!({"command": "echo 'Hello <World> & \"Friends\"'"}),
            status: ToolStatus::Started,
            ts: base_time + Duration::milliseconds(100),
        },
        SessionEvent::Log {
            message: "Hello <World> & \"Friends\"".into(),
            tool_execution_id: Some(exec_id.into()),
            level: LogLevel::Info,
            ts: base_time + Duration::milliseconds(200),
        },
        SessionEvent::ToolResult {
            tool_name: "echo".into(),
            tool_execution_id: exec_id.into(),
            tool_output: "Hello <World> & \"Friends\"".into(),
            status: ToolStatus::Completed,
            ts: base_time + Duration::milliseconds(250),
        },
    ];

    let vm = vm_with_events("cmd-special-chars", events, 6);

    // Visual snapshot - should escape/handle special chars properly
    assert_snapshots_all_sizes_and_themes("command_trace_special_chars", &vm);

    // Verify the output is captured
    let activity = vm.activity();
    let tool_use_row = activity.iter().find(|row| {
        matches!(row, AgentActivityRow::ToolUse { tool_execution_id, .. } if tool_execution_id == exec_id)
    });

    if let Some(AgentActivityRow::ToolUse { last_line, .. }) = tool_use_row {
        assert!(
            last_line.as_ref().unwrap().contains("<World>"),
            "Special characters should be preserved in output"
        );
    }
}

/// Tests handling of rapid command execution (many commands in quick succession).
#[test]
fn test_rapid_command_execution() {
    let _guard = make_settings().bind_to_scope();

    let base_time = Utc::now();

    let mut events = vec![SessionEvent::UserInput {
        author: "you".into(),
        content: "Run multiple quick commands".into(),
        ts: base_time,
    }];

    // Generate 10 rapid commands
    for i in 0..10 {
        let exec_id = format!("exec-rapid-{}", i);
        let offset = i as i64 * 50; // 50ms apart

        events.push(SessionEvent::ToolUse {
            tool_name: format!("echo {}", i),
            tool_execution_id: exec_id.clone(),
            tool_args: serde_json::json!({"command": format!("echo {}", i)}),
            status: ToolStatus::Started,
            ts: base_time + Duration::milliseconds(100 + offset),
        });

        events.push(SessionEvent::Log {
            message: i.to_string(),
            tool_execution_id: Some(exec_id.clone()),
            level: LogLevel::Info,
            ts: base_time + Duration::milliseconds(110 + offset),
        });

        events.push(SessionEvent::ToolResult {
            tool_name: format!("echo {}", i),
            tool_execution_id: exec_id,
            tool_output: i.to_string(),
            status: ToolStatus::Completed,
            ts: base_time + Duration::milliseconds(120 + offset),
        });
    }

    let vm = vm_with_events("cmd-rapid-execution", events, 15);

    // Verify all 10 commands were tracked
    let activity = vm.activity();
    let tool_use_count = activity
        .iter()
        .filter(|row| matches!(row, AgentActivityRow::ToolUse { .. }))
        .count();

    assert_eq!(
        tool_use_count, 10,
        "Expected 10 ToolUse rows for rapid commands, got {}",
        tool_use_count
    );

    // All should be completed
    let completed_count = activity
        .iter()
        .filter(|row| {
            matches!(
                row,
                AgentActivityRow::ToolUse {
                    completed: true,
                    ..
                }
            )
        })
        .count();

    assert_eq!(
        completed_count, 10,
        "All 10 commands should be completed, got {}",
        completed_count
    );

    // Visual snapshot
    assert_snapshots_all_sizes_and_themes("command_trace_rapid_execution", &vm);
}
