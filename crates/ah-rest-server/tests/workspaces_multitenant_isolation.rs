// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression coverage for daemon-only workspace endpoints in multi-tenant mode.
//!
//! `POST /api/v1/workspaces/prepare` and `/cleanup` accept server-side
//! filesystem paths and execute workspace preparation/cleanup locally. In
//! hosted multi-tenant deployments these are not tenant APIs: allowing a
//! valid tenant JWT to reach them would let the caller probe or mutate
//! filesystem paths outside tenant scope.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
};
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::{Client, StatusCode};
use serde::Serialize;
use tokio::task::JoinHandle;

const TEST_JWT_SECRET: &str = "test-secret-for-workspaces-multitenant-isolation";
const TENANT_ID: &str = "11111111-1111-1111-1111-111111111111";

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-rest-workspaces-multitenant-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create workspaces multitenant test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write workspaces multitenant log");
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

#[derive(Serialize)]
struct Claims {
    sub: String,
    exp: usize,
    tenant_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn mint_jwt(tenant_id: &str) -> String {
    let claims = Claims {
        sub: format!("user-{tenant_id}"),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        tenant_id: Some(tenant_id.to_string()),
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

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("server did not become healthy at {healthz}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn spawn_multitenant_server() -> (String, JoinHandle<()>) {
    let mut config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        ..Default::default()
    };
    config.bind_addr = "127.0.0.1:0".parse().expect("bind addr");

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let state = deps.into_state();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("server bind");
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");

    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server serve");
    });
    wait_for_health(&base_url).await;
    (base_url, handle)
}

#[tokio::test(flavor = "multi_thread")]
async fn prepare_workspace_rejected_in_multi_tenant_mode() {
    let mut log = TestLog::new("prepare_workspace_rejected");
    let (base_url, handle) = spawn_multitenant_server().await;
    log.record(format!("multi-tenant base url: {base_url}"));

    let payload = serde_json::json!({
        "repo_path": "/etc",
        "starting_point": {
            "RepositoryBranch": {
                "repository": "/etc",
                "branch": ""
            }
        },
        "working_copy_mode": "in-place",
        "fs_snapshots": null,
        "task_id": "attacker-probe"
    });

    let client = Client::new();
    let token = mint_jwt(TENANT_ID);
    let response = client
        .post(format!("{base_url}/api/v1/workspaces/prepare"))
        .header("Authorization", format!("Bearer {token}"))
        .json(&payload)
        .send()
        .await
        .expect("send prepare request");

    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    log.record(format!("prepare status: {status} body: {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        !body.contains("\"path\"") && !body.contains("/etc"),
        "prepare must not leak workspace data or probed path; got: {body}"
    );

    handle.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn cleanup_workspace_rejected_in_multi_tenant_mode() {
    let mut log = TestLog::new("cleanup_workspace_rejected");
    let (base_url, handle) = spawn_multitenant_server().await;
    log.record(format!("multi-tenant base url: {base_url}"));

    let payload = serde_json::json!({
        "cleanup_token": "git:victim-token",
        "exec_path": "/var/lib/victim-tenant/workspace"
    });

    let client = Client::new();
    let token = mint_jwt(TENANT_ID);
    let response = client
        .post(format!("{base_url}/api/v1/workspaces/cleanup"))
        .header("Authorization", format!("Bearer {token}"))
        .json(&payload)
        .send()
        .await
        .expect("send cleanup request");

    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    log.record(format!("cleanup status: {status} body: {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        !body.contains("/var/lib/victim-tenant"),
        "cleanup must not echo the probed exec_path; got: {body}"
    );

    handle.abort();
}
