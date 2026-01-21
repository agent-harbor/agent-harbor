// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for task info view model and modal behavior

use std::io::Write as _;
use std::sync::{Arc, Mutex};

use ah_domain_types::task::{TaskExecution, TaskState};
use ah_tui::view_model::agents_selector_model::{Msg, ViewModel};
use ah_tui::view_model::task_execution::{
    TaskCardType, TaskExecutionFocusState, TaskExecutionInfoViewModel, TaskExecutionViewModel,
    TaskMetadataViewModel,
};
use ah_tui::view_model::{DashboardFocusState, ModalState, agents_selector_model::FilteredOption};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

mod common;

fn new_view_model() -> ViewModel {
    common::build_view_model()
}

fn create_test_log(test_name: &str) -> (std::fs::File, std::path::PathBuf) {
    crate::common::create_test_log(test_name)
}

fn make_sample_task_card() -> TaskExecutionViewModel {
    let task = TaskExecution {
        id: "task-1".to_string(),
        repository: "myorg/myrepo".to_string(),
        branch: "feature/xyz".to_string(),
        agents: Vec::new(),
        state: TaskState::Running,
        timestamp: "2025-01-01T00:00:00Z".to_string(),
        activity: Vec::new(),
        delivery_status: Vec::new(),
    };

    let metadata = TaskMetadataViewModel {
        repository: task.repository.clone(),
        branch: task.branch.clone(),
        models: Vec::new(),
        state: task.state,
        timestamp: task.timestamp.clone(),
        delivery_indicators: String::new(),
    };

    let info = TaskExecutionInfoViewModel {
        working_dir: Some("/workspaces/myrepo".to_string()),
        project_workspace: Some("myorg/myrepo".to_string()),
        source_branch: Some("feature/xyz".to_string()),
        target_branch: Some("main".to_string()),
        working_copy_mode: Some("Worktree".to_string()),
        fs_snapshot_mode: Some("btrfs".to_string()),
    };

    TaskExecutionViewModel {
        id: task.id.clone(),
        task,
        title: "Sample Task".to_string(),
        metadata,
        info,
        height: 6,
        card_type: TaskCardType::Active {
            activity_entries: Vec::new(),
            pause_delete_buttons: String::new(),
        },
        focus_element: TaskExecutionFocusState::None,
        needs_redraw: false,
    }
}

#[test]
fn task_info_modal_contains_expected_lines() {
    let (_log, mut log_path) = create_test_log("task_info_modal_contains_expected_lines");
    let mut vm = new_view_model();

    // Attach a sample task card so index 0 exists
    vm.task_cards.push(Arc::new(Mutex::new(make_sample_task_card())));

    let _ = writeln!(
        _log,
        "Created ViewModel with {} task cards",
        vm.task_cards.len()
    );

    assert!(vm.open_task_info_for_index(0));
    assert!(matches!(vm.modal_state, ModalState::TaskInfo));

    let modal = vm.active_modal.as_ref().expect("modal should be present");
    assert_eq!(modal.selected_index, 0);

    let texts: Vec<String> = modal
        .filtered_options
        .iter()
        .filter_map(|opt| match opt {
            FilteredOption::Option { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();

    assert_eq!(texts.len(), 6);
    assert_eq!(texts[0], "Working dir: /workspaces/myrepo");
    assert_eq!(texts[1], "Project / Workspace: myorg/myrepo");
    assert_eq!(texts[2], "Source branch: feature/xyz");
    assert_eq!(texts[3], "Target branch: main");
    assert_eq!(texts[4], "WorkingCopyMode: Worktree");
    assert_eq!(texts[5], "FS Snapshot mode: btrfs");

    let _ = writeln!(
        _log,
        "Modal contains {} info lines as expected at {:?}",
        texts.len(),
        log_path
    );
}

#[test]
fn task_info_modal_falls_back_when_no_fields() {
    let (_log, _log_path) = create_test_log("task_info_modal_falls_back_when_no_fields");
    let mut vm = new_view_model();

    // Attach a card with empty info
    let mut card = make_sample_task_card();
    card.info = TaskExecutionInfoViewModel::default();
    vm.task_cards.push(Arc::new(Mutex::new(card)));

    assert!(vm.open_task_info_for_index(0));
    assert!(matches!(vm.modal_state, ModalState::TaskInfo));

    let modal = vm.active_modal.as_ref().expect("modal should be present");
    let texts: Vec<String> = modal
        .filtered_options
        .iter()
        .filter_map(|opt| match opt {
            FilteredOption::Option { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();

    assert_eq!(texts.len(), 1);
    assert_eq!(texts[0], "No additional task information available.");
}

#[test]
fn keyboard_i_opens_task_info_for_focused_task() {
    let (_log, _log_path) = create_test_log("keyboard_i_opens_task_info_for_focused_task");
    let mut vm = new_view_model();

    vm.task_cards.push(Arc::new(Mutex::new(make_sample_task_card())));

    // Focus the first existing task card (index 0)
    vm.focus_element = DashboardFocusState::ExistingTask(0);

    let key = KeyEvent::new(KeyCode::Char('i'), KeyModifiers::empty());
    let handled = vm.handle_key_event(key);

    assert!(handled, "Key event should be handled by opening Task Info");
    assert!(matches!(vm.modal_state, ModalState::TaskInfo));
}

#[test]
fn task_info_modal_scrolling_clamps_at_bounds() {
    let (_log, _log_path) = create_test_log("task_info_modal_scrolling_clamps_at_bounds");
    let mut vm = new_view_model();

    vm.task_cards.push(Arc::new(Mutex::new(make_sample_task_card())));

    assert!(vm.open_task_info_for_index(0));

    // Use the same mouse scroll messages as other modal tests, which
    // delegate to the modal navigation helpers under the hood.
    assert_eq!(vm.active_modal.as_ref().unwrap().selected_index, 0);

    // Scroll down several times; index should stop at the last item (5)
    for _ in 0..10 {
        vm.update(Msg::MouseScrollDown).unwrap();
    }
    assert_eq!(vm.active_modal.as_ref().unwrap().selected_index, 5);

    // Scroll up several times; index should stop at 0
    for _ in 0..10 {
        vm.update(Msg::MouseScrollUp).unwrap();
    }
    assert_eq!(vm.active_modal.as_ref().unwrap().selected_index, 0);
}
