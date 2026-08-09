// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interactive-Login-Requests M0 acceptance test: the REST create/get/list/
//! transition endpoints behave like the feedback resource for a top-level
//! LoginRequest. Mirrors `complete_rest_m17_feedback.rs`: a real server over a
//! real (in-file) SQLite store, driven over HTTP — no mocked store.

use std::{
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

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

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> anyhow::Result<Self> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/rest");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path)?;
        Ok(Self { path, file })
    }

    fn record(&mut self, label: &str, status: StatusCode, body: &str) -> anyhow::Result<()> {
        writeln!(self.file, "{label}: status={status}\n{body}\n")?;
        self.file.flush()?;
        Ok(())
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.path.display());
        }
    }
}

async fn json_response(
    log: &mut TestLog,
    label: &str,
    response: reqwest::Response,
) -> anyhow::Result<(StatusCode, serde_json::Value)> {
    let status = response.status();
    let body = response.text().await?;
    log.record(label, status, &body)?;
    let json = serde_json::from_str(&body)?;
    Ok((status, json))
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
    let mut log = TestLog::new("login-request-rest-resource")?;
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
    let (create_status, created) = json_response(&mut log, "create top-level", create).await?;
    assert_eq!(create_status, StatusCode::OK, "log={}", log.path.display());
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
    let (got_status, got_body) = json_response(&mut log, "get top-level", got).await?;
    assert_eq!(got_status, StatusCode::OK, "log={}", log.path.display());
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
    let (list_status, list_body) = json_response(&mut log, "list", list).await?;
    assert_eq!(list_status, StatusCode::OK, "log={}", log.path.display());
    assert_eq!(list_body["total"], 1);
    assert_eq!(list_body["items"][0]["id"], login_id);

    // --- transition: complete the request ---
    let complete = http
        .post(format!("{api}/login-requests/{login_id}/transition"))
        .json(&json!({ "status": "completed" }))
        .send()
        .await?;
    let (complete_status, complete_body) = json_response(&mut log, "complete", complete).await?;
    assert_eq!(
        complete_status,
        StatusCode::OK,
        "log={}",
        log.path.display()
    );
    assert_eq!(complete_body["status"], "completed");

    // Completion is now visible on the record, with a completedAt timestamp.
    let after = http.get(format!("{api}/login-requests/{login_id}")).send().await?;
    let (after_status, after_body) = json_response(&mut log, "get completed", after).await?;
    assert_eq!(after_status, StatusCode::OK, "log={}", log.path.display());
    assert_eq!(after_body["status"], "completed");
    assert!(after_body["completedAt"].is_string());

    // --- transition guard: a terminal request cannot transition again ---
    let second = http
        .post(format!("{api}/login-requests/{login_id}/transition"))
        .json(&json!({ "status": "withdrawn" }))
        .send()
        .await?;
    let (second_status, _) = json_response(&mut log, "reject second transition", second).await?;
    assert_eq!(
        second_status,
        StatusCode::BAD_REQUEST,
        "log={}",
        log.path.display()
    );

    // --- not found: unknown id yields 404 ---
    let missing = http.get(format!("{api}/login-requests/999999")).send().await?;
    let (missing_status, _) = json_response(&mut log, "get missing", missing).await?;
    assert_eq!(
        missing_status,
        StatusCode::NOT_FOUND,
        "log={}",
        log.path.display()
    );

    // --- task-linked create: mirrors the feedback task-scoped analog ---
    let task_linked = http
        .post(format!("{api}/tasks/task-xyz/login-requests"))
        .json(&json!({
            "provider": "chatgpt",
            "profilePath": "/managed/profiles/chatgpt",
        }))
        .send()
        .await?;
    let (task_linked_status, task_linked_body) =
        json_response(&mut log, "create task-linked", task_linked).await?;
    assert_eq!(
        task_linked_status,
        StatusCode::OK,
        "log={}",
        log.path.display()
    );
    let linked_id = task_linked_body["id"].as_str().expect("linked id").to_string();
    let linked_get = http.get(format!("{api}/login-requests/{linked_id}")).send().await?;
    let (linked_get_status, linked_get) =
        json_response(&mut log, "get task-linked", linked_get).await?;
    assert_eq!(
        linked_get_status,
        StatusCode::OK,
        "log={}",
        log.path.display()
    );
    assert_eq!(
        linked_get["taskId"],
        "task-xyz",
        "log={}",
        log.path.display()
    );
    assert_eq!(linked_get["provider"], "chatgpt");

    // Filtering by task returns only the task-linked request.
    let filtered = http.get(format!("{api}/login-requests?taskId=task-xyz")).send().await?;
    let (filtered_status, filtered) = json_response(&mut log, "list task-linked", filtered).await?;
    assert_eq!(
        filtered_status,
        StatusCode::OK,
        "log={}",
        log.path.display()
    );
    assert_eq!(filtered["total"], 1);
    assert_eq!(filtered["items"][0]["id"], linked_id);

    server.stop().await;
    Ok(())
}
