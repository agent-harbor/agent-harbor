// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Plan card scenario tests.
//!
//! These tests exercise the rendering of agent plan cards:
//! - Initial plan creation
//! - Plan updates with status changes
//! - Plans with multiple entries

use crate::scenario_runner::{ScenarioRunner, plan_event, thought_event, user_input_event};
use ah_core::PlanEntryStatus;
use ah_test_scenarios::{ScenarioBuilder, VmAssertion};

/// Test initial plan creation.
///
/// Verifies that a Plan event creates a Plan activity row
/// with the correct entries.
#[tokio::test(start_paused = true)]
async fn test_initial_plan() {
    let scenario = ScenarioBuilder::new("initial_plan")
        .description("Verifies initial plan creation")
        .terminal(100, 30)
        .advance_ms(50)
        .assert(vec![
            VmAssertion::ActivityRowCount(1),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("plan".to_string()),
                contains_text: Some("Analyze".to_string()),
                status: None,
            },
        ])
        .snapshot("initial_plan")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(plan_event(
        vec![
            ("Analyze the codebase structure", PlanEntryStatus::Pending),
            ("Identify the bug location", PlanEntryStatus::Pending),
            ("Implement the fix", PlanEntryStatus::Pending),
            ("Write tests", PlanEntryStatus::Pending),
        ],
        false,
    ));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test plan with in-progress items.
///
/// Verifies that plans with mixed statuses render correctly.
#[tokio::test(start_paused = true)]
async fn test_plan_with_progress() {
    let scenario = ScenarioBuilder::new("plan_with_progress")
        .description("Verifies plan with mixed statuses")
        .terminal(100, 30)
        .advance_ms(50)
        .assert(vec![
            VmAssertion::ActivityRowCount(1),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("plan".to_string()),
                contains_text: Some("Identify".to_string()),
                status: None,
            },
        ])
        .snapshot("plan_with_progress")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(plan_event(
        vec![
            (
                "Analyze the codebase structure",
                PlanEntryStatus::Completed,
            ),
            ("Identify the bug location", PlanEntryStatus::InProgress),
            ("Implement the fix", PlanEntryStatus::Pending),
            ("Write tests", PlanEntryStatus::Pending),
        ],
        false,
    ));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test plan update.
///
/// Verifies that plan updates (is_update=true) create new activity rows.
#[tokio::test(start_paused = true)]
async fn test_plan_update() {
    let scenario = ScenarioBuilder::new("plan_update")
        .description("Verifies plan updates")
        .terminal(100, 30)
        .advance_ms(100)
        .assert(vec![
            VmAssertion::ActivityRowCount(2),
            VmAssertion::ActivityRow {
                index: 1,
                row_type: Some("plan".to_string()),
                contains_text: Some("Task 3".to_string()),
                status: None,
            },
        ])
        .snapshot("plan_update")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);

    // Initial plan
    runner.inject_event(plan_event(
        vec![
            ("Task 1", PlanEntryStatus::Pending),
            ("Task 2", PlanEntryStatus::Pending),
        ],
        false,
    ));

    // Updated plan with progress
    runner.inject_event(plan_event(
        vec![
            ("Task 1", PlanEntryStatus::Completed),
            ("Task 2", PlanEntryStatus::InProgress),
            ("Task 3", PlanEntryStatus::Pending),
        ],
        true,
    ));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test plan with priorities.
///
/// Verifies that plan entries with different priorities render correctly.
#[tokio::test(start_paused = true)]
async fn test_plan_with_priorities() {
    let scenario = ScenarioBuilder::new("plan_with_priorities")
        .description("Verifies plan with priorities")
        .terminal(100, 30)
        .advance_ms(50)
        .assert(vec![
            VmAssertion::ActivityRowCount(1),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("plan".to_string()),
                contains_text: Some("Critical".to_string()),
                status: None,
            },
        ])
        .snapshot("plan_with_priorities")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(plan_event(
        vec![
            ("Critical bug fix", PlanEntryStatus::InProgress),
            ("Feature implementation", PlanEntryStatus::Pending),
            ("Documentation update", PlanEntryStatus::Pending),
        ],
        false,
    ));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test plan interleaved with other activities.
///
/// Verifies that plans work correctly alongside other event types.
#[tokio::test(start_paused = true)]
async fn test_plan_interleaved() {
    let scenario = ScenarioBuilder::new("plan_interleaved")
        .description("Verifies plan interleaved with other events")
        .terminal(100, 30)
        .advance_ms(150)
        .assert(vec![
            VmAssertion::ActivityRowCount(4),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("user_input".to_string()),
                contains_text: None,
                status: None,
            },
            VmAssertion::ActivityRow {
                index: 1,
                row_type: Some("plan".to_string()),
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
                row_type: Some("plan".to_string()),
                contains_text: None,
                status: None,
            },
        ])
        .snapshot("plan_interleaved")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);

    // User request
    runner.inject_event(user_input_event("you", "Fix the authentication bug"));

    // Agent creates plan
    runner.inject_event(plan_event(
        vec![
            ("Investigate auth flow", PlanEntryStatus::Pending),
            ("Identify root cause", PlanEntryStatus::Pending),
            ("Implement fix", PlanEntryStatus::Pending),
        ],
        false,
    ));

    // Agent starts working
    runner.inject_event(thought_event(
        "Let me start by looking at the auth module.",
    ));

    // Plan update
    runner.inject_event(plan_event(
        vec![
            ("Investigate auth flow", PlanEntryStatus::InProgress),
            ("Identify root cause", PlanEntryStatus::Pending),
            ("Implement fix", PlanEntryStatus::Pending),
        ],
        true,
    ));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}

/// Test fully completed plan.
///
/// Verifies that a plan with all items completed renders correctly.
#[tokio::test(start_paused = true)]
async fn test_completed_plan() {
    let scenario = ScenarioBuilder::new("completed_plan")
        .description("Verifies fully completed plan")
        .terminal(100, 30)
        .advance_ms(50)
        .assert(vec![
            VmAssertion::ActivityRowCount(1),
            VmAssertion::ActivityRow {
                index: 0,
                row_type: Some("plan".to_string()),
                contains_text: None,
                status: None,
            },
        ])
        .snapshot("completed_plan")
        .build()
        .unwrap();

    let mut runner = ScenarioRunner::new(scenario);
    runner.inject_event(plan_event(
        vec![
            ("Task 1", PlanEntryStatus::Completed),
            ("Task 2", PlanEntryStatus::Completed),
            ("Task 3", PlanEntryStatus::Completed),
        ],
        false,
    ));

    let result = runner.run().await.unwrap();
    assert!(result.all_assertions_passed);
}
