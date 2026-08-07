// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Multi-tenant access-control regression for the M15 branch-file
//! executor-routing dispatch path.
//!
//! Before the fix, `GET/PUT /api/v1/branches/{id}/files/{path}` would
//! short-circuit on the executor router BEFORE consulting the requesting
//! tenant. Any authenticated tenant in a multi-tenant deployment that
//! knew or guessed an executor-resident branch id could ride the QUIC
//! channel of the owning tenant's executor and read or overwrite its
//! files — an IDOR through the executor channel.
//!
//! This file asserts the cross-tenant attack is rejected with 404 and
//! never reaches the executor (the mock pull client must observe zero
//! `read_branch_file` / `write_branch_file` calls from the attacker).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_executor_control_proto::{
    BranchFilePayload, BranchFileWrittenPayload, PullRpcError, PullRpcRequest, PullRpcResponse,
};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig,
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
use serde::Serialize;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

const TEST_JWT_SECRET: &str = "test-secret-key-for-branch-file-tenant-isolation";
const TENANT_A: &str = "11111111-1111-1111-1111-111111111111";
const TENANT_B: &str = "22222222-2222-2222-2222-222222222222";

#[derive(Serialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn mint_jwt(org_id: &str) -> String {
    let claims = Claims {
        sub: format!("user-{org_id}"),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        org_id: Some(org_id.to_string()),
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

fn create_test_log(test_name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "ah-rest-server-{test_name}-{}.log",
        uuid::Uuid::new_v4()
    ));
    std::fs::write(&path, format!("test={test_name}\n")).expect("create branch isolation test log");
    path
}

fn append_test_log(path: &Path, message: impl std::fmt::Display) {
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap_or_else(|error| panic!("open test log {}: {error}", path.display()));
    writeln!(file, "{message}")
        .unwrap_or_else(|error| panic!("append test log {}: {error}", path.display()));
}

struct MockBranchExecutor {
    branch_id: String,
    file_path: String,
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

struct Harness {
    base_url: String,
    mock: Arc<MockBranchExecutor>,
    log_path: PathBuf,
    server_task: JoinHandle<()>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.server_task.abort();
    }
}

async fn spawn_server(
    branch_id: &str,
    file_path: &str,
    executor_id: &str,
    initial: &[u8],
    owning_tenant: &str,
    test_name: &str,
) -> Harness {
    let log_path = create_test_log(test_name);
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("ephemeral bind address"),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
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

    let mock = Arc::new(MockBranchExecutor::new(branch_id, file_path, initial));
    let mock_client: Arc<dyn ExecutorPullClient> = mock.clone();
    let router = Arc::new(StaticExecutorRouter::new());
    router
        .set_executor_route_with_tenant(
            branch_id.to_string(),
            executor_id.to_string(),
            owning_tenant.to_string(),
            mock_client,
        )
        .await;
    state.executor_session_router = Some(router as Arc<dyn ExecutorSessionRouter>);
    presence.register(executor_id, executor_id, Instant::now()).await;

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind server");
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    append_test_log(&log_path, format!("server={base_url}"));
    let mut server_task = tokio::spawn(async move {
        let result = bound.serve().await;
        for abort in abort_handles.drain(..) {
            abort.abort();
        }
        result.expect("branch-file tenant-isolation server failed");
    });

    wait_for_health(&base_url, &mut server_task, &log_path).await;
    Harness {
        base_url,
        mock,
        log_path,
        server_task,
    }
}

async fn wait_for_health(base_url: &str, server_task: &mut JoinHandle<()>, log_path: &Path) {
    let client = Client::builder()
        .timeout(Duration::from_secs(1))
        .build()
        .expect("health client");
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let response = tokio::select! {
            result = &mut *server_task => {
                panic!(
                    "server stopped before becoming healthy at {healthz}: {result:?}; log={}",
                    log_path.display()
                );
            }
            response = client.get(&healthz).send() => response,
        };
        if let Ok(response) = response {
            if response.status().is_success() {
                append_test_log(log_path, format!("health={}", response.status()));
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}; log={}",
            log_path.display()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Tenant B (the attacker) must not be able to ride Tenant A's
/// executor channel to read a routed branch's files.
///
/// After the fix the dispatch helper consults
/// `ExecutorSessionRouter::route_tenant_id` and refuses to forward
/// when the recorded owner does not match the requester. The mock
/// executor MUST NOT see a `read_branch_file` call from Tenant B.
#[tokio::test(flavor = "multi_thread")]
async fn cross_tenant_read_branch_file_dispatch_is_rejected() {
    let branch_id = "br-tenant-a-secret";
    let file_path = "secret.txt";
    let executor_id = "exec-tenant-a";
    let initial = b"TENANT-A-SECRET-BYTES";

    let harness = spawn_server(
        branch_id,
        file_path,
        executor_id,
        initial,
        TENANT_A,
        "cross-tenant-read-branch-file",
    )
    .await;
    let client = Client::new();
    let get_url = format!(
        "{}/api/v1/branches/{}/files/{}",
        harness.base_url, branch_id, file_path
    );

    // (1) Attacker (Tenant B) requests the file. The dispatch helper
    // must refuse because the route is bound to Tenant A and the
    // requester is Tenant B. The response is a 404 — same shape the
    // local handler returns for a branch the caller cannot see.
    let attacker_token = mint_jwt(TENANT_B);
    let response = client
        .get(&get_url)
        .header("Authorization", format!("Bearer {attacker_token}"))
        .send()
        .await
        .expect("send attacker GET");
    append_test_log(
        &harness.log_path,
        format!("attacker_get={}", response.status()),
    );
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "cross-tenant GET must be denied; log={}",
        harness.log_path.display()
    );
    let body = response.bytes().await.expect("read attacker body").to_vec();
    append_test_log(
        &harness.log_path,
        format!("attacker_body={:?}", String::from_utf8_lossy(&body)),
    );
    assert!(
        !body.windows(initial.len()).any(|window| window == initial),
        "attacker body must not contain TENANT-A-SECRET-BYTES; got: {:?}; log={}",
        String::from_utf8_lossy(&body),
        harness.log_path.display()
    );

    // (2) The owning tenant (Tenant A) can still reach the branch via
    // the dispatch path — the fix only blocks the cross-tenant case.
    let owner_token = mint_jwt(TENANT_A);
    let response = client
        .get(&get_url)
        .header("Authorization", format!("Bearer {owner_token}"))
        .send()
        .await
        .expect("send owner GET");
    append_test_log(
        &harness.log_path,
        format!("owner_get={}", response.status()),
    );
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "owning tenant must still reach the routed branch; log={}",
        harness.log_path.display()
    );
    let owner_body = response.bytes().await.expect("read owner body").to_vec();
    append_test_log(
        &harness.log_path,
        format!("owner_body={:?}", String::from_utf8_lossy(&owner_body)),
    );
    assert_eq!(
        owner_body,
        initial,
        "owning tenant must receive the executor-supplied bytes; log={}",
        harness.log_path.display()
    );

    // (3) Only the owning tenant's request reached the executor. The
    // attacker's request must never have crossed the QUIC channel —
    // otherwise side-channels (latency, executor logs, billing) would
    // still expose information about the victim's branch.
    let calls = harness.mock.calls().await;
    append_test_log(&harness.log_path, format!("executor_calls={calls:?}"));
    assert_eq!(
        calls,
        vec!["read_branch_file".to_string()],
        "only the owning tenant's read should reach the executor mock; got: {calls:?}; log={}",
        harness.log_path.display()
    );
}

/// Tenant B (the attacker) must not be able to write to a routed
/// branch they do not own. Even without reading the bytes, an
/// unauthorized write would let an attacker corrupt or destroy a
/// victim tenant's workspace state.
#[tokio::test(flavor = "multi_thread")]
async fn cross_tenant_write_branch_file_dispatch_is_rejected() {
    let branch_id = "br-tenant-a-writable";
    let file_path = "src/lib.rs";
    let executor_id = "exec-tenant-a";
    let initial = b"// tenant A original\n";

    let harness = spawn_server(
        branch_id,
        file_path,
        executor_id,
        initial,
        TENANT_A,
        "cross-tenant-write-branch-file",
    )
    .await;
    let client = Client::new();
    let put_url = format!(
        "{}/api/v1/branches/{}/files/{}",
        harness.base_url, branch_id, file_path
    );

    // (1) Attacker PUTs malicious content. The dispatch helper must
    // refuse without contacting the executor.
    let attacker_token = mint_jwt(TENANT_B);
    let attacker_payload = b"// pwned by tenant B\n";
    let response = client
        .put(&put_url)
        .header("Authorization", format!("Bearer {attacker_token}"))
        .body(attacker_payload.to_vec())
        .send()
        .await
        .expect("send attacker PUT");
    append_test_log(
        &harness.log_path,
        format!("attacker_put={}", response.status()),
    );
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "cross-tenant PUT must be denied; log={}",
        harness.log_path.display()
    );

    // (2) The owning tenant's view of the file is still the original —
    // the executor mock's store was never mutated by the attacker.
    let owner_token = mint_jwt(TENANT_A);
    let get_url = put_url.clone();
    let response = client
        .get(&get_url)
        .header("Authorization", format!("Bearer {owner_token}"))
        .send()
        .await
        .expect("send owner GET");
    append_test_log(
        &harness.log_path,
        format!("owner_get={}", response.status()),
    );
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "owner read failed; log={}",
        harness.log_path.display()
    );
    let owner_body = response.bytes().await.expect("read owner body").to_vec();
    append_test_log(
        &harness.log_path,
        format!("owner_body={:?}", String::from_utf8_lossy(&owner_body)),
    );
    assert_eq!(
        owner_body,
        initial,
        "executor store must be unchanged after attacker's blocked PUT; log={}",
        harness.log_path.display()
    );

    // (3) Only the owner's follow-up read should appear in the mock's
    // call log — the attacker's PUT must not have reached the
    // executor.
    let calls = harness.mock.calls().await;
    append_test_log(&harness.log_path, format!("executor_calls={calls:?}"));
    assert_eq!(
        calls,
        vec!["read_branch_file".to_string()],
        "only the owner's read should reach the executor; attacker PUT must be blocked. got: {calls:?}; log={}",
        harness.log_path.display()
    );
}
