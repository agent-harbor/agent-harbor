// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4 e2e test for the on-demand fallback endpoint
//! `POST /api/v1/sessions/{id}/resolve-path`: a real REST server resolves
//! representative tokens against a real workspace and returns
//! `none | unique | ambiguous` outcomes (`specs/Clickable-Identifiers.md`).

#![cfg(unix)]

use std::{collections::HashMap, path::Path, time::Duration};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, LinkResolution, OutputConfig, RepoConfig, RepoMode, ResolvePathResponse,
    RuntimeConfig, RuntimeType,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use tokio::task::JoinHandle;

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_server(state: AppState) -> anyhow::Result<RunningServer> {
    let mut config = state.config.clone();
    config.bind_addr = "127.0.0.1:0".parse()?;
    config.enable_cors = true;
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_for_health(&base_url).await;
    Ok(RunningServer { base_url, handle })
}

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn sample_task_request(workspace: &Path) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "resolve-path e2e".to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Claude Sonnet".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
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
        extensions: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

async fn create_server(temp: &Path) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, _abort) = deps.into_state_with_abort_handles();
    start_server(state).await
}

async fn resolve(
    http: &reqwest::Client,
    base_url: &str,
    session_id: &str,
    token: &str,
) -> ResolvePathResponse {
    let url = format!("{base_url}/api/v1/sessions/{session_id}/resolve-path");
    let resp = http
        .post(&url)
        .json(&serde_json::json!({ "token": token }))
        .send()
        .await
        .expect("resolve-path request");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::OK,
        "resolve-path returned non-200 for token {token:?}"
    );
    resp.json::<ResolvePathResponse>().await.expect("decode response")
}

#[tokio::test]
async fn e2e_resolve_path_fallback_endpoint_returns_expected_outcomes() -> anyhow::Result<()> {
    // Real workspace with a unique file, an ambiguous basename, and no match.
    let temp = tempfile::tempdir()?;
    let ws = temp.path().join("workspace");
    std::fs::create_dir_all(ws.join("src"))?;
    std::fs::create_dir_all(ws.join("lib"))?;
    std::fs::write(ws.join("src/foo.rs"), b"// src foo\n")?;
    std::fs::write(ws.join("lib/foo.rs"), b"// lib foo\n")?;
    std::fs::write(ws.join("README.md"), b"# readme\n")?;

    let server = create_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client.create_task(&sample_task_request(&ws)).await?;
    let session_id = task.session_ids.first().expect("session id").clone();

    let http = reqwest::Client::new();

    // unique: only README.md has this basename.
    let unique = resolve(&http, &server.base_url, &session_id, "README.md").await;
    assert_eq!(
        unique.resolution,
        LinkResolution::Unique,
        "README.md unique: {unique:?}"
    );
    assert_eq!(unique.candidates.len(), 1);
    assert_eq!(unique.candidates[0].path_str(), "README.md");

    // ambiguous: two `foo.rs` files across src/ and lib/.
    let ambiguous = resolve(&http, &server.base_url, &session_id, "foo.rs").await;
    assert_eq!(
        ambiguous.resolution,
        LinkResolution::Ambiguous,
        "bare foo.rs ambiguous: {ambiguous:?}"
    );
    let paths: Vec<String> = ambiguous.candidates.iter().map(|c| c.path_str()).collect();
    assert!(paths.contains(&"src/foo.rs".to_string()), "{paths:?}");
    assert!(paths.contains(&"lib/foo.rs".to_string()), "{paths:?}");

    // prefix filter narrows the ambiguous basename to a unique target.
    let filtered = resolve(&http, &server.base_url, &session_id, "src/foo.rs").await;
    assert_eq!(
        filtered.resolution,
        LinkResolution::Unique,
        "src/foo.rs unique: {filtered:?}"
    );
    assert_eq!(filtered.candidates[0].path_str(), "src/foo.rs");

    // none: no such file.
    let none = resolve(&http, &server.base_url, &session_id, "does_not_exist.zzz").await;
    assert_eq!(
        none.resolution,
        LinkResolution::None,
        "missing token none: {none:?}"
    );
    assert!(none.candidates.is_empty());

    server.stop().await;
    Ok(())
}
