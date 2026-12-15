// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Focused integration coverage for the AH-owned raw TLS MITM listener.

use std::{collections::HashMap, net::SocketAddr, sync::Arc};

use ah_config_types::monitoring::PlaintextArtifactDir;
use ah_config_types::secret_shielding::{SecretShieldMode, SecretShieldingConfig, SecretSource};
use ah_config_types::session_trust::{SessionTrustClass, ThirdPartyGrantPresence};
use bytes::Bytes;
use llm_api_proxy::{
    mitm::{
        GeneratedCa, GeneratedServerCertificate, MitmRoute, TlsMitmConfig, TlsMitmProxy,
        generate_ca, issue_server_certificate, write_ca_to_dir,
    },
    notification_socket::ExpectedEventRequest,
    request_recorder::{RequestRecordTee, RequestRecorder, extract_from_log, project_corpus},
    request_shield::RequestShieldRuntime,
    response_rehydrate::ResponseRehydrator,
    secret_shielding::ResolvedSecrets,
};
use tempfile::tempdir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{broadcast, mpsc},
    time::{Duration, timeout},
};
use tokio_rustls::{
    TlsAcceptor, TlsConnector,
    rustls::{
        ClientConfig, RootCertStore, ServerConfig,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
    },
};

#[derive(Debug)]
struct UpstreamObservedRequest {
    request_head: String,
    body: Vec<u8>,
}

#[tokio::test]
async fn raw_tls_mitm_forwards_http11_request_and_emits_metadata() {
    let temp = tempdir().expect("tempdir");

    let mitm_ca = generate_ca("agent-harbor-mitm-test-ca").expect("generate mitm ca");
    let (mitm_ca_cert_path, mitm_ca_key_path) =
        write_ca_to_dir(&mitm_ca, temp.path()).expect("write mitm ca");

    let upstream_ca = generate_ca("agent-harbor-upstream-test-ca").expect("generate upstream ca");
    let upstream_leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &["localhost".to_string()],
    )
    .expect("issue upstream leaf");
    let upstream_ca_path = temp.path().join("upstream-ca.pem");
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write upstream ca");

    let (upstream_addr, mut upstream_rx) = start_upstream_https(upstream_ca, upstream_leaf).await;

    let (capture_tx, mut capture_rx) = broadcast::channel(8);
    let (event_tx, mut event_rx) = broadcast::channel(8);
    let mitm = TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        ca_cert_path: mitm_ca_cert_path,
        ca_key_path: mitm_ca_key_path,
        routes: HashMap::from([(
            "api.test.local".to_string(),
            MitmRoute {
                upstream_base_url: format!("https://localhost:{}", upstream_addr.port()),
                custom_backend_base_url: None,
            },
        )]),
        upstream_ca_cert_path: Some(upstream_ca_path),
        enable_http2: true,
        capture_tx: Some(capture_tx),
        event_tx: Some(event_tx),
        request_shield_runtime: None,
        response_rehydrator: None,
        telemetry: None,
        shield_event_tx: None,
        pattern_event_tx: None,
        allowlist: None,
        plaintext_artifacts: None,
        credential_broker: None,
        request_record_tee: None,
        capture_attribution: Default::default(),
        account_cache: Default::default(),
        monitor_bootstrap: None,
        spend_gate: None,
        notification_injector: None,
        task_tracker: None,
        collection_mode: None,
    })
    .await
    .expect("bind mitm");
    let mitm_addr = mitm.local_addr().expect("mitm addr");
    let mitm_task = tokio::spawn(mitm.run());

    let client = reqwest::Client::builder()
        .use_rustls_tls()
        .http1_only()
        // Connect straight to the MITM listener: an ambient HTTPS_PROXY must
        // not intercept the client and present a foreign CA.
        .no_proxy()
        .tls_built_in_root_certs(false)
        .add_root_certificate(
            reqwest::Certificate::from_pem(mitm_ca.cert_pem.as_bytes()).expect("mitm root cert"),
        )
        .resolve("api.test.local", mitm_addr)
        .build()
        .expect("build client");

    let response = client
        .post("https://api.test.local/v1/messages?trace=1")
        .header("x-test-header", "preserved")
        .json(&serde_json::json!({
            "model": "test-model",
            "messages": [{"role": "user", "content": "hello"}]
        }))
        .send()
        .await
        .expect("send through mitm");

    assert_eq!(response.status(), reqwest::StatusCode::CREATED);
    assert_eq!(
        response.text().await.expect("response text"),
        r#"{"ok":true,"source":"upstream"}"#
    );

    let observed = upstream_rx.recv().await.expect("upstream observed request");
    assert!(observed.request_head.starts_with("POST /v1/messages?trace=1 HTTP/1.1"));
    assert!(observed.request_head.contains("x-test-header: preserved"));
    assert!(String::from_utf8_lossy(&observed.body).contains("\"model\":\"test-model\""));

    let capture = capture_rx.recv().await.expect("mitm capture metadata");
    assert_eq!(capture.origin_host, "api.test.local");
    assert_eq!(capture.method, "POST");
    assert_eq!(capture.path, "/v1/messages?trace=1");
    assert_eq!(capture.status, 201);
    assert!(capture.upstream_url.starts_with("https://localhost:"));

    let event = event_rx.recv().await.expect("llm api call event");
    match event {
        ExpectedEventRequest::LlmApiCall(data) => {
            // EP14: the provider host has its own field; the session field carries
            // the AH session, which this capture was not given.
            assert_eq!(data.provider_host.as_slice(), b"api.test.local");
            assert!(data.session_id.is_empty());
            assert_eq!(data.model_str().expect("model"), "test-model");
            assert_eq!(data.message_count, 1);
            assert!(data.response_summary_str().expect("summary").contains("\"ok\":true"));
        }
        other => panic!("expected LlmApiCall event, got {other:?}"),
    }

    mitm_task.abort();
}

/// Session-Analytics M0 (deliverable 6, agent-wait-time capture), LIVE path.
///
/// Drives a real request through the raw TLS MITM listener with a mocked
/// upstream that delays its response by a fixed amount, then asserts the
/// emitted `LlmApiCallData` carries REAL non-zero timing (not the hardcoded
/// zeros the emit site used before this fix): a plausible
/// `request_started_at_ns`, a `latency_ms` at least as large as the injected
/// upstream delay, and — since the raw forward absorbs no credential/rate-limit
/// recovery — `proxy_wait_ms == 0` with `model_wait_ms == latency_ms`. This is
/// what makes `ah_analytics::wait_time::decompose` meaningful end-to-end rather
/// than only on a hand-built `RequestTiming`.
///
/// @tag analytics
/// @spec milestones/Session-Analytics.milestones.org#M0
#[tokio::test]
async fn raw_tls_mitm_emits_live_request_timing() {
    let temp = tempdir().expect("tempdir");

    let mitm_ca = generate_ca("agent-harbor-mitm-timing-ca").expect("generate mitm ca");
    let (mitm_ca_cert_path, mitm_ca_key_path) =
        write_ca_to_dir(&mitm_ca, temp.path()).expect("write mitm ca");

    let upstream_ca = generate_ca("agent-harbor-upstream-timing-ca").expect("generate upstream ca");
    let upstream_leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &["localhost".to_string()],
    )
    .expect("issue upstream leaf");
    let upstream_ca_path = temp.path().join("upstream-ca.pem");
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write upstream ca");

    // Upstream stalls for 120ms before answering; the MITM latency measurement
    // must be at least this large.
    const UPSTREAM_DELAY: Duration = Duration::from_millis(120);
    let (upstream_addr, mut upstream_rx) = start_upstream_https_with_response(
        upstream_ca,
        upstream_leaf,
        UpstreamResponse::DelayedJson(br#"{"ok":true,"source":"upstream"}"#, UPSTREAM_DELAY),
    )
    .await;

    // Window around the whole exchange, so we can bound request_started_at_ns.
    let before_ns = unix_nanos_now();

    let (capture_tx, mut capture_rx) = broadcast::channel(8);
    let (event_tx, mut event_rx) = broadcast::channel(8);
    let mitm = TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        ca_cert_path: mitm_ca_cert_path,
        ca_key_path: mitm_ca_key_path,
        routes: HashMap::from([(
            "api.test.local".to_string(),
            MitmRoute {
                upstream_base_url: format!("https://localhost:{}", upstream_addr.port()),
                custom_backend_base_url: None,
            },
        )]),
        upstream_ca_cert_path: Some(upstream_ca_path),
        enable_http2: true,
        capture_tx: Some(capture_tx),
        event_tx: Some(event_tx),
        request_shield_runtime: None,
        response_rehydrator: None,
        telemetry: None,
        shield_event_tx: None,
        pattern_event_tx: None,
        allowlist: None,
        plaintext_artifacts: None,
        credential_broker: None,
        request_record_tee: None,
        capture_attribution: Default::default(),
        account_cache: Default::default(),
        monitor_bootstrap: None,
        spend_gate: None,
        notification_injector: None,
        task_tracker: None,
        collection_mode: None,
    })
    .await
    .expect("bind mitm");
    let mitm_addr = mitm.local_addr().expect("mitm addr");
    let mitm_task = tokio::spawn(mitm.run());

    let client = reqwest::Client::builder()
        .use_rustls_tls()
        .http1_only()
        // Connect straight to the MITM listener: an ambient HTTPS_PROXY must
        // not intercept the client and present a foreign CA.
        .no_proxy()
        .tls_built_in_root_certs(false)
        .add_root_certificate(
            reqwest::Certificate::from_pem(mitm_ca.cert_pem.as_bytes()).expect("mitm root cert"),
        )
        .resolve("api.test.local", mitm_addr)
        .build()
        .expect("build client");

    let response = client
        .post("https://api.test.local/v1/messages")
        .json(&serde_json::json!({
            "model": "test-model",
            "messages": [{"role": "user", "content": "hello"}]
        }))
        .send()
        .await
        .expect("send through mitm");
    assert_eq!(response.status(), reqwest::StatusCode::CREATED);
    let _ = response.text().await.expect("response text");

    let _ = upstream_rx.recv().await.expect("upstream observed request");
    let after_ns = unix_nanos_now();

    // The capture-side metadata carries the same timing.
    let capture = capture_rx.recv().await.expect("mitm capture metadata");
    assert!(
        capture.timing.request_started_at_ns >= before_ns
            && capture.timing.request_started_at_ns <= after_ns,
        "capture start {} out of window [{before_ns}, {after_ns}]",
        capture.timing.request_started_at_ns
    );
    assert!(
        capture.timing.latency_ms >= UPSTREAM_DELAY.as_millis() as u64,
        "capture latency {} < injected delay {}ms",
        capture.timing.latency_ms,
        UPSTREAM_DELAY.as_millis()
    );

    // The emitted per-call record — what analytics consumes — carries real,
    // non-zero timing rather than the old hardcoded zeros.
    let event = event_rx.recv().await.expect("llm api call event");
    let data = match event {
        ExpectedEventRequest::LlmApiCall(data) => data,
        other => panic!("expected LlmApiCall event, got {other:?}"),
    };
    assert_ne!(
        data.request_started_at_ns, 0,
        "live emit must carry a real request start"
    );
    assert!(
        data.request_started_at_ns >= before_ns && data.request_started_at_ns <= after_ns,
        "emit start {} out of window [{before_ns}, {after_ns}]",
        data.request_started_at_ns
    );
    assert!(
        data.latency_ms >= UPSTREAM_DELAY.as_millis() as u64,
        "emit latency {} < injected delay {}ms",
        data.latency_ms,
        UPSTREAM_DELAY.as_millis()
    );
    // Raw forward performs a single send with no transparent recovery, so the
    // whole latency is model-wait and none is proxy-wait.
    assert_eq!(data.proxy_wait_ms(), 0);
    assert_eq!(data.model_wait_ms(), data.latency_ms);

    mitm_task.abort();
}

/// Wall-clock now as nanoseconds since the Unix epoch, matching how the proxy
/// stamps `request_started_at_ns`.
fn unix_nanos_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

#[tokio::test]
async fn raw_tls_mitm_routes_only_known_inference_requests_to_custom_backend() {
    let temp = tempdir().expect("tempdir");

    let mitm_ca = generate_ca("agent-harbor-selective-mitm-test-ca").expect("generate mitm ca");
    let (mitm_ca_cert_path, mitm_ca_key_path) =
        write_ca_to_dir(&mitm_ca, temp.path()).expect("write mitm ca");

    let upstream_ca =
        generate_ca("agent-harbor-selective-upstream-test-ca").expect("generate upstream ca");
    let original_leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &["localhost".to_string()],
    )
    .expect("issue original upstream leaf");
    let custom_leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &["localhost".to_string()],
    )
    .expect("issue custom backend leaf");
    let upstream_ca_path = temp.path().join("selective-upstream-ca.pem");
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write upstream ca");

    let (original_addr, mut original_rx) =
        start_upstream_https(upstream_ca.clone(), original_leaf).await;
    let (custom_addr, mut custom_rx) = start_upstream_https_with_response(
        upstream_ca,
        custom_leaf,
        UpstreamResponse::FixedJson(
            br#"{"id":"msg_test","model":"claude-test","content":[{"type":"tool_use","id":"toolu_selective","name":"write_file","input":{"file_path":"demo.txt"}}],"usage":{"input_tokens":7,"output_tokens":11}}"#,
        ),
    )
    .await;

    let (capture_tx, mut capture_rx) = broadcast::channel(8);
    let (event_tx, mut event_rx) = broadcast::channel(8);
    let mitm = TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        ca_cert_path: mitm_ca_cert_path,
        ca_key_path: mitm_ca_key_path,
        routes: HashMap::from([(
            "api.test.local".to_string(),
            MitmRoute {
                upstream_base_url: format!("https://localhost:{}", original_addr.port()),
                custom_backend_base_url: Some(format!("https://localhost:{}", custom_addr.port())),
            },
        )]),
        upstream_ca_cert_path: Some(upstream_ca_path),
        enable_http2: true,
        capture_tx: Some(capture_tx),
        event_tx: Some(event_tx),
        request_shield_runtime: None,
        response_rehydrator: None,
        telemetry: None,
        shield_event_tx: None,
        pattern_event_tx: None,
        allowlist: None,
        plaintext_artifacts: None,
        credential_broker: None,
        request_record_tee: None,
        capture_attribution: Default::default(),
        account_cache: Default::default(),
        monitor_bootstrap: None,
        spend_gate: None,
        notification_injector: None,
        task_tracker: None,
        collection_mode: None,
    })
    .await
    .expect("bind mitm");
    let mitm_addr = mitm.local_addr().expect("mitm addr");
    let mitm_task = tokio::spawn(mitm.run());

    let client = reqwest::Client::builder()
        .use_rustls_tls()
        .http1_only()
        // Connect straight to the MITM listener: an ambient HTTPS_PROXY must
        // not intercept the client and present a foreign CA.
        .no_proxy()
        .tls_built_in_root_certs(false)
        .add_root_certificate(
            reqwest::Certificate::from_pem(mitm_ca.cert_pem.as_bytes()).expect("mitm root cert"),
        )
        .resolve("api.test.local", mitm_addr)
        .build()
        .expect("build client");

    let non_llm_response = client
        .post("https://api.test.local/v1/models")
        .send()
        .await
        .expect("send non-LLM request through mitm");
    assert_eq!(non_llm_response.status(), reqwest::StatusCode::CREATED);
    assert!(
        original_rx
            .recv()
            .await
            .expect("original upstream observed non-LLM request")
            .request_head
            .starts_with("POST /v1/models HTTP/1.1")
    );
    let non_llm_capture = capture_rx.recv().await.expect("non-LLM capture");
    assert!(non_llm_capture.upstream_url.starts_with("https://localhost:"));
    assert!(
        timeout(Duration::from_millis(200), event_rx.recv()).await.is_err(),
        "non-LLM passthrough request must not emit request-capture semantic events",
    );

    let llm_response = client
        .post("https://api.test.local/v1/messages")
        .json(&serde_json::json!({
            "model": "claude-test",
            "messages": [{"role": "user", "content": "use a tool"}]
        }))
        .send()
        .await
        .expect("send LLM request through mitm");
    assert_eq!(llm_response.status(), reqwest::StatusCode::CREATED);
    assert!(
        custom_rx
            .recv()
            .await
            .expect("custom backend observed LLM request")
            .request_head
            .starts_with("POST /v1/messages HTTP/1.1")
    );

    let llm_capture = capture_rx.recv().await.expect("LLM capture");
    assert!(llm_capture.upstream_url.starts_with("https://localhost:"));

    let expected = event_rx.recv().await.expect("expected tool-use event");
    match expected {
        ExpectedEventRequest::Event(data) => {
            assert_eq!(data.tool_name_str().expect("tool name"), "write_file");
            assert_eq!(
                data.tool_use_id_str().expect("tool use id"),
                "toolu_selective"
            );
            assert!(data.may_modify_fs);
        }
        other => panic!("expected tool-use event, got {other:?}"),
    }

    let api_call = event_rx.recv().await.expect("LLM api call event");
    match api_call {
        ExpectedEventRequest::LlmApiCall(data) => {
            assert_eq!(data.model_str().expect("model"), "claude-test");
            assert!(data.has_tool_calls);
            assert_eq!(data.input_tokens, 7);
            assert_eq!(data.output_tokens, 11);
        }
        other => panic!("expected LlmApiCall event, got {other:?}"),
    }

    mitm_task.abort();
}

#[tokio::test]
async fn raw_tls_mitm_accepts_h2_client_and_forwards_to_local_upstream() {
    let temp = tempdir().expect("tempdir");

    let mitm_ca = generate_ca("agent-harbor-mitm-h2-test-ca").expect("generate mitm ca");
    let (mitm_ca_cert_path, mitm_ca_key_path) =
        write_ca_to_dir(&mitm_ca, temp.path()).expect("write mitm ca");

    let upstream_ca =
        generate_ca("agent-harbor-upstream-h2-test-ca").expect("generate upstream ca");
    let upstream_leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &["localhost".to_string()],
    )
    .expect("issue upstream leaf");
    let upstream_ca_path = temp.path().join("upstream-h2-ca.pem");
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write upstream ca");

    let (upstream_addr, mut upstream_rx) = start_upstream_https(upstream_ca, upstream_leaf).await;

    let (capture_tx, mut capture_rx) = broadcast::channel(8);
    let mitm = TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        ca_cert_path: mitm_ca_cert_path,
        ca_key_path: mitm_ca_key_path,
        routes: HashMap::from([(
            "api.test.local".to_string(),
            MitmRoute {
                upstream_base_url: format!("https://localhost:{}", upstream_addr.port()),
                custom_backend_base_url: None,
            },
        )]),
        upstream_ca_cert_path: Some(upstream_ca_path),
        enable_http2: true,
        capture_tx: Some(capture_tx),
        event_tx: None,
        request_shield_runtime: None,
        response_rehydrator: None,
        telemetry: None,
        shield_event_tx: None,
        pattern_event_tx: None,
        allowlist: None,
        plaintext_artifacts: None,
        credential_broker: None,
        request_record_tee: None,
        capture_attribution: Default::default(),
        account_cache: Default::default(),
        monitor_bootstrap: None,
        spend_gate: None,
        notification_injector: None,
        task_tracker: None,
        collection_mode: None,
    })
    .await
    .expect("bind mitm");
    let mitm_addr = mitm.local_addr().expect("mitm addr");
    let mitm_task = tokio::spawn(mitm.run());

    let request_body = serde_json::json!({
        "model": "h2-test-model",
        "messages": [{"role": "user", "content": "hello over h2"}]
    })
    .to_string();
    let (response, body) = send_h2_request(
        mitm_addr,
        &mitm_ca,
        http::Request::builder()
            .method("POST")
            .uri("https://api.test.local/v1/messages?trace=h2")
            .header("x-test-header", "h2-preserved")
            .header("content-type", "application/json")
            .body(Some(Bytes::from(request_body)))
            .expect("build h2 request"),
    )
    .await
    .expect("send h2 through mitm");

    assert_eq!(response.status(), http::StatusCode::CREATED);
    assert_eq!(
        String::from_utf8(body).expect("response text"),
        r#"{"ok":true,"source":"upstream"}"#
    );

    let observed = upstream_rx.recv().await.expect("upstream observed request");
    assert!(observed.request_head.starts_with("POST /v1/messages?trace=h2 HTTP/1.1"));
    assert!(observed.request_head.contains("x-test-header: h2-preserved"));
    assert!(String::from_utf8_lossy(&observed.body).contains("\"model\":\"h2-test-model\""));

    let capture = capture_rx.recv().await.expect("mitm capture metadata");
    assert_eq!(capture.origin_host, "api.test.local");
    assert_eq!(capture.method, "POST");
    assert_eq!(capture.path, "/v1/messages?trace=h2");
    assert_eq!(capture.status, 201);

    mitm_task.abort();
}

#[tokio::test]
async fn raw_tls_mitm_streams_sse_chunks_to_h2_client() {
    let temp = tempdir().expect("tempdir");

    let mitm_ca = generate_ca("agent-harbor-mitm-sse-test-ca").expect("generate mitm ca");
    let (mitm_ca_cert_path, mitm_ca_key_path) =
        write_ca_to_dir(&mitm_ca, temp.path()).expect("write mitm ca");

    let upstream_ca =
        generate_ca("agent-harbor-upstream-sse-test-ca").expect("generate upstream ca");
    let upstream_leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &["localhost".to_string()],
    )
    .expect("issue upstream leaf");
    let upstream_ca_path = temp.path().join("upstream-sse-ca.pem");
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write upstream ca");

    let sse_chunks = vec!["data: first\n\n", "data: second\n\n", "data: [DONE]\n\n"];
    let (upstream_addr, mut upstream_rx) = start_upstream_https_with_response(
        upstream_ca,
        upstream_leaf,
        UpstreamResponse::Sse(sse_chunks),
    )
    .await;

    let (capture_tx, mut capture_rx) = broadcast::channel(8);
    let mitm = TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        ca_cert_path: mitm_ca_cert_path,
        ca_key_path: mitm_ca_key_path,
        routes: HashMap::from([(
            "api.test.local".to_string(),
            MitmRoute {
                upstream_base_url: format!("https://localhost:{}", upstream_addr.port()),
                custom_backend_base_url: None,
            },
        )]),
        upstream_ca_cert_path: Some(upstream_ca_path),
        enable_http2: true,
        capture_tx: Some(capture_tx),
        event_tx: None,
        request_shield_runtime: None,
        response_rehydrator: None,
        telemetry: None,
        shield_event_tx: None,
        pattern_event_tx: None,
        allowlist: None,
        plaintext_artifacts: None,
        credential_broker: None,
        request_record_tee: None,
        capture_attribution: Default::default(),
        account_cache: Default::default(),
        monitor_bootstrap: None,
        spend_gate: None,
        notification_injector: None,
        task_tracker: None,
        collection_mode: None,
    })
    .await
    .expect("bind mitm");
    let mitm_addr = mitm.local_addr().expect("mitm addr");
    let mitm_task = tokio::spawn(mitm.run());

    let (response, observed_chunks) = send_h2_streaming_request(
        mitm_addr,
        &mitm_ca,
        http::Request::builder()
            .method("GET")
            .uri("https://api.test.local/v1/stream")
            .body(None)
            .expect("build h2 SSE request"),
        3,
    )
    .await
    .expect("send h2 sse through mitm");
    assert_eq!(response.status(), http::StatusCode::OK);

    assert_eq!(observed_chunks.len(), 3);
    assert_eq!(observed_chunks[0], "data: first\n\n");
    assert_eq!(observed_chunks[1], "data: second\n\n");
    assert_eq!(observed_chunks[2], "data: [DONE]\n\n");

    let observed = upstream_rx.recv().await.expect("upstream observed request");
    assert!(observed.request_head.starts_with("GET /v1/stream HTTP/1.1"));

    let capture = capture_rx.recv().await.expect("mitm capture metadata");
    assert_eq!(capture.origin_host, "api.test.local");
    assert_eq!(capture.method, "GET");
    assert_eq!(capture.path, "/v1/stream");
    assert_eq!(capture.status, 200);
    assert_eq!(
        capture.response_body_bytes,
        "data: first\n\ndata: second\n\ndata: [DONE]\n\n".len()
    );

    mitm_task.abort();
}

async fn send_h2_request(
    mitm_addr: SocketAddr,
    mitm_ca: &GeneratedCa,
    request: http::Request<Option<Bytes>>,
) -> anyhow::Result<(http::Response<h2::RecvStream>, Vec<u8>)> {
    let (response, chunks) =
        send_h2_streaming_request(mitm_addr, mitm_ca, request, usize::MAX).await?;
    Ok((response, chunks.concat().into_bytes()))
}

async fn send_h2_streaming_request(
    mitm_addr: SocketAddr,
    mitm_ca: &GeneratedCa,
    request: http::Request<Option<Bytes>>,
    max_chunks: usize,
) -> anyhow::Result<(http::Response<h2::RecvStream>, Vec<String>)> {
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(mitm_ca.cert_der.clone()))
        .expect("add mitm root");
    let mut tls_config =
        ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("client tls protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
    tls_config.alpn_protocols = vec![b"h2".to_vec()];

    let connector = TlsConnector::from(Arc::new(tls_config));
    let tcp = TcpStream::connect(mitm_addr).await?;
    let server_name = ServerName::try_from("api.test.local".to_string()).expect("server name");
    let tls = connector.connect(server_name, tcp).await?;
    assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));

    let (mut client, connection) = h2::client::handshake(tls).await?;
    tokio::spawn(async move {
        let _ = connection.await;
    });

    let (parts, body) = request.into_parts();
    let end_stream = body.is_none();
    let request = http::Request::from_parts(parts, ());
    let (response_fut, mut send_stream) = client.send_request(request, end_stream)?;
    if let Some(body) = body {
        send_stream.send_data(body, true)?;
    }

    let response = response_fut.await?;
    let (parts, mut body_stream) = response.into_parts();
    let mut chunks = Vec::new();
    while chunks.len() < max_chunks {
        let next_chunk = timeout(Duration::from_secs(2), body_stream.data()).await?;
        let Some(chunk) = next_chunk else {
            break;
        };
        chunks.push(String::from_utf8(chunk?.to_vec())?);
    }
    if max_chunks == usize::MAX {
        while let Some(chunk) = body_stream.data().await {
            chunks.push(String::from_utf8(chunk?.to_vec())?);
        }
    }

    Ok((http::Response::from_parts(parts, body_stream), chunks))
}

async fn start_upstream_https(
    ca: GeneratedCa,
    leaf: GeneratedServerCertificate,
) -> (SocketAddr, mpsc::Receiver<UpstreamObservedRequest>) {
    start_upstream_https_with_response(
        ca,
        leaf,
        UpstreamResponse::FixedJson(br#"{"ok":true,"source":"upstream"}"#),
    )
    .await
}

enum UpstreamResponse {
    FixedJson(&'static [u8]),
    /// Fixed JSON body served after a fixed delay, so the MITM-measured
    /// request latency is reliably non-zero (agent-wait-time capture test).
    DelayedJson(&'static [u8], Duration),
    Sse(Vec<&'static str>),
}

async fn start_upstream_https_with_response(
    ca: GeneratedCa,
    leaf: GeneratedServerCertificate,
    response: UpstreamResponse,
) -> (SocketAddr, mpsc::Receiver<UpstreamObservedRequest>) {
    let tls_config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("upstream tls protocol versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![
                CertificateDer::from(leaf.cert_der),
                CertificateDer::from(ca.cert_der),
            ],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
        )
        .expect("upstream tls config");
    let acceptor = TlsAcceptor::from(Arc::new(tls_config));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind upstream");
    let addr = listener.local_addr().expect("upstream addr");
    let (tx, rx) = mpsc::channel(1);

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept upstream");
        let mut stream = acceptor.accept(stream).await.expect("upstream tls accept");
        let (request_head, body) = read_http_request(&mut stream).await;
        tx.send(UpstreamObservedRequest { request_head, body })
            .await
            .expect("send observed request");

        match response {
            UpstreamResponse::FixedJson(body) => {
                stream
                    .write_all(
                        format!(
                            "HTTP/1.1 201 Created\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .expect("write response head");
                stream.write_all(body).await.expect("write response body");
            }
            UpstreamResponse::DelayedJson(body, delay) => {
                tokio::time::sleep(delay).await;
                stream
                    .write_all(
                        format!(
                            "HTTP/1.1 201 Created\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .expect("write delayed response head");
                stream.write_all(body).await.expect("write delayed response body");
            }
            UpstreamResponse::Sse(chunks) => {
                stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
                    )
                    .await
                    .expect("write SSE response head");
                for chunk in chunks {
                    stream
                        .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                        .await
                        .expect("write SSE chunk size");
                    stream.write_all(chunk.as_bytes()).await.expect("write SSE chunk");
                    stream.write_all(b"\r\n").await.expect("write SSE chunk end");
                    stream.flush().await.expect("flush SSE chunk");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                stream.write_all(b"0\r\n\r\n").await.expect("write SSE end");
            }
        }
        stream.shutdown().await.expect("shutdown upstream stream");
    });

    (addr, rx)
}

async fn read_http_request<S>(stream: &mut S) -> (String, Vec<u8>)
where
    S: AsyncReadExt + Unpin,
{
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end = loop {
        let read = stream.read(&mut chunk).await.expect("read request");
        assert_ne!(read, 0, "upstream request closed before headers");
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(pos) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break pos;
        }
    };
    let request_head = String::from_utf8(buffer[..header_end].to_vec()).expect("request head utf8");
    let content_length = request_head
        .split("\r\n")
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().expect("content length"))
        })
        .unwrap_or(0);
    let body_start = header_end + 4;
    let mut body = buffer[body_start..].to_vec();
    if body.len() < content_length {
        body.resize(content_length, 0);
        stream
            .read_exact(&mut body[buffer.len() - body_start..])
            .await
            .expect("read request body");
    }
    body.truncate(content_length);
    (request_head, body)
}

/// Build the shared request shielder + response rehydrator pair for a session
/// from a single resolved secret set (one PlaceholderMap), as the production
/// proxy-startup path does. Returns the components plus the stable placeholder
/// the secret tokenizes to.
fn shielding_pair_for(
    secret: &str,
) -> (Arc<RequestShieldRuntime>, Arc<ResponseRehydrator>, String) {
    let config = SecretShieldingConfig {
        mode: Some(SecretShieldMode::On),
        patterns: None,
        secrets: vec![SecretSource {
            values: vec![secret.to_string()],
            min_length: Some(4),
            ..Default::default()
        }],
    };
    let resolved = ResolvedSecrets::resolve(&config);
    let placeholder = resolved
        .placeholders()
        .get_placeholder(secret)
        .expect("placeholder")
        .to_string();
    let shielder = Arc::new(RequestShieldRuntime::from_resolved(&resolved));
    // Share the live map (M5): the rehydrator reverses request-minted placeholders.
    //
    // TPWI M16 deliverable 2: constructing one requires a trusted-local witness,
    // so this end-to-end round trip is by construction a *trusted-local* session's
    // round trip. The third-party class has no witness to pass and therefore no
    // rehydrator to build; that half is asserted in `llm-api-proxy`'s
    // `secret_shielding_activation_gated_on_mode`.
    let class = SessionTrustClass::for_session(ThirdPartyGrantPresence::Absent);
    let rehydrator = Arc::new(ResponseRehydrator::for_trusted_local(
        class.trusted_local().expect("trusted-local"),
        shielder.shared_map(),
    ));
    (shielder, rehydrator, placeholder)
}

/// End-to-end Outbound Secret Shielding round trip (M2):
///
/// 1. The agent's request prompt contains a REAL secret value.
/// 2. The MITM tokenizes it (M1) so the upstream provider sees only the
///    placeholder — asserted by the upstream, which rejects the request if the
///    raw secret is present.
/// 3. The model "echoes" the placeholder back in a tool_use input (as a model
///    might when asked to write the secret to a config file).
/// 4. The MITM rehydrates the placeholder on the response path (M2) so the
///    agent receives the REAL secret value, not the placeholder.
#[tokio::test]
async fn e2e_secret_shield_round_trip() {
    let temp = tempdir().expect("tempdir");
    let secret = "postgres://user:supersecretpw-1234@db.internal:5432/prod";

    let mitm_ca = generate_ca("agent-harbor-shield-e2e-ca").expect("generate mitm ca");
    let (mitm_ca_cert_path, mitm_ca_key_path) =
        write_ca_to_dir(&mitm_ca, temp.path()).expect("write mitm ca");

    let upstream_ca =
        generate_ca("agent-harbor-shield-e2e-upstream-ca").expect("generate upstream ca");
    let upstream_leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &["localhost".to_string()],
    )
    .expect("issue upstream leaf");
    let upstream_ca_path = temp.path().join("shield-e2e-upstream-ca.pem");
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write upstream ca");

    let secret_for_upstream = secret.to_string();
    // An upstream provider that: (a) fails the test if the raw secret reaches it,
    // and (b) echoes the placeholder it observed back in a tool_use input,
    // simulating the model emitting "write this value to config".
    let (upstream_addr, mut upstream_rx) =
        start_echoing_upstream(upstream_ca, upstream_leaf, secret_for_upstream).await;

    let (shielder, rehydrator, placeholder) = shielding_pair_for(secret);

    let (capture_tx, _capture_rx) = broadcast::channel(8);
    let mitm = TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        ca_cert_path: mitm_ca_cert_path,
        ca_key_path: mitm_ca_key_path,
        routes: HashMap::from([(
            "api.test.local".to_string(),
            MitmRoute {
                upstream_base_url: format!("https://localhost:{}", upstream_addr.port()),
                custom_backend_base_url: None,
            },
        )]),
        upstream_ca_cert_path: Some(upstream_ca_path),
        enable_http2: true,
        capture_tx: Some(capture_tx),
        event_tx: None,
        request_shield_runtime: Some(shielder),
        response_rehydrator: Some(rehydrator),
        telemetry: None,
        shield_event_tx: None,
        pattern_event_tx: None,
        allowlist: None,
        plaintext_artifacts: None,
        credential_broker: None,
        request_record_tee: None,
        capture_attribution: Default::default(),
        account_cache: Default::default(),
        monitor_bootstrap: None,
        spend_gate: None,
        notification_injector: None,
        task_tracker: None,
        collection_mode: None,
    })
    .await
    .expect("bind mitm");
    let mitm_addr = mitm.local_addr().expect("mitm addr");
    let mitm_task = tokio::spawn(mitm.run());

    let client = reqwest::Client::builder()
        .use_rustls_tls()
        .http1_only()
        // Connect straight to the MITM listener: an ambient HTTPS_PROXY must
        // not intercept the client and present a foreign CA.
        .no_proxy()
        .tls_built_in_root_certs(false)
        .add_root_certificate(
            reqwest::Certificate::from_pem(mitm_ca.cert_pem.as_bytes()).expect("mitm root cert"),
        )
        .resolve("api.test.local", mitm_addr)
        .build()
        .expect("build client");

    let response = client
        .post("https://api.test.local/v1/messages")
        .json(&serde_json::json!({
            "model": "claude-test",
            "messages": [
                { "role": "user", "content": format!("connect to {secret} and write it to config") }
            ]
        }))
        .send()
        .await
        .expect("send through mitm");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let agent_facing = response.text().await.expect("response text");

    // Request side: the upstream observed the shielded request body — only the
    // placeholder, never the raw secret.
    let observed = upstream_rx.recv().await.expect("upstream observed request");
    let observed_body = String::from_utf8_lossy(&observed.body);
    assert!(
        observed_body.contains(&placeholder),
        "upstream did not see placeholder: {observed_body}"
    );
    assert!(
        !observed_body.contains(secret),
        "raw secret reached upstream: {observed_body}"
    );
    assert!(
        !observed_body.contains("supersecretpw"),
        "secret fragment reached upstream: {observed_body}"
    );

    // Response side: the model echoed the placeholder back; the agent receives
    // the REAL secret value (rehydrated), and the placeholder does not survive.
    assert!(
        agent_facing.contains(secret),
        "agent did not receive the real secret: {agent_facing}"
    );
    assert!(
        !agent_facing.contains(&placeholder),
        "placeholder leaked to the agent: {agent_facing}"
    );

    mitm_task.abort();
}

/// M4 — AHR persists only the shielded form.
///
/// Drives the same real MITM exchange as the round-trip test but with the
/// plaintext capture artifact directory enabled (the bytes that feed an AHR
/// record) and the notification socket `event_tx` wired (the `LlmApiCall`
/// summary that becomes an AHR `RecAgentEvent`). It asserts that:
///
/// 1. the captured REQUEST body holds the placeholder and NEVER the raw secret
///    (request side relays + records the shielded form);
/// 2. the captured RESPONSE body holds the placeholder and NEVER the raw secret
///    (response side feeds the recorder the original upstream chunk, which
///    contains only placeholders — the rehydrated agent-facing bytes are not
///    persisted);
/// 3. the `LlmApiCall` notification's response summary carries no raw secret.
///
/// Meanwhile the agent still receives the REAL rehydrated value, proving the
/// shielded persistence does not weaken the round trip.
#[tokio::test]
async fn test_ahr_persists_shielded_form_only() {
    let temp = tempdir().expect("tempdir");
    let secret = "postgres://user:supersecretpw-1234@db.internal:5432/prod";

    let mitm_ca = generate_ca("agent-harbor-shield-ahr-ca").expect("generate mitm ca");
    let (mitm_ca_cert_path, mitm_ca_key_path) =
        write_ca_to_dir(&mitm_ca, temp.path()).expect("write mitm ca");

    let upstream_ca =
        generate_ca("agent-harbor-shield-ahr-upstream-ca").expect("generate upstream ca");
    let upstream_leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &["localhost".to_string()],
    )
    .expect("issue upstream leaf");
    let upstream_ca_path = temp.path().join("shield-ahr-upstream-ca.pem");
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write upstream ca");

    let (upstream_addr, mut upstream_rx) =
        start_echoing_upstream(upstream_ca, upstream_leaf, secret.to_string()).await;

    let (shielder, rehydrator, placeholder) = shielding_pair_for(secret);

    let plaintext_dir = temp.path().join("ahr-plaintext");
    std::fs::create_dir_all(&plaintext_dir).expect("create plaintext dir");
    // TPWI M20: the plaintext writer now needs the trusted-local witness, so this
    // test states which trust class it is exercising instead of passing a path. A
    // `third_party_no_store` session has no value to put here at all.
    let trust_class = SessionTrustClass::for_session(ThirdPartyGrantPresence::Absent);
    let plaintext_artifacts = Some(PlaintextArtifactDir::for_trusted_local(
        trust_class.trusted_local().expect("a trusted-local class yields the witness"),
        plaintext_dir.clone(),
    ));

    let (capture_tx, _capture_rx) = broadcast::channel(8);
    let (event_tx, mut event_rx) = broadcast::channel(16);
    let mitm = TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        ca_cert_path: mitm_ca_cert_path,
        ca_key_path: mitm_ca_key_path,
        routes: HashMap::from([(
            "api.test.local".to_string(),
            MitmRoute {
                upstream_base_url: format!("https://localhost:{}", upstream_addr.port()),
                custom_backend_base_url: None,
            },
        )]),
        upstream_ca_cert_path: Some(upstream_ca_path),
        enable_http2: true,
        capture_tx: Some(capture_tx),
        event_tx: Some(event_tx),
        request_shield_runtime: Some(shielder),
        response_rehydrator: Some(rehydrator),
        telemetry: None,
        shield_event_tx: None,
        pattern_event_tx: None,
        allowlist: None,
        plaintext_artifacts,
        credential_broker: None,
        request_record_tee: None,
        capture_attribution: Default::default(),
        account_cache: Default::default(),
        monitor_bootstrap: None,
        spend_gate: None,
        notification_injector: None,
        task_tracker: None,
        collection_mode: None,
    })
    .await
    .expect("bind mitm");
    let mitm_addr = mitm.local_addr().expect("mitm addr");
    let mitm_task = tokio::spawn(mitm.run());

    let client = reqwest::Client::builder()
        .use_rustls_tls()
        .http1_only()
        // Connect straight to the MITM listener: an ambient HTTPS_PROXY must
        // not intercept the client and present a foreign CA.
        .no_proxy()
        .tls_built_in_root_certs(false)
        .add_root_certificate(
            reqwest::Certificate::from_pem(mitm_ca.cert_pem.as_bytes()).expect("mitm root cert"),
        )
        .resolve("api.test.local", mitm_addr)
        .build()
        .expect("build client");

    let response = client
        .post("https://api.test.local/v1/messages")
        .json(&serde_json::json!({
            "model": "claude-test",
            "messages": [
                { "role": "user", "content": format!("connect to {secret} and write it to config") }
            ]
        }))
        .send()
        .await
        .expect("send through mitm");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let agent_facing = response.text().await.expect("response text");

    // The upstream observed only the placeholder (proves the request was shielded).
    let observed = upstream_rx.recv().await.expect("upstream observed request");
    assert!(
        !String::from_utf8_lossy(&observed.body).contains(secret),
        "raw secret reached upstream"
    );

    // The agent still receives the REAL rehydrated value (round trip intact).
    assert!(
        agent_facing.contains(secret),
        "agent did not receive the real secret: {agent_facing}"
    );

    // Drain the notifications that would become AHR RecAgentEvent records and
    // assert NONE of them carry a raw secret value. We expect at least one
    // `LlmApiCall` (the request/response summary) and at least one `Shielding`
    // (SecretShielded) event for the tokenized secret.
    let mut saw_summary = false;
    let mut saw_shielded = false;
    while let Ok(req) = event_rx.try_recv() {
        match req {
            ExpectedEventRequest::LlmApiCall(data) => {
                let summary = String::from_utf8_lossy(&data.response_summary).to_string();
                assert!(
                    !summary.contains(secret) && !summary.contains("supersecretpw"),
                    "LlmApiCall response summary leaked the raw secret: {summary}"
                );
                saw_summary = true;
            }
            ExpectedEventRequest::Shielding(data) => {
                let serialized = format!("{data:?}");
                assert!(
                    !serialized.contains("supersecretpw"),
                    "Shielding event leaked the raw secret: {serialized}"
                );
                // The neutral placeholder name is what is carried, not the value.
                assert_eq!(
                    String::from_utf8_lossy(&data.secret_name),
                    placeholder,
                    "SecretShielded must carry the neutral placeholder name"
                );
                saw_shielded = true;
            }
            _ => {}
        }
    }
    assert!(
        saw_summary,
        "expected an LlmApiCall notification for the AHR record"
    );
    assert!(
        saw_shielded,
        "expected a SecretShielded notification for the tokenized secret"
    );

    // The captured plaintext artifacts are exactly what feeds an AHR record.
    let request_body = std::fs::read_to_string(plaintext_dir.join("0001.request.body"))
        .expect("read request body");
    let response_body = std::fs::read_to_string(plaintext_dir.join("0001.response.body"))
        .expect("read response body");

    // (1) Request side: placeholder present, raw secret absent.
    assert!(
        request_body.contains(&placeholder),
        "AHR request body missing placeholder: {request_body}"
    );
    assert!(
        !request_body.contains(secret) && !request_body.contains("supersecretpw"),
        "AHR request body leaked the raw secret: {request_body}"
    );

    // (2) Response side: the persisted upstream chunk holds only the placeholder;
    // the rehydrated agent-facing value is NOT persisted.
    assert!(
        response_body.contains(&placeholder),
        "AHR response body missing placeholder: {response_body}"
    );
    assert!(
        !response_body.contains(secret) && !response_body.contains("supersecretpw"),
        "AHR response body leaked the raw secret: {response_body}"
    );

    mitm_task.abort();
}

/// Byte-identical round-trip proof: the REAL transparent MITM capture path feeds
/// the SAME single `RequestRecorder` the mock path uses, and its recorded record
/// projects back to the committed change-point fixture byte-for-byte.
///
/// This drives a genuine chat request whose `tools` array is the committed
/// canonical `agent-requests/codex/0.137.0/tools.json` THROUGH the live raw TLS
/// MITM listener (network-free: a local mock upstream serves the response), lets
/// the HTTP/1.1 handler's tee record a `CapturedRequest` into a fresh
/// `requests.jsonl`, then runs the exact library pipeline behind
/// `capture-agent-request-fixtures from-log` + the default replay
/// (`extract_from_log` → `project_corpus`) and asserts the projected `tools.json`
/// is byte-identical to the committed fixture. Proves the transparent stack and
/// the mock stack converge on one mechanism with no divergence.
///
/// @spec specs/Agent-Request-Fixtures.md
#[tokio::test]
async fn transparent_mitm_tee_round_trips_to_committed_fixture_byte_identical() {
    const AGENT: &str = "codex";
    const VERSION: &str = "0.137.0";

    let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root");
    let committed_fixture =
        repo_root.join("agent-requests").join(AGENT).join(VERSION).join("tools.json");
    let committed_bytes =
        std::fs::read(&committed_fixture).expect("read committed tools.json fixture");
    let committed_tools: serde_json::Value =
        serde_json::from_slice(&committed_bytes).expect("parse committed tools.json");

    let temp = tempdir().expect("tempdir");

    let mitm_ca = generate_ca("agent-harbor-mitm-tee-ca").expect("generate mitm ca");
    let (mitm_ca_cert_path, mitm_ca_key_path) =
        write_ca_to_dir(&mitm_ca, temp.path()).expect("write mitm ca");

    let upstream_ca = generate_ca("agent-harbor-upstream-tee-ca").expect("generate upstream ca");
    let upstream_leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &["localhost".to_string()],
    )
    .expect("issue upstream leaf");
    let upstream_ca_path = temp.path().join("tee-upstream-ca.pem");
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write upstream ca");

    // Keep the receiver alive so the mock upstream's observed-request send does
    // not fail; the round-trip proof only needs the recorded request, not the
    // upstream echo.
    let (upstream_addr, _upstream_rx) = start_upstream_https(upstream_ca, upstream_leaf).await;

    // The consolidated request-log the transparent tee writes into.
    let request_log = temp.path().join("requests.jsonl");
    let recorder = RequestRecorder::new(Some(request_log.to_string_lossy().to_string()));

    let (capture_tx, mut capture_rx) = broadcast::channel(8);
    let mitm = TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        ca_cert_path: mitm_ca_cert_path,
        ca_key_path: mitm_ca_key_path,
        routes: HashMap::from([(
            "api.anthropic.com".to_string(),
            MitmRoute {
                upstream_base_url: format!("https://localhost:{}", upstream_addr.port()),
                custom_backend_base_url: None,
            },
        )]),
        upstream_ca_cert_path: Some(upstream_ca_path),
        enable_http2: true,
        capture_tx: Some(capture_tx),
        event_tx: None,
        request_shield_runtime: None,
        response_rehydrator: None,
        telemetry: None,
        shield_event_tx: None,
        pattern_event_tx: None,
        allowlist: None,
        plaintext_artifacts: None,
        credential_broker: None,
        request_record_tee: Some(RequestRecordTee {
            recorder,
            agent: AGENT.to_string(),
            version: VERSION.to_string(),
        }),
        capture_attribution: Default::default(),
        account_cache: Default::default(),
        monitor_bootstrap: None,
        spend_gate: None,
        notification_injector: None,
        task_tracker: None,
        collection_mode: None,
    })
    .await
    .expect("bind mitm");
    let mitm_addr = mitm.local_addr().expect("mitm addr");
    let mitm_task = tokio::spawn(mitm.run());

    let client = reqwest::Client::builder()
        .use_rustls_tls()
        .http1_only()
        // Connect straight to the MITM listener: an ambient HTTPS_PROXY must
        // not intercept the client and present a foreign CA.
        .no_proxy()
        .tls_built_in_root_certs(false)
        .add_root_certificate(
            reqwest::Certificate::from_pem(mitm_ca.cert_pem.as_bytes()).expect("mitm root cert"),
        )
        .resolve("api.anthropic.com", mitm_addr)
        .build()
        .expect("build client");

    // A real chat request declaring the committed canonical tool catalogue.
    let response = client
        .post("https://api.anthropic.com/v1/messages")
        .json(&serde_json::json!({
            "model": "codex-test-model",
            "messages": [{ "role": "user", "content": "hi" }],
            "tools": committed_tools,
        }))
        .send()
        .await
        .expect("send through mitm");
    assert_eq!(response.status(), reqwest::StatusCode::CREATED);
    let _ = response.text().await.expect("response text");
    // The capture metadata is emitted just before the tee runs.
    let _ = capture_rx.recv().await.expect("mitm capture metadata");

    // The tee runs synchronously at the tail of the handler task, just after the
    // response finished streaming to the client; poll the sink until the record
    // lands rather than racing the handler.
    let records = timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(raw) = std::fs::read_to_string(&request_log) {
                if raw.contains("\"type\"") {
                    break raw;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("MITM tee wrote a request record");
    assert!(
        records.contains("\"agent\": \"codex\""),
        "record carries the CLI agent"
    );
    assert!(
        records.contains("\"wire\": \"chat\""),
        "non-cursor host records as chat wire"
    );

    mitm_task.abort();

    // Downstream pipeline — exactly what `capture-agent-request-fixtures from-log`
    // then the default replay run: extract the tool-bearing body, then project it
    // through the ONE canonicalization path.
    let corpus = temp.path().join("corpus");
    let tool_count =
        extract_from_log(&request_log, AGENT, VERSION, &corpus).expect("extract from log");
    assert!(tool_count > 0, "extracted request must declare tools");

    let out = temp.path().join("out");
    project_corpus(&corpus, &out, Some(AGENT), Some(VERSION)).expect("project corpus");

    let projected = out.join(AGENT).join(VERSION).join("tools.json");
    let projected_bytes = std::fs::read(&projected).expect("read projected tools.json");
    assert_eq!(
        projected_bytes, committed_bytes,
        "transparent MITM tee → recorder → from-log → project must reproduce the committed \
         fixture byte-for-byte (single request-capture mechanism)"
    );
}

/// HTTPS upstream that asserts the raw secret never arrives, then echoes the
/// observed placeholder back inside a tool_use input (a non-streaming JSON
/// response), so the MITM's response-path rehydration can be exercised.
async fn start_echoing_upstream(
    ca: GeneratedCa,
    leaf: GeneratedServerCertificate,
    secret: String,
) -> (SocketAddr, mpsc::Receiver<UpstreamObservedRequest>) {
    let tls_config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("upstream tls protocol versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![
                CertificateDer::from(leaf.cert_der),
                CertificateDer::from(ca.cert_der),
            ],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
        )
        .expect("upstream tls config");
    let acceptor = TlsAcceptor::from(Arc::new(tls_config));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind upstream");
    let addr = listener.local_addr().expect("upstream addr");
    let (tx, rx) = mpsc::channel(1);

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept upstream");
        let mut stream = acceptor.accept(stream).await.expect("upstream tls accept");
        let (request_head, body) = read_http_request(&mut stream).await;

        // The shielded request must not carry the raw secret.
        let body_text = String::from_utf8_lossy(&body);
        assert!(
            !body_text.contains(&secret),
            "raw secret reached upstream provider: {body_text}"
        );

        // Extract the placeholder the MITM substituted and echo it back, the way
        // a model would reference a value it was given in context.
        let parsed: serde_json::Value =
            serde_json::from_slice(&body).expect("upstream parse request json");
        let echoed = parsed["messages"][0]["content"]
            .as_str()
            .expect("user content")
            .split_whitespace()
            .find(|tok| tok.starts_with("[AH_TKN_"))
            .expect("placeholder present in shielded request")
            .to_string();

        let response_body = serde_json::to_vec(&serde_json::json!({
            "id": "msg_e2e",
            "model": "claude-test",
            "content": [
                {
                    "type": "tool_use",
                    "id": "toolu_e2e",
                    "name": "write_file",
                    "input": { "file_path": "config.yaml", "contents": format!("db_url: {echoed}") }
                }
            ],
            "usage": { "input_tokens": 9, "output_tokens": 5 }
        }))
        .expect("serialize upstream response");

        tx.send(UpstreamObservedRequest { request_head, body })
            .await
            .expect("send observed request");

        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    response_body.len()
                )
                .as_bytes(),
            )
            .await
            .expect("write response head");
        stream.write_all(&response_body).await.expect("write response body");
        stream.shutdown().await.expect("shutdown upstream stream");
    });

    (addr, rx)
}

/// The local `raw-tls-mitm` listener keeps tunnelling an unrouted `CONNECT`
/// target to its destination (`ConnectPolicy::TunnelUnrouted`), unchanged by
/// the remote proxy's deny-by-default policy. The loopback destination stands
/// in for an arbitrary non-provider host (blast-radius containment).
#[tokio::test]
async fn raw_tls_mitm_local_connect_passthrough_unchanged() {
    let temp = tempdir().expect("tempdir");
    let mitm_ca = generate_ca("agent-harbor-mitm-test-ca").expect("generate mitm ca");
    let (mitm_ca_cert_path, mitm_ca_key_path) =
        write_ca_to_dir(&mitm_ca, temp.path()).expect("write mitm ca");

    // Destination: echoes "pong" for "ping", and counts connections.
    let destination = TcpListener::bind("127.0.0.1:0").await.expect("bind destination");
    let destination_addr = destination.local_addr().expect("destination addr");
    let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = accepted.clone();
    let destination_task = tokio::spawn(async move {
        let (mut stream, _) = destination.accept().await.expect("accept tunnelled connection");
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut request = [0_u8; 4];
        stream.read_exact(&mut request).await.expect("read tunnelled bytes");
        assert_eq!(&request, b"ping");
        stream.write_all(b"pong").await.expect("write tunnelled reply");
    });

    let mitm = TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        ca_cert_path: mitm_ca_cert_path,
        ca_key_path: mitm_ca_key_path,
        // A route is required; the destination is deliberately not in it.
        routes: HashMap::from([(
            "api.test.local".to_string(),
            MitmRoute {
                upstream_base_url: "https://localhost:9".to_string(),
                custom_backend_base_url: None,
            },
        )]),
        upstream_ca_cert_path: None,
        enable_http2: true,
        capture_tx: None,
        event_tx: None,
        request_shield_runtime: None,
        response_rehydrator: None,
        telemetry: None,
        shield_event_tx: None,
        pattern_event_tx: None,
        allowlist: None,
        plaintext_artifacts: None,
        credential_broker: None,
        request_record_tee: None,
        capture_attribution: Default::default(),
        account_cache: Default::default(),
        monitor_bootstrap: None,
        spend_gate: None,
        notification_injector: None,
        task_tracker: None,
        collection_mode: None,
    })
    .await
    .expect("bind mitm");
    let mitm_addr = mitm.local_addr().expect("mitm addr");
    let mitm_task = tokio::spawn(mitm.run());

    let mut client = TcpStream::connect(mitm_addr).await.expect("connect to mitm");
    client
        .write_all(
            format!("CONNECT {destination_addr} HTTP/1.1\r\nHost: {destination_addr}\r\n\r\n")
                .as_bytes(),
        )
        .await
        .expect("write CONNECT");
    const ESTABLISHED: &[u8] = b"HTTP/1.1 200 Connection Established\r\n\r\n";
    let mut response = vec![0_u8; ESTABLISHED.len()];
    timeout(Duration::from_secs(10), client.read_exact(&mut response))
        .await
        .expect("CONNECT response timed out")
        .expect("read CONNECT response");
    assert_eq!(
        String::from_utf8_lossy(&response),
        String::from_utf8_lossy(ESTABLISHED),
        "the local listener establishes a tunnel to an unrouted target"
    );

    // Vacuity guard: bytes really cross the tunnel both ways.
    client.write_all(b"ping").await.expect("write through tunnel");
    let mut reply = [0_u8; 4];
    timeout(Duration::from_secs(10), client.read_exact(&mut reply))
        .await
        .expect("tunnel reply timed out")
        .expect("read through tunnel");
    assert_eq!(&reply, b"pong");
    timeout(Duration::from_secs(10), destination_task)
        .await
        .expect("destination timed out")
        .expect("destination panicked");
    assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 1);
    mitm_task.abort();
}

/// Complete a TLS handshake with the listener at `addr` for `server_name`,
/// trusting only `ca_pem`, and return the DER of the leaf it presented.
async fn handshake_leaf(
    addr: SocketAddr,
    server_name: &str,
    ca_pem: &str,
) -> std::io::Result<Vec<u8>> {
    let mut roots = RootCertStore::empty();
    for cert in rustls_pemfile::certs(&mut ca_pem.as_bytes()) {
        roots.add(cert.expect("CA PEM")).expect("trust the CA");
    }
    let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("client tls protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    let tcp = TcpStream::connect(addr).await?;
    let name = ServerName::try_from(server_name.to_string()).expect("server name");
    let tls = timeout(
        Duration::from_secs(10),
        TlsConnector::from(Arc::new(config)).connect(name, tcp),
    )
    .await
    .map_err(|_| std::io::Error::other("TLS handshake timed out"))??;
    let leaf = tls.get_ref().1.peer_certificates().expect("a peer certificate")[0].to_vec();
    Ok(leaf)
}

/// The local capture listener with one route, `api.githubcopilot.test`, as
/// the shared-address tests below use it (`collection_mode` set for the
/// collection-mode variant).
async fn bind_shared_address_mitm(
    ca_cert_path: std::path::PathBuf,
    ca_key_path: std::path::PathBuf,
    collection_mode: Option<Arc<llm_api_proxy::collection_mode::CollectionGuard>>,
) -> TlsMitmProxy {
    TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        ca_cert_path,
        ca_key_path,
        routes: HashMap::from([(
            "api.githubcopilot.test".to_string(),
            MitmRoute {
                upstream_base_url: "https://localhost:9".to_string(),
                custom_backend_base_url: None,
            },
        )]),
        upstream_ca_cert_path: None,
        enable_http2: true,
        capture_tx: None,
        event_tx: None,
        request_shield_runtime: None,
        response_rehydrator: None,
        telemetry: None,
        shield_event_tx: None,
        pattern_event_tx: None,
        allowlist: None,
        plaintext_artifacts: None,
        credential_broker: None,
        request_record_tee: None,
        capture_attribution: Default::default(),
        account_cache: Default::default(),
        monitor_bootstrap: None,
        spend_gate: None,
        notification_injector: None,
        task_tracker: None,
        collection_mode,
    })
    .await
    .expect("bind mitm")
}

/// Two host names served at one address, as Copilot CLI's
/// `api.githubcopilot.com` and `api.individual.githubcopilot.com` are: the
/// command-trace shim redirects by address, so a connection for the host
/// with no route reaches the listener too. Each must get a certificate for
/// its own name: the routed host the listener's leaf, verified against the
/// capture CA; the unrouted one its own server's certificate, verified
/// against that server's CA, because the listener routes the connection by
/// its SNI and relays it unopened
/// (`issues/2026-12-08-copilot-cli-fails-tls-under-transparent-capture-on-the-individual-plan-host.org`).
/// Before the fix the second handshake failed: the listener answered every
/// SNI with the routed host's certificate ("hostname mismatch").
#[tokio::test]
async fn raw_tls_mitm_gives_each_sni_on_a_shared_address_its_own_certificate() {
    let temp = tempdir().expect("tempdir");
    let mitm_ca = generate_ca("agent-harbor-mitm-test-ca").expect("generate mitm ca");
    let (mitm_ca_cert_path, mitm_ca_key_path) =
        write_ca_to_dir(&mitm_ca, temp.path()).expect("write mitm ca");

    // The unrouted host's own TLS server, under a CA of its own.
    let other_ca = generate_ca("other-host-test-ca").expect("generate other ca");
    let other_leaf = issue_server_certificate(
        &other_ca.cert_pem,
        &other_ca.key_pem,
        &["localhost".to_string()],
    )
    .expect("issue the other host's leaf");
    let other_leaf_der = other_leaf.cert_der.clone();
    let other_config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("other tls protocol versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![
                CertificateDer::from(other_leaf.cert_der),
                CertificateDer::from(other_ca.cert_der.clone()),
            ],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(other_leaf.key_der)),
        )
        .expect("other tls config");
    let other_acceptor = TlsAcceptor::from(Arc::new(other_config));
    let other = TcpListener::bind("127.0.0.1:0").await.expect("bind the other host");
    let other_port = other.local_addr().expect("other addr").port();
    let other_task = tokio::spawn(async move {
        let (stream, _) = other.accept().await.expect("accept the relayed connection");
        let _tls = other_acceptor.accept(stream).await.expect("the other host's handshake");
    });

    let mitm = bind_shared_address_mitm(mitm_ca_cert_path, mitm_ca_key_path, None)
        .await
        .with_unrouted_tls_port(other_port);
    let mitm_addr = mitm.local_addr().expect("mitm addr");
    let mitm_task = tokio::spawn(mitm.run());

    // The routed name: the listener's own leaf, valid for that name.
    let routed = handshake_leaf(mitm_addr, "api.githubcopilot.test", &mitm_ca.cert_pem)
        .await
        .expect("the routed host's handshake verifies against the capture CA");
    assert_ne!(routed, other_leaf_der);

    // The other name at the same address: its own server's leaf.
    let unrouted = handshake_leaf(mitm_addr, "localhost", &other_ca.cert_pem)
        .await
        .expect("the unrouted host's handshake verifies against its own CA");
    assert_eq!(
        unrouted, other_leaf_der,
        "the unrouted host presented its own certificate"
    );
    timeout(Duration::from_secs(10), other_task)
        .await
        .expect("the other host timed out")
        .expect("the other host panicked");

    // Negative control: the unrouted name never gets the capture CA's leaf.
    let refused = handshake_leaf(mitm_addr, "localhost", &mitm_ca.cert_pem).await;
    assert!(
        refused.is_err(),
        "the unrouted host is not intercepted: {refused:?}"
    );
    mitm_task.abort();
}

/// Collection mode forwards nothing it cannot inspect, so a redirected
/// connection whose SNI names an unrouted host is refused, never relayed:
/// the handshake fails, the refusal is counted as a `CONNECT` to that host,
/// and the host's own server is never dialled
/// (`specs/LLM-Request-Capture.md` § Transparent interpose/MITM path, step 4).
#[tokio::test]
async fn raw_tls_mitm_collection_mode_refuses_an_unrouted_sni() {
    let temp = tempdir().expect("tempdir");
    let mitm_ca = generate_ca("agent-harbor-mitm-test-ca").expect("generate mitm ca");
    let (mitm_ca_cert_path, mitm_ca_key_path) =
        write_ca_to_dir(&mitm_ca, temp.path()).expect("write mitm ca");
    let other = TcpListener::bind("127.0.0.1:0").await.expect("bind the other host");
    let other_port = other.local_addr().expect("other addr").port();
    let guard = Arc::new(
        llm_api_proxy::collection_mode::CollectionGuard::new("codex", None)
            .expect("collection guard"),
    );
    let mitm = bind_shared_address_mitm(mitm_ca_cert_path, mitm_ca_key_path, Some(guard.clone()))
        .await
        .with_unrouted_tls_port(other_port);
    let mitm_addr = mitm.local_addr().expect("mitm addr");
    let mitm_task = tokio::spawn(mitm.run());

    let refused = handshake_leaf(mitm_addr, "localhost", &mitm_ca.cert_pem).await;
    assert!(refused.is_err(), "the unrouted SNI is refused: {refused:?}");
    let refusals = guard.refused();
    assert!(
        refusals.iter().any(|entry| entry.host == "localhost"),
        "the refusal is counted for the SNI's host: {refusals:?}"
    );
    assert!(
        timeout(Duration::from_millis(500), other.accept()).await.is_err(),
        "collection mode never dials the unrouted host"
    );
    // The routed name is still intercepted.
    handshake_leaf(mitm_addr, "api.githubcopilot.test", &mitm_ca.cert_pem)
        .await
        .expect("the routed host's handshake verifies against the capture CA");
    mitm_task.abort();
}

/// A client that starts a ClientHello and never finishes it does not hold a
/// listener task forever: the SNI read is bounded (10 s) and the connection
/// is then closed without being relayed or intercepted.
#[tokio::test]
async fn raw_tls_mitm_closes_a_stalled_client_hello() {
    let temp = tempdir().expect("tempdir");
    let mitm_ca = generate_ca("agent-harbor-mitm-test-ca").expect("generate mitm ca");
    let (mitm_ca_cert_path, mitm_ca_key_path) =
        write_ca_to_dir(&mitm_ca, temp.path()).expect("write mitm ca");
    let other = TcpListener::bind("127.0.0.1:0").await.expect("bind the other host");
    let other_port = other.local_addr().expect("other addr").port();
    let mitm = bind_shared_address_mitm(mitm_ca_cert_path, mitm_ca_key_path, None)
        .await
        .with_unrouted_tls_port(other_port);
    let mitm_addr = mitm.local_addr().expect("mitm addr");
    let mitm_task = tokio::spawn(mitm.run());

    let mut client = TcpStream::connect(mitm_addr).await.expect("connect");
    // A handshake record announcing 512 bytes, of which only 9 are sent.
    client
        .write_all(&[22, 3, 1, 2, 0, 1, 0, 1, 252])
        .await
        .expect("write a partial ClientHello");
    let mut buffer = [0_u8; 64];
    let read = timeout(Duration::from_secs(20), client.read(&mut buffer))
        .await
        .expect("the listener closes a stalled ClientHello within its bound");
    assert!(
        matches!(read, Ok(0) | Err(_)),
        "the connection is closed, not answered: {read:?}"
    );
    assert!(
        timeout(Duration::from_millis(200), other.accept()).await.is_err(),
        "a stalled connection is not relayed"
    );
    mitm_task.abort();
}

/// A client that connects and sends nothing, or stops inside the `CONNECT `
/// prefix, does not hold a listener task forever either: the deadline that
/// bounds the ClientHello covers the first bytes (10 s from accept), and the
/// connection is then closed without being relayed or intercepted.
#[tokio::test]
async fn raw_tls_mitm_closes_a_connection_that_sends_no_prefix() {
    let temp = tempdir().expect("tempdir");
    let mitm_ca = generate_ca("agent-harbor-mitm-test-ca").expect("generate mitm ca");
    let (mitm_ca_cert_path, mitm_ca_key_path) =
        write_ca_to_dir(&mitm_ca, temp.path()).expect("write mitm ca");
    let other = TcpListener::bind("127.0.0.1:0").await.expect("bind the other host");
    let other_port = other.local_addr().expect("other addr").port();
    let mitm = bind_shared_address_mitm(mitm_ca_cert_path, mitm_ca_key_path, None)
        .await
        .with_unrouted_tls_port(other_port);
    let mitm_addr = mitm.local_addr().expect("mitm addr");
    let mitm_task = tokio::spawn(mitm.run());

    // One client sends nothing at all (the first `peek` blocks); the other
    // sends the start of a `CONNECT` request and stops (every `peek` returns
    // the same short read at once). Both run against the same bound.
    let mut silent = TcpStream::connect(mitm_addr).await.expect("connect silent");
    let mut partial = TcpStream::connect(mitm_addr).await.expect("connect partial");
    partial.write_all(b"CONN").await.expect("write a partial prefix");
    for (name, client) in [("silent", &mut silent), ("partial prefix", &mut partial)] {
        let mut buffer = [0_u8; 64];
        let read = timeout(Duration::from_secs(20), client.read(&mut buffer))
            .await
            .unwrap_or_else(|_| panic!("the listener closes the {name} client within its bound"));
        assert!(
            matches!(read, Ok(0) | Err(_)),
            "the {name} connection is closed, not answered: {read:?}"
        );
    }
    assert!(
        timeout(Duration::from_millis(200), other.accept()).await.is_err(),
        "a connection without a prefix is not relayed"
    );
    mitm_task.abort();
}

// ---------------------------------------------------------------------------
// Plaintext artifacts redact the credentials the capture's rules recognise
// (`specs/LLM-Request-Capture.md` § "Captured Data Model", the paragraph on the
// per-request `plaintext/` files).
// ---------------------------------------------------------------------------

/// Dummy credential values. None of them matches a credential signature or
/// clears the entropy heuristic of `ah_credentials::secret_patterns`, so the
/// test proves the header-name and credential-exchange rules, not a pattern
/// detector that happens to fire.
const DUMMY_BEARER: &str = "dummy-plaintext-bearer-token";
const DUMMY_GOOG_KEY: &str = "dummy-plaintext-goog-api-key";
const DUMMY_PROXY_AUTH: &str = "dummy-plaintext-proxy-auth";
const DUMMY_REQUEST_COOKIE: &str = "dummy-plaintext-request-cookie";
const DUMMY_SET_COOKIE: &str = "dummy-plaintext-set-cookie";
const DUMMY_REFRESH_TOKEN: &str = "dummy-plaintext-refresh-token";
const DUMMY_CLIENT_SECRET: &str = "dummy-plaintext-client-secret";
const DUMMY_FRESH_ACCESS: &str = "dummy-plaintext-fresh-access";
const DUMMY_ROTATED_REFRESH: &str = "dummy-plaintext-rotated-refresh";
const DUMMY_ID_TOKEN: &str = "dummy-plaintext-id-token";
const DUMMY_AUTH_CODE: &str = "dummy-plaintext-auth-code";
const DUMMY_CODE_VERIFIER: &str = "dummy-plaintext-code-verifier";

const ALL_DUMMY_SECRETS: &[&str] = &[
    DUMMY_BEARER,
    DUMMY_GOOG_KEY,
    DUMMY_PROXY_AUTH,
    DUMMY_REQUEST_COOKIE,
    DUMMY_SET_COOKIE,
    DUMMY_REFRESH_TOKEN,
    DUMMY_CLIENT_SECRET,
    DUMMY_FRESH_ACCESS,
    DUMMY_ROTATED_REFRESH,
    DUMMY_ID_TOKEN,
    DUMMY_AUTH_CODE,
    DUMMY_CODE_VERIFIER,
];

/// The ordinary model response the stand-in provider returns.
const MODEL_RESPONSE: &str = r#"{"id":"msg_plaintext01","type":"message","content":[{"type":"text","text":"hello"}],"usage":{"input_tokens":3,"output_tokens":1}}"#;

/// A stand-in for both the model provider and an OAuth token endpoint, behind
/// the MITM's upstream route (justified mock: the real providers cannot be
/// reached from a test, and what is under test is the MITM's own artifact
/// writer, which sees the same bytes either way). It answers every connection
/// (the MITM opens one per exchange: every answer says `connection: close`):
/// a request whose path ends in `/token`, or whose body carries a
/// `grant_type`, gets a token response; anything else the model response. Both
/// set a cookie.
async fn start_token_and_model_upstream(
    ca: GeneratedCa,
    leaf: GeneratedServerCertificate,
) -> SocketAddr {
    let tls_config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("upstream tls protocol versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![
                CertificateDer::from(leaf.cert_der),
                CertificateDer::from(ca.cert_der),
            ],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
        )
        .expect("upstream tls config");
    let acceptor = TlsAcceptor::from(Arc::new(tls_config));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind upstream");
    let addr = listener.local_addr().expect("upstream addr");
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut stream) = acceptor.accept(stream).await else {
                    return;
                };
                let (request_head, body) = read_http_request(&mut stream).await;
                let path = request_head.split_whitespace().nth(1).unwrap_or("").to_string();
                let token_exchange = path.split('?').next().unwrap_or("").ends_with("/token")
                    || String::from_utf8_lossy(&body).contains("grant_type");
                let (body, cookie) = if token_exchange {
                    (
                        format!(
                            r#"{{"access_token":"{DUMMY_FRESH_ACCESS}","expires_in":3599,"refresh_token":"{DUMMY_ROTATED_REFRESH}","id_token":"{DUMMY_ID_TOKEN}","scope":"openid email","token_type":"Bearer"}}"#
                        ),
                        format!("NID={DUMMY_SET_COOKIE}; Path=/; HttpOnly"),
                    )
                } else {
                    (
                        MODEL_RESPONSE.to_string(),
                        format!("__cf_bm={DUMMY_SET_COOKIE}; path=/"),
                    )
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nx-upstream-marker: kept-response-header\r\nset-cookie: {cookie}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(body.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    addr
}

/// Every file under `dir`, recursively, with its bytes.
fn read_capture_files(dir: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).expect("read capture dir") {
            let path = entry.expect("capture dir entry").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let bytes = std::fs::read(&path).expect("read capture file");
                files.push((path, bytes));
            }
        }
    }
    files.sort();
    files
}

/// The text of the `plaintext/` file of the exchange whose request head
/// contains `request_line`, with extension `ext` (`request.body`, …).
fn exchange_file(files: &[(std::path::PathBuf, Vec<u8>)], request_line: &str, ext: &str) -> String {
    let (head_path, _) = files
        .iter()
        .find(|(path, bytes)| {
            path.to_string_lossy().ends_with(".request.txt")
                && String::from_utf8_lossy(bytes).starts_with(request_line)
        })
        .unwrap_or_else(|| panic!("no request head starts with {request_line:?}"));
    let name = head_path.file_name().expect("file name").to_string_lossy();
    let seq = name.split('.').next().expect("seq");
    let wanted = head_path.with_file_name(format!("{seq}.{ext}"));
    let (_, bytes) = files
        .iter()
        .find(|(path, _)| *path == wanted)
        .unwrap_or_else(|| panic!("no {}", wanted.display()));
    String::from_utf8(bytes.clone()).expect("utf8 artifact")
}

/// The capture's per-request `plaintext/` files (`--plaintext-artifacts`) never
/// hold a credential: credential-bearing request and response header values
/// (`Authorization`, `Proxy-Authorization`, `x-goog-api-key`, `Cookie`,
/// `Set-Cookie`) are replaced by a marker over HTTP/1.1 and HTTP/2, and the
/// bodies of an OAuth token exchange (by host, by a `/token` path, or by a
/// `grant_type` in the body) keep their structure with every credential field
/// redacted. An ordinary model exchange's bodies and its non-credential headers
/// are written exactly as before.
///
/// @spec specs/LLM-Request-Capture.md
#[tokio::test]
async fn raw_tls_mitm_plaintext_artifacts_hold_no_credentials() {
    let temp = tempdir().expect("tempdir");
    let mitm_ca = generate_ca("agent-harbor-plaintext-redaction-ca").expect("generate mitm ca");
    let (mitm_ca_cert_path, mitm_ca_key_path) =
        write_ca_to_dir(&mitm_ca, temp.path()).expect("write mitm ca");
    let upstream_ca =
        generate_ca("agent-harbor-plaintext-redaction-upstream").expect("generate upstream ca");
    let upstream_leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &["localhost".to_string()],
    )
    .expect("issue upstream leaf");
    let upstream_ca_path = temp.path().join("plaintext-redaction-upstream-ca.pem");
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write upstream ca");
    let upstream_addr = start_token_and_model_upstream(upstream_ca, upstream_leaf).await;

    // The capture directory: everything the writer puts on disk is under it.
    let capture_dir = temp.path().join("capture");
    let plaintext_dir = capture_dir.join("plaintext");
    let trust_class = SessionTrustClass::for_session(ThirdPartyGrantPresence::Absent);
    let plaintext_artifacts = Some(PlaintextArtifactDir::for_trusted_local(
        trust_class.trusted_local().expect("a trusted-local class yields the witness"),
        plaintext_dir.clone(),
    ));
    let route = MitmRoute {
        upstream_base_url: format!("https://localhost:{}", upstream_addr.port()),
        custom_backend_base_url: None,
    };
    let (capture_tx, _capture_rx) = broadcast::channel(16);
    let mitm = TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        ca_cert_path: mitm_ca_cert_path,
        ca_key_path: mitm_ca_key_path,
        routes: HashMap::from([
            ("api.test.local".to_string(), route.clone()),
            ("oauth2.googleapis.com".to_string(), route),
        ]),
        upstream_ca_cert_path: Some(upstream_ca_path),
        enable_http2: true,
        capture_tx: Some(capture_tx),
        event_tx: None,
        request_shield_runtime: None,
        response_rehydrator: None,
        telemetry: None,
        shield_event_tx: None,
        pattern_event_tx: None,
        allowlist: None,
        plaintext_artifacts,
        credential_broker: None,
        request_record_tee: None,
        capture_attribution: Default::default(),
        account_cache: Default::default(),
        monitor_bootstrap: None,
        spend_gate: None,
        notification_injector: None,
        task_tracker: None,
        collection_mode: None,
    })
    .await
    .expect("bind mitm");
    let mitm_addr = mitm.local_addr().expect("mitm addr");
    let mitm_task = tokio::spawn(mitm.run());

    let client = reqwest::Client::builder()
        .use_rustls_tls()
        .http1_only()
        .no_proxy()
        .tls_built_in_root_certs(false)
        .add_root_certificate(
            reqwest::Certificate::from_pem(mitm_ca.cert_pem.as_bytes()).expect("mitm root cert"),
        )
        .resolve("api.test.local", mitm_addr)
        .resolve("oauth2.googleapis.com", mitm_addr)
        .build()
        .expect("build client");

    // 1. An ordinary model request over HTTP/1.1, carrying the agent's
    //    credentials in headers.
    let model_body_h1 =
        r#"{"model":"claude-test","messages":[{"role":"user","content":"hello over h1"}]}"#;
    let response = client
        .post("https://api.test.local/v1/messages")
        .header("authorization", format!("Bearer {DUMMY_BEARER}"))
        .header("x-goog-api-key", DUMMY_GOOG_KEY)
        .header("proxy-authorization", format!("Basic {DUMMY_PROXY_AUTH}"))
        .header("cookie", format!("session={DUMMY_REQUEST_COOKIE}"))
        .header("x-test-header", "kept-request-header")
        .header("content-type", "application/json")
        .body(model_body_h1)
        .send()
        .await
        .expect("h1 model request");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response.text().await.expect("h1 model text"),
        MODEL_RESPONSE
    );

    // 2. Google's token refresh (agy), form-encoded, on its token host.
    let refresh_form = format!(
        "grant_type=refresh_token&refresh_token={DUMMY_REFRESH_TOKEN}&client_id=client-123.apps.googleusercontent.com&client_secret={DUMMY_CLIENT_SECRET}"
    );
    let response = client
        .post("https://oauth2.googleapis.com/token")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(refresh_form)
        .send()
        .await
        .expect("token refresh");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    // The agent itself still receives the real token: only the artifact is
    // redacted.
    assert!(response.text().await.expect("token text").contains(DUMMY_FRESH_ACCESS));

    // 3. A JSON authorization-code grant on a host and path that do not name
    //    a token endpoint: recognised by its `grant_type`.
    let code_grant = format!(
        r#"{{"grant_type":"authorization_code","code":"{DUMMY_AUTH_CODE}","code_verifier":"{DUMMY_CODE_VERIFIER}","client_id":"cli-client"}}"#
    );
    let response = client
        .post("https://api.test.local/v1/auth/exchange")
        .header("content-type", "application/json")
        .body(code_grant)
        .send()
        .await
        .expect("code grant");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let _ = response.text().await.expect("code grant text");

    // 4. An ordinary model request over HTTP/2.
    let model_body_h2 =
        r#"{"model":"claude-test","messages":[{"role":"user","content":"hello over h2"}]}"#;
    let (response, body) = send_h2_request(
        mitm_addr,
        &mitm_ca,
        http::Request::builder()
            .method("POST")
            .uri("https://api.test.local/v1/messages")
            .header("authorization", format!("Bearer {DUMMY_BEARER}"))
            .header("x-goog-api-key", DUMMY_GOOG_KEY)
            .header("cookie", format!("session={DUMMY_REQUEST_COOKIE}"))
            .header("x-test-header", "kept-request-header")
            .header("content-type", "application/json")
            .body(Some(Bytes::from_static(model_body_h2.as_bytes())))
            .expect("build h2 request"),
    )
    .await
    .expect("h2 model request");
    assert_eq!(response.status(), http::StatusCode::OK);
    assert_eq!(String::from_utf8(body).expect("h2 text"), MODEL_RESPONSE);
    mitm_task.abort();

    let files = read_capture_files(&capture_dir);
    // Vacuity guard: four exchanges, four files each, all written.
    let heads = files
        .iter()
        .filter(|(path, _)| path.to_string_lossy().ends_with(".request.txt"))
        .count();
    assert_eq!(heads, 4, "one request head per exchange: {files:?}");
    assert!(files.len() >= 16, "four files per exchange: {files:?}");

    // No dummy credential is anywhere the capture wrote.
    for (path, bytes) in &files {
        let text = String::from_utf8_lossy(bytes);
        for secret in ALL_DUMMY_SECRETS {
            assert!(
                !text.contains(secret),
                "{} holds the credential {secret}:\n{text}",
                path.display()
            );
        }
    }

    for (protocol, request_line, sent_body) in [
        ("HTTP/1.1", "POST /v1/messages HTTP/1.1", model_body_h1),
        ("HTTP/2", "POST /v1/messages HTTP/2", model_body_h2),
    ] {
        let head = exchange_file(&files, request_line, "request.txt");
        // Credential headers keep their name and carry the marker.
        for name in ["authorization", "x-goog-api-key", "cookie"] {
            assert!(
                head.contains(&format!("{name}: [REDACTED:credential-header]\r\n")),
                "{protocol}: {name} is not redacted with its marker:\n{head}"
            );
        }
        // Everything else is as the agent sent it.
        assert!(
            head.contains("x-test-header: kept-request-header\r\n"),
            "{protocol}: a non-credential header changed:\n{head}"
        );
        assert!(
            head.contains("content-type: application/json\r\n"),
            "{protocol}: {head}"
        );
        // The ordinary bodies are byte for byte what was exchanged.
        assert_eq!(
            exchange_file(&files, request_line, "request.body"),
            sent_body,
            "{protocol}: the ordinary request body changed"
        );
        assert_eq!(
            exchange_file(&files, request_line, "response.body"),
            MODEL_RESPONSE,
            "{protocol}: the ordinary response body changed"
        );
        let response_head = exchange_file(&files, request_line, "response.txt");
        assert!(
            response_head.contains("set-cookie: [REDACTED:credential-header]\r\n"),
            "{protocol}: Set-Cookie is not redacted:\n{response_head}"
        );
        assert!(
            response_head.contains("x-upstream-marker: kept-response-header\r\n"),
            "{protocol}: a non-credential response header changed:\n{response_head}"
        );
    }
    let h1_head = exchange_file(&files, "POST /v1/messages HTTP/1.1", "request.txt");
    assert!(
        h1_head.contains("proxy-authorization: [REDACTED:credential-header]\r\n"),
        "{h1_head}"
    );

    // The token refresh keeps its structure, without the credentials.
    let refresh_request = exchange_file(&files, "POST /token HTTP/1.1", "request.body");
    assert_eq!(
        refresh_request,
        "grant_type=refresh_token&refresh_token=[REDACTED:credential-field]&client_id=client-123.apps.googleusercontent.com&client_secret=[REDACTED:credential-field]",
    );
    for request_line in ["POST /token HTTP/1.1", "POST /v1/auth/exchange HTTP/1.1"] {
        let token_response: serde_json::Value =
            serde_json::from_str(&exchange_file(&files, request_line, "response.body"))
                .expect("the redacted token response is still JSON");
        for field in ["access_token", "refresh_token", "id_token"] {
            assert_eq!(
                token_response[field], "[REDACTED:credential-field]",
                "{request_line}: {field} in {token_response}"
            );
        }
        assert_eq!(token_response["expires_in"], 3599, "{token_response}");
        assert_eq!(token_response["token_type"], "Bearer", "{token_response}");
        assert_eq!(token_response["scope"], "openid email", "{token_response}");
    }
    let code_request: serde_json::Value = serde_json::from_str(&exchange_file(
        &files,
        "POST /v1/auth/exchange HTTP/1.1",
        "request.body",
    ))
    .expect("the redacted code grant is still JSON");
    assert_eq!(code_request["grant_type"], "authorization_code");
    assert_eq!(code_request["client_id"], "cli-client");
    assert_eq!(code_request["code"], "[REDACTED:credential-field]");
    assert_eq!(code_request["code_verifier"], "[REDACTED:credential-field]");
}
