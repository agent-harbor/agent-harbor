// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/sessions` refuses a sandbox restriction for an agent launched over ACP,
//! with `400` naming the key and never its value, and stores nothing
//! (`specs/REST-Service/API.md`, `sandbox`). `POST /api/v1/tasks` refuses the
//! static mode the same way.
//!
//! Driven over HTTP through the real server, configuration, handlers and SQLite, no mocks.
//! The read-only dependency set starts no session; one that starts is in
//! `rest_session_releases_git_workspace_after_restart.rs`.

use std::sync::Arc;

use ah_rest_api_contract::FilterQuery;
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, dependencies::DefaultServerDependencies,
    models::SessionStore,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::task::{AbortHandle, JoinHandle};

/// A path that no refusal may repeat.
const NAMED_PATH: &str = "/srv/named-by-the-caller";

struct Harness {
    sessions: String,
    store: Arc<dyn SessionStore>,
    server: JoinHandle<()>,
    background: Vec<AbortHandle>,
    _scratch: tempfile::TempDir,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.server.abort();
        for worker in &self.background {
            worker.abort();
        }
    }
}

impl Harness {
    async fn start() -> Self {
        let scratch = tempfile::tempdir().expect("scratch folder");
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("an address"),
            database_path: scratch.path().join("rest.sqlite").to_string_lossy().into_owned(),
            recordings_dir: Some(scratch.path().join("recordings")),
            deployment_mode: DeploymentMode::SingleUser,
            ..ServerConfig::default()
        };
        let deps = DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
        let (state, background) = deps.into_state_with_abort_handles();
        let store = state.session_store.clone();
        let server = Server::with_state(config, state).await.expect("server");
        let server = server.bind().await.expect("bind");
        let sessions = format!("http://{}/api/v1/sessions", server.local_addr());
        let server = tokio::spawn(async move {
            server.serve().await.expect("serve");
        });
        Self {
            sessions,
            store,
            server,
            background,
            _scratch: scratch,
        }
    }

    async fn create(&self, agent: Value, sandbox: Option<Value>) -> (StatusCode, String) {
        let mut body = json!({ "prompt": "a session", "agent": agent });
        if let Some(sandbox) = sandbox {
            body["sandbox"] = sandbox;
        }
        let response = Client::new().post(&self.sessions).json(&body).send().await.expect("post");
        let status = response.status();
        (status, response.text().await.expect("the answer"))
    }

    /// How many sessions the server knows.
    async fn stored(&self) -> usize {
        let all = FilterQuery::default();
        self.store.list_sessions(&all).await.expect("the sessions").len()
    }
}

/// Both ways to name an agent over ACP: the generic one, and one with a launcher of its own
/// that is given a command.
fn over_acp() -> [Value; 2] {
    ["acp", "claude"].map(|software| {
        json!({
            "type": software,
            "version": "latest",
            "count": 1,
            "acpStdioLaunchCommand": { "binary": "no-such-acp-agent", "args": ["acp"] },
        })
    })
}

/// `sandbox` is refused over ACP by the name of each of `keys`, and accepted for an agent
/// with its own launcher.
async fn refused_over_acp_alone(sandbox: Value, keys: &[&str]) {
    let harness = Harness::start().await;
    for agent in over_acp() {
        let (status, said) = harness.create(agent.clone(), Some(sandbox.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{agent}: {said}");
        assert!(said.contains("over ACP"), "{agent}: {said}");
        for key in keys {
            assert!(said.contains(key), "{agent}, {key}: {said}");
        }
        assert!(!said.contains(NAMED_PATH), "{agent}: {said}");
    }
    assert_eq!(harness.stored().await, 0, "a refused session is not stored");

    let own = json!({ "type": "claude", "version": "latest", "count": 1 });
    let (status, said) = harness.create(own, Some(sandbox)).await;
    assert!(status.is_success(), "its own launcher: {status} {said}");
    assert_eq!(harness.stored().await, 1, "a stored session is counted");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_only_path_is_refused_for_a_session_over_acp() {
    refused_over_acp_alone(json!({ "ro-paths": [NAMED_PATH] }), &["sandbox.ro-paths"]).await;
}

/// A path is hidden in the static mode alone, so the request names both.
#[cfg(target_os = "linux")] // elsewhere no mode hides a path
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hidden_path_is_refused_for_a_session_over_acp() {
    refused_over_acp_alone(
        json!({ "mode": "static", "blacklist-paths": [NAMED_PATH] }),
        &["sandbox.blacklist-paths", "sandbox.mode"],
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_only_workspace_is_refused_for_a_session_over_acp() {
    refused_over_acp_alone(
        json!({ "read-only-workspace": true }),
        &["sandbox.read-only-workspace"],
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_static_mode_is_refused_for_a_session_over_acp() {
    refused_over_acp_alone(json!({ "mode": "static" }), &["sandbox.mode"]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_other_restriction_is_refused_for_a_session_over_acp_by_its_name() {
    let harness = Harness::start().await;
    for (sandbox, key) in [
        (
            json!({ "overlay-paths": [NAMED_PATH] }),
            "sandbox.overlay-paths",
        ),
        (
            json!({ "mmap-exec-policy": "deny" }),
            "sandbox.mmap-exec-policy",
        ),
        (
            json!({ "mmap-exec-allowlist": [NAMED_PATH] }),
            "sandbox.mmap-exec-allowlist",
        ),
        (json!({ "profile": "default-tight" }), "sandbox.profile"),
    ] {
        for agent in over_acp() {
            let (status, said) = harness.create(agent, Some(sandbox.clone())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{key}: {said}");
            assert!(
                said.contains("over ACP") && said.contains(key),
                "{key}: {said}"
            );
            assert!(!said.contains(NAMED_PATH), "{key}: {said}");
        }
    }
    assert_eq!(harness.stored().await, 0, "a refused session is not stored");
}

/// The static mode on the task route, alone and beside a hidden path: refused over ACP by
/// every name, accepted for an agent with its own launcher.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_static_mode_is_refused_for_a_task_over_acp() {
    let harness = Harness::start().await;
    let workspace = tempfile::tempdir().expect("a workspace");
    let tasks = harness.sessions.replace("/sessions", "/tasks");
    let create = |agent: Value, sandbox: Value| {
        let body = json!({
            "prompt": "a task",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "workspace_path": workspace.path(),
            "working_copy_mode": "in_place",
            "agents": [agent],
            "output": { "format": "text", "flavor": "native" },
            "sandbox": sandbox,
        });
        let request = Client::new().post(&tasks).json(&body);
        async move {
            let response = request.send().await.expect("post");
            let status = response.status();
            (status, response.text().await.expect("the answer"))
        }
    };
    let alone = json!({ "mode": "static" });
    let hidden = json!({ "mode": "static", "blacklist-paths": [NAMED_PATH] });
    for agent in over_acp() {
        for (sandbox, keys) in [
            (&alone, &["sandbox.mode"][..]),
            (&hidden, &["sandbox.mode", "sandbox.blacklist-paths"][..]),
        ] {
            let (status, said) = create(agent.clone(), sandbox.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{agent}: {said}");
            assert!(said.contains("over ACP"), "{agent}: {said}");
            for key in keys {
                assert!(said.contains(key), "{agent}, {key}: {said}");
            }
        }
    }
    assert_eq!(
        harness.stored().await,
        0,
        "a refused task starts no session"
    );

    let own = json!({ "type": "claude", "version": "latest", "count": 1 });
    let (status, said) = create(own, alone).await;
    assert!(status.is_success(), "its own launcher: {status} {said}");
}

/// A sandbox without a restriction, as clients send it, and none at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_over_acp_without_a_restriction_is_accepted() {
    let harness = Harness::start().await;
    let mut accepted = 0;
    for agent in over_acp() {
        for sandbox in [
            None,
            Some(json!({})),
            Some(json!({ "profile": "local" })),
            Some(json!({ "profile": "disabled" })),
            Some(json!({
                "mode": "dynamic", "allow-network": true, "read-only-workspace": false,
                "blacklist-paths": [], "ro-paths": [], "rw-paths": [NAMED_PATH],
                "mmap-exec-policy": "allow",
            })),
        ] {
            let (status, said) = harness.create(agent.clone(), sandbox.clone()).await;
            assert!(status.is_success(), "{agent} {sandbox:?}: {status} {said}");
            accepted += 1;
        }
    }
    assert_eq!(harness.stored().await, accepted);
}
