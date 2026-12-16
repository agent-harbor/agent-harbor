// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The gate's rules against a fake Appium that records every connection and
//! request it receives (SEC-828, `specs/Computer-Use/Login-Session-Gate.md`
//! § "Gate request rules"). Each refusal case is paired with a passing
//! control, and every refused request must leave the fake's connection count
//! at zero.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use zeroize::Zeroizing;

use super::*;
use crate::use_cmd::desktop::secret_store::GateSecret;

/// Request headers as (name, value) pairs.
type Headers = Vec<(String, String)>;

/// One request as the fake Appium received it.
#[derive(Debug, Clone)]
struct Recorded {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Recorded {
    fn header(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect()
    }
}

#[derive(Clone, Copy)]
enum Reply {
    /// A JSON answer naming the upstream base path, with CORS and cookie
    /// headers.
    Normal,
    /// Bytes that are not HTTP.
    Garbage,
    /// No answer at all; the connection stays open.
    Hang,
}

struct FakeAppium {
    port: u16,
    base_path: String,
    connections: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

impl FakeAppium {
    async fn start(reply: Reply) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let base_path = GateSecret::generate().unwrap().base_path().to_string();
        let connections = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (count, log, base) = (
            Arc::clone(&connections),
            Arc::clone(&requests),
            base_path.clone(),
        );
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                count.fetch_add(1, Ordering::SeqCst);
                let (log, base) = (Arc::clone(&log), base.clone());
                tokio::spawn(async move {
                    let Some((head, mut body)) = read_head(&mut stream, 1 << 20).await else {
                        return;
                    };
                    let mut headers = [httparse::EMPTY_HEADER; 64];
                    let mut request = httparse::Request::new(&mut headers);
                    request.parse(&head).unwrap();
                    let headers: Vec<(String, String)> = request
                        .headers
                        .iter()
                        .map(|h| {
                            (
                                h.name.to_string(),
                                String::from_utf8_lossy(h.value).into_owned(),
                            )
                        })
                        .collect();
                    let length: usize = headers
                        .iter()
                        .find(|(n, _)| n.eq_ignore_ascii_case("content-length"))
                        .map(|(_, v)| v.parse().unwrap())
                        .unwrap_or(0);
                    while body.len() < length {
                        let mut chunk = vec![0u8; 65536];
                        let n = stream.read(&mut chunk).await.unwrap();
                        assert!(n > 0, "the gate sent the whole body");
                        body.extend_from_slice(&chunk[..n]);
                    }
                    log.lock().unwrap().push(Recorded {
                        method: request.method.unwrap().to_string(),
                        target: request.path.unwrap().to_string(),
                        headers,
                        body,
                    });
                    let answer = match reply {
                        Reply::Normal => {
                            let body = format!(
                                "{{\"value\":{{\"sessionId\":\"s1\",\"url\":\"http://127.0.0.1:{port}{base}/session/s1\"}}}}"
                            );
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                                 Access-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: *\r\n\
                                 Set-Cookie: s=1\r\nLocation: {base}/session/s1\r\nX-Echo: ok\r\n\
                                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        }
                        Reply::Garbage => "NOT HTTP AT ALL\r\n\r\n".to_string(),
                        Reply::Hang => {
                            let _stream = stream;
                            std::future::pending::<()>().await;
                            return;
                        }
                    };
                    let _ = stream.write_all(answer.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self {
            port,
            base_path,
            connections,
            requests,
        }
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }

    fn upstream(&self) -> Upstream {
        Upstream::new(self.port, Zeroizing::new(self.base_path.clone())).unwrap()
    }
}

struct Harness {
    gate: GateHandle,
    appium: FakeAppium,
    secret: GateSecret,
}

impl Harness {
    async fn new() -> Self {
        Self::with(GateLimits::default(), None, Reply::Normal).await
    }

    async fn with(limits: GateLimits, restart: Option<RestartHandler>, reply: Reply) -> Self {
        let appium = FakeAppium::start(reply).await;
        let secret = GateSecret::generate().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gate = start(
            listener,
            GateConfig {
                secret: secret.clone(),
                limits,
                restart_appium: restart,
            },
        )
        .unwrap();
        gate.set_upstream(Some(appium.upstream()));
        Self {
            gate,
            appium,
            secret,
        }
    }

    fn base(&self) -> &str {
        self.secret.base_path()
    }

    fn host(&self) -> String {
        format!("127.0.0.1:{}", self.gate.port())
    }

    /// The headers a correct client sends.
    fn good_headers(&self) -> Vec<(String, String)> {
        vec![
            ("Host".to_string(), self.host()),
            (
                "X-AH-Desktop-Token".to_string(),
                self.secret.token().to_string(),
            ),
        ]
    }

    /// `method target` with the correct headers and `extra` after them.
    fn request(&self, method: &str, target: &str, extra: &[(&str, &str)]) -> Vec<u8> {
        let mut headers = self.good_headers();
        headers.extend(extra.iter().map(|(n, v)| (n.to_string(), v.to_string())));
        raw(method, target, &headers, b"")
    }

    async fn send(&self, bytes: &[u8]) -> Answer {
        exchange(self.gate.port(), bytes).await
    }
}

fn raw(method: &str, target: &str, headers: &[(String, String)], body: &[u8]) -> Vec<u8> {
    let mut out = format!("{method} {target} HTTP/1.1\r\n");
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("\r\n");
    let mut out = out.into_bytes();
    out.extend_from_slice(body);
    out
}

#[derive(Debug)]
struct Answer {
    /// `None`: the connection closed without an answer.
    status: Option<u16>,
    head: String,
    body: Vec<u8>,
}

/// Send `bytes` and read until the gate closes the connection.
async fn exchange(port: u16, bytes: &[u8]) -> Answer {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let _ = stream.write_all(bytes).await;
    read_answer(&mut stream, Duration::from_secs(10)).await
}

async fn read_answer(stream: &mut TcpStream, within: Duration) -> Answer {
    let mut received = Vec::new();
    let _ = tokio::time::timeout(within, async {
        let mut chunk = [0u8; 65536];
        loop {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => received.extend_from_slice(&chunk[..n]),
            }
        }
    })
    .await;
    parse_answer(&received)
}

fn parse_answer(received: &[u8]) -> Answer {
    let split = find(received, b"\r\n\r\n").map_or(received.len(), |at| at + 4);
    let head = String::from_utf8_lossy(&received[..split]).into_owned();
    let status = head
        .strip_prefix("HTTP/1.1 ")
        .and_then(|rest| rest.get(..3))
        .and_then(|code| code.parse().ok());
    Answer {
        status,
        head,
        body: received[split..].to_vec(),
    }
}

fn header_of<'a>(head: &'a str, name: &str) -> Vec<&'a str> {
    head.lines()
        .filter_map(|line| line.split_once(':'))
        .filter(|(n, _)| n.trim().eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
        .collect()
}

/// A refusal answers `status` with a short plain-text body, `Connection:
/// close` and no CORS header.
fn assert_refusal(answer: &Answer, status: u16, what: &str) {
    assert_eq!(answer.status, Some(status), "{what}: {answer:?}");
    assert_eq!(
        header_of(&answer.head, "connection"),
        ["close"],
        "{what}: {answer:?}"
    );
    assert!(
        header_of(&answer.head, "content-type")[0].starts_with("text/plain"),
        "{what}: {answer:?}"
    );
    assert!(
        !answer.head.to_ascii_lowercase().contains("access-control-"),
        "{what}: {answer:?}"
    );
    assert!(answer.body.len() < 64, "{what}: {answer:?}");
}

/// Rule 2: exactly one `Host`, `127.0.0.1:<port>` or `localhost:<port>`.
#[tokio::test]
async fn the_host_rule_admits_only_the_gates_own_loopback_address() {
    let h = Harness::new().await;
    let target = format!("{}/status", h.base());
    let token = (
        "X-AH-Desktop-Token".to_string(),
        h.secret.token().to_string(),
    );
    let port = h.gate.port();
    let refused: Vec<(&str, Headers)> = vec![
        ("no Host", vec![token.clone()]),
        (
            "two Hosts",
            vec![
                ("Host".into(), h.host()),
                ("Host".into(), h.host()),
                token.clone(),
            ],
        ),
        (
            "foreign",
            vec![
                ("Host".into(), format!("example.com:{port}")),
                token.clone(),
            ],
        ),
        (
            "IPv6 loopback",
            vec![("Host".into(), format!("[::1]:{port}")), token.clone()],
        ),
        (
            "no port",
            vec![("Host".into(), "127.0.0.1".into()), token.clone()],
        ),
        (
            "another port",
            vec![
                ("Host".into(), format!("127.0.0.1:{}", port.wrapping_add(1))),
                token.clone(),
            ],
        ),
        (
            "a rebinding name",
            vec![
                ("Host".into(), format!("localhost.example:{port}")),
                token.clone(),
            ],
        ),
    ];
    for (what, headers) in &refused {
        let answer = h.send(&raw("GET", &target, headers, b"")).await;
        assert_refusal(&answer, 403, what);
    }
    assert_eq!(
        h.appium.connections(),
        0,
        "no refused request reached Appium"
    );
    assert_eq!(h.gate.refusals(Rule::Host), refused.len() as u64);

    for host in [format!("LOCALHOST:{port}"), format!("127.0.0.1:{port}")] {
        let answer = h
            .send(&raw(
                "GET",
                &target,
                &[("Host".into(), host.clone()), token.clone()],
                b"",
            ))
            .await;
        assert_eq!(answer.status, Some(200), "control {host}: {answer:?}");
    }
    assert_eq!(h.appium.connections(), 2);
}

/// Rule 3: no `Origin` (whatever its value), `Sec-Fetch-*` or CORS
/// preflight request header.
#[tokio::test]
async fn browser_request_headers_are_refused() {
    let h = Harness::new().await;
    let target = format!("{}/status", h.base());
    let origin = format!("http://{}", h.host());
    let cases: [(&str, &str); 9] = [
        ("Origin", "null"),
        ("Origin", origin.as_str()),
        ("origin", "http://evil.example"),
        ("Sec-Fetch-Site", "same-origin"),
        ("Sec-Fetch-Mode", "no-cors"),
        ("Sec-Fetch-Dest", "empty"),
        ("Sec-Fetch-User", "?1"),
        ("Access-Control-Request-Method", "POST"),
        ("Access-Control-Request-Headers", "content-type"),
    ];
    for (name, value) in cases {
        let answer = h.send(&h.request("GET", &target, &[(name, value)])).await;
        assert_refusal(&answer, 403, &format!("{name}: {value}"));
    }
    assert_eq!(h.appium.connections(), 0);
    assert_eq!(h.gate.refusals(Rule::BrowserHeaders), cases.len() as u64);

    let answer = h.send(&h.request("GET", &target, &[("User-Agent", "ah")])).await;
    assert_eq!(answer.status, Some(200), "control: {answer:?}");
}

/// Rule 4: `GET`, `POST` and `DELETE` only, and no `Upgrade`.
#[tokio::test]
async fn only_get_post_and_delete_without_an_upgrade_are_admitted() {
    let h = Harness::new().await;
    let target = format!("{}/status", h.base());
    for method in ["OPTIONS", "PUT", "PATCH", "HEAD", "TRACE", "get"] {
        let answer = h.send(&h.request(method, &target, &[])).await;
        assert_refusal(&answer, 403, method);
    }
    let answer = h
        .send(&h.request(
            "GET",
            &target,
            &[
                ("Upgrade", "websocket"),
                ("Connection", "Upgrade"),
                ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
                ("Sec-WebSocket-Version", "13"),
            ],
        ))
        .await;
    assert_refusal(&answer, 403, "WebSocket upgrade");
    assert_eq!(h.appium.connections(), 0);
    assert_eq!(h.gate.refusals(Rule::Method), 7);

    for method in ["GET", "DELETE", "POST"] {
        let answer = h.send(&h.request(method, &target, &[("Content-Length", "0")])).await;
        assert_eq!(answer.status, Some(200), "control {method}: {answer:?}");
    }
    let methods: Vec<String> = h.appium.requests().into_iter().map(|r| r.method).collect();
    assert_eq!(methods, ["GET", "DELETE", "POST"]);
}

/// Rule 5, before rule 6: a missing, repeated or wrong token gets the same
/// 403, whatever the path; a path outside the base path answers 404 only
/// with the right token.
#[tokio::test]
async fn a_missing_or_wrong_token_gets_the_same_403_before_the_path_is_checked() {
    let h = Harness::new().await;
    let target = format!("{}/status", h.base());
    let host = ("Host".to_string(), h.host());
    let token = h.secret.token().to_string();
    let mut off_by_one = token.clone().into_bytes();
    off_by_one[63] = if off_by_one[63] == b'0' { b'1' } else { b'0' };
    let off_by_one = String::from_utf8(off_by_one).unwrap();
    let mut first_off = token.clone().into_bytes();
    first_off[0] = if first_off[0] == b'0' { b'1' } else { b'0' };
    let first_off = String::from_utf8(first_off).unwrap();
    let t = |value: &str| ("X-AH-Desktop-Token".to_string(), value.to_string());
    let cases: Vec<(&str, String, Headers)> = vec![
        ("missing", target.clone(), vec![host.clone()]),
        (
            "twice, both right",
            target.clone(),
            vec![host.clone(), t(&token), t(&token)],
        ),
        (
            "last char off",
            target.clone(),
            vec![host.clone(), t(&off_by_one)],
        ),
        (
            "first char off",
            target.clone(),
            vec![host.clone(), t(&first_off)],
        ),
        (
            "a prefix",
            target.clone(),
            vec![host.clone(), t(&token[..63])],
        ),
        (
            "longer",
            target.clone(),
            vec![host.clone(), t(&format!("{token}0"))],
        ),
        (
            "upper case",
            target.clone(),
            vec![host.clone(), t(&token.to_ascii_uppercase())],
        ),
        ("empty", target.clone(), vec![host.clone(), t("")]),
        ("missing, at /", "/".to_string(), vec![host.clone()]),
        (
            "missing, at /welcome",
            "/welcome".to_string(),
            vec![host.clone()],
        ),
        (
            "wrong, outside the base path",
            "/status".to_string(),
            vec![host.clone(), t(&off_by_one)],
        ),
    ];
    let mut bodies = Vec::new();
    for (what, target, headers) in &cases {
        let answer = h.send(&raw("GET", target, headers, b"")).await;
        assert_refusal(&answer, 403, what);
        bodies.push(answer.body);
    }
    bodies.dedup();
    assert_eq!(bodies.len(), 1, "every token refusal is the same answer");
    assert_eq!(h.gate.refusals(Rule::Token), cases.len() as u64);
    assert_eq!(h.gate.refusals(Rule::Path), 0, "no path was looked at");
    assert_eq!(h.appium.connections(), 0);

    let answer = h.send(&h.request("GET", "/", &[])).await;
    assert_refusal(&answer, 404, "the right token at /");
    let answer = h.send(&h.request("GET", &target, &[])).await;
    assert_eq!(answer.status, Some(200), "control: {answer:?}");
}

/// The token is compared in constant time (`subtle`). A source check: the
/// behavioural tests cannot tell `==` from a constant-time compare.
#[test]
fn the_token_is_compared_in_constant_time() {
    let source = include_str!("../gate.rs");
    let compare = ["presented", ".ct_eq(", "token.as_bytes())"].concat();
    assert_eq!(
        source.matches(compare.as_str()).count(),
        1,
        "token_matches uses ct_eq"
    );
    assert!(source.contains("use subtle::ConstantTimeEq;"));
    let token = "a".repeat(64);
    assert!(token_matches(token.as_bytes(), &token));
    assert!(!token_matches(&token.as_bytes()[..63], &token));
    assert!(!token_matches(b"", &token));
}

/// Rule 6: only the gate base path and paths below it, without empty, `.`
/// or `..` segments, backslashes, or encoded separators, dots or NUL.
#[tokio::test]
async fn only_paths_under_the_gate_base_path_are_served() {
    let h = Harness::new().await;
    let b = h.base().to_string();
    let port = h.gate.port();
    let upstream = h.appium.base_path.clone();
    let refused = [
        "/".to_string(),
        "/status".to_string(),
        "/welcome".to_string(),
        "/test/x".to_string(),
        "/favicon.ico".to_string(),
        format!("{upstream}/status"),
        format!("{b}x"),
        format!("{b}0/status"),
        format!("{}/status", &b[..b.len() - 1]),
        format!("{b}/../x"),
        format!("{b}/./status"),
        format!("{b}/session/.."),
        format!("{b}/%2e%2e/x"),
        format!("{b}/%2E%2E/x"),
        format!("{b}/.%2e/x"),
        format!("{b}%2fstatus"),
        format!("{b}/x%2Fy"),
        format!("{b}/x%5cy"),
        format!("{b}/x%00"),
        format!("{b}//session"),
        format!("{b}/session/"),
        format!("{b}/"),
        format!("{b}\\x"),
        format!("{b}/a\\b"),
        format!("{b}/status#frag"),
        format!("http://127.0.0.1:{port}{b}/status"),
        "*".to_string(),
        format!("{b}/ah"),
        format!("{b}/ah/other"),
        format!("{b}/ah/restart-appium/x"),
    ];
    for target in &refused {
        let answer = h.send(&h.request("GET", target, &[])).await;
        assert_refusal(&answer, 404, target);
    }
    assert_eq!(
        h.appium.connections(),
        0,
        "nothing outside the base path is forwarded"
    );
    assert_eq!(h.gate.refusals(Rule::Path), refused.len() as u64);

    for target in [
        b.clone(),
        format!("{b}/status"),
        format!("{b}/status?a=1&b=%20"),
    ] {
        let answer = h.send(&h.request("GET", &target, &[])).await;
        assert_eq!(answer.status, Some(200), "control {target}: {answer:?}");
    }
    let targets: Vec<String> = h.appium.requests().into_iter().map(|r| r.target).collect();
    assert_eq!(
        targets,
        [
            upstream.clone(),
            format!("{upstream}/status"),
            format!("{upstream}/status?a=1&b=%20"),
        ]
    );
}

/// Rule 6 as a function, including targets a client library would never
/// send.
#[test]
fn routes_are_decided_on_the_raw_target() {
    let base = GateSecret::generate().unwrap().base_path().to_string();
    let forward = |rest: &str, query: Option<&str>| {
        Some(Route::Forward {
            rest: rest.to_string(),
            query: query.map(str::to_string),
        })
    };
    assert!(route(&base, &base) == forward("", None));
    assert!(
        route(&format!("{base}/session/1/url?x"), &base) == forward("/session/1/url", Some("x"))
    );
    assert!(route(&format!("{base}/ah/restart-appium"), &base) == Some(Route::RestartAppium));
    for bad in [
        format!("{base}x"),
        format!("{base}/a/../b"),
        format!("{base}/a/%2E/b"),
        format!("{base}/\u{e9}"),
        String::new(),
        base[1..].to_string(),
    ] {
        assert!(route(&bad, &base).is_none(), "{bad:?}");
    }
}

/// Rule 7: a declared body over 16 MiB is answered 413 before any of it is
/// read; a chunked body is cut off at the cap; neither is forwarded.
#[tokio::test]
async fn a_body_over_16_mib_is_refused_with_413() {
    assert_eq!(MAX_BODY_BYTES, 16 * 1024 * 1024);
    let h = Harness::new().await;
    let target = format!("{}/session/s1/url", h.base());
    let over = (MAX_BODY_BYTES + 1).to_string();
    // No byte of the body is ever sent: the answer can only come from the
    // header block.
    let answer = h.send(&h.request("POST", &target, &[("Content-Length", over.as_str())])).await;
    assert_refusal(&answer, 413, "16 MiB + 1 declared, none of it sent");
    assert_eq!(h.gate.refusals(Rule::Body), 1);

    // A chunked body, against a small cap so the test stays quick.
    let small = Harness::with(
        GateLimits {
            max_body_bytes: 1024,
            ..GateLimits::default()
        },
        None,
        Reply::Normal,
    )
    .await;
    let target = format!("{}/session/s1/url", small.base());
    let mut request = small.request("POST", &target, &[JSON, ("Transfer-Encoding", "chunked")]);
    request.extend_from_slice(format!("{:x}\r\n", 1025).as_bytes());
    request.extend_from_slice(&[b'x'; 1025]);
    request.extend_from_slice(b"\r\n0\r\n\r\n");
    let answer = small.send(&request).await;
    assert_refusal(&answer, 413, "chunked over the cap");
    assert_eq!(small.appium.connections(), 0);
    assert_eq!(small.gate.refusals(Rule::Body), 1);
    assert_eq!(h.appium.connections(), 0);

    // The controls: a body at the cap, declared and chunked, is forwarded
    // whole.
    let body = vec![b'y'; 1024];
    let mut declared = small.request("POST", &target, &[JSON, ("Content-Length", "1024")]);
    declared.extend_from_slice(&body);
    assert_eq!(small.send(&declared).await.status, Some(200));
    let mut chunked = small.request("POST", &target, &[JSON, ("Transfer-Encoding", "chunked")]);
    chunked.extend_from_slice(b"200\r\n");
    chunked.extend_from_slice(&body[..512]);
    chunked.extend_from_slice(b"\r\n200\r\n");
    chunked.extend_from_slice(&body[512..]);
    chunked.extend_from_slice(b"\r\n0\r\n\r\n");
    assert_eq!(small.send(&chunked).await.status, Some(200));
    let received = small.appium.requests();
    assert_eq!(received.len(), 2);
    for request in received {
        assert_eq!(request.body, body);
        assert_eq!(request.header("content-length"), ["1024"]);
        assert!(request.header("transfer-encoding").is_empty());
    }
}

/// The `Content-Type` Agent Harbor's clients send with a body.
const JSON: (&str, &str) = ("Content-Type", "application/json");

fn session_body(capabilities: serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({ "capabilities": capabilities })).unwrap()
}

/// Rule 8: a new-session request that sets a refused capability, in
/// `alwaysMatch`, any `firstMatch` entry, `appium:options` or the legacy
/// sets, with or without the prefix, or a `serverStartupTimeout` above
/// 300 s, is answered 400 and not forwarded.
#[tokio::test]
async fn new_session_capabilities_that_redirect_or_run_commands_are_refused() {
    let h = Harness::new().await;
    let session = format!("{}/session", h.base());
    let clean = serde_json::json!({ "platformName": "mac", "appium:automationName": "Mac2" });
    let mut bodies: Vec<(String, Vec<u8>)> = Vec::new();
    for name in REFUSED_CAPABILITIES {
        let prefixed = format!("appium:{name}");
        bodies.push((
            format!("alwaysMatch {prefixed}"),
            session_body(serde_json::json!({ "alwaysMatch": { &prefixed: 1 } })),
        ));
        bodies.push((
            format!("alwaysMatch {name}"),
            session_body(serde_json::json!({ "alwaysMatch": { *name: "x" } })),
        ));
        bodies.push((
            format!("firstMatch[1] {prefixed}"),
            session_body(serde_json::json!({
                "alwaysMatch": clean.clone(),
                "firstMatch": [ {}, { &prefixed: true } ],
            })),
        ));
        bodies.push((
            format!("appium:options {name}"),
            session_body(serde_json::json!({ "alwaysMatch": { "appium:options": { *name: 1 } } })),
        ));
        bodies.push((
            format!("desiredCapabilities {name}"),
            serde_json::to_vec(&serde_json::json!({ "desiredCapabilities": { *name: 1 } }))
                .unwrap(),
        ));
        bodies.push((
            format!("upper case {name}"),
            session_body(
                serde_json::json!({ "alwaysMatch": { prefixed.to_ascii_uppercase(): 1 } }),
            ),
        ));
    }
    for value in [
        serde_json::json!(300_001),
        serde_json::json!(1e12),
        serde_json::json!(-1),
        serde_json::json!("60000"),
    ] {
        bodies.push((
            format!("serverStartupTimeout {value}"),
            session_body(
                serde_json::json!({ "alwaysMatch": { "appium:serverStartupTimeout": value } }),
            ),
        ));
    }
    let nested: [(&str, serde_json::Value); 9] = [
        (
            "directly under capabilities",
            serde_json::json!({ "appium:systemPort": 1 }),
        ),
        (
            "deep inside alwaysMatch",
            serde_json::json!({ "alwaysMatch": { "x": { "y": [ { "z": { "environment": {} } } ] } } }),
        ),
        (
            "another vendor prefix",
            serde_json::json!({ "alwaysMatch": { "foo:systemPort": 1 } }),
        ),
        (
            "appium:options in firstMatch",
            serde_json::json!({ "firstMatch": [ { "appium:options": { "appPath": "/x" } } ] }),
        ),
        (
            "an environment for the application",
            serde_json::json!({ "alwaysMatch": { "appium:environment": { "DYLD_INSERT_LIBRARIES": "/x" } } }),
        ),
        (
            "another driver",
            serde_json::json!({ "alwaysMatch": { "appium:automationName": "XCUITest" } }),
        ),
        (
            "a driver that is not a string",
            serde_json::json!({ "alwaysMatch": { "appium:automationName": 2 } }),
        ),
        (
            "another driver in firstMatch",
            serde_json::json!({ "firstMatch": [ {}, { "automationName": "Safari" } ] }),
        ),
        (
            "too deep",
            (0..40).fold(
                serde_json::json!({}),
                |inner, _| serde_json::json!({ "x": inner }),
            ),
        ),
    ];
    for (what, capabilities) in nested {
        bodies.push((what.to_string(), session_body(capabilities)));
    }
    bodies.push((
        "a refused capability in requiredCapabilities".into(),
        serde_json::to_vec(
            &serde_json::json!({ "requiredCapabilities": { "x": { "prerun": {} } } }),
        )
        .unwrap(),
    ));
    bodies.push(("not JSON".into(), b"{".to_vec()));
    bodies.push((
        "capabilities not an object".into(),
        session_body(serde_json::json!([])),
    ));
    bodies.push((
        "firstMatch not an array".into(),
        session_body(serde_json::json!({ "firstMatch": {} })),
    ));
    for (what, body) in &bodies {
        let length = body.len().to_string();
        let mut request = h.request(
            "POST",
            &session,
            &[JSON, ("Content-Length", length.as_str())],
        );
        request.extend_from_slice(body);
        let answer = h.send(&request).await;
        assert_refusal(&answer, 400, what);
    }
    // The route as Appium matches it: case-insensitively, percent-decoded.
    for target in [
        format!("{}/SESSION", h.base()),
        format!("{}/sessio%6e", h.base()),
    ] {
        let body = session_body(serde_json::json!({ "alwaysMatch": { "appium:systemPort": 1 } }));
        let length = body.len().to_string();
        let mut request = h.request(
            "POST",
            &target,
            &[JSON, ("Content-Length", length.as_str())],
        );
        request.extend_from_slice(&body);
        assert_refusal(&h.send(&request).await, 400, &target);
    }
    assert_eq!(h.appium.connections(), 0);
    assert_eq!(h.gate.refusals(Rule::Capabilities), bodies.len() as u64 + 2);

    // Controls: clean capabilities, what Agent Harbor's Mac2 client sends,
    // the driver named in another case, and the bound itself.
    let controls = [
        serde_json::json!({ "alwaysMatch": clean.clone(), "firstMatch": [{}] }),
        serde_json::json!({ "alwaysMatch": {
            "platformName": "mac",
            "appium:automationName": "Mac2",
            "appium:noReset": true,
            "appium:skipAppKill": true,
            "appium:bundleId": "com.apple.TextEdit",
        } }),
        serde_json::json!({ "alwaysMatch": { "appium:automationName": "mac2" } }),
        serde_json::json!({ "alwaysMatch": { "appium:serverStartupTimeout": 300_000 } }),
    ];
    let control_count = controls.len();
    for capabilities in controls {
        let body = session_body(capabilities);
        let length = body.len().to_string();
        let mut request = h.request(
            "POST",
            &session,
            &[JSON, ("Content-Length", length.as_str())],
        );
        request.extend_from_slice(&body);
        let answer = h.send(&request).await;
        assert_eq!(answer.status, Some(200), "control: {answer:?}");
    }
    assert_eq!(h.appium.connections(), control_count);
}

/// Rule 9: a script command is answered 400 and not forwarded, whatever
/// its script and however its route is spelled; other session routes are
/// forwarded.
#[tokio::test]
async fn script_commands_are_refused() {
    let h = Harness::new().await;
    let b = h.base().to_string();
    let launch = serde_json::to_vec(&serde_json::json!({
        "script": "mobile: launchApp",
        "args": [{ "bundleId": "com.apple.Terminal", "arguments": ["-x"] }],
    }))
    .unwrap();
    let harmless =
        serde_json::to_vec(&serde_json::json!({ "script": "return 1", "args": [] })).unwrap();
    let cases: Vec<(&str, String, &[u8])> = vec![
        (
            "POST",
            format!("{b}/session/s1/execute/sync"),
            launch.as_slice(),
        ),
        (
            "POST",
            format!("{b}/session/s1/execute/async"),
            launch.as_slice(),
        ),
        (
            "POST",
            format!("{b}/session/s1/execute"),
            harmless.as_slice(),
        ),
        (
            "POST",
            format!("{b}/session/s1/execute_async"),
            harmless.as_slice(),
        ),
        (
            "POST",
            format!("{b}/session/s1/appium/execute_driver"),
            harmless.as_slice(),
        ),
        (
            "POST",
            format!("{b}/session/s1/EXECUTE/sync"),
            launch.as_slice(),
        ),
        (
            "POST",
            format!("{b}/session/s1/%65xecute/sync"),
            launch.as_slice(),
        ),
        (
            "POST",
            format!("{b}/Session/s1/execute/sync"),
            launch.as_slice(),
        ),
        ("GET", format!("{b}/session/s1/execute/sync"), &b""[..]),
        (
            "POST",
            format!("{b}/session/s1/execute/sync"),
            &b"not json"[..],
        ),
    ];
    for (method, target, body) in &cases {
        let length = body.len().to_string();
        let mut request = h.request(method, target, &[JSON, ("Content-Length", length.as_str())]);
        request.extend_from_slice(body);
        assert_refusal(&h.send(&request).await, 400, &format!("{method} {target}"));
    }
    assert_eq!(h.appium.connections(), 0);
    assert_eq!(h.gate.refusals(Rule::Scripts), cases.len() as u64);

    // Controls: an element lookup and a session-level GET are forwarded.
    let find = br#"{"using":"xpath","value":"//x"}"#;
    let length = find.len().to_string();
    let mut request = h.request(
        "POST",
        &format!("{b}/session/s1/element"),
        &[JSON, ("Content-Length", length.as_str())],
    );
    request.extend_from_slice(find);
    assert_eq!(h.send(&request).await.status, Some(200));
    assert_eq!(
        h.send(&h.request("GET", &format!("{b}/session/s1/source"), &[])).await.status,
        Some(200)
    );
    assert_eq!(h.appium.connections(), 2);
    assert!(is_script_command("/session/x/execute/sync"));
    assert!(is_script_command("/session/x/appium/execute_driver"));
    assert!(!is_script_command("/session/x/element/executed"));
    assert!(!is_script_command("/execute/sync"));
}

/// Rule 9: Mac2's screen-recording commands are answered 400 and not
/// forwarded, whatever their body and however their route is spelled.
#[tokio::test]
async fn screen_recording_commands_are_refused() {
    let h = Harness::new().await;
    let b = h.base().to_string();
    let targets = [
        format!("{b}/session/s1/appium/start_recording_screen"),
        format!("{b}/session/s1/appium/stop_recording_screen"),
        format!("{b}/Session/s1/APPIUM/Start_Recording_Screen"),
        format!("{b}/session/s1/appium/%73top_recording_screen"),
    ];
    for target in &targets {
        let mut request = h.request("POST", target, &[JSON, ("Content-Length", "2")]);
        request.extend_from_slice(b"{}");
        assert_refusal(&h.send(&request).await, 400, target);
    }
    assert_eq!(h.appium.connections(), 0);
    assert_eq!(h.gate.refusals(Rule::Scripts), targets.len() as u64);

    // Control: another `appium/` session route is forwarded.
    let mut request = h.request(
        "POST",
        &format!("{b}/session/s1/appium/device/keys"),
        &[JSON, ("Content-Length", "2")],
    );
    request.extend_from_slice(b"{}");
    assert_eq!(h.send(&request).await.status, Some(200));
    assert_eq!(h.appium.connections(), 1);
    assert!(is_recording_command(
        "/session/x/appium/start_recording_screen"
    ));
    assert!(!is_recording_command("/session/x/start_recording_screen"));
    assert!(!is_recording_command("/appium/start_recording_screen"));
}

/// Rule 7: a request that declares a body declares it as JSON in UTF-8,
/// without a content coding, or is answered 415 from its header block; the
/// gate forwards every body as `application/json; charset=utf-8`.
#[tokio::test]
async fn a_body_is_admitted_only_as_json_in_utf_8() {
    let h = Harness::new().await;
    let target = format!("{}/session/s1/url", h.base());
    let length = ("Content-Length", "11");
    let refused: [(&str, Vec<(&str, &str)>); 11] = [
        (
            "charset utf-7",
            vec![("Content-Type", "application/json; charset=utf-7"), length],
        ),
        (
            "charset utf-16",
            vec![("Content-Type", "application/json; charset=utf-16"), length],
        ),
        (
            "a form",
            vec![
                ("Content-Type", "application/x-www-form-urlencoded"),
                length,
            ],
        ),
        ("text", vec![("Content-Type", "text/plain"), length]),
        ("no Content-Type", vec![length]),
        (
            "no Content-Type, chunked",
            vec![("Transfer-Encoding", "chunked")],
        ),
        ("gzip", vec![JSON, ("Content-Encoding", "gzip"), length]),
        (
            "identity, then gzip",
            vec![JSON, ("Content-Encoding", "identity, gzip"), length],
        ),
        (
            "another parameter",
            vec![
                ("Content-Type", "application/json; charset=utf-8; x=1"),
                length,
            ],
        ),
        (
            "an empty parameter",
            vec![("Content-Type", "application/json;"), length],
        ),
        (
            "two Content-Types",
            vec![
                JSON,
                ("content-type", "application/json; charset=utf-8"),
                length,
            ],
        ),
    ];
    // No byte of a body is sent: the answer can only come from the header
    // block.
    for (what, extra) in &refused {
        let answer = h.send(&h.request("POST", &target, extra)).await;
        assert_refusal(&answer, 415, what);
    }
    assert_eq!(h.appium.connections(), 0);
    assert_eq!(h.gate.refusals(Rule::Body), refused.len() as u64);

    // Controls: JSON in UTF-8 as spelled in several ways, forwarded with the
    // gate's own Content-Type and no content coding.
    let body = br#"{"url":"x"}"#;
    let controls: [Vec<(&str, &str)>; 4] = [
        vec![JSON, length],
        vec![("Content-Type", "application/json; charset=UTF-8"), length],
        vec![
            ("Content-Type", "Application/JSON ; charset=\"utf-8\""),
            length,
        ],
        vec![JSON, ("Content-Encoding", "identity"), length],
    ];
    for extra in &controls {
        let mut request = h.request("POST", &target, extra);
        request.extend_from_slice(body);
        let answer = h.send(&request).await;
        assert_eq!(answer.status, Some(200), "control {extra:?}: {answer:?}");
    }
    // A request without a body is not checked for either header, and
    // neither is forwarded with it.
    let answer = h
        .send(&h.request(
            "POST",
            &target,
            &[
                ("Content-Type", "text/plain; charset=utf-7"),
                ("Content-Encoding", "gzip"),
                ("Content-Length", "0"),
            ],
        ))
        .await;
    assert_eq!(answer.status, Some(200), "bodiless control: {answer:?}");
    let received = h.appium.requests();
    assert_eq!(received.len(), controls.len() + 1);
    for up in &received[..controls.len()] {
        assert_eq!(
            up.header("content-type"),
            [FORWARDED_CONTENT_TYPE],
            "{up:?}"
        );
        assert!(up.header("content-encoding").is_empty(), "{up:?}");
        assert_eq!(up.body, body);
    }
    let bodiless = &received[controls.len()];
    assert!(bodiless.header("content-type").is_empty(), "{bodiless:?}");
    assert!(
        bodiless.header("content-encoding").is_empty(),
        "{bodiless:?}"
    );
    assert!(bodiless.body.is_empty());
}

/// An exchange with Appium is bounded in time (504), and is abandoned (503)
/// when the gate is pointed at another Appium.
#[tokio::test]
async fn a_slow_or_replaced_appium_does_not_hold_a_request() {
    assert_eq!(UPSTREAM_DEADLINE, Duration::from_secs(120));
    assert!(NEW_SESSION_DEADLINE > Duration::from_millis(MAX_SERVER_STARTUP_TIMEOUT_MS));
    let h = Harness::with(
        GateLimits {
            upstream_deadline: Duration::from_millis(300),
            ..GateLimits::default()
        },
        None,
        Reply::Hang,
    )
    .await;
    let target = format!("{}/status", h.base());
    let answer = h.send(&h.request("GET", &target, &[])).await;
    assert_eq!(answer.status, Some(504), "{answer:?}");
    assert_eq!(h.appium.connections(), 1, "the request did reach Appium");

    let replaced = Harness::with(GateLimits::default(), None, Reply::Hang).await;
    let target = format!("{}/status", replaced.base());
    let mut stream = TcpStream::connect(("127.0.0.1", replaced.gate.port())).await.unwrap();
    stream.write_all(&replaced.request("GET", &target, &[])).await.unwrap();
    // Wait until the request is with the hanging Appium, then restart it.
    for _ in 0..100 {
        if !replaced.appium.requests().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(replaced.appium.requests().len(), 1);
    let next = FakeAppium::start(Reply::Normal).await;
    replaced.gate.set_upstream(Some(next.upstream()));
    let answer = read_answer(&mut stream, Duration::from_secs(10)).await;
    assert_eq!(
        answer.status,
        Some(503),
        "abandoned at the restart: {answer:?}"
    );
    let answer = replaced.send(&replaced.request("GET", &target, &[])).await;
    assert_eq!(
        answer.status,
        Some(200),
        "the next request reaches the new Appium"
    );
    assert_eq!(next.connections(), 1);
}

/// Forwarding: the token, credentials, forwarding and method-override
/// headers stay behind; `Host`, the base path and `Accept-Encoding` are
/// Appium's, and the body goes as `application/json; charset=utf-8`; the answer names
/// the gate base path only and carries no CORS or cookie header.
#[tokio::test]
async fn a_forwarded_request_is_rewritten_both_ways() {
    let h = Harness::new().await;
    let body = br#"{"using":"xpath","value":"//x"}"#;
    let length = body.len().to_string();
    let mut request = h.request(
        "POST",
        &format!("{}/session/s1/element?x=1", h.base()),
        &[
            ("Content-Type", "application/json"),
            ("Content-Length", length.as_str()),
            ("Cookie", "a=b"),
            ("Authorization", "Basic eDp5"),
            ("Proxy-Authorization", "Basic eDp5"),
            ("Forwarded", "for=1.2.3.4"),
            ("X-Forwarded-For", "1.2.3.4"),
            ("X-Forwarded-Host", "evil.example"),
            ("X-HTTP-Method-Override", "DELETE"),
            ("X-HTTP-Method", "DELETE"),
            ("X-Method-Override", "DELETE"),
            ("Accept-Encoding", "gzip"),
            ("Connection", "X-Hop"),
            ("X-Hop", "1"),
            ("X-Custom", "kept"),
        ],
    );
    request.extend_from_slice(body);
    let answer = h.send(&request).await;
    assert_eq!(answer.status, Some(200), "{answer:?}");

    let received = h.appium.requests();
    assert_eq!(received.len(), 1);
    let up = &received[0];
    let upstream = &h.appium.base_path;
    assert_eq!(up.method, "POST");
    assert_eq!(up.target, format!("{upstream}/session/s1/element?x=1"));
    assert_eq!(
        up.header("host"),
        [format!("127.0.0.1:{}", h.appium.port).as_str()]
    );
    assert_eq!(up.header("accept-encoding"), ["identity"]);
    assert_eq!(up.header("x-custom"), ["kept"]);
    assert_eq!(
        up.header("content-type"),
        ["application/json; charset=utf-8"]
    );
    assert_eq!(up.body, body);
    for name in [
        "x-ah-desktop-token",
        "cookie",
        "authorization",
        "proxy-authorization",
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-host",
        "x-http-method-override",
        "x-http-method",
        "x-method-override",
        "x-hop",
    ] {
        assert!(up.header(name).is_empty(), "{name} was forwarded: {up:?}");
    }
    let everything = format!("{up:?}");
    assert!(
        !everything.contains(h.secret.token()),
        "the token reached Appium"
    );
    assert!(
        !everything.contains(h.base()),
        "the gate base path reached Appium"
    );

    let base = h.base();
    assert_eq!(
        header_of(&answer.head, "location"),
        [format!("{base}/session/s1").as_str()]
    );
    assert_eq!(header_of(&answer.head, "x-echo"), ["ok"]);
    assert_eq!(header_of(&answer.head, "connection"), ["close"]);
    let lower = answer.head.to_ascii_lowercase();
    assert!(!lower.contains("access-control-"), "{answer:?}");
    assert!(!lower.contains("set-cookie"), "{answer:?}");
    let text = String::from_utf8(answer.body.clone()).unwrap();
    assert!(text.contains(&format!("{base}/session/s1")), "{text}");
    let whole = format!("{}{text}", answer.head);
    assert!(
        !whole.contains(&upstream[4..]),
        "the upstream base path reached the client"
    );
}

/// No Appium, Appium not listening: 503. Appium answering garbage: 502.
#[tokio::test]
async fn appium_absent_or_broken_answers_503_or_502() {
    let h = Harness::new().await;
    let target = format!("{}/status", h.base());
    h.gate.set_upstream(None);
    let answer = h.send(&h.request("GET", &target, &[])).await;
    assert_eq!(answer.status, Some(503), "{answer:?}");

    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_port = closed.local_addr().unwrap().port();
    drop(closed);
    h.gate.set_upstream(Upstream::new(
        closed_port,
        Zeroizing::new(h.appium.base_path.clone()),
    ));
    let answer = h.send(&h.request("GET", &target, &[])).await;
    assert_eq!(answer.status, Some(503), "{answer:?}");

    let broken = Harness::with(GateLimits::default(), None, Reply::Garbage).await;
    let target = format!("{}/status", broken.base());
    let answer = broken.send(&broken.request("GET", &target, &[])).await;
    assert_eq!(answer.status, Some(502), "{answer:?}");
    assert!(
        !answer.body.windows(8).any(|w| w == b"NOT HTTP"),
        "no detail"
    );
}

/// Rule 1: a header block over 16 KiB, one that does not arrive in time, and
/// one with ambiguous body framing close the connection without an answer.
#[tokio::test]
async fn a_large_slow_or_ambiguous_header_block_is_closed_without_an_answer() {
    assert_eq!(MAX_HEADER_BYTES, 16 * 1024);
    assert_eq!(HEADER_TIMEOUT, Duration::from_secs(10));
    let h = Harness::with(
        GateLimits {
            header_timeout: Duration::from_millis(300),
            ..GateLimits::default()
        },
        None,
        Reply::Normal,
    )
    .await;
    let target = format!("{}/status", h.base());
    let pad = "p".repeat(MAX_HEADER_BYTES);
    let answer = h.send(&h.request("GET", &target, &[("X-Pad", pad.as_str())])).await;
    assert_eq!(answer.status, None, "{answer:?}");
    assert!(answer.head.is_empty());

    let mut stream = TcpStream::connect(("127.0.0.1", h.gate.port())).await.unwrap();
    let partial = h.request("GET", &target, &[]);
    stream.write_all(&partial[..partial.len() - 2]).await.unwrap();
    let started = Instant::now();
    let answer = read_answer(&mut stream, Duration::from_secs(5)).await;
    assert_eq!(answer.status, None, "{answer:?}");
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "closed after the timeout"
    );

    for extra in [
        vec![("Content-Length", "5"), ("Transfer-Encoding", "chunked")],
        vec![("Content-Length", "5"), ("Content-Length", "5")],
        vec![("Transfer-Encoding", "gzip, chunked")],
        vec![("Content-Length", "+5")],
    ] {
        let answer = h.send(&h.request("POST", &target, &extra)).await;
        assert_eq!(answer.status, None, "{extra:?}: {answer:?}");
    }
    assert_eq!(h.gate.refusals(Rule::Framing), 6);
    assert_eq!(h.appium.connections(), 0);

    let answer = h.send(&h.request("GET", &target, &[])).await;
    assert_eq!(answer.status, Some(200), "control: {answer:?}");
}

/// A refused request is answered without its body being read: a client
/// that never stops sending gets its answer, or its connection closed, at
/// once.
#[tokio::test]
async fn a_refused_request_is_answered_without_reading_its_body() {
    let h = Harness::new().await;
    let target = format!("{}/session/s1/url", h.base());
    for (what, request) in [
        (
            "wrong token",
            raw(
                "POST",
                &target,
                &[
                    ("Host".into(), h.host()),
                    ("X-AH-Desktop-Token".into(), "0".repeat(64)),
                    ("Content-Length".into(), (1u64 << 40).to_string()),
                ],
                b"",
            ),
        ),
        (
            "outside the base path",
            h.request("POST", "/session", &[("Content-Length", "1099511627776")]),
        ),
    ] {
        let stream = TcpStream::connect(("127.0.0.1", h.gate.port())).await.unwrap();
        let (mut reader, mut writer) = stream.into_split();
        writer.write_all(&request).await.unwrap();
        let flood = tokio::spawn(async move {
            let chunk = vec![b'z'; 16 * 1024];
            while writer.write_all(&chunk).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        });
        let mut received = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            let mut chunk = [0u8; 4096];
            loop {
                match reader.read(&mut chunk).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => received.extend_from_slice(&chunk[..n]),
                }
            }
        })
        .await;
        // The answer came while the client was still sending: the gate never
        // waited for the body.
        let answer = parse_answer(&received);
        let expected = if what == "wrong token" { 403 } else { 404 };
        assert_refusal(&answer, expected, what);
        flood.abort();
    }
    assert_eq!(h.appium.connections(), 0);
}

/// At most `max_connections` connections are served at once; a further one
/// is served when one closes.
#[tokio::test]
async fn at_most_the_connection_cap_is_served_at_once() {
    let h = Harness::with(
        GateLimits {
            max_connections: 2,
            ..GateLimits::default()
        },
        None,
        Reply::Normal,
    )
    .await;
    let port = h.gate.port();
    let idle_a = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let _idle_b = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut third = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    third
        .write_all(&h.request("GET", &format!("{}/status", h.base()), &[]))
        .await
        .unwrap();
    let mut byte = [0u8; 1];
    assert!(
        tokio::time::timeout(Duration::from_millis(300), third.read(&mut byte))
            .await
            .is_err(),
        "the third connection waits"
    );
    drop(idle_a);
    let answer = read_answer(&mut third, Duration::from_secs(5)).await;
    assert_eq!(
        answer.status,
        Some(200),
        "served once a slot is free: {answer:?}"
    );
    assert_eq!(MAX_CONNECTIONS, 32);
    assert_eq!(GateLimits::default().max_connections, 32);
}

/// The last connection slot serves only the control route: with every other
/// slot taken, a restart is still answered, and any other request on that
/// slot is answered 503.
#[tokio::test]
async fn the_last_slot_is_kept_for_the_control_route() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let handler: RestartHandler = Arc::new(move || -> BoxFuture<'static, bool> {
        counted.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { true })
    });
    let h = Harness::with(
        GateLimits {
            max_connections: 3,
            ..GateLimits::default()
        },
        Some(handler),
        Reply::Normal,
    )
    .await;
    let port = h.gate.port();
    let _idle_a = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let _idle_b = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let answer = h.send(&h.request("GET", &format!("{}/status", h.base()), &[])).await;
    assert_refusal(&answer, 503, "a forwarded request on the control slot");
    assert_eq!(h.appium.connections(), 0);
    let route = format!("{}{RESTART_APPIUM_ROUTE}", h.base());
    let answer = h.send(&h.request("POST", &route, &[("Content-Length", "0")])).await;
    assert_eq!(
        answer.status,
        Some(204),
        "the restart on the control slot: {answer:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// `POST <base>/ah/restart-appium` is answered by the gate (rules 1–7 still
/// apply) and never forwarded.
#[tokio::test]
async fn the_restart_route_is_answered_by_the_gate() {
    let without = Harness::new().await;
    let route = format!("{}{RESTART_APPIUM_ROUTE}", without.base());
    let answer = without.send(&without.request("POST", &route, &[("Content-Length", "0")])).await;
    assert_eq!(answer.status, Some(503), "no handler: {answer:?}");

    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let handler: RestartHandler = Arc::new(move || -> BoxFuture<'static, bool> {
        counted.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { true })
    });
    let h = Harness::with(GateLimits::default(), Some(handler), Reply::Normal).await;
    let route = format!("{}{RESTART_APPIUM_ROUTE}", h.base());
    let answer = h.send(&h.request("POST", &route, &[("Content-Length", "0")])).await;
    assert_eq!(answer.status, Some(204), "{answer:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let tokenless = raw(
        "POST",
        &route,
        &[
            ("Host".into(), h.host()),
            ("Content-Length".into(), "0".into()),
        ],
        b"",
    );
    assert_refusal(&h.send(&tokenless).await, 403, "tokenless restart");
    assert_refusal(
        &h.send(&h.request("GET", &route, &[])).await,
        404,
        "GET restart",
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(h.appium.connections(), 0);
    assert_eq!(without.appium.connections(), 0);
}

/// A client that disconnects while a restart runs does not stop it halfway.
#[tokio::test]
async fn a_restart_runs_to_its_end_when_the_client_leaves() {
    let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
    let started_tx = Arc::new(Mutex::new(Some(started_tx)));
    let finished = Arc::new(tokio::sync::Notify::new());
    let (signal, done) = (Arc::clone(&started_tx), Arc::clone(&finished));
    let handler: RestartHandler = Arc::new(move || -> BoxFuture<'static, bool> {
        let signal = Arc::clone(&signal);
        let done = Arc::clone(&done);
        Box::pin(async move {
            if let Some(started) = signal.lock().unwrap().take() {
                let _ = started.send(());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            done.notify_one();
            true
        })
    });
    let h = Harness::with(GateLimits::default(), Some(handler), Reply::Normal).await;
    let route = format!("{}{RESTART_APPIUM_ROUTE}", h.base());
    let mut stream = TcpStream::connect(("127.0.0.1", h.gate.port())).await.unwrap();
    stream
        .write_all(&h.request("POST", &route, &[("Content-Length", "0")]))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), started_rx)
        .await
        .expect("the gate ran the restart handler")
        .unwrap();
    // The client leaves and the gate closes every connection: neither stops
    // the restart.
    drop(stream);
    h.gate.shutdown().await;
    tokio::time::timeout(Duration::from_secs(10), finished.notified())
        .await
        .expect("the restart finished although its client left");
}

/// Shutting the gate down closes its listener and its open connections.
#[tokio::test]
async fn shutdown_closes_the_listener_and_every_connection() {
    let h = Harness::new().await;
    let port = h.gate.port();
    let mut idle = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    tokio::time::timeout(Duration::from_secs(10), h.gate.shutdown())
        .await
        .expect("shutdown completes");
    let mut byte = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(5), idle.read(&mut byte)).await;
    assert!(
        matches!(read, Ok(Ok(0)) | Ok(Err(_))),
        "the open connection is closed: {read:?}"
    );
    // The port may be reused by another listener at once, so the check is
    // that nothing there admits this gate's request any more.
    if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)).await {
        let _ = stream.write_all(&h.request("GET", &format!("{}/status", h.base()), &[])).await;
        let answer = read_answer(&mut stream, Duration::from_secs(2)).await;
        assert_ne!(answer.status, Some(200), "{answer:?}");
    }
    assert_eq!(
        h.appium.connections(),
        0,
        "nothing reached Appium after shutdown"
    );
}

/// The gate listens on 127.0.0.1 only.
#[tokio::test]
async fn the_gate_refuses_a_non_loopback_listener() {
    let listener = TcpListener::bind("0.0.0.0:0").await.unwrap();
    let started = start(
        listener,
        GateConfig {
            secret: GateSecret::generate().unwrap(),
            limits: GateLimits::default(),
            restart_appium: None,
        },
    );
    assert!(started.is_err());
}

/// `Debug` of an upstream shows no base path.
#[test]
fn upstream_debug_shows_no_base_path() {
    let base = GateSecret::generate().unwrap().base_path().to_string();
    let upstream = Upstream::new(47232, Zeroizing::new(base.clone())).unwrap();
    let shown = format!("{upstream:?}");
    assert!(!shown.contains(&base[4..]), "{shown}");
    assert!(Upstream::new(47232, Zeroizing::new("/status".into())).is_none());
    assert!(Upstream::new(0, Zeroizing::new(base)).is_none());
}
