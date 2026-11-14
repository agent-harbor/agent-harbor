// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A local capture holds its session's request and serves the context
//! breakdown on its owner-only channel
//! (`just test-rust-package llm-api-proxy context_breakdown_local_capture`;
//! `specs/LLM-Request-Capture.md` LRC-AREQ4, "Where it is computed, and what
//! is held" and "Carrier and authorization"; milestone M4).
//!
//! The real raw TLS MITM listener (`TlsMitmProxy`, as the capture wrapper runs
//! it) with the real [`ContextHolder`] installed (`with_context_holder`), the
//! real channel (`ah_context_channel`, served by
//! `llm_api_proxy::context_breakdown::local`) and a real HTTPS client sending a
//! Claude Code request through it. The one stand-in is the provider: a
//! loopback HTTPS server answering one Anthropic Messages response with
//! `usage`, since no provider may be called; everything else, including the
//! classification of the request as a main request, the usage read off the
//! response, the held body and the counting, runs for real.
//!
//! Each test writes its full transcript to its own log file and prints the path
//! only on failure.

use std::collections::HashMap;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use llm_api_proxy::context_breakdown::{ContextHolder, local};
use llm_api_proxy::mitm::{
    GeneratedCa, GeneratedServerCertificate, MitmRoute, TlsMitmConfig, TlsMitmProxy, generate_ca,
    issue_server_certificate, write_ca_to_dir,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("llm-api-proxy-context-local-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    // Test code may print its log's path when the test panics (Logging Guidelines).
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// The provider's one answer: an Anthropic Messages response with `usage`
/// (3 uncached + 21,054 cached input tokens, 287 output) and a `request-id`.
async fn start_provider(ca: GeneratedCa, leaf: GeneratedServerCertificate) -> SocketAddr {
    let tls = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![
                CertificateDer::from(leaf.cert_der),
                CertificateDer::from(ca.cert_der),
            ],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
        )
        .expect("tls config");
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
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
                // Read the request (head and body) to its end.
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 8192];
                let (head_end, content_length) = loop {
                    let n = stream.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buffer.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buffer[..end]).to_ascii_lowercase();
                        let length = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        break (end + 4, length);
                    }
                };
                while buffer.len() < head_end + content_length {
                    let n = stream.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..n]);
                }
                let body = serde_json::json!({
                    "id": "msg_local_1", "type": "message", "role": "assistant", "model": "claude-sonnet-4-5",
                    "content": [{"type": "text", "text": "done"}], "stop_reason": "end_turn",
                    "usage": {"input_tokens": 3, "cache_creation_input_tokens": 0,
                              "cache_read_input_tokens": 21054, "output_tokens": 287}
                })
                .to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nrequest-id: req_local_capture_1\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    addr
}

fn captured_request() -> serde_json::Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
        "../ah-llm-cost/tests/fixtures/context-requests/claude-code-2.1.312-sdk-tools-turn4.json",
    );
    let mut request: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("the captured request"))
            .expect("JSON");
    // Not streamed: the stand-in provider answers one JSON body.
    request["stream"] = serde_json::Value::Bool(false);
    request
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn context_breakdown_local_capture_holds_the_request_and_answers_on_its_channel() {
    let mut log = TestLog::new("context_breakdown_local_capture");
    let temp = tempfile::tempdir().expect("tempdir");
    let mitm_ca = generate_ca("agent-harbor-mitm-test-ca").expect("mitm ca");
    let (cert_path, key_path) = write_ca_to_dir(&mitm_ca, temp.path()).expect("write ca");
    let upstream_ca = generate_ca("agent-harbor-upstream-test-ca").expect("upstream ca");
    let leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &["localhost".to_string()],
    )
    .expect("leaf");
    let upstream_ca_path = temp.path().join("upstream-ca.pem");
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write");
    let provider = start_provider(upstream_ca, leaf).await;

    let holder = Arc::new(ContextHolder::new());
    let (event_tx, _event_rx) = tokio::sync::broadcast::channel(16);
    let mitm = TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        ca_cert_path: cert_path,
        ca_key_path: key_path,
        routes: HashMap::from([(
            "api.anthropic.com".to_string(),
            MitmRoute {
                upstream_base_url: format!("https://localhost:{}", provider.port()),
                custom_backend_base_url: None,
            },
        )]),
        upstream_ca_cert_path: Some(upstream_ca_path),
        enable_http2: false,
        capture_tx: None,
        event_tx: Some(event_tx),
        request_shield_runtime: None,
        response_rehydrator: None,
        telemetry: None,
        shield_event_tx: None,
        pattern_event_tx: None,
        spend_gate: None,
        allowlist: None,
        plaintext_artifacts: None,
        credential_broker: None,
        request_record_tee: None,
        capture_attribution: Default::default(),
        account_cache: Default::default(),
        monitor_bootstrap: None,
        notification_injector: None,
        task_tracker: None,
        collection_mode: None,
    })
    .await
    .expect("bind the MITM")
    .with_context_holder(Arc::clone(&holder));
    let mitm_addr = mitm.local_addr().expect("addr");
    tokio::spawn(mitm.run());

    // The channel the daemon and the recorder ask on, at the path every party
    // derives from the session id.
    let session = format!("ses-local-capture-{}", uuid::Uuid::new_v4().simple());
    let channel_path = ah_context_channel::socket_path(&session);
    let channel = local::serve(Arc::clone(&holder), &channel_path).expect("serve the channel");
    let ask = |request_id: Option<&str>, refresh: bool| ah_context_channel::LocalAsk {
        ah_session_id: session.clone(),
        request_id: request_id.map(str::to_string),
        refresh,
    };

    // Before any request: nothing held.
    let early = ah_context_channel::ask(&channel_path, &ask(None, false), Duration::from_secs(10))
        .await
        .expect("an answer");
    log.line(format!("before: {early:?}"));
    assert_eq!(
        early.error.as_ref().map(|e| (e.code.as_str(), e.reason.as_deref())),
        Some(("body_unavailable", Some("not_captured")))
    );

    // Claude Code's request goes through the capture.
    let client = reqwest::Client::builder()
        .use_rustls_tls()
        .http1_only()
        // The developer's own capture session exports HTTPS_PROXY; this client
        // must reach the listener directly.
        .no_proxy()
        .tls_built_in_root_certs(false)
        .add_root_certificate(
            reqwest::Certificate::from_pem(mitm_ca.cert_pem.as_bytes()).expect("root"),
        )
        .resolve("api.anthropic.com", mitm_addr)
        .build()
        .expect("client");
    let response = client
        .post("https://api.anthropic.com/v1/messages")
        .header("user-agent", "claude-cli/2.1.312 (external, sdk-cli)")
        .header(
            "anthropic-beta",
            "claude-code-20250219,context-1m-2025-08-07",
        )
        .json(&captured_request())
        .send()
        .await
        .expect("the request through the capture");
    assert_eq!(response.status(), 200);
    let _ = response.bytes().await.expect("the answer");

    // The completed main request is held (its record is delivered after the
    // response is relayed, so allow a moment).
    let mut answer = None;
    for _ in 0..50 {
        let reply =
            ah_context_channel::ask(&channel_path, &ask(None, false), Duration::from_secs(30))
                .await
                .expect("an answer");
        if reply.result.is_some() {
            answer = reply.result;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let answer = answer.expect("the capture held the request and the channel answered");
    log.line(format!("answer: {answer:?}"));
    assert_eq!(answer.request_id, "req_local_capture_1");
    assert_eq!(answer.session_id, session);
    // The request asked for the 1M window by its beta header: the window is the
    // record's own, decided where the request's headers are.
    assert_eq!(
        (answer.window.tokens, answer.window.source.as_str()),
        (1_000_000, "record")
    );
    assert_eq!(answer.prompt.tokens, 21_057);
    assert_eq!(answer.parts.iter().map(|p| p.tokens).sum::<u64>(), 21_057);
    // Claude Code's own extractor ran, by its user agent.
    let a = answer
        .files
        .iter()
        .find(|f| f.path == "/tmp/ctxcap/project/src/a.rs")
        .expect("src/a.rs");
    let ranges: Vec<(u32, u32)> =
        a.ranges.as_ref().expect("ranges").iter().map(|r| (r.start, r.end)).collect();
    assert_eq!(ranges, [(10, 29), (40, 49)]);
    assert!(!serde_json::to_string(&answer).expect("JSON").contains("alpha_28"));

    // A different request id is superseded; the held one answers by name.
    let other = ah_context_channel::ask(
        &channel_path,
        &ask(Some("req_other"), false),
        Duration::from_secs(10),
    )
    .await
    .expect("an answer");
    assert_eq!(
        other.error.as_ref().map(|e| (e.code.as_str(), e.latest_request_id.as_deref())),
        Some(("request_superseded", Some("req_local_capture_1")))
    );
    let named = ah_context_channel::ask(
        &channel_path,
        &ask(Some("req_local_capture_1"), false),
        Duration::from_secs(10),
    )
    .await
    .expect("an answer");
    assert_eq!(
        named.result.as_ref().map(|r| r.computed_at_ms),
        Some(answer.computed_at_ms),
        "from the cache"
    );

    channel.abort();
    let _ = channel.await;
    let _ = std::fs::remove_file(channel_path);
}
