// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pattern-based event stream assertions for fleet E2E tests.
//!
//! The `FleetEventMatcher` allows defining expected event patterns and
//! verifying that collected events match those patterns.

use crate::event_collector::CollectedEvent;
use anyhow::Result;

/// Result of pattern matching.
#[derive(Debug, Clone)]
pub struct MatchResult {
    /// Whether all patterns matched.
    pub success: bool,
    /// Patterns that matched successfully.
    pub matched: Vec<String>,
    /// Patterns that failed to match.
    pub unmatched: Vec<String>,
    /// Detailed failure messages.
    pub failures: Vec<String>,
}

impl MatchResult {
    /// Create a successful match result.
    pub fn success() -> Self {
        Self {
            success: true,
            matched: Vec::new(),
            unmatched: Vec::new(),
            failures: Vec::new(),
        }
    }

    /// Create a failure match result.
    pub fn failure(message: impl Into<String>) -> Self {
        Self {
            success: false,
            matched: Vec::new(),
            unmatched: Vec::new(),
            failures: vec![message.into()],
        }
    }

    /// Add a matched pattern.
    pub fn add_matched(&mut self, pattern: impl Into<String>) {
        self.matched.push(pattern.into());
    }

    /// Add an unmatched pattern.
    pub fn add_unmatched(&mut self, pattern: impl Into<String>) {
        self.unmatched.push(pattern.into());
        self.success = false;
    }

    /// Add a failure message.
    pub fn add_failure(&mut self, message: impl Into<String>) {
        self.failures.push(message.into());
        self.success = false;
    }

    /// Check if the result is successful.
    pub fn is_success(&self) -> bool {
        self.success
    }
}

/// Pattern for matching events.
#[derive(Debug, Clone)]
pub enum EventPattern {
    /// Match a specific event type.
    Type(String),

    /// Match an event with a specific field value.
    Field {
        /// Event type to match.
        event_type: String,
        /// Field name.
        field: String,
        /// Expected value.
        value: serde_json::Value,
    },

    /// Match a sequence of patterns in order.
    Sequence(Vec<EventPattern>),

    /// Match any one of multiple patterns.
    OneOf(Vec<EventPattern>),

    /// Match the pattern for each host in the list.
    ForEachHost {
        /// List of host names.
        hosts: Vec<String>,
        /// Pattern to match for each host (should contain {host} placeholder).
        pattern: Box<EventPattern>,
    },

    /// Match a custom predicate.
    Custom {
        /// Description of the pattern.
        description: String,
        /// Predicate function.
        predicate: fn(&CollectedEvent) -> bool,
    },

    /// Match a specific number of events of a type.
    Count {
        /// Event type to count.
        event_type: String,
        /// Expected count.
        expected: usize,
    },

    /// Negation - pattern must NOT match.
    Not(Box<EventPattern>),
}

impl EventPattern {
    /// Create a type pattern.
    pub fn event_type(event_type: impl Into<String>) -> Self {
        EventPattern::Type(event_type.into())
    }

    /// Create a field pattern.
    pub fn field(
        event_type: impl Into<String>,
        field: impl Into<String>,
        value: impl Into<serde_json::Value>,
    ) -> Self {
        EventPattern::Field {
            event_type: event_type.into(),
            field: field.into(),
            value: value.into(),
        }
    }

    /// Create a sequence pattern.
    pub fn sequence(patterns: Vec<EventPattern>) -> Self {
        EventPattern::Sequence(patterns)
    }

    /// Create a one-of pattern.
    pub fn one_of(patterns: Vec<EventPattern>) -> Self {
        EventPattern::OneOf(patterns)
    }

    /// Create a for-each-host pattern.
    pub fn for_each_host(hosts: Vec<String>, pattern: EventPattern) -> Self {
        EventPattern::ForEachHost {
            hosts,
            pattern: Box::new(pattern),
        }
    }

    /// Create a custom predicate pattern.
    pub fn custom(description: impl Into<String>, predicate: fn(&CollectedEvent) -> bool) -> Self {
        EventPattern::Custom {
            description: description.into(),
            predicate,
        }
    }

    /// Create a count pattern.
    pub fn count(event_type: impl Into<String>, expected: usize) -> Self {
        EventPattern::Count {
            event_type: event_type.into(),
            expected,
        }
    }

    /// Create a negation pattern.
    #[allow(clippy::should_implement_trait)]
    pub fn not(pattern: EventPattern) -> Self {
        EventPattern::Not(Box::new(pattern))
    }

    /// Check if this pattern matches an event.
    fn matches_event(&self, event: &CollectedEvent) -> bool {
        match self {
            EventPattern::Type(t) => event.is_type(t),

            EventPattern::Field {
                event_type,
                field,
                value,
            } => event.is_type(event_type) && event.get(field).map(|v| v == value).unwrap_or(false),

            EventPattern::Custom { predicate, .. } => predicate(event),

            EventPattern::Not(inner) => !inner.matches_event(event),

            // These patterns need the full event list to match
            EventPattern::Sequence(_)
            | EventPattern::OneOf(_)
            | EventPattern::ForEachHost { .. }
            | EventPattern::Count { .. } => false,
        }
    }

    /// Get a description of this pattern.
    fn description(&self) -> String {
        match self {
            EventPattern::Type(t) => format!("event type '{}'", t),
            EventPattern::Field {
                event_type,
                field,
                value,
            } => format!("event '{}' with {}={}", event_type, field, value),
            EventPattern::Sequence(patterns) => {
                let descs: Vec<_> = patterns.iter().map(|p| p.description()).collect();
                format!("sequence [{}]", descs.join(", "))
            }
            EventPattern::OneOf(patterns) => {
                let descs: Vec<_> = patterns.iter().map(|p| p.description()).collect();
                format!("one of [{}]", descs.join(", "))
            }
            EventPattern::ForEachHost { hosts, pattern } => {
                format!(
                    "{} for each of [{}]",
                    pattern.description(),
                    hosts.join(", ")
                )
            }
            EventPattern::Custom { description, .. } => description.clone(),
            EventPattern::Count {
                event_type,
                expected,
            } => {
                format!("{} events of type '{}'", expected, event_type)
            }
            EventPattern::Not(inner) => format!("NOT {}", inner.description()),
        }
    }
}

/// Matcher for verifying event streams against patterns.
#[derive(Debug, Clone)]
pub struct FleetEventMatcher {
    /// Patterns to match against.
    patterns: Vec<EventPattern>,
}

impl FleetEventMatcher {
    /// Create a new matcher.
    pub fn new() -> Self {
        Self {
            patterns: Vec::new(),
        }
    }

    /// Add a pattern to match.
    pub fn expect(mut self, pattern: EventPattern) -> Self {
        self.patterns.push(pattern);
        self
    }

    /// Expect a specific event type.
    pub fn expect_type(self, event_type: impl Into<String>) -> Self {
        self.expect(EventPattern::event_type(event_type))
    }

    /// Expect a sequence of events.
    pub fn expect_sequence(self, patterns: Vec<EventPattern>) -> Self {
        self.expect(EventPattern::sequence(patterns))
    }

    /// Verify that events match all patterns.
    pub fn verify(&self, events: &[CollectedEvent]) -> Result<MatchResult> {
        let mut result = MatchResult::success();

        for pattern in &self.patterns {
            match pattern {
                EventPattern::Type(t) => {
                    if events.iter().any(|e| e.is_type(t)) {
                        result.add_matched(pattern.description());
                    } else {
                        result.add_unmatched(pattern.description());
                        result.add_failure(format!("No event matching type '{}' found", t));
                    }
                }

                EventPattern::Field {
                    event_type,
                    field,
                    value,
                } => {
                    let found = events.iter().any(|e| {
                        e.is_type(event_type) && e.get(field).map(|v| v == value).unwrap_or(false)
                    });
                    if found {
                        result.add_matched(pattern.description());
                    } else {
                        result.add_unmatched(pattern.description());
                        result.add_failure(format!(
                            "No event '{}' with {}={} found",
                            event_type, field, value
                        ));
                    }
                }

                EventPattern::Sequence(seq_patterns) => {
                    let mut event_idx = 0;
                    let mut all_matched = true;

                    for seq_pattern in seq_patterns {
                        let mut found = false;
                        while event_idx < events.len() {
                            if seq_pattern.matches_event(&events[event_idx]) {
                                found = true;
                                event_idx += 1;
                                break;
                            }
                            event_idx += 1;
                        }
                        if !found {
                            all_matched = false;
                            result.add_failure(format!(
                                "Sequence broken: {} not found in order",
                                seq_pattern.description()
                            ));
                            break;
                        }
                    }

                    if all_matched {
                        result.add_matched(pattern.description());
                    } else {
                        result.add_unmatched(pattern.description());
                    }
                }

                EventPattern::OneOf(options) => {
                    let found =
                        options.iter().any(|opt| events.iter().any(|e| opt.matches_event(e)));
                    if found {
                        result.add_matched(pattern.description());
                    } else {
                        result.add_unmatched(pattern.description());
                        result.add_failure(format!("None of {} matched", pattern.description()));
                    }
                }

                EventPattern::ForEachHost {
                    hosts,
                    pattern: inner,
                } => {
                    let mut all_matched = true;
                    for host in hosts {
                        // For field patterns, check if any event matches with this host
                        let found = match inner.as_ref() {
                            EventPattern::Type(t) => events
                                .iter()
                                .any(|e| e.is_type(t) && e.get_str("host") == Some(host.as_str())),
                            EventPattern::Field {
                                event_type,
                                field,
                                value,
                            } => events.iter().any(|e| {
                                e.is_type(event_type)
                                    && e.get_str("host") == Some(host.as_str())
                                    && e.get(field).map(|v| v == value).unwrap_or(false)
                            }),
                            _ => inner.matches_event(
                                &events
                                    .iter()
                                    .find(|e| e.get_str("host") == Some(host.as_str()))
                                    .cloned()
                                    .unwrap_or_else(|| {
                                        CollectedEvent::new("", serde_json::json!({}))
                                    }),
                            ),
                        };

                        if !found {
                            all_matched = false;
                            result.add_failure(format!(
                                "{} not found for host '{}'",
                                inner.description(),
                                host
                            ));
                        }
                    }

                    if all_matched {
                        result.add_matched(pattern.description());
                    } else {
                        result.add_unmatched(pattern.description());
                    }
                }

                EventPattern::Count {
                    event_type,
                    expected,
                } => {
                    let count = events.iter().filter(|e| e.is_type(event_type)).count();
                    if count == *expected {
                        result.add_matched(pattern.description());
                    } else {
                        result.add_unmatched(pattern.description());
                        result.add_failure(format!(
                            "Expected {} events of type '{}', found {}",
                            expected, event_type, count
                        ));
                    }
                }

                EventPattern::Not(inner) => {
                    let found = events.iter().any(|e| inner.matches_event(e));
                    if !found {
                        result.add_matched(pattern.description());
                    } else {
                        result.add_unmatched(pattern.description());
                        result.add_failure(format!(
                            "Unexpected event matching {}",
                            inner.description()
                        ));
                    }
                }

                EventPattern::Custom {
                    description,
                    predicate,
                } => {
                    if events.iter().any(predicate) {
                        result.add_matched(description.clone());
                    } else {
                        result.add_unmatched(description.clone());
                        result.add_failure(format!("Custom pattern '{}' not matched", description));
                    }
                }
            }
        }

        Ok(result)
    }

    /// Assert that events match all patterns, panicking on failure.
    pub fn assert_matches(&self, events: &[CollectedEvent]) {
        let result = self.verify(events).expect("Verification failed");
        if !result.is_success() {
            let event_summary: Vec<_> =
                events.iter().map(|e| format!("  - {} ({})", e.event_type, e.payload)).collect();

            panic!(
                "Event matching failed!\n\nFailures:\n{}\n\nMatched:\n{}\n\nUnmatched:\n{}\n\nEvents received:\n{}",
                result.failures.join("\n"),
                result.matched.join("\n"),
                result.unmatched.join("\n"),
                event_summary.join("\n")
            );
        }
    }
}

impl Default for FleetEventMatcher {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_event(event_type: &str, payload: serde_json::Value) -> CollectedEvent {
        CollectedEvent::new(event_type, payload)
    }

    #[test]
    fn test_type_pattern() {
        let events = vec![
            make_event("host.started", serde_json::json!({"host": "linux-1"})),
            make_event("host.output", serde_json::json!({"host": "linux-1"})),
        ];

        let matcher =
            FleetEventMatcher::new().expect_type("host.started").expect_type("host.output");

        let result = matcher.verify(&events).unwrap();
        assert!(result.is_success());
    }

    #[test]
    fn test_type_pattern_failure() {
        let events = vec![make_event("host.started", serde_json::json!({}))];

        let matcher = FleetEventMatcher::new().expect_type("host.finished");

        let result = matcher.verify(&events).unwrap();
        assert!(!result.is_success());
    }

    #[test]
    fn test_field_pattern() {
        let events = vec![make_event(
            "host.exited",
            serde_json::json!({"host": "linux-1", "code": 0}),
        )];

        let matcher =
            FleetEventMatcher::new().expect(EventPattern::field("host.exited", "code", 0));

        let result = matcher.verify(&events).unwrap();
        assert!(result.is_success());
    }

    #[test]
    fn test_sequence_pattern() {
        let events = vec![
            make_event("start", serde_json::json!({})),
            make_event("progress", serde_json::json!({})),
            make_event("finish", serde_json::json!({})),
        ];

        let matcher = FleetEventMatcher::new().expect_sequence(vec![
            EventPattern::event_type("start"),
            EventPattern::event_type("finish"),
        ]);

        let result = matcher.verify(&events).unwrap();
        assert!(result.is_success());
    }

    #[test]
    fn test_count_pattern() {
        let events = vec![
            make_event("host.started", serde_json::json!({"host": "linux-1"})),
            make_event("host.started", serde_json::json!({"host": "macos-1"})),
        ];

        let matcher = FleetEventMatcher::new().expect(EventPattern::count("host.started", 2));

        let result = matcher.verify(&events).unwrap();
        assert!(result.is_success());
    }

    #[test]
    fn test_for_each_host_pattern() {
        let events = vec![
            make_event("host.started", serde_json::json!({"host": "linux-1"})),
            make_event("host.started", serde_json::json!({"host": "macos-1"})),
        ];

        let matcher = FleetEventMatcher::new().expect(EventPattern::for_each_host(
            vec!["linux-1".to_string(), "macos-1".to_string()],
            EventPattern::event_type("host.started"),
        ));

        let result = matcher.verify(&events).unwrap();
        assert!(result.is_success());
    }
}
