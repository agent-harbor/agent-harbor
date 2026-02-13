// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux-specific implementation of the `Classifier` trait.
//!
//! This module provides `LinuxClassifier`, the main entry point for classifying
//! why a Linux process is blocked or unresponsive. It implements the [`Classifier`]
//! trait from the core hang-diag crate and coordinates L0/L1 classification.
//!
//! # Architecture
//!
//! The classifier delegates to specialized modules:
//!
//! - [`super::l0_quick::L0Classifier`] - Fast classification (200ms budget)
//! - [`super::l1_wait::L1Classifier`] - Detailed analysis (1s budget)
//!
//! # Classification Strategy
//!
//! The classification strategy depends on the time budget:
//!
//! 1. **Small budget (< 200ms)**: Return partial L0 results
//! 2. **L0 budget (200ms)**: Perform full L0 classification
//! 3. **L1 budget (1s)**: Perform L0 first, then L1 if confidence is low
//! 4. **Custom budget**: Adaptively choose L0/L1 based on available time
//!
//! # Thread Safety
//!
//! `LinuxClassifier` is `Send + Sync` and can be safely shared between threads.
//! All classification methods take `&self` and do not require mutable access.
//!
//! # Example
//!
//! ```ignore
//! use ah_hang_diag::{Classifier, LinuxClassifier};
//! use std::time::Duration;
//!
//! let classifier = LinuxClassifier::new();
//!
//! // Quick classification
//! let quick = classifier.classify_quick(1234)?;
//! println!("Quick: {}", quick.summary());
//!
//! // Detailed classification
//! let detailed = classifier.classify_detailed(1234)?;
//! println!("Detailed: {}", detailed.summary());
//!
//! // Custom timeout
//! let custom = classifier.classify(1234, Duration::from_millis(500))?;
//! println!("Custom: {}", custom.summary());
//! ```

use crate::budget::DiagnosticBudget;
use crate::classification::Classification;
use crate::error::DiagError;
use crate::traits::Classifier;

use super::l1_wait::L1Classifier;

use ah_proc_inspect::LinuxProcessInspector;
use ah_proc_inspect::linux::procfs::process_exists;

use std::time::Duration;

/// Linux implementation of the [`Classifier`] trait.
///
/// This classifier uses the `/proc` filesystem to inspect processes and
/// determine why they are blocked. It implements a tiered diagnostic approach
/// with L0 (quick) and L1 (detailed) levels.
///
/// # Performance
///
/// - **L0 (Quick)**: Completes within 200ms using syscall/wchan/stdin check
/// - **L1 (Detailed)**: Completes within 1s with per-thread analysis
///
/// The classifier adapts its analysis depth based on the available time budget
/// and the confidence of earlier results.
///
/// # Thread Safety
///
/// This struct is `Send + Sync` by design and can be shared across threads.
#[derive(Debug)]
pub struct LinuxClassifier {
    /// The L1 classifier (which also includes L0 functionality).
    l1_classifier: L1Classifier,

    /// The process inspector for additional queries if needed.
    #[allow(dead_code)] // Reserved for future use
    inspector: LinuxProcessInspector,
}

impl Default for LinuxClassifier {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxClassifier {
    /// Creates a new Linux classifier.
    ///
    /// This initializes the underlying L0 and L1 classifiers and the
    /// process inspector needed for classification.
    pub fn new() -> Self {
        Self {
            l1_classifier: L1Classifier::new(),
            inspector: LinuxProcessInspector::new(),
        }
    }

    /// Performs L0-only classification (for testing or explicit L0 requests).
    ///
    /// This bypasses the L1 analysis entirely and returns only L0 results.
    /// Useful when you specifically want the quick classification without
    /// any possibility of L1 refinement.
    pub fn classify_l0_only(&self, pid: u32) -> Result<Classification, DiagError> {
        let budget = DiagnosticBudget::l0();
        self.l1_classifier.classify_l0(pid, &budget)
    }
}

impl Classifier for LinuxClassifier {
    /// Classifies why a process is blocked with a custom timeout.
    ///
    /// This method adapts its analysis depth based on the available time:
    ///
    /// - **< 200ms**: Attempt partial L0, return what's available
    /// - **200-500ms**: Full L0 classification
    /// - **500ms-1s**: L0 + partial L1 if L0 confidence is low
    /// - **> 1s**: Full L1 classification with refinement
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to classify
    /// * `timeout` - Maximum time to spend on classification
    ///
    /// # Returns
    ///
    /// A `Classification` with the best determination possible within the
    /// given timeout. Returns partial results rather than timing out.
    ///
    /// # Errors
    ///
    /// - `DiagError::ProcessNotFound` - The process does not exist
    /// - `DiagError::PermissionDenied` - Insufficient permissions
    /// - `DiagError::InspectionError` - Error reading process state
    fn classify(&self, pid: u32, timeout: Duration) -> Result<Classification, DiagError> {
        // Quick existence check
        if !process_exists(pid) {
            return Err(DiagError::ProcessNotFound(pid));
        }

        let budget = DiagnosticBudget::new(timeout);

        // Choose strategy based on available time
        if timeout.as_millis() < 200 {
            // Very short budget - do what we can with L0
            self.l1_classifier.classify_l0(pid, &budget)
        } else if timeout.as_millis() < 500 {
            // L0 budget range - do full L0 only
            self.l1_classifier.classify_l0(pid, &budget)
        } else {
            // Enough time for L0 + potential L1 refinement
            let l0_budget = budget.child(Duration::from_millis(200));
            let l0_result = self.l1_classifier.classify_l0(pid, &l0_budget)?;

            // If L0 is confident or budget is tight, return L0
            if l0_result.confidence >= 0.7 || !budget.has_time_for(Duration::from_millis(300)) {
                return Ok(l0_result);
            }

            // Refine with L1 analysis
            self.l1_classifier.refine_l0(pid, &budget, l0_result)
        }
    }

    /// Performs a quick classification within the L0 time budget (200ms).
    ///
    /// This uses only readily available information:
    /// - Process state from `/proc/[pid]/stat`
    /// - Current syscall from `/proc/[pid]/syscall`
    /// - Wait channel from `/proc/[pid]/wchan`
    /// - Stdin FD type from `/proc/[pid]/fd/0`
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to classify
    ///
    /// # Returns
    ///
    /// A `Classification` with the best determination possible within 200ms.
    ///
    /// # Errors
    ///
    /// Same errors as `classify`.
    fn classify_quick(&self, pid: u32) -> Result<Classification, DiagError> {
        let budget = DiagnosticBudget::l0();
        self.l1_classifier.classify_l0(pid, &budget)
    }

    /// Performs a detailed classification within the L1 time budget (1 second).
    ///
    /// This performs L0 first, then adds detailed analysis if confidence is low:
    /// - Per-thread syscall and wchan analysis
    /// - Full FD enumeration and correlation
    /// - Evidence aggregation for higher confidence
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to classify
    ///
    /// # Returns
    ///
    /// A `Classification` with detailed information about all threads.
    ///
    /// # Errors
    ///
    /// Same errors as `classify`.
    fn classify_detailed(&self, pid: u32) -> Result<Classification, DiagError> {
        let budget = DiagnosticBudget::l1();
        self.l1_classifier.classify(pid, &budget)
    }

    /// Performs classification with the given budget.
    ///
    /// This method is similar to `classify` but takes a `DiagnosticBudget`
    /// instead of a `Duration`, allowing for more sophisticated budget
    /// management including shared budgets and child budgets.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to classify
    /// * `budget` - The diagnostic budget to use
    ///
    /// # Returns
    ///
    /// A `Classification` with the best determination possible within
    /// the budget.
    ///
    /// # Errors
    ///
    /// Same errors as `classify`.
    fn classify_with_budget(
        &self,
        pid: u32,
        budget: &DiagnosticBudget,
    ) -> Result<Classification, DiagError> {
        // Check if budget is already expired
        let remaining = budget.remaining_or_zero();
        if remaining.is_zero() {
            return Ok(
                Classification::unknown().with_evidence("Classification aborted: budget expired")
            );
        }

        // Delegate to classify with the remaining time
        self.classify(pid, remaining)
    }
}

// LinuxClassifier is Send + Sync because:
// - L1Classifier is Send + Sync (it contains L0Classifier and LinuxProcessInspector)
// - LinuxProcessInspector is Send + Sync
// - All methods are &self and don't use interior mutability
unsafe impl Send for LinuxClassifier {}
unsafe impl Sync for LinuxClassifier {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::BlockedCategory;

    #[test]
    fn test_classifier_creation() {
        let classifier = LinuxClassifier::new();
        let _ = classifier;
    }

    #[test]
    fn test_classifier_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<LinuxClassifier>();
    }

    #[test]
    fn test_classifier_default() {
        let _classifier = LinuxClassifier::default();
    }

    #[test]
    fn test_classify_current_process() {
        let classifier = LinuxClassifier::new();
        let pid = std::process::id();

        let result = classifier.classify(pid, Duration::from_secs(1));
        assert!(result.is_ok());

        let classification = result.ok();
        assert!(classification.is_some());
    }

    #[test]
    fn test_classify_quick_current_process() {
        let classifier = LinuxClassifier::new();
        let pid = std::process::id();

        let result = classifier.classify_quick(pid);
        assert!(result.is_ok());
    }

    #[test]
    fn test_classify_detailed_current_process() {
        let classifier = LinuxClassifier::new();
        let pid = std::process::id();

        let result = classifier.classify_detailed(pid);
        assert!(result.is_ok());
    }

    #[test]
    fn test_classify_nonexistent_process() {
        let classifier = LinuxClassifier::new();

        let result = classifier.classify(4000000000, Duration::from_secs(1));
        assert!(matches!(result, Err(DiagError::ProcessNotFound(_))));
    }

    #[test]
    fn test_classify_quick_nonexistent_process() {
        let classifier = LinuxClassifier::new();

        let result = classifier.classify_quick(4000000000);
        assert!(matches!(result, Err(DiagError::ProcessNotFound(_))));
    }

    #[test]
    fn test_classify_l0_only() {
        let classifier = LinuxClassifier::new();
        let pid = std::process::id();

        let result = classifier.classify_l0_only(pid);
        assert!(result.is_ok());
    }

    #[test]
    fn test_classify_with_budget() {
        let classifier = LinuxClassifier::new();
        let pid = std::process::id();

        let budget = DiagnosticBudget::l1();
        let result = classifier.classify_with_budget(pid, &budget);
        assert!(result.is_ok());
    }

    #[test]
    fn test_classify_with_expired_budget() {
        let classifier = LinuxClassifier::new();
        let pid = std::process::id();

        // Create an already-expired budget
        let budget = DiagnosticBudget::new(Duration::ZERO);
        let result = classifier.classify_with_budget(pid, &budget);

        assert!(result.is_ok());
        if let Ok(classification) = result {
            assert_eq!(classification.category, BlockedCategory::Unknown);
        }
    }

    #[test]
    fn test_classify_very_short_timeout() {
        let classifier = LinuxClassifier::new();
        let pid = std::process::id();

        // Very short timeout should still return something
        let result = classifier.classify(pid, Duration::from_millis(50));
        assert!(result.is_ok());
    }

    #[test]
    fn test_classify_medium_timeout() {
        let classifier = LinuxClassifier::new();
        let pid = std::process::id();

        // Medium timeout (L0 range)
        let result = classifier.classify(pid, Duration::from_millis(300));
        assert!(result.is_ok());
    }

    #[test]
    fn test_classify_long_timeout() {
        let classifier = LinuxClassifier::new();
        let pid = std::process::id();

        // Long timeout (L1 range)
        let result = classifier.classify(pid, Duration::from_millis(800));
        assert!(result.is_ok());
    }

    /// Test that L0 completes within 200ms budget.
    #[test]
    fn test_l0_budget_compliance() {
        let classifier = LinuxClassifier::new();
        let pid = std::process::id();

        let start = std::time::Instant::now();
        let _ = classifier.classify_quick(pid);
        let elapsed = start.elapsed();

        // Should complete well within 200ms (give some margin for test overhead)
        assert!(elapsed.as_millis() < 300, "L0 took too long: {:?}", elapsed);
    }

    /// Test that L1 completes within 1s budget.
    #[test]
    fn test_l1_budget_compliance() {
        let classifier = LinuxClassifier::new();
        let pid = std::process::id();

        let start = std::time::Instant::now();
        let _ = classifier.classify_detailed(pid);
        let elapsed = start.elapsed();

        // Should complete well within 1s (give some margin for test overhead)
        assert!(
            elapsed.as_millis() < 1200,
            "L1 took too long: {:?}",
            elapsed
        );
    }
}
