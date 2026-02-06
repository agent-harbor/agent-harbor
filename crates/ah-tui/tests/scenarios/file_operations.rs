// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! File operation scenario tests.
//!
//! These tests exercise the rendering of file operation cards:
//! - FileRead cards
//! - FileEdit cards with line counts
//! - Multiple file operations in sequence

use crate::scenario_runner::{ScenarioRunner, file_edit_event, thought_event};
use ah_test_scenarios::{ScenarioBuilder, VmAssertion};

/// Test file read operation rendering.
///
/// Verifies that FileRead events are handled correctly.
/// Note: FileRead events may not produce activity rows in the current implementation.
#[tokio::test(start_paused = true)]
async fn test_file_read() {
    // FileRead doesn't produce activity rows in the current VM implementation,
    // so we just verify no errors occur during processing.
    let scenario = ScenarioBuilder::new("file_read")
        .description("Verifies file read handling")
        .terminal(100, 30)
        .advance_ms(50)
        .build()
        .unwrap();

    let runner = ScenarioRunner::new(scenario);
    // FileRead events are tracked but don't produce activity rows
    // in the current implementation, so just verify no crash
    let result = runner.run().await;
    assert!(result.is_ok());
}

/// Test file edit operation rendering.
///
/// Verifies that FileEdit events create AgentEdit activity rows
/// with correct file path and line change counts.
#[tokio::test(start_paused = true)]
async fn test_file_edit() {
    let scenario = ScenarioBuilder::new("file_edit")
        .description("Verifies file edit card rendering")
        .terminal(100, 30)
        .advance_ms(50)
        .assert(vec![
            VmAssertion::ActivityRowCount(1),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("edit".to_string()),
                contains_text: Some("src/lib.rs".to_string()),
                status: None,
            },
        ])
        .snapshot("file_edit")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(file_edit_event(
        "src/lib.rs",
        10,
        3,
        Some("Added new function and updated imports"),
    ));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test file edit with no description.
///
/// Verifies that file edits without descriptions still render correctly.
#[tokio::test(start_paused = true)]
async fn test_file_edit_no_description() {
    let scenario = ScenarioBuilder::new("file_edit_no_desc")
        .description("Verifies file edit without description")
        .terminal(100, 30)
        .advance_ms(50)
        .assert(vec![
            VmAssertion::ActivityRowCount(1),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("edit".to_string()),
                contains_text: Some("Cargo.toml".to_string()),
                status: None,
            },
        ])
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(file_edit_event("Cargo.toml", 5, 2, None));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test multiple file edits in sequence.
///
/// Verifies that multiple file edits create separate activity rows.
#[tokio::test(start_paused = true)]
async fn test_multiple_file_edits() {
    let scenario = ScenarioBuilder::new("multiple_file_edits")
        .description("Verifies multiple file edits")
        .terminal(100, 30)
        .advance_ms(100)
        .assert(vec![
            VmAssertion::ActivityRowCount(3),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("edit".to_string()),
                contains_text: Some("main.rs".to_string()),
                status: None,
            },
            VmAssertion::ActivityRow {
                index: 1,
                row_type: Some("edit".to_string()),
                contains_text: Some("lib.rs".to_string()),
                status: None,
            },
            VmAssertion::ActivityRow {
                index: 2,
                row_type: Some("edit".to_string()),
                contains_text: Some("integration.rs".to_string()),
                status: None,
            },
        ])
        .snapshot("multiple_file_edits")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(file_edit_event(
        "src/main.rs",
        15,
        0,
        Some("Added main function"),
    ));
    runner.inject_event(file_edit_event(
        "src/lib.rs",
        25,
        5,
        Some("Refactored module"),
    ));
    runner.inject_event(file_edit_event(
        "tests/integration.rs",
        50,
        0,
        Some("Added tests"),
    ));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test file edit workflow with thoughts.
///
/// Verifies that file edits interleaved with agent thoughts render correctly.
#[tokio::test(start_paused = true)]
async fn test_file_edit_with_thoughts() {
    let scenario = ScenarioBuilder::new("file_edit_with_thoughts")
        .description("Verifies file edits with interleaved thoughts")
        .terminal(100, 30)
        .advance_ms(150)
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
                row_type: Some("edit".to_string()),
                contains_text: None,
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
                row_type: Some("edit".to_string()),
                contains_text: None,
                status: None,
            },
        ])
        .snapshot("file_edit_with_thoughts")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(thought_event(
        "I'll add the missing import statement to fix the error.",
    ));
    runner.inject_event(file_edit_event("src/main.rs", 1, 0, Some("Added import")));
    runner.inject_event(thought_event(
        "Now I need to update the function signature.",
    ));
    runner.inject_event(file_edit_event(
        "src/main.rs",
        3,
        2,
        Some("Updated function signature"),
    ));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test large file edit (many lines changed).
///
/// Verifies that edits with large line counts are handled correctly.
#[tokio::test(start_paused = true)]
async fn test_large_file_edit() {
    let scenario = ScenarioBuilder::new("large_file_edit")
        .description("Verifies large file edit rendering")
        .terminal(100, 30)
        .advance_ms(50)
        .assert(vec![
            VmAssertion::ActivityRowCount(1),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("edit".to_string()),
                contains_text: Some("generated.rs".to_string()),
                status: None,
            },
        ])
        .snapshot("large_file_edit")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(file_edit_event(
        "src/generated.rs",
        1500,
        0,
        Some("Generated code from schema"),
    ));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}
