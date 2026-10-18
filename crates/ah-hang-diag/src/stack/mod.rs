// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stack sampling and similarity analysis for hang diagnosis.
//!
//! This module provides infrastructure for collecting and analyzing call stacks
//! during L2 (stack sampling) diagnosis. It enables detection of busy loops,
//! deadlocks, and other blocking scenarios by comparing stack traces over time.
//!
//! # Architecture
//!
//! The module is organized into several components:
//!
//! - [`frame`]: The `StackFrame` struct representing a single stack frame
//! - [`fingerprint`]: The `StackFingerprint` for fast stack comparison
//! - [`sample`]: The `StackSample` struct containing a complete stack snapshot
//! - [`similarity`]: The `StackSimilarity` utility for Jaccard similarity
//! - [`window`]: The `StackWindow` for multi-sample collection
//! - [`classify`]: The `StackClassification` enum and classification logic
//!
//! # Workflow
//!
//! A typical L2 diagnosis workflow:
//!
//! 1. Create a `StackWindow` to collect samples
//! 2. Collect stack samples at regular intervals (e.g., 200ms)
//! 3. Push each sample to the window
//! 4. After collecting enough samples, use `classify_from_window` to determine
//!    the classification (busy loop, deadlock, normal, or indeterminate)
//!
//! # Example
//!
//! ```
//! use ah_hang_diag::stack::{
//!     StackFrame, StackSample, StackWindow, StackSimilarity,
//!     StackClassification, classify_from_window,
//! };
//!
//! // Create a window for collecting samples
//! let mut window = StackWindow::new(10);
//!
//! // Simulate collecting samples over time
//! for i in 0..5 {
//!     let sample = StackSample::new(1234, vec![
//!         StackFrame::from_address(0x1000),
//!         StackFrame::from_address(0x2000),
//!     ]);
//!     window.push(sample);
//! }
//!
//! // Analyze the samples
//! let similarity = window.average_similarity();
//! let identical = window.all_identical();
//!
//! // Classify based on stack behavior and CPU usage
//! let (classification, confidence) = classify_from_window(&window, 80.0, false);
//!
//! match classification {
//!     StackClassification::BusyLoop => {
//!         // High CPU with stable stacks - likely infinite loop
//!     }
//!     StackClassification::DeadlockOrContention => {
//!         // Low CPU with futex waits - likely blocked on lock
//!     }
//!     StackClassification::NormalExecution => {
//!         // Varying stacks - making progress
//!     }
//!     StackClassification::Indeterminate => {
//!         // Need more samples or additional analysis
//!     }
//! }
//! ```
//!
//! # Time Budget
//!
//! Stack-based diagnosis is performed during L2, which has a default budget
//! of 3 seconds (see `DEFAULT_L2_BUDGET`). This allows collecting approximately
//! 10-15 samples at 200ms intervals.
//!
//! # Classification Thresholds
//!
//! The classification logic uses the following thresholds:
//!
//! | Classification | Similarity | CPU | Other |
//! |----------------|------------|-----|-------|
//! | BusyLoop | > 95% | > 50% | - |
//! | DeadlockOrContention | > 90% | < 20% | has futex wait |
//! | NormalExecution | < 50% | - | - |

#![deny(clippy::unwrap_used, clippy::expect_used)]

mod classify;
mod fingerprint;
mod frame;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
mod sample;
mod similarity;
mod window;

// Re-export main types
pub use classify::{
    DEFAULT_L2_BUDGET, StackClassification, classify_from_window, classify_from_window_with,
    thresholds,
};
pub use fingerprint::StackFingerprint;
pub use frame::{StackFrame, StackFrameBuilder};
pub use sample::{StackSample, StackSampleBuilder};
pub use similarity::StackSimilarity;
pub use window::StackWindow;

#[cfg(test)]
mod tests {
    use super::*;

    /// Integration test: verify the complete workflow from samples to classification.
    #[test]
    fn test_complete_busyloop_workflow() {
        let mut window = StackWindow::new(10);

        // Simulate a busy loop: identical stacks across all samples
        // Use 10 samples for full confidence scoring
        let stack_frames = vec![
            StackFrame::from_address(0x401000),
            StackFrame::from_address(0x401100),
            StackFrame::from_address(0x401200),
        ];

        for _ in 0..10 {
            let sample = StackSample::new(1234, stack_frames.clone());
            window.push(sample);
        }

        // Verify similarity is 1.0 (all identical)
        assert!((window.average_similarity() - 1.0).abs() < f32::EPSILON);
        assert!(window.all_identical());

        // With high CPU, should classify as busy loop
        let (class, confidence) = classify_from_window(&window, 80.0, false);
        assert_eq!(class, StackClassification::BusyLoop);
        assert!(confidence > 0.7);
    }

    /// Integration test: verify deadlock detection workflow.
    #[test]
    fn test_complete_deadlock_workflow() {
        let mut window = StackWindow::new(10);

        // Simulate a deadlock: stable stack with futex wait
        // Use 10 samples for full confidence scoring
        for _ in 0..10 {
            let sample = StackSample::new(
                1234,
                vec![
                    StackFrame::with_symbol(0x401000, "futex_wait"),
                    StackFrame::with_symbol(0x401100, "pthread_mutex_lock"),
                    StackFrame::with_symbol(0x401200, "my_function"),
                ],
            );
            window.push(sample);
        }

        // Verify stable stacks
        assert!(window.all_identical());
        assert!(window.has_futex_wait());
        assert!(window.has_sync_wait());

        // With low CPU, should classify as deadlock
        let (class, confidence) = classify_from_window(&window, 5.0, true);
        assert_eq!(class, StackClassification::DeadlockOrContention);
        assert!(confidence > 0.7);
    }

    /// Integration test: verify normal execution detection.
    #[test]
    fn test_complete_normal_workflow() {
        let mut window = StackWindow::new(10);

        // Simulate normal execution: different stacks each sample
        // Use 10 samples for full confidence scoring
        for i in 0..10 {
            let sample = StackSample::new(
                1234,
                vec![
                    StackFrame::from_address(0x401000 + i as u64 * 0x1000),
                    StackFrame::from_address(0x402000 + i as u64 * 0x1000),
                ],
            );
            window.push(sample);
        }

        // Stacks should not be identical
        assert!(!window.all_identical());

        // Should classify as normal execution
        let (class, confidence) = classify_from_window(&window, 30.0, false);
        assert_eq!(class, StackClassification::NormalExecution);
        assert!(confidence > 0.5);
    }

    /// Test that fingerprints work correctly for fast comparison.
    #[test]
    fn test_fingerprint_workflow() {
        let frames1 = vec![
            StackFrame::from_address(0x1000),
            StackFrame::from_address(0x2000),
        ];
        let frames2 = vec![
            StackFrame::from_address(0x1000),
            StackFrame::from_address(0x2000),
        ];
        let frames3 = vec![
            StackFrame::from_address(0x1000),
            StackFrame::from_address(0x3000),
        ];

        let fp1 = StackFingerprint::from_frames(&frames1);
        let fp2 = StackFingerprint::from_frames(&frames2);
        let fp3 = StackFingerprint::from_frames(&frames3);

        // Same frames = same fingerprint
        assert!(fp1.matches(&fp2));

        // Different frames = different fingerprint
        assert!(!fp1.matches(&fp3));
    }

    /// Test Jaccard similarity calculation.
    #[test]
    fn test_similarity_workflow() {
        let sample1 = StackSample::new(
            1,
            vec![
                StackFrame::from_address(0x1000),
                StackFrame::from_address(0x2000),
            ],
        );
        let sample2 = StackSample::new(
            1,
            vec![
                StackFrame::from_address(0x1000),
                StackFrame::from_address(0x2000),
            ],
        );
        let sample3 = StackSample::new(
            1,
            vec![
                StackFrame::from_address(0x3000),
                StackFrame::from_address(0x4000),
            ],
        );

        // Identical samples = 1.0
        assert!((StackSimilarity::compare(&sample1, &sample2) - 1.0).abs() < f32::EPSILON);
        assert!(StackSimilarity::identical(&sample1, &sample2));

        // Disjoint samples = 0.0
        assert!((StackSimilarity::compare(&sample1, &sample3) - 0.0).abs() < f32::EPSILON);
        assert!(!StackSimilarity::identical(&sample1, &sample3));
    }

    /// Test the DEFAULT_L2_BUDGET constant.
    #[test]
    fn test_l2_budget() {
        use std::time::Duration;
        assert_eq!(DEFAULT_L2_BUDGET, Duration::from_secs(3));
    }

    /// Test that all public types are accessible.
    #[test]
    fn test_public_api() {
        // StackFrame
        let frame = StackFrame::from_address(0x1000);
        assert!(!frame.has_symbol());

        let frame_with_sym = StackFrame::with_symbol(0x2000, "test");
        assert!(frame_with_sym.has_symbol());

        let frame_built = StackFrame::builder(0x3000)
            .symbol("built")
            .module("test.so")
            .offset(0x10)
            .build();
        assert!(frame_built.has_module());

        // StackFingerprint
        let fp = StackFingerprint::from_frames(std::slice::from_ref(&frame));
        assert!(!fp.is_zero());

        // StackSample
        let sample = StackSample::new(1, vec![frame.clone()]);
        assert_eq!(sample.thread_id, 1);

        let sample_built = StackSample::builder().thread_id(2).push_frame(frame).build();
        assert_eq!(sample_built.thread_id, 2);

        // StackWindow
        let mut window = StackWindow::new(5);
        window.push(sample);
        assert_eq!(window.len(), 1);

        // StackSimilarity
        let _ = window.average_similarity();

        // StackClassification
        let (class, _) = classify_from_window(&window, 50.0, false);
        assert!(class == StackClassification::Indeterminate); // Not enough samples
    }
}
