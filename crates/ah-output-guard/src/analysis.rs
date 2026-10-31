// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Content analysis for output characterization.
//!
//! This module provides [`ContentAnalysis`] which examines output content to
//! extract useful statistics and detect patterns. This information helps
//! agents understand the nature of truncated output without seeing the full content.
//!
//! # Analysis Categories
//!
//! The analysis detects:
//!
//! - **Line count**: Total number of lines in the output
//! - **File count**: Number of file paths detected (for directory listings)
//! - **Error count**: Lines containing error indicators
//! - **Warning count**: Lines containing warning indicators
//! - **Progress output**: Whether output contains progress indicators
//!
//! # Example
//!
//! ```
//! use ah_output_guard::ContentAnalysis;
//!
//! let lines = vec![
//!     "Building project...".to_string(),
//!     "warning: unused variable".to_string(),
//!     "error: cannot find module".to_string(),
//!     "Progress: 50%".to_string(),
//! ];
//!
//! let analysis = ContentAnalysis::analyze(&lines);
//! assert_eq!(analysis.line_count, 4);
//! assert_eq!(analysis.error_count, 1);
//! assert_eq!(analysis.warning_count, 1);
//! assert!(analysis.has_progress_output);
//! ```

use serde::{Deserialize, Serialize};

/// Analysis results for output content.
///
/// This struct contains statistics and pattern detection results that help
/// characterize the nature of output without requiring the full content.
///
/// # Use Cases
///
/// - Summarizing large outputs for agent context windows
/// - Highlighting important information (errors, warnings)
/// - Identifying output types (directory listings, build output, etc.)
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContentAnalysis {
    /// Total number of lines analyzed.
    pub line_count: usize,

    /// Number of file paths detected (for directory listings).
    ///
    /// This is `None` if the output doesn't appear to be a directory listing.
    pub file_count: Option<usize>,

    /// Number of lines containing error indicators.
    ///
    /// Detected patterns include:
    /// - "error:" (case insensitive)
    /// - "ERROR:"
    /// - "[ERROR]"
    /// - "Error:"
    pub error_count: usize,

    /// Number of lines containing warning indicators.
    ///
    /// Detected patterns include:
    /// - "warning:" (case insensitive)
    /// - "WARNING:"
    /// - "[WARNING]"
    /// - "[WARN]"
    pub warning_count: usize,

    /// Whether the output contains progress indicators.
    ///
    /// Detected patterns include:
    /// - Percentage patterns (e.g., "50%", "100%")
    /// - Progress bar characters (e.g., "[=====>    ]")
    /// - Spinner characters
    pub has_progress_output: bool,

    /// Number of lines that appear to be stack traces.
    pub stack_trace_lines: usize,

    /// Whether output appears to be JSON.
    pub appears_json: bool,

    /// Whether output appears to be a log file.
    pub appears_log: bool,
}

impl ContentAnalysis {
    /// Analyzes a collection of lines to extract statistics and patterns.
    ///
    /// This function performs a single pass over the lines to efficiently
    /// collect all analysis results.
    ///
    /// # Arguments
    ///
    /// * `lines` - The lines to analyze.
    ///
    /// # Returns
    ///
    /// A [`ContentAnalysis`] struct containing the analysis results.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_output_guard::ContentAnalysis;
    ///
    /// let lines = vec!["test output".to_string()];
    /// let analysis = ContentAnalysis::analyze(&lines);
    /// assert_eq!(analysis.line_count, 1);
    /// ```
    #[must_use]
    pub fn analyze(lines: &[String]) -> Self {
        let mut analysis = Self {
            line_count: lines.len(),
            ..Default::default()
        };

        let mut file_path_count = 0;
        let mut potential_directory_listing = false;

        for line in lines {
            // Check for errors
            if is_error_line(line) {
                analysis.error_count += 1;
            }

            // Check for warnings
            if is_warning_line(line) {
                analysis.warning_count += 1;
            }

            // Check for progress indicators
            if !analysis.has_progress_output && is_progress_line(line) {
                analysis.has_progress_output = true;
            }

            // Check for file paths (directory listing detection)
            if is_file_path(line) {
                file_path_count += 1;
                potential_directory_listing = true;
            }

            // Check for stack trace lines
            if is_stack_trace_line(line) {
                analysis.stack_trace_lines += 1;
            }

            // Check for JSON indicators
            if !analysis.appears_json && is_json_line(line) {
                analysis.appears_json = true;
            }

            // Check for log file indicators
            if !analysis.appears_log && is_log_line(line) {
                analysis.appears_log = true;
            }
        }

        // Set file_count if we detected a directory listing pattern
        // Require at least 3 file paths to consider it a directory listing
        if potential_directory_listing && file_path_count >= 3 {
            analysis.file_count = Some(file_path_count);
        }

        analysis
    }

    /// Returns true if the analysis indicates errors were found.
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.error_count > 0
    }

    /// Returns true if the analysis indicates warnings were found.
    #[must_use]
    pub fn has_warnings(&self) -> bool {
        self.warning_count > 0
    }

    /// Returns true if the output appears to be a directory listing.
    #[must_use]
    pub fn is_directory_listing(&self) -> bool {
        self.file_count.is_some()
    }

    /// Returns true if stack trace content was detected.
    #[must_use]
    pub fn has_stack_traces(&self) -> bool {
        self.stack_trace_lines > 0
    }

    /// Formats a human-readable summary of the analysis.
    ///
    /// This is suitable for including in agent output summaries.
    #[must_use]
    pub fn format_summary(&self) -> String {
        let mut parts = Vec::new();

        parts.push(format!("{} lines", self.line_count));

        if let Some(count) = self.file_count {
            parts.push(format!("{count} files"));
        }

        if self.error_count > 0 {
            parts.push(format!(
                "{} error{}",
                self.error_count,
                if self.error_count == 1 { "" } else { "s" }
            ));
        }

        if self.warning_count > 0 {
            parts.push(format!(
                "{} warning{}",
                self.warning_count,
                if self.warning_count == 1 { "" } else { "s" }
            ));
        }

        if self.stack_trace_lines > 0 {
            parts.push(format!("{} stack trace lines", self.stack_trace_lines));
        }

        if self.has_progress_output {
            parts.push("progress output detected".to_string());
        }

        parts.join(", ")
    }
}

/// Checks if a line contains an error indicator.
fn is_error_line(line: &str) -> bool {
    let lower = line.to_lowercase();

    // Common error patterns
    lower.contains("error:")
        || lower.contains("[error]")
        || lower.contains("error[")    // Rust compiler errors like error[E0001]
        || lower.contains("failed:")
        || lower.contains("failure:")
        || lower.contains("fatal:")
        || lower.contains("panic:")
        || lower.contains(" err ")  // Common in log output
        || (lower.starts_with("e ") && lower.contains("error")) // Log prefixes
}

/// Checks if a line contains a warning indicator.
fn is_warning_line(line: &str) -> bool {
    let lower = line.to_lowercase();

    lower.contains("warning:")
        || lower.contains("[warning]")
        || lower.contains("[warn]")
        || lower.contains("warn:")
        || lower.contains("deprecated:")
        || lower.contains(" warn ")
}

/// Checks if a line contains progress indicators.
fn is_progress_line(line: &str) -> bool {
    // Check for percentage patterns
    if contains_percentage(line) {
        return true;
    }

    // Check for progress bar patterns
    if contains_progress_bar(line) {
        return true;
    }

    // Check for common progress keywords
    let lower = line.to_lowercase();
    lower.contains("downloading")
        || lower.contains("uploading")
        || lower.contains("compiling")
        || lower.contains("building")
        || lower.contains("processing")
        || lower.contains("extracting")
}

/// Checks if a line contains a percentage pattern.
fn contains_percentage(line: &str) -> bool {
    // Look for patterns like "50%", "100.0%", etc.: a '%' preceded by a
    // digit. Both are ASCII, so a byte pair matches only whole characters.
    line.as_bytes()
        .windows(2)
        .any(|pair| matches!(pair, [digit, b'%'] if digit.is_ascii_digit()))
}

/// Checks if a line contains a progress bar pattern.
fn contains_progress_bar(line: &str) -> bool {
    // Common progress bar characters
    let bar_chars = ['=', '>', '-', '#', '.', '*'];
    let mut consecutive_bar_chars = 0;
    let mut has_bracket = false;

    for ch in line.chars() {
        if ch == '[' || ch == ']' {
            has_bracket = true;
        }
        if bar_chars.contains(&ch) {
            consecutive_bar_chars += 1;
        } else {
            consecutive_bar_chars = 0;
        }

        // If we see 5+ consecutive bar-like characters with brackets, it's likely a progress bar
        if consecutive_bar_chars >= 5 && has_bracket {
            return true;
        }
    }

    false
}

/// Checks if a line looks like a file path.
fn is_file_path(line: &str) -> bool {
    let trimmed = line.trim();

    // Empty or very short lines are not file paths
    if trimmed.len() < 2 {
        return false;
    }

    // Unix absolute paths
    if trimmed.starts_with('/') {
        return true;
    }

    // Relative paths with directory separators
    if trimmed.contains('/') && !trimmed.contains(' ') {
        // Avoid matching URLs
        if !trimmed.contains("://") {
            return true;
        }
    }

    // Windows paths
    if trimmed.len() >= 3 {
        let first_char = trimmed.chars().next();
        let second_char = trimmed.chars().nth(1);
        let third_char = trimmed.chars().nth(2);

        if let (Some(f), Some(s), Some(t)) = (first_char, second_char, third_char) {
            // C:\ or C:/
            if f.is_ascii_alphabetic() && s == ':' && (t == '\\' || t == '/') {
                return true;
            }
        }
    }

    // Check for common file extensions (for simple filenames without paths)
    let extensions = [
        ".rs", ".py", ".js", ".ts", ".go", ".c", ".cpp", ".h", ".java", ".rb", ".sh", ".txt",
        ".md", ".json", ".yaml", ".yml", ".toml", ".xml", ".html", ".css",
    ];
    for ext in extensions {
        if trimmed.ends_with(ext) && !trimmed.contains(' ') {
            return true;
        }
    }

    false
}

/// Checks if a line looks like part of a stack trace.
fn is_stack_trace_line(line: &str) -> bool {
    let trimmed = line.trim();

    // Common stack trace patterns
    // "at Function.name (file:line:col)"
    // "    at file:line"
    // "#0 0x... in function"
    // "File \"...\", line N"
    // "frame #N: ..."

    trimmed.starts_with("at ")
        || trimmed.starts_with("    at ")
        || trimmed.starts_with("#") && trimmed.chars().nth(1).is_some_and(|c| c.is_ascii_digit())
        || trimmed.starts_with("frame #")
        || (trimmed.contains("File \"") && trimmed.contains("line "))
        || (trimmed.contains("at ") && trimmed.contains(':') && contains_line_number(trimmed))
}

/// Checks if a line contains a line number pattern.
fn contains_line_number(line: &str) -> bool {
    // Look for patterns like ":123" or ":123:": a ':' followed by a digit.
    line.as_bytes()
        .windows(2)
        .any(|pair| matches!(pair, [b':', digit] if digit.is_ascii_digit()))
}

/// Checks if a line looks like JSON content.
fn is_json_line(line: &str) -> bool {
    let trimmed = line.trim();

    // JSON object or array markers
    (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
        || trimmed.starts_with("{\"")
        || trimmed.starts_with("[{")
        || (trimmed.contains("\":") && (trimmed.contains('{') || trimmed.contains('[')))
}

/// Checks if a line looks like log output.
fn is_log_line(line: &str) -> bool {
    let trimmed = line.trim();

    // Common log prefixes with timestamps
    // [2024-01-01 12:00:00] ...
    // 2024-01-01T12:00:00 ...
    // [INFO] ...
    // INFO: ...

    // Check for timestamp-like patterns in the first ten characters (an ISO
    // date, `2024-01-01`, is exactly ten). Counted in characters, never
    // sliced by byte offset: agent output is arbitrary UTF-8, and a byte
    // index can land inside a multi-byte character (an em dash spans three
    // bytes), which panics.
    let mut start_chars = 0;
    let mut start_has_dash = false;
    let mut start_digits = 0;
    for ch in trimmed.chars().take(10) {
        start_chars += 1;
        start_has_dash |= ch == '-';
        start_digits += usize::from(ch.is_ascii_digit());
    }
    if start_chars == 10 && start_has_dash && start_digits >= 4 {
        return true;
    }

    // Check for log level prefixes
    let lower = trimmed.to_lowercase();
    lower.starts_with("[info]")
        || lower.starts_with("[debug]")
        || lower.starts_with("[trace]")
        || lower.starts_with("info:")
        || lower.starts_with("debug:")
        || lower.starts_with("trace:")
        || lower.starts_with("info ")
        || lower.starts_with("debug ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_analyze_empty() {
        let analysis = ContentAnalysis::analyze(&[]);
        assert_eq!(analysis.line_count, 0);
        assert_eq!(analysis.error_count, 0);
        assert_eq!(analysis.warning_count, 0);
        assert!(!analysis.has_progress_output);
        assert!(analysis.file_count.is_none());
    }

    #[test]
    fn test_analyze_basic() {
        let lines = vec![
            "Hello, world!".to_string(),
            "This is a test".to_string(),
            "Nothing special here".to_string(),
        ];

        let analysis = ContentAnalysis::analyze(&lines);
        assert_eq!(analysis.line_count, 3);
        assert_eq!(analysis.error_count, 0);
        assert_eq!(analysis.warning_count, 0);
        assert!(!analysis.has_progress_output);
    }

    #[test]
    fn test_error_detection() {
        let lines = vec![
            "Building...".to_string(),
            "error: cannot find module".to_string(),
            "ERROR: something went wrong".to_string(),
            "[error] failed to compile".to_string(),
            "error[E0001]: mismatched types".to_string(),
            "fatal: could not read".to_string(),
            "panic: runtime error".to_string(),
            "All good".to_string(),
        ];

        let analysis = ContentAnalysis::analyze(&lines);
        assert_eq!(analysis.error_count, 6);
        assert!(analysis.has_errors());
    }

    #[test]
    fn test_warning_detection() {
        let lines = vec![
            "Compiling...".to_string(),
            "warning: unused variable".to_string(),
            "WARNING: deprecated function".to_string(),
            "[warn] possible issue".to_string(),
            "[WARNING] check this".to_string(),
            "deprecated: use new_function instead".to_string(),
            "Success".to_string(),
        ];

        let analysis = ContentAnalysis::analyze(&lines);
        assert_eq!(analysis.warning_count, 5);
        assert!(analysis.has_warnings());
    }

    #[test]
    fn test_progress_detection() {
        let lines = vec![
            "Downloading file...".to_string(),
            "Progress: 50%".to_string(),
            "[====>     ] 45%".to_string(),
            "Compiling crate...".to_string(),
            "Done".to_string(),
        ];

        let analysis = ContentAnalysis::analyze(&lines);
        assert!(analysis.has_progress_output);
    }

    #[test]
    fn test_directory_listing_detection() {
        let lines = vec![
            "/home/user/project".to_string(),
            "/home/user/project/src".to_string(),
            "/home/user/project/Cargo.toml".to_string(),
            "/home/user/project/README.md".to_string(),
        ];

        let analysis = ContentAnalysis::analyze(&lines);
        assert!(analysis.is_directory_listing());
        assert_eq!(analysis.file_count, Some(4));
    }

    #[test]
    fn test_not_directory_listing_few_files() {
        let lines = vec![
            "/home/user/file.txt".to_string(),
            "Some other output".to_string(),
        ];

        let analysis = ContentAnalysis::analyze(&lines);
        assert!(!analysis.is_directory_listing());
        assert!(analysis.file_count.is_none());
    }

    #[test]
    fn test_stack_trace_detection() {
        let lines = vec![
            "Error occurred:".to_string(),
            "    at Function.run (main.js:42:12)".to_string(),
            "    at process (worker.js:10:5)".to_string(),
            "#0 0x7fff in main".to_string(),
            "frame #1: some_function".to_string(),
        ];

        let analysis = ContentAnalysis::analyze(&lines);
        assert!(analysis.has_stack_traces());
        assert_eq!(analysis.stack_trace_lines, 4);
    }

    #[test]
    fn test_json_detection() {
        let lines = vec![
            "{\"name\": \"test\", \"value\": 42}".to_string(),
            "Processing...".to_string(),
        ];

        let analysis = ContentAnalysis::analyze(&lines);
        assert!(analysis.appears_json);
    }

    #[test]
    fn test_log_detection() {
        let lines = vec![
            "[INFO] Starting application".to_string(),
            "2024-01-15T10:30:00Z Processing request".to_string(),
            "debug: entering function".to_string(),
        ];

        let analysis = ContentAnalysis::analyze(&lines);
        assert!(analysis.appears_log);
    }

    #[test]
    fn test_format_summary() {
        let analysis = ContentAnalysis {
            line_count: 1500,
            file_count: Some(42),
            error_count: 3,
            warning_count: 15,
            has_progress_output: true,
            stack_trace_lines: 20,
            appears_json: false,
            appears_log: true,
        };

        let summary = analysis.format_summary();
        assert!(summary.contains("1500 lines"));
        assert!(summary.contains("42 files"));
        assert!(summary.contains("3 errors"));
        assert!(summary.contains("15 warnings"));
        assert!(summary.contains("20 stack trace lines"));
        assert!(summary.contains("progress output detected"));
    }

    #[test]
    fn test_format_summary_singular() {
        let analysis = ContentAnalysis {
            line_count: 100,
            file_count: None,
            error_count: 1,
            warning_count: 1,
            has_progress_output: false,
            stack_trace_lines: 0,
            appears_json: false,
            appears_log: false,
        };

        let summary = analysis.format_summary();
        assert!(summary.contains("1 error"));
        assert!(summary.contains("1 warning"));
        // Should not have plural "s"
        assert!(!summary.contains("errors"));
        assert!(!summary.contains("warnings"));
    }

    #[test]
    fn test_is_file_path() {
        // Unix paths
        assert!(is_file_path("/home/user/file.txt"));
        assert!(is_file_path("/etc/config"));

        // Relative paths
        assert!(is_file_path("src/main.rs"));
        assert!(is_file_path("./config/settings.yaml"));

        // Windows paths
        assert!(is_file_path("C:\\Users\\test"));
        assert!(is_file_path("D:/Projects/code"));

        // File extensions
        assert!(is_file_path("main.rs"));
        assert!(is_file_path("config.json"));

        // Not file paths
        assert!(!is_file_path("Hello world"));
        assert!(!is_file_path("https://example.com/page"));
        assert!(!is_file_path(""));
        assert!(!is_file_path("a"));
    }

    #[test]
    fn test_contains_percentage() {
        assert!(contains_percentage("50%"));
        assert!(contains_percentage("Progress: 100%"));
        assert!(contains_percentage("Downloaded 75.5%"));

        assert!(!contains_percentage("no percentage here"));
        assert!(!contains_percentage("%invalid")); // % not preceded by digit
    }

    #[test]
    fn test_serialization_roundtrip() {
        let analysis = ContentAnalysis {
            line_count: 100,
            file_count: Some(10),
            error_count: 5,
            warning_count: 3,
            has_progress_output: true,
            stack_trace_lines: 2,
            appears_json: true,
            appears_log: false,
        };

        let json = serde_json::to_string(&analysis);
        assert!(json.is_ok());

        let json_str = json.ok().unwrap_or_default();
        let deserialized: Result<ContentAnalysis, _> = serde_json::from_str(&json_str);
        assert!(deserialized.is_ok());

        if let Ok(d) = deserialized {
            assert_eq!(d, analysis);
        }
    }

    #[test]
    fn test_default() {
        let analysis = ContentAnalysis::default();
        assert_eq!(analysis.line_count, 0);
        assert_eq!(analysis.error_count, 0);
        assert_eq!(analysis.warning_count, 0);
        assert!(!analysis.has_progress_output);
        assert!(analysis.file_count.is_none());
        assert_eq!(analysis.stack_trace_lines, 0);
        assert!(!analysis.appears_json);
        assert!(!analysis.appears_log);
    }

    #[test]
    fn test_mixed_content() {
        let lines = vec![
            "[INFO] 2024-01-15 Starting build".to_string(),
            "Compiling project 50%".to_string(),
            "warning: unused import".to_string(),
            "error: type mismatch".to_string(),
            "/src/main.rs".to_string(),
            "/src/lib.rs".to_string(),
            "/src/utils.rs".to_string(),
            "    at main (src/main.rs:42:10)".to_string(),
            "{\"result\": \"ok\"}".to_string(),
        ];

        let analysis = ContentAnalysis::analyze(&lines);

        assert_eq!(analysis.line_count, 9);
        assert!(analysis.has_progress_output);
        assert_eq!(analysis.warning_count, 1);
        assert_eq!(analysis.error_count, 1);
        assert!(analysis.is_directory_listing());
        assert_eq!(analysis.file_count, Some(3));
        assert!(analysis.has_stack_traces());
        assert!(analysis.appears_json);
        assert!(analysis.appears_log);
    }

    /// Multi-byte characters of every width, for the char-boundary tests: an
    /// em dash (3 bytes), a CJK ideograph (3), an emoji (4), and a letter
    /// with a combining acute accent (1 + 2, two `char`s).
    const MULTI_BYTE: [&str; 4] = ["—", "中", "😀", "e\u{301}"];

    /// The line whose em dash straddled byte 10 and panicked `is_log_line`
    /// inside a live `ai --ah-lite claude` session (2026-10-31).
    #[test]
    fn log_detection_survives_the_em_dash_line_that_aborted_a_session() {
        let line = "> issuer — under `services.isonim-web.*`. The two can run on one machine and";

        assert!(!is_log_line(line));
        let analysis = ContentAnalysis::analyze(&[line.to_string()]);
        assert_eq!(analysis.line_count, 1);
        assert!(!analysis.appears_log);
    }

    /// A multi-byte character at every offset around the ten-character
    /// timestamp prefix `is_log_line` inspects, with and without a date in
    /// front of it, through the whole analysis.
    #[test]
    fn analysis_survives_multi_byte_characters_at_every_offset() {
        for ch in MULTI_BYTE {
            for offset in 0..=14 {
                let line = format!("{}{ch}{}", "x".repeat(offset), "y".repeat(16));
                assert!(!is_log_line(&line), "{line:?} is not a log line");
                let analysis = ContentAnalysis::analyze(std::slice::from_ref(&line));
                assert_eq!(analysis.line_count, 1, "{line:?}");

                // A date before the character is still detected wherever
                // the character falls, inside the prefix or past it.
                let dated = format!("2024-01-{}{ch}{}", "1".repeat(offset), "z".repeat(4));
                assert!(is_log_line(&dated), "{dated:?} is a log line");
            }
        }
    }

    /// Ten characters are a full timestamp prefix; ten bytes are not.
    #[test]
    fn log_prefix_is_counted_in_characters_not_bytes() {
        // Nine characters, eleven bytes: too short for a date.
        assert!(!is_log_line("2024-01-—"));
        // Ten characters, the last one multi-byte.
        assert!(is_log_line("2024-01-1中"));
        // Ten characters with a combining mark counted as its own `char`.
        assert!(is_log_line("2024-01-e\u{301}"));
    }

    /// The byte-pair scans for `50%` and `:42` match only ASCII pairs, so a
    /// multi-byte character next to `%` or `:` is never taken for a digit.
    #[test]
    fn percentage_and_line_number_scans_ignore_multi_byte_neighbours() {
        for ch in MULTI_BYTE {
            assert!(!contains_percentage(&format!("{ch}%")));
            assert!(contains_percentage(&format!("{ch}5%")));
            assert!(!contains_line_number(&format!(":{ch}")));
            assert!(contains_line_number(&format!("{ch}:4{ch}")));
        }
        assert!(!contains_percentage("%"));
        assert!(!contains_line_number(":"));
    }
}
