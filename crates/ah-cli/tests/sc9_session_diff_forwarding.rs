// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC9 in-process verification of the session-diff forwarding path.
//!
//! The full SC9 demo wants a real Tart VM to enroll back to the host
//! and serve `GetSessionDiff` over QUIC; that path is gated by SC3
//! enrollment plumbing that isn't always available in CI / dev hosts.
//!
//! This test exercises the SC9 *forwarding* contract directly,
//! covering all three SC9 wiring gaps without bringing up real QUIC:
//!
//! 1. **Gap A** — the REST handler resolves the session through
//!    `state.executor_session_router` (a `StaticExecutorRouter` here)
//!    and dispatches the pull-RPC against the bound client instead of
//!    falling through to the host's local AgentFS state.
//! 2. **Gap B** — the pull-RPC's responder is the production
//!    [`InVmLocalServices`] impl, whose newly-wired `get_session_diff`
//!    shells out to `git diff` against the session's working
//!    directory.
//! 3. **Gap C** — the REST handler's response carries the unified
//!    diff the in-VM side produced (proving no short-circuit to the
//!    local-fallback codepath happened).
//!
//! The test bridges the REST router to `InVmLocalServices` with a tiny
//! [`InProcessPullClient`] that calls the dispatcher's pure
//! [`dispatch`] helper directly (the same helper QUIC stream handlers
//! call after decoding the request). This faithfully exercises every
//! production code path except the on-wire bytes.

#![cfg(unix)]

use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use ah_cli::server::in_vm_local_services::InVmLocalServices;
use ah_cli::server::pull_rpc_dispatcher::{LocalServices, dispatch};
use ah_executor_control_proto::{PullRpcRequest, PullRpcResponse};
use ah_local_db::test_insert_minimal_session_row;
use ah_rest_server::executor_presence::PresenceConfig;
use ah_rest_server::executor_routing::{
    ExecutorPullClient, ExecutorSessionRouter, PullClientError, StaticExecutorRouter,
};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use async_trait::async_trait;
use reqwest::Client;
use serde_json::Value;
use tokio::task::JoinHandle;

// =============================================================================
// In-process pull client (no QUIC)
// =============================================================================

/// `ExecutorPullClient` that hands the request straight to a local
/// [`LocalServices`] dispatcher. Saves us from spinning up real QUIC
/// while still exercising the dispatcher's encode/route/respond logic
/// against the production [`InVmLocalServices`].
struct InProcessPullClient {
    services: Arc<dyn LocalServices>,
}

#[async_trait]
impl ExecutorPullClient for InProcessPullClient {
    async fn call(&self, request: PullRpcRequest) -> Result<PullRpcResponse, PullClientError> {
        Ok(dispatch(self.services.as_ref(), request).await)
    }
}

// =============================================================================
// Server harness
// =============================================================================

async fn spawn_server(
    session_id: &str,
    executor_id: &str,
    services: Arc<dyn LocalServices>,
) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    let addr = listener.local_addr().expect("addr");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        ..Default::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("server deps");
    let (mut state, mut abort_handles) = deps.into_state_with_abort_handles();

    // SC9 Gap A wiring — same install the production daemon now does
    // in `crates/ah-cli/src/daemon/runtime.rs`, but with our
    // in-process pull client routed at the test session id.
    let presence = Arc::new(
        ah_rest_server::executor_presence::ExecutorPresenceRegistry::new(
            PresenceConfig::tight_for_tests(),
        ),
    );
    state.executor_presence = presence.clone();

    let client: Arc<dyn ExecutorPullClient> = Arc::new(InProcessPullClient { services });
    let router = Arc::new(StaticExecutorRouter::new());
    router
        .set_executor_route(session_id.to_string(), executor_id.to_string(), client)
        .await;
    state.executor_session_router = Some(router as Arc<dyn ExecutorSessionRouter>);

    // Mark the executor `Available` so the dispatch decision returns
    // `Dispatch` rather than `Unreachable`.
    presence.register(executor_id, executor_id, std::time::Instant::now()).await;

    // Seed the session row so the REST handler's
    // `require_tenant_session` gate passes.
    test_insert_minimal_session_row(
        state.db.pool(),
        session_id,
        "00000000-0000-0000-0000-000000000000",
    )
    .await
    .expect("seed session row");

    let server = Server::with_state(config, state).await.expect("server");
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        let _ = server.run().await;
        for abort in abort_handles.drain(..) {
            abort.abort();
        }
    });
    wait_for_health(&base_url).await;
    (base_url, handle)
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
// Helpers: stand up a real git repo + register it with InVmLocalServices
// =============================================================================

fn git(cwd: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

// =============================================================================
// SC9 end-to-end smoke test
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sc9_session_diff_forwards_to_in_vm_services_and_returns_git_diff() {
    // Skip cleanly when git is not on PATH so minimal sandboxes don't
    // produce false failures.
    if std::process::Command::new("git")
        .arg("--version")
        .output()
        .map(|out| !out.status.success())
        .unwrap_or(true)
    {
        #[allow(clippy::disallowed_methods)]
        {
            eprintln!(
                "skipping sc9_session_diff_forwards_to_in_vm_services_and_returns_git_diff: \
                       git not available on PATH"
            );
        }
        return;
    }

    // ----- Stand up the in-VM-side working directory (real git repo). -----
    let tmp = tempfile::tempdir().expect("tmp");
    let cwd = tmp.path().to_path_buf();
    git(&cwd, &["init", "-q"]);
    git(&cwd, &["config", "user.email", "sc9@test"]);
    git(&cwd, &["config", "user.name", "SC9 Test"]);
    std::fs::write(cwd.join("sc9-test.txt"), "before\n").expect("seed");
    git(&cwd, &["add", "sc9-test.txt"]);
    git(&cwd, &["commit", "-q", "-m", "seed"]);
    // The "agent" change: the live diff must surface this.
    std::fs::write(cwd.join("sc9-test.txt"), "new-content\n").expect("modify");

    // ----- Build the in-VM services and pin the session's workdir. -----
    let session_id = "vm-session-sc9-smoke";
    let executor_id = "sc9-smoke-executor";
    let services = Arc::new(InVmLocalServices::default());
    services
        .session_workdirs
        .write()
        .await
        .insert(session_id.to_string(), cwd.clone());

    // ----- Spin up the REST server with the SC9 routing wired in. -----
    let (base_url, _server) = spawn_server(
        session_id,
        executor_id,
        services.clone() as Arc<dyn LocalServices>,
    )
    .await;

    // ----- The bit under test: GET /api/v1/sessions/{id}/diff. -----
    let client = Client::new();
    let url = format!("{base_url}/api/v1/sessions/{session_id}/diff");
    let response = client.get(&url).send().await.expect("send GET /diff");
    assert_eq!(
        response.status(),
        reqwest::StatusCode::OK,
        "GET /sessions/{{id}}/diff must succeed (router → in-VM service → git diff)"
    );

    let body: Value = response.json().await.expect("decode json body");

    // ----- Contract assertions. -----
    let diff = body["diff"].as_str().expect("diff is a string").to_string();
    assert!(
        diff.contains("sc9-test.txt"),
        "diff must mention the modified path (proves the in-VM `git diff` ran); body=\n{diff}"
    );
    assert!(
        diff.contains("+new-content"),
        "diff must include the new content (proves no fallback to host local AgentFS); body=\n{diff}"
    );
    assert_eq!(
        body["subject"]["id"], session_id,
        "subject must echo the requested session_id"
    );
    assert_eq!(
        body["from"]["id"], "git-head",
        "from snapshot id should be the SC9 git-diff placeholder"
    );
    assert_eq!(
        body["to"]["id"], "git-worktree",
        "to snapshot id should be the SC9 git-diff placeholder"
    );
    assert_eq!(
        body["filesChanged"], 1,
        "exactly one file changed in the fixture"
    );
    assert_eq!(body["linesAdded"], 1, "one line added");
    assert_eq!(body["linesRemoved"], 1, "one line removed");
}
