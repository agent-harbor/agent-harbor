// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

//! An open dashboard starts no agent until the person picks one
//! (`specs/ACP.md` § "Model Discovery & Routing").
//!
//! The dashboard's view model runs over the real local agent catalog. The only
//! programs on `PATH` are stand-ins for agents, each of which writes a line to
//! a marker file whenever it is started, whatever its arguments. The dashboard
//! refreshes its agent list every 30 seconds; the test shortens that interval
//! and waits for three refreshes after the opening one, which is more than an
//! open dashboard does in 60 seconds.
//!
//! One test in this binary: it sets the process's `PATH` and home.

// An `AH_HOME` of this test process's own, set before `main`.
#[path = "support/user_config_home.rs"]
mod user_config_home;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ah_core::agent_catalog::AgentCatalogResult;
use ah_core::{
    AgentsEnumerator, DefaultWorkspaceTermsEnumerator, LocalAgentCatalog, LocalAgentCatalogConfig,
    WorkspaceFilesEnumerator,
};
use ah_domain_types::{AgentCatalog, AgentSoftware, ExperimentalFeature};
use ah_repo::VcsRepo;
use ah_rest_mock_client::MockRestClient;
use ah_tui::tui_config::TuiConfig;
use ah_tui::view_model::{Msg, ViewModel};
use ah_workflows::{WorkflowConfig, WorkflowProcessor};

/// How long the test waits for a refresh of the agent list.
const REFRESH_BOUND: Duration = Duration::from_secs(60);

/// The real local catalog, counting the refreshes the dashboard asks for.
struct CountedCatalog {
    catalog: LocalAgentCatalog,
    refreshes: AtomicUsize,
}

#[async_trait::async_trait]
impl AgentsEnumerator for CountedCatalog {
    async fn enumerate_agents(&self) -> AgentCatalogResult<AgentCatalog> {
        self.catalog.enumerate_agents().await
    }

    async fn refresh(&self) -> AgentCatalogResult<AgentCatalog> {
        let built = AgentsEnumerator::refresh(&self.catalog).await;
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        built
    }
}

/// A dashboard's view model over `agents`.
fn dashboard(agents: Arc<dyn AgentsEnumerator>) -> ViewModel {
    let files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(VcsRepo::new(std::path::PathBuf::from(".")).expect("the test's repository"));
    let client = MockRestClient::new();
    let (ui_tx, _ui_rx) = crossbeam_channel::unbounded();
    ViewModel::new_with_background_loading_and_current_repo(
        Arc::clone(&files),
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default())),
        Arc::new(DefaultWorkspaceTermsEnumerator::new(files)),
        Arc::new(MockRestClient::new()),
        Arc::new(ah_core::RemoteRepositoriesEnumerator::new(
            client.clone(),
            "http://test".to_string(),
        )),
        Arc::new(ah_core::RemoteBranchesEnumerator::new(
            client,
            "http://test".to_string(),
        )),
        agents,
        ah_tui::settings::Settings::default(),
        TuiConfig::default(),
        None,
        ui_tx,
    )
}

/// Tick the dashboard, as its event loop does, until the catalog was refreshed
/// `wanted` times and the dashboard took the last result.
async fn tick_until_refreshed(vm: &mut ViewModel, catalog: &CountedCatalog, wanted: usize) {
    let deadline = Instant::now() + REFRESH_BOUND;
    while catalog.refreshes.load(Ordering::SeqCst) < wanted {
        assert!(
            Instant::now() < deadline,
            "refresh {wanted} of the agent list did not come within {REFRESH_BOUND:?}"
        );
        vm.update(Msg::Tick).expect("tick");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    vm.update(Msg::Tick).expect("tick");
}

/// The programs started so far, one line each.
fn started(marker: &Path) -> String {
    std::fs::read_to_string(marker).unwrap_or_default()
}

/// Opening the dashboard starts none of the installed agents, and neither does
/// a refresh on its timer. The control: the start a pick leads to, made here by
/// the call `ah agent models` makes rather than through the dashboard, leaves
/// one line in the marker.
#[tokio::test]
async fn an_open_dashboard_starts_no_agent_until_one_is_picked() {
    let dir = tempfile::tempdir().expect("tempdir");
    let marker = dir.path().join("started");
    let bin = dir.path().join("bin");
    let home = dir.path().join("home");
    for folder in [&bin, &home] {
        std::fs::create_dir(folder).expect("create a folder");
    }
    for name in [
        "claude",
        "claude-code-acp",
        "codex",
        "codex-acp",
        "opencode",
        "opencode-local",
        "goose",
    ] {
        let agent = bin.join(name);
        ah_test_process_tree::write_executable(
            &agent,
            format!("#!/bin/sh\necho '{name}' >> '{}'\n", marker.display()),
        )
        .expect("write a stand-in");
    }

    let catalog = Arc::new(CountedCatalog {
        catalog: LocalAgentCatalog::new(LocalAgentCatalogConfig {
            executable_paths: vec![],
            health_check_timeout: Duration::from_secs(5),
            query_third_party_apis: false,
            cache_ttl: Duration::from_secs(300),
            experimental_features: vec![ExperimentalFeature::Goose],
        }),
        refreshes: AtomicUsize::new(0),
    });
    let agents: Arc<dyn AgentsEnumerator> = catalog.clone();
    let mut vm = dashboard(agents);

    // The only test of this binary, on its one thread: nothing reads the
    // environment meanwhile.
    std::env::set_var("PATH", &bin);
    std::env::set_var("HOME", &home);
    std::env::set_var("_AH_TEST_HOME", &home);
    for name in ["AH_CLAUDE_BINARY", "AH_CODEX_BINARY"] {
        std::env::remove_var(name);
    }

    vm.start_background_loading();
    tick_until_refreshed(&mut vm, &catalog, 1).await;
    assert_eq!(
        started(&marker),
        "",
        "opening the dashboard started an agent"
    );
    let listed = |software| vm.available_models.iter().any(|m| m.agent.software == software);
    assert!(
        listed(AgentSoftware::Claude) && listed(AgentSoftware::Opencode),
        "vacuity: the installed agents are listed"
    );

    vm.set_agents_refresh_interval(Duration::from_millis(10));
    tick_until_refreshed(&mut vm, &catalog, 4).await;
    assert_eq!(started(&marker), "", "the refresh timer started an agent");

    // The picked agent, as `ah agent models` asks it for its models.
    let command = AgentsEnumerator::enumerate_agents(catalog.as_ref())
        .await
        .expect("the catalog")
        .agents
        .into_iter()
        .find(|agent| agent.agent.software == AgentSoftware::Opencode)
        .and_then(|agent| agent.acp_stdio_launch_command)
        .expect("OpenCode is launched over ACP");
    let _ = ah_core::acp_probing::probe_agent_models(&command, "picked").await;
    let started = started(&marker);
    assert_eq!(
        started.lines().count(),
        1,
        "the picked agent was not started exactly once: {started}"
    );
    assert!(started.starts_with("opencode"), "{started}");
}
