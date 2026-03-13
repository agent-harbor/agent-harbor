// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stack similarity comparison using Jaccard similarity.
//!
//! This module provides the `StackSimilarity` struct for comparing stack samples
//! and computing similarity scores. The primary use case is detecting when a
//! process is executing the same code path across multiple samples, which may
//! indicate a hang or busy loop.
//!
//! # Similarity Metric
//!
//! We use the Jaccard similarity coefficient to compare stacks:
//!
//! ```text
//! J(A, B) = |A ∩ B| / |A ∪ B|
//! ```
//!
//! Where A and B are the sets of frame addresses in each stack. This gives:
//! - 1.0 for identical stacks (same addresses)
//! - 0.0 for completely disjoint stacks (no shared addresses)
//! - Values in between for partial overlap
//!
//! # Fast Path
//!
//! For stacks with identical fingerprints, we can skip the full Jaccard
//! calculation and return 1.0 immediately. This optimizes the common case
//! of detecting stable (unchanging) stacks.
//!
//! # Example
//!
//! ```
//! use ah_hang_diag::stack::{StackFrame, StackSample, StackSimilarity};
//!
//! let sample1 = StackSample::new(1, vec![
//!     StackFrame::from_address(0x1000),
//!     StackFrame::from_address(0x2000),
//! ]);
//!
//! let sample2 = StackSample::new(1, vec![
//!     StackFrame::from_address(0x1000),
//!     StackFrame::from_address(0x2000),
//! ]);
//!
//! // Identical stacks have similarity 1.0
//! let similarity = StackSimilarity::compare(&sample1, &sample2);
//! assert!((similarity - 1.0).abs() < f32::EPSILON);
//!
//! // Fast path check for identical fingerprints
//! assert!(StackSimilarity::identical(&sample1, &sample2));
//! ```

#![deny(clippy::unwrap_used, clippy::expect_used)]

use super::sample::StackSample;
use std::collections::HashSet;

/// Utility struct for computing stack similarity.
///
/// This is a stateless utility struct that provides static methods for
/// comparing stack samples. No instance state is needed.
///
/// # Algorithm
///
/// The similarity is computed using the Jaccard index, which measures the
/// overlap between two sets. For stacks A and B:
///
/// - Let A_addrs = set of frame addresses in stack A
/// - Let B_addrs = set of frame addresses in stack B
/// - Jaccard = |A_addrs ∩ B_addrs| / |A_addrs ∪ B_addrs|
///
/// # Performance
///
/// - Identical fingerprints: O(1) comparison
/// - Different fingerprints: O(n + m) where n and m are frame counts
///
/// # Example
///
/// ```
/// use ah_hang_diag::stack::{StackFrame, StackSample, StackSimilarity};
///
/// let a = StackSample::new(1, vec![
///     StackFrame::from_address(0x1000),
///     StackFrame::from_address(0x2000),
///     StackFrame::from_address(0x3000),
/// ]);
///
/// let b = StackSample::new(1, vec![
///     StackFrame::from_address(0x1000),
///     StackFrame::from_address(0x2000),
///     StackFrame::from_address(0x4000), // Different
/// ]);
///
/// // 2 shared out of 4 unique = 0.5
/// let sim = StackSimilarity::compare(&a, &b);
/// assert!((sim - 0.5).abs() < f32::EPSILON);
/// ```
pub struct StackSimilarity;

impl StackSimilarity {
    /// Compares two stack samples and returns a similarity score from 0.0 to 1.0.
    ///
    /// The score represents the Jaccard similarity coefficient:
    /// - 1.0: Identical stacks (all frame addresses match)
    /// - 0.0: Completely disjoint stacks (no shared addresses)
    /// - 0.0-1.0: Partial overlap
    ///
    /// # Fast Path
    ///
    /// If both samples have the same fingerprint, returns 1.0 immediately
    /// without computing the full Jaccard similarity.
    ///
    /// # Edge Cases
    ///
    /// - If both samples are empty, returns 1.0 (empty sets are considered identical)
    /// - If one sample is empty and the other is not, returns 0.0
    ///
    /// # Arguments
    ///
    /// * `a` - First stack sample
    /// * `b` - Second stack sample
    ///
    /// # Returns
    ///
    /// A similarity score in the range [0.0, 1.0].
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::{StackFrame, StackSample, StackSimilarity};
    ///
    /// let a = StackSample::new(1, vec![StackFrame::from_address(0x1000)]);
    /// let b = StackSample::new(1, vec![StackFrame::from_address(0x2000)]);
    ///
    /// // No overlap
    /// assert_eq!(StackSimilarity::compare(&a, &b), 0.0);
    /// ```
    pub fn compare(a: &StackSample, b: &StackSample) -> f32 {
        // Fast path: identical fingerprints mean identical stacks
        if a.fingerprint.matches(&b.fingerprint) {
            return 1.0;
        }

        // Handle empty samples
        if a.is_empty() && b.is_empty() {
            return 1.0;
        }
        if a.is_empty() || b.is_empty() {
            return 0.0;
        }

        // Collect addresses into sets for Jaccard calculation
        let set_a: HashSet<u64> = a.frames.iter().map(|f| f.address).collect();
        let set_b: HashSet<u64> = b.frames.iter().map(|f| f.address).collect();

        // Calculate intersection and union sizes
        let intersection_size = set_a.intersection(&set_b).count();
        let union_size = set_a.union(&set_b).count();

        // Jaccard similarity = |A ∩ B| / |A ∪ B|
        if union_size == 0 {
            1.0 // Both empty (should be caught above, but defensive)
        } else {
            intersection_size as f32 / union_size as f32
        }
    }

    /// Checks if two samples have identical fingerprints (fast equality check).
    ///
    /// This is a constant-time operation that compares the pre-computed
    /// fingerprints of each sample. Use this for quick checks when you
    /// only need to know if stacks are exactly identical.
    ///
    /// # Arguments
    ///
    /// * `a` - First stack sample
    /// * `b` - Second stack sample
    ///
    /// # Returns
    ///
    /// `true` if the samples have identical fingerprints (and thus identical
    /// frame address sequences), `false` otherwise.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::{StackFrame, StackSample, StackSimilarity};
    ///
    /// let frames = vec![StackFrame::from_address(0x1000)];
    /// let a = StackSample::new(1, frames.clone());
    /// let b = StackSample::new(2, frames);
    ///
    /// assert!(StackSimilarity::identical(&a, &b));
    /// ```
    pub fn identical(a: &StackSample, b: &StackSample) -> bool {
        a.fingerprint.matches(&b.fingerprint)
    }

    /// Computes the average similarity across all pairs in a slice of samples.
    ///
    /// This is useful for analyzing a window of samples to determine overall
    /// stack stability.
    ///
    /// # Algorithm
    ///
    /// Computes the mean of all pairwise similarities:
    /// - For n samples, there are n*(n-1)/2 unique pairs
    /// - Returns 1.0 if there are 0 or 1 samples (no pairs to compare)
    ///
    /// # Arguments
    ///
    /// * `samples` - Slice of stack samples to analyze
    ///
    /// # Returns
    ///
    /// The average pairwise similarity score.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::{StackFrame, StackSample, StackSimilarity};
    ///
    /// let s1 = StackSample::new(1, vec![StackFrame::from_address(0x1000)]);
    /// let s2 = StackSample::new(1, vec![StackFrame::from_address(0x1000)]);
    /// let s3 = StackSample::new(1, vec![StackFrame::from_address(0x2000)]);
    ///
    /// let samples = vec![s1, s2, s3];
    /// let avg = StackSimilarity::average_pairwise(&samples);
    ///
    /// // s1-s2: 1.0, s1-s3: 0.0, s2-s3: 0.0 → average = 0.333...
    /// assert!((avg - 1.0 / 3.0).abs() < 0.01);
    /// ```
    pub fn average_pairwise(samples: &[StackSample]) -> f32 {
        let n = samples.len();
        if n < 2 {
            return 1.0;
        }

        let mut sum = 0.0;
        let mut count = 0;

        for i in 0..n {
            for j in (i + 1)..n {
                sum += Self::compare(&samples[i], &samples[j]);
                count += 1;
            }
        }

        if count == 0 { 1.0 } else { sum / count as f32 }
    }

    /// Checks if all samples in a slice are identical (same fingerprint).
    ///
    /// This is an O(n) operation that compares each sample's fingerprint
    /// to the first sample's fingerprint.
    ///
    /// # Arguments
    ///
    /// * `samples` - Slice of stack samples to check
    ///
    /// # Returns
    ///
    /// `true` if all samples have the same fingerprint, or if the slice
    /// has fewer than 2 elements.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::{StackFrame, StackSample, StackSimilarity};
    ///
    /// let frames = vec![StackFrame::from_address(0x1000)];
    /// let s1 = StackSample::new(1, frames.clone());
    /// let s2 = StackSample::new(1, frames.clone());
    ///
    /// assert!(StackSimilarity::all_identical(&[s1, s2]));
    /// ```
    pub fn all_identical(samples: &[StackSample]) -> bool {
        if samples.len() < 2 {
            return true;
        }

        let first_fp = &samples[0].fingerprint;
        samples[1..].iter().all(|s| s.fingerprint.matches(first_fp))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stack::StackFrame;

    fn make_sample(addresses: &[u64]) -> StackSample {
        let frames: Vec<StackFrame> =
            addresses.iter().map(|&a| StackFrame::from_address(a)).collect();
        StackSample::new(1, frames)
    }

    #[test]
    fn test_similarity_identical() {
        // Identical stacks should have similarity 1.0
        let sample1 = make_sample(&[0x1000, 0x2000, 0x3000]);
        let sample2 = make_sample(&[0x1000, 0x2000, 0x3000]);

        let similarity = StackSimilarity::compare(&sample1, &sample2);
        assert!((similarity - 1.0).abs() < f32::EPSILON);
        assert!(StackSimilarity::identical(&sample1, &sample2));
    }

    #[test]
    fn test_similarity_disjoint() {
        // Completely different stacks should have similarity 0.0
        let sample1 = make_sample(&[0x1000, 0x2000]);
        let sample2 = make_sample(&[0x3000, 0x4000]);

        let similarity = StackSimilarity::compare(&sample1, &sample2);
        assert!((similarity - 0.0).abs() < f32::EPSILON);
        assert!(!StackSimilarity::identical(&sample1, &sample2));
    }

    #[test]
    fn test_similarity_partial() {
        // Partial overlap: 2 shared, 2 unique total in union of 4
        // A = {0x1000, 0x2000, 0x3000}
        // B = {0x1000, 0x2000, 0x4000}
        // Intersection = {0x1000, 0x2000} = 2
        // Union = {0x1000, 0x2000, 0x3000, 0x4000} = 4
        // Jaccard = 2/4 = 0.5
        let sample1 = make_sample(&[0x1000, 0x2000, 0x3000]);
        let sample2 = make_sample(&[0x1000, 0x2000, 0x4000]);

        let similarity = StackSimilarity::compare(&sample1, &sample2);
        assert!((similarity - 0.5).abs() < f32::EPSILON);
    }

    #[test]
    fn test_similarity_subset() {
        // A = {0x1000, 0x2000}
        // B = {0x1000, 0x2000, 0x3000}
        // Intersection = 2
        // Union = 3
        // Jaccard = 2/3 ≈ 0.667
        let sample1 = make_sample(&[0x1000, 0x2000]);
        let sample2 = make_sample(&[0x1000, 0x2000, 0x3000]);

        let similarity = StackSimilarity::compare(&sample1, &sample2);
        assert!((similarity - (2.0 / 3.0)).abs() < 0.001);
    }

    #[test]
    fn test_similarity_empty_samples() {
        let empty1 = make_sample(&[]);
        let empty2 = make_sample(&[]);
        let non_empty = make_sample(&[0x1000]);

        // Two empty samples are identical
        assert!((StackSimilarity::compare(&empty1, &empty2) - 1.0).abs() < f32::EPSILON);

        // Empty vs non-empty is 0.0
        assert!((StackSimilarity::compare(&empty1, &non_empty) - 0.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_similarity_single_frame() {
        // A = {0x1000}
        // B = {0x1000}
        let sample1 = make_sample(&[0x1000]);
        let sample2 = make_sample(&[0x1000]);

        let similarity = StackSimilarity::compare(&sample1, &sample2);
        assert!((similarity - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_identical_fast_path() {
        let sample1 = make_sample(&[0x1000, 0x2000]);
        let sample2 = make_sample(&[0x1000, 0x2000]);

        // Should use fast path and return true
        assert!(StackSimilarity::identical(&sample1, &sample2));
    }

    #[test]
    fn test_average_pairwise_all_identical() {
        let s1 = make_sample(&[0x1000, 0x2000]);
        let s2 = make_sample(&[0x1000, 0x2000]);
        let s3 = make_sample(&[0x1000, 0x2000]);

        let samples = vec![s1, s2, s3];
        let avg = StackSimilarity::average_pairwise(&samples);

        assert!((avg - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_average_pairwise_mixed() {
        let s1 = make_sample(&[0x1000]);
        let s2 = make_sample(&[0x1000]);
        let s3 = make_sample(&[0x2000]);

        // Pairs: s1-s2: 1.0, s1-s3: 0.0, s2-s3: 0.0
        // Average = (1.0 + 0.0 + 0.0) / 3 = 0.333...
        let samples = vec![s1, s2, s3];
        let avg = StackSimilarity::average_pairwise(&samples);

        assert!((avg - (1.0 / 3.0)).abs() < 0.01);
    }

    #[test]
    fn test_average_pairwise_single_sample() {
        let s1 = make_sample(&[0x1000]);
        let avg = StackSimilarity::average_pairwise(&[s1]);

        // Single sample should return 1.0
        assert!((avg - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_average_pairwise_empty() {
        let avg = StackSimilarity::average_pairwise(&[]);
        assert!((avg - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_all_identical_true() {
        let s1 = make_sample(&[0x1000, 0x2000]);
        let s2 = make_sample(&[0x1000, 0x2000]);
        let s3 = make_sample(&[0x1000, 0x2000]);

        assert!(StackSimilarity::all_identical(&[s1, s2, s3]));
    }

    #[test]
    fn test_all_identical_false() {
        let s1 = make_sample(&[0x1000, 0x2000]);
        let s2 = make_sample(&[0x1000, 0x2000]);
        let s3 = make_sample(&[0x1000, 0x3000]); // Different

        assert!(!StackSimilarity::all_identical(&[s1, s2, s3]));
    }

    #[test]
    fn test_all_identical_single() {
        let s1 = make_sample(&[0x1000]);
        assert!(StackSimilarity::all_identical(&[s1]));
    }

    #[test]
    fn test_all_identical_empty() {
        assert!(StackSimilarity::all_identical(&[]));
    }

    #[test]
    fn test_similarity_order_independence() {
        // Jaccard similarity treats frames as sets, so order doesn't matter
        // for the similarity score (though fingerprints will differ)
        let sample1 = make_sample(&[0x1000, 0x2000, 0x3000]);
        let sample2 = make_sample(&[0x3000, 0x1000, 0x2000]);

        // Note: fingerprints will be different due to different order
        assert!(!StackSimilarity::identical(&sample1, &sample2));

        // But Jaccard similarity should be 1.0 (same set of addresses)
        let similarity = StackSimilarity::compare(&sample1, &sample2);
        assert!((similarity - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_similarity_with_duplicates() {
        // HashSet deduplicates, so duplicates in frames shouldn't affect result
        // A = {0x1000, 0x2000}
        // B = {0x1000, 0x2000, 0x3000}
        let sample1 = make_sample(&[0x1000, 0x1000, 0x2000]); // Duplicate 0x1000
        let sample2 = make_sample(&[0x1000, 0x2000, 0x3000]);

        // Intersection = 2, Union = 3
        let similarity = StackSimilarity::compare(&sample1, &sample2);
        assert!((similarity - (2.0 / 3.0)).abs() < 0.001);
    }
}
