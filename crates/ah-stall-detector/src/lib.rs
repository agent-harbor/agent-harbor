// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent thinking stall detector for the anti-halting system.
//!
//! This crate provides a supervisor-level watchdog that detects when an AI agent
//! has stalled during "thinking" (not making progress on tasks). It monitors
//! workspace state over time and classifies different stall patterns to enable
//! targeted interventions.
//!
//! # Overview
//!
//! AI agents can get stuck in various unproductive patterns:
//!
//! - **Complete stall**: No activity at all for extended periods
//! - **Analysis paralysis**: Making API calls but not modifying the workspace
//! - **Research loop**: Reading files repeatedly without making changes
//! - **Thrashing**: Writing and then deleting changes repeatedly
//!
//! This crate monitors agent behavior and detects these patterns early,
//! generating helpful re-anchor messages to break the cycle.
//!
//! # Architecture
//!
//! The crate is organized into several modules:
//!
//! - [`state`]: Workspace state tracking and change detection
//! - [`classification`]: Stall type definitions and classification
//! - [`detector`]: Main stall detector implementation
//! - [`intervention`]: Re-anchor message generation
//!
//! # Quick Start
//!
//! ```
//! use ah_stall_detector::{StallDetector, StallDetectorConfig, WorkspaceState};
//! use std::time::Duration;
//!
//! // Create a detector with default configuration (5-minute timeout)
//! let config = StallDetectorConfig::default();
//! let mut detector = StallDetector::new(config);
//!
//! // Periodically update with workspace state
//! let state = WorkspaceState::new()
//!     .with_files_hash(12345)
//!     .with_api_calls(5);
//! detector.update(state);
//!
//! // Check for stall patterns
//! if let Some(stall) = detector.detect_stall() {
//!     // Generate re-anchor message
//!     let message = ah_stall_detector::ReanchorMessage::from_stall(&stall);
//!     println!("{}", message.full_message());
//! }
//! ```
//!
//! # Configuration
//!
//! The detector is highly configurable:
//!
//! ```
//! use ah_stall_detector::StallDetectorConfig;
//! use std::time::Duration;
//!
//! let config = StallDetectorConfig::default()
//!     .with_stall_timeout(Duration::from_secs(180))    // 3-minute timeout
//!     .with_analysis_paralysis_threshold(15)           // 15 API calls
//!     .with_research_loop_threshold(8)                 // 8 file reads
//!     .with_thrashing_threshold(2);                    // 2 write/delete cycles
//! ```
//!
//! # Default Thresholds
//!
//! - Stall timeout: 5 minutes of no meaningful change
//! - Analysis paralysis: 10+ API calls with no file modifications
//! - Research loop: 5+ file reads with no writes
//! - Thrashing: 3+ write/delete cycles on same file
//!
//! # Integration
//!
//! The detector is designed to be integrated with agent supervision systems.
//! It should be updated periodically with workspace state snapshots, and
//! stall detection should trigger intervention message injection.
//!
//! # Safety
//!
//! This crate denies the use of `unwrap` and `expect` to ensure robust
//! error handling throughout the codebase.

// Deny unsafe unwrap/expect patterns for safety
#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod classification;
pub mod detector;
pub mod intervention;
pub mod state;

// Re-export commonly used types for convenience
pub use classification::StallType;
pub use detector::{StallDetector, StallDetectorConfig};
pub use intervention::{ReanchorMessage, progress_reminder};
pub use state::{WorkspaceState, WorkspaceStateSnapshot};

#[cfg(test)]
mod integration_tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Test: Detects file edits as meaningful change.
    #[test]
    fn test_meaningful_change() {
        let mut detector = StallDetector::new(StallDetectorConfig::default());

        // Initial state
        let state1 = WorkspaceState::new().with_files_hash(100).with_files_modified(0);
        detector.update(state1);

        // State with file changes
        let state2 = WorkspaceState::new().with_files_hash(200).with_files_modified(1);
        detector.update(state2);

        // Should not stall - meaningful change occurred
        assert!(detector.detect_stall().is_none());
        // Baseline should be recent
        assert!(detector.time_since_meaningful_change() < Duration::from_millis(100));
    }

    /// Test: Triggers stall after timeout with no changes.
    #[test]
    fn test_stall_timeout() {
        // Use a very short timeout for testing
        let config = StallDetectorConfig::default().with_stall_timeout(Duration::from_millis(1));
        let mut detector = StallDetector::new(config);

        // Set baseline to past
        let old_baseline =
            WorkspaceState::new().with_timestamp(Instant::now() - Duration::from_secs(10));
        detector.set_baseline(old_baseline);

        // Should detect stall now
        let stall = detector.detect_stall();
        assert!(stall.is_some());
    }

    /// Test: Classifies analysis paralysis (API calls, no file changes).
    #[test]
    fn test_classify_paralysis() {
        let config = StallDetectorConfig::default()
            .with_stall_timeout(Duration::from_millis(1))
            .with_analysis_paralysis_threshold(10);
        let mut detector = StallDetector::new(config);

        // Set old baseline
        let old_baseline =
            WorkspaceState::new().with_timestamp(Instant::now() - Duration::from_secs(10));
        detector.set_baseline(old_baseline);

        // Simulate API calls without file changes
        for _ in 0..15 {
            detector.record_api_call();
        }

        let stall = detector.detect_stall();
        assert!(stall.is_some());

        match stall {
            Some(StallType::AnalysisParalysis {
                api_calls_without_progress,
                ..
            }) => {
                assert!(api_calls_without_progress >= 10);
            }
            other => panic!("Expected AnalysisParalysis, got {:?}", other),
        }
    }

    /// Test: Classifies research loop (reading without writing).
    #[test]
    fn test_classify_research_loop() {
        let config = StallDetectorConfig::default()
            .with_stall_timeout(Duration::from_millis(1))
            .with_research_loop_threshold(5)
            .with_analysis_paralysis_threshold(100); // Disable API threshold
        let mut detector = StallDetector::new(config);

        // Set old baseline
        let old_baseline =
            WorkspaceState::new().with_timestamp(Instant::now() - Duration::from_secs(10));
        detector.set_baseline(old_baseline);

        // Simulate file reads without writes
        detector.record_file_read("src/main.rs");
        detector.record_file_read("src/lib.rs");
        detector.record_file_read("Cargo.toml");
        detector.record_file_read("README.md");
        detector.record_file_read("src/config.rs");
        detector.record_file_read("src/utils.rs");

        let stall = detector.detect_stall();
        assert!(stall.is_some());

        match stall {
            Some(StallType::ResearchLoop {
                file_reads_without_writes,
                recent_read_paths,
                ..
            }) => {
                assert!(file_reads_without_writes >= 5);
                assert!(!recent_read_paths.is_empty());
            }
            other => panic!("Expected ResearchLoop, got {:?}", other),
        }
    }

    /// Test: Classifies write/delete cycles as thrashing.
    #[test]
    fn test_classify_thrashing() {
        let config = StallDetectorConfig::default()
            .with_stall_timeout(Duration::from_millis(1))
            .with_thrashing_threshold(3)
            .with_analysis_paralysis_threshold(100) // Disable
            .with_research_loop_threshold(100); // Disable
        let mut detector = StallDetector::new(config);

        // Set old baseline
        let old_baseline =
            WorkspaceState::new().with_timestamp(Instant::now() - Duration::from_secs(10));
        detector.set_baseline(old_baseline);

        // Simulate thrashing: write/delete cycles
        for _ in 0..4 {
            detector.record_file_write("temp.rs");
            detector.record_file_delete("temp.rs");
        }

        let stall = detector.detect_stall();
        assert!(stall.is_some());

        match stall {
            Some(StallType::Thrashing {
                write_delete_cycles,
                thrashed_paths,
                ..
            }) => {
                assert!(write_delete_cycles >= 3);
                assert!(thrashed_paths.contains(&"temp.rs".to_string()));
            }
            other => panic!("Expected Thrashing, got {:?}", other),
        }
    }

    /// Test: Generates re-anchor message for stall.
    #[test]
    fn test_reanchor() {
        let stall = StallType::AnalysisParalysis {
            api_calls_without_progress: 15,
            duration_secs: 180,
        };

        let message = ReanchorMessage::from_stall(&stall);

        // Message should contain relevant information
        assert!(!message.summary().is_empty());
        assert!(message.summary().contains("15 API calls"));
        assert!(!message.suggestions().is_empty());
        assert!(message.context().is_some());

        // Full message should be well-formatted
        let full = message.full_message();
        assert!(full.contains("Warning") || full.contains("Alert"));
        assert!(full.contains("Suggested actions:"));
    }

    /// Test: Active work doesn't trigger stall.
    #[test]
    fn test_no_stall_active_work() {
        let config = StallDetectorConfig::default().with_stall_timeout(Duration::from_secs(300));
        let mut detector = StallDetector::new(config);

        // Simulate active work with file modifications
        let state1 = WorkspaceState::new().with_files_hash(100).with_file_writes(1);
        detector.update(state1);

        // More work
        let state2 = WorkspaceState::new().with_files_hash(200).with_file_writes(2);
        detector.update(state2);

        // Even more work
        let state3 = WorkspaceState::new().with_files_hash(300).with_file_writes(3);
        detector.update(state3);

        // Should not detect stall - active work is happening
        assert!(detector.detect_stall().is_none());
    }

    /// Test complete workflow from detection to intervention.
    ///
    /// CAREFUL: the two phases are told apart by how old the baseline is,
    /// with a wide margin on either side of the timeout, because
    /// [`StallDetector::detect_stall`] compares the baseline's real-time age
    /// against it. A 1 ms timeout here made the first assertion a race the
    /// test lost on a loaded host: between `update` and `detect_stall` more
    /// than a millisecond passed, the fresh baseline already looked stale,
    /// and "active work is not a stall" failed with nothing wrong (run
    /// 44226093686, job 134541997841 on m3-agent-harbor-001, 21194 tests on
    /// 16 cores: `assertion failed: detector.detect_stall().is_none()`).
    #[test]
    fn test_complete_workflow() {
        let config = StallDetectorConfig::default()
            .with_stall_timeout(Duration::from_secs(60))
            .with_analysis_paralysis_threshold(5);
        let mut detector = StallDetector::new(config);

        // Initial active state - no stall
        let state = WorkspaceState::new().with_files_hash(100).with_file_writes(1);
        detector.update(state);

        assert!(detector.detect_stall().is_none());

        // Now set old baseline and simulate paralysis
        let old_baseline =
            WorkspaceState::new().with_timestamp(Instant::now() - Duration::from_secs(600));
        detector.set_baseline(old_baseline);

        // Record API calls
        for _ in 0..10 {
            detector.record_api_call();
        }

        // Detect stall
        let stall = detector.detect_stall();
        assert!(stall.is_some());

        // Generate intervention
        let stall_ref = stall.as_ref().unwrap_or(&StallType::CompleteStall { duration_secs: 0 });
        let message = ReanchorMessage::from_stall(stall_ref);

        // Verify message quality
        assert!(!message.suggestions().is_empty());
        let full = message.full_message();
        assert!(full.len() > 50); // Reasonable length

        // Reset and verify clean state
        detector.reset_baseline();
        assert!(detector.detect_stall().is_none());
    }

    /// Test that workspace state snapshot serialization works.
    #[test]
    fn test_snapshot_serialization() {
        let reference = Instant::now();
        let state = WorkspaceState::new()
            .with_files_hash(12345)
            .with_files_modified(3)
            .with_output_bytes(1000)
            .with_last_action("cargo build")
            .with_api_calls(5)
            .with_file_reads(10)
            .with_file_writes(2)
            .with_file_deletes(1);

        let snapshot = state.to_snapshot(reference);

        // Serialize to JSON
        let json = serde_json::to_string(&snapshot);
        assert!(json.is_ok());

        // Deserialize back
        let json_str = json.unwrap_or_default();
        let restored: Result<WorkspaceStateSnapshot, _> = serde_json::from_str(&json_str);
        assert!(restored.is_ok());

        let restored_snapshot = restored.unwrap_or(WorkspaceStateSnapshot {
            timestamp_offset_ms: 0,
            files_hash: 0,
            files_modified: 0,
            output_bytes: 0,
            last_action: None,
            api_calls: 0,
            file_reads: 0,
            file_writes: 0,
            file_deletes: 0,
        });
        assert_eq!(restored_snapshot.files_hash, 12345);
        assert_eq!(restored_snapshot.files_modified, 3);
        assert_eq!(restored_snapshot.api_calls, 5);
    }

    /// Test stall type serialization.
    #[test]
    fn test_stall_type_serialization() {
        let stall = StallType::Thrashing {
            write_delete_cycles: 5,
            thrashed_paths: vec!["file1.rs".to_string(), "file2.rs".to_string()],
            duration_secs: 120,
        };

        let json = serde_json::to_string(&stall);
        assert!(json.is_ok());

        let restored: Result<StallType, _> = serde_json::from_str(&json.unwrap_or_default());
        assert!(restored.is_ok());
        assert_eq!(
            restored.unwrap_or(StallType::CompleteStall { duration_secs: 0 }),
            stall
        );
    }
}
