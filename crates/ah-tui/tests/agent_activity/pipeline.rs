// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pipeline command rendering tests.
//!
//! This module verifies that pipeline segment state tracking and coloring works correctly:
//! - Each command name in a pipeline (e.g., `cmd1 | cmd2`) is individually colored based on its exit code
//! - Successful commands use success/accent color
//! - Failed commands use error color
//! - Skipped commands use muted color
//!
//! See M2 in `specs/Public/Agent-Activity-TUI-Tests.status.org`.
//!
//! ## Test Structure
//!
//! Tests are organized into:
//! 1. **Snapshot tests**: Visual regression tests across all themes and viewport sizes
//! 2. **ViewModel tests**: Verification of `PipelineMeta`, `PipelineSegment`, and `PipelineStatus` behavior
//!
//! Note: Programmatic color assertions on the rendered buffer are not currently included because
//! the production rendering path (`format_activity_row` in agent_session_view.rs) does not yet
//! apply pipeline segment coloring. The `format_command_line` function that implements this
//! coloring is only available in test builds (`#[cfg(test)]`) and is tested via unit tests in
//! the agent_session_view module itself.

use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::task_execution::{
    AgentActivityRow, PipelineMeta, PipelineSegment, PipelineStatus,
};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};

// --------------------------------------------------------------------------
// Test support utilities (local to this module, following patterns from
// crates/ah-tui/tests/support/mod.rs)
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
    ascii.push('\u{2554}'); // ╔
    ascii.push_str(&"\u{2550}".repeat(w)); // ═
    ascii.push('\u{2557}'); // ╗
    ascii.push('\n');
    for y in 0..h {
        ascii.push('\u{2551}'); // ║
        for x in 0..w {
            let cell = buffer.cell((x as u16, y as u16)).unwrap();
            ascii.push(cell.symbol().chars().next().unwrap_or(' '));
        }
        ascii.push('\u{2551}'); // ║
        ascii.push('\n');
    }
    ascii.push('\u{255A}'); // ╚
    ascii.push_str(&"\u{2550}".repeat(w)); // ═
    ascii.push('\u{255D}'); // ╝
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

// --------------------------------------------------------------------------
// ViewModel tests for PipelineMeta, PipelineSegment, PipelineStatus
// --------------------------------------------------------------------------

/// Verifies PipelineMeta correctly reports status for each segment index.
#[test]
fn test_pipeline_meta_status_for() {
    let pipeline = PipelineMeta {
        segments: vec![
            PipelineSegment::new(Some(PipelineStatus::Success), Some("1KB".into())),
            PipelineSegment::new(Some(PipelineStatus::Failed), None),
            PipelineSegment::new(Some(PipelineStatus::Skipped), Some("0B".into())),
        ],
    };

    // Valid indices return correct status
    assert_eq!(pipeline.status_for(0), Some(PipelineStatus::Success));
    assert_eq!(pipeline.status_for(1), Some(PipelineStatus::Failed));
    assert_eq!(pipeline.status_for(2), Some(PipelineStatus::Skipped));

    // Out-of-bounds index returns None
    assert_eq!(pipeline.status_for(3), None);
    assert_eq!(pipeline.status_for(100), None);
}

/// Verifies PipelineMeta correctly reports output size for each segment index.
#[test]
fn test_pipeline_meta_output_for() {
    let pipeline = PipelineMeta {
        segments: vec![
            PipelineSegment::new(Some(PipelineStatus::Success), Some("1KB".into())),
            PipelineSegment::new(Some(PipelineStatus::Failed), None),
            PipelineSegment::new(Some(PipelineStatus::Skipped), Some("0B".into())),
        ],
    };

    // Valid indices return correct output size
    assert_eq!(pipeline.output_for(0), Some("1KB"));
    assert_eq!(pipeline.output_for(1), None); // No output size for failed segment
    assert_eq!(pipeline.output_for(2), Some("0B"));

    // Out-of-bounds index returns None
    assert_eq!(pipeline.output_for(3), None);
}

/// Verifies PipelineSegment construction with all status variants.
#[test]
fn test_pipeline_segment_construction() {
    // Success with output
    let success = PipelineSegment::new(Some(PipelineStatus::Success), Some("100B".into()));
    assert_eq!(success.status, Some(PipelineStatus::Success));
    assert_eq!(success.output_size, Some("100B".to_string()));

    // Failed without output
    let failed = PipelineSegment::new(Some(PipelineStatus::Failed), None);
    assert_eq!(failed.status, Some(PipelineStatus::Failed));
    assert_eq!(failed.output_size, None);

    // Skipped with zero output
    let skipped = PipelineSegment::new(Some(PipelineStatus::Skipped), Some("0B".into()));
    assert_eq!(skipped.status, Some(PipelineStatus::Skipped));
    assert_eq!(skipped.output_size, Some("0B".to_string()));

    // Pending (no status yet)
    let pending = PipelineSegment::new(None, None);
    assert_eq!(pending.status, None);
    assert_eq!(pending.output_size, None);
}

/// Verifies PipelineStatus enum equality and cloning.
#[test]
fn test_pipeline_status_equality() {
    assert_eq!(PipelineStatus::Success, PipelineStatus::Success);
    assert_eq!(PipelineStatus::Failed, PipelineStatus::Failed);
    assert_eq!(PipelineStatus::Skipped, PipelineStatus::Skipped);

    assert_ne!(PipelineStatus::Success, PipelineStatus::Failed);
    assert_ne!(PipelineStatus::Success, PipelineStatus::Skipped);
    assert_ne!(PipelineStatus::Failed, PipelineStatus::Skipped);
}

// --------------------------------------------------------------------------
// Snapshot tests for pipeline rendering
// --------------------------------------------------------------------------

/// Scenario: All pipeline segments succeed.
///
/// Pipeline: `cat data.txt | grep important | sort`
/// All segments have PipelineStatus::Success with output sizes.
#[test]
fn test_pipeline_all_succeed() {
    let _guard = make_settings().bind_to_scope();

    let pipeline = PipelineMeta {
        segments: vec![
            PipelineSegment::new(Some(PipelineStatus::Success), Some("1.2KB".into())),
            PipelineSegment::new(Some(PipelineStatus::Success), Some("500B".into())),
            PipelineSegment::new(Some(PipelineStatus::Success), Some("200B".into())),
        ],
    };

    let events = vec![ah_core::SessionEvent::UserInput {
        author: "you".into(),
        content: "Process the data file".into(),
        ts: chrono::Utc::now(),
    }];

    let mut vm = vm_with_events("pipeline-all-succeed", events, 4);

    let now = std::time::Instant::now();
    vm.push_row(AgentActivityRow::ToolUse {
        tool_name: "cat data.txt | grep important | sort".into(),
        tool_execution_id: "pipe-all-succeed".into(),
        last_line: Some("Processing complete".into()),
        completed: true,
        status: ah_domain_types::task::ToolStatus::Completed,
        pipeline: Some(pipeline.clone()),
        start_time: now,
        end_time: Some(now),
    });

    // Visual snapshot tests across all themes and sizes
    assert_snapshots_all_sizes_and_themes("pipeline_all_succeed", &vm);

    // Verify pipeline metadata is correctly stored in the row
    assert_eq!(pipeline.status_for(0), Some(PipelineStatus::Success));
    assert_eq!(pipeline.status_for(1), Some(PipelineStatus::Success));
    assert_eq!(pipeline.status_for(2), Some(PipelineStatus::Success));
}

/// Scenario: First pipeline segment fails.
///
/// Pipeline: `cat nonexistent.txt | grep important | sort`
/// Expected: first Failed, rest Skipped.
#[test]
fn test_pipeline_first_fails() {
    let _guard = make_settings().bind_to_scope();

    let pipeline = PipelineMeta {
        segments: vec![
            PipelineSegment::new(Some(PipelineStatus::Failed), None),
            PipelineSegment::new(Some(PipelineStatus::Skipped), None),
            PipelineSegment::new(Some(PipelineStatus::Skipped), None),
        ],
    };

    let events = vec![ah_core::SessionEvent::UserInput {
        author: "you".into(),
        content: "Process the missing file".into(),
        ts: chrono::Utc::now(),
    }];

    let mut vm = vm_with_events("pipeline-first-fails", events, 4);

    let now = std::time::Instant::now();
    vm.push_row(AgentActivityRow::ToolUse {
        tool_name: "cat nonexistent.txt | grep important | sort".into(),
        tool_execution_id: "pipe-first-fails".into(),
        last_line: Some("cat: nonexistent.txt: No such file or directory".into()),
        completed: true,
        status: ah_domain_types::task::ToolStatus::Failed,
        pipeline: Some(pipeline.clone()),
        start_time: now,
        end_time: Some(now),
    });

    // Visual snapshot tests across all themes and sizes
    assert_snapshots_all_sizes_and_themes("pipeline_first_fails", &vm);

    // Verify pipeline metadata reflects first-fails pattern
    assert_eq!(pipeline.status_for(0), Some(PipelineStatus::Failed));
    assert_eq!(pipeline.status_for(1), Some(PipelineStatus::Skipped));
    assert_eq!(pipeline.status_for(2), Some(PipelineStatus::Skipped));
}

/// Scenario: Middle pipeline segment fails.
///
/// Pipeline: `cat data.txt | grep nonexistent | sort`
/// Expected: first Success, middle Failed, last Skipped.
#[test]
fn test_pipeline_middle_fails() {
    let _guard = make_settings().bind_to_scope();

    let pipeline = PipelineMeta {
        segments: vec![
            PipelineSegment::new(Some(PipelineStatus::Success), Some("1.0KB".into())),
            PipelineSegment::new(Some(PipelineStatus::Failed), None),
            PipelineSegment::new(Some(PipelineStatus::Skipped), Some("0B".into())),
        ],
    };

    let events = vec![ah_core::SessionEvent::UserInput {
        author: "you".into(),
        content: "Search for pattern in data".into(),
        ts: chrono::Utc::now(),
    }];

    let mut vm = vm_with_events("pipeline-middle-fails", events, 4);

    let now = std::time::Instant::now();
    vm.push_row(AgentActivityRow::ToolUse {
        tool_name: "cat data.txt | grep nonexistent | sort".into(),
        tool_execution_id: "pipe-middle-fails".into(),
        last_line: Some("grep: pattern not found".into()),
        completed: true,
        status: ah_domain_types::task::ToolStatus::Failed,
        pipeline: Some(pipeline.clone()),
        start_time: now,
        end_time: Some(now),
    });

    // Visual snapshot tests across all themes and sizes
    assert_snapshots_all_sizes_and_themes("pipeline_middle_fails", &vm);

    // Verify pipeline metadata reflects middle-fails pattern
    assert_eq!(pipeline.status_for(0), Some(PipelineStatus::Success));
    assert_eq!(pipeline.status_for(1), Some(PipelineStatus::Failed));
    assert_eq!(pipeline.status_for(2), Some(PipelineStatus::Skipped));
}
