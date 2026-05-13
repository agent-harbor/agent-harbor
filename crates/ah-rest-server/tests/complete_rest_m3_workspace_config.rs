// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    fs::{File, metadata},
    io::Write,
    net::TcpListener,
    time::Duration,
};

use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
};
use reqwest::Client;
use serde_json::{Value, json};
use serial_test::serial;
use tokio::task::JoinHandle;
use uuid::Uuid;

struct TestLog {
    path: std::path::PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-rest-m3-{name}-{}.log", Uuid::new_v4()));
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
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

async fn spawn_test_server() -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().expect("port");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    wait_for_health(&bind).await;
    (bind, handle)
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
            "mock server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn base_task_request() -> Value {
    json!({
        "prompt": "Complete REST M3 workspace config test",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "agents": [{
            "agent": {
                "software": "Claude",
                "version": "latest"
            },
            "model": "sonnet",
            "count": 1,
            "settings": {}
        }],
        "output": {
            "format": "text",
            "flavor": "native",
            "nonInteractive": false
        }
    })
}

async fn post_task(base_url: &str, body: Value) -> (reqwest::StatusCode, Value) {
    let response = Client::new()
        .post(format!("{base_url}/api/v1/tasks"))
        .json(&body)
        .send()
        .await
        .expect("request");
    let status = response.status();
    let text = response.text().await.expect("response body");
    let body = serde_json::from_str(&text)
        .unwrap_or_else(|err| panic!("parse response JSON ({status}): {err}; body={text}"));
    (status, body)
}

fn assert_no_legacy_execution_host_id(body: &Value) {
    let text = serde_json::to_string(body).expect("serialize response");
    assert!(
        !text.contains("executionHostId") && !text.contains("execution_host_id"),
        "response must not expose legacy workspace host pin field: {text}"
    );
}

#[tokio::test]
#[serial(api_test)]
async fn test_create_task_accepts_legacy_execution_host_id() {
    let mut log = TestLog::new("legacy-execution-host-id");
    let (base_url, handle) = spawn_test_server().await;

    let mut body = base_task_request();
    body["workspace"] = json!({ "executionHostId": "linux-02" });

    let (status, response_body) = post_task(&base_url, body).await;
    log.record(format!("status: {status}; body: {response_body}"));

    assert!(
        status == reqwest::StatusCode::OK || status == reqwest::StatusCode::CREATED,
        "legacy request should be accepted, got {status}: {response_body}"
    );
    assert_no_legacy_execution_host_id(&response_body);
    assert!(
        response_body.get("fleet").is_none(),
        "legacy workspace.executionHostId is ignored and must not create a fleet assignment"
    );

    handle.abort();
}

#[tokio::test]
#[serial(api_test)]
async fn e2e_complete_rest_m3_single_host_fleet_pin() {
    let mut log = TestLog::new("single-host-fleet-pin");
    let (base_url, handle) = spawn_test_server().await;

    let mut pinned_body = base_task_request();
    pinned_body["fleet"] = json!({
        "mode": "single",
        "requiredHosts": ["linux-02"]
    });

    let (pinned_status, pinned_response) = post_task(&base_url, pinned_body).await;
    log.record(format!(
        "pinned status: {pinned_status}; body: {pinned_response}"
    ));
    assert!(
        pinned_status == reqwest::StatusCode::OK || pinned_status == reqwest::StatusCode::CREATED,
        "fleet-pinned request should be accepted, got {pinned_status}: {pinned_response}"
    );
    assert_no_legacy_execution_host_id(&pinned_response);

    let fleet = pinned_response.get("fleet").expect("fleet assignment response");
    assert_eq!(
        fleet.pointer("/leader/name").and_then(Value::as_str),
        Some("linux-02"),
        "single-host fleet pin should target the requested executor"
    );
    assert_eq!(
        fleet.pointer("/leader/assignment").and_then(Value::as_str),
        Some("required")
    );
    assert!(
        fleet
            .pointer("/followers")
            .and_then(Value::as_array)
            .map(Vec::is_empty)
            .unwrap_or(true),
        "single-host fleet pin should not add extra followers: {fleet}"
    );

    let mut legacy_body = base_task_request();
    legacy_body["workspace"] = json!({ "executionHostId": "linux-01" });
    let (legacy_status, legacy_response) = post_task(&base_url, legacy_body).await;
    log.record(format!(
        "legacy status: {legacy_status}; body: {legacy_response}"
    ));
    assert!(
        legacy_status == reqwest::StatusCode::OK || legacy_status == reqwest::StatusCode::CREATED,
        "legacy workspace.executionHostId request should still be accepted, got {legacy_status}: {legacy_response}"
    );
    assert_no_legacy_execution_host_id(&legacy_response);

    handle.abort();
}
