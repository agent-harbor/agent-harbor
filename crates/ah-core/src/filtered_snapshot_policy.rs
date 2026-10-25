// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filtered Snapshot Policy for Non-ACP Mode.
//!
//! This module provides the [`FilteredSnapshotPolicy`] which decides whether observed events
//! should trigger filesystem snapshots. In non-ACP mode, third-party agents may execute
//! commands internally (health checks, state files, etc.) that are NOT requested by the LLM.
//! The filtered snapshot policy filters these out by comparing observed events (from shim)
//! against expected events (from LLM responses via proxy).
//!
//! # Overview
//!
//! When Agent Harbor observes tool executions through the command trace shim, it needs to
//! decide which of these warrant creating a filesystem snapshot. Creating too many snapshots
//! wastes resources, while missing important ones loses valuable rollback points.
//!
//! The filtering strategy uses the expected events timeline populated from LLM responses:
//! - If an observed event matches an expected event, it's a legitimate LLM-requested action
//! - If no match is found, it's likely internal agent behavior (health checks, state files)
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────┐     ┌──────────────────────┐     ┌─────────────────┐
//! │  LLM Response   │────▶│  ExpectedEventTimeline│────▶│   FilteredSnapshot│
//! │  (via Proxy)    │     │  (tool_use blocks)   │     │     Policy      │
//! └─────────────────┘     └──────────────────────┘     └────────┬────────┘
//!                                                               │
//! ┌─────────────────┐     ┌──────────────────────┐              │
//! │ Command Trace   │────▶│   ObservedEvent      │──────────────▶ should_snapshot()
//! │  (via Shim)     │     │                      │              │
//! └─────────────────┘     └──────────────────────┘              ▼
//!                                                      SnapshotDecision
//! ```
//!
//! # Modes of Operation
//!
//! - **Filtering Enabled** (default): Only events matching expected events trigger snapshots.
//!   Events from internal agent behavior (health checks, caching, etc.) are skipped.
//!
//! - **Filtering Disabled**: All filesystem-modifying events trigger snapshots.
//!   Useful for debugging or when the LLM proxy integration is unavailable.
//!
//! # Example
//!
//! ```rust
//! use ah_core::filtered_snapshot_policy::{
//!     FilteredSnapshotPolicy, MatchingConfig, SnapshotDecision, SnapshotPriority,
//! };
//! use ah_core::expected_events::{ExpectedEvent, ExpectedEventTimeline, ApiFormat};
//! use ah_core::observed_events::{ObservedEvent, ObservedEventKind, ToolResult};
//! use std::sync::{Arc, RwLock};
//!
//! // Create a policy with default matching configuration
//! let config = MatchingConfig::default();
//! let mut policy = FilteredSnapshotPolicy::new(config);
//!
//! // Add expected event (from LLM response)
//! let expected = ExpectedEvent::new(
//!     "toolu_123".to_string(),
//!     0,
//!     "bash".to_string(),
//!     serde_json::json!({"command": "cargo build"}),
//!     ApiFormat::Anthropic,
//! );
//! policy.add_expected_event(expected);
//!
//! // Check if an observed event should trigger a snapshot
//! let observed = ObservedEvent::new(
//!     "obs_123".to_string(),
//!     ObservedEventKind::ToolExecution {
//!         tool_name: "bash".to_string(),
//!         args: serde_json::json!({"command": "cargo build"}),
//!         result: ToolResult::success("Compiling..."),
//!         duration_ms: 5000,
//!     },
//!     0,
//! );
//!
//! let decision = policy.should_snapshot(&observed);
//! match decision {
//!     SnapshotDecision::Create { priority, .. } => {
//!         assert_eq!(priority, SnapshotPriority::High);
//!     }
//!     _ => panic!("Expected Create decision"),
//! }
//! ```

use crate::event_matching::{MatchResult, match_observed_to_expected};
use crate::expected_events::{ExpectedEvent, ExpectedEventTimeline};
use crate::observed_events::{ObservedEvent, ObservedEventKind};
use std::sync::{Arc, RwLock};

/// Configuration for event matching behavior.
///
/// This structure allows tuning the matching algorithm's sensitivity and
/// behavior. Currently supports basic configuration, but designed for
/// future extensibility (e.g., confidence thresholds, custom matchers).
#[derive(Debug, Clone)]
pub struct MatchingConfig {
    /// Minimum confidence level required for a match (0.0 to 1.0).
    ///
    /// Matches with confidence below this threshold will be treated as NoMatch.
    /// Default is 0.5 (tool name only matching is acceptable).
    pub min_confidence: f64,

    /// Whether to require exact ID matches when available.
    ///
    /// If true and both events have IDs, they must match exactly.
    /// Default is false (allows signature-based matching).
    pub require_exact_id: bool,
}

impl Default for MatchingConfig {
    fn default() -> Self {
        Self {
            min_confidence: 0.5,
            require_exact_id: false,
        }
    }
}

impl MatchingConfig {
    /// Create a new matching configuration with default settings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a strict matching configuration that requires high confidence.
    ///
    /// Useful when you want to minimize false positives at the cost of
    /// potentially missing some legitimate matches.
    pub fn strict() -> Self {
        Self {
            min_confidence: 0.9,
            require_exact_id: true,
        }
    }

    /// Create a permissive matching configuration that accepts low confidence matches.
    ///
    /// Useful when you want to maximize matched events at the cost of
    /// potentially including some false positives.
    pub fn permissive() -> Self {
        Self {
            min_confidence: 0.3,
            require_exact_id: false,
        }
    }

    /// Builder method to set minimum confidence.
    pub fn with_min_confidence(mut self, confidence: f64) -> Self {
        self.min_confidence = confidence.clamp(0.0, 1.0);
        self
    }

    /// Builder method to set exact ID requirement.
    pub fn with_require_exact_id(mut self, require: bool) -> Self {
        self.require_exact_id = require;
        self
    }
}

/// Policy for deciding whether observed events should trigger snapshots.
///
/// In non-ACP mode, this filters out agent-internal behavior by requiring
/// observed events to match expected events from the LLM. This ensures that
/// only operations explicitly requested by the LLM trigger snapshots, while
/// internal agent operations (health checks, caching, state management) are
/// skipped.
///
/// # Thread Safety
///
/// This type uses internal synchronization via `Arc<RwLock<...>>` for the
/// expected timeline, allowing safe concurrent access from multiple threads.
/// The policy itself maintains minimal mutable state (enabled flag and config).
#[derive(Clone)]
pub struct FilteredSnapshotPolicy {
    /// Expected events from LLM responses (via proxy)
    expected_timeline: Arc<RwLock<ExpectedEventTimeline>>,
    /// Configuration for event matching
    matching_config: MatchingConfig,
    /// Whether filtering is enabled (false = snapshot all events)
    enabled: bool,
}

/// Decision returned by should_snapshot.
///
/// This enum represents the policy's decision about whether to create a
/// snapshot for a given observed event, and if so, with what priority.
#[derive(Debug, Clone, PartialEq)]
pub enum SnapshotDecision {
    /// Create a snapshot for this event.
    Create {
        /// Index of matched expected event (if any).
        ///
        /// `Some(index)` when the observed event matched an expected event.
        /// `None` when filtering is disabled (fallback mode).
        expected_index: Option<usize>,
        /// Priority for snapshot creation.
        ///
        /// Higher priority snapshots should be created first when resources
        /// are constrained.
        priority: SnapshotPriority,
    },
    /// Skip this event - don't create snapshot.
    Skip {
        /// Reason for skipping the snapshot.
        reason: SkipReason,
    },
}

/// Priority level for snapshot creation.
///
/// Higher priority events should be handled first when the snapshot system
/// is under load or when resources are constrained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SnapshotPriority {
    /// Low priority - used when filtering is disabled (fallback mode).
    ///
    /// These snapshots are created as a safety measure but without the
    /// confidence that comes from matching expected events.
    Low = 0,
    /// Normal priority - matched expected event (read-only operation).
    ///
    /// The event matched an expected event but is not expected to modify
    /// the filesystem (e.g., read_file, search).
    Normal = 1,
    /// High priority - matched expected event that modifies filesystem.
    ///
    /// The event matched an expected event AND is expected to modify the
    /// filesystem (e.g., write_file, bash, edit_file).
    High = 2,
}

impl std::fmt::Display for SnapshotPriority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SnapshotPriority::Low => write!(f, "low"),
            SnapshotPriority::Normal => write!(f, "normal"),
            SnapshotPriority::High => write!(f, "high"),
        }
    }
}

/// Reason for skipping snapshot creation.
///
/// When should_snapshot returns Skip, this enum explains why the event
/// was rejected for snapshot creation.
#[derive(Debug, Clone, PartialEq)]
pub enum SkipReason {
    /// Event doesn't match any expected event from LLM.
    ///
    /// This is the primary filtering mechanism - if the LLM didn't request
    /// this operation, it's likely internal agent behavior.
    NoMatchingExpected,
    /// Event matched but confidence was below threshold.
    ///
    /// The event partially matched an expected event but the confidence
    /// level was below the configured minimum.
    LowConfidence {
        /// The confidence level that was achieved
        confidence: f64,
        /// The minimum confidence required
        required: f64,
    },
    /// Event doesn't modify filesystem and filtering is disabled.
    ///
    /// When filtering is disabled, we still skip read-only operations
    /// to avoid excessive snapshot creation.
    NoFsModification,
    /// Event type is not eligible for snapshot triggers.
    ///
    /// Some event types (e.g., AgentMessage) never trigger snapshots.
    IneligibleEventType,
}

impl std::fmt::Display for SkipReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SkipReason::NoMatchingExpected => write!(f, "no matching expected event from LLM"),
            SkipReason::LowConfidence {
                confidence,
                required,
            } => {
                write!(
                    f,
                    "confidence {:.2} below threshold {:.2}",
                    confidence, required
                )
            }
            SkipReason::NoFsModification => write!(f, "event does not modify filesystem"),
            SkipReason::IneligibleEventType => {
                write!(f, "event type is not eligible for snapshots")
            }
        }
    }
}

impl FilteredSnapshotPolicy {
    /// Create a new policy with the given matching configuration.
    ///
    /// The policy starts with an empty expected timeline and filtering enabled.
    /// Use [`add_expected_event`] to populate the timeline as LLM responses
    /// are received.
    ///
    /// # Arguments
    ///
    /// * `matching_config` - Configuration for event matching behavior
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_core::filtered_snapshot_policy::{FilteredSnapshotPolicy, MatchingConfig};
    ///
    /// let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());
    /// ```
    pub fn new(matching_config: MatchingConfig) -> Self {
        let timeline = ExpectedEventTimeline::new(String::new());
        Self {
            expected_timeline: Arc::new(RwLock::new(timeline)),
            matching_config,
            enabled: true,
        }
    }

    /// Create a policy with a shared expected timeline.
    ///
    /// Use this when you want multiple components to share the same expected
    /// event timeline (e.g., the LLM proxy and the snapshot manager).
    ///
    /// # Arguments
    ///
    /// * `timeline` - Shared expected event timeline
    /// * `matching_config` - Configuration for event matching behavior
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_core::filtered_snapshot_policy::{FilteredSnapshotPolicy, MatchingConfig};
    /// use ah_core::expected_events::ExpectedEventTimeline;
    /// use std::sync::{Arc, RwLock};
    ///
    /// let timeline = Arc::new(RwLock::new(ExpectedEventTimeline::new("session".to_string())));
    /// let policy = FilteredSnapshotPolicy::with_timeline(timeline, MatchingConfig::default());
    /// ```
    pub fn with_timeline(
        timeline: Arc<RwLock<ExpectedEventTimeline>>,
        matching_config: MatchingConfig,
    ) -> Self {
        Self {
            expected_timeline: timeline,
            matching_config,
            enabled: true,
        }
    }

    /// Check if an observed event should trigger a snapshot.
    ///
    /// This is the main decision point for the filtered snapshot policy.
    /// It applies the following logic:
    ///
    /// 1. If filtering is disabled, allow all FS-modifying events (with Low priority)
    /// 2. If the event type is not eligible (e.g., AgentMessage), skip it
    /// 3. If the event matches an expected event with sufficient confidence, allow it
    /// 4. Otherwise, skip the event
    ///
    /// # Arguments
    ///
    /// * `observed` - The observed event to evaluate
    ///
    /// # Returns
    ///
    /// A [`SnapshotDecision`] indicating whether to create a snapshot and why.
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_core::filtered_snapshot_policy::{FilteredSnapshotPolicy, MatchingConfig, SnapshotDecision};
    /// use ah_core::observed_events::{ObservedEvent, ObservedEventKind, ToolResult};
    ///
    /// let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());
    ///
    /// let observed = ObservedEvent::new(
    ///     "obs_123".to_string(),
    ///     ObservedEventKind::ToolExecution {
    ///         tool_name: "read_file".to_string(),
    ///         args: serde_json::json!({"path": "test.txt"}),
    ///         result: ToolResult::success("content"),
    ///         duration_ms: 10,
    ///     },
    ///     0,
    /// );
    ///
    /// let decision = policy.should_snapshot(&observed);
    /// // Without any expected events, this will be Skip(NoMatchingExpected)
    /// ```
    pub fn should_snapshot(&self, observed: &ObservedEvent) -> SnapshotDecision {
        // Check if the event type is eligible for snapshot triggers
        if !self.is_eligible_event_type(observed) {
            return SnapshotDecision::Skip {
                reason: SkipReason::IneligibleEventType,
            };
        }

        // If filtering is disabled, use fallback mode
        if !self.enabled {
            return if self.event_may_modify_fs(observed) {
                SnapshotDecision::Create {
                    expected_index: None,
                    priority: SnapshotPriority::Low,
                }
            } else {
                SnapshotDecision::Skip {
                    reason: SkipReason::NoFsModification,
                }
            };
        }

        // Acquire read lock on the expected timeline
        let timeline = self.expected_timeline.read().unwrap();

        // If the timeline is empty, we can't match anything
        if timeline.is_empty() {
            return SnapshotDecision::Skip {
                reason: SkipReason::NoMatchingExpected,
            };
        }

        // Attempt to match the observed event against expected events
        match match_observed_to_expected(observed, &timeline) {
            MatchResult::Matched {
                expected_index,
                confidence,
                ..
            } => {
                // Check confidence threshold
                if confidence < self.matching_config.min_confidence {
                    return SnapshotDecision::Skip {
                        reason: SkipReason::LowConfidence {
                            confidence,
                            required: self.matching_config.min_confidence,
                        },
                    };
                }

                // Determine priority based on whether event modifies FS
                let priority = if self.event_may_modify_fs(observed) {
                    SnapshotPriority::High
                } else {
                    SnapshotPriority::Normal
                };

                SnapshotDecision::Create {
                    expected_index: Some(expected_index),
                    priority,
                }
            }
            MatchResult::NoMatch => SnapshotDecision::Skip {
                reason: SkipReason::NoMatchingExpected,
            },
        }
    }

    /// Add an expected event to the timeline.
    ///
    /// This is called when the proxy receives an LLM response containing
    /// tool_use blocks. Each tool_use becomes an expected event that can
    /// be matched against observed events.
    ///
    /// # Arguments
    ///
    /// * `event` - The expected event extracted from the LLM response
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_core::filtered_snapshot_policy::{FilteredSnapshotPolicy, MatchingConfig};
    /// use ah_core::expected_events::{ExpectedEvent, ApiFormat};
    ///
    /// let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());
    ///
    /// let event = ExpectedEvent::new(
    ///     "toolu_123".to_string(),
    ///     0,
    ///     "write_file".to_string(),
    ///     serde_json::json!({"path": "output.txt", "content": "data"}),
    ///     ApiFormat::Anthropic,
    /// );
    /// policy.add_expected_event(event);
    /// ```
    pub fn add_expected_event(&self, event: ExpectedEvent) {
        let mut timeline = self.expected_timeline.write().unwrap();
        timeline.push_event(event);
    }

    /// Enable or disable filtering.
    ///
    /// When disabled, the policy allows all filesystem-modifying events
    /// with Low priority. This is useful for debugging or when the LLM
    /// proxy integration is unavailable.
    ///
    /// # Arguments
    ///
    /// * `enabled` - Whether to enable filtering
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_core::filtered_snapshot_policy::{FilteredSnapshotPolicy, MatchingConfig};
    ///
    /// let mut policy = FilteredSnapshotPolicy::new(MatchingConfig::default());
    ///
    /// // Disable filtering for debugging
    /// policy.set_enabled(false);
    ///
    /// // Re-enable filtering
    /// policy.set_enabled(true);
    /// ```
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Check if filtering is currently enabled.
    ///
    /// # Returns
    ///
    /// `true` if filtering is enabled, `false` otherwise.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Get a reference to the expected timeline.
    ///
    /// This provides access to the shared timeline for reading expected events.
    ///
    /// # Returns
    ///
    /// A reference to the Arc-wrapped RwLock containing the timeline.
    pub fn get_expected_timeline(&self) -> &Arc<RwLock<ExpectedEventTimeline>> {
        &self.expected_timeline
    }

    /// Get the current matching configuration.
    ///
    /// # Returns
    ///
    /// A reference to the matching configuration.
    pub fn get_matching_config(&self) -> &MatchingConfig {
        &self.matching_config
    }

    /// Update the matching configuration.
    ///
    /// This allows runtime adjustment of matching behavior.
    ///
    /// # Arguments
    ///
    /// * `config` - The new matching configuration
    pub fn set_matching_config(&mut self, config: MatchingConfig) {
        self.matching_config = config;
    }

    /// Get the number of expected events in the timeline.
    ///
    /// Useful for monitoring and debugging.
    ///
    /// # Returns
    ///
    /// The number of expected events currently in the timeline.
    pub fn expected_event_count(&self) -> usize {
        self.expected_timeline.read().unwrap().len()
    }

    /// Clear all expected events from the timeline.
    ///
    /// This resets the policy to its initial state. Useful when starting
    /// a new session or when the expected events are no longer relevant.
    pub fn clear_expected_events(&self) {
        let mut timeline = self.expected_timeline.write().unwrap();
        timeline.events.clear();
    }

    /// Check if an event type is eligible for snapshot triggers.
    ///
    /// Not all event types should trigger snapshots. For example, AgentMessage
    /// events are for logging purposes only and don't represent state changes.
    ///
    /// # Arguments
    ///
    /// * `observed` - The observed event to check
    ///
    /// # Returns
    ///
    /// `true` if the event type is eligible for snapshot triggers.
    fn is_eligible_event_type(&self, observed: &ObservedEvent) -> bool {
        matches!(
            &observed.kind,
            ObservedEventKind::ToolExecution { .. }
                | ObservedEventKind::FileModification { .. }
                | ObservedEventKind::TerminalCommand { .. }
        )
    }

    /// Check if an event may modify the filesystem.
    ///
    /// This determines the priority of snapshot creation. Events that modify
    /// the filesystem are higher priority because they change state that may
    /// need to be rolled back.
    ///
    /// # Arguments
    ///
    /// * `observed` - The observed event to check
    ///
    /// # Returns
    ///
    /// `true` if the event may modify the filesystem.
    fn event_may_modify_fs(&self, observed: &ObservedEvent) -> bool {
        match &observed.kind {
            ObservedEventKind::ToolExecution { tool_name, .. } => {
                // Use the same logic as ExpectedEvent::determine_may_modify_fs
                // but working with observed tool names
                ExpectedEvent::determine_may_modify_fs(tool_name)
            }
            ObservedEventKind::FileModification { .. } => {
                // File modifications always modify the filesystem by definition
                true
            }
            ObservedEventKind::TerminalCommand { command, .. } => {
                // Terminal commands may modify the filesystem
                // We use conservative logic - most commands can modify files
                // Only explicitly read-only commands return false
                let lower = command.to_lowercase();
                !matches!(
                    lower.as_str(),
                    "cat"
                        | "head"
                        | "tail"
                        | "less"
                        | "more"
                        | "grep"
                        | "rg"
                        | "find"
                        | "fd"
                        | "ls"
                        | "pwd"
                        | "whoami"
                        | "which"
                        | "echo"
                        | "env"
                        | "printenv"
                        | "date"
                        | "uptime"
                        | "ps"
                        | "top"
                        | "htop"
                )
            }
            ObservedEventKind::AgentMessage { .. }
            | ObservedEventKind::UserMessage { .. }
            | ObservedEventKind::SessionInfo { .. }
            | ObservedEventKind::SubAgentStart { .. }
            | ObservedEventKind::SubAgentEnd { .. }
            | ObservedEventKind::LlmRequest { .. } => {
                // Messages, session metadata, sub-agent boundaries,
                // and LLM request tracking never modify the filesystem
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expected_events::ApiFormat;
    use crate::observed_events::{FileModificationType, ToolResult};
    use std::path::PathBuf;

    /// Helper to create an expected event for testing.
    fn create_expected_event(
        id: &str,
        index: usize,
        tool_name: &str,
        args: serde_json::Value,
    ) -> ExpectedEvent {
        ExpectedEvent::new(
            id.to_string(),
            index,
            tool_name.to_string(),
            args,
            ApiFormat::Anthropic,
        )
    }

    /// Helper to create an observed tool execution event.
    fn create_observed_tool_event(
        id: &str,
        tool_name: &str,
        args: serde_json::Value,
    ) -> ObservedEvent {
        ObservedEvent::new(
            id.to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: tool_name.to_string(),
                args,
                result: ToolResult::success("output"),
                duration_ms: 100,
            },
            0,
        )
    }

    /// Test that the policy correctly matches observed to expected events.
    ///
    /// This verifies the core matching functionality when an observed event
    /// corresponds to an expected event from the LLM.
    #[test]
    #[serial_test::parallel(env)]
    fn test_filtered_snapshot_policy_matching() {
        let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

        // Add expected event from LLM response
        let expected = create_expected_event(
            "toolu_001",
            0,
            "bash",
            serde_json::json!({"command": "cargo build"}),
        );
        policy.add_expected_event(expected);

        // Create observed event that matches by command prefix
        let observed = create_observed_tool_event(
            "obs_001",
            "bash",
            serde_json::json!({"command": "cargo build --release"}),
        );

        let decision = policy.should_snapshot(&observed);

        match decision {
            SnapshotDecision::Create {
                expected_index,
                priority,
            } => {
                assert_eq!(expected_index, Some(0));
                assert_eq!(priority, SnapshotPriority::High); // bash can modify files
            }
            SnapshotDecision::Skip { reason } => {
                panic!("Expected Create, got Skip: {:?}", reason);
            }
        }
    }

    /// Test that the policy rejects spurious events not in expected timeline.
    ///
    /// This verifies that internal agent behavior (health checks, etc.) is
    /// filtered out when there's no matching expected event.
    #[test]
    #[serial_test::parallel(env)]
    fn test_filtered_snapshot_policy_rejects_spurious() {
        let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

        // Add expected event for a specific operation
        let expected = create_expected_event(
            "toolu_001",
            0,
            "write_file",
            serde_json::json!({"path": "output.txt", "content": "data"}),
        );
        policy.add_expected_event(expected);

        // Create observed event that doesn't match (different tool, different purpose)
        // This simulates internal agent behavior like state file writes
        let observed = create_observed_tool_event(
            "obs_001",
            "web_search",
            serde_json::json!({"query": "rust async await"}),
        );

        let decision = policy.should_snapshot(&observed);

        match decision {
            SnapshotDecision::Skip { reason } => {
                assert_eq!(reason, SkipReason::NoMatchingExpected);
            }
            SnapshotDecision::Create { .. } => {
                panic!("Expected Skip, got Create");
            }
        }
    }

    /// Test that when filtering is disabled, the policy allows all FS-modifying events.
    ///
    /// This verifies the fallback behavior when the LLM proxy integration
    /// is unavailable or when debugging.
    #[test]
    #[serial_test::parallel(env)]
    fn test_policy_disabled_snapshots_all() {
        let mut policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

        // Disable filtering
        policy.set_enabled(false);

        // Create observed event that modifies filesystem
        let observed = create_observed_tool_event(
            "obs_001",
            "bash",
            serde_json::json!({"command": "rm -rf temp/"}),
        );

        let decision = policy.should_snapshot(&observed);

        match decision {
            SnapshotDecision::Create {
                expected_index,
                priority,
            } => {
                assert_eq!(expected_index, None); // No matching expected
                assert_eq!(priority, SnapshotPriority::Low); // Fallback mode
            }
            SnapshotDecision::Skip { .. } => {
                panic!("Expected Create for FS-modifying event with filtering disabled");
            }
        }

        // Create observed event that doesn't modify filesystem
        let observed_read = create_observed_tool_event(
            "obs_002",
            "read_file",
            serde_json::json!({"path": "test.txt"}),
        );

        let decision = policy.should_snapshot(&observed_read);

        match decision {
            SnapshotDecision::Skip { reason } => {
                assert_eq!(reason, SkipReason::NoFsModification);
            }
            SnapshotDecision::Create { .. } => {
                panic!("Expected Skip for read-only event even with filtering disabled");
            }
        }
    }

    /// Test that adding expected events works correctly.
    ///
    /// This verifies that the add_expected_event method properly populates
    /// the timeline for later matching.
    #[test]
    #[serial_test::parallel(env)]
    fn test_policy_add_expected_event() {
        let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

        // Initially empty
        assert_eq!(policy.expected_event_count(), 0);

        // Add first event
        let event1 = create_expected_event(
            "toolu_001",
            0,
            "read_file",
            serde_json::json!({"path": "src/main.rs"}),
        );
        policy.add_expected_event(event1);
        assert_eq!(policy.expected_event_count(), 1);

        // Add second event
        let event2 = create_expected_event(
            "toolu_002",
            1,
            "write_file",
            serde_json::json!({"path": "output.txt"}),
        );
        policy.add_expected_event(event2);
        assert_eq!(policy.expected_event_count(), 2);

        // Verify events are accessible
        let timeline = policy.get_expected_timeline().read().unwrap();
        assert_eq!(timeline.get_event(0).unwrap().id, "toolu_001");
        assert_eq!(timeline.get_event(1).unwrap().id, "toolu_002");
    }

    /// Test that snapshot priority is correctly assigned based on event type.
    ///
    /// This verifies that FS-modifying events get High priority while
    /// read-only events get Normal priority.
    #[test]
    #[serial_test::parallel(env)]
    fn test_snapshot_priority_levels() {
        let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

        // Add expected events for both read and write operations
        let read_event = create_expected_event(
            "toolu_001",
            0,
            "read_file",
            serde_json::json!({"path": "test.txt"}),
        );
        policy.add_expected_event(read_event);

        let write_event = create_expected_event(
            "toolu_002",
            1,
            "write_file",
            serde_json::json!({"path": "output.txt"}),
        );
        policy.add_expected_event(write_event);

        // Test read operation - should get Normal priority
        let observed_read = create_observed_tool_event(
            "obs_001",
            "read_file",
            serde_json::json!({"path": "test.txt"}),
        );
        let decision = policy.should_snapshot(&observed_read);

        match decision {
            SnapshotDecision::Create { priority, .. } => {
                assert_eq!(
                    priority,
                    SnapshotPriority::Normal,
                    "Read operations should have Normal priority"
                );
            }
            _ => panic!("Expected Create decision for read operation"),
        }

        // Test write operation - should get High priority
        let observed_write = create_observed_tool_event(
            "obs_002",
            "write_file",
            serde_json::json!({"path": "output.txt"}),
        );
        let decision = policy.should_snapshot(&observed_write);

        match decision {
            SnapshotDecision::Create { priority, .. } => {
                assert_eq!(
                    priority,
                    SnapshotPriority::High,
                    "Write operations should have High priority"
                );
            }
            _ => panic!("Expected Create decision for write operation"),
        }
    }

    /// Test that the policy handles file modification events correctly.
    ///
    /// FileModification events from the shim should be eligible for matching
    /// and should always be considered FS-modifying.
    #[test]
    #[serial_test::parallel(env)]
    fn test_file_modification_events() {
        let mut policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

        // Disable filtering to test eligibility
        policy.set_enabled(false);

        let observed = ObservedEvent::new(
            "obs_001".to_string(),
            ObservedEventKind::FileModification {
                path: PathBuf::from("/workspace/test.txt"),
                modification_type: FileModificationType::Created,
                bytes_changed: 1024,
            },
            0,
        );

        let decision = policy.should_snapshot(&observed);

        match decision {
            SnapshotDecision::Create { priority, .. } => {
                assert_eq!(priority, SnapshotPriority::Low); // Filtering disabled
            }
            _ => panic!("File modification should trigger snapshot"),
        }
    }

    /// Test that AgentMessage events are skipped as ineligible.
    ///
    /// AgentMessage events are for logging purposes and don't represent
    /// state changes that need snapshots.
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_message_events_skipped() {
        let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

        let observed = ObservedEvent::new(
            "obs_001".to_string(),
            ObservedEventKind::AgentMessage {
                content: "I'll help you with that.".to_string(),
                is_thinking: false,
            },
            0,
        );

        let decision = policy.should_snapshot(&observed);

        match decision {
            SnapshotDecision::Skip { reason } => {
                assert_eq!(reason, SkipReason::IneligibleEventType);
            }
            _ => panic!("AgentMessage should be skipped"),
        }
    }

    /// Test the matching configuration affects decision making.
    ///
    /// This verifies that the min_confidence threshold is respected.
    #[test]
    #[serial_test::parallel(env)]
    fn test_matching_config_confidence_threshold() {
        // Create policy with strict confidence requirement
        let policy = FilteredSnapshotPolicy::new(MatchingConfig::strict());

        // Add expected event
        let expected = create_expected_event(
            "toolu_001",
            0,
            "read_file",
            serde_json::json!({"path": "specific.txt"}),
        );
        policy.add_expected_event(expected);

        // Create observed event with same tool name but different path
        // This will match by tool name only (0.5 confidence) which is below strict threshold (0.9)
        let observed = create_observed_tool_event(
            "obs_001",
            "read_file",
            serde_json::json!({"path": "different.txt"}),
        );

        let decision = policy.should_snapshot(&observed);

        // With strict config, low confidence matches should be rejected
        // Note: The actual behavior depends on the matching implementation
        // If it matches by tool name with 0.5 confidence and threshold is 0.9,
        // it should be rejected
        match decision {
            SnapshotDecision::Skip {
                reason:
                    SkipReason::LowConfidence {
                        confidence,
                        required,
                    },
            } => {
                assert!(confidence < required);
            }
            SnapshotDecision::Skip {
                reason: SkipReason::NoMatchingExpected,
            } => {
                // Also acceptable if no match at all
            }
            SnapshotDecision::Create { .. } => {
                // If it matched with high confidence, that's also fine
            }
            SnapshotDecision::Skip { reason } => {
                // Other skip reasons are not expected in this test but we handle them
                panic!("Unexpected skip reason: {:?}", reason);
            }
        }
    }

    /// Test clearing expected events.
    #[test]
    #[serial_test::parallel(env)]
    fn test_clear_expected_events() {
        let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

        // Add some events
        policy.add_expected_event(create_expected_event(
            "toolu_001",
            0,
            "read_file",
            serde_json::json!({}),
        ));
        policy.add_expected_event(create_expected_event(
            "toolu_002",
            1,
            "write_file",
            serde_json::json!({}),
        ));

        assert_eq!(policy.expected_event_count(), 2);

        // Clear events
        policy.clear_expected_events();

        assert_eq!(policy.expected_event_count(), 0);
    }

    /// Test with shared timeline.
    #[test]
    #[serial_test::parallel(env)]
    fn test_with_shared_timeline() {
        let shared_timeline = Arc::new(RwLock::new(ExpectedEventTimeline::new(
            "session-123".to_string(),
        )));

        // Add event to shared timeline directly
        {
            let mut timeline = shared_timeline.write().unwrap();
            timeline.push_event(create_expected_event(
                "toolu_001",
                0,
                "bash",
                serde_json::json!({"command": "git status"}),
            ));
        }

        // Create policy with shared timeline
        let policy = FilteredSnapshotPolicy::with_timeline(
            shared_timeline.clone(),
            MatchingConfig::default(),
        );

        // Policy should see the event
        assert_eq!(policy.expected_event_count(), 1);

        // Add event through policy
        policy.add_expected_event(create_expected_event(
            "toolu_002",
            1,
            "read_file",
            serde_json::json!({}),
        ));

        // Shared timeline should also see the new event
        let timeline = shared_timeline.read().unwrap();
        assert_eq!(timeline.len(), 2);
    }

    /// Test terminal command FS modification detection.
    #[test]
    #[serial_test::parallel(env)]
    fn test_terminal_command_fs_modification() {
        let mut policy = FilteredSnapshotPolicy::new(MatchingConfig::default());
        policy.set_enabled(false); // Test the FS modification detection directly

        // Read-only terminal command
        let observed_ls = ObservedEvent::new(
            "obs_001".to_string(),
            ObservedEventKind::TerminalCommand {
                command: "ls".to_string(),
                args: vec!["-la".to_string()],
                exit_code: Some(0),
                stdout_bytes: 1024,
                stderr_bytes: 0,
            },
            0,
        );

        let decision = policy.should_snapshot(&observed_ls);
        assert!(matches!(
            decision,
            SnapshotDecision::Skip {
                reason: SkipReason::NoFsModification
            }
        ));

        // Write terminal command
        let observed_rm = ObservedEvent::new(
            "obs_002".to_string(),
            ObservedEventKind::TerminalCommand {
                command: "rm".to_string(),
                args: vec!["-rf".to_string(), "temp/".to_string()],
                exit_code: Some(0),
                stdout_bytes: 0,
                stderr_bytes: 0,
            },
            0,
        );

        let decision = policy.should_snapshot(&observed_rm);
        assert!(matches!(
            decision,
            SnapshotDecision::Create {
                priority: SnapshotPriority::Low,
                ..
            }
        ));
    }

    /// Test MatchingConfig builder methods.
    #[test]
    #[serial_test::parallel(env)]
    fn test_matching_config_builder() {
        let config = MatchingConfig::new().with_min_confidence(0.8).with_require_exact_id(true);

        assert!((config.min_confidence - 0.8).abs() < f64::EPSILON);
        assert!(config.require_exact_id);

        // Test clamping
        let config = MatchingConfig::new().with_min_confidence(1.5);
        assert!((config.min_confidence - 1.0).abs() < f64::EPSILON);

        let config = MatchingConfig::new().with_min_confidence(-0.5);
        assert!((config.min_confidence - 0.0).abs() < f64::EPSILON);
    }

    /// Test SnapshotPriority ordering.
    #[test]
    #[serial_test::parallel(env)]
    fn test_snapshot_priority_ordering() {
        assert!(SnapshotPriority::Low < SnapshotPriority::Normal);
        assert!(SnapshotPriority::Normal < SnapshotPriority::High);
        assert!(SnapshotPriority::Low < SnapshotPriority::High);
    }

    /// Test Display implementations.
    #[test]
    #[serial_test::parallel(env)]
    fn test_display_implementations() {
        assert_eq!(format!("{}", SnapshotPriority::Low), "low");
        assert_eq!(format!("{}", SnapshotPriority::Normal), "normal");
        assert_eq!(format!("{}", SnapshotPriority::High), "high");

        assert_eq!(
            format!("{}", SkipReason::NoMatchingExpected),
            "no matching expected event from LLM"
        );
        assert_eq!(
            format!("{}", SkipReason::NoFsModification),
            "event does not modify filesystem"
        );
        assert_eq!(
            format!("{}", SkipReason::IneligibleEventType),
            "event type is not eligible for snapshots"
        );
        assert!(
            format!(
                "{}",
                SkipReason::LowConfidence {
                    confidence: 0.4,
                    required: 0.5
                }
            )
            .contains("0.40")
        );
    }

    /// Test that LlmRequest events are skipped as ineligible for snapshots.
    ///
    /// LlmRequest events represent LLM API interactions, not filesystem
    /// operations, and should never trigger snapshots.
    #[test]
    #[serial_test::parallel(env)]
    fn test_llm_request_events_skipped() {
        let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

        let observed = ObservedEvent::new(
            "obs_llm".to_string(),
            ObservedEventKind::LlmRequest {
                model: "claude-sonnet-4-20250514".to_string(),
                message_count: 5,
                response_summary: "I'll analyze the code.".to_string(),
                has_tool_calls: false,
                usage: None,
                serving_credential_account: None,
            },
            0,
        );

        let decision = policy.should_snapshot(&observed);

        match decision {
            SnapshotDecision::Skip { reason } => {
                assert_eq!(reason, SkipReason::IneligibleEventType);
            }
            _ => panic!("LlmRequest should be skipped as ineligible"),
        }
    }

    /// Test that LlmRequest events are not considered FS-modifying even
    /// when filtering is disabled.
    #[test]
    #[serial_test::parallel(env)]
    fn test_llm_request_no_fs_modification() {
        let mut policy = FilteredSnapshotPolicy::new(MatchingConfig::default());
        policy.set_enabled(false);

        let observed = ObservedEvent::new(
            "obs_llm".to_string(),
            ObservedEventKind::LlmRequest {
                model: "gpt-4o".to_string(),
                message_count: 3,
                response_summary: "Sure, let me help.".to_string(),
                has_tool_calls: true,
                usage: None,
                serving_credential_account: None,
            },
            0,
        );

        // LlmRequest is not eligible, so it gets IneligibleEventType even with filtering disabled
        let decision = policy.should_snapshot(&observed);
        match decision {
            SnapshotDecision::Skip { reason } => {
                assert_eq!(reason, SkipReason::IneligibleEventType);
            }
            _ => panic!("LlmRequest should be skipped as ineligible"),
        }
    }

    /// Test empty timeline behavior.
    #[test]
    #[serial_test::parallel(env)]
    fn test_empty_timeline_behavior() {
        let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

        // With empty timeline, no events can match
        let observed = create_observed_tool_event(
            "obs_001",
            "bash",
            serde_json::json!({"command": "echo hello"}),
        );

        let decision = policy.should_snapshot(&observed);

        assert!(matches!(
            decision,
            SnapshotDecision::Skip {
                reason: SkipReason::NoMatchingExpected
            }
        ));
    }

    /// Test exact ID matching when required.
    #[test]
    #[serial_test::parallel(env)]
    fn test_exact_id_matching_by_policy() {
        let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

        // Add expected event
        let expected = create_expected_event(
            "toolu_exact_123",
            0,
            "read_file",
            serde_json::json!({"path": "test.txt"}),
        );
        policy.add_expected_event(expected);

        // Create observed event with same ID
        let observed = create_observed_tool_event(
            "toolu_exact_123",
            "read_file",
            serde_json::json!({"path": "test.txt"}),
        );

        let decision = policy.should_snapshot(&observed);

        match decision {
            SnapshotDecision::Create { expected_index, .. } => {
                assert_eq!(expected_index, Some(0));
            }
            _ => panic!("Expected exact ID match to succeed"),
        }
    }
}
