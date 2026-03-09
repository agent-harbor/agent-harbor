// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Screenshot capture and normalization utilities for TUI integration tests
//!
//! This module provides functions for:
//! - Capturing terminal buffer contents as text
//! - Normalizing dynamic content (timestamps, session IDs, etc.) for deterministic snapshots
//! - Multi-resolution screenshot support
//!
//! # Content Normalization
//!
//! Screenshots contain dynamic content that varies between test runs, such as:
//! - Timestamps (ISO 8601 format and relative times like "2h ago")
//! - Session IDs and execution IDs
//! - Cursor position escape sequences
//! - Elapsed time displays
//!
//! The normalization functions replace these with placeholders to ensure
//! consistent snapshots across runs.
//!
//! # Usage
//!
//! ```rust,ignore
//! use agent_activity_integration::screenshot::{capture_screenshot, normalize_content};
//!
//! let raw_screenshot = capture_screenshot(&buffer);
//! let normalized = normalize_content(&raw_screenshot);
//! insta::assert_snapshot!(normalized);
//! ```

use ratatui::buffer::Buffer;
use regex::Regex;
use std::path::PathBuf;
use std::sync::LazyLock;

/// Standard terminal resolutions for multi-resolution testing.
///
/// These cover common terminal sizes:
/// - 80x24: Standard terminal (VT100 compatible)
/// - 120x40: Larger terminal (common in modern setups)
/// - 160x50: Wide terminal (ultra-wide monitors)
pub const STANDARD_RESOLUTIONS: &[(u16, u16)] = &[
    (80, 24),  // Standard terminal
    (120, 40), // Larger terminal
    (160, 50), // Wide terminal
];

/// Resolution profile for descriptive naming in tests
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolutionProfile {
    pub width: u16,
    pub height: u16,
    pub name: &'static str,
}

/// Standard resolution profiles with human-readable names
pub const RESOLUTION_PROFILES: &[ResolutionProfile] = &[
    ResolutionProfile {
        width: 80,
        height: 24,
        name: "standard",
    },
    ResolutionProfile {
        width: 120,
        height: 40,
        name: "large",
    },
    ResolutionProfile {
        width: 160,
        height: 50,
        name: "wide",
    },
];

// Pre-compiled regex patterns for normalization
// Using LazyLock to compile patterns only once

/// Matches ISO 8601 timestamps: 2024-01-15T10:30:45.123456Z
static ISO_TIMESTAMP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?Z?")
        .expect("Invalid ISO timestamp regex")
});

/// Matches relative time expressions: "2h ago", "5m ago", "30s ago", "1d ago"
static RELATIVE_TIME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\d+[smhd]\s*ago").expect("Invalid relative time regex"));

/// Matches elapsed time displays: "00:05:23", "1:23:45", "23:59"
static ELAPSED_TIME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\d{1,2}:\d{2}(:\d{2})?").expect("Invalid elapsed time regex"));

/// Matches ANSI cursor position sequences: ESC[row;colH
static CURSOR_POS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[\d+;\d+H").expect("Invalid cursor position regex"));

/// Matches UUID-like session/execution IDs (8-4-4-4-12 format)
static UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
        .expect("Invalid UUID regex")
});

/// Matches short ID formats commonly used in tool execution IDs
/// Reserved for future use in normalizing execution IDs
#[allow(dead_code)]
static SHORT_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[a-zA-Z0-9]{6,12}").expect("Invalid short ID regex"));

/// Matches process IDs in output (e.g., "PID: 12345", "pid=12345")
static PID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(pid[:\s=]+)\d+").expect("Invalid PID regex"));

/// Matches command execution IDs with embedded PIDs (e.g., "cmd[12345]")
static CMD_PID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"cmd\[\d+\]").expect("Invalid cmd PID regex"));

/// Matches test script log prefixes with PIDs (e.g., "[python:12345]", "[bash:67890]")
/// These are output by test scripts in scripts/test_python_children.py and test_bash_children.sh
static SCRIPT_PID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[(\w+):(\d+)\]").expect("Invalid script PID regex"));

/// Captures the contents of a ratatui Buffer as a plain text string.
///
/// This function iterates over the buffer cells and extracts the text content,
/// preserving the visual layout of the terminal display.
///
/// # Arguments
///
/// * `buffer` - Reference to a ratatui Buffer containing the rendered TUI state
///
/// # Returns
///
/// A String containing the text representation of the buffer, with newlines
/// separating rows. The output is suitable for snapshot testing after normalization.
///
/// # Example
///
/// ```rust,ignore
/// let buffer = terminal.backend().buffer().clone();
/// let screenshot = capture_screenshot(&buffer);
/// ```
pub fn capture_screenshot(buffer: &Buffer) -> String {
    let area = buffer.area();
    let mut output = String::with_capacity((area.width as usize + 1) * area.height as usize);

    for y in 0..area.height {
        for x in 0..area.width {
            if let Some(cell) = buffer.cell((x, y)) {
                // Get the symbol, falling back to space for empty cells
                let symbol = cell.symbol();
                // Handle multi-width characters by only adding the first cell
                if symbol.is_empty() {
                    output.push(' ');
                } else {
                    output.push_str(symbol);
                }
            } else {
                output.push(' ');
            }
        }
        // Trim trailing whitespace from each line for cleaner snapshots
        while output.ends_with(' ') {
            output.pop();
        }
        output.push('\n');
    }

    // Remove trailing newline if present
    if output.ends_with('\n') {
        output.pop();
    }

    output
}

/// Captures the contents of a ratatui Buffer with a frame border.
///
/// Similar to `capture_screenshot`, but adds a decorative frame around the content
/// to make the buffer boundaries explicit in the snapshot. This is useful for
/// detecting padding and margin issues.
///
/// # Arguments
///
/// * `buffer` - Reference to a ratatui Buffer containing the rendered TUI state
///
/// # Returns
///
/// A String containing the framed text representation of the buffer.
pub fn capture_screenshot_framed(buffer: &Buffer) -> String {
    let area = buffer.area();
    let w = area.width as usize;

    let mut output = String::with_capacity((w + 3) * (area.height as usize + 2));

    // Top border
    output.push('\u{2554}'); // ╔
    for _ in 0..w {
        output.push('\u{2550}'); // ═
    }
    output.push('\u{2557}'); // ╗
    output.push('\n');

    // Content rows
    for y in 0..area.height {
        output.push('\u{2551}'); // ║
        for x in 0..area.width {
            if let Some(cell) = buffer.cell((x, y)) {
                let symbol = cell.symbol();
                if symbol.is_empty() {
                    output.push(' ');
                } else {
                    output.push_str(symbol);
                }
            } else {
                output.push(' ');
            }
        }
        output.push('\u{2551}'); // ║
        output.push('\n');
    }

    // Bottom border
    output.push('\u{255a}'); // ╚
    for _ in 0..w {
        output.push('\u{2550}'); // ═
    }
    output.push('\u{255d}'); // ╝
    output.push('\n');

    output
}

/// Normalizes dynamic content in a screenshot for deterministic snapshot testing.
///
/// This function replaces various forms of dynamic content with placeholders:
/// - ISO 8601 timestamps -> `[TIMESTAMP]`
/// - Relative times ("2h ago") -> `[TIME_AGO]`
/// - Elapsed times ("00:05:23") -> `[ELAPSED]`
/// - Session/execution UUIDs -> `[SESSION_ID]`
/// - Cursor position sequences -> `[CURSOR_POS]`
/// - Cursor visibility sequences -> (removed)
/// - Process IDs -> `[PID]`
///
/// # Arguments
///
/// * `screenshot` - The raw screenshot text to normalize
///
/// # Returns
///
/// A new String with all dynamic content replaced by placeholders.
///
/// # Example
///
/// ```rust,ignore
/// let raw = "Task started at 2024-01-15T10:30:45.123Z";
/// let normalized = normalize_content(raw);
/// assert_eq!(normalized, "Task started at [TIMESTAMP]");
/// ```
pub fn normalize_content(screenshot: &str) -> String {
    let mut normalized = screenshot.to_string();

    // Normalize ISO 8601 timestamps
    normalized = ISO_TIMESTAMP_RE.replace_all(&normalized, "[TIMESTAMP]").to_string();

    // Normalize relative time expressions
    normalized = RELATIVE_TIME_RE.replace_all(&normalized, "[TIME_AGO]").to_string();

    // Normalize elapsed time displays
    normalized = ELAPSED_TIME_RE.replace_all(&normalized, "[ELAPSED]").to_string();

    // Normalize cursor visibility escape sequences (remove them entirely)
    normalized = normalized.replace("\x1b[?25h", ""); // Show cursor
    normalized = normalized.replace("\x1b[?25l", ""); // Hide cursor

    // Normalize cursor position escape sequences
    normalized = CURSOR_POS_RE.replace_all(&normalized, "[CURSOR_POS]").to_string();

    // Normalize UUID-format session/execution IDs
    normalized = UUID_RE.replace_all(&normalized, "[SESSION_ID]").to_string();

    // Normalize PID references
    normalized = PID_RE.replace_all(&normalized, "${1}[PID]").to_string();

    // Normalize command execution IDs with embedded PIDs (e.g., "cmd[12345]" -> "cmd[PID]")
    normalized = CMD_PID_RE.replace_all(&normalized, "cmd[PID]").to_string();

    // Normalize test script log prefixes with PIDs (e.g., "[python:12345]" -> "[python:PID]")
    normalized = SCRIPT_PID_RE.replace_all(&normalized, "[$1:PID]").to_string();

    normalized
}

/// Normalizes content with custom placeholder mapping.
///
/// This function allows specifying custom patterns and their replacements,
/// in addition to the standard normalizations.
///
/// # Arguments
///
/// * `screenshot` - The raw screenshot text to normalize
/// * `custom_patterns` - Slice of (pattern, replacement) tuples
///
/// # Returns
///
/// A new String with all dynamic content (both standard and custom) replaced.
pub fn normalize_content_with_custom(screenshot: &str, custom_patterns: &[(&str, &str)]) -> String {
    let mut normalized = normalize_content(screenshot);

    for (pattern, replacement) in custom_patterns {
        if let Ok(re) = Regex::new(pattern) {
            normalized = re.replace_all(&normalized, *replacement).to_string();
        }
    }

    normalized
}

/// Constructs a screenshot file path following the scenario format convention.
///
/// Path format: `target/tmp/<scenario>/<profile>/screenshots/<label>.golden`
///
/// # Arguments
///
/// * `base_dir` - Base directory (typically "target/tmp")
/// * `scenario_name` - Name of the test scenario
/// * `resolution` - Terminal resolution (width, height)
/// * `label` - Screenshot label/identifier
///
/// # Returns
///
/// PathBuf pointing to the golden file location.
pub fn screenshot_path(
    base_dir: &str,
    scenario_name: &str,
    resolution: (u16, u16),
    label: &str,
) -> PathBuf {
    let profile = format!("{}x{}", resolution.0, resolution.1);
    // Use forward slashes explicitly for consistent cross-platform golden file paths
    PathBuf::from(format!(
        "{}/{}/{}/screenshots/{}.golden",
        base_dir, scenario_name, profile, label
    ))
}

/// Constructs a screenshot file path using a resolution profile name.
///
/// # Arguments
///
/// * `base_dir` - Base directory (typically "target/tmp")
/// * `scenario_name` - Name of the test scenario
/// * `profile_name` - Resolution profile name (e.g., "standard", "large", "wide")
/// * `label` - Screenshot label/identifier
///
/// # Returns
///
/// PathBuf pointing to the golden file location.
pub fn screenshot_path_named(
    base_dir: &str,
    scenario_name: &str,
    profile_name: &str,
    label: &str,
) -> PathBuf {
    // Use forward slashes explicitly for consistent cross-platform golden file paths
    PathBuf::from(format!(
        "{}/{}/{}/screenshots/{}.golden",
        base_dir, scenario_name, profile_name, label
    ))
}

/// Generates a snapshot name for insta that includes resolution information.
///
/// # Arguments
///
/// * `base_name` - Base snapshot name (e.g., "initial_dashboard")
/// * `resolution` - Terminal resolution (width, height)
///
/// # Returns
///
/// A formatted snapshot name like "initial_dashboard__80x24"
pub fn snapshot_name(base_name: &str, resolution: (u16, u16)) -> String {
    format!("{}__{}", base_name, resolution_suffix(resolution))
}

/// Generates a snapshot name with theme information.
///
/// # Arguments
///
/// * `base_name` - Base snapshot name
/// * `theme_name` - Theme identifier
/// * `resolution` - Terminal resolution
///
/// # Returns
///
/// A formatted snapshot name like "initial_dashboard__default__80x24"
pub fn snapshot_name_with_theme(
    base_name: &str,
    theme_name: &str,
    resolution: (u16, u16),
) -> String {
    format!(
        "{}__{}_{}",
        base_name,
        theme_name,
        resolution_suffix(resolution)
    )
}

/// Generates a resolution suffix string (e.g., "80x24").
fn resolution_suffix(resolution: (u16, u16)) -> String {
    format!("{}x{}", resolution.0, resolution.1)
}

/// Finds a resolution profile by its name.
///
/// # Arguments
///
/// * `name` - Profile name to search for
///
/// # Returns
///
/// Option containing the matching ResolutionProfile, or None if not found.
pub fn find_profile(name: &str) -> Option<ResolutionProfile> {
    RESOLUTION_PROFILES.iter().find(|p| p.name == name).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    /// Helper to create a test buffer with some content
    fn create_test_buffer(width: u16, height: u16, content: &str) -> Buffer {
        let mut buffer = Buffer::empty(Rect::new(0, 0, width, height));
        buffer.set_string(0, 0, content, ratatui::style::Style::default());
        buffer
    }

    #[test]
    fn test_capture_screenshot_basic() {
        let buffer = create_test_buffer(20, 3, "Hello World");
        let screenshot = capture_screenshot(&buffer);

        assert!(screenshot.contains("Hello World"));
        // Should have at least 1 line and at most 3 lines
        // (trailing empty lines may be excluded)
        let line_count = screenshot.lines().count();
        assert!(
            (1..=3).contains(&line_count),
            "Expected 1-3 lines, got {}",
            line_count
        );
    }

    #[test]
    fn test_capture_screenshot_framed() {
        let buffer = create_test_buffer(10, 2, "Test");
        let framed = capture_screenshot_framed(&buffer);

        // Should have frame characters
        assert!(framed.contains('\u{2554}')); // ╔
        assert!(framed.contains('\u{2557}')); // ╗
        assert!(framed.contains('\u{255a}')); // ╚
        assert!(framed.contains('\u{255d}')); // ╝
        assert!(framed.contains('\u{2551}')); // ║
        assert!(framed.contains('\u{2550}')); // ═
    }

    #[test]
    fn test_normalize_iso_timestamp() {
        let input = "Started at 2024-01-15T10:30:45.123456Z";
        let normalized = normalize_content(input);
        assert_eq!(normalized, "Started at [TIMESTAMP]");
    }

    #[test]
    fn test_normalize_relative_time() {
        let input = "Last updated 2h ago";
        let normalized = normalize_content(input);
        assert_eq!(normalized, "Last updated [TIME_AGO]");

        let input2 = "Modified 30s ago";
        let normalized2 = normalize_content(input2);
        assert_eq!(normalized2, "Modified [TIME_AGO]");
    }

    #[test]
    fn test_normalize_elapsed_time() {
        let input = "Elapsed: 00:05:23";
        let normalized = normalize_content(input);
        assert_eq!(normalized, "Elapsed: [ELAPSED]");

        let input2 = "Duration: 1:23";
        let normalized2 = normalize_content(input2);
        assert_eq!(normalized2, "Duration: [ELAPSED]");
    }

    #[test]
    fn test_normalize_uuid() {
        let input = "Session: 550e8400-e29b-41d4-a716-446655440000";
        let normalized = normalize_content(input);
        assert_eq!(normalized, "Session: [SESSION_ID]");
    }

    #[test]
    fn test_normalize_cursor_sequences() {
        let input = "Text\x1b[?25hmore\x1b[?25lend";
        let normalized = normalize_content(input);
        assert_eq!(normalized, "Textmoreend");

        let input2 = "Start\x1b[10;20Hmiddle";
        let normalized2 = normalize_content(input2);
        assert_eq!(normalized2, "Start[CURSOR_POS]middle");
    }

    #[test]
    fn test_normalize_pid() {
        let input = "Process PID: 12345 running";
        let normalized = normalize_content(input);
        assert_eq!(normalized, "Process PID: [PID] running");
    }

    #[test]
    fn test_normalize_cmd_pid() {
        let input = "RAN cmd[624193] finished";
        let normalized = normalize_content(input);
        assert_eq!(normalized, "RAN cmd[PID] finished");

        // Test with different PID values
        let input2 = "$ cmd[12345] && cmd[67890]";
        let normalized2 = normalize_content(input2);
        assert_eq!(normalized2, "$ cmd[PID] && cmd[PID]");
    }

    #[test]
    fn test_normalize_script_pid() {
        // Test script log prefix format used by test_python_children.py and test_bash_children.sh
        let input = "[python:747943] result: ALL TESTS PASSED";
        let normalized = normalize_content(input);
        assert_eq!(normalized, "[python:PID] result: ALL TESTS PASSED");

        let input2 = "[bash:12345] spawned child";
        let normalized2 = normalize_content(input2);
        assert_eq!(normalized2, "[bash:PID] spawned child");
    }

    #[test]
    fn test_normalize_combined() {
        let input =
            "Task 550e8400-e29b-41d4-a716-446655440000 started at 2024-01-15T10:30:45Z, 2h ago";
        let normalized = normalize_content(input);
        assert_eq!(
            normalized,
            "Task [SESSION_ID] started at [TIMESTAMP], [TIME_AGO]"
        );
    }

    #[test]
    fn test_normalize_with_custom_patterns() {
        let input = "User: alice@example.com logged in";
        let custom = &[(r"[a-z]+@[a-z]+\.[a-z]+", "[EMAIL]")];
        let normalized = normalize_content_with_custom(input, custom);
        assert_eq!(normalized, "User: [EMAIL] logged in");
    }

    #[test]
    fn test_screenshot_path() {
        let path = screenshot_path("target/tmp", "my_scenario", (80, 24), "initial");
        assert_eq!(
            path.to_string_lossy(),
            "target/tmp/my_scenario/80x24/screenshots/initial.golden"
        );
    }

    #[test]
    fn test_screenshot_path_named() {
        let path = screenshot_path_named("target/tmp", "my_scenario", "standard", "initial");
        assert_eq!(
            path.to_string_lossy(),
            "target/tmp/my_scenario/standard/screenshots/initial.golden"
        );
    }

    #[test]
    fn test_snapshot_name() {
        assert_eq!(snapshot_name("dashboard", (80, 24)), "dashboard__80x24");
        assert_eq!(snapshot_name("editor", (120, 40)), "editor__120x40");
    }

    #[test]
    fn test_snapshot_name_with_theme() {
        assert_eq!(
            snapshot_name_with_theme("dashboard", "dark", (80, 24)),
            "dashboard__dark_80x24"
        );
    }

    #[test]
    fn test_find_profile() {
        let standard = find_profile("standard");
        assert!(standard.is_some());
        let p = standard.unwrap();
        assert_eq!(p.width, 80);
        assert_eq!(p.height, 24);

        let unknown = find_profile("unknown");
        assert!(unknown.is_none());
    }

    #[test]
    fn test_standard_resolutions_coverage() {
        // Verify we have the expected resolutions
        assert!(STANDARD_RESOLUTIONS.contains(&(80, 24)));
        assert!(STANDARD_RESOLUTIONS.contains(&(120, 40)));
        assert!(STANDARD_RESOLUTIONS.contains(&(160, 50)));
        assert_eq!(STANDARD_RESOLUTIONS.len(), 3);
    }

    #[test]
    fn test_resolution_profiles_match_standard() {
        // Each resolution profile should correspond to a standard resolution
        for profile in RESOLUTION_PROFILES {
            assert!(
                STANDARD_RESOLUTIONS.contains(&(profile.width, profile.height)),
                "Profile {} ({}, {}) not in STANDARD_RESOLUTIONS",
                profile.name,
                profile.width,
                profile.height
            );
        }
    }
}
