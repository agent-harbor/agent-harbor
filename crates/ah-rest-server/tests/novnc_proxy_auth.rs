// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression coverage for the same-origin noVNC reverse proxy auth boundary.
//!
//! The proxy is mounted at bare `/novnc/*` rather than under `/api/v1` so the
//! WebUI remote-view iframe and VNC WebSocket remain same-origin. That router is
//! merged after the main app has already been wrapped in the common middleware
//! stack, so it must carry its own tenant/auth middleware layer.

#![cfg(unix)]

use std::fs::File;
use std::io::Write;
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_domain_types::remote_view::{
    RemoteViewConfig, RemoteViewConnectionState, RemoteViewProvider, RemoteViewStatus,
};
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use reqwest::Client;
use serial_test::serial;

const NOVNC_AUTH_API_KEY: &str = "novnc-auth-test-api-key-do-not-use-in-production";

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock before UNIX_EPOCH")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("ah-novnc-auth-{name}-{now}.log"));
        let file = File::create(&path).expect("create novnc auth test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write novnc auth test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

struct EnvGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

fn write_fake_wayvnc_state(path: &std::path::Path) {
    let live_pid = std::process::id();
    let config = RemoteViewConfig {
        provider: RemoteViewProvider::Wayvnc,
        server_endpoint: "127.0.0.1:5900".to_string(),
        host_id: "novnc-auth-test".to_string(),
        access_token: None,
        // Port 1 should be unreachable on developer and CI hosts, so an
        // authenticated request reaches the proxy and fails downstream.
        web_client_url: Some("127.0.0.1:1".to_string()),
    };
    let status = RemoteViewStatus {
        provider: RemoteViewProvider::Wayvnc,
        state: RemoteViewConnectionState::Connected,
        viewer_count: 0,
        host_pid: Some(live_pid),
    };
    let combined = serde_json::json!({
        "status": status,
        "config": config,
        "pids": [live_pid],
    });
    std::fs::write(path, serde_json::to_string_pretty(&combined).unwrap())
        .expect("write fake wayvnc state file");
}

async fn spawn_server_with_api_key() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let addr = listener.local_addr().expect("read ephemeral port");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        api_key: Some(NOVNC_AUTH_API_KEY.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let state = deps.into_state();
    let server = Server::with_state(config, state).await.expect("server");
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    let client = Client::new();
    let healthz = format!("{}/api/v1/healthz", bind);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                break;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("server with api_key did not become healthy at {healthz}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    (bind, handle)
}

#[tokio::test]
#[serial(remote_view_state)]
async fn novnc_proxy_requires_auth_when_configured() {
    let mut log = TestLog::new("requires-auth");
    let temp_dir = tempfile::tempdir().expect("temp dir for remote-view state");
    let state_path = temp_dir.path().join("ah-remote-view-state.json");
    write_fake_wayvnc_state(&state_path);
    let _env_guard = EnvGuard::set("AH_REMOTE_VIEW_STATE_PATH", &state_path);
    log.record(format!("fake wayvnc state: {}", state_path.display()));

    let (bind, handle) = spawn_server_with_api_key().await;
    let client = Client::new();

    let response = client
        .get(format!("{}/novnc/vnc.html", bind))
        .send()
        .await
        .expect("unauthenticated novnc request");
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    log.record(format!(
        "unauthenticated status={status} body={:?}",
        body.chars().take(200).collect::<String>()
    ));

    assert_eq!(
        status.as_u16(),
        401,
        "noVNC proxy must reject unauthenticated GET when api_key is configured; body: {}",
        body.chars().take(200).collect::<String>()
    );
    assert!(
        body.contains("unauthorized") || body.contains("Missing") || body.contains("Invalid"),
        "401 body should come from tenant middleware; got: {body}"
    );

    let response = client
        .get(format!("{}/novnc/vnc.html", bind))
        .header("Authorization", format!("ApiKey {NOVNC_AUTH_API_KEY}"))
        .send()
        .await
        .expect("authenticated novnc request");
    let status = response.status();
    log.record(format!("authenticated status={status}"));

    assert_ne!(
        status.as_u16(),
        401,
        "correct ApiKey credential must be accepted for /novnc/*"
    );
    assert!(
        status.as_u16() == 502 || status.as_u16() == 503,
        "authenticated request should reach the proxy and surface upstream failure; got {status}"
    );

    handle.abort();
}
