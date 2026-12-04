// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A stream the agent cancels, or the provider cuts, is still one exchange
//! (milestone LSM8-D12 of `milestones/2026-11-15-Loss-Metrics.milestones.org`;
//! RUM-AREQ2 of `specs/Remote-LLM-Proxy-Usage-Metrics.md` and LRC-AREQ1).
//!
//! Each test runs the real `serve-remote` binary and reads its usage and
//! request counters from its metrics endpoint:
//!
//! - an HTTP/1.1 stream whose agent closes the connection after the first
//!   event counts one `estimated` exchange with the wire counts its
//!   `message_start` carried, and one served request;
//! - the same over HTTP/2, the agent resetting its stream;
//! - the same when the provider cuts the stream (the proxy's own read fails);
//! - a Responses WebSocket turn the agent closes the socket on before its
//!   `response.completed` counts one exchange, `absent` (a Responses stream
//!   reports usage only in its terminal event);
//! - a stream that ends normally counts exactly one `reported` exchange.
//!
//! In every cancelled case the provider must see its connection closed soon
//! after the agent left: the proxy does not keep reading a stream nobody
//! will receive (the provider would keep generating it).
//!
//! # Mocks
//!
//! - **The provider.** A loopback provider written here, never a real one:
//!   the tests need a stream that stops after its first events and stays
//!   open, one that breaks off mid-body, and to observe when the proxy
//!   closes its side, which no real provider gives on cue. The shared
//!   simulator of `tests/support/remote_proxy.rs` sends each answer whole,
//!   so it cannot hold a stream open. The streamed events are written by
//!   hand in Anthropic's Messages stream shape
//!   (<https://docs.anthropic.com/en/api/messages-streaming>) and OpenAI's
//!   Responses WebSocket shape; their numbers are invented.
//!
//! Every account name and key here is synthetic.

use std::collections::BTreeMap;
use std::time::Instant;

use futures::{SinkExt as _, StreamExt as _};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

#[path = "support/remote_proxy.rs"]
mod support;
use support::*;

const ADMIN_TOKEN: &str = "ahadm_test_admin_token_cancelled_streams";
const EXCHANGES: &str = "ah_llm_proxy_usage_exchanges_total";
const TOKENS: &str = "ah_llm_proxy_usage_tokens_total";
const REQUESTS: &str = "ah_llm_proxy_requests_total";
const CHATGPT_HOST: &str = "chatgpt.com";
const MESSAGES_BODY: &str =
    r#"{"model":"claude-sonnet-4-5","stream":true,"messages":[{"role":"user","content":"hi"}]}"#;
/// How long the proxy may take to close the provider's stream once the
/// agent has left: a few of the provider's 50 ms events.
const UPSTREAM_CLOSE_BOUND: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// The metrics exposition
// ---------------------------------------------------------------------------

/// The samples of `family` in an exposition, with their labels.
fn samples(text: &str, family: &str) -> Vec<(BTreeMap<String, String>, f64)> {
    text.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix(family)?;
            let (labels, value) = match rest.strip_prefix('{') {
                Some(rest) => rest.split_once("} ")?,
                None => ("", rest.strip_prefix(' ')?),
            };
            let labels = labels
                .split(',')
                .filter(|pair| !pair.is_empty())
                .map(|pair| {
                    let (name, value) = pair.split_once('=').expect("label pair");
                    (name.to_string(), value.trim_matches('"').to_string())
                })
                .collect();
            Some((labels, value.parse().expect("sample value")))
        })
        .collect()
}

/// The sum of the samples of `family` whose labels include every pair of `with`.
fn total(text: &str, family: &str, with: &[(&str, &str)]) -> f64 {
    samples(text, family)
        .into_iter()
        .filter(|(labels, _)| {
            with.iter()
                .all(|(name, value)| labels.get(*name).map(String::as_str) == Some(*value))
        })
        .map(|(_, value)| value)
        .sum()
}

/// The `type` → count map of the token family for `account`.
fn tokens_of(text: &str, account: &str) -> BTreeMap<String, f64> {
    samples(text, TOKENS)
        .into_iter()
        .filter(|(labels, _)| labels["account"] == account)
        .map(|(labels, value)| (labels["type"].clone(), value))
        .collect()
}

/// The `usage` → count map of the exchange family for `account`, without
/// the zero-born series.
fn coverage_of(text: &str, account: &str) -> BTreeMap<String, f64> {
    let mut coverage = BTreeMap::new();
    for (labels, value) in samples(text, EXCHANGES) {
        if labels["account"] == account && value != 0.0 {
            *coverage.entry(labels["usage"].clone()).or_insert(0.0) += value;
        }
    }
    coverage
}

async fn scrape(proxy: &ProxyProcess, ca_pem: &str) -> String {
    let admin = bearer(ADMIN_TOKEN);
    let request = format!(
        "GET /.well-known/agent-harbor/metrics HTTP/1.1\r\nHost: proxy\r\nAuthorization: {admin}\r\nConnection: close\r\n\r\n"
    );
    let response = fetch(proxy.addr(), ca_pem, &request).await;
    assert_eq!(response.status, 200, "metrics: {}", response.body_text());
    response.body_text()
}

/// Scrape until `done` holds (at most 10 s), then once more after 500 ms so
/// a second, late count is seen too; the last exposition.
async fn settled(proxy: &ProxyProcess, ca_pem: &str, done: impl Fn(&str) -> bool) -> String {
    for _ in 0..50 {
        if done(&scrape(proxy, ca_pem).await) {
            break;
        }
        sleep(Duration::from_millis(200)).await;
    }
    sleep(Duration::from_millis(500)).await;
    scrape(proxy, ca_pem).await
}

// ---------------------------------------------------------------------------
// The provider
// ---------------------------------------------------------------------------

/// How the provider's stream goes after its first two events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stream {
    /// One more text delta every 50 ms until the proxy closes the connection.
    Hold,
    /// The connection breaks off mid-body: no further event, no terminal chunk.
    Cut,
    /// `message_delta` with the final usage, `message_stop`, the end of the body.
    Complete,
}

/// What the provider saw of one stream.
#[derive(Debug, PartialEq, Eq)]
enum Seen {
    /// The proxy closed the connection while the provider was still streaming.
    Closed(Instant),
    /// The provider streamed its whole bound and the proxy never closed.
    NeverClosed,
    /// The provider ended the stream itself (`Cut` and `Complete`).
    Ended,
}

fn sse(event: &serde_json::Value) -> Vec<u8> {
    let event = format!(
        "event: {}\ndata: {event}\n\n",
        event["type"].as_str().unwrap_or_default()
    );
    format!("{:x}\r\n{event}\r\n", event.len()).into_bytes()
}

fn text_delta() -> serde_json::Value {
    serde_json::json!({"type": "content_block_delta", "index": 0,
        "delta": {"type": "text_delta", "text": "hello "}})
}

/// A loopback HTTPS Anthropic provider streaming every answer as `mode` says.
struct StreamProvider {
    port: u16,
    ca_path: PathBuf,
    seen: mpsc::UnboundedReceiver<Seen>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for StreamProvider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl StreamProvider {
    async fn start(dir: &Path, mode: Stream) -> Self {
        let ca = generate_ca("agent-harbor-test-stream-provider-ca").expect("provider CA");
        let leaf = issue_server_certificate(&ca.cert_pem, &ca.key_pem, &["localhost".to_string()])
            .expect("provider leaf");
        let ca_path = dir.join("stream-provider-ca.pem");
        std::fs::write(&ca_path, ca.cert_pem.as_bytes()).expect("write provider CA");
        let tls = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("provider TLS versions")
            .with_no_client_auth()
            .with_single_cert(
                vec![
                    CertificateDer::from(leaf.cert_der),
                    CertificateDer::from(ca.cert_der),
                ],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
            )
            .expect("provider TLS config");
        let acceptor = TlsAcceptor::from(Arc::new(tls));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind provider");
        let port = listener.local_addr().expect("provider addr").port();
        let (tx, seen) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let tx = tx.clone();
                tokio::spawn(async move {
                    let Ok(mut stream) = acceptor.accept(tcp).await else {
                        return;
                    };
                    if read_request(&mut stream).await.is_none() {
                        return;
                    }
                    let _ = tx.send(Self::answer(&mut stream, mode).await);
                    if mode == Stream::Cut {
                        // Dropped with no TLS close_notify and no terminal
                        // chunk: the body breaks off.
                        drop(stream);
                    } else {
                        let _ = stream.shutdown().await;
                    }
                });
            }
        });
        Self {
            port,
            ca_path,
            seen,
            task,
        }
    }

    async fn answer<S>(stream: &mut S, mode: Stream) -> Seen
    where
        S: AsyncWrite + Unpin,
    {
        let mut head = b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n".to_vec();
        head.extend(sse(
            &serde_json::json!({"type": "message_start", "message": {
            "id": "msg_cancelled_1", "model": "claude-sonnet-4-5", "usage": {
                "input_tokens": 40, "cache_read_input_tokens": 500, "output_tokens": 1}}}),
        ));
        head.extend(sse(&text_delta()));
        if stream.write_all(&head).await.is_err() || stream.flush().await.is_err() {
            return Seen::Closed(Instant::now());
        }
        match mode {
            Stream::Hold => {
                for _ in 0..600 {
                    sleep(Duration::from_millis(50)).await;
                    let wrote = stream.write_all(&sse(&text_delta())).await;
                    if wrote.is_err() || stream.flush().await.is_err() {
                        return Seen::Closed(Instant::now());
                    }
                }
                Seen::NeverClosed
            }
            Stream::Cut => {
                // Let the first events reach the agent before the break.
                sleep(Duration::from_millis(300)).await;
                Seen::Ended
            }
            Stream::Complete => {
                let mut tail = sse(&serde_json::json!({"type": "message_delta",
                    "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 700}}));
                tail.extend(sse(&serde_json::json!({"type": "message_stop"})));
                tail.extend(b"0\r\n\r\n");
                let _ = stream.write_all(&tail).await;
                let _ = stream.flush().await;
                Seen::Ended
            }
        }
    }

    async fn next_seen(&mut self) -> Seen {
        timeout(Duration::from_secs(60), self.seen.recv())
            .await
            .expect("the provider answered no stream")
            .expect("provider task")
    }
}

/// A loopback plaintext Responses WebSocket provider: it answers a
/// `response.create` with `response.created` and one text delta, then one
/// more delta every 50 ms until the socket closes, never completing the turn.
struct WsProvider {
    port: u16,
    seen: mpsc::UnboundedReceiver<Seen>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for WsProvider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl WsProvider {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws provider");
        let port = listener.local_addr().expect("ws provider addr").port();
        let (tx, seen) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let tx = tx.clone();
                tokio::spawn(async move {
                    let Ok(mut ws) = tokio_tungstenite::accept_async(tcp).await else {
                        return;
                    };
                    // The turn's `response.create`.
                    loop {
                        match ws.next().await {
                            Some(Ok(WsMessage::Text(text))) if text.contains("response.create") => {
                                break;
                            }
                            Some(Ok(_)) => {}
                            _ => return,
                        }
                    }
                    let delta = || serde_json::json!({"type": "response.output_text.delta", "delta": "hello "});
                    for event in [
                        serde_json::json!({"type": "response.created",
                            "response": {"id": "resp_cancelled_1", "model": "gpt-5.3-codex"}}),
                        delta(),
                    ] {
                        if ws.send(WsMessage::Text(event.to_string())).await.is_err() {
                            let _ = tx.send(Seen::Closed(Instant::now()));
                            return;
                        }
                    }
                    for _ in 0..600 {
                        tokio::select! {
                            read = ws.next() => match read {
                                Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => {
                                    let _ = tx.send(Seen::Closed(Instant::now()));
                                    return;
                                }
                                Some(Ok(_)) => {}
                            },
                            () = sleep(Duration::from_millis(50)) => {
                                if ws.send(WsMessage::Text(delta().to_string())).await.is_err() {
                                    let _ = tx.send(Seen::Closed(Instant::now()));
                                    return;
                                }
                            }
                        }
                    }
                    let _ = tx.send(Seen::NeverClosed);
                });
            }
        });
        Self { port, seen, task }
    }

    async fn next_seen(&mut self) -> Seen {
        timeout(Duration::from_secs(60), self.seen.recv())
            .await
            .expect("the WebSocket provider answered no turn")
            .expect("ws provider task")
    }
}

// ---------------------------------------------------------------------------
// The proxy
// ---------------------------------------------------------------------------

/// `serve-remote` with the default Claude and Codex accounts, its Anthropic
/// host routed to `provider`, `chatgpt.com` to `ws` when given, and an admin
/// token for its metrics.
async fn proxy_for(
    log: &mut TestLog,
    work: &Path,
    provider: &StreamProvider,
    ws: Option<&WsProvider>,
    name: &str,
) -> (ProxyProcess, String) {
    let mut setup = ProxySetup::new(work).await;
    setup.routes.push(format!(
        "{PROVIDER_HOST}=https://localhost:{}",
        provider.port
    ));
    setup.upstream_ca = Some(provider.ca_path.clone());
    if let Some(ws) = ws {
        setup.routes.push(format!("{CHATGPT_HOST}=http://localhost:{}", ws.port));
    }
    let hashes = work.join("admin-token-hashes");
    std::fs::write(
        &hashes,
        format!(
            "# throwaway admin token\n{} ops\n",
            DeviceToken::new(ADMIN_TOKEN).sha256_hex()
        ),
    )
    .expect("write admin hashes");
    setup.extra_args.extend([
        "--admin-auth".to_string(),
        format!("token-hashes:{}", hashes.display()),
    ]);
    let proxy = setup.start(log, name).await;
    let ca_pem = setup.ca_pem();
    (proxy, ca_pem)
}

/// Send one streamed Messages request over HTTP/1.1 (base-URL mode) and read
/// until the first `message_start` event has arrived; the open connection
/// and what was read.
async fn http11_stream_until_start(
    proxy: &ProxyProcess,
    ca_pem: &str,
) -> (tokio_rustls::client::TlsStream<TcpStream>, String) {
    let session = proxy.session_auth_for(ca_pem, "claude").await;
    let mut tls = listener_tls(proxy.addr(), ca_pem).await.expect("TLS to the proxy");
    let request = post(
        &format!("/p/{PROVIDER_HOST}/v1/messages"),
        Some(&session),
        MESSAGES_BODY,
    );
    tls.write_all(request.as_bytes()).await.expect("write request");
    tls.flush().await.expect("flush request");
    let mut read = Vec::new();
    let mut chunk = [0_u8; 4096];
    while !String::from_utf8_lossy(&read).contains("message_start") {
        let n = timeout(STEP_TIMEOUT, tls.read(&mut chunk))
            .await
            .expect("the first event timed out")
            .expect("read the stream");
        assert!(n > 0, "the proxy ended the stream before its first event");
        read.extend_from_slice(&chunk[..n]);
    }
    (tls, String::from_utf8_lossy(&read).into_owned())
}

/// The checks every cut Anthropic stream shares: exactly one `estimated`
/// exchange carrying `message_start`'s wire counts only, and exactly one
/// served request.
fn check_one_estimated_exchange(log: &mut TestLog, text: &str) {
    let account = HOST_CLAUDE_ACCOUNT;
    log.check(
        coverage_of(text, account) == BTreeMap::from([("estimated".to_string(), 1.0)]),
        format!(
            "exactly one estimated exchange: {:?}",
            coverage_of(text, account)
        ),
    );
    log.check(
        tokens_of(text, account)
            == BTreeMap::from([
                ("input".to_string(), 40.0),
                ("cache_read".to_string(), 500.0),
                ("output".to_string(), 1.0),
            ]),
        format!(
            "the wire counts of message_start only: {:?}",
            tokens_of(text, account)
        ),
    );
    log.check(
        total(text, REQUESTS, &[("outcome", "success")]) == 1.0,
        format!(
            "exactly one served request: {}",
            total(text, REQUESTS, &[("outcome", "success")])
        ),
    );
}

/// The provider saw its stream closed within [`UPSTREAM_CLOSE_BOUND`] of
/// `left`, when the agent went away.
fn check_upstream_closed(log: &mut TestLog, seen: &Seen, left: Instant) {
    let closed_in = match seen {
        Seen::Closed(at) => Some(at.saturating_duration_since(left)),
        _ => None,
    };
    log.check(
        closed_in.is_some_and(|after| after <= UPSTREAM_CLOSE_BOUND),
        format!(
            "the proxy closed the provider's stream once the agent left: {seen:?}, {closed_in:?}"
        ),
    );
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_an_http11_stream_the_agent_drops_is_still_one_estimated_exchange() {
    let mut log =
        TestLog::new("test_an_http11_stream_the_agent_drops_is_still_one_estimated_exchange");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = StreamProvider::start(work.path(), Stream::Hold).await;
    let (proxy, ca_pem) = proxy_for(&mut log, work.path(), &provider, None, "http11-drop").await;

    let (tls, read) = http11_stream_until_start(&proxy, &ca_pem).await;
    log.check(
        read.starts_with("HTTP/1.1 200"),
        "the stream was answered 200",
    );
    drop(tls);
    let left = Instant::now();

    let seen = provider.next_seen().await;
    check_upstream_closed(&mut log, &seen, left);
    let text = settled(&proxy, &ca_pem, |text| {
        total(text, EXCHANGES, &[("account", HOST_CLAUDE_ACCOUNT)]) >= 1.0
    })
    .await;
    check_one_estimated_exchange(&mut log, &text);
}

#[tokio::test]
async fn test_an_http2_stream_the_agent_resets_is_still_one_estimated_exchange() {
    let mut log =
        TestLog::new("test_an_http2_stream_the_agent_resets_is_still_one_estimated_exchange");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = StreamProvider::start(work.path(), Stream::Hold).await;
    let (proxy, ca_pem) = proxy_for(&mut log, work.path(), &provider, None, "h2-reset").await;

    let session = proxy.session_auth_for(&ca_pem, "claude").await;
    let client = h2_tunnel(&proxy, &ca_pem, PROVIDER_HOST, &session).await;
    let request = http::Request::builder()
        .method("POST")
        .uri(format!("https://{PROVIDER_HOST}/v1/messages"))
        .header("content-type", "application/json")
        .header("x-api-key", "sk-ant-agent-placeholder")
        .body(())
        .expect("h2 request");
    let mut client = timeout(STEP_TIMEOUT, client.ready())
        .await
        .expect("h2 ready timed out")
        .expect("h2 ready");
    let (response, mut send) = client.send_request(request, false).expect("send h2 request");
    send.send_data(bytes::Bytes::from_static(MESSAGES_BODY.as_bytes()), true)
        .expect("send h2 body");
    let response = timeout(STEP_TIMEOUT, response)
        .await
        .expect("h2 response timed out")
        .expect("h2 response");
    log.check(response.status() == 200, "the stream was answered 200");
    let mut body = response.into_body();
    let mut read = Vec::new();
    while !String::from_utf8_lossy(&read).contains("message_start") {
        let chunk = timeout(STEP_TIMEOUT, body.data())
            .await
            .expect("the first event timed out")
            .expect("the proxy ended the stream before its first event")
            .expect("h2 body chunk");
        let _ = body.flow_control().release_capacity(chunk.len());
        read.extend_from_slice(&chunk);
    }
    // The agent cancels the stream (RST_STREAM CANCEL) and keeps the
    // connection, as Claude Code does on an interrupt.
    send.send_reset(h2::Reason::CANCEL);
    drop(body);
    let left = Instant::now();

    let seen = provider.next_seen().await;
    check_upstream_closed(&mut log, &seen, left);
    let text = settled(&proxy, &ca_pem, |text| {
        total(text, EXCHANGES, &[("account", HOST_CLAUDE_ACCOUNT)]) >= 1.0
    })
    .await;
    check_one_estimated_exchange(&mut log, &text);
    drop(client);
}

#[tokio::test]
async fn test_a_stream_the_provider_cuts_is_still_one_estimated_exchange() {
    let mut log = TestLog::new("test_a_stream_the_provider_cuts_is_still_one_estimated_exchange");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = StreamProvider::start(work.path(), Stream::Cut).await;
    let (proxy, ca_pem) = proxy_for(&mut log, work.path(), &provider, None, "upstream-cut").await;

    let (mut tls, _) = http11_stream_until_start(&proxy, &ca_pem).await;
    log.check(
        provider.next_seen().await == Seen::Ended,
        "the provider broke the stream off",
    );
    // The agent sees its stream end with no terminal chunk.
    let mut rest = Vec::new();
    let _ = timeout(STEP_TIMEOUT, tls.read_to_end(&mut rest)).await;
    log.check(
        !String::from_utf8_lossy(&rest).contains("\r\n0\r\n\r\n"),
        "the agent's stream is not ended as complete",
    );
    let text = settled(&proxy, &ca_pem, |text| {
        total(text, EXCHANGES, &[("account", HOST_CLAUDE_ACCOUNT)]) >= 1.0
    })
    .await;
    check_one_estimated_exchange(&mut log, &text);
}

#[tokio::test]
async fn test_a_websocket_turn_the_agent_closes_is_one_exchange() {
    let mut log = TestLog::new("test_a_websocket_turn_the_agent_closes_is_one_exchange");
    let work = tempfile::tempdir().expect("tempdir");
    let provider = StreamProvider::start(work.path(), Stream::Hold).await;
    let mut ws_provider = WsProvider::start().await;
    let (proxy, ca_pem) = proxy_for(
        &mut log,
        work.path(),
        &provider,
        Some(&ws_provider),
        "ws-close",
    )
    .await;

    let codex = proxy.session_auth_for(&ca_pem, "codex").await;
    let (status, head, tunnel) = connect_tunnel(
        proxy.addr(),
        &ca_pem,
        &format!("{CHATGPT_HOST}:443"),
        Some(&codex),
    )
    .await;
    assert_eq!(status, 200, "CONNECT {CHATGPT_HOST}: {head:?}");
    let inner = tunnel_tls(tunnel.expect("tunnel"), &ca_pem, CHATGPT_HOST)
        .await
        .expect("TLS inside the tunnel");
    let mut upgrade = format!("wss://{CHATGPT_HOST}/backend-api/codex/responses")
        .into_client_request()
        .expect("upgrade request");
    upgrade.headers_mut().insert(
        "authorization",
        "Bearer sk-agent-placeholder".parse().expect("header"),
    );
    let (mut ws, _) = timeout(
        STEP_TIMEOUT,
        tokio_tungstenite::client_async(upgrade, inner),
    )
    .await
    .expect("upgrade timed out")
    .expect("WebSocket upgrade through the proxy");
    let create = serde_json::json!({"type": "response.create", "model": "gpt-5.3-codex",
        "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}]});
    ws.send(WsMessage::Text(create.to_string()))
        .await
        .expect("send response.create");
    loop {
        let frame = timeout(STEP_TIMEOUT, ws.next())
            .await
            .expect("the first delta timed out")
            .expect("the proxy closed the socket before the first delta")
            .expect("read a frame");
        if frame.to_text().is_ok_and(|text| text.contains("output_text.delta")) {
            break;
        }
    }
    // The agent closes the socket mid-turn.
    let _ = ws.close(None).await;
    drop(ws);
    let left = Instant::now();

    let seen = ws_provider.next_seen().await;
    check_upstream_closed(&mut log, &seen, left);
    let account = HOST_CODEX_ACCOUNT;
    let text = settled(&proxy, &ca_pem, |text| {
        total(text, EXCHANGES, &[("account", account)]) >= 1.0
    })
    .await;
    // A Responses turn reports its usage only in `response.completed`, so a
    // turn cut before it is counted with no usage (RUM-AREQ2 `absent`).
    log.check(
        coverage_of(&text, account) == BTreeMap::from([("absent".to_string(), 1.0)]),
        format!(
            "the cut turn is exactly one exchange: {:?}",
            coverage_of(&text, account)
        ),
    );
    log.check(
        tokens_of(&text, account).is_empty(),
        format!(
            "the cut turn adds no token: {:?}",
            tokens_of(&text, account)
        ),
    );
}

#[tokio::test]
async fn test_a_complete_stream_is_exactly_one_reported_exchange() {
    let mut log = TestLog::new("test_a_complete_stream_is_exactly_one_reported_exchange");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = StreamProvider::start(work.path(), Stream::Complete).await;
    let (proxy, ca_pem) = proxy_for(&mut log, work.path(), &provider, None, "complete").await;

    let (mut tls, _) = http11_stream_until_start(&proxy, &ca_pem).await;
    let mut rest = Vec::new();
    let _ = timeout(STEP_TIMEOUT, tls.read_to_end(&mut rest)).await;
    log.check(
        String::from_utf8_lossy(&rest).contains("message_stop"),
        "the agent read the whole stream",
    );
    log.check(
        provider.next_seen().await == Seen::Ended,
        "the provider ended the stream",
    );
    let account = HOST_CLAUDE_ACCOUNT;
    let text = settled(&proxy, &ca_pem, |text| {
        total(text, EXCHANGES, &[("account", account)]) >= 1.0
    })
    .await;
    log.check(
        coverage_of(&text, account) == BTreeMap::from([("reported".to_string(), 1.0)]),
        format!(
            "exactly one reported exchange: {:?}",
            coverage_of(&text, account)
        ),
    );
    log.check(
        tokens_of(&text, account).get("output") == Some(&700.0),
        format!("the final usage: {:?}", tokens_of(&text, account)),
    );
    log.check(
        total(&text, REQUESTS, &[("outcome", "success")]) == 1.0,
        "exactly one served request",
    );
}
