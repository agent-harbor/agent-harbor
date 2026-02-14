// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! User input card scenario tests.
//!
//! These tests exercise the rendering of user input cards:
//! - "YOU WROTE" cards
//! - Collaborator input cards
//! - Conversation flow with agent responses

use crate::scenario_runner::{ScenarioRunner, thought_event, tool_use_event, user_input_event};
use ah_test_scenarios::{ScenarioBuilder, VmAssertion};

/// Test basic user input rendering.
///
/// Verifies that UserInput events create UserInput activity rows
/// with correct author and content.
#[tokio::test(start_paused = true)]
async fn test_user_input() {
    let scenario = ScenarioBuilder::new("user_input")
        .description("Verifies user input card rendering")
        .terminal(100, 30)
        .advance_ms(50)
        .assert(vec![
            VmAssertion::ActivityRowCount(1),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("user_input".to_string()),
                contains_text: Some("auth module".to_string()),
                status: None,
            },
        ])
        .snapshot("user_input")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(user_input_event("you", "Fix the bug in the auth module"));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test user input with custom author.
///
/// Verifies that non-"you" authors are displayed correctly.
#[tokio::test(start_paused = true)]
async fn test_user_input_custom_author() {
    let scenario = ScenarioBuilder::new("user_input_custom_author")
        .description("Verifies user input with custom author")
        .terminal(100, 30)
        .advance_ms(50)
        .assert(vec![
            VmAssertion::ActivityRowCount(1),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("user_input".to_string()),
                contains_text: Some("review the changes".to_string()),
                status: None,
            },
        ])
        .snapshot("user_input_custom_author")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(user_input_event("Alice", "Please review the changes"));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test multiple user inputs in sequence.
///
/// Verifies that multiple user inputs create separate activity rows.
#[tokio::test(start_paused = true)]
async fn test_multiple_user_inputs() {
    let scenario = ScenarioBuilder::new("multiple_user_inputs")
        .description("Verifies multiple user inputs")
        .terminal(100, 30)
        .advance_ms(100)
        .assert(vec![
            VmAssertion::ActivityRowCount(3),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("user_input".to_string()),
                contains_text: Some("First message".to_string()),
                status: None,
            },
            VmAssertion::ActivityRow {
                index: 1,
                row_type: Some("user_input".to_string()),
                contains_text: Some("Follow-up".to_string()),
                status: None,
            },
            VmAssertion::ActivityRow {
                index: 2,
                row_type: Some("user_input".to_string()),
                contains_text: Some("One more".to_string()),
                status: None,
            },
        ])
        .snapshot("multiple_user_inputs")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(user_input_event("you", "First message"));
    runner.inject_event(user_input_event("you", "Follow-up question"));
    runner.inject_event(user_input_event("you", "One more thing"));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test user input followed by agent response.
///
/// Verifies the typical conversation flow: user input -> agent thought -> action.
#[tokio::test(start_paused = true)]
async fn test_conversation_flow() {
    let scenario = ScenarioBuilder::new("conversation_flow")
        .description("Verifies user input followed by agent response")
        .terminal(100, 30)
        .advance_ms(100)
        .assert(vec![
            VmAssertion::ActivityRowCount(3),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("user_input".to_string()),
                contains_text: Some("memory leak".to_string()),
                status: None,
            },
            VmAssertion::ActivityRow {
                index: 1,
                row_type: Some("thought".to_string()),
                contains_text: Some("analyze".to_string()),
                status: None,
            },
            VmAssertion::ActivityRow {
                index: 2,
                row_type: Some("tool_use".to_string()),
                contains_text: Some("grep".to_string()),
                status: None,
            },
        ])
        .snapshot("conversation_flow")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);

    // User asks a question
    runner.inject_event(user_input_event("you", "How do I fix the memory leak?"));

    // Agent thinks
    runner.inject_event(thought_event(
        "I need to analyze the code to find where memory is being allocated but not freed.",
    ));

    // Agent takes action
    runner.inject_event(tool_use_event("grep -r 'malloc' src/", "grep-001"));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test long user input.
///
/// Verifies that long user inputs are handled correctly.
#[tokio::test(start_paused = true)]
async fn test_long_user_input() {
    let long_message = "This is a very long message that contains detailed instructions. \
                        Please make sure to follow all these steps carefully: \
                        First, analyze the codebase. Second, identify the issue. \
                        Third, implement a fix. Fourth, write tests. \
                        Finally, update the documentation.";

    let scenario = ScenarioBuilder::new("long_user_input")
        .description("Verifies long user input handling")
        .terminal(80, 24)
        .advance_ms(50)
        .assert(vec![
            VmAssertion::ActivityRowCount(1),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("user_input".to_string()),
                contains_text: Some("detailed instructions".to_string()),
                status: None,
            },
        ])
        .snapshot("long_user_input")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(user_input_event("you", long_message));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test user input with multiline content.
///
/// Verifies that multiline user inputs are rendered correctly.
#[tokio::test(start_paused = true)]
async fn test_multiline_user_input() {
    let multiline_message = "Here's my request:\n\n\
                             1. Fix the bug\n\
                             2. Add tests\n\
                             3. Update docs";

    let scenario = ScenarioBuilder::new("multiline_user_input")
        .description("Verifies multiline user input handling")
        .terminal(100, 30)
        .advance_ms(50)
        .assert(vec![
            VmAssertion::ActivityRowCount(1),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("user_input".to_string()),
                contains_text: Some("request".to_string()),
                status: None,
            },
        ])
        .snapshot("multiline_user_input")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(user_input_event("you", multiline_message));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test mixed authors in conversation.
///
/// Verifies that different authors are distinguished in the UI.
#[tokio::test(start_paused = true)]
async fn test_mixed_authors() {
    let scenario = ScenarioBuilder::new("mixed_authors")
        .description("Verifies mixed author handling")
        .terminal(100, 30)
        .advance_ms(150)
        .assert(vec![VmAssertion::ActivityRowCount(4)])
        .snapshot("mixed_authors")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(user_input_event("you", "Can you help with this?"));
    runner.inject_event(thought_event("Let me look into this."));
    runner.inject_event(user_input_event("Bob", "I had a similar issue"));
    runner.inject_event(user_input_event("you", "Thanks Bob!"));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}
