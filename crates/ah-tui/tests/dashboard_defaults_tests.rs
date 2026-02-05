// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for dashboard default behaviors (draft card defaults).

mod common;

use std::io::Write;

use ah_domain_types::AgentSoftware;

#[test]
fn test_dashboard_default_draft_is_single_codex() {
    let (mut log, log_path) = common::create_test_log("dashboard_default_draft_single_codex");

    let vm = common::build_view_model();

    let log_hint = common::format_log_hint(&log_path, &mut log);
    let draft = vm
        .draft_cards
        .first()
        .unwrap_or_else(|| panic!("expected at least one draft card (log: {})", log_hint));

    let _ = writeln!(log, "arena_mode_enabled={}", draft.arena_mode_enabled);
    let _ = writeln!(log, "arena_mode_available={}", draft.arena_mode_available);
    let _ = writeln!(log, "selected_agents={:?}", draft.selected_agents);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        !draft.arena_mode_enabled,
        "expected arena mode disabled by default (log: {})",
        log_hint
    );
    assert_eq!(
        draft.selected_agents.len(),
        1,
        "expected one agent selected by default (log: {})",
        log_hint
    );

    let primary = &draft.selected_agents[0];

    assert_eq!(
        primary.agent.software,
        AgentSoftware::Codex,
        "expected Codex as primary (log: {})",
        log_hint
    );
    assert_eq!(
        primary.model,
        "gpt-5.2-codex",
        "expected GPT-5.2 Codex model id (log: {})",
        log_hint
    );

    assert!(
        !primary.model.contains('/'),
        "expected Codex default model id to avoid effort suffixes (log: {})",
        log_hint
    );
}
