// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stack sample data structure for hang diagnosis.
//!
//! This module defines the `StackSample` struct which represents a point-in-time
//! snapshot of a thread's call stack. Samples are collected during L2 diagnosis
//! to detect patterns like busy loops, deadlocks, and stuck processes.
//!
//! # Sample Collection
//!
//! Stack samples are typically collected at regular intervals (e.g., every 200ms)
//! over the L2 diagnostic budget (3 seconds). Multiple samples are compared to
//! determine if the stack is stable (indicating a hang) or changing (indicating
//! normal execution).
//!
//! # Example
//!
//! ```
//! use ah_hang_diag::stack::{StackFrame, StackFingerprint, StackSample};
//!
//! let frames = vec![
//!     StackFrame::from_address(0x1000),
//!     StackFrame::from_address(0x2000),
//! ];
//!
//! let sample = StackSample::new(12345, frames);
//!
//! // Access sample properties
//! assert_eq!(sample.thread_id, 12345);
//! assert_eq!(sample.frames.len(), 2);
//! ```

#![deny(clippy::unwrap_used, clippy::expect_used)]

use super::fingerprint::StackFingerprint;
use super::frame::StackFrame;
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// A point-in-time snapshot of a thread's call stack.
///
/// This struct captures the complete call stack for a single thread at a
/// specific moment. Multiple samples over time are used to detect stable
/// stacks (potential hangs) versus changing stacks (normal execution).
///
/// # Fields
///
/// - `timestamp`: Unix milliseconds when the sample was taken
/// - `thread_id`: The OS thread ID (TID on Linux)
/// - `frames`: The call stack frames, from top (current) to bottom (entry)
/// - `fingerprint`: A hash for fast comparison with other samples
///
/// # Serialization
///
/// The struct is serializable for inclusion in diagnostic evidence bundles.
///
/// # Example
///
/// ```
/// use ah_hang_diag::stack::{StackFrame, StackSample};
///
/// // Create a sample from frames
/// let frames = vec![
///     StackFrame::with_symbol(0x1000, "main"),
///     StackFrame::with_symbol(0x2000, "process"),
/// ];
///
/// let sample = StackSample::new(1234, frames);
/// assert_eq!(sample.thread_id, 1234);
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackSample {
    /// Unix timestamp in milliseconds when this sample was collected.
    ///
    /// This allows samples to be ordered chronologically and can be used
    /// to calculate the duration between samples when computing rates.
    pub timestamp: u64,

    /// The OS thread ID that was sampled.
    ///
    /// On Linux, this is the TID (Thread ID) from gettid(). This allows
    /// tracking multiple threads within a process and detecting per-thread
    /// hang patterns.
    pub thread_id: u32,

    /// The call stack frames, ordered from top to bottom.
    ///
    /// The first frame (index 0) is the currently executing function.
    /// The last frame is typically the thread entry point (e.g., main
    /// or thread_start).
    ///
    /// The number of frames may be limited by stack unwinding depth limits.
    pub frames: Vec<StackFrame>,

    /// A fingerprint for fast equality comparison.
    ///
    /// The fingerprint is computed from frame addresses and allows O(1)
    /// comparison between samples without examining individual frames.
    pub fingerprint: StackFingerprint,
}

impl StackSample {
    /// Creates a new stack sample from a thread ID and frames.
    ///
    /// The timestamp is automatically set to the current time, and the
    /// fingerprint is computed from the provided frames.
    ///
    /// # Arguments
    ///
    /// * `thread_id` - The OS thread ID being sampled
    /// * `frames` - The call stack frames, from top (current) to bottom
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::{StackFrame, StackSample};
    ///
    /// let sample = StackSample::new(1234, vec![
    ///     StackFrame::from_address(0x1000),
    ///     StackFrame::from_address(0x2000),
    /// ]);
    /// ```
    pub fn new(thread_id: u32, frames: Vec<StackFrame>) -> Self {
        let fingerprint = StackFingerprint::from_frames(&frames);
        let timestamp = current_unix_millis();

        Self {
            timestamp,
            thread_id,
            frames,
            fingerprint,
        }
    }

    /// Creates a new stack sample with an explicit timestamp.
    ///
    /// This is useful for testing or when reconstructing samples from
    /// stored data.
    ///
    /// # Arguments
    ///
    /// * `timestamp` - Unix milliseconds
    /// * `thread_id` - The OS thread ID
    /// * `frames` - The call stack frames
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::{StackFrame, StackSample};
    ///
    /// let sample = StackSample::with_timestamp(
    ///     1700000000000, // Fixed timestamp
    ///     1234,
    ///     vec![StackFrame::from_address(0x1000)],
    /// );
    ///
    /// assert_eq!(sample.timestamp, 1700000000000);
    /// ```
    pub fn with_timestamp(timestamp: u64, thread_id: u32, frames: Vec<StackFrame>) -> Self {
        let fingerprint = StackFingerprint::from_frames(&frames);

        Self {
            timestamp,
            thread_id,
            frames,
            fingerprint,
        }
    }

    /// Creates a builder for constructing stack samples with full control.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::{StackFrame, StackSample};
    ///
    /// let sample = StackSample::builder()
    ///     .thread_id(1234)
    ///     .frames(vec![StackFrame::from_address(0x1000)])
    ///     .build();
    /// ```
    pub fn builder() -> StackSampleBuilder {
        StackSampleBuilder::new()
    }

    /// Returns the number of frames in this sample.
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Returns `true` if this sample has no frames.
    ///
    /// An empty sample typically indicates that stack unwinding failed
    /// or the thread was not available for sampling.
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Returns the top (most recent) frame, if any.
    ///
    /// This is the currently executing function.
    pub fn top_frame(&self) -> Option<&StackFrame> {
        self.frames.first()
    }

    /// Returns the bottom (oldest) frame, if any.
    ///
    /// This is typically the thread entry point.
    pub fn bottom_frame(&self) -> Option<&StackFrame> {
        self.frames.last()
    }

    /// Checks if any frame in the stack appears to be a futex wait.
    ///
    /// This is useful for detecting deadlock or contention scenarios
    /// where the thread is blocked waiting for a lock.
    ///
    /// # Returns
    ///
    /// `true` if any frame's symbol suggests a futex wait operation.
    pub fn has_futex_wait(&self) -> bool {
        self.frames.iter().any(|f| f.is_futex_wait())
    }

    /// Checks if any frame in the stack appears to be a synchronization primitive.
    ///
    /// This includes mutexes, condition variables, semaphores, and other
    /// blocking synchronization operations.
    ///
    /// # Returns
    ///
    /// `true` if any frame suggests the thread is in a sync wait.
    pub fn has_sync_wait(&self) -> bool {
        self.frames.iter().any(|f| f.is_sync_primitive())
    }

    /// Returns all frames that appear to be synchronization waits.
    ///
    /// Useful for detailed diagnosis of what lock or condition the
    /// thread is waiting on.
    pub fn sync_frames(&self) -> Vec<&StackFrame> {
        self.frames.iter().filter(|f| f.is_sync_primitive()).collect()
    }
}

impl PartialEq for StackSample {
    /// Two samples are equal if they have the same fingerprint.
    ///
    /// This is a fast comparison that does not examine individual frames.
    /// For most purposes, this is sufficient since the fingerprint is
    /// computed from all frame addresses.
    fn eq(&self, other: &Self) -> bool {
        self.fingerprint == other.fingerprint
    }
}

impl Eq for StackSample {}

impl std::hash::Hash for StackSample {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.fingerprint.hash(state);
    }
}

/// Builder for constructing `StackSample` instances.
#[derive(Debug, Clone, Default)]
pub struct StackSampleBuilder {
    timestamp: Option<u64>,
    thread_id: u32,
    frames: Vec<StackFrame>,
}

impl StackSampleBuilder {
    /// Creates a new builder with default values.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the timestamp (Unix milliseconds).
    ///
    /// If not set, the current time will be used when building.
    pub fn timestamp(mut self, timestamp: u64) -> Self {
        self.timestamp = Some(timestamp);
        self
    }

    /// Sets the thread ID.
    pub fn thread_id(mut self, thread_id: u32) -> Self {
        self.thread_id = thread_id;
        self
    }

    /// Sets the stack frames.
    pub fn frames(mut self, frames: Vec<StackFrame>) -> Self {
        self.frames = frames;
        self
    }

    /// Adds a single frame to the stack.
    pub fn push_frame(mut self, frame: StackFrame) -> Self {
        self.frames.push(frame);
        self
    }

    /// Builds the `StackSample`.
    ///
    /// The fingerprint is computed automatically from the frames.
    pub fn build(self) -> StackSample {
        let timestamp = self.timestamp.unwrap_or_else(current_unix_millis);
        let fingerprint = StackFingerprint::from_frames(&self.frames);

        StackSample {
            timestamp,
            thread_id: self.thread_id,
            frames: self.frames,
            fingerprint,
        }
    }
}

/// Returns the current Unix time in milliseconds.
fn current_unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_new_sample() {
        let frames = vec![
            StackFrame::from_address(0x1000),
            StackFrame::from_address(0x2000),
        ];

        let sample = StackSample::new(1234, frames);

        assert_eq!(sample.thread_id, 1234);
        assert_eq!(sample.frame_count(), 2);
        assert!(sample.timestamp > 0);
    }

    #[test]
    fn test_with_timestamp() {
        let sample = StackSample::with_timestamp(
            1700000000000,
            5678,
            vec![StackFrame::from_address(0x3000)],
        );

        assert_eq!(sample.timestamp, 1700000000000);
        assert_eq!(sample.thread_id, 5678);
    }

    #[test]
    fn test_builder() {
        let sample = StackSample::builder()
            .timestamp(1234567890000)
            .thread_id(999)
            .frames(vec![
                StackFrame::from_address(0x1000),
                StackFrame::from_address(0x2000),
            ])
            .build();

        assert_eq!(sample.timestamp, 1234567890000);
        assert_eq!(sample.thread_id, 999);
        assert_eq!(sample.frame_count(), 2);
    }

    #[test]
    fn test_builder_push_frame() {
        let sample = StackSample::builder()
            .thread_id(1)
            .push_frame(StackFrame::from_address(0x1000))
            .push_frame(StackFrame::from_address(0x2000))
            .build();

        assert_eq!(sample.frame_count(), 2);
    }

    #[test]
    fn test_empty_sample() {
        let sample = StackSample::new(1, vec![]);
        assert!(sample.is_empty());
        assert_eq!(sample.frame_count(), 0);
        assert!(sample.top_frame().is_none());
        assert!(sample.bottom_frame().is_none());
    }

    #[test]
    fn test_top_and_bottom_frame() {
        let frames = vec![
            StackFrame::with_symbol(0x1000, "top_function"),
            StackFrame::with_symbol(0x2000, "middle_function"),
            StackFrame::with_symbol(0x3000, "bottom_function"),
        ];

        let sample = StackSample::new(1, frames);

        assert_eq!(
            sample.top_frame().and_then(|f| f.symbol.as_deref()),
            Some("top_function")
        );
        assert_eq!(
            sample.bottom_frame().and_then(|f| f.symbol.as_deref()),
            Some("bottom_function")
        );
    }

    #[test]
    fn test_has_futex_wait() {
        let without_futex = StackSample::new(
            1,
            vec![
                StackFrame::with_symbol(0x1, "normal_function"),
                StackFrame::with_symbol(0x2, "another_function"),
            ],
        );
        assert!(!without_futex.has_futex_wait());

        let with_futex = StackSample::new(
            1,
            vec![
                StackFrame::with_symbol(0x1, "normal_function"),
                StackFrame::with_symbol(0x2, "futex_wait"),
            ],
        );
        assert!(with_futex.has_futex_wait());
    }

    #[test]
    fn test_has_sync_wait() {
        let without_sync = StackSample::new(1, vec![StackFrame::with_symbol(0x1, "process_data")]);
        assert!(!without_sync.has_sync_wait());

        let with_sync = StackSample::new(
            1,
            vec![
                StackFrame::with_symbol(0x1, "process_data"),
                StackFrame::with_symbol(0x2, "pthread_mutex_lock"),
            ],
        );
        assert!(with_sync.has_sync_wait());
    }

    #[test]
    fn test_sync_frames() {
        let sample = StackSample::new(
            1,
            vec![
                StackFrame::with_symbol(0x1, "process_data"),
                StackFrame::with_symbol(0x2, "pthread_mutex_lock"),
                StackFrame::with_symbol(0x3, "user_code"),
                StackFrame::with_symbol(0x4, "pthread_cond_wait"),
            ],
        );

        let sync_frames = sample.sync_frames();
        assert_eq!(sync_frames.len(), 2);
    }

    #[test]
    fn test_equality_by_fingerprint() {
        let frames1 = vec![
            StackFrame::from_address(0x1000),
            StackFrame::from_address(0x2000),
        ];
        let frames2 = frames1.clone();

        let sample1 = StackSample::with_timestamp(100, 1, frames1);
        let sample2 = StackSample::with_timestamp(200, 2, frames2); // Different timestamp and thread

        // Should be equal because frames are the same
        assert_eq!(sample1, sample2);
    }

    #[test]
    fn test_inequality_different_frames() {
        let sample1 = StackSample::new(1, vec![StackFrame::from_address(0x1000)]);
        let sample2 = StackSample::new(1, vec![StackFrame::from_address(0x2000)]);

        assert_ne!(sample1, sample2);
    }

    #[test]
    fn test_hash_consistency() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let frames = vec![StackFrame::from_address(0x1000)];
        let sample1 = StackSample::new(1, frames.clone());
        let sample2 = StackSample::new(2, frames);

        let mut hasher1 = DefaultHasher::new();
        let mut hasher2 = DefaultHasher::new();

        sample1.hash(&mut hasher1);
        sample2.hash(&mut hasher2);

        assert_eq!(hasher1.finish(), hasher2.finish());
    }

    #[test]
    fn test_serialization() {
        let sample = StackSample::with_timestamp(
            1700000000000,
            1234,
            vec![
                StackFrame::with_symbol(0x1000, "main"),
                StackFrame::with_symbol(0x2000, "work"),
            ],
        );

        let json = serde_json::to_string(&sample);
        assert!(json.is_ok());

        if let Ok(json_str) = json {
            let restored: Result<StackSample, _> = serde_json::from_str(&json_str);
            assert!(restored.is_ok());
            if let Ok(restored_sample) = restored {
                assert_eq!(sample.timestamp, restored_sample.timestamp);
                assert_eq!(sample.thread_id, restored_sample.thread_id);
                assert_eq!(sample.frame_count(), restored_sample.frame_count());
                assert_eq!(sample, restored_sample);
            }
        }
    }

    #[test]
    fn test_fingerprint_computed_correctly() {
        let frames = vec![
            StackFrame::from_address(0x1000),
            StackFrame::from_address(0x2000),
        ];

        let sample = StackSample::new(1, frames.clone());
        let expected_fingerprint = StackFingerprint::from_frames(&frames);

        assert!(sample.fingerprint.matches(&expected_fingerprint));
    }
}
