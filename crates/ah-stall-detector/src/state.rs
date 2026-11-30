// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace state tracking for stall detection.
//!
//! This module provides the [`WorkspaceState`] struct that captures a snapshot
//! of the current workspace state, including file modifications, output production,
//! tool invocations, and API calls.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// A snapshot of the workspace state at a specific point in time.
///
/// This struct captures various metrics that indicate agent activity:
///
/// - **File state**: Hash of file modification times and sizes to detect changes
/// - **Output bytes**: Cumulative bytes written to stdout/stderr
/// - **Tool invocations**: Last tool or command executed
/// - **API activity**: Count of API calls made
///
/// # Example
///
/// ```
/// use ah_stall_detector::WorkspaceState;
/// use std::time::Instant;
///
/// let state = WorkspaceState::new()
///     .with_files_hash(12345)
///     .with_files_modified(3)
///     .with_output_bytes(1024)
///     .with_last_action("cargo build")
///     .with_api_calls(5);
///
/// assert_eq!(state.files_modified(), 3);
/// assert_eq!(state.output_bytes(), 1024);
/// assert_eq!(state.api_calls(), 5);
/// ```
#[derive(Debug, Clone)]
pub struct WorkspaceState {
    /// Timestamp of this snapshot
    timestamp: Instant,

    /// Hash of relevant file states (mtime + size for tracked files).
    /// Used to detect any changes in the workspace files.
    files_hash: u64,

    /// Count of files modified since baseline.
    /// A non-zero value indicates productive file system activity.
    files_modified: usize,

    /// Bytes written to output streams (stdout/stderr).
    /// Growth in this value indicates the agent is producing output.
    output_bytes: u64,

    /// Last tool/command executed (if any).
    /// Tracks the most recent action taken by the agent.
    last_action: Option<String>,

    /// Count of new commands run since baseline: commands that were not a
    /// repeat of the one run just before them, however their run was
    /// observed. Growth is progress, as a changed [`Self::last_action`] is;
    /// a caller with more than one source of command runs counts them here,
    /// where one string could not tell two sources' spellings of one run
    /// from two runs.
    commands_run: u64,

    /// Count of API calls made.
    /// High API calls with no file changes may indicate "analysis paralysis".
    api_calls: u64,

    /// Count of file read operations since baseline.
    /// High reads with no writes may indicate a "research loop".
    file_reads: u64,

    /// Count of file write operations since baseline.
    file_writes: u64,

    /// Count of file delete operations since baseline.
    /// Multiple writes followed by deletes may indicate "thrashing".
    file_deletes: u64,
}

impl Default for WorkspaceState {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceState {
    /// Creates a new workspace state with current timestamp and zeroed metrics.
    #[must_use]
    pub fn new() -> Self {
        Self {
            timestamp: Instant::now(),
            files_hash: 0,
            files_modified: 0,
            output_bytes: 0,
            last_action: None,
            commands_run: 0,
            api_calls: 0,
            file_reads: 0,
            file_writes: 0,
            file_deletes: 0,
        }
    }

    /// Returns the timestamp when this state was captured.
    #[must_use]
    pub fn timestamp(&self) -> Instant {
        self.timestamp
    }

    /// Returns the hash of file states (mtime + size).
    #[must_use]
    pub fn files_hash(&self) -> u64 {
        self.files_hash
    }

    /// Returns the count of files modified since baseline.
    #[must_use]
    pub fn files_modified(&self) -> usize {
        self.files_modified
    }

    /// Returns the bytes written to output streams.
    #[must_use]
    pub fn output_bytes(&self) -> u64 {
        self.output_bytes
    }

    /// Returns the last tool/command executed, if any.
    #[must_use]
    pub fn last_action(&self) -> Option<&str> {
        self.last_action.as_deref()
    }

    /// Returns the count of new commands run.
    #[must_use]
    pub fn commands_run(&self) -> u64 {
        self.commands_run
    }

    /// Returns the count of API calls made.
    #[must_use]
    pub fn api_calls(&self) -> u64 {
        self.api_calls
    }

    /// Returns the count of file read operations.
    #[must_use]
    pub fn file_reads(&self) -> u64 {
        self.file_reads
    }

    /// Returns the count of file write operations.
    #[must_use]
    pub fn file_writes(&self) -> u64 {
        self.file_writes
    }

    /// Returns the count of file delete operations.
    #[must_use]
    pub fn file_deletes(&self) -> u64 {
        self.file_deletes
    }

    /// Sets the files hash and returns self for builder pattern.
    #[must_use]
    pub fn with_files_hash(mut self, hash: u64) -> Self {
        self.files_hash = hash;
        self
    }

    /// Sets the files modified count and returns self.
    #[must_use]
    pub fn with_files_modified(mut self, count: usize) -> Self {
        self.files_modified = count;
        self
    }

    /// Sets the output bytes count and returns self.
    #[must_use]
    pub fn with_output_bytes(mut self, bytes: u64) -> Self {
        self.output_bytes = bytes;
        self
    }

    /// Sets the last action and returns self.
    #[must_use]
    pub fn with_last_action(mut self, action: impl Into<String>) -> Self {
        self.last_action = Some(action.into());
        self
    }

    /// Sets the count of new commands run and returns self.
    #[must_use]
    pub fn with_commands_run(mut self, count: u64) -> Self {
        self.commands_run = count;
        self
    }

    /// Sets the API calls count and returns self.
    #[must_use]
    pub fn with_api_calls(mut self, count: u64) -> Self {
        self.api_calls = count;
        self
    }

    /// Sets the file reads count and returns self.
    #[must_use]
    pub fn with_file_reads(mut self, count: u64) -> Self {
        self.file_reads = count;
        self
    }

    /// Sets the file writes count and returns self.
    #[must_use]
    pub fn with_file_writes(mut self, count: u64) -> Self {
        self.file_writes = count;
        self
    }

    /// Sets the file deletes count and returns self.
    #[must_use]
    pub fn with_file_deletes(mut self, count: u64) -> Self {
        self.file_deletes = count;
        self
    }

    /// Sets the timestamp (primarily for testing purposes).
    #[must_use]
    pub fn with_timestamp(mut self, timestamp: Instant) -> Self {
        self.timestamp = timestamp;
        self
    }

    /// Returns the duration since this state was captured.
    #[must_use]
    pub fn age(&self) -> Duration {
        self.timestamp.elapsed()
    }

    /// Computes a hash of file metadata for a list of files.
    ///
    /// This function hashes the modification time (as seconds since UNIX epoch)
    /// and file size for each file. Files that don't exist are skipped.
    ///
    /// # Arguments
    ///
    /// * `files` - Iterator of tuples containing (modification_time_secs, size_bytes)
    ///
    /// # Returns
    ///
    /// A u64 hash representing the combined file states.
    #[must_use]
    pub fn compute_files_hash<I>(files: I) -> u64
    where
        I: IntoIterator<Item = (u64, u64)>,
    {
        let mut hasher = DefaultHasher::new();
        for (mtime, size) in files {
            mtime.hash(&mut hasher);
            size.hash(&mut hasher);
        }
        hasher.finish()
    }

    /// Checks if this state represents meaningful change from another state.
    ///
    /// A change is considered meaningful if:
    /// - Files hash differs (file content/metadata changed)
    /// - Files modified count increased
    /// - Output bytes increased significantly (more than 100 bytes)
    /// - New tool/command was executed (a changed last action, or more new
    ///   commands run)
    ///
    /// # Arguments
    ///
    /// * `other` - The other state to compare against (typically older state)
    ///
    /// # Returns
    ///
    /// `true` if this state shows meaningful progress from `other`.
    #[must_use]
    pub fn has_meaningful_change_from(&self, other: &Self) -> bool {
        // File system changes
        if self.files_hash != other.files_hash {
            return true;
        }
        if self.files_modified > other.files_modified {
            return true;
        }

        // Significant output production (more than just logging)
        const OUTPUT_THRESHOLD: u64 = 100;
        if self.output_bytes > other.output_bytes + OUTPUT_THRESHOLD {
            return true;
        }

        // New tool invocation
        if self.last_action != other.last_action && self.last_action.is_some() {
            return true;
        }
        if self.commands_run > other.commands_run {
            return true;
        }

        // File write activity (distinct from just reading)
        if self.file_writes > other.file_writes {
            return true;
        }

        false
    }
}

/// Serializable version of `WorkspaceState` for persistence/debugging.
///
/// Since `Instant` cannot be serialized, this struct uses a relative
/// offset from a reference time.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkspaceStateSnapshot {
    /// Milliseconds since some reference point (e.g., detector creation).
    pub timestamp_offset_ms: u64,

    /// Hash of relevant file states.
    pub files_hash: u64,

    /// Count of files modified since baseline.
    pub files_modified: usize,

    /// Bytes written to output streams.
    pub output_bytes: u64,

    /// Last tool/command executed.
    pub last_action: Option<String>,

    /// Count of new commands run (absent from snapshots written before it
    /// was counted).
    #[serde(default)]
    pub commands_run: u64,

    /// Count of API calls made.
    pub api_calls: u64,

    /// Count of file read operations.
    pub file_reads: u64,

    /// Count of file write operations.
    pub file_writes: u64,

    /// Count of file delete operations.
    pub file_deletes: u64,
}

impl WorkspaceState {
    /// Converts this state to a serializable snapshot.
    ///
    /// # Arguments
    ///
    /// * `reference` - Reference instant to compute offset from.
    #[must_use]
    pub fn to_snapshot(&self, reference: Instant) -> WorkspaceStateSnapshot {
        let offset = self.timestamp.saturating_duration_since(reference);
        WorkspaceStateSnapshot {
            timestamp_offset_ms: offset.as_millis() as u64,
            files_hash: self.files_hash,
            files_modified: self.files_modified,
            output_bytes: self.output_bytes,
            last_action: self.last_action.clone(),
            commands_run: self.commands_run,
            api_calls: self.api_calls,
            file_reads: self.file_reads,
            file_writes: self.file_writes,
            file_deletes: self.file_deletes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_workspace_state_builder() {
        let state = WorkspaceState::new()
            .with_files_hash(12345)
            .with_files_modified(3)
            .with_output_bytes(1024)
            .with_last_action("cargo build")
            .with_api_calls(5)
            .with_file_reads(10)
            .with_file_writes(2)
            .with_file_deletes(1);

        assert_eq!(state.files_hash(), 12345);
        assert_eq!(state.files_modified(), 3);
        assert_eq!(state.output_bytes(), 1024);
        assert_eq!(state.last_action(), Some("cargo build"));
        assert_eq!(state.api_calls(), 5);
        assert_eq!(state.file_reads(), 10);
        assert_eq!(state.file_writes(), 2);
        assert_eq!(state.file_deletes(), 1);
    }

    #[test]
    fn test_meaningful_change_file_hash() {
        let old = WorkspaceState::new().with_files_hash(100);
        let new = WorkspaceState::new().with_files_hash(200);

        assert!(new.has_meaningful_change_from(&old));
    }

    #[test]
    fn test_meaningful_change_files_modified() {
        let old = WorkspaceState::new().with_files_modified(1);
        let new = WorkspaceState::new().with_files_modified(2);

        assert!(new.has_meaningful_change_from(&old));
    }

    #[test]
    fn test_meaningful_change_output_bytes() {
        let old = WorkspaceState::new().with_output_bytes(100);
        // Need more than 100 bytes difference to be "significant"
        let new = WorkspaceState::new().with_output_bytes(250);

        assert!(new.has_meaningful_change_from(&old));
    }

    #[test]
    fn test_no_meaningful_change_small_output() {
        let old = WorkspaceState::new().with_output_bytes(100);
        // Only 50 bytes more - not significant
        let new = WorkspaceState::new().with_output_bytes(150);

        assert!(!new.has_meaningful_change_from(&old));
    }

    #[test]
    fn test_meaningful_change_new_action() {
        let old = WorkspaceState::new().with_last_action("git status");
        let new = WorkspaceState::new().with_last_action("cargo build");

        assert!(new.has_meaningful_change_from(&old));
    }

    /// A new command run is progress whatever its text: a caller that
    /// counts runs from several sources compares counts, not strings.
    #[test]
    fn test_meaningful_change_commands_run() {
        let old = WorkspaceState::new().with_commands_run(3);
        assert!(WorkspaceState::new().with_commands_run(4).has_meaningful_change_from(&old));
        assert!(!WorkspaceState::new().with_commands_run(3).has_meaningful_change_from(&old));
    }

    #[test]
    fn test_meaningful_change_file_writes() {
        let old = WorkspaceState::new().with_file_writes(0);
        let new = WorkspaceState::new().with_file_writes(1);

        assert!(new.has_meaningful_change_from(&old));
    }

    #[test]
    fn test_no_meaningful_change_same_state() {
        let old = WorkspaceState::new()
            .with_files_hash(100)
            .with_files_modified(1)
            .with_output_bytes(500)
            .with_last_action("test")
            .with_file_writes(1);

        let new = WorkspaceState::new()
            .with_files_hash(100)
            .with_files_modified(1)
            .with_output_bytes(500)
            .with_last_action("test")
            .with_file_writes(1);

        assert!(!new.has_meaningful_change_from(&old));
    }

    #[test]
    fn test_compute_files_hash() {
        let files1 = vec![(1000_u64, 100_u64), (2000, 200)];
        let files2 = vec![(1000_u64, 100_u64), (2000, 200)];
        let files3 = vec![(1000_u64, 100_u64), (2000, 201)]; // Different size

        let hash1 = WorkspaceState::compute_files_hash(files1);
        let hash2 = WorkspaceState::compute_files_hash(files2);
        let hash3 = WorkspaceState::compute_files_hash(files3);

        assert_eq!(hash1, hash2);
        assert_ne!(hash1, hash3);
    }

    #[test]
    fn test_to_snapshot() {
        let reference = Instant::now();
        let state = WorkspaceState::new()
            .with_files_hash(123)
            .with_files_modified(1)
            .with_output_bytes(456)
            .with_last_action("test")
            .with_api_calls(7)
            .with_file_reads(3)
            .with_file_writes(2)
            .with_file_deletes(1);

        let snapshot = state.to_snapshot(reference);

        assert_eq!(snapshot.files_hash, 123);
        assert_eq!(snapshot.files_modified, 1);
        assert_eq!(snapshot.output_bytes, 456);
        assert_eq!(snapshot.last_action, Some("test".to_string()));
        assert_eq!(snapshot.api_calls, 7);
        assert_eq!(snapshot.file_reads, 3);
        assert_eq!(snapshot.file_writes, 2);
        assert_eq!(snapshot.file_deletes, 1);
    }
}
