// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Re-anchor intervention message generation.
//!
//! When a stall is detected, this module generates helpful messages to
//! re-focus the agent on productive work. Messages are tailored to the
//! specific stall type and include:
//!
//! - Summary of what's been happening
//! - The detected problem
//! - Concrete suggestions for next steps
//!
//! # Example
//!
//! ```
//! use ah_stall_detector::{StallType, ReanchorMessage};
//!
//! let stall = StallType::AnalysisParalysis {
//!     api_calls_without_progress: 15,
//!     duration_secs: 180,
//! };
//!
//! let message = ReanchorMessage::from_stall(&stall);
//! println!("{}", message.full_message());
//! ```

use serde::{Deserialize, Serialize};

use crate::classification::StallType;

/// A re-anchor message to help refocus a stalled agent.
///
/// This message is designed to be injected into the agent's context
/// to help break out of unproductive patterns.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReanchorMessage {
    /// Short summary of the situation (1-2 sentences).
    summary: String,

    /// List of suggested next steps.
    suggestions: Vec<String>,

    /// Optional context about what's been happening.
    context: Option<String>,

    /// The severity level (1-5).
    severity: u8,
}

impl ReanchorMessage {
    /// Creates a new re-anchor message.
    #[must_use]
    pub fn new(summary: impl Into<String>, suggestions: Vec<String>, severity: u8) -> Self {
        Self {
            summary: summary.into(),
            suggestions,
            context: None,
            severity,
        }
    }

    /// Adds context to the message.
    #[must_use]
    pub fn with_context(mut self, context: impl Into<String>) -> Self {
        self.context = Some(context.into());
        self
    }

    /// Returns the summary text.
    #[must_use]
    pub fn summary(&self) -> &str {
        &self.summary
    }

    /// Returns the list of suggestions.
    #[must_use]
    pub fn suggestions(&self) -> &[String] {
        &self.suggestions
    }

    /// Returns the context, if any.
    #[must_use]
    pub fn context(&self) -> Option<&str> {
        self.context.as_deref()
    }

    /// Returns the severity level.
    #[must_use]
    pub fn severity(&self) -> u8 {
        self.severity
    }

    /// Generates a full formatted message for injection into agent context.
    #[must_use]
    pub fn full_message(&self) -> String {
        let mut parts = Vec::new();

        // Header with severity indicator
        let severity_label = match self.severity {
            1..=2 => "Notice",
            3 => "Warning",
            4 => "Alert",
            5 => "Critical",
            _ => "Notice",
        };
        parts.push(format!("[{severity_label}] {}", self.summary));

        // Context if available
        if let Some(ctx) = &self.context {
            parts.push(format!("\nContext: {ctx}"));
        }

        // Suggestions as numbered list
        if !self.suggestions.is_empty() {
            parts.push("\nSuggested actions:".to_string());
            for (i, suggestion) in self.suggestions.iter().enumerate() {
                parts.push(format!("  {}. {}", i + 1, suggestion));
            }
        }

        parts.join("\n")
    }

    /// Generates a re-anchor message for a specific stall type.
    #[must_use]
    pub fn from_stall(stall: &StallType) -> Self {
        match stall {
            StallType::CompleteStall { duration_secs } => Self::for_complete_stall(*duration_secs),

            StallType::AnalysisParalysis {
                api_calls_without_progress,
                duration_secs,
            } => Self::for_analysis_paralysis(*api_calls_without_progress, *duration_secs),

            StallType::ResearchLoop {
                file_reads_without_writes,
                recent_read_paths,
                duration_secs,
            } => Self::for_research_loop(
                *file_reads_without_writes,
                recent_read_paths,
                *duration_secs,
            ),

            StallType::Thrashing {
                write_delete_cycles,
                thrashed_paths,
                duration_secs,
            } => Self::for_thrashing(*write_delete_cycles, thrashed_paths, *duration_secs),
        }
    }

    /// Creates a message for complete stall.
    fn for_complete_stall(duration_secs: u64) -> Self {
        let minutes = duration_secs / 60;
        let severity = if duration_secs > 600 {
            5
        } else if duration_secs > 300 {
            4
        } else {
            3
        };

        Self::new(
            format!(
                "No activity detected for {} minutes. The task may be stuck.",
                minutes
            ),
            vec![
                "Review the original task requirements".to_string(),
                "Identify a single concrete next step".to_string(),
                "Execute one action to make progress".to_string(),
                "If blocked, explain what's preventing progress".to_string(),
            ],
            severity,
        )
        .with_context(format!(
            "The agent has not made any visible progress for {duration_secs} seconds."
        ))
    }

    /// Creates a message for analysis paralysis.
    fn for_analysis_paralysis(api_calls: u64, duration_secs: u64) -> Self {
        let minutes = duration_secs / 60;
        let severity = if api_calls > 20 || duration_secs > 300 {
            4
        } else if api_calls > 10 {
            3
        } else {
            2
        };

        Self::new(
            format!(
                "Analysis paralysis detected: {} API calls over {} minutes with no workspace changes.",
                api_calls, minutes
            ),
            vec![
                "Stop gathering more information and start implementing".to_string(),
                "Pick the simplest approach and try it".to_string(),
                "Create a small, concrete change to test your hypothesis".to_string(),
                "If unsure, make a minimal edit and see what happens".to_string(),
            ],
            severity,
        )
        .with_context(
            "The agent is actively thinking but not producing any changes. \
            This often indicates overthinking or being stuck in planning mode."
                .to_string(),
        )
    }

    /// Creates a message for research loop.
    fn for_research_loop(file_reads: u64, recent_paths: &[String], duration_secs: u64) -> Self {
        let minutes = duration_secs / 60;
        let severity = if file_reads > 15 || duration_secs > 300 {
            3
        } else {
            2
        };

        let paths_context = if recent_paths.is_empty() {
            String::new()
        } else {
            let display_paths: Vec<&str> =
                recent_paths.iter().take(5).map(String::as_str).collect();
            format!(" Recently read files: {}", display_paths.join(", "))
        };

        Self::new(
            format!(
                "Research loop detected: {} file reads over {} minutes without any writes.",
                file_reads, minutes
            ),
            vec![
                "You have enough information to start implementing".to_string(),
                "Create or modify a file based on what you've learned".to_string(),
                "If you need more information, explain what's missing".to_string(),
                "Consider writing a small test to validate your understanding".to_string(),
            ],
            severity,
        )
        .with_context(format!(
            "The agent is reading files but not making any changes.{paths_context}"
        ))
    }

    /// Creates a message for thrashing.
    fn for_thrashing(cycles: u64, thrashed_paths: &[String], duration_secs: u64) -> Self {
        let minutes = duration_secs / 60;
        let severity = if cycles > 5 { 4 } else { 3 };

        let paths_context = if thrashed_paths.is_empty() {
            String::new()
        } else {
            let display_paths: Vec<&str> =
                thrashed_paths.iter().take(5).map(String::as_str).collect();
            format!(" Affected files: {}", display_paths.join(", "))
        };

        Self::new(
            format!(
                "Thrashing detected: {} write-delete cycles over {} minutes.",
                cycles, minutes
            ),
            vec![
                "Stop and reassess your approach before making more changes".to_string(),
                "Write down the goal you're trying to achieve".to_string(),
                "Decide on ONE approach and commit to it".to_string(),
                "If the first approach fails, try a completely different strategy".to_string(),
                "Consider asking for clarification on requirements".to_string(),
            ],
            severity,
        )
        .with_context(format!(
            "The agent is writing and then deleting changes, making no net progress.{paths_context}"
        ))
    }
}

/// Generates a general progress reminder (not tied to a specific stall).
///
/// This can be used for periodic check-ins during long-running tasks.
#[must_use]
pub fn progress_reminder(task_duration_secs: u64) -> ReanchorMessage {
    let minutes = task_duration_secs / 60;

    ReanchorMessage::new(
        format!(
            "Task has been running for {} minutes. Please check progress.",
            minutes
        ),
        vec![
            "Verify you're still on track with the original goal".to_string(),
            "Summarize what has been accomplished so far".to_string(),
            "Identify remaining steps to completion".to_string(),
        ],
        1,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_reanchor_message_creation() {
        let msg = ReanchorMessage::new(
            "Test summary",
            vec!["Suggestion 1".to_string(), "Suggestion 2".to_string()],
            3,
        );

        assert_eq!(msg.summary(), "Test summary");
        assert_eq!(msg.suggestions().len(), 2);
        assert_eq!(msg.severity(), 3);
        assert!(msg.context().is_none());
    }

    #[test]
    fn test_with_context() {
        let msg = ReanchorMessage::new("Summary", vec![], 2).with_context("Extra context here");

        assert_eq!(msg.context(), Some("Extra context here"));
    }

    #[test]
    fn test_full_message_format() {
        let msg = ReanchorMessage::new(
            "Test summary",
            vec!["Do thing A".to_string(), "Do thing B".to_string()],
            3,
        )
        .with_context("Some context");

        let full = msg.full_message();

        assert!(full.contains("[Warning]"));
        assert!(full.contains("Test summary"));
        assert!(full.contains("Context:"));
        assert!(full.contains("Some context"));
        assert!(full.contains("Suggested actions:"));
        assert!(full.contains("1. Do thing A"));
        assert!(full.contains("2. Do thing B"));
    }

    #[test]
    fn test_severity_labels() {
        let notice = ReanchorMessage::new("", vec![], 1).full_message();
        let warning = ReanchorMessage::new("", vec![], 3).full_message();
        let alert = ReanchorMessage::new("", vec![], 4).full_message();
        let critical = ReanchorMessage::new("", vec![], 5).full_message();

        assert!(notice.contains("[Notice]"));
        assert!(warning.contains("[Warning]"));
        assert!(alert.contains("[Alert]"));
        assert!(critical.contains("[Critical]"));
    }

    #[test]
    fn test_from_complete_stall() {
        let stall = StallType::CompleteStall { duration_secs: 360 };
        let msg = ReanchorMessage::from_stall(&stall);

        assert!(msg.summary().contains("6 minutes"));
        assert!(!msg.suggestions().is_empty());
        assert!(msg.context().is_some());
    }

    #[test]
    fn test_from_analysis_paralysis() {
        let stall = StallType::AnalysisParalysis {
            api_calls_without_progress: 15,
            duration_secs: 180,
        };
        let msg = ReanchorMessage::from_stall(&stall);

        assert!(msg.summary().contains("15 API calls"));
        assert!(msg.summary().contains("3 minutes"));
        assert!(!msg.suggestions().is_empty());
    }

    #[test]
    fn test_from_research_loop() {
        let stall = StallType::ResearchLoop {
            file_reads_without_writes: 10,
            recent_read_paths: vec!["src/main.rs".to_string(), "Cargo.toml".to_string()],
            duration_secs: 240,
        };
        let msg = ReanchorMessage::from_stall(&stall);

        assert!(msg.summary().contains("10 file reads"));
        assert!(msg.summary().contains("4 minutes"));
        assert!(msg.context().is_some());
        let context = msg.context().unwrap_or_default();
        assert!(context.contains("src/main.rs"));
    }

    #[test]
    fn test_from_thrashing() {
        let stall = StallType::Thrashing {
            write_delete_cycles: 5,
            thrashed_paths: vec!["temp.rs".to_string()],
            duration_secs: 120,
        };
        let msg = ReanchorMessage::from_stall(&stall);

        assert!(msg.summary().contains("5 write-delete cycles"));
        assert!(msg.summary().contains("2 minutes"));
        assert!(msg.context().is_some());
        let context = msg.context().unwrap_or_default();
        assert!(context.contains("temp.rs"));
    }

    #[test]
    fn test_progress_reminder() {
        let msg = progress_reminder(600);

        assert!(msg.summary().contains("10 minutes"));
        assert!(!msg.suggestions().is_empty());
        assert_eq!(msg.severity(), 1);
    }

    #[test]
    fn test_serialization() {
        let msg = ReanchorMessage::new("Test", vec!["A".to_string()], 2).with_context("Context");

        let json = serde_json::to_string(&msg);
        assert!(json.is_ok());

        let deserialized: Result<ReanchorMessage, _> =
            serde_json::from_str(&json.unwrap_or_default());
        assert!(deserialized.is_ok());
        assert_eq!(
            deserialized.unwrap_or_else(|_| ReanchorMessage::new("", vec![], 0)),
            msg
        );
    }

    #[test]
    fn test_complete_stall_severity_scaling() {
        // Short stall
        let short = StallType::CompleteStall { duration_secs: 200 };
        let msg_short = ReanchorMessage::from_stall(&short);
        assert_eq!(msg_short.severity(), 3);

        // Medium stall
        let medium = StallType::CompleteStall { duration_secs: 350 };
        let msg_medium = ReanchorMessage::from_stall(&medium);
        assert_eq!(msg_medium.severity(), 4);

        // Long stall
        let long = StallType::CompleteStall { duration_secs: 700 };
        let msg_long = ReanchorMessage::from_stall(&long);
        assert_eq!(msg_long.severity(), 5);
    }
}
