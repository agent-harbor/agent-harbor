// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Blocked-on-what detection and classification for the anti-halting system.
//!
//! This crate provides functionality for determining why a process is blocked
//! or unresponsive. It is a core component of the anti-halting system, which
//! monitors agent processes to detect when they become stuck and determines
//! the appropriate intervention strategy.
//!
//! # Architecture
//!
//! The crate is organized into several modules:
//!
//! - [`category`]: The `BlockedCategory` enum defining possible blocking reasons.
//! - [`classification`]: The `BlockedInfo` and `Classification` types for
//!   representing diagnosis results.
//! - [`traits`]: The `Classifier` trait for platform-specific implementations.
//! - [`error`]: The `DiagError` type for error handling.
//! - [`budget`]: Time budget management for diagnostic operations.
//! - [`interactive`]: Pattern matching for interactive prompt detection.
//! - [`runtime`]: Runtime-aware hang probes for Python, Node.js, and JVM.
//! - [`engine`]: [`HangDiagnosticEngine`], the L0 → L3 escalation ladder
//!   over a platform backend (Linux `/proc`, macOS libproc + `sample(1)`).
//! - `linux` / `macos`: the platform classifiers.
//!
//! # Diagnostic Levels
//!
//! The anti-halting system uses a tiered approach to diagnosis:
//!
//! | Level | Time Budget | Analysis Performed |
//! |-------|-------------|-------------------|
//! | L0 | 200ms | Process state, syscall, FD types |
//! | L1 | 1s | Pattern matching, detailed FD inspection |
//! | L2 | 3s | Stack sampling, deadlock detection |
//! | L3 | 10s | Network diagnosis, timeout detection |
//!
//! # Blocking Categories
//!
//! Processes can be blocked for various reasons:
//!
//! - **Interactive**: Waiting for TTY input (password prompts, confirmations)
//! - **DeadlockOrContention**: Lock contention or potential deadlock
//! - **Network**: Blocked on network I/O
//! - **WaitingForEvent**: Waiting in poll/epoll/select
//! - **FileIO**: Blocked on file I/O
//! - **ResourceWait**: Waiting for system resources (semaphores, IPC)
//! - **BusyLoop**: CPU-intensive infinite loop
//! - **Unknown**: Cannot determine the reason
//!
//! # Usage
//!
//! ```ignore
//! use ah_hang_diag::{Classifier, Classification, DiagError, DiagnosticBudget};
//! use std::time::Duration;
//!
//! fn diagnose_process(classifier: &impl Classifier, pid: u32) -> Result<(), DiagError> {
//!     // Quick check first
//!     let quick = classifier.classify_quick(pid)?;
//!     println!("Quick classification: {}", quick.summary());
//!
//!     if quick.is_high_confidence() {
//!         return Ok(());
//!     }
//!
//!     // Need more detailed analysis
//!     let detailed = classifier.classify_detailed(pid)?;
//!     println!("Detailed classification: {}", detailed.summary());
//!
//!     if detailed.requires_intervention() {
//!         println!("Intervention required: {}", detailed.category.description());
//!     }
//!
//!     Ok(())
//! }
//! ```
//!
//! # Interactive Prompt Detection
//!
//! ```
//! use ah_hang_diag::InteractivePatternMatcher;
//!
//! let matcher = InteractivePatternMatcher::new();
//!
//! // Check if output contains an interactive prompt
//! if matcher.matches("Do you want to continue? [y/n]") {
//!     println!("Process is waiting for user input");
//! }
//! ```
//!
//! # Dependencies
//!
//! This crate depends on `ah-proc-inspect` for platform-specific process
//! inspection functionality.
//!
//! # Safety
//!
//! This crate denies the use of `unwrap` and `expect` to ensure robust
//! error handling throughout the codebase.

// Deny unsafe unwrap/expect patterns for safety
#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod budget;
pub mod category;
pub mod classification;
pub mod engine;
pub mod error;
pub mod evidence;
pub mod halt_mechanisms;
pub mod interactive;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod network;
pub mod progress;
pub mod remediation;
pub mod runtime;
pub mod stack;
#[cfg(test)]
pub(crate) mod test_support;
pub mod traits;

// Re-export commonly used types for convenience
pub use budget::{
    DiagnosticBudget, L0_BUDGET_MS, L1_BUDGET_MS, L2_BUDGET_MS, L3_BUDGET_MS, budget_for_level,
    budget_for_level_instant,
};
pub use category::BlockedCategory;
pub use classification::{BlockedInfo, Classification};
pub use engine::{
    DiagnosisOutcome, DiagnosisProgress, DiagnosisRequest, DiagnosticBackend, EngineConfig,
    HangDiagnosticEngine, MockBackend, Verdict,
};
pub use error::DiagError;
pub use evidence::{
    ArtifactStore, BehaviourConclusion, BehaviourEvent, BehaviourPattern, CustomRedactionPattern,
    DiagnosticLevel, EscalationStep, HangEvidenceBundle, LadderEvent, LevelRecord, OutputSample,
    ProgressEvidence, RedactionPolicy, StackEvidence, StallConclusion, StallDelivery,
    StallReminder, StallSubject, ThreadStackSummary, redact_evidence_bundle,
    redact_evidence_bundle_with, redact_string,
};
pub use halt_mechanisms::{HALT_MECHANISMS, HaltMechanism, is_catalogued, mechanism};
pub use interactive::{InteractivePatternMatcher, PromptFamily};
#[cfg(target_os = "linux")]
pub use linux::LinuxClassifier;
#[cfg(target_os = "macos")]
pub use macos::MacosClassifier;
pub use remediation::{RemediationAction, RemediationActionType, get_remediation_actions};
pub use runtime::{
    DiagnosticType, JvmProbe, NodeJsProbe, ProbeError, PythonProbe, RuntimeDiagnostic,
    RuntimeProbe, RuntimeProbeRegistry,
};
pub use traits::{Classifier, ClassifierExt};

// Re-export stack sampling types for L2 diagnosis
pub use stack::{
    DEFAULT_L2_BUDGET, StackClassification, StackFingerprint, StackFrame, StackFrameBuilder,
    StackSample, StackSampleBuilder, StackSimilarity, StackWindow, classify_from_window,
};

// Re-export Linux stack sampler for L2 diagnosis
#[cfg(target_os = "linux")]
pub use stack::linux::{LinuxStackConfig, LinuxStackSampler, StackSampleError};

#[cfg(test)]
mod tests {
    use super::*;

    /// Integration test verifying the complete workflow.
    #[test]
    fn test_classification_workflow() {
        // Create a classification result
        let classification = Classification::new(BlockedCategory::Interactive, 0.95)
            .with_evidence("Thread 1234 blocked on read() from TTY /dev/pts/0")
            .with_evidence("Output contains password prompt pattern")
            .with_thread(
                BlockedInfo::new(1234, BlockedCategory::Interactive)
                    .with_syscall("read")
                    .with_wchan("tty_read")
                    .with_details("TTY /dev/pts/0"),
            );

        // Verify the classification
        assert!(classification.is_high_confidence());
        assert!(classification.requires_intervention());
        assert_eq!(classification.category, BlockedCategory::Interactive);
        assert_eq!(classification.threads.len(), 1);
        assert_eq!(classification.evidence.len(), 2);
    }

    /// Test that budget enforcement works correctly.
    #[test]
    fn test_budget_with_classification() {
        let budget = DiagnosticBudget::l0();

        // Budget should not be expired immediately
        assert!(!budget.is_expired());

        // Should have approximately 200ms remaining
        assert!(budget.remaining().is_some());
        assert!(budget.remaining_or_zero().as_millis() > 100);
    }

    /// Test interactive pattern matching integration.
    #[test]
    fn test_interactive_detection() {
        let matcher = InteractivePatternMatcher::new();

        // Common interactive prompts should be detected
        assert!(matcher.matches("[y/n]"));
        assert!(matcher.matches("password:"));
        assert!(matcher.matches("Continue?"));

        // Non-interactive output should not match
        assert!(!matcher.matches("Processing files..."));
        assert!(!matcher.matches("Operation completed"));
    }

    /// Test error conversion from process inspection.
    #[test]
    fn test_error_conversion() {
        use ah_proc_inspect::InspectError;

        // ProcessNotFound converts correctly
        let inspect_err = InspectError::ProcessNotFound(100);
        let diag_err: DiagError = inspect_err.into();
        assert!(matches!(diag_err, DiagError::ProcessNotFound(100)));

        // Check error properties
        assert!(!diag_err.is_retryable());
        assert!(diag_err.process_unavailable());
    }

    /// Test that all re-exports are accessible.
    #[test]
    fn test_reexports() {
        // Budget constants
        let _ = L0_BUDGET_MS;
        let _ = L1_BUDGET_MS;
        let _ = L2_BUDGET_MS;
        let _ = L3_BUDGET_MS;

        // Budget functions
        let _ = budget_for_level(0);
        let _ = budget_for_level_instant(0);

        // DiagnosticBudget
        let _ = DiagnosticBudget::l0();

        // BlockedCategory
        let _ = BlockedCategory::Interactive;
        let _ = BlockedCategory::default();

        // BlockedInfo
        let _ = BlockedInfo::new(1, BlockedCategory::Unknown);

        // Classification
        let _ = Classification::unknown();

        // DiagError
        let _ = DiagError::Timeout;

        // InteractivePatternMatcher
        let _ = InteractivePatternMatcher::new();

        // Runtime probes
        let _ = RuntimeProbeRegistry::with_defaults();
        let _ = PythonProbe::new();
        let _ = NodeJsProbe::new();
        let _ = JvmProbe::new();
        let _ = DiagnosticType::Traceback;
        let _ = ProbeError::Timeout;
    }

    /// Test serialization round-trip for key types.
    #[test]
    fn test_serialization_roundtrip() {
        // BlockedCategory
        let category = BlockedCategory::Network;
        let json = serde_json::to_string(&category);
        assert!(json.is_ok());

        // BlockedInfo
        let info = BlockedInfo::new(1234, BlockedCategory::FileIO)
            .with_syscall("read")
            .with_details("test");
        let json = serde_json::to_string(&info);
        assert!(json.is_ok());

        // Classification
        let classification = Classification::new(BlockedCategory::Interactive, 0.9)
            .with_evidence("test")
            .with_thread(BlockedInfo::new(1, BlockedCategory::Interactive));
        let json = serde_json::to_string(&classification);
        assert!(json.is_ok());
    }

    /// Test confidence level calculations.
    #[test]
    fn test_confidence_levels() {
        // High confidence
        let high = Classification::new(BlockedCategory::Interactive, 0.95);
        assert!(high.is_high_confidence());
        assert!(!high.is_medium_confidence());
        assert!(!high.is_low_confidence());

        // Medium confidence
        let medium = Classification::new(BlockedCategory::Interactive, 0.8);
        assert!(!medium.is_high_confidence());
        assert!(medium.is_medium_confidence());
        assert!(!medium.is_low_confidence());

        // Low confidence
        let low = Classification::new(BlockedCategory::Interactive, 0.5);
        assert!(!low.is_high_confidence());
        assert!(!low.is_medium_confidence());
        assert!(low.is_low_confidence());
    }

    /// Test category properties.
    #[test]
    fn test_category_properties() {
        // Categories that require intervention
        assert!(BlockedCategory::Interactive.requires_intervention());
        assert!(BlockedCategory::DeadlockOrContention.requires_intervention());
        assert!(BlockedCategory::BusyLoop.requires_intervention());

        // Categories that typically don't require intervention
        assert!(!BlockedCategory::WaitingForEvent.requires_intervention());

        // All categories have descriptions
        for category in [
            BlockedCategory::Interactive,
            BlockedCategory::DeadlockOrContention,
            BlockedCategory::Network,
            BlockedCategory::WaitingForEvent,
            BlockedCategory::FileIO,
            BlockedCategory::ResourceWait,
            BlockedCategory::BusyLoop,
            BlockedCategory::Unknown,
        ] {
            assert!(!category.description().is_empty());
            assert!(!category.code().is_empty());
        }
    }
}
