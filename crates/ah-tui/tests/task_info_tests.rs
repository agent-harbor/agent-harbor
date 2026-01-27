// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for task info view model and modal behavior

use std::io::Write as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
        working_dir: Some(std::path::PathBuf::from("/workspaces/myrepo")),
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

    let now = Instant::now();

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
        description: Some("Task Description".into()),
        current_thought_index: 0,
        last_thought_update: now.checked_sub(Duration::from_secs(15)).unwrap(),
        created_at: now.checked_sub(Duration::from_secs(30)).unwrap(),
        last_relative_time_update: now,
        pr_info: None,
    }
}

#[test]
fn task_info_modal_contains_expected_lines() {
    let (mut _log, log_path) = create_test_log("task_info_modal_contains_expected_lines");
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

    // We now always render a full, labeled list of fields using an
    // aligned "Label : Value" layout. The hint line is rendered by the
    // view as a fixed footer, not as part of filtered_options.
    assert_eq!(texts.len(), 6);

    let (label0, value0) = texts[0].split_once(':').expect("label/value");
    assert_eq!(label0.trim_end(), "Working Dir");
    assert_eq!(value0.trim_start(), "/workspaces/myrepo");

    let (label1, value1) = texts[1].split_once(':').expect("label/value");
    assert_eq!(label1.trim_end(), "Repo");
    assert_eq!(value1.trim_start(), "github:blocksense/agent-harbor");

    let (label2, value2) = texts[2].split_once(':').expect("label/value");
    assert_eq!(label2.trim_end(), "Working branch");
    // Working branch comes from task.id (same as Keep modal's "Branch to Create")
    assert_eq!(value2.trim_start(), "task-1");

    let (label3, value3) = texts[3].split_once(':').expect("label/value");
    assert_eq!(label3.trim_end(), "Base branch");
    assert_eq!(value3.trim_start(), "feature/xyz");

    let (label4, value4) = texts[4].split_once(':').expect("label/value");
    assert_eq!(label4.trim_end(), "WorkingCopyMode");
    assert_eq!(value4.trim_start(), "Worktree");

    let (label5, value5) = texts[5].split_once(':').expect("label/value");
    assert_eq!(label5.trim_end(), "FS Snapshot mode");
    assert_eq!(value5.trim_start(), "btrfs");

    let _ = writeln!(
        _log,
        "Modal contains {} info lines as expected at {:?}",
        texts.len(),
        log_path
    );
}

#[test]
fn task_info_modal_falls_back_when_no_fields() {
    let (mut _log, _log_path) = create_test_log("task_info_modal_falls_back_when_no_fields");
    let mut vm = new_view_model();

    // Attach a card with empty info and no task working_dir
    let mut card = make_sample_task_card();
    card.info = TaskExecutionInfoViewModel::default();
    // Clear working_dir on task to test fallback for that field
    card.task.working_dir = None;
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

    // Even when no fields are populated we still render the full list
    // with "<not available>" placeholders for optional fields. The hint
    // line is rendered separately by the view.
    assert_eq!(texts.len(), 6);

    let (label0, value0) = texts[0].split_once(':').expect("label/value");
    assert_eq!(label0.trim_end(), "Working Dir");
    assert_eq!(value0.trim_start(), "<not available>");

    let (label1, value1) = texts[1].split_once(':').expect("label/value");
    assert_eq!(label1.trim_end(), "Repo");
    // Repo is hardcoded
    assert_eq!(value1.trim_start(), "github:blocksense/agent-harbor");

    let (label2, value2) = texts[2].split_once(':').expect("label/value");
    assert_eq!(label2.trim_end(), "Working branch");
    // Working branch comes from task.id which is always set
    assert_eq!(value2.trim_start(), "task-1");

    let (label3, value3) = texts[3].split_once(':').expect("label/value");
    assert_eq!(label3.trim_end(), "Base branch");
    assert_eq!(value3.trim_start(), "<not available>");

    let (label4, value4) = texts[4].split_once(':').expect("label/value");
    assert_eq!(label4.trim_end(), "WorkingCopyMode");
    assert_eq!(value4.trim_start(), "<not available>");

    let (label5, value5) = texts[5].split_once(':').expect("label/value");
    assert_eq!(label5.trim_end(), "FS Snapshot mode");
    assert_eq!(value5.trim_start(), "<not available>");
}

#[test]
fn keyboard_i_opens_task_info_for_focused_task() {
    let (mut _log, _log_path) = create_test_log("keyboard_i_opens_task_info_for_focused_task");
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
fn task_info_modal_scrolling_wraps_around() {
    let (mut _log, _log_path) = create_test_log("task_info_modal_scrolling_wraps_around");
    let mut vm = new_view_model();

    vm.task_cards.push(Arc::new(Mutex::new(make_sample_task_card())));

    assert!(vm.open_task_info_for_index(0));

    // Use the same mouse scroll messages as other modal tests, which
    // delegate to the modal navigation helpers under the hood.
    assert_eq!(vm.active_modal.as_ref().unwrap().selected_index, 0);

    let len = vm.active_modal.as_ref().unwrap().filtered_options.len();

    // Scroll down exactly len times; index should wrap back to 0.
    for _ in 0..len {
        vm.update(Msg::MouseScrollDown).unwrap();
    }
    assert_eq!(vm.active_modal.as_ref().unwrap().selected_index, 0);

    // Scroll up once from 0; index should wrap to the last item.
    vm.update(Msg::MouseScrollUp).unwrap();
    let last_index = len - 1;
    assert_eq!(vm.active_modal.as_ref().unwrap().selected_index, last_index);
}

#[test]
fn pressing_c_in_task_info_sets_status_message() {
    let (mut _log, _log_path) = create_test_log("pressing_c_in_task_info_sets_status_message");
    let mut vm = new_view_model();

    vm.task_cards.push(Arc::new(Mutex::new(make_sample_task_card())));

    assert!(vm.open_task_info_for_index(0));
    assert!(matches!(vm.modal_state, ModalState::TaskInfo));
    assert!(vm.status_bar.status_message.is_none());

    // Press 'c' to trigger copy-to-clipboard behaviour inside Task Info.
    let key = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::empty());
    let handled = vm.handle_key_event(key);

    assert!(handled, "Key event should be handled by Task Info modal");
    assert!(vm.status_bar.status_message.as_deref().unwrap_or("").contains("clipboard"));
}
