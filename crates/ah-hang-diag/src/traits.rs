// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core traits for hang classification.
//!
//! This module defines the `Classifier` trait that provides the interface
//! for platform-specific implementations of blocked process classification.
//!
//! # Architecture
//!
//! The `Classifier` trait is designed to be implemented by platform-specific
//! classifiers (e.g., `LinuxClassifier`, `MacOSClassifier`) that use the
//! appropriate system APIs to inspect processes and determine why they
//! are blocked.
//!
//! # Diagnostic Levels
//!
//! The trait provides methods for different diagnostic levels:
//! - `classify_quick`: L0 level, must complete within 200ms
//! - `classify_detailed`: L1 level, must complete within 1 second
//! - `classify`: Custom timeout, for special cases
//!
//! Higher-level diagnostics (L2, L3) are handled by separate components
//! that may invoke the classifier multiple times with sampling.

use crate::budget::DiagnosticBudget;
use crate::classification::Classification;
use crate::error::DiagError;
use std::time::Duration;

/// A trait for classifying why a process is blocked.
///
/// Implementations of this trait provide platform-specific functionality
/// for analyzing a blocked process and determining the reason for its
/// unresponsiveness. The trait is designed to be `Send + Sync` to allow
/// use in concurrent contexts.
///
/// # Time Budgets
///
/// All classification methods must respect their time budgets:
/// - `classify_quick`: Must complete within 200ms (L0 budget)
/// - `classify_detailed`: Must complete within 1 second (L1 budget)
/// - `classify`: Must complete within the specified timeout
///
/// If the time budget is exceeded, the method should return a partial
/// classification with the information gathered so far, rather than
/// failing with a timeout error.
///
/// # Thread Safety
///
/// Implementations must be thread-safe (`Send + Sync`) because:
/// - Multiple classifications may run concurrently
/// - Classifications may be invoked from async contexts
/// - The classifier instance may be shared across threads
///
/// # Platform Support
///
/// - **Linux**: Implemented using `/proc` filesystem inspection
/// - **macOS**: May use `libproc` APIs (future)
/// - **Windows**: May use Windows APIs (future)
///
/// # Example
///
/// ```ignore
/// use ah_hang_diag::{Classifier, Classification, DiagError};
/// use std::time::Duration;
///
/// fn diagnose_process(classifier: &impl Classifier, pid: u32) -> Result<(), DiagError> {
///     // Quick check first
///     let quick = classifier.classify_quick(pid)?;
///     if quick.is_high_confidence() {
///         println!("Quick diagnosis: {}", quick.summary());
///         return Ok(());
///     }
///
///     // Need more detailed analysis
///     let detailed = classifier.classify_detailed(pid)?;
///     println!("Detailed diagnosis: {}", detailed.summary());
///     Ok(())
/// }
/// ```
pub trait Classifier: Send + Sync {
    /// Classifies why a process is blocked with a custom timeout.
    ///
    /// This is the most flexible classification method, allowing the
    /// caller to specify exactly how much time should be spent on
    /// the diagnosis.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to classify
    /// * `timeout` - Maximum time to spend on classification
    ///
    /// # Returns
    ///
    /// Returns a `Classification` with the best determination possible
    /// within the given timeout. If the timeout is exceeded, returns
    /// a partial classification rather than an error.
    ///
    /// # Errors
    ///
    /// - `DiagError::ProcessNotFound` - The process does not exist
    /// - `DiagError::PermissionDenied` - Insufficient permissions
    /// - `DiagError::InspectionError` - Error reading process state
    /// - `DiagError::UnsupportedPlatform` - Platform not supported
    fn classify(&self, pid: u32, timeout: Duration) -> Result<Classification, DiagError>;

    /// Performs a quick classification within the L0 time budget (200ms).
    ///
    /// This method should use only readily available information:
    /// - Process state (running, sleeping, stopped, etc.)
    /// - Current syscall (if blocked in a syscall)
    /// - File descriptor types (TTY, socket, file, etc.)
    ///
    /// The goal is to provide a fast initial classification that can
    /// be used to decide whether deeper analysis is needed.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to classify
    ///
    /// # Returns
    ///
    /// Returns a `Classification` with the best determination possible
    /// within 200ms. The confidence level indicates how reliable the
    /// classification is.
    ///
    /// # Errors
    ///
    /// Same errors as `classify`.
    fn classify_quick(&self, pid: u32) -> Result<Classification, DiagError> {
        self.classify(pid, Duration::from_millis(crate::budget::L0_BUDGET_MS))
    }

    /// Performs a detailed classification within the L1 time budget (1 second).
    ///
    /// This method can perform additional analysis beyond the quick check:
    /// - Pattern matching on recent process output (interactive prompts)
    /// - Detailed socket inspection (addresses, connection state)
    /// - Wait channel analysis
    /// - Multiple thread inspection
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to classify
    ///
    /// # Returns
    ///
    /// Returns a `Classification` with more detailed information than
    /// `classify_quick`. The confidence level should typically be higher
    /// due to the additional analysis.
    ///
    /// # Errors
    ///
    /// Same errors as `classify`.
    fn classify_detailed(&self, pid: u32) -> Result<Classification, DiagError> {
        self.classify(pid, Duration::from_millis(crate::budget::L1_BUDGET_MS))
    }

    /// Performs classification with the given budget.
    ///
    /// This method is similar to `classify` but takes a `DiagnosticBudget`
    /// instead of a `Duration`. This allows for more sophisticated budget
    /// management, including shared budgets and child budgets.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to classify
    /// * `budget` - The diagnostic budget to use
    ///
    /// # Returns
    ///
    /// Same as `classify`.
    ///
    /// # Default Implementation
    ///
    /// The default implementation converts the budget's remaining time
    /// to a Duration and calls `classify`. Implementations may override
    /// this to use the budget more efficiently.
    fn classify_with_budget(
        &self,
        pid: u32,
        budget: &DiagnosticBudget,
    ) -> Result<Classification, DiagError> {
        let timeout = budget.remaining_or_zero();
        if timeout.is_zero() {
            // Budget already expired, return partial result
            return Ok(
                Classification::unknown().with_evidence("Classification aborted: budget expired")
            );
        }
        self.classify(pid, timeout)
    }
}

/// Extension trait providing additional classification utilities.
///
/// This trait is automatically implemented for all types that implement
/// `Classifier` and provides convenience methods for common use cases.
pub trait ClassifierExt: Classifier {
    /// Classifies a process, retrying once if a transient error occurs.
    ///
    /// This is useful when the first classification attempt fails due
    /// to a timing issue (e.g., process in transition).
    fn classify_with_retry(
        &self,
        pid: u32,
        timeout: Duration,
    ) -> Result<Classification, DiagError> {
        match self.classify(pid, timeout) {
            Ok(classification) => Ok(classification),
            Err(DiagError::InspectionError(_)) => {
                // Retry once for transient errors
                self.classify(pid, timeout)
            }
            Err(e) => Err(e),
        }
    }

    /// Classifies multiple processes in sequence.
    ///
    /// Stops early if the overall timeout is exceeded.
    fn classify_batch(
        &self,
        pids: &[u32],
        per_process_timeout: Duration,
        overall_timeout: Duration,
    ) -> Vec<(u32, Result<Classification, DiagError>)> {
        let budget = DiagnosticBudget::new(overall_timeout);
        let mut results = Vec::with_capacity(pids.len());

        for &pid in pids {
            if budget.is_expired() {
                // Add remaining pids as timeouts
                results.push((pid, Err(DiagError::Timeout)));
                continue;
            }

            // Use the smaller of per-process timeout and remaining budget
            let child_budget = budget.child(per_process_timeout);
            let result = self.classify_with_budget(pid, &child_budget);
            results.push((pid, result));
        }

        results
    }
}

// Blanket implementation of ClassifierExt for all Classifier types
impl<T: Classifier + ?Sized> ClassifierExt for T {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::BlockedCategory;
    use crate::classification::Classification;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A mock classifier for testing.
    struct MockClassifier {
        call_count: AtomicU32,
    }

    impl MockClassifier {
        fn new() -> Self {
            Self {
                call_count: AtomicU32::new(0),
            }
        }

        fn calls(&self) -> u32 {
            self.call_count.load(Ordering::SeqCst)
        }
    }

    impl Classifier for MockClassifier {
        fn classify(&self, pid: u32, _timeout: Duration) -> Result<Classification, DiagError> {
            self.call_count.fetch_add(1, Ordering::SeqCst);

            if pid == 0 {
                return Err(DiagError::ProcessNotFound(0));
            }

            if pid == 999 {
                return Err(DiagError::PermissionDenied("access denied".to_string()));
            }

            // Return a mock classification
            Ok(Classification::new(BlockedCategory::Interactive, 0.9)
                .with_evidence("Mock classification"))
        }
    }

    // Test that the trait is object-safe
    fn _assert_object_safety(_: &dyn Classifier) {}

    // Test that trait bounds are satisfied
    fn _assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn test_trait_bounds() {
        fn check_bounds<T: Classifier>() {
            _assert_send_sync::<T>();
        }
        check_bounds::<MockClassifier>();
    }

    #[test]
    fn test_mock_classifier() {
        let classifier = MockClassifier::new();

        let result = classifier.classify(100, Duration::from_secs(1));
        assert!(result.is_ok());
        assert_eq!(classifier.calls(), 1);

        let classification = result.ok().unwrap();
        assert_eq!(classification.category, BlockedCategory::Interactive);
    }

    #[test]
    fn test_classify_quick() {
        let classifier = MockClassifier::new();

        let result = classifier.classify_quick(100);
        assert!(result.is_ok());
        assert_eq!(classifier.calls(), 1);
    }

    #[test]
    fn test_classify_detailed() {
        let classifier = MockClassifier::new();

        let result = classifier.classify_detailed(100);
        assert!(result.is_ok());
        assert_eq!(classifier.calls(), 1);
    }

    #[test]
    fn test_classify_with_budget() {
        let classifier = MockClassifier::new();
        let budget = DiagnosticBudget::l0();

        let result = classifier.classify_with_budget(100, &budget);
        assert!(result.is_ok());
    }

    #[test]
    fn test_classify_with_expired_budget() {
        let classifier = MockClassifier::new();
        // Create an already-expired budget
        let budget = DiagnosticBudget::new(Duration::ZERO);

        let result = classifier.classify_with_budget(100, &budget);
        assert!(result.is_ok());

        // Should return unknown classification without calling classify
        let classification = result.ok().unwrap();
        assert_eq!(classification.category, BlockedCategory::Unknown);
    }

    #[test]
    fn test_classify_with_retry() {
        let classifier = MockClassifier::new();

        let result = classifier.classify_with_retry(100, Duration::from_secs(1));
        assert!(result.is_ok());
        // Should succeed on first try
        assert_eq!(classifier.calls(), 1);

        // Test with non-existent process (non-retryable error)
        let result = classifier.classify_with_retry(0, Duration::from_secs(1));
        assert!(result.is_err());
    }

    #[test]
    fn test_classify_batch() {
        let classifier = MockClassifier::new();

        let pids = vec![100, 101, 102];
        let results =
            classifier.classify_batch(&pids, Duration::from_millis(100), Duration::from_secs(10));

        assert_eq!(results.len(), 3);
        for (pid, result) in &results {
            assert!(result.is_ok(), "Failed for pid {}", pid);
        }
    }

    #[test]
    fn test_error_handling() {
        let classifier = MockClassifier::new();

        // Process not found
        let result = classifier.classify(0, Duration::from_secs(1));
        assert!(matches!(result, Err(DiagError::ProcessNotFound(0))));

        // Permission denied
        let result = classifier.classify(999, Duration::from_secs(1));
        assert!(matches!(result, Err(DiagError::PermissionDenied(_))));
    }
}
