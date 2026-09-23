// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LR1 integration test for server-side on-demand executor activation.
//!
//! Covers the `server_activates_executor_on_session_dispatch` entry
//! from `milestones/Legacy-Retirement-Integration.plan.org §LR1`.
//!
//! Scenario:
//!
//! 1. The server has an enrollment row pointing at an executor that
//!    is NOT currently registered as `Available` in the presence
//!    registry.
//! 2. A REST handler dispatches a request that hits the M15 routing
//!    path (`GET /api/v1/sessions/{id}/diff`).
//! 3. The handler observes the missing presence row, asks the
//!    installed `ServiceActivator` (a `MockActivator` in the test) to
//!    wake the executor, then polls the presence registry for the
//!    executor to come online.
//! 4a. If a synthetic `Hello` (modelled in the test as a direct
//!    `presence.register(...)`) lands inside the activation wait, the
//!    handler proceeds with the pull-RPC dispatch.
//!
//! 4b. If no `Hello` arrives, the handler returns the existing
//!    `503 executor_unreachable` with `presence = "unknown"`.

#![allow(
    clippy::disallowed_methods,
    clippy::doc_lazy_continuation,
    clippy::doc_overindented_list_items
)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_executor_control_proto::{
    PullRpcError, PullRpcRequest, PullRpcResponse, SessionDiffPayload,
};
use ah_local_db::test_insert_minimal_session_row;
use ah_rest_server::{
    Server, ServerConfig,
    dependencies::DefaultServerDependencies,
    executor_presence::PresenceConfig,
    executor_routing::{
        ExecutorPullClient, ExecutorSessionRouter, PullClientError, StaticExecutorRouter,
    },
    service_activator::MockActivator,
};
use async_trait::async_trait;
use reqwest::{Client, StatusCode};
use serde_json::Value;
use tokio::sync::Mutex;

/// In-memory pull-RPC client. Counts how many times the REST handler
/// reached the dispatch step — the LR1 test asserts that count is
/// zero on the timeout path and one on the happy path.
struct StubPullClient {
    diff: SessionDiffPayload,
    calls: Mutex<Vec<String>>,
}

impl StubPullClient {
    fn new(diff: SessionDiffPayload) -> Self {
        Self {
            diff,
            calls: Mutex::new(Vec::new()),
        }
    }

    async fn calls(&self) -> Vec<String> {
        self.calls.lock().await.clone()
    }
}

#[async_trait]
impl ExecutorPullClient for StubPullClient {
    async fn call(&self, request: PullRpcRequest) -> Result<PullRpcResponse, PullClientError> {
        self.calls.lock().await.push(request.method_name().to_string());
        match request {
            PullRpcRequest::GetSessionDiff { .. } => {
                Ok(PullRpcResponse::SessionDiff(self.diff.clone()))
            }
            _ => Ok(PullRpcResponse::Error(PullRpcError::not_implemented(
                "stub: LR1 test only wires get_session_diff",
            ))),
        }
    }
}

struct Harness {
    base_url: String,
    pull_client: Arc<StubPullClient>,
    presence: Arc<ah_rest_server::executor_presence::ExecutorPresenceRegistry>,
    activator: Arc<MockActivator>,
}

async fn spawn_server(
    session_id: &str,
    executor_id: &str,
    diff: SessionDiffPayload,
    activation_wait: Duration,
) -> (Harness, tempfile::TempDir) {
    // Use a per-test temp SQLite path: the shared-cache in-memory
    // database is process-global, which causes a UNIQUE constraint
    // failure on `ah_schema_migrations.version` when two tests share the
    // same nextest test binary.
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("rest.sqlite");
    let config = ServerConfig {
        // Let `Server::bind` retain the OS-assigned listener. Reserving an
        // ephemeral port with a separate listener and then dropping it creates
        // a TOCTOU window in which another full-suite test can claim the port.
        bind_addr: "127.0.0.1:0".parse().expect("ephemeral bind address"),
        database_path: db_path.to_string_lossy().into_owned(),
        recordings_dir: Some(tmp.path().join("recordings")),
        enable_cors: true,
        ..Default::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("server deps");
    let (mut state, mut abort_handles) = deps.into_state_with_abort_handles();

    // Tight-for-tests presence config so the FSM doesn't pin the CPU.
    let presence = Arc::new(
        ah_rest_server::executor_presence::ExecutorPresenceRegistry::new(
            PresenceConfig::tight_for_tests(),
        ),
    );
    state.executor_presence = presence.clone();

    // Install the MockActivator with a tight activation wait so the
    // timeout-path test completes inside the test's deadline.
    let activator = Arc::new(MockActivator::new());
    state.executor_activator = activator.clone();
    state.executor_activation_wait = activation_wait;
    state.executor_presence.set_activator(activator.clone()).await;

    let pull_client = Arc::new(StubPullClient::new(diff));
    let pull_client_dyn: Arc<dyn ExecutorPullClient> = pull_client.clone();
    let router = Arc::new(StaticExecutorRouter::new());
    router
        .set_executor_route(
            session_id.to_string(),
            executor_id.to_string(),
            pull_client_dyn,
        )
        .await;
    state.executor_session_router = Some(router as Arc<dyn ExecutorSessionRouter>);

    // Seed the session row so `require_tenant_session` accepts the GET.
    test_insert_minimal_session_row(
        state.db.pool(),
        session_id,
        "00000000-0000-0000-0000-000000000000",
    )
    .await
    .expect("seed session row");

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind server");
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    tokio::spawn(async move {
        bound.serve().await.expect("serve test requests");
        for abort in abort_handles.drain(..) {
            abort.abort();
        }
    });

    wait_for_health(&base_url).await;
    (
        Harness {
            base_url,
            pull_client,
            presence,
            activator,
        },
        tmp,
    )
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

fn fixture_diff(session_id: &str) -> SessionDiffPayload {
    SessionDiffPayload {
        session_id: session_id.to_string(),
        from_snapshot_id: "snap-base".into(),
        to_snapshot_id: "snap-head".into(),
        diff: "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n".into(),
        stat: " x | 1 +-".into(),
        files_changed: 1,
        lines_added: 1,
        lines_removed: 1,
        files: Vec::new(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn server_activates_executor_on_session_dispatch() {
    let session_id = "sess-activate";
    let executor_id = "exec-activate";

    // Use a generous activation wait so the synthetic `Hello` we send
    // a moment after the GET arrives well before the timeout.
    let (harness, _tmp) = spawn_server(
        session_id,
        executor_id,
        fixture_diff(session_id),
        Duration::from_secs(5),
    )
    .await;

    // Background task: wait until the dispatcher has actually requested
    // activation, then "let the executor come back online" by registering it
    // in the presence registry. A fixed sleep can race with the handler under
    // full-suite load: if registration happens before the GET reaches its
    // presence check, the production fast-path legitimately skips the
    // activator and this test stops covering LR1.
    let presence = harness.presence.clone();
    let activator = harness.activator.clone();
    let exec_id = executor_id.to_string();
    let hello_task = tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        loop {
            if activator.calls().await.iter().any(|call| call == &exec_id) {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        // Model a real executor that comes back online and then KEEPS
        // heartbeating. A single registration is marked `degraded` after
        // 300ms and `lost` after 600ms (PresenceConfig::tight_for_tests),
        // so under parallel CPU starvation the handler's presence poll can
        // run after the lone registration has already expired — making the
        // dispatch fail (observed: a ~860ms failure in a full 962-test run,
        // green in isolation). Re-registering on a tight interval keeps the
        // executor `Available` through the dispatch regardless of scheduling
        // jitter, matching production where executors heartbeat continuously.
        loop {
            presence.register(&exec_id, &exec_id, Instant::now()).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });

    let client = Client::new();
    let url = format!("{}/api/v1/sessions/{}/diff", harness.base_url, session_id);
    let response = client.get(&url).send().await.expect("send GET /diff");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "expected dispatch to proceed once the executor registered Available"
    );

    let body: Value = response.json().await.expect("decode json body");
    assert_eq!(body["subject"]["id"], session_id);

    // The dispatcher must have called the activator with the executor id.
    let calls = harness.activator.calls().await;
    assert!(
        calls.iter().any(|c| c == executor_id),
        "activator must have been called with the executor id; got {calls:?}"
    );

    // And the pull RPC must have been issued exactly once.
    let rpc_calls = harness.pull_client.calls().await;
    assert_eq!(rpc_calls, vec!["get_session_diff".to_string()]);

    hello_task.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn server_returns_503_when_activation_times_out() {
    let session_id = "sess-timeout";
    let executor_id = "exec-timeout";

    // Tight activation wait so the test completes in well under a
    // second on the timeout path.
    let (harness, _tmp) = spawn_server(
        session_id,
        executor_id,
        fixture_diff(session_id),
        Duration::from_millis(150),
    )
    .await;

    // Do NOT register the executor — the activator's `activate()`
    // returns Ok but no Hello ever arrives.
    let client = Client::new();
    let url = format!("{}/api/v1/sessions/{}/diff", harness.base_url, session_id);
    let response = client.get(&url).send().await.expect("send GET /diff");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let body: Value = response.json().await.expect("decode 503 body");
    assert_eq!(body["code"], "executor_unreachable");
    assert_eq!(body["executor"], executor_id);
    // `presence` is "unknown" because the executor was never even
    // registered (no row in the presence registry to flip to Lost/Reaped).
    assert_eq!(body["presence"], "unknown");

    // The activator was still called — the dispatcher always issues
    // the wake-up before the wait.
    let calls = harness.activator.calls().await;
    assert!(
        calls.iter().any(|c| c == executor_id),
        "activator must have been called with the executor id; got {calls:?}"
    );

    // No pull-RPC issued on the timeout path.
    let rpc_calls = harness.pull_client.calls().await;
    assert!(
        rpc_calls.is_empty(),
        "no pull-RPCs may be issued on activation timeout; got {rpc_calls:?}"
    );
}
