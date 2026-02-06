// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for dashboard default behaviors (draft card defaults).

mod common;

use std::io::Write;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_tui::settings::Settings;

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

#[test]
fn test_dashboard_default_draft_sanitizes_cross_provider_defaults_and_effort_suffixes() {
    let (mut log, log_path) =
        common::create_test_log("dashboard_default_draft_sanitizes_defaults");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    let mut settings = Settings::default();
    settings.workspace_suggestions = Some(true);
    settings.default_agents = Some(vec![
        AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-5.2-codex/xhigh".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("GPT-5.2 Codex (xhigh thinking)".to_string()),
            acp_stdio_launch_command: None,
        },
        AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "opus".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("Claude Opus 4.5".to_string()),
            acp_stdio_launch_command: None,
        },
    ]);

    let vm = common::build_view_model_with_terms_and_settings(vec![], settings);
    let draft = vm
        .draft_cards
        .first()
        .unwrap_or_else(|| panic!("expected at least one draft card (log: {log_hint})"));

    let _ = writeln!(log, "arena_mode_enabled={}", draft.arena_mode_enabled);
    let _ = writeln!(log, "selected_agents={:?}", draft.selected_agents);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        !draft.arena_mode_enabled,
        "expected arena mode disabled even with cross-provider defaults (log: {log_hint})",
    );
    assert_eq!(
        draft.selected_agents.len(),
        1,
        "expected default draft to clamp to one provider (log: {log_hint})",
    );

    let primary = &draft.selected_agents[0];
    assert_eq!(
        primary.agent.software,
        AgentSoftware::Codex,
        "expected Codex as primary after sanitization (log: {log_hint})",
    );
    assert_eq!(
        primary.model,
        "gpt-5.2-codex",
        "expected effort suffix to be stripped from Codex default model id (log: {log_hint})",
    );
    assert!(
        !primary.model.contains('/'),
        "expected sanitized Codex model id to avoid effort suffixes (log: {log_hint})",
    );
}
