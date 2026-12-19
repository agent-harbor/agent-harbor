// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Production default-provider routing contracts.
//!
//! A WebUI task omits `llmProvider`; the server must inject the operator's
//! endpoint, model, and server-owned placeholder provenance before handing the
//! request to the session store. These tests drive the bound HTTP server and
//! inspect the resulting launch session instead of testing a private helper.

mod common;

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, LlmApiStyle, LlmProviderConfig, OutputConfig,
    RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::models::SessionStore;
use common::rest_harness::RestHarness;
use common::test_controller::TestTaskController;

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/ah-rest-server/default-provider-routing");
        std::fs::create_dir_all(&directory).expect("create default-provider test log directory");
        let path = directory.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("create default-provider test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl std::fmt::Display) {
        writeln!(self.file, "{message}").expect("write default-provider test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn webui_task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "route this WebUI task through the production provider".to_string(),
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
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Copilot,
                version: "latest".to_string(),
            },
            model: "default".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("GitHub Copilot".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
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

fn production_config() -> ServerConfig {
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("test bind address"),
        enable_cors: true,
        ..ServerConfig::default()
    };
    config.acp.enabled = false;
    config.acp.bind_addr = "127.0.0.1:0".parse().expect("test ACP bind address");
    config.execution.default_llm_provider_url =
        Some("https://production-provider.example.test/v1".to_string());
    config.execution.default_model = Some("gpt-5.4-production".to_string());
    config
}

#[tokio::test]
async fn webui_created_task_carries_default_provider_provenance_and_model_to_launch_session() {
    let mut log = TestLog::new("webui-default-provider-launch-session");
    let harness =
        RestHarness::start_with_config(Arc::new(TestTaskController::new()), production_config())
            .await;
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("HTTP client")
        .post(format!("{}/api/v1/tasks", harness.rest_url))
        .json(&webui_task_request())
        .send()
        .await
        .expect("create task over the bound REST server");
    let status = response.status();
    let response_body = response.text().await.expect("read create-task response");
    log.record(format!("status={status}"));
    assert_eq!(status.as_u16(), 201, "log={}", log.path.display());
    let created: CreateTaskResponse =
        serde_json::from_str(&response_body).expect("decode create-task response");
    let session_id = created.session_ids.first().expect("one launch session");
    let internal_session = harness
        .session_store
        .get_session(session_id)
        .await
        .expect("read launch session")
        .expect("launch session exists");
    let provider = internal_session
        .session
        .llm_provider
        .as_ref()
        .expect("operator default provider reached the launch session");

    assert_eq!(
        provider.base_url.as_str(),
        "https://production-provider.example.test/v1"
    );
    assert_eq!(provider.api_style, LlmApiStyle::OpenAi);
    assert_eq!(provider.model.as_deref(), Some("gpt-5.4-production"));
    assert_eq!(
        provider.api_key,
        ah_agents::llm_credentials::REST_DEFAULT_PROVIDER_PLACEHOLDER_KEY
    );
    assert!(provider.api_key_is_placeholder);
    assert_eq!(internal_session.session.agent.model, "default");

    harness.shutdown();
}

#[tokio::test]
async fn task_callers_cannot_forge_server_owned_placeholder_provenance() {
    let mut log = TestLog::new("caller-placeholder-provenance-rejected");
    let harness =
        RestHarness::start_with_config(Arc::new(TestTaskController::new()), production_config())
            .await;
    let mut request = webui_task_request();
    request.llm_provider = Some(LlmProviderConfig {
        api_style: LlmApiStyle::OpenAi,
        base_url: "https://caller-provider.example.test/v1".parse().expect("provider URL"),
        api_key: "caller-configured-secret".to_string(),
        api_key_is_placeholder: true,
        model: Some("caller-model".to_string()),
    });

    let client = reqwest::Client::builder().no_proxy().build().expect("HTTP client");
    for forged_value in [
        serde_json::json!(true),
        serde_json::json!(false),
        serde_json::json!("not-even-a-boolean"),
    ] {
        let mut body = serde_json::to_value(&request).expect("encode task request");
        body["llmProvider"]["apiKeyIsPlaceholder"] = forged_value.clone();
        let response = client
            .post(format!("{}/api/v1/tasks", harness.rest_url))
            .json(&body)
            .send()
            .await
            .expect("post forged provenance");
        let status = response.status();
        let response_body = response.text().await.expect("read rejection");
        log.record(format!(
            "forged_value={forged_value} status={status} body={response_body}"
        ));

        assert_eq!(status.as_u16(), 400);
        assert!(response_body.contains("apiKeyIsPlaceholder is server-managed"));
        assert!(!response_body.contains("caller-configured-secret"));
    }

    // The literal alone grants no provenance. A caller is allowed to use a
    // value that happens to equal Agent Harbor's stand-in, and it must remain a
    // caller-configured credential rather than gaining access to an executor's
    // ambient key.
    let provider = request.llm_provider.as_mut().expect("caller provider");
    provider.api_key =
        ah_agents::llm_credentials::REST_DEFAULT_PROVIDER_PLACEHOLDER_KEY.to_string();
    let response = client
        .post(format!("{}/api/v1/tasks", harness.rest_url))
        .json(&request)
        .send()
        .await
        .expect("post unmarked placeholder-shaped configured credential");
    let status = response.status();
    let response_body = response.text().await.expect("read accepted task");
    log.record(format!("unmarked_literal_status={status}"));
    assert_eq!(status.as_u16(), 201, "body={response_body}");
    let created: CreateTaskResponse =
        serde_json::from_str(&response_body).expect("decode accepted task response");
    let session = harness
        .session_store
        .get_session(created.session_ids.first().expect("one accepted launch session"))
        .await
        .expect("read accepted launch session")
        .expect("accepted launch session exists");
    let provider = session.session.llm_provider.expect("caller provider persisted");
    assert_eq!(
        provider.api_key,
        ah_agents::llm_credentials::REST_DEFAULT_PROVIDER_PLACEHOLDER_KEY
    );
    assert!(
        !provider.api_key_is_placeholder,
        "value equality must never create trusted placeholder provenance"
    );
    harness.shutdown();
}
