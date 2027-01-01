// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SEC-858: every listener refuses a host it does not answer to
//! (specs/REST-Service/API.md §"Security and Tenancy", **Host**).
//!
//! A real `Server` in local single-user mode with no credential, on
//! `127.0.0.1:0`, and a second one with a key for the ACP WebSocket gateway,
//! which listens only with a login, on its own loopback port. Each request is
//! written over a raw TCP connection, so the test sets the `Host` header
//! exactly as a page loaded through DNS rebinding would (its own name), on
//! each surface such a page reaches: a REST read, a state-changing request, a
//! session-events stream, the terminal WebSocket and the ACP WebSocket.
//! Controls: the same requests naming an IP literal, `localhost` or a
//! configured name are answered, and a request that names no host is not
//! refused for it. No mocks.

use std::net::SocketAddr;
use std::time::Duration;

use ah_rest_server::{Server, ServerConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// A rebinding page's own host.
const HOSTILE: &str = "attacker.example";

/// The login of the server whose ACP gateway is asked.
const ACP_KEY: &str = "made-up-test-key";

/// The started servers: the REST address of the one without a credential and
/// the ACP gateway's of the one with a key. Dropping the task handles leaves
/// the runtime to end them with the test.
struct Started {
    rest: SocketAddr,
    acp: SocketAddr,
    _serving: [tokio::task::JoinHandle<()>; 2],
}

async fn start(configure: impl FnOnce(&mut ServerConfig)) -> Started {
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: "sqlite::memory:".to_string(),
        ..Default::default()
    };
    configure(&mut config);
    let mut with_gateway = config.clone();
    with_gateway.api_key = Some(ACP_KEY.to_string());
    with_gateway.acp.enabled = true;
    with_gateway.acp.bind_addr = "127.0.0.1:0".parse().unwrap();

    let bound = Server::new(config).await.expect("server").bind().await.expect("bind");
    let rest = bound.local_addr();
    let gateway = Server::new(with_gateway).await.expect("server with the gateway");
    let acp = gateway.acp_bind_addr().expect("the ACP gateway is bound");
    let gateway = gateway.bind().await.expect("bind the server with the gateway");
    Started {
        rest,
        acp,
        _serving: [bound, gateway].map(|server| {
            tokio::spawn(async move {
                let _ = server.serve().await;
            })
        }),
    }
}

/// `request` with the gateway's login.
fn signed_in(request: String) -> String {
    request.replacen(
        "\r\n",
        &format!("\r\nAuthorization: ApiKey {ACP_KEY}\r\n"),
        1,
    )
}

/// Send `request` (a complete HTTP/1.1 head and body) to `addr` and return
/// the response's status code.
async fn status_of(addr: SocketAddr, request: String) -> u16 {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    // The status line is enough: read up to its end.
    while !head.ends_with(b"\r\n") {
        let read = tokio::time::timeout(Duration::from_secs(30), stream.read(&mut byte))
            .await
            .expect("a response within 30 s")
            .expect("read");
        assert!(read > 0, "the server closed before answering {request:?}");
        head.push(byte[0]);
    }
    let line = String::from_utf8_lossy(&head);
    line.split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("a status line, got {line:?}"))
}

/// `METHOD path` naming `host`, closing the connection after the answer.
fn http(method: &str, path: &str, host: Option<&str>, extra: &str, body: &str) -> String {
    let host = host.map(|h| format!("Host: {h}\r\n")).unwrap_or_default();
    format!(
        "{method} {path} HTTP/1.1\r\n{host}{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// A WebSocket upgrade of `path` naming `host`, with `origin` when a browser
/// page sends one (a non-browser client sends none).
fn upgrade(path: &str, host: &str, origin: Option<&str>) -> String {
    let origin = origin.map(|o| format!("Origin: {o}\r\n")).unwrap_or_default();
    http(
        "GET",
        path,
        Some(host),
        &format!(
            "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n{origin}"
        ),
        "",
    )
}

/// The page's own origin, as a rebinding page sends it.
const HOSTILE_ORIGIN: Option<&str> = Some("https://attacker.example");

#[tokio::test(flavor = "multi_thread")]
async fn a_rebinding_hosts_requests_are_refused_on_every_surface() {
    let server = start(|_| {}).await;
    let rest = server.rest;
    let port = rest.port();
    let hostile = format!("{HOSTILE}:{port}");
    let cases = [
        (
            "REST read (the session list)",
            http("GET", "/api/v1/sessions", Some(&hostile), "", ""),
        ),
        (
            "state-changing request",
            http(
                "POST",
                "/api/v1/sessions/no-such-session/stop",
                Some(&hostile),
                "Content-Type: text/plain\r\n",
                "x",
            ),
        ),
        (
            "session-events stream",
            http(
                "GET",
                "/api/v1/sessions/no-such-session/events",
                Some(&hostile),
                "Accept: text/event-stream\r\n",
                "",
            ),
        ),
        (
            "terminal WebSocket",
            upgrade(
                "/api/v1/sessions/no-such-session/terminal",
                &hostile,
                HOSTILE_ORIGIN,
            ),
        ),
        (
            "health check",
            http("GET", "/api/v1/healthz", Some(&hostile), "", ""),
        ),
    ];
    for (surface, request) in cases {
        assert_eq!(
            status_of(rest, request).await,
            421,
            "{surface} under Host: {hostile}"
        );
    }
    // The ACP gateway's own listener.
    let acp_hostile = format!("{HOSTILE}:{}", server.acp.port());
    assert_eq!(
        status_of(
            server.acp,
            upgrade("/acp/v1/connect", &acp_hostile, HOSTILE_ORIGIN)
        )
        .await,
        421,
        "ACP WebSocket under Host: {acp_hostile}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_hosts_this_server_answers_to_are_answered() {
    let server = start(|config| {
        config.public_base_url = Some("https://hub.example.lan".to_string());
    })
    .await;
    let port = server.rest.port();
    for host in [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        "hub.example.lan".to_string(),
    ] {
        assert_eq!(
            status_of(
                server.rest,
                http("GET", "/api/v1/sessions", Some(&host), "", "")
            )
            .await,
            200,
            "the session list under Host: {host}"
        );
    }
    // The terminal WebSocket under an answered host reaches its handler (no
    // such session), not the host check.
    assert_eq!(
        status_of(
            server.rest,
            upgrade(
                "/api/v1/sessions/no-such-session/terminal",
                &format!("127.0.0.1:{port}"),
                None
            )
        )
        .await,
        404
    );
    // The ACP gateway answers its own loopback host (101 Switching Protocols).
    let acp_host = format!("127.0.0.1:{}", server.acp.port());
    assert_eq!(
        status_of(
            server.acp,
            signed_in(upgrade("/acp/v1/connect", &acp_host, None))
        )
        .await,
        101
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_listed_in_the_environment_is_answered() {
    // nextest runs each test in its own process, and the server reads the
    // variable when it builds its application.
    std::env::set_var(
        "AH_DAEMON_ALLOWED_HOSTS",
        "box.tailnet.example, Other.Example",
    );
    let server = start(|_| {}).await;
    for host in ["box.tailnet.example", "other.example:443"] {
        assert_eq!(
            status_of(
                server.rest,
                http("GET", "/api/v1/sessions", Some(host), "", "")
            )
            .await,
            200,
            "{host}"
        );
    }
    assert_eq!(
        status_of(
            server.rest,
            http("GET", "/api/v1/sessions", Some(HOSTILE), "", "")
        )
        .await,
        421
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_naming_no_host_is_not_refused_for_it() {
    // Not a browser's: HTTP/1.0 without a Host header.
    let server = start(|_| {}).await;
    let mut stream = TcpStream::connect(server.rest).await.expect("connect");
    stream.write_all(b"GET /api/v1/sessions HTTP/1.0\r\n\r\n").await.expect("write");
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(30), stream.read_to_end(&mut response))
        .await
        .expect("a response within 30 s")
        .expect("read");
    let text = String::from_utf8_lossy(&response);
    assert!(
        !text.starts_with("HTTP/1.0 421") && !text.starts_with("HTTP/1.1 421"),
        "{text:.200}"
    );
}

/// A `Host` header that is present but blank names a host, an empty one,
/// which no server answers to: refused like a foreign host, not let through
/// as a request that names none.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_host_header_is_refused() {
    let server = start(|_| {}).await;
    assert_eq!(
        status_of(
            server.rest,
            "GET /api/v1/sessions HTTP/1.1\r\nHost: \r\nConnection: close\r\n\r\n".to_string()
        )
        .await,
        421
    );
}
