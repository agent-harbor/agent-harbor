// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The real server router, serving a WebUI build, never answers a reserved
//! path with the SPA (`specs/REST-Service/API.md` § Reserved paths and the
//! WebUI fallback, decision Q105).
//!
//! A fleet hub (`ah server start`) serves the WebUI from the same listener
//! as the REST API, and the WebUI's SPA fallback answered every unknown path
//! with `index.html` (`200 text/html`), including
//! `/.well-known/agent-harbor/proxy-ca.json`, which the hub does not serve (the
//! remote LLM proxy serves it on its own listener). A client that asked the
//! hub for it got a page that looked like a document and did not parse. Every
//! path under `/api/` and `/.well-known/` that no route and no WebUI file
//! answers is now a JSON `404`; a file the WebUI build itself ships under
//! `.well-known/` is still served, and a client-side route still gets the
//! SPA.

use std::fs::{File, metadata};
use std::io::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use ah_rest_server::mock_dependencies::MockServerDependencies;
use ah_rest_server::webui_assets::AH_WEBUI_DIR_ENV;
use ah_rest_server::{DeploymentMode, Server, ServerConfig};
use reqwest::{Client, StatusCode, header};
use serde_json::Value;

/// One log file per test; its path is printed only on failure.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-rest-server-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let bytes = metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            #[allow(clippy::disallowed_methods)] // the failure log's path, on failure only
            {
                eprintln!("test log: {} ({bytes} bytes)", self.path.display());
            }
        }
    }
}

/// Restores an environment variable when dropped.
struct EnvVarGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(previous) => std::env::set_var(self.key, previous),
            None => std::env::remove_var(self.key),
        }
    }
}

/// What the server answered.
struct Answer {
    status: StatusCode,
    content_type: String,
    body: String,
}

async fn get(client: &Client, base: &str, path: &str, log: &mut TestLog) -> Answer {
    let response = client.get(format!("{base}{path}")).send().await.expect("GET");
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let body = response.text().await.expect("body");
    log.record(format!("GET {path}: {status} {content_type}: {body}"));
    Answer {
        status,
        content_type,
        body,
    }
}

/// A miss under a reserved prefix is a problem+JSON `404` naming the path.
fn assert_json_404(answer: &Answer, path: &str) {
    assert_eq!(
        answer.status,
        StatusCode::NOT_FOUND,
        "{path}: see the test log"
    );
    assert_eq!(
        answer.content_type, "application/problem+json",
        "{path}: see the test log"
    );
    let json: Value = serde_json::from_str(&answer.body).expect("a JSON body");
    assert_eq!(json["status"], 404, "{path}");
    assert_eq!(json["instance"], path, "{path}");
    assert!(!answer.body.contains("SPA SHELL"), "{path}: not the SPA");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn reserved_paths_never_fall_back_to_the_spa() {
    let mut log = TestLog::new("reserved_paths_never_fall_back_to_the_spa");

    // A stand-in WebUI build, served the way `AH_WEBUI_DIR` serves one.
    let webui = tempfile::tempdir().expect("webui dir");
    std::fs::write(
        webui.path().join("index.html"),
        "<!doctype html><html><body>SPA SHELL</body></html>",
    )
    .expect("index.html");
    std::fs::create_dir_all(webui.path().join(".well-known")).expect("mkdir .well-known");
    std::fs::write(
        webui.path().join(".well-known/security.txt"),
        "Contact: https://example.com/security\n",
    )
    .expect("security.txt");
    let _webui_env = EnvVarGuard::set(AH_WEBUI_DIR_ENV, webui.path());

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        deployment_mode: DeploymentMode::SingleUser,
        enable_webui: true,
        ..ServerConfig::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let client = Client::builder().no_proxy().build().expect("client");

    // The server is up (the REST API answers ahead of the WebUI).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if client
            .get(format!("{base}/api/v1/healthz"))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // The paths of the remote LLM proxy's CA and every other Agent Harbor
    // well-known path: none is served by the hub, so each is a JSON 404.
    for path in [
        "/.well-known/agent-harbor/proxy-ca.json",
        "/.well-known/agent-harbor/proxy-ca.pem",
        "/.well-known/agent-harbor/capture-sessions",
        "/.well-known/agent-harbor/credential-shim",
        "/.well-known/agent-harbor/",
        "/.well-known/anything-else",
        "/.well-known",
        "/api/v1/no-such-route",
        "/api",
    ] {
        let answer = get(&client, &base, path, &mut log).await;
        assert_json_404(&answer, path);
    }

    // A file the WebUI build ships under `.well-known/` is still served.
    let security = get(&client, &base, "/.well-known/security.txt", &mut log).await;
    assert_eq!(security.status, StatusCode::OK, "see the test log");
    assert!(security.body.contains("Contact:"), "see the test log");

    // A client-side route still gets the SPA, and so do names that only
    // start like a reserved prefix.
    for path in ["/", "/sessions/123", "/apiary", "/.well-knownish"] {
        let answer = get(&client, &base, path, &mut log).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}: see the test log");
        assert!(
            answer.content_type.starts_with("text/html"),
            "{path}: see the test log"
        );
        assert!(
            answer.body.contains("SPA SHELL"),
            "{path}: see the test log"
        );
    }

    handle.abort();
}
