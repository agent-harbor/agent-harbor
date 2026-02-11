// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Summary table formatting for test results.
//!
//! This module provides ASCII table formatting for displaying test results
//! in a human-readable format on the terminal.
//!
//! # Example Output
//!
//! ```text
//! +----------------+---------+----------+----------+
//! | Host           | OS      | Status   | Duration |
//! +----------------+---------+----------+----------+
//! | linux-vm       | Linux   | PASS     | 45.2s    |
//! | macos-vm       | macOS   | PASS     | 52.1s    |
//! | windows-vm     | Windows | FAIL     | 38.7s    |
//! +----------------+---------+----------+----------+
//! ```
//!
//! # Unicode Support
//!
//! The module supports both ASCII and Unicode box-drawing characters:
//!
//! - [`TableStyle::Ascii`]: Uses `+`, `-`, `|` characters (default)
//! - [`TableStyle::Unicode`]: Uses Unicode box-drawing characters for nicer display

use crate::test_runner::FleetTestResult;
use std::fmt::Write;

/// Table style options for formatting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TableStyle {
    /// ASCII characters: +, -, |
    #[default]
    Ascii,
    /// Unicode box-drawing characters
    Unicode,
}

/// Table border characters.
struct BorderChars {
    /// Top-left corner
    tl: &'static str,
    /// Top-right corner
    tr: &'static str,
    /// Bottom-left corner
    bl: &'static str,
    /// Bottom-right corner
    br: &'static str,
    /// Horizontal line
    h: &'static str,
    /// Vertical line
    v: &'static str,
    /// Top T junction
    tt: &'static str,
    /// Bottom T junction
    bt: &'static str,
    /// Left T junction
    lt: &'static str,
    /// Right T junction
    rt: &'static str,
    /// Cross junction
    cross: &'static str,
}

impl BorderChars {
    fn ascii() -> Self {
        Self {
            tl: "+",
            tr: "+",
            bl: "+",
            br: "+",
            h: "-",
            v: "|",
            tt: "+",
            bt: "+",
            lt: "+",
            rt: "+",
            cross: "+",
        }
    }

    fn unicode() -> Self {
        Self {
            tl: "\u{256d}",    // rounded top-left
            tr: "\u{256e}",    // rounded top-right
            bl: "\u{2570}",    // rounded bottom-left
            br: "\u{256f}",    // rounded bottom-right
            h: "\u{2500}",     // horizontal
            v: "\u{2502}",     // vertical
            tt: "\u{252c}",    // top T
            bt: "\u{2534}",    // bottom T
            lt: "\u{251c}",    // left T
            rt: "\u{2524}",    // right T
            cross: "\u{253c}", // cross
        }
    }

    fn for_style(style: TableStyle) -> Self {
        match style {
            TableStyle::Ascii => Self::ascii(),
            TableStyle::Unicode => Self::unicode(),
        }
    }
}

/// Status indicator characters.
struct StatusChars {
    /// Pass indicator
    pass: &'static str,
    /// Fail indicator
    fail: &'static str,
    /// Error indicator
    error: &'static str,
}

impl StatusChars {
    fn ascii() -> Self {
        Self {
            pass: "PASS",
            fail: "FAIL",
            error: "ERROR",
        }
    }

    fn unicode() -> Self {
        Self {
            pass: "\u{2713} PASS",   // checkmark
            fail: "\u{2717} FAIL",   // X mark
            error: "\u{26a0} ERROR", // warning sign
        }
    }

    fn for_style(style: TableStyle) -> Self {
        match style {
            TableStyle::Ascii => Self::ascii(),
            TableStyle::Unicode => Self::unicode(),
        }
    }
}

/// Format a duration as a human-readable string.
///
/// # Examples
///
/// - `0.5s` for 500ms
/// - `45.2s` for 45.2 seconds
/// - `2m 30s` for 150 seconds
fn format_duration(duration: std::time::Duration) -> String {
    let total_secs = duration.as_secs_f64();
    if total_secs < 60.0 {
        format!("{:.1}s", total_secs)
    } else {
        let mins = (total_secs / 60.0).floor() as u64;
        let secs = total_secs % 60.0;
        format!("{}m {:.0}s", mins, secs)
    }
}

/// Pad a string to a given width.
fn pad_string(s: &str, width: usize) -> String {
    if s.len() >= width {
        s[..width].to_string()
    } else {
        format!("{:<width$}", s, width = width)
    }
}

/// Calculate display width of a string (accounting for Unicode characters).
///
/// This is a simple approximation that handles common cases.
/// For full Unicode width support, consider using the `unicode-width` crate.
fn display_width(s: &str) -> usize {
    // Simple approximation: count characters
    // This works for ASCII and common Unicode but not for all cases
    s.chars().count()
}

/// Format a test result as a summary table.
///
/// # Arguments
///
/// * `result` - The fleet test result to format.
/// * `style` - The table style to use.
///
/// # Returns
///
/// A formatted table string ready for printing.
///
/// # Example
///
/// ```rust
/// use ah_fleet_orchestrator::table::{format_table, TableStyle};
/// use ah_fleet_orchestrator::test_runner::{FleetTestResult, HostTestResult};
/// use ah_domain_types::OperatingSystem;
/// use std::time::Duration;
/// use chrono::Utc;
///
/// let mut result = FleetTestResult::new("cargo test", Utc::now());
/// result.add_result(HostTestResult::new(
///     "linux-vm",
///     OperatingSystem::Linux,
///     0,
///     Duration::from_secs(45),
///     Utc::now(),
/// ));
///
/// let table = format_table(&result, TableStyle::Ascii);
/// println!("{}", table);
/// ```
pub fn format_table(result: &FleetTestResult, style: TableStyle) -> String {
    let bc = BorderChars::for_style(style);
    let sc = StatusChars::for_style(style);
    let mut output = String::new();

    // Column widths (minimum widths, will expand based on content)
    const MIN_HOST_WIDTH: usize = 12;
    const MIN_OS_WIDTH: usize = 7;
    const MIN_STATUS_WIDTH: usize = 8;
    const MIN_DURATION_WIDTH: usize = 8;

    // Calculate actual column widths based on content
    let host_width = result
        .host_results
        .iter()
        .map(|r| display_width(&r.hostname))
        .max()
        .unwrap_or(0)
        .max(MIN_HOST_WIDTH)
        .max(display_width("Host"));

    let os_width = result
        .host_results
        .iter()
        .map(|r| display_width(r.os_display()))
        .max()
        .unwrap_or(0)
        .max(MIN_OS_WIDTH)
        .max(display_width("OS"));

    // Status width needs to account for Unicode symbols if used
    let status_width = MIN_STATUS_WIDTH.max(display_width("Status"));

    let duration_width = result
        .host_results
        .iter()
        .map(|r| display_width(&format_duration(r.duration)))
        .max()
        .unwrap_or(0)
        .max(MIN_DURATION_WIDTH)
        .max(display_width("Duration"));

    // Top border
    let _ = write!(
        output,
        "{}{}{}{}{}{}{}{}{}",
        bc.tl,
        bc.h.repeat(host_width + 2),
        bc.tt,
        bc.h.repeat(os_width + 2),
        bc.tt,
        bc.h.repeat(status_width + 2),
        bc.tt,
        bc.h.repeat(duration_width + 2),
        bc.tr
    );
    output.push('\n');

    // Header row
    let _ = write!(
        output,
        "{} {} {} {} {} {} {} {} {}",
        bc.v,
        pad_string("Host", host_width),
        bc.v,
        pad_string("OS", os_width),
        bc.v,
        pad_string("Status", status_width),
        bc.v,
        pad_string("Duration", duration_width),
        bc.v
    );
    output.push('\n');

    // Header separator
    let _ = write!(
        output,
        "{}{}{}{}{}{}{}{}{}",
        bc.lt,
        bc.h.repeat(host_width + 2),
        bc.cross,
        bc.h.repeat(os_width + 2),
        bc.cross,
        bc.h.repeat(status_width + 2),
        bc.cross,
        bc.h.repeat(duration_width + 2),
        bc.rt
    );
    output.push('\n');

    // Data rows
    for host_result in &result.host_results {
        let status = if host_result.error.is_some() {
            sc.error
        } else if host_result.exit_code == 0 {
            sc.pass
        } else {
            sc.fail
        };

        let _ = write!(
            output,
            "{} {} {} {} {} {} {} {} {}",
            bc.v,
            pad_string(&host_result.hostname, host_width),
            bc.v,
            pad_string(host_result.os_display(), os_width),
            bc.v,
            pad_string(status, status_width),
            bc.v,
            pad_string(&format_duration(host_result.duration), duration_width),
            bc.v
        );
        output.push('\n');
    }

    // Bottom border
    let _ = write!(
        output,
        "{}{}{}{}{}{}{}{}{}",
        bc.bl,
        bc.h.repeat(host_width + 2),
        bc.bt,
        bc.h.repeat(os_width + 2),
        bc.bt,
        bc.h.repeat(status_width + 2),
        bc.bt,
        bc.h.repeat(duration_width + 2),
        bc.br
    );

    output
}

/// Format a summary line for the test results.
///
/// # Arguments
///
/// * `result` - The fleet test result to summarize.
///
/// # Returns
///
/// A summary string like "3 tests: 2 passed, 1 failed".
pub fn format_summary(result: &FleetTestResult) -> String {
    let total = result.host_count;
    let passed = result.success_count;
    let failed = result.failure_count;
    let duration = format_duration(result.total_duration);

    if failed == 0 {
        format!(
            "{} host{} passed in {}",
            total,
            if total == 1 { "" } else { "s" },
            duration
        )
    } else {
        format!(
            "{} host{}: {} passed, {} failed in {}",
            total,
            if total == 1 { "" } else { "s" },
            passed,
            failed,
            duration
        )
    }
}

/// Print the test result table and summary to stdout.
///
/// This is a convenience function that formats and prints the result
/// using the specified style.
///
/// # Arguments
///
/// * `result` - The fleet test result to print.
/// * `style` - The table style to use.
#[allow(clippy::disallowed_methods)] // CLI user interface output, not logging
pub fn print_result(result: &FleetTestResult, style: TableStyle) {
    println!();
    println!("=== Test Results ===");
    println!("Command: {}", result.command);
    println!();
    println!("{}", format_table(result, style));
    println!();
    println!("{}", format_summary(result));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_runner::HostTestResult;
    use ah_domain_types::OperatingSystem;
    use chrono::Utc;
    use std::time::Duration;

    fn create_test_result() -> FleetTestResult {
        let started = Utc::now();
        let mut result = FleetTestResult::new("cargo test", started);

        result.add_result(HostTestResult::new(
            "linux-vm",
            OperatingSystem::Linux,
            0,
            Duration::from_millis(45200),
            started,
        ));

        result.add_result(HostTestResult::new(
            "macos-vm",
            OperatingSystem::Macos,
            0,
            Duration::from_millis(52100),
            started,
        ));

        result.add_result(HostTestResult::new(
            "windows-vm",
            OperatingSystem::Windows,
            1,
            Duration::from_millis(38700),
            started,
        ));

        result.finalize();
        result
    }

    #[test]
    fn test_format_duration_seconds() {
        assert_eq!(format_duration(Duration::from_millis(500)), "0.5s");
        assert_eq!(format_duration(Duration::from_secs(45)), "45.0s");
        assert_eq!(format_duration(Duration::from_millis(45200)), "45.2s");
    }

    #[test]
    fn test_format_duration_minutes() {
        assert_eq!(format_duration(Duration::from_secs(60)), "1m 0s");
        assert_eq!(format_duration(Duration::from_secs(90)), "1m 30s");
        assert_eq!(format_duration(Duration::from_secs(150)), "2m 30s");
    }

    #[test]
    fn test_format_table_ascii() {
        let result = create_test_result();
        let table = format_table(&result, TableStyle::Ascii);

        // Check that table contains expected content
        assert!(table.contains("linux-vm"));
        assert!(table.contains("macos-vm"));
        assert!(table.contains("windows-vm"));
        assert!(table.contains("Linux"));
        assert!(table.contains("macOS"));
        assert!(table.contains("Windows"));
        assert!(table.contains("PASS"));
        assert!(table.contains("FAIL"));

        // Check ASCII characters are used
        assert!(table.contains("+"));
        assert!(table.contains("-"));
        assert!(table.contains("|"));
    }

    #[test]
    fn test_format_table_unicode() {
        let result = create_test_result();
        let table = format_table(&result, TableStyle::Unicode);

        // Check that table contains expected content
        assert!(table.contains("linux-vm"));
        assert!(table.contains("PASS"));

        // Check Unicode characters are used
        assert!(table.contains("\u{256d}")); // rounded corner
        assert!(table.contains("\u{2502}")); // vertical line
    }

    #[test]
    fn test_format_summary_all_pass() {
        let started = Utc::now();
        let mut result = FleetTestResult::new("cargo test", started);

        result.add_result(HostTestResult::new(
            "vm1",
            OperatingSystem::Linux,
            0,
            Duration::from_secs(10),
            started,
        ));

        result.add_result(HostTestResult::new(
            "vm2",
            OperatingSystem::Macos,
            0,
            Duration::from_secs(10),
            started,
        ));

        result.finalize();

        let summary = format_summary(&result);
        assert!(summary.contains("2 hosts passed"));
    }

    #[test]
    fn test_format_summary_some_fail() {
        let result = create_test_result();
        let summary = format_summary(&result);

        assert!(summary.contains("3 hosts"));
        assert!(summary.contains("2 passed"));
        assert!(summary.contains("1 failed"));
    }

    #[test]
    fn test_format_summary_single_host() {
        let started = Utc::now();
        let mut result = FleetTestResult::new("cargo test", started);

        result.add_result(HostTestResult::new(
            "vm1",
            OperatingSystem::Linux,
            0,
            Duration::from_secs(10),
            started,
        ));

        result.finalize();

        let summary = format_summary(&result);
        assert!(summary.contains("1 host passed")); // Singular
    }

    #[test]
    fn test_format_table_empty() {
        let result = FleetTestResult::new("cargo test", Utc::now());
        let table = format_table(&result, TableStyle::Ascii);

        // Table should have header but no data rows
        assert!(table.contains("Host"));
        assert!(table.contains("OS"));
        assert!(table.contains("Status"));
        assert!(table.contains("Duration"));
    }

    #[test]
    fn test_format_table_long_hostname() {
        let started = Utc::now();
        let mut result = FleetTestResult::new("cargo test", started);

        result.add_result(HostTestResult::new(
            "very-long-hostname-for-testing",
            OperatingSystem::Linux,
            0,
            Duration::from_secs(10),
            started,
        ));

        result.finalize();

        let table = format_table(&result, TableStyle::Ascii);

        // Column should expand to fit
        assert!(table.contains("very-long-hostname-for-testing"));
    }

    #[test]
    fn test_pad_string() {
        assert_eq!(pad_string("hello", 10), "hello     ");
        assert_eq!(pad_string("hello world", 5), "hello");
        assert_eq!(pad_string("test", 4), "test");
    }

    #[test]
    fn test_display_width() {
        assert_eq!(display_width("hello"), 5);
        assert_eq!(display_width(""), 0);
        // Unicode characters count as their character count
        assert_eq!(display_width("\u{2713}"), 1);
    }
}
