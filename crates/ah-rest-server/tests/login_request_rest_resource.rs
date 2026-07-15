// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interactive-Login-Requests M0 acceptance test: the REST create/get/list/
//! transition endpoints behave like the feedback resource for a top-level
//! LoginRequest. Mirrors `complete_rest_m17_feedback.rs`: a real server over a
//! real (in-file) SQLite store, driven over HTTP — no mocked store.

use std::{path::Path, time::Duration};

use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use reqwest::StatusCode;
use serde_json::json;
use tokio::task::JoinHandle;

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_server(state: AppState) -> anyhow::Result<RunningServer> {
    let mut config = state.config.clone();
    config.bind_addr = "127.0.0.1:0".parse()?;
    config.enable_cors = true;

    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_for_health(&base_url).await;

    Ok(RunningServer { base_url, handle })
}

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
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

async fn create_login_server(temp: &Path) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, abort_handles) = deps.into_state_with_abort_handles();
    assert!(
        abort_handles.is_empty(),
        "login-request tests use read-only dependencies and should not start task execution"
    );
    start_server(state).await
}

#[tokio::test]
async fn e2e_login_request_rest_resource() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = create_login_server(temp.path()).await?;
    let http = reqwest::Client::new();
    let api = format!("{}/api/v1", server.base_url);

    // --- create: a top-level login request WITHOUT a task or session ---
    let create = http
        .post(format!("{api}/login-requests"))
        .json(&json!({
            "provider": "gemini",
            "profilePath": "/managed/profiles/gemini",
        }))
        .send()
        .await?;
    let create_status = create.status();
    let create_text = create.text().await?;
    assert_eq!(create_status, StatusCode::OK, "body={create_text}");
    let created: serde_json::Value = serde_json::from_str(&create_text)?;
    let login_id = created["id"].as_str().expect("login id").to_string();
    assert_eq!(created["provider"], "gemini");
    assert_eq!(created["status"], "pending");
    assert_eq!(
        created["links"]["self"],
        format!("/api/v1/login-requests/{login_id}")
    );
    assert_eq!(
        created["links"]["transition"],
        format!("/api/v1/login-requests/{login_id}/transition")
    );

    // --- get: round-trips through the store, no task/session fields present ---
    let got = http.get(format!("{api}/login-requests/{login_id}")).send().await?;
    assert_eq!(got.status(), StatusCode::OK);
    let got_body: serde_json::Value = got.json().await?;
    assert_eq!(got_body["id"], login_id);
    assert_eq!(got_body["provider"], "gemini");
    assert_eq!(got_body["status"], "pending");
    assert_eq!(got_body["profilePath"], "/managed/profiles/gemini");
    assert!(
        got_body.get("taskId").is_none(),
        "top-level request has no taskId"
    );
    assert!(got_body.get("sessionId").is_none());
    assert!(got_body.get("completedAt").is_none());

    // --- list: the new request appears ---
    let list = http.get(format!("{api}/login-requests")).send().await?;
    assert_eq!(list.status(), StatusCode::OK);
    let list_body: serde_json::Value = list.json().await?;
    assert_eq!(list_body["total"], 1);
    assert_eq!(list_body["items"][0]["id"], login_id);

    // --- transition: complete the request ---
    let complete = http
        .post(format!("{api}/login-requests/{login_id}/transition"))
        .json(&json!({ "status": "completed" }))
        .send()
        .await?;
    assert_eq!(complete.status(), StatusCode::OK);
    let complete_body: serde_json::Value = complete.json().await?;
    assert_eq!(complete_body["status"], "completed");

    // Completion is now visible on the record, with a completedAt timestamp.
    let after = http.get(format!("{api}/login-requests/{login_id}")).send().await?;
    let after_body: serde_json::Value = after.json().await?;
    assert_eq!(after_body["status"], "completed");
    assert!(after_body["completedAt"].is_string());

    // --- transition guard: a terminal request cannot transition again ---
    let second = http
        .post(format!("{api}/login-requests/{login_id}/transition"))
        .json(&json!({ "status": "withdrawn" }))
        .send()
        .await?;
    assert_eq!(second.status(), StatusCode::BAD_REQUEST);

    // --- not found: unknown id yields 404 ---
    let missing = http.get(format!("{api}/login-requests/999999")).send().await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    // --- task-linked create: mirrors the feedback task-scoped analog ---
    let task_linked = http
        .post(format!("{api}/tasks/task-xyz/login-requests"))
        .json(&json!({
            "provider": "chatgpt",
            "profilePath": "/managed/profiles/chatgpt",
        }))
        .send()
        .await?;
    assert_eq!(task_linked.status(), StatusCode::OK);
    let task_linked_body: serde_json::Value = task_linked.json().await?;
    let linked_id = task_linked_body["id"].as_str().expect("linked id").to_string();
    let linked_get: serde_json::Value = http
        .get(format!("{api}/login-requests/{linked_id}"))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(linked_get["taskId"], "task-xyz");
    assert_eq!(linked_get["provider"], "chatgpt");

    // Filtering by task returns only the task-linked request.
    let filtered: serde_json::Value = http
        .get(format!("{api}/login-requests?taskId=task-xyz"))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(filtered["total"], 1);
    assert_eq!(filtered["items"][0]["id"], linked_id);

    server.stop().await;
    Ok(())
}
