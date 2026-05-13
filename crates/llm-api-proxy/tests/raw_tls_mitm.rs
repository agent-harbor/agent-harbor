// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Focused integration coverage for the AH-owned raw TLS MITM listener.

use std::{collections::HashMap, net::SocketAddr, sync::Arc};

use llm_api_proxy::{
    mitm::{
        GeneratedCa, GeneratedServerCertificate, MitmRoute, TlsMitmConfig, TlsMitmProxy,
        generate_ca, issue_server_certificate, write_ca_to_dir,
    },
    notification_socket::ExpectedEventRequest,
};
use tempfile::tempdir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::{broadcast, mpsc},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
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
            },
        )]),
        upstream_ca_cert_path: Some(upstream_ca_path),
        capture_tx: Some(capture_tx),
        event_tx: Some(event_tx),
    })
    .await
    .expect("bind mitm");
    let mitm_addr = mitm.local_addr().expect("mitm addr");
    let mitm_task = tokio::spawn(mitm.run());

    let client = reqwest::Client::builder()
        .use_rustls_tls()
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
            assert_eq!(data.session_id_str().expect("session id"), "api.test.local");
            assert_eq!(data.model_str().expect("model"), "test-model");
            assert_eq!(data.message_count, 1);
            assert!(data.response_summary_str().expect("summary").contains("\"ok\":true"));
        }
        other => panic!("expected LlmApiCall event, got {other:?}"),
    }

    mitm_task.abort();
}

async fn start_upstream_https(
    ca: GeneratedCa,
    leaf: GeneratedServerCertificate,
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
        let body = br#"{"ok":true,"source":"upstream"}"#;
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
