// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// An `AH_HOME` of this test process's own, set before `main`: these tests
// build the dashboard view model, whose Settings dialog saves to the User
// scope.
#[path = "support/user_config_home.rs"]
mod user_config_home;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ah_core::{
    BranchesEnumerator, DefaultWorkspaceTermsEnumerator, RepositoriesEnumerator, TaskManager,
    WorkspaceFilesEnumerator, WorkspaceTermsEnumerator,
};
use ah_domain_types::{
    AgentCapabilities, AgentCapability, AgentCatalog, AgentMetadata, AgentSoftware,
    AgentSoftwareBuild,
};
use ah_repo::VcsRepo;
use ah_rest_mock_client::MockRestClient;
use ah_tui::tui_config::TuiConfig;
use ah_tui::view_model::ViewModel;
use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};

/// Helper function to create a test ViewModel with a specific agents enumerator
fn create_test_view_model_with_agents(
    agents_enumerator: Arc<dyn ah_core::AgentsEnumerator>,
) -> (
    ViewModel,
    crossbeam_channel::Receiver<ah_tui::view_model::Msg>,
) {
    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(VcsRepo::new(std::path::PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let workspace_terms: Arc<dyn WorkspaceTermsEnumerator> = Arc::new(
        DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let task_manager: Arc<dyn TaskManager> = Arc::new(MockRestClient::new());
    let mock_client = MockRestClient::new();
    let repositories_enumerator: Arc<dyn RepositoriesEnumerator> = Arc::new(
        ah_core::RemoteRepositoriesEnumerator::new(mock_client.clone(), "http://test".to_string()),
    );
    let branches_enumerator: Arc<dyn BranchesEnumerator> = Arc::new(
        ah_core::RemoteBranchesEnumerator::new(mock_client, "http://test".to_string()),
    );
    let settings = ah_tui::settings::Settings::from_config()
        .unwrap_or_else(|_| ah_tui::settings::Settings::default());
    let (ui_tx, ui_rx) = crossbeam_channel::unbounded();

    (
        ViewModel::new_with_background_loading_and_current_repo(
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
        ),
        ui_rx,
    )
}

fn create_test_catalog() -> AgentCatalog {
    let test_agent_1 = AgentMetadata {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        display_name: "Test Agent 1".to_string(),
        description: "A test agent".to_string(),
        experimental: false,
        capabilities: AgentCapabilities {
            supported_models: vec!["model-1".to_string()],
            supports_multi_instance: false,
            supports_custom_settings: false,
            capabilities: vec![AgentCapability::CodeGeneration],
        },
        default_model: "model-1".to_string(),
        acp_stdio_launch_command: None,
    };

    let test_agent_2 = AgentMetadata {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Opencode,
            version: "latest".to_string(),
        },
        display_name: "Test Agent 2".to_string(),
        description: "Another test agent".to_string(),
        experimental: false,
        capabilities: AgentCapabilities {
            supported_models: vec!["model-2".to_string()],
            supports_multi_instance: false,
            supports_custom_settings: false,
            capabilities: vec![AgentCapability::CodeGeneration],
        },
        default_model: "model-2".to_string(),
        acp_stdio_launch_command: None,
    };

    AgentCatalog {
        agents: vec![test_agent_1, test_agent_2],
        last_updated: Some(1234567890),
        source: Some("test".to_string()),
    }
}

fn create_single_agent_catalog(display_name: &str, default_model: &str) -> AgentCatalog {
    AgentCatalog {
        agents: vec![AgentMetadata {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            display_name: display_name.to_string(),
            description: "A refreshed test agent".to_string(),
            experimental: false,
            capabilities: AgentCapabilities {
                supported_models: vec![default_model.to_string()],
                supports_multi_instance: false,
                supports_custom_settings: false,
                capabilities: vec![AgentCapability::CodeGeneration],
            },
            default_model: default_model.to_string(),
            acp_stdio_launch_command: None,
        }],
        last_updated: Some(1234567890),
        source: Some("test".to_string()),
    }
}

#[derive(Debug)]
struct RotatingAgentsEnumerator {
    catalogs: Vec<AgentCatalog>,
    refresh_calls: AtomicUsize,
}

impl RotatingAgentsEnumerator {
    fn new(catalogs: Vec<AgentCatalog>) -> Self {
        assert!(!catalogs.is_empty(), "catalog list must not be empty");
        Self {
            catalogs,
            refresh_calls: AtomicUsize::new(0),
        }
    }
}

#[async_trait::async_trait]
impl ah_core::AgentsEnumerator for RotatingAgentsEnumerator {
    async fn enumerate_agents(&self) -> ah_core::agent_catalog::AgentCatalogResult<AgentCatalog> {
        Ok(self.catalogs[0].clone())
    }

    async fn refresh(&self) -> ah_core::agent_catalog::AgentCatalogResult<AgentCatalog> {
        let call_idx = self.refresh_calls.fetch_add(1, Ordering::SeqCst);
        let idx = std::cmp::min(call_idx, self.catalogs.len() - 1);
        Ok(self.catalogs[idx].clone())
    }
}

/// Verifies agents are loaded asynchronously in the background.
#[tokio::test]
async fn test_agent_background_loading() {
    let catalog = create_test_catalog();
    let agents_enumerator = Arc::new(ah_core::agent_catalog::MockAgentsEnumerator::new(catalog));
    let (mut vm, _rx) = create_test_view_model_with_agents(agents_enumerator);

    vm.start_background_loading();

    let start = std::time::Instant::now();
    let timeout = Duration::from_secs(5);
    let mut found = false;

    while start.elapsed() < timeout {
        vm.check_background_loading();

        let has_agent_1 =
            vm.available_models.iter().any(|m| m.display_name().contains("Test Agent 1"));
        let has_agent_2 =
            vm.available_models.iter().any(|m| m.display_name().contains("Test Agent 2"));

        if has_agent_1 && has_agent_2 {
            found = true;
            break;
        }

        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert!(found, "Failed to load test agents within timeout");
}

/// Test that the agent selection modal is refreshed when agents finish loading
/// This reproduces the bug where opening the modal before agents load results in an empty list
#[tokio::test]
async fn test_modal_refresh_on_agent_loading() {
    use ah_tui::view_model::ModalState;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let catalog = create_test_catalog();
    let agents_enumerator = Arc::new(ah_core::agent_catalog::MockAgentsEnumerator::new(catalog));
    let (mut vm, _rx) = create_test_view_model_with_agents(agents_enumerator);

    // Start background loading but don't wait for it
    vm.start_background_loading();

    // Open the agent selection modal BEFORE agents are loaded
    // This simulates the bug: user opens modal quickly after TUI starts
    vm.open_modal(ModalState::ModelSearch);

    // Verify modal is open
    assert_eq!(vm.modal_state, ModalState::ModelSearch);

    // At this point, the modal may have empty options because agents haven't loaded yet
    if let Some(modal) = &vm.active_modal {
        match &modal.modal_type {
            ah_tui::view_model::ModalType::AgentSelection { options, .. } => {
                // Modal should be empty initially
                assert_eq!(
                    options.len(),
                    0,
                    "Modal should start empty before agents load"
                );
            }
            _ => panic!("Expected AgentSelection modal"),
        }
    } else {
        panic!("Modal should be open");
    }

    // Poll for background loading to complete
    let start = std::time::Instant::now();
    let timeout = Duration::from_secs(5);
    let mut agents_loaded = false;

    while start.elapsed() < timeout {
        vm.check_background_loading();

        // Check if agents have been loaded
        if !vm.available_models.is_empty() {
            agents_loaded = true;
            break;
        }

        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert!(agents_loaded, "Agents should have been loaded");

    // Verify the modal is still open (it should not have been closed)
    assert_eq!(vm.modal_state, ModalState::ModelSearch);

    // NOW: Verify that the modal has been refreshed with the loaded agents
    if let Some(modal) = &vm.active_modal {
        match &modal.modal_type {
            ah_tui::view_model::ModalType::AgentSelection { options, .. } => {
                // The modal should now have the loaded agents (2 test agents)
                assert_eq!(
                    options.len(),
                    2,
                    "Modal should be refreshed with 2 loaded agents"
                );

                // Verify the agents are the correct ones
                let has_agent_1 = options.iter().any(|opt| opt.name.contains("Test Agent 1"));
                let has_agent_2 = options.iter().any(|opt| opt.name.contains("Test Agent 2"));
                assert!(has_agent_1, "Should have Test Agent 1 in modal options");
                assert!(has_agent_2, "Should have Test Agent 2 in modal options");

                // Verify original_index is set correctly for each option
                for (idx, option) in options.iter().enumerate() {
                    assert_eq!(
                        option.original_index, idx,
                        "original_index should match the position in available_models"
                    );
                }
            }
            _ => panic!("Expected AgentSelection modal"),
        }
    } else {
        panic!("Modal should still be open");
    }

    // Additional check: Close and reopen the modal to verify it still has agents
    let esc_result = vm.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()));
    assert!(esc_result, "ESC should close modal");
    assert_eq!(vm.modal_state, ModalState::None);

    // Reopen modal
    vm.open_modal(ModalState::ModelSearch);
    assert_eq!(vm.modal_state, ModalState::ModelSearch);

    // Verify agents are still there
    if let Some(modal) = &vm.active_modal {
        match &modal.modal_type {
            ah_tui::view_model::ModalType::AgentSelection { options, .. } => {
                assert_eq!(
                    options.len(),
                    2,
                    "Modal should have 2 agents after reopening"
                );
            }
            _ => panic!("Expected AgentSelection modal"),
        }
    }
}

/// Test that original_index is used for reliable agent lookup
#[test]
fn test_agent_selection_uses_original_index() {
    use ah_tui::view_model::task_entry::CardFocusElement;
    use ah_tui::view_model::{AgentSelectionViewModel, ModalState, ModalType};

    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(VcsRepo::new(std::path::PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let workspace_terms: Arc<dyn WorkspaceTermsEnumerator> = Arc::new(
        DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let task_manager: Arc<dyn TaskManager> = Arc::new(MockRestClient::new());
    let mock_client = MockRestClient::new();
    let repositories_enumerator: Arc<dyn RepositoriesEnumerator> = Arc::new(
        ah_core::RemoteRepositoriesEnumerator::new(mock_client.clone(), "http://test".to_string()),
    );
    let branches_enumerator: Arc<dyn BranchesEnumerator> = Arc::new(
        ah_core::RemoteBranchesEnumerator::new(mock_client, "http://test".to_string()),
    );
    let agents_enumerator: Arc<dyn ah_core::AgentsEnumerator> = Arc::new(
        ah_core::agent_catalog::MockAgentsEnumerator::new(create_test_catalog()),
    );
    let settings = ah_tui::settings::Settings::from_config()
        .unwrap_or_else(|_| ah_tui::settings::Settings::default());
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

    // Manually set available models
    let catalog = create_test_catalog();
    vm.available_models = catalog.agents.into_iter().map(|m| m.to_agent_choice()).collect();

    // Create a draft card to work with
    vm.create_draft_task(
        "Test task".to_string(),
        "test-repo".to_string(),
        "main".to_string(),
        vec![],
        CardFocusElement::TaskDescription,
    );

    // Open modal
    vm.open_modal(ModalState::ModelSearch);

    // Get the modal and verify original_index is set
    if let Some(modal) = &vm.active_modal {
        match &modal.modal_type {
            ModalType::AgentSelection { options, .. } => {
                assert_eq!(options.len(), 2);

                // Verify original_index matches position in available_models
                for (idx, option) in options.iter().enumerate() {
                    assert_eq!(
                        option.original_index, idx,
                        "original_index should match position in available_models"
                    );

                    // Verify the option corresponds to the correct model
                    let model_at_index = &vm.available_models[option.original_index];
                    assert_eq!(
                        model_at_index.display_name(),
                        option.name,
                        "original_index should point to correct model"
                    );
                }

                // Create modified options with counts to test selection
                let mut modified_options: Vec<AgentSelectionViewModel> = options.to_vec();
                modified_options[0].count = 3;

                // Apply selection using apply_modal_selection
                let first_agent_name = modified_options[0].name.clone();
                vm.apply_modal_selection(
                    ModalType::AgentSelection {
                        options: modified_options,
                        group_states: std::collections::HashMap::new(),
                    },
                    first_agent_name,
                );

                // Verify the selection was applied correctly using original_index
                if let Some(card) = vm.draft_cards.first() {
                    assert_eq!(
                        card.selected_agents.len(),
                        1,
                        "Should have 1 selected agent"
                    );
                    assert_eq!(
                        card.selected_agents[0].count, 3,
                        "Agent should have count of 3"
                    );
                    // Verify it's the correct agent (first one in available_models)
                    assert_eq!(
                        card.selected_agents[0].agent.software,
                        AgentSoftware::Claude
                    );
                }
            }
            _ => panic!("Expected AgentSelection modal"),
        }
    }
}

/// Test that the agent selection modal shows only the models that were
/// chosen in the Settings dialog (Settings::default_agents), falling back
/// to all models when no defaults are configured.
#[test]
fn test_agent_selection_respects_default_agents() {
    use ah_tui::view_model::task_entry::CardFocusElement;
    use ah_tui::view_model::{ModalState, ModalType};

    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(VcsRepo::new(std::path::PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let workspace_terms: Arc<dyn WorkspaceTermsEnumerator> = Arc::new(
        DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let task_manager: Arc<dyn TaskManager> = Arc::new(MockRestClient::new());
    let mock_client = MockRestClient::new();
    let repositories_enumerator: Arc<dyn RepositoriesEnumerator> = Arc::new(
        ah_core::RemoteRepositoriesEnumerator::new(mock_client.clone(), "http://test".to_string()),
    );
    let branches_enumerator: Arc<dyn BranchesEnumerator> = Arc::new(
        ah_core::RemoteBranchesEnumerator::new(mock_client, "http://test".to_string()),
    );

    // Build a catalog and use only the first agent as the default/active agent
    let catalog_for_defaults = create_test_catalog();
    let first_agent_choice = catalog_for_defaults.agents[0].to_agent_choice();

    let agents_enumerator: Arc<dyn ah_core::AgentsEnumerator> = Arc::new(
        ah_core::agent_catalog::MockAgentsEnumerator::new(create_test_catalog()),
    );

    let settings = ah_tui::settings::Settings {
        default_agents: Some(vec![first_agent_choice.clone()]),
        ..ah_tui::settings::Settings::default()
    };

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

    // Manually set available models from the test catalog
    let catalog = create_test_catalog();
    vm.available_models = catalog.agents.into_iter().map(|m| m.to_agent_choice()).collect();

    // Sanity check: catalog has 2 agents, but defaults specify only the first
    assert_eq!(vm.available_models.len(), 2);

    vm.create_draft_task(
        "Test task with defaults".to_string(),
        "test-repo".to_string(),
        "main".to_string(),
        vec![],
        CardFocusElement::TaskDescription,
    );

    // Open the agent selection modal
    vm.open_modal(ModalState::ModelSearch);

    // Verify that only the default/active agent is presented
    if let Some(modal) = &vm.active_modal {
        match &modal.modal_type {
            ModalType::AgentSelection { options, .. } => {
                assert_eq!(options.len(), 1, "Modal should only show the default agent");

                let opt = &options[0];
                let model_at_index = &vm.available_models[opt.original_index];
                assert_eq!(model_at_index.display_name(), opt.name);
                assert_eq!(
                    model_at_index.agent.software,
                    first_agent_choice.agent.software
                );
                assert_eq!(
                    model_at_index.agent.version,
                    first_agent_choice.agent.version
                );
                assert_eq!(model_at_index.model, first_agent_choice.model);
            }
            _ => panic!("Expected AgentSelection modal"),
        }
    } else {
        panic!("Expected an active modal after opening ModelSearch");
    }
}

/// Test that multiple selected agents are all launched (not just the first one)
/// This tests the bug fix where only the first agent would start when multiple agents were selected
#[test]
fn test_multiple_agents_all_launched() {
    use ah_tui::view_model::task_entry::CardFocusElement;
    use ah_tui::view_model::{AgentSelectionViewModel, ModalState, ModalType};

    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(VcsRepo::new(std::path::PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let workspace_terms: Arc<dyn WorkspaceTermsEnumerator> = Arc::new(
        DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let task_manager: Arc<dyn TaskManager> = Arc::new(MockRestClient::new());
    let mock_client = MockRestClient::new();
    let repositories_enumerator: Arc<dyn RepositoriesEnumerator> = Arc::new(
        ah_core::RemoteRepositoriesEnumerator::new(mock_client.clone(), "http://test".to_string()),
    );
    let branches_enumerator: Arc<dyn BranchesEnumerator> = Arc::new(
        ah_core::RemoteBranchesEnumerator::new(mock_client, "http://test".to_string()),
    );
    let agents_enumerator: Arc<dyn ah_core::AgentsEnumerator> = Arc::new(
        ah_core::agent_catalog::MockAgentsEnumerator::new(create_test_catalog()),
    );
    let settings = ah_tui::settings::Settings::from_config()
        .unwrap_or_else(|_| ah_tui::settings::Settings::default());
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

    // Manually set available models
    let catalog = create_test_catalog();
    vm.available_models = catalog.agents.into_iter().map(|m| m.to_agent_choice()).collect();

    // Create a draft card to work with
    vm.create_draft_task(
        "Test multi-agent task".to_string(),
        "test-repo".to_string(),
        "main".to_string(),
        vec![],
        CardFocusElement::TaskDescription,
    );

    // Open modal and select BOTH agents
    vm.open_modal(ModalState::ModelSearch);

    if let Some(modal) = &vm.active_modal {
        match &modal.modal_type {
            ModalType::AgentSelection { options, .. } => {
                assert_eq!(options.len(), 2, "Should have 2 available agents");

                // Create modified options with counts for BOTH agents
                let mut modified_options: Vec<AgentSelectionViewModel> = options.to_vec();
                modified_options[0].count = 2; // Select Test Agent 1 with count 2
                modified_options[1].count = 1; // Select Test Agent 2 with count 1

                // Apply selection for both agents
                vm.apply_modal_selection(
                    ModalType::AgentSelection {
                        options: modified_options,
                        group_states: std::collections::HashMap::new(),
                    },
                    String::new(), // Empty string since we're using multi-select
                );

                // Verify BOTH agents were selected
                if let Some(card) = vm.draft_cards.first() {
                    assert_eq!(
                        card.selected_agents.len(),
                        2,
                        "Should have 2 selected agents (both Test Agent 1 and Test Agent 2)"
                    );

                    // Verify first agent (Claude)
                    assert_eq!(
                        card.selected_agents[0].agent.software,
                        AgentSoftware::Claude,
                        "First agent should be Claude"
                    );
                    assert_eq!(
                        card.selected_agents[0].count, 2,
                        "First agent should have count of 2"
                    );
                    assert_eq!(
                        card.selected_agents[0].model, "model-1",
                        "First agent should have model-1"
                    );

                    // Verify second agent (Opencode)
                    assert_eq!(
                        card.selected_agents[1].agent.software,
                        AgentSoftware::Opencode,
                        "Second agent should be Opencode"
                    );
                    assert_eq!(
                        card.selected_agents[1].count, 1,
                        "Second agent should have count of 1"
                    );
                    assert_eq!(
                        card.selected_agents[1].model, "model-2",
                        "Second agent should have model-2"
                    );
                }
            }
            _ => panic!("Expected AgentSelection modal"),
        }
    }

    // Note: Testing the actual launch behavior requires integration testing
    // with a real or mock multiplexer. This test verifies that the selection
    // is correctly stored in the draft card with both agents and their counts.
    // The fix in local_task_manager.rs ensures the loop iterates over all
    // selected agents and passes each one to get_agent_command_with_options.
}

/// Verifies the model list is refreshed periodically so newly discovered models
/// show up without restarting the dashboard.
#[tokio::test]
async fn test_models_auto_refresh_without_restart() {
    let first_catalog = create_single_agent_catalog("Claude Opus 4.5", "opus");
    let second_catalog = create_single_agent_catalog("Claude Opus 4.6", "opus-4.6");
    let enumerator: Arc<dyn ah_core::AgentsEnumerator> =
        Arc::new(RotatingAgentsEnumerator::new(vec![
            first_catalog,
            second_catalog,
        ]));
    let (mut vm, _rx) = create_test_view_model_with_agents(enumerator);

    vm.set_agents_refresh_interval(Duration::from_millis(25));
    vm.start_background_loading();

    let initial_deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < initial_deadline {
        vm.check_background_loading();
        if vm
            .available_models
            .iter()
            .any(|model| model.display_name().contains("Claude Opus 4.5"))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    assert!(
        vm.available_models
            .iter()
            .any(|model| model.display_name().contains("Claude Opus 4.5")),
        "initial refresh should load first catalog"
    );

    tokio::time::sleep(Duration::from_millis(40)).await;

    let refresh_deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < refresh_deadline {
        vm.update(ah_tui::view_model::Msg::Tick).expect("tick update should succeed");
        if vm
            .available_models
            .iter()
            .any(|model| model.display_name().contains("Claude Opus 4.6"))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    assert!(
        vm.available_models
            .iter()
            .any(|model| model.display_name().contains("Claude Opus 4.6")),
        "periodic refresh should replace model list with newly discovered catalog"
    );
}
