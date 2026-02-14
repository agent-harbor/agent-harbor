// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Event collection and verification for long-horizon E2E tests.
//!
//! This module provides utilities for:
//! - Collecting events during task execution
//! - Verifying that collected events match expected patterns
//! - Generating test reports from event sequences
//!
//! # Event Types
//!
//! The test infrastructure captures various event types:
//! - Session lifecycle events (started, completed)
//! - Strategy selection events
//! - Tool usage events
//! - Loop iteration events
//! - Supervisor decision events
//!
//! # Verification
//!
//! Events are verified against expected event sequences defined in the
//! coordinated scenario files. The matcher supports:
//! - Exact matches on event type
//! - Partial matches on event properties
//! - Sequence ordering verification

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::scenario::ExpectedEvent;
use crate::{Result, TestError};

/// A test event captured during task execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestEvent {
    /// Event type identifier.
    pub event_type: String,

    /// Timestamp when the event was captured.
    #[serde(skip)]
    pub timestamp: Option<Instant>,

    /// Relative time from test start in milliseconds.
    pub relative_time_ms: u64,

    /// Event-specific properties.
    pub properties: HashMap<String, serde_json::Value>,
}

impl TestEvent {
    /// Create a new test event with the given type.
    pub fn new(event_type: impl Into<String>) -> Self {
        Self {
            event_type: event_type.into(),
            timestamp: Some(Instant::now()),
            relative_time_ms: 0,
            properties: HashMap::new(),
        }
    }

    /// Add a property to the event.
    pub fn with_property(
        mut self,
        key: impl Into<String>,
        value: impl Into<serde_json::Value>,
    ) -> Self {
        self.properties.insert(key.into(), value.into());
        self
    }

    /// Set the relative time from test start.
    pub fn with_relative_time(mut self, ms: u64) -> Self {
        self.relative_time_ms = ms;
        self
    }

    /// Create a session_started event.
    pub fn session_started(role: impl Into<String>) -> Self {
        Self::new("session_started").with_property("role", role.into())
    }

    /// Create a session_completed event.
    pub fn session_completed(role: impl Into<String>) -> Self {
        Self::new("session_completed").with_property("role", role.into())
    }

    /// Create a strategy_selected event.
    pub fn strategy_selected(strategy: impl Into<String>) -> Self {
        Self::new("strategy_selected").with_property("strategy", strategy.into())
    }

    /// Create a tool_use event.
    pub fn tool_use(name: impl Into<String>) -> Self {
        Self::new("tool_use").with_property("name", name.into())
    }

    /// Create a decision event (from supervisor).
    pub fn decision(value: impl Into<String>) -> Self {
        Self::new("decision").with_property("value", value.into())
    }

    /// Create a loop_iteration event.
    pub fn loop_iteration(iteration: u32) -> Self {
        Self::new("loop_iteration").with_property("iteration", iteration)
    }
}

/// Collector for test events.
///
/// Accumulates events during test execution and provides methods for
/// querying and verifying the collected sequence.
#[derive(Debug, Default)]
pub struct EventCollector {
    /// Collected events in chronological order.
    events: Vec<TestEvent>,

    /// Start time of the test for relative timestamps.
    start_time: Option<Instant>,
}

impl EventCollector {
    /// Create a new event collector.
    pub fn new() -> Self {
        Self {
            events: Vec::new(),
            start_time: Some(Instant::now()),
        }
    }

    /// Record an event.
    pub fn record(&mut self, mut event: TestEvent) {
        // Set relative time from test start
        if let Some(start) = self.start_time {
            event.relative_time_ms = start.elapsed().as_millis() as u64;
        }
        self.events.push(event);
    }

    /// Get all recorded events.
    pub fn events(&self) -> &[TestEvent] {
        &self.events
    }

    /// Get events of a specific type.
    pub fn events_of_type(&self, event_type: &str) -> Vec<&TestEvent> {
        self.events.iter().filter(|e| e.event_type == event_type).collect()
    }

    /// Get the total number of events.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Check if no events have been recorded.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Clear all recorded events.
    pub fn clear(&mut self) {
        self.events.clear();
        self.start_time = Some(Instant::now());
    }

    /// Get test duration from first to last event.
    pub fn duration(&self) -> Duration {
        if self.events.is_empty() {
            return Duration::ZERO;
        }

        Duration::from_millis(
            self.events.last().unwrap().relative_time_ms
                - self.events.first().unwrap().relative_time_ms,
        )
    }
}

/// Matcher for verifying events against expected patterns.
pub struct EventMatcher<'a> {
    /// Expected events to match against.
    expected: &'a [ExpectedEvent],

    /// Options for matching behavior.
    options: MatchOptions,
}

/// Options controlling event matching behavior.
#[derive(Debug, Clone, Default)]
pub struct MatchOptions {
    /// Whether to require events in exact order.
    pub strict_order: bool,

    /// Whether to allow extra events not in expected list.
    pub allow_extra_events: bool,

    /// Whether to allow missing events from expected list.
    pub allow_missing_events: bool,
}

impl MatchOptions {
    /// Create strict matching options (exact order, no extra, no missing).
    pub fn strict() -> Self {
        Self {
            strict_order: true,
            allow_extra_events: false,
            allow_missing_events: false,
        }
    }

    /// Create lenient matching options (any order, allow extra).
    pub fn lenient() -> Self {
        Self {
            strict_order: false,
            allow_extra_events: true,
            allow_missing_events: false,
        }
    }
}

impl<'a> EventMatcher<'a> {
    /// Create a new event matcher with the given expected events.
    pub fn new(expected: &'a [ExpectedEvent]) -> Self {
        Self {
            expected,
            options: MatchOptions::default(),
        }
    }

    /// Create a matcher with custom options.
    pub fn with_options(expected: &'a [ExpectedEvent], options: MatchOptions) -> Self {
        Self { expected, options }
    }

    /// Verify that the actual events match the expected pattern.
    pub fn verify(&self, actual: &[TestEvent]) -> Result<MatchResult> {
        let mut result = MatchResult::default();

        if self.options.strict_order {
            self.verify_ordered(actual, &mut result)?;
        } else {
            self.verify_unordered(actual, &mut result)?;
        }

        if !result.is_success() {
            return Err(TestError::EventVerification {
                message: result.summary(),
            });
        }

        Ok(result)
    }

    /// Verify with strict ordering.
    fn verify_ordered(&self, actual: &[TestEvent], result: &mut MatchResult) -> Result<()> {
        let mut actual_idx = 0;

        for expected in self.expected {
            let mut found = false;

            while actual_idx < actual.len() {
                if self.matches_event(&actual[actual_idx], expected) {
                    result.matched.push(actual_idx);
                    found = true;
                    actual_idx += 1;
                    break;
                }
                actual_idx += 1;
            }

            if !found && !self.options.allow_missing_events {
                result.missing.push(expected.description());
            }
        }

        // Check for extra events
        if !self.options.allow_extra_events && result.matched.len() < actual.len() {
            for (idx, event) in actual.iter().enumerate() {
                if !result.matched.contains(&idx) {
                    result.extra.push(event.event_type.clone());
                }
            }
        }

        Ok(())
    }

    /// Verify without strict ordering.
    fn verify_unordered(&self, actual: &[TestEvent], result: &mut MatchResult) -> Result<()> {
        let mut matched_indices = Vec::new();

        for expected in self.expected {
            let mut found = false;

            for (idx, event) in actual.iter().enumerate() {
                if matched_indices.contains(&idx) {
                    continue;
                }

                if self.matches_event(event, expected) {
                    matched_indices.push(idx);
                    result.matched.push(idx);
                    found = true;
                    break;
                }
            }

            if !found && !self.options.allow_missing_events {
                result.missing.push(expected.description());
            }
        }

        // Check for extra events
        if !self.options.allow_extra_events {
            for (idx, event) in actual.iter().enumerate() {
                if !matched_indices.contains(&idx) {
                    result.extra.push(event.event_type.clone());
                }
            }
        }

        Ok(())
    }

    /// Check if an actual event matches an expected event.
    fn matches_event(&self, actual: &TestEvent, expected: &ExpectedEvent) -> bool {
        match expected {
            ExpectedEvent::SessionStarted { role } => {
                actual.event_type == "session_started"
                    && actual
                        .properties
                        .get("role")
                        .map(|v| v.as_str() == Some(role))
                        .unwrap_or(false)
            }
            ExpectedEvent::SessionCompleted { role } => {
                actual.event_type == "session_completed"
                    && actual
                        .properties
                        .get("role")
                        .map(|v| v.as_str() == Some(role))
                        .unwrap_or(false)
            }
            ExpectedEvent::StrategySelected { strategy } => {
                actual.event_type == "strategy_selected"
                    && actual
                        .properties
                        .get("strategy")
                        .map(|v| v.as_str() == Some(strategy))
                        .unwrap_or(false)
            }
            ExpectedEvent::ToolUse { name } => {
                actual.event_type == "tool_use"
                    && actual
                        .properties
                        .get("name")
                        .map(|v| v.as_str() == Some(name))
                        .unwrap_or(false)
            }
            ExpectedEvent::ReviewersSelected { count } => {
                actual.event_type == "reviewers_selected"
                    && actual
                        .properties
                        .get("count")
                        .and_then(|v| v.as_u64())
                        .map(|v| v == *count as u64)
                        .unwrap_or(false)
            }
            ExpectedEvent::Decision { value } => {
                actual.event_type == "decision"
                    && actual
                        .properties
                        .get("value")
                        .map(|v| v.as_str() == Some(value))
                        .unwrap_or(false)
            }
            ExpectedEvent::Custom {
                event_type,
                properties,
            } => {
                if actual.event_type != *event_type {
                    return false;
                }
                // Check all expected properties match
                for (key, expected_value) in properties {
                    if let Some(actual_value) = actual.properties.get(key) {
                        if actual_value != expected_value {
                            return false;
                        }
                    } else {
                        return false;
                    }
                }
                true
            }
        }
    }
}

/// Result of event matching verification.
#[derive(Debug, Default)]
pub struct MatchResult {
    /// Indices of actual events that matched expected events.
    pub matched: Vec<usize>,

    /// Descriptions of expected events that were not found.
    pub missing: Vec<String>,

    /// Types of actual events that were not expected.
    pub extra: Vec<String>,
}

impl MatchResult {
    /// Check if all expected events were matched with no extras.
    pub fn is_success(&self) -> bool {
        self.missing.is_empty() && self.extra.is_empty()
    }

    /// Generate a summary of match results.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();

        if !self.missing.is_empty() {
            parts.push(format!("Missing events: {:?}", self.missing));
        }

        if !self.extra.is_empty() {
            parts.push(format!("Extra events: {:?}", self.extra));
        }

        if parts.is_empty() {
            "All events matched".to_string()
        } else {
            parts.join("; ")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies TestEvent construction and property setting.
    #[test]
    fn test_event_construction() {
        let event = TestEvent::session_started("startup_agent");

        assert_eq!(event.event_type, "session_started");
        assert_eq!(
            event.properties.get("role").and_then(|v| v.as_str()),
            Some("startup_agent")
        );
    }

    /// Verifies EventCollector records and retrieves events.
    #[test]
    fn test_event_collector() {
        let mut collector = EventCollector::new();

        collector.record(TestEvent::session_started("startup"));
        collector.record(TestEvent::strategy_selected("ONE_OFF"));
        collector.record(TestEvent::session_completed("startup"));

        assert_eq!(collector.len(), 3);
        assert_eq!(collector.events_of_type("session_started").len(), 1);
        assert_eq!(collector.events_of_type("strategy_selected").len(), 1);
    }

    /// Verifies EventMatcher matches events correctly.
    #[test]
    fn test_event_matcher_simple() {
        let expected = vec![
            ExpectedEvent::SessionStarted {
                role: "startup".to_string(),
            },
            ExpectedEvent::StrategySelected {
                strategy: "ONE_OFF".to_string(),
            },
        ];

        let actual = vec![
            TestEvent::session_started("startup"),
            TestEvent::strategy_selected("ONE_OFF"),
        ];

        let matcher = EventMatcher::with_options(&expected, MatchOptions::strict());
        let result = matcher.verify(&actual).expect("should match");

        assert!(result.is_success());
        assert_eq!(result.matched.len(), 2);
    }

    /// Verifies EventMatcher detects missing events.
    #[test]
    fn test_event_matcher_missing() {
        let expected = vec![
            ExpectedEvent::SessionStarted {
                role: "startup".to_string(),
            },
            ExpectedEvent::StrategySelected {
                strategy: "ONE_OFF".to_string(),
            },
        ];

        let actual = vec![TestEvent::session_started("startup")];

        let matcher = EventMatcher::with_options(&expected, MatchOptions::strict());
        let result = matcher.verify(&actual);

        assert!(result.is_err());
    }

    /// Verifies EventMatcher handles lenient matching.
    #[test]
    fn test_event_matcher_lenient() {
        let expected = vec![ExpectedEvent::SessionStarted {
            role: "startup".to_string(),
        }];

        let actual = vec![
            TestEvent::session_started("startup"),
            TestEvent::tool_use("write_file"), // Extra event
        ];

        let matcher = EventMatcher::with_options(&expected, MatchOptions::lenient());
        let result = matcher.verify(&actual).expect("should match with lenient");

        assert!(result.is_success());
    }

    /// Verifies MatchResult summary generation.
    #[test]
    fn test_match_result_summary() {
        let mut result = MatchResult::default();
        assert_eq!(result.summary(), "All events matched");

        result.missing.push("session_started".to_string());
        assert!(result.summary().contains("Missing"));

        result.extra.push("unexpected_event".to_string());
        assert!(result.summary().contains("Extra"));
    }
}
