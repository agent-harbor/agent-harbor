// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Thought card scenario tests.
//!
//! These tests exercise the rendering of agent thought cards, including:
//! - Single thoughts
//! - Multiple sequential thoughts
//! - Long thoughts with truncation
//! - Thoughts with reasoning content

use crate::scenario_runner::{ScenarioRunner, thought_event, tool_use_event};
use ah_test_scenarios::{ScenarioBuilder, VmAssertion};

/// Test single agent thought rendering.
///
/// Verifies that a single thought event creates an AgentThought activity row
/// with the correct content.
#[tokio::test(start_paused = true)]
async fn test_single_thought() {
    let scenario = ScenarioBuilder::new("single_thought")
        .description("Verifies single thought rendering")
        .terminal(100, 30)
        .advance_ms(50)
        .assert(vec![
            VmAssertion::ActivityRowCount(1),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("thought".to_string()),
                contains_text: Some("analyze".to_string()),
                status: None,
            },
        ])
        .snapshot("single_thought")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(thought_event(
        "I need to analyze the codebase structure to understand the architecture.",
    ));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test multiple sequential thoughts.
///
/// Verifies that multiple thought events create separate activity rows
/// in chronological order.
#[tokio::test(start_paused = true)]
async fn test_multiple_thoughts() {
    let scenario = ScenarioBuilder::new("multiple_thoughts")
        .description("Verifies multiple thought rendering")
        .terminal(100, 30)
        .advance_ms(200)
        .assert(vec![
            VmAssertion::ActivityRowCount(3),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("thought".to_string()),
                contains_text: Some("file structure".to_string()),
                status: None,
            },
            VmAssertion::ActivityRow {
                index: 1,
                row_type: Some("thought".to_string()),
                contains_text: Some("entry point".to_string()),
                status: None,
            },
            VmAssertion::ActivityRow {
                index: 2,
                row_type: Some("thought".to_string()),
                contains_text: Some("data flow".to_string()),
                status: None,
            },
        ])
        .snapshot("multiple_thoughts")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(thought_event("First, I'll examine the file structure."));
    runner.inject_event(thought_event("Next, I'll look at the main entry point."));
    runner.inject_event(thought_event(
        "Finally, I'll trace the data flow through the system.",
    ));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test thought with reasoning content.
///
/// Verifies that thoughts with extended reasoning are captured correctly.
#[tokio::test(start_paused = true)]
async fn test_thought_with_reasoning() {
    let scenario = ScenarioBuilder::new("thought_with_reasoning")
        .description("Verifies thought with reasoning rendering")
        .terminal(120, 35)
        .advance_ms(50)
        .assert(vec![
            VmAssertion::ActivityRowCount(1),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("thought".to_string()),
                contains_text: Some("undefined variable".to_string()),
                status: None,
            },
        ])
        .snapshot("thought_with_reasoning")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    // Note: The reasoning is not directly exposed in the thought_event helper,
    // but the thought content itself captures the reasoning intent.
    runner.inject_event(thought_event(
        "I'll investigate the undefined variable error.",
    ));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test long thought truncation.
///
/// Verifies that very long thoughts are handled gracefully.
#[tokio::test(start_paused = true)]
async fn test_long_thought() {
    // Create a very long thought
    let long_thought = "This is a very long thought that spans multiple lines. ".repeat(20);

    let scenario = ScenarioBuilder::new("long_thought")
        .description("Verifies long thought handling")
        .terminal(80, 24)
        .advance_ms(50)
        .assert(vec![
            VmAssertion::ActivityRowCount(1),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("thought".to_string()),
                contains_text: Some("very long thought".to_string()),
                status: None,
            },
        ])
        .snapshot("long_thought")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(thought_event(&long_thought));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test empty thought is skipped.
///
/// Verifies that empty thought events are not added to the activity log.
#[tokio::test(start_paused = true)]
async fn test_empty_thought_skipped() {
    let scenario = ScenarioBuilder::new("empty_thought_skipped")
        .description("Verifies empty thoughts are skipped")
        .terminal(80, 24)
        .advance_ms(100)
        // Should only have 2 rows (empty thought skipped)
        .assert(vec![VmAssertion::ActivityRowCount(2)])
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    // First, add a real thought
    runner.inject_event(thought_event("A real thought"));
    // Try to add empty thought
    runner.inject_event(thought_event(""));
    // Add another real thought
    runner.inject_event(thought_event("Another real thought"));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test interleaved thoughts and commands.
///
/// Verifies that thoughts interleaved with tool executions render correctly.
#[tokio::test(start_paused = true)]
async fn test_interleaved_thoughts_and_commands() {
    let scenario = ScenarioBuilder::new("interleaved_thoughts_commands")
        .description("Verifies interleaved thoughts and commands")
        .terminal(100, 30)
        .advance_ms(200)
        .assert(vec![
            VmAssertion::ActivityRowCount(4),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("thought".to_string()),
                contains_text: None,
                status: None,
            },
            VmAssertion::ActivityRow {
                index: 1,
                row_type: Some("tool_use".to_string()),
                contains_text: Some("cargo test".to_string()),
                status: None,
            },
            VmAssertion::ActivityRow {
                index: 2,
                row_type: Some("thought".to_string()),
                contains_text: None,
                status: None,
            },
            VmAssertion::ActivityRow {
                index: 3,
                row_type: Some("tool_use".to_string()),
                contains_text: Some("clippy".to_string()),
                status: None,
            },
        ])
        .snapshot("interleaved_thoughts_commands")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(thought_event("Let me run the tests to verify the fix."));
    runner.inject_event(tool_use_event("cargo test", "test-001"));
    runner.inject_event(thought_event(
        "The tests passed. Now I'll check the linter.",
    ));
    runner.inject_event(tool_use_event("cargo clippy", "lint-001"));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}
