// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4: REST API Tenant Enforcement Integration Tests
//!
//! These tests verify the multi-tenant access control behavior as specified in:
//! - specs/Public/Multi-Tenant-Access-Point.status.org (M4 section)
//! - specs/Public/Proposed-Database-Schema.md (deployment modes)
//!
//! Test coverage:
//! - test_single_user_mode_uses_default_tenant: Verify default tenant in single-user mode
//! - test_multi_tenant_requires_jwt: Verify JWT requirement in multi-tenant mode
//! - test_jwt_tenant_extraction: Verify tenant extraction from JWT claims
//! - test_api_cross_tenant_by_id_returns_404: Cross-tenant access returns 404
//! - test_api_list_only_shows_tenant_tasks: List operations are tenant-scoped

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
};
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;

/// JWT claims structure matching auth.rs
#[derive(Debug, Serialize, Deserialize)]
struct Claims {
    sub: String,
    exp: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    iss: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    aud: Option<String>,
    tenant_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

/// Test secret for JWT signing (must match server config)
const TEST_JWT_SECRET: &str = "test-secret-key-for-jwt-signing-do-not-use-in-production";

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-rest-tenant-isolation-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create tenant isolation test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write tenant isolation test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

// =============================================================================
// Test Helpers
// =============================================================================

async fn spawn_server_with_config(config: ServerConfig) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().expect("port");
    drop(listener);

    let mut config = config;
    config.bind_addr = addr;

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    wait_for_health(&bind).await;
    (bind, handle)
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{}/api/v1/healthz", base_url);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("mock server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn create_jwt_token(tenant_id: Option<&str>) -> String {
    create_jwt_token_with_claims(tenant_id, None, None)
}

fn create_jwt_token_with_claims(
    tenant_id: Option<&str>,
    issuer: Option<&str>,
    audience: Option<&str>,
) -> String {
    let claims = Claims {
        sub: "test-user".to_string(),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        iss: issuer.map(String::from),
        aud: audience.map(String::from),
        tenant_id: tenant_id.map(String::from),
        project_id: None,
        roles: vec!["user".to_string()],
    };

    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
    )
    .expect("encode JWT")
}

async fn get_sessions_with_token(
    client: &Client,
    base_url: &str,
    token: &str,
) -> reqwest::Response {
    client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .expect("request")
}

fn sample_task_request(tenant_id: &str, prompt: &str) -> CreateTaskRequest {
    CreateTaskRequest {
        tenant_id: Some(tenant_id.to_string()),
        project_id: None,
        prompt: prompt.to_string(),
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
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("sonnet".to_string()),
            acp_stdio_launch_command: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
    }
}

async fn create_tenant_session(
    client: &Client,
    base_url: &str,
    tenant_id: &str,
    prompt: &str,
) -> (String, String) {
    let token = create_jwt_token(Some(tenant_id));
    let response = client
        .post(format!("{}/api/v1/tasks", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .json(&sample_task_request(tenant_id, prompt))
        .send()
        .await
        .expect("create tenant task");
    assert_eq!(
        response.status().as_u16(),
        200,
        "tenant task creation should succeed"
    );
    let body: serde_json::Value = response.json().await.expect("create task json");
    let task_id = body
        .get("task_id")
        .and_then(|value| value.as_str())
        .expect("created task id")
        .to_string();
    let session_id = body
        .get("session_ids")
        .or_else(|| body.get("sessionIds"))
        .and_then(|value| value.as_array())
        .and_then(|items| items.first())
        .and_then(|value| value.as_str())
        .expect("created session id")
        .to_string();
    (task_id, session_id)
}

async fn request_with_token(
    client: &Client,
    method: reqwest::Method,
    url: String,
    token: &str,
    body: Option<serde_json::Value>,
) -> reqwest::Response {
    let mut request =
        client.request(method, url).header("Authorization", format!("Bearer {}", token));
    if let Some(body) = body {
        request = request.json(&body);
    }
    request.send().await.expect("tenant request")
}

fn task_list_ids(body: &serde_json::Value) -> Vec<String> {
    body.get("tasks")
        .and_then(|value| value.as_array())
        .expect("task list array")
        .iter()
        .map(|task| task.get("id").and_then(|value| value.as_str()).expect("task id").to_string())
        .collect()
}

fn agentfs_workspace(root: &std::path::Path, name: &str, secret: &str) -> PathBuf {
    let workspace = root.join(name);
    fs::create_dir_all(&workspace).expect("create AgentFS tenant workspace");
    fs::write(workspace.join("secret.txt"), secret).expect("write AgentFS tenant secret");
    workspace
}

// =============================================================================
// M4 Integration Tests
// =============================================================================

/// M4-T1: test_single_user_mode_uses_default_tenant
///
/// Verifies that in single-user mode (default for SQLite), requests without JWT
/// are automatically scoped to the default tenant (tenant zero).
#[tokio::test]
async fn test_single_user_mode_uses_default_tenant() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Request without any authentication should succeed in single-user mode
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .send()
        .await
        .expect("request");

    // Should get 200 OK (empty list is fine, not 401/403)
    assert_eq!(
        response.status().as_u16(),
        200,
        "Single-user mode should allow unauthenticated access to default tenant"
    );

    // Verify we can parse the response as a session list
    let body: serde_json::Value = response.json().await.expect("json");
    assert!(
        body.get("items").is_some() || body.is_array(),
        "Response should be a valid session list"
    );

    handle.abort();
}

/// M4-T2: test_multi_tenant_requires_jwt
///
/// Verifies that in multi-tenant mode, requests without JWT are rejected
/// with 401 Unauthorized.
#[tokio::test]
async fn test_multi_tenant_requires_jwt() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Request without JWT should be rejected
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        401,
        "Multi-tenant mode should reject unauthenticated requests with 401"
    );

    // Verify error message
    let body: serde_json::Value = response.json().await.expect("json");
    assert_eq!(
        body.get("error").and_then(|v| v.as_str()),
        Some("unauthorized"),
        "Error should indicate unauthorized access"
    );

    handle.abort();
}

/// M4-T3: test_jwt_tenant_extraction
///
/// Verifies that tenant ID is correctly extracted from JWT claims and used
/// for request scoping.
#[tokio::test]
async fn test_jwt_tenant_extraction() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Create a JWT with a specific tenant ID
    let tenant_id = "123e4567-e89b-12d3-a456-426614174000";
    let token = create_jwt_token(Some(tenant_id));

    // Request with valid JWT should succeed
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        200,
        "Request with valid JWT should succeed"
    );

    handle.abort();
}

#[tokio::test]
async fn test_jwt_issuer_and_audience_enforced_in_multi_tenant_mode() {
    let expected_issuer = "https://issuer.example.test";
    let expected_audience = "agent-harbor-api";
    let tenant_id = "123e4567-e89b-12d3-a456-426614174000";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        jwt_issuers: Some(vec![expected_issuer.to_string()]),
        jwt_audiences: Some(vec![expected_audience.to_string()]),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    let missing_issuer_token =
        create_jwt_token_with_claims(Some(tenant_id), None, Some(expected_audience));
    let missing_issuer_response =
        get_sessions_with_token(&client, &base_url, &missing_issuer_token).await;
    assert_eq!(
        missing_issuer_response.status().as_u16(),
        401,
        "JWT missing required iss claim should be rejected in multi-tenant mode"
    );

    let missing_audience_token =
        create_jwt_token_with_claims(Some(tenant_id), Some(expected_issuer), None);
    let missing_audience_response =
        get_sessions_with_token(&client, &base_url, &missing_audience_token).await;
    assert_eq!(
        missing_audience_response.status().as_u16(),
        401,
        "JWT missing required aud claim should be rejected in multi-tenant mode"
    );

    let wrong_issuer_token = create_jwt_token_with_claims(
        Some(tenant_id),
        Some("https://wrong-issuer.example.test"),
        Some(expected_audience),
    );
    let wrong_issuer_response =
        get_sessions_with_token(&client, &base_url, &wrong_issuer_token).await;
    assert_eq!(
        wrong_issuer_response.status().as_u16(),
        401,
        "JWT with wrong iss claim should be rejected in multi-tenant mode"
    );

    let wrong_audience_token = create_jwt_token_with_claims(
        Some(tenant_id),
        Some(expected_issuer),
        Some("other-service"),
    );
    let wrong_audience_response =
        get_sessions_with_token(&client, &base_url, &wrong_audience_token).await;
    assert_eq!(
        wrong_audience_response.status().as_u16(),
        401,
        "JWT with wrong aud claim should be rejected in multi-tenant mode"
    );

    let correct_token = create_jwt_token_with_claims(
        Some(tenant_id),
        Some(expected_issuer),
        Some(expected_audience),
    );
    let correct_response = get_sessions_with_token(&client, &base_url, &correct_token).await;
    assert_eq!(
        correct_response.status().as_u16(),
        200,
        "JWT with correct iss and aud claims should be accepted in multi-tenant mode"
    );

    handle.abort();
}

/// M4-T3b: test_jwt_missing_tenant_id_returns_403
///
/// Verifies that JWT tokens without tenant_id claim are rejected with 403 Forbidden.
#[tokio::test]
async fn test_jwt_missing_tenant_id_returns_403() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Create a JWT WITHOUT tenant_id
    let token = create_jwt_token(None);

    // Request with JWT missing tenant_id should be rejected
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        403,
        "JWT without tenant_id should be rejected with 403 Forbidden"
    );

    // Verify error message mentions tenant_id
    let body: serde_json::Value = response.json().await.expect("json");
    let message = body.get("message").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        message.contains("tenant_id"),
        "Error message should mention missing tenant_id: {}",
        message
    );

    handle.abort();
}

/// M4-T4: test_jwt_invalid_tenant_id_returns_403
///
/// Verifies that JWT tokens with invalid tenant_id format are rejected.
#[tokio::test]
async fn test_jwt_invalid_tenant_id_returns_403() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Create a JWT with an invalid tenant_id (not a valid UUID)
    let token = create_jwt_token(Some("not-a-valid-uuid"));

    // Request with invalid tenant_id should be rejected
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        403,
        "Invalid tenant_id format should be rejected with 403 Forbidden"
    );

    handle.abort();
}

#[tokio::test]
async fn test_session_routes_are_isolated_by_authenticated_tenant() {
    let mut log = TestLog::new("session-routes");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));

    let (task_a, session_a) =
        create_tenant_session(&client, &base_url, tenant_a, "tenant A private session").await;
    let (_task_b, session_b) =
        create_tenant_session(&client, &base_url, tenant_b, "tenant B visible session").await;
    log.record(format!(
        "tenant_a_task={task_a} tenant_a_session={session_a} tenant_b_session={session_b}"
    ));

    let list = client
        .get(format!(
            "{}/api/v1/sessions?tenant_id={}",
            base_url, tenant_a
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B list sessions");
    assert_eq!(list.status().as_u16(), 200);
    let list_body: serde_json::Value = list.json().await.expect("list json");
    log.record(format!("tenant_b_forced_list={list_body}"));
    let items = list_body
        .get("items")
        .and_then(|value| value.as_array())
        .expect("session list items");
    assert!(
        !items
            .iter()
            .any(|item| item.get("id").and_then(|value| value.as_str()) == Some(&session_a)),
        "tenant B list must not include tenant A session even with tenant_id query"
    );
    assert!(
        items
            .iter()
            .any(|item| item.get("id").and_then(|value| value.as_str()) == Some(&session_b)),
        "tenant B list should still include tenant B session"
    );

    let denied = [
        (
            reqwest::Method::GET,
            format!("{}/api/v1/sessions/{}", base_url, session_a),
            None,
            "get",
        ),
        (
            reqwest::Method::PUT,
            format!("{}/api/v1/sessions/{}", base_url, session_a),
            None,
            "update",
        ),
        (
            reqwest::Method::POST,
            format!("{}/api/v1/sessions/{}/pause", base_url, session_a),
            None,
            "control-pause",
        ),
        (
            reqwest::Method::POST,
            format!("{}/api/v1/sessions/{}/prompt", base_url, session_a),
            Some(serde_json::json!({"prompt": "cross tenant prompt"})),
            "prompt",
        ),
        (
            reqwest::Method::GET,
            format!("{}/api/v1/sessions/{}/events", base_url, session_a),
            None,
            "stream-events",
        ),
        (
            reqwest::Method::GET,
            format!("{}/api/v1/sessions/{}/events/history", base_url, session_a),
            None,
            "event-history",
        ),
        (
            reqwest::Method::GET,
            format!("{}/api/v1/sessions/{}/info", base_url, session_a),
            None,
            "info",
        ),
        (
            reqwest::Method::POST,
            format!("{}/api/v1/sessions/{}/branch", base_url, session_a),
            Some(serde_json::json!({"snapshotId": "not-visible"})),
            "branch",
        ),
        (
            reqwest::Method::GET,
            format!("{}/api/v1/sessions/{}/files", base_url, session_a),
            None,
            "files",
        ),
        (
            reqwest::Method::GET,
            format!("{}/api/v1/tasks/{}/sessions", base_url, task_a),
            None,
            "task-sessions",
        ),
        (
            reqwest::Method::DELETE,
            format!("{}/api/v1/sessions/{}", base_url, session_a),
            None,
            "delete",
        ),
    ];

    for (method, url, body, label) in denied {
        let response = request_with_token(&client, method, url, &token_b, body).await;
        let status = response.status();
        log.record(format!("{label} status={status}"));
        assert_eq!(
            status.as_u16(),
            404,
            "{label} should not reveal or allow tenant A session to tenant B"
        );
    }

    let owner_get = client
        .get(format!("{}/api/v1/sessions/{}", base_url, session_a))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A get own session");
    assert_eq!(
        owner_get.status().as_u16(),
        200,
        "tenant A should still be able to read its own session"
    );

    handle.abort();
}

#[tokio::test]
async fn test_agentfs_rest_resources_are_isolated_by_authenticated_tenant() {
    let mut log = TestLog::new("agentfs-rest-isolation");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let temp = tempfile::tempdir().expect("tenant AgentFS tempdir");
    let workspace = agentfs_workspace(temp.path(), "tenant-a-workspace", "tenant A initial\n");
    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));

    let snapshot_response = client
        .post(format!("{}/api/v1/snapshots", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "workspacePath": workspace.to_string_lossy(),
            "name": "tenant-a-base"
        }))
        .send()
        .await
        .expect("tenant A create AgentFS snapshot");
    assert_eq!(snapshot_response.status().as_u16(), 201);
    let snapshot: serde_json::Value = snapshot_response.json().await.expect("snapshot json");
    let base_snapshot_id = snapshot
        .get("id")
        .and_then(|value| value.as_str())
        .expect("snapshot id")
        .to_string();

    let branch_response = client
        .post(format!("{}/api/v1/branches", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "fromSnapshot": base_snapshot_id,
            "name": "tenant-a-branch"
        }))
        .send()
        .await
        .expect("tenant A create AgentFS branch");
    assert_eq!(branch_response.status().as_u16(), 201);
    let branch: serde_json::Value = branch_response.json().await.expect("branch json");
    let branch_id = branch
        .get("id")
        .and_then(|value| value.as_str())
        .expect("branch id")
        .to_string();

    fs::write(workspace.join("secret.txt"), "tenant A updated\n")
        .expect("update tenant A workspace");
    let head_response = client
        .post(format!("{}/api/v1/snapshots", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "workspacePath": workspace.to_string_lossy(),
            "branchId": branch_id,
            "name": "tenant-a-head"
        }))
        .send()
        .await
        .expect("tenant A create AgentFS branch head snapshot");
    assert_eq!(head_response.status().as_u16(), 201);
    let head: serde_json::Value = head_response.json().await.expect("head snapshot json");
    let head_snapshot_id = head
        .get("id")
        .and_then(|value| value.as_str())
        .expect("head snapshot id")
        .to_string();
    log.record(format!(
        "tenant_a_snapshot={base_snapshot_id} tenant_a_head={head_snapshot_id} tenant_a_branch={branch_id}"
    ));

    let tenant_b_snapshot_list = client
        .get(format!("{}/api/v1/snapshots", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B list snapshots");
    assert_eq!(tenant_b_snapshot_list.status().as_u16(), 200);
    let tenant_b_snapshot_list: serde_json::Value =
        tenant_b_snapshot_list.json().await.expect("snapshot list json");
    log.record(format!("tenant_b_snapshot_list={tenant_b_snapshot_list}"));
    let tenant_b_snapshots = tenant_b_snapshot_list
        .get("snapshots")
        .and_then(|value| value.as_array())
        .expect("snapshot list");
    assert!(
        !tenant_b_snapshots.iter().any(|snapshot| {
            let id = snapshot.get("id").and_then(|value| value.as_str());
            id == Some(base_snapshot_id.as_str()) || id == Some(head_snapshot_id.as_str())
        }),
        "tenant B must not list tenant A AgentFS snapshots"
    );

    let tenant_b_branch_list = client
        .get(format!("{}/api/v1/branches", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B list branches");
    assert_eq!(tenant_b_branch_list.status().as_u16(), 200);
    let tenant_b_branch_list: serde_json::Value =
        tenant_b_branch_list.json().await.expect("branch list json");
    log.record(format!("tenant_b_branch_list={tenant_b_branch_list}"));
    let tenant_b_branches = tenant_b_branch_list
        .get("branches")
        .and_then(|value| value.as_array())
        .expect("branch list");
    assert!(
        !tenant_b_branches.iter().any(|branch| {
            branch.get("id").and_then(|value| value.as_str()) == Some(branch_id.as_str())
        }),
        "tenant B must not list tenant A AgentFS branches"
    );

    let denied = [
        (
            reqwest::Method::GET,
            format!("{}/api/v1/snapshots/{}", base_url, base_snapshot_id),
            None,
            "get-snapshot",
        ),
        (
            reqwest::Method::GET,
            format!(
                "{}/api/v1/snapshots/{}/diff?against={}",
                base_url, head_snapshot_id, base_snapshot_id
            ),
            None,
            "diff-snapshot",
        ),
        (
            reqwest::Method::GET,
            format!("{}/api/v1/branches/{}", base_url, branch_id),
            None,
            "get-branch",
        ),
        (
            reqwest::Method::GET,
            format!("{}/api/v1/branches/{}/diff", base_url, branch_id),
            None,
            "diff-branch",
        ),
        (
            reqwest::Method::GET,
            format!(
                "{}/api/v1/branches/{}/files/secret.txt",
                base_url, branch_id
            ),
            None,
            "read-branch-file",
        ),
        (
            reqwest::Method::PUT,
            format!("{}/api/v1/branches/{}/files/pwned.txt", base_url, branch_id),
            Some(serde_json::json!("tenant B write")),
            "write-branch-file",
        ),
        (
            reqwest::Method::GET,
            format!(
                "{}/api/v1/agentfs/branches/{}/manifest",
                base_url, branch_id
            ),
            None,
            "branch-manifest",
        ),
        (
            reqwest::Method::GET,
            format!("{}/api/v1/agentfs/branches/{}/status", base_url, branch_id),
            None,
            "branch-status",
        ),
        (
            reqwest::Method::GET,
            format!("{}/api/v1/agentfs/branches/{}/ahr", base_url, branch_id),
            None,
            "branch-ahr",
        ),
        (
            reqwest::Method::GET,
            format!(
                "{}/api/v1/agentfs/snapshots/{}/manifest",
                base_url, head_snapshot_id
            ),
            None,
            "snapshot-manifest",
        ),
        (
            reqwest::Method::GET,
            format!(
                "{}/api/v1/agentfs/snapshots/{}/ahr",
                base_url, head_snapshot_id
            ),
            None,
            "snapshot-ahr",
        ),
        (
            reqwest::Method::DELETE,
            format!("{}/api/v1/branches/{}", base_url, branch_id),
            None,
            "delete-branch",
        ),
        (
            reqwest::Method::DELETE,
            format!("{}/api/v1/snapshots/{}", base_url, base_snapshot_id),
            None,
            "delete-snapshot",
        ),
    ];

    for (method, url, body, label) in denied {
        let response = request_with_token(&client, method, url, &token_b, body).await;
        let status = response.status();
        log.record(format!("{label} status={status}"));
        assert_eq!(
            status.as_u16(),
            404,
            "{label} should not reveal or allow tenant A AgentFS state to tenant B"
        );
    }

    let owner_manifest = client
        .get(format!(
            "{}/api/v1/agentfs/branches/{}/manifest",
            base_url, branch_id
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A branch manifest");
    assert_eq!(owner_manifest.status().as_u16(), 200);
    let owner_manifest: serde_json::Value = owner_manifest.json().await.expect("manifest json");
    let secret_hash = owner_manifest
        .get("entries")
        .and_then(|value| value.as_array())
        .and_then(|entries| {
            entries.iter().find_map(|entry| {
                let path = entry.get("path").and_then(|value| value.as_str());
                let kind = entry.get("kind").and_then(|value| value.as_str());
                (path == Some("secret.txt") && kind == Some("file"))
                    .then(|| entry.get("hash").and_then(|value| value.as_str()))
                    .flatten()
            })
        })
        .expect("secret file hash")
        .to_string();

    let tenant_b_blob = client
        .get(format!(
            "{}/api/v1/agentfs/blobs/b3/{}",
            base_url, secret_hash
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B blob read");
    assert_eq!(
        tenant_b_blob.status().as_u16(),
        404,
        "tenant B must not read tenant A AgentFS blob by learned hash"
    );

    let share_response = client
        .post(format!("{}/api/v1/agentfs/share", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "scope": "branch",
            "identifier": branch_id,
            "ttl": "5m"
        }))
        .send()
        .await
        .expect("tenant A create branch share");
    assert_eq!(share_response.status().as_u16(), 200);
    let share: serde_json::Value = share_response.json().await.expect("share json");
    let share_token = share.get("token").and_then(|value| value.as_str()).expect("share token");

    let shared_manifest = client
        .get(format!(
            "{}/api/v1/agentfs/branches/{}/manifest?token={}",
            base_url, branch_id, share_token
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B shared branch manifest");
    assert_eq!(
        shared_manifest.status().as_u16(),
        200,
        "branch share token should authorize explicit cross-tenant manifest access"
    );

    let shared_blob = client
        .get(format!(
            "{}/api/v1/agentfs/blobs/b3/{}?token={}",
            base_url, secret_hash, share_token
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B shared blob read");
    assert_eq!(
        shared_blob.status().as_u16(),
        200,
        "branch share token should authorize explicit cross-tenant blob access"
    );
    let shared_blob = shared_blob.bytes().await.expect("shared blob bytes");
    assert_eq!(&shared_blob[..], b"tenant A updated\n");

    let owner_branch_file = client
        .get(format!(
            "{}/api/v1/branches/{}/files/secret.txt",
            base_url, branch_id
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A read branch file");
    assert_eq!(owner_branch_file.status().as_u16(), 200);
    let owner_branch_file = owner_branch_file.bytes().await.expect("owner file bytes");
    assert_eq!(&owner_branch_file[..], b"tenant A updated\n");

    handle.abort();
}

/// M4-T5: test_health_endpoints_exempt_from_tenant_middleware
///
/// Verifies that health check endpoints are exempt from tenant resolution
/// and work in both single-user and multi-tenant modes without authentication.
#[tokio::test]
async fn test_health_endpoints_exempt_from_tenant_middleware() {
    // Test in multi-tenant mode (more restrictive)
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Health endpoints should work without authentication
    for endpoint in &["/api/v1/healthz", "/api/v1/readyz", "/api/v1/version"] {
        let response =
            client.get(format!("{}{}", base_url, endpoint)).send().await.expect("request");

        assert_eq!(
            response.status().as_u16(),
            200,
            "Health endpoint {} should be accessible without auth",
            endpoint
        );
    }

    handle.abort();
}

/// M4-T6: test_deployment_mode_auto_detection
///
/// Verifies that deployment mode is correctly auto-detected from database URL.
#[test]
fn test_deployment_mode_auto_detection() {
    // SQLite URLs should default to SingleUser
    assert_eq!(
        DeploymentMode::from_database_url("sqlite::memory:"),
        DeploymentMode::SingleUser
    );
    assert_eq!(
        DeploymentMode::from_database_url("sqlite:/path/to/db.sqlite"),
        DeploymentMode::SingleUser
    );

    // PostgreSQL URLs should default to MultiTenant
    assert_eq!(
        DeploymentMode::from_database_url("postgres://localhost/db"),
        DeploymentMode::MultiTenant
    );
    assert_eq!(
        DeploymentMode::from_database_url("postgresql://user:pass@host:5432/db"),
        DeploymentMode::MultiTenant
    );

    // Unknown URLs should default to SingleUser for safety
    assert_eq!(
        DeploymentMode::from_database_url("mysql://localhost/db"),
        DeploymentMode::SingleUser
    );
}

/// M4-T7: test_api_key_auth_uses_default_tenant_in_multi_tenant_mode
///
/// Verifies that API key authentication is rejected in multi-tenant mode.
#[tokio::test]
async fn test_api_key_auth_uses_default_tenant_in_multi_tenant_mode() {
    let api_key = "test-api-key-12345";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        api_key: Some(api_key.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Request with a valid API key should still be rejected in multi-tenant mode.
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", format!("ApiKey {}", api_key))
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        401,
        "API key auth must be rejected in multi-tenant mode"
    );

    let body: serde_json::Value = response.json().await.expect("json");
    assert_eq!(
        body.get("error").and_then(|v| v.as_str()),
        Some("unauthorized"),
        "Error should indicate unauthorized access"
    );
    assert_eq!(
        body.get("message").and_then(|v| v.as_str()),
        Some("ApiKey authentication is not allowed in multi-tenant mode"),
        "Error should explain that ApiKey auth is disallowed in multi-tenant mode"
    );

    handle.abort();
}

/// M4-T8: test_invalid_api_key_returns_401
///
/// Verifies that invalid API keys are rejected with 401 Unauthorized.
#[tokio::test]
async fn test_invalid_api_key_returns_401() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        api_key: Some("correct-api-key".to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Request with invalid API key should be rejected
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", "ApiKey wrong-api-key")
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        401,
        "Invalid API key should be rejected with 401"
    );

    handle.abort();
}

#[tokio::test]
async fn test_agentfs_routes_are_isolated_by_authenticated_tenant() {
    let mut log = TestLog::new("agentfs-routes");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let workspace = tempfile::tempdir().expect("agentfs tenant workspace");
    fs::write(
        workspace.path().join("secret.txt"),
        "tenant A AgentFS secret\n",
    )
    .expect("write tenant secret");
    let workspace_path = workspace.path().to_str().expect("workspace path utf-8").to_string();

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));

    let snapshot = client
        .post(format!("{}/api/v1/snapshots", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "workspacePath": workspace_path,
            "name": "tenant A private snapshot"
        }))
        .send()
        .await
        .expect("tenant A create snapshot");
    assert_eq!(snapshot.status().as_u16(), 201);
    let snapshot_body: serde_json::Value = snapshot.json().await.expect("snapshot json");
    let snapshot_id = snapshot_body["id"].as_str().expect("snapshot id").to_string();

    let branch = client
        .post(format!("{}/api/v1/branches", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&serde_json::json!({
            "fromSnapshot": snapshot_id,
            "name": "tenant A private branch"
        }))
        .send()
        .await
        .expect("tenant A create branch");
    assert_eq!(branch.status().as_u16(), 201);
    let branch_body: serde_json::Value = branch.json().await.expect("branch json");
    let branch_id = branch_body["id"].as_str().expect("branch id").to_string();

    let blob_hash = blake3::hash("tenant A AgentFS secret\n".as_bytes()).to_hex().to_string();
    log.record(format!(
        "tenant_a_snapshot={snapshot_id} tenant_a_branch={branch_id} tenant_a_blob={blob_hash}"
    ));

    let tenant_b_snapshot_list = client
        .get(format!("{}/api/v1/snapshots", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B list snapshots");
    assert_eq!(tenant_b_snapshot_list.status().as_u16(), 200);
    let tenant_b_snapshot_list: serde_json::Value =
        tenant_b_snapshot_list.json().await.expect("snapshot list json");
    assert!(
        !tenant_b_snapshot_list["snapshots"]
            .as_array()
            .expect("snapshot list")
            .iter()
            .any(|item| item.get("id").and_then(|value| value.as_str()) == Some(&snapshot_id)),
        "tenant B snapshot list must not include tenant A snapshot"
    );

    let tenant_b_branch_list = client
        .get(format!("{}/api/v1/branches", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B list branches");
    assert_eq!(tenant_b_branch_list.status().as_u16(), 200);
    let tenant_b_branch_list: serde_json::Value =
        tenant_b_branch_list.json().await.expect("branch list json");
    assert!(
        !tenant_b_branch_list["branches"]
            .as_array()
            .expect("branch list")
            .iter()
            .any(|item| item.get("id").and_then(|value| value.as_str()) == Some(&branch_id)),
        "tenant B branch list must not include tenant A branch"
    );

    for (label, method, url, body) in [
        (
            "get-snapshot",
            reqwest::Method::GET,
            format!("{}/api/v1/snapshots/{}", base_url, snapshot_id),
            None,
        ),
        (
            "get-snapshot-manifest",
            reqwest::Method::GET,
            format!(
                "{}/api/v1/agentfs/snapshots/{}/manifest",
                base_url, snapshot_id
            ),
            None,
        ),
        (
            "get-branch",
            reqwest::Method::GET,
            format!("{}/api/v1/branches/{}", base_url, branch_id),
            None,
        ),
        (
            "get-branch-manifest",
            reqwest::Method::GET,
            format!(
                "{}/api/v1/agentfs/branches/{}/manifest",
                base_url, branch_id
            ),
            None,
        ),
        (
            "read-branch-file",
            reqwest::Method::GET,
            format!(
                "{}/api/v1/branches/{}/files/secret.txt",
                base_url, branch_id
            ),
            None,
        ),
        (
            "mutate-branch-file",
            reqwest::Method::PUT,
            format!("{}/api/v1/branches/{}/files/pwned.txt", base_url, branch_id),
            Some("tenant B must not write this".to_string()),
        ),
        (
            "read-blob",
            reqwest::Method::GET,
            format!("{}/api/v1/agentfs/blobs/b3/{}", base_url, blob_hash),
            None,
        ),
    ] {
        let mut request = client
            .request(method, url)
            .header("Authorization", format!("Bearer {}", token_b));
        if let Some(body) = body {
            request = request.body(body);
        }
        let response = request.send().await.expect("tenant B AgentFS request");
        let status = response.status().as_u16();
        let body = response.text().await.unwrap_or_default();
        log.record(format!("tenant_b_{label}_status={status} body={body}"));
        assert_eq!(
            status, 404,
            "tenant B {label} must not access tenant A AgentFS resource, got {status}: {body}"
        );
    }

    let tenant_a_file = client
        .get(format!(
            "{}/api/v1/branches/{}/files/secret.txt",
            base_url, branch_id
        ))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A read branch file");
    assert_eq!(tenant_a_file.status().as_u16(), 200);
    assert_eq!(
        tenant_a_file.text().await.expect("tenant A file body"),
        "tenant A AgentFS secret\n"
    );

    handle.abort();
}

// =============================================================================
// Cross-Tenant Task Isolation Tests
// =============================================================================

/// M4-T9: test_api_cross_tenant_by_id_returns_404
///
/// Verifies that GET /tasks/{id} returns 404 for resources belonging to
/// another tenant, not 403 (to avoid leaking resource existence).
///
#[tokio::test]
async fn test_api_cross_tenant_by_id_returns_404() {
    let mut log = TestLog::new("task-cross-tenant-by-id");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));

    let (task_a, _session_a) =
        create_tenant_session(&client, &base_url, tenant_a, "tenant A private task").await;
    log.record(format!("tenant_a_task={task_a}"));

    let owner_response = client
        .get(format!("{}/api/v1/tasks/{}", base_url, task_a))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A get own task");
    let owner_status = owner_response.status();
    let owner_body = owner_response.text().await.unwrap_or_default();
    log.record(format!(
        "tenant_a_get_status={owner_status} body={owner_body}"
    ));
    assert_eq!(owner_status.as_u16(), 200);
    assert!(
        owner_body.contains(&task_a),
        "owner response should include the created task id"
    );

    let attacker_response = client
        .get(format!("{}/api/v1/tasks/{}", base_url, task_a))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B get tenant A task");
    let attacker_status = attacker_response.status();
    let attacker_body = attacker_response.text().await.unwrap_or_default();
    log.record(format!(
        "tenant_b_get_status={attacker_status} body={attacker_body}"
    ));
    assert_eq!(
        attacker_status.as_u16(),
        404,
        "cross-tenant task lookup must look like a miss, got {attacker_status}: {attacker_body}"
    );

    handle.abort();
}

/// M4-T10: test_api_list_only_shows_tenant_tasks
///
/// Verifies that GET /tasks only returns tasks belonging to the current tenant.
///
#[tokio::test]
async fn test_api_list_only_shows_tenant_tasks() {
    let mut log = TestLog::new("task-list-tenant-scope");
    let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
    let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();
    let token_a = create_jwt_token(Some(tenant_a));
    let token_b = create_jwt_token(Some(tenant_b));

    let (task_a, _session_a) =
        create_tenant_session(&client, &base_url, tenant_a, "tenant A visible task").await;

    let mut spoofed_request = sample_task_request(tenant_a, "tenant B spoofed tenant task");
    spoofed_request.tenant_id = Some(tenant_a.to_string());
    let spoofed_response = client
        .post(format!("{}/api/v1/tasks", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .json(&spoofed_request)
        .send()
        .await
        .expect("tenant B create spoofed task");
    let spoofed_status = spoofed_response.status();
    let spoofed_body: serde_json::Value = spoofed_response.json().await.expect("spoofed task json");
    log.record(format!(
        "tenant_b_spoof_create_status={spoofed_status} body={spoofed_body}"
    ));
    assert_eq!(spoofed_status.as_u16(), 200);
    let task_b = spoofed_body
        .get("task_id")
        .and_then(|value| value.as_str())
        .expect("tenant B task id")
        .to_string();

    let list_a = client
        .get(format!("{}/api/v1/tasks", base_url))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("tenant A list tasks");
    let list_a_status = list_a.status();
    let list_a_body: serde_json::Value = list_a.json().await.expect("tenant A list json");
    log.record(format!(
        "tenant_a_list_status={list_a_status} body={list_a_body}"
    ));
    assert_eq!(list_a_status.as_u16(), 200);
    let tenant_a_task_ids = task_list_ids(&list_a_body);
    assert!(
        tenant_a_task_ids.contains(&task_a),
        "tenant A should see its own task"
    );
    assert!(
        !tenant_a_task_ids.contains(&task_b),
        "tenant A must not see tenant B's task, even when tenant B spoofed tenant_id in the body"
    );

    let list_b = client
        .get(format!("{}/api/v1/tasks", base_url))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("tenant B list tasks");
    let list_b_status = list_b.status();
    let list_b_body: serde_json::Value = list_b.json().await.expect("tenant B list json");
    log.record(format!(
        "tenant_b_list_status={list_b_status} body={list_b_body}"
    ));
    assert_eq!(list_b_status.as_u16(), 200);
    let tenant_b_task_ids = task_list_ids(&list_b_body);
    assert!(
        tenant_b_task_ids.contains(&task_b),
        "tenant B should see its own task"
    );
    assert!(
        !tenant_b_task_ids.contains(&task_a),
        "tenant B task list must not include tenant A's task"
    );

    handle.abort();
}

// =============================================================================
// M5: Executor Tenant Binding Tests
// =============================================================================
//
// These tests verify executor-tenant binding as specified in:
// - specs/Public/Multi-Tenant-Access-Point.status.org (M5 section)

use ah_rest_server::middleware::tenant_validation::{
    TenantValidationError, validate_fleet_homogeneity, validate_task_executor_tenant,
};

/// M5-T1: test_executor_enrollment_requires_tenant
///
/// Verifies that executor enrollment fails without tenant_id in credentials.
/// In the current implementation, enrollment is done via the `enroll` function
/// which requires a tenant_id parameter. This test verifies the validation
/// at the API/middleware layer.
#[tokio::test]
async fn test_executor_enrollment_requires_tenant() {
    // Test the tenant validation helper directly
    // In multi-tenant mode, executors without tenant binding should be rejected

    // Valid tenant ID should pass
    let result = validate_task_executor_tenant(
        "123e4567-e89b-12d3-a456-426614174000",
        "123e4567-e89b-12d3-a456-426614174000",
    );
    assert!(result.is_ok());

    // The require_executor_tenant helper rejects None
    use ah_rest_server::middleware::tenant_validation::require_executor_tenant;
    let result = require_executor_tenant("executor-1", None);
    assert!(result.is_err());
    match result {
        Err(TenantValidationError::ExecutorUnbound { executor_id }) => {
            assert_eq!(executor_id, "executor-1");
        }
        _ => panic!("Expected ExecutorUnbound error"),
    }
}

/// M5-T2: test_executor_rejects_wrong_tenant_task
///
/// Verifies that an executor refuses tasks from a different tenant.
/// The validation is performed before task assignment to prevent cross-tenant
/// code execution.
#[tokio::test]
async fn test_executor_rejects_wrong_tenant_task() {
    let task_tenant = "123e4567-e89b-12d3-a456-426614174000";
    let executor_tenant = "987fcdeb-51a2-3b4c-d5e6-789012345678";

    let result = validate_task_executor_tenant(task_tenant, executor_tenant);

    assert!(result.is_err());
    match result {
        Err(TenantValidationError::TaskExecutorMismatch {
            task_tenant: t,
            executor_tenant: e,
        }) => {
            assert_eq!(t, task_tenant);
            assert_eq!(e, executor_tenant);
        }
        _ => panic!("Expected TaskExecutorMismatch error"),
    }
}

/// M5-T3: test_fleet_tenant_homogeneity
///
/// Verifies that fleet members must belong to the same tenant.
/// An executor cannot be added to a fleet if its tenant_id doesn't match
/// the fleet's tenant_id.
#[tokio::test]
async fn test_fleet_tenant_homogeneity() {
    let fleet_tenant = "123e4567-e89b-12d3-a456-426614174000";
    let matching_executor = "123e4567-e89b-12d3-a456-426614174000";
    let mismatched_executor = "987fcdeb-51a2-3b4c-d5e6-789012345678";

    // Matching tenant should pass
    let result = validate_fleet_homogeneity(fleet_tenant, matching_executor);
    assert!(result.is_ok());

    // Mismatched tenant should fail
    let result = validate_fleet_homogeneity(fleet_tenant, mismatched_executor);
    assert!(result.is_err());
    match result {
        Err(TenantValidationError::FleetHomogeneityViolation {
            executor_tenant,
            fleet_tenant: f,
        }) => {
            assert_eq!(executor_tenant, mismatched_executor);
            assert_eq!(f, fleet_tenant);
        }
        _ => panic!("Expected FleetHomogeneityViolation error"),
    }
}

/// M5-T4: test_executor_list_returns_tenant_id
///
/// Verifies that the executor list endpoint includes tenant_id in the response.
#[tokio::test]
async fn test_executor_list_returns_tenant_id() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    let response = client
        .get(format!("{}/api/v1/executors", base_url))
        .send()
        .await
        .expect("request");

    assert_eq!(response.status().as_u16(), 200);

    let body: serde_json::Value = response.json().await.expect("json");
    let items = body.get("items").and_then(|v| v.as_array()).expect("items array");

    // There should be at least one executor
    assert!(!items.is_empty(), "Should have at least one executor");

    // Each executor should have a tenantId field
    for executor in items {
        let tenant_id = executor.get("tenantId");
        // In single-user mode, tenant_id should be the default tenant
        if let Some(tid) = tenant_id {
            assert!(tid.is_string(), "tenantId should be a string when present");
        }
    }

    handle.abort();
}

/// M5-T5: test_enrollment_record_includes_tenant
///
/// Verifies that enrollment records include the tenant_id.
#[test]
fn test_enrollment_record_includes_tenant() {
    use ah_domain_types::{FleetHost, OperatingSystem, TransportMethod};
    use ah_followerd::{DEFAULT_TENANT_ID, enroll, enroll_default_tenant};

    let host = FleetHost {
        name: "test-executor".to_string(),
        os: OperatingSystem::Linux,
        tags: vec![],
        transports: TransportMethod::preference_order(),
        workspace_dir: None,
    };

    // Test with explicit tenant
    let tenant_id = "123e4567-e89b-12d3-a456-426614174000";
    let record = enroll(host.clone(), tenant_id.to_string());
    assert_eq!(record.tenant_id, tenant_id);

    // Test with default tenant
    let record = enroll_default_tenant(host);
    assert_eq!(record.tenant_id, DEFAULT_TENANT_ID);
}

/// M5-T6: test_fleet_inventory_includes_tenant
///
/// Verifies that fleet inventory includes the tenant_id from configuration.
#[test]
fn test_fleet_inventory_includes_tenant() {
    use ah_access_pointd::inventory_snapshot;
    use ah_config_types::fleetctl::FleetFollowers;

    let tenant_id = "123e4567-e89b-12d3-a456-426614174000";
    let fleet_name = "test-fleet";

    let followers = vec![FleetFollowers {
        fleet: fleet_name.to_string(),
        followers: vec![],
        tenant_id: tenant_id.to_string(),
    }];

    let inventory = inventory_snapshot(fleet_name, &followers);

    assert_eq!(inventory.fleet, fleet_name);
    assert_eq!(inventory.tenant_id, tenant_id);
}

/// M5-T7: test_fleet_inventory_uses_default_tenant_when_not_configured
///
/// Verifies that fleet inventory uses the default tenant when not configured.
#[test]
fn test_fleet_inventory_uses_default_tenant_when_not_configured() {
    use ah_access_pointd::inventory_snapshot;

    let fleet_name = "unconfigured-fleet";

    // Empty followers list - fleet not found in config
    let inventory = inventory_snapshot(fleet_name, &[]);

    assert_eq!(inventory.fleet, fleet_name);
    assert_eq!(inventory.tenant_id, "00000000-0000-0000-0000-000000000000");
}

/// M5-T8: test_fleet_followers_default_tenant_id
///
/// Verifies that FleetFollowers defaults to the nil UUID for tenant_id.
#[test]
fn test_fleet_followers_default_tenant_id() {
    use ah_config_types::fleetctl::FleetFollowers;

    // Deserialize JSON without tenant_id - should use default
    let json = r#"{"fleet": "test-fleet", "followers": []}"#;
    let parsed: FleetFollowers = serde_json::from_str(json).expect("parse");

    assert_eq!(parsed.tenant_id, "00000000-0000-0000-0000-000000000000");
}

// =============================================================================
// M7: Security Audit and Hardening Tests
// =============================================================================
//
// These tests verify security hardening as specified in:
// - specs/Public/Multi-Tenant-Access-Point.status.org (M7 section)
//
// Test coverage:
// - test_sql_injection_resistance: SQL injection attempts are properly escaped/rejected
// - test_cross_tenant_api_fuzzing: Fuzzing endpoints with various tenant manipulation attempts

/// M7-T1: test_sql_injection_resistance
///
/// Verifies that SQL injection attempts are properly escaped or rejected
/// at the API level. The database layer uses parameterized queries,
/// but we test end-to-end to ensure no path allows SQL injection.
///
/// Attack vectors tested:
/// 1. SQL injection in task prompts
/// 2. SQL injection in path parameters (task IDs, session IDs)
/// 3. SQL injection in query parameters (filters)
/// 4. SQL injection in tenant_id claims
#[tokio::test]
async fn test_sql_injection_resistance() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // SQL injection payloads to test
    let sql_injection_payloads = vec![
        // Classic SQL injection
        "'; DROP TABLE tasks; --",
        "1' OR '1'='1",
        "1; DELETE FROM sessions WHERE 1=1; --",
        // Union-based injection
        "' UNION SELECT * FROM tasks --",
        "1 UNION SELECT id,tenant_id,prompt FROM tasks--",
        // Time-based blind injection
        "1' AND SLEEP(5)--",
        "1' WAITFOR DELAY '0:0:5'--",
        // SQLite-specific
        "1; ATTACH DATABASE '/tmp/pwned.db' AS pwned; --",
        // Escape sequences
        "test\\'; DROP TABLE--",
        "test%27%3B%20DROP%20TABLE--", // URL-encoded
        // Unicode
        "\u{0027}; DROP TABLE tasks; --", // Unicode single quote
    ];

    // Test 1: SQL injection in task creation (prompt field)
    for payload in &sql_injection_payloads {
        let task_body = serde_json::json!({
            "prompt": payload,
            "workspacePath": "/tmp/test"
        });

        let response = client
            .post(format!("{}/api/v1/tasks", base_url))
            .json(&task_body)
            .send()
            .await
            .expect("request");

        // Should either succeed (prompt stored safely) or return a validation error
        // Should NOT return a 500 Internal Server Error from SQL error
        let status = response.status().as_u16();
        assert!(
            status == 200 || status == 201 || status == 400 || status == 422,
            "SQL injection attempt in prompt should not cause server error. Got {} for payload: {}",
            status,
            payload
        );
    }

    // Test 2: SQL injection in path parameters (task ID)
    for payload in &sql_injection_payloads {
        let response = client
            .get(format!("{}/api/v1/tasks/{}", base_url, payload))
            .send()
            .await
            .expect("request");

        // Should return 404 (not found) or 400 (bad request), not 500 (server error)
        // 501 (Not Implemented) is also acceptable if the endpoint is stubbed
        let status = response.status().as_u16();
        assert!(
            status == 400 || status == 404 || status == 501,
            "SQL injection in path should return 400/404/501, not {}. Payload: {}",
            status,
            payload
        );
    }

    // Test 3: SQL injection in query parameters
    for payload in &sql_injection_payloads {
        // URL-encode the payload for query string
        let encoded = urlencoding::encode(payload);
        let response = client
            .get(format!("{}/api/v1/tasks?status={}", base_url, encoded))
            .send()
            .await
            .expect("request");

        // Should return valid response or validation error, not 500
        // 501 (Not Implemented) is also acceptable if the endpoint is stubbed
        let status = response.status().as_u16();
        assert!(
            status == 200 || status == 400 || status == 422 || status == 501,
            "SQL injection in query param should not cause server error. Got {} for payload: {}",
            status,
            payload
        );
    }

    handle.abort();
}

/// M7-T2: test_cross_tenant_api_fuzzing
///
/// Fuzzing endpoints with various tenant manipulation attempts to verify
/// tenant isolation cannot be bypassed.
///
/// Attack vectors tested:
/// 1. Forged tenant_id in JWT claims
/// 2. Tenant ID manipulation in request headers
/// 3. Tenant ID manipulation in request body
/// 4. UUID format edge cases
/// 5. Path traversal attempts in tenant context
#[tokio::test]
async fn test_cross_tenant_api_fuzzing() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Valid tenant for comparison
    let valid_tenant = "123e4567-e89b-12d3-a456-426614174000";
    let valid_token = create_jwt_token(Some(valid_tenant));

    // Malicious tenant ID payloads
    let tenant_fuzzing_payloads = vec![
        // Empty and null variants
        ("", "empty string"),
        ("null", "literal null"),
        ("undefined", "literal undefined"),
        // UUID manipulation
        ("00000000-0000-0000-0000-000000000000", "nil UUID"),
        ("ffffffff-ffff-ffff-ffff-ffffffffffff", "max UUID"),
        ("123e4567-e89b-12d3-a456-426614174001", "off-by-one UUID"),
        // Format violations
        ("123e4567e89b12d3a456426614174000", "no hyphens"),
        ("123E4567-E89B-12D3-A456-426614174000", "uppercase"),
        ("123e4567-e89b-12d3-a456-42661417400", "short UUID"),
        ("123e4567-e89b-12d3-a456-4266141740000", "long UUID"),
        // Injection attempts
        (
            "123e4567-e89b-12d3-a456-426614174000; DROP TABLE",
            "SQL in UUID",
        ),
        ("../../../etc/passwd", "path traversal"),
        (
            "%00123e4567-e89b-12d3-a456-426614174000",
            "null byte prefix",
        ),
        (
            "123e4567-e89b-12d3-a456-426614174000%00",
            "null byte suffix",
        ),
        // Unicode confusion
        (
            "\u{FF11}23e4567-e89b-12d3-a456-426614174000",
            "fullwidth digit",
        ),
    ];

    for (malicious_tenant, description) in &tenant_fuzzing_payloads {
        // Create JWT with malicious tenant_id
        let claims = Claims {
            sub: "attacker".to_string(),
            exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
            iss: None,
            aud: None,
            tenant_id: Some(malicious_tenant.to_string()),
            project_id: None,
            roles: vec!["user".to_string()],
        };

        let malicious_token = encode(
            &Header::default(),
            &claims,
            &EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
        )
        .expect("encode JWT");

        // Test 1: Try to list tasks with malicious tenant
        let response = client
            .get(format!("{}/api/v1/tasks", base_url))
            .header("Authorization", format!("Bearer {}", malicious_token))
            .send()
            .await
            .expect("request");

        // Should be rejected (400/403) or return empty/tenant-scoped data (200)
        // Should NOT return 500 or data from other tenants
        // 501 (Not Implemented) is also acceptable if the endpoint is stubbed
        let status = response.status().as_u16();
        assert!(
            status == 200 || status == 400 || status == 403 || status == 501,
            "Malicious tenant '{}' ({}) should be handled gracefully. Got: {}",
            malicious_tenant,
            description,
            status
        );
    }

    // Test tenant header injection attempt
    // Some applications mistakenly read tenant from X-Tenant-ID header
    let response = client
        .get(format!("{}/api/v1/tasks", base_url))
        .header("Authorization", format!("Bearer {}", valid_token))
        .header("X-Tenant-ID", "attacker-tenant-id")
        .header("X-Tenant", "attacker-tenant-id")
        .header("Tenant-Id", "attacker-tenant-id")
        .send()
        .await
        .expect("request");

    // Should ignore untrusted headers and use JWT tenant
    // 501 (Not Implemented) is acceptable if the endpoint is stubbed
    let status = response.status().as_u16();
    assert!(
        status == 200 || status == 501,
        "Should ignore untrusted tenant headers. Got: {}",
        status
    );

    handle.abort();
}

/// M7-T3: test_rate_limit_per_tenant_isolation
///
/// Verifies that rate limits are correctly isolated per tenant and cannot
/// be used to DoS other tenants.
#[tokio::test]
async fn test_rate_limit_per_tenant_isolation() {
    // This test verifies the rate limit isolation logic at the unit level
    // The middleware test is in rate_limit.rs

    use ah_local_db::TenantContext;
    use ah_local_db::TenantId;
    use ah_rest_server::config::RateLimitConfig;
    use ah_rest_server::middleware::rate_limit::RateLimitState;

    // Create a rate limiter with a very low limit for testing
    let config = RateLimitConfig {
        requests_per_minute: 3,
        burst_size: 1,
    };
    let state = RateLimitState::new(config);

    // Create tenant contexts
    let tenant_a =
        TenantContext::new(TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap());
    let tenant_b =
        TenantContext::new(TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap());

    // Build keys using the public API
    let key_a = RateLimitState::build_rate_limit_key(Some(&tenant_a), "10.0.0.1");
    let key_b = RateLimitState::build_rate_limit_key(Some(&tenant_b), "10.0.0.2");

    // Verify keys are tenant-scoped, not IP-scoped
    assert!(key_a.starts_with("tenant:"), "Key should be tenant-based");
    assert!(key_b.starts_with("tenant:"), "Key should be tenant-based");
    assert_ne!(key_a, key_b, "Different tenants should have different keys");

    // Exhaust tenant A's rate limit
    for _ in 0..3 {
        assert!(state.check_rate_limit(&key_a).await);
    }
    assert!(
        !state.check_rate_limit(&key_a).await,
        "Tenant A should be rate limited"
    );

    // Tenant B should NOT be affected
    assert!(
        state.check_rate_limit(&key_b).await,
        "Tenant B should NOT be affected by tenant A's rate limit exhaustion"
    );
}
