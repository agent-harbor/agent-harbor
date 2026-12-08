// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA1: a task created for a workspace (`CreateTaskRequest.workspace.id`, the
//! workspace's `ws_<ULID>` identity) records it on the task and its sessions,
//! and each session's configuration resolution — the one the server's
//! Extensions consumption reads, `GET /api/v1/sessions/{id}/configuration` —
//! merges that workspace's DB workspace layer and no other's
//! (`specs/Workspace-Repositories.md` §"Configuration source and precedence";
//! `specs/REST-Service/API.md` §"Workspaces").
//!
//! # Mocks
//!
//! The server runs on `MockServerDependencies`: the mock session store and
//! task controller keep a created session from launching an agent, which this
//! test does not need — it checks what task creation records and what session
//! resolution merges, both of which run in the production handlers over the
//! real (in-memory SQLite) database.

use std::collections::HashMap;
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, CreateWorkspaceRequest, ExtensionOptionsScope,
    ExtensionsWithEntry, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionConfiguration, SetExtensionDefaultsRequest, Workspace, WorkspaceConfig,
};
use ah_rest_server::state::AppState;
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use reqwest::Client;

async fn spawn_mock_server() -> (String, AppState) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("test bind addr"),
        enable_cors: true,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let state = deps.into_state();
    let state_for_test = state.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind server");
    let base_url = format!("http://{}", bound.local_addr());
    tokio::spawn(async move {
        bound.serve().await.expect("server run");
    });
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(resp) = Client::new().get(&healthz).send().await {
            if resp.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server never became healthy"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    (base_url, state_for_test)
}

fn agent_choice() -> AgentChoice {
    AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "sonnet".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some("Claude".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    }
}

fn task_request(workspace: Option<WorkspaceConfig>) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: Some("tenant-demo".into()),
        project_id: Some("project-demo".into()),
        prompt: "wa1 workspace scope".to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Disabled,
            devcontainer_path: None,
            resources: None,
        },
        workspace,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![agent_choice()],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

fn workspace_named(id: &str) -> Option<WorkspaceConfig> {
    Some(WorkspaceConfig {
        id: Some(id.to_string()),
        snapshot_preference: Vec::new(),
    })
}

async fn create_workspace(base_url: &str, name: &str) -> Workspace {
    Client::new()
        .post(format!("{base_url}/api/v1/workspaces"))
        .json(&CreateWorkspaceRequest {
            name: name.to_string(),
        })
        .send()
        .await
        .expect("create workspace")
        .json()
        .await
        .expect("workspace JSON")
}

async fn enable_at_workspace(base_url: &str, workspace: &Workspace, extra: &str) {
    let response = Client::new()
        .put(format!("{base_url}/api/v1/extensions/defaults"))
        .json(&SetExtensionDefaultsRequest {
            scope: ExtensionOptionsScope::Workspace,
            workspace_id: Some(workspace.id.clone()),
            repo_id: None,
            add: vec![ExtensionsWithEntry {
                name: extra.to_string(),
                version: None,
                options: None,
            }],
            remove: Vec::new(),
        })
        .send()
        .await
        .expect("PUT extras defaults");
    assert!(
        response.status().is_success(),
        "PUT extras defaults: {}",
        response.status()
    );
}

async fn session_configuration(base_url: &str, session_id: &str) -> SessionConfiguration {
    let response = Client::new()
        .get(format!(
            "{base_url}/api/v1/sessions/{session_id}/configuration"
        ))
        .send()
        .await
        .expect("GET session configuration");
    assert!(
        response.status().is_success(),
        "GET session configuration: {}",
        response.status()
    );
    response.json().await.expect("session configuration JSON")
}

fn enabled(configuration: &SessionConfiguration, extra: &str) -> Option<bool> {
    configuration
        .document
        .pointer(&format!("/extensions/{extra}/enabled"))
        .and_then(serde_json::Value::as_bool)
}

/// A task created for workspace A records A on the task and its session, and
/// the session resolves A's DB workspace value with its `db-workspace` origin.
///
/// Negative control: B's value does not reach A's session; a task that names
/// no workspace resolves neither; a task naming a workspace the caller's scope
/// does not have is refused (`404`, nothing created) and a malformed identity
/// is `400`.
///
/// Vacuity guard: both values are stored, each under its own workspace's
/// identity.
#[tokio::test]
async fn test_task_workspace_identity_reaches_session_configuration() {
    let (base_url, state) = spawn_mock_server().await;
    let a = create_workspace(&base_url, "alpha").await;
    let b = create_workspace(&base_url, "beta").await;
    enable_at_workspace(&base_url, &a, "wa1-task-a").await;
    enable_at_workspace(&base_url, &b, "wa1-task-b").await;
    let stored: Vec<(String, String)> = sqlx::query_as(
        "SELECT scope_key, document FROM config_fragments WHERE scope = 'workspace' \
         ORDER BY scope_key",
    )
    .fetch_all(state.db.pool())
    .await
    .expect("stored values");

    let client = Client::new();
    let created: CreateTaskResponse = client
        .post(format!("{base_url}/api/v1/tasks"))
        .json(&task_request(workspace_named(&a.id)))
        .send()
        .await
        .expect("create task")
        .json()
        .await
        .expect("create task JSON");
    let session_id = created.session_ids.first().cloned().expect("a session");
    let recorded: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT (SELECT workspace_uid FROM tasks WHERE id = ?), \
                (SELECT workspace_uid FROM sessions WHERE id = ?)",
    )
    .bind(&created.task_id)
    .bind(&session_id)
    .fetch_one(state.db.pool())
    .await
    .expect("recorded workspace");
    let configuration = session_configuration(&base_url, &session_id).await;

    let unscoped: CreateTaskResponse = client
        .post(format!("{base_url}/api/v1/tasks"))
        .json(&task_request(None))
        .send()
        .await
        .expect("create unscoped task")
        .json()
        .await
        .expect("create task JSON");
    let unscoped_configuration =
        session_configuration(&base_url, unscoped.session_ids.first().expect("a session")).await;

    let tasks_before_refusals: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks")
        .fetch_one(state.db.pool())
        .await
        .expect("count tasks");
    let unknown = client
        .post(format!("{base_url}/api/v1/tasks"))
        .json(&task_request(workspace_named(
            "ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6",
        )))
        .send()
        .await
        .expect("create task for an unknown workspace");
    let malformed = client
        .post(format!("{base_url}/api/v1/tasks"))
        .json(&task_request(workspace_named("alpha")))
        .send()
        .await
        .expect("create task for a malformed identity");
    let tasks_after_refusals: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks")
        .fetch_one(state.db.pool())
        .await
        .expect("count tasks");

    // Vacuity guard.
    let mut expected_keys = vec![a.id.clone(), b.id.clone()];
    expected_keys.sort();
    assert_eq!(
        stored.iter().map(|(key, _)| key.clone()).collect::<Vec<_>>(),
        expected_keys,
        "vacuity: one value per workspace, keyed by identity"
    );

    assert_eq!(recorded, (Some(a.id.clone()), Some(a.id.clone())));
    assert_eq!(configuration.workspace_id.as_deref(), Some(a.id.as_str()));
    assert_eq!(
        enabled(&configuration, "wa1-task-a"),
        Some(true),
        "{configuration:?}"
    );
    assert_eq!(
        configuration.origins.get("extensions.wa1-task-a.enabled").map(String::as_str),
        Some("db-workspace")
    );
    assert_eq!(
        configuration.fragments.get("extensions.wa1-task-a.enabled").map(String::as_str),
        Some("extensions")
    );
    assert_eq!(
        enabled(&configuration, "wa1-task-b"),
        None,
        "another workspace's value"
    );
    assert_eq!(unscoped_configuration.workspace_id, None);
    assert_eq!(enabled(&unscoped_configuration, "wa1-task-a"), None);
    assert_eq!(enabled(&unscoped_configuration, "wa1-task-b"), None);
    assert_eq!(unknown.status().as_u16(), 404);
    assert_eq!(malformed.status().as_u16(), 400);
    assert_eq!(
        tasks_after_refusals, tasks_before_refusals,
        "a refused task creates nothing"
    );
}
