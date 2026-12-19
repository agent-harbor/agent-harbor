// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /metrics` on a server that names its build-info component
//! (`ServerConfig::build_info_component`; specs/Versioning-Strategy.md
//! § Build info metric): the per-user daemon answers its one
//! `ah_build_info` series without a credential, ahead of the WebUI's
//! catch-all, and a server that names no component serves no such series.

use std::sync::Arc;

use ah_rest_server::ServerConfig;
use ah_rest_server::config::AcpConfig;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;

const API_KEY: &str = "build-info-test-api-key-1f3a";

async fn start(build_info_component: Option<&'static str>) -> RestHarness {
    start_with(build_info_component, None).await
}

async fn start_with(
    build_info_component: Option<&'static str>,
    api_key: Option<&str>,
) -> RestHarness {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        build_info_component,
        api_key: api_key.map(str::to_owned),
        // As the per-user daemon serves it: the WebUI's catch-all must not
        // take `/metrics` from the route.
        enable_webui: true,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("ACP bind address"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    };
    RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_serves_its_build_series_without_a_credential() {
    let server = start(Some("daemon")).await;
    let response = reqwest::get(format!("{}/metrics", server.rest_url))
        .await
        .expect("GET /metrics");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    assert!(content_type.starts_with("text/plain"), "{content_type}");
    let body = response.text().await.expect("body");
    assert_eq!(body, ah_domain_types::build_info_exposition("daemon"));
    let version = ah_domain_types::build_info_version();
    assert!(
        body.contains(&format!(
            "ah_build_info{{component=\"daemon\",version=\"{version}\"}} 1\n"
        )),
        "{body}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_naming_no_component_serves_no_build_series() {
    let server = start(None).await;
    let response = reqwest::get(format!("{}/metrics", server.rest_url))
        .await
        .expect("GET /metrics");
    let status = response.status();
    let body = response.text().await.expect("body");
    // The WebUI's catch-all may answer the path; it never answers the series.
    assert!(!body.contains("ah_build_info"), "{status}: {body}");
}

/// With a credential required, the build series still needs none (a
/// collector on the host reads it as it reads `/version`), while the
/// exemption covers that one path only.
#[tokio::test(flavor = "multi_thread")]
async fn the_build_series_needs_no_credential_where_others_do() {
    let server = start_with(Some("daemon"), Some(API_KEY)).await;
    let client = reqwest::Client::new();

    // Control: the server refuses an uncredentialed API request.
    let refused = client
        .get(format!("{}/api/v1/sessions", server.rest_url))
        .send()
        .await
        .expect("GET /api/v1/sessions");
    assert!(
        refused.status() == reqwest::StatusCode::UNAUTHORIZED
            || refused.status() == reqwest::StatusCode::FORBIDDEN,
        "an uncredentialed API request must be refused, got {}",
        refused.status()
    );

    let metrics = client
        .get(format!("{}/metrics", server.rest_url))
        .send()
        .await
        .expect("GET /metrics");
    assert_eq!(metrics.status(), reqwest::StatusCode::OK);
    assert_eq!(
        metrics.text().await.expect("body"),
        ah_domain_types::build_info_exposition("daemon")
    );

    for path in ["/metrics/x", "/metricsx", "/metrics/../api/v1/sessions"] {
        let response = client.get(format!("{}{path}", server.rest_url)).send().await.expect("GET");
        let status = response.status();
        let body = response.text().await.expect("body");
        assert!(!body.contains("ah_build_info"), "{path}: {status}: {body}");
    }
}
