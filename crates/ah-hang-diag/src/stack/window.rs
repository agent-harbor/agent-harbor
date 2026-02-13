// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stack sample window for multi-sample collection and analysis.
//!
//! This module provides the `StackWindow` struct which maintains a rolling
//! window of stack samples. It supports computing aggregate statistics like
//! average similarity and detecting when all samples are identical.
//!
//! # Use Cases
//!
//! - **Busy loop detection**: Collect samples over time; if all are identical
//!   with high CPU usage, the process is likely in a busy loop.
//!
//! - **Deadlock detection**: Stable stacks with low CPU and futex waits
//!   suggest the process is blocked waiting for a lock.
//!
//! - **Normal execution verification**: Varying stacks indicate the process
//!   is making forward progress through different code paths.
//!
//! # Example
//!
//! ```
//! use ah_hang_diag::stack::{StackFrame, StackSample, StackWindow};
//!
//! let mut window = StackWindow::new(5); // Keep last 5 samples
//!
//! // Add samples over time
//! for i in 0..3 {
//!     let sample = StackSample::new(1234, vec![
//!         StackFrame::from_address(0x1000 + i * 0x100),
//!     ]);
//!     window.push(sample);
//! }
//!
//! // Analyze
//! assert_eq!(window.len(), 3);
//! assert!(!window.all_identical()); // Different stacks
//! ```

#![deny(clippy::unwrap_used, clippy::expect_used)]

use super::sample::StackSample;
use super::similarity::StackSimilarity;
use std::collections::VecDeque;

/// Default maximum number of samples to retain in the window.
const DEFAULT_WINDOW_SIZE: usize = 10;

/// A rolling window of stack samples for aggregate analysis.
///
/// The window maintains up to `max_size` samples. When full, pushing a new
/// sample removes the oldest one. This allows tracking stack behavior over
/// a configurable time period.
///
/// # Thread Safety
///
/// The window is not thread-safe. If concurrent access is needed, wrap it
/// in appropriate synchronization primitives.
///
/// # Example
///
/// ```
/// use ah_hang_diag::stack::{StackFrame, StackSample, StackWindow};
///
/// let mut window = StackWindow::new(3);
///
/// // Push 5 samples; only last 3 will be kept
/// for i in 0..5 {
///     window.push(StackSample::new(1, vec![
///         StackFrame::from_address(i as u64 * 0x1000),
///     ]));
/// }
///
/// assert_eq!(window.len(), 3);
/// ```
#[derive(Debug)]
pub struct StackWindow {
    /// The sample storage, with newest samples at the back.
    samples: VecDeque<StackSample>,

    /// Maximum number of samples to retain.
    max_size: usize,
}

impl StackWindow {
    /// Creates a new stack window with the specified maximum size.
    ///
    /// # Arguments
    ///
    /// * `max_size` - Maximum number of samples to retain. If 0, defaults to 10.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::StackWindow;
    ///
    /// let window = StackWindow::new(5);
    /// assert_eq!(window.max_size(), 5);
    /// ```
    pub fn new(max_size: usize) -> Self {
        let effective_size = if max_size == 0 {
            DEFAULT_WINDOW_SIZE
        } else {
            max_size
        };

        Self {
            samples: VecDeque::with_capacity(effective_size),
            max_size: effective_size,
        }
    }

    /// Pushes a new sample into the window.
    ///
    /// If the window is at capacity, the oldest sample is removed.
    ///
    /// # Arguments
    ///
    /// * `sample` - The stack sample to add.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::{StackFrame, StackSample, StackWindow};
    ///
    /// let mut window = StackWindow::new(2);
    ///
    /// window.push(StackSample::new(1, vec![StackFrame::from_address(0x1000)]));
    /// window.push(StackSample::new(1, vec![StackFrame::from_address(0x2000)]));
    ///
    /// // Window is now full
    /// assert_eq!(window.len(), 2);
    ///
    /// // Pushing another removes the oldest
    /// window.push(StackSample::new(1, vec![StackFrame::from_address(0x3000)]));
    /// assert_eq!(window.len(), 2);
    /// ```
    pub fn push(&mut self, sample: StackSample) {
        // Remove oldest if at capacity
        if self.samples.len() >= self.max_size {
            self.samples.pop_front();
        }

        self.samples.push_back(sample);
    }

    /// Computes the average pairwise similarity across all samples.
    ///
    /// This uses Jaccard similarity to compare each pair of samples and
    /// returns the mean. Higher values indicate more stable stacks.
    ///
    /// # Returns
    ///
    /// - 1.0 if all samples are identical or there's only one sample
    /// - 0.0 to 1.0 based on overlap between samples
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::{StackFrame, StackSample, StackWindow};
    ///
    /// let mut window = StackWindow::new(3);
    ///
    /// // Add identical samples
    /// for _ in 0..3 {
    ///     window.push(StackSample::new(1, vec![StackFrame::from_address(0x1000)]));
    /// }
    ///
    /// assert!((window.average_similarity() - 1.0).abs() < f32::EPSILON);
    /// ```
    pub fn average_similarity(&self) -> f32 {
        let samples: Vec<_> = self.samples.iter().cloned().collect();
        StackSimilarity::average_pairwise(&samples)
    }

    /// Checks if all samples in the window have identical fingerprints.
    ///
    /// This is a fast O(n) check that doesn't compute full similarity.
    /// Use this when you only need to know if the stack has been stable.
    ///
    /// # Returns
    ///
    /// - `true` if all samples have the same fingerprint, or if the window
    ///   has fewer than 2 samples
    /// - `false` if any sample has a different fingerprint
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::{StackFrame, StackSample, StackWindow};
    ///
    /// let mut window = StackWindow::new(5);
    ///
    /// // Same stack
    /// window.push(StackSample::new(1, vec![StackFrame::from_address(0x1000)]));
    /// window.push(StackSample::new(1, vec![StackFrame::from_address(0x1000)]));
    ///
    /// assert!(window.all_identical());
    ///
    /// // Different stack
    /// window.push(StackSample::new(1, vec![StackFrame::from_address(0x2000)]));
    ///
    /// assert!(!window.all_identical());
    /// ```
    pub fn all_identical(&self) -> bool {
        let samples: Vec<_> = self.samples.iter().cloned().collect();
        StackSimilarity::all_identical(&samples)
    }

    /// Returns a reference to the samples in the window.
    ///
    /// Samples are ordered from oldest (front) to newest (back).
    pub fn samples(&self) -> &VecDeque<StackSample> {
        &self.samples
    }

    /// Returns the number of samples currently in the window.
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// Returns `true` if the window contains no samples.
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Returns the maximum capacity of the window.
    pub fn max_size(&self) -> usize {
        self.max_size
    }

    /// Returns `true` if the window is at capacity.
    pub fn is_full(&self) -> bool {
        self.samples.len() >= self.max_size
    }

    /// Returns the most recent sample, if any.
    pub fn latest(&self) -> Option<&StackSample> {
        self.samples.back()
    }

    /// Returns the oldest sample in the window, if any.
    pub fn oldest(&self) -> Option<&StackSample> {
        self.samples.front()
    }

    /// Returns an iterator over samples from oldest to newest.
    pub fn iter(&self) -> impl Iterator<Item = &StackSample> {
        self.samples.iter()
    }

    /// Clears all samples from the window.
    pub fn clear(&mut self) {
        self.samples.clear();
    }

    /// Checks if any sample in the window has a futex wait frame.
    ///
    /// This is useful for detecting potential deadlock or lock contention
    /// scenarios.
    ///
    /// # Returns
    ///
    /// `true` if any sample contains a frame suggesting a futex wait.
    pub fn has_futex_wait(&self) -> bool {
        self.samples.iter().any(|s| s.has_futex_wait())
    }

    /// Checks if any sample in the window has a synchronization wait.
    ///
    /// This includes mutex locks, condition waits, semaphores, etc.
    pub fn has_sync_wait(&self) -> bool {
        self.samples.iter().any(|s| s.has_sync_wait())
    }

    /// Computes the time span covered by the samples in milliseconds.
    ///
    /// Returns 0 if there are fewer than 2 samples.
    pub fn time_span_ms(&self) -> u64 {
        if self.samples.len() < 2 {
            return 0;
        }

        if let (Some(oldest), Some(newest)) = (self.samples.front(), self.samples.back()) {
            newest.timestamp.saturating_sub(oldest.timestamp)
        } else {
            0
        }
    }
}

impl Default for StackWindow {
    fn default() -> Self {
        Self::new(DEFAULT_WINDOW_SIZE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stack::StackFrame;

    fn make_sample(thread_id: u32, addresses: &[u64]) -> StackSample {
        let frames: Vec<StackFrame> =
            addresses.iter().map(|&a| StackFrame::from_address(a)).collect();
        StackSample::new(thread_id, frames)
    }

    fn make_sample_with_ts(timestamp: u64, addresses: &[u64]) -> StackSample {
        let frames: Vec<StackFrame> =
            addresses.iter().map(|&a| StackFrame::from_address(a)).collect();
        StackSample::with_timestamp(timestamp, 1, frames)
    }

    #[test]
    fn test_new_window() {
        let window = StackWindow::new(5);
        assert_eq!(window.max_size(), 5);
        assert_eq!(window.len(), 0);
        assert!(window.is_empty());
        assert!(!window.is_full());
    }

    #[test]
    fn test_default_size() {
        let window = StackWindow::new(0);
        assert_eq!(window.max_size(), DEFAULT_WINDOW_SIZE);
    }

    #[test]
    fn test_push_and_len() {
        let mut window = StackWindow::new(5);

        window.push(make_sample(1, &[0x1000]));
        assert_eq!(window.len(), 1);

        window.push(make_sample(1, &[0x2000]));
        assert_eq!(window.len(), 2);
    }

    #[test]
    fn test_window_capacity() {
        let mut window = StackWindow::new(3);

        for i in 0..5 {
            window.push(make_sample(1, &[i as u64 * 0x1000]));
        }

        // Only 3 samples should be retained
        assert_eq!(window.len(), 3);
        assert!(window.is_full());
    }

    #[test]
    fn test_oldest_removed_on_overflow() {
        let mut window = StackWindow::new(2);

        window.push(make_sample(1, &[0x1000])); // Oldest
        window.push(make_sample(1, &[0x2000]));
        window.push(make_sample(1, &[0x3000])); // Newest

        // Oldest (0x1000) should have been removed
        if let Some(oldest) = window.oldest() {
            assert_eq!(oldest.frames[0].address, 0x2000);
        }

        if let Some(newest) = window.latest() {
            assert_eq!(newest.frames[0].address, 0x3000);
        }
    }

    #[test]
    fn test_average_similarity_all_identical() {
        let mut window = StackWindow::new(5);

        for _ in 0..3 {
            window.push(make_sample(1, &[0x1000, 0x2000]));
        }

        let avg = window.average_similarity();
        assert!((avg - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_average_similarity_mixed() {
        let mut window = StackWindow::new(5);

        window.push(make_sample(1, &[0x1000]));
        window.push(make_sample(1, &[0x1000]));
        window.push(make_sample(1, &[0x2000]));

        // Pairs: s0-s1: 1.0, s0-s2: 0.0, s1-s2: 0.0
        // Average = (1.0 + 0.0 + 0.0) / 3 ≈ 0.333
        let avg = window.average_similarity();
        assert!((avg - (1.0 / 3.0)).abs() < 0.01);
    }

    #[test]
    fn test_average_similarity_empty() {
        let window = StackWindow::new(5);
        let avg = window.average_similarity();
        assert!((avg - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_average_similarity_single() {
        let mut window = StackWindow::new(5);
        window.push(make_sample(1, &[0x1000]));

        let avg = window.average_similarity();
        assert!((avg - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_all_identical_true() {
        let mut window = StackWindow::new(5);

        for _ in 0..3 {
            window.push(make_sample(1, &[0x1000, 0x2000]));
        }

        assert!(window.all_identical());
    }

    #[test]
    fn test_all_identical_false() {
        let mut window = StackWindow::new(5);

        window.push(make_sample(1, &[0x1000]));
        window.push(make_sample(1, &[0x2000]));

        assert!(!window.all_identical());
    }

    #[test]
    fn test_all_identical_empty() {
        let window = StackWindow::new(5);
        assert!(window.all_identical());
    }

    #[test]
    fn test_all_identical_single() {
        let mut window = StackWindow::new(5);
        window.push(make_sample(1, &[0x1000]));
        assert!(window.all_identical());
    }

    #[test]
    fn test_samples_accessor() {
        let mut window = StackWindow::new(5);

        window.push(make_sample(1, &[0x1000]));
        window.push(make_sample(1, &[0x2000]));

        let samples = window.samples();
        assert_eq!(samples.len(), 2);
    }

    #[test]
    fn test_latest_and_oldest() {
        let mut window = StackWindow::new(5);

        window.push(make_sample(1, &[0x1000]));
        window.push(make_sample(1, &[0x2000]));
        window.push(make_sample(1, &[0x3000]));

        assert_eq!(window.oldest().map(|s| s.frames[0].address), Some(0x1000));
        assert_eq!(window.latest().map(|s| s.frames[0].address), Some(0x3000));
    }

    #[test]
    fn test_latest_and_oldest_empty() {
        let window = StackWindow::new(5);
        assert!(window.oldest().is_none());
        assert!(window.latest().is_none());
    }

    #[test]
    fn test_iter() {
        let mut window = StackWindow::new(5);

        window.push(make_sample(1, &[0x1000]));
        window.push(make_sample(1, &[0x2000]));

        let addresses: Vec<u64> = window.iter().map(|s| s.frames[0].address).collect();
        assert_eq!(addresses, vec![0x1000, 0x2000]);
    }

    #[test]
    fn test_clear() {
        let mut window = StackWindow::new(5);

        window.push(make_sample(1, &[0x1000]));
        window.push(make_sample(1, &[0x2000]));

        assert!(!window.is_empty());
        window.clear();
        assert!(window.is_empty());
        assert_eq!(window.len(), 0);
    }

    #[test]
    fn test_has_futex_wait() {
        let mut window = StackWindow::new(5);

        // No futex
        window.push(StackSample::new(
            1,
            vec![StackFrame::with_symbol(0x1, "normal_function")],
        ));
        assert!(!window.has_futex_wait());

        // Add futex
        window.push(StackSample::new(
            1,
            vec![StackFrame::with_symbol(0x2, "futex_wait")],
        ));
        assert!(window.has_futex_wait());
    }

    #[test]
    fn test_has_sync_wait() {
        let mut window = StackWindow::new(5);

        // No sync
        window.push(StackSample::new(
            1,
            vec![StackFrame::with_symbol(0x1, "process_data")],
        ));
        assert!(!window.has_sync_wait());

        // Add mutex
        window.push(StackSample::new(
            1,
            vec![StackFrame::with_symbol(0x2, "pthread_mutex_lock")],
        ));
        assert!(window.has_sync_wait());
    }

    #[test]
    fn test_time_span_ms() {
        let mut window = StackWindow::new(5);

        // Single sample
        window.push(make_sample_with_ts(1000, &[0x1000]));
        assert_eq!(window.time_span_ms(), 0);

        // Multiple samples
        window.push(make_sample_with_ts(1500, &[0x2000]));
        assert_eq!(window.time_span_ms(), 500);

        window.push(make_sample_with_ts(2000, &[0x3000]));
        assert_eq!(window.time_span_ms(), 1000);
    }

    #[test]
    fn test_time_span_ms_empty() {
        let window = StackWindow::new(5);
        assert_eq!(window.time_span_ms(), 0);
    }

    #[test]
    fn test_default() {
        let window = StackWindow::default();
        assert_eq!(window.max_size(), DEFAULT_WINDOW_SIZE);
    }

    #[test]
    fn test_window_average_similarity() {
        // Comprehensive test from the spec
        let mut window = StackWindow::new(5);

        // All identical stacks
        for _ in 0..4 {
            window.push(make_sample(1, &[0x1000, 0x2000, 0x3000]));
        }

        let avg = window.average_similarity();
        assert!(
            (avg - 1.0).abs() < f32::EPSILON,
            "Expected average similarity 1.0 for identical stacks, got {}",
            avg
        );

        // Clear and test with varying stacks
        window.clear();

        window.push(make_sample(1, &[0x1000, 0x2000]));
        window.push(make_sample(1, &[0x2000, 0x3000]));
        window.push(make_sample(1, &[0x3000, 0x4000]));

        let avg = window.average_similarity();
        // Each pair has 1 shared address out of 3 unique
        // Jaccard for each pair = 1/3
        // Average should be around 0.33
        assert!(
            avg > 0.0 && avg < 1.0,
            "Expected partial similarity for varying stacks, got {}",
            avg
        );
    }
}
