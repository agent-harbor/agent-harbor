// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Spend circuit-breaker on the TLS MITM route (Spend Circuit-Breakers M3,
//! `specs/Spend-Circuit-Breakers.md` §"Boundary 1"): a turn over the cap is
//! refused before any upstream connection, an admitted turn streams to
//! completion, and the spend signals reach the notification socket channel.
//!
//! Mocks, justified: the upstream is a local fake provider over real TLS
//! (`localhost`, a generated CA), because the MITM must complete a real TLS
//! handshake to the origin it forwards to, and the milestone allows a local
//! provider-shaped upstream. The ledger is a real on-disk SQLite database and
//! the gate is the production `SpendGate`. Nothing is mocked in the MITM, the
//! admission check, the settlement or the signal path.

use std::{collections::HashMap, net::SocketAddr, sync::Arc, time::Duration};

use ah_domain_types::spend::{SpendScopeKind, SpendWindowKind};
use ah_llm_cost::{PriceTable, SpendEnforcerPolicy, SpendLimit};
use ah_local_db::{Database, PoolConfig, SpendTurnScopes};
use ah_spend_gate::SpendGate;
use llm_api_proxy::{
    mitm::{
        MitmRoute, TlsMitmConfig, TlsMitmProxy, generate_ca, issue_server_certificate,
        write_ca_to_dir,
    },
    notification_socket::ExpectedEventRequest,
};
use tempfile::tempdir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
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

const ORIGIN: &str = "api.anthropic.com";
const ROLE: &str = "implementer";
const SESSION: &str = "ses-mitm-gate";

/// One Anthropic Messages turn streamed as SSE: 100,000 uncached input tokens
/// and 20,000 output tokens, 400,000 microdollars at `claude-sonnet-5-5`.
const TURN_SSE: &str = "event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_mitm\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5-5\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":100000,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":0,\"output_tokens\":1}}}\n\n\
event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"done\"}}\n\n\
event: content_block_stop\n\
data: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
event: message_delta\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":20000}}\n\n\
event: message_stop\n\
data: {\"type\":\"message_stop\"}\n\n";

/// A local TLS upstream that accepts every connection, records each request
/// head, and answers with [`TURN_SSE`] as one chunked SSE body.
async fn start_upstream(
    leaf_cert_der: Vec<u8>,
    leaf_key_der: Vec<u8>,
    ca_der: Vec<u8>,
) -> (SocketAddr, mpsc::UnboundedReceiver<String>) {
    let tls = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("upstream tls versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![
                CertificateDer::from(leaf_cert_der),
                CertificateDer::from(ca_der),
            ],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key_der)),
        )
        .expect("upstream tls config");
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind upstream");
    let addr = listener.local_addr().expect("upstream addr");
    let (seen_tx, seen_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            let seen_tx = seen_tx.clone();
            tokio::spawn(async move {
                let Ok(mut stream) = acceptor.accept(tcp).await else {
                    return;
                };
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if stream.read(&mut byte).await.unwrap_or(0) == 0 {
                        return;
                    }
                    head.push(byte[0]);
                }
                let head = String::from_utf8_lossy(&head).to_string();
                let _ = seen_tx.send(head.lines().next().unwrap_or_default().to_string());
                let body = TURN_SSE.as_bytes();
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
                    )
                    .await;
                for piece in body.chunks(64) {
                    let _ = stream.write_all(format!("{:x}\r\n", piece.len()).as_bytes()).await;
                    let _ = stream.write_all(piece).await;
                    let _ = stream.write_all(b"\r\n").await;
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                let _ = stream.write_all(b"0\r\n\r\n").await;
                let _ = stream.shutdown().await;
            });
        }
    });
    (addr, seen_rx)
}

/// The MITM listener of one session whose gate caps the role's per-branch spend
/// at `cap`, routing [`ORIGIN`] to `upstream_addr`. Returns its address and the
/// spend-signal channel.
async fn gated_mitm(
    dir: &std::path::Path,
    cap: u64,
    http2: bool,
    upstream_addr: SocketAddr,
    upstream_ca_path: &std::path::Path,
    ca_cert: &std::path::Path,
    ca_key: &std::path::Path,
) -> (SocketAddr, broadcast::Receiver<ExpectedEventRequest>) {
    let database = Database::open_sqlite_path(&dir.join("daemon.sqlite"), &PoolConfig::default())
        .await
        .expect("the spend ledger opens and migrates");
    let gate = SpendGate::new(
        database.pool().clone(),
        Arc::new(PriceTable::builtin().expect("price table")),
        SpendEnforcerPolicy::default(),
        vec![SpendLimit {
            scope_kind: SpendScopeKind::Role,
            scope_id: ROLE.to_string(),
            window: SpendWindowKind::PerBranch,
            usd_microdollars: Some(cap),
            tokens: None,
            soft_warn_percent: 80,
            hard_limit_percent: 100,
        }],
        SpendTurnScopes {
            org_id: "org-mitm-gate".to_string(),
            team_id: None,
            campaign_id: None,
            session_id: SESSION.to_string(),
            role: ROLE.to_string(),
        },
    );

    let (capture_tx, _capture_rx) = broadcast::channel(64);
    let (event_tx, event_rx) = broadcast::channel(64);
    let mitm = TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
        ca_cert_path: ca_cert.to_path_buf(),
        ca_key_path: ca_key.to_path_buf(),
        routes: HashMap::from([(
            ORIGIN.to_string(),
            MitmRoute {
                upstream_base_url: format!("https://localhost:{}", upstream_addr.port()),
                custom_backend_base_url: None,
            },
        )]),
        upstream_ca_cert_path: Some(upstream_ca_path.to_path_buf()),
        enable_http2: http2,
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
        spend_gate: Some(Arc::new(gate)),
        notification_injector: None,
        task_tracker: None,
        collection_mode: None,
    })
    .await
    .expect("bind mitm");
    let mitm_addr = mitm.local_addr().expect("mitm addr");
    tokio::spawn(mitm.run());

    (mitm_addr, event_rx)
}

/// A MITM proxy whose one gate caps the role's per-branch spend at `cap`.
async fn mitm_with_gate(
    dir: &std::path::Path,
    cap: u64,
    http2: bool,
) -> (
    SocketAddr,
    reqwest::Client,
    mpsc::UnboundedReceiver<String>,
    broadcast::Receiver<ExpectedEventRequest>,
) {
    let mitm_ca = generate_ca("agent-harbor-spend-mitm-ca").expect("mitm ca");
    let (ca_cert, ca_key) = write_ca_to_dir(&mitm_ca, dir).expect("write mitm ca");
    let upstream_ca = generate_ca("agent-harbor-spend-upstream-ca").expect("upstream ca");
    let leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &["localhost".to_string()],
    )
    .expect("upstream leaf");
    let upstream_ca_path = dir.join("upstream-ca.pem");
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write upstream ca");
    let (upstream_addr, seen) =
        start_upstream(leaf.cert_der, leaf.key_der, upstream_ca.cert_der).await;

    let (mitm_addr, event_rx) = gated_mitm(
        dir,
        cap,
        http2,
        upstream_addr,
        &upstream_ca_path,
        &ca_cert,
        &ca_key,
    )
    .await;

    let builder = reqwest::Client::builder()
        .use_rustls_tls()
        // Connect straight to the MITM listener: an ambient HTTPS_PROXY must
        // not intercept the client and present a foreign CA.
        .no_proxy()
        .tls_built_in_root_certs(false)
        .add_root_certificate(
            reqwest::Certificate::from_pem(mitm_ca.cert_pem.as_bytes()).expect("root"),
        )
        .resolve(ORIGIN, mitm_addr);
    // HTTP/2 clients negotiate `h2` over ALPN with the MITM, which advertises it
    // only when `enable_http2` is set; the HTTP/1.1 clients pin the protocol.
    let builder = if http2 { builder } else { builder.http1_only() };
    let client = builder.build().expect("client");
    (upstream_addr, client, seen, event_rx)
}

async fn post_turn(client: &reqwest::Client, request_id: &str) -> (reqwest::StatusCode, String) {
    let (status, _version, body) = post_turn_with_version(client, request_id).await;
    (status, body)
}

/// One turn, with the HTTP version the client actually spoke, so a test can
/// prove which transport carried it.
async fn post_turn_with_version(
    client: &reqwest::Client,
    request_id: &str,
) -> (reqwest::StatusCode, reqwest::Version, String) {
    let response = client
        .post(format!("https://{ORIGIN}/v1/messages"))
        .header("x-request-id", request_id)
        .json(&serde_json::json!({
            "model": "claude-sonnet-5-5",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "next step"}],
        }))
        .send()
        .await
        .expect("send through the mitm");
    let status = response.status();
    let version = response.version();
    (status, version, response.text().await.expect("body"))
}

/// The spend-signal kinds on `rx`, waiting up to five seconds for `want`
/// of them: the MITM settles after it has written the last response byte, so
/// the signals follow the client's response.
async fn spend_signals(rx: &mut broadcast::Receiver<ExpectedEventRequest>, want: usize) -> Vec<u8> {
    let mut kinds = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while kinds.len() < want {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(ExpectedEventRequest::SpendSignal(signal))) => kinds.push(signal.kind),
            Ok(Ok(_)) => {}
            _ => break,
        }
    }
    kinds
}

/// Over the cap on the MITM route: the first turn streams its full SSE body and
/// settles 400,000 microdollars against a 300,000 cap, so the warning and the
/// breaker are signalled; the next turn is refused with 429 before any upstream
/// connection.
#[tokio::test]
async fn mitm_turn_over_the_cap_streams_then_refuses_the_next_turn_before_upstream() {
    let dir = tempdir().expect("tempdir");
    let (_upstream, client, mut seen, mut events) =
        mitm_with_gate(dir.path(), 300_000, false).await;

    let (status, body) = post_turn(&client, "req-mitm-1").await;
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "the admitted turn is answered"
    );
    assert_eq!(
        body, TURN_SSE,
        "the client receives every byte of the SSE stream"
    );
    assert!(seen.recv().await.is_some(), "turn 1 reached the upstream");

    // Signals are sent as the turn settles: a warning at 80%, then the breaker
    // at 100%. Kind 0 is a warning, kind 1 the armed breaker.
    assert_eq!(
        spend_signals(&mut events, 2).await,
        vec![0, 1],
        "one warning, then the breaker"
    );

    let (status, body) = post_turn(&client, "req-mitm-2").await;
    assert_eq!(
        status,
        reqwest::StatusCode::TOO_MANY_REQUESTS,
        "turn 2 is refused"
    );
    assert!(
        body.contains("budget_circuit_breaker_tripped"),
        "structured error: {body}"
    );
    assert!(body.contains("role:implementer"), "names the scope: {body}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        seen.try_recv().is_err(),
        "turn 2 never reached the upstream"
    );
}

/// Negative control: under the cap both turns are admitted and reach the
/// upstream, and no signal is raised.
#[tokio::test]
async fn mitm_turn_under_the_cap_is_admitted_twice_with_no_signal() {
    let dir = tempdir().expect("tempdir");
    let (_upstream, client, mut seen, mut events) =
        mitm_with_gate(dir.path(), 10_000_000, false).await;

    for request_id in ["req-mitm-wide-1", "req-mitm-wide-2"] {
        let (status, body) = post_turn(&client, request_id).await;
        assert_eq!(status, reqwest::StatusCode::OK, "{request_id} is admitted");
        assert_eq!(body, TURN_SSE);
        assert!(
            seen.recv().await.is_some(),
            "{request_id} reached the upstream"
        );
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        spend_signals(&mut events, 1).await.is_empty(),
        "no spend signal under the cap"
    );
}

/// HTTP/2 in-flight completion on the MITM route (Spend Circuit-Breakers M3,
/// `specs/Spend-Circuit-Breakers.md` §"Boundary 1", item 2): an HTTP/2 turn
/// that crosses 100% of its cap streams every byte of its SSE body, and the
/// next HTTP/2 turn is refused with 429 before any upstream connection.
#[tokio::test]
async fn mitm_h2_turn_over_the_cap_streams_then_refuses_the_next_turn_before_upstream() {
    let dir = tempdir().expect("tempdir");
    let (_upstream, client, mut seen, mut events) = mitm_with_gate(dir.path(), 300_000, true).await;

    let (status, version, body) = post_turn_with_version(&client, "req-mitm-h2-1").await;
    assert_eq!(
        version,
        reqwest::Version::HTTP_2,
        "turn 1 is carried by HTTP/2"
    );
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "the admitted HTTP/2 turn is answered"
    );
    assert_eq!(
        body, TURN_SSE,
        "the client receives every byte of the HTTP/2 SSE stream"
    );
    assert!(
        seen.recv().await.is_some(),
        "HTTP/2 turn 1 reached the upstream"
    );

    assert_eq!(
        spend_signals(&mut events, 2).await,
        vec![0, 1],
        "one warning, then the breaker"
    );

    let (status, version, body) = post_turn_with_version(&client, "req-mitm-h2-2").await;
    assert_eq!(
        version,
        reqwest::Version::HTTP_2,
        "turn 2 is carried by HTTP/2"
    );
    assert_eq!(
        status,
        reqwest::StatusCode::TOO_MANY_REQUESTS,
        "HTTP/2 turn 2 is refused"
    );
    assert!(
        body.contains("budget_circuit_breaker_tripped"),
        "structured error: {body}"
    );
    assert!(body.contains("role:implementer"), "names the scope: {body}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        seen.try_recv().is_err(),
        "HTTP/2 turn 2 never reached the upstream"
    );
}

/// The frames of one Responses WebSocket turn the fake upstream answers: a
/// `response.created`, three text deltas, then `response.completed` carrying the
/// usage of [`TURN_SSE`] (100,000 uncached input and 20,000 output tokens).
fn ws_turn_frames() -> Vec<String> {
    let mut frames = vec![
        serde_json::json!({
            "type": "response.created",
            "response": {"id": "resp_ws", "status": "in_progress"},
        })
        .to_string(),
    ];
    for piece in ["do", "ne", "!"] {
        frames.push(
            serde_json::json!({"type": "response.output_text.delta", "delta": piece}).to_string(),
        );
    }
    frames.push(
        serde_json::json!({
            "type": "response.completed",
            "response": {
                "id": "resp_ws",
                "model": "claude-sonnet-5-5",
                "status": "completed",
                "usage": {
                    "input_tokens": 100000,
                    "input_tokens_details": {"cached_tokens": 0},
                    "output_tokens": 20000,
                    "output_tokens_details": {"reasoning_tokens": 0},
                    "total_tokens": 120000,
                },
            },
        })
        .to_string(),
    );
    frames
}

/// A local TLS WebSocket upstream: every `response.create` text frame it receives
/// is reported on the returned channel, and it answers with [`ws_turn_frames`],
/// one frame at a time with a short pause so the turn streams.
async fn start_ws_upstream(
    leaf_cert_der: Vec<u8>,
    leaf_key_der: Vec<u8>,
    ca_der: Vec<u8>,
) -> (SocketAddr, mpsc::UnboundedReceiver<String>) {
    let tls = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("upstream tls versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![
                CertificateDer::from(leaf_cert_der),
                CertificateDer::from(ca_der),
            ],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key_der)),
        )
        .expect("upstream tls config");
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind upstream");
    let addr = listener.local_addr().expect("upstream addr");
    let (seen_tx, seen_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            let seen_tx = seen_tx.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let Ok(mut ws) = tokio_tungstenite::accept_async(tls).await else {
                    return;
                };
                while let Some(Ok(message)) = futures::StreamExt::next(&mut ws).await {
                    let tokio_tungstenite::tungstenite::Message::Text(text) = message else {
                        continue;
                    };
                    let _ = seen_tx.send(text.to_string());
                    for frame in ws_turn_frames() {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                        if futures::SinkExt::send(
                            &mut ws,
                            tokio_tungstenite::tungstenite::Message::Text(frame),
                        )
                        .await
                        .is_err()
                        {
                            return;
                        }
                    }
                }
            });
        }
    });
    (addr, seen_rx)
}

/// One WebSocket upgrade to [`ORIGIN`]'s `/v1/responses` through the MITM: a real
/// TLS handshake to the listener, then the upgrade, trusting the MITM CA.
async fn ws_upgrade(
    mitm_addr: SocketAddr,
    mitm_ca_pem: &str,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_rustls::client::TlsStream<TcpStream>>,
    tokio_tungstenite::tungstenite::Error,
> {
    let mut roots = tokio_rustls::rustls::RootCertStore::empty();
    for cert in rustls_pemfile::certs(&mut mitm_ca_pem.as_bytes()) {
        roots.add(cert.expect("mitm ca pem")).expect("mitm root");
    }
    let config = tokio_rustls::rustls::ClientConfig::builder_with_provider(Arc::new(
        aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("client tls versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    let tcp = TcpStream::connect(mitm_addr).await.expect("connect to the mitm");
    let name = tokio_rustls::rustls::pki_types::ServerName::try_from(ORIGIN).expect("server name");
    let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(name, tcp)
        .await
        .expect("tls handshake with the mitm");
    tokio_tungstenite::client_async(format!("wss://{ORIGIN}/v1/responses"), tls)
        .await
        .map(|(ws, _response)| ws)
}

/// Send one `response.create` for `model` and read the turn's frames up to its
/// terminal event (or an `error` event). Returns the frame types in order and the
/// last frame's text.
async fn ws_turn(
    ws: &mut tokio_tungstenite::WebSocketStream<tokio_rustls::client::TlsStream<TcpStream>>,
    request_id: &str,
) -> (Vec<String>, String) {
    use tokio_tungstenite::tungstenite::Message;
    let create = serde_json::json!({
        "type": "response.create",
        "model": "claude-sonnet-5-5",
        "input": [{"role": "user", "content": request_id}],
    });
    futures::SinkExt::send(ws, Message::Text(create.to_string()))
        .await
        .expect("send response.create");
    let mut types = Vec::new();
    loop {
        let message = tokio::time::timeout(Duration::from_secs(10), futures::StreamExt::next(ws))
            .await
            .expect("the turn answers within ten seconds")
            .expect("the socket stays open until the turn ends")
            .expect("a frame");
        let Message::Text(text) = message else {
            continue;
        };
        let value: serde_json::Value = serde_json::from_str(&text).expect("json frame");
        let kind = value["type"].as_str().unwrap_or_default().to_string();
        types.push(kind.clone());
        if matches!(kind.as_str(), "response.completed" | "error") {
            return (types, text.to_string());
        }
    }
}

/// WebSocket in-flight completion on the MITM route (Spend Circuit-Breakers M3,
/// `specs/Spend-Circuit-Breakers.md` §"Boundary 1", items 1 to 3): a turn that
/// crosses 100% of its cap streams every frame to `response.completed`; the next
/// turn is refused with a 429 `error` frame before any upstream frame is sent.
#[tokio::test]
async fn mitm_ws_turn_over_the_cap_streams_then_refuses_the_next_turn_before_upstream() {
    let dir = tempdir().expect("tempdir");
    let (mitm_addr, mitm_ca_pem, mut seen, mut events) =
        mitm_ws_with_gate(dir.path(), 300_000).await;

    let mut ws = ws_upgrade(mitm_addr, &mitm_ca_pem).await.expect("websocket upgrade 1");
    let (types, _last) = ws_turn(&mut ws, "ws-turn-1").await;
    assert_eq!(
        types,
        [
            "response.created",
            "response.output_text.delta",
            "response.output_text.delta",
            "response.output_text.delta",
            "response.completed"
        ],
        "turn 1 streams every frame to its terminal event"
    );
    assert!(seen.recv().await.is_some(), "turn 1 reached the upstream");
    assert_eq!(
        spend_signals(&mut events, 2).await,
        vec![0, 1],
        "one warning, then the breaker"
    );

    let (types, last) = ws_turn(&mut ws, "ws-turn-2").await;
    assert_eq!(types, ["error"], "turn 2 is answered with one error frame");
    assert!(
        last.contains("\"status\":429"),
        "wrapped 429 status: {last}"
    );
    assert!(
        last.contains("budget_circuit_breaker_tripped"),
        "structured error: {last}"
    );
    assert!(last.contains("role:implementer"), "names the scope: {last}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        seen.try_recv().is_err(),
        "turn 2 never reached the upstream"
    );
}

/// Negative control: under the cap both WebSocket turns stream to completion,
/// reach the upstream, and raise no signal.
#[tokio::test]
async fn mitm_ws_turn_under_the_cap_is_admitted_twice_with_no_signal() {
    let dir = tempdir().expect("tempdir");
    let (mitm_addr, mitm_ca_pem, mut seen, mut events) =
        mitm_ws_with_gate(dir.path(), 10_000_000).await;

    let mut ws = ws_upgrade(mitm_addr, &mitm_ca_pem).await.expect("websocket upgrade");
    for request_id in ["ws-wide-1", "ws-wide-2"] {
        let (types, _last) = ws_turn(&mut ws, request_id).await;
        assert_eq!(
            types.last().map(String::as_str),
            Some("response.completed"),
            "{request_id} is admitted"
        );
        assert!(
            seen.recv().await.is_some(),
            "{request_id} reached the upstream"
        );
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        spend_signals(&mut events, 1).await.is_empty(),
        "no spend signal under the cap"
    );
}

/// The MITM listener and a WebSocket upstream for the WebSocket tests: the
/// listener's address, its CA certificate in PEM, the upstream's turn channel and
/// the spend-signal channel.
async fn mitm_ws_with_gate(
    dir: &std::path::Path,
    cap: u64,
) -> (
    SocketAddr,
    String,
    mpsc::UnboundedReceiver<String>,
    broadcast::Receiver<ExpectedEventRequest>,
) {
    let mitm_ca = generate_ca("agent-harbor-spend-mitm-ca").expect("mitm ca");
    let (ca_cert, ca_key) = write_ca_to_dir(&mitm_ca, dir).expect("write mitm ca");
    let upstream_ca = generate_ca("agent-harbor-spend-upstream-ca").expect("upstream ca");
    let leaf = issue_server_certificate(
        &upstream_ca.cert_pem,
        &upstream_ca.key_pem,
        &["localhost".to_string()],
    )
    .expect("upstream leaf");
    let upstream_ca_path = dir.join("upstream-ca.pem");
    std::fs::write(&upstream_ca_path, upstream_ca.cert_pem.as_bytes()).expect("write upstream ca");
    let (upstream_addr, seen) =
        start_ws_upstream(leaf.cert_der, leaf.key_der, upstream_ca.cert_der).await;
    let (mitm_addr, event_rx) = gated_mitm(
        dir,
        cap,
        false,
        upstream_addr,
        &upstream_ca_path,
        &ca_cert,
        &ca_key,
    )
    .await;
    (mitm_addr, mitm_ca.cert_pem.clone(), seen, event_rx)
}
