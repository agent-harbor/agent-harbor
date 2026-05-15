// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{fs::File, io::Write, path::PathBuf, time::Duration};

use ah_rest_api_contract::{
    EditorWindowFocusEvent, EditorWindowFocusResponse, EditorWindowListResponse,
    RegisterEditorWindowRequest,
};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use futures::StreamExt;
use reqwest::StatusCode;
use tokio::task::JoinHandle;
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-editor-m8-{name}-{}.log", Uuid::new_v4()));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        writeln!(self.file, "{}", msg.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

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

async fn new_server(temp: &tempfile::TempDir) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, abort_handles) = deps.into_state_with_abort_handles();
    assert!(abort_handles.is_empty());
    start_server(state).await
}

async fn register_window(
    http: &reqwest::Client,
    base_url: &str,
    id: &str,
    root_branch_path: &str,
) -> anyhow::Result<ah_rest_api_contract::EditorWindowInfo> {
    let response = http
        .put(format!("{base_url}/api/v1/editor/windows/{id}"))
        .json(&RegisterEditorWindowRequest {
            root_branch_path: root_branch_path.to_string(),
            editor: "vscode".to_string(),
            label: Some(format!("window {id}")),
        })
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    Ok(response.json().await?)
}

async fn next_focus_event(
    http: &reqwest::Client,
    base_url: &str,
    id: &str,
) -> anyhow::Result<EditorWindowFocusEvent> {
    let response = http
        .get(format!("{base_url}/api/v1/editor/windows/{id}/events"))
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);

    let mut stream = response.bytes_stream();
    let mut buffer = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Some(chunk_result) = tokio::time::timeout(remaining, stream.next()).await? else {
            anyhow::bail!("editor window SSE stream ended before focus event");
        };
        let chunk = chunk_result?;
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        for line in buffer.lines() {
            if let Some(data) = line.strip_prefix("data:") {
                return Ok(serde_json::from_str(data.trim())?);
            }
        }
    }
}

#[tokio::test]
async fn e2e_editor_support_m8_window_broker_focus_event() -> anyhow::Result<()> {
    let mut log = TestLog::new("window-broker-focus-event");
    let temp = tempfile::tempdir()?;
    let branch_a = temp.path().join("branches").join("task-a");
    let branch_b = temp.path().join("branches").join("task-b");
    std::fs::create_dir_all(&branch_a)?;
    std::fs::create_dir_all(&branch_b)?;

    let server = new_server(&temp).await?;
    let http = reqwest::Client::new();
    let branch_a_str = branch_a.to_string_lossy().to_string();
    let branch_b_str = branch_b.to_string_lossy().to_string();

    let window_a = register_window(&http, &server.base_url, "window-a", &branch_a_str).await?;
    let window_b = register_window(&http, &server.base_url, "window-b", &branch_b_str).await?;
    log.record(format!(
        "registered {}={} {}={}",
        window_a.id, window_a.root_branch_path, window_b.id, window_b.root_branch_path
    ));

    let listed = http
        .get(format!("{}/api/v1/editor/windows", server.base_url))
        .send()
        .await?
        .json::<EditorWindowListResponse>()
        .await?;
    assert_eq!(listed.windows.len(), 2);
    assert!(listed.windows.iter().any(|window| window.id == "window-a"));
    assert!(listed.windows.iter().any(|window| window.id == "window-b"));

    let event_task = tokio::spawn({
        let http = http.clone();
        let base_url = server.base_url.clone();
        async move { next_focus_event(&http, &base_url, "window-a").await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;

    let focus_response = http
        .post(format!(
            "{}/api/v1/editor/windows/window-a/focus",
            server.base_url
        ))
        .send()
        .await?;
    assert_eq!(focus_response.status(), StatusCode::OK);
    let focus = focus_response.json::<EditorWindowFocusResponse>().await?;
    assert_eq!(focus.target_window_id, "window-a");
    assert!(focus.delivered);

    let event = event_task.await??;
    assert_eq!(event.type_, "editor-window-focus");
    assert_eq!(event.window_id, "window-a");
    assert_eq!(event.root_branch_path, branch_a_str);

    let missing = http
        .post(format!(
            "{}/api/v1/editor/windows/missing-window/focus",
            server.base_url
        ))
        .send()
        .await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn e2e_editor_support_m8_window_registration_updates_and_validates() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let branch_a = temp.path().join("branches").join("task-a");
    let branch_b = temp.path().join("branches").join("task-b");
    std::fs::create_dir_all(&branch_a)?;
    std::fs::create_dir_all(&branch_b)?;

    let server = new_server(&temp).await?;
    let http = reqwest::Client::new();

    let branch_a_str = branch_a.to_string_lossy().to_string();
    let branch_b_str = branch_b.to_string_lossy().to_string();

    let first = register_window(&http, &server.base_url, "window-a", &branch_a_str).await?;
    tokio::time::sleep(Duration::from_millis(2)).await;
    let updated = register_window(&http, &server.base_url, "window-a", &branch_b_str).await?;

    assert_eq!(updated.registered_at, first.registered_at);
    assert!(updated.last_seen_at > first.last_seen_at);
    assert_eq!(updated.root_branch_path, branch_b_str);

    let listed = http
        .get(format!("{}/api/v1/editor/windows", server.base_url))
        .send()
        .await?
        .json::<EditorWindowListResponse>()
        .await?;
    assert_eq!(listed.windows.len(), 1);
    assert_eq!(listed.windows[0].root_branch_path, branch_b_str);

    let invalid = http
        .put(format!(
            "{}/api/v1/editor/windows/window-b",
            server.base_url
        ))
        .json(&RegisterEditorWindowRequest {
            root_branch_path: "relative/path".to_string(),
            editor: "vscode".to_string(),
            label: None,
        })
        .send()
        .await?;
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);

    server.stop().await;
    Ok(())
}
