// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC29 (AF 3.3): integration-level coverage of the branch pull-RPC
//! methods.
//!
//! SC21-D3 unit-tested all seven `LocalServices` pull-RPC methods inside
//! `crates/ah-cli/src/server/in_vm_local_services.rs`, but the
//! integration path — REST router → executor-routing dispatch →
//! [`InVmLocalServices`] — was only exercised end-to-end for
//! `get_session_diff` (SC9) and `get_session_logs` (SC8). This test
//! closes that gap for the branch-file methods `read_branch_file` and
//! `write_branch_file`, mirroring the harness in
//! `sc9_session_diff_forwarding.rs`: a tiny in-process pull client hands
//! the request straight to the dispatcher, so we exercise the production
//! encode/route/respond logic against the real `InVmLocalServices`
//! without spinning up QUIC.

use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use ah_cli::server::in_vm_local_services::InVmLocalServices;
use ah_cli::server::pull_rpc_dispatcher::{LocalServices, dispatch};
use ah_executor_control_proto::{PullRpcRequest, PullRpcResponse};
use ah_rest_server::executor_presence::PresenceConfig;
use ah_rest_server::executor_routing::{
    ExecutorPullClient, ExecutorSessionRouter, PullClientError, StaticExecutorRouter,
};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use async_trait::async_trait;
use reqwest::Client;
use tokio::task::JoinHandle;

/// `ExecutorPullClient` that hands the request straight to a local
/// [`LocalServices`] dispatcher (same shape as the SC9 test's client).
struct InProcessPullClient {
    services: Arc<dyn LocalServices>,
}

#[async_trait]
impl ExecutorPullClient for InProcessPullClient {
    async fn call(&self, request: PullRpcRequest) -> Result<PullRpcResponse, PullClientError> {
        Ok(dispatch(self.services.as_ref(), request).await)
    }
}

/// Stand up a REST server whose executor router points `route_key`
/// (a session id OR a branch id — `StaticExecutorRouter` keys both off
/// the same map) at an in-process pull client backed by `services`.
async fn spawn_server(
    route_key: &str,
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

    let presence = Arc::new(
        ah_rest_server::executor_presence::ExecutorPresenceRegistry::new(
            PresenceConfig::tight_for_tests(),
        ),
    );
    state.executor_presence = presence.clone();

    let client: Arc<dyn ExecutorPullClient> = Arc::new(InProcessPullClient { services });
    let router = Arc::new(StaticExecutorRouter::new());
    router
        .set_executor_route(route_key.to_string(), executor_id.to_string(), client)
        .await;
    state.executor_session_router = Some(router as Arc<dyn ExecutorSessionRouter>);

    presence.register(executor_id, executor_id, std::time::Instant::now()).await;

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

fn git_available() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sc21_branch_file_read_and_write_forward_to_in_vm_services() {
    if !git_available() {
        // `disallowed_methods` forbids `eprintln!` in production paths;
        // this is a test-only skip hint (same convention as
        // sc9_session_diff_forwarding.rs).
        #[allow(clippy::disallowed_methods)]
        {
            eprintln!("skipping sc21_branch_file_forwarding: git not on PATH");
        }
        return;
    }

    // ----- A real git repo with a task branch carrying a file. -----
    let tmp = tempfile::tempdir().expect("tmp");
    let cwd = tmp.path().to_path_buf();
    git(&cwd, &["init", "-q"]);
    git(&cwd, &["config", "user.email", "sc21@test"]);
    git(&cwd, &["config", "user.name", "SC21 Test"]);
    std::fs::write(cwd.join("seed.txt"), "seed\n").expect("seed");
    git(&cwd, &["add", "seed.txt"]);
    git(&cwd, &["commit", "-q", "-m", "seed"]);

    let branch_id = "ah-task-sc21";
    git(&cwd, &["checkout", "-q", "-b", branch_id]);
    std::fs::write(cwd.join("hello.txt"), "branch-content\n").expect("write hello");
    git(&cwd, &["add", "hello.txt"]);
    git(&cwd, &["commit", "-q", "-m", "hello on branch"]);

    // ----- In-VM services pinned to the repo. -----
    let executor_id = "sc21-executor";
    let services = Arc::new(InVmLocalServices::default().with_default_cwd(cwd.clone()));

    let (base_url, _server) = spawn_server(
        branch_id,
        executor_id,
        services.clone() as Arc<dyn LocalServices>,
    )
    .await;
    let client = Client::new();

    // ----- read_branch_file: GET an existing tracked file. -----
    let read_url = format!("{base_url}/api/v1/branches/{branch_id}/files/hello.txt");
    let resp = client.get(&read_url).send().await.expect("GET branch file");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::OK,
        "router → in-VM read_branch_file must succeed"
    );
    let body = resp.bytes().await.expect("read body");
    assert_eq!(
        body.as_ref(),
        b"branch-content\n",
        "read_branch_file must return the committed file content"
    );

    // ----- write_branch_file: PUT a new file, then read it back. -----
    let write_url = format!("{base_url}/api/v1/branches/{branch_id}/files/added.txt");
    let resp = client
        .put(&write_url)
        .body("written-by-test\n")
        .send()
        .await
        .expect("PUT branch file");
    assert!(
        resp.status().is_success(),
        "router → in-VM write_branch_file must succeed; got {}",
        resp.status()
    );

    // The write committed on the branch — reading it back through the
    // same forwarding path returns the new content (proves the
    // round-trip mutated the in-VM working tree, not a host-local store).
    let resp = client
        .get(format!(
            "{base_url}/api/v1/branches/{branch_id}/files/added.txt"
        ))
        .send()
        .await
        .expect("GET written file");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body = resp.bytes().await.expect("read body");
    assert_eq!(body.as_ref(), b"written-by-test\n");
}
