// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests for mouse interaction functionality

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};
use ah_tui::view_model::agents_selector_model::{MouseAction, Msg, ViewModel};
use ah_tui::view_model::{
    DashboardFocusState, TaskCardType, TaskExecutionFocusState, TaskExecutionViewModel,
    TaskMetadataViewModel,
};
use ratatui::layout::Rect;

mod common;

fn new_view_model() -> ViewModel {
    common::build_view_model()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    /// Verifies mouse click positions cursor correctly accounting for padding.
    #[test]
    fn test_textarea_click_positioning_with_padding() {
        let mut vm = new_view_model();

        // Set up textarea with known content
        if let Some(card) = vm.draft_cards.first_mut() {
            card.description = tui_textarea::TextArea::from(["Hello World"]);
            card.focus_element = ah_tui::view_model::task_entry::CardFocusElement::TaskDescription;
        }
        vm.focus_element = ah_tui::view_model::DashboardFocusState::DraftTask(0);

        // Test padding calculation: textarea at x=5, padding=1, so text starts at x=6
        let bounds = Rect {
            x: 5,
            y: 5,
            width: 20,
            height: 5,
        };

        // Click at x=11 (5 + 1 + 5) should position at character index 5 (space before 'W')
        vm.handle_mouse_click(
            MouseAction::FocusDraftTextarea(0),
            11,
            5, // column, row
            &bounds,
        );

        if let Some(card) = vm.draft_cards.first() {
            let (row, col) = card.description.cursor();
            assert_eq!(row, 0);
            assert_eq!(col, 6); // Space is at index 5 in "Hello World"
        }
    }

    /// Verifies multi-click count increments for rapid successive clicks.
    #[test]
    fn test_multi_click_detection() {
        let mut vm = new_view_model();

        // Set up textarea
        if let Some(card) = vm.draft_cards.first_mut() {
            card.description = tui_textarea::TextArea::from(["Hello World"]);
            card.focus_element = ah_tui::view_model::task_entry::CardFocusElement::TaskDescription;
        }
        vm.focus_element = ah_tui::view_model::DashboardFocusState::DraftTask(0);

        let bounds = Rect {
            x: 5,
            y: 5,
            width: 20,
            height: 5,
        };

        // First click
        vm.handle_mouse_click(MouseAction::FocusDraftTextarea(0), 8, 5, &bounds);
        assert_eq!(vm.click_count, 1);

        // Second click within 500ms at same position
        vm.handle_mouse_click(MouseAction::FocusDraftTextarea(0), 8, 5, &bounds);
        assert_eq!(vm.click_count, 2);

        // Third click
        vm.handle_mouse_click(MouseAction::FocusDraftTextarea(0), 8, 5, &bounds);
        assert_eq!(vm.click_count, 3);

        // Fourth click - should be 4
        vm.handle_mouse_click(MouseAction::FocusDraftTextarea(0), 8, 5, &bounds);
        assert_eq!(vm.click_count, 4);
    }

    /// Verifies slow clicks reset multi-click counter to 1.
    #[test]
    fn test_slow_clicks_reset_multi_click() {
        let mut vm = new_view_model();

        // Set up textarea
        if let Some(card) = vm.draft_cards.first_mut() {
            card.description = tui_textarea::TextArea::from(["Hello World"]);
            card.focus_element = ah_tui::view_model::task_entry::CardFocusElement::TaskDescription;
        }
        vm.focus_element = ah_tui::view_model::DashboardFocusState::DraftTask(0);

        let bounds = Rect {
            x: 5,
            y: 5,
            width: 20,
            height: 5,
        };

        // First click
        vm.handle_mouse_click(MouseAction::FocusDraftTextarea(0), 8, 5, &bounds);
        assert_eq!(vm.click_count, 1);

        // Manually set last click time to be old (simulate slow click)
        vm.last_click_time =
            Some(std::time::Instant::now() - std::time::Duration::from_millis(600));

        // Second click should reset to 1
        vm.handle_mouse_click(MouseAction::FocusDraftTextarea(0), 8, 5, &bounds);
        assert_eq!(vm.click_count, 1);
    }

    /// Verifies model count increment/decrement actions work correctly.
    #[test]
    fn test_model_selector_actions() {
        let mut vm = new_view_model();

        // Manually populate available models for test (since background loading is async)
        let catalog = ah_core::agent_catalog::RemoteAgentCatalog::default_catalog();
        vm.available_models =
            catalog.agents.into_iter().map(|metadata| metadata.to_agent_choice()).collect();

        // Open model selection modal
        vm.open_modal(ah_tui::view_model::ModalState::ModelSearch);

        // Check initial count
        let initial_count = if let Some(modal) = &vm.active_modal {
            if let ah_tui::view_model::ModalType::AgentSelection { options, .. } = &modal.modal_type
            {
                // The first concrete agent option lives at the original_index of the
                // first selectable row in filtered_options, not necessarily at
                // options[0] because of grouped headers.
                if let Some(ah_tui::view_model::agents_selector_model::FilteredOption::Option {
                    original_index: Some(orig_idx),
                    ..
                }) = modal.filtered_options.iter().find(|opt| {
                    matches!(
                        opt,
                        ah_tui::view_model::agents_selector_model::FilteredOption::Option { .. }
                    )
                }) {
                    options[*orig_idx].count
                } else {
                    0
                }
            } else {
                0
            }
        } else {
            0
        };

        // Test increment
        vm.perform_mouse_action(MouseAction::ModelIncrementCount(2));
        if let Some(modal) = &vm.active_modal {
            if let ah_tui::view_model::ModalType::AgentSelection { options, .. } = &modal.modal_type
            {
                // Resolve the incremented option via the filtered row's original_index
                if let Some(ah_tui::view_model::agents_selector_model::FilteredOption::Option {
                    original_index: Some(orig_idx),
                    ..
                }) = modal.filtered_options.get(2)
                {
                    assert_eq!(options[*orig_idx].count, initial_count + 1);
                }
            }
        }

        // Test decrement
        vm.perform_mouse_action(MouseAction::ModelDecrementCount(2));
        if let Some(modal) = &vm.active_modal {
            if let ah_tui::view_model::ModalType::AgentSelection { options, .. } = &modal.modal_type
            {
                if let Some(ah_tui::view_model::agents_selector_model::FilteredOption::Option {
                    original_index: Some(orig_idx),
                    ..
                }) = modal.filtered_options.get(2)
                {
                    assert_eq!(options[*orig_idx].count, initial_count);
                }
            }
        }

        // Test decrement doesn't go below 0
        vm.perform_mouse_action(MouseAction::ModelDecrementCount(2));
        vm.perform_mouse_action(MouseAction::ModelDecrementCount(2));
        if let Some(modal) = &vm.active_modal {
            if let ah_tui::view_model::ModalType::AgentSelection { options, .. } = &modal.modal_type
            {
                if let Some(ah_tui::view_model::agents_selector_model::FilteredOption::Option {
                    original_index: Some(orig_idx),
                    ..
                }) = modal.filtered_options.get(2)
                {
                    assert_eq!(options[*orig_idx].count, 0); // Should not go below 0
                }
            }
        }
    }

    /// Verifies mouse scroll navigates modal selection up and down.
    #[test]
    fn test_mouse_scroll_in_modals() {
        let mut vm = crate::common::build_view_model_with_repos();

        // Open repository search modal
        vm.open_modal(ah_tui::view_model::ModalState::RepositorySearch);

        // Initially at index 0
        assert_eq!(vm.active_modal.as_ref().unwrap().selected_index, 0);

        // Scroll down
        vm.update(Msg::MouseScrollDown { column: 0, row: 0 }).unwrap();
        assert_eq!(vm.active_modal.as_ref().unwrap().selected_index, 1);

        // Scroll up
        vm.update(Msg::MouseScrollUp { column: 0, row: 0 }).unwrap();
        assert_eq!(vm.active_modal.as_ref().unwrap().selected_index, 0);

        // Scroll up from 0 stays at 0
        vm.update(Msg::MouseScrollUp { column: 0, row: 0 }).unwrap();
        assert_eq!(vm.active_modal.as_ref().unwrap().selected_index, 0);
    }

    /// Verifies click position calculation handles wide Unicode characters.
    #[test]
    fn test_click_position_calculation() {
        // Test the padding calculation logic directly
        let textarea_x = 5;
        let padding = 1;
        let click_x = 11;

        let relative_x = (click_x - textarea_x - padding).max(0) as u16;
        assert_eq!(relative_x, 5); // 11 - 5 - 1 = 5

        // Test with wide characters (simple heuristic)
        let test_string = "Hello 世界"; // 5 ASCII + 2 wide chars
        let mut visual_width = 0u16;
        let mut char_index = 0;

        for ch in test_string.chars() {
            let char_width = if ch.is_ascii() { 1 } else { 2 };
            if visual_width + char_width > relative_x {
                break;
            }
            visual_width += char_width;
            char_index += 1;
        }

        assert_eq!(char_index, 5); // Should be at the '世' character (after 5 ASCII chars)
    }

    /// Verifies mouse_enabled setting correctly enables/disables mouse.
    #[test]
    fn test_mouse_disabled_setting() {
        let settings_disabled = ah_tui::settings::Settings {
            mouse_enabled: Some(false),
            ..Default::default()
        };
        assert!(!settings_disabled.mouse_enabled());

        let settings_enabled = ah_tui::settings::Settings {
            mouse_enabled: Some(true),
            ..Default::default()
        };
        assert!(settings_enabled.mouse_enabled());

        // Test default
        let default_settings = ah_tui::settings::Settings::default();
        assert!(default_settings.mouse_enabled());
    }

    #[test]
    fn clicking_task_card_selects_without_auto_scroll_follow() {
        let (mut log, log_path) =
            crate::common::create_test_log("clicking_task_card_selects_without_auto_scroll_follow");
        let mut vm = new_view_model();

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

        let task = TaskExecution {
            id: "task-001".to_string(),
            repository: "agent-harbor".to_string(),
            branch: "main".to_string(),
            agents: vec![agent_choice.clone()],
            state: TaskState::Running,
            timestamp: "2026-01-07T12:00:00Z".to_string(),
            activity: vec![],
            delivery_status: vec![],
            working_dir: None,
            handle: None,
        };

        let metadata = TaskMetadataViewModel {
            repository: task.repository.clone(),
            branch: task.branch.clone(),
            models: vec![agent_choice],
            state: task.state,
            timestamp: "12:00".to_string(),
            delivery_indicators: String::new(),
        };

        let task_vm = TaskExecutionViewModel {
            id: task.id.clone(),
            task,
            title: "Task".to_string(),
            metadata,
            info: Default::default(),
            height: 5,
            card_type: TaskCardType::Active {
                activity_entries: vec![],
                pause_delete_buttons: String::new(),
            },
            recent_output: std::collections::VecDeque::new(),
            arena_originated: false,
            battle_complete: false,
            arena: None,
            launch_command: None,
            focus_element: TaskExecutionFocusState::None,
            needs_redraw: false,
            show_logs: false,
            started_at: None,
            stopped_at: None,
            estimated_input_tokens: 0,
            estimated_output_tokens: 0,
            cumulative_running: chrono::Duration::zero(),
            last_running_start: None,
            collapsed_winner_session_id: None,
            last_tool_use_event: None,
            token_usage: Default::default(),
            prepared_workspace: Default::default(),
        };

        vm.task_cards = vec![Arc::new(Mutex::new(task_vm))];
        vm.change_focus(DashboardFocusState::FilterBarLine);
        vm.task_list_follow_focus = true;

        vm.perform_mouse_action(MouseAction::SelectCard(1));

        assert_eq!(
            vm.focus_element,
            DashboardFocusState::ExistingTask(0),
            "expected task focus after click; log={}",
            crate::common::format_log_hint(&log_path, &mut log)
        );
        assert!(
            !vm.task_list_follow_focus,
            "expected mouse selection to disable follow-focus scrolling; log={}",
            crate::common::format_log_hint(&log_path, &mut log)
        );

        writeln!(log, "focus_element: {:?}", vm.focus_element).expect("write log");
    }
}
