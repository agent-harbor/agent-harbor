// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/tasks` (which scheduled launches also take) and
//! `POST /api/v1/sessions` refuse a request whose `sandbox.profile` names a
//! third-party profile, with `400` naming it: this release starts no session
//! under a third-party grant (`specs/Sandbox-Profiles.md` § "Third-party grants
//! in this release"; `ah_config_types::third_party_launch`).
//!
//! Driven through the real handlers over HTTP. The control: the same requests
//! naming `local` are not refused for it. No mocks: the real server,
//! configuration and handlers; the server is the read-only dependency set,
//! which starts no task execution.

use std::path::Path;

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

async fn spawn_server() -> Harness {
    let tmp = tempfile::tempdir().expect("tempdir");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let config = ServerConfig {
        bind_addr: addr,
        database_path: tmp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(tmp.path().join("recordings")),
        deployment_mode: DeploymentMode::SingleUser,
        ..ServerConfig::default()
    };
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

fn task_body(workspace: &Path, profile: &str) -> Value {
    json!({
        "prompt": "a task",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "workspace_path": workspace.to_string_lossy(),
        "working_copy_mode": "in_place",
        "agents": [{ "type": "claude", "version": "latest", "count": 1, "settings": { "model": "sonnet" } }],
        "llmProvider": { "apiStyle": "anthropic", "baseUrl": "http://127.0.0.1:9/dead", "apiKey": "k" },
        "output": { "format": "text", "flavor": "native" },
        "sandbox": { "profile": profile },
    })
}

fn session_body(profile: &str) -> Value {
    json!({ "prompt": "a session", "sandbox": { "profile": profile } })
}

async fn post(harness: &Harness, route: &str, body: &Value) -> (StatusCode, String) {
    let response = Client::new()
        .post(format!("{}{route}", harness.base_url))
        .json(body)
        .send()
        .await
        .expect("post");
    let status = response.status();
    (status, response.text().await.unwrap_or_default())
}

/// The refusal, naming each profile.
fn refusal(profile: &str) -> String {
    format!(
        "third_party_launch_refused: {profile}: this release can't start a session under a \
         third-party grant."
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_that_names_a_third_party_profile_is_refused_by_that_name() {
    let harness = spawn_server().await;
    let workspace = tempfile::tempdir().expect("workspace");

    for profile in [
        "third_party_native_minimal_v1",
        "third_party_native_minimal_v2",
    ] {
        let (status, text) = post(
            &harness,
            "/api/v1/tasks",
            &task_body(workspace.path(), profile),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "a task naming {profile}: {text}"
        );
        assert!(
            text.contains(&refusal(profile)),
            "a task naming {profile}: {text}"
        );

        let (status, text) = post(&harness, "/api/v1/sessions", &session_body(profile)).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "a session naming {profile}: {text}"
        );
        assert!(
            text.contains(&refusal(profile)),
            "a session naming {profile}: {text}"
        );
    }

    // The control: the same requests naming `local` are not refused for it.
    let (status, text) = post(
        &harness,
        "/api/v1/tasks",
        &task_body(workspace.path(), "local"),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "a task naming local: {text}");
    let (status, text) = post(&harness, "/api/v1/sessions", &session_body("local")).await;
    assert!(
        !text.contains("third_party_launch_refused"),
        "a session naming local is not refused for it: {status} {text}"
    );
}
