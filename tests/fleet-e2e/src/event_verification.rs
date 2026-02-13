// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Event stream verification and aggregation for fleet E2E tests.
//!
//! This module provides comprehensive validation of SSE event streams from the fleet
//! orchestration REST API. It verifies that:
//!
//! - All expected event types are present (completeness)
//! - Events occur in the correct order (ordering)
//! - Timestamps are monotonically increasing (temporal consistency)
//! - Summary events correctly aggregate all host results
//!
//! # Event Types
//!
//! The fleet orchestration emits the following event types:
//!
//! - `fenceStarted`: Sync-fence operation has begun (includes snapshot ID)
//! - `fenceResult`: Sync-fence completed (includes per-host status)
//! - `hostStarted`: A follower has started executing
//! - `hostLog`: Command output from a follower
//! - `hostExited`: A follower has completed (includes exit code)
//! - `summary`: Aggregated results from all hosts (pass/fail lists)
//!
//! # Event Ordering Rules
//!
//! 1. `fenceStarted` must precede all host execution events
//! 2. `fenceResult` must follow `fenceStarted` and precede `hostStarted` events
//! 3. For each host: `hostStarted` -> `hostLog`* -> `hostExited`
//! 4. `summary` must be the final event
//!
//! # References
//!
//! - Multi-OS Testing spec: `specs/Public/Multi-OS-Testing.status.md` (M13.3)

use crate::event_collector::CollectedEvent;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

// ============================================================================
// Event Type Constants
// ============================================================================

/// Event type for sync-fence started.
pub const EVENT_FENCE_STARTED: &str = "fenceStarted";
/// Event type for sync-fence result.
pub const EVENT_FENCE_RESULT: &str = "fenceResult";
/// Event type for host execution started.
pub const EVENT_HOST_STARTED: &str = "hostStarted";
/// Event type for host log output.
pub const EVENT_HOST_LOG: &str = "hostLog";
/// Event type for host execution completed.
pub const EVENT_HOST_EXITED: &str = "hostExited";
/// Event type for summary of all results.
pub const EVENT_SUMMARY: &str = "summary";

/// All known event types in the fleet orchestration protocol.
pub const ALL_EVENT_TYPES: &[&str] = &[
    EVENT_FENCE_STARTED,
    EVENT_FENCE_RESULT,
    EVENT_HOST_STARTED,
    EVENT_HOST_LOG,
    EVENT_HOST_EXITED,
    EVENT_SUMMARY,
];

// ============================================================================
// Validation Error Types
// ============================================================================

/// Error encountered during event stream validation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ValidationError {
    /// A required event type is missing from the stream.
    MissingEventType {
        /// The event type that was expected but not found.
        event_type: String,
        /// Additional context about what was expected.
        context: String,
    },
    /// Events are not in the expected order.
    OrderingViolation {
        /// The event that was out of order.
        event_type: String,
        /// Index of the event in the stream.
        event_index: usize,
        /// Expected event type or constraint.
        expected: String,
        /// Actual event type found.
        actual: String,
    },
    /// Timestamps are not monotonically increasing.
    TimestampViolation {
        /// Index of the event with the timestamp issue.
        event_index: usize,
        /// The timestamp of the previous event.
        previous_timestamp: DateTime<Utc>,
        /// The timestamp of the current event.
        current_timestamp: DateTime<Utc>,
        /// Event type that has the timestamp issue.
        event_type: String,
    },
    /// Summary event does not match the actual host results.
    SummaryMismatch {
        /// Description of the mismatch.
        description: String,
        /// Expected value in the summary.
        expected: String,
        /// Actual value found.
        actual: String,
    },
    /// Expected host event is missing.
    MissingHostEvent {
        /// The host that is missing an event.
        host: String,
        /// The event type that was expected.
        event_type: String,
    },
    /// Duplicate event found when not expected.
    DuplicateEvent {
        /// The event type that was duplicated.
        event_type: String,
        /// Index of the duplicate event.
        event_index: usize,
        /// Additional context.
        context: String,
    },
    /// Event has invalid or missing required field.
    InvalidEventPayload {
        /// The event type with the invalid payload.
        event_type: String,
        /// Index of the event.
        event_index: usize,
        /// Field that is invalid or missing.
        field: String,
        /// Description of the issue.
        issue: String,
    },
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingEventType {
                event_type,
                context,
            } => {
                write!(f, "Missing event type '{}': {}", event_type, context)
            }
            Self::OrderingViolation {
                event_type,
                event_index,
                expected,
                actual,
            } => {
                write!(
                    f,
                    "Ordering violation at index {}: event '{}' - expected {}, got {}",
                    event_index, event_type, expected, actual
                )
            }
            Self::TimestampViolation {
                event_index,
                previous_timestamp,
                current_timestamp,
                event_type,
            } => {
                write!(
                    f,
                    "Timestamp violation at index {}: event '{}' has timestamp {} which is before previous {}",
                    event_index, event_type, current_timestamp, previous_timestamp
                )
            }
            Self::SummaryMismatch {
                description,
                expected,
                actual,
            } => {
                write!(
                    f,
                    "Summary mismatch: {} (expected: {}, actual: {})",
                    description, expected, actual
                )
            }
            Self::MissingHostEvent { host, event_type } => {
                write!(f, "Missing {} event for host '{}'", event_type, host)
            }
            Self::DuplicateEvent {
                event_type,
                event_index,
                context,
            } => {
                write!(
                    f,
                    "Duplicate '{}' event at index {}: {}",
                    event_type, event_index, context
                )
            }
            Self::InvalidEventPayload {
                event_type,
                event_index,
                field,
                issue,
            } => {
                write!(
                    f,
                    "Invalid payload for '{}' at index {}: field '{}' - {}",
                    event_type, event_index, field, issue
                )
            }
        }
    }
}

impl std::error::Error for ValidationError {}

// ============================================================================
// Validation Result
// ============================================================================

/// Result of event stream validation.
#[derive(Debug, Clone)]
pub struct ValidationResult {
    /// Whether validation passed.
    pub success: bool,
    /// List of validation errors encountered.
    pub errors: Vec<ValidationError>,
    /// Warnings (non-fatal issues).
    pub warnings: Vec<String>,
    /// Statistics about the event stream.
    pub stats: EventStreamStats,
}

impl ValidationResult {
    /// Create a successful validation result.
    pub fn success() -> Self {
        Self {
            success: true,
            errors: Vec::new(),
            warnings: Vec::new(),
            stats: EventStreamStats::default(),
        }
    }

    /// Create a failed validation result with errors.
    pub fn failure(errors: Vec<ValidationError>) -> Self {
        Self {
            success: false,
            errors,
            warnings: Vec::new(),
            stats: EventStreamStats::default(),
        }
    }

    /// Add an error to the result.
    pub fn add_error(&mut self, error: ValidationError) {
        self.errors.push(error);
        self.success = false;
    }

    /// Add a warning to the result.
    pub fn add_warning(&mut self, warning: impl Into<String>) {
        self.warnings.push(warning.into());
    }

    /// Set the statistics for this result.
    pub fn with_stats(mut self, stats: EventStreamStats) -> Self {
        self.stats = stats;
        self
    }

    /// Check if validation passed.
    pub fn is_success(&self) -> bool {
        self.success
    }

    /// Get error count.
    pub fn error_count(&self) -> usize {
        self.errors.len()
    }

    /// Assert that validation passed, panicking with details on failure.
    pub fn assert_valid(&self) {
        if !self.success {
            let error_messages: Vec<_> = self.errors.iter().map(|e| format!("  - {}", e)).collect();
            panic!(
                "Event stream validation failed with {} error(s):\n{}\n\nStats: {:?}",
                self.errors.len(),
                error_messages.join("\n"),
                self.stats
            );
        }
    }
}

/// Statistics about an event stream.
#[derive(Debug, Clone, Default)]
pub struct EventStreamStats {
    /// Total number of events.
    pub total_events: usize,
    /// Count of each event type.
    pub event_type_counts: HashMap<String, usize>,
    /// Number of unique hosts.
    pub unique_hosts: usize,
    /// Duration from first to last event (if timestamps available).
    pub stream_duration_ms: Option<i64>,
    /// Whether the stream has a fence started event.
    pub has_fence_started: bool,
    /// Whether the stream has a fence result event.
    pub has_fence_result: bool,
    /// Whether the stream has a summary event.
    pub has_summary: bool,
    /// Hosts that have started events.
    pub hosts_started: HashSet<String>,
    /// Hosts that have exited events.
    pub hosts_exited: HashSet<String>,
}

// ============================================================================
// Event Stream Validator
// ============================================================================

/// Comprehensive validator for SSE event streams.
///
/// The `EventStreamValidator` combines multiple validation strategies to verify
/// that an event stream is complete, correctly ordered, and temporally consistent.
///
/// # Example
///
/// ```no_run
/// use fleet_e2e::event_verification::{EventStreamValidator, EventStreamConfig};
/// use fleet_e2e::CollectedEvent;
///
/// let events: Vec<CollectedEvent> = vec![/* ... collected events ... */];
/// let config = EventStreamConfig::new()
///     .with_expected_hosts(vec!["linux-1", "macos-1"]);
///
/// let validator = EventStreamValidator::new(config);
/// let result = validator.validate(&events);
///
/// result.assert_valid();
/// ```
#[derive(Debug, Clone)]
pub struct EventStreamValidator {
    /// Validation configuration.
    config: EventStreamConfig,
}

/// Configuration for event stream validation.
#[derive(Debug, Clone)]
pub struct EventStreamConfig {
    /// Expected hosts in the fleet.
    pub expected_hosts: Vec<String>,
    /// Whether to require fence events.
    pub require_fence_events: bool,
    /// Whether to require summary event.
    pub require_summary: bool,
    /// Whether to validate timestamps.
    pub validate_timestamps: bool,
    /// Whether to validate event ordering.
    pub validate_ordering: bool,
    /// Whether to allow missing host events (lenient mode).
    pub allow_missing_hosts: bool,
    /// Whether hostLog events are required (some executions may not produce output).
    pub require_host_logs: bool,
}

impl Default for EventStreamConfig {
    fn default() -> Self {
        Self {
            expected_hosts: Vec::new(),
            require_fence_events: true,
            require_summary: true,
            validate_timestamps: true,
            validate_ordering: true,
            allow_missing_hosts: false,
            require_host_logs: false,
        }
    }
}

impl EventStreamConfig {
    /// Create a new configuration with default settings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the expected hosts.
    pub fn with_expected_hosts<S: Into<String>>(
        mut self,
        hosts: impl IntoIterator<Item = S>,
    ) -> Self {
        self.expected_hosts = hosts.into_iter().map(|h| h.into()).collect();
        self
    }

    /// Set whether fence events are required.
    pub fn with_require_fence_events(mut self, require: bool) -> Self {
        self.require_fence_events = require;
        self
    }

    /// Set whether summary event is required.
    pub fn with_require_summary(mut self, require: bool) -> Self {
        self.require_summary = require;
        self
    }

    /// Set whether to validate timestamps.
    pub fn with_validate_timestamps(mut self, validate: bool) -> Self {
        self.validate_timestamps = validate;
        self
    }

    /// Set whether to validate event ordering.
    pub fn with_validate_ordering(mut self, validate: bool) -> Self {
        self.validate_ordering = validate;
        self
    }

    /// Set lenient mode (allow missing hosts).
    pub fn with_allow_missing_hosts(mut self, allow: bool) -> Self {
        self.allow_missing_hosts = allow;
        self
    }

    /// Set whether host logs are required.
    pub fn with_require_host_logs(mut self, require: bool) -> Self {
        self.require_host_logs = require;
        self
    }
}

impl EventStreamValidator {
    /// Create a new validator with the given configuration.
    pub fn new(config: EventStreamConfig) -> Self {
        Self { config }
    }

    /// Create a validator with default configuration.
    pub fn with_defaults() -> Self {
        Self::new(EventStreamConfig::default())
    }

    /// Validate an event stream.
    ///
    /// This method runs all configured validations and returns a comprehensive result.
    pub fn validate(&self, events: &[CollectedEvent]) -> ValidationResult {
        let mut result = ValidationResult::success();

        // Compute statistics first
        let stats = self.compute_stats(events);
        result.stats = stats.clone();

        // Run completeness validation
        let completeness_errors = self.validate_completeness(events, &stats);
        for error in completeness_errors {
            result.add_error(error);
        }

        // Run ordering validation if configured
        if self.config.validate_ordering {
            let ordering_errors = self.validate_ordering(events);
            for error in ordering_errors {
                result.add_error(error);
            }
        }

        // Run timestamp validation if configured
        if self.config.validate_timestamps {
            let timestamp_errors = self.validate_timestamps(events);
            for error in timestamp_errors {
                result.add_error(error);
            }
        }

        // Validate summary if present
        if stats.has_summary {
            let summary_errors = self.validate_summary(events, &stats);
            for error in summary_errors {
                result.add_error(error);
            }
        }

        result
    }

    /// Compute statistics about the event stream.
    fn compute_stats(&self, events: &[CollectedEvent]) -> EventStreamStats {
        let mut stats = EventStreamStats {
            total_events: events.len(),
            ..Default::default()
        };

        let mut hosts = HashSet::new();

        for event in events {
            // Count event types
            *stats.event_type_counts.entry(event.event_type.clone()).or_insert(0) += 1;

            // Track fence events
            if event.is_type(EVENT_FENCE_STARTED) {
                stats.has_fence_started = true;
            }
            if event.is_type(EVENT_FENCE_RESULT) {
                stats.has_fence_result = true;
            }
            if event.is_type(EVENT_SUMMARY) {
                stats.has_summary = true;
            }

            // Track hosts
            if let Some(host) = event.get_str("host") {
                hosts.insert(host.to_string());

                if event.is_type(EVENT_HOST_STARTED) {
                    stats.hosts_started.insert(host.to_string());
                }
                if event.is_type(EVENT_HOST_EXITED) {
                    stats.hosts_exited.insert(host.to_string());
                }
            }
        }

        stats.unique_hosts = hosts.len();

        // Compute stream duration if we have events with timestamps
        if events.len() >= 2 {
            let first = &events[0].received_at;
            let last = &events[events.len() - 1].received_at;
            stats.stream_duration_ms = Some((*last - *first).num_milliseconds());
        }

        stats
    }

    /// Validate that all expected events are present.
    fn validate_completeness(
        &self,
        _events: &[CollectedEvent],
        stats: &EventStreamStats,
    ) -> Vec<ValidationError> {
        let mut errors = Vec::new();

        // Check fence events
        if self.config.require_fence_events {
            if !stats.has_fence_started {
                errors.push(ValidationError::MissingEventType {
                    event_type: EVENT_FENCE_STARTED.to_string(),
                    context: "Sync-fence started event is required".to_string(),
                });
            }
            if !stats.has_fence_result {
                errors.push(ValidationError::MissingEventType {
                    event_type: EVENT_FENCE_RESULT.to_string(),
                    context: "Sync-fence result event is required".to_string(),
                });
            }
        }

        // Check summary event
        if self.config.require_summary && !stats.has_summary {
            errors.push(ValidationError::MissingEventType {
                event_type: EVENT_SUMMARY.to_string(),
                context: "Summary event is required at the end of execution".to_string(),
            });
        }

        // Check host events for expected hosts
        if !self.config.allow_missing_hosts {
            for host in &self.config.expected_hosts {
                if !stats.hosts_started.contains(host) {
                    errors.push(ValidationError::MissingHostEvent {
                        host: host.clone(),
                        event_type: EVENT_HOST_STARTED.to_string(),
                    });
                }
                if !stats.hosts_exited.contains(host) {
                    errors.push(ValidationError::MissingHostEvent {
                        host: host.clone(),
                        event_type: EVENT_HOST_EXITED.to_string(),
                    });
                }
            }
        }

        // Check for hostLog events if required
        if self.config.require_host_logs {
            let host_log_count = stats.event_type_counts.get(EVENT_HOST_LOG).unwrap_or(&0);
            if *host_log_count == 0 && !self.config.expected_hosts.is_empty() {
                errors.push(ValidationError::MissingEventType {
                    event_type: EVENT_HOST_LOG.to_string(),
                    context: "At least one hostLog event is required".to_string(),
                });
            }
        }

        errors
    }

    /// Validate that events occur in the correct order.
    fn validate_ordering(&self, events: &[CollectedEvent]) -> Vec<ValidationError> {
        let mut errors = Vec::new();

        // Track state for ordering validation
        let mut fence_started_seen = false;
        let mut fence_result_seen = false;
        let mut summary_seen = false;
        let mut hosts_started: HashSet<String> = HashSet::new();
        let mut hosts_exited: HashSet<String> = HashSet::new();

        for (idx, event) in events.iter().enumerate() {
            if event.is_type(EVENT_FENCE_STARTED) {
                fence_started_seen = true;

                // fenceStarted should not come after fenceResult
                if fence_result_seen {
                    errors.push(ValidationError::OrderingViolation {
                        event_type: EVENT_FENCE_STARTED.to_string(),
                        event_index: idx,
                        expected: "before fenceResult".to_string(),
                        actual: "after fenceResult".to_string(),
                    });
                }
            } else if event.is_type(EVENT_FENCE_RESULT) {
                fence_result_seen = true;

                // fenceResult should come after fenceStarted
                if !fence_started_seen && self.config.require_fence_events {
                    errors.push(ValidationError::OrderingViolation {
                        event_type: EVENT_FENCE_RESULT.to_string(),
                        event_index: idx,
                        expected: "after fenceStarted".to_string(),
                        actual: "before fenceStarted".to_string(),
                    });
                }
            } else if event.is_type(EVENT_HOST_STARTED) {
                // hostStarted should come after fence events (if required)
                if self.config.require_fence_events && !fence_result_seen {
                    errors.push(ValidationError::OrderingViolation {
                        event_type: EVENT_HOST_STARTED.to_string(),
                        event_index: idx,
                        expected: "after fenceResult".to_string(),
                        actual: "before fenceResult".to_string(),
                    });
                }

                if let Some(host) = event.get_str("host") {
                    hosts_started.insert(host.to_string());
                }
            } else if event.is_type(EVENT_HOST_LOG) {
                if let Some(host) = event.get_str("host") {
                    // hostLog should come after hostStarted for this host
                    if !hosts_started.contains(host) {
                        errors.push(ValidationError::OrderingViolation {
                            event_type: EVENT_HOST_LOG.to_string(),
                            event_index: idx,
                            expected: format!("after hostStarted for host '{}'", host),
                            actual: "before hostStarted".to_string(),
                        });
                    }
                    // hostLog should come before hostExited for this host
                    if hosts_exited.contains(host) {
                        errors.push(ValidationError::OrderingViolation {
                            event_type: EVENT_HOST_LOG.to_string(),
                            event_index: idx,
                            expected: format!("before hostExited for host '{}'", host),
                            actual: "after hostExited".to_string(),
                        });
                    }
                }
            } else if event.is_type(EVENT_HOST_EXITED) {
                if let Some(host) = event.get_str("host") {
                    // hostExited should come after hostStarted for this host
                    if !hosts_started.contains(host) {
                        errors.push(ValidationError::OrderingViolation {
                            event_type: EVENT_HOST_EXITED.to_string(),
                            event_index: idx,
                            expected: format!("after hostStarted for host '{}'", host),
                            actual: "before hostStarted".to_string(),
                        });
                    }
                    hosts_exited.insert(host.to_string());
                }
            } else if event.is_type(EVENT_SUMMARY) {
                summary_seen = true;

                // Nothing should come after summary
                if idx != events.len() - 1 {
                    // Check if there are non-trivial events after summary
                    let events_after: Vec<_> =
                        events[idx + 1..].iter().map(|e| &e.event_type).collect();
                    if !events_after.is_empty() {
                        errors.push(ValidationError::OrderingViolation {
                            event_type: EVENT_SUMMARY.to_string(),
                            event_index: idx,
                            expected: "at end of stream".to_string(),
                            actual: format!("followed by {:?}", events_after),
                        });
                    }
                }
            }

            // Summary should not appear before all hosts have exited
            if summary_seen && event.is_type(EVENT_HOST_STARTED) {
                if let Some(host) = event.get_str("host") {
                    errors.push(ValidationError::OrderingViolation {
                        event_type: EVENT_HOST_STARTED.to_string(),
                        event_index: idx,
                        expected: "before summary".to_string(),
                        actual: format!("after summary (host: {})", host),
                    });
                }
            }
        }

        errors
    }

    /// Validate that timestamps are monotonically increasing.
    fn validate_timestamps(&self, events: &[CollectedEvent]) -> Vec<ValidationError> {
        let mut errors = Vec::new();

        if events.len() < 2 {
            return errors;
        }

        let mut previous_timestamp = events[0].received_at;

        for (idx, event) in events.iter().enumerate().skip(1) {
            if event.received_at < previous_timestamp {
                errors.push(ValidationError::TimestampViolation {
                    event_index: idx,
                    previous_timestamp,
                    current_timestamp: event.received_at,
                    event_type: event.event_type.clone(),
                });
            }
            previous_timestamp = event.received_at;
        }

        errors
    }

    /// Validate that the summary event correctly aggregates host results.
    fn validate_summary(
        &self,
        events: &[CollectedEvent],
        stats: &EventStreamStats,
    ) -> Vec<ValidationError> {
        let mut errors = Vec::new();

        // Find the summary event
        let summary_event = events.iter().find(|e| e.is_type(EVENT_SUMMARY));
        let summary_event = match summary_event {
            Some(e) => e,
            None => return errors, // No summary to validate
        };

        // Collect actual host results from events
        let mut actual_passed: HashSet<String> = HashSet::new();
        let mut actual_failed: HashSet<String> = HashSet::new();

        for event in events {
            if event.is_type(EVENT_HOST_EXITED) {
                if let Some(host) = event.get_str("host") {
                    let exit_code = event.get_i64("code").or_else(|| event.get_i64("exitCode"));
                    if exit_code == Some(0) {
                        actual_passed.insert(host.to_string());
                    } else {
                        actual_failed.insert(host.to_string());
                    }
                }
            }
        }

        // Check summary passed list
        if let Some(passed) = summary_event.get("passed") {
            if let Some(passed_arr) = passed.as_array() {
                let summary_passed: HashSet<String> =
                    passed_arr.iter().filter_map(|v| v.as_str().map(String::from)).collect();

                if summary_passed != actual_passed {
                    let missing: Vec<_> = actual_passed.difference(&summary_passed).collect();
                    let extra: Vec<_> = summary_passed.difference(&actual_passed).collect();
                    errors.push(ValidationError::SummaryMismatch {
                        description: "Passed hosts mismatch".to_string(),
                        expected: format!("{:?}", actual_passed),
                        actual: format!(
                            "{:?} (missing: {:?}, extra: {:?})",
                            summary_passed, missing, extra
                        ),
                    });
                }
            }
        } else if !actual_passed.is_empty() {
            errors.push(ValidationError::InvalidEventPayload {
                event_type: EVENT_SUMMARY.to_string(),
                event_index: events.iter().position(|e| e.is_type(EVENT_SUMMARY)).unwrap_or(0),
                field: "passed".to_string(),
                issue: format!("Missing passed field, expected {:?}", actual_passed),
            });
        }

        // Check summary failed list
        if let Some(failed) = summary_event.get("failed") {
            if let Some(failed_arr) = failed.as_array() {
                let summary_failed: HashSet<String> =
                    failed_arr.iter().filter_map(|v| v.as_str().map(String::from)).collect();

                if summary_failed != actual_failed {
                    let missing: Vec<_> = actual_failed.difference(&summary_failed).collect();
                    let extra: Vec<_> = summary_failed.difference(&actual_failed).collect();
                    errors.push(ValidationError::SummaryMismatch {
                        description: "Failed hosts mismatch".to_string(),
                        expected: format!("{:?}", actual_failed),
                        actual: format!(
                            "{:?} (missing: {:?}, extra: {:?})",
                            summary_failed, missing, extra
                        ),
                    });
                }
            }
        } else if !actual_failed.is_empty() {
            errors.push(ValidationError::InvalidEventPayload {
                event_type: EVENT_SUMMARY.to_string(),
                event_index: events.iter().position(|e| e.is_type(EVENT_SUMMARY)).unwrap_or(0),
                field: "failed".to_string(),
                issue: format!("Missing failed field, expected {:?}", actual_failed),
            });
        }

        // Check total count matches
        let total_hosts = stats.hosts_exited.len();
        let summary_total = actual_passed.len() + actual_failed.len();
        if total_hosts != summary_total {
            errors.push(ValidationError::SummaryMismatch {
                description: "Total host count mismatch".to_string(),
                expected: format!("{} hosts exited", total_hosts),
                actual: format!("{} hosts in passed + failed", summary_total),
            });
        }

        errors
    }
}

// ============================================================================
// Event Order Validator
// ============================================================================

/// Specialized validator for event ordering constraints.
///
/// This validator focuses on ensuring fence events precede host execution events.
#[derive(Debug, Clone)]
pub struct EventOrderValidator {
    /// Whether fence events are required.
    require_fence: bool,
}

impl EventOrderValidator {
    /// Create a new order validator.
    pub fn new() -> Self {
        Self {
            require_fence: true,
        }
    }

    /// Set whether fence events are required.
    pub fn with_require_fence(mut self, require: bool) -> Self {
        self.require_fence = require;
        self
    }

    /// Validate that fence events precede host execution events.
    pub fn validate_fence_before_execution(&self, events: &[CollectedEvent]) -> Result<()> {
        let mut fence_result_idx: Option<usize> = None;
        let mut first_host_event_idx: Option<usize> = None;

        for (idx, event) in events.iter().enumerate() {
            if event.is_type(EVENT_FENCE_RESULT) && fence_result_idx.is_none() {
                fence_result_idx = Some(idx);
            }
            if (event.is_type(EVENT_HOST_STARTED)
                || event.is_type(EVENT_HOST_LOG)
                || event.is_type(EVENT_HOST_EXITED))
                && first_host_event_idx.is_none()
            {
                first_host_event_idx = Some(idx);
            }
        }

        if self.require_fence {
            let fence_idx = fence_result_idx.context("No fenceResult event found")?;

            if let Some(host_idx) = first_host_event_idx {
                if host_idx < fence_idx {
                    anyhow::bail!(
                        "Host execution event at index {} occurs before fenceResult at index {}",
                        host_idx,
                        fence_idx
                    );
                }
            }
        }

        Ok(())
    }

    /// Check if events are in valid order (returns bool instead of Result).
    pub fn is_valid_order(&self, events: &[CollectedEvent]) -> bool {
        self.validate_fence_before_execution(events).is_ok()
    }
}

impl Default for EventOrderValidator {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// Event Completeness Checker
// ============================================================================

/// Checks that all expected events are present in the stream.
#[derive(Debug, Clone)]
pub struct EventCompletenessChecker {
    /// Expected event types (at least one of each).
    expected_types: HashSet<String>,
    /// Expected hosts.
    expected_hosts: HashSet<String>,
}

impl EventCompletenessChecker {
    /// Create a new completeness checker.
    pub fn new() -> Self {
        Self {
            expected_types: HashSet::new(),
            expected_hosts: HashSet::new(),
        }
    }

    /// Add expected event type.
    pub fn expect_event_type(mut self, event_type: impl Into<String>) -> Self {
        self.expected_types.insert(event_type.into());
        self
    }

    /// Add all standard fleet event types.
    pub fn expect_all_standard_types(mut self) -> Self {
        for event_type in ALL_EVENT_TYPES {
            self.expected_types.insert((*event_type).to_string());
        }
        self
    }

    /// Add expected host.
    pub fn expect_host(mut self, host: impl Into<String>) -> Self {
        self.expected_hosts.insert(host.into());
        self
    }

    /// Add multiple expected hosts.
    pub fn expect_hosts(mut self, hosts: Vec<impl Into<String>>) -> Self {
        for host in hosts {
            self.expected_hosts.insert(host.into());
        }
        self
    }

    /// Check completeness and return missing items.
    pub fn check(&self, events: &[CollectedEvent]) -> CompletenessResult {
        let mut result = CompletenessResult {
            complete: true,
            missing_types: Vec::new(),
            missing_hosts: Vec::new(),
            present_types: HashSet::new(),
            present_hosts: HashSet::new(),
        };

        // Collect present types and hosts
        for event in events {
            result.present_types.insert(event.event_type.clone());
            if let Some(host) = event.get_str("host") {
                result.present_hosts.insert(host.to_string());
            }
        }

        // Check for missing event types
        for expected in &self.expected_types {
            if !result.present_types.contains(expected) {
                result.missing_types.push(expected.clone());
                result.complete = false;
            }
        }

        // Check for missing hosts (require at least one event per host)
        for expected in &self.expected_hosts {
            if !result.present_hosts.contains(expected) {
                result.missing_hosts.push(expected.clone());
                result.complete = false;
            }
        }

        result
    }

    /// Assert completeness, panicking with details on failure.
    pub fn assert_complete(&self, events: &[CollectedEvent]) {
        let result = self.check(events);
        if !result.complete {
            panic!(
                "Event stream is incomplete!\nMissing types: {:?}\nMissing hosts: {:?}\nPresent types: {:?}\nPresent hosts: {:?}",
                result.missing_types,
                result.missing_hosts,
                result.present_types,
                result.present_hosts
            );
        }
    }
}

impl Default for EventCompletenessChecker {
    fn default() -> Self {
        Self::new()
    }
}

/// Result of completeness check.
#[derive(Debug, Clone)]
pub struct CompletenessResult {
    /// Whether the stream is complete.
    pub complete: bool,
    /// Missing event types.
    pub missing_types: Vec<String>,
    /// Missing hosts.
    pub missing_hosts: Vec<String>,
    /// Present event types.
    pub present_types: HashSet<String>,
    /// Present hosts.
    pub present_hosts: HashSet<String>,
}

// ============================================================================
// Timestamp Validator
// ============================================================================

/// Validates that event timestamps are monotonically increasing.
#[derive(Debug, Clone)]
pub struct TimestampValidator {
    /// Tolerance for timestamp comparison (allow minor clock drift).
    tolerance_ms: i64,
}

impl TimestampValidator {
    /// Create a new timestamp validator with zero tolerance.
    pub fn new() -> Self {
        Self { tolerance_ms: 0 }
    }

    /// Create a timestamp validator with tolerance for minor clock drift.
    ///
    /// # Arguments
    ///
    /// * `tolerance_ms` - Allowed timestamp drift in milliseconds
    pub fn with_tolerance(tolerance_ms: i64) -> Self {
        Self { tolerance_ms }
    }

    /// Validate that timestamps are monotonically increasing.
    pub fn validate(&self, events: &[CollectedEvent]) -> Vec<TimestampIssue> {
        let mut issues = Vec::new();

        if events.len() < 2 {
            return issues;
        }

        let mut prev_timestamp = events[0].received_at;
        let mut prev_idx = 0;

        for (idx, event) in events.iter().enumerate().skip(1) {
            let diff_ms = (event.received_at - prev_timestamp).num_milliseconds();

            if diff_ms < -self.tolerance_ms {
                issues.push(TimestampIssue {
                    event_index: idx,
                    previous_index: prev_idx,
                    previous_timestamp: prev_timestamp,
                    current_timestamp: event.received_at,
                    difference_ms: diff_ms,
                    event_type: event.event_type.clone(),
                });
            }

            prev_timestamp = event.received_at;
            prev_idx = idx;
        }

        issues
    }

    /// Check if timestamps are valid.
    pub fn is_valid(&self, events: &[CollectedEvent]) -> bool {
        self.validate(events).is_empty()
    }

    /// Assert timestamps are valid.
    pub fn assert_valid(&self, events: &[CollectedEvent]) {
        let issues = self.validate(events);
        if !issues.is_empty() {
            let issue_descriptions: Vec<_> = issues
                .iter()
                .map(|i| {
                    format!(
                        "  - Event {} ('{}') at {} is {}ms before event {} at {}",
                        i.event_index,
                        i.event_type,
                        i.current_timestamp,
                        i.difference_ms.abs(),
                        i.previous_index,
                        i.previous_timestamp
                    )
                })
                .collect();
            panic!(
                "Timestamp validation failed with {} issue(s):\n{}",
                issues.len(),
                issue_descriptions.join("\n")
            );
        }
    }
}

impl Default for TimestampValidator {
    fn default() -> Self {
        Self::new()
    }
}

/// A timestamp ordering issue.
#[derive(Debug, Clone)]
pub struct TimestampIssue {
    /// Index of the event with the issue.
    pub event_index: usize,
    /// Index of the previous event.
    pub previous_index: usize,
    /// Timestamp of the previous event.
    pub previous_timestamp: DateTime<Utc>,
    /// Timestamp of the current event.
    pub current_timestamp: DateTime<Utc>,
    /// Difference in milliseconds (negative means current is before previous).
    pub difference_ms: i64,
    /// Type of the event with the issue.
    pub event_type: String,
}

// ============================================================================
// Summary Aggregator
// ============================================================================

/// Validates and extracts summary information from event streams.
#[derive(Debug, Clone)]
pub struct SummaryAggregator;

/// Extracted summary data from an event stream.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedSummary {
    /// Hosts that passed (exit code 0).
    pub passed_hosts: Vec<String>,
    /// Hosts that failed (non-zero exit code).
    pub failed_hosts: Vec<String>,
    /// Exit codes by host.
    pub exit_codes: HashMap<String, i64>,
    /// Whether all hosts passed.
    pub all_passed: bool,
    /// Total number of hosts.
    pub total_hosts: usize,
    /// Fence snapshot ID if present.
    pub snapshot_id: Option<String>,
}

impl SummaryAggregator {
    /// Create a new summary aggregator.
    pub fn new() -> Self {
        Self
    }

    /// Extract summary information from events.
    ///
    /// This computes the summary from individual host events, independent of
    /// any summary event in the stream.
    pub fn extract_summary(&self, events: &[CollectedEvent]) -> ExtractedSummary {
        let mut passed_hosts = Vec::new();
        let mut failed_hosts = Vec::new();
        let mut exit_codes = HashMap::new();
        let mut snapshot_id = None;

        // Extract snapshot ID from fence started event
        for event in events {
            if event.is_type(EVENT_FENCE_STARTED) {
                if let Some(id) = event.get_str("snapshotId") {
                    snapshot_id = Some(id.to_string());
                }
            }
        }

        // Extract host results from exit events
        for event in events {
            if event.is_type(EVENT_HOST_EXITED) {
                if let Some(host) = event.get_str("host") {
                    let exit_code =
                        event.get_i64("code").or_else(|| event.get_i64("exitCode")).unwrap_or(-1);

                    exit_codes.insert(host.to_string(), exit_code);

                    if exit_code == 0 {
                        passed_hosts.push(host.to_string());
                    } else {
                        failed_hosts.push(host.to_string());
                    }
                }
            }
        }

        // Sort for deterministic output
        passed_hosts.sort();
        failed_hosts.sort();

        let total_hosts = passed_hosts.len() + failed_hosts.len();
        let all_passed = failed_hosts.is_empty() && !passed_hosts.is_empty();

        ExtractedSummary {
            passed_hosts,
            failed_hosts,
            exit_codes,
            all_passed,
            total_hosts,
            snapshot_id,
        }
    }

    /// Validate that the summary event matches computed results.
    pub fn validate_summary_event(
        &self,
        events: &[CollectedEvent],
    ) -> Result<(), Vec<ValidationError>> {
        let computed = self.extract_summary(events);

        // Find summary event
        let summary_event = events.iter().find(|e| e.is_type(EVENT_SUMMARY));
        let summary_event = match summary_event {
            Some(e) => e,
            None => return Ok(()), // No summary event to validate against
        };

        let mut errors = Vec::new();

        // Validate passed hosts
        if let Some(passed) = summary_event.get("passed") {
            if let Some(passed_arr) = passed.as_array() {
                let mut summary_passed: Vec<String> =
                    passed_arr.iter().filter_map(|v| v.as_str().map(String::from)).collect();
                summary_passed.sort();

                if summary_passed != computed.passed_hosts {
                    errors.push(ValidationError::SummaryMismatch {
                        description: "Passed hosts list".to_string(),
                        expected: format!("{:?}", computed.passed_hosts),
                        actual: format!("{:?}", summary_passed),
                    });
                }
            }
        }

        // Validate failed hosts
        if let Some(failed) = summary_event.get("failed") {
            if let Some(failed_arr) = failed.as_array() {
                let mut summary_failed: Vec<String> =
                    failed_arr.iter().filter_map(|v| v.as_str().map(String::from)).collect();
                summary_failed.sort();

                if summary_failed != computed.failed_hosts {
                    errors.push(ValidationError::SummaryMismatch {
                        description: "Failed hosts list".to_string(),
                        expected: format!("{:?}", computed.failed_hosts),
                        actual: format!("{:?}", summary_failed),
                    });
                }
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

impl Default for SummaryAggregator {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// Convenience Functions
// ============================================================================

/// Validate an event stream with default settings.
///
/// This is a convenience function for quick validation without custom configuration.
pub fn validate_event_stream(events: &[CollectedEvent]) -> ValidationResult {
    let config = EventStreamConfig::default();
    let validator = EventStreamValidator::new(config);
    validator.validate(events)
}

/// Validate an event stream for a fleet with specific hosts.
pub fn validate_fleet_event_stream(
    events: &[CollectedEvent],
    expected_hosts: Vec<&str>,
) -> ValidationResult {
    let config = EventStreamConfig::new()
        .with_expected_hosts(expected_hosts.into_iter().map(String::from).collect::<Vec<_>>());
    let validator = EventStreamValidator::new(config);
    validator.validate(events)
}

/// Quick check if an event stream has all standard events in valid order.
pub fn is_valid_fleet_event_stream(events: &[CollectedEvent]) -> bool {
    let result = validate_event_stream(events);
    result.is_success()
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Helper to create a test event with a specific type and payload.
    fn make_event(event_type: &str, payload: serde_json::Value) -> CollectedEvent {
        CollectedEvent::new(event_type, payload)
    }

    /// Helper to create a complete valid event stream.
    fn make_complete_event_stream() -> Vec<CollectedEvent> {
        vec![
            make_event(EVENT_FENCE_STARTED, json!({"snapshotId": "snap-123"})),
            make_event(EVENT_FENCE_RESULT, json!({"success": true})),
            make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
            make_event(EVENT_HOST_STARTED, json!({"host": "macos-1"})),
            make_event(
                EVENT_HOST_LOG,
                json!({"host": "linux-1", "output": "hello"}),
            ),
            make_event(
                EVENT_HOST_LOG,
                json!({"host": "macos-1", "output": "world"}),
            ),
            make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
            make_event(EVENT_HOST_EXITED, json!({"host": "macos-1", "code": 0})),
            make_event(
                EVENT_SUMMARY,
                json!({"passed": ["linux-1", "macos-1"], "failed": []}),
            ),
        ]
    }

    // ========================================================================
    // EventStreamValidator Tests
    // ========================================================================

    #[test]
    fn test_validator_with_complete_stream() {
        let events = make_complete_event_stream();
        let config = EventStreamConfig::new().with_expected_hosts(vec!["linux-1", "macos-1"]);
        let validator = EventStreamValidator::new(config);

        let result = validator.validate(&events);
        assert!(
            result.is_success(),
            "Validation errors: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_validator_missing_fence_started() {
        let events = vec![
            make_event(EVENT_FENCE_RESULT, json!({"success": true})),
            make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
            make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
            make_event(EVENT_SUMMARY, json!({"passed": ["linux-1"], "failed": []})),
        ];

        let config = EventStreamConfig::new().with_expected_hosts(vec!["linux-1"]);
        let validator = EventStreamValidator::new(config);

        let result = validator.validate(&events);
        assert!(!result.is_success());
        assert!(result.errors.iter().any(|e| matches!(
            e,
            ValidationError::MissingEventType { event_type, .. } if event_type == EVENT_FENCE_STARTED
        )));
    }

    #[test]
    fn test_validator_missing_host_event() {
        let events = vec![
            make_event(EVENT_FENCE_STARTED, json!({})),
            make_event(EVENT_FENCE_RESULT, json!({})),
            make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
            make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
            make_event(EVENT_SUMMARY, json!({"passed": ["linux-1"], "failed": []})),
        ];

        let config = EventStreamConfig::new().with_expected_hosts(vec!["linux-1", "macos-1"]); // macos-1 missing
        let validator = EventStreamValidator::new(config);

        let result = validator.validate(&events);
        assert!(!result.is_success());
        assert!(result.errors.iter().any(|e| matches!(
            e,
            ValidationError::MissingHostEvent { host, .. } if host == "macos-1"
        )));
    }

    #[test]
    fn test_validator_ordering_violation_host_before_fence() {
        let events = vec![
            make_event(EVENT_FENCE_STARTED, json!({})),
            make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})), // Before fence result
            make_event(EVENT_FENCE_RESULT, json!({})),
            make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
            make_event(EVENT_SUMMARY, json!({"passed": ["linux-1"], "failed": []})),
        ];

        let config = EventStreamConfig::new().with_expected_hosts(vec!["linux-1"]);
        let validator = EventStreamValidator::new(config);

        let result = validator.validate(&events);
        assert!(!result.is_success());
        assert!(result.errors.iter().any(|e| matches!(
            e,
            ValidationError::OrderingViolation { event_type, .. } if event_type == EVENT_HOST_STARTED
        )));
    }

    #[test]
    fn test_validator_without_fence_requirement() {
        let events = vec![
            make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
            make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
            make_event(EVENT_SUMMARY, json!({"passed": ["linux-1"], "failed": []})),
        ];

        let config = EventStreamConfig::new()
            .with_expected_hosts(vec!["linux-1"])
            .with_require_fence_events(false);
        let validator = EventStreamValidator::new(config);

        let result = validator.validate(&events);
        assert!(
            result.is_success(),
            "Validation errors: {:?}",
            result.errors
        );
    }

    #[test]
    fn test_validator_summary_mismatch() {
        let events = vec![
            make_event(EVENT_FENCE_STARTED, json!({})),
            make_event(EVENT_FENCE_RESULT, json!({})),
            make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
            make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 1})), // Failed
            make_event(EVENT_SUMMARY, json!({"passed": ["linux-1"], "failed": []})), // Wrong!
        ];

        let config = EventStreamConfig::new().with_expected_hosts(vec!["linux-1"]);
        let validator = EventStreamValidator::new(config);

        let result = validator.validate(&events);
        assert!(!result.is_success());
        assert!(
            result
                .errors
                .iter()
                .any(|e| matches!(e, ValidationError::SummaryMismatch { .. }))
        );
    }

    // ========================================================================
    // EventOrderValidator Tests
    // ========================================================================

    #[test]
    fn test_order_validator_valid_sequence() {
        let events = make_complete_event_stream();
        let validator = EventOrderValidator::new();

        assert!(validator.validate_fence_before_execution(&events).is_ok());
    }

    #[test]
    fn test_order_validator_host_before_fence() {
        let events = vec![
            make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
            make_event(EVENT_FENCE_RESULT, json!({})),
        ];

        let validator = EventOrderValidator::new();
        assert!(validator.validate_fence_before_execution(&events).is_err());
    }

    // ========================================================================
    // EventCompletenessChecker Tests
    // ========================================================================

    #[test]
    fn test_completeness_checker_complete() {
        let events = make_complete_event_stream();
        let checker = EventCompletenessChecker::new()
            .expect_event_type(EVENT_FENCE_STARTED)
            .expect_event_type(EVENT_SUMMARY)
            .expect_hosts(vec!["linux-1", "macos-1"]);

        let result = checker.check(&events);
        assert!(
            result.complete,
            "Missing types: {:?}, Missing hosts: {:?}",
            result.missing_types, result.missing_hosts
        );
    }

    #[test]
    fn test_completeness_checker_missing_type() {
        let events = vec![
            make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
            make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
        ];

        let checker = EventCompletenessChecker::new()
            .expect_event_type(EVENT_FENCE_STARTED)
            .expect_event_type(EVENT_SUMMARY);

        let result = checker.check(&events);
        assert!(!result.complete);
        assert!(result.missing_types.contains(&EVENT_FENCE_STARTED.to_string()));
        assert!(result.missing_types.contains(&EVENT_SUMMARY.to_string()));
    }

    #[test]
    fn test_completeness_checker_missing_host() {
        let events = vec![
            make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
            make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
        ];

        let checker = EventCompletenessChecker::new().expect_hosts(vec!["linux-1", "macos-1"]);

        let result = checker.check(&events);
        assert!(!result.complete);
        assert!(result.missing_hosts.contains(&"macos-1".to_string()));
    }

    // ========================================================================
    // TimestampValidator Tests
    // ========================================================================

    #[test]
    fn test_timestamp_validator_valid() {
        let events = make_complete_event_stream();
        let validator = TimestampValidator::new();

        let issues = validator.validate(&events);
        assert!(issues.is_empty());
    }

    #[test]
    fn test_timestamp_validator_with_tolerance() {
        let validator = TimestampValidator::with_tolerance(100);
        // Even with zero-tolerance, our test events should have increasing timestamps
        // because they're created sequentially
        let events = make_complete_event_stream();
        assert!(validator.is_valid(&events));
    }

    // ========================================================================
    // SummaryAggregator Tests
    // ========================================================================

    #[test]
    fn test_summary_aggregator_extract() {
        let events = vec![
            make_event(EVENT_FENCE_STARTED, json!({"snapshotId": "snap-456"})),
            make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
            make_event(EVENT_HOST_EXITED, json!({"host": "macos-1", "code": 1})),
        ];

        let aggregator = SummaryAggregator::new();
        let summary = aggregator.extract_summary(&events);

        assert_eq!(summary.passed_hosts, vec!["linux-1"]);
        assert_eq!(summary.failed_hosts, vec!["macos-1"]);
        assert_eq!(summary.exit_codes.get("linux-1"), Some(&0));
        assert_eq!(summary.exit_codes.get("macos-1"), Some(&1));
        assert_eq!(summary.snapshot_id, Some("snap-456".to_string()));
        assert!(!summary.all_passed);
        assert_eq!(summary.total_hosts, 2);
    }

    #[test]
    fn test_summary_aggregator_all_passed() {
        let events = vec![
            make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
            make_event(EVENT_HOST_EXITED, json!({"host": "macos-1", "code": 0})),
        ];

        let aggregator = SummaryAggregator::new();
        let summary = aggregator.extract_summary(&events);

        assert!(summary.all_passed);
        assert!(summary.failed_hosts.is_empty());
    }

    #[test]
    fn test_summary_aggregator_validate_matching() {
        let events = vec![
            make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
            make_event(EVENT_HOST_EXITED, json!({"host": "macos-1", "code": 1})),
            make_event(
                EVENT_SUMMARY,
                json!({
                    "passed": ["linux-1"],
                    "failed": ["macos-1"]
                }),
            ),
        ];

        let aggregator = SummaryAggregator::new();
        let result = aggregator.validate_summary_event(&events);

        assert!(result.is_ok());
    }

    #[test]
    fn test_summary_aggregator_validate_mismatch() {
        let events = vec![
            make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
            make_event(EVENT_HOST_EXITED, json!({"host": "macos-1", "code": 1})),
            make_event(
                EVENT_SUMMARY,
                json!({
                    "passed": ["linux-1", "macos-1"],  // Wrong!
                    "failed": []
                }),
            ),
        ];

        let aggregator = SummaryAggregator::new();
        let result = aggregator.validate_summary_event(&events);

        assert!(result.is_err());
    }

    // ========================================================================
    // Convenience Function Tests
    // ========================================================================

    #[test]
    fn test_validate_event_stream_convenience() {
        let events = make_complete_event_stream();
        let result = validate_event_stream(&events);

        // Without expected hosts, this should still validate structure
        assert!(result.is_success(), "Errors: {:?}", result.errors);
    }

    #[test]
    fn test_validate_fleet_event_stream() {
        let events = make_complete_event_stream();
        let result = validate_fleet_event_stream(&events, vec!["linux-1", "macos-1"]);

        assert!(result.is_success(), "Errors: {:?}", result.errors);
    }

    #[test]
    fn test_is_valid_fleet_event_stream() {
        let valid_events = make_complete_event_stream();
        assert!(is_valid_fleet_event_stream(&valid_events));

        // Empty stream should fail
        let empty_events: Vec<CollectedEvent> = vec![];
        assert!(!is_valid_fleet_event_stream(&empty_events));
    }

    // ========================================================================
    // Edge Case Tests
    // ========================================================================

    #[test]
    fn test_empty_event_stream() {
        let events: Vec<CollectedEvent> = vec![];
        let config = EventStreamConfig::new();
        let validator = EventStreamValidator::new(config);

        let result = validator.validate(&events);
        // Empty stream should fail because required events are missing
        assert!(!result.is_success());
    }

    #[test]
    fn test_single_event_stream() {
        let events = vec![make_event(EVENT_SUMMARY, json!({}))];
        let config = EventStreamConfig::new()
            .with_require_fence_events(false)
            .with_expected_hosts(std::iter::empty::<String>());
        let validator = EventStreamValidator::new(config);

        let result = validator.validate(&events);
        assert!(result.is_success());
    }

    #[test]
    fn test_lenient_mode() {
        let events = vec![
            make_event(EVENT_FENCE_STARTED, json!({})),
            make_event(EVENT_FENCE_RESULT, json!({})),
            make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
            make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
            make_event(EVENT_SUMMARY, json!({"passed": ["linux-1"], "failed": []})),
        ];

        let config = EventStreamConfig::new()
            .with_expected_hosts(vec!["linux-1", "macos-1", "windows-1"])
            .with_allow_missing_hosts(true); // Lenient mode

        let validator = EventStreamValidator::new(config);
        let result = validator.validate(&events);

        // Should pass in lenient mode even though macos-1 and windows-1 are missing
        assert!(result.is_success(), "Errors: {:?}", result.errors);
    }

    #[test]
    fn test_host_log_after_exit_is_violation() {
        let events = vec![
            make_event(EVENT_FENCE_STARTED, json!({})),
            make_event(EVENT_FENCE_RESULT, json!({})),
            make_event(EVENT_HOST_STARTED, json!({"host": "linux-1"})),
            make_event(EVENT_HOST_EXITED, json!({"host": "linux-1", "code": 0})),
            make_event(
                EVENT_HOST_LOG,
                json!({"host": "linux-1", "output": "late log"}),
            ), // After exit!
            make_event(EVENT_SUMMARY, json!({"passed": ["linux-1"], "failed": []})),
        ];

        let config = EventStreamConfig::new().with_expected_hosts(vec!["linux-1"]);
        let validator = EventStreamValidator::new(config);

        let result = validator.validate(&events);
        assert!(!result.is_success());
        assert!(result.errors.iter().any(|e| matches!(
            e,
            ValidationError::OrderingViolation { event_type, .. } if event_type == EVENT_HOST_LOG
        )));
    }
}
