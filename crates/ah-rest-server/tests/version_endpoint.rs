// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/version` (`specs/REST-Service/API.md` § Health and Version):
//! it answers `200` without a credential and without a tenant, in
//! single-user and in multi-tenant mode, with the documented shape. The
//! session viewer's version popup asks every connected hub this endpoint
//! with no credential (`specs/Session-Viewer-Status-Bar.md` § Version popup),
//! so a hub that required one would always read `unknown` there.
//!
//! Layer: the real server (`Server::with_state` over the production
//! dependencies, `DefaultServerDependencies::new_read_only`) bound to an
//! ephemeral loopback port and asked over HTTP. Nothing is mocked.
//!
//! Vacuity guards: each mode requires a credential (an API key in
//! single-user mode, a JWT secret in multi-tenant mode), and the same
//! server's `GET /api/v1/sessions` answers `401` without one, so `200` from
//! the version endpoint is its exemption, not an open server; the answer's
//! exact field set is asserted, and `version` must begin with this build's
//! `CARGO_PKG_VERSION`.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, dependencies::DefaultServerDependencies,
};
use reqwest::StatusCode;

/// A per-test log file; on a panic its path and size are printed.
struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah_rest_server_test_logs");
        std::fs::create_dir_all(&dir).expect("create log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create log");
        Self { file, path }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = self.file.flush();
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// Serve `config` on an ephemeral loopback port; returns the base URL and
/// the serving task.
async fn serve(config: ServerConfig) -> (String, tokio::task::JoinHandle<()>) {
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("server dependencies");
    let (state, mut abort_handles) = deps.into_state_with_abort_handles();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base_url = format!("http://{}", bound.local_addr());
    let task = tokio::spawn(async move {
        let _ = bound.serve().await;
        for abort in abort_handles.drain(..) {
            abort.abort();
        }
    });
    (base_url, task)
}

/// The modes under test, each requiring a credential.
fn configs() -> Vec<(&'static str, ServerConfig)> {
    vec![
        (
            "single-user",
            ServerConfig {
                bind_addr: "127.0.0.1:0".parse().expect("bind address"),
                deployment_mode: DeploymentMode::SingleUser,
                api_key: Some("version-endpoint-test-key-51f0".to_string()),
                ..ServerConfig::default()
            },
        ),
        (
            "multi-tenant",
            ServerConfig {
                bind_addr: "127.0.0.1:0".parse().expect("bind address"),
                deployment_mode: DeploymentMode::MultiTenant,
                jwt_secret: Some("version-endpoint-test-jwt-secret-0123456789abcdef".to_string()),
                ..ServerConfig::default()
            },
        ),
    ]
}

fn keys(value: &serde_json::Value) -> BTreeSet<String> {
    value.as_object().expect("an object").keys().cloned().collect()
}

#[tokio::test]
async fn version_endpoint_answers_without_credentials_in_every_mode() {
    let mut log = TestLog::new("version_endpoint_answers_without_credentials_in_every_mode");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("client");
    for (mode, config) in configs() {
        let (base_url, task) = serve(config).await;
        log.line(format!("{mode}: {base_url}"));

        // The negative control: a protected route of the same server.
        let sessions = client
            .get(format!("{base_url}/api/v1/sessions"))
            .send()
            .await
            .expect("the sessions route answers");
        log.line(format!(
            "{mode}: GET /api/v1/sessions -> {}",
            sessions.status()
        ));
        assert_eq!(
            sessions.status(),
            StatusCode::UNAUTHORIZED,
            "{mode}: the sessions route needs a credential"
        );

        let response = client
            .get(format!("{base_url}/api/v1/version"))
            .send()
            .await
            .expect("the version route answers");
        let status = response.status();
        let body: serde_json::Value = response.json().await.expect("a JSON answer");
        log.line(format!("{mode}: GET /api/v1/version -> {status} {body}"));
        assert_eq!(status, StatusCode::OK, "{mode}: {body}");

        assert_eq!(
            keys(&body),
            ["build_info", "version"].map(String::from).into(),
            "{mode}: {body}"
        );
        let version = body["version"].as_str().expect("a string version");
        assert!(
            version.starts_with(env!("CARGO_PKG_VERSION")),
            "{mode}: {version} is this build's version"
        );
        assert!(
            !version.contains(' ') && !version.contains('('),
            "{mode}: {version}"
        );
        let info = &body["build_info"];
        assert_eq!(
            keys(info),
            [
                "build_profile",
                "build_timestamp",
                "git_branch",
                "git_describe",
                "git_dirty",
                "git_sha",
                "is_release",
                "pkg_version",
            ]
            .map(String::from)
            .into(),
            "{mode}: {info}"
        );
        assert_eq!(info["pkg_version"], env!("CARGO_PKG_VERSION"), "{mode}");
        for field in ["git_sha", "git_branch", "git_describe"] {
            assert!(
                info[field].is_null() || info[field].is_string(),
                "{mode}: {field} is a string or null: {info}"
            );
        }
        assert!(info["git_dirty"].is_boolean(), "{mode}: {info}");
        assert!(info["is_release"].is_boolean(), "{mode}: {info}");
        assert!(info["build_profile"].is_string(), "{mode}: {info}");
        assert!(info["build_timestamp"].is_string(), "{mode}: {info}");
        task.abort();
    }
}
