// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M15 integration test for the branch file read/write executor-routing
//! path. Covers the entry from
//! `specs/Public/Executor-Enrollment.plan.org §M15.Verification`:
//!
//! `branch_file_read_write_routes_to_executor`
//!
//! GET /api/v1/agentharborfs/branches/{id}/files/{path} → asserts a
//! `ReadBranchFile` RPC rides the QUIC channel, the response body and
//! `x-ah-*` headers carry through the executor-supplied content.
//!
//! PUT /api/v1/agentharborfs/branches/{id}/files/{path} → asserts a
//! `WriteBranchFile` RPC rides the QUIC channel, the executor mock
//! records the bytes verbatim, and a subsequent GET round-trips the
//! same bytes.

use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_executor_control_proto::{
    BranchFilePayload, BranchFileWrittenPayload, PullRpcError, PullRpcRequest, PullRpcResponse,
};
use ah_local_db::{DEFAULT_TENANT_ID, test_insert_minimal_session_row};
use ah_rest_server::auth::Claims;
use ah_rest_server::{
    Server, ServerConfig,
    config::DeploymentMode,
    dependencies::DefaultServerDependencies,
    executor_presence::PresenceConfig,
    executor_routing::{
        ExecutorPullClient, ExecutorSessionRouter, PullClientError, StaticExecutorRouter,
    },
};
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::{Client, StatusCode};
use serde_json::Value;
use tokio::sync::Mutex;

const TEST_JWT_SECRET: &str = "branch-file-executor-routing-secret";

// =============================================================================
// Stub pull-RPC client backed by an in-memory branch-file table.
// =============================================================================

struct MockBranchExecutor {
    branch_id: String,
    file_path: String,
    /// (snapshot_id, bytes).
    store: Mutex<(String, Vec<u8>)>,
    calls: Mutex<Vec<String>>,
}

impl MockBranchExecutor {
    fn new(branch_id: &str, path: &str, initial: &[u8]) -> Self {
        Self {
            branch_id: branch_id.to_string(),
            file_path: path.to_string(),
            store: Mutex::new(("snap-0".to_string(), initial.to_vec())),
            calls: Mutex::new(Vec::new()),
        }
    }

    async fn calls(&self) -> Vec<String> {
        self.calls.lock().await.clone()
    }
}

#[async_trait]
impl ExecutorPullClient for MockBranchExecutor {
    async fn call(&self, request: PullRpcRequest) -> Result<PullRpcResponse, PullClientError> {
        self.calls.lock().await.push(request.method_name().to_string());
        match request {
            PullRpcRequest::ReadBranchFile { branch_id, path } => {
                if branch_id != self.branch_id || path != self.file_path {
                    return Ok(PullRpcResponse::Error(PullRpcError::not_found(format!(
                        "mock: no file at ({branch_id}, {path})"
                    ))));
                }
                let (snap, bytes) = self.store.lock().await.clone();
                Ok(PullRpcResponse::BranchFile(BranchFilePayload {
                    branch_id: self.branch_id.clone(),
                    path: self.file_path.clone(),
                    snapshot_id: snap,
                    content_type: "text/plain".to_string(),
                    size_bytes: bytes.len() as u64,
                    bytes_b64: B64.encode(&bytes),
                }))
            }
            PullRpcRequest::WriteBranchFile {
                branch_id,
                path,
                bytes_b64,
            } => {
                if branch_id != self.branch_id || path != self.file_path {
                    return Ok(PullRpcResponse::Error(PullRpcError::not_found(format!(
                        "mock: no file at ({branch_id}, {path})"
                    ))));
                }
                let bytes = match B64.decode(&bytes_b64) {
                    Ok(b) => b,
                    Err(e) => {
                        return Ok(PullRpcResponse::Error(PullRpcError::bad_request(format!(
                            "mock: bytes_b64 decode failed: {e}"
                        ))));
                    }
                };
                let new_snap = format!("snap-{}", bytes.len());
                let mut store = self.store.lock().await;
                let bytes_written = bytes.len() as u64;
                *store = (new_snap.clone(), bytes);
                Ok(PullRpcResponse::BranchFileWritten(
                    BranchFileWrittenPayload {
                        branch_id: self.branch_id.clone(),
                        path: self.file_path.clone(),
                        head_snapshot_id: new_snap,
                        bytes_written,
                    },
                ))
            }
            other => Ok(PullRpcResponse::Error(PullRpcError::not_implemented(
                format!("mock: {} not wired", other.method_name()),
            ))),
        }
    }
}

// =============================================================================
// Harness
// =============================================================================

struct Harness {
    base_url: String,
    mock: Arc<MockBranchExecutor>,
}

async fn spawn_server(branch_id: &str, path: &str, executor_id: &str, initial: &[u8]) -> Harness {
    spawn_server_with_mode(
        branch_id,
        path,
        executor_id,
        initial,
        DeploymentMode::SingleUser,
        None,
        DEFAULT_TENANT_ID,
    )
    .await
}

async fn spawn_server_with_mode(
    branch_id: &str,
    path: &str,
    executor_id: &str,
    initial: &[u8],
    deployment_mode: DeploymentMode,
    jwt_secret: Option<&str>,
    owner_tenant_id: &str,
) -> Harness {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    let addr = listener.local_addr().expect("addr");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        deployment_mode,
        jwt_secret: jwt_secret.map(str::to_string),
        ..Default::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("server deps");
    let (mut state, mut abort_handles) = deps.into_state_with_abort_handles();

    let presence = Arc::new(
        ah_rest_server::executor_presence::ExecutorPresenceRegistry::new(
            PresenceConfig::tight_for_tests(),
        ),
    );
    state.executor_presence = presence.clone();

    let mock = Arc::new(MockBranchExecutor::new(branch_id, path, initial));
    let mock_client: Arc<dyn ExecutorPullClient> = mock.clone();
    let router = Arc::new(StaticExecutorRouter::new());
    // Routes for branches are looked up via the SAME route table —
    // see `ExecutorSessionRouter::route_branch`.
    router
        .set_executor_route(branch_id.to_string(), executor_id.to_string(), mock_client)
        .await;
    state.executor_session_router = Some(router as Arc<dyn ExecutorSessionRouter>);
    presence.register(executor_id, executor_id, Instant::now()).await;

    test_insert_minimal_session_row(state.db.pool(), branch_id, owner_tenant_id)
        .await
        .expect("seed routed branch ownership session");

    let server = Server::with_state(config, state).await.expect("server");
    let base_url = format!("http://{addr}");
    tokio::spawn(async move {
        let _ = server.run().await;
        for abort in abort_handles.drain(..) {
            abort.abort();
        }
    });

    wait_for_health(&base_url).await;
    Harness { base_url, mock }
}

fn jwt_for_tenant(org_id: &str) -> String {
    let claims = Claims {
        sub: "branch-file-test-user".to_string(),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        iss: None,
        aud: None,
        org_id: Some(org_id.to_string()),
        project_id: None,
        roles: vec!["user".to_string()],
        active_team_id: None,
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
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// =============================================================================
// branch_file_read_write_routes_to_executor
// =============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn branch_file_read_write_routes_to_executor() {
    let branch_id = "br-routed";
    let path = "src/lib.rs";
    let executor_id = "exec-branched";
    let initial = b"// hello from executor\n";

    let harness = spawn_server(branch_id, path, executor_id, initial).await;
    let client = Client::new();

    // (1) GET round-trips the initial bytes from the executor mock.
    let get_url = format!(
        "{}/api/v1/branches/{}/files/{}",
        harness.base_url, branch_id, path
    );
    let response = client.get(&get_url).send().await.expect("send GET");
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers().clone();
    assert_eq!(
        headers
            .get("x-ah-branch-id")
            .map(|v| v.to_str().unwrap_or_default().to_string()),
        Some(branch_id.to_string()),
        "x-ah-branch-id header must echo the executor's value"
    );
    let body = response.bytes().await.expect("read body").to_vec();
    assert_eq!(body, initial, "GET must round-trip executor bytes verbatim");

    // (2) PUT a new payload; assert a WriteBranchFile RPC was issued
    // and the response carries the executor's new head snapshot id.
    let new_payload = b"// hello from REST\n";
    let put_url = format!(
        "{}/api/v1/branches/{}/files/{}",
        harness.base_url, branch_id, path
    );
    let response = client.put(&put_url).body(new_payload.to_vec()).send().await.expect("send PUT");
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.expect("decode PUT json");
    assert_eq!(body["branchId"], branch_id);
    assert_eq!(body["bytesWritten"], new_payload.len());
    assert!(
        body["headSnapshotId"].as_str().map(|s| s.starts_with("snap-")).unwrap_or(false),
        "executor-supplied head snapshot id must be echoed"
    );

    // (3) Follow-up GET reads back the new payload.
    let response = client.get(&get_url).send().await.expect("send GET round-trip");
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.bytes().await.expect("read body 2").to_vec();
    assert_eq!(
        body, new_payload,
        "follow-up GET must surface the bytes the PUT wrote"
    );

    // (4) The mock observed both kinds of RPC in the right order.
    let calls = harness.mock.calls().await;
    assert_eq!(
        calls,
        vec![
            "read_branch_file".to_string(),
            "write_branch_file".to_string(),
            "read_branch_file".to_string(),
        ],
        "expected ReadBranchFile, WriteBranchFile, ReadBranchFile"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn branch_file_executor_route_rejects_cross_tenant_access_before_dispatch() {
    let branch_id = "br-tenant-a";
    let path = "src/secret.rs";
    let executor_id = "exec-tenant-a";
    let initial = b"tenant A secret\n";
    let tenant_a = "11111111-1111-1111-1111-111111111111";
    let tenant_b = "22222222-2222-2222-2222-222222222222";

    let harness = spawn_server_with_mode(
        branch_id,
        path,
        executor_id,
        initial,
        DeploymentMode::MultiTenant,
        Some(TEST_JWT_SECRET),
        tenant_a,
    )
    .await;
    let client = Client::new();
    let file_url = format!(
        "{}/api/v1/branches/{}/files/{}",
        harness.base_url, branch_id, path
    );
    let attacker_auth = format!("Bearer {}", jwt_for_tenant(tenant_b));

    let attacker_read = client
        .get(&file_url)
        .header("Authorization", attacker_auth.clone())
        .send()
        .await
        .expect("send cross-tenant GET");
    assert_eq!(attacker_read.status(), StatusCode::NOT_FOUND);

    let attacker_write = client
        .put(&file_url)
        .header("Authorization", attacker_auth)
        .body(b"tenant B overwrite\n".to_vec())
        .send()
        .await
        .expect("send cross-tenant PUT");
    assert_eq!(attacker_write.status(), StatusCode::NOT_FOUND);
    assert!(
        harness.mock.calls().await.is_empty(),
        "cross-tenant branch file access must be denied before executor dispatch"
    );

    let owner_response = client
        .get(&file_url)
        .header(
            "Authorization",
            format!("Bearer {}", jwt_for_tenant(tenant_a)),
        )
        .send()
        .await
        .expect("send owner GET");
    assert_eq!(owner_response.status(), StatusCode::OK);
    let body = owner_response.bytes().await.expect("read owner body").to_vec();
    assert_eq!(body, initial);
    assert_eq!(
        harness.mock.calls().await,
        vec!["read_branch_file".to_string()]
    );
}
