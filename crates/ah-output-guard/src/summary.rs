// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Output summary generation for agent consumption.
//!
//! This module provides [`OutputSummary`] which generates agent-friendly summaries
//! of truncated output. These summaries include head/tail samples, statistics,
//! and information about where the full output can be found.
//!
//! # Design
//!
//! The summary is designed to maximize the usefulness of limited context space:
//!
//! - **Head lines**: The first N lines, which often contain setup/header info
//! - **Tail lines**: The last N lines, which often contain results/errors
//! - **Statistics**: Line count, byte count, error/warning counts
//! - **Redirect path**: Where the full output was saved
//!
//! # Example
//!
//! ```
//! use ah_output_guard::{OutputSummary, ContentAnalysis};
//! use std::path::PathBuf;
//!
//! let summary = OutputSummary {
//!     head_lines: vec!["Building project...".to_string(), "Compiling...".to_string()],
//!     tail_lines: vec!["Build complete".to_string(), "0 errors, 2 warnings".to_string()],
//!     total_lines: 500,
//!     total_bytes: 25000,
//!     truncated: true,
//!     redirect_path: Some(PathBuf::from("/tmp/build-output.log")),
//!     content_analysis: ContentAnalysis::default(),
//! };
//!
//! let formatted = summary.format_for_agent();
//! assert!(formatted.contains("truncated"));
//! assert!(formatted.contains("500 lines"));
//! ```

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::analysis::ContentAnalysis;
use crate::redirect::format_bytes;

/// Summary of output that was processed by the output guard.
///
/// This struct contains all the information needed to present a useful
/// summary to an agent when output was truncated due to size limits.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OutputSummary {
    /// The first N lines of output (head).
    pub head_lines: Vec<String>,

    /// The last N lines of output (tail).
    pub tail_lines: Vec<String>,

    /// Total number of lines in the original output.
    pub total_lines: usize,

    /// Total number of bytes in the original output.
    pub total_bytes: usize,

    /// Whether the output was truncated (exceeded limits).
    pub truncated: bool,

    /// Path to the file containing the full output, if redirected.
    pub redirect_path: Option<PathBuf>,

    /// Analysis of the output content.
    pub content_analysis: ContentAnalysis,
}

impl OutputSummary {
    /// Creates a new output summary for non-truncated output.
    ///
    /// This is used when the output fit within the configured limits
    /// and no truncation was necessary.
    #[must_use]
    pub fn passthrough(lines: Vec<String>, total_bytes: usize) -> Self {
        let content_analysis = ContentAnalysis::analyze(&lines);
        let total_lines = lines.len();

        Self {
            head_lines: lines.clone(),
            tail_lines: Vec::new(),
            total_lines,
            total_bytes,
            truncated: false,
            redirect_path: None,
            content_analysis,
        }
    }

    /// Formats the summary for inclusion in an agent's context.
    ///
    /// The format is designed to be:
    /// - Informative about what was truncated
    /// - Include the most useful parts of the output
    /// - Provide actionable information (file path for full output)
    ///
    /// # Format
    ///
    /// ```text
    /// [OUTPUT SUMMARY: {total_lines} lines, {total_bytes} truncated]
    /// Analysis: {content_analysis}
    ///
    /// === HEAD ({n} lines) ===
    /// {head lines}
    ///
    /// === TAIL ({n} lines) ===
    /// {tail lines}
    ///
    /// Full output: {redirect_path}
    /// ```
    #[must_use]
    pub fn format_for_agent(&self) -> String {
        let mut output = String::new();

        // Header with summary info
        if self.truncated {
            output.push_str(&format!(
                "[OUTPUT SUMMARY: {} lines, {} truncated]\n",
                self.total_lines,
                format_bytes(self.total_bytes)
            ));
        } else {
            output.push_str(&format!(
                "[OUTPUT: {} lines, {}]\n",
                self.total_lines,
                format_bytes(self.total_bytes)
            ));
        }

        // Content analysis summary if we have useful info
        let analysis_summary = self.content_analysis.format_summary();
        if !analysis_summary.is_empty()
            && (self.content_analysis.has_errors()
                || self.content_analysis.has_warnings()
                || self.content_analysis.is_directory_listing()
                || self.content_analysis.has_stack_traces())
        {
            output.push_str(&format!("Analysis: {analysis_summary}\n"));
        }

        output.push('\n');

        // Head lines
        if !self.head_lines.is_empty() {
            if self.truncated {
                output.push_str(&format!("=== HEAD ({} lines) ===\n", self.head_lines.len()));
            }
            for line in &self.head_lines {
                output.push_str(line);
                output.push('\n');
            }
        }

        // Truncation indicator and tail lines
        if self.truncated && !self.tail_lines.is_empty() {
            let skipped = self
                .total_lines
                .saturating_sub(self.head_lines.len())
                .saturating_sub(self.tail_lines.len());

            if skipped > 0 {
                output.push_str(&format!("\n... ({skipped} lines omitted) ...\n\n"));
            }

            output.push_str(&format!("=== TAIL ({} lines) ===\n", self.tail_lines.len()));
            for line in &self.tail_lines {
                output.push_str(line);
                output.push('\n');
            }
        }

        // Redirect path info
        if let Some(ref path) = self.redirect_path {
            output.push_str(&format!("\nFull output: {}\n", path.display()));
        }

        output
    }

    /// Formats a minimal summary suitable for very constrained contexts.
    ///
    /// This provides just the essential information in a single line.
    #[must_use]
    pub fn format_minimal(&self) -> String {
        let mut parts = Vec::new();

        parts.push(format!("{} lines", self.total_lines));
        parts.push(format_bytes(self.total_bytes));

        if self.truncated {
            parts.push("truncated".to_string());
        }

        if self.content_analysis.error_count > 0 {
            parts.push(format!("{} errors", self.content_analysis.error_count));
        }

        if self.content_analysis.warning_count > 0 {
            parts.push(format!("{} warnings", self.content_analysis.warning_count));
        }

        if let Some(ref path) = self.redirect_path {
            parts.push(format!("see: {}", path.display()));
        }

        format!("[{}]", parts.join(", "))
    }

    /// Returns true if the output was truncated.
    #[must_use]
    pub fn was_truncated(&self) -> bool {
        self.truncated
    }

    /// Returns the number of lines that were omitted.
    #[must_use]
    pub fn omitted_lines(&self) -> usize {
        if !self.truncated {
            return 0;
        }

        self.total_lines
            .saturating_sub(self.head_lines.len())
            .saturating_sub(self.tail_lines.len())
    }

    /// Returns true if errors were detected in the output.
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.content_analysis.has_errors()
    }

    /// Returns true if warnings were detected in the output.
    #[must_use]
    pub fn has_warnings(&self) -> bool {
        self.content_analysis.has_warnings()
    }

    /// Creates a summary for empty output.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            head_lines: Vec::new(),
            tail_lines: Vec::new(),
            total_lines: 0,
            total_bytes: 0,
            truncated: false,
            redirect_path: None,
            content_analysis: ContentAnalysis::default(),
        }
    }
}

/// Builder for constructing output summaries incrementally.
///
/// This is useful when the full output is not available at once,
/// such as when processing streaming output.
#[derive(Debug, Clone)]
pub struct OutputSummaryBuilder {
    head_lines: Vec<String>,
    head_capacity: usize,
    tail_buffer: crate::buffer::RingBuffer,
    total_lines: usize,
    total_bytes: usize,
    redirect_path: Option<PathBuf>,
    /// All lines for analysis (only kept if output fits in limits)
    all_lines: Option<Vec<String>>,
    /// Whether we've exceeded the head capacity
    head_full: bool,
}

impl OutputSummaryBuilder {
    /// Creates a new summary builder with the specified head and tail capacities.
    ///
    /// # Arguments
    ///
    /// * `head_lines` - Maximum number of head lines to keep
    /// * `tail_lines` - Maximum number of tail lines to keep
    #[must_use]
    pub fn new(head_lines: usize, tail_lines: usize) -> Self {
        Self {
            head_lines: Vec::with_capacity(head_lines),
            head_capacity: head_lines,
            tail_buffer: crate::buffer::RingBuffer::new(tail_lines),
            total_lines: 0,
            total_bytes: 0,
            redirect_path: None,
            all_lines: Some(Vec::new()),
            head_full: false,
        }
    }

    /// Adds a line to the summary.
    ///
    /// The line will be added to the head if there's room, otherwise
    /// it's added to the tail ring buffer.
    pub fn add_line(&mut self, line: String) {
        let line_bytes = line.len() + 1; // +1 for newline
        self.total_bytes = self.total_bytes.saturating_add(line_bytes);
        self.total_lines += 1;

        // Track all lines if we haven't truncated yet
        if let Some(ref mut all) = self.all_lines {
            all.push(line.clone());
        }

        if !self.head_full {
            if self.head_lines.len() < self.head_capacity {
                self.head_lines.push(line);
            } else {
                self.head_full = true;
                self.tail_buffer.push(line);
            }
        } else {
            self.tail_buffer.push(line);
        }
    }

    /// Sets the redirect path for the full output file.
    pub fn set_redirect_path(&mut self, path: PathBuf) {
        self.redirect_path = Some(path);
        // Once we start redirecting, we don't need to track all lines
        self.all_lines = None;
    }

    /// Adds to the byte count without adding a line.
    ///
    /// This is useful when tracking bytes that were written to the redirect
    /// file but not processed as lines.
    pub fn add_bytes(&mut self, bytes: usize) {
        self.total_bytes = self.total_bytes.saturating_add(bytes);
    }

    /// Builds the final output summary.
    #[must_use]
    pub fn build(self) -> OutputSummary {
        let truncated = self.head_full || self.redirect_path.is_some();

        // Use all_lines for analysis if available (non-truncated case)
        // Otherwise analyze head + tail
        let content_analysis = if let Some(ref all) = self.all_lines {
            ContentAnalysis::analyze(all)
        } else {
            // Combine head and tail for analysis
            let mut combined: Vec<String> = self.head_lines.clone();
            combined.extend(self.tail_buffer.lines().cloned());
            ContentAnalysis::analyze(&combined)
        };

        let tail_lines: Vec<String> = if truncated {
            self.tail_buffer.into_vec()
        } else {
            Vec::new()
        };

        OutputSummary {
            head_lines: self.head_lines,
            tail_lines,
            total_lines: self.total_lines,
            total_bytes: self.total_bytes,
            truncated,
            redirect_path: self.redirect_path,
            content_analysis,
        }
    }

    /// Returns the current line count.
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.total_lines
    }

    /// Returns the current byte count.
    #[must_use]
    pub fn byte_count(&self) -> usize {
        self.total_bytes
    }

    /// Returns true if the head buffer is full.
    #[must_use]
    pub fn is_head_full(&self) -> bool {
        self.head_full
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_passthrough_summary() {
        let lines = vec![
            "Line 1".to_string(),
            "Line 2".to_string(),
            "Line 3".to_string(),
        ];

        let summary = OutputSummary::passthrough(lines.clone(), 21);

        assert!(!summary.truncated);
        assert_eq!(summary.total_lines, 3);
        assert_eq!(summary.total_bytes, 21);
        assert_eq!(summary.head_lines, lines);
        assert!(summary.tail_lines.is_empty());
        assert!(summary.redirect_path.is_none());
    }

    #[test]
    fn test_format_for_agent_not_truncated() {
        let summary = OutputSummary {
            head_lines: vec!["Output line 1".to_string(), "Output line 2".to_string()],
            tail_lines: Vec::new(),
            total_lines: 2,
            total_bytes: 28,
            truncated: false,
            redirect_path: None,
            content_analysis: ContentAnalysis::default(),
        };

        let formatted = summary.format_for_agent();
        assert!(formatted.contains("[OUTPUT: 2 lines"));
        assert!(formatted.contains("Output line 1"));
        assert!(formatted.contains("Output line 2"));
        assert!(!formatted.contains("truncated"));
        assert!(!formatted.contains("HEAD"));
    }

    #[test]
    fn test_format_for_agent_truncated() {
        let summary = OutputSummary {
            head_lines: vec!["First line".to_string(), "Second line".to_string()],
            tail_lines: vec!["Last line".to_string()],
            total_lines: 100,
            total_bytes: 5000,
            truncated: true,
            redirect_path: Some(PathBuf::from("/tmp/output.log")),
            content_analysis: ContentAnalysis::default(),
        };

        let formatted = summary.format_for_agent();
        assert!(formatted.contains("truncated"));
        assert!(formatted.contains("100 lines"));
        assert!(formatted.contains("HEAD"));
        assert!(formatted.contains("TAIL"));
        assert!(formatted.contains("lines omitted"));
        assert!(formatted.contains("/tmp/output.log"));
    }

    #[test]
    fn test_format_for_agent_with_errors() {
        let analysis = ContentAnalysis {
            error_count: 3,
            warning_count: 5,
            line_count: 100,
            ..Default::default()
        };

        let summary = OutputSummary {
            head_lines: vec!["error: something".to_string()],
            tail_lines: vec!["done".to_string()],
            total_lines: 100,
            total_bytes: 5000,
            truncated: true,
            redirect_path: None,
            content_analysis: analysis,
        };

        let formatted = summary.format_for_agent();
        assert!(formatted.contains("Analysis:"));
        assert!(formatted.contains("error"));
        assert!(formatted.contains("warning"));
    }

    #[test]
    fn test_format_minimal() {
        let analysis = ContentAnalysis {
            error_count: 2,
            line_count: 500,
            ..Default::default()
        };
        let summary = OutputSummary {
            head_lines: Vec::new(),
            tail_lines: Vec::new(),
            total_lines: 500,
            total_bytes: 25000,
            truncated: true,
            redirect_path: Some(PathBuf::from("/tmp/out.log")),
            content_analysis: analysis,
        };

        let minimal = summary.format_minimal();
        assert!(minimal.starts_with('['));
        assert!(minimal.ends_with(']'));
        assert!(minimal.contains("500 lines"));
        assert!(minimal.contains("truncated"));
        assert!(minimal.contains("2 errors"));
        assert!(minimal.contains("/tmp/out.log"));
    }

    #[test]
    fn test_omitted_lines() {
        let summary = OutputSummary {
            head_lines: vec!["1".to_string(), "2".to_string()],
            tail_lines: vec!["99".to_string(), "100".to_string()],
            total_lines: 100,
            total_bytes: 500,
            truncated: true,
            redirect_path: None,
            content_analysis: ContentAnalysis::default(),
        };

        assert_eq!(summary.omitted_lines(), 96);
    }

    #[test]
    fn test_omitted_lines_not_truncated() {
        let summary = OutputSummary {
            head_lines: vec!["1".to_string()],
            tail_lines: Vec::new(),
            total_lines: 1,
            total_bytes: 2,
            truncated: false,
            redirect_path: None,
            content_analysis: ContentAnalysis::default(),
        };

        assert_eq!(summary.omitted_lines(), 0);
    }

    #[test]
    fn test_empty_summary() {
        let summary = OutputSummary::empty();
        assert!(!summary.truncated);
        assert_eq!(summary.total_lines, 0);
        assert_eq!(summary.total_bytes, 0);
        assert!(summary.head_lines.is_empty());
        assert!(summary.tail_lines.is_empty());
    }

    #[test]
    fn test_builder_small_output() {
        let mut builder = OutputSummaryBuilder::new(10, 5);

        builder.add_line("Line 1".to_string());
        builder.add_line("Line 2".to_string());
        builder.add_line("Line 3".to_string());

        let summary = builder.build();
        assert!(!summary.truncated);
        assert_eq!(summary.total_lines, 3);
        assert_eq!(summary.head_lines.len(), 3);
        assert!(summary.tail_lines.is_empty());
    }

    #[test]
    fn test_builder_overflow_to_tail() {
        let mut builder = OutputSummaryBuilder::new(2, 2);

        builder.add_line("Line 1".to_string());
        builder.add_line("Line 2".to_string());
        builder.add_line("Line 3".to_string());
        builder.add_line("Line 4".to_string());
        builder.add_line("Line 5".to_string());

        let summary = builder.build();
        assert!(summary.truncated);
        assert_eq!(summary.total_lines, 5);
        assert_eq!(summary.head_lines.len(), 2);
        assert_eq!(summary.head_lines[0], "Line 1");
        assert_eq!(summary.head_lines[1], "Line 2");
        assert_eq!(summary.tail_lines.len(), 2);
        assert_eq!(summary.tail_lines[0], "Line 4");
        assert_eq!(summary.tail_lines[1], "Line 5");
    }

    #[test]
    fn test_builder_with_redirect() {
        let mut builder = OutputSummaryBuilder::new(5, 3);

        builder.add_line("Line 1".to_string());
        builder.set_redirect_path(PathBuf::from("/tmp/test.log"));
        builder.add_line("Line 2".to_string());

        let summary = builder.build();
        assert!(summary.truncated);
        assert!(summary.redirect_path.is_some());
    }

    #[test]
    fn test_builder_add_bytes() {
        let mut builder = OutputSummaryBuilder::new(5, 3);

        builder.add_line("Line".to_string());
        builder.add_bytes(100);

        // line "Line" = 4 bytes + 1 newline = 5, plus 100 added = 105
        assert_eq!(builder.byte_count(), 105);
    }

    #[test]
    fn test_builder_line_count() {
        let mut builder = OutputSummaryBuilder::new(5, 3);

        assert_eq!(builder.line_count(), 0);
        builder.add_line("1".to_string());
        assert_eq!(builder.line_count(), 1);
        builder.add_line("2".to_string());
        assert_eq!(builder.line_count(), 2);
    }

    #[test]
    fn test_builder_is_head_full() {
        let mut builder = OutputSummaryBuilder::new(2, 3);

        assert!(!builder.is_head_full());
        builder.add_line("1".to_string());
        assert!(!builder.is_head_full());
        builder.add_line("2".to_string());
        assert!(!builder.is_head_full());
        builder.add_line("3".to_string());
        assert!(builder.is_head_full());
    }

    #[test]
    fn test_serialization_roundtrip() {
        let summary = OutputSummary {
            head_lines: vec!["head".to_string()],
            tail_lines: vec!["tail".to_string()],
            total_lines: 100,
            total_bytes: 5000,
            truncated: true,
            redirect_path: Some(PathBuf::from("/tmp/test.log")),
            content_analysis: ContentAnalysis::default(),
        };

        let json = serde_json::to_string(&summary);
        assert!(json.is_ok());

        let json_str = json.ok().unwrap_or_default();
        let deserialized: Result<OutputSummary, _> = serde_json::from_str(&json_str);
        assert!(deserialized.is_ok());

        if let Ok(d) = deserialized {
            assert_eq!(d.total_lines, summary.total_lines);
            assert_eq!(d.truncated, summary.truncated);
            assert_eq!(d.redirect_path, summary.redirect_path);
        }
    }
}
