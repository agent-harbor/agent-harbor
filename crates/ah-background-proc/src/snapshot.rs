// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! PTY snapshot capture for background process terminal state.
//!
//! This module provides the [`PtySnapshot`] type for capturing and storing
//! recent terminal output from background processes. Snapshots enable agents
//! to understand what a process has been doing without needing continuous
//! monitoring.
//!
//! # Use Cases
//!
//! - Capturing the last N lines of output to understand process state
//! - Recording prompts that require user input
//! - Providing context for agent decision-making
//!
//! # Example
//!
//! ```
//! use ah_background_proc::PtySnapshot;
//!
//! // Create a snapshot with recent output
//! let snapshot = PtySnapshot::new(
//!     vec![
//!         "Building project...".to_string(),
//!         "Compiling 42 crates...".to_string(),
//!         "Do you want to continue? [y/N]".to_string(),
//!     ],
//!     2048,
//! );
//!
//! // Check if output appears to be waiting for input
//! let last_line = snapshot.last_line();
//! assert!(last_line.is_some());
//! ```

use serde::{Deserialize, Serialize};
use std::time::Instant;

/// Default maximum number of lines to retain in a snapshot.
///
/// This balances memory usage with providing enough context for agents
/// to understand the process state.
pub const DEFAULT_MAX_LINES: usize = 100;

/// A snapshot of recent PTY output from a background process.
///
/// Snapshots capture the terminal state at a specific point in time,
/// including recent output lines and statistics about the total output
/// volume. This enables agents to understand process state without
/// needing continuous monitoring.
///
/// # Memory Considerations
///
/// Snapshots store only the most recent output lines (up to `max_lines`).
/// The `total_bytes` field tracks the cumulative output volume even when
/// older lines are discarded, which can help detect runaway processes.
#[derive(Debug, Clone)]
pub struct PtySnapshot {
    /// Recent output lines (configurable limit).
    ///
    /// Lines are stored in order of arrival, with the most recent line
    /// at the end of the vector. Lines may contain ANSI escape sequences
    /// depending on how the output was captured.
    pub recent_output: Vec<String>,

    /// Total bytes captured since the process started.
    ///
    /// This counter is cumulative and does not reset when lines are
    /// trimmed from `recent_output`. It can be used to detect processes
    /// that are producing excessive output.
    pub total_bytes: u64,

    /// Timestamp when this snapshot was taken.
    ///
    /// Note: `Instant` cannot be serialized directly. For persistence,
    /// use the `to_data()` method to convert to [`PtySnapshotData`].
    pub timestamp: Instant,
}

/// A serializable version of [`PtySnapshot`] for persistence and IPC.
///
/// This struct replaces the `Instant` timestamp with an offset in milliseconds
/// relative to a reference time, making it suitable for serialization.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PtySnapshotData {
    /// Recent output lines.
    pub recent_output: Vec<String>,

    /// Total bytes captured since the process started.
    pub total_bytes: u64,

    /// Timestamp offset in milliseconds from a reference instant.
    pub timestamp_offset_ms: u64,
}

impl PtySnapshot {
    /// Create a new PTY snapshot with the given output and byte count.
    ///
    /// The timestamp is set to the current instant.
    ///
    /// # Arguments
    ///
    /// * `recent_output` - Recent terminal output lines
    /// * `total_bytes` - Total bytes captured since process start
    ///
    /// # Example
    ///
    /// ```
    /// use ah_background_proc::PtySnapshot;
    ///
    /// let snapshot = PtySnapshot::new(
    ///     vec!["line 1".to_string(), "line 2".to_string()],
    ///     1024,
    /// );
    /// ```
    #[must_use]
    pub fn new(recent_output: Vec<String>, total_bytes: u64) -> Self {
        Self {
            recent_output,
            total_bytes,
            timestamp: Instant::now(),
        }
    }

    /// Create an empty snapshot with no output.
    ///
    /// Useful as a starting point for incremental updates.
    #[must_use]
    pub fn empty() -> Self {
        Self::new(Vec::new(), 0)
    }

    /// Get the last line of output, if any.
    ///
    /// This is useful for checking the most recent prompt or status.
    #[must_use]
    pub fn last_line(&self) -> Option<&str> {
        self.recent_output.last().map(String::as_str)
    }

    /// Get the last N lines of output.
    ///
    /// Returns fewer lines if less than N are available.
    ///
    /// # Arguments
    ///
    /// * `n` - Maximum number of lines to return
    #[must_use]
    pub fn last_n_lines(&self, n: usize) -> &[String] {
        let len = self.recent_output.len();
        let start = len.saturating_sub(n);
        &self.recent_output[start..]
    }

    /// Append new output to the snapshot.
    ///
    /// This method adds new lines and updates the total byte count.
    /// If the total number of lines exceeds `max_lines`, older lines
    /// are removed from the beginning.
    ///
    /// # Arguments
    ///
    /// * `new_output` - New lines to append
    /// * `bytes` - Number of bytes in the new output
    /// * `max_lines` - Maximum lines to retain
    pub fn append(&mut self, new_output: &[String], bytes: u64, max_lines: usize) {
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.recent_output.extend(new_output.iter().cloned());

        // Trim to max_lines if necessary
        if self.recent_output.len() > max_lines {
            let drain_count = self.recent_output.len() - max_lines;
            self.recent_output.drain(..drain_count);
        }

        self.timestamp = Instant::now();
    }

    /// Clear all output while preserving the byte counter.
    ///
    /// This is useful when resetting the visible output while maintaining
    /// statistics about total output volume.
    pub fn clear_output(&mut self) {
        self.recent_output.clear();
        self.timestamp = Instant::now();
    }

    /// Returns the number of lines currently stored.
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.recent_output.len()
    }

    /// Returns `true` if no output has been captured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.recent_output.is_empty()
    }

    /// Convert to a serializable format using a reference instant.
    ///
    /// The timestamp is encoded as milliseconds since the reference instant.
    /// This is typically the start time of the manager or session.
    ///
    /// # Arguments
    ///
    /// * `reference` - The reference instant for computing the offset
    #[must_use]
    pub fn to_data(&self, reference: Instant) -> PtySnapshotData {
        let offset = if self.timestamp >= reference {
            self.timestamp.duration_since(reference).as_millis() as u64
        } else {
            0
        };

        PtySnapshotData {
            recent_output: self.recent_output.clone(),
            total_bytes: self.total_bytes,
            timestamp_offset_ms: offset,
        }
    }

    /// Create a snapshot from serialized data.
    ///
    /// # Arguments
    ///
    /// * `data` - The serialized snapshot data
    /// * `reference` - The reference instant used during serialization
    #[must_use]
    pub fn from_data(data: &PtySnapshotData, reference: Instant) -> Self {
        // Reconstruct the timestamp from the offset
        let timestamp = reference + std::time::Duration::from_millis(data.timestamp_offset_ms);

        Self {
            recent_output: data.recent_output.clone(),
            total_bytes: data.total_bytes,
            timestamp,
        }
    }

    /// Get the age of this snapshot (time since it was taken).
    #[must_use]
    pub fn age(&self) -> std::time::Duration {
        self.timestamp.elapsed()
    }

    /// Check if the last line looks like it's waiting for input.
    ///
    /// This is a heuristic check that looks for common prompt patterns
    /// like question marks, colons at the end of lines, or common prompt
    /// strings. It's not foolproof but can help agents identify when a
    /// process needs interaction.
    ///
    /// # Returns
    ///
    /// `true` if the last line appears to be a prompt for input
    #[must_use]
    pub fn appears_to_need_input(&self) -> bool {
        let Some(last) = self.last_line() else {
            return false;
        };

        let last_trimmed = last.trim();

        // Check for common prompt patterns
        let prompt_patterns = [
            // Question prompts
            last_trimmed.ends_with('?'),
            // Input prompts ending with colon
            last_trimmed.ends_with(':'),
            // Y/N confirmation patterns
            last_trimmed.contains("[y/n]")
                || last_trimmed.contains("[Y/n]")
                || last_trimmed.contains("[y/N]")
                || last_trimmed.contains("[Y/N]"),
            // Password prompts
            last_trimmed.to_lowercase().contains("password"),
            last_trimmed.to_lowercase().contains("passphrase"),
            // Continue prompts
            last_trimmed.to_lowercase().contains("press enter")
                || last_trimmed.to_lowercase().contains("press any key"),
        ];

        prompt_patterns.iter().any(|&pattern| pattern)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Test creating a new snapshot
    #[test]
    fn test_snapshot_creation() {
        let output = vec!["line 1".to_string(), "line 2".to_string()];
        let snapshot = PtySnapshot::new(output.clone(), 1024);

        assert_eq!(snapshot.recent_output, output);
        assert_eq!(snapshot.total_bytes, 1024);
        assert!(!snapshot.is_empty());
        assert_eq!(snapshot.line_count(), 2);
    }

    /// Test empty snapshot
    #[test]
    fn test_empty_snapshot() {
        let snapshot = PtySnapshot::empty();

        assert!(snapshot.is_empty());
        assert_eq!(snapshot.line_count(), 0);
        assert_eq!(snapshot.total_bytes, 0);
        assert!(snapshot.last_line().is_none());
    }

    /// Test last line access
    #[test]
    fn test_last_line() {
        let snapshot = PtySnapshot::new(
            vec![
                "first".to_string(),
                "second".to_string(),
                "third".to_string(),
            ],
            100,
        );

        assert_eq!(snapshot.last_line(), Some("third"));
    }

    /// Test last N lines
    #[test]
    fn test_last_n_lines() {
        let snapshot = PtySnapshot::new(
            vec![
                "one".to_string(),
                "two".to_string(),
                "three".to_string(),
                "four".to_string(),
            ],
            100,
        );

        let last_2 = snapshot.last_n_lines(2);
        assert_eq!(last_2.len(), 2);
        assert_eq!(last_2[0], "three");
        assert_eq!(last_2[1], "four");

        // Request more than available
        let last_10 = snapshot.last_n_lines(10);
        assert_eq!(last_10.len(), 4);
    }

    /// Test appending output
    #[test]
    fn test_append() {
        let mut snapshot = PtySnapshot::new(vec!["initial".to_string()], 10);

        snapshot.append(&["new line".to_string()], 8, 100);

        assert_eq!(snapshot.line_count(), 2);
        assert_eq!(snapshot.total_bytes, 18);
        assert_eq!(snapshot.last_line(), Some("new line"));
    }

    /// Test appending with line limit
    #[test]
    fn test_append_with_limit() {
        let mut snapshot =
            PtySnapshot::new(vec!["1".to_string(), "2".to_string(), "3".to_string()], 3);

        // Append more lines than the limit allows
        snapshot.append(&["4".to_string(), "5".to_string()], 2, 3);

        // Should only keep the last 3 lines
        assert_eq!(snapshot.line_count(), 3);
        assert_eq!(snapshot.recent_output, vec!["3", "4", "5"]);
        // Total bytes should still accumulate
        assert_eq!(snapshot.total_bytes, 5);
    }

    /// Test clearing output
    #[test]
    fn test_clear_output() {
        let mut snapshot = PtySnapshot::new(vec!["line 1".to_string(), "line 2".to_string()], 100);

        snapshot.clear_output();

        assert!(snapshot.is_empty());
        // Total bytes should be preserved
        assert_eq!(snapshot.total_bytes, 100);
    }

    /// Test serialization roundtrip
    #[test]
    fn test_serialization_roundtrip() {
        let reference = Instant::now();
        let snapshot = PtySnapshot::new(vec!["test line".to_string()], 500);

        let data = snapshot.to_data(reference);
        let restored = PtySnapshot::from_data(&data, reference);

        assert_eq!(restored.recent_output, snapshot.recent_output);
        assert_eq!(restored.total_bytes, snapshot.total_bytes);
    }

    /// Test PtySnapshotData serialization
    #[test]
    fn test_data_json_serialization() {
        let data = PtySnapshotData {
            recent_output: vec!["line 1".to_string(), "line 2".to_string()],
            total_bytes: 1024,
            timestamp_offset_ms: 5000,
        };

        let json = serde_json::to_string(&data);
        assert!(json.is_ok(), "Failed to serialize PtySnapshotData");

        let json_str = match &json {
            Ok(s) => s.as_str(),
            Err(_) => "",
        };
        let restored: Result<PtySnapshotData, _> = serde_json::from_str(json_str);
        assert!(restored.is_ok(), "Failed to deserialize PtySnapshotData");

        if let Ok(r) = restored {
            assert_eq!(r, data);
        }
    }

    /// Test snapshot age
    #[test]
    fn test_snapshot_age() {
        let snapshot = PtySnapshot::new(vec![], 0);

        // Age should be very small initially
        assert!(snapshot.age() < Duration::from_millis(100));

        // Sleep and verify age increases
        std::thread::sleep(Duration::from_millis(10));
        assert!(snapshot.age() >= Duration::from_millis(10));
    }

    /// Test input detection heuristics
    #[test]
    fn test_appears_to_need_input() {
        // Empty snapshot
        let empty = PtySnapshot::empty();
        assert!(!empty.appears_to_need_input());

        // Question prompt
        let question = PtySnapshot::new(vec!["Do you want to continue?".to_string()], 30);
        assert!(question.appears_to_need_input());

        // Y/N prompt
        let yn_prompt = PtySnapshot::new(vec!["Proceed? [y/N]".to_string()], 15);
        assert!(yn_prompt.appears_to_need_input());

        // Password prompt
        let password = PtySnapshot::new(vec!["Enter password:".to_string()], 20);
        assert!(password.appears_to_need_input());

        // Regular output (no prompt)
        let regular = PtySnapshot::new(vec!["Build completed successfully".to_string()], 30);
        assert!(!regular.appears_to_need_input());

        // Press Enter prompt
        let press_enter = PtySnapshot::new(vec!["Press Enter to continue...".to_string()], 30);
        assert!(press_enter.appears_to_need_input());
    }

    /// The serialized timestamp is the snapshot's offset from the reference
    /// instant, in milliseconds, and survives a round trip through
    /// [`PtySnapshotData`]; against a later reference the snapshot lies in
    /// the past and its offset is 0. The other round trip here compares only
    /// the lines and the byte count.
    #[test]
    fn the_timestamp_round_trips_as_an_offset_from_the_reference() {
        let reference = Instant::now();
        let data = PtySnapshotData {
            recent_output: vec!["line".to_string()],
            total_bytes: 4,
            timestamp_offset_ms: 5_000,
        };
        let restored = PtySnapshot::from_data(&data, reference);
        assert_eq!(
            restored.timestamp.duration_since(reference),
            Duration::from_millis(5_000)
        );
        assert_eq!(restored.to_data(reference), data);

        let later = reference + Duration::from_secs(10);
        assert_eq!(restored.to_data(later).timestamp_offset_ms, 0);
    }
}
