// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/tasks` refuses a sandbox restriction that a session placed on
//! an enrolled executor would run without (`specs/REST-Service/API.md` §
//! "Sandbox configuration"): its `ExecuteAgent` carries no sandbox. The
//! refusal names the key and says to remove it, or to run the task on a
//! server that runs sessions itself. Each case is paired with the same
//! request on the server's own executor, which is not refused for it, and a
//! sandbox that asks for none of these restrictions is accepted on the
//! enrolled executor.
//!
//! Driven through the real handler over HTTP, so a refusal in
//! `hosted_placement` that the handler does not reach is caught here. The
//! server is the read-only dependency set, which starts no task execution.

use std::{collections::HashMap, path::Path};

use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, dependencies::DefaultServerDependencies,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::{net::TcpListener, task::JoinHandle};

struct Harness {
    base_url: String,
    handle: JoinHandle<()>,
    _tmp: tempfile::TempDir,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_server(mode: DeploymentMode, byo_executor_enabled: bool) -> Harness {
    let tmp = tempfile::tempdir().expect("tempdir");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let mut config = ServerConfig {
        bind_addr: addr,
        database_path: tmp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(tmp.path().join("recordings")),
        deployment_mode: mode,
        ..ServerConfig::default()
    };
    config.platform.byo_executor_enabled = byo_executor_enabled;
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    let server = Server::with_state(config, state).await.expect("server");
    let server = server.bind_with_listener(listener).await.expect("listener");
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        server.serve().await.expect("serve");
    });
    let client = Client::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    while client
        .get(format!("{base_url}/api/v1/healthz"))
        .send()
        .await
        .map(|r| !r.status().is_success())
        .unwrap_or(true)
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "server never healthy"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Harness {
        base_url,
        handle,
        _tmp: tmp,
    }
}

fn task_body(workspace: &Path, extra: Value) -> Value {
    let mut body = json!({
        "prompt": "a task",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "workspace_path": workspace.to_string_lossy(),
        "working_copy_mode": "in_place",
        "agents": [{ "type": "claude", "version": "latest", "count": 1, "settings": { "model": "sonnet" } }],
        "llmProvider": { "apiStyle": "anthropic", "baseUrl": "http://127.0.0.1:9/dead", "apiKey": "k" },
        "output": { "format": "text", "flavor": "native" },
    });
    for (key, value) in extra.as_object().expect("object") {
        body[key] = value.clone();
    }
    body
}

async fn post_task(harness: &Harness, body: &Value) -> (StatusCode, String) {
    let response = Client::new()
        .post(format!("{}/api/v1/tasks", harness.base_url))
        .json(body)
        .send()
        .await
        .expect("post");
    let status = response.status();
    (status, response.text().await.unwrap_or_default())
}

const REFUSAL: &str = "is not supported for a session placed on an enrolled executor";

/// Each restriction a placed launch drops, as a request names it, and the key
/// its refusal names.
fn restrictions() -> Vec<(Value, &'static str)> {
    vec![
        (
            json!({ "blacklist-paths": ["/srv/hidden"] }),
            "sandbox.blacklist-paths",
        ),
        (
            json!({ "ro-paths": ["/srv/reference"] }),
            "sandbox.ro-paths",
        ),
        (
            json!({ "read-only-workspace": true }),
            "sandbox.read-only-workspace",
        ),
        (json!({ "mode": "static" }), "sandbox.mode \\\"static\\\""),
        (
            json!({ "overlay-paths": ["/srv/scratch"] }),
            "sandbox.overlay-paths",
        ),
        (
            json!({ "mmap-exec-policy": "deny" }),
            "sandbox.mmap-exec-policy",
        ),
        (
            json!({ "mmap-exec-allowlist": ["/usr/lib"] }),
            "sandbox.mmap-exec-allowlist",
        ),
        (json!({ "profile": "local" }), "sandbox.profile"),
    ]
}

fn placed(workspace: &Path, sandbox: Value) -> Value {
    let mut labels = HashMap::new();
    labels.insert("agentHarbor.executorId", "byo-executor-a");
    task_body(workspace, json!({ "labels": labels, "sandbox": sandbox }))
}

/// A single-user hub places a task that names an enrolled executor on it
/// (`agentHarbor.executorId`); each restriction its launch drops is refused
/// by its key, before the task is placed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_placed_on_an_enrolled_executor_is_refused_each_restriction_its_launch_drops() {
    let harness = spawn_server(DeploymentMode::SingleUser, true).await;
    let workspace = tempfile::tempdir().expect("workspace");
    for (sandbox, key) in restrictions() {
        let (status, text) = post_task(&harness, &placed(workspace.path(), sandbox)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{key}: {text}");
        assert!(
            text.contains(key)
                && text.contains(REFUSAL)
                && text.contains("remove it from the sandbox"),
            "{key}: {text}"
        );
    }
    // A sandbox that asks for none of these restrictions is accepted.
    for sandbox in [
        json!({ "allow-network": false, "containers": false, "vm": false }),
        json!({ "allow-network": true, "mode": "dynamic", "rw-paths": ["/srv/out"] }),
        json!({ "profile": "disabled" }),
        json!({ "mmap-exec-policy": "allow" }),
        json!({ "limits": { "pids-max": 512 } }),
    ] {
        let (status, text) = post_task(&harness, &placed(workspace.path(), sandbox.clone())).await;
        assert!(!text.contains(REFUSAL), "{sandbox}: {status} {text}");
    }
}

/// The same restrictions on the server's own executor, which carries them,
/// are not refused for this reason.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_on_the_servers_own_executor_keeps_every_restriction() {
    let harness = spawn_server(DeploymentMode::SingleUser, true).await;
    let workspace = tempfile::tempdir().expect("workspace");
    for (sandbox, key) in restrictions() {
        let body = task_body(workspace.path(), json!({ "sandbox": sandbox }));
        let (status, text) = post_task(&harness, &body).await;
        assert!(!text.contains(REFUSAL), "{key}: {status} {text}");
    }
}
