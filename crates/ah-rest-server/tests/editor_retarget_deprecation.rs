// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    fs::{File, metadata},
    io::Write,
    path::PathBuf,
    time::Duration,
};

use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "ah-rest-editor-retarget-{name}-{}.log",
            Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create editor retarget test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write editor retarget test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<ah_rest_server::ServerResult<()>>,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

struct EnvVarGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match self.previous.as_deref() {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

async fn start_server(state: AppState) -> anyhow::Result<RunningServer> {
    let mut config = state.config.clone();
    config.bind_addr = "127.0.0.1:0".parse()?;
    config.enable_cors = true;

    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(bound.serve());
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

async fn create_server(temp: &tempfile::TempDir) -> anyhow::Result<RunningServer> {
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

async fn post_sandbox_retarget(base_url: &str) -> anyhow::Result<reqwest::Response> {
    Ok(reqwest::Client::new()
        .post(format!(
            "{base_url}/api/v1/sessions/retired/sandbox-retarget"
        ))
        .json(&json!({
            "editor_pid": 4242,
            "current_branch_id": "ah1b-retired",
        }))
        .send()
        .await?)
}

#[tokio::test]
async fn rest_sandbox_retarget_deprecated() -> anyhow::Result<()> {
    let mut log = TestLog::new("gone");
    let temp = tempfile::tempdir()?;
    let server = create_server(&temp).await?;
    log.record(format!("server {}", server.base_url));

    let response = post_sandbox_retarget(&server.base_url).await?;
    assert_eq!(response.status(), StatusCode::GONE);
    let problem: Value = response.json().await?;
    assert_eq!(problem["title"].as_str(), Some("Gone"));
    let detail = problem["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("sandbox-retarget is retired"),
        "unexpected retirement detail: {detail}"
    );
    assert!(
        detail.contains("sandbox-diff") && detail.contains("BranchFS"),
        "retirement detail should include migration guidance: {detail}"
    );

    Ok(())
}

#[tokio::test]
async fn rest_sandbox_retarget_legacy_gate_is_not_active() -> anyhow::Result<()> {
    let mut log = TestLog::new("legacy-env-ignored");
    let temp = tempfile::tempdir()?;
    let server = create_server(&temp).await?;
    log.record(format!("server {}", server.base_url));

    let _legacy = EnvVarGuard::set("AH_ENABLE_LEGACY_SANDBOX_RETARGET", "1");
    let _linux = EnvVarGuard::set("AH_ENABLE_LINUX_SANDBOX_RETARGET", "1");
    let _windows = EnvVarGuard::set("AH_ENABLE_WINDOWS_SANDBOX_RETARGET", "1");
    let response = post_sandbox_retarget(&server.base_url).await?;

    assert_eq!(response.status(), StatusCode::GONE);

    Ok(())
}
