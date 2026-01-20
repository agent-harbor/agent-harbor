// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Output formatting for lint diagnostics.
//!
//! This module provides formatting utilities for displaying lint results in
//! different formats suitable for human consumption or CI tool parsing.
//!
//! # Output Formats
//!
//! ## Human Format (default)
//!
//! The human format displays diagnostics with colored severity indicators and
//! a summary line at the end:
//!
//! ```text
//! src/tests.rs:42: [ERROR] R001: Test function has no doc comment (my_crate/test:tests::my_test)
//! src/tests.rs:58: [WARNING] R002: Doc comment exists but missing summary line (my_crate/test:tests::other)
//!
//! 2 errors, 1 warning
//! ```
//!
//! ## JSON Format
//!
//! The JSON format outputs a structured object containing all diagnostics and
//! a summary, suitable for parsing by CI tools:
//!
//! ```json
//! {
//!   "diagnostics": [
//!     {
//!       "rule_id": "R001",
//!       "message": "Test function has no doc comment",
//!       "severity": "error",
//!       "file": "src/tests.rs",
//!       "line": 42,
//!       "test_id": "my_crate/test:tests::my_test"
//!     }
//!   ],
//!   "summary": {
//!     "errors": 2,
//!     "warnings": 1
//!   }
//! }
//! ```
//!
//! # Example
//!
//! ```rust
//! use cargo_test_catalog::lint::{LintResult, LintDiagnostic, LintSeverity};
//! use cargo_test_catalog::lint::output::{OutputFormat, format_diagnostics};
//!
//! let mut result = LintResult::new();
//! result.add_diagnostic(LintDiagnostic::with_location(
//!     "R001",
//!     "Test function has no doc comment",
//!     LintSeverity::Error,
//!     Some("src/tests.rs".to_string()),
//!     Some(42),
//!     "my_crate/test:tests::my_test",
//! ));
//!
//! // Format for human consumption
//! let human_output = format_diagnostics(&result, OutputFormat::Human);
//! println!("{}", human_output);
//!
//! // Format for CI parsing
//! let json_output = format_diagnostics(&result, OutputFormat::Json);
//! println!("{}", json_output);
//! ```

use serde::Serialize;

use crate::lint::{LintDiagnostic, LintResult, LintSeverity};

// =============================================================================
// OutputFormat
// =============================================================================

/// Output format for lint diagnostics.
///
/// Determines how lint results are formatted for display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputFormat {
    /// Human-readable format with optional colors.
    ///
    /// This format displays each diagnostic on its own line with location,
    /// severity, rule ID, message, and test ID. A summary line is appended
    /// at the end.
    ///
    /// Example output:
    /// ```text
    /// src/tests.rs:42: [ERROR] R001: message (test_id)
    ///
    /// 1 error, 0 warnings
    /// ```
    #[default]
    Human,

    /// JSON format for CI/tool consumption.
    ///
    /// This format outputs a JSON object containing an array of diagnostics
    /// and a summary object with error/warning counts.
    ///
    /// Example output:
    /// ```json
    /// {"diagnostics": [...], "summary": {"errors": 1, "warnings": 0}}
    /// ```
    Json,
}

impl std::str::FromStr for OutputFormat {
    type Err = anyhow::Error;

    /// Parse an output format from a string.
    ///
    /// Accepts case-insensitive strings: "human", "json".
    ///
    /// # Arguments
    ///
    /// * `s` - The format string to parse.
    ///
    /// # Returns
    ///
    /// The corresponding `OutputFormat` variant, or an error for unknown formats.
    ///
    /// # Example
    ///
    /// ```
    /// use std::str::FromStr;
    /// use cargo_test_catalog::lint::output::OutputFormat;
    ///
    /// assert_eq!(OutputFormat::from_str("human").unwrap(), OutputFormat::Human);
    /// assert_eq!(OutputFormat::from_str("JSON").unwrap(), OutputFormat::Json);
    /// ```
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "human" => Ok(Self::Human),
            "json" => Ok(Self::Json),
            _ => anyhow::bail!(
                "Unsupported output format: '{}'. Supported formats: human, json",
                s
            ),
        }
    }
}

impl std::fmt::Display for OutputFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OutputFormat::Human => write!(f, "human"),
            OutputFormat::Json => write!(f, "json"),
        }
    }
}

// =============================================================================
// JSON Output Structures
// =============================================================================

/// JSON output structure for lint results.
///
/// This structure wraps the lint diagnostics and summary in a format
/// suitable for JSON serialization and CI tool consumption.
#[derive(Debug, Clone, Serialize)]
pub struct JsonOutput {
    /// All diagnostics from the lint run.
    pub diagnostics: Vec<LintDiagnostic>,

    /// Summary counts of errors and warnings.
    pub summary: JsonSummary,
}

/// Summary counts for JSON output.
#[derive(Debug, Clone, Serialize)]
pub struct JsonSummary {
    /// Number of error-level diagnostics.
    pub errors: usize,

    /// Number of warning-level diagnostics.
    pub warnings: usize,
}

impl JsonOutput {
    /// Create a new JSON output from a lint result.
    pub fn from_result(result: &LintResult) -> Self {
        Self {
            diagnostics: result.diagnostics.clone(),
            summary: JsonSummary {
                errors: result.error_count(),
                warnings: result.warning_count(),
            },
        }
    }
}

// =============================================================================
// Formatting Functions
// =============================================================================

/// Format lint diagnostics according to the specified output format.
///
/// This is the main entry point for formatting lint results. It dispatches
/// to the appropriate formatting function based on the output format.
///
/// # Arguments
///
/// * `result` - The lint result containing diagnostics to format.
/// * `format` - The output format to use.
///
/// # Returns
///
/// The formatted output as a string.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::LintResult;
/// use cargo_test_catalog::lint::output::{OutputFormat, format_diagnostics};
///
/// let result = LintResult::new();
/// let output = format_diagnostics(&result, OutputFormat::Human);
/// assert!(output.contains("0 errors, 0 warnings"));
/// ```
pub fn format_diagnostics(result: &LintResult, format: OutputFormat) -> String {
    match format {
        OutputFormat::Human => format_human(result),
        OutputFormat::Json => format_json(result),
    }
}

/// Format lint results in human-readable format.
///
/// This format displays each diagnostic on its own line with the following structure:
/// ```text
/// file:line: [SEVERITY] rule_id: message (test_id)
/// ```
///
/// A summary line is appended at the end showing the error and warning counts.
///
/// # Arguments
///
/// * `result` - The lint result containing diagnostics to format.
///
/// # Returns
///
/// The human-readable formatted output as a string.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::{LintResult, LintDiagnostic, LintSeverity};
/// use cargo_test_catalog::lint::output::format_human;
///
/// let mut result = LintResult::new();
/// result.add_diagnostic(LintDiagnostic::with_location(
///     "R001",
///     "Test function has no doc comment",
///     LintSeverity::Error,
///     Some("src/lib.rs".to_string()),
///     Some(42),
///     "pkg/lib:pkg::test_foo",
/// ));
///
/// let output = format_human(&result);
/// assert!(output.contains("src/lib.rs:42"));
/// assert!(output.contains("[ERROR]"));
/// assert!(output.contains("R001"));
/// assert!(output.contains("1 error, 0 warnings"));
/// ```
pub fn format_human(result: &LintResult) -> String {
    let mut output = String::new();

    // Format each diagnostic
    for diagnostic in &result.diagnostics {
        output.push_str(&format_diagnostic_human(diagnostic));
        output.push('\n');
    }

    // Add summary line with blank line separator if there were diagnostics
    if !result.diagnostics.is_empty() {
        output.push('\n');
    }
    output.push_str(&format_summary_human(
        result.error_count(),
        result.warning_count(),
    ));
    output.push('\n');

    output
}

/// Format a single diagnostic in human-readable format.
///
/// Format: `file:line: [SEVERITY] rule_id: message (test_id)`
///
/// Uses ANSI color codes for severity:
/// - ERROR: Red
/// - WARNING: Yellow
///
/// # Arguments
///
/// * `diagnostic` - The diagnostic to format.
///
/// # Returns
///
/// The formatted diagnostic line (without trailing newline).
fn format_diagnostic_human(diagnostic: &LintDiagnostic) -> String {
    let location = diagnostic.location_string();
    let severity_str = format_severity_human(diagnostic.severity);

    format!(
        "{}: {} {}: {} ({})",
        location, severity_str, diagnostic.rule_id, diagnostic.message, diagnostic.test_id
    )
}

/// Format a severity level with optional ANSI colors.
///
/// Returns colored text if stdout is a terminal, plain text otherwise.
///
/// # Arguments
///
/// * `severity` - The severity level to format.
///
/// # Returns
///
/// The formatted severity string with brackets.
fn format_severity_human(severity: LintSeverity) -> String {
    // Check if we should use colors (stdout is a tty)
    // For now, always use plain text to keep output predictable in tests
    // A future enhancement could detect tty and add ANSI codes
    match severity {
        LintSeverity::Error => "[ERROR]".to_string(),
        LintSeverity::Warning => "[WARNING]".to_string(),
    }
}

/// Format the summary line for human output.
///
/// Produces grammatically correct output:
/// - "0 errors, 0 warnings"
/// - "1 error, 0 warnings"
/// - "0 errors, 1 warning"
/// - "2 errors, 3 warnings"
///
/// # Arguments
///
/// * `errors` - Number of error-level diagnostics.
/// * `warnings` - Number of warning-level diagnostics.
///
/// # Returns
///
/// The formatted summary string.
pub fn format_summary_human(errors: usize, warnings: usize) -> String {
    let error_word = if errors == 1 { "error" } else { "errors" };
    let warning_word = if warnings == 1 { "warning" } else { "warnings" };

    format!("{} {}, {} {}", errors, error_word, warnings, warning_word)
}

/// Format lint results as JSON.
///
/// Produces a JSON object with the following structure:
/// ```json
/// {
///   "diagnostics": [
///     {
///       "rule_id": "R001",
///       "message": "...",
///       "severity": "error",
///       "file": "...",
///       "line": 42,
///       "test_id": "..."
///     }
///   ],
///   "summary": {
///     "errors": 1,
///     "warnings": 0
///   }
/// }
/// ```
///
/// # Arguments
///
/// * `result` - The lint result containing diagnostics to format.
///
/// # Returns
///
/// The JSON-formatted output as a string.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::LintResult;
/// use cargo_test_catalog::lint::output::format_json;
///
/// let result = LintResult::new();
/// let output = format_json(&result);
///
/// // Verify it's valid JSON
/// let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();
/// assert!(parsed.get("diagnostics").is_some());
/// assert!(parsed.get("summary").is_some());
/// ```
pub fn format_json(result: &LintResult) -> String {
    let json_output = JsonOutput::from_result(result);

    // Use pretty-printing for readability
    serde_json::to_string_pretty(&json_output).unwrap_or_else(|e| {
        // This should never happen since our types are all serializable,
        // but provide a fallback just in case
        format!("{{\"error\": \"Failed to serialize output: {}\"}}", e)
    })
}

// =============================================================================
// Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // =========================================================================
    // OutputFormat Tests
    // =========================================================================

    /// Verifies OutputFormat parses human case-insensitively.
    #[test]
    fn test_output_format_from_str_human() {
        assert_eq!(
            "human".parse::<OutputFormat>().unwrap(),
            OutputFormat::Human
        );
        assert_eq!(
            "HUMAN".parse::<OutputFormat>().unwrap(),
            OutputFormat::Human
        );
        assert_eq!(
            "Human".parse::<OutputFormat>().unwrap(),
            OutputFormat::Human
        );
    }

    /// Verifies OutputFormat parses json case-insensitively.
    #[test]
    fn test_output_format_from_str_json() {
        assert_eq!("json".parse::<OutputFormat>().unwrap(), OutputFormat::Json);
        assert_eq!("JSON".parse::<OutputFormat>().unwrap(), OutputFormat::Json);
        assert_eq!("Json".parse::<OutputFormat>().unwrap(), OutputFormat::Json);
    }

    /// Verifies OutputFormat rejects invalid format names.
    #[test]
    fn test_output_format_from_str_invalid() {
        let result = "xml".parse::<OutputFormat>();
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Unsupported output format"));
    }

    /// Verifies OutputFormat Display produces lowercase names.
    #[test]
    fn test_output_format_display() {
        assert_eq!(format!("{}", OutputFormat::Human), "human");
        assert_eq!(format!("{}", OutputFormat::Json), "json");
    }

    /// Verifies OutputFormat::default is Human.
    #[test]
    fn test_output_format_default() {
        assert_eq!(OutputFormat::default(), OutputFormat::Human);
    }

    // =========================================================================
    // Human Format Tests
    // =========================================================================

    /// Verifies human format shows zero counts for empty result.
    #[test]
    fn test_format_human_empty() {
        let result = LintResult::new();
        let output = format_human(&result);

        assert!(output.contains("0 errors, 0 warnings"));
    }

    /// Verifies human format displays error with file, line, rule, message.
    #[test]
    fn test_format_human_single_error() {
        let mut result = LintResult::new();
        result.add_diagnostic(LintDiagnostic::with_location(
            "R001",
            "Test function has no doc comment",
            LintSeverity::Error,
            Some("src/lib.rs".to_string()),
            Some(42),
            "pkg/lib:pkg::test_foo",
        ));

        let output = format_human(&result);

        assert!(output.contains("src/lib.rs:42"));
        assert!(output.contains("[ERROR]"));
        assert!(output.contains("R001"));
        assert!(output.contains("Test function has no doc comment"));
        assert!(output.contains("pkg/lib:pkg::test_foo"));
        assert!(output.contains("1 error, 0 warnings"));
    }

    /// Verifies human format displays warning with correct tag.
    #[test]
    fn test_format_human_single_warning() {
        let mut result = LintResult::new();
        result.add_diagnostic(LintDiagnostic::with_location(
            "R002",
            "Doc comment exists but missing summary line",
            LintSeverity::Warning,
            Some("src/lib.rs".to_string()),
            Some(58),
            "pkg/lib:pkg::test_bar",
        ));

        let output = format_human(&result);

        assert!(output.contains("[WARNING]"));
        assert!(output.contains("R002"));
        assert!(output.contains("0 errors, 1 warning"));
    }

    /// Verifies human format handles mixed errors and warnings.
    #[test]
    fn test_format_human_mixed() {
        let mut result = LintResult::new();
        result.add_diagnostic(LintDiagnostic::with_location(
            "R001",
            "Test function has no doc comment",
            LintSeverity::Error,
            Some("src/tests.rs".to_string()),
            Some(42),
            "my_crate/test:tests::my_test",
        ));
        result.add_diagnostic(LintDiagnostic::with_location(
            "R002",
            "Doc comment exists but missing summary line",
            LintSeverity::Warning,
            Some("src/tests.rs".to_string()),
            Some(58),
            "my_crate/test:tests::other",
        ));

        let output = format_human(&result);

        assert!(output.contains("[ERROR]"));
        assert!(output.contains("[WARNING]"));
        assert!(output.contains("1 error, 1 warning"));
    }

    /// Verifies human format shows unknown for missing location.
    #[test]
    fn test_format_human_no_location() {
        let mut result = LintResult::new();
        result.add_diagnostic(LintDiagnostic::with_location(
            "R001",
            "Test function has no doc comment",
            LintSeverity::Error,
            None,
            None,
            "pkg/lib:pkg::test_foo",
        ));

        let output = format_human(&result);

        assert!(output.contains("<unknown>:"));
    }

    /// Verifies human format counts multiple errors correctly.
    #[test]
    fn test_format_human_multiple_errors() {
        let mut result = LintResult::new();
        for i in 1..=3 {
            result.add_diagnostic(LintDiagnostic::with_location(
                "R001",
                &format!("Error {}", i),
                LintSeverity::Error,
                Some("src/lib.rs".to_string()),
                Some(i * 10),
                &format!("pkg/lib:pkg::test_{}", i),
            ));
        }

        let output = format_human(&result);

        assert!(output.contains("3 errors, 0 warnings"));
    }

    /// Verifies human format counts multiple warnings correctly.
    #[test]
    fn test_format_human_multiple_warnings() {
        let mut result = LintResult::new();
        for i in 1..=5 {
            result.add_diagnostic(LintDiagnostic::with_location(
                "R002",
                &format!("Warning {}", i),
                LintSeverity::Warning,
                Some("src/lib.rs".to_string()),
                Some(i * 10),
                &format!("pkg/lib:pkg::test_{}", i),
            ));
        }

        let output = format_human(&result);

        assert!(output.contains("0 errors, 5 warnings"));
    }

    // =========================================================================
    // Summary Format Tests
    // =========================================================================

    /// Verifies summary shows zero counts correctly.
    #[test]
    fn test_format_summary_human_zero() {
        assert_eq!(format_summary_human(0, 0), "0 errors, 0 warnings");
    }

    /// Verifies summary uses singular error for count of 1.
    #[test]
    fn test_format_summary_human_singular_error() {
        assert_eq!(format_summary_human(1, 0), "1 error, 0 warnings");
    }

    /// Verifies summary uses singular warning for count of 1.
    #[test]
    fn test_format_summary_human_singular_warning() {
        assert_eq!(format_summary_human(0, 1), "0 errors, 1 warning");
    }

    /// Verifies summary uses singular for both when counts are 1.
    #[test]
    fn test_format_summary_human_both_singular() {
        assert_eq!(format_summary_human(1, 1), "1 error, 1 warning");
    }

    /// Verifies summary uses plural when counts are greater than 1.
    #[test]
    fn test_format_summary_human_plural() {
        assert_eq!(format_summary_human(2, 3), "2 errors, 3 warnings");
    }

    // =========================================================================
    // JSON Format Tests
    // =========================================================================

    /// Verifies JSON format produces valid output for empty result.
    #[test]
    fn test_format_json_empty() {
        let result = LintResult::new();
        let output = format_json(&result);

        // Parse and verify structure
        let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();

        assert!(parsed.get("diagnostics").is_some());
        assert!(parsed["diagnostics"].is_array());
        assert_eq!(parsed["diagnostics"].as_array().unwrap().len(), 0);

        assert!(parsed.get("summary").is_some());
        assert_eq!(parsed["summary"]["errors"], 0);
        assert_eq!(parsed["summary"]["warnings"], 0);
    }

    /// Verifies JSON format includes all diagnostic fields.
    #[test]
    fn test_format_json_with_diagnostics() {
        let mut result = LintResult::new();
        result.add_diagnostic(LintDiagnostic::with_location(
            "R001",
            "Test function has no doc comment",
            LintSeverity::Error,
            Some("src/lib.rs".to_string()),
            Some(42),
            "pkg/lib:pkg::test_foo",
        ));

        let output = format_json(&result);

        // Parse and verify structure
        let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();

        let diagnostics = parsed["diagnostics"].as_array().unwrap();
        assert_eq!(diagnostics.len(), 1);

        let diag = &diagnostics[0];
        assert_eq!(diag["rule_id"], "R001");
        assert_eq!(diag["message"], "Test function has no doc comment");
        assert_eq!(diag["severity"], "error");
        assert_eq!(diag["file"], "src/lib.rs");
        assert_eq!(diag["line"], 42);
        assert_eq!(diag["test_id"], "pkg/lib:pkg::test_foo");

        assert_eq!(parsed["summary"]["errors"], 1);
        assert_eq!(parsed["summary"]["warnings"], 0);
    }

    /// Verifies JSON format counts errors and warnings separately.
    #[test]
    fn test_format_json_mixed_severities() {
        let mut result = LintResult::new();
        result.add_diagnostic(LintDiagnostic::with_location(
            "R001",
            "Error message",
            LintSeverity::Error,
            Some("src/lib.rs".to_string()),
            Some(10),
            "test1",
        ));
        result.add_diagnostic(LintDiagnostic::with_location(
            "R002",
            "Warning message",
            LintSeverity::Warning,
            Some("src/lib.rs".to_string()),
            Some(20),
            "test2",
        ));

        let output = format_json(&result);

        let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();

        assert_eq!(parsed["summary"]["errors"], 1);
        assert_eq!(parsed["summary"]["warnings"], 1);
    }

    /// Verifies JSON format omits file and line when not present.
    #[test]
    fn test_format_json_no_location() {
        let mut result = LintResult::new();
        result.add_diagnostic(LintDiagnostic::with_location(
            "R001",
            "Test function has no doc comment",
            LintSeverity::Error,
            None,
            None,
            "pkg/lib:pkg::test_foo",
        ));

        let output = format_json(&result);

        let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();

        let diag = &parsed["diagnostics"][0];

        // file and line should be omitted when None (due to skip_serializing_if)
        assert!(diag.get("file").is_none());
        assert!(diag.get("line").is_none());
    }

    // =========================================================================
    // format_diagnostics Dispatch Tests
    // =========================================================================

    /// Verifies format_diagnostics dispatches to human formatter.
    #[test]
    fn test_format_diagnostics_human() {
        let result = LintResult::new();
        let output = format_diagnostics(&result, OutputFormat::Human);

        assert!(output.contains("0 errors, 0 warnings"));
    }

    /// Verifies format_diagnostics dispatches to JSON formatter.
    #[test]
    fn test_format_diagnostics_json() {
        let result = LintResult::new();
        let output = format_diagnostics(&result, OutputFormat::Json);

        // Should be valid JSON
        let parsed: Result<serde_json::Value, _> = serde_json::from_str(&output);
        assert!(parsed.is_ok());
    }

    // =========================================================================
    // JsonOutput Tests
    // =========================================================================

    /// Verifies JsonOutput::from_result converts LintResult correctly.
    #[test]
    fn test_json_output_from_result() {
        let mut result = LintResult::new();
        result.add_diagnostic(LintDiagnostic::with_location(
            "R001",
            "Error",
            LintSeverity::Error,
            None,
            None,
            "test",
        ));
        result.add_diagnostic(LintDiagnostic::with_location(
            "R002",
            "Warning",
            LintSeverity::Warning,
            None,
            None,
            "test",
        ));

        let json_output = JsonOutput::from_result(&result);

        assert_eq!(json_output.diagnostics.len(), 2);
        assert_eq!(json_output.summary.errors, 1);
        assert_eq!(json_output.summary.warnings, 1);
    }
}
