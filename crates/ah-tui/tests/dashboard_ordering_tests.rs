// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for dashboard task ordering.

mod common;

use std::io::Write;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};

#[test]
fn newest_task_cards_render_first() {
    let (mut log, log_path) = common::create_test_log("dashboard_newest_first_ordering");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    let mut vm = common::build_view_model();

    let agent_choice = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("GPT-5".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };

    let older = TaskExecution {
        id: "task-old".to_string(),
        repository: "agent-harbor".to_string(),
        branch: "main".to_string(),
        agents: vec![agent_choice.clone()],
        state: TaskState::Running,
        timestamp: "2026-02-22T10:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
    };

    let newer = TaskExecution {
        id: "task-new".to_string(),
        repository: "agent-harbor".to_string(),
        branch: "main".to_string(),
        agents: vec![agent_choice],
        state: TaskState::Running,
        timestamp: "2026-02-22T11:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
    };

    vm.add_task_card_for_testing(older);
    vm.add_task_card_for_testing(newer);

    let first_id = vm
        .task_cards
        .first()
        .and_then(|card| card.lock().ok().map(|card| card.id.clone()))
        .unwrap_or_else(|| "<missing>".to_string());

    let _ = writeln!(log, "first_id={first_id}");

    assert_eq!(
        first_id, "task-new",
        "expected newest task to appear first (log: {log_hint})"
    );
}
