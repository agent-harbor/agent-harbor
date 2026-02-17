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
        primary.model, "gpt-5.2-codex",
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
    let (mut log, log_path) = common::create_test_log("dashboard_default_draft_sanitizes_defaults");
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
            display_name: Some("Claude Opus 4.6".to_string()),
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
        primary.model, "gpt-5.2-codex",
        "expected effort suffix to be stripped from Codex default model id (log: {log_hint})",
    );
    assert!(
        !primary.model.contains('/'),
        "expected sanitized Codex model id to avoid effort suffixes (log: {log_hint})",
    );
}

/// DS-030: Claude Opus 4.6 must appear in the available_models list populated
/// from the default agent catalog. This ensures the fallback labeling (before
/// ACP model probing completes) includes Claude Opus.
#[test]
fn test_default_fallback_labels_include_claude_opus() {
    let (mut log, log_path) =
        common::create_test_log("default_fallback_labels_include_claude_opus");

    let vm = common::build_view_model();

    let _ = writeln!(log, "available_models count={}", vm.available_models.len());
    for (i, model) in vm.available_models.iter().enumerate() {
        let _ = writeln!(
            log,
            "  [{}] software={:?} model={} display_name={:?}",
            i, model.agent.software, model.model, model.display_name
        );
    }
    let log_hint = common::format_log_hint(&log_path, &mut log);

    // Must contain at least one Claude Opus entry
    let has_claude_opus = vm.available_models.iter().any(|m| {
        m.agent.software == AgentSoftware::Claude
            && m.display_name.as_ref().is_some_and(|name| name.contains("Opus"))
    });
    assert!(
        has_claude_opus,
        "expected available_models to include Claude Opus in fallback labels (log: {log_hint})",
    );

    // Verify the display name matches the expected format
    let opus_entry = vm
        .available_models
        .iter()
        .find(|m| {
            m.agent.software == AgentSoftware::Claude
                && m.display_name.as_ref().is_some_and(|name| name.contains("Opus"))
        })
        .unwrap_or_else(|| panic!("Claude Opus not found in available_models (log: {log_hint})"));

    let _ = writeln!(
        log,
        "Found Claude Opus: display_name={:?} model={}",
        opus_entry.display_name, opus_entry.model
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(
        opus_entry.display_name.as_ref().unwrap().contains("Claude Opus"),
        "expected display name to contain 'Claude Opus'; got {:?} (log: {log_hint})",
        opus_entry.display_name,
    );
}
