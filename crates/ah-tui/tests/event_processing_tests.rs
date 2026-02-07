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
            recent_output: Vec::new(),
            arena: None,
            launch_command: None,
            focus_element: TaskExecutionFocusState::None,
            needs_redraw: false,
            token_usage: ah_tui::view_model::token_usage::TokenUsageVM::default(),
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
                    ..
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
                    ..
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
                    ..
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

    #[test]
    fn login_prompt_log_marks_task_completed_for_reprompt() {
        let (mut log, log_path) =
            common::create_test_log("login_prompt_log_marks_task_completed_for_reprompt");
        let mut vm = create_test_view_model_with_active_task();

        let login_prompt_event = SessionEvent::Log {
            level: LogLevel::Error,
            message: "API Error: 401 OAuth token has expired. Please run /login".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", login_prompt_event);
        // Upstream producer now emits Status alongside the Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");

        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "expected OAuth login prompt to mark the task idle for reprompt handling (log: {})",
            log_hint
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Paused,
            "expected metadata state to match idle reprompt state (log: {})",
            log_hint
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "idle reprompt state should render as an active card (log: {})",
            log_hint
        );
    }

    #[test]
    fn codex_login_prompt_log_marks_task_completed_for_reprompt() {
        let (mut log, log_path) =
            common::create_test_log("codex_login_prompt_log_marks_task_completed_for_reprompt");
        let mut vm = create_test_view_model_with_active_task();

        let login_prompt_event = SessionEvent::Log {
            level: LogLevel::Error,
            message: "Authentication required. Run codex login to continue.".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", login_prompt_event);
        // Upstream producer now emits Status alongside the Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");

        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "expected Codex login prompt to mark the task idle for reprompt handling (log: {})",
            log_hint
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Paused,
            "expected metadata state to match idle reprompt state (log: {})",
            log_hint
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "idle reprompt state should render as an active card (log: {})",
            log_hint
        );
    }

    #[test]
    fn waiting_for_reprompt_log_marks_task_completed() {
        let (mut log, log_path) =
            common::create_test_log("waiting_for_reprompt_log_marks_task_completed");
        let mut vm = create_test_view_model_with_active_task();

        let waiting_event = SessionEvent::Log {
            level: LogLevel::Info,
            message: "Task paused: waiting for reprompt from user.".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", waiting_event);
        // Upstream producer now emits Status alongside the Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");

        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "expected waiting-for-reprompt log to mark task idle (log: {})",
            log_hint
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Paused,
            "expected metadata state to match idle reprompt state (log: {})",
            log_hint
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "idle reprompt state should render as an active card (log: {})",
            log_hint
        );
    }

    #[test]
    fn waiting_for_next_prompt_log_marks_task_completed() {
        let (mut log, log_path) =
            common::create_test_log("waiting_for_next_prompt_log_marks_task_completed");
        let mut vm = create_test_view_model_with_active_task();

        let waiting_event = SessionEvent::Log {
            level: LogLevel::Info,
            message: "Assistant is ready and waiting for next prompt.".to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", waiting_event);
        // Upstream producer now emits Status alongside the Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");

        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "expected waiting-for-next-prompt log to mark task idle (log: {})",
            log_hint
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Paused,
            "expected metadata state to match idle reprompt state (log: {})",
            log_hint
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "idle reprompt state should render as an active card (log: {})",
            log_hint
        );
    }

    #[test]
    fn codex_answer_then_shortcuts_log_marks_task_completed() {
        let (mut log, log_path) =
            common::create_test_log("codex_answer_then_shortcuts_log_marks_task_completed");
        let mut vm = create_test_view_model_with_active_task();

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "• Hi. How can I help?".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "› Use /skills to list available skills? for shortcuts 100% context left"
                    .to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer now emits Status alongside the idle prompt Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}, recent_output={:?}",
            card_guard.task.state,
            card_guard.metadata.state,
            card_guard.card_type,
            card_guard.recent_output
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "expected codex answer+prompt sequence to mark task idle (log: {})",
            log_hint
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type after codex answer+prompt sequence (log: {})",
            log_hint
        );
    }

    #[test]
    fn codex_merged_working_and_shortcuts_line_after_answer_marks_task_idle() {
        let (mut log, log_path) = common::create_test_log(
            "codex_merged_working_and_shortcuts_line_after_answer_marks_task_idle",
        );
        let mut vm = create_test_view_model_with_active_task();

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "• The user asked for another pass.".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message:
                    "•Working(0s • esc to interrupt)›Write tests for @filename? for shortcuts 96% context left"
                        .to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer now emits Status alongside the idle prompt Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}, recent_output={:?}",
            card_guard.task.state,
            card_guard.metadata.state,
            card_guard.card_type,
            card_guard.recent_output
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "merged working+shortcuts line should still mark task idle (log: {})",
            log_hint
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Paused,
            "metadata should match idle state for merged working+shortcuts line (log: {})",
            log_hint
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type after merged working+shortcuts line (log: {})",
            log_hint
        );
    }

    #[test]
    fn codex_shortcuts_log_without_answer_context_keeps_task_running() {
        let (mut log, log_path) = common::create_test_log(
            "codex_shortcuts_log_without_answer_context_keeps_task_running",
        );
        let mut vm = create_test_view_model_with_active_task();

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "› Use /skills to list available skills? for shortcuts 100% context left"
                    .to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Running,
            "shortcuts prompt without answer context should not complete task (log: {})",
            log_hint
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type for shortcuts-only prompt (log: {})",
            log_hint
        );
    }

    #[test]
    fn codex_shortcuts_log_after_user_prompt_marks_task_idle() {
        let (mut log, log_path) =
            common::create_test_log("codex_shortcuts_log_after_user_prompt_marks_task_idle");
        let mut vm = create_test_view_model_with_active_task();

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "› hello again".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "? for shortcuts 100% context left".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer now emits Status alongside the idle prompt Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}, recent_output={:?}",
            card_guard.task.state,
            card_guard.metadata.state,
            card_guard.card_type,
            card_guard.recent_output
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "shortcuts prompt after user prompt should mark task idle (log: {})",
            log_hint
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Paused,
            "metadata should match idle state after user prompt + shortcuts (log: {})",
            log_hint
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type after user prompt + shortcuts (log: {})",
            log_hint
        );
    }

    #[test]
    fn codex_merged_working_and_shortcuts_after_user_prompt_marks_task_idle() {
        let (mut log, log_path) = common::create_test_log(
            "codex_merged_working_and_shortcuts_after_user_prompt_marks_task_idle",
        );
        let mut vm = create_test_view_model_with_active_task();

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "› Write tests for @filename".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message:
                    "•Working(0s • esc to interrupt)›Write tests for @filename? for shortcuts 96% context left"
                        .to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer now emits Status alongside the idle prompt Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}, recent_output={:?}",
            card_guard.task.state,
            card_guard.metadata.state,
            card_guard.card_type,
            card_guard.recent_output
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "merged working+shortcuts line after user prompt should mark task idle (log: {})",
            log_hint
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Paused,
            "metadata should match idle state after merged line (log: {})",
            log_hint
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type after merged line (log: {})",
            log_hint
        );
    }

    #[test]
    fn codex_running_marker_log_after_idle_prompt_keeps_task_idle_until_reprompt() {
        let (mut log, log_path) = common::create_test_log(
            "codex_running_marker_log_after_idle_prompt_keeps_task_idle_until_reprompt",
        );
        let mut vm = create_test_view_model_with_active_task();

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "• Hi. How can I help?".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "› Use /skills to list available skills? for shortcuts 100% context left"
                    .to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer now emits Status alongside the idle prompt Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let idle_state = task_card.lock().expect("lock task card").task.state;
        assert_eq!(
            idle_state,
            TaskState::Paused,
            "expected idle state before resume marker"
        );

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "Working(5s) · esc to interrupt".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "stale running marker after codex idle prompt should keep task idle (log: {})",
            log_hint
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Paused,
            "metadata should remain idle for stale running marker (log: {})",
            log_hint
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "task should remain active while idle (log: {})",
            log_hint
        );
    }

    #[test]
    fn codex_spinner_only_running_marker_after_idle_prompt_resumes_task() {
        let (mut log, log_path) = common::create_test_log(
            "codex_spinner_only_running_marker_after_idle_prompt_resumes_task",
        );
        let mut vm = create_test_view_model_with_active_task();

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "• Hi. How can I help?".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "› Use /skills to list available skills? for shortcuts 100% context left"
                    .to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer now emits Status alongside the idle prompt Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "• Summarizing tests (0s • esc to interrupt)".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer now emits Status alongside the running marker Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Running,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Running,
            "spinner-only running marker should resume task from idle (log: {})",
            log_hint
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Running,
            "metadata should return to running for spinner-only marker (log: {})",
            log_hint
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "task should remain active after spinner-only resume (log: {})",
            log_hint
        );
    }

    #[test]
    fn codex_warning_prefixed_running_marker_after_idle_prompt_resumes_task() {
        let (mut log, log_path) = common::create_test_log(
            "codex_warning_prefixed_running_marker_after_idle_prompt_resumes_task",
        );
        let mut vm = create_test_view_model_with_active_task();

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "• Hi. How can I help?".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "› Use /skills to list available skills? for shortcuts 100% context left"
                    .to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer now emits Status alongside the idle prompt Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message:
                    "⚠ Heads up, quota is low. • Confirming reply protocol (0s • esc to interrupt)"
                        .to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer now emits Status alongside the running marker Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Running,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Running,
            "warning-prefixed running marker should resume task from idle (log: {})",
            log_hint
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Running,
            "metadata should return to running for warning-prefixed marker (log: {})",
            log_hint
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "task should remain active after warning-prefixed resume (log: {})",
            log_hint
        );
    }

    #[test]
    fn codex_running_marker_after_fresh_user_reprompt_resumes_task() {
        let (mut log, log_path) =
            common::create_test_log("codex_running_marker_after_fresh_user_reprompt_resumes_task");
        let mut vm = create_test_view_model_with_active_task();

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "• Hi. How can I help?".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "› Use /skills to list available skills? for shortcuts 100% context left"
                    .to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer now emits Status alongside the idle prompt Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "› explain task state transitions".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "Working(5s) · esc to interrupt".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer now emits Status alongside the running marker Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Running,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Running,
            "running marker after a fresh user reprompt should resume task (log: {})",
            log_hint
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Running,
            "metadata should return to running after fresh reprompt (log: {})",
            log_hint
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "task should remain active after resume marker (log: {})",
            log_hint
        );
    }

    #[test]
    fn codex_user_input_event_after_idle_resumes_task_running() {
        let (mut log, log_path) =
            common::create_test_log("codex_user_input_event_after_idle_resumes_task_running");
        let mut vm = create_test_view_model_with_active_task();

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "• Hi. How can I help?".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "› Use /skills to list available skills? for shortcuts 100% context left"
                    .to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer now emits Status alongside the idle prompt Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        vm.process_task_event(
            "test_task_1",
            SessionEvent::UserInput {
                author: "YOU".to_string(),
                content: "please continue".to_string(),
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Running,
            "user input event after idle should resume task (log: {})",
            log_hint
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Running,
            "metadata should return to running after user input resume (log: {})",
            log_hint
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "task should remain active after user input resume (log: {})",
            log_hint
        );
    }

    #[test]
    fn codex_merged_running_prompt_with_new_prompt_signature_resumes_task() {
        let (mut log, log_path) = common::create_test_log(
            "codex_merged_running_prompt_with_new_prompt_signature_resumes_task",
        );
        let mut vm = create_test_view_model_with_active_task();

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "• Hi. How can I help?".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "› summarize repository? for shortcuts 100% context left".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer now emits Status alongside the idle prompt Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let idle_state = task_card.lock().expect("lock task card").task.state;
        assert_eq!(
            idle_state,
            TaskState::Paused,
            "expected idle state before merged running marker"
        );

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message:
                    "•Working(0s • esc to interrupt)›different reprompt text? for shortcuts 98% context left"
                        .to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer now emits Status alongside the running reprompt Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Running,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Running,
            "merged running+shortcuts line with new prompt signature should resume task (log: {})",
            log_hint
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Running,
            "metadata should return to running for merged running+shortcuts reprompt (log: {})",
            log_hint
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "task should remain active after merged running+shortcuts reprompt (log: {})",
            log_hint
        );
    }

    #[test]
    fn codex_merged_running_prompt_with_same_prompt_signature_resumes_after_idle_prompt_line() {
        let (mut log, log_path) = common::create_test_log(
            "codex_merged_running_prompt_with_same_prompt_signature_resumes_after_idle_prompt_line",
        );
        let mut vm = create_test_view_model_with_active_task();

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "• Hi. How can I help?".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "› summarize repository? for shortcuts 100% context left".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer now emits Status alongside the idle prompt Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let idle_state = task_card.lock().expect("lock task card").task.state;
        assert_eq!(
            idle_state,
            TaskState::Paused,
            "expected idle state before merged running marker with same signature"
        );

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message:
                    "•Working(0s • esc to interrupt)›summarize repository? for shortcuts 98% context left"
                        .to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer now emits Status alongside the running reprompt Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Running,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Running,
            "merged running+shortcuts line with same prompt signature should resume task after idle prompt line (log: {})",
            log_hint
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Running,
            "metadata should return to running for merged running+shortcuts reprompt with same signature (log: {})",
            log_hint
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "task should remain active after same-signature merged running+shortcuts reprompt (log: {})",
            log_hint
        );
    }

    #[test]
    fn codex_merged_running_prompt_with_same_prompt_signature_after_answer_stays_idle() {
        let (mut log, log_path) = common::create_test_log(
            "codex_merged_running_prompt_with_same_prompt_signature_after_answer_stays_idle",
        );
        let mut vm = create_test_view_model_with_active_task();

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "• Hi. How can I help?".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message:
                    "•Working(0s • esc to interrupt)›summarize repository? for shortcuts 98% context left"
                        .to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer classifies this as idle (stale merged working+shortcuts).
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "merged running+shortcuts line immediately after assistant answer should remain idle (log: {})",
            log_hint
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Paused,
            "metadata should remain idle for stale merged running+shortcuts line (log: {})",
            log_hint
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type for stale merged running+shortcuts line (log: {})",
            log_hint
        );
    }

    #[test]
    fn codex_combined_answer_and_shortcuts_log_marks_task_completed() {
        let (mut log, log_path) =
            common::create_test_log("codex_combined_answer_and_shortcuts_log_marks_task_completed");
        let mut vm = create_test_view_model_with_active_task();

        vm.process_task_event(
            "test_task_1",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "• Hi. How can I help?›Use /skills to list available skills? for shortcuts100% context left".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
        );
        // Upstream producer now emits Status alongside the idle prompt Log event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "combined codex answer+prompt line should mark task idle (log: {})",
            log_hint
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type for combined codex answer+prompt line (log: {})",
            log_hint
        );
    }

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

    #[test]
    fn raw_acp_end_turn_marks_task_completed() {
        let (mut log, log_path) = common::create_test_log("raw_acp_end_turn_marks_task_completed");
        let mut vm = create_test_view_model_with_active_task();

        let raw_event = SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "test_task_1",
                    "update": {
                        "stopReason": "end_turn"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("test_task_1".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", raw_event);
        // Upstream ACP bridge now emits Status alongside the RawAcpMessage event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "expected end_turn raw ACP message to mark task idle (log: {log_hint})"
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Paused,
            "expected metadata state to track idle transition (log: {log_hint})"
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type after end_turn (log: {log_hint})"
        );
    }

    #[test]
    fn raw_acp_camel_case_end_turn_marks_task_completed() {
        let (mut log, log_path) =
            common::create_test_log("raw_acp_camel_case_end_turn_marks_task_completed");
        let mut vm = create_test_view_model_with_active_task();

        let raw_event = SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "test_task_1",
                    "update": {
                        "stopReason": "endTurn"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("test_task_1".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", raw_event);
        // Upstream ACP bridge now emits Status alongside the RawAcpMessage event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "camelCase endTurn should mark task idle (log: {log_hint})"
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type after camelCase endTurn (log: {log_hint})"
        );
    }

    #[test]
    fn raw_acp_terminal_stop_reason_max_tokens_marks_task_completed() {
        let (mut log, log_path) =
            common::create_test_log("raw_acp_terminal_stop_reason_max_tokens_marks_task_completed");
        let mut vm = create_test_view_model_with_active_task();

        let raw_event = SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "test_task_1",
                    "update": {
                        "stopReason": "max_tokens"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("test_task_1".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", raw_event);
        // Upstream ACP bridge now emits Status alongside the RawAcpMessage event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "terminal stopReason max_tokens should mark task idle (log: {log_hint})"
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type for max_tokens stopReason (log: {log_hint})"
        );
    }

    #[test]
    fn raw_acp_terminal_stop_reason_max_turn_requests_marks_task_completed() {
        let (mut log, log_path) = common::create_test_log(
            "raw_acp_terminal_stop_reason_max_turn_requests_marks_task_completed",
        );
        let mut vm = create_test_view_model_with_active_task();

        let raw_event = SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "test_task_1",
                    "update": {
                        "stopReason": "maxTurnRequests"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("test_task_1".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", raw_event);
        // Upstream ACP bridge now emits Status alongside the RawAcpMessage event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "terminal stopReason maxTurnRequests should mark task idle (log: {log_hint})"
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type for maxTurnRequests stopReason (log: {log_hint})"
        );
    }

    #[test]
    fn raw_acp_terminal_stop_reason_completed_marks_task_completed() {
        let (mut log, log_path) =
            common::create_test_log("raw_acp_terminal_stop_reason_completed_marks_task_completed");
        let mut vm = create_test_view_model_with_active_task();

        let raw_event = SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "test_task_1",
                    "update": {
                        "stopReason": "completed"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("test_task_1".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", raw_event);
        // Upstream ACP bridge now emits Status alongside the RawAcpMessage event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "terminal stopReason completed should mark task idle (log: {log_hint})"
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type for completed stopReason (log: {log_hint})"
        );
    }

    #[test]
    fn raw_acp_terminal_stop_reason_stop_sequence_marks_task_completed() {
        let (mut log, log_path) = common::create_test_log(
            "raw_acp_terminal_stop_reason_stop_sequence_marks_task_completed",
        );
        let mut vm = create_test_view_model_with_active_task();

        let raw_event = SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "test_task_1",
                    "update": {
                        "stopReason": "stop_sequence"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("test_task_1".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", raw_event);
        // Upstream ACP bridge now emits Status alongside the RawAcpMessage event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "terminal stopReason stop_sequence should mark task idle (log: {log_hint})"
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type for stop_sequence stopReason (log: {log_hint})"
        );
    }

    #[test]
    fn raw_acp_non_terminal_stop_reason_keeps_task_running() {
        let (mut log, log_path) =
            common::create_test_log("raw_acp_non_terminal_stop_reason_keeps_task_running");
        let mut vm = create_test_view_model_with_active_task();

        let raw_event = SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "test_task_1",
                    "update": {
                        "stopReason": "tool_use"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("test_task_1".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", raw_event);

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Running,
            "non-terminal stopReason should not complete task (log: {log_hint})"
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "task should remain active for non-terminal stopReason (log: {log_hint})"
        );
    }

    #[test]
    fn raw_acp_session_update_session_complete_marks_task_completed() {
        let (mut log, log_path) =
            common::create_test_log("raw_acp_session_update_session_complete_marks_task_completed");
        let mut vm = create_test_view_model_with_active_task();

        let raw_event = SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "test_task_1",
                    "update": {
                        "sessionUpdate": "session_complete"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("test_task_1".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", raw_event);
        // Upstream ACP bridge now emits Status alongside the RawAcpMessage event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "session_complete update should mark task idle (log: {log_hint})"
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type for session_complete update (log: {log_hint})"
        );
    }

    #[test]
    fn raw_acp_session_update_waiting_for_input_marks_task_completed() {
        let (mut log, log_path) = common::create_test_log(
            "raw_acp_session_update_waiting_for_input_marks_task_completed",
        );
        let mut vm = create_test_view_model_with_active_task();

        let raw_event = SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "test_task_1",
                    "update": {
                        "sessionUpdate": "waiting_for_input"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("test_task_1".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", raw_event);
        // Upstream ACP bridge now emits Status alongside the RawAcpMessage event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "waiting_for_input update should mark task idle (log: {log_hint})"
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type for waiting_for_input update (log: {log_hint})"
        );
    }

    #[test]
    fn raw_acp_session_update_running_resumes_task_after_idle_update() {
        let (mut log, log_path) = common::create_test_log(
            "raw_acp_session_update_running_resumes_task_after_idle_update",
        );
        let mut vm = create_test_view_model_with_active_task();

        vm.process_task_event(
            "test_task_1",
            SessionEvent::RawAcpMessage {
                raw_json: serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "test_task_1",
                        "update": {
                            "sessionUpdate": "waiting_for_input"
                        }
                    }
                })
                .to_string(),
                method: Some("session/update".to_string()),
                session_id: Some("test_task_1".to_string()),
                ts: Utc::now(),
            },
        );
        // Upstream ACP bridge now emits Status alongside the RawAcpMessage event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        {
            let task_card = vm.task_cards.first().expect("task card exists");
            let card_guard = task_card.lock().expect("lock task card");
            assert_eq!(
                card_guard.task.state,
                TaskState::Paused,
                "expected waiting_for_input to set idle before running update"
            );
        }

        vm.process_task_event(
            "test_task_1",
            SessionEvent::RawAcpMessage {
                raw_json: serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "test_task_1",
                        "update": {
                            "sessionUpdate": "running"
                        }
                    }
                })
                .to_string(),
                method: Some("session/update".to_string()),
                session_id: Some("test_task_1".to_string()),
                ts: Utc::now(),
            },
        );
        // Upstream ACP bridge now emits Status alongside the RawAcpMessage event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Running,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Running,
            "session_update running should resume task from idle (log: {log_hint})"
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Running,
            "metadata should return to running after session_update running (log: {log_hint})"
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "task should remain active when resumed by session_update running (log: {log_hint})"
        );
    }

    #[test]
    fn raw_prompt_response_without_stop_reason_marks_task_completed() {
        let (mut log, log_path) =
            common::create_test_log("raw_prompt_response_without_stop_reason_marks_task_completed");
        let mut vm = create_test_view_model_with_active_task();

        let raw_response = SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": 3,
                "result": {
                    "content": [
                        {
                            "type": "text",
                            "text": "done"
                        }
                    ]
                }
            })
            .to_string(),
            method: None,
            session_id: Some("test_task_1".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", raw_response);
        // Upstream ACP bridge now emits Status alongside the RawAcpMessage event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "after_raw state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "raw prompt response without stopReason should mark task idle (log: {log_hint})"
        );
        assert_eq!(
            card_guard.metadata.state,
            TaskState::Paused,
            "metadata should track idle state after raw prompt response (log: {log_hint})"
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type after raw prompt response (log: {log_hint})"
        );
    }

    #[test]
    fn raw_prompt_response_with_tool_use_without_stop_reason_keeps_running() {
        let (mut log, log_path) = common::create_test_log(
            "raw_prompt_response_with_tool_use_without_stop_reason_keeps_running",
        );
        let mut vm = create_test_view_model_with_active_task();

        let raw_response = SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": 3,
                "result": {
                    "content": [
                        {
                            "type": "tool_use",
                            "name": "bash",
                            "input": {"cmd": "echo hi"}
                        }
                    ]
                }
            })
            .to_string(),
            method: None,
            session_id: Some("test_task_1".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", raw_response);

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "after_raw_tool_use state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Running,
            "tool_use-only prompt response without stopReason should remain running (log: {log_hint})"
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "task should remain active for non-terminal tool_use prompt response (log: {log_hint})"
        );
    }

    #[test]
    fn raw_prompt_response_with_nested_message_output_text_marks_task_completed() {
        let (mut log, log_path) = common::create_test_log(
            "raw_prompt_response_with_nested_message_output_text_marks_task_completed",
        );
        let mut vm = create_test_view_model_with_active_task();

        let raw_response = SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-4",
                "result": {
                    "output": [
                        {
                            "type": "message",
                            "role": "assistant",
                            "content": [
                                {
                                    "type": "output_text",
                                    "text": "done"
                                }
                            ]
                        }
                    ]
                }
            })
            .to_string(),
            method: None,
            session_id: Some("test_task_1".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", raw_response);
        // Upstream ACP bridge now emits Status alongside the RawAcpMessage event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "after_nested_text state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "nested message output_text prompt response should mark task idle (log: {log_hint})"
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type for nested output_text prompt response (log: {log_hint})"
        );
    }

    #[test]
    fn raw_prompt_response_with_nested_message_tool_use_without_stop_reason_keeps_running() {
        let (mut log, log_path) = common::create_test_log(
            "raw_prompt_response_with_nested_message_tool_use_without_stop_reason_keeps_running",
        );
        let mut vm = create_test_view_model_with_active_task();

        let raw_response = SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-5",
                "result": {
                    "output": [
                        {
                            "type": "message",
                            "role": "assistant",
                            "content": [
                                {
                                    "type": "tool_use",
                                    "name": "bash",
                                    "input": {"cmd": "echo hi"}
                                }
                            ]
                        }
                    ]
                }
            })
            .to_string(),
            method: None,
            session_id: Some("test_task_1".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", raw_response);

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "after_nested_tool_use state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Running,
            "nested message tool_use prompt response should remain running (log: {log_hint})"
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "task should remain active for nested tool_use prompt response (log: {log_hint})"
        );
    }

    #[test]
    fn raw_prompt_response_with_wrapped_output_text_marks_task_completed() {
        let (mut log, log_path) = common::create_test_log(
            "raw_prompt_response_with_wrapped_output_text_marks_task_completed",
        );
        let mut vm = create_test_view_model_with_active_task();

        let raw_response = SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-6",
                "result": {
                    "response": {
                        "output": [
                            {
                                "type": "message",
                                "role": "assistant",
                                "content": [
                                    {
                                        "type": "output_text",
                                        "text": "done"
                                    }
                                ]
                            }
                        ]
                    }
                }
            })
            .to_string(),
            method: None,
            session_id: Some("test_task_1".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", raw_response);
        // Upstream ACP bridge now emits Status alongside the RawAcpMessage event.
        vm.process_task_event(
            "test_task_1",
            SessionEvent::Status {
                status: TaskState::Paused,
                ts: Utc::now(),
            },
        );

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "after_wrapped_output_text state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Paused,
            "wrapped output_text prompt response should mark task idle (log: {log_hint})"
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "expected active card type for wrapped output_text prompt response (log: {log_hint})"
        );
    }

    #[test]
    fn raw_prompt_response_with_wrapped_tool_use_without_stop_reason_keeps_running() {
        let (mut log, log_path) = common::create_test_log(
            "raw_prompt_response_with_wrapped_tool_use_without_stop_reason_keeps_running",
        );
        let mut vm = create_test_view_model_with_active_task();

        let raw_response = SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-7",
                "result": {
                    "response": {
                        "output": [
                            {
                                "type": "message",
                                "role": "assistant",
                                "content": [
                                    {
                                        "type": "tool_use",
                                        "name": "bash",
                                        "input": {"cmd": "echo hi"}
                                    }
                                ]
                            }
                        ]
                    }
                }
            })
            .to_string(),
            method: None,
            session_id: Some("test_task_1".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", raw_response);

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "after_wrapped_tool_use state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Running,
            "wrapped tool_use prompt response should remain running (log: {log_hint})"
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "task should remain active for wrapped tool_use prompt response (log: {log_hint})"
        );
    }

    #[test]
    fn raw_prompt_response_with_function_call_output_without_stop_reason_keeps_running() {
        let (mut log, log_path) = common::create_test_log(
            "raw_prompt_response_with_function_call_output_without_stop_reason_keeps_running",
        );
        let mut vm = create_test_view_model_with_active_task();

        let raw_response = SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-8",
                "result": {
                    "output": [
                        {
                            "type": "function_call_output",
                            "call_id": "call-123",
                            "output": "command output"
                        }
                    ]
                }
            })
            .to_string(),
            method: None,
            session_id: Some("test_task_1".to_string()),
            ts: Utc::now(),
        };
        vm.process_task_event("test_task_1", raw_response);

        let task_card = vm.task_cards.first().expect("task card exists");
        let card_guard = task_card.lock().expect("lock task card");
        writeln!(
            log,
            "after_function_call_output state={:?}, metadata={:?}, card_type={:?}",
            card_guard.task.state, card_guard.metadata.state, card_guard.card_type
        )
        .expect("write log");
        let log_hint = common::format_log_hint(&log_path, &mut log);

        assert_eq!(
            card_guard.task.state,
            TaskState::Running,
            "function_call_output prompt response should remain running (log: {log_hint})"
        );
        assert!(
            matches!(card_guard.card_type, TaskCardType::Active { .. }),
            "task should remain active for function_call_output prompt response (log: {log_hint})"
        );
    }
}
