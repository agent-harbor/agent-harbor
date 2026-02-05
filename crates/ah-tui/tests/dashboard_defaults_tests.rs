// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for dashboard default behaviors (draft card defaults).

mod common;

use std::io::Write;

use ah_domain_types::AgentSoftware;

#[test]
fn test_dashboard_default_draft_is_arena_codex_vs_claude() {
    let (mut log, log_path) = common::create_test_log("dashboard_default_draft_arena");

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
        draft.arena_mode_enabled,
        "expected arena mode enabled by default (log: {})",
        log_hint
    );
    assert!(
        draft.arena_mode_available,
        "expected arena mode available by default (log: {})",
        log_hint
    );
    assert_eq!(
        draft.selected_agents.len(),
        2,
        "expected two agents selected by default (log: {})",
        log_hint
    );

    let primary = &draft.selected_agents[0];
    let opponent = &draft.selected_agents[1];

    assert_eq!(
        primary.agent.software,
        AgentSoftware::Codex,
        "expected Codex as primary (log: {})",
        log_hint
    );
    assert_eq!(
        primary.model,
        "gpt-5.2-codex/xhigh",
        "expected GPT-5.2 xhigh model id (log: {})",
        log_hint
    );

    assert_eq!(
        opponent.agent.software,
        AgentSoftware::Claude,
        "expected Claude as opponent (log: {})",
        log_hint
    );
    assert_eq!(
        opponent.model,
        "opus",
        "expected Claude Opus model id (log: {})",
        log_hint
    );
}

