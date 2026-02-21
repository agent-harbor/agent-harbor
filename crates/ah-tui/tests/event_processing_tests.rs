// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for TUI functionality organized by topic
//!
//! This file contains tests organized by functional area:
//! - Task Events: SessionEvent processing and activity line generation

mod common;

use ah_core::{
    BranchesEnumerator, DefaultWorkspaceTermsEnumerator, LogLevel, RepositoriesEnumerator,
    SessionEvent, TaskManager, WorkspaceFilesEnumerator, WorkspaceTermsEnumerator,
};
use ah_domain_types::{AgentSoftware, AgentSoftwareBuild, TaskState, task::ToolStatus};
use ah_repo::VcsRepo;
use ah_rest_mock_client::MockRestClient;
use ah_tui::settings::Settings;
use ah_tui::view_model::{AgentActivityRow, TaskCardType, TaskExecutionFocusState, ViewModel};
use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};
use chrono::Utc;
use std::sync::Arc;

use ah_tui::tui_config::TuiConfig;

#[cfg(test)]
mod event_processing_tests {
    use super::*;
    use std::io::Write;

    // Helper function to create a test ViewModel with a running task
    fn create_test_view_model_with_active_task() -> ViewModel {
        let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
            Arc::new(VcsRepo::new(std::path::Path::new(".")).unwrap());
        let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
            Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
        let workspace_terms: Arc<dyn WorkspaceTermsEnumerator> = Arc::new(
            DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
        );
        let task_manager: Arc<dyn TaskManager> = Arc::new(MockRestClient::new());
        let mock_client = MockRestClient::new();
        let repositories_enumerator: Arc<dyn RepositoriesEnumerator> =
            Arc::new(ah_core::RemoteRepositoriesEnumerator::new(
                mock_client.clone(),
                "http://test".to_string(),
            ));
        let branches_enumerator: Arc<dyn BranchesEnumerator> = Arc::new(
            ah_core::RemoteBranchesEnumerator::new(mock_client, "http://test".to_string()),
        );
        let agents_enumerator: Arc<dyn ah_core::AgentsEnumerator> =
            Arc::new(ah_core::agent_catalog::MockAgentsEnumerator::new(
                ah_domain_types::AgentCatalog::empty(),
            ));
        let settings = Settings {
            active_sessions_activity_rows: Some(3),
            ..Default::default()
        }; // Set activity rows for testing

        let (ui_tx, _ui_rx) = crossbeam_channel::unbounded();

        let mut vm = ViewModel::new_with_background_loading_and_current_repo(
            workspace_files,
            workspace_workflows,
            workspace_terms,
            task_manager,
            repositories_enumerator,
            branches_enumerator,
            agents_enumerator,
            settings,
            TuiConfig::default(),
            None,
            ui_tx,
        );

        // Add a test active task card manually
        use ah_domain_types::{TaskExecution, TaskState};
        let test_task = TaskExecution {
            id: "test_task_1".to_string(),
            repository: "test/repo".to_string(),
            branch: "main".to_string(),
            agents: vec![ah_domain_types::AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "sonnet".to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
            }],
            state: TaskState::Running,
            timestamp: "2024-01-01T12:00:00Z".to_string(),
            activity: vec![],
            delivery_status: vec![],
            working_dir: None,
        };

        use ah_tui::view_model::{
            TaskCardType, TaskExecutionInfoViewModel, TaskExecutionViewModel, TaskMetadataViewModel,
        };
        let test_card = TaskExecutionViewModel {
            id: "test_task_1".to_string(),
            task: test_task,
            title: "Test Active Task".to_string(),
            metadata: TaskMetadataViewModel {
                repository: "test/repo".to_string(),
                branch: "main".to_string(),
                models: vec![ah_domain_types::AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Claude,
                        version: "latest".to_string(),
                    },
                    model: "sonnet".to_string(),
                    count: 1,
                    settings: std::collections::HashMap::new(),
                    display_name: Some("Claude Latest".to_string()),
                    acp_stdio_launch_command: None,
                }],
                state: ah_domain_types::TaskState::Running,
                timestamp: "2024-01-01T12:00:00Z".to_string(),
                delivery_indicators: "".to_string(),
            },
            info: TaskExecutionInfoViewModel::default(),
            height: 10,
            card_type: TaskCardType::Active {
                activity_entries: vec![],
                pause_delete_buttons: "Pause | Delete".to_string(),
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
        };

        vm.task_cards.push(std::sync::Arc::new(std::sync::Mutex::new(test_card)));
        vm
    }

    /// Verifies Thought events create AgentThought activity entries.
    #[test]
    fn agent_thought_events_create_activity_entries() {
        let mut vm = create_test_view_model_with_active_task();

        // Send a thought event
        let thought_event = SessionEvent::Thought {
            thought: "Analyzing the codebase structure".to_string(),
            reasoning: None,
            ts: Utc::now(),
        };

        vm.process_task_event("test_task_1", thought_event);

        // Check that the activity entry was created
        let task_card = vm.task_cards.first().unwrap();
        let card_guard = task_card.lock().unwrap();
        if let TaskCardType::Active {
            activity_entries, ..
        } = &card_guard.card_type
        {
            assert_eq!(activity_entries.len(), 1);
            match &activity_entries[0] {
                AgentActivityRow::AgentThought { thought } => {
                    assert_eq!(thought, "Analyzing the codebase structure");
                }
                _ => panic!("Expected AgentThought activity entry"),
            }
        } else {
            panic!("Expected Active task card type");
        }
    }

    /// Verifies FileEdit events create AgentEdit activity entries.
    #[test]
    fn file_edit_events_create_activity_entries() {
        let mut vm = create_test_view_model_with_active_task();

        // Send a file edit event
        let file_edit_event = SessionEvent::FileEdit {
            file_path: "src/main.rs".to_string(),
            lines_added: 10,
            lines_removed: 5,
            description: Some("Added error handling".to_string()),
            ts: Utc::now(),
        };

        vm.process_task_event("test_task_1", file_edit_event);

        // Check that the activity entry was created
        let task_card = vm.task_cards.first().unwrap();
        let card_guard = task_card.lock().unwrap();
        if let TaskCardType::Active {
            activity_entries, ..
        } = &card_guard.card_type
        {
            assert_eq!(activity_entries.len(), 1);
            match &activity_entries[0] {
                AgentActivityRow::AgentEdit {
                    file_path,
                    lines_added,
                    lines_removed,
                    description,
                } => {
                    assert_eq!(file_path, "src/main.rs");
                    assert_eq!(*lines_added, 10);
                    assert_eq!(*lines_removed, 5);
                    assert_eq!(description, &Some("Added error handling".to_string()));
                }
                _ => panic!("Expected AgentEdit activity entry"),
            }
        } else {
            panic!("Expected Active task card type");
        }
    }

    /// Verifies ToolUse events create ToolUse activity entries.
    #[test]
    fn tool_use_events_create_initial_activity_entries() {
        let mut vm = create_test_view_model_with_active_task();

        // Send a tool use event
        let tool_use_event = SessionEvent::ToolUse {
            tool_name: "run_terminal_cmd".to_string(),
            tool_args: serde_json::json!({"command": "ls -la"}),
            tool_execution_id: "tool_exec_123".to_string(),
            status: ToolStatus::Started,
            ts: Utc::now(),
        };

        vm.process_task_event("test_task_1", tool_use_event);

        // Check that the activity entry was created
        let task_card = vm.task_cards.first().unwrap();
        let card_guard = task_card.lock().unwrap();
        if let TaskCardType::Active {
            activity_entries, ..
        } = &card_guard.card_type
        {
            assert_eq!(activity_entries.len(), 1);
            match &activity_entries[0] {
                AgentActivityRow::ToolUse {
                    tool_name,
                    tool_execution_id,
                    last_line,
                    completed,
                    status,
                    pipeline: _,
                    start_time: _,
                    end_time: _,
                } => {
                    assert_eq!(tool_name, "run_terminal_cmd");
                    assert_eq!(tool_execution_id, "tool_exec_123");
                    assert_eq!(*last_line, None); // Initially no output
                    assert!(!*completed);
                    assert_eq!(*status, ToolStatus::Started);
                }
                _ => panic!("Expected ToolUse activity entry"),
            }
        } else {
            panic!("Expected Active task card type");
        }
    }

    /// Verifies Log events update existing ToolUse entry last_line.
    #[test]
    fn log_events_update_existing_tool_use_entries() {
        let mut vm = create_test_view_model_with_active_task();

        // First, create a tool use entry
        let tool_use_event = SessionEvent::ToolUse {
            tool_name: "run_terminal_cmd".to_string(),
            tool_args: serde_json::json!({"command": "ls -la"}),
            tool_execution_id: "tool_exec_123".to_string(),
            status: ToolStatus::Started,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", tool_use_event);

        // Then send a log event for the same tool execution
        let log_event = SessionEvent::Log {
            level: LogLevel::Info,
            message: "Found 42 files in directory".to_string(),
            tool_execution_id: Some("tool_exec_123".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", log_event);

        // Check that the tool use entry was updated with the log message
        let task_card = vm.task_cards.first().unwrap();
        let card_guard = task_card.lock().unwrap();
        if let TaskCardType::Active {
            activity_entries, ..
        } = &card_guard.card_type
        {
            assert_eq!(activity_entries.len(), 1);
            match &activity_entries[0] {
                AgentActivityRow::ToolUse {
                    tool_name,
                    tool_execution_id,
                    last_line,
                    completed,
                    status,
                    pipeline: _,
                    start_time: _,
                    end_time: _,
                } => {
                    assert_eq!(tool_name, "run_terminal_cmd");
                    assert_eq!(tool_execution_id, "tool_exec_123");
                    assert_eq!(last_line, &Some("Found 42 files in directory".to_string()));
                    assert!(!*completed);
                    assert_eq!(*status, ToolStatus::Started);
                }
                _ => panic!("Expected ToolUse activity entry"),
            }
        }
    }

    /// Verifies ToolResult events mark ToolUse entries as completed.
    #[test]
    fn tool_result_events_complete_tool_use_entries() {
        let mut vm = create_test_view_model_with_active_task();

        // First, create a tool use entry
        let tool_use_event = SessionEvent::ToolUse {
            tool_name: "run_terminal_cmd".to_string(),
            tool_args: serde_json::json!({"command": "ls -la"}),
            tool_execution_id: "tool_exec_123".to_string(),
            status: ToolStatus::Started,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", tool_use_event);

        // Send a log event to add some output
        let log_event = SessionEvent::Log {
            level: LogLevel::Info,
            message: "Command completed successfully".to_string(),
            tool_execution_id: Some("tool_exec_123".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", log_event);

        // Then send the tool result
        let tool_result_event = SessionEvent::ToolResult {
            tool_name: "run_terminal_cmd".to_string(),
            tool_output: "total 42\ndrwxr-xr-x  5 user  staff   160 Jan  1 12:00 .\n..."
                .to_string(),
            tool_execution_id: "tool_exec_123".to_string(),
            status: ToolStatus::Completed,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", tool_result_event);

        // Check that the tool use entry was marked as completed
        let task_card = vm.task_cards.first().unwrap();
        let card_guard = task_card.lock().unwrap();
        if let TaskCardType::Active {
            activity_entries, ..
        } = &card_guard.card_type
        {
            assert_eq!(activity_entries.len(), 1);
            match &activity_entries[0] {
                AgentActivityRow::ToolUse {
                    tool_name,
                    tool_execution_id,
                    last_line,
                    completed,
                    status,
                    pipeline: _,
                    start_time: _,
                    end_time: _,
                } => {
                    assert_eq!(tool_name, "run_terminal_cmd");
                    assert_eq!(tool_execution_id, "tool_exec_123");
                    // Should still have the log message as last_line
                    assert_eq!(
                        last_line,
                        &Some("Command completed successfully".to_string())
                    );
                    assert!(*completed);
                    assert_eq!(*status, ToolStatus::Completed);
                }
                _ => panic!("Expected ToolUse activity entry"),
            }
        }
    }

    /// Verifies activity entries are trimmed to max_rows setting.
    #[test]
    fn activity_lines_respect_max_rows_setting() {
        let mut vm = create_test_view_model_with_active_task();

        // Send multiple thought events (more than the 3-row limit)
        for i in 1..=5 {
            let thought_event = SessionEvent::Thought {
                thought: format!("Thought number {}", i),
                reasoning: None,
                ts: Utc::now(),
            };
            vm.process_task_event("test_task_1", thought_event);
        }

        // Check that only the most recent 3 activities are kept
        let task_card = vm.task_cards.first().unwrap();
        let card_guard = task_card.lock().unwrap();
        if let TaskCardType::Active {
            activity_entries, ..
        } = &card_guard.card_type
        {
            assert_eq!(activity_entries.len(), 3);

            // Should have thoughts 3, 4, 5 (most recent)
            match &activity_entries[0] {
                AgentActivityRow::AgentThought { thought } => {
                    assert_eq!(thought, "Thought number 3")
                }
                _ => panic!("Expected AgentThought"),
            }
            match &activity_entries[1] {
                AgentActivityRow::AgentThought { thought } => {
                    assert_eq!(thought, "Thought number 4")
                }
                _ => panic!("Expected AgentThought"),
            }
            match &activity_entries[2] {
                AgentActivityRow::AgentThought { thought } => {
                    assert_eq!(thought, "Thought number 5")
                }
                _ => panic!("Expected AgentThought"),
            }
        }
    }

    /// Verifies Log events for unknown tool execution IDs are ignored.
    #[test]
    fn log_events_for_unknown_tool_execution_are_ignored() {
        let mut vm = create_test_view_model_with_active_task();

        // Send a log event for a tool execution that doesn't exist
        let log_event = SessionEvent::Log {
            level: LogLevel::Info,
            message: "This should be ignored".to_string(),
            tool_execution_id: Some("nonexistent_tool_exec".to_string()),
            ts: Utc::now(),
        };

        vm.process_task_event("test_task_1", log_event);

        // Check that no activity entries were created
        let task_card = vm.task_cards.first().unwrap();
        let card_guard = task_card.lock().unwrap();
        if let TaskCardType::Active {
            activity_entries, ..
        } = &card_guard.card_type
        {
            assert_eq!(activity_entries.len(), 0);
        }
    }

    /// Verifies ToolResult events for unknown tool execution IDs are ignored.
    #[test]
    fn tool_result_events_for_unknown_tool_execution_are_ignored() {
        let mut vm = create_test_view_model_with_active_task();

        // Send a tool result event for a tool execution that doesn't exist
        let tool_result_event = SessionEvent::ToolResult {
            tool_name: "unknown_tool".to_string(),
            tool_output: "Some output".to_string(),
            tool_execution_id: "nonexistent_tool_exec".to_string(),
            status: ToolStatus::Completed,
            ts: Utc::now(),
        };

        vm.process_task_event("test_task_1", tool_result_event);

        // Check that no activity entries were created
        let task_card = vm.task_cards.first().unwrap();
        let card_guard = task_card.lock().unwrap();
        if let TaskCardType::Active {
            activity_entries, ..
        } = &card_guard.card_type
        {
            assert_eq!(activity_entries.len(), 0);
        }
    }

    /// Verifies Log events without tool_execution_id create AgentThought entries.
    #[test]
    fn log_events_without_tool_execution_id_create_activity_entries() {
        let mut vm = create_test_view_model_with_active_task();

        // Send a log event without tool_execution_id
        let log_event = SessionEvent::Log {
            level: LogLevel::Info,
            message: "General log message".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        };

        vm.process_task_event("test_task_1", log_event);

        // Check that an activity entry was created
        let task_card = vm.task_cards.first().unwrap();
        let card_guard = task_card.lock().unwrap();
        if let TaskCardType::Active {
            activity_entries, ..
        } = &card_guard.card_type
        {
            assert_eq!(activity_entries.len(), 1);
            match &activity_entries[0] {
                AgentActivityRow::AgentThought { thought } => {
                    assert_eq!(thought, "General log message");
                }
                _ => panic!("Expected AgentThought activity entry"),
            }
        }
    }

    /// Verifies events for unknown task IDs are ignored.
    #[test]
    fn events_for_unknown_task_ids_are_ignored() {
        let mut vm = create_test_view_model_with_active_task();

        // Send an event for a task that doesn't exist in the view model
        let thought_event = SessionEvent::Thought {
            thought: "This should be ignored".to_string(),
            reasoning: None,
            ts: Utc::now(),
        };

        vm.process_task_event("unknown_task_id", thought_event);

        // Check that no activity entries were created for our known task
        let task_card = vm.task_cards.first().unwrap();
        let card_guard = task_card.lock().unwrap();
        if let TaskCardType::Active {
            activity_entries, ..
        } = &card_guard.card_type
        {
            assert_eq!(activity_entries.len(), 0);
        }
    }

    /// Verifies events for draft tasks are ignored without panic.
    #[test]
    fn events_for_draft_tasks_are_ignored() {
        let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
            Arc::new(VcsRepo::new(std::path::Path::new(".")).unwrap());
        let workspace_workflows = Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
        let workspace_terms: Arc<dyn WorkspaceTermsEnumerator> = Arc::new(
            DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
        );
        let task_manager = Arc::new(MockRestClient::new());
        let mock_client = MockRestClient::new();
        let repositories_enumerator: Arc<dyn RepositoriesEnumerator> =
            Arc::new(ah_core::RemoteRepositoriesEnumerator::new(
                mock_client.clone(),
                "http://test".to_string(),
            ));
        let branches_enumerator: Arc<dyn BranchesEnumerator> = Arc::new(
            ah_core::RemoteBranchesEnumerator::new(mock_client, "http://test".to_string()),
        );
        let agents_enumerator: Arc<dyn ah_core::AgentsEnumerator> =
            Arc::new(ah_core::agent_catalog::MockAgentsEnumerator::new(
                ah_domain_types::AgentCatalog::empty(),
            ));
        let settings = Settings::default();

        let (ui_tx, _ui_rx) = crossbeam_channel::unbounded();

        let mut vm = ViewModel::new_with_background_loading_and_current_repo(
            workspace_files,
            workspace_workflows,
            workspace_terms,
            task_manager,
            repositories_enumerator,
            branches_enumerator,
            agents_enumerator,
            settings,
            TuiConfig::default(),
            None,
            ui_tx,
        );

        // The MockTaskManager creates draft cards, so we should have at least one
        assert!(!vm.draft_cards.is_empty());

        // Send an event for the draft task
        let thought_event = SessionEvent::Thought {
            thought: "This should be ignored for draft tasks".to_string(),
            reasoning: None,
            ts: Utc::now(),
        };

        vm.process_task_event("draft_001", thought_event);

        // The event should be ignored (no activity processing for draft tasks)
        // This test just verifies that no panic occurs and processing continues
    }

    /// Verifies multiple concurrent tool executions are tracked separately.
    #[test]
    fn multiple_tool_executions_are_handled_correctly() {
        let mut vm = create_test_view_model_with_active_task();

        // Start two different tool executions
        let tool1_event = SessionEvent::ToolUse {
            tool_name: "run_terminal_cmd".to_string(),
            tool_args: serde_json::json!({"command": "ls"}),
            tool_execution_id: "tool_exec_1".to_string(),
            status: ToolStatus::Started,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", tool1_event);

        let tool2_event = SessionEvent::ToolUse {
            tool_name: "search_codebase".to_string(),
            tool_args: serde_json::json!({"query": "function"}),
            tool_execution_id: "tool_exec_2".to_string(),
            status: ToolStatus::Started,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", tool2_event);

        // Send log events for each tool
        let log1_event = SessionEvent::Log {
            level: LogLevel::Info,
            message: "Listing directory contents".to_string(),
            tool_execution_id: Some("tool_exec_1".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", log1_event);

        let log2_event = SessionEvent::Log {
            level: LogLevel::Info,
            message: "Searching for functions".to_string(),
            tool_execution_id: Some("tool_exec_2".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", log2_event);

        // Check that both tools have their respective log messages
        let task_card = vm.task_cards.first().unwrap();
        let card_guard = task_card.lock().unwrap();
        if let TaskCardType::Active {
            activity_entries, ..
        } = &card_guard.card_type
        {
            assert_eq!(activity_entries.len(), 2);

            // Find the tool entries (order may vary)
            let tool1_entry = activity_entries.iter().find(|entry| {
                matches!(entry, AgentActivityRow::ToolUse { tool_execution_id, .. } if tool_execution_id == "tool_exec_1")
            });
            let tool2_entry = activity_entries.iter().find(|entry| {
                matches!(entry, AgentActivityRow::ToolUse { tool_execution_id, .. } if tool_execution_id == "tool_exec_2")
            });

            assert!(tool1_entry.is_some());
            assert!(tool2_entry.is_some());

            if let AgentActivityRow::ToolUse { last_line, .. } = tool1_entry.unwrap() {
                assert_eq!(last_line, &Some("Listing directory contents".to_string()));
            }
            if let AgentActivityRow::ToolUse { last_line, .. } = tool2_entry.unwrap() {
                assert_eq!(last_line, &Some("Searching for functions".to_string()));
            }
        }
    }

    /// Verifies ToolResult uses first line of output when no log received.
    #[test]
    fn tool_result_overwrites_log_message_when_no_log_received() {
        let mut vm = create_test_view_model_with_active_task();

        // Start a tool execution
        let tool_use_event = SessionEvent::ToolUse {
            tool_name: "run_terminal_cmd".to_string(),
            tool_args: serde_json::json!({"command": "ls -la"}),
            tool_execution_id: "tool_exec_123".to_string(),
            status: ToolStatus::Started,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", tool_use_event);

        // Send tool result directly without any log events
        let tool_result_event = SessionEvent::ToolResult {
            tool_name: "run_terminal_cmd".to_string(),
            tool_output: "total 42\ndrwxr-xr-x  5 user  staff   160 Jan  1 12:00 .".to_string(),
            tool_execution_id: "tool_exec_123".to_string(),
            status: ToolStatus::Completed,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", tool_result_event);

        // Check that the last_line contains the first line of tool_output
        let task_card = vm.task_cards.first().unwrap();
        let card_guard = task_card.lock().unwrap();
        if let TaskCardType::Active {
            activity_entries, ..
        } = &card_guard.card_type
        {
            assert_eq!(activity_entries.len(), 1);
            match &activity_entries[0] {
                AgentActivityRow::ToolUse {
                    last_line,
                    completed,
                    ..
                } => {
                    assert_eq!(last_line, &Some("total 42".to_string()));
                    assert!(*completed);
                }
                _ => panic!("Expected ToolUse activity entry"),
            }
        }
    }

    /// Verifies Status events do not create activity entries.
    #[test]
    fn status_events_do_not_create_activity_entries_but_log_events_do() {
        let mut vm = create_test_view_model_with_active_task();

        // Send a status event that should NOT create activity entries
        let status_event = SessionEvent::Status {
            status: TaskState::Running,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", status_event);

        let log_without_tool_id = SessionEvent::Log {
            level: LogLevel::Info,
            message: "General status message".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", log_without_tool_id);

        // Check that only the log event created an activity entry (status events don't)
        let task_card = vm.task_cards.first().unwrap();
        let card_guard = task_card.lock().unwrap();
        if let TaskCardType::Active {
            activity_entries, ..
        } = &card_guard.card_type
        {
            assert_eq!(activity_entries.len(), 1);
            match &activity_entries[0] {
                AgentActivityRow::AgentThought { thought } => {
                    assert_eq!(thought, "General status message");
                }
                _ => panic!("Expected AgentThought activity entry"),
            }
        }
    }

    /// Verifies failed ToolResult sets status to Failed.
    #[test]
    fn failed_tool_result_updates_status_correctly() {
        let mut vm = create_test_view_model_with_active_task();

        // Start a tool execution
        let tool_use_event = SessionEvent::ToolUse {
            tool_name: "run_terminal_cmd".to_string(),
            tool_args: serde_json::json!({"command": "invalid_command"}),
            tool_execution_id: "tool_exec_456".to_string(),
            status: ToolStatus::Started,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", tool_use_event);

        // Send a failed tool result
        let tool_result_event = SessionEvent::ToolResult {
            tool_name: "run_terminal_cmd".to_string(),
            tool_output: "bash: invalid_command: command not found".to_string(),
            tool_execution_id: "tool_exec_456".to_string(),
            status: ToolStatus::Failed,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", tool_result_event);

        // Check that the tool entry shows failed status
        let task_card = vm.task_cards.first().unwrap();
        let card_guard = task_card.lock().unwrap();
        if let TaskCardType::Active {
            activity_entries, ..
        } = &card_guard.card_type
        {
            assert_eq!(activity_entries.len(), 1);
            match &activity_entries[0] {
                AgentActivityRow::ToolUse {
                    completed,
                    status,
                    last_line,
                    ..
                } => {
                    assert!(*completed);
                    assert_eq!(*status, ToolStatus::Failed);
                    assert_eq!(
                        last_line,
                        &Some("bash: invalid_command: command not found".to_string())
                    );
                }
                _ => panic!("Expected ToolUse activity entry"),
            }
        }
    }

    // ── PTY idle/active detection tests ────────────────────────────────────
    //
    // Tests for log-based idle/active detection (login prompts, codex prompts,
    // running markers, reprompt transitions) have been moved upstream to the
    // PtyStatusClassifier unit tests in:
    //   crates/ah-core/src/local_task_manager.rs
    //
    // Raw ACP idle/active detection tests (stopReason, sessionUpdate,
    // prompt response classification) have been moved to:
    //   crates/ah-acp-bridge/tests/status_classifier_tests.rs
    //
    // The TUI no longer re-parses log text or raw JSON to detect state
    // transitions; it reacts only to SessionEvent::Status events emitted
    // upstream by the bridge and PTY classifier.

    #[test]
    fn recent_output_persists_after_completion() {
        let (mut log, log_path) =
            common::create_test_log("recent_output_persists_after_completion");
        let mut vm = create_test_view_model_with_active_task();

        writeln!(log, "Sending log event to task test_task_1").expect("write log");
        let log_event = SessionEvent::Log {
            level: LogLevel::Info,
            message: "line 1".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", log_event);

        writeln!(log, "Sending completion status event").expect("write log");
        let status_event = SessionEvent::Status {
            status: TaskState::Completed,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", status_event);

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        assert!(
            matches!(card_guard.card_type, TaskCardType::Completed { .. }),
            "expected completed card; log={}",
            common::format_log_hint(&log_path, &mut log)
        );
        assert_eq!(
            card_guard.recent_output,
            vec!["line 1".to_string()],
            "recent_output mismatch; log={}",
            common::format_log_hint(&log_path, &mut log)
        );
    }

    #[test]
    fn stopped_status_is_not_collapsed_to_running() {
        let (mut log, log_path) =
            common::create_test_log("stopped_status_is_not_collapsed_to_running");
        let mut vm = create_test_view_model_with_active_task();

        writeln!(log, "Sending stopped status event").expect("write log");
        let status_event = SessionEvent::Status {
            status: TaskState::Stopped,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", status_event);

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");

        assert_eq!(
            card_guard.task.state,
            TaskState::Stopped,
            "expected task state to be stopped; log={}",
            common::format_log_hint(&log_path, &mut log)
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Stopped,
            "expected metadata state to be stopped; log={}",
            common::format_log_hint(&log_path, &mut log)
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type for stopped state; log={}",
            common::format_log_hint(&log_path, &mut log)
        );
    }

    #[test]
    fn completed_status_is_sticky_against_later_non_final_statuses() {
        let (mut log, log_path) =
            common::create_test_log("completed_status_is_sticky_against_later_non_final_statuses");
        let mut vm = create_test_view_model_with_active_task();

        writeln!(log, "Sending completed status event").expect("write log");
        let completed_event = SessionEvent::Status {
            status: TaskState::Completed,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", completed_event);

        writeln!(log, "Sending stopped status event after completion").expect("write log");
        let stopped_event = SessionEvent::Status {
            status: TaskState::Stopped,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", stopped_event);

        writeln!(log, "Sending running status event after completion").expect("write log");
        let running_event = SessionEvent::Status {
            status: TaskState::Running,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", running_event);

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");

        assert_eq!(
            card_guard.task.state,
            TaskState::Completed,
            "expected completed state to remain sticky; log={}",
            common::format_log_hint(&log_path, &mut log)
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Completed,
            "expected metadata state to remain completed; log={}",
            common::format_log_hint(&log_path, &mut log)
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Completed { .. }),
            "expected completed card type; log={}",
            common::format_log_hint(&log_path, &mut log)
        );
    }

    /// Regression test: after a PromptResponse emits `Paused` (idle), a subsequent
    /// `Running` status from a reprompt must be accepted. This failed when the
    /// deterministic PromptResponse path mapped `end_turn` to `Completed` (a sticky
    /// final state), which blocked the transition back to `Running`.
    #[test]
    fn paused_idle_accepts_running_on_reprompt() {
        let (mut log, log_path) =
            common::create_test_log("paused_idle_accepts_running_on_reprompt");
        let mut vm = create_test_view_model_with_active_task();

        // 1. Agent finishes its turn → Paused (idle-repromptable)
        writeln!(log, "Sending Paused status (agent turn complete)").expect("write log");
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Paused,
            "expected paused state after turn completion; log={}",
            common::format_log_hint(&log_path, &mut log)
        );
        drop(card_guard);

        // 2. User reprompts → Running status arrives
        writeln!(log, "Sending Running status (reprompt)").expect("write log");
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Running,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Running,
            "expected running state after reprompt — Paused must not block Running; log={}",
            common::format_log_hint(&log_path, &mut log)
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type after reprompt; log={}",
            common::format_log_hint(&log_path, &mut log)
        );
    }

    /// Regression test: duplicate status events for a turn should not create
    /// extra state transitions. Across two turns with a single reprompt, we
    /// should observe exactly: Running -> Paused -> Running -> Paused.
    #[test]
    fn running_idle_transitions_occur_exactly_once_per_turn_with_duplicates() {
        let (mut log, log_path) = common::create_test_log(
            "running_idle_transitions_occur_exactly_once_per_turn_with_duplicates",
        );
        let mut vm = create_test_view_model_with_active_task();

        let mut observed_transitions: Vec<TaskState> = Vec::new();
        let mut capture_state_change = |vm: &ViewModel| {
            let task_card = vm.task_cards.first().expect("task card exists");
            let card_guard = task_card.lock().expect("lock task card");
            let state = card_guard.metadata.state;
            if observed_transitions.last().copied() != Some(state) {
                observed_transitions.push(state);
            }
        };

        // Start in Running.
        capture_state_change(&vm);

        // Duplicate status events in each phase should not produce extra transitions.
        let status_sequence = [
            TaskState::Running,
            TaskState::Paused,
            TaskState::Paused,
            TaskState::Running,
            TaskState::Running,
            TaskState::Paused,
            TaskState::Paused,
        ];

        for status in status_sequence {
            writeln!(log, "Sending status event: {:?}", status).expect("write log");
            vm.process_task_event(
                "test_task_1",
                SessionEvent::Status {
                    status,
                    ts: Utc::now(),
                },
            );
            capture_state_change(&vm);
        }

        assert_eq!(
            observed_transitions,
            vec![
                TaskState::Running,
                TaskState::Paused,
                TaskState::Running,
                TaskState::Paused,
            ],
            "expected exact-once running/idle transitions despite duplicate events; log={}",
            common::format_log_hint(&log_path, &mut log)
        );
    }

    /// Regression test: repeated long prompt/reprompt cycles should keep
    /// `Running <-> Paused` transition ordering stable across multiple turns.
    #[test]
    fn multi_prompt_long_turns_keep_running_idle_transitions_stable() {
        let (mut log, log_path) =
            common::create_test_log("multi_prompt_long_turns_keep_running_idle_transitions_stable");
        let mut vm = create_test_view_model_with_active_task();

        let mut observed_transitions: Vec<TaskState> = Vec::new();
        let mut capture_state_change = |vm: &ViewModel| {
            let task_card = vm.task_cards.first().expect("task card exists");
            let card_guard = task_card.lock().expect("lock task card");
            let state = card_guard.metadata.state;
            if observed_transitions.last().copied() != Some(state) {
                observed_transitions.push(state);
            }
        };

        // Initial card state is Running.
        capture_state_change(&vm);

        for turn in 1..=3 {
            let long_prompt = format!(
                "turn-{turn}-prompt: {} {}",
                "A".repeat(1024),
                "B".repeat(1024)
            );
            writeln!(
                log,
                "Turn {}: injecting long log payload ({} bytes)",
                turn,
                long_prompt.len()
            )
            .expect("write log");
            vm.process_task_event(
                "test_task_1",
                SessionEvent::Log {
                    level: LogLevel::Info,
                    message: long_prompt,
                    tool_execution_id: None,
                    ts: Utc::now(),
                },
            );
            capture_state_change(&vm);

            // Duplicate running events (reprompt start markers) should not create
            // extra transitions while already running.
            for marker_idx in 0..2 {
                writeln!(
                    log,
                    "Turn {}: emitting Running marker {}",
                    turn,
                    marker_idx + 1
                )
                .expect("write log");
                vm.process_task_event(
                    "test_task_1",
                    SessionEvent::Status {
                        status: TaskState::Running,
                        ts: Utc::now(),
                    },
                );
                capture_state_change(&vm);
            }

            // Duplicate idle markers should still collapse to one Paused transition.
            for marker_idx in 0..2 {
                writeln!(
                    log,
                    "Turn {}: emitting Paused marker {}",
                    turn,
                    marker_idx + 1
                )
                .expect("write log");
                vm.process_task_event(
                    "test_task_1",
                    SessionEvent::Status {
                        status: TaskState::Paused,
                        ts: Utc::now(),
                    },
                );
                capture_state_change(&vm);
            }
        }

        let expected = vec![
            TaskState::Running,
            TaskState::Paused,
            TaskState::Running,
            TaskState::Paused,
            TaskState::Running,
            TaskState::Paused,
        ];
        assert_eq!(
            observed_transitions,
            expected,
            "expected stable multi-turn running/idle transitions with long prompts; log={}",
            common::format_log_hint(&log_path, &mut log)
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Paused,
            "expected final state to stay idle after final turn; log={}",
            common::format_log_hint(&log_path, &mut log)
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected final card to remain active/repromptable; log={}",
            common::format_log_hint(&log_path, &mut log)
        );
    }

    // Raw ACP idle/active detection tests have been moved to the bridge layer:
    // crates/ah-acp-bridge/tests/status_classifier_tests.rs
    // The TUI no longer re-parses RawAcpMessage JSON; it reacts only to
    // SessionEvent::Status events emitted upstream by the bridge/PTY classifier.
}
