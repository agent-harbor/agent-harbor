// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stall detector implementation.
//!
//! This module provides [`StallDetector`], the main component for detecting
//! when an AI agent has stalled during task execution. It tracks workspace
//! state snapshots over time and classifies stall patterns.
//!
//! # Architecture
//!
//! The detector maintains:
//! - A **baseline** state from when meaningful work last occurred
//! - A **history** of recent state snapshots for pattern analysis
//! - **Configuration** defining thresholds for different stall types
//!
//! # Detection Algorithm
//!
//! 1. Compare current state against baseline to determine time since last
//!    meaningful change
//! 2. If timeout exceeded, classify the stall type based on activity patterns:
//!    - No activity at all → `CompleteStall`
//!    - API calls but no file changes → `AnalysisParalysis`
//!    - File reads but no writes → `ResearchLoop`
//!    - Write/delete cycles → `Thrashing`
//!
//! # Example
//!
//! ```
//! use ah_stall_detector::{StallDetector, StallDetectorConfig, WorkspaceState};
//! use std::time::Duration;
//!
//! // Create detector with 5-minute timeout
//! let config = StallDetectorConfig::default()
//!     .with_stall_timeout(Duration::from_secs(300));
//! let mut detector = StallDetector::new(config);
//!
//! // Update with current workspace state periodically
//! let state = WorkspaceState::new()
//!     .with_api_calls(15)
//!     .with_file_writes(0);
//! detector.update(state);
//!
//! // Check for stall patterns
//! if let Some(stall) = detector.detect_stall() {
//!     println!("Stall detected: {}", stall);
//! }
//! ```

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::classification::StallType;
use crate::state::WorkspaceState;

/// Configuration for the stall detector.
///
/// All thresholds have sensible defaults that can be customized for
/// specific use cases.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StallDetectorConfig {
    /// Duration without meaningful change before considering it a stall.
    /// Default: 5 minutes (300 seconds).
    pub stall_timeout: Duration,

    /// Number of API calls without file changes to trigger analysis paralysis.
    /// Default: 10 calls.
    pub analysis_paralysis_threshold: u64,

    /// Number of file reads without writes to trigger research loop detection.
    /// Default: 5 reads.
    pub research_loop_threshold: u64,

    /// Number of write/delete cycles on same file to trigger thrashing detection.
    /// Default: 3 cycles.
    pub thrashing_threshold: u64,

    /// Maximum number of state snapshots to keep in history.
    /// Default: 100 snapshots.
    pub history_depth: usize,

    /// Maximum number of file paths to track for thrashing detection.
    /// Default: 20 paths.
    pub max_tracked_paths: usize,
}

impl Default for StallDetectorConfig {
    fn default() -> Self {
        Self {
            stall_timeout: Duration::from_secs(300), // 5 minutes
            analysis_paralysis_threshold: 10,
            research_loop_threshold: 5,
            thrashing_threshold: 3,
            history_depth: 100,
            max_tracked_paths: 20,
        }
    }
}

impl StallDetectorConfig {
    /// Sets the stall timeout duration.
    #[must_use]
    pub fn with_stall_timeout(mut self, timeout: Duration) -> Self {
        self.stall_timeout = timeout;
        self
    }

    /// Sets the analysis paralysis threshold (API calls without progress).
    #[must_use]
    pub fn with_analysis_paralysis_threshold(mut self, threshold: u64) -> Self {
        self.analysis_paralysis_threshold = threshold;
        self
    }

    /// Sets the research loop threshold (file reads without writes).
    #[must_use]
    pub fn with_research_loop_threshold(mut self, threshold: u64) -> Self {
        self.research_loop_threshold = threshold;
        self
    }

    /// Sets the thrashing threshold (write/delete cycles).
    #[must_use]
    pub fn with_thrashing_threshold(mut self, threshold: u64) -> Self {
        self.thrashing_threshold = threshold;
        self
    }

    /// Sets the maximum history depth.
    #[must_use]
    pub fn with_history_depth(mut self, depth: usize) -> Self {
        self.history_depth = depth;
        self
    }
}

/// Tracks file operation patterns for thrashing detection.
#[derive(Debug, Clone, Default)]
struct FileOperationTracker {
    /// Map of file path to (write_count, delete_count) since baseline.
    operations: Vec<(String, u64, u64)>,
    /// Maximum number of paths to track.
    max_paths: usize,
}

impl FileOperationTracker {
    fn new(max_paths: usize) -> Self {
        Self {
            operations: Vec::new(),
            max_paths,
        }
    }

    /// Records a write operation on a file.
    fn record_write(&mut self, path: String) {
        if let Some(entry) = self.operations.iter_mut().find(|(p, _, _)| p == &path) {
            entry.1 += 1;
        } else {
            if self.operations.len() >= self.max_paths {
                self.operations.remove(0);
            }
            self.operations.push((path, 1, 0));
        }
    }

    /// Records a delete operation on a file.
    fn record_delete(&mut self, path: String) {
        if let Some(entry) = self.operations.iter_mut().find(|(p, _, _)| p == &path) {
            entry.2 += 1;
        } else {
            if self.operations.len() >= self.max_paths {
                self.operations.remove(0);
            }
            self.operations.push((path, 0, 1));
        }
    }

    /// Returns files with write/delete cycles above the threshold.
    fn thrashing_files(&self, threshold: u64) -> Vec<(String, u64)> {
        self.operations
            .iter()
            .filter_map(|(path, writes, deletes)| {
                // A thrashing cycle requires both writes and deletes
                let cycles = (*writes).min(*deletes);
                if cycles >= threshold {
                    Some((path.clone(), cycles))
                } else {
                    None
                }
            })
            .collect()
    }

    /// Returns total write/delete cycles detected.
    fn total_cycles(&self) -> u64 {
        self.operations.iter().map(|(_, writes, deletes)| (*writes).min(*deletes)).sum()
    }

    /// Clears all tracked operations.
    fn clear(&mut self) {
        self.operations.clear();
    }
}

/// Main stall detector that monitors agent activity patterns.
///
/// This struct maintains workspace state history and detects various
/// stall patterns that indicate an agent is not making progress.
#[derive(Debug)]
pub struct StallDetector {
    /// Baseline state representing last meaningful progress.
    baseline: WorkspaceState,

    /// Recent state history for pattern analysis.
    history: VecDeque<WorkspaceState>,

    /// Detector configuration.
    config: StallDetectorConfig,

    /// Time when detector was created (for snapshot serialization).
    created_at: Instant,

    /// Tracks recently read file paths for research loop detection.
    recent_read_paths: VecDeque<String>,

    /// Tracks file write/delete operations for thrashing detection.
    file_tracker: FileOperationTracker,

    /// Accumulated API calls since baseline.
    api_calls_since_baseline: u64,

    /// Accumulated file reads since baseline.
    file_reads_since_baseline: u64,

    /// A planned wait (`from`, `until`) during which the agent is known to be
    /// idle on purpose — a rate/usage-limit wait-out the credential switcher
    /// announced (`RAR5`). No stall is detected inside it, and its span does
    /// not count toward the stall timeout afterwards.
    planned_wait: Option<(Instant, Instant)>,
}

impl StallDetector {
    /// Creates a new stall detector with the given configuration.
    #[must_use]
    pub fn new(config: StallDetectorConfig) -> Self {
        let now = Instant::now();
        let max_paths = config.max_tracked_paths;

        Self {
            baseline: WorkspaceState::new(),
            history: VecDeque::with_capacity(config.history_depth),
            config,
            created_at: now,
            recent_read_paths: VecDeque::with_capacity(20),
            file_tracker: FileOperationTracker::new(max_paths),
            api_calls_since_baseline: 0,
            file_reads_since_baseline: 0,
            planned_wait: None,
        }
    }

    /// Pause stall detection for a planned wait ending at `until` (a
    /// rate/usage-limit wait-out, `specs/Credentials-Management.md` § "Decision
    /// Rule on Rate/Usage-Limit Faults"): the wait is announced, not an
    /// unannounced hang.
    pub fn pause_until(&mut self, until: Instant) {
        self.planned_wait = Some((Instant::now(), until));
    }

    /// Whether a planned wait is in progress.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.planned_wait.is_some_and(|(_, until)| Instant::now() < until)
    }

    /// Updates the detector with a new workspace state snapshot.
    ///
    /// This method should be called periodically (e.g., every few seconds)
    /// to track agent activity. If the new state shows meaningful change
    /// from the baseline, the baseline is updated.
    pub fn update(&mut self, state: WorkspaceState) {
        // Track cumulative metrics since baseline
        let baseline_api = self.baseline.api_calls();
        let baseline_reads = self.baseline.file_reads();

        if state.api_calls() > baseline_api {
            self.api_calls_since_baseline += state.api_calls() - baseline_api;
        }

        if state.file_reads() > baseline_reads {
            self.file_reads_since_baseline += state.file_reads() - baseline_reads;
        }

        // Check if this is a meaningful change
        if state.has_meaningful_change_from(&self.baseline) {
            // Reset baseline - we have progress!
            self.baseline = state.clone();
            self.api_calls_since_baseline = 0;
            self.file_reads_since_baseline = 0;
            self.file_tracker.clear();
            self.recent_read_paths.clear();
        }

        // Add to history
        if self.history.len() >= self.config.history_depth {
            self.history.pop_front();
        }
        self.history.push_back(state);
    }

    /// Records a file read operation (for research loop detection).
    pub fn record_file_read(&mut self, path: impl Into<String>) {
        let path = path.into();
        self.file_reads_since_baseline += 1;

        // Keep recent paths for reporting
        if self.recent_read_paths.len() >= 20 {
            self.recent_read_paths.pop_front();
        }
        self.recent_read_paths.push_back(path);
    }

    /// Records a file write operation (for thrashing detection).
    pub fn record_file_write(&mut self, path: impl Into<String>) {
        self.file_tracker.record_write(path.into());
    }

    /// Records a file delete operation (for thrashing detection).
    pub fn record_file_delete(&mut self, path: impl Into<String>) {
        self.file_tracker.record_delete(path.into());
    }

    /// Records an API call (for analysis paralysis detection).
    pub fn record_api_call(&mut self) {
        self.api_calls_since_baseline += 1;
    }

    /// Attempts to detect a stall pattern.
    ///
    /// Returns `Some(StallType)` if a stall is detected, or `None` if
    /// the agent appears to be making progress.
    #[must_use]
    pub fn detect_stall(&self) -> Option<StallType> {
        if self.is_paused() {
            return None;
        }
        let duration = self.time_since_meaningful_change();

        // Not stalled if under timeout
        if duration < self.config.stall_timeout {
            return None;
        }

        let duration_secs = duration.as_secs();

        // Check for thrashing first (most specific pattern)
        let thrashing_files = self.file_tracker.thrashing_files(self.config.thrashing_threshold);
        if !thrashing_files.is_empty() {
            let total_cycles = self.file_tracker.total_cycles();
            let paths: Vec<String> = thrashing_files.into_iter().map(|(p, _)| p).collect();
            return Some(StallType::Thrashing {
                write_delete_cycles: total_cycles,
                thrashed_paths: paths,
                duration_secs,
            });
        }

        // Check for analysis paralysis (API activity but no workspace changes)
        if self.api_calls_since_baseline >= self.config.analysis_paralysis_threshold {
            return Some(StallType::AnalysisParalysis {
                api_calls_without_progress: self.api_calls_since_baseline,
                duration_secs,
            });
        }

        // Check for research loop (reading but not writing)
        if self.file_reads_since_baseline >= self.config.research_loop_threshold {
            let recent_paths: Vec<String> =
                self.recent_read_paths.iter().take(10).cloned().collect();
            return Some(StallType::ResearchLoop {
                file_reads_without_writes: self.file_reads_since_baseline,
                recent_read_paths: recent_paths,
                duration_secs,
            });
        }

        // Default: complete stall (no activity of any kind)
        Some(StallType::CompleteStall { duration_secs })
    }

    /// Returns the duration since the last meaningful change.
    #[must_use]
    pub fn time_since_meaningful_change(&self) -> Duration {
        let age = self.baseline.age();
        let Some((from, until)) = self.planned_wait else {
            return age;
        };
        // The part of the planned wait that falls after the baseline does not
        // count: the agent was waiting on purpose.
        let now = Instant::now();
        let since = now.checked_sub(age).unwrap_or(now);
        let start = from.max(since);
        let end = until.min(now);
        age.saturating_sub(end.saturating_duration_since(start))
    }

    /// Returns the current baseline state.
    #[must_use]
    pub fn baseline(&self) -> &WorkspaceState {
        &self.baseline
    }

    /// Returns the number of states in history.
    #[must_use]
    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    /// Returns the detector configuration.
    #[must_use]
    pub fn config(&self) -> &StallDetectorConfig {
        &self.config
    }

    /// Returns the reference instant for snapshot serialization.
    #[must_use]
    pub fn created_at(&self) -> Instant {
        self.created_at
    }

    /// Clears all state and resets the detector.
    pub fn clear(&mut self) {
        self.baseline = WorkspaceState::new();
        self.history.clear();
        self.recent_read_paths.clear();
        self.file_tracker.clear();
        self.api_calls_since_baseline = 0;
        self.file_reads_since_baseline = 0;
    }

    /// Manually resets the baseline to current time.
    ///
    /// This can be used when external events (like user input) indicate
    /// the agent should be given a fresh start.
    pub fn reset_baseline(&mut self) {
        self.baseline = WorkspaceState::new();
        self.api_calls_since_baseline = 0;
        self.file_reads_since_baseline = 0;
        self.file_tracker.clear();
        self.recent_read_paths.clear();
    }

    /// Sets a custom baseline state (primarily for testing).
    pub fn set_baseline(&mut self, baseline: WorkspaceState) {
        self.baseline = baseline;
        self.api_calls_since_baseline = 0;
        self.file_reads_since_baseline = 0;
        self.file_tracker.clear();
        self.recent_read_paths.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RAR5: a planned rate-limit wait pauses stall detection, and its span
    /// does not count toward the stall timeout once it ends.
    ///
    /// Every duration here is ten times what it was, and the reason is
    /// arithmetic rather than patience. The schedule was a 200 ms pause
    /// inside 220 ms of sleeping, leaving 20 ms of residue to compare
    /// against a 50 ms timeout -- 30 ms of slack over a 220 ms schedule,
    /// which is 14%. `std::thread::sleep` promises a lower bound only, so on
    /// the x86_64-linux shard of run 45111580131 the two sleeps overshot by
    /// about 77 ms and the residue came out at `96.742865ms`: past the 50 ms
    /// bound, and past the stall timeout as well, so the assertion after it
    /// would have failed too -- the detector was right, 96 ms of real idle
    /// time IS a stall at a 50 ms timeout. It was the one failure in 22142
    /// that draw.
    ///
    /// At this scale the same overshoot is a few percent of the margin
    /// instead of 150% of it. Not one assertion changes meaning: no stall
    /// inside the wait, the wait's span excluded when it ends, no stall
    /// immediately after, and a stall once real idle time passes the
    /// timeout again.
    #[test]
    fn test_planned_wait_pauses_stall_detection() {
        let config = StallDetectorConfig::default().with_stall_timeout(Duration::from_millis(500));
        let mut detector = StallDetector::new(config);
        detector.pause_until(Instant::now() + Duration::from_millis(2000));
        std::thread::sleep(Duration::from_millis(800));
        assert!(detector.is_paused());
        assert!(
            detector.detect_stall().is_none(),
            "no stall inside a planned wait"
        );
        std::thread::sleep(Duration::from_millis(1400));
        assert!(!detector.is_paused());
        // ~2200 ms since the baseline, ~2000 ms of it a planned wait.
        assert!(
            detector.time_since_meaningful_change() < Duration::from_millis(500),
            "the planned wait is excluded: {:?}",
            detector.time_since_meaningful_change()
        );
        assert!(detector.detect_stall().is_none());
        std::thread::sleep(Duration::from_millis(600));
        assert!(
            detector.detect_stall().is_some(),
            "idle time after the wait counts again"
        );
    }

    #[test]
    fn test_default_config() {
        let config = StallDetectorConfig::default();
        assert_eq!(config.stall_timeout, Duration::from_secs(300));
        assert_eq!(config.analysis_paralysis_threshold, 10);
        assert_eq!(config.research_loop_threshold, 5);
        assert_eq!(config.thrashing_threshold, 3);
        assert_eq!(config.history_depth, 100);
    }

    #[test]
    fn test_config_builder() {
        let config = StallDetectorConfig::default()
            .with_stall_timeout(Duration::from_secs(60))
            .with_analysis_paralysis_threshold(5)
            .with_research_loop_threshold(3)
            .with_thrashing_threshold(2)
            .with_history_depth(50);

        assert_eq!(config.stall_timeout, Duration::from_secs(60));
        assert_eq!(config.analysis_paralysis_threshold, 5);
        assert_eq!(config.research_loop_threshold, 3);
        assert_eq!(config.thrashing_threshold, 2);
        assert_eq!(config.history_depth, 50);
    }

    #[test]
    fn test_new_detector() {
        let detector = StallDetector::new(StallDetectorConfig::default());
        assert_eq!(detector.history_len(), 0);
        assert!(detector.time_since_meaningful_change() < Duration::from_secs(1));
    }

    #[test]
    fn test_update_with_no_change() {
        let mut detector = StallDetector::new(StallDetectorConfig::default());

        // Update with same state multiple times
        let state = WorkspaceState::new();
        detector.update(state.clone());
        detector.update(state.clone());
        detector.update(state);

        assert_eq!(detector.history_len(), 3);
    }

    #[test]
    fn test_update_with_meaningful_change() {
        let mut detector = StallDetector::new(StallDetectorConfig::default());

        // Initial state
        let state1 = WorkspaceState::new().with_files_hash(100);
        detector.update(state1);

        // State with change resets baseline
        let state2 = WorkspaceState::new().with_files_hash(200);
        detector.update(state2);

        // Baseline should be recent
        assert!(detector.time_since_meaningful_change() < Duration::from_millis(100));
    }

    #[test]
    fn test_no_stall_under_timeout() {
        let config = StallDetectorConfig::default().with_stall_timeout(Duration::from_secs(300));
        let detector = StallDetector::new(config);

        // No stall when timeout not reached
        assert!(detector.detect_stall().is_none());
    }

    #[test]
    fn test_clear_resets_detector() {
        let mut detector = StallDetector::new(StallDetectorConfig::default());

        // Add some state
        detector.update(WorkspaceState::new());
        detector.update(WorkspaceState::new());
        detector.record_api_call();
        detector.record_file_read("test.rs");

        // Clear
        detector.clear();

        assert_eq!(detector.history_len(), 0);
        assert!(detector.time_since_meaningful_change() < Duration::from_millis(100));
    }

    #[test]
    fn test_reset_baseline() {
        let mut detector = StallDetector::new(StallDetectorConfig::default());

        // Record some activity
        detector.record_api_call();
        detector.record_api_call();
        detector.record_file_read("test.rs");

        // Reset baseline
        detector.reset_baseline();

        // Should have fresh baseline
        assert!(detector.time_since_meaningful_change() < Duration::from_millis(100));
    }

    #[test]
    fn test_history_depth_limit() {
        let config = StallDetectorConfig::default().with_history_depth(5);
        let mut detector = StallDetector::new(config);

        // Add more states than history depth
        for i in 0..10 {
            let state = WorkspaceState::new().with_api_calls(i as u64);
            detector.update(state);
        }

        // History should be limited
        assert_eq!(detector.history_len(), 5);
    }

    #[test]
    fn test_file_tracker_thrashing() {
        let mut tracker = FileOperationTracker::new(10);

        // Simulate write/delete cycles
        tracker.record_write("test.rs".to_string());
        tracker.record_delete("test.rs".to_string());
        tracker.record_write("test.rs".to_string());
        tracker.record_delete("test.rs".to_string());
        tracker.record_write("test.rs".to_string());
        tracker.record_delete("test.rs".to_string());

        let thrashing = tracker.thrashing_files(3);
        assert_eq!(thrashing.len(), 1);
        assert_eq!(thrashing[0].0, "test.rs");
        assert_eq!(thrashing[0].1, 3);
    }

    #[test]
    fn test_file_tracker_no_thrashing() {
        let mut tracker = FileOperationTracker::new(10);

        // Only writes, no deletes
        tracker.record_write("test.rs".to_string());
        tracker.record_write("test.rs".to_string());
        tracker.record_write("test.rs".to_string());

        let thrashing = tracker.thrashing_files(1);
        assert!(thrashing.is_empty());
    }

    #[test]
    fn test_config_serialization() {
        let config = StallDetectorConfig::default();
        let json = serde_json::to_string(&config);
        assert!(json.is_ok());
    }
}
