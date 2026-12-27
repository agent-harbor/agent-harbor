// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What each bound of the forwarding proxy's listener does
//! (`llm_api_proxy::listener_bounds`; `specs/Remote-LLM-Proxy.md` § "Client
//! authentication of the forwarding proxy", "Listener bounds"), with short
//! limits, and that long answers and WebSockets outlive all of them.
//!
//! The listener, the client authentication and the layers are the real ones,
//! in the order the `proxy` command stacks them, over real loopback sockets.
//! The routes behind them are small stand-ins. Justification: the tests need
//! an answer that streams, a handler that stays quiet and a WebSocket for a
//! controlled time, which no provider offers. That the command itself uses
//! these bounds is `tests/proxy_listener_bounds_cli.rs`.

#[path = "support/remote_proxy.rs"]
mod support;

use axum::extract::ConnectInfo;
use axum::extract::ws::{WebSocket, WebSocketUpgrade};
use axum::routing::{get, post};
use futures::{SinkExt as _, StreamExt as _};
use llm_api_proxy::client_auth::{ClientAuth, ClientGate, require_client_credential};
use llm_api_proxy::config::ProxyConfig;
use llm_api_proxy::listener_bounds::{self, ForwardingLimits, HeldRequest};
use llm_api_proxy::proxy::{LlmApiProxy, ProviderDefinition};
use support::*;
use tokio::time::Instant;

const TOKEN: &str = "ahcl_test_listener_bounds_token_0002";
/// A key strong enough to admit requests while its session is prepared.
const SESSION_KEY: &str = "session-0123456789abcdef0123456789abcdef";
/// Slack for a loaded test host, added to a deadline that must have passed.
const SLACK: Duration = Duration::from_secs(5);
/// How long the long answer and the WebSocket last: well past every limit of
/// [`limits`].
const LONG: Duration = Duration::from_secs(4);
const STREAM_EVENTS: u32 = 20;

/// Every deadline at a second or less, and room for every connection a test
/// opens unless it lowers a cap.
fn limits() -> ForwardingLimits {
    ForwardingLimits {
        request_head_timeout: Duration::from_millis(700),
        unadmitted_timeout: Duration::from_secs(1),
        request_read_timeout: Duration::from_secs(1),
        idle_timeout: Duration::from_secs(1),
        max_unadmitted_connections: 16,
        max_connections: 64,
    }
}

/// A listener running in-process, stopped when dropped.
struct Listener {
    addr: SocketAddr,
    proxy: Arc<tokio::sync::RwLock<LlmApiProxy>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Listener {
    /// Behind a client token ([`TOKEN`]); `/health` is outside the gate.
    async fn start(limits: ForwardingLimits) -> Self {
        let auth = ClientAuth::from_digests([(DeviceToken::new(TOKEN).sha256_hex(), "ci")]);
        Self::start_with(limits, auth).await
    }

    async fn start_with(limits: ForwardingLimits, auth: ClientAuth) -> Self {
        let mut config = ProxyConfig::default();
        config.scenario.enabled = false;
        let proxy = Arc::new(tokio::sync::RwLock::new(
            LlmApiProxy::new(config).await.expect("create proxy"),
        ));
        let app = axum::Router::new()
            .route(
                "/peer",
                get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.to_string() }),
            )
            .route(
                "/length",
                post(|body: axum::body::Bytes| async move { body.len().to_string() }),
            )
            .route(
                "/quiet",
                get(|| async {
                    sleep(LONG).await;
                    "done"
                }),
            )
            .route("/stream", get(long_stream))
            .route(
                "/ws",
                get(|upgrade: WebSocketUpgrade| async move { upgrade.on_upgrade(echo) }),
            )
            // `CONNECT` over HTTP/2 names no path, so no route takes it.
            .fallback(
                |held: Option<axum::Extension<HeldRequest>>, upgrade: WebSocketUpgrade| async move {
                    upgrade.on_upgrade(|socket| async move {
                        let _held = held;
                        echo(socket).await;
                    })
                },
            )
            .layer(axum::middleware::from_fn(listener_bounds::admit_request))
            .layer(axum::middleware::from_fn_with_state(
                ClientGate {
                    auth: Arc::new(auth),
                    proxy: proxy.clone(),
                },
                require_client_credential,
            ))
            .merge(axum::Router::new().route("/health", get(|| async { "ok" })));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("address");
        let task = tokio::spawn(async move {
            listener_bounds::serve(listener, app, limits).await.expect("serve");
        });
        Self { addr, proxy, task }
    }

    /// Prepare the session of [`SESSION_KEY`]. No request goes to its
    /// provider.
    async fn prepare_session(&self) {
        let provider = ProviderDefinition {
            name: "anthropic".to_string(),
            base_url: "http://127.0.0.1:9".to_string(),
            headers: std::collections::HashMap::new(),
            auth_mode: Default::default(),
            cloaking: false,
            browser_backend: None,
        };
        let key = SESSION_KEY.to_string();
        let proxy = self.proxy.read().await;
        proxy
            .prepare_session(key, vec![provider], vec![], "anthropic".to_string())
            .await
            .expect("prepare the session");
    }

    async fn end_session(&self) {
        self.proxy.read().await.end_session(SESSION_KEY).await.expect("end the session");
    }

    async fn connect(&self) -> Client {
        Client(TcpStream::connect(self.addr).await.expect("connect"))
    }
}

/// An event stream of [`STREAM_EVENTS`] events over [`LONG`].
async fn long_stream() -> axum::response::Response {
    let events = futures::stream::unfold(0_u32, |sent| async move {
        if sent == STREAM_EVENTS {
            return None;
        }
        sleep(LONG / STREAM_EVENTS).await;
        let event = format!("data: event-{sent}\n\n");
        Some((Ok::<_, std::convert::Infallible>(event), sent + 1))
    });
    axum::response::Response::builder()
        .header("content-type", "text/event-stream")
        .body(axum::body::Body::from_stream(events))
        .expect("response")
}

struct Client(TcpStream);

impl Client {
    async fn write(&mut self, text: &str) -> std::io::Result<()> {
        self.0.write_all(text.as_bytes()).await
    }

    /// The next answer with a `content-length` body; `None` when the peer
    /// closed instead.
    async fn answer(&mut self) -> Option<HttpResponse> {
        let mut raw = Vec::new();
        let mut byte = [0_u8; 1];
        while !raw.ends_with(b"\r\n\r\n") {
            let read = timeout(STEP_TIMEOUT, self.0.read(&mut byte)).await.expect("an answer");
            if !matches!(read, Ok(1)) {
                return None;
            }
            raw.push(byte[0]);
        }
        let mut response = parse_response(&raw);
        let length = response
            .head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse().ok())?
            })
            .unwrap_or(0_usize);
        response.body = vec![0; length];
        timeout(STEP_TIMEOUT, self.0.read_exact(&mut response.body))
            .await
            .expect("an answer body")
            .ok()?;
        Some(response)
    }

    async fn ask(&mut self, request: &str) -> Option<HttpResponse> {
        self.write(request).await.ok()?;
        self.answer().await
    }

    /// How long until the peer closes, sending nothing; `None` when it is
    /// still open after `within`.
    async fn closed_after(&mut self, within: Duration) -> Option<Duration> {
        let since = Instant::now();
        let mut byte = [0_u8; 1];
        match timeout(within, self.0.read(&mut byte)).await {
            // A reset is a close too.
            Ok(Ok(0)) | Ok(Err(_)) => Some(since.elapsed()),
            Ok(Ok(_)) => panic!("the peer sent something instead of closing"),
            Err(_) => None,
        }
    }
}

/// Answers every message with itself until the peer is gone.
async fn echo(mut socket: WebSocket) {
    while let Some(Ok(message)) = socket.recv().await {
        if socket.send(message).await.is_err() {
            return;
        }
    }
}

fn request(method: &str, path: &str, token: Option<&str>) -> String {
    let auth = token
        .map(|token| format!("authorization: Bearer {token}\r\n"))
        .unwrap_or_default();
    format!("{method} {path} HTTP/1.1\r\nhost: localhost\r\n{auth}\r\n")
}

fn get_peer() -> String {
    request("GET", "/peer", Some(TOKEN))
}

fn status(response: &Option<HttpResponse>) -> Option<u16> {
    response.as_ref().map(|response| response.status)
}

/// A connection that sends nothing is closed at the head deadline.
#[tokio::test(flavor = "multi_thread")]
async fn a_silent_connection_is_closed_at_the_head_deadline() {
    let mut log = TestLog::new("proxy_bounds_silent");
    let listener = Listener::start(limits()).await;
    let mut client = listener.connect().await;
    let closed = client.closed_after(limits().request_head_timeout + SLACK).await;
    log.check(closed.is_some(), format!("closed: {closed:?}"));
    log.check(
        closed >= Some(limits().request_head_timeout / 2),
        format!("not before its deadline: {closed:?}"),
    );
}

/// Sending a head slowly does not extend its deadline.
#[tokio::test(flavor = "multi_thread")]
async fn a_head_that_trickles_in_is_closed_at_the_same_deadline() {
    let mut log = TestLog::new("proxy_bounds_trickle");
    let listener = Listener::start(limits()).await;
    let mut client = listener.connect().await;
    let opened = Instant::now();
    client
        .write("GET /peer HTTP/1.1\r\nhost: localhost\r\n")
        .await
        .expect("start the head");
    let mut closed = false;
    while !closed && opened.elapsed() < limits().request_head_timeout + SLACK {
        let _ = client.write("x-a: b\r\n").await;
        closed = client.closed_after(Duration::from_millis(100)).await.is_some();
    }
    log.check(closed, format!("closed after {:?}", opened.elapsed()));
    // Negative control: a head that is slow but within its deadline is served.
    let mut client = listener.connect().await;
    let head = get_peer();
    let (start, end) = head.split_at(20);
    client.write(start).await.expect("half a head");
    sleep(limits().request_head_timeout / 4).await;
    let answer = client.ask(end).await;
    log.check(status(&answer) == Some(200), format!("{answer:?}"));
}

/// Connections that are not admitted hold a bounded number of slots; an
/// admitted one holds none of them.
#[tokio::test(flavor = "multi_thread")]
async fn unadmitted_connections_are_capped_apart_from_admitted_ones() {
    let mut log = TestLog::new("proxy_bounds_unadmitted_cap");
    let limits = ForwardingLimits {
        request_head_timeout: Duration::from_secs(3),
        idle_timeout: Duration::from_secs(30),
        max_unadmitted_connections: 2,
        ..limits()
    };
    let listener = Listener::start(limits).await;
    let mut admitted = Vec::new();
    for _ in 0..3 {
        let mut client = listener.connect().await;
        let answer = client.ask(&get_peer()).await;
        log.check(status(&answer) == Some(200), "more admitted than the bound");
        admitted.push(client);
    }
    let mut silent = [listener.connect().await, listener.connect().await];
    let mut over = listener.connect().await;
    let closed = over.closed_after(limits.request_head_timeout / 3).await;
    log.check(closed.is_some(), "one over the bound is closed at once");
    let answer = admitted[0].ask(&get_peer()).await;
    log.check(status(&answer) == Some(200), "an admitted client serves on");
    for client in &mut silent {
        let closed = client.closed_after(limits.request_head_timeout + SLACK).await;
        log.check(closed.is_some(), "a silent connection frees its slot");
    }
    let answer = listener.connect().await.ask(&get_peer()).await;
    log.check(status(&answer) == Some(200), "a new client is served again");
}

/// Every connection counts against the total, admitted or not, until its
/// socket closes.
#[tokio::test(flavor = "multi_thread")]
async fn all_connections_together_are_capped() {
    let mut log = TestLog::new("proxy_bounds_total_cap");
    let limits = ForwardingLimits {
        idle_timeout: Duration::from_secs(30),
        max_connections: 2,
        ..limits()
    };
    let listener = Listener::start(limits).await;
    let mut first = listener.connect().await;
    let mut second = listener.connect().await;
    log.check(status(&first.ask(&get_peer()).await) == Some(200), "first");
    log.check(
        status(&second.ask(&get_peer()).await) == Some(200),
        "second",
    );
    // It asks: a silent one would be closed at its deadline anyway.
    let answer = listener.connect().await.ask(&get_peer()).await;
    log.check(answer.is_none(), "the third is closed unanswered");
    drop(first);
    let deadline = Instant::now() + SLACK;
    loop {
        let mut client = listener.connect().await;
        if status(&client.ask(&get_peer()).await) == Some(200) {
            break;
        }
        log.check(
            Instant::now() < deadline,
            "a closed connection frees its slot",
        );
        sleep(Duration::from_millis(50)).await;
    }
}

/// A refused client, and one that only asks a public route, is answered and
/// closed, so repeating such requests does not hold a slot.
#[tokio::test(flavor = "multi_thread")]
async fn an_unadmitted_request_is_answered_and_its_connection_closed() {
    let mut log = TestLog::new("proxy_bounds_unadmitted_answer");
    // No deadline ends within the test: the answer closes the connection.
    let limits = ForwardingLimits {
        unadmitted_timeout: Duration::from_secs(30),
        max_unadmitted_connections: 1,
        ..limits()
    };
    let listener = Listener::start(limits).await;
    for (path, token, expected) in [
        ("/peer", None, 401),
        ("/peer", Some("ahcl_test_wrong_token_0003"), 401),
        ("/health", None, 200),
    ] {
        let mut client = listener.connect().await;
        let answer = client.ask(&request("GET", path, token)).await;
        log.check(
            status(&answer) == Some(expected),
            format!("{path}: {answer:?}"),
        );
        let head = answer.expect("answered").head.to_ascii_lowercase();
        log.check(
            head.contains("connection: close"),
            format!("{path}: {head}"),
        );
        log.check(
            client.closed_after(SLACK).await.is_some(),
            format!("{path}: closed"),
        );
    }
}

/// A connection that had an admitted request is answered and closed all the
/// same by one that is not admitted.
#[tokio::test(flavor = "multi_thread")]
async fn an_unadmitted_request_closes_a_connection_that_was_admitted() {
    let mut log = TestLog::new("proxy_bounds_unadmitted_after_admitted");
    // No deadline ends within the test: the answer closes the connection.
    let limits = ForwardingLimits {
        idle_timeout: Duration::from_secs(30),
        ..limits()
    };
    let listener = Listener::start(limits).await;
    for (path, expected) in [("/peer", 401), ("/health", 200)] {
        let mut client = listener.connect().await;
        let admitted = client.ask(&get_peer()).await;
        log.check(status(&admitted) == Some(200), format!("{admitted:?}"));
        // Negative control: the answer to an admitted request keeps it open.
        let head = admitted.expect("answered").head.to_ascii_lowercase();
        log.check(
            !head.contains("connection: close"),
            format!("admitted: {head}"),
        );
        let answer = client.ask(&request("GET", path, None)).await;
        log.check(
            status(&answer) == Some(expected),
            format!("{path}: {answer:?}"),
        );
        let head = answer.expect("answered").head.to_ascii_lowercase();
        log.check(
            head.contains("connection: close"),
            format!("{path} says so: {head}"),
        );
        log.check(
            client.closed_after(SLACK).await.is_some(),
            format!("{path} closes it"),
        );
    }
}

/// Once the session that admitted a connection has ended, its key's refused
/// requests do not keep the connection open.
#[tokio::test(flavor = "multi_thread")]
async fn an_ended_session_does_not_keep_its_http1_connection() {
    let mut log = TestLog::new("proxy_bounds_ended_session_http1");
    let listener = Listener::start(limits()).await;
    listener.prepare_session().await;
    let mut client = listener.connect().await;
    let ask = request("GET", "/peer", Some(SESSION_KEY));
    // The key is no client token, so only its live session admits it.
    let admitted = client.ask(&ask).await;
    log.check(
        status(&admitted) == Some(200),
        format!("admitted: {admitted:?}"),
    );
    listener.end_session().await;
    let ended = Instant::now();
    let mut refused = 0;
    while let Some(answer) = client.ask(&ask).await {
        log.check(answer.status == 401, format!("refused: {answer:?}"));
        refused += 1;
        log.check(
            ended.elapsed() < limits().idle_timeout + SLACK,
            format!("closed within the idle time ({refused} requests)"),
        );
        sleep(limits().idle_timeout / 2).await;
    }
    // Anti-vacuity: it was open when the first of them came.
    log.check(refused > 0, "a request was refused on it");
}

/// An admitted connection is kept for further requests, and closed once it
/// has been unused for the idle time.
#[tokio::test(flavor = "multi_thread")]
async fn an_admitted_connection_is_reused_then_closed_when_idle() {
    let mut log = TestLog::new("proxy_bounds_idle");
    let listener = Listener::start(limits()).await;
    let mut client = listener.connect().await;
    let opened = Instant::now();
    // Together longer than the idle time, each pause shorter.
    for _ in 0..4 {
        let answer = client.ask(&get_peer()).await;
        log.check(status(&answer) == Some(200), format!("{answer:?}"));
        sleep(limits().idle_timeout / 3).await;
    }
    log.check(
        opened.elapsed() > limits().idle_timeout,
        "used past the idle time",
    );
    let closed = client.closed_after(limits().idle_timeout + SLACK).await;
    log.check(
        closed.is_some(),
        format!("idle connection closed: {closed:?}"),
    );
}

/// With no client authentication (a loopback proxy) a request admits its
/// connection, and the head deadline still holds.
#[tokio::test(flavor = "multi_thread")]
async fn an_open_proxy_admits_requests_and_bounds_silent_connections() {
    let mut log = TestLog::new("proxy_bounds_open");
    let listener = Listener::start_with(limits(), ClientAuth::open()).await;
    let mut client = listener.connect().await;
    for _ in 0..2 {
        let answer = client.ask(&request("GET", "/peer", None)).await;
        log.check(status(&answer) == Some(200), format!("{answer:?}"));
    }
    let mut silent = listener.connect().await;
    let closed = silent.closed_after(limits().request_head_timeout + SLACK).await;
    log.check(closed.is_some(), "a silent connection is closed");
}

/// A streamed answer that lasts far longer than every limit arrives whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_streamed_answer_outlives_every_limit() {
    let mut log = TestLog::new("proxy_bounds_stream");
    let listener = Listener::start(limits()).await;
    let started = Instant::now();
    let mut client = listener.connect().await;
    let request = format!(
        "GET /stream HTTP/1.1\r\nhost: localhost\r\nproxy-authorization: Bearer \
         {TOKEN}\r\nconnection: close\r\n\r\n"
    );
    let answer = exchange(&mut client.0, request.as_bytes()).await;
    let body = answer.body_text();
    log.check(
        body.matches("data: event-").count() == STREAM_EVENTS as usize,
        format!("{STREAM_EVENTS} events: {body}"),
    );
    // Anti-vacuity: the answer did last past the limits.
    log.check(started.elapsed() > limits().idle_timeout * 2, "it was long");
}

/// A handler that takes longer than every limit to answer is waited for, on
/// a connection that was idle before too.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_handler_is_waited_for() {
    let mut log = TestLog::new("proxy_bounds_slow_handler");
    let listener = Listener::start(limits()).await;
    let mut client = listener.connect().await;
    let first = client.ask(&get_peer()).await;
    log.check(status(&first) == Some(200), format!("{first:?}"));
    let answer = client.ask(&request("GET", "/quiet", Some(TOKEN))).await;
    log.check(
        answer.as_ref().is_some_and(|answer| answer.body_text() == "done"),
        format!("{answer:?}"),
    );
}

/// A WebSocket with no traffic for longer than every limit still echoes, and
/// holds its connection slot until it closes.
#[tokio::test(flavor = "multi_thread")]
async fn a_quiet_websocket_outlives_every_limit_and_holds_its_slot() {
    use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest as _};
    let mut log = TestLog::new("proxy_bounds_websocket");
    let limits = ForwardingLimits {
        max_connections: 1,
        ..limits()
    };
    let listener = Listener::start(limits).await;
    let mut upgrade = format!("ws://{}/ws", listener.addr).into_client_request().expect("request");
    upgrade.headers_mut().insert(
        "proxy-authorization",
        format!("Bearer {TOKEN}").parse().expect("header"),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(upgrade).await.expect("upgrade");
    for turn in ["first", "second"] {
        sleep(LONG).await;
        socket.send(Message::Text(turn.to_string())).await.expect("send");
        let echo = timeout(STEP_TIMEOUT, socket.next()).await.expect("an echo in time");
        log.check(
            matches!(&echo, Some(Ok(Message::Text(text))) if *text == turn),
            format!("{turn}: {echo:?}"),
        );
    }
    // It asks: a silent one would be closed at its deadline anyway.
    let answer = listener.connect().await.ask(&get_peer()).await;
    log.check(answer.is_none(), "the open WebSocket holds the only slot");
}

/// An HTTP/2 client over cleartext TCP, on one connection.
struct Http2Client {
    requests: h2::client::SendRequest<axum::body::Bytes>,
    /// Finishes when the connection does.
    connection: tokio::task::JoinHandle<()>,
}

impl Http2Client {
    async fn connect(listener: &Listener) -> Self {
        let tcp = TcpStream::connect(listener.addr).await.expect("connect");
        let (requests, connection) = h2::client::handshake(tcp).await.expect("HTTP/2 handshake");
        let connection = tokio::spawn(async move {
            // However it ends, the test asks only when.
            let _ = connection.await;
        });
        Self {
            requests,
            connection,
        }
    }

    /// Open a tunnel over the connection (RFC 9113, section 8.5,
    /// <https://www.rfc-editor.org/rfc/rfc9113#section-8.5>): the two halves
    /// of its stream, which speaks the WebSocket protocol.
    async fn open_tunnel(&self) -> (h2::SendStream<axum::body::Bytes>, h2::RecvStream) {
        let mut requests = self.requests.clone().ready().await.expect("ready");
        let request = axum::http::Request::builder()
            .method("CONNECT")
            .uri("localhost:80")
            .header("sec-websocket-version", "13")
            .header("proxy-authorization", format!("Bearer {TOKEN}"))
            .body(())
            .expect("request");
        let (response, send) = requests.send_request(request, false).expect("send");
        let response = timeout(STEP_TIMEOUT, response).await.expect("in time").expect("an answer");
        assert_eq!(response.status().as_u16(), 200, "the tunnel is open");
        (send, response.into_body())
    }

    /// The status and body of one request; `None` when the connection ended
    /// first. Requests may overlap.
    async fn get(&self, path: &str, token: Option<&str>) -> Option<(u16, String)> {
        let mut request = axum::http::Request::get(format!("http://localhost{path}"));
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let request = request.body(()).expect("request");
        let mut requests = self.requests.clone().ready().await.ok()?;
        let (response, _) = requests.send_request(request, true).ok()?;
        let response = timeout(STEP_TIMEOUT, response).await.expect("an answer").ok()?;
        let status = response.status().as_u16();
        let mut incoming = response.into_body();
        let mut body = Vec::new();
        while let Some(chunk) =
            timeout(STEP_TIMEOUT, incoming.data()).await.expect("an answer body")
        {
            let chunk = chunk.ok()?;
            incoming.flow_control().release_capacity(chunk.len()).ok()?;
            body.extend_from_slice(&chunk);
        }
        Some((status, String::from_utf8_lossy(&body).into_owned()))
    }
}

/// On one HTTP/2 connection, a refused request does not keep a later one
/// from admitting it, nor does one refused beside a long answer end that
/// answer; the connection is closed once idle.
#[tokio::test(flavor = "multi_thread")]
async fn an_http2_connection_carries_refused_and_admitted_requests() {
    let mut log = TestLog::new("proxy_bounds_http2_mixed");
    // One slot of each kind: every request below shares one connection.
    let limits = ForwardingLimits {
        max_unadmitted_connections: 1,
        max_connections: 1,
        ..limits()
    };
    let listener = Listener::start(limits).await;
    let mut client = Http2Client::connect(&listener).await;
    let refused = client.get("/peer", None).await;
    log.check(
        refused.as_ref().is_some_and(|(status, _)| *status == 401),
        format!("refused: {refused:?}"),
    );
    let started = Instant::now();
    let refused_beside = async {
        sleep(LONG / 2).await;
        client.get("/peer", None).await
    };
    let (stream, refused) = tokio::join!(client.get("/stream", Some(TOKEN)), refused_beside);
    log.check(
        refused.as_ref().is_some_and(|(status, _)| *status == 401),
        format!("refused beside the long answer: {refused:?}"),
    );
    let (status, body) = stream.expect("the long answer");
    log.check(
        status == 200 && body.matches("data: event-").count() == STREAM_EVENTS as usize,
        format!("the long answer is whole: {status} {body}"),
    );
    // Anti-vacuity: the answer did last past the limits.
    log.check(started.elapsed() > limits.idle_timeout * 2, "it was long");
    log.check(
        timeout(limits.idle_timeout + SLACK, &mut client.connection).await.is_ok(),
        "the idle connection is closed",
    );
}

/// An HTTP/2 connection whose requests are all refused is closed at its
/// deadline however many it sends, and frees its slot.
#[tokio::test(flavor = "multi_thread")]
async fn refused_http2_requests_do_not_prolong_their_connection() {
    let mut log = TestLog::new("proxy_bounds_http2_refused");
    let limits = ForwardingLimits {
        max_unadmitted_connections: 1,
        ..limits()
    };
    let listener = Listener::start(limits).await;
    let client = Http2Client::connect(&listener).await;
    let started = Instant::now();
    let mut refused = 0;
    while let Some((status, _)) = client.get("/peer", None).await {
        log.check(status == 401, format!("refused: {status}"));
        refused += 1;
        log.check(
            started.elapsed() < limits.unadmitted_timeout + SLACK,
            format!("closed at its deadline ({refused} requests)"),
        );
        sleep(limits.unadmitted_timeout / 10).await;
    }
    // Anti-vacuity: it was open for several requests.
    log.check(refused > 1, format!("{refused} requests were answered"));
    let next = listener.connect().await.ask(&get_peer()).await;
    log.check(status(&next) == Some(200), "its slot is free again");
}

/// Once the session that admitted an HTTP/2 connection has ended, its key's
/// refused requests do not keep the connection open.
#[tokio::test(flavor = "multi_thread")]
async fn an_ended_session_does_not_keep_its_http2_connection() {
    let mut log = TestLog::new("proxy_bounds_ended_session_http2");
    let listener = Listener::start(limits()).await;
    listener.prepare_session().await;
    let client = Http2Client::connect(&listener).await;
    let admitted = client.get("/peer", Some(SESSION_KEY)).await;
    log.check(
        admitted.as_ref().is_some_and(|(status, _)| *status == 200),
        format!("admitted: {admitted:?}"),
    );
    listener.end_session().await;
    let ended = Instant::now();
    let mut refused = 0;
    while let Some((status, _)) = client.get("/peer", Some(SESSION_KEY)).await {
        log.check(status == 401, format!("refused: {status}"));
        refused += 1;
        log.check(
            ended.elapsed() < limits().idle_timeout + SLACK,
            format!("closed within the idle time ({refused} requests)"),
        );
        sleep(limits().idle_timeout / 2).await;
    }
    // Anti-vacuity: it was open when the first of them came.
    log.check(refused > 0, "a request was refused on it");
}

/// Refused requests among the admitted ones do not cut a live HTTP/2 client
/// off: each admitted request gives it the whole idle time again.
#[tokio::test(flavor = "multi_thread")]
async fn a_live_http2_client_outlives_refused_requests_between_its_own() {
    let mut log = TestLog::new("proxy_bounds_http2_live");
    // Twice the idle time of the others: a loaded host may stretch a pause.
    let limits = ForwardingLimits {
        idle_timeout: Duration::from_secs(2),
        ..limits()
    };
    let listener = Listener::start(limits).await;
    let client = Http2Client::connect(&listener).await;
    let started = Instant::now();
    for turn in 0..5 {
        for (token, expected) in [(Some(TOKEN), 200), (None, 401)] {
            let answer = client.get("/peer", token).await;
            log.check(
                answer.as_ref().is_some_and(|(status, _)| *status == expected),
                format!("turn {turn}, {expected}: {answer:?}"),
            );
            sleep(limits.idle_timeout / 6).await;
        }
    }
    // Anti-vacuity: the connection was used past its idle time.
    log.check(started.elapsed() > limits.idle_timeout, "it was long");
}

/// A quiet tunnel over HTTP/2 outlives every limit, and its connection is
/// closed when it has been idle for its time after the tunnel ended.
#[tokio::test(flavor = "multi_thread")]
async fn an_http2_tunnel_keeps_its_connection_until_it_ends() {
    let mut log = TestLog::new("proxy_bounds_http2_tunnel");
    let listener = Listener::start(limits()).await;
    let mut client = Http2Client::connect(&listener).await;
    let (mut send, mut receive) = client.open_tunnel().await;
    sleep(LONG).await;
    // A masked text frame "hi" and its echo, unmasked (RFC 6455, section 5.2,
    // <https://www.rfc-editor.org/rfc/rfc6455#section-5.2>).
    let frame = axum::body::Bytes::from_static(b"\x81\x82\0\0\0\0hi");
    let sent = send.send_data(frame, false);
    log.check(sent.is_ok(), format!("the quiet tunnel is open: {sent:?}"));
    let echo = timeout(STEP_TIMEOUT, receive.data()).await.expect("an echo in time");
    log.check(
        matches!(&echo, Some(Ok(data)) if data.as_ref() == b"\x81\x02hi"),
        format!("the quiet tunnel echoes: {echo:?}"),
    );
    log.check(!client.connection.is_finished(), "its connection is open");
    drop((send, receive));
    let ended = Instant::now();
    let closed = timeout(limits().idle_timeout + SLACK, &mut client.connection).await;
    log.check(
        closed.is_ok(),
        format!("closed when idle after the tunnel ({:?})", ended.elapsed()),
    );
}

/// A request body has its own deadline, answered `408`; one that arrives in
/// time is read whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_body_that_stalls_is_answered_408() {
    let mut log = TestLog::new("proxy_bounds_body");
    // The idle time does not end within the test: the `408` closes the
    // stalled connection.
    let limits = ForwardingLimits {
        idle_timeout: Duration::from_secs(30),
        ..limits()
    };
    let listener = Listener::start(limits).await;
    let head = format!(
        "POST /length HTTP/1.1\r\nhost: localhost\r\nproxy-authorization: Bearer \
         {TOKEN}\r\ncontent-length: 10\r\n\r\n"
    );
    let mut stalled = listener.connect().await;
    let answer = stalled.ask(&format!("{head}01234")).await;
    log.check(status(&answer) == Some(408), format!("{answer:?}"));
    log.check(
        stalled.closed_after(SLACK).await.is_some(),
        "the stalled connection is closed",
    );
    let mut slow = listener.connect().await;
    slow.write(&format!("{head}01234")).await.expect("half a body");
    sleep(limits.request_read_timeout / 4).await;
    let answer = slow.ask("56789").await;
    log.check(
        answer.as_ref().is_some_and(|answer| answer.body_text() == "10"),
        format!("{answer:?}"),
    );
}

/// Handlers and the refusal log still see the client's own address.
#[tokio::test(flavor = "multi_thread")]
async fn a_handler_sees_the_client_address() {
    let mut log = TestLog::new("proxy_bounds_peer");
    let listener = Listener::start(limits()).await;
    let mut client = listener.connect().await;
    let own = client.0.local_addr().expect("own address").to_string();
    let answer = client.ask(&get_peer()).await.expect("answered");
    log.check(answer.body_text() == own, format!("{own}: {answer:?}"));
}
