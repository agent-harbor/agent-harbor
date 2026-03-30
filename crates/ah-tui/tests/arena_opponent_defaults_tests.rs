// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for arena mode default opponent selection.

mod common;

use std::collections::HashMap;
use std::io::Write;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_tui::settings::KeyboardOperation;
use ah_tui::view_model::task_entry::CardFocusElement;
use ah_tui::view_model::{AgentSelectionViewModel, DashboardFocusState, ModalState, ModalType};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn make_choice(software: AgentSoftware, model: &str, display: &str) -> AgentChoice {
    AgentChoice {
        agent: AgentSoftwareBuild {
            software,
            version: "latest".to_string(),
        },
        model: model.to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some(display.to_string()),
        acp_stdio_launch_command: None,
    }
}

#[test]
fn arena_opponent_prefers_claude_opus_when_available() {
    let (mut log, log_path) =
        common::create_test_log("arena_opponent_prefers_claude_opus_when_available");

    let mut vm = common::build_view_model();

    let codex = make_choice(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let claude_sonnet = make_choice(AgentSoftware::Claude, "sonnet", "Claude Sonnet");
    let claude_opus = make_choice(AgentSoftware::Claude, "opus", "Claude Opus 4.6");

    // Ensure opus is preferred even if other Claude models appear first.
    vm.available_models = vec![claude_sonnet, claude_opus.clone(), codex.clone()];

    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].selected_agents = vec![codex];
    vm.draft_cards[0].focus_element = CardFocusElement::ArenaModeButton;

    let handled = vm.handle_keyboard_operation(
        KeyboardOperation::ActivateCurrentItem,
        &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    );

    let _ = writeln!(log, "handled={}", handled);
    let _ = writeln!(
        log,
        "arena_mode_available={}",
        vm.draft_cards[0].arena_mode_available
    );
    let _ = writeln!(log, "arena_opponent={:?}", vm.draft_cards[0].arena_opponent);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(handled, "expected arena toggle handled (log: {})", log_hint);
    assert!(
        vm.draft_cards[0].arena_mode_available,
        "expected arena mode to be available (log: {})",
        log_hint
    );

    let opponent = vm.draft_cards[0]
        .arena_opponent
        .as_ref()
        .unwrap_or_else(|| panic!("expected an arena opponent (log: {})", log_hint));
    assert_eq!(
        opponent.agent.software,
        AgentSoftware::Claude,
        "expected Claude as opponent (log: {})",
        log_hint
    );
    assert_eq!(
        opponent.model, "opus",
        "expected Claude Opus as preferred opponent (log: {})",
        log_hint
    );
}

/// Regression: claude-code-acp returns model ID "default" instead of "opus"
/// for the most capable model. The arena opponent picker must still prefer it.
#[test]
fn arena_opponent_prefers_claude_default_model_id_from_acp() {
    let (mut log, log_path) =
        common::create_test_log("arena_opponent_prefers_claude_default_model_id_from_acp");

    let mut vm = common::build_view_model();

    let codex = make_choice(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let claude_sonnet = make_choice(AgentSoftware::Claude, "sonnet", "Claude Sonnet 4.5");
    // ACP returns "default" as the model ID for Opus
    let claude_default = make_choice(AgentSoftware::Claude, "default", "Claude Opus 4.6");

    vm.available_models = vec![claude_sonnet, claude_default.clone(), codex.clone()];

    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].selected_agents = vec![codex];
    vm.draft_cards[0].focus_element = CardFocusElement::ArenaModeButton;

    let handled = vm.handle_keyboard_operation(
        KeyboardOperation::ActivateCurrentItem,
        &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    );

    let _ = writeln!(log, "handled={}", handled);
    let _ = writeln!(log, "arena_opponent={:?}", vm.draft_cards[0].arena_opponent);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(handled, "expected arena toggle handled (log: {})", log_hint);

    let opponent = vm.draft_cards[0]
        .arena_opponent
        .as_ref()
        .unwrap_or_else(|| panic!("expected an arena opponent (log: {})", log_hint));
    assert_eq!(
        opponent.agent.software,
        AgentSoftware::Claude,
        "expected Claude as opponent (log: {})",
        log_hint
    );
    // With ACP model IDs, "default" should be preferred over "sonnet" via
    // preferred_model_ids_for_software fallback list.
    assert_eq!(
        opponent.model, "default",
        "expected ACP 'default' model ID as preferred opponent (log: {})",
        log_hint
    );
}

#[test]
fn arena_opponent_prefers_gpt_5_2_codex_for_claude_primary() {
    let (mut log, log_path) =
        common::create_test_log("arena_opponent_prefers_gpt_5_2_codex_for_claude_primary");

    let mut vm = common::build_view_model();

    let claude = make_choice(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let codex_51 = make_choice(AgentSoftware::Codex, "gpt-5.1-codex", "GPT-5.1 Codex");
    let codex_52 = make_choice(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");

    // Ensure GPT-5.2 Codex is preferred even if older Codex models appear first.
    vm.available_models = vec![codex_51, codex_52.clone(), claude.clone()];

    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].selected_agents = vec![claude];
    vm.draft_cards[0].focus_element = CardFocusElement::ArenaModeButton;

    let handled = vm.handle_keyboard_operation(
        KeyboardOperation::ActivateCurrentItem,
        &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    );

    let _ = writeln!(log, "handled={}", handled);
    let _ = writeln!(
        log,
        "arena_mode_available={}",
        vm.draft_cards[0].arena_mode_available
    );
    let _ = writeln!(log, "arena_opponent={:?}", vm.draft_cards[0].arena_opponent);
    let log_hint = common::format_log_hint(&log_path, &mut log);

    assert!(handled, "expected arena toggle handled (log: {})", log_hint);
    assert!(
        vm.draft_cards[0].arena_mode_available,
        "expected arena mode to be available (log: {})",
        log_hint
    );

    let opponent = vm.draft_cards[0]
        .arena_opponent
        .as_ref()
        .unwrap_or_else(|| panic!("expected an arena opponent (log: {})", log_hint));
    assert_eq!(
        opponent.agent.software,
        AgentSoftware::Codex,
        "expected Codex as opponent (log: {})",
        log_hint
    );
    assert_eq!(
        opponent.model, codex_52.model,
        "expected GPT-5.2 Codex as preferred opponent (log: {})",
        log_hint
    );
}

#[test]
fn arena_opponent_selection_rejects_same_provider_as_primary() {
    let (mut log, log_path) =
        common::create_test_log("arena_opponent_selection_rejects_same_provider_as_primary");

    let mut vm = common::build_view_model();

    let codex = make_choice(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let claude = make_choice(AgentSoftware::Claude, "opus", "Claude Opus 4.6");

    vm.available_models = vec![codex.clone(), claude.clone()];
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].arena_mode_enabled = true;
    vm.draft_cards[0].selected_agents = vec![codex.clone()];
    vm.draft_cards[0].focus_element = CardFocusElement::ArenaOpponentModelSelector;

    vm.apply_modal_selection(
        ModalType::AgentSelection {
            options: vec![
                AgentSelectionViewModel {
                    name: codex.display_name(),
                    group_label: codex.agent.software.display_name().to_string(),
                    count: 1,
                    is_selected: true,
                    original_index: 0,
                },
                AgentSelectionViewModel {
                    name: claude.display_name(),
                    group_label: claude.agent.software.display_name().to_string(),
                    count: 0,
                    is_selected: false,
                    original_index: 1,
                },
            ],
            group_states: HashMap::new(),
        },
        String::new(),
    );

    let _ = writeln!(
        log,
        "error={:?}",
        vm.status_bar.error_message.as_deref().unwrap_or("<none>")
    );
    let _ = writeln!(
        log,
        "selected_agents={:?}",
        vm.draft_cards[0]
            .selected_agents
            .iter()
            .map(|agent| (agent.agent.software, agent.model.as_str()))
            .collect::<Vec<_>>()
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);

    let err = vm
        .status_bar
        .error_message
        .clone()
        .unwrap_or_else(|| panic!("expected an error message (log: {})", log_hint));
    assert!(
        err.contains("Arena opponent must be a different provider"),
        "expected provider mismatch error, got {:?} (log: {})",
        err,
        log_hint
    );
    assert_eq!(
        vm.draft_cards[0].selected_agents.len(),
        1,
        "expected opponent selection to be rejected (log: {})",
        log_hint
    );
    assert_eq!(
        vm.draft_cards[0].selected_agents[0].agent.software,
        AgentSoftware::Codex,
        "expected primary agent to remain Codex (log: {})",
        log_hint
    );
}

#[test]
fn arena_opponent_selector_only_lists_cross_provider_candidates() {
    let (mut log, log_path) =
        common::create_test_log("arena_opponent_selector_only_lists_cross_provider_candidates");

    let mut vm = common::build_view_model();

    let codex_primary = make_choice(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let codex_alt = make_choice(AgentSoftware::Codex, "gpt-5.1-codex", "GPT-5.1 Codex");
    let claude = make_choice(AgentSoftware::Claude, "opus", "Claude Opus 4.6");

    vm.available_models = vec![codex_primary.clone(), codex_alt, claude.clone()];
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].arena_mode_enabled = true;
    vm.draft_cards[0].selected_agents = vec![codex_primary, claude.clone()];
    vm.draft_cards[0].focus_element = CardFocusElement::ArenaOpponentModelSelector;

    vm.open_modal(ModalState::ModelSearch);

    let modal = vm
        .active_modal
        .as_ref()
        .unwrap_or_else(|| panic!("expected opponent selector modal to open"));
    let ModalType::AgentSelection { options, .. } = &modal.modal_type else {
        panic!("expected agent selection modal");
    };

    let visible_options = options
        .iter()
        .map(|option| format!("{}:{}", option.group_label, option.name))
        .collect::<Vec<_>>();
    let _ = writeln!(log, "visible_options={visible_options:?}");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    let primary_group = AgentSoftware::Codex.display_name();
    let opponent_group = AgentSoftware::Claude.display_name();
    assert!(
        options.iter().all(|option| option.group_label != primary_group),
        "opponent selector should hide same-provider candidates (log: {})",
        log_hint
    );
    assert!(
        options.iter().any(|option| option.group_label == opponent_group),
        "opponent selector should still offer cross-provider choices (log: {})",
        log_hint
    );
    assert!(
        options
            .iter()
            .any(|option| option.name == claude.display_name() && option.count > 0),
        "current cross-provider opponent should stay selected in the filtered picker (log: {})",
        log_hint
    );
}

#[test]
fn arena_toggle_rotates_distinct_pairs_across_reinitializations() {
    let (mut log, log_path) =
        common::create_test_log("arena_toggle_rotates_distinct_pairs_across_reinitializations");

    let mut vm = common::build_view_model();
    let codex = make_choice(AgentSoftware::Codex, "gpt-5.2-codex", "GPT-5.2 Codex");
    let claude = make_choice(AgentSoftware::Claude, "opus", "Claude Opus 4.6");
    let copilot = make_choice(
        AgentSoftware::Copilot,
        "gpt-5.1",
        "GitHub Copilot (GPT-5.1)",
    );
    vm.available_models = vec![claude.clone(), codex.clone(), copilot.clone()];

    let mut seen_pairs = std::collections::BTreeSet::new();
    for _ in 0..3 {
        vm.focus_element = DashboardFocusState::DraftTask(0);
        vm.draft_cards[0].arena_mode_enabled = false;
        vm.draft_cards[0].selected_agents = vec![codex.clone()];
        vm.draft_cards[0].focus_element = CardFocusElement::ArenaModeButton;

        let handled = vm.handle_keyboard_operation(
            KeyboardOperation::ActivateCurrentItem,
            &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert!(handled, "arena toggle should be handled");
        assert!(
            vm.draft_cards[0].arena_mode_enabled,
            "arena mode should be enabled"
        );

        let primary = vm.draft_cards[0].selected_agents[0].display_name();
        let opponent = vm.draft_cards[0]
            .arena_opponent
            .as_ref()
            .expect("arena opponent should exist")
            .display_name();
        writeln!(log, "pair={primary} vs {opponent}").expect("write log");
        seen_pairs.insert(format!("{primary} vs {opponent}"));
    }

    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert!(
        seen_pairs.len() > 1,
        "arena defaults should vary the visible pair across fresh initializations (log: {})",
        log_hint
    );
}
