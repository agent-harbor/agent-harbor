// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for loading branch options based on the current draft repository.

mod common;

use ah_core::{BranchesEnumerator, RepositoriesEnumerator, WorkspaceFilesEnumerator};
use ah_domain_types::{Branch, Repository};
use ah_rest_mock_client::MockRestClient;
use ah_tui::settings::Settings;
use ah_tui::tui_config::TuiConfig;
use ah_tui::view_model::ViewModel;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone)]
struct EmptyRepositoriesEnumerator;

#[async_trait::async_trait]
impl RepositoriesEnumerator for EmptyRepositoriesEnumerator {
    async fn list_repositories(&self) -> Vec<Repository> {
        Vec::new()
    }

    fn description(&self) -> &str {
        "empty"
    }
}

#[derive(Clone)]
struct RecordingBranchesEnumerator {
    calls: Arc<Mutex<Vec<String>>>,
    branches: Vec<String>,
}

impl RecordingBranchesEnumerator {
    fn new(calls: Arc<Mutex<Vec<String>>>, branches: Vec<String>) -> Self {
        Self { calls, branches }
    }
}

#[async_trait::async_trait]
impl BranchesEnumerator for RecordingBranchesEnumerator {
    async fn list_branches(&self, repository_id: &str) -> Vec<Branch> {
        self.calls.lock().expect("lock branch calls").push(repository_id.to_string());
        self.branches
            .iter()
            .cloned()
            .map(|name| Branch {
                name,
                is_default: false,
                ..Branch::default()
            })
            .collect()
    }

    fn description(&self) -> &str {
        "recording"
    }
}

#[tokio::test]
async fn start_background_loading_loads_branches_for_current_repository() {
    let (mut log, log_path) =
        common::create_test_log("start_background_loading_loads_branches_for_repo");

    let calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(common::TestWorkspaceFilesEnumerator::new(vec![
            "src/main.rs".to_string(),
            "Cargo.toml".to_string(),
        ]));
    let workspace_workflows: Arc<dyn ah_workflows::WorkspaceWorkflowsEnumerator> =
        Arc::new(common::TestWorkspaceWorkflowsEnumerator::new(vec![
            "test-workflow".to_string(),
            "another-workflow".to_string(),
        ]));
    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );

    let task_manager = Arc::new(MockRestClient::new());
    let repositories_enumerator: Arc<dyn RepositoriesEnumerator> =
        Arc::new(EmptyRepositoriesEnumerator);
    let branches_enumerator: Arc<dyn BranchesEnumerator> =
        Arc::new(RecordingBranchesEnumerator::new(
            Arc::clone(&calls),
            vec!["main".to_string(), "feature/test".to_string()],
        ));
    let agents_enumerator: Arc<dyn ah_core::AgentsEnumerator> =
        Arc::new(ah_core::agent_catalog::MockAgentsEnumerator::new(
            ah_core::agent_catalog::RemoteAgentCatalog::default_catalog(),
        ));

    let settings = Settings {
        workspace_suggestions: Some(true),
        ..Default::default()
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
        Some("/tmp/example-repo".to_string()),
        ui_tx,
    );

    let expected_repository =
        vm.draft_cards.first().map(|card| card.repository.clone()).unwrap_or_default();
    writeln!(log, "expected repository: {}", expected_repository).ok();

    vm.start_background_loading();

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        vm.check_background_loading();
        if !vm.available_branches.is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }

    let observed_calls = calls.lock().expect("lock branch calls").clone();
    writeln!(log, "observed branch calls: {:?}", observed_calls).ok();
    writeln!(log, "available_branches: {:?}", vm.available_branches).ok();

    assert_eq!(
        observed_calls.as_slice(),
        std::slice::from_ref(&expected_repository),
        "expected branches enumerator to be called with current draft repository; log: {}",
        common::format_log_hint(&log_path, &mut log)
    );
    let branch_names: Vec<String> =
        vm.available_branches.iter().map(|b| b.name.clone()).collect();
    assert_eq!(
        branch_names,
        vec!["main".to_string(), "feature/test".to_string()],
        "expected available branches to be populated; log: {}",
        common::format_log_hint(&log_path, &mut log)
    );
}
