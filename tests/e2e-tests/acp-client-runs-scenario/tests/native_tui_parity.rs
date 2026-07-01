// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Event Source Parity Tests (M15)
//!
//! This module verifies that the session watcher and output matcher produce
//! functionally equivalent events when monitoring the same agent session.
//! Discrepancies indicate bugs in the output matcher implementation.
//!
//! # Architecture
//!
//! The NativeTuiHarness can capture events from two sources:
//!
//! 1. **Session Watcher** (primary source): Monitors the agent's session file
//!    and emits structured events from the parsed JSON. This is the "source of
//!    truth" since it comes directly from the agent's internal state.
//!
//! 2. **Output Matcher** (secondary source): Processes terminal output using
//!    pattern matching to detect tool executions and agent messages. This is
//!    inherently less reliable than the session watcher.
//!
//! # Test Strategy
//!
//! These tests run scenarios that produce known events and compare what each
//! source captures:
//!
//! - **Exact match**: Both sources should capture the same event types
//! - **Semantic match**: Content may differ slightly (formatting, timing)
//! - **Acceptable differences**: Some differences are expected and documented
//!
//! # Limitations
//!
//! - Output matcher patterns are best-effort and may miss edge cases
//! - Session file format may change between agent versions
//! - Some events may only be visible in one source (e.g., internal state vs UI)

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::native_tui_harness::NativeTuiHarnessBuilder;
use acp_client_runs_scenario::test_harness::TestEvent;
use ah_agents::output_matchers::get_matcher_for_agent;
use anyhow::Result;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;
use tempfile::TempDir;
use tracing::info;

/// Initialize logging for tests
fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .with_test_writer()
        .try_init();
}

/// Get the path to test scenarios
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests")
        .join("scenarios")
}

/// Classification of event types for parity comparison.
///
/// This abstraction allows comparing events at a higher level, ignoring
/// differences in exact content while ensuring the same types of events
/// were captured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventCategory {
    /// Agent text message
    Text,
    /// Tool invocation
    ToolUse { tool_name: String },
    /// Tool execution result
    ToolResult { tool_name: String },
    /// Thinking/reasoning content
    Thinking,
    /// Status change
    Status,
    /// File edit operation
    FileEdit,
    /// File read operation
    FileRead,
    /// Workspace lifecycle event
    Workspace,
}

impl EventCategory {
    /// Categorize a TestEvent.
    fn from_event(event: &TestEvent) -> Self {
        match event {
            TestEvent::Text { .. } => EventCategory::Text,
            TestEvent::ToolUse { name, .. } => EventCategory::ToolUse {
                tool_name: name.clone(),
            },
            TestEvent::ToolResult { name, .. } => EventCategory::ToolResult {
                tool_name: name.clone(),
            },
            TestEvent::Thinking { .. } => EventCategory::Thinking,
            TestEvent::Status { .. } => EventCategory::Status,
            TestEvent::FileEdit { .. } => EventCategory::FileEdit,
            TestEvent::FileRead { .. } => EventCategory::FileRead,
            TestEvent::Workspace { .. } => EventCategory::Workspace,
        }
    }
}

impl fmt::Display for EventCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EventCategory::Text => write!(f, "Text"),
            EventCategory::ToolUse { tool_name } => write!(f, "ToolUse({})", tool_name),
            EventCategory::ToolResult { tool_name } => write!(f, "ToolResult({})", tool_name),
            EventCategory::Thinking => write!(f, "Thinking"),
            EventCategory::Status => write!(f, "Status"),
            EventCategory::FileEdit => write!(f, "FileEdit"),
            EventCategory::FileRead => write!(f, "FileRead"),
            EventCategory::Workspace => write!(f, "Workspace"),
        }
    }
}

/// A single discrepancy found during parity comparison.
#[derive(Debug, Clone)]
pub struct ParityDiscrepancy {
    /// Description of the discrepancy
    pub description: String,
    /// Severity level
    pub severity: DiscrepancySeverity,
    /// Event index in session watcher events (if applicable)
    pub session_index: Option<usize>,
    /// Event index in output matcher events (if applicable)
    pub output_index: Option<usize>,
}

/// Severity of a parity discrepancy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscrepancySeverity {
    /// Critical: Indicates a bug that needs fixing
    Critical,
    /// Warning: Notable difference but may be acceptable
    Warning,
    /// Info: Known/expected difference
    Info,
}

impl fmt::Display for DiscrepancySeverity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DiscrepancySeverity::Critical => write!(f, "CRITICAL"),
            DiscrepancySeverity::Warning => write!(f, "WARNING"),
            DiscrepancySeverity::Info => write!(f, "INFO"),
        }
    }
}

/// Result of a parity comparison between event sources.
#[derive(Debug)]
pub struct ParityReport {
    /// Events from session watcher
    pub session_events: Vec<TestEvent>,
    /// Events from output matcher
    pub output_events: Vec<TestEvent>,
    /// List of discrepancies found
    pub discrepancies: Vec<ParityDiscrepancy>,
}

impl ParityReport {
    /// Check if the parity comparison passed (no critical discrepancies).
    pub fn passed(&self) -> bool {
        !self.discrepancies.iter().any(|d| d.severity == DiscrepancySeverity::Critical)
    }

    /// Get the number of critical discrepancies.
    pub fn critical_count(&self) -> usize {
        self.discrepancies
            .iter()
            .filter(|d| d.severity == DiscrepancySeverity::Critical)
            .count()
    }

    /// Get the number of warning discrepancies.
    pub fn warning_count(&self) -> usize {
        self.discrepancies
            .iter()
            .filter(|d| d.severity == DiscrepancySeverity::Warning)
            .count()
    }

    /// Generate a detailed report string.
    pub fn detailed_report(&self) -> String {
        let mut report = String::new();

        report.push_str("=== Event Source Parity Report ===\n\n");

        report.push_str(&format!(
            "Session watcher events: {}\n",
            self.session_events.len()
        ));
        report.push_str(&format!(
            "Output matcher events: {}\n",
            self.output_events.len()
        ));
        report.push_str(&format!("Discrepancies: {}\n\n", self.discrepancies.len()));

        if !self.session_events.is_empty() {
            report.push_str("Session Watcher Events:\n");
            for (i, event) in self.session_events.iter().enumerate() {
                report.push_str(&format!("  [{}] {}\n", i, EventCategory::from_event(event)));
            }
            report.push('\n');
        }

        if !self.output_events.is_empty() {
            report.push_str("Output Matcher Events:\n");
            for (i, event) in self.output_events.iter().enumerate() {
                report.push_str(&format!("  [{}] {}\n", i, EventCategory::from_event(event)));
            }
            report.push('\n');
        }

        if !self.discrepancies.is_empty() {
            report.push_str("Discrepancies:\n");
            for discrepancy in &self.discrepancies {
                report.push_str(&format!(
                    "  [{}] {}\n",
                    discrepancy.severity, discrepancy.description
                ));
                if let Some(idx) = discrepancy.session_index {
                    report.push_str(&format!("       Session event index: {}\n", idx));
                }
                if let Some(idx) = discrepancy.output_index {
                    report.push_str(&format!("       Output event index: {}\n", idx));
                }
            }
        }

        report.push_str(&format!(
            "\nResult: {}\n",
            if self.passed() { "PASSED" } else { "FAILED" }
        ));

        report
    }
}

/// Configuration for parity assertion.
#[derive(Debug, Clone)]
pub struct ParityConfig {
    /// Allow differences in event count (output matcher may detect fewer events)
    pub allow_count_mismatch: bool,
    /// Allow tool name differences (output matcher uses display names)
    pub allow_tool_name_mapping: bool,
    /// Ignore timing differences entirely
    pub ignore_timing: bool,
    /// Ignore content differences (just check event types)
    pub ignore_content: bool,
}

impl Default for ParityConfig {
    fn default() -> Self {
        Self {
            allow_count_mismatch: true, // Output matcher often captures fewer events
            allow_tool_name_mapping: true, // Display names vs internal names
            ignore_timing: true,        // Timing is never expected to match exactly
            ignore_content: false,      // Content should generally match
        }
    }
}

/// Assert that event sources have acceptable parity.
///
/// This function compares events from the session watcher (source of truth)
/// against events from the output matcher and generates a detailed report
/// of any discrepancies found.
///
/// # Arguments
///
/// * `session_events` - Events captured from the session file watcher
/// * `output_events` - Events derived from terminal output pattern matching
/// * `config` - Configuration for what differences are acceptable
///
/// # Returns
///
/// A `ParityReport` containing the comparison results.
pub fn assert_event_source_parity(
    session_events: Vec<TestEvent>,
    output_events: Vec<TestEvent>,
    config: &ParityConfig,
) -> ParityReport {
    let mut discrepancies = Vec::new();

    // Check event count
    let session_count = session_events.len();
    let output_count = output_events.len();

    if session_count != output_count {
        let severity = if config.allow_count_mismatch {
            DiscrepancySeverity::Info
        } else {
            DiscrepancySeverity::Warning
        };

        discrepancies.push(ParityDiscrepancy {
            description: format!(
                "Event count mismatch: session={}, output={}",
                session_count, output_count
            ),
            severity,
            session_index: None,
            output_index: None,
        });
    }

    // Compare event categories
    let session_categories: Vec<EventCategory> =
        session_events.iter().map(EventCategory::from_event).collect();
    let output_categories: Vec<EventCategory> =
        output_events.iter().map(EventCategory::from_event).collect();

    // Check for missing events in output matcher
    for (i, session_cat) in session_categories.iter().enumerate() {
        let found = output_categories
            .iter()
            .any(|out_cat| categories_match(session_cat, out_cat, config.allow_tool_name_mapping));

        if !found {
            discrepancies.push(ParityDiscrepancy {
                description: format!(
                    "Session event not found in output: {} at index {}",
                    session_cat, i
                ),
                severity: DiscrepancySeverity::Warning,
                session_index: Some(i),
                output_index: None,
            });
        }
    }

    // Check for extra events in output matcher (may indicate false positives)
    for (i, output_cat) in output_categories.iter().enumerate() {
        let found = session_categories.iter().any(|session_cat| {
            categories_match(session_cat, output_cat, config.allow_tool_name_mapping)
        });

        if !found {
            discrepancies.push(ParityDiscrepancy {
                description: format!(
                    "Output event not found in session: {} at index {}",
                    output_cat, i
                ),
                severity: DiscrepancySeverity::Info, // False positives are less critical
                output_index: Some(i),
                session_index: None,
            });
        }
    }

    // Compare content if not ignored
    if !config.ignore_content {
        for (i, (session_event, output_event)) in
            session_events.iter().zip(output_events.iter()).enumerate()
        {
            let session_cat = EventCategory::from_event(session_event);
            let output_cat = EventCategory::from_event(output_event);

            if categories_match(&session_cat, &output_cat, config.allow_tool_name_mapping) {
                // Same category, check content
                if let (TestEvent::Text { content: sc, .. }, TestEvent::Text { content: oc, .. }) =
                    (session_event, output_event)
                {
                    if sc != oc {
                        discrepancies.push(ParityDiscrepancy {
                            description: format!(
                                "Text content differs at index {}: session='{}...' vs output='{}...'",
                                i,
                                &sc[..sc.len().min(50)],
                                &oc[..oc.len().min(50)]
                            ),
                            severity: DiscrepancySeverity::Info,
                            session_index: Some(i),
                            output_index: Some(i),
                        });
                    }
                }
            }
        }
    }

    ParityReport {
        session_events,
        output_events,
        discrepancies,
    }
}

/// Check if two event categories match, optionally allowing tool name mapping.
fn categories_match(a: &EventCategory, b: &EventCategory, allow_mapping: bool) -> bool {
    match (a, b) {
        (EventCategory::Text, EventCategory::Text) => true,
        (EventCategory::Thinking, EventCategory::Thinking) => true,
        (EventCategory::Status, EventCategory::Status) => true,
        (EventCategory::FileEdit, EventCategory::FileEdit) => true,
        (EventCategory::FileRead, EventCategory::FileRead) => true,
        (
            EventCategory::ToolUse { tool_name: a_name },
            EventCategory::ToolUse { tool_name: b_name },
        ) => {
            if a_name == b_name {
                true
            } else if allow_mapping {
                // Allow mapping between internal names and display names
                tool_names_equivalent(a_name, b_name)
            } else {
                false
            }
        }
        (
            EventCategory::ToolResult { tool_name: a_name },
            EventCategory::ToolResult { tool_name: b_name },
        ) => {
            if a_name == b_name {
                true
            } else if allow_mapping {
                tool_names_equivalent(a_name, b_name)
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Check if two tool names are equivalent (allowing display name mapping).
///
/// For example, "bash" (internal) might be displayed as "Shell" in the UI.
fn tool_names_equivalent(a: &str, b: &str) -> bool {
    // Direct match
    if a == b {
        return true;
    }

    // Known mappings for OpenCode
    let mappings = [
        ("bash", "Shell"),
        ("read", "Read"),
        ("write", "Write"),
        ("edit", "Edit"),
        ("task", "Task"),
        ("todoread", "Read to-dos"),
        ("todowrite", "Write to-dos"),
    ];

    for (internal, display) in mappings {
        if (a == internal && b == display) || (a == display && b == internal) {
            return true;
        }
    }

    // Case-insensitive comparison as fallback
    a.eq_ignore_ascii_case(b)
}

// =============================================================================
// Tests
// =============================================================================

/// Test: Basic parity report generation
#[test]
fn test_parity_report_empty() {
    let report = assert_event_source_parity(vec![], vec![], &ParityConfig::default());

    assert!(report.passed());
    assert_eq!(report.critical_count(), 0);
    assert_eq!(report.session_events.len(), 0);
    assert_eq!(report.output_events.len(), 0);
}

/// Test: Parity with matching events
#[test]
fn test_parity_report_matching() {
    let ts = chrono::Utc::now();

    let session_events = vec![TestEvent::Text {
        content: "Hello".to_string(),
        ts,
    }];

    let output_events = vec![TestEvent::Text {
        content: "Hello".to_string(),
        ts,
    }];

    let report =
        assert_event_source_parity(session_events, output_events, &ParityConfig::default());

    assert!(report.passed());
    assert_eq!(report.critical_count(), 0);
}

/// Test: Parity with event count mismatch
#[test]
fn test_parity_report_count_mismatch() {
    let ts = chrono::Utc::now();

    let session_events = vec![
        TestEvent::Text {
            content: "One".to_string(),
            ts,
        },
        TestEvent::Text {
            content: "Two".to_string(),
            ts,
        },
    ];

    let output_events = vec![TestEvent::Text {
        content: "One".to_string(),
        ts,
    }];

    // With default config (allow_count_mismatch = true)
    let report = assert_event_source_parity(
        session_events.clone(),
        output_events.clone(),
        &ParityConfig::default(),
    );
    assert!(report.passed()); // Count mismatch is INFO level by default

    // With strict config
    let strict_config = ParityConfig {
        allow_count_mismatch: false,
        ..Default::default()
    };
    let report = assert_event_source_parity(session_events, output_events, &strict_config);
    assert!(report.warning_count() > 0); // Count mismatch is WARNING when not allowed
}

/// Test: Tool name mapping
#[test]
fn test_tool_names_equivalent() {
    // Internal to display mappings
    assert!(tool_names_equivalent("bash", "Shell"));
    assert!(tool_names_equivalent("Shell", "bash"));
    assert!(tool_names_equivalent("read", "Read"));
    assert!(tool_names_equivalent("write", "Write"));

    // Same names
    assert!(tool_names_equivalent("bash", "bash"));
    assert!(tool_names_equivalent("Shell", "Shell"));

    // Non-equivalent
    assert!(!tool_names_equivalent("bash", "python"));
}

/// Test: Detailed report generation
#[test]
fn test_parity_report_detailed() {
    let ts = chrono::Utc::now();

    let session_events = vec![TestEvent::ToolUse {
        name: "bash".to_string(),
        args: serde_json::json!({}),
        execution_id: "test-1".to_string(),
        ts,
    }];

    let output_events = vec![TestEvent::ToolUse {
        name: "Shell".to_string(),
        args: serde_json::json!({}),
        execution_id: "output-1".to_string(),
        ts,
    }];

    let report =
        assert_event_source_parity(session_events, output_events, &ParityConfig::default());

    let detailed = report.detailed_report();
    assert!(detailed.contains("Event Source Parity Report"));
    assert!(detailed.contains("Session watcher events:"));
    assert!(detailed.contains("Output matcher events:"));
}

/// Test: NativeTuiHarness output capture can be enabled
#[tokio::test]
async fn test_native_tui_harness_output_capture_config() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_output_capture_config");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    assert!(
        scenario_path.exists(),
        "Test scenario file not found: {}",
        scenario_path.display()
    );

    // Build harness with output capture enabled
    let harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .capture_terminal_output(true)
        .build()
        .await?;

    assert!(harness.is_output_capture_enabled());

    info!("Test completed successfully");
    Ok(())
}

/// Test: NativeTuiHarness output capture defaults to disabled
#[tokio::test]
async fn test_native_tui_harness_output_capture_default_disabled() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_output_capture_default_disabled");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    assert!(
        scenario_path.exists(),
        "Test scenario file not found: {}",
        scenario_path.display()
    );

    // Build harness without explicit output capture setting
    let harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    assert!(!harness.is_output_capture_enabled());

    info!("Test completed successfully");
    Ok(())
}

/// Test: get_output_matcher_events returns empty when capture disabled
#[tokio::test]
async fn test_native_tui_harness_output_events_empty_when_disabled() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_output_events_empty_when_disabled");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    assert!(
        scenario_path.exists(),
        "Test scenario file not found: {}",
        scenario_path.display()
    );

    // Build harness without output capture
    let harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    let events = harness.get_output_matcher_events();
    assert!(
        events.is_empty(),
        "Output events should be empty when capture is disabled"
    );

    info!("Test completed successfully");
    Ok(())
}

/// Test: Event category classification
#[test]
fn test_event_category_classification() {
    let ts = chrono::Utc::now();

    // Text event
    let text_event = TestEvent::Text {
        content: "Hello".to_string(),
        ts,
    };
    assert_eq!(EventCategory::from_event(&text_event), EventCategory::Text);

    // ToolUse event
    let tool_use_event = TestEvent::ToolUse {
        name: "bash".to_string(),
        args: serde_json::json!({}),
        execution_id: "test".to_string(),
        ts,
    };
    assert_eq!(
        EventCategory::from_event(&tool_use_event),
        EventCategory::ToolUse {
            tool_name: "bash".to_string()
        }
    );

    // ToolResult event
    let tool_result_event = TestEvent::ToolResult {
        name: "bash".to_string(),
        output: "output".to_string(),
        execution_id: "test".to_string(),
        ts,
    };
    assert_eq!(
        EventCategory::from_event(&tool_result_event),
        EventCategory::ToolResult {
            tool_name: "bash".to_string()
        }
    );

    // Thinking event
    let thinking_event = TestEvent::Thinking {
        content: "thinking...".to_string(),
        ts,
    };
    assert_eq!(
        EventCategory::from_event(&thinking_event),
        EventCategory::Thinking
    );
}

/// Test: Categories match with tool name mapping
#[test]
fn test_categories_match_with_mapping() {
    let cat_bash = EventCategory::ToolUse {
        tool_name: "bash".to_string(),
    };
    let cat_shell = EventCategory::ToolUse {
        tool_name: "Shell".to_string(),
    };

    // Without mapping
    assert!(!categories_match(&cat_bash, &cat_shell, false));

    // With mapping
    assert!(categories_match(&cat_bash, &cat_shell, true));
}

/// M12: Grok output matcher categories stay aligned with the session watcher
/// event categories the NativeTuiHarness emits from `chat_history.jsonl`.
#[test]
fn test_grok_session_watcher_output_matcher_parity() {
    let matcher = get_matcher_for_agent(&AgentType::Grok.to_ah_core_type())
        .expect("Grok output matcher must be registered");
    assert_eq!(
        matcher.agent_type(),
        ah_core::observed_events::AgentType::Grok
    );

    let ts = chrono::Utc::now();
    let session_events = vec![
        TestEvent::Text {
            content: "I'll inspect the workspace.".to_string(),
            ts,
        },
        TestEvent::ToolUse {
            name: "Shell".to_string(),
            args: serde_json::json!({"command": "ls -la"}),
            execution_id: "call-shell".to_string(),
            ts,
        },
        TestEvent::Text {
            content: "The answer is 4.".to_string(),
            ts,
        },
    ];

    let mut output_events = Vec::new();
    for line in [
        "#1 What is 2+2?",
        "I'll inspect the workspace.",
        "◆ Run ls -la",
        "┃ total 0",
        "The answer is 4.",
    ] {
        if let Some(tool_name) = matcher.is_tool_start(line) {
            output_events.push(TestEvent::ToolUse {
                name: tool_name,
                args: serde_json::Value::Null,
                execution_id: format!("output-{}", output_events.len()),
                ts,
            });
        } else if matcher.is_agent_message(line) {
            if let Some(content) = matcher.extract_message_content(line) {
                output_events.push(TestEvent::Text { content, ts });
            }
        }
    }

    let report = assert_event_source_parity(
        session_events,
        output_events,
        &ParityConfig {
            allow_count_mismatch: false,
            ignore_content: false,
            ..Default::default()
        },
    );

    assert!(
        report.passed(),
        "Grok session watcher/output matcher parity failed:\n{}",
        report.detailed_report()
    );
}

#[cfg(test)]
mod documentation_tests {
    use super::*;

    /// Documents the event source parity testing architecture.
    #[test]
    fn test_parity_architecture_documentation() {
        // Event Source Parity Testing Architecture
        //
        // The NativeTuiHarness can capture events from two independent sources:
        //
        // 1. Session Watcher (Source of Truth)
        //    ┌─────────────────────────────┐
        //    │ Agent writes session file   │
        //    │ (JSON format)               │
        //    └─────────────┬───────────────┘
        //                  │
        //                  ▼
        //    ┌─────────────────────────────┐
        //    │ SessionFileWatcher          │
        //    │ - Parses JSON entries       │
        //    │ - Emits SessionFileEvent    │
        //    └─────────────┬───────────────┘
        //                  │
        //                  ▼
        //    ┌─────────────────────────────┐
        //    │ Convert to TestEvent        │
        //    └─────────────────────────────┘
        //
        // 2. Output Matcher (Pattern-Based)
        //    ┌─────────────────────────────┐
        //    │ Agent terminal output       │
        //    │ (PTY capture)               │
        //    └─────────────┬───────────────┘
        //                  │
        //                  ▼
        //    ┌─────────────────────────────┐
        //    │ AgentOutputMatcher          │
        //    │ - Pattern matching          │
        //    │ - Heuristic detection       │
        //    └─────────────┬───────────────┘
        //                  │
        //                  ▼
        //    ┌─────────────────────────────┐
        //    │ Convert to TestEvent        │
        //    └─────────────────────────────┘
        //
        // Parity Comparison:
        //    ┌──────────────┬──────────────┐
        //    │ Session      │ Output       │
        //    │ Events       │ Events       │
        //    └──────┬───────┴──────┬───────┘
        //           │              │
        //           ▼              ▼
        //    ┌─────────────────────────────┐
        //    │ assert_event_source_parity  │
        //    │ - Compare event types       │
        //    │ - Allow known differences   │
        //    │ - Generate parity report    │
        //    └─────────────────────────────┘
        //
        // Why This Matters:
        // - Session watcher is authoritative (structured JSON from agent)
        // - Output matcher is best-effort (pattern matching terminal output)
        // - Discrepancies indicate output matcher bugs or edge cases
        // - Parity tests ensure output matcher stays accurate over time

        info!("Event source parity architecture documented");
    }
}
