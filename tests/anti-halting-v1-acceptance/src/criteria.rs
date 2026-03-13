// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Acceptance criteria definitions and result tracking.
//!
//! This module defines the acceptance criteria from the v1 checklist
//! and provides types for tracking test results against those criteria.

use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Status of an acceptance criterion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AcceptanceStatus {
    /// Criterion passed all validation checks.
    Passed,

    /// Criterion failed validation.
    Failed,

    /// Criterion was skipped (e.g., not applicable on this platform).
    Skipped,

    /// Criterion has not been tested yet.
    NotTested,
}

impl AcceptanceStatus {
    /// Returns true if this status represents a passing state.
    pub fn is_passing(&self) -> bool {
        matches!(self, Self::Passed | Self::Skipped)
    }

    /// Returns true if this status represents a failure.
    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Failed)
    }
}

impl std::fmt::Display for AcceptanceStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Passed => write!(f, "PASSED"),
            Self::Failed => write!(f, "FAILED"),
            Self::Skipped => write!(f, "SKIPPED"),
            Self::NotTested => write!(f, "NOT_TESTED"),
        }
    }
}

/// Result of testing an acceptance criterion.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptanceResult {
    /// The criterion being tested.
    pub criterion: AcceptanceCriterion,

    /// Status of the test.
    pub status: AcceptanceStatus,

    /// Duration of the test.
    pub duration: Duration,

    /// Human-readable message describing the result.
    pub message: String,

    /// Additional details or evidence.
    pub details: Vec<String>,

    /// Error message if the test failed.
    pub error: Option<String>,
}

impl AcceptanceResult {
    /// Creates a passing result.
    pub fn passed(
        criterion: AcceptanceCriterion,
        duration: Duration,
        message: impl Into<String>,
    ) -> Self {
        Self {
            criterion,
            status: AcceptanceStatus::Passed,
            duration,
            message: message.into(),
            details: Vec::new(),
            error: None,
        }
    }

    /// Creates a failing result.
    pub fn failed(
        criterion: AcceptanceCriterion,
        duration: Duration,
        message: impl Into<String>,
        error: impl Into<String>,
    ) -> Self {
        Self {
            criterion,
            status: AcceptanceStatus::Failed,
            duration,
            message: message.into(),
            details: Vec::new(),
            error: Some(error.into()),
        }
    }

    /// Creates a skipped result.
    pub fn skipped(criterion: AcceptanceCriterion, reason: impl Into<String>) -> Self {
        Self {
            criterion,
            status: AcceptanceStatus::Skipped,
            duration: Duration::ZERO,
            message: reason.into(),
            details: Vec::new(),
            error: None,
        }
    }

    /// Adds a detail to the result.
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.details.push(detail.into());
        self
    }

    /// Adds multiple details to the result.
    pub fn with_details(mut self, details: impl IntoIterator<Item = String>) -> Self {
        self.details.extend(details);
        self
    }
}

/// Acceptance criteria from the v1 checklist.
///
/// Each criterion maps to a specific requirement from the design specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AcceptanceCriterion {
    // =========================================================================
    // Core Detection (CD)
    // =========================================================================
    /// CD-1: All test fixtures in M31 pass with required confidence levels.
    FixtureConfidenceLevels,

    /// CD-2: False positive rate < 5% on benchmark suite.
    FalsePositiveRate,

    /// CD-3: False negative rate < 10% on known-hang fixtures.
    FalseNegativeRate,

    // =========================================================================
    // Platform Parity (PP)
    // =========================================================================
    /// PP-1: Linux Tier 1 signals working with perf_event_paranoid <= 2.
    LinuxTier1Signals,

    /// PP-2: Linux graceful degradation with perf_event_paranoid = 4.
    LinuxGracefulDegradation,

    /// PP-3: macOS Tier 2 mode without debugger entitlement.
    MacOSTier2Mode,

    /// PP-4: Windows Job Object containment in nested job scenarios.
    WindowsJobObjectContainment,

    // =========================================================================
    // Safety Invariants (SI)
    // =========================================================================
    /// SI-1: No panics in 1000-iteration stress test.
    NoPanicsStressTest,

    /// SI-2: All bounded loops have wall-clock deadlines.
    BoundedLoopDeadlines,

    /// SI-3: Evidence collection timeout does not block mitigation.
    EvidenceCollectionNonBlocking,

    // =========================================================================
    // Integration (IN)
    // =========================================================================
    /// IN-1: Sequence numbering for output chunks.
    SequenceNumbering,

    /// IN-2: Secret redaction applied to all diagnostic output.
    SecretRedaction,

    /// IN-3: Positive completion signal required.
    PositiveCompletionSignal,

    // =========================================================================
    // Agent Compatibility (AC)
    // =========================================================================
    /// AC-1: Claude Code interactive prompt detection and backgrounding.
    ClaudeCodeInteractivePrompt,

    /// AC-2: Codex long-running command timeout extension.
    CodexTimeoutExtension,

    /// AC-3: Diagnostic feedback appears in agent context.
    AgentFeedbackVisibility,

    /// AC-4: Feedback influences retry behavior.
    FeedbackInfluencesRetry,
}

impl AcceptanceCriterion {
    /// Returns the criterion code (e.g., "CD-1").
    pub fn code(&self) -> &'static str {
        match self {
            Self::FixtureConfidenceLevels => "CD-1",
            Self::FalsePositiveRate => "CD-2",
            Self::FalseNegativeRate => "CD-3",
            Self::LinuxTier1Signals => "PP-1",
            Self::LinuxGracefulDegradation => "PP-2",
            Self::MacOSTier2Mode => "PP-3",
            Self::WindowsJobObjectContainment => "PP-4",
            Self::NoPanicsStressTest => "SI-1",
            Self::BoundedLoopDeadlines => "SI-2",
            Self::EvidenceCollectionNonBlocking => "SI-3",
            Self::SequenceNumbering => "IN-1",
            Self::SecretRedaction => "IN-2",
            Self::PositiveCompletionSignal => "IN-3",
            Self::ClaudeCodeInteractivePrompt => "AC-1",
            Self::CodexTimeoutExtension => "AC-2",
            Self::AgentFeedbackVisibility => "AC-3",
            Self::FeedbackInfluencesRetry => "AC-4",
        }
    }

    /// Returns a human-readable description of the criterion.
    pub fn description(&self) -> &'static str {
        match self {
            Self::FixtureConfidenceLevels => {
                "All test fixtures in M31 pass with required confidence levels"
            }
            Self::FalsePositiveRate => "False positive rate < 5% on 100-command benchmark suite",
            Self::FalseNegativeRate => "False negative rate < 10% on known-hang fixture suite",
            Self::LinuxTier1Signals => {
                "Linux: All Tier 1 signals working with perf_event_paranoid <= 2"
            }
            Self::LinuxGracefulDegradation => {
                "Linux: Graceful degradation tested with perf_event_paranoid = 4"
            }
            Self::MacOSTier2Mode => "macOS: Tier 2 mode working without debugger entitlement",
            Self::WindowsJobObjectContainment => {
                "Windows: Job Object containment working in nested job scenarios"
            }
            Self::NoPanicsStressTest => "No panics in 1000-iteration stress test",
            Self::BoundedLoopDeadlines => {
                "All bounded loops have wall-clock deadlines verified by timeout injection"
            }
            Self::EvidenceCollectionNonBlocking => {
                "Evidence collection timeout does not block mitigation"
            }
            Self::SequenceNumbering => "Sequence numbering for output chunks implemented",
            Self::SecretRedaction => {
                "Secret redaction applied to all diagnostic output (verified by secret-leak test)"
            }
            Self::PositiveCompletionSignal => {
                "Positive completion signal required (implicit idle alone does not mark complete)"
            }
            Self::ClaudeCodeInteractivePrompt => {
                "Claude Code: interactive prompt detected and backgrounded correctly"
            }
            Self::CodexTimeoutExtension => {
                "Codex: long-running command timeout extended with progress"
            }
            Self::AgentFeedbackVisibility => "Both agents: diagnostic feedback appears in context",
            Self::FeedbackInfluencesRetry => "Both agents: feedback influences retry behavior",
        }
    }

    /// Returns the category of this criterion.
    pub fn category(&self) -> CriterionCategory {
        match self {
            Self::FixtureConfidenceLevels | Self::FalsePositiveRate | Self::FalseNegativeRate => {
                CriterionCategory::CoreDetection
            }

            Self::LinuxTier1Signals
            | Self::LinuxGracefulDegradation
            | Self::MacOSTier2Mode
            | Self::WindowsJobObjectContainment => CriterionCategory::PlatformParity,

            Self::NoPanicsStressTest
            | Self::BoundedLoopDeadlines
            | Self::EvidenceCollectionNonBlocking => CriterionCategory::SafetyInvariants,

            Self::SequenceNumbering | Self::SecretRedaction | Self::PositiveCompletionSignal => {
                CriterionCategory::Integration
            }

            Self::ClaudeCodeInteractivePrompt
            | Self::CodexTimeoutExtension
            | Self::AgentFeedbackVisibility
            | Self::FeedbackInfluencesRetry => CriterionCategory::AgentCompatibility,
        }
    }

    /// Returns all criteria in a category.
    pub fn all_in_category(category: CriterionCategory) -> Vec<Self> {
        Self::all().into_iter().filter(|c| c.category() == category).collect()
    }

    /// Returns all criteria.
    pub fn all() -> Vec<Self> {
        vec![
            Self::FixtureConfidenceLevels,
            Self::FalsePositiveRate,
            Self::FalseNegativeRate,
            Self::LinuxTier1Signals,
            Self::LinuxGracefulDegradation,
            Self::MacOSTier2Mode,
            Self::WindowsJobObjectContainment,
            Self::NoPanicsStressTest,
            Self::BoundedLoopDeadlines,
            Self::EvidenceCollectionNonBlocking,
            Self::SequenceNumbering,
            Self::SecretRedaction,
            Self::PositiveCompletionSignal,
            Self::ClaudeCodeInteractivePrompt,
            Self::CodexTimeoutExtension,
            Self::AgentFeedbackVisibility,
            Self::FeedbackInfluencesRetry,
        ]
    }
}

impl std::fmt::Display for AcceptanceCriterion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code(), self.description())
    }
}

/// Category of acceptance criteria.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CriterionCategory {
    /// Core detection accuracy tests.
    CoreDetection,

    /// Platform-specific parity tests.
    PlatformParity,

    /// Safety invariant tests.
    SafetyInvariants,

    /// Integration tests.
    Integration,

    /// Third-party agent compatibility tests.
    AgentCompatibility,
}

impl CriterionCategory {
    /// Returns all categories.
    pub fn all() -> Vec<Self> {
        vec![
            Self::CoreDetection,
            Self::PlatformParity,
            Self::SafetyInvariants,
            Self::Integration,
            Self::AgentCompatibility,
        ]
    }

    /// Returns a human-readable name for this category.
    pub fn name(&self) -> &'static str {
        match self {
            Self::CoreDetection => "Core Detection",
            Self::PlatformParity => "Platform Parity",
            Self::SafetyInvariants => "Safety Invariants",
            Self::Integration => "Integration",
            Self::AgentCompatibility => "Agent Compatibility",
        }
    }
}

impl std::fmt::Display for CriterionCategory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_criterion_codes_unique() {
        let all = AcceptanceCriterion::all();
        let codes: Vec<_> = all.iter().map(|c| c.code()).collect();

        // Check all codes are unique
        let mut seen = std::collections::HashSet::new();
        for code in &codes {
            assert!(seen.insert(code), "Duplicate criterion code: {}", code);
        }
    }

    #[test]
    fn test_criterion_categories() {
        // Verify each criterion has a valid category
        for criterion in AcceptanceCriterion::all() {
            let _ = criterion.category(); // Should not panic
        }
    }

    #[test]
    fn test_status_is_passing() {
        assert!(AcceptanceStatus::Passed.is_passing());
        assert!(AcceptanceStatus::Skipped.is_passing());
        assert!(!AcceptanceStatus::Failed.is_passing());
        assert!(!AcceptanceStatus::NotTested.is_passing());
    }

    #[test]
    fn test_result_creation() {
        let passed = AcceptanceResult::passed(
            AcceptanceCriterion::SecretRedaction,
            Duration::from_secs(1),
            "All secrets redacted",
        );
        assert_eq!(passed.status, AcceptanceStatus::Passed);
        assert!(passed.error.is_none());

        let failed = AcceptanceResult::failed(
            AcceptanceCriterion::SecretRedaction,
            Duration::from_secs(1),
            "Secret found in output",
            "API key exposed",
        );
        assert_eq!(failed.status, AcceptanceStatus::Failed);
        assert!(failed.error.is_some());
    }
}
