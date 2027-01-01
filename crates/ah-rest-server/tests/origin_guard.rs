// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SEC-858: a browser request from another origin is refused on every
//! surface a page reaches (specs/REST-Service/API.md §"Security and
//! Tenancy", **Origin**).
//!
//! A real `Server` in local single-user mode with no credential, on
//! `127.0.0.1:0`, and a second one with a key for the ACP WebSocket gateway,
//! which listens only with a login, on its own loopback port.
//! Requests go over raw TCP so the test sets `Origin`, `Sec-Fetch-Site` and
//! `Content-Type` exactly as a page of another site would: a `text/plain`
//! task creation (no preflight), a WebSocket with `Origin: null`, a
//! cross-site navigation to a side-effecting GET, an event stream. Controls:
//! the request host's own origin, the WebUI development origin, a request
//! with no browser headers (the CLI) and the exempt handoff view are not
//! refused for their origin. No mocks.

use std::net::SocketAddr;
use std::time::Duration;

use ah_rest_server::{Server, ServerConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// The problem type the Origin check answers with.
const CROSS_ORIGIN: &str = "errors/cross-origin-request";
/// The problem type the JSON-body check answers with.
const MEDIA_TYPE: &str = "errors/unsupported-media-type";

/// The login of the server whose ACP gateway is asked.
const ACP_KEY: &str = "made-up-test-key";

struct Started {
    rest: SocketAddr,
    acp: SocketAddr,
    _serving: [tokio::task::JoinHandle<()>; 2],
}

async fn start(enable_cors: bool) -> Started {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: "sqlite::memory:".to_string(),
        enable_cors,
        ..Default::default()
    };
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

/// Send `request` and return its status and (for a closed connection) the
/// response head and body as text.
async fn exchange(addr: SocketAddr, request: String) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut response = Vec::new();
    let mut buf = [0u8; 4096];
    // Read until the peer closes or, for an upgrade, the head is complete.
    loop {
        let read = match tokio::time::timeout(Duration::from_secs(30), stream.read(&mut buf)).await
        {
            Ok(Ok(read)) => read,
            Ok(Err(_)) => 0,
            Err(_) => panic!("no response within 30 s to {request:?}"),
        };
        if read == 0 {
            break;
        }
        response.extend_from_slice(&buf[..read]);
        // A complete answer on a connection the server keeps open (an
        // upgrade request carries no `Connection: close`): the head, and
        // for a body its `Content-Length` bytes.
        if let Some(end) = response.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&response[..end]).to_ascii_lowercase();
            if head.starts_with("http/1.1 101") {
                break;
            }
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok());
            if length.is_some_and(|length| response.len() >= end + 4 + length) {
                break;
            }
        }
    }
    let text = String::from_utf8_lossy(&response).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("a status line, got {text:.200}"));
    (status, text)
}

/// A request naming the server's own loopback host, with `headers` and
/// `body`, closing the connection after the answer.
fn http(method: &str, path: &str, port: u16, headers: &[&str], body: &str) -> String {
    let headers: String = headers.iter().map(|h| format!("{h}\r\n")).collect();
    format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// A WebSocket upgrade of `path` with `origin` (`None`: no browser).
fn upgrade(path: &str, port: u16, origin: Option<&str>) -> String {
    let mut headers = vec![
        "Upgrade: websocket".to_string(),
        "Connection: Upgrade".to_string(),
        "Sec-WebSocket-Version: 13".to_string(),
        "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==".to_string(),
    ];
    if let Some(origin) = origin {
        headers.push(format!("Origin: {origin}"));
    }
    let headers: String = headers.iter().map(|h| format!("{h}\r\n")).collect();
    format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{headers}\r\n")
}

const TASK: &str = r#"{"prompt":"x","agent":{"type":"claude"}}"#;

/// Task creation in the shape a page sends without a preflight (`text/plain`)
/// is refused from another origin, and a body that is not JSON is refused
/// whatever the origin; the CLI's JSON request is neither.
#[tokio::test(flavor = "multi_thread")]
async fn a_text_plain_task_creation_from_another_origin_is_refused() {
    let server = start(false).await;
    let port = server.rest.port();
    let (status, body) = exchange(
        server.rest,
        http(
            "POST",
            "/api/v1/tasks",
            port,
            &[
                "Origin: https://attacker.example",
                "Content-Type: text/plain",
            ],
            TASK,
        ),
    )
    .await;
    assert_eq!(status, 403, "{body:.300}");
    assert!(body.contains(CROSS_ORIGIN), "{body:.300}");
    // The same body with no browser headers: refused for its media type.
    let (status, body) = exchange(
        server.rest,
        http(
            "POST",
            "/api/v1/tasks",
            port,
            &["Content-Type: text/plain"],
            TASK,
        ),
    )
    .await;
    assert_eq!(status, 415, "{body:.300}");
    assert!(body.contains(MEDIA_TYPE), "{body:.300}");
    // The CLI's request: JSON, no browser headers. Not refused by either
    // check (the handler decides).
    let (status, body) = exchange(
        server.rest,
        http(
            "POST",
            "/api/v1/tasks",
            port,
            &["Content-Type: application/json"],
            TASK,
        ),
    )
    .await;
    assert!(
        status != 403 && status != 415 && status != 421,
        "the CLI's task creation reaches the handler: {status} {body:.300}"
    );
}

/// Every route that parses a raw body as JSON refuses a `text/plain` body
/// with `415`, whatever its origin (here: no browser headers), on `POST` and
/// on the `PATCH` of a voice endpoint, and admits an empty one to its
/// handler.
#[tokio::test(flavor = "multi_thread")]
async fn every_json_body_route_refuses_a_body_that_is_not_json() {
    let server = start(false).await;
    let port = server.rest.port();
    for route in ah_rest_server::json_body_guard::JSON_BODY_ROUTES {
        let path = route.replace('*', "x");
        let (status, body) = exchange(
            server.rest,
            http("POST", &path, port, &["Content-Type: text/plain"], TASK),
        )
        .await;
        assert_eq!(status, 415, "POST {path}: {body:.300}");
        assert!(body.contains(MEDIA_TYPE), "POST {path}: {body:.300}");
    }
    for (method, path) in [
        ("PATCH", "/api/v1/voice/endpoints/x"),
        ("PATCH", "/api/v1/capability-policy/x"),
        ("DELETE", "/api/v1/sessions/x"),
    ] {
        let (status, body) = exchange(
            server.rest,
            http(method, path, port, &["Content-Type: text/plain"], TASK),
        )
        .await;
        assert_eq!(status, 415, "{method} {path}: {body:.300}");
    }
    // No body, no media type to check: the handler decides.
    let (status, body) = exchange(
        server.rest,
        http("POST", "/api/v1/fleet/remedies/x/dismiss", port, &[], ""),
    )
    .await;
    assert_ne!(
        status, 415,
        "an empty body reaches the handler: {body:.300}"
    );
}

/// The ACP gateway is a plain listener: a request naming this machine's own
/// host name is refused there even when it carries the TLS marker the
/// server's own TLS listener sets (the name is answered only over TLS;
/// specs/REST-Service/API.md § Security and Tenancy, **Host**).
#[tokio::test(flavor = "multi_thread")]
async fn the_acp_gateway_ignores_a_client_supplied_tls_marker() {
    let Some(own) = gethostname::gethostname().into_string().ok().filter(|name| {
        !name.is_empty()
            && !name.eq_ignore_ascii_case("localhost")
            && name.parse::<std::net::IpAddr>().is_err()
    }) else {
        return;
    };
    let server = start(false).await;
    let port = server.acp.port();
    let request = format!(
        "GET / HTTP/1.1\r\nHost: {own}:{port}\r\nx-ah-direct-tls: 1\r\nConnection: close\r\n\r\n"
    );
    let (status, body) = exchange(server.acp, request).await;
    assert_eq!(status, 421, "{body:.300}");
}

/// A WebSocket a page opens with `Origin: null` (a sandboxed frame, a
/// `file:` page) is refused on the terminal and on the ACP gateway.
#[tokio::test(flavor = "multi_thread")]
async fn a_websocket_from_a_null_origin_is_refused() {
    let server = start(false).await;
    let port = server.rest.port();
    let terminal = "/api/v1/sessions/no-such-session/terminal";
    let (status, body) = exchange(server.rest, upgrade(terminal, port, Some("null"))).await;
    assert_eq!(status, 403, "{body:.300}");
    assert!(body.contains(CROSS_ORIGIN), "{body:.300}");
    let (status, _) = exchange(
        server.rest,
        upgrade(terminal, port, Some("https://attacker.example")),
    )
    .await;
    assert_eq!(status, 403, "terminal from another origin");
    // Control: no browser, the handler answers (no such session).
    let (status, _) = exchange(server.rest, upgrade(terminal, port, None)).await;
    assert_eq!(
        status, 404,
        "terminal without a browser reaches the handler"
    );
    // The ACP gateway's listener.
    let acp_port = server.acp.port();
    let (status, _) = exchange(
        server.acp,
        upgrade("/acp/v1/connect", acp_port, Some("null")),
    )
    .await;
    assert_eq!(status, 403, "ACP WebSocket from a null origin");
    let (status, _) = exchange(
        server.acp,
        signed_in(upgrade("/acp/v1/connect", acp_port, None)),
    )
    .await;
    assert_eq!(status, 101, "ACP WebSocket without a browser");
    // Exempt: the handoff view's WebSocket answers for itself (its own
    // checks; its sandboxed page sends `Origin: null`).
    let (_, body) = exchange(
        server.rest,
        upgrade(
            "/api/v1/notifications/00000000-0000-0000-0000-000000000000/remote-view/ws",
            port,
            Some("null"),
        ),
    )
    .await;
    assert!(
        !body.contains(CROSS_ORIGIN),
        "the handoff view is exempt: {body:.300}"
    );
}

/// A top-level navigation from another site sends `Sec-Fetch-Site:
/// cross-site` and no `Origin`: refused on a side-effecting GET, answered on
/// an ordinary one and from the page's own origin.
#[tokio::test(flavor = "multi_thread")]
async fn a_cross_site_navigation_to_a_side_effecting_get_is_refused() {
    let server = start(false).await;
    let port = server.rest.port();
    let (status, body) = exchange(
        server.rest,
        http(
            "GET",
            "/api/v1/areqs?refresh=true",
            port,
            &["Sec-Fetch-Site: cross-site"],
            "",
        ),
    )
    .await;
    assert_eq!(status, 403, "{body:.300}");
    assert!(body.contains(CROSS_ORIGIN), "{body:.300}");
    for (path, site) in [
        ("/api/v1/areqs?refresh=true", "same-origin"),
        ("/api/v1/areqs", "cross-site"),
    ] {
        let (status, body) = exchange(
            server.rest,
            http("GET", path, port, &[&format!("Sec-Fetch-Site: {site}")], ""),
        )
        .await;
        assert!(
            !body.contains(CROSS_ORIGIN),
            "{path} {site}: {status} {body:.300}"
        );
    }
}

/// An event stream a page of another origin asks for is refused; the
/// WebUI's own (same-origin, no `Origin` on a GET) is not.
#[tokio::test(flavor = "multi_thread")]
async fn an_event_stream_from_another_origin_is_refused() {
    let server = start(false).await;
    let port = server.rest.port();
    let events = "/api/v1/sessions/no-such-session/events";
    let (status, body) = exchange(
        server.rest,
        http(
            "GET",
            events,
            port,
            &[
                "Accept: text/event-stream",
                "Origin: https://attacker.example",
            ],
            "",
        ),
    )
    .await;
    assert_eq!(status, 403, "{body:.300}");
    let (_, body) = exchange(
        server.rest,
        http(
            "GET",
            events,
            port,
            &["Accept: text/event-stream", "Sec-Fetch-Site: same-origin"],
            "",
        ),
    )
    .await;
    assert!(!body.contains(CROSS_ORIGIN), "{body:.300}");
}

/// The request host's own origin, over either scheme, is not refused for its
/// origin. A WebUI development server's origin (another loopback port) is
/// accepted only by a server started with `--cors`.
#[tokio::test(flavor = "multi_thread")]
async fn the_own_origin_is_accepted_and_a_development_origin_only_with_cors() {
    for enable_cors in [false, true] {
        let server = start(enable_cors).await;
        let port = server.rest.port();
        let create = |origin: &str| {
            http(
                "POST",
                "/api/v1/tasks",
                port,
                &[
                    &format!("Origin: {origin}"),
                    "Content-Type: application/json",
                ],
                TASK,
            )
        };
        for origin in [
            format!("http://127.0.0.1:{port}"),
            format!("https://127.0.0.1:{port}"),
        ] {
            let (status, body) = exchange(server.rest, create(&origin)).await;
            assert!(
                !body.contains(CROSS_ORIGIN),
                "cors={enable_cors} {origin}: {status} {body:.300}"
            );
        }
        for origin in ["http://localhost:3000", "http://127.0.0.1:3000"] {
            let (status, body) = exchange(server.rest, create(origin)).await;
            if enable_cors {
                assert!(
                    !body.contains(CROSS_ORIGIN),
                    "cors=true {origin}: {status} {body:.300}"
                );
            } else {
                assert_eq!(status, 403, "cors=false {origin}: {body:.300}");
                assert!(body.contains(CROSS_ORIGIN), "{origin}: {body:.300}");
            }
        }
    }
}

/// CORS answers no preflight from another origin, even on a server started
/// with `--cors` (which accepts loopback origins, never any).
#[tokio::test(flavor = "multi_thread")]
async fn cors_answers_no_preflight_from_another_origin() {
    for enable_cors in [false, true] {
        let server = start(enable_cors).await;
        let port = server.rest.port();
        let preflight = |origin: &str| {
            http(
                "OPTIONS",
                "/api/v1/tasks",
                port,
                &[
                    &format!("Origin: {origin}"),
                    "Access-Control-Request-Method: POST",
                    "Access-Control-Request-Headers: content-type",
                ],
                "",
            )
        };
        let (_, head) = exchange(server.rest, preflight("https://attacker.example")).await;
        assert!(
            !head.to_ascii_lowercase().contains("access-control-allow-origin"),
            "cors={enable_cors}: no CORS answer for another origin: {head:.400}"
        );
        // A development server's origin (another loopback port): answered
        // only with `--cors`.
        let (_, head) = exchange(server.rest, preflight("http://localhost:3000")).await;
        assert_eq!(
            head.to_ascii_lowercase()
                .contains("access-control-allow-origin: http://localhost:3000"),
            enable_cors,
            "cors={enable_cors}: the development origin: {head:.400}"
        );
    }
}
