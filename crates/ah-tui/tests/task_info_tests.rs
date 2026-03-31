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
        working_dir: None,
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
        sandbox_profile: None,
        sandbox_detail: None,
        agent: None,
        model: None,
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
        token_usage: ah_tui::view_model::token_usage::TokenUsageVM::default(),
        collapsed_winner_session_id: None,
        last_tool_use_event: None,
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

    // New format has grouped fields with labels on top, tab-indented values below
    // Expected structure:
    // 1. ⚙ Working Copy Mode:              💾 FS Snapshot Mode:
    // 2. \tWorktree                          \tbtrfs
    // 3. (empty line)
    // 4. 📁 Working Directory:
    // 5. \t/workspaces/myrepo
    // 6. (empty line)
    // 7. [repo] Repo:
    // 8. \tmyorg/myrepo
    // 9. (empty line)
    // 10. [wrk] Working Branch:
    // 11. \tfeature/xyz
    // 12. (empty line)
    // 13. * Base Branch:
    // 14. \tmain{ESC_HINT}

    assert!(
        texts.len() >= 14,
        "Expected at least 14 lines, got {}",
        texts.len()
    );

    // Check Group 1: Sandbox Configuration (two-column: label on line 0, values on line 1)
    assert!(texts[0].contains("Working Copy Mode:"));
    assert!(texts[0].contains("FS Snapshot Mode:"));
    assert!(texts[1].starts_with('\t'));
    assert!(texts[1].contains("Worktree"));
    assert!(texts[1].contains("btrfs"));

    // Check spacing line
    assert_eq!(texts[2], "");

    // Check Group 3: Working Directory (label on line 3, value on line 4)
    assert!(texts[3].contains("Working Directory:"));
    assert!(texts[4].starts_with('\t'));
    assert!(texts[4].contains("/workspaces/myrepo"));

    // Check spacing line
    assert_eq!(texts[5], "");

    // Check Group 4: Repository Information (label/value pairs)
    assert!(texts[6].contains("Repo:"));
    assert!(texts[7].starts_with('\t'));
    assert!(texts[7].contains("myorg/myrepo"));

    assert_eq!(texts[8], "");

    assert!(texts[9].contains("Working Branch:"));
    assert!(texts[10].starts_with('\t'));
    assert!(texts[10].contains("task-1")); // Task ID is used for working branch

    assert_eq!(texts[11], "");

    assert!(texts[12].contains("*") && texts[12].contains("Base Branch:"));
    assert!(texts[13].starts_with('\t'));
    assert!(texts[13].contains("feature/xyz"));
    assert!(texts[13].contains("{ESC_HINT}"));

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

    // Attach a card with empty info
    let mut card = make_sample_task_card();
    card.id = "task-no-info".to_string();
    card.task.id = "task-no-info".to_string();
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

    // Even when no fields are populated we still render with "<not available>" placeholders
    // New format: 2 sandbox lines + spacing + 2 working dir lines + spacing + 2 repo lines + spacing + 2 working branch lines + spacing + 2 base branch lines = 14 lines
    assert!(texts.len() >= 14);

    // Check that all displayed values are "<not available>"
    // Line 0: ⚙ Working Copy Mode:              💾 FS Snapshot Mode:
    // Line 1: \t<not available> (both values, tab-indented)
    assert!(texts[1].starts_with('\t'));
    assert!(texts[1].contains("<not available>"));
    // Line 4: \t<not available> (working directory value, tab-indented)
    assert!(texts[4].starts_with('\t'));
    assert!(texts[4].contains("<not available>"));
    // Line 7: \t<not available> (repo value, tab-indented)
    assert!(texts[7].starts_with('\t'));
    assert!(texts[7].contains("<not available>"));
    // Line 10: Working Branch uses task ID, so it will show "task-no-info" even when other fields are missing
    assert!(texts[10].starts_with('\t'));
    assert!(texts[10].contains("task-no-info"));
    // Line 13: \t<not available>{ESC_HINT} (base branch value with hint, tab-indented)
    assert!(texts[13].starts_with('\t'));
    assert!(texts[13].contains("<not available>"));
    assert!(texts[13].contains("{ESC_HINT}"));
}

#[test]
fn task_info_modal_includes_sandbox_contract_when_available() {
    let (mut _log, _log_path) =
        create_test_log("task_info_modal_includes_sandbox_contract_when_available");
    let mut vm = new_view_model();

    let mut card = make_sample_task_card();
    card.info.sandbox_profile = Some("devcontainer".to_string());
    card.info.sandbox_detail =
        Some("devcontainer ref: .devcontainer/devcontainer.json".to_string());
    vm.task_cards.push(Arc::new(Mutex::new(card)));

    assert!(vm.open_task_info_for_index(0));

    let modal = vm.active_modal.as_ref().expect("modal should be present");
    let texts: Vec<String> = modal
        .filtered_options
        .iter()
        .filter_map(|opt| match opt {
            FilteredOption::Option { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();

    assert!(
        texts.iter().any(|line| line.contains("Sandbox Profile:")),
        "Task Info should render a sandbox-profile label when launch-contract metadata exists"
    );
    assert!(
        texts.iter().any(|line| line.contains("devcontainer")),
        "Task Info should surface the devcontainer contract for auditability"
    );
}

#[test]
fn task_info_modal_infers_devcontainer_contract_from_launch_command() {
    let (mut _log, _log_path) =
        create_test_log("task_info_modal_infers_devcontainer_contract_from_launch_command");
    let mut vm = new_view_model();

    let mut card = make_sample_task_card();
    card.info.sandbox_profile = None;
    card.info.sandbox_detail = None;
    card.launch_command = Some("ah agent start --sandbox --sandbox-type devcontainer".to_string());
    vm.task_cards.push(Arc::new(Mutex::new(card)));

    assert!(vm.open_task_info_for_index(0));

    let modal = vm.active_modal.as_ref().expect("modal should be present");
    let texts: Vec<String> = modal
        .filtered_options
        .iter()
        .filter_map(|opt| match opt {
            FilteredOption::Option { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();

    assert!(
        texts.iter().any(|line| line.contains("Sandbox Profile:")),
        "Task Info should render the sandbox section when the launch command carries sandbox flags"
    );
    assert!(
        texts.iter().any(|line| line.contains("devcontainer")),
        "Task Info should infer the devcontainer profile from the launch command when cached metadata is absent"
    );
    assert!(
        texts.iter().any(|line| line.contains("devcontainer requested")),
        "Task Info should surface a best-effort devcontainer detail from the launch command fallback"
    );
}

#[test]
fn task_info_modal_infers_vm_contract_from_launch_command() {
    let (mut _log, _log_path) =
        create_test_log("task_info_modal_infers_vm_contract_from_launch_command");
    let mut vm = new_view_model();

    let mut card = make_sample_task_card();
    card.info.sandbox_profile = None;
    card.info.sandbox_detail = None;
    card.launch_command =
        Some("ah agent start --sandbox --sandbox-type vm --allow-kvm".to_string());
    vm.task_cards.push(Arc::new(Mutex::new(card)));

    assert!(vm.open_task_info_for_index(0));

    let modal = vm.active_modal.as_ref().expect("modal should be present");
    let texts: Vec<String> = modal
        .filtered_options
        .iter()
        .filter_map(|opt| match opt {
            FilteredOption::Option { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();

    assert!(
        texts.iter().any(|line| line.contains("Sandbox Profile:")),
        "Task Info should render the sandbox section when the launch command carries vm flags"
    );
    assert!(
        texts.iter().any(|line| line.contains("vm")),
        "Task Info should infer the vm profile from the launch command when cached metadata is absent"
    );
    assert!(
        texts.iter().any(|line| line.contains("vm access: enabled")),
        "Task Info should infer the VM detail from the launch command when cached metadata is absent"
    );
}

#[test]
fn task_info_modal_prefers_workspace_contract_from_launch_command() {
    let (mut _log, _log_path) =
        create_test_log("task_info_modal_prefers_workspace_contract_from_launch_command");
    let mut vm = new_view_model();

    let mut card = make_sample_task_card();
    card.info.working_copy_mode = Some("in-place".to_string());
    card.info.fs_snapshot_mode = Some("disable".to_string());
    card.launch_command =
        Some("ah agent start --working-copy worktree --fs-snapshots git --sandbox".to_string());
    vm.task_cards.push(Arc::new(Mutex::new(card)));

    assert!(vm.open_task_info_for_index(0));

    let modal = vm.active_modal.as_ref().expect("modal should be present");
    let texts: Vec<String> = modal
        .filtered_options
        .iter()
        .filter_map(|opt| match opt {
            FilteredOption::Option { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();

    assert!(
        texts.iter().any(|line| line.contains("worktree")),
        "Task Info should prefer the actual launch-command working copy contract"
    );
    assert!(
        texts.iter().any(|line| line.contains("git")),
        "Task Info should prefer the actual launch-command snapshot contract"
    );
    assert!(
        !texts.iter().any(|line| line.contains("disable")),
        "Task Info should not keep stale snapshot defaults once launch-command metadata is available"
    );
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
        vm.update(Msg::MouseScrollDown { column: 0, row: 0 }).unwrap();
    }
    assert_eq!(vm.active_modal.as_ref().unwrap().selected_index, 0);

    // Scroll up once from 0; index should wrap to the last item.
    vm.update(Msg::MouseScrollUp { column: 0, row: 0 }).unwrap();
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

#[test]
fn task_info_modal_shows_agent_and_model() {
    let (mut _log, _log_path) = create_test_log("task_info_modal_shows_agent_and_model");
    let mut vm = new_view_model();

    // Create a task card with agent and model info
    let mut card = make_sample_task_card();
    card.info.agent = Some("claude".to_string());
    card.info.model = Some("sonnet-4.5".to_string());
    vm.task_cards.push(Arc::new(Mutex::new(card)));

    assert!(vm.open_task_info_for_index(0));

    let modal = vm.active_modal.as_ref().expect("modal should be present");
    let texts: Vec<String> = modal
        .filtered_options
        .iter()
        .filter_map(|opt| match opt {
            FilteredOption::Option { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();

    // Expected structure with agent/model:
    // 1. ⚙ Working Copy Mode:              💾 FS Snapshot Mode:
    // 2. \tWorktree                          \tbtrfs
    // 3. (empty line)
    // 4. 🤖 Agent:                          🧠 Model:
    // 5. \tclaude                            \tsonnet-4.5
    // 6. (empty line)
    // 7. 📁 Working Directory:
    // ... rest of fields

    // Check Agent/Model group exists (should be at index 3-5)
    assert!(texts[3].contains("🤖") && texts[3].contains("Agent:"));
    assert!(texts[3].contains("🧠") && texts[3].contains("Model:"));
    assert!(texts[4].starts_with('\t'));
    assert!(texts[4].contains("claude"));
    assert!(texts[4].contains("sonnet-4.5"));
    assert_eq!(texts[5], ""); // spacing line after agent/model

    let _ = writeln!(_log, "Agent and model fields displayed correctly");
}

#[test]
fn task_info_modal_uses_task_working_dir_over_info_working_dir() {
    let (mut _log, _log_path) = create_test_log("task_info_modal_uses_task_working_dir");
    let mut vm = new_view_model();

    // Create a task card with both task.working_dir and info.working_dir set
    let mut card = make_sample_task_card();
    card.task.working_dir = Some(std::path::PathBuf::from("/actual/task/working/dir"));
    card.info.working_dir = Some("/fallback/info/working/dir".to_string());
    vm.task_cards.push(Arc::new(Mutex::new(card)));

    assert!(vm.open_task_info_for_index(0));

    let modal = vm.active_modal.as_ref().expect("modal should be present");
    let texts: Vec<String> = modal
        .filtered_options
        .iter()
        .filter_map(|opt| match opt {
            FilteredOption::Option { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();

    // Find the working directory value line
    let working_dir_label_idx = texts
        .iter()
        .position(|t| t.contains("📁") && t.contains("Working Directory:"))
        .unwrap();
    let working_dir_value = &texts[working_dir_label_idx + 1];

    // Should use task.working_dir, not info.working_dir
    assert!(working_dir_value.contains("/actual/task/working/dir"));
    assert!(!working_dir_value.contains("/fallback/info/working/dir"));

    let _ = writeln!(
        _log,
        "Task working_dir takes precedence over info.working_dir"
    );
}

#[test]
fn task_info_modal_replaces_home_with_tilde() {
    let (mut _log, _log_path) = create_test_log("task_info_modal_replaces_home_with_tilde");
    let mut vm = new_view_model();

    // Get the home directory
    let home_dir = std::env::var("HOME").expect("HOME environment variable should be set");

    // Create a task card with a working directory in the home folder
    let mut card = make_sample_task_card();
    card.task.working_dir = Some(std::path::PathBuf::from(format!(
        "{}/projects/myproject",
        home_dir
    )));
    vm.task_cards.push(Arc::new(Mutex::new(card)));

    assert!(vm.open_task_info_for_index(0));

    let modal = vm.active_modal.as_ref().expect("modal should be present");
    let texts: Vec<String> = modal
        .filtered_options
        .iter()
        .filter_map(|opt| match opt {
            FilteredOption::Option { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();

    // Find the working directory value line
    let working_dir_label_idx = texts
        .iter()
        .position(|t| t.contains("📁") && t.contains("Working Directory:"))
        .unwrap();
    let working_dir_value = &texts[working_dir_label_idx + 1];

    // Should show ~ instead of full home path
    assert!(working_dir_value.contains("~/projects/myproject"));
    assert!(!working_dir_value.contains(&home_dir));

    let _ = writeln!(
        _log,
        "Home directory replaced with ~ in working directory path"
    );
}

#[test]
fn task_info_modal_working_branch_uses_task_id() {
    let (mut _log, _log_path) = create_test_log("task_info_modal_working_branch_uses_task_id");
    let mut vm = new_view_model();

    // Create a task card with a specific ID and source branch
    let mut card = make_sample_task_card();
    card.id = "unique-task-id-12345".to_string();
    card.task.id = "unique-task-id-12345".to_string();
    card.info.source_branch = Some("main".to_string());
    vm.task_cards.push(Arc::new(Mutex::new(card)));

    assert!(vm.open_task_info_for_index(0));

    let modal = vm.active_modal.as_ref().expect("modal should be present");
    let texts: Vec<String> = modal
        .filtered_options
        .iter()
        .filter_map(|opt| match opt {
            FilteredOption::Option { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();

    // Find Working Branch and Base Branch lines
    let working_branch_label_idx =
        texts.iter().position(|t| t.contains("Working Branch:")).unwrap();
    let working_branch_value = &texts[working_branch_label_idx + 1];

    let base_branch_label_idx = texts
        .iter()
        .position(|t| t.contains("*") && t.contains("Base Branch:"))
        .unwrap();
    let base_branch_value = &texts[base_branch_label_idx + 1];

    // Working Branch should show task ID
    assert!(working_branch_value.contains("unique-task-id-12345"));

    // Base Branch should show source_branch
    assert!(base_branch_value.contains("main"));

    let _ = writeln!(
        _log,
        "Working Branch uses task ID, Base Branch uses source_branch"
    );
}

#[test]
fn task_info_modal_handles_missing_agent_and_model() {
    let (mut _log, _log_path) = create_test_log("task_info_modal_handles_missing_agent_and_model");
    let mut vm = new_view_model();

    // Create a task card without agent and model info
    let mut card = make_sample_task_card();
    card.info.agent = None;
    card.info.model = None;
    vm.task_cards.push(Arc::new(Mutex::new(card)));

    assert!(vm.open_task_info_for_index(0));

    let modal = vm.active_modal.as_ref().expect("modal should be present");
    let texts: Vec<String> = modal
        .filtered_options
        .iter()
        .filter_map(|opt| match opt {
            FilteredOption::Option { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();

    // When agent/model are None, the Agent/Model group should not be present
    // Structure should be:
    // 1. ⚙ Working Copy Mode:              💾 FS Snapshot Mode:
    // 2. \tWorktree                          \tbtrfs
    // 3. (empty line)
    // 4. 📁 Working Directory: (NOT Agent/Model)

    assert!(texts[3].contains("📁") && texts[3].contains("Working Directory:"));
    assert!(!texts.iter().any(|t| t.contains("🤖") && t.contains("Agent:")));

    let _ = writeln!(
        _log,
        "Modal correctly omits Agent/Model section when not present"
    );
}

#[test]
fn task_info_modal_two_column_layout() {
    let (mut _log, _log_path) = create_test_log("task_info_modal_two_column_layout");
    let mut vm = new_view_model();

    let mut card = make_sample_task_card();
    card.info.agent = Some("claude".to_string());
    card.info.model = Some("sonnet".to_string());
    vm.task_cards.push(Arc::new(Mutex::new(card)));

    assert!(vm.open_task_info_for_index(0));

    let modal = vm.active_modal.as_ref().expect("modal should be present");
    let texts: Vec<String> = modal
        .filtered_options
        .iter()
        .filter_map(|opt| match opt {
            FilteredOption::Option { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();

    // Verify two-column layout for Group 1 (Sandbox Configuration)
    let sandbox_label_line = &texts[0];
    assert!(sandbox_label_line.contains("⚙"));
    assert!(sandbox_label_line.contains("Working Copy Mode:"));
    assert!(sandbox_label_line.contains("💾"));
    assert!(sandbox_label_line.contains("FS Snapshot Mode:"));

    let sandbox_value_line = &texts[1];
    assert!(sandbox_value_line.starts_with('\t'));
    assert!(sandbox_value_line.contains("Worktree"));
    assert!(sandbox_value_line.contains("btrfs"));

    // Verify two-column layout for Group 2 (Agent/Model)
    let agent_label_line = &texts[3];
    assert!(agent_label_line.contains("🤖"));
    assert!(agent_label_line.contains("Agent:"));
    assert!(agent_label_line.contains("🧠"));
    assert!(agent_label_line.contains("Model:"));

    let agent_value_line = &texts[4];
    assert!(agent_value_line.starts_with('\t'));
    assert!(agent_value_line.contains("claude"));
    assert!(agent_value_line.contains("sonnet"));

    let _ = writeln!(
        _log,
        "Two-column layouts verified for sandbox and agent/model groups"
    );
}

#[test]
fn task_info_modal_esc_closes_modal() {
    let (mut _log, _log_path) = create_test_log("task_info_modal_esc_closes_modal");
    let mut vm = new_view_model();

    vm.task_cards.push(Arc::new(Mutex::new(make_sample_task_card())));

    assert!(vm.open_task_info_for_index(0));
    assert!(matches!(vm.modal_state, ModalState::TaskInfo));

    // Press Esc to close the modal
    let key = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
    let handled = vm.handle_key_event(key);

    assert!(handled, "Esc key should be handled");
    assert!(
        matches!(vm.modal_state, ModalState::None),
        "Modal should be closed"
    );

    let _ = writeln!(_log, "Esc key successfully closes Task Info modal");
}
