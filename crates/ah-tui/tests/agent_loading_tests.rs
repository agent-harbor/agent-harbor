// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::sync::Arc;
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
        default_count: 1,
        default_settings: std::collections::HashMap::new(),
        settings_schema_ref: None,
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
        default_count: 1,
        default_settings: std::collections::HashMap::new(),
        settings_schema_ref: None,
        acp_stdio_launch_command: None,
    };

    AgentCatalog {
        agents: vec![test_agent_1, test_agent_2],
        last_updated: Some(1234567890),
        source: Some("test".to_string()),
    }
}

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
