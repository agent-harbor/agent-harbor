// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `llm_proxy_fell_through` (specs/Fleet-Observability.md § 3.5): a request
//! for a model a local backend serves, sent to a cloud provider because no
//! local backend for it is available, is logged at WARN once, with the model
//! and the provider. A request for a model no local backend serves, while
//! every local backend is up, is the ordinary path and logs no WARN.
//!
//! The local backend is a small in-process HTTP server that advertises one
//! model and then fails its health checks. That is the condition under test,
//! not a shortcut: a real inference server that goes down looks the same to
//! the proxy, and a stub produces it without a GPU. The cloud provider is a
//! closed loopback port, so no request leaves the host.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use llm_api_proxy::config::{BackendConfig, BackendsConfig};
use llm_api_proxy::proxy::{ProxyMode, ProxyRequest};
use llm_api_proxy::{LlmApiProxy, ProxyConfig, converters::ApiFormat};

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log lock").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// A local backend serving `local-m` while `up` is set, and failing its
/// health check and model listing once it is cleared.
async fn local_backend(up: Arc<AtomicBool>) -> String {
    let health_up = up.clone();
    let app = Router::new()
        .route(
            "/health",
            get(move || {
                let up = health_up.clone();
                async move {
                    if up.load(Ordering::SeqCst) {
                        StatusCode::OK
                    } else {
                        StatusCode::SERVICE_UNAVAILABLE
                    }
                }
            }),
        )
        .route(
            "/v1/models",
            get(move || {
                let up = up.clone();
                async move {
                    if up.load(Ordering::SeqCst) {
                        (StatusCode::OK, r#"{"data":[{"id":"local-m"}]}"#)
                    } else {
                        (StatusCode::SERVICE_UNAVAILABLE, "{}")
                    }
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

fn request(model: &str, id: &str) -> ProxyRequest {
    ProxyRequest {
        streaming: false,
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Live,
        payload: serde_json::json!({
            "model": model,
            "messages": [{"role": "user", "content": "hello"}],
        }),
        headers: std::collections::HashMap::new(),
        request_id: id.to_string(),
    }
}

#[tokio::test]
async fn a_local_model_sent_to_a_cloud_provider_is_warned_about() {
    let log = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(log.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let up = Arc::new(AtomicBool::new(true));
    let url = local_backend(up.clone()).await;
    let mut config = ProxyConfig::default();
    for provider in config.providers.values_mut() {
        provider.base_url = "http://127.0.0.1:9/v1".to_string();
    }
    config.backends = Some(BackendsConfig {
        backends: vec![BackendConfig {
            name: "gpu-box".to_string(),
            url,
            health_endpoint: Some("/health".to_string()),
        }],
        health_check_interval_secs: 1,
        session_affinity: false,
    });
    let proxy = LlmApiProxy::new(config).await.expect("proxy");

    // Wait until the backend's model is indexed, then take the backend down
    // and wait for a health check to notice.
    let indexed = tokio::time::Instant::now() + Duration::from_secs(15);
    while !log.text().contains("Discovered local backend models") {
        assert!(
            tokio::time::Instant::now() < indexed,
            "never indexed:\n{}",
            log.text()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // With every local backend up, a model none of them serves is simply a
    // cloud model: the ordinary path, with no WARN.
    let _ = proxy.proxy_request(request("cloud-model-x", "req-cloud")).await;
    up.store(false, Ordering::SeqCst);
    let down = tokio::time::Instant::now() + Duration::from_secs(15);
    while !log.text().contains("health fallback failed") {
        assert!(
            tokio::time::Instant::now() < down,
            "never marked down:\n{}",
            log.text()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let _ = proxy.proxy_request(request("local-m", "req-local")).await;

    let text = log.text();
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("event=\"llm_proxy_fell_through\""))
        .collect();
    assert_eq!(
        lines.len(),
        1,
        "only the local model falls through:\n{text}"
    );
    assert!(lines[0].contains(" WARN "), "{}", lines[0]);
    assert!(lines[0].contains("model=\"local-m\""), "{}", lines[0]);
    assert!(
        lines[0].contains("request_id=\"req-local\""),
        "{}",
        lines[0]
    );
    assert!(lines[0].contains("provider="), "{}", lines[0]);
    // The cloud model sent while the backend was up drew no WARN about local
    // backends.
    assert!(
        !text.lines().any(|line| line.contains(" WARN ")
            && line.contains("cloud-model-x")
            && line.contains("local backend")),
        "a cloud model is not warned about:\n{text}"
    );
}

impl Captured {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("log lock")).into_owned()
    }
}
